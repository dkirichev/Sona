//! Handing the chats to a device that is being linked, over the relay (`history::handover` has
//! what is handed over and in which order).
//!
//! Three kinds of piece lie on the relay, each at an id nobody else can guess:
//!
//! * the **pointer**, where the link code says, sealed under the code's secret: the account's
//!   name and where the next one is. As it always was;
//! * the **opener**, sealed under the account's password *and* the code's secret, exactly as the
//!   whole history used to be: it holds the key of the parts;
//! * the **parts**, sealed under that key, at ids made from it.
//!
//! So the password still stands between a stolen code and the chats, and the relay still sees
//! sealed pieces it cannot put to an account. A device that opened the opener keeps the key, as
//! it keeps the chats; showing that it has it is what lets it ask for them again.

use hkdf::Hkdf;
use sha2::Sha256;

use super::*;
use crate::api::keyproof::own_key_proof;
use crate::history::handover::{Asked, Part, PictureOf, Piece, Run, Taking};

/// A new device that takes the chats in parts says so with this in its link code.
pub(super) const PARTS: u8 = 1;

/// The most the relay keeps in one piece.
const MOST_IN_A_PIECE: usize = 32 * 1024 * 1024;

/// The opener.
#[derive(Serialize, Deserialize)]
struct Opener {
    /// What the parts are sealed under.
    handover: String,
}

/// Where the pointer led: the account, and the opener or (from an older primary) the whole
/// history, still sealed.
pub struct FoundLink {
    prov: Provisioning,
    /// `None`: it is not kept any more.
    sealed: Option<Vec<u8>>,
}

impl std::fmt::Debug for FoundLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FoundLink(there: {})", self.sealed.is_some())
    }
}

/// What a look for the next part found.
#[derive(Debug)]
pub enum Next {
    Part(Box<Part>),
    /// An older primary has put down everything in one piece, which takes the password.
    Password,
    Nothing,
}

pub(super) fn from_key(key: &str, what: &str, len: usize) -> Option<String> {
    let secret = csync::link_secret_from_b64(key)?;
    let mut out = vec![0u8; len];
    Hkdf::<Sha256>::new(None, &secret)
        .expand(what.as_bytes(), &mut out)
        .ok()?;
    Some(out.iter().map(|b| format!("{b:02x}")).collect())
}

/// Where part `n` of run `run` is.
fn part_id(key: &str, run: u32, n: u32) -> Result<String> {
    from_key(key, &format!("sona-handover-part-v1|{run}|{n}"), 16).ok_or_else(bad_key)
}

/// What shows that whoever asks for the chats to be put under `new` has the key `key`.
pub(crate) fn shows(key: &str, new: &str) -> Option<String> {
    from_key(key, &format!("sona-handover-again-v1|{new}"), 32)
}

/// What a linked device seals the chats with that its primary asks it for under `new`: `key` is what
/// it got with the password, so nobody else can.
fn for_the_primary(key: &str, new: &str) -> Option<String> {
    let hex = from_key(key, &format!("sona-handover-back-v1|{new}"), 32)?;
    let mut both = [0u8; 32];
    for (i, b) in both.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(csync::link_secret_b64(&both))
}

fn bad_key() -> ClientError {
    ClientError::Protocol("bad link secret".into())
}

fn sealed_under(key: &str, plain: &[u8]) -> Result<Vec<u8>> {
    let key = csync::link_secret_from_b64(key).ok_or_else(bad_key)?;
    csync::seal_provisioning(&key, plain).map_err(|e| ClientError::Crypto(e.to_string()))
}

fn as_text(sealed: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.encode(sealed)
}

impl Piece {
    fn new(id: String, sealed: &[u8]) -> Self {
        let sealed = as_text(sealed);
        Self { id, sealed }
    }

    /// `plain` for whoever has the key.
    pub(super) fn sealed_under(id: String, key: &str, plain: &[u8]) -> Result<Self> {
        Ok(Self::new(id, &sealed_under(key, plain)?))
    }

    /// The bytes that go on the relay.
    pub fn bytes(&self) -> Vec<u8> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        STANDARD.decode(&self.sealed).unwrap_or_default()
    }
}

impl Run {
    /// The next part as it goes on the relay, and its place there. `None` after the last.
    pub fn next_piece(&mut self, picture: PictureOf<'_>) -> Option<Result<(String, Vec<u8>)>> {
        let part = self.next_part(picture)?;
        let plain = serde_json::to_vec(&part).expect("Part serializes");
        let id = part_id(&self.key, part.run, part.n);
        Some(id.and_then(|id| Ok((id, sealed_under(&self.key, &plain)?))))
    }

    /// What goes on the relay after the first part: what opens it.
    pub fn openers(&self) -> &[Piece] {
        &self.opens
    }
}

impl History {
    /// (Primary) `req` is approved, with the account's password: from now on the new device has
    /// its chats to come. Nothing is on the relay yet. Its place in the list of devices is
    /// [`Client::enroll_device`]'s.
    pub fn start_handover(
        &mut self,
        account: &Account,
        req: &LinkRequest,
        password: &str,
    ) -> Result<()> {
        let (key, opener) = opener(random_hex_id(), &req.link_secret_b64, password)?;
        let pointer = Provisioning {
            username: account.account_id().to_string(),
            history_sync_id: opener.id.clone(),
            primary_key: account.ratchet_ref().identity_key(),
        };
        let pointer = serde_json::to_vec(&pointer).expect("Provisioning serializes");
        let pointer = sealed_under(&req.link_secret_b64, &pointer)?;
        let pointer = Piece::new(req.provisioning_id.clone(), &pointer);
        // The pointer last: whoever finds it finds the rest.
        let opens = vec![opener, pointer];
        self.hand_over_to(&req.record.identity_key, key, opens, now());
        Ok(())
    }

    /// (Primary) Our device `device` asked for its chats again and could not show the key it got
    /// when it was linked, and the account's password was typed for it here.
    pub fn answer_handover(
        &mut self,
        device: &str,
        provisioning_id: &str,
        code_b64: &str,
        password: &str,
    ) -> Result<()> {
        let (key, opener) = opener(provisioning_id.to_string(), code_b64, password)?;
        self.hand_over_to(device, key, vec![opener], now());
        // (Its request is a word from it.)
        self.heard_from_linked(device, now());
        Ok(())
    }

    /// (Primary) Our device `device` asked for its chats again
    /// ([`InboundEvent::HandoverAsked`]). True if it is given them; false if a password has to
    /// decide, as it does for a device that was linked by an older version.
    pub fn grant_handover(
        &mut self,
        device: &str,
        key: &str,
        shown: &str,
        since: Option<u64>,
    ) -> bool {
        let known = |old: &str| shows(old, key).is_some_and(|s| s == shown);
        if self.self_primary_key() != Some(device) || self.is_primary_device() {
            return self.handover_asked(device, known, key, since, now());
        }
        let ours = self.taking().and_then(|t| for_the_primary(&t.key, key));
        ours.is_some_and(|key| self.handover_asked(device, known, &key, since, now()))
    }
}

/// A new key for the parts, and the piece that opens them, for `id`.
fn opener(id: String, code_b64: &str, password: &str) -> Result<(String, Piece)> {
    let code = csync::link_secret_from_b64(code_b64).ok_or_else(bad_key)?;
    let handover = csync::link_secret_b64(&csync::generate_link_secret());
    let opener = Opener {
        handover: handover.clone(),
    };
    let opener = serde_json::to_vec(&opener).expect("Opener serializes");
    let sealed = csync::seal_history(password, &code, &opener)
        .map_err(|e| ClientError::Crypto(e.to_string()))?;
    Ok((handover, Piece::new(id, &sealed)))
}

impl LinkRequest {
    /// Does the new device take its chats in parts?
    pub fn takes_parts(&self) -> bool {
        self.parts >= PARTS
    }
}

impl Client {
    /// Put a sealed piece at `id`. One that is there already is the same one: the answer to an
    /// earlier attempt was lost.
    pub async fn put_piece(&self, id: &str, sealed: Vec<u8>) -> Result<()> {
        let resp = self
            .bulk
            .put(format!("{}/v1/sync/{id}", self.base_url))
            .body(sealed)
            .send()
            .await?;
        if resp.status().as_u16() == 409 {
            return Ok(());
        }
        crate::ensure_ok(resp).await
    }

    /// The piece at `id`, of `most` bytes, or `None` if there is none.
    pub(super) async fn get_piece(&self, id: &str, most: usize) -> Result<Option<Vec<u8>>> {
        let mut resp = self
            .http
            .get_once(format!("{}/v1/sync/{id}", self.base_url))
            .send()
            .await?;
        match resp.status().as_u16() {
            404 => return Ok(None),
            _ if resp.status().is_success() => {}
            other => return Err(ClientError::Status(other)),
        }
        let mut piece = Vec::new();
        while let Some(some) = resp.chunk().await? {
            piece.extend_from_slice(&some);
            if piece.len() > most {
                return Err(ClientError::Protocol("a piece is too large".into()));
            }
        }
        Ok(Some(piece))
    }

    /// (Primary) Everything that is due to devices linked here, one part after the other, with
    /// the history held throughout. A shell does the same without holding it.
    pub async fn hand_over(&self, history: &mut History, now: u64) -> Result<()> {
        while let Some(mut run) = history.begin_handover(now) {
            let mut first = true;
            while let Some(piece) = run.next_piece(&|_| None) {
                let (id, sealed) = piece?;
                self.put_piece(&id, sealed).await?;
                if std::mem::take(&mut first) {
                    for opener in run.openers() {
                        self.put_piece(&opener.id, opener.bytes()).await?;
                    }
                    history.handover_opened(&run);
                }
            }
            history.handover_out(&run);
        }
        Ok(())
    }

    /// (New device) Has the primary approved `req`? `None`: not yet.
    pub async fn find_link(&self, req: &LinkRequest) -> Result<Option<FoundLink>> {
        let code = csync::link_secret_from_b64(&req.link_secret_b64).ok_or_else(bad_key)?;
        let Some(pointer) = self
            .get_piece(&req.provisioning_id, MOST_IN_A_PIECE)
            .await?
        else {
            return Ok(None);
        };
        let pointer = csync::open_provisioning(&code, &pointer)
            .map_err(|_| ClientError::Crypto("provisioning decrypt failed".into()))?;
        let prov: Provisioning =
            serde_json::from_slice(&pointer).map_err(|e| ClientError::Protocol(e.to_string()))?;
        let sealed = self
            .get_piece(&prov.history_sync_id, MOST_IN_A_PIECE)
            .await?;
        Ok(Some(FoundLink { prov, sealed }))
    }

    /// (New device) Open what was found with the account's password, and become the device `req`
    /// asked to be: with the first part of the chats if it is there, with all of them from an
    /// older primary. [`ClientError::WrongPassword`] leaves everything as it was.
    ///
    /// Nothing of this device is on the relay after this: the caller writes the history and the
    /// vault first.
    pub async fn open_link(
        &self,
        account: &Account,
        req: &LinkRequest,
        found: &FoundLink,
        password: &str,
    ) -> Result<LinkResult> {
        let code = csync::link_secret_from_b64(&req.link_secret_b64).ok_or_else(bad_key)?;
        let mut history = History::new();
        // (First of all: what it takes in, it takes as a linked device.)
        history.set_self_device(&req.device_id, false);
        let mut history_synced = false;
        let (mut stickers, mut own_stickers) = (Vec::new(), Vec::new());
        if let Some(sealed) = &found.sealed {
            let plain = csync::open_history(password, &code, sealed)
                .map_err(|_| ClientError::WrongPassword)?;
            history_synced = true;
            if let Ok(opener) = serde_json::from_slice::<Opener>(&plain) {
                history.begin_taking(Taking::new(opener.handover, now()));
                // It is there: it went out before what led here.
                if let Next::Part(mut part) = self.next_part(&history, 0).await? {
                    stickers = std::mem::take(&mut part.stickers);
                    own_stickers = std::mem::take(&mut part.mine);
                    if let Some(base) = part.base() {
                        history.take_own(base);
                    }
                    history.take_part(*part, now());
                }
            } else if let Some(imported) = History::import_plaintext(&plain) {
                history.take_own(&imported);
                history.merge_from(&imported);
                history.begin_taking(Taking::without_key(false, now()));
            }
        } else {
            history.begin_taking(Taking::without_key(true, now()));
        }
        let username = &found.prov.username;
        if account.account_id() != username {
            return Err(ClientError::Protocol(
                "the code was approved for another account".into(),
            ));
        }
        // Our own roster is pinned, so that our other devices are known as ours.
        history.set_self_primary_key(&found.prov.primary_key);
        let me = self.resolve_account_devices(&mut history, username).await?;
        if me.primary_key == found.prov.primary_key {
            history.adopt_self(&me);
        }
        Ok(LinkResult {
            history,
            history_synced,
            stickers,
            own_stickers,
        })
    }

    /// (New device) Look for the part of the chats that comes next; `attempt` counts the looks
    /// that found nothing since the last that did.
    pub async fn next_part(&self, history: &History, attempt: u32) -> Result<Next> {
        let Some(taking) = history.taking().filter(|t| t.waits()) else {
            return Ok(Next::Nothing);
        };
        self.look_for_part(taking, attempt).await
    }

    /// [`next_part`](Self::next_part) for a caller that does not hold the history.
    pub async fn look_for_part(&self, taking: &Taking, attempt: u32) -> Result<Next> {
        // Only when the next one is not there is a later run looked for: one that is there comes
        // after this one.
        let places = taking.has_key().then(|| taking.where_to_look(attempt));
        for (run, n) in places.into_iter().flatten() {
            let Some(sealed) = self
                .get_piece(&part_id(&taking.key, run, n)?, MOST_IN_A_PIECE)
                .await?
            else {
                continue;
            };
            let key = csync::link_secret_from_b64(&taking.key).ok_or_else(bad_key)?;
            let plain = csync::open_provisioning(&key, &sealed)
                .map_err(|_| ClientError::Crypto("a part of the history does not open".into()))?;
            let part: Part =
                serde_json::from_slice(&plain).map_err(|e| ClientError::Protocol(e.to_string()))?;
            if (part.run, part.n) != (run, n) {
                return Err(ClientError::Protocol("a part out of its place".into()));
            }
            return Ok(Next::Part(Box::new(part)));
        }
        if let Some(asked) = taking.asked().filter(|a| !a.there) {
            // (Whether, not what: it can be large, and takes the password.)
            let there = self
                .http
                .get_once(format!(
                    "{}/v1/sync/{}",
                    self.base_url, asked.provisioning_id
                ))
                .send()
                .await?;
            if there.status().is_success() {
                return Ok(Next::Password);
            }
        }
        Ok(Next::Nothing)
    }

    /// The keys to begin a session with the account's primary device with, for
    /// [`greeting`](Self::greeting) and [`asking`](Self::asking); `None` if there is a session.
    pub async fn primary_bundle(
        &self,
        username: &str,
        primary: &str,
    ) -> Result<protocol_types::PreKeyBundle> {
        let mailbox = self.device_mailbox(username, PRIMARY_DEVICE_ID)?;
        self.fetch_device_bundle(&mailbox, primary).await
    }

    /// Is there a session with the primary, for what is said to it?
    pub fn knows_primary(account: &Account, history: &History) -> bool {
        let primary = history.self_primary_key();
        primary.is_some_and(|key| account.ratchet_ref().has_session(key))
    }

    /// `payload` for the primary, over a session begun with `bundle` if there is none yet.
    fn for_primary(
        &self,
        account: &mut Account,
        history: &History,
        bundle: Option<&protocol_types::PreKeyBundle>,
        payload: &ChatPayload,
    ) -> Result<Envelope> {
        let primary = history
            .self_primary_key()
            .ok_or_else(|| ClientError::Protocol("no primary device is known".into()))?;
        let ours = |b: &&protocol_types::PreKeyBundle| b.identity_key == primary;
        if let Some(bundle) = bundle.filter(ours) {
            if !account.ratchet_ref().has_session(primary) {
                let begun = account.ratchet().establish_outbound(bundle);
                begun.map_err(|e| ClientError::Crypto(e.to_string()))?;
            }
        }
        let mailbox = self.device_mailbox(account.account_id(), PRIMARY_DEVICE_ID)?;
        seal_payload_to(account, &mailbox, primary, payload, &random_msg_id())
    }

    /// (New device) The first word to the primary: it then has a session with this device,
    /// passes on what only it is sent, and puts together what came to it alone while this one
    /// was being linked. Network-free: the caller sees to it that it goes out.
    pub fn greeting(
        &self,
        account: &mut Account,
        history: &mut History,
        bundle: Option<&protocol_types::PreKeyBundle>,
    ) -> Result<Envelope> {
        let hello = ChatPayload::SelfSeen {
            peer_key: String::new(),
            ids: Vec::new(),
        };
        let env = self.for_primary(account, history, bundle, &hello)?;
        history.greeted();
        Ok(env)
    }

    /// Ask our device with the key `of` for the chats again: a linked one the primary, for everything
    /// or for what is new since `since` (unix seconds), the primary a linked one for what is new. A
    /// primary that knows the key this device got when it was
    /// linked puts them down by itself; any other asks its user for the password. Network-free,
    /// as [`greeting`](Self::greeting).
    pub fn asking(
        &self,
        account: &mut Account,
        history: &mut History,
        bundle: Option<&protocol_types::PreKeyBundle>,
        of: Option<&str>,
        since: Option<u64>,
    ) -> Result<Envelope> {
        let key = csync::link_secret_b64(&csync::generate_link_secret());
        let provisioning_id = random_hex_id();
        let shown = history.taking().and_then(|t| shows(&t.key, &key));
        let payload = ChatPayload::SyncRequest {
            provisioning_id: provisioning_id.clone(),
            link_secret_b64: key.clone(),
            shown: Some(shown.unwrap_or_default()),
            since,
        };
        let mut under = key.clone();
        let env = match of.filter(|key| history.self_primary_key() != Some(key)) {
            Some(key) => {
                let shared = history.key_shared_with(key);
                under = shared
                    .and_then(|shared| for_the_primary(shared, &under))
                    .ok_or_else(|| ClientError::Protocol("it never had the password".into()))?;
                let me = account.account_id().to_string();
                let ours = history.pinned_roster(&me);
                let mut ours = ours.into_iter().flat_map(|r| &r.devices);
                let device = ours.find(|d| d.identity_key == key);
                let device = device.ok_or_else(|| ClientError::Protocol("not ours".into()))?;
                let mailbox = self.device_mailbox(&me, &device.device_id)?;
                seal_payload_to(account, &mailbox, key, &payload, &random_msg_id())?
            }
            None => self.for_primary(account, history, bundle, &payload)?,
        };
        let asked = Asked {
            provisioning_id,
            link_secret_b64: key.clone(),
            there: false,
        };
        history.begin_taking(Taking::asked_for(under, asked, since.is_none(), now()));
        Ok(env)
    }

    /// (Linked device) What was asked for is there and takes the password: open it. True if all
    /// of the chats were in it; otherwise the parts follow.
    pub async fn open_asked(&self, history: &mut History, password: &str) -> Result<bool> {
        let asked = history.taking().and_then(|t| t.asked()).cloned();
        let Some(asked) = asked else {
            return Err(ClientError::Protocol("nothing was asked for".into()));
        };
        let code = csync::link_secret_from_b64(&asked.link_secret_b64).ok_or_else(bad_key)?;
        let Some(sealed) = self
            .get_piece(&asked.provisioning_id, MOST_IN_A_PIECE)
            .await?
        else {
            return Err(ClientError::Status(404));
        };
        let plain = csync::open_history(password, &code, &sealed)
            .map_err(|_| ClientError::WrongPassword)?;
        if let Ok(opener) = serde_json::from_slice::<Opener>(&plain) {
            history.begin_taking(Taking::new(opener.handover, now()));
            return Ok(false);
        }
        let all = History::import_plaintext(&plain)
            .ok_or_else(|| ClientError::Protocol("malformed history".into()))?;
        history.merge_from(&all);
        history.took_it_whole(now());
        Ok(true)
    }

    /// (New device) What the relay is to know of this device: its key proof, and one-time keys.
    pub(super) async fn publish_linked(
        &self,
        account: &mut Account,
        username: &str,
        device_id: &str,
    ) -> Result<()> {
        // Our key proof: whoever looks the account up can check this device's keys from now on.
        // Best effort (an older relay takes none); every unlock looks after it again.
        if let Some(proof) = own_key_proof(account) {
            let _ = self.publish_key_proof(&proof).await;
        }
        self.replenish_device_keys(account, username, device_id, 20)
            .await?;
        Ok(())
    }
}
