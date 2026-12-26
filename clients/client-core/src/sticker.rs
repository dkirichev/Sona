//! Stickers: a small picture that travels inside a text message.
//!
//! A sticker is not an uploaded file. Its picture rides in the message's own payload
//! ([`ChatPayload::Text`](crate::wire) and its group, self-sync and forward siblings, field
//! `sticker`), so the relay sees one more sealed message, holds it until it is delivered and
//! never has a copy of its own. Everything else about it is a text message: replies, timers,
//! receipts, forwarding, the unsent queue.
//!
//! `body` is what a client that does not know the field shows ([`FALLBACK`]); one that does
//! shows the picture, and calls it [`LABEL`] wherever a line of text stands for a message.
//!
//! The history keeps a [`StickerRef`] — which picture, and its size — and not the picture:
//! it is one file, written whole on every change. The pictures are the shell's to keep.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

/// What a client that cannot show a sticker shows instead.
pub const FALLBACK: &str = "🖼️ Sticker (update Sona to see it)";

/// What stands for a sticker in a line of text: the chat list, a quote, a notification.
pub const LABEL: &str = "Sticker";

/// The longest side of a sticker, in pixels.
pub const MAX_SIDE: u32 = 512;

/// The largest picture that fits one request to the relay in every payload that can carry it,
/// whatever else is in the message (see the tests: the picture is encoded in base64 three
/// times over on its way out, and the plaintext is padded to a bucket).
pub const MAX_BYTES: usize = 24_000;

/// The largest picture this client makes. A sticker to a group of ten, everyone on two
/// devices, is nineteen copies, and the relay meters the bytes an address may send in a
/// minute: two thirds of what would fit is a whole size of the padding less, and where a
/// sticker is shown nobody can tell the two apart.
pub const MADE_BYTES: usize = 15_800;

/// The wire format's version. Another one is a sticker this build cannot show.
const VERSION: u8 = 1;

/// A sticker with its picture, as it is sent and received. **A received one is only what the
/// sender says**: nothing here looks into the picture, and its declared size may be a lie.
#[derive(Clone, PartialEq, Eq)]
pub struct Sticker {
    pub w: u32,
    pub h: u32,
    /// A WebP file.
    pub webp: Vec<u8>,
}

/// Which picture a message shows, and how large it is.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StickerRef {
    /// SHA-256 of the picture's file, in hex.
    pub hash: String,
    pub w: u32,
    pub h: u32,
}

impl Sticker {
    pub fn reference(&self) -> StickerRef {
        StickerRef {
            hash: hash_of(&self.webp),
            w: self.w,
            h: self.h,
        }
    }
}

/// The name a picture is known by: SHA-256 of its file, in hex.
pub fn hash_of(webp: &[u8]) -> String {
    Sha256::digest(webp)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `text`, or what stands for the sticker it is the fallback of (a quote made by a client that
/// saw only that).
pub fn shown(text: &str) -> &str {
    if text == FALLBACK {
        LABEL
    } else {
        text
    }
}

/// Never the picture's bytes: this ends up in logs.
impl std::fmt::Debug for Sticker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sticker({}x{})", self.w, self.h)
    }
}

/// A sticker on the wire.
#[derive(Serialize, Deserialize)]
struct Wire {
    v: u8,
    w: u32,
    h: u32,
    webp: String,
}

impl Serialize for Sticker {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        Wire {
            v: VERSION,
            w: self.w,
            h: self.h,
            webp: STANDARD.encode(&self.webp),
        }
        .serialize(to)
    }
}

impl Sticker {
    fn from_wire(wire: Wire) -> Option<Self> {
        let side = 1..=MAX_SIDE;
        if wire.v != VERSION || !side.contains(&wire.w) || !side.contains(&wire.h) {
            return None;
        }
        // Decoded only if it can be small enough.
        if wire.webp.len() > MAX_BYTES.div_ceil(3) * 4 {
            return None;
        }
        let webp = STANDARD.decode(&wire.webp).ok()?;
        (!webp.is_empty() && webp.len() <= MAX_BYTES).then_some(Self {
            w: wire.w,
            h: wire.h,
            webp,
        })
    }
}

/// Reads the optional field of a payload. Whatever is there that is not a sticker this build
/// can show — a later version of the format, a damaged or an oversized one — reads as none,
/// and the message is its text: a field that fails to parse would take the whole message with
/// it.
pub(crate) fn lenient<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Sticker>, D::Error> {
    let value = serde_json::Value::deserialize(from)?;
    Ok(serde_json::from_value::<Wire>(value)
        .ok()
        .and_then(Sticker::from_wire))
}

/// Reads a list of them, without what is none.
pub(crate) fn lenient_all<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<Sticker>, D::Error> {
    let all = Vec::<Wire>::deserialize(from)?;
    Ok(all.into_iter().filter_map(Sticker::from_wire).collect())
}

#[cfg(test)]
#[path = "sticker_tests.rs"]
mod tests;
