//! The seam to signing in. The front door asks who a request is from and never looks at tokens itself.

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::response::Response;
use http::request::Parts;

use crate::db::Db;

/// What a request is for, which decides how someone proves who they are and how a refusal looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// `/mcp`, with a bearer token.
    Mcp,
    /// `/dashboard`, with the login of the browser.
    Dashboard,
}

#[async_trait]
pub trait SignIn: Send + Sync {
    /// The email of whoever sent this, or `None` when the token or login is missing or wrong. It need not be on
    /// the list of people: the door looks it up afterwards.
    async fn identify(&self, request: &Parts, way: Way) -> Option<String>;

    /// The answer to a request without a valid login. Also used for an email that is not listed, so it must not
    /// depend on anything but the request.
    fn refuse(&self, request: &Parts, way: Way) -> Response;

    /// OAuth and its metadata: everything the door answers itself.
    fn routes(&self) -> Router;

    /// Ends every token, code and unfinished sign-in of this email, for good: they stay dead when the email is
    /// listed again.
    fn end(&self, email: &str) -> anyhow::Result<()>;
}

/// What signing in needs from the door.
pub struct SignInSetup {
    /// Without a slash at the end.
    pub public_url: String,
    /// Cloudflare Access.
    pub team: String,
    pub aud: String,
    /// The door's own database.
    pub db: Db,
    /// Whether this email may sign in right now. Ask again each time.
    pub allowed: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}
