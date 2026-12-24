//! A call that rings on a linked device, and is taken or declined on another one that was linked
//! since this one last looked at the account's devices: the ring ends all the same, once it is known that
//! the word came from a device of ours, and only then.

use std::sync::atomic::Ordering::SeqCst;

use client_core::callstate::{CallTerminalReason, CALL_RING_TIMEOUT_SECS, CALL_SIGNAL_TTL_SECS};
use client_core::history::RosterDevice;
use client_core::multidevice::{ResolvedDevices, RosterUpdate};

use super::group_test_mesh::{real_pair, Pair};
use super::ring_out_tests::{chips, place_call, place_call_by};
use crate::attr_heal::{quarantine, resolve_attr_and_replay};
use crate::*;

const PHONE: &str = "our-phone";
const TABLET: &str = "our-tablet";

/// The pair's owner calls the peer, whose laptop this is: linked by the phone, and told of no
/// other device.
struct Rings {
    pair: Pair,
    call: String,
    offer: String,
}

/// What key transparency says of the account's devices, `linked` among them.
fn devices(laptop: &str, linked: Option<&str>) -> (ResolvedDevices, RosterUpdate) {
    let keys = [PHONE, laptop].into_iter().chain(linked);
    let device = |(n, key): (usize, &str)| RosterDevice {
        device_id: match n {
            0 => client_core::PRIMARY_DEVICE_ID.into(),
            n => format!("{n:032x}"),
        },
        identity_key: key.into(),
        signing_key: format!("{key}-signs"),
    };
    let devices: Vec<_> = keys.enumerate().map(device).collect();
    let resolved = ResolvedDevices {
        primary_key: PHONE.into(),
        roster_seq: Some(devices.len() as u64),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq: devices.len() as u64,
        primary_key: PHONE.into(),
        devices,
    };
    (resolved, update)
}

async fn rings() -> Rings {
    let pair = real_pair();
    {
        let mut s = pair.peer.inner.lock().await;
        s.multi_device = true;
        s.history.set_self_device(&format!("{:032x}", 1), false);
        s.history.set_self_primary_key(PHONE);
        let ours = devices(&pair.peer.key, None);
        s.history
            .apply_resolved(pair.peer_name, &ours.0, &ours.1)
            .unwrap();
        s.history.adopt_self(&ours.0);
    }
    let (offer, _, _) = place_call(&pair, CALL_RING_TIMEOUT_SECS).await;
    let event = pair.peer.open(&offer).await.expect("the offer opens");
    handle_call_signal(&pair.peer.inner, &pair.peer.client, event).await;
    let (call, offer) = {
        let s = pair.peer.inner.lock().await;
        let ring = s.incoming.as_ref().expect("it rings");
        (ring.call_instance_id.clone(), ring.offer_id.clone())
    };
    Rings { pair, call, offer }
}

impl Rings {
    /// `device` says that the call was declined there, as the delivery loop takes it: whose
    /// devices are to be looked at, if a look is to start.
    async fn declined_on(&self, device: &str) -> Option<String> {
        self.declined_on_until(device, now_secs() + CALL_SIGNAL_TTL_SECS)
            .await
    }

    /// The same said in time until `expires_at`.
    async fn declined_on_until(&self, device: &str, expires_at: u64) -> Option<String> {
        let event = InboundEvent::SelfCallTerminalV2 {
            sender_identity_key: device.into(),
            call_instance_id: self.call.clone(),
            offer_id: self.offer.clone(),
            reason: CallTerminalReason::DeclinedElsewhere,
            actor_device_id: "ab".repeat(16),
            expires_at,
        };
        let (inner, client) = (&self.pair.peer.inner, &self.pair.peer.client);
        let held = quarantine(&mut *inner.lock().await, &event);
        if held.is_none() {
            handle_call_signal(inner, client, event).await;
        }
        held.flatten()
    }

    /// Our devices are looked at, `linked` being one by now.
    async fn looked_at(&self, linked: Option<&str>) -> bool {
        let peer = &self.pair.peer;
        let found = devices(&peer.key, linked);
        peer.client
            .keep_resolve_for_tests(self.pair.peer_name, found);
        resolve_attr_and_replay(&peer.inner, &peer.client, self.pair.peer_name).await
    }

    async fn still(&self) -> bool {
        self.pair.peer.inner.lock().await.incoming.is_some()
    }
}

/// Declined on the tablet, which this laptop never heard of: it rings on until the account's
/// devices were looked at, stops then, and missed nothing.
#[tokio::test]
async fn a_call_declined_on_a_device_linked_since_stops_ringing_here() {
    let _device = crate::test_device::share().await;
    let r = rings().await;
    let look = r.declined_on(TABLET).await;
    assert_eq!(look.as_deref(), Some(r.pair.peer_name));
    assert!(r.still().await, "silenced by somebody not known to be ours");
    assert!(r.looked_at(Some(TABLET)).await);
    assert!(!r.still().await, "it rings on");
    assert!(chips(&r.pair.peer, &r.pair.owner).await.is_empty());
    // It is known from now on, and heard at once: also with something of its waiting.
    let r2 = rings().await;
    {
        let mut s = r2.pair.peer.inner.lock().await;
        let ours = devices(&r2.pair.peer.key, Some(TABLET));
        s.history
            .apply_resolved(r2.pair.peer_name, &ours.0, &ours.1)
            .unwrap();
        let seen = InboundEvent::SelfReadSeen {
            sender_identity_key: TABLET.into(),
            peer_key: "somebody".into(),
            ids: vec!["m".into()],
        };
        s.history.wait_for(r2.pair.peer_name, &seen, now_secs());
    }
    assert_eq!(r2.declined_on(TABLET).await, None);
    assert!(!r2.still().await);
}

/// Whoever is not ours silences nothing: not by saying so, and not by saying it again. Nor does
/// it keep another call from ringing, or hold up what our own device says.
#[tokio::test]
async fn a_strangers_word_ends_no_ring() {
    let _device = crate::test_device::share().await;
    let r = rings().await;
    let look = r.declined_on("mallory").await;
    assert_eq!(look.as_deref(), Some(r.pair.peer_name));
    assert!(r.looked_at(None).await);
    assert!(r.still().await, "a stranger ended it");
    assert_eq!(r.declined_on("mallory").await, None, "looked at again");
    assert!(r.still().await);
    // The phone's word needs no look, whatever a stranger has us look for.
    let look = r.declined_on("eve").await;
    assert_eq!(look.as_deref(), Some(r.pair.peer_name));
    assert_eq!(r.declined_on(PHONE).await, None);
    assert!(!r.still().await);
}

/// The relay cannot be asked: the ring goes on, and another call is not held up by that. A word
/// that could be checked only when its time was up is not taken for anything.
#[tokio::test]
async fn a_word_that_cannot_be_checked_ends_nothing() {
    let _device = crate::test_device::share().await;
    let r = rings().await;
    let peer = &r.pair.peer;
    peer.asked.kt_silent.store(true, SeqCst);
    let late = now_secs() - 2 * CALL_SIGNAL_TTL_SECS;
    assert!(r.declined_on_until(TABLET, late).await.is_some());
    assert!(!resolve_attr_and_replay(&peer.inner, &peer.client, r.pair.peer_name).await);
    assert!(r.still().await);
    let to = (peer, r.pair.peer_name);
    let (second, _, _) = place_call_by(&r.pair.owner, to, CALL_RING_TIMEOUT_SECS).await;
    let event = peer.open(&second).await.unwrap();
    assert_eq!(quarantine(&mut *peer.inner.lock().await, &event), None);
    peer.asked.kt_silent.store(false, SeqCst);
    assert!(r.looked_at(Some(TABLET)).await);
    assert!(r.still().await, "ended by a word of long ago");
    let s = peer.inner.lock().await;
    assert!(s.history.names_waited_for().is_empty());
}
