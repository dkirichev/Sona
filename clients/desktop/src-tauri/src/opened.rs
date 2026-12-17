//! Message ids this device opened lately.
//!
//! A sealed message opens once: its keys are spent by the opening. A second copy of one is a
//! repeat — a sender's retry that reached the relay after the first copy had been delivered
//! and taken (the relay keeps one copy only while it holds it): a post written into a
//! connection that died with the network still goes out when the network comes back, beside
//! the attempt that got through. That copy fails to open like a message from a desynced
//! session, and must not be reported as one ("a message arrived that could not be
//! decrypted… reset secure session") — the session is fine, and resetting it would break it.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;

/// How many ids are remembered (oldest forgotten first). Repeats arrive within seconds to
/// minutes of the first copy.
const KEPT: usize = 2048;

struct Opened {
    order: VecDeque<String>,
    ids: HashSet<String>,
}

fn opened() -> &'static Mutex<Opened> {
    static OPENED: std::sync::OnceLock<Mutex<Opened>> = std::sync::OnceLock::new();
    OPENED.get_or_init(|| {
        Mutex::new(Opened {
            order: VecDeque::new(),
            ids: HashSet::new(),
        })
    })
}

/// A message with this id was opened.
pub(crate) fn note(id: &str) {
    let mut o = opened()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !o.ids.insert(id.to_string()) {
        return;
    }
    o.order.push_back(id.to_string());
    if o.order.len() > KEPT {
        if let Some(old) = o.order.pop_front() {
            o.ids.remove(&old);
        }
    }
}

/// Was a message with this id opened here lately?
pub(crate) fn seen(id: &str) -> bool {
    opened()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ids
        .contains(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeat_is_known_and_the_oldest_are_forgotten() {
        let first = format!("opened-test-{}", std::process::id());
        assert!(!seen(&first));
        note(&first);
        assert!(seen(&first));
        for k in 0..KEPT {
            note(&format!("opened-test-filler-{k}"));
        }
        assert!(!seen(&first), "kept past its bound");
    }
}
