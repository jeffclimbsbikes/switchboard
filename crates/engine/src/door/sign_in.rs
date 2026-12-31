//! The seam to signing in. The front door never looks at tokens itself.

use std::sync::Arc;

use axum::Router;

use crate::db::Db;

pub trait SignIn: Send + Sync {
    /// `router` behind the check. A request that gets through carries an `Extension<Caller>` with the email of its
    /// person; any other is refused, in the same way whether the login is wrong or the email is not allowed.
    fn protect(&self, router: Router) -> Router;

    /// OAuth and its metadata: everything the door answers itself.
    fn routes(&self) -> Router;

    /// Ends every token, code and unfinished sign-in of this email, for good: they stay dead when the email is
    /// allowed again.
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
    /// Whether this email may sign in right now. Ask at every request.
    pub allowed: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}
