use super::*;
use crate::history::{Change, Upto};
use crate::sticker::Sticker;

/// The plaintext that actually travels inside the ratchet ciphertext. The server never
/// sees this — it's the end-to-end payload. A conversation carries messages, control
/// messages (disappearing-messages timer), and attachment references over one channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum ChatPayload {
    /// A chat message. `ts` is the sender's send time — both sides use it so a
    /// disappearing-messages delete time matches exactly. `from` is the sender's username,
    /// carried *inside* the ciphertext so the recipient can name and reply to the sender
    /// (sealed sender means the server never learns it, and the ratchet authenticates who
    /// actually sent it — the claimed `from` is only trusted after a KT re-check on reply).
    Text {
        body: String,
        ts: u64,
        #[serde(default)]
        from: String,
        /// Present when this message quotes another.
        #[serde(default)]
        reply: Option<ReplyRef>,
        /// The sender's disappearing timer at send time, carried **inside the message**
        /// so a copy that races ahead of the `Timer` control message still gets the
        /// right delete time. `None` = legacy sender (recipient falls back to its stored
        /// conversation timer); `Some(0)` = timer explicitly off; `Some(n)` = n seconds.
        #[serde(default)]
        expire_secs: Option<u64>,
        /// This message was forwarded from another conversation (drives the recipient's
        /// "Forwarded" tag). Old clients ignore the unknown field.
        #[serde(default)]
        fwd: bool,
        /// A sticker's picture ([`crate::sticker`]); `body` is then what a client that does
        /// not know the field shows. Left off the wire when there is none.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::sticker::lenient"
        )]
        sticker: Option<Sticker>,
    },
    /// Replace the body of a message this sender previously sent (client-enforced
    /// send window; the recipient applies it only to messages from this sender).
    Edit {
        msg_id: String,
        body: String,
        /// The sender's username, from a sender that addresses every device of the
        /// recipient's itself. Without it only the primary device got this, and passes it on
        /// ([`ChatPayload::SelfChange`]).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        from: String,
        /// When it was edited: of two edits of one message, made on two devices of the
        /// sender's, the later one counts whichever comes last (`history::EditedAt`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// Delete a message this sender previously sent, on both sides ("delete for
    /// everyone"). Recipients only honor it for messages from this sender.
    DeleteMsg {
        msg_id: String,
        /// See [`ChatPayload::Edit::from`].
        #[serde(default, skip_serializing_if = "String::is_empty")]
        from: String,
    },
    /// A disappearing-messages timer change for this conversation. `None` = off.
    /// Applying it on both sides keeps the timer synchronized end-to-end.
    Timer {
        secs: Option<u64>,
        /// When it was set (milliseconds since 1970): of two that cross, the later one stands.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
        /// The sender's username: the recipient may not know this device of theirs yet.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        from: String,
    },
    /// An attachment reference (the ciphertext lives in a relay blob). `from` is the
    /// sender's username, carried inside the ciphertext (same rules as `Text::from`).
    File {
        attachment: AttachmentRef,
        #[serde(default)]
        from: String,
        /// Sender's timer at send time (see [`ChatPayload::Text::expire_secs`]).
        #[serde(default)]
        expire_secs: Option<u64>,
        /// Forwarded from another conversation (see [`ChatPayload::Text::fwd`]).
        #[serde(default)]
        fwd: bool,
    },
    /// The sender deleted the conversation on their side and asks ours to do the same
    /// ("delete for both"). Honored because both parties already hold the plaintext —
    /// this is cooperative hygiene, not a security boundary.
    DeleteChat {
        /// See [`ChatPayload::Edit::from`].
        #[serde(default, skip_serializing_if = "String::is_empty")]
        from: String,
        /// How far: what is written while this is on its way stays.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upto: Option<Upto>,
    },
    /// An explicit chat request ("knock"): no content, just "I'd like to chat". The
    /// recipient's request gate surfaces a pending-request row exactly as if a first
    /// message had arrived — without the sender having to compose one. A knock to an
    /// already-accepted contact is a no-op. Old clients fail-soft decode → acked away.
    Knock { from: String },
    /// A delivery receipt for one or more of the peer's messages. `seen == false` means
    /// "delivered to my device"; `seen == true` means "I opened the conversation". Travels
    /// inside the ratchet, so the server never learns read state.
    Receipt { ids: Vec<String>, seen: bool },
    /// A gossip carrier: the sender's current Key Transparency tree head. The recipient
    /// compares it against its own view to catch an equivocating server (split view).
    Gossip { head: SignedTreeHead },
    /// A group's signed membership epoch — the sole wire vehicle for creating a group,
    /// adding/removing a member, and admin transfer. Every group is admin-model: the
    /// recipient validates the epoch against its pinned chain before adopting any member
    /// change (see [`History::adopt_group_epoch`]). `name`/`disappearing_secs`/`avatar`
    /// carry the (egalitarian) group meta so a newcomer sees the group fully on first sight;
    /// whoever is in the group already takes only what was set later than what they have.
    GroupRoster {
        epoch: GroupEpoch,
        name: String,
        #[serde(default)]
        disappearing_secs: Option<u64>,
        #[serde(default)]
        avatar: Option<String>,
        /// See [`InboundEvent::GroupRosterUpdate::beside`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        beside: Option<crate::history::Beside>,
    },
    /// A message to a group (fanned out pairwise to every member).
    GroupText {
        group_id: String,
        body: String,
        ts: u64,
        /// Sender's group timer at send time (see [`ChatPayload::Text::expire_secs`]).
        #[serde(default)]
        expire_secs: Option<u64>,
        /// Present when this message quotes another in the same group thread. Old
        /// clients ignore the unknown field (serde default) — the message still lands.
        #[serde(default)]
        reply: Option<ReplyRef>,
        /// Forwarded from another conversation (see [`ChatPayload::Text::fwd`]).
        #[serde(default)]
        fwd: bool,
        /// As in [`ChatPayload::Text::sticker`].
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::sticker::lenient"
        )]
        sticker: Option<Sticker>,
        /// Only in the copies to the sender's own other devices: the message this one
        /// followed on the sending device (see [`ChatPayload::SelfText::after`]). Never
        /// sent to other members.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        /// Only in those copies as well: the number of the list of members it was written
        /// under (`history::had`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u64>,
    },
    /// Replace the body of a group message this sender previously sent (same
    /// client-enforced send window as [`ChatPayload::Edit`]; recipients apply it only
    /// to messages stored under this sender).
    GroupEdit {
        group_id: String,
        msg_id: String,
        body: String,
        /// See [`ChatPayload::Edit::at`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// Delete a group message this sender previously sent, for everyone. Recipients
    /// only honor it for messages stored under this sender.
    GroupDeleteMsg { group_id: String, msg_id: String },
    /// Rename a group. Any member may rename — same trust model as the roster/timer.
    GroupRename {
        group_id: String,
        name: String,
        /// When: of two, the later one stands (`history::settings`). `None` before v0.1.76.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// The sender left the group. Recipients drop the sender from their roster.
    GroupLeave {
        group_id: String,
        /// The number of the last list of members they had (`history::leaves`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u64>,
    },
    /// An attachment to a group (fanned out pairwise like [`ChatPayload::GroupText`];
    /// every member gets the same [`AttachmentRef`] — one shared ciphertext blob whose
    /// key travels only inside each pair's ratchet).
    GroupFile {
        group_id: String,
        attachment: AttachmentRef,
        ts: u64,
        /// Sender's group timer at send time (see [`ChatPayload::Text::expire_secs`]).
        #[serde(default)]
        expire_secs: Option<u64>,
        /// Forwarded from another conversation (see [`ChatPayload::Text::fwd`]).
        #[serde(default)]
        fwd: bool,
        /// Only in the copies to the sender's own other devices: the message this one
        /// followed on the sending device (see [`ChatPayload::SelfText::after`]). Never
        /// sent to other members.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        /// Only in those copies as well: the number of the list of members it was written
        /// under (`history::had`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u64>,
    },
    /// A disappearing-messages timer change for a group thread (fanned out pairwise to
    /// every member, and to the sender's own other devices). `None` = off. Any member
    /// may change it — same trust model as membership itself.
    GroupTimer {
        group_id: String,
        secs: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// The sender changed their username. The ratchet authenticates *who* sent this; the
    /// claimed name is applied only under the recipient's shadowing guard
    /// ([`History::rename_contact`]) and is re-proven against Key Transparency on the
    /// next send anyway (the send path resolves the username through the KT log and
    /// compares against the pinned key), so a false claim can't route messages elsewhere.
    Rename { new_username: String },
    /// The sender set (or cleared with `None`) their profile picture, broadcast to each
    /// contact over the existing E2E session. The picture is a small `data:` image URI; the
    /// recipient bounds + format-checks it ([`crate::history::valid_avatar`]) before storing,
    /// so a hostile value is at worst an inert image, never markup or an external fetch. An
    /// old client that doesn't know this variant fails to decode and acks it away (no poison).
    Profile { avatar: Option<String> },
    /// A group's picture change, fanned out pairwise to every member (same trust model as
    /// [`ChatPayload::GroupTimer`] — any member may set it). `None` clears it.
    GroupAvatar {
        group_id: String,
        avatar: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// Protocol-v2 voice-call offer. `call_instance_id` is stable for the logical call;
    /// `offer_id` identifies this offer; `call_id` remains a separate, secret media-room
    /// capability. The absolute deadline is authenticated and bounds both relay storage
    /// and recipient ringing.
    CallOfferV2 {
        call_instance_id: String,
        offer_id: String,
        call_id: String,
        key_b64: String,
        created_at: u64,
        ring_expires_at: u64,
        expires_at: u64,
        from: String,
        caller_device_id: String,
        reply_to_mailbox: String,
        caps: Vec<String>,
        /// Non-empty means a fresh media capability silently resumes this old media
        /// room. It keeps the logical call ID and never rings.
        resume_of: String,
    },
    /// Authenticated answer attempt. Media must not start on the answering device until
    /// it receives a matching [`ChatPayload::CallWinnerV2`].
    CallAnswerClaimV2 {
        call_instance_id: String,
        offer_id: String,
        claim_nonce: String,
        answering_device_id: String,
        reply_to_mailbox: String,
        caps: Vec<String>,
        expires_at: u64,
    },
    /// Caller-issued acknowledgement of the one winning answer claim. All callee
    /// devices may receive it; only the named device/nonce may start media.
    CallWinnerV2 {
        call_instance_id: String,
        offer_id: String,
        claim_nonce: String,
        winner_device_id: String,
        expires_at: u64,
    },
    /// One occupied device cannot cancel rings on its siblings.
    CallBusyV2 {
        call_instance_id: String,
        offer_id: String,
        device_id: String,
        expires_at: u64,
    },
    /// Final call outcome. Terminal controls are monotonic and may arrive before the
    /// corresponding offer, in which case recipients retain a bounded tombstone.
    CallTerminalV2 {
        call_instance_id: String,
        offer_id: String,
        reason: callstate::CallTerminalReason,
        from: String,
        actor_device_id: String,
        expires_at: u64,
    },
    /// Protocol-v2 invite to **one pair leg** of a group call. Group calls are a full
    /// mesh of the existing two-member blind relay rooms: every participant pair gets its
    /// own random room id + 32-byte key, minted fresh and carried only inside that pair's
    /// Double Ratchet session — so each leg has *exactly* the 1:1 call's security
    /// properties (E2E, forward-secret, relay learns no identities), and the relay needs
    /// no changes. `call_instance` (random 32 hex) names the group call itself and groups
    /// its legs; receiving any offer for an instance also means "the sender is in that
    /// call". Glare rule: for each pair, the ticket minted by the lexicographically
    /// **smaller** identity key wins; the other side's ticket is ignored (its lonely room
    /// is reaped by the relay's GC). Both sides apply the rule locally, so every pair
    /// deterministically converges on one room with no extra round trip.
    GroupCallOfferV2 {
        group_id: String,
        call_instance_id: String,
        /// Stable across every participant/device offer for this logical group ring.
        ring_id: String,
        offer_id: String,
        call_id: String,
        key_b64: String,
        created_at: u64,
        ring_expires_at: u64,
        expires_at: u64,
        from: String,
        caller_device_id: String,
        coordinator_username: String,
        coordinator_identity_key: String,
        coordinator_device_id: String,
        coordinator_reply_to_mailbox: String,
        /// Fresh pair capability for members already active in this logical group call.
        /// It is an urgent silent control and must never create a ring.
        resume: bool,
        /// What the sending device can do in this call ([`crate::groupshare`]): `gshare1`
        /// = group screen sharing. Learnt by the recipient whether or not this offer's
        /// ticket wins glare. Empty is left off the wire, so a device advertising nothing
        /// sends v0.1.68's exact bytes; a v0.1.68 recipient ignores it when present, and
        /// its own offers read as empty (voice only).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        caps: Vec<String>,
    },
    /// One device attempts to claim this account's group-call answer. The stable
    /// coordinator selects one winner before that account emits/join pair legs.
    GroupCallAnswerClaimV2 {
        group_id: String,
        call_instance_id: String,
        ring_id: String,
        claim_nonce: String,
        answering_device_id: String,
        reply_to_mailbox: String,
        expires_at: u64,
    },
    /// Coordinator acknowledgement naming the only device of one participant account
    /// allowed to join this group call.
    GroupCallWinnerV2 {
        group_id: String,
        call_instance_id: String,
        ring_id: String,
        claim_nonce: String,
        winner_device_id: String,
        expires_at: u64,
    },
    /// Explicit group-call terminal/leave outcome for one logical instance.
    GroupCallTerminalV2 {
        group_id: String,
        call_instance_id: String,
        ring_id: String,
        reason: callstate::CallTerminalReason,
        actor_device_id: String,
        coordinator_username: String,
        coordinator_identity_key: String,
        coordinator_device_id: String,
        expires_at: u64,
        /// The starter gave the call up for this one of the same group (its instance), started
        /// at the same moment or running already: whoever it rang was not missed. Empty, and
        /// left off the wire, for every other terminal; older clients ignore it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        moved_to: String,
    },
    /// **Multi-device self-sync.** A copy, sent to the account's *own other devices*, of a
    /// text message this account sent to `peer_key`. The receiving own-device records it as
    /// an outgoing message so all of a user's devices show the same sent history. Only
    /// honored when the sending device is a verified member of our own roster.
    SelfText {
        peer_key: String,
        #[serde(default)]
        peer_username: String,
        msg_id: String,
        body: String,
        ts: u64,
        #[serde(default)]
        reply: Option<ReplyRef>,
        /// Our timer at send time (see [`ChatPayload::Text::expire_secs`]), so the
        /// mirrored copy expires identically even if the device's timer is stale.
        #[serde(default)]
        expire_secs: Option<u64>,
        /// Forwarded from another conversation (mirrored so every device shows the tag).
        #[serde(default)]
        fwd: bool,
        /// As in [`ChatPayload::Text::sticker`].
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::sticker::lenient"
        )]
        sticker: Option<Sticker>,
        /// The `msg_id` of the message this one followed in the sending device's thread
        /// when it was sent (system chips, which are each device's own, skipped). The
        /// copy is jittered and can arrive late; this is what puts it in the same place
        /// on every device. Older senders omit it, older receivers ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// Multi-device self-sync of an attachment we sent (see [`ChatPayload::SelfText`]).
    SelfFile {
        peer_key: String,
        #[serde(default)]
        peer_username: String,
        msg_id: String,
        attachment: AttachmentRef,
        /// Our timer at send time (see [`ChatPayload::Text::expire_secs`]).
        #[serde(default)]
        expire_secs: Option<u64>,
        /// Forwarded from another conversation (mirrored so every device shows the tag).
        #[serde(default)]
        fwd: bool,
        /// See [`ChatPayload::SelfText::after`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// Multi-device self-sync of a read (`seen`) marker: another of our devices opened the
    /// `peer_key` conversation, so this device marks those incoming messages read too.
    SelfSeen { peer_key: String, ids: Vec<String> },
    /// Explicit multi-device terminal state. Replaces the ambiguous v1 "handled"
    /// message so sibling devices converge on the same final outcome even when this
    /// control arrives before their offer.
    SelfCallTerminalV2 {
        call_instance_id: String,
        offer_id: String,
        reason: callstate::CallTerminalReason,
        actor_device_id: String,
        expires_at: u64,
    },
    /// **History re-export request.** A linked device whose synced history blob expired
    /// asks its primary to re-seal + re-upload history. Carries a fresh capability id and a
    /// fresh link secret (E2E-encrypted, so the relay never sees the link secret). Honored
    /// only from our own verified device.
    ///
    /// `shown`: the device takes its chats in parts (`multidevice::handover`), and this shows
    /// that it has the key it got when it was linked (empty if it got none). `since`: only what
    /// is new since then.
    SyncRequest {
        provisioning_id: String,
        link_secret_b64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shown: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<u64>,
    },
    /// **Primary-ownership transfer offer**, sent by the current primary to ONE of its
    /// linked devices. Carries a KT **rotation entry** (binding the account to the
    /// target device's keys, signed by the current account key) and the old primary's
    /// **demoted device record** (its same keys under a fresh linked-device id, signed
    /// by itself). No private key ever travels: the target *becomes* the primary by
    /// publishing the rotation + a fresh roster naming itself device "0". Honored only
    /// when the ratchet-authenticated sender is our own account's current primary.
    PrimaryTransfer {
        entry: KtEntry,
        demoted: kt_log::DeviceRecord,
    },
    /// **Primary→linked forwarding** of a message that arrived from a *legacy* sender
    /// (one that only addresses the account mailbox, so linked devices never got a direct
    /// copy). The primary re-encrypts it to each linked device, which records it as an
    /// incoming message from `from_key`. Idempotent by `msg_id`, so a device that also got
    /// a direct fan-out copy dedups. Honored only from our own primary device.
    ForwardIncoming {
        from_key: String,
        #[serde(default)]
        from_username: String,
        msg_id: String,
        body: String,
        ts: u64,
        #[serde(default)]
        reply: Option<ReplyRef>,
        #[serde(default)]
        attachment: Option<AttachmentRef>,
        /// The original message's carried timer (see [`ChatPayload::Text::expire_secs`]),
        /// passed through so the forwarded copy expires like the original.
        #[serde(default)]
        expire_secs: Option<u64>,
        /// As in [`ChatPayload::Text::sticker`].
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::sticker::lenient"
        )]
        sticker: Option<Sticker>,
    },
    /// Toggle an emoji reaction on one of the peer's (or our own) messages in this 1:1
    /// conversation. `add` sets the reaction, `!add` removes it. The reactor is the
    /// ratchet-authenticated sender; `emoji` is a short unicode string. Old clients that
    /// don't know this variant fail to decode it and ack it away — no reaction shown, no
    /// mailbox poison (the `None =>` decode arm).
    Reaction {
        target_msg_id: String,
        emoji: String,
        add: bool,
        ts: u64,
    },
    /// Multi-device self-sync of a reaction WE made (mirrors it to our own other devices,
    /// keyed by the conversation `peer_key`). Honored only from a verified own device.
    SelfReaction {
        peer_key: String,
        target_msg_id: String,
        emoji: String,
        add: bool,
    },
    /// The sender's list of devices is another one now, and has this number: a device was taken off
    /// it. Nothing is believed by this; whoever has an older list looks the new one up.
    DevicesChanged { seq: u64 },
    /// Multi-device self-sync of a disappearing-timer change WE made for the `peer_key`
    /// conversation (mirrors it to our own other devices so every device stamps the same
    /// `delete_at` on subsequent messages). Honored only from a verified own device.
    SelfTimer {
        peer_key: String,
        secs: Option<u64>,
        /// When, and on which of our devices.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        set: Option<(u64, String)>,
    },
    /// Multi-device self-sync of an edit or a deletion in the `peer_key` conversation: one WE
    /// made, of a message of ours — or (`theirs`) one the peer made of theirs, which only the
    /// device passing it on was sent. Honored only from a verified own device.
    SelfChange {
        peer_key: String,
        change: Change,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        theirs: bool,
    },
    /// Multi-device self-sync of OUR OWN profile picture (mirrors a change made on one of our
    /// devices to all the others so every device shows the same picture in its own settings).
    /// Bounded + format-checked, and applied only from a verified own device — a peer forging
    /// this could otherwise overwrite the picture we show for ourselves. `None` clears it.
    SelfProfile {
        avatar: Option<String>,
        /// When it was set (milliseconds) and on which device: the later one stays. `None` from
        /// v0.1.75 and before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        set: Option<(u64, String)>,
    },
    /// What one of our devices tells the others beside messages: see [`crate::history::OwnNews`].
    SelfNews(crate::history::OwnNews),
    /// Toggle an emoji reaction on a message in a group thread (fanned out pairwise like a
    /// group message).
    GroupReaction {
        group_id: String,
        target_msg_id: String,
        emoji: String,
        add: bool,
        ts: u64,
    },
    /// Pin (or unpin) a message in this 1:1 conversation. Either side may pin — both
    /// already hold the plaintext, so a pin is shared conversation metadata, not a
    /// privilege. Old clients fail-soft decode and ack it away (no mailbox poison).
    PinMsg { msg_id: String, pin: bool },
    /// Multi-device self-sync of a pin WE toggled (mirrors it to our own other devices,
    /// keyed by the conversation `peer_key`). Honored only from a verified own device.
    SelfPinMsg {
        peer_key: String,
        msg_id: String,
        pin: bool,
    },
    /// Pin (or unpin) a message in a group thread (fanned out pairwise like a group
    /// message). Any member may pin — same trust model as the roster/timer.
    GroupPinMsg {
        group_id: String,
        msg_id: String,
        pin: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// Ephemeral "I am typing" signal for this 1:1 conversation. **Never** persisted to
    /// history — it exists only to drive the transient indicator and expires on a timer at
    /// the recipient. `typing == false` is an explicit stop.
    Typing { typing: bool },
    /// Ephemeral typing signal for a group thread (fanned out pairwise). Never persisted.
    GroupTyping { group_id: String, typing: bool },
}

/// Encrypt a [`ChatPayload`] into a sealed-sender [`Envelope`]: serialize, pad to a
/// length bucket (so ciphertext length reveals only the bucket), base64, ratchet-encrypt.
pub(crate) fn build_envelope(
    account: &mut Account,
    contact: &Contact,
    payload: &ChatPayload,
) -> Result<Envelope> {
    seal_payload_to(
        account,
        &contact.identity_hash,
        &contact.identity_key,
        payload,
        &random_msg_id(),
    )
}

/// The sender-declared wake class for a payload (see [`protocol_types::WakeClass`]):
/// the ONE coarse routing bit the relay may read. Content-bearing traffic (texts,
/// attachments, group messages/invites, primary→linked forwards) earns a debounced
/// `Normal` wake; fresh call and group-call offers earn an immediate `Call` ring wake.
/// Silent resumes and every winner/terminal control use urgent `CallControl`: wake the
/// recipient immediately but never synthesize a generic incoming ring. Everything else
/// (receipts, typing, reactions, edits, timers, gossip, unrelated self-sync) is `None`.
pub(crate) fn wake_class_for(payload: &ChatPayload) -> WakeClass {
    match payload {
        ChatPayload::Text { .. }
        | ChatPayload::File { .. }
        | ChatPayload::GroupText { .. }
        | ChatPayload::GroupFile { .. }
        | ChatPayload::GroupRoster { .. }
        | ChatPayload::Knock { .. }
        | ChatPayload::ForwardIncoming { .. } => WakeClass::Normal,
        ChatPayload::CallOfferV2 { resume_of, .. } => {
            if resume_of.is_empty() {
                WakeClass::Call
            } else {
                WakeClass::CallControl
            }
        }
        ChatPayload::GroupCallOfferV2 { resume: false, .. } => WakeClass::Call,
        ChatPayload::GroupCallOfferV2 { resume: true, .. } => WakeClass::CallControl,
        ChatPayload::CallAnswerClaimV2 { .. }
        | ChatPayload::CallWinnerV2 { .. }
        | ChatPayload::CallBusyV2 { .. }
        | ChatPayload::CallTerminalV2 { .. }
        | ChatPayload::SelfCallTerminalV2 { .. }
        | ChatPayload::GroupCallAnswerClaimV2 { .. }
        | ChatPayload::GroupCallWinnerV2 { .. }
        | ChatPayload::GroupCallTerminalV2 { .. } => WakeClass::CallControl,
        _ => WakeClass::None,
    }
}

impl ChatPayload {
    /// Move every absolute call deadline this payload carries by `delta` seconds.
    /// Returns whether it carried any — only the call-signalling payloads do.
    ///
    /// The two directions of one conversion (see [`crate::relayclock`]): `+offset` as a
    /// signal is sealed, turning local deadlines into relay time; `-offset` as one is
    /// decoded, turning them back. Every field here is a point in time. Durations —
    /// a message's `expire_secs`, say — are deliberately not: they mean the same on any
    /// clock.
    pub(crate) fn rebase_call_times(&mut self, delta: i64) -> bool {
        use crate::relayclock::shift;
        match self {
            ChatPayload::CallOfferV2 {
                created_at,
                ring_expires_at,
                expires_at,
                ..
            }
            | ChatPayload::GroupCallOfferV2 {
                created_at,
                ring_expires_at,
                expires_at,
                ..
            } => {
                *created_at = shift(*created_at, delta);
                *ring_expires_at = shift(*ring_expires_at, delta);
                *expires_at = shift(*expires_at, delta);
                true
            }
            ChatPayload::CallAnswerClaimV2 { expires_at, .. }
            | ChatPayload::CallWinnerV2 { expires_at, .. }
            | ChatPayload::CallBusyV2 { expires_at, .. }
            | ChatPayload::CallTerminalV2 { expires_at, .. }
            | ChatPayload::GroupCallAnswerClaimV2 { expires_at, .. }
            | ChatPayload::GroupCallWinnerV2 { expires_at, .. }
            | ChatPayload::GroupCallTerminalV2 { expires_at, .. }
            | ChatPayload::SelfCallTerminalV2 { expires_at, .. } => {
                *expires_at = shift(*expires_at, delta);
                true
            }
            _ => false,
        }
    }

    /// This payload with its call deadlines moved into relay time, or `None` when there
    /// is nothing to move — it is not a call signal, or this device's clock already
    /// agrees with the relay's — so the caller keeps the original and nothing is cloned.
    pub(crate) fn in_relay_time(&self, offset: i64) -> Option<ChatPayload> {
        if offset == 0 || envelope_expiry_for(self).is_none() {
            return None;
        }
        let mut rebased = self.clone();
        rebased.rebase_call_times(offset);
        Some(rebased)
    }
}

/// Calls never inherit the relay's generic message lifetime. The authenticated payload
/// and outer envelope carry the same absolute deadline so the relay discards stale
/// offers/controls before a sleeping recipient can drain them.
pub(crate) fn envelope_expiry_for(payload: &ChatPayload) -> Option<u64> {
    match payload {
        ChatPayload::CallOfferV2 { expires_at, .. }
        | ChatPayload::CallAnswerClaimV2 { expires_at, .. }
        | ChatPayload::CallWinnerV2 { expires_at, .. }
        | ChatPayload::CallBusyV2 { expires_at, .. }
        | ChatPayload::CallTerminalV2 { expires_at, .. }
        | ChatPayload::GroupCallOfferV2 { expires_at, .. }
        | ChatPayload::GroupCallAnswerClaimV2 { expires_at, .. }
        | ChatPayload::GroupCallWinnerV2 { expires_at, .. }
        | ChatPayload::GroupCallTerminalV2 { expires_at, .. }
        | ChatPayload::SelfCallTerminalV2 { expires_at, .. } => Some(*expires_at),
        _ => None,
    }
}

#[cfg(test)]
mod answer_compat_tests;
#[cfg(test)]
mod change_compat_tests;
#[cfg(test)]
mod clock_tests;
#[cfg(test)]
mod compat_tests;
mod decode;
mod dropped;
mod event;
#[cfg(test)]
mod group_compat_tests;
mod kept;
#[cfg(test)]
mod link_compat_tests;
#[cfg(test)]
mod order_compat_tests;
#[cfg(test)]
mod own_compat_tests;
pub(crate) use decode::ack_frame;
pub use decode::{decode_frame, Decoded};
pub use dropped::{DropReason, Dropped};
