//! Key proofs at the relay: which signing key an identity key goes with, taken in and served.
//!
//! The relay keeps every identity key in its log with one signing key
//! ([`kt_log::KeyPairs`]). The handlers that append a binding or a roster refuse one that names
//! it with another ([`kt_log::KeyPairs::check`]) before anything is appended or used up for it,
//! and a [`KeyProof`] from the key's holder settles which one that is.
//!
//! Signatures are checked before the state lock is taken, never under it: what goes in under
//! the lock is a [`VerifiedKeyProof`].

use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use kt_log::{
    KeyPair, KeyPath, KeyProof, KeysRefused, ProofOutcome, VerifiedKeyProof, MAX_DEVICES,
};

use super::*;

/// The most proofs one request may bring: a roster's worth.
const MAX_KEY_PROOFS: usize = MAX_DEVICES;

/// The proofs among `offered` that hold and are about one of `pairs`. The others count as not
/// sent: a record stands or falls by the log then, as it does without any.
pub(super) fn proofs_about(offered: &[KeyProof], pairs: &[KeyPair]) -> Vec<VerifiedKeyProof> {
    offered
        .iter()
        .take(MAX_KEY_PROOFS)
        .filter_map(KeyProof::verify)
        .filter(|proof| pairs.contains(&(*proof.identity(), *proof.signing())))
        .collect()
}

/// The answer to a record whose keys are not taken.
pub(super) fn refused_keys(refused: KeysRefused) -> Response {
    let status = match refused {
        KeysRefused::Malformed => StatusCode::BAD_REQUEST,
        KeysRefused::Twice | KeysRefused::Taken => StatusCode::CONFLICT,
    };
    (status, refused.to_string()).into_response()
}

/// Keep `proofs`, in memory and on disk, for keys that are in the log.
pub(super) fn hold_proofs(inner: &mut Inner, proofs: &[VerifiedKeyProof]) -> Vec<ProofOutcome> {
    let outcomes: Vec<ProofOutcome> = proofs
        .iter()
        .map(|proof| inner.kt.pairs_mut().hold(proof))
        .collect();
    let stored: Vec<&KeyProof> = proofs
        .iter()
        .zip(&outcomes)
        .filter(|(_, outcome)| **outcome == ProofOutcome::Stored)
        .map(|(proof, _)| proof.proof())
        .collect();
    if let (Some(db), false) = (&inner.db, stored.is_empty()) {
        // A proof the disk did not take is served until the relay restarts, and then handed
        // over again by its device, as at every unlock.
        let _ = db.put_key_proofs(&stored);
    }
    outcomes
}

#[derive(Deserialize)]
pub struct KeyProofsRequest {
    pub proofs: Vec<KeyProof>,
}

#[derive(Serialize)]
struct KeyProofsResponse {
    /// One per proof, in order: `stored` (held and served from now on, or already), `unknown`
    /// (no such key in the log), `settled` (the key's holder has vouched for another signing
    /// key), `invalid`.
    results: Vec<&'static str>,
}

/// Take key proofs for keys that are in the log already: how an account that registered, or a
/// device that was linked, before it made one hands it in.
///
/// Needs no authentication: a proof is the identity key holder's own statement whoever brings
/// it, and it can only be about keys the log has, one per key, so it cannot be used to fill the
/// relay. Budgeted per client like the other requests that make the relay check signatures.
pub(crate) async fn publish_key_proofs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<KeyProofsRequest>,
) -> Response {
    let Some(key) = client_key(&headers, &state) else {
        return (StatusCode::FORBIDDEN, "no trusted client address").into_response();
    };
    if req.proofs.len() > MAX_KEY_PROOFS {
        return (StatusCode::BAD_REQUEST, "too many proofs").into_response();
    }
    {
        let mut inner = state.lock_inner();
        if let Err(wait) = inner.auth_rate.admit(&format!("keyproof:{key}"), now()) {
            return rate_limited(wait);
        }
    }
    let checked: Vec<Option<VerifiedKeyProof>> = req.proofs.iter().map(KeyProof::verify).collect();
    let valid: Vec<VerifiedKeyProof> = checked.iter().flatten().cloned().collect();
    let mut outcomes = match valid.is_empty() {
        true => Vec::new(),
        false => hold_proofs(&mut state.lock_inner(), &valid),
    }
    .into_iter();
    let results = checked
        .iter()
        .map(|proof| match proof.as_ref().and_then(|_| outcomes.next()) {
            Some(ProofOutcome::Stored | ProofOutcome::Held) => "stored",
            Some(ProofOutcome::Unknown) => "unknown",
            Some(ProofOutcome::Settled) => "settled",
            None => "invalid",
        })
        .collect();
    (StatusCode::OK, Json(KeyProofsResponse { results })).into_response()
}

#[derive(Deserialize)]
pub struct KeyChainQuery {
    /// The identity key to start from: its 32 bytes in base64url without padding.
    pub from_key: String,
}

#[derive(Serialize)]
struct KeyChainResponse {
    /// Bindings of the name, in the log's order, up to the one in force: from the last one to
    /// `from_key`, or from the one `roster` belongs to. Empty if the key was never the name's.
    entries: Vec<KtEntry>,
    /// For a key that was only ever a linked device's: the first roster that lists it.
    #[serde(skip_serializing_if = "Option::is_none")]
    roster: Option<KtRosterEntry>,
    /// The key proofs held for the entries' identity keys and `from_key`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    key_proofs: Vec<KeyProof>,
}

/// How a name got from one identity key to the one it is bound to now, for a client that knows
/// it under the former: whether each change was signed by the key before it (the account's
/// primary device moved) or somebody new claimed the name.
///
/// `422` if the way is longer than [`kt_log::MAX_KEY_CHAIN`]: an answer of its own, not to be
/// taken for "never this name's".
///
/// The entries are signed, each names the one before it, and the client compares the last with
/// the binding it has verified, so they need no proofs of inclusion. Whoever asks names the
/// user and a key of theirs, and an unknown name answers like a known one that never had the
/// key, so this tells nobody which names exist.
pub(crate) async fn kt_chain(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(hash): Path<String>,
    Query(q): Query<KeyChainQuery>,
) -> Response {
    if let Some(denied) = metered(&headers, &state, "kt") {
        return denied;
    }
    let from_key: Option<[u8; 32]> = URL_SAFE_NO_PAD
        .decode(&q.from_key)
        .ok()
        .and_then(|bytes| bytes.try_into().ok());
    let Some(from_key) = from_key else {
        return (StatusCode::BAD_REQUEST, "malformed key").into_response();
    };
    let inner = state.lock_inner();
    let (entries, roster) = match inner.kt.chain_from(&hash, &from_key) {
        KeyPath::Bindings { entries, listed_by } => (entries, listed_by),
        KeyPath::Never => (Vec::new(), None),
        KeyPath::TooLong => {
            return (StatusCode::UNPROCESSABLE_ENTITY, "too many bindings since").into_response();
        }
    };
    let from_key = STANDARD_NO_PAD.encode(from_key);
    let mut named: Vec<&str> = entries.iter().map(|e| e.identity_key.as_str()).collect();
    if roster.is_some() {
        named.push(&from_key);
    }
    let key_proofs = inner.kt.pairs().proofs_for(named);
    drop(inner);
    (
        StatusCode::OK,
        Json(KeyChainResponse {
            entries,
            roster,
            key_proofs,
        }),
    )
        .into_response()
}
