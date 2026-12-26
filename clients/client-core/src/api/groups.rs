use crate::*;

/// Convert a display [`GroupMember`] to the epoch's [`GroupMemberEntry`] (username +
/// account identity key — no per-member signing key is needed; the admin is located among
/// the members and its authority key travels in the epoch header).
fn member_entry(m: &GroupMember) -> GroupMemberEntry {
    GroupMemberEntry {
        username: m.username.clone(),
        identity_key: m.identity_key.clone(),
    }
}

impl Client {
    /// Create an **admin-model** group: we become the group's first admin, minting the
    /// genesis membership epoch (seq 0, self-signed by our account key) and fanning it out
    /// to every member as a [`ChatPayload::GroupRoster`]. Returns the group and the genesis
    /// epoch — the caller adopts it locally with
    /// [`History::adopt_group_epoch`](crate::History::adopt_group_epoch) and then
    /// [`History::set_group_name`](crate::History::set_group_name).
    pub async fn create_group(
        &self,
        account: &mut Account,
        name: &str,
        members: &[Contact],
    ) -> Result<(Group, GroupEpoch)> {
        let (group, epoch) = self.new_group(account, name, members);
        // A brand-new group starts with the timer off and no picture.
        self.send_group_roster(account, &group.members, &epoch, name, Some(0), None)
            .await?;
        Ok((group, epoch))
    }
    /// The group [`create_group`](Self::create_group) makes, and its first epoch, of which nobody
    /// is told yet: hand both to [`History::start_group`](crate::History::start_group).
    pub fn new_group(
        &self,
        account: &Account,
        name: &str,
        members: &[Contact],
    ) -> (Group, GroupEpoch) {
        let group_id = random_msg_id();
        let mut roster: Vec<GroupMember> = members
            .iter()
            .map(|c| GroupMember {
                username: c.username.clone(),
                identity_key: c.identity_key.clone(),
            })
            .collect();
        roster.push(GroupMember {
            username: account.account_id().to_string(),
            identity_key: account.ratchet_ref().identity_key(),
        });

        // Genesis epoch: we are the admin (our account Ed25519 signing key is the authority,
        // our Curve25519 identity key locates us among the members), self-signed.
        let epoch = GroupEpoch::genesis(
            group_id.clone(),
            roster.iter().map(member_entry).collect(),
            account.ratchet_ref().signing_key(),
            account.ratchet_ref().identity_key(),
            now(),
            |p| account.ratchet_ref().sign(p),
        );
        let group = Group {
            id: group_id,
            name: name.to_string(),
            members: roster,
        };
        (group, epoch)
    }
    /// Build a **successor** membership epoch keeping us as admin (add/remove a member).
    /// `admin` is our pinned admin state for the group; `new_members` is the intended full
    /// roster. Fails if we are not the current admin (only the admin can sign a valid epoch).
    pub fn group_membership_epoch(
        &self,
        account: &Account,
        admin: &GroupAdmin,
        group_id: &str,
        new_members: &[GroupMember],
    ) -> Result<GroupEpoch> {
        if admin.admin_identity_key != account.ratchet_ref().identity_key() {
            return Err(ClientError::Protocol(
                "only the group admin can change membership".into(),
            ));
        }
        Ok(GroupEpoch::next(
            admin.epoch_seq + 1,
            group_id.to_string(),
            new_members.iter().map(member_entry).collect(),
            admin.admin_key.clone(),
            admin.admin_identity_key.clone(),
            admin.admin_key.clone(), // signed by us, the current admin
            now(),
            |p| account.ratchet_ref().sign(p),
        ))
    }
    /// Build the epoch that hands a group over to `us`, our own account with the key it has now:
    /// its primary role moved to another device, and the group's admin key stayed with this one.
    /// `new_members` has `us` in the place of this device's key; `signing_key` is the account's,
    /// as key transparency has it. After this, only that device can extend the chain.
    pub fn group_handover_epoch(
        &self,
        account: &Account,
        admin: &GroupAdmin,
        group_id: &str,
        new_members: &[GroupMember],
        us: &GroupMember,
        signing_key: &str,
    ) -> Result<GroupEpoch> {
        let ratchet = account.ratchet_ref();
        if admin.admin_identity_key != ratchet.identity_key()
            || admin.admin_key != ratchet.signing_key()
        {
            return Err(ClientError::Protocol(
                "only the device with the group's admin key can hand it over".into(),
            ));
        }
        Ok(GroupEpoch::next(
            admin.epoch_seq + 1,
            group_id.to_string(),
            new_members.iter().map(member_entry).collect(),
            signing_key.to_string(),
            us.identity_key.clone(),
            admin.admin_key.clone(),
            now(),
            |p| ratchet.sign(p),
        ))
    }
    /// Build an **admin-transfer** epoch: hand the admin role to `new_admin` (a current
    /// member). Their account Ed25519 signing key is KT-resolved + verified against the
    /// binding for their username, so we cannot be tricked into naming a key that is not
    /// really theirs. Signed by us (the outgoing admin); after this, only the new admin can
    /// extend the chain.
    pub async fn group_transfer_epoch(
        &self,
        account: &mut Account,
        admin: &GroupAdmin,
        group_id: &str,
        members: &[GroupMember],
        new_admin: &GroupMember,
    ) -> Result<GroupEpoch> {
        if admin.admin_identity_key != account.ratchet_ref().identity_key() {
            return Err(ClientError::Protocol(
                "only the current admin can transfer the admin role".into(),
            ));
        }
        if !members
            .iter()
            .any(|m| m.identity_key == new_admin.identity_key)
        {
            return Err(ClientError::Protocol(
                "the new admin must be a current member".into(),
            ));
        }
        // KT-verify the new admin's account keys: fetch their current binding and confirm it
        // matches the identity key we hold for them, then take its signing key as the new
        // admin authority. A relay cannot substitute a key here without failing verification.
        let hash = IdentityHash::from_identifier(&new_admin.username)
            .as_str()
            .to_string();
        let entry = self.fetch_verified_entry(&hash).await?;
        if entry.identity_key != new_admin.identity_key {
            return Err(ClientError::KtVerification(
                crypto_core::kt::KtCheck::KeyMismatch,
            ));
        }
        Ok(GroupEpoch::next(
            admin.epoch_seq + 1,
            group_id.to_string(),
            members.iter().map(member_entry).collect(),
            entry.signing_key, // new admin authority (Ed25519, KT-verified)
            new_admin.identity_key.clone(), // new admin locator (Curve25519)
            admin.admin_key.clone(), // chains from — and is signed by — the old admin
            now(),
            |p| account.ratchet_ref().sign(p),
        ))
    }
    /// Fan a signed membership epoch (+ group meta) out to `recipients` over their 1:1
    /// sessions as [`ChatPayload::GroupRoster`]. For a removal, pass the FULL old roster
    /// (including the removed member) so they learn they were kicked.
    pub async fn send_group_roster(
        &self,
        account: &mut Account,
        recipients: &[GroupMember],
        epoch: &GroupEpoch,
        name: &str,
        timer_secs: Option<u64>,
        avatar: Option<String>,
    ) -> Result<()> {
        let payload = ChatPayload::GroupRoster {
            epoch: epoch.clone(),
            name: name.to_string(),
            disappearing_secs: Some(timer_secs.unwrap_or(0)),
            avatar,
            beside: None,
        };
        self.fan_to_members(account, recipients, &payload).await
    }
    /// Send a message to a group by fanning it out to every other member over their 1:1
    /// session — establishing (KT-verified) any session we don't yet have. This is how any
    /// member can message the whole group without shared group keys.
    pub async fn send_group(&self, account: &mut Account, group: &Group, body: &str) -> Result<()> {
        self.send_group_timed(account, group, body, None, None, false)
            .await
    }
    /// [`send_group`](Self::send_group) carrying `expire_secs` verbatim inside the
    /// message (wire encoding as in [`prepare_message_replying`]: `None` = don't carry,
    /// `Some(0)` = off, `Some(n)` = n seconds) and an optional quoted-reply reference.
    /// A caller that knows the group timer should pass `Some(timer.unwrap_or(0))`.
    pub async fn send_group_timed(
        &self,
        account: &mut Account,
        group: &Group,
        body: &str,
        expire_secs: Option<u64>,
        reply: Option<crate::ReplyRef>,
        forwarded: bool,
    ) -> Result<()> {
        let ts = now();
        let payload = ChatPayload::GroupText {
            group_id: group.id.clone(),
            body: body.to_string(),
            ts,
            expire_secs,
            reply,
            fwd: forwarded,
            sticker: None,
            after: None,
            epoch: None,
        };
        self.fan_group(account, group, &payload).await
    }
    /// Fan one payload out pairwise to every other member (the single-device delivery
    /// shape). What is done to a group is told by [`tell_group`](Self::tell_group) instead.
    async fn fan_group(
        &self,
        account: &mut Account,
        group: &Group,
        payload: &ChatPayload,
    ) -> Result<()> {
        self.fan_to_members(account, &group.members, payload).await
    }
    /// [`fan_group`](Self::fan_group) to `members`. One whose username leads to somebody else
    /// by now, or nowhere, is passed over (`multidevice::members`; the fan-outs that go to
    /// every device say so in the thread).
    async fn fan_to_members(
        &self,
        account: &mut Account,
        members: &[GroupMember],
        payload: &ChatPayload,
    ) -> Result<()> {
        let me = account.ratchet_ref().identity_key();
        for member in members {
            if member.identity_key == me {
                continue;
            }
            if let Some(contact) = self.reach_member(account, member).await? {
                self.send_payload(account, &contact, payload).await?;
            }
        }
        Ok(())
    }
    /// Fan an attachment reference out pairwise to every other member (legacy
    /// single-device path; the multi-device shell uses
    /// [`send_group_file_multi`](Self::send_group_file_multi)). The blob was uploaded
    /// once ([`upload_attachment`](Self::upload_attachment)); every member receives the
    /// same reference, each copy sealed under that pair's ratchet.
    pub async fn send_group_file(
        &self,
        account: &mut Account,
        group: &Group,
        attachment: AttachmentRef,
        expire_secs: Option<u64>,
        forwarded: bool,
    ) -> Result<()> {
        let payload = ChatPayload::GroupFile {
            group_id: group.id.clone(),
            attachment,
            ts: now(),
            expire_secs,
            fwd: forwarded,
            after: None,
            epoch: None,
        };
        self.fan_to_members(account, &group.members, &payload).await
    }
    /// Resolve a group member to a sendable [`Contact`]: reuse an existing session, or
    /// establish one (KT-verified) from the username.
    pub async fn member_contact(
        &self,
        account: &mut Account,
        member: &GroupMember,
    ) -> Result<Contact> {
        let me = account.ratchet_ref().identity_key();
        if account.ratchet_ref().has_session(&member.identity_key) {
            Ok(Contact {
                username: member.username.clone(),
                identity_hash: IdentityHash::from_identifier(&member.username)
                    .as_str()
                    .to_string(),
                identity_key: member.identity_key.clone(),
                safety_number: safety_number(&me, &member.identity_key),
            })
        } else {
            self.add_contact(account, &member.username).await
        }
    }
    /// [`member_contact`](Self::member_contact) restricted to members we already share a
    /// session with — network-free, for the call paths that prepare envelopes under a
    /// session lock. `None` means "not addressable yet"; the caller's off-lock
    /// [`warm_account_routes`](Self::warm_account_routes) is what makes it addressable.
    ///
    /// At the mailbox of the device that holds the listed key ([`History::device_contact`]):
    /// a member whose primary role moved is still listed with the key of what is a linked
    /// device now.
    pub fn member_contact_pinned(
        &self,
        account: &Account,
        history: &History,
        member: &GroupMember,
    ) -> Option<Contact> {
        let key = history.key_to_reach(member);
        if !account.ratchet_ref().has_session(key) {
            return None;
        }
        Some(Contact {
            safety_number: safety_number(&account.ratchet_ref().identity_key(), key),
            ..history.device_contact(&member.username, key)
        })
    }
}
