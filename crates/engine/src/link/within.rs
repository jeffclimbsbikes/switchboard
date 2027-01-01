//! How much longer whoever is asking will wait. It comes with every request and shrinks on the way down, so that
//! no machine starts something after the one above it gave up.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;

/// Kept back for the way up.
const MARGIN: Duration = Duration::from_millis(100);
/// With less than this left, nothing is passed on.
const LEAST: Duration = Duration::from_millis(50);
const MOST: Duration = Duration::from_secs(60 * 60);

tokio::task_local! {
    static DEADLINE: Instant;
}

pub fn deadline(milliseconds: u64) -> Instant {
    Instant::now() + Duration::from_millis(milliseconds).min(MOST)
}

/// Runs `work` for someone who waits until `deadline`; without one nothing is limited.
pub async fn scope<T>(deadline: Option<Instant>, work: impl Future<Output = T>) -> T {
    match deadline {
        Some(deadline) => DEADLINE.scope(deadline, work).await,
        None => work.await,
    }
}

/// The deadline of what is being done now, to hand to a new task.
pub fn current() -> Option<Instant> {
    DEADLINE.try_with(|d| *d).ok()
}

/// What may still be spent on a call further down that would take `own` otherwise. `None`: nothing, it must not
/// be passed on.
pub fn cap(own: Duration) -> Option<Duration> {
    let Some(deadline) = current() else {
        return Some(own);
    };
    let left = deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(MARGIN);
    (left >= LEAST).then(|| own.min(left))
}

/// How long is left at most, for waits that are a courtesy and may be cut to nothing.
pub fn left() -> Option<Duration> {
    current().map(|d| d.saturating_duration_since(Instant::now()))
}

pub fn gone() -> bool {
    cap(LEAST).is_none()
}
