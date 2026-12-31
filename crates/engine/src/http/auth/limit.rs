//! How often one address may register a client.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Mutex, PoisonError};

use http::HeaderMap;

use super::public::is_public;

const WINDOW_MS: i64 = 3_600_000;
const PER_WINDOW: u32 = 30;
const MAX_TRACKED: usize = 4096;

/// Where a request is really from. A proxy or tunnel on this machine or network says so in
/// `cf-connecting-ip`; anyone else is who they connect as.
pub(super) fn address(peer: Option<IpAddr>, headers: &HeaderMap) -> Option<IpAddr> {
    let near = peer.is_none_or(|p| !is_public(p));
    let said = near
        .then(|| headers.get("cf-connecting-ip")?.to_str().ok()?.parse().ok())
        .flatten();
    let address: IpAddr = said.or(peer)?;
    // One IPv6 customer has at least a /64.
    Some(match address.to_canonical() {
        IpAddr::V6(v6) => Ipv6Addr::from_bits(v6.to_bits() & (u128::MAX << 64)).into(),
        v4 => v4,
    })
}

#[derive(Default)]
pub(super) struct PerAddress(Mutex<HashMap<IpAddr, (i64, u32)>>);

impl PerAddress {
    pub fn admit(&self, address: IpAddr, now: i64) -> bool {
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
        *count <= PER_WINDOW
    }
}
