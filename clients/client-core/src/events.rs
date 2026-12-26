use super::*;
use crate::sticker::Sticker;

/// A decrypted inbound event: either a message or a control message, plus who sent it.
#[derive(Debug, Clone)]
pub enum InboundEvent {
    Message {
        sender_identity_key: String,
        /// The sender's username, carried inside the ciphertext (see [`ChatPayload::Text`]).
        /// Authenticated identity is `sender_identity_key`; this is the human name to show.
        sender_username: String,
        msg_id: String,
        body: String,
        sent_at: u64,
        /// Set when the message quotes another.
        reply: Option<ReplyRef>,
        /// The sender's timer carried inside the message (`None` = legacy sender,
        /// `Some(0)` = off, `Some(n)` = n secs) — see [`ChatPayload::Text::expire_secs`].
        expire_secs: Option<u64>,
        /// The sender forwarded this from another conversation ("Forwarded" tag).
        forwarded: bool,
        /// A sticker, `body` then being its fallback. **As the sender sent it**: a shell checks
        /// the picture and keeps it, or takes it out of the event, before it applies this.
        sticker: Option<Sticker>,
    },
    /// The sender edited one of their earlier messages.
    MessageEdited {
        sender_identity_key: String,
        /// The sender's username, if it has sent this to every device of ours itself; empty
        /// from one that addresses the primary device only.
        sender_username: String,
        msg_id: String,
        body: String,
        /// When, as the device it was edited on says (`history::EditedAt`).
        at: Option<u64>,
    },
    /// The sender deleted one of their earlier messages for everyone.
    MessageDeleted {
        sender_identity_key: String,
        /// See [`InboundEvent::MessageEdited::sender_username`].
        sender_username: String,
        msg_id: String,
    },
    /// One of our own devices tells of an edit or a deletion in the conversation with
    /// `peer_key`: ours, made there, or (`theirs`) the peer's, which it was sent.
    SelfChanged {
        sender_identity_key: String,
        peer_key: String,
        change: crate::history::Change,
        theirs: bool,
    },
    /// The peer changed the disappearing-messages timer for the conversation.
    TimerUpdate {
        sender_identity_key: String,
        /// See [`InboundEvent::MessageEdited::sender_username`].
        sender_username: String,
        disappearing_secs: Option<u64>,
        /// When they set it (milliseconds since 1970), if their version says so.
        at: Option<u64>,
    },
    /// The peer deleted the conversation for both sides.
    ChatDeleted {
        sender_identity_key: String,
        /// See [`InboundEvent::MessageEdited::sender_username`].
        sender_username: String,
        /// How far; `None`: all there is.
        upto: Option<crate::history::Upto>,
    },
    /// An explicit chat request (no content): surface a pending-request row for the
    /// sender exactly as a first message would, without holding any text.
    Knock {
        sender_identity_key: String,
        sender_username: String,
    },
    /// The peer acknowledged our messages: `seen == false` = delivered to their device,
    /// `seen == true` = they opened the conversation. `ids` are our outgoing message ids.
    Receipt {
        sender_identity_key: String,
        ids: Vec<String>,
        seen: bool,
    },
    /// An attachment was received. Download + decrypt it with [`Client::download_attachment`].
    Attachment {
        sender_identity_key: String,
        /// Sender's username from inside the ciphertext (see [`InboundEvent::Message`]).
        sender_username: String,
        msg_id: String,
        attachment: AttachmentRef,
        sent_at: u64,
        /// The sender's carried timer (see [`InboundEvent::Message::expire_secs`]).
        expire_secs: Option<u64>,
        /// Forwarded from another conversation ("Forwarded" tag).
        forwarded: bool,
    },
    /// A peer shared the Key Transparency tree head they observed. Pass `head` to
    /// [`Client::compare_foreign_head`] to check the server didn't show you two histories.
    PeerHead {
        sender_identity_key: String,
        head: SignedTreeHead,
    },
    /// A group's signed membership epoch (create / add / remove / admin transfer).
    /// `sender_identity_key` is the ratchet-authenticated sender, but authority comes from
    /// the epoch's own admin signature, not from who relayed it. The recipient validates the
    /// epoch against its pinned chain in [`History::adopt_group_epoch`] before adopting any
    /// membership change.
    GroupRosterUpdate {
        sender_identity_key: String,
        epoch: GroupEpoch,
        /// Group meta carried for a newcomer (adopted only when the epoch creates the group).
        name: String,
        disappearing_secs: Option<u64>,
        avatar: Option<String>,
        /// What goes beside the epoch, unsigned (`history::Beside`); `None` from v0.1.75 and
        /// before.
        beside: Option<crate::history::Beside>,
    },
    /// A message sent to a group we're in.
    GroupMessage {
        sender_identity_key: String,
        group_id: String,
        msg_id: String,
        body: String,
        sent_at: u64,
        /// The sender's carried group timer (see [`InboundEvent::Message::expire_secs`]).
        expire_secs: Option<u64>,
        /// Set when the message quotes another in the same group thread.
        reply: Option<ReplyRef>,
        /// Forwarded from another conversation ("Forwarded" tag).
        forwarded: bool,
        /// As in [`InboundEvent::Message::sticker`].
        sticker: Option<Sticker>,
        /// From our own other device only: the message this one followed there (see
        /// `ChatPayload::SelfText::after`). `None` from anyone else and from older senders.
        after: Option<String>,
        /// …and the number of the list of members it was written under.
        epoch: Option<u64>,
    },
    /// A member edited one of their earlier group messages.
    GroupMessageEdited {
        sender_identity_key: String,
        group_id: String,
        msg_id: String,
        body: String,
        /// As in [`InboundEvent::MessageEdited::at`].
        at: Option<u64>,
    },
    /// A member deleted one of their earlier group messages for everyone.
    GroupMessageDeleted {
        sender_identity_key: String,
        group_id: String,
        msg_id: String,
    },
    /// A member renamed the group (any member may — same trust model as the roster).
    GroupRenamed {
        sender_identity_key: String,
        group_id: String,
        name: String,
        /// When, on that device's clock; `None` from v0.1.75 and before.
        at: Option<u64>,
    },
    /// The sender left the group; drop them from the roster.
    GroupMemberLeft {
        sender_identity_key: String,
        group_id: String,
        /// The number of the last list of members they had; `None` from v0.1.75 and before.
        epoch: Option<u64>,
    },
    /// An attachment sent to a group we're in. Download + decrypt with
    /// [`Client::download_attachment`], exactly like a 1:1 [`InboundEvent::Attachment`].
    GroupAttachment {
        sender_identity_key: String,
        group_id: String,
        msg_id: String,
        attachment: AttachmentRef,
        sent_at: u64,
        /// The sender's carried group timer (see [`InboundEvent::Message::expire_secs`]).
        expire_secs: Option<u64>,
        /// Forwarded from another conversation ("Forwarded" tag).
        forwarded: bool,
        /// From our own other device only: the message this one followed there (see
        /// `ChatPayload::SelfText::after`). `None` from anyone else and from older senders.
        after: Option<String>,
        /// …and the number of the list of members it was written under.
        epoch: Option<u64>,
    },
    /// A member changed the group's disappearing-messages timer. `None` = off.
    GroupTimerUpdate {
        sender_identity_key: String,
        group_id: String,
        disappearing_secs: Option<u64>,
        /// As in [`InboundEvent::GroupRenamed::at`].
        at: Option<u64>,
    },
    /// The sender's list of devices changed ([`ChatPayload::DevicesChanged`]).
    DevicesChanged {
        sender_identity_key: String,
        seq: u64,
    },
    /// The peer changed their username (same identity key, new name).
    Renamed {
        sender_identity_key: String,
        new_username: String,
    },
    /// The peer set (or cleared) their profile picture. Applied under the same authenticated
    /// identity as everything else on the ratchet; the value is bounded + format-checked
    /// before it is stored (see [`crate::history::valid_avatar`]). `avatar == None` clears it.
    ProfileUpdate {
        sender_identity_key: String,
        avatar: Option<String>,
    },
    /// A group member set (or cleared) the group's picture (fanned out pairwise like the
    /// group timer). Any member may change it — same trust model as the roster/name.
    GroupAvatarUpdate {
        sender_identity_key: String,
        group_id: String,
        avatar: Option<String>,
        /// As in [`InboundEvent::GroupRenamed::at`].
        at: Option<u64>,
    },
    /// One of our OWN other devices changed our profile picture (self-sync); adopt it so
    /// every device shows the same picture. Honored only from a verified own device.
    SelfProfileUpdate {
        sender_identity_key: String,
        avatar: Option<String>,
        /// When it was set, and on which device ([`ChatPayload::SelfProfile`]).
        set: Option<(u64, String)>,
    },
    /// What one of our own other devices tells beside messages. Honored only from a verified own
    /// device.
    SelfNews {
        sender_identity_key: String,
        news: crate::history::OwnNews,
    },
    /// Protocol-v2 call offer. Ephemeral media capability material must never enter
    /// history or the Android call-control store.
    CallOfferedV2 {
        sender_identity_key: String,
        sender_username: String,
        call_instance_id: String,
        offer_id: String,
        call_id: String,
        key_b64: String,
        created_at: u64,
        ring_expires_at: u64,
        expires_at: u64,
        caller_device_id: String,
        reply_to_mailbox: String,
        caps: Vec<String>,
        resume_of: String,
    },
    /// One peer device attempts to claim an answer. The caller arbitrates and emits
    /// one matching [`InboundEvent::CallWinnerV2`].
    CallAnswerClaimedV2 {
        sender_identity_key: String,
        call_instance_id: String,
        offer_id: String,
        claim_nonce: String,
        answering_device_id: String,
        reply_to_mailbox: String,
        caps: Vec<String>,
        expires_at: u64,
    },
    /// Caller acknowledgement naming the sole answer winner.
    CallWinnerV2 {
        sender_identity_key: String,
        call_instance_id: String,
        offer_id: String,
        claim_nonce: String,
        winner_device_id: String,
        expires_at: u64,
    },
    /// One destination device is occupied; sibling rings remain live.
    CallBusyV2 {
        sender_identity_key: String,
        call_instance_id: String,
        offer_id: String,
        device_id: String,
        expires_at: u64,
    },
    /// Explicit final call outcome.
    CallTerminalV2 {
        sender_identity_key: String,
        sender_username: String,
        call_instance_id: String,
        offer_id: String,
        reason: crate::callstate::CallTerminalReason,
        actor_device_id: String,
        expires_at: u64,
    },
    /// A group member offered us our pair leg of a group call. Ephemeral: never stored
    /// (the key must not touch disk). Doubles as presence: the sender is in this logical
    /// call instance.
    GroupCallOfferedV2 {
        sender_identity_key: String,
        sender_username: String,
        group_id: String,
        call_instance_id: String,
        ring_id: String,
        offer_id: String,
        call_id: String,
        key_b64: String,
        created_at: u64,
        ring_expires_at: u64,
        expires_at: u64,
        caller_device_id: String,
        coordinator_username: String,
        coordinator_identity_key: String,
        coordinator_device_id: String,
        coordinator_reply_to_mailbox: String,
        resume: bool,
        /// The sending device's caps for this call (`gshare1`, see
        /// [`crate::groupshare`]); empty from a device that advertises none, which
        /// includes every v0.1.68 client.
        caps: Vec<String>,
    },
    /// One device claims its account's group-call answer.
    GroupCallAnswerClaimedV2 {
        sender_identity_key: String,
        group_id: String,
        call_instance_id: String,
        ring_id: String,
        claim_nonce: String,
        answering_device_id: String,
        reply_to_mailbox: String,
        expires_at: u64,
    },
    /// Stable group-call coordinator selected the one winning device for an account.
    GroupCallWinnerV2 {
        sender_identity_key: String,
        group_id: String,
        call_instance_id: String,
        ring_id: String,
        claim_nonce: String,
        winner_device_id: String,
        expires_at: u64,
    },
    /// A group member explicitly declined, left, or cancelled a logical group call.
    GroupCallTerminalV2 {
        sender_identity_key: String,
        group_id: String,
        call_instance_id: String,
        ring_id: String,
        reason: crate::callstate::CallTerminalReason,
        actor_device_id: String,
        coordinator_username: String,
        coordinator_identity_key: String,
        coordinator_device_id: String,
        expires_at: u64,
        /// The group's call the starter gave this one up for, if that is why it ended.
        moved_to: String,
    },
    /// One of our OWN other devices sent a message we should show as outgoing (self-sync).
    /// `sender_identity_key` is the originating own-device's key (verified as ours).
    SelfSentText {
        sender_identity_key: String,
        peer_key: String,
        peer_username: String,
        msg_id: String,
        body: String,
        sent_at: u64,
        reply: Option<ReplyRef>,
        /// Our timer at send time (see [`InboundEvent::Message::expire_secs`]).
        expire_secs: Option<u64>,
        /// Forwarded from another conversation (mirrored tag).
        forwarded: bool,
        /// As in [`InboundEvent::Message::sticker`].
        sticker: Option<Sticker>,
        /// The message this one followed on the device that sent it (`None` from an
        /// older device).
        after: Option<String>,
    },
    /// One of our own devices sent an attachment (self-sync).
    SelfSentFile {
        sender_identity_key: String,
        peer_key: String,
        peer_username: String,
        msg_id: String,
        attachment: AttachmentRef,
        /// Our timer at send time (see [`InboundEvent::Message::expire_secs`]).
        expire_secs: Option<u64>,
        /// Forwarded from another conversation (mirrored tag).
        forwarded: bool,
        /// The message this one followed on the device that sent it (`None` from an
        /// older device).
        after: Option<String>,
    },
    /// One of our own devices marked a conversation read (self-sync).
    SelfReadSeen {
        sender_identity_key: String,
        peer_key: String,
        ids: Vec<String>,
    },
    /// One of our own devices finalized a call. This may arrive before the offer and
    /// must create a tombstone after roster verification.
    SelfCallTerminalV2 {
        sender_identity_key: String,
        call_instance_id: String,
        offer_id: String,
        reason: crate::callstate::CallTerminalReason,
        actor_device_id: String,
        expires_at: u64,
    },
    /// One of our own (linked) devices asked us (the primary) to re-export history because
    /// its transfer expired. The shell prompts for the account password and calls
    /// [`Client::fulfill_resync`]. Honored only from our own verified device.
    SyncRequested {
        sender_identity_key: String,
        provisioning_id: String,
        link_secret_b64: String,
    },
    /// The same from a device that takes them in parts. If what it shows is the key it got when
    /// it was linked, it is given them ([`History::grant_handover`](crate::History::grant_handover));
    /// else the password is asked for ([`History::answer_handover`](crate::History::answer_handover)).
    HandoverAsked {
        sender_identity_key: String,
        provisioning_id: String,
        link_secret_b64: String,
        shown: String,
        since: Option<u64>,
    },
    /// Our primary device offered to make THIS device the account's primary (see
    /// [`ChatPayload::PrimaryTransfer`]). The shell must verify the sender is our own
    /// current primary, confirm with the user + account password, then call
    /// [`Client::accept_primary_transfer`](crate::Client::accept_primary_transfer).
    PrimaryTransferOffered {
        sender_identity_key: String,
        entry: KtEntry,
        demoted: DeviceRecord,
    },
    /// Our primary device forwarded a message it received from a legacy sender (see
    /// [`ChatPayload::ForwardIncoming`]). Recorded as an incoming message from `from_key`.
    ForwardedIncoming {
        sender_identity_key: String,
        from_key: String,
        from_username: String,
        msg_id: String,
        body: String,
        sent_at: u64,
        reply: Option<ReplyRef>,
        attachment: Option<AttachmentRef>,
        /// The original message's carried timer, passed through by our primary.
        expire_secs: Option<u64>,
        /// As in [`InboundEvent::Message::sticker`].
        sticker: Option<Sticker>,
    },
    /// The peer toggled an emoji reaction on a 1:1 message (see [`ChatPayload::Reaction`]).
    Reaction {
        sender_identity_key: String,
        target_msg_id: String,
        emoji: String,
        add: bool,
    },
    /// One of our own devices toggled a reaction (self-sync); mirror it locally.
    SelfReaction {
        sender_identity_key: String,
        peer_key: String,
        target_msg_id: String,
        emoji: String,
        add: bool,
    },
    /// One of our own devices changed the disappearing-timer for a conversation
    /// (self-sync); adopt the same timer locally. Only honored when the sender is a
    /// verified member of our own roster.
    SelfTimerUpdate {
        sender_identity_key: String,
        peer_key: String,
        disappearing_secs: Option<u64>,
        /// When it was set, and on which device.
        set: Option<(u64, String)>,
    },
    /// A group member toggled an emoji reaction on a group message.
    GroupReaction {
        sender_identity_key: String,
        group_id: String,
        target_msg_id: String,
        emoji: String,
        add: bool,
    },
    /// The peer (or we, from another device via the 1:1 fan-out) pinned/unpinned a
    /// message in a 1:1 conversation. Either side may pin — shared metadata.
    MessagePinned {
        sender_identity_key: String,
        msg_id: String,
        pin: bool,
    },
    /// One of our own devices pinned/unpinned a message (self-sync); mirror it locally.
    SelfMessagePinned {
        sender_identity_key: String,
        peer_key: String,
        msg_id: String,
        pin: bool,
    },
    /// A group member pinned/unpinned a message in a group thread.
    GroupMessagePinned {
        sender_identity_key: String,
        group_id: String,
        msg_id: String,
        pin: bool,
        /// As in [`InboundEvent::GroupRenamed::at`].
        at: Option<u64>,
    },
    /// The peer is (or stopped) typing in a 1:1 conversation. Ephemeral — never persisted.
    Typing {
        sender_identity_key: String,
        typing: bool,
    },
    /// A group member is (or stopped) typing. Ephemeral — never persisted.
    GroupTyping {
        sender_identity_key: String,
        group_id: String,
        typing: bool,
    },
}

impl InboundEvent {
    /// Claimed account attribution carried by content that may legitimately arrive
    /// from a newly linked/rotated device. Shells can quarantine these events while
    /// they resolve the authenticated device against the account's pinned roster.
    pub fn attribution_claim(&self) -> Option<(&str, &str)> {
        match self {
            InboundEvent::Message {
                sender_identity_key,
                sender_username,
                ..
            }
            | InboundEvent::Attachment {
                sender_identity_key,
                sender_username,
                ..
            }
            | InboundEvent::Knock {
                sender_identity_key,
                sender_username,
            }
            | InboundEvent::MessageEdited {
                sender_identity_key,
                sender_username,
                ..
            }
            | InboundEvent::MessageDeleted {
                sender_identity_key,
                sender_username,
                ..
            }
            | InboundEvent::ChatDeleted {
                sender_identity_key,
                sender_username,
                ..
            }
            | InboundEvent::TimerUpdate {
                sender_identity_key,
                sender_username,
                ..
            }
            | InboundEvent::CallOfferedV2 {
                sender_identity_key,
                sender_username,
                ..
            }
            | InboundEvent::GroupCallOfferedV2 {
                sender_identity_key,
                sender_username,
                ..
            }
            | InboundEvent::CallTerminalV2 {
                sender_identity_key,
                sender_username,
                ..
            } => Some((sender_identity_key, sender_username)),
            InboundEvent::GroupCallTerminalV2 {
                sender_identity_key,
                coordinator_username,
                coordinator_identity_key,
                ..
            } if sender_identity_key == coordinator_identity_key => {
                Some((sender_identity_key, coordinator_username))
            }
            _ => None,
        }
    }

    /// Is this what only our own other devices send: a copy of something done, or received,
    /// there, or that a call is over for all of us? It counts only from a device our own roster
    /// lists.
    pub fn is_own_copy(&self) -> bool {
        matches!(
            self,
            InboundEvent::SelfSentText { .. }
                | InboundEvent::SelfSentFile { .. }
                | InboundEvent::SelfChanged { .. }
                | InboundEvent::SelfReadSeen { .. }
                | InboundEvent::SelfReaction { .. }
                | InboundEvent::SelfTimerUpdate { .. }
                | InboundEvent::SelfMessagePinned { .. }
                | InboundEvent::SelfProfileUpdate { .. }
                | InboundEvent::SelfNews { .. }
                | InboundEvent::ForwardedIncoming { .. }
                | InboundEvent::SelfCallTerminalV2 { .. }
        )
    }

    /// The sticker this event carries, if it can carry one (see
    /// [`InboundEvent::Message::sticker`]).
    pub fn sticker_mut(&mut self) -> Option<&mut Option<Sticker>> {
        match self {
            InboundEvent::Message { sticker, .. }
            | InboundEvent::GroupMessage { sticker, .. }
            | InboundEvent::SelfSentText { sticker, .. }
            | InboundEvent::ForwardedIncoming { sticker, .. } => Some(sticker),
            _ => None,
        }
    }

    pub fn is_call_signal(&self) -> bool {
        matches!(
            self,
            InboundEvent::CallOfferedV2 { .. }
                | InboundEvent::CallAnswerClaimedV2 { .. }
                | InboundEvent::CallWinnerV2 { .. }
                | InboundEvent::CallBusyV2 { .. }
                | InboundEvent::CallTerminalV2 { .. }
                | InboundEvent::GroupCallOfferedV2 { .. }
                | InboundEvent::GroupCallAnswerClaimedV2 { .. }
                | InboundEvent::GroupCallWinnerV2 { .. }
                | InboundEvent::GroupCallTerminalV2 { .. }
                | InboundEvent::SelfCallTerminalV2 { .. }
        )
    }

    /// The authenticated sender (ratchet identity key) of any inbound event — the value
    /// block lists key on.
    pub fn sender_identity_key(&self) -> &str {
        match self {
            InboundEvent::Message {
                sender_identity_key,
                ..
            }
            | InboundEvent::TimerUpdate {
                sender_identity_key,
                ..
            }
            | InboundEvent::ChatDeleted {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfChanged {
                sender_identity_key,
                ..
            }
            | InboundEvent::Knock {
                sender_identity_key,
                ..
            }
            | InboundEvent::MessageEdited {
                sender_identity_key,
                ..
            }
            | InboundEvent::MessageDeleted {
                sender_identity_key,
                ..
            }
            | InboundEvent::Receipt {
                sender_identity_key,
                ..
            }
            | InboundEvent::Attachment {
                sender_identity_key,
                ..
            }
            | InboundEvent::PeerHead {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupRosterUpdate {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupMessage {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupMessageEdited {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupMessageDeleted {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupRenamed {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupMemberLeft {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupAttachment {
                sender_identity_key,
                ..
            }
            | InboundEvent::Renamed {
                sender_identity_key,
                ..
            }
            | InboundEvent::DevicesChanged {
                sender_identity_key,
                ..
            }
            | InboundEvent::ProfileUpdate {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupAvatarUpdate {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfProfileUpdate {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfNews {
                sender_identity_key,
                ..
            }
            | InboundEvent::CallOfferedV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::CallAnswerClaimedV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::CallWinnerV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::CallBusyV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::CallTerminalV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupCallOfferedV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupCallAnswerClaimedV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupCallWinnerV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupCallTerminalV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfSentText {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfSentFile {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfReadSeen {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfCallTerminalV2 {
                sender_identity_key,
                ..
            }
            | InboundEvent::ForwardedIncoming {
                sender_identity_key,
                ..
            }
            | InboundEvent::SyncRequested {
                sender_identity_key,
                ..
            }
            | InboundEvent::HandoverAsked {
                sender_identity_key,
                ..
            }
            | InboundEvent::PrimaryTransferOffered {
                sender_identity_key,
                ..
            }
            | InboundEvent::Reaction {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfReaction {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfTimerUpdate {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupTimerUpdate {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupReaction {
                sender_identity_key,
                ..
            }
            | InboundEvent::MessagePinned {
                sender_identity_key,
                ..
            }
            | InboundEvent::SelfMessagePinned {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupMessagePinned {
                sender_identity_key,
                ..
            }
            | InboundEvent::Typing {
                sender_identity_key,
                ..
            }
            | InboundEvent::GroupTyping {
                sender_identity_key,
                ..
            } => sender_identity_key,
        }
    }
}
