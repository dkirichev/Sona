//! The check of a sticker that came from somebody else.

use super::{MAX_STICKER_BYTES, MAX_STICKER_SIDE};

/// Whether `webp` is a sticker of `w` × `h` pixels as [`super::encode_sticker`] makes them:
/// one still WebP picture, at most [`MAX_STICKER_SIDE`] on either side, of exactly the size
/// that was declared, with no metadata and no other chunk in the file — and one that decodes.
///
/// The bytes are the sender's, so this trusts none of them. The container is read here,
/// field by field; only a file whose every length and size agrees is handed to a decoder,
/// and that decoder is memory-safe.
pub fn check_sticker(webp: &[u8], w: u32, h: u32) -> bool {
    if w == 0 || h == 0 || w > MAX_STICKER_SIDE || h > MAX_STICKER_SIDE {
        return false;
    }
    if webp.len() > MAX_STICKER_BYTES {
        return false;
    }
    container(webp) == Some((w, h)) && decodes(webp, w, h)
}

/// One chunk of the file, and what follows it. `None` when the chunk's length does not fit
/// into what is left, or its padding byte is missing or not zero.
fn chunk(data: &[u8]) -> Option<(&[u8; 4], &[u8], &[u8])> {
    let (head, rest) = data.split_first_chunk::<8>()?;
    let (tag, len) = head.split_first_chunk::<4>()?;
    let len = u32::from_le_bytes(len.try_into().ok()?) as usize;
    if len > rest.len() {
        return None;
    }
    let (body, rest) = rest.split_at(len);
    let rest = match len % 2 {
        0 => rest,
        _ => rest.strip_prefix(&[0])?,
    };
    Some((tag, body, rest))
}

/// The size of the one still picture in `webp`, or `None` for anything else: another
/// format, an animation, metadata, unknown chunks, sizes that disagree, trailing bytes.
fn container(webp: &[u8]) -> Option<(u32, u32)> {
    let (head, body) = webp.split_first_chunk::<12>()?;
    let declared = u32::from_le_bytes(head[4..8].try_into().ok()?) as usize;
    if &head[..4] != b"RIFF" || &head[8..] != b"WEBP" || declared != webp.len() - 8 {
        return None;
    }
    let (tag, first, rest) = chunk(body)?;
    match tag {
        b"VP8 " => rest.is_empty().then(|| lossy_size(first))?,
        b"VP8L" => rest.is_empty().then(|| lossless_size(first))?,
        b"VP8X" => {
            // Flags (transparency is the only one a sticker has), three reserved bytes, then
            // width and height less one, 24 bits each.
            let first: &[u8; 10] = first.try_into().ok()?;
            if first[0] & !0x10 != 0 || first[1..4] != [0; 3] {
                return None;
            }
            let side = |b: &[u8]| 1 + u32::from_le_bytes([b[0], b[1], b[2], 0]);
            let size = (side(&first[4..7]), side(&first[7..10]));
            let pixels = u64::from(size.0) * u64::from(size.1);
            let (tag, picture, rest) = chunk(rest)?;
            let found = match tag {
                b"ALPH" => {
                    // Reserved bits, and a method and pre-processing that exist.
                    let info = *picture.first()?;
                    if info >> 6 != 0 || (info >> 4) & 3 > 1 || info & 3 > 1 {
                        return None;
                    }
                    // Without compression, it is a byte a pixel and nothing else.
                    if info & 3 == 0 && (picture.len() - 1) as u64 != pixels {
                        return None;
                    }
                    let (tag, picture, rest) = chunk(rest)?;
                    (tag == b"VP8 " && rest.is_empty() && first[0] == 0x10)
                        .then(|| lossy_size(picture))?
                }
                b"VP8 " => rest.is_empty().then(|| lossy_size(picture))?,
                b"VP8L" => rest.is_empty().then(|| lossless_size(picture))?,
                _ => None,
            }?;
            (found == size).then_some(size)
        }
        _ => None,
    }
}

/// Size of a lossy picture, from its frame header: a shown key frame, not to be scaled.
fn lossy_size(data: &[u8]) -> Option<(u32, u32)> {
    let (head, rest) = data.split_first_chunk::<10>()?;
    let tag = u32::from_le_bytes([head[0], head[1], head[2], 0]);
    let (key, version, shown, first_part) = (tag & 1 == 0, (tag >> 1) & 7, tag & 16 != 0, tag >> 5);
    if !key || version > 3 || !shown || first_part as usize > rest.len() {
        return None;
    }
    if head[3..6] != [0x9d, 0x01, 0x2a] {
        return None;
    }
    let side = |lo: u8, hi: u8| u32::from(u16::from_le_bytes([lo, hi]));
    let (w, h) = (side(head[6], head[7]), side(head[8], head[9]));
    // The two top bits of each ask the viewer to scale up.
    (w >> 14 == 0 && h >> 14 == 0).then_some((w, h))
}

/// Size of a lossless picture, from its header.
fn lossless_size(data: &[u8]) -> Option<(u32, u32)> {
    let head = data.first_chunk::<5>()?;
    let bits = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
    (head[0] == 0x2f && bits >> 29 == 0).then_some((1 + (bits & 0x3fff), 1 + (bits >> 14 & 0x3fff)))
}

/// Whether the picture data itself can be decoded.
fn decodes(webp: &[u8], w: u32, h: u32) -> bool {
    // What decoding may take is bounded by the size, checked before.
    let Ok(mut decoder) = image_webp::WebPDecoder::new(std::io::Cursor::new(webp)) else {
        return false;
    };
    if decoder.is_animated() || decoder.dimensions() != (w, h) {
        return false;
    }
    let Some(len) = decoder.output_buffer_size() else {
        return false;
    };
    // At most four bytes a pixel, and the pixels are bounded above.
    len <= w as usize * h as usize * 4 && decoder.read_image(&mut vec![0; len]).is_ok()
}
