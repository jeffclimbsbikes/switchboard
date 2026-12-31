//! The engine's end: requests the front door passes on, and nobody else's.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, ensure};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use nix::unistd::User;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::room::Room;
use super::wire::{self, OpenSocket};
use super::{EMAIL_HEADER, config};
use crate::api::Caller;
use crate::config::DoorSocket;

/// The door has at most 64 for each person. More than this is a program in the engine's own account gone wrong.
const CONNECTIONS: usize = 1024;

/// Who is on the other end of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Peer {
    /// The front door: every request says which person it is from.
    Door,
    /// A program in the engine's own account, which could do everything anyway.
    Own,
}

/// The engine's socket for the front door.
pub struct DoorListener {
    socket: OpenSocket,
    door: u32,
    own: u32,
    refused: Mutex<HashSet<u32>>,
}

impl DoorListener {
    pub fn bind(door: &DoorSocket) -> anyhow::Result<Self> {
        let user = User::from_name(&door.user)
            .with_context(|| format!("could not look up the account {}", door.user))?
            .with_context(|| {
                format!(
                    "door.user: there is no account {} on this computer. An administrator makes it with \
                     `sudo switchboard door setup`.",
                    door.user
                )
            })?;
        Self::bind_for(&door.socket, user.uid.as_raw())
    }

    fn bind_for(socket: &Path, door: u32) -> anyhow::Result<Self> {
        let directory = socket.parent().is_some_and(Path::is_dir);
        ensure!(
            directory,
            "There is no directory for {}. An administrator makes it with \
             `sudo {} door people add <email> <account>`.",
            socket.display(),
            super::setup::HERE.program().display()
        );
        Ok(Self {
            socket: OpenSocket::bind(socket)?,
            door,
            own: config::own_uid(),
            refused: Mutex::default(),
        })
    }

    /// Hands every request to `app`, with a [`Caller`] in its extensions, until `stop`. `app` must not ask for a
    /// login of its own.
    pub async fn serve(self, app: Router, stop: CancellationToken) {
        let this = &self;
        let app = &app;
        wire::serve(
            || async move {
                let stream = this.socket.accept().await?;
                // Gone again already: nobody to answer.
                let Ok(peer) = stream.peer_cred() else {
                    return Ok(None);
                };
                Ok(this.admit(peer.uid()).map(|peer| {
                    let app = app
                        .clone()
                        .layer(middleware::from_fn_with_state(peer, who_asks));
                    (Box::new(stream) as wire::Stream, app)
                }))
            },
            Room::new(CONNECTIONS, 0),
            stop,
        )
        .await;
        info!("stopped listening for the front door");
    }

    fn admit(&self, uid: u32) -> Option<Peer> {
        if uid == self.door {
            return Some(Peer::Door);
        }
        if uid == self.own {
            return Some(Peer::Own);
        }
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        if refused.len() < 100 && refused.insert(uid) {
            warn!(
                "refused {} on the front door's socket (reported once)",
                config::account_of(uid)
            );
        }
        None
    }
}

async fn who_asks(State(peer): State<Peer>, mut request: Request, next: Next) -> Response {
    let Some(caller) = caller(peer, &request) else {
        return (
            StatusCode::BAD_REQUEST,
            format!("{EMAIL_HEADER} must be there once, with one email address\n"),
        )
            .into_response();
    };
    request.headers_mut().remove(EMAIL_HEADER);
    request.extensions_mut().insert(caller);
    next.run(request).await
}

fn caller(peer: Peer, request: &Request) -> Option<Caller> {
    let mut given = request.headers().get_all(EMAIL_HEADER).iter();
    let email = match (given.next(), given.next()) {
        (Some(one), None) => Some(config::email(one.to_str().ok()?)?),
        (None, _) if peer == Peer::Own => None,
        _ => return None,
    };
    Some(Caller {
        email,
        program: None,
    })
}
