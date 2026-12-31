//! Drives a built switchboard from the outside: its command line, HTTP, control socket and signals.
//! Nothing here comes from the engine crate. `SWITCHBOARD_BIN` names the program.

mod http;
mod mcp;
mod pairing;
mod process;
mod sandbox;
mod socket;

use std::time::{Duration, Instant};

pub use http::*;
pub use mcp::*;
pub use pairing::*;
pub use process::*;
pub use sandbox::*;
pub use socket::*;

pub const EMAIL: &str = "owner@example.com";

/// Asks again until there is an answer, and fails the test after `ms`.
pub async fn until<T>(what: &str, ms: u64, mut check: impl AsyncFnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        if let Some(value) = check().await {
            return value;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        sleep(25).await;
    }
}

pub async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

pub fn random_hex(bytes: usize) -> String {
    random(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn random(bytes: usize) -> Vec<u8> {
    use std::io::Read as _;
    let mut out = vec![0; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut out))
        .expect("/dev/urandom");
    out
}
