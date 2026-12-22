//! What this thread asked of the page and the platform — UI events, native rings, system
//! calls — for tests to read back: in a unit test neither the webview nor Telecom is there
//! to see it. And the engine's one ring slot, put back between tests.

use std::cell::RefCell;

thread_local! {
    static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn record(what: String) {
    SEEN.with(|seen| seen.borrow_mut().push(what));
}

/// Everything recorded on this thread since the last call.
pub(crate) fn take() -> Vec<String> {
    SEEN.with(|seen| seen.borrow_mut().drain(..).collect())
}

/// The ring slot shows nothing. For `test_device`, which knows when no other test uses it.
pub(crate) fn empty_ring_slot(engine: &super::Engine) {
    *engine.ring.lock().unwrap() = None;
}

/// A test's code failing under the slot's own lock, a ring of its own showing.
pub(crate) fn fail_under_the_ring_slot_s_lock(engine: &super::Engine) {
    let mut ring = engine.ring.lock().unwrap();
    *ring = Some("a ring its test never took down".into());
    panic!("deliberate: failing under the ring slot's lock");
}
