//! The connections a machine has open, and who has to make room when there are too many. The main one is a
//! stranger until its handshake is done, so the address it last came from has room of its own.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};

use tokio_util::sync::CancellationToken;

use super::keys::KeyHash;

#[derive(Debug, Clone, Copy)]
pub struct Room {
    /// Unknown connections from everywhere but the main one's address.
    pub strangers: usize,
    /// Of those, from one address, or from one /64 beyond the own network.
    pub per_address: usize,
    /// Unknown connections from the main one's address, and those it has open; counted separately.
    pub main: usize,
}

struct Slot {
    from: IpAddr,
    group: IpAddr,
    key: Option<KeyHash>,
    known: bool,
    stream: bool,
    cancel: CancellationToken,
}

pub struct Slots {
    room: Room,
    /// Where the main one last came from.
    home: Option<IpAddr>,
    open: HashMap<u64, Slot>,
    next: u64,
}

/// One household beyond the own network has a whole /64; on the own one everybody shares it.
fn group(from: IpAddr, near: bool) -> IpAddr {
    match from {
        IpAddr::V6(ip) if !near => Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64).into(),
        _ => from,
    }
}

impl Slots {
    pub fn new(room: Room, home: Option<IpAddr>) -> Self {
        Self {
            room,
            home,
            open: HashMap::new(),
            next: 0,
        }
    }

    /// Ends the oldest unknown connection among `these` when they are `most` already.
    fn make_room(&mut self, most: usize, these: impl Fn(&Slot) -> bool) {
        let unknown = self.open.iter().filter(|(_, s)| !s.known && these(s));
        let ids: Vec<u64> = unknown.map(|(id, _)| *id).collect();
        if ids.len() >= most
            && let Some(slot) = ids.iter().min().and_then(|id| self.open.remove(id))
        {
            slot.cancel.cancel();
        }
    }

    /// `near` when `from` is on the own network.
    pub fn admit(&mut self, from: IpAddr, near: bool) -> (u64, CancellationToken) {
        let (group, home) = (group(from, near), self.home);
        if home == Some(from) {
            self.make_room(self.room.main, |s| s.from == from);
        } else {
            let stranger = |s: &Slot| Some(s.from) != home;
            self.make_room(self.room.per_address, |s| stranger(s) && s.group == group);
            self.make_room(self.room.strangers, stranger);
        }
        let id = self.next;
        self.next += 1;
        let cancel = CancellationToken::new();
        let slot = Slot {
            from,
            group,
            key: None,
            known: false,
            stream: false,
            cancel: cancel.clone(),
        };
        self.open.insert(id, slot);
        (id, cancel)
    }

    /// Whose connection it turned out to be. False when it has to end: it made room for another meanwhile, or
    /// the main one has too many.
    pub fn identify(&mut self, id: u64, key: KeyHash, known: bool) -> bool {
        let open = self.open.values().filter(|s| s.known).count();
        if known && open >= self.room.main {
            return false;
        }
        let Some(slot) = self.open.get_mut(&id) else {
            return false;
        };
        slot.key = Some(key);
        slot.known = known;
        if known {
            self.home = Some(slot.from);
        }
        true
    }

    /// The connection is an event stream from now on.
    pub fn stream(&mut self, id: u64) {
        if let Some(slot) = self.open.get_mut(&id) {
            slot.stream = true;
        }
    }

    pub fn has_stream(&self, key: KeyHash) -> bool {
        self.open.values().any(|s| s.stream && s.key == Some(key))
    }

    pub fn close(&mut self, id: u64) {
        self.open.remove(&id);
    }

    pub fn end_all(&self) {
        self.open.values().for_each(|slot| slot.cancel.cancel());
    }

    /// Ends what `key` has open, but for the connection `except`, and gives back its event streams, which still
    /// have something to say.
    pub fn end(&mut self, key: KeyHash, except: Option<u64>) -> Vec<CancellationToken> {
        self.home = None;
        let mut streams = Vec::new();
        for (id, slot) in &self.open {
            if slot.key != Some(key) || Some(*id) == except {
                continue;
            }
            match slot.stream {
                true => streams.push(slot.cancel.clone()),
                false => slot.cancel.cancel(),
            }
        }
        streams
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::keys::Identity;

    const ROOM: Room = Room {
        strangers: 64,
        per_address: 16,
        main: 64,
    };

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn strangers_cannot_push_out_the_main_one_before_its_handshake_is_done() {
        for (home, near, others) in [
            ("192.0.2.7", false, "198.51.100."),
            // The same /64, as on every IPv6 network at home.
            ("2001:db8::7", true, "2001:db8::1:"),
            ("2001:db8::7", false, "2001:db8::1:"),
        ] {
            let mut slots = Slots::new(ROOM, Some(ip(home)));
            let mine: Vec<_> = (0..16).map(|_| slots.admit(ip(home), near)).collect();
            for i in 0..5_000 {
                slots.admit(ip(&format!("{others}{}", i % 200)), near);
            }
            assert!(mine.iter().all(|(_, c)| !c.is_cancelled()), "{home}");
            assert!(slots.open.len() <= 16 + 64);
        }
    }

    #[test]
    fn a_main_one_with_a_new_address_has_that_from_then_on() {
        let key = Identity::generate().unwrap().hash();
        let (old, new) = (ip("192.0.2.7"), ip("192.0.2.8"));
        let mut slots = Slots::new(ROOM, Some(old));
        let (id, _) = slots.admit(new, false);
        assert!(slots.identify(id, key, true));
        let (_, second) = slots.admit(new, false);
        for i in 0..1_000 {
            slots.admit(ip(&format!("198.51.100.{}", i % 200)), false);
        }
        assert!(!second.is_cancelled());
        slots.end(key, None);
        for i in 0..1_000 {
            slots.admit(ip(&format!("198.51.100.{}", i % 200)), false);
        }
        assert!(
            second.is_cancelled(),
            "nothing is kept free for one who left"
        );
    }

    #[test]
    fn one_address_cannot_take_all_the_room_and_the_oldest_goes_first() {
        let mut slots = Slots::new(ROOM, None);
        let (_, patient) = slots.admit(ip("192.0.2.9"), false);
        let (_, first) = slots.admit(ip("198.51.100.1"), false);
        for _ in 0..16 {
            slots.admit(ip("198.51.100.1"), false);
        }
        assert!(first.is_cancelled() && !patient.is_cancelled());

        // Far away a /64 is one household; nearby each address is one device.
        let mut slots = Slots::new(ROOM, None);
        let (_, far) = slots.admit(ip("2001:db8::1"), false);
        let (_, device) = slots.admit(ip("2001:db8:1::1"), true);
        for _ in 0..16 {
            slots.admit(ip("2001:db8::2"), false);
            slots.admit(ip("2001:db8:1::2"), true);
        }
        assert!(far.is_cancelled() && !device.is_cancelled());
    }
}
