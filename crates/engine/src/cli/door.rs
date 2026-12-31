//! `switchboard door`: the front door with the engine's own way of signing in.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use clap::Parser;

use crate::config::Auth;
use crate::db::Db;
use crate::door::{self, sign_in};
use crate::http::auth;

#[derive(Parser)]
#[command(name = "switchboard door", disable_version_flag = true)]
struct Cli {
    #[command(flatten)]
    args: door::Args,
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

fn sign_in(setup: sign_in::SignInSetup) -> anyhow::Result<Arc<dyn sign_in::SignIn>> {
    let auth = auth::SignIn::new(auth::Options {
        db: setup.db.clone(),
        public_url: Some(setup.public_url),
        login: Auth::CloudflareAccess {
            team: setup.team,
            aud: setup.aud,
            // Who may come in is `allowed`, which follows the list of people.
            allow: Vec::new(),
        },
        allowed: setup.allowed,
        machine_clients: BTreeMap::new(),
        outside: auth::Outside::real()?,
    })?;
    Ok(Arc::new(SignIn { auth, db: setup.db }))
}

/// `args` is everything after `door`, as typed. The result is the exit status.
pub async fn run(args: Vec<String>) -> anyhow::Result<u8> {
    let typed = std::iter::once("switchboard door".to_owned()).chain(args);
    let cli = match Cli::try_parse_from(typed) {
        Ok(cli) => cli,
        Err(error) => {
            error.print()?;
            return Ok(u8::try_from(error.exit_code()).unwrap_or(2));
        }
    };
    door::run(cli.args, sign_in).await?;
    Ok(0)
}
