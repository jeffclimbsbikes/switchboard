//! How often something may happen: a number of times at once, then one more after every pause.

use std::time::{Duration, Instant};

pub struct Pace {
    most: f64,
    every: Duration,
    left: f64,
    at: Instant,
}

impl Pace {
    pub fn new(most: u32, every: Duration) -> Self {
        Self {
            most: most.into(),
            every,
            left: most.into(),
            at: Instant::now(),
        }
    }

    pub fn take(&mut self) -> bool {
        let now = Instant::now();
        let gained = now.duration_since(self.at).as_secs_f64() / self.every.as_secs_f64();
        self.left = (self.left + gained).min(self.most);
        self.at = now;
        let ok = self.left >= 1.0;
        if ok {
            self.left -= 1.0;
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_then_one_at_a_time() {
        let mut pace = Pace::new(3, Duration::from_secs(3600));
        assert_eq!(
            [0; 5].map(|_| pace.take()),
            [true, true, true, false, false]
        );
        pace.at -= Duration::from_secs(3600);
        assert_eq!([0; 2].map(|_| pace.take()), [true, false]);
        pace.at -= Duration::from_secs(3600 * 100);
        assert_eq!([0; 4].map(|_| pace.take()), [true, true, true, false]);
    }
}
