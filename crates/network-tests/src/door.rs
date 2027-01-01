//! `switchboard door serve` with one thing changed: the keys that Cloudflare Access assertions are checked
//! against come from a file. The door, the OAuth server and the check of each assertion are the engine's own;
//! a test cannot stand in for `<team>.cloudflareaccess.com`, whose certificate the engine rightly insists on.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use switchboard::config::Auth;
use switchboard::db::Db;
use switchboard::door::{self, sign_in};
use switchboard::fetch::{Fetch, FetchError, Request, Response};
use switchboard::http::auth;

struct Keys(PathBuf);

#[async_trait]
impl Fetch for Keys {
    async fn fetch(&self, _: Request) -> Result<Response, FetchError> {
        let body = std::fs::read(&self.0).map_err(|_| FetchError::BadRequest)?;
        Ok(Response {
            status: Default::default(),
            headers: Default::default(),
            body: body.into(),
        })
    }
}

struct SignIn {
    auth: auth::SignIn,
    db: Db,
}

impl sign_in::SignIn for SignIn {
    fn protect(&self, router: Router) -> Router {
        self.auth.protect(router)
    }

    fn routes(&self) -> Router {
        self.auth.routes()
    }

    fn end(&self, email: &str) -> anyhow::Result<()> {
        auth::revoke_email(&self.db, email)?;
        Ok(())
    }
}

pub async fn run(config: PathBuf, keys: PathBuf) -> anyhow::Result<()> {
    let args = door::Args {
        command: door::Command::Serve { config },
    };
    door::run(args, move |setup| {
        let keys: Arc<dyn Fetch> = Arc::new(Keys(keys));
        let auth = auth::SignIn::new(auth::Options {
            db: setup.db.clone(),
            public_url: Some(setup.public_url),
            login: Auth::CloudflareAccess {
                team: setup.team,
                aud: setup.aud,
                allow: Vec::new(),
            },
            allowed: setup.allowed,
            machine_clients: BTreeMap::new(),
            outside: auth::Outside {
                keys: keys.clone(),
                clients: keys,
                clock: auth::system_clock(),
            },
        })?;
        Ok(Arc::new(SignIn { auth, db: setup.db }) as Arc<dyn sign_in::SignIn>)
    })
    .await
}
