//! `switchboard door` as it is, with a stand-in for signing in, and stand-ins for engines and for someone who
//! pretends to be one. Only for `test/door/run.sh`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::middleware::{Next, from_fn};
use axum::response::IntoResponse;
use axum::routing::any;
use clap::Parser;
use futures_util::StreamExt;
use http::StatusCode;
use switchboard::api::Caller;
use switchboard::config::DoorSocket;
use switchboard::db::Db;
use switchboard::door::accept::DoorListener;
use switchboard::door::sign_in::{SignIn, SignInSetup};
use switchboard::door::{self, DOOR_ACCOUNT, engine_socket};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
enum Rig {
    Door(door::Args),
    /// An engine for the account it runs in
    Engine {
        account: String,
    },
    /// Listens on a socket and prints how many bytes each connection sent
    Pretend {
        socket: PathBuf,
    },
}

/// `token-alex-0` is Alex's until their sign-ins were ended once, then `token-alex-1`.
struct Tokens {
    db: Db,
    allowed: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Tokens {
    fn email(db: &Db, token: &str) -> Option<String> {
        let (name, number) = token.strip_prefix("Bearer token-")?.split_once('-')?;
        let email = format!("{name}@example.com");
        let ended: i64 = db
            .lock()
            .query_row(
                "SELECT count(*) FROM ended WHERE email = ?1",
                [&email],
                |r| r.get(0),
            )
            .ok()?;
        (number.parse() == Ok(ended)).then_some(email)
    }
}

impl SignIn for Tokens {
    fn protect(&self, router: Router) -> Router {
        let (db, allowed) = (self.db.clone(), self.allowed.clone());
        router.layer(from_fn(move |mut request: Request, next: Next| {
            let token = request.headers().get("authorization");
            let email = token
                .and_then(|t| Self::email(&db, t.to_str().ok()?))
                .filter(|email| allowed(email));
            async move {
                if email.is_none() {
                    return (StatusCode::UNAUTHORIZED, "sign in first\n").into_response();
                }
                request.extensions_mut().insert(Caller {
                    email,
                    program: None,
                });
                next.run(request).await
            }
        }))
    }

    fn routes(&self) -> Router {
        Router::new()
    }

    fn end(&self, email: &str) -> anyhow::Result<()> {
        self.db
            .lock()
            .execute("INSERT INTO ended (email) VALUES (?1)", [email])?;
        Ok(())
    }
}

fn sign_in(setup: SignInSetup) -> anyhow::Result<Arc<dyn SignIn>> {
    setup
        .db
        .lock()
        .execute_batch("CREATE TABLE IF NOT EXISTS ended (email TEXT NOT NULL);")?;
    Ok(Arc::new(Tokens {
        db: setup.db,
        allowed: setup.allowed,
    }))
}

async fn engine(account: String) -> anyhow::Result<()> {
    let listener = DoorListener::bind(&DoorSocket {
        socket: engine_socket(&account),
        user: DOOR_ACCOUNT.into(),
    })?;
    let tell = move |request: Request| {
        let caller = request.extensions().get::<Caller>().cloned();
        let email = caller.and_then(|c| c.email).unwrap_or_default();
        println!("asked by {email:?}");
        let names: Vec<_> = request.headers().keys().map(|n| n.as_str()).collect();
        let text = format!(
            "engine={account} email={email} headers={}\n",
            names.join(",")
        );
        async move { text }
    };
    let ticks = || async {
        let ticks = futures_util::stream::repeat(()).then(|()| async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok::<_, std::convert::Infallible>("tick\n")
        });
        Body::from_stream(ticks)
    };
    let app = Router::new()
        .route("/dashboard/stream", any(ticks))
        .fallback(any(tell));
    listener.serve(app, CancellationToken::new()).await;
    Ok(())
}

async fn pretend(socket: PathBuf) -> anyhow::Result<()> {
    let listener = tokio::net::UnixListener::bind(&socket)?;
    println!("listening");
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut got = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut got));
        let _ = read.await;
        println!("got {} bytes", got.len());
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Rig::parse() {
        Rig::Door(args) => door::run(args, sign_in).await,
        Rig::Engine { account } => engine(account).await,
        Rig::Pretend { socket } => pretend(socket).await,
    }
}
