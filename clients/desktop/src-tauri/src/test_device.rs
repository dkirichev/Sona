//! The device state a unit test cannot scope to itself.
//!
//! Two pieces of state belong to the device rather than to a session, so every test in the
//! process shares them:
//!
//! * the engine's one ring slot (`Engine::ring`, read by `ring_active`), which a ring
//!   presentation sets and a terminal for the same id clears;
//! * the test keyguard (`notifier::keyguard`), which the answer gate reads.
//!
//! Two tests that touch either at once read each other's writes. That is how a locked ring
//! posted by one test was replaced by another test's incoming group ring, and the terminal
//! that should have cleared it was refused as a stale handle: the test failed or passed
//! depending on which other tests the scheduler happened to run beside it.
//!
//! So a test that touches that state holds the device for its whole body, in one of two
//! ways:
//!
//! * [`share`]: it presents and ends rings under its **own** handles and nothing else. Such
//!   tests overwrite the slot but never read it, so they cannot disturb each other, only a
//!   test that reads it — and they run side by side.
//! * [`take`] / [`take_blocking`]: anything else — reading the slot, the locked ring's id
//!   (one id for every test), the keyguard. Such a test runs alone.
//!
//! The calls that touch the state check what the test's own thread holds, so a new test
//! that forgets fails every time, with the reason, rather than once in a while somewhere
//! else.
//!
//! A test's own thread, and the tasks it started on the engine's runtime (`Engine::spawn`,
//! see [`inherited`]): a ring that runs out is taken down by the timer the offer's handler
//! left there. Without that, such a test passed only while another test's ring happened to
//! have replaced its own in the slot, and failed when it ran alone.
//!
//! A test that fails fails alone. Its hold goes with it (no lock here poisons, the ring
//! slot's included: [`RingSlot`]), its tasks still running hold nothing from then on, and
//! what it left behind — a ring in the slot, the keyguard on — is put right for the next
//! test that reads it, as that one takes the device.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll};
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// A test's hold, as its own thread and the tasks it started know it.
#[derive(Clone)]
struct Hold {
    alone: bool,
    /// Cleared when the test lets go: a task that outlives its test holds nothing.
    held: Arc<AtomicBool>,
}

thread_local! {
    static HELD: RefCell<Option<Hold>> = const { RefCell::new(None) };
}

/// What this thread holds now: `Some(alone)`, or `None` for nothing.
fn holding() -> Option<bool> {
    HELD.with_borrow(|h| h.as_ref().filter(|h| h.held.load(SeqCst)).map(|h| h.alone))
}

/// `fut`, polled with the hold of the thread that starts it, for as long as that test keeps it.
pub(crate) fn inherited<F: Future>(fut: F) -> Inherited<F> {
    Inherited {
        fut: Box::pin(fut),
        hold: HELD.with_borrow(Clone::clone),
    }
}

pub(crate) struct Inherited<F> {
    fut: Pin<Box<F>>,
    hold: Option<Hold>,
}

/// Puts back what the thread held, also when a poll panics.
struct PutBack(Option<Hold>);

impl Drop for PutBack {
    fn drop(&mut self) {
        HELD.set(self.0.take());
    }
}

impl<F: Future> Future for Inherited<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let _back = PutBack(HELD.replace(self.hold.clone()));
        self.fut.as_mut().poll(cx)
    }
}

/// The engine's ring slot in the unit tests: a `Mutex` whose lock is never refused. Poisoned
/// by one failing test, it once failed thirty-two others, each on an `unwrap` of its own.
pub(crate) struct RingSlot(Mutex<Option<String>>);

impl RingSlot {
    pub(crate) const fn new(ring: Option<String>) -> RingSlot {
        RingSlot(Mutex::new(ring))
    }

    /// A `Result`, for the engine's code to read as it does with the product's `Mutex`.
    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, Option<String>>, std::convert::Infallible> {
        Ok(self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

fn device() -> &'static RwLock<()> {
    static DEVICE: OnceLock<RwLock<()>> = OnceLock::new();
    DEVICE.get_or_init(RwLock::default)
}

/// This thread's hold on the device state, until it is dropped. A tokio lock because it
/// does not poison: one failing test must not fail every test that waits behind it.
pub(crate) struct Held {
    held: Arc<AtomicBool>,
    _shared: Option<RwLockReadGuard<'static, ()>>,
    _alone: Option<RwLockWriteGuard<'static, ()>>,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.held.store(false, SeqCst);
        HELD.set(None);
    }
}

fn held(
    shared: Option<RwLockReadGuard<'static, ()>>,
    alone: Option<RwLockWriteGuard<'static, ()>>,
) -> Held {
    let held = Arc::new(AtomicBool::new(true));
    HELD.set(Some(Hold {
        alone: alone.is_some(),
        held: held.clone(),
    }));
    if alone.is_some() {
        // As a device starts, whatever a test that failed before this one left.
        crate::engine::observed::empty_ring_slot(crate::eng());
        crate::notifier::keyguard::set(false);
    }
    Held {
        held,
        _shared: shared,
        _alone: alone,
    }
}

/// For a `#[tokio::test]` that rings only under its own handles: its body, and every task
/// it spawns, run on the test's thread.
pub(crate) async fn share() -> Held {
    let guard = device().read().await;
    held(Some(guard), None)
}

/// For a `#[tokio::test]` that reads the device state or uses an id every test shares.
pub(crate) async fn take() -> Held {
    let guard = device().write().await;
    held(None, Some(guard))
}

/// [`take`] for a plain `#[test]`.
pub(crate) fn take_blocking() -> Held {
    let guard = device().blocking_write();
    held(None, Some(guard))
}

/// Panics unless this thread holds the device, shared or alone: it is ringing under a
/// handle of its own.
pub(crate) fn check_own(what: &str) {
    assert!(
        holding().is_some(),
        "{what} touches device state every test shares: hold `test_device::share()` (own \
         ring handles only) or `test_device::take()` for the whole test"
    );
}

/// Panics unless this thread holds the device alone.
pub(crate) fn check(what: &str) {
    assert!(
        holding() == Some(true),
        "{what} touches device state every test shares: hold `test_device::take()` for the \
         whole test"
    );
}

/// Before `ring_id` is taken down: [`check`] for the locked ring, [`check_own`] for the one
/// `slot` shows; a ring that is neither is nobody's to disturb. Asked before the slot is
/// locked for the change: a test fails outside the engine's lock.
pub(crate) fn check_taking_down(ring_id: &str, slot: &RingSlot) {
    let showing = slot.lock().unwrap().as_deref() == Some(ring_id);
    if ring_id == crate::notifier::LOCKED_CALL_RING {
        check("taking the locked ring down");
    } else if showing {
        check_own("taking down the ring that is showing");
    }
}

/// What a test holds, the tasks it starts on the engine's runtime hold too — and what those
/// start — until the test lets go; a thread that polls one of them keeps what it had.
#[tokio::test]
async fn a_tests_tasks_hold_what_it_holds_and_no_longer() {
    use crate::eng;
    assert_eq!(eng().spawn(async { holding() }).await.unwrap(), None);
    let device = share().await;
    let nested = eng().spawn(async { (holding(), eng().spawn(async { holding() })) });
    let (outer, inner) = nested.await.unwrap();
    assert_eq!((outer, inner.await.unwrap()), (Some(false), Some(false)));
    let (go, went) = tokio::sync::oneshot::channel::<()>();
    let late = eng().spawn(async move {
        let _ = went.await;
        holding()
    });
    drop(device);
    let _ = go.send(());
    assert_eq!(late.await.unwrap(), None);
    assert_eq!(inherited(async { holding() }).await, None);
}

/// A test that fails takes nothing down with it: not one that fails while it holds the
/// device, a ring of its own showing and the keyguard on; not one that fails under the ring
/// slot's own lock; not a task of its that fails on the engine's runtime after it is gone.
/// The next test rings, answers and reads as if it had never run.
#[tokio::test]
async fn a_failing_test_leaves_the_device_to_the_next() {
    use crate::{eng, notifier::keyguard};
    let failing: [fn(); 2] = [
        || panic!("deliberate: a test failing while it holds the device"),
        || crate::engine::observed::fail_under_the_ring_slot_s_lock(eng()),
    ];
    for (n, fail) in failing.into_iter().enumerate() {
        let (go, went) = tokio::sync::oneshot::channel::<()>();
        // As the harness runs a test: on a thread of its own, which ends with the panic.
        let test = std::thread::spawn(move || {
            let _device = take_blocking();
            keyguard::set(true);
            let ring = format!("failing-{n}");
            eng().show_ring(&ring, "", false);
            let late = eng().spawn(async move {
                let _ = went.await;
                // Its ring runs out: refused if it still shows (another test's may), and
                // ringing again is refused in any case.
                eng().cancel_ring(&ring, "");
                eng().show_ring(&ring, "", false);
            });
            std::panic::catch_unwind(fail).expect_err("it fails");
            // (The panic goes on from here, its task's handle handed out.)
            std::panic::panic_any(late);
        });
        let late = tokio::task::spawn_blocking(move || test.join())
            .await
            .unwrap()
            .expect_err("the test failed")
            .downcast::<tokio::task::JoinHandle<()>>()
            .unwrap();
        let _ = go.send(());
        assert!(late.await.unwrap_err().is_panic(), "it rang with no hold");

        let device = share().await;
        let ring = format!("next-{n}");
        eng().show_ring(&ring, "", false);
        eng().accept_ring(&ring, false);
        eng().show_ring(&ring, "", false);
        drop(device);
        let _device = take().await;
        assert!(!eng().ring_active(), "a ring of the tests before");
        assert!(!keyguard::locked(), "the keyguard a failed test left on");
        eng().show_locked_ring();
        assert!(eng().ring_active());
        eng().clear_generics();
        assert!(!eng().ring_active());
    }
}
