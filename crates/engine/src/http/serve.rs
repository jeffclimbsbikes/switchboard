//! Running a router on connections from outside: HTTP/1.1 with limits on header size and on how long a
//! peer may dawdle, over TCP or any other stream.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Sleep;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const MAX_CONNECTIONS: usize = 512;
/// Also how long an idle connection is kept.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_HEADERS: usize = 100;
/// How long a peer may take none of an answer.
const WRITE_STALL: Duration = Duration::from_secs(60);
const DRAIN: Duration = Duration::from_secs(30);
/// What a connection with no request being worked on gets at shutdown, to finish writing.
const DRAIN_IDLE: Duration = Duration::from_secs(1);

/// Ends a connection whose peer has stopped reading.
pub(crate) struct Unstalled<I> {
    io: I,
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<I> Unstalled<I> {
    pub(crate) fn new(io: I) -> Self {
        Self { io, stalled: None }
    }

    fn watch<T>(&mut self, cx: &mut Context<'_>, poll: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if poll.is_ready() {
            self.stalled = None;
            return poll;
        }
        let sleep = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(WRITE_STALL)));
        match sleep.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::ErrorKind::TimedOut.into())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<I: AsyncRead + Unpin> AsyncRead for Unstalled<I> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for Unstalled<I> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.io).poll_write(cx, buf);
        self.watch(cx, poll)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let poll = Pin::new(&mut self.io).poll_flush(cx);
        self.watch(cx, poll)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let poll = Pin::new(&mut self.io).poll_shutdown(cx);
        self.watch(cx, poll)
    }
}

/// Serves one connection until it ends, or until the request in progress is done after `stop`. `peer` is
/// what the machine-client check reads; give `None` for anything that is not TCP.
pub async fn serve_connection<I>(
    io: I,
    app: Router,
    peer: Option<SocketAddr>,
    stop: CancellationToken,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let working = Arc::new(AtomicUsize::new(0));
    let counted = working.clone();
    let service = service_fn(move |mut request: hyper::Request<Incoming>| {
        if let Some(peer) = peer {
            request.extensions_mut().insert(ConnectInfo(peer));
        }
        let (app, working) = (app.clone(), counted.clone());
        async move {
            working.fetch_add(1, Ordering::SeqCst);
            let response = app.oneshot(request.map(Body::new)).await;
            working.fetch_sub(1, Ordering::SeqCst);
            response
        }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_buf_size(MAX_HEADER_BYTES)
        .max_headers(MAX_HEADERS)
        .serve_connection(TokioIo::new(Unstalled::new(io)), service);
    let mut connection = std::pin::pin!(connection);
    // A broken or slow peer is its own problem, not something to log.
    tokio::select! {
        _ = connection.as_mut() => {}
        () = stop.cancelled() => {
            connection.as_mut().graceful_shutdown();
            // A peer halfway through its headers would otherwise hold the shutdown up.
            if tokio::time::timeout(DRAIN_IDLE, connection.as_mut()).await.is_err()
                && working.load(Ordering::SeqCst) > 0
            {
                let _ = connection.await;
            }
        }
    }
}

/// Accepts until `stop`, then lets the requests in progress finish for a while.
pub async fn serve(listener: TcpListener, app: Router, stop: CancellationToken) {
    let room = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        let accept = async {
            let turn = room.clone().acquire_owned().await.ok()?;
            Some((turn, listener.accept().await))
        };
        tokio::select! {
            () = stop.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            next = accept => match next {
                Some((turn, Ok((stream, peer)))) => {
                    let (app, stop) = (app.clone(), stop.clone());
                    connections.spawn(async move {
                        serve_connection(stream, app, Some(peer), stop).await;
                        drop(turn);
                    });
                }
                Some((_, Err(error))) => {
                    tracing::warn!("accepting a connection failed: {error}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                None => break,
            }
        }
    }
    drop(listener);
    let _ = tokio::time::timeout(DRAIN, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
}
