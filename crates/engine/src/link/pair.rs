//! The code, the proofs made from it, and what a machine remembers while someone pairs with it.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use jiff::Timestamp;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::keys::KeyHash;
use super::pace::Pace;
use super::wire::{Decision, Introduction, PairAnswer, PairProof};

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 12;
const TRIES: u16 = 1_000;
/// Tries at once, and the pause after which one more is free again: 30 a minute.
const TRIES_AT_ONCE: u32 = 30;
const TRY_EVERY: Duration = Duration::from_secs(2);
/// An address that has not tried for this long may always try, so that a flood from elsewhere keeps nobody out.
const OWN_TURN: Duration = Duration::from_secs(10);

pub fn random<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut out = [0; N];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| anyhow::anyhow!("the system gave no random numbers"))?;
    Ok(out)
}

/// 60 random bits a person can read out. No `Debug`, so that it cannot end up in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct Code([u8; CODE_LEN]);

impl Code {
    pub fn random() -> anyhow::Result<Self> {
        Ok(Self(
            random::<CODE_LEN>()?.map(|b| ALPHABET[usize::from(b & 31)]),
        ))
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut out = [0; CODE_LEN];
        let mut length = 0;
        for c in text.chars().filter(|c| *c != '-' && !c.is_whitespace()) {
            let c = match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            let byte = u8::try_from(c).ok().filter(|b| ALPHABET.contains(b))?;
            *out.get_mut(length)? = byte;
            length += 1;
        }
        (length == CODE_LEN).then_some(Self(out))
    }

    /// K, padded with zeros to a whole block as HMAC does itself with a shorter key.
    fn key(&self) -> [u8; 64] {
        let mut key = [0; 64];
        Hkdf::<Sha256>::new(Some(b"switchboard link v1"), &self.0)
            .expand(b"pair", &mut key[..32])
            .expect("32 bytes are a valid length for HKDF-SHA256");
        key
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, byte) in self.0.iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                f.write_str("-")?;
            }
            write!(f, "{}", char::from(*byte))?;
        }
        Ok(())
    }
}

/// What both proofs are about. Each side puts in its own key and the one it saw in the handshake.
pub struct Transcript {
    pub main: KeyHash,
    pub machine: KeyHash,
    pub nonce: [u8; 32],
}

impl Transcript {
    fn mac(&self, code: &Code, side: &str, name: &str) -> [u8; 32] {
        let mut context = Sha256::new();
        for part in [self.main.as_bytes(), self.machine.as_bytes(), &self.nonce] {
            context.update((part.len() as u64).to_be_bytes());
            context.update(part);
        }
        let mut mac = <Hmac<Sha256> as KeyInit>::new(&code.key().into());
        mac.update(side.as_bytes());
        mac.update(&context.finalize());
        mac.update(name.as_bytes());
        mac.finalize().into_bytes().into()
    }

    pub fn main_proof(&self, code: &Code) -> [u8; 32] {
        self.mac(code, "main", "")
    }

    pub fn machine_proof(&self, code: &Code, name: &str) -> [u8; 32] {
        self.mac(code, "machine", name)
    }
}

pub fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.ct_eq(b).into()
}

pub fn encode(bytes: &[u8; 32]) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

pub fn decode(text: &str) -> Option<[u8; 32]> {
    BASE64_URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()
}

/// A moment that has passed when either clock says so: the steady one stands still while a laptop sleeps.
#[derive(Clone, Copy)]
pub struct Deadline {
    steady: Instant,
    pub wall: Timestamp,
}

impl Deadline {
    pub fn after(time: Duration) -> Self {
        Self {
            steady: Instant::now() + time,
            wall: Timestamp::now().checked_add(time).unwrap_or(Timestamp::MAX),
        }
    }

    pub fn passed(&self) -> bool {
        Instant::now() >= self.steady || Timestamp::now() >= self.wall
    }

    pub fn left(&self) -> Duration {
        let wall = self.wall.duration_since(Timestamp::now());
        self.steady
            .saturating_duration_since(Instant::now())
            .min(wall.try_into().unwrap_or(Duration::ZERO))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PairTimes {
    /// How long a code can be used.
    pub code: Duration,
    /// How long the main one has to say who it is after its code was right.
    pub introduce: Duration,
    /// How long a person has to answer.
    pub answer: Duration,
    /// How long the outcome can still be asked for.
    pub outcome: Duration,
}

impl Default for PairTimes {
    fn default() -> Self {
        Self {
            code: Duration::from_secs(600),
            introduce: Duration::from_secs(30),
            answer: Duration::from_secs(300),
            outcome: Duration::from_secs(30),
        }
    }
}

struct Open {
    code: Code,
    until: Deadline,
    tries: u16,
    pace: Pace,
    /// When each address last had a try. Never more than `TRIES`.
    last: HashMap<IpAddr, Instant>,
    /// Who was right and has not said yet who it is. Until then the code is theirs alone, and not spent.
    held: Option<(KeyHash, Deadline)>,
}

impl Open {
    fn may_try(&mut self, from: IpAddr) -> bool {
        let now = Instant::now();
        let waited = self
            .last
            .get(&from)
            .is_none_or(|last| now.duration_since(*last) >= OWN_TURN);
        let ok = self.pace.take() || waited;
        if ok {
            self.last.insert(from, now);
        }
        ok
    }

    fn is_held_from(&self, key: KeyHash) -> bool {
        let held = self.held.as_ref();
        held.is_some_and(|(holder, until)| *holder != key && !until.passed())
    }
}

struct Request {
    id: String,
    key: KeyHash,
    from: String,
    who: Option<Introduction>,
    decision: Decision,
    until: Deadline,
}

/// Someone who proved the code and waits for a yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asking {
    pub id: String,
    pub key: KeyHash,
    pub who: Introduction,
    pub from: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    /// No code, an expired one, a used one, or one that had too many wrong tries: all the same from outside.
    NotOpen,
    WrongCode,
    /// Not looked at: too many tries just now.
    TooFast,
}

/// One code and one request at a time. The caller keeps it under one lock, so tries cannot race.
pub struct Pairing {
    times: PairTimes,
    open: Option<Open>,
    request: Option<Request>,
}

impl Pairing {
    pub fn new(times: PairTimes) -> Self {
        Self {
            times,
            open: None,
            request: None,
        }
    }

    /// Opens a new code; the old one and whoever still waited on it are out.
    pub fn open(&mut self) -> anyhow::Result<()> {
        let code = Code::random()?;
        self.refuse_waiting();
        self.open = Some(Open {
            code,
            until: Deadline::after(self.times.code),
            tries: TRIES,
            pace: Pace::new(TRIES_AT_ONCE, TRY_EVERY),
            last: HashMap::new(),
            held: None,
        });
        Ok(())
    }

    pub fn close(&mut self) {
        self.open = None;
        self.refuse_waiting();
    }

    /// Whoever was allowed is out again: it must not hear of that yes any more.
    pub fn forget(&mut self) {
        self.request = None;
    }

    fn refuse_waiting(&mut self) {
        if let Some(r) = self.request.as_mut()
            && r.decision == Decision::Waiting
        {
            r.decision = Decision::Refused;
            r.until = Deadline::after(self.times.outcome);
        }
    }

    /// Lets time pass. True when something a person sees has changed.
    pub fn expire(&mut self) -> bool {
        let mut changed = false;
        if self.open.as_ref().is_some_and(|o| o.until.passed()) {
            self.open = None;
            changed = true;
        }
        if let Some(r) = &self.request
            && r.until.passed()
        {
            changed = true;
            if r.decision == Decision::Waiting && r.who.is_some() {
                self.refuse_waiting();
            } else {
                self.request = None;
            }
        }
        changed
    }

    /// Until something here runs out; `None` when nobody is pairing.
    pub fn next(&self) -> Option<Duration> {
        let open = self.open.as_ref().map(|o| o.until.left());
        let request = self.request.as_ref().map(|r| r.until.left());
        open.into_iter().chain(request).min()
    }

    pub fn prove(
        &mut self,
        mine: KeyHash,
        my_name: &str,
        theirs: KeyHash,
        from: IpAddr,
        proof: &PairProof,
    ) -> Result<PairAnswer, Denied> {
        self.expire();
        let open = self.open.as_mut().ok_or(Denied::NotOpen)?;
        if open.is_held_from(theirs) {
            return Err(Denied::NotOpen);
        }
        if !open.may_try(from) {
            return Err(Denied::TooFast);
        }
        let right = decode(&proof.nonce)
            .zip(decode(&proof.proof))
            .and_then(|(nonce, proof)| {
                let transcript = Transcript {
                    main: theirs,
                    machine: mine,
                    nonce,
                };
                same(&transcript.main_proof(&open.code), &proof)
                    .then(|| transcript.machine_proof(&open.code, my_name))
            });
        let Some(answer) = right else {
            open.tries -= 1;
            if open.tries == 0 {
                self.open = None;
            }
            return Err(Denied::WrongCode);
        };
        let until = Deadline::after(self.times.introduce);
        open.held = Some((theirs, until));
        let id = uuid::Uuid::new_v4().to_string();
        self.request = Some(Request {
            id: id.clone(),
            key: theirs,
            from: from.to_string(),
            who: None,
            decision: Decision::Waiting,
            until,
        });
        Ok(PairAnswer {
            id,
            name: my_name.to_owned(),
            proof: encode(&answer),
        })
    }

    fn asked(&mut self, id: &str, key: KeyHash) -> Option<&mut Request> {
        self.expire();
        self.request.as_mut().filter(|r| r.id == id && r.key == key)
    }

    /// The one who proved the code says who it is; from then on a person sees it and the code is spent. Saying the
    /// same again, when the answer was lost, changes nothing.
    pub fn introduce(&mut self, id: &str, key: KeyHash, who: Introduction) -> bool {
        let answer = self.times.answer;
        let Some(r) = self.asked(id, key) else {
            return false;
        };
        if r.who.is_some() || r.decision != Decision::Waiting {
            return r.who.as_ref() == Some(&who);
        }
        r.who = Some(who);
        r.until = Deadline::after(answer);
        self.open = None;
        true
    }

    /// The one who proved the code does without it before anyone saw the request: the code is free again.
    pub fn release(&mut self, id: &str, key: KeyHash) -> bool {
        let unseen = self.asked(id, key).is_some_and(|r| r.who.is_none());
        if unseen {
            self.request = None;
            if let Some(open) = &mut self.open {
                open.held = None;
            }
        }
        unseen
    }

    pub fn decision(&mut self, id: &str, key: KeyHash) -> Option<Decision> {
        self.asked(id, key).map(|r| r.decision)
    }

    pub fn asks(&self, key: KeyHash) -> bool {
        self.request
            .as_ref()
            .is_some_and(|r| r.key == key && !r.until.passed())
    }

    pub fn waiting(&self) -> Option<Asking> {
        let r = self.request.as_ref()?;
        if r.decision != Decision::Waiting || r.until.passed() {
            return None;
        }
        Some(Asking {
            id: r.id.clone(),
            key: r.key,
            who: r.who.clone()?,
            from: r.from.clone(),
        })
    }

    pub fn decide(&mut self, id: &str, allow: bool) {
        let outcome = Deadline::after(self.times.outcome);
        if let Some(r) = self.request.as_mut().filter(|r| r.id == id) {
            r.decision = if allow {
                Decision::Allowed
            } else {
                Decision::Refused
            };
            r.until = outcome;
        }
    }

    pub fn invitation(&self) -> Option<(&Code, Timestamp)> {
        self.open
            .as_ref()
            .filter(|o| !o.until.passed())
            .map(|o| (&o.code, o.until.wall))
    }

    /// Whether a stranger may still have something to ask here.
    pub fn active(&self) -> bool {
        self.open.is_some() || self.request.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::keys::Identity;
    use crate::link::wire::Who;

    const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 7));

    fn key() -> KeyHash {
        Identity::generate().unwrap().hash()
    }

    fn who() -> Introduction {
        Introduction {
            who: Who {
                name: "homeserver".into(),
                owner: Some("alex@example.com".into()),
                account: "alex".into(),
            },
            above: Vec::new(),
            partial: false,
        }
    }

    fn proof(code: &Code, main: KeyHash, machine: KeyHash) -> PairProof {
        let nonce = random().unwrap();
        let t = Transcript {
            main,
            machine,
            nonce,
        };
        PairProof {
            nonce: encode(&nonce),
            proof: encode(&t.main_proof(code)),
        }
    }

    fn opened() -> (Pairing, Code) {
        let mut pairing = Pairing::new(PairTimes::default());
        pairing.open().unwrap();
        let code = pairing.invitation().unwrap().0.clone();
        (pairing, code)
    }

    #[test]
    fn a_code_reads_back_however_it_is_typed() {
        let code = Code::random().unwrap();
        let shown = code.to_string();
        assert_eq!(shown.len(), 14);
        assert!(Code::parse(&shown) == Some(code.clone()));
        let sloppy = shown.to_lowercase().replace('-', " ").replace('0', "o");
        assert!(Code::parse(&sloppy.replace('1', "l")) == Some(code));
        assert!(Code::parse("0123-4567-89AB").is_some());
        for bad in [
            "",
            "0123-4567-89A",
            "0123-4567-89ABC",
            "0123-4567-89AU",
            "0123-4567-89Aé",
        ] {
            assert!(Code::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_right_code_works_for_one_and_its_owner_alone_hears_the_answer() {
        let (mut pairing, code) = opened();
        let (main, machine) = (key(), key());
        let p = proof(&code, main, machine);
        let answer = pairing.prove(machine, "mini", main, HERE, &p).unwrap();
        let other = key();
        let theirs = proof(&code, other, machine);
        assert_eq!(
            pairing.prove(machine, "mini", other, HERE, &theirs),
            Err(Denied::NotOpen)
        );
        assert!(pairing.waiting().is_none(), "nobody to show yet");
        assert!(!pairing.introduce(&answer.id, key(), who()));
        assert!(pairing.introduce(&answer.id, main, who()));
        assert!(pairing.introduce(&answer.id, main, who()), "a lost answer");
        let mut another = who();
        another.who.name = "office".into();
        assert!(!pairing.introduce(&answer.id, main, another));
        assert_eq!(
            pairing.prove(machine, "mini", main, HERE, &p),
            Err(Denied::NotOpen)
        );
        assert_eq!(pairing.waiting().unwrap().who, who());
        assert_eq!(pairing.decision(&answer.id, key()), None);
        assert_eq!(pairing.decision(&answer.id, main), Some(Decision::Waiting));
        pairing.decide(&answer.id, true);
        assert_eq!(pairing.decision(&answer.id, main), Some(Decision::Allowed));
        assert!(pairing.waiting().is_none());
    }

    #[test]
    fn a_code_is_free_again_when_its_finder_does_without_it() {
        let (mut pairing, code) = opened();
        let (main, other, machine) = (key(), key(), key());
        let prove = |pairing: &mut Pairing, who| {
            let p = proof(&code, who, machine);
            pairing.prove(machine, "mini", who, HERE, &p)
        };
        let lost = prove(&mut pairing, main).unwrap();
        // The answer was lost, so it asks again.
        let answer = prove(&mut pairing, main).unwrap();
        assert!(!pairing.introduce(&lost.id, main, who()));
        assert!(!pairing.release(&answer.id, other));
        assert!(pairing.release(&answer.id, main));
        assert!(pairing.invitation().is_some());
        let answer = prove(&mut pairing, other).unwrap();
        pairing.introduce(&answer.id, other, who());
        assert!(!pairing.release(&answer.id, other), "a person sees it now");
        assert!(pairing.waiting().is_some());
    }

    #[test]
    fn a_proof_holds_only_between_the_two_keys_it_names() {
        let (mut pairing, code) = opened();
        let (main, machine, middle) = (key(), key(), key());
        let seen_by_the_middle = proof(&code, main, middle);
        for from in [middle, main] {
            assert_eq!(
                pairing.prove(machine, "mini", from, HERE, &seen_by_the_middle),
                Err(Denied::WrongCode)
            );
        }
        let stolen = proof(&code, main, machine);
        assert_eq!(
            pairing.prove(machine, "mini", middle, HERE, &stolen),
            Err(Denied::WrongCode)
        );
        assert!(pairing.prove(machine, "mini", main, HERE, &stolen).is_ok());
    }

    /// Malformed ones count like wrong ones.
    fn wrong(main: KeyHash, machine: KeyHash) -> [PairProof; 2] {
        let junk = PairProof {
            nonce: "?".into(),
            proof: String::new(),
        };
        [
            proof(&Code::parse("0000-0000-0000").unwrap(), main, machine),
            junk,
        ]
    }

    #[test]
    fn a_flood_of_wrong_codes_keeps_the_right_one_neither_out_nor_waiting() {
        let (mut pairing, code) = opened();
        let (main, machine) = (key(), key());
        let wrong = wrong(main, machine);
        let flood: IpAddr = "198.51.100.1".parse().unwrap();
        let mut looked_at = 0;
        for i in 0..5_000 {
            match pairing.prove(machine, "mini", main, flood, &wrong[i % 2]) {
                Err(Denied::WrongCode) => looked_at += 1,
                other => assert_eq!(other, Err(Denied::TooFast)),
            }
        }
        assert!((30..100).contains(&looked_at), "{looked_at} in no time");
        let right = proof(&code, main, machine);
        assert!(pairing.prove(machine, "mini", main, HERE, &right).is_ok());
    }

    #[test]
    fn a_thousand_wrong_tries_end_a_code() {
        let (mut pairing, code) = opened();
        let (main, machine) = (key(), key());
        let wrong = wrong(main, machine);
        for i in 0..1_000_u32 {
            let from = IpAddr::V4((0xc633_0000 + i).into());
            assert!(pairing.invitation().is_some());
            let denied = pairing.prove(machine, "mini", main, from, &wrong[i as usize % 2]);
            assert_eq!(denied, Err(Denied::WrongCode));
        }
        let right = proof(&code, main, machine);
        assert_eq!(
            pairing.prove(machine, "mini", main, HERE, &right),
            Err(Denied::NotOpen)
        );
    }

    #[test]
    fn a_new_code_ends_the_old_one_and_its_request() {
        let (mut pairing, old) = opened();
        let (main, machine) = (key(), key());
        let p = proof(&old, main, machine);
        let answer = pairing.prove(machine, "mini", main, HERE, &p).unwrap();
        pairing.introduce(&answer.id, main, who());
        pairing.open().unwrap();
        assert!(pairing.waiting().is_none());
        assert_eq!(pairing.decision(&answer.id, main), Some(Decision::Refused));
        let again = proof(&old, main, machine);
        assert_eq!(
            pairing.prove(machine, "mini", main, HERE, &again),
            Err(Denied::WrongCode)
        );
    }

    #[test]
    fn the_machine_proof_covers_its_name() {
        let code = Code::random().unwrap();
        let t = Transcript {
            main: key(),
            machine: key(),
            nonce: random().unwrap(),
        };
        assert!(!same(
            &t.machine_proof(&code, "mini"),
            &t.machine_proof(&code, "maxi")
        ));
        assert!(!same(&t.machine_proof(&code, ""), &t.main_proof(&code)));
    }
}
