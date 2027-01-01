//! Timestamps as the database and every API write them: UTC, milliseconds, `Z`.

use jiff::{Timestamp, Unit};

pub fn iso(at: Timestamp) -> String {
    let at = at.round(Unit::Millisecond).unwrap_or(at);
    format!("{at:.3}")
}

pub fn now() -> String {
    iso(Timestamp::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_three_decimals_and_z() {
        let at: Timestamp = "2026-12-31T10:20:30Z".parse().unwrap();
        assert_eq!(iso(at), "2026-12-31T10:20:30.000Z");
    }
}
