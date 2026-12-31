//! How often one address may register a client.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Mutex, PoisonError};

use http::HeaderMap;

use super::public::is_public;

const WINDOW_MS: i64 = 3_600_000;
const PER_WINDOW: u32 = 30;
/// For everyone whose address is not known, together: behind the front door that is all of them.
const PER_WINDOW_UNKNOWN: u32 = 120;
const MAX_TRACKED: usize = 4096;

/// Where a request is really from. A proxy or tunnel on this machine or network says so in
/// `cf-connecting-ip`; anyone else is who they connect as. Without a connection address the header is
/// not believed, and there is no address.
pub(super) fn address(peer: Option<IpAddr>, headers: &HeaderMap) -> Option<IpAddr> {
    let peer = peer?;
    let said = (!is_public(peer))
        .then(|| headers.get("cf-connecting-ip")?.to_str().ok()?.parse().ok())
        .flatten();
    let address: IpAddr = said.unwrap_or(peer);
    // One IPv6 customer has at least a /64.
    Some(match address.to_canonical() {
        IpAddr::V6(v6) => Ipv6Addr::from_bits(v6.to_bits() & (u128::MAX << 64)).into(),
        v4 => v4,
    })
}

#[derive(Default)]
pub(super) struct PerAddress(Mutex<HashMap<Option<IpAddr>, (i64, u32)>>);

impl PerAddress {
    pub fn admit(&self, address: Option<IpAddr>, now: i64) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.len() >= MAX_TRACKED && !seen.contains_key(&address) {
            seen.retain(|_, (since, _)| now - *since < WINDOW_MS);
            if seen.len() >= MAX_TRACKED
                && let Some(oldest) = seen.iter().min_by_key(|(_, v)| v.0).map(|(k, _)| *k)
            {
                seen.remove(&oldest);
            }
        }
        let (since, count) = seen.entry(address).or_insert((now, 0));
        if now - *since >= WINDOW_MS {
            (*since, *count) = (now, 0);
        }
        *count = count.saturating_add(1);
        *count
            <= if address.is_some() {
                PER_WINDOW
            } else {
                PER_WINDOW_UNKNOWN
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_no_connection_address_everyone_shares_one_count_whatever_they_say() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-connecting-ip", "203.0.113.7".parse().unwrap());
        assert_eq!(address(None, &headers), None);
        let limit = PerAddress::default();
        for _ in 0..PER_WINDOW_UNKNOWN {
            assert!(limit.admit(None, 0));
        }
        assert!(!limit.admit(None, 0));
        assert!(limit.admit("203.0.113.7".parse().ok(), 0));
    }
}
