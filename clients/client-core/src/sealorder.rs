//! The order envelopes were sealed in, checked as they are posted.
//!
//! A receiving ratchet opens a message only within a bounded window of its session's later
//! traffic: vodozemac keeps 5 receiving chains per session (and 40 skipped keys per chain).
//! An envelope that reaches its device after the envelopes sealed later to that device have
//! taken the receiver 5 chains further cannot be opened there — and a ratchet message names
//! no sender, so the receiver can only log "could not be decrypted". Posting a device's
//! envelopes in the order they were sealed is what prevents it; this notices when that
//! order was not kept.
//!
//! Every sealing is numbered (one sequence for all) and its sending chain noted
//! (the ratchet key, read from the sealed message). A post that goes out after envelopes
//! sealed later to the same mailbox were posted is reported through [`on_overtake`]: how
//! many went first, on how many newer chains, and whether that is past the receiver's
//! window (exact for one session; two live sessions between the same pair of devices make
//! it an upper bound). Envelopes sealed by an earlier run (the durable outbox's) are not
//! known here and are not checked.
//!
//! What may not wait for its turn asks first: a call's signals go to a device round what is
//! queued for it, and [`strands`] says whether one more of them would take a queued envelope
//! out of what its device can still open. If so it waits until that one is posted.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::Instant;

use protocol_types::Envelope;

/// Receiving chains a vodozemac session keeps: an envelope whose chain is this many turns
/// behind the newest one its device has seen is gone.
pub const RECEIVING_CHAINS: usize = 5;
/// Keys a receiving chain keeps for messages it was told of and has not seen: an envelope
/// with this many sealed after it on its chain and there before it is the last that opens.
pub const SKIPPED_KEYS: usize = 40;
/// How close to either bound [`strands`] lets a queued envelope come: signals asked about at
/// the same moment do not see each other.
const SPARE_KEYS: usize = 4;
const SPARE_CHAINS: usize = 1;

/// Envelopes sealed that are remembered, posted or not (oldest forgotten first: most are
/// posted within seconds, some again after a failed post, and some never — typing held
/// back, copies withdrawn).
const KEPT_SEALED: usize = 2048;
/// Posts remembered per stream, newest last.
const KEPT_POSTED: usize = 64;
/// Streams remembered (a stream is one sealing identity to one mailbox).
const KEPT_STREAMS: usize = 256;

type Stream = (String, String);

struct Sealed {
    stream: Stream,
    seq: u64,
    /// The sending chain, as a hash of its ratchet key.
    chain: u64,
    at: Instant,
    /// It was posted (or its post begun).
    posted: bool,
}

#[derive(Default)]
struct StreamState {
    posted: VecDeque<(u64, u64)>,
}

#[derive(Default)]
struct Book {
    /// The next sealing's number: one sequence for every stream, so forgetting streams never
    /// makes a later sealing look earlier.
    next: u64,
    sealed: HashMap<(String, String), Sealed>,
    order: VecDeque<(String, String)>,
    streams: HashMap<Stream, StreamState>,
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);
static REPORT: Mutex<Option<fn(&str)>> = Mutex::new(None);

/// Where reports go (a shell's diagnostic log). Unset: nowhere.
pub fn on_overtake(report: fn(&str)) {
    *REPORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
}

/// What went to a device before an envelope sealed ahead of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overtake {
    /// Envelopes sealed after it to the same device and posted before it.
    pub later: usize,
    /// Distinct sending chains among them, other than its own: ratchet turns the device
    /// may have taken before this one arrives.
    pub newer_chains: usize,
    /// Of them, on its own chain (they only leave its key skipped: harmless).
    pub same_chain: usize,
    /// Milliseconds since it was sealed.
    pub waited_ms: u128,
}

impl Overtake {
    /// Past the receiving chains the device keeps: it will not open there (if one session
    /// carries them all).
    pub fn past_window(&self) -> bool {
        self.newer_chains >= RECEIVING_CHAINS
    }
}

fn chain_of(ratchet_key: Option<String>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ratchet_key.hash(&mut h);
    h.finish()
}

fn key(env: &Envelope) -> (String, String) {
    (env.to.as_str().to_string(), env.msg_id.clone())
}

/// `env` was just sealed by `sender` (its identity key) on `chain`.
pub(crate) fn sealed(sender: &str, env: &Envelope, chain: Option<String>) {
    let mut book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    let book = book.get_or_insert_with(Book::default);
    let stream = (sender.to_string(), env.to.as_str().to_string());
    if !book.streams.contains_key(&stream) && book.streams.len() >= KEPT_STREAMS {
        book.streams.clear();
    }
    book.streams.entry(stream.clone()).or_default();
    let seq = book.next;
    book.next += 1;
    let k = key(env);
    if book
        .sealed
        .insert(
            k.clone(),
            Sealed {
                stream,
                seq,
                chain: chain_of(chain),
                at: Instant::now(),
                posted: false,
            },
        )
        .is_none()
    {
        book.order.push_back(k);
    }
    while book.order.len() > KEPT_SEALED {
        if let Some(old) = book.order.pop_front() {
            book.sealed.remove(&old);
        }
    }
}

/// `env` is about to be posted (a first post, or one again after it did not get in): what
/// was posted to its device ahead of it, if anything sealed after it was — reported, and
/// returned.
pub(crate) fn posting(env: &Envelope) -> Option<Overtake> {
    let found = {
        let mut book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
        let book = book.as_mut()?;
        let sealed = book.sealed.get_mut(&key(env)).map(|s| Sealed {
            stream: s.stream.clone(),
            seq: s.seq,
            chain: s.chain,
            at: s.at,
            posted: std::mem::replace(&mut s.posted, true),
        })?;
        let state = book.streams.entry(sealed.stream.clone()).or_default();
        let later: Vec<&(u64, u64)> = state
            .posted
            .iter()
            .filter(|(seq, _)| *seq > sealed.seq)
            .collect();
        let found = (!later.is_empty()).then(|| {
            let chains: HashSet<u64> = later
                .iter()
                .map(|(_, chain)| *chain)
                .filter(|chain| *chain != sealed.chain)
                .collect();
            Overtake {
                later: later.len(),
                newer_chains: chains.len(),
                same_chain: later.iter().filter(|(_, c)| *c == sealed.chain).count(),
                waited_ms: sealed.at.elapsed().as_millis(),
            }
        });
        if !state.posted.iter().any(|(seq, _)| *seq == sealed.seq) {
            state.posted.push_back((sealed.seq, sealed.chain));
        }
        while state.posted.len() > KEPT_POSTED {
            state.posted.pop_front();
        }
        found
    }?;
    let report = *REPORT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(report) = report {
        let to = env.to.as_str();
        let tag = to.get(..8).unwrap_or(to);
        report(&format!(
            "[order] an envelope to mailbox {tag}… goes out after {} sealed after it ({} on \
             newer chains: {}; {} on its own) — sealed {} ms ago{}",
            found.later,
            found.later - found.same_chain,
            found.newer_chains,
            found.same_chain,
            found.waited_ms,
            if found.past_window() {
                "; past the receiving window: it may not open there"
            } else {
                ""
            }
        ));
    }
    Some(found)
}

/// Would `env`, posted now, leave one of `waiting` — what is queued for the same mailbox, not
/// posted yet, oldest first — where its device can no longer open it? (An envelope sealed by an
/// earlier run is not known here: it is taken to be on `env`'s own chain, sealed before all
/// that is known.)
pub fn strands(env: &Envelope, waiting: &[Envelope]) -> bool {
    let book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(book) = book.as_ref() else {
        return false;
    };
    let Some(me) = book.sealed.get(&key(env)) else {
        return false;
    };
    let posted = book.streams.get(&me.stream).map(|s| &s.posted);
    let waits: HashSet<(String, String)> = waiting.iter().map(key).collect();
    // Sealed after `seq` on `chain` and before `env`, and not with the device: each takes the
    // place of a key it keeps. (Also what will never be posted: a typing signal held back.)
    let skipped_since = |seq: u64, chain: u64| {
        book.sealed
            .iter()
            .filter(|(k, s)| {
                s.stream == me.stream
                    && s.chain == chain
                    && (seq + 1..me.seq).contains(&s.seq)
                    && (waits.contains(*k) || !s.posted)
            })
            .count()
    };
    let newer_chains = |seq: Option<u64>, chain: Option<u64>| {
        let mut newer: HashSet<u64> = posted
            .into_iter()
            .flatten()
            .filter(|(at, _)| seq.is_none_or(|seq| *at > seq))
            .map(|(_, c)| *c)
            .collect();
        newer.insert(me.chain);
        if let Some(own) = chain {
            newer.remove(&own);
        }
        newer.len()
    };
    let gone = |skipped: usize, newer: usize| {
        skipped + SPARE_KEYS >= SKIPPED_KEYS || newer + SPARE_CHAINS >= RECEIVING_CHAINS
    };
    let mut unknown = 0;
    for w in waiting.iter().filter(|w| w.to == env.to) {
        match book.sealed.get(&key(w)) {
            Some(s) if s.stream != me.stream || s.seq >= me.seq => {}
            Some(s) => {
                let skipped = if s.chain == me.chain {
                    skipped_since(s.seq, s.chain)
                } else {
                    0
                };
                if gone(skipped, newer_chains(Some(s.seq), Some(s.chain))) {
                    return true;
                }
            }
            None => unknown += 1,
        }
    }
    unknown > 0
        && gone(
            unknown - 1 + skipped_since(0, me.chain),
            newer_chains(None, None),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(to_byte: u8, id: &str) -> Envelope {
        Envelope {
            to: protocol_types::IdentityHash::from_hex(&format!("{to_byte:02x}").repeat(32))
                .unwrap(),
            ciphertext: String::new(),
            kind: protocol_types::PayloadKind::Message,
            msg_id: id.into(),
            expires_at: None,
            wake: protocol_types::WakeClass::None,
            raw_identifier: None,
        }
    }

    #[test]
    fn a_post_after_later_sealed_ones_to_its_device_is_noticed() {
        let me = format!("sealorder-test-{}", std::process::id());
        let (a, b, c, other) = (
            env(0xa1, "so-a"),
            env(0xa1, "so-b"),
            env(0xa1, "so-c"),
            env(0xa2, "so-x"),
        );
        sealed(&me, &a, Some("k1".into()));
        sealed(&me, &other, Some("k1".into()));
        sealed(&me, &b, Some("k2".into()));
        sealed(&me, &c, Some("k3".into()));
        // In order to the other device; b and c overtake a on theirs.
        assert_eq!(posting(&other), None);
        assert_eq!(posting(&b), None);
        assert_eq!(posting(&c), None);
        let late = posting(&a).expect("a went after b and c");
        assert_eq!((late.later, late.newer_chains, late.same_chain), (2, 2, 0));
        assert!(!late.past_window());
        // Posted again (its first post did not get in): still after them.
        assert_eq!(posting(&a).map(|o| o.later), Some(2));
        // Not known (sealed by another run): not checked.
        assert_eq!(posting(&env(0xa1, "so-unknown")), None);
    }

    /// Why the order matters, on real sessions between two devices of one account: a copy
    /// held back while its session turned underneath it — each device answering the other
    /// as read receipts do — opens after four newer chains reached its device first, and not
    /// after five. Posted in order it opens either way. The check above predicts which.
    #[test]
    fn a_copy_overtaken_by_five_turns_of_its_session_does_not_open() {
        use crate::wire::ChatPayload;
        let device = |name: &str| {
            crypto_core::create_account_with_username(name, "Test-Password-123!")
                .unwrap()
                .0
        };
        let frame =
            |env: &Envelope| serde_json::json!({ "type": "message", "envelope": env }).to_string();
        let opens = |account: &mut crypto_core::Account, env: &Envelope| match crate::decode_frame(
            &frame(env),
            account,
        ) {
            crate::Decoded::Event { .. } => true,
            crate::Decoded::Ignore { dropped, .. } => {
                assert_eq!(
                    dropped.map(|d| d.why),
                    Some(crate::DropReason::NoSession),
                    "fails as on the rig"
                );
                false
            }
            other => panic!("{other:?}"),
        };
        let seen = |id: &str| ChatPayload::SelfSeen {
            peer_key: String::new(),
            ids: vec![id.into()],
        };
        let (to_carol, to_maya) = ("c1".repeat(32), "a1".repeat(32));
        for (newer, in_order) in [(4, false), (5, false), (5, true)] {
            let (mut maya, mut carol) = (device("maya"), device("maya"));
            let maya_key = maya.ratchet_ref().identity_key();
            let bundle = carol.ratchet().create_bundle();
            maya.ratchet().establish_outbound(&bundle).unwrap();
            let carol_key = carol.ratchet_ref().identity_key();
            let seal = |from: &mut crypto_core::Account, to: &str, key: &str, id: &str| {
                crate::seal_payload_to(from, to, key, &seen(id), &format!("{id}-{newer}")).unwrap()
            };
            // The session opens; carol answers, so maya's next sealing starts a chain.
            let hello = seal(&mut maya, &to_carol, &carol_key, "hello");
            assert!(opens(&mut carol, &hello));
            let back = seal(&mut carol, &to_maya, &maya_key, "back");
            assert!(opens(&mut maya, &back));
            // The copy is sealed and held (the outbox's jitter)…
            let copy = seal(&mut maya, &to_carol, &carol_key, "copy");
            if in_order {
                assert_eq!(posting(&copy), None);
                assert!(opens(&mut carol, &copy), "in order it opens");
            }
            // …while receipts go both ways: one on the copy's own chain, then `newer` turns.
            let mut overtaking = vec![seal(&mut maya, &to_carol, &carol_key, "r0")];
            for turn in 0..newer {
                assert!(opens(&mut carol, overtaking.last().unwrap()));
                let answer = seal(&mut carol, &to_maya, &maya_key, &format!("a{turn}"));
                assert!(opens(&mut maya, &answer));
                overtaking.push(seal(&mut maya, &to_carol, &carol_key, &format!("r{turn}x")));
            }
            assert!(opens(&mut carol, overtaking.last().unwrap()));
            for env in &overtaking {
                posting(env);
            }
            if in_order {
                continue;
            }
            let late = posting(&copy).expect("it went after them");
            assert_eq!(late.newer_chains, newer);
            let opened = opens(&mut carol, &copy);
            assert_eq!(
                opened,
                newer < RECEIVING_CHAINS,
                "after {newer} newer chains"
            );
            assert_eq!(late.past_window(), !opened, "the check predicts it");
        }
    }

    /// Whatever [`strands`] lets by leaves everything queued openable, on a real session; and it
    /// refuses before that is over, not long before.
    #[test]
    fn what_may_go_first_leaves_the_queue_openable() {
        use crate::wire::ChatPayload;
        let device = || {
            crypto_core::create_account_with_username("maya", "Test-Password-123!")
                .unwrap()
                .0
        };
        let opens = |account: &mut crypto_core::Account, env: &Envelope| {
            let frame = serde_json::json!({ "type": "message", "envelope": env }).to_string();
            matches!(
                crate::decode_frame(&frame, account),
                crate::Decoded::Event { .. }
            )
        };
        let mut let_by = 0;
        for queued in [1, 20, 34, 35, 36, 37, 39, 40, 41, 60] {
            let (mut maya, mut carol) = (device(), device());
            maya.ratchet()
                .establish_outbound(&carol.ratchet().create_bundle())
                .unwrap();
            let key = carol.ratchet_ref().identity_key();
            let to = "c4".repeat(32);
            let mut seal = |id: String| {
                let payload = ChatPayload::Typing { typing: true };
                crate::seal_payload_to(&mut maya, &to, &key, &payload, &id).unwrap()
            };
            assert!(opens(&mut carol, &seal(format!("so-first-{queued}"))));
            let waiting: Vec<_> = (0..queued)
                .map(|i| seal(format!("so-wait-{queued}-{i}")))
                .collect();
            let signal = seal(format!("so-signal-{queued}"));
            // As many of the queue first as it takes.
            let first = (0..queued)
                .find(|n| !strands(&signal, &waiting[*n..]))
                .unwrap();
            for env in &waiting[..first] {
                posting(env);
                assert!(opens(&mut carol, env));
            }
            assert!(!strands(&signal, &waiting[first..]));
            posting(&signal);
            assert!(opens(&mut carol, &signal));
            for env in &waiting[first..] {
                assert!(opens(&mut carol, env), "of {queued}, {first} went first");
            }
            let_by = let_by.max(queued - first);
            assert_eq!(
                first == 0,
                queued < SKIPPED_KEYS - SPARE_KEYS + 1,
                "{queued}"
            );
        }
        assert_eq!(let_by, SKIPPED_KEYS - SPARE_KEYS);
        // Sealed by an earlier run, as far as anyone here knows.
        let me = format!("sealorder-strands-{}", std::process::id());
        let signal = env(0xd1, "st-signal");
        sealed(&me, &signal, Some("k".into()));
        let old = |n: usize| -> Vec<Envelope> {
            (0..n).map(|i| env(0xd1, &format!("st-old-{i}"))).collect()
        };
        assert!(!strands(&signal, &old(30)));
        assert!(strands(&signal, &old(45)));
        // Queued for another device, or sealed after it: neither here nor there.
        let later: Vec<_> = (0..45)
            .map(|i| env(0xd1, &format!("st-late-{i}")))
            .collect();
        for e in &later {
            sealed(&me, e, Some("k".into()));
        }
        assert!(!strands(&signal, &later));
        assert!(!strands(&env(0xd2, "st-other"), &old(45)), "not known");
    }

    /// Signals that each go round a queued copy on a newer chain: the last that may is refused
    /// before the copy is lost to it.
    #[test]
    fn newer_chains_count_against_what_waits() {
        let me = format!("sealorder-chains-{}", std::process::id());
        let copy = env(0xd3, "nc-copy");
        sealed(&me, &copy, Some("c0".into()));
        let waiting = [copy.clone()];
        for turn in 1.. {
            let signal = env(0xd3, &format!("nc-{turn}"));
            sealed(&me, &signal, Some(format!("c{turn}")));
            if strands(&signal, &waiting) {
                assert_eq!(turn, RECEIVING_CHAINS - SPARE_CHAINS);
                break;
            }
            posting(&signal);
        }
        assert!(!posting(&copy).unwrap().past_window());
    }

    #[test]
    fn five_newer_chains_are_past_the_window() {
        let me = format!("sealorder-window-{}", std::process::id());
        let first = env(0xb1, "sw-0");
        sealed(&me, &first, Some("c0".into()));
        let rest: Vec<Envelope> = (1..=RECEIVING_CHAINS)
            .map(|i| env(0xb1, &format!("sw-{i}")))
            .collect();
        for (i, e) in rest.iter().enumerate() {
            sealed(&me, e, Some(format!("c{}", i + 1)));
        }
        for e in &rest {
            assert_eq!(posting(e), None);
        }
        assert!(posting(&first).unwrap().past_window());
    }
}
