//! Listening and serving, the same for the front door and for the engine behind it.

use std::convert::Infallible;
use std::fs::{File, Permissions};
use std::io;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context as Task, Poll, ready};
use std::time::Duration;

use anyhow::{Context, bail};
use axum::Router;
use axum::body::Body;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use rustix::fs::{FlockOperation, flock};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use tracing::warn;

use super::config::{self, Listen};
use super::room::{Room, Seat};
use crate::http::Unstalled;

/// How long a connection may take to send a request's headers, or stay open between requests. More than the 90 s
/// after which `cloudflared` lets go of an idle one, so it never sends into one that is just being closed.
const HEADERS_WITHIN: Duration = Duration::from_secs(100);
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// What requests still running get when the program stops.
const LAST_REQUESTS: Duration = Duration::from_secs(5);

/// A Unix socket every account can connect to. Whoever listens decides whom to answer.
pub struct OpenSocket {
    listener: UnixListener,
    path: PathBuf,
    /// Held as long as this listens, so a socket file found without it is a leftover.
    lock: File,
}

impl OpenSocket {
    pub fn bind(path: &Path) -> anyhow::Result<Self> {
        config::trusted_directories(path, &[0, config::own_uid()])?;
        let beside = |ending: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(ending);
            PathBuf::from(name)
        };
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(beside(".lock"))
            .with_context(|| format!("could not listen on {}", path.display()))?;
        if flock(&lock, FlockOperation::NonBlockingLockExclusive).is_err() {
            bail!("another switchboard already listens on {}", path.display());
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if !meta.file_type().is_socket() => {
                bail!("{} is in the way: it is not a socket", path.display())
            }
            _ => {}
        }
        // Made beside it and moved there, so it never exists with the wrong mode and replaces a leftover in one step.
        let fresh = beside(".new");
        match std::fs::remove_file(&fresh) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("could not remove {}", fresh.display()));
            }
            _ => {}
        }
        let listener = UnixListener::bind(&fresh)
            .with_context(|| format!("could not listen on {}", path.display()))?;
        std::fs::set_permissions(&fresh, Permissions::from_mode(0o666))?;
        std::fs::rename(&fresh, path)?;
        Ok(Self {
            listener,
            path: path.to_owned(),
            lock,
        })
    }

    pub async fn accept(&self) -> io::Result<UnixStream> {
        self.listener.accept().await.map(|(stream, _)| stream)
    }
}

impl Drop for OpenSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        // Closing is not enough while a program that is just being started still has a copy of it.
        let _ = flock(&self.lock, FlockOperation::Unlock);
    }
}

pub enum Listener {
    Socket(OpenSocket),
    Port(TcpListener),
}

impl Listener {
    pub async fn bind(at: &Listen) -> anyhow::Result<Self> {
        Ok(match at {
            Listen::Socket(path) => Self::Socket(OpenSocket::bind(path)?),
            Listen::Port(at) => Self::Port(
                TcpListener::bind(at)
                    .await
                    .with_context(|| format!("could not listen on {at}"))?,
            ),
        })
    }

    pub async fn accept(&self) -> io::Result<Stream> {
        Ok(match self {
            Self::Socket(socket) => Box::new(socket.accept().await?),
            Self::Port(listener) => Box::new(listener.accept().await?.0),
        })
    }
}

pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}
pub type Stream = Box<dyn Io>;

/// Serves the connections `accept` gives, each with its own app, until `stop`. `None` is one it turned away.
pub async fn serve<F, Fut>(accept: F, room: Room, stop: CancellationToken)
where
    F: Fn() -> Fut,
    Fut: Future<Output = io::Result<Option<(Stream, Router)>>>,
{
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            () = stop.cancelled() => break,
            Some(_) = open.join_next() => {}
            accepted = accept() => match accepted {
                Ok(Some((stream, app))) => {
                    open.spawn(connection(stream, app, room.clone(), stop.clone()));
                }
                Ok(None) => {}
                Err(e) => {
                    warn!("could not accept a connection: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
        }
    }
    while open.join_next().await.is_some() {}
}

async fn connection(stream: Stream, app: Router, room: Room, stop: CancellationToken) {
    let arrived = room.arrive();
    let seat = arrived.seat();
    let service = service_fn(|request: http::Request<Incoming>| {
        let app = app.clone();
        let mut request = request.map(Body::new);
        request.extensions_mut().insert(seat.clone());
        async move { Ok::<_, Infallible>(app.oneshot(request).await.unwrap_or_else(|e| match e {})) }
    });
    let io = Watched {
        io: Unstalled::new(stream),
        seat: seat.clone(),
    };
    let connection = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADERS_WITHIN)
        .max_header_size(MAX_HEADER_BYTES)
        .serve_connection(TokioIo::new(io), service);
    tokio::pin!(connection);
    tokio::select! {
        _ = connection.as_mut() => {}
        () = seat.hung_up() => {}
        () = stop.cancelled() => {
            connection.as_mut().graceful_shutdown();
            tokio::select! {
                _ = connection => {}
                () = seat.hung_up() => {}
                () = tokio::time::sleep(LAST_REQUESTS) => {}
            }
        }
    }
}

/// Tells the room when an answer has left. hyper only flushes the stream once nothing is left in its own buffer.
struct Watched {
    io: Unstalled<Stream>,
    seat: Seat,
}

impl AsyncRead for Watched {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Watched {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.io).poll_flush(cx))?;
        self.seat.written();
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// Tells systemd how the start went, when it asked (`Type=notify`).
pub fn tell_service_manager(state: &str) {
    let Some(address) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let send = || -> io::Result<()> {
        let socket = std::os::unix::net::UnixDatagram::unbound()?;
        #[cfg(target_os = "linux")]
        if let Some(name) = address.to_str().and_then(|a| a.strip_prefix('@')) {
            use std::os::linux::net::SocketAddrExt;
            let address = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
            return socket.send_to_addr(state.as_bytes(), &address).map(|_| ());
        }
        socket.send_to(state.as_bytes(), &address).map(|_| ())
    };
    if let Err(e) = send() {
        warn!("could not tell systemd that the front door started: {e}");
    }
}
