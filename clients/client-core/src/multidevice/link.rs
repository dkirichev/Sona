use super::*;

/// A sealed history in one piece, and what leads to it, each with its place on the relay.
pub struct WholePiece {
    history: (String, Vec<u8>),
    pointer: (String, Vec<u8>),
}

impl Client {
    /// Resolve an account's devices from its **KT-verified, anti-rollback-pinned** roster.
    ///
    /// Fail-closed security gate:
    /// * The current binding is fetched + verified (STH + inclusion) via
    ///   [`fetch_verified_entry`](Client::fetch_verified_entry).
    /// * If a roster exists, its Merkle inclusion is verified and it is validated against
    ///   that binding ([`KtRosterEntry::validate_against`]).
    /// * The epoch is **pinned monotonically**: a served epoch lower than the one we
    ///   pinned, or a roster that vanished after we pinned one (append-only rosters are
    ///   never deleted), returns [`ClientError::RosterRollback`] — the caller must abort.
    /// * A roster that fails semantic validation (e.g. stale, from before an account-key
    ///   rotation) is **ignored** and we fall back to single-device delivery to the current
    ///   KT-bound key — never to an unverified device list.
    pub async fn resolve_account_devices(
        &self,
        history: &mut History,
        username: &str,
    ) -> Result<ResolvedDevices> {
        let (resolved, update) = self.fetch_account_devices(username).await?;
        history.apply_resolved(username, &resolved, &update)?;
        Ok(resolved)
    }
    /// [`resolve_account_devices`](Self::resolve_account_devices) for the message paths:
    /// a resolve made in the last [`crate::ROUTE_REUSE`] is used again (see
    /// [`fetch_account_devices_reusing`](Client::fetch_account_devices_reusing)). The pin's
    /// rules apply to it unchanged; one the pin refuses is fetched fresh before anything
    /// fails.
    pub(crate) async fn resolve_account_devices_reusing(
        &self,
        history: &mut History,
        username: &str,
    ) -> Result<ResolvedDevices> {
        let (resolved, update) = self.fetch_account_devices_reusing(username).await?;
        if history.apply_resolved(username, &resolved, &update).is_ok() {
            return Ok(resolved);
        }
        self.forget_reused_route(username);
        self.resolve_account_devices(history, username).await
    }
    /// Drop our ratchet sessions with EVERY device of `username`, so the next message to
    /// them performs a fresh handshake instead of continuing a dead one.
    ///
    /// The cure for a desynced session. [`ensure_device_session`](Self::ensure_device_session)
    /// short-circuits on `has_session`, so once a session exists we reuse it forever — and a
    /// session the peer can no longer open is invisible to us (we keep encrypting; they get
    /// `NoSession` and silently drop). A non-prekey message carries no cleartext sender, so
    /// the peer cannot even tell us which session to reset: recovery must be unilateral
    /// here. See [`crypto_core::RatchetEngine::remove_sessions`].
    ///
    /// Resolves the roster so linked devices are covered too, but stays useful offline by
    /// falling back to the pinned roster and the caller's known key. Returns how many
    /// device sessions were dropped.
    pub async fn reset_sessions_with(
        &self,
        account: &mut Account,
        history: &mut History,
        username: &str,
        fallback_key: &str,
    ) -> Result<usize> {
        let fetched = self.fetch_account_devices(username).await.ok();
        Ok(self.reset_sessions_fetched(account, history, username, fallback_key, fetched.as_ref()))
    }

    /// [`reset_sessions_with`](Self::reset_sessions_with) over the roster fetched beforehand
    /// with no lock held ([`fetch_account_devices`](Self::fetch_account_devices); `None` if
    /// it could not be): no network. The fetched roster is pinned first, as a resolve would.
    pub fn reset_sessions_fetched(
        &self,
        account: &mut Account,
        history: &mut History,
        username: &str,
        fallback_key: &str,
        fetched: Option<&(ResolvedDevices, RosterUpdate)>,
    ) -> usize {
        let mut keys: Vec<String> = Vec::new();
        // Live roster when the network allows; the pin otherwise. Both, deduped, so a
        // roster that drifted mid-rotation can't leave a stale session behind.
        if let Some((rec, update)) = fetched {
            if history.apply_resolved(username, rec, update).is_ok() {
                keys.extend(rec.devices.iter().map(|d| d.identity_key.clone()));
                keys.push(rec.primary_key.clone());
            }
        }
        if let Some(pin) = history.pinned_roster(username) {
            keys.extend(pin.devices.iter().map(|d| d.identity_key.clone()));
            keys.push(pin.primary_key.clone());
        }
        if !fallback_key.is_empty() {
            keys.push(fallback_key.to_string());
        }
        keys.sort();
        keys.dedup();
        let mut dropped = 0;
        for k in keys {
            if account.ratchet().remove_sessions(&k) {
                dropped += 1;
            }
        }
        dropped
    }

    /// Establish (if absent) a session to a specific device from the bundle at its mailbox,
    /// verifying the bundle's identity key equals the (roster-verified) `expected_key`.
    pub(crate) async fn ensure_device_session(
        &self,
        account: &mut Account,
        mailbox_hash: &str,
        expected_key: &str,
    ) -> Result<()> {
        if account.ratchet_ref().has_session(expected_key) {
            return Ok(());
        }
        let bundle = self.fetch_device_bundle(mailbox_hash, expected_key).await?;
        account
            .ratchet()
            .establish_outbound(&bundle)
            .map_err(|e| ClientError::Crypto(e.to_string()))?;
        Ok(())
    }

    /// The network half of [`ensure_device_session`](Self::ensure_device_session): fetch
    /// one device's bundle and refuse it unless it carries the (roster-verified)
    /// `expected_key`. Touches no local state.
    pub(crate) async fn fetch_device_bundle(
        &self,
        mailbox_hash: &str,
        expected_key: &str,
    ) -> Result<protocol_types::PreKeyBundle> {
        let bundle: protocol_types::PreKeyBundle = self
            .http
            .get_once(format!("{}/v1/bundle/{mailbox_hash}", self.base_url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if bundle.identity_key != expected_key {
            return Err(ClientError::KtVerification(
                crypto_core::kt::KtCheck::KeyMismatch,
            ));
        }
        Ok(bundle)
    }
    /// Post a batch of prepared envelopes (each a distinct mailbox — order-independent).
    pub async fn post_envelopes(&self, envelopes: &[Envelope]) -> Result<()> {
        for result in self.post_envelopes_concurrent(envelopes).await {
            result?;
        }
        Ok(())
    }

    /// Post an already-prepared device fanout concurrently, with a fixed bound so one
    /// slow mailbox cannot serialize every sibling ring. Results preserve input order
    /// and every target is attempted even when another post fails.
    pub async fn post_envelopes_concurrent(&self, envelopes: &[Envelope]) -> Vec<Result<()>> {
        use futures_util::{stream, StreamExt};

        stream::iter(envelopes.iter().cloned())
            .map(|envelope| async move { self.post_envelope(&envelope).await })
            .buffered(8)
            .collect()
            .await
    }
    /// [`post_envelopes_concurrent`](Self::post_envelopes_concurrent), each envelope once
    /// `ready` says so: one that has to wait holds up none of the others.
    pub async fn post_envelopes_when<F, Fut>(
        &self,
        envelopes: &[Envelope],
        ready: F,
    ) -> Vec<Result<()>>
    where
        F: Fn(Envelope) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let slots = tokio::sync::Semaphore::new(8);
        let (slots, ready) = (&slots, &ready);
        futures_util::future::join_all(envelopes.iter().map(|envelope| async move {
            ready(envelope.clone()).await;
            let _slot = slots.acquire().await;
            self.post_envelope(envelope).await
        }))
        .await
    }
    /// A device's mailbox hash. Errors only on a malformed username.
    pub fn device_mailbox(&self, username: &str, device_id: &str) -> Result<String> {
        let hash = IdentityHash::from_identifier(username).as_str().to_string();
        Ok(device_mailbox_hash(&hash, device_id)
            .ok_or_else(|| ClientError::Protocol("bad device mailbox".into()))?
            .as_str()
            .to_string())
    }
    /// Open a live subscription on this device's own mailbox. For the primary (or a legacy
    /// single device) that is the account mailbox — identical to [`Client::subscribe`].
    pub async fn subscribe_device(
        &self,
        account: &Account,
        username: &str,
        device_id: &str,
    ) -> Result<Subscription> {
        if device_id == PRIMARY_DEVICE_ID {
            return self.subscribe(account).await;
        }
        let mailbox = self.device_mailbox(username, device_id)?;
        self.subscribe_as(account, &mailbox).await
    }
    /// Replenish one-time keys for a **linked device's** mailbox (its directory record was
    /// created when the primary published the roster). Signed by this device's key.
    pub async fn replenish_device_keys(
        &self,
        account: &mut Account,
        username: &str,
        device_id: &str,
        target: usize,
    ) -> Result<usize> {
        let mailbox = self.device_mailbox(username, device_id)?;
        // Coarse bucket, not an exact count — see `replenish_own_keys` (SP-10).
        let need = self.one_time_key_need(&mailbox, target).await?;
        if need == 0 {
            return Ok(0);
        }
        let batch = Self::sign_one_time_keys(account, &mailbox, need);
        self.upload_one_time_keys(&batch).await?;
        Ok(need)
    }
    /// (New device) Build the QR/link request: a fresh device id, a proof-of-possession
    /// record over the account username hash, and a link secret + provisioning id. The
    /// caller shows this to the primary and retains it for [`complete_link`](Self::complete_link).
    /// `account` is this device's freshly created account whose `account_id` is the username.
    pub fn create_link_request(&self, account: &Account) -> LinkRequest {
        let username_hash = account.identity_hash().as_str().to_string();
        let device_id = random_hex_id();
        let record = account.device_record(&username_hash, &device_id, now());
        let link_secret = csync::generate_link_secret();
        LinkRequest {
            device_id,
            record,
            link_secret_b64: csync::link_secret_b64(&link_secret),
            provisioning_id: random_hex_id(),
            // The shell attaches this where the platform can attest (Android): the
            // Keystore call needs JNI, which this crate's pure-Rust path can't reach —
            // see `attach_link_attestation`.
            attest_id: None,
            parts: handover::PARTS,
        }
    }

    /// (New device) A new code for the same device: the earlier one was shown and not used, or its
    /// time ran out. If the earlier one was approved after all, the device is listed already and
    /// approving this one lists it no second time.
    pub fn renew_link_request(&self, earlier: &LinkRequest) -> LinkRequest {
        LinkRequest {
            link_secret_b64: csync::link_secret_b64(&csync::generate_link_secret()),
            provisioning_id: random_hex_id(),
            attest_id: None,
            ..earlier.clone()
        }
    }

    /// (New device, optional) Upload a hardware-attestation chain for this link request:
    /// seal it under the link secret, PUT it at a fresh capability id, and record that id
    /// on the request. Must run BEFORE the QR is shown — the id travels inside it.
    /// The chain (base64 DER, leaf first) must attest a key whose challenge is
    /// [`attest::link_attest_challenge`](crate::attest::link_attest_challenge) over
    /// (`device_id`, `record.identity_key`).
    pub async fn attach_link_attestation(
        &self,
        req: &mut LinkRequest,
        chain_b64: &[String],
    ) -> Result<()> {
        let link_secret = csync::link_secret_from_b64(&req.link_secret_b64)
            .ok_or_else(|| ClientError::Protocol("bad link secret".into()))?;
        let body = serde_json::json!({ "t": "hw_attest", "chain": chain_b64 });
        let blob = csync::seal_provisioning(
            &link_secret,
            &serde_json::to_vec(&body).expect("chain serializes"),
        )
        .map_err(|e| ClientError::Crypto(e.to_string()))?;
        let id = random_hex_id();
        let resp = self
            .http
            .put(format!("{}/v1/sync/{id}", self.base_url))
            .body(blob)
            .send()
            .await?;
        crate::ensure_ok(resp).await?;
        req.attest_id = Some(id);
        Ok(())
    }

    /// (Primary) Fetch + unseal the attestation chain a scanned request points at.
    /// `Ok(None)` when the request carries no attestation (desktop/older linkers);
    /// errors when one is promised but missing/expired or fails to unseal — the UI
    /// should surface that as "couldn't check", not as "no attestation".
    pub async fn fetch_link_attestation(&self, req: &LinkRequest) -> Result<Option<Vec<String>>> {
        let Some(id) = &req.attest_id else {
            return Ok(None);
        };
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ClientError::Protocol("malformed attestation id".into()));
        }
        let link_secret = csync::link_secret_from_b64(&req.link_secret_b64)
            .ok_or_else(|| ClientError::Protocol("bad link secret".into()))?;
        let resp = self
            .http
            .get_once(format!("{}/v1/sync/{id}", self.base_url))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(ClientError::Status(resp.status().as_u16()));
        }
        // The attest_id in a scanned QR is attacker-controlled: it may point at any
        // capability blob (the sync store accepts up to 32 MiB for history transfers).
        // A real chain is a few KB, which seals into exactly one 64 KiB padding bucket
        // (+ header/nonce/tag) — refuse anything larger before buffering it.
        const MAX_ATTEST_BLOB: usize = 128 * 1024;
        if resp
            .content_length()
            .is_some_and(|l| l > MAX_ATTEST_BLOB as u64)
        {
            return Err(ClientError::Protocol("attestation blob too large".into()));
        }
        let blob = resp.bytes().await?;
        if blob.len() > MAX_ATTEST_BLOB {
            return Err(ClientError::Protocol("attestation blob too large".into()));
        }
        let plain = csync::open_provisioning(&link_secret, &blob)
            .map_err(|e| ClientError::Crypto(e.to_string()))?;
        let v: serde_json::Value = serde_json::from_slice(&plain)
            .map_err(|_| ClientError::Protocol("bad attestation blob".into()))?;
        if v["t"] != "hw_attest" {
            return Err(ClientError::Protocol("bad attestation blob".into()));
        }
        let chain: Vec<String> = serde_json::from_value(v["chain"].clone())
            .map_err(|_| ClientError::Protocol("bad attestation blob".into()))?;
        Ok(Some(chain))
    }

    /// (Primary) Verify a fetched attestation chain against THIS link request's expected
    /// challenge. Pure wrapper over [`attest::verify_hw_attestation`] so shells don't
    /// re-derive the challenge binding.
    pub fn verify_link_attestation(
        req: &LinkRequest,
        chain_b64: &[String],
    ) -> std::result::Result<crate::attest::HwAttestation, crate::attest::AttestError> {
        let challenge =
            crate::attest::link_attest_challenge(&req.device_id, &req.record.identity_key);
        crate::attest::verify_hw_attestation(chain_b64, &challenge)
    }
    /// (Primary device) Authorize a scanned [`LinkRequest`]: enrol the device
    /// ([`enroll_device`](Self::enroll_device)) and put its chats on the relay, sealed so that
    /// the account password and the link secret open them: in parts ([`hand_over`](Self::hand_over)),
    /// or for a new device that does not take parts in one piece
    /// ([`whole_piece`](Self::whole_piece)).
    ///
    /// `password` is the **account** password/PIN gating history sync (the user enters it
    /// to authorize). Returns the new roster epoch. After an error the same request can be
    /// authorized again.
    pub async fn authorize_link(
        &self,
        account: &Account,
        history: &mut History,
        req: &LinkRequest,
        password: &str,
    ) -> Result<u64> {
        let seq = self.enroll_device(account, history, req).await?;
        if req.takes_parts() {
            history.start_handover(account, req, password)?;
            self.hand_over(history, now()).await?;
        } else {
            let piece = self.whole_piece(account, history, req, password)?;
            self.put_whole(piece).await?;
        }
        Ok(seq)
    }

    /// (Primary device) The chats in one piece, for a new device that does not take parts (older
    /// than 0.1.76): the history sealed under the account password and the link secret, and the
    /// provisioning blob that leads to it. As many of the last messages as one piece may hold.
    ///
    /// Network-free: [`put_whole`](Self::put_whole) puts it on the relay.
    pub fn whole_piece(
        &self,
        account: &Account,
        history: &History,
        req: &LinkRequest,
        password: &str,
    ) -> Result<WholePiece> {
        let link_secret = csync::link_secret_from_b64(&req.link_secret_b64)
            .ok_or_else(|| ClientError::Protocol("bad link secret".into()))?;
        let plain = history.export_within(csync::MOST_IN_ONE_PIECE);
        let sealed = csync::seal_history(password, &link_secret, &plain)
            .map_err(|e| ClientError::Crypto(e.to_string()))?;
        let id = random_hex_id();
        let prov = Provisioning {
            username: account.account_id().to_string(),
            history_sync_id: id.clone(),
            primary_key: account.ratchet_ref().identity_key(),
        };
        let prov_json = serde_json::to_vec(&prov).expect("Provisioning serializes");
        let prov_blob = csync::seal_provisioning(&link_secret, &prov_json)
            .map_err(|e| ClientError::Crypto(e.to_string()))?;
        Ok(WholePiece {
            history: (id, sealed),
            pointer: (req.provisioning_id.clone(), prov_blob),
        })
    }

    /// Put `piece` where the new device looks for it.
    pub async fn put_whole(&self, piece: WholePiece) -> Result<()> {
        self.put_piece(&piece.history.0, piece.history.1).await?;
        self.put_piece(&piece.pointer.0, piece.pointer.1).await
    }

    /// (New device) Complete linking after the primary authorized us: fetch the
    /// provisioning pointer + sealed history (decrypting with the account password/PIN +
    /// the link secret), import history, register our one-time keys on our device mailbox,
    /// and pin our own roster. `account` is this device's account (username already set).
    ///
    /// Returns the imported [`History`] (with this device's identity set). The `req` is the
    /// [`LinkRequest`] this device generated. Handles the "primary offline / blob not yet
    /// uploaded" case as a plain 404 the caller can retry.
    ///
    /// All of it in one go, for a caller without a disk. A shell takes the steps one by one
    /// ([`find_link`](Self::find_link), [`open_link`](Self::open_link), …) and saves in between.
    pub async fn complete_link(
        &self,
        account: &mut Account,
        req: &LinkRequest,
        password: &str,
    ) -> Result<LinkResult> {
        let Some(found) = self.find_link(req).await? else {
            return Err(ClientError::Status(404));
        };
        let mut out = self.open_link(account, req, &found, password).await?;
        while let Next::Part(part) = self.next_part(&out.history, 0).await? {
            if !out.history.take_part(*part, now()) {
                break;
            }
        }
        let username = account.account_id().to_string();
        self.publish_linked(account, &username, &req.device_id)
            .await?;
        // So that the primary can pass on at once what only it is sent (see
        // [`forward_inbound`](Self::forward_inbound)). Best effort: it is said again.
        let _ = self.greet_primary(account, &mut out.history).await;
        Ok(out)
    }

    async fn greet_primary(&self, account: &mut Account, history: &mut History) -> Result<()> {
        let primary = history.self_primary_key().unwrap_or_default().to_string();
        let bundle = self.primary_bundle(account.account_id(), &primary).await?;
        let hello = self.greeting(account, history, Some(&bundle))?;
        self.post_envelope(&hello).await
    }
    pub(crate) fn device_mailbox_from_hash(
        &self,
        username_hash: &str,
        device_id: &str,
    ) -> Result<String> {
        Ok(device_mailbox_hash(username_hash, device_id)
            .ok_or_else(|| ClientError::Protocol("bad device mailbox".into()))?
            .as_str()
            .to_string())
    }
}
