//! How large a picture is once it is drawn. A file of a few kilobytes can hold one that takes
//! gigabytes, so its header is read before it is given to anything that draws it.

/// Dots of a picture in a chat, at most (a phone's camera makes up to 8192 by 6144).
pub const MAX_DOTS: u64 = 51_000_000;
/// The longer side of a person's or a group's picture, at most. (The app makes them 256.)
pub const MAX_FACE_SIDE: u32 = 1024;
/// Nothing shorter is a picture.
const SHORTEST: usize = 24;

fn at<const N: usize>(b: &[u8], from: usize) -> Option<[u8; N]> {
    b.get(from..from.checked_add(N)?)?.try_into().ok()
}
fn be16(b: &[u8], i: usize) -> Option<u32> {
    at(b, i).map(|v| u16::from_be_bytes(v).into())
}
fn le16(b: &[u8], i: usize) -> Option<u32> {
    at(b, i).map(|v| u16::from_le_bytes(v).into())
}
fn le24(b: &[u8], i: usize) -> Option<u32> {
    at::<3>(b, i).map(|v| u32::from_le_bytes([v[0], v[1], v[2], 0]))
}
fn be32(b: &[u8], i: usize) -> Option<u32> {
    at(b, i).map(u32::from_be_bytes)
}

/// Width and height of the picture in `b`, by what it is and not by what it is called. `None`: it
/// is of no kind the app shows, or its header cannot be read.
pub fn size(b: &[u8]) -> Option<(u32, u32)> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        // (Another part in front of the header is an error, which not everything minds.)
        let first = b.get(12..16) == Some(b"IHDR");
        return first.then_some((be32(b, 16)?, be32(b, 20)?));
    }
    if b.starts_with(b"GIF8") {
        return gif(b);
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return webp(b);
    }
    if b.starts_with(&[0xff, 0xd8]) {
        return jpeg(b);
    }
    if b.starts_with(b"BM") {
        if at(b, 14).map(u32::from_le_bytes)? == 12 {
            return Some((le16(b, 18)?, le16(b, 20)?));
        }
        let side = |i| at(b, i).map(|v| i32::from_le_bytes(v).unsigned_abs());
        return Some((side(18)?, side(22)?));
    }
    None // (AVIF too: what it says of its size is not what is drawn.)
}

/// The first picture may be larger than the screen it says it is for: then it counts. Whatever is
/// in front of it has to be as it should be: other things are read in several ways.
fn gif(b: &[u8]) -> Option<(u32, u32)> {
    let table = |flags: u8| match flags & 0x80 {
        0 => 0,
        _ => 3usize << ((flags & 7) + 1),
    };
    let screen = (le16(b, 6)?, le16(b, 8)?);
    let mut i = 13 + table(*b.get(10)?);
    while *b.get(i)? == 0x21 {
        let repeats = matches!(b.get(i + 3..i + 14), Some(b"NETSCAPE2.0" | b"ANIMEXTS1.0"));
        let fits = |n: u8| match *b.get(i + 1)? {
            0xf9 => Some(n == 4),
            0xff if repeats => Some(n >= 3),
            _ => Some(true),
        };
        let mut at = i + 2;
        while let n @ 1.. = *b.get(at)? {
            if !fits(n)? {
                return None;
            }
            at += 1 + usize::from(n);
        }
        if b[i + 1] == 0xf9 && at != i + 7 {
            return None;
        }
        i = at + 1;
    }
    if b[i] != 0x2c {
        return None;
    }
    let side = |from, len| Some(le16(b, i + from)? + le16(b, i + len)?);
    let (w, h) = (side(1, 5)?, side(3, 7)?);
    Some((screen.0.max(w), screen.1.max(h)))
}

fn webp(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8X" => Some((le24(b, 24)? + 1, le24(b, 27)? + 1)),
        b"VP8L" => {
            let bits = at(b, 21).map(u32::from_le_bytes)?;
            Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        b"VP8 " => Some((le16(b, 26)? & 0x3fff, le16(b, 28)? & 0x3fff)),
        _ => None,
    }
}

fn jpeg(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    loop {
        // (What stands between two parts is passed over, as whatever draws it does.)
        while *b.get(i)? != 0xff || matches!(b.get(i + 1)?, 0 | 0xff) {
            i += 1;
        }
        match *b.get(i + 1)? {
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                return Some((be16(b, i + 7)?, be16(b, i + 5)?));
            }
            0x01 | 0xd0..=0xd8 => i += 2,
            0xd9 | 0xda => return None,
            _ => i += 2 + usize::try_from(be16(b, i + 2)?).ok()?.max(2),
        }
    }
}

/// Can the picture in `b` be shown in a chat?
pub fn can_be_shown(b: &[u8]) -> bool {
    size(b).is_some_and(|(w, h)| w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_DOTS)
}

/// Can the picture in `b` be somebody's?
pub(crate) fn can_be_a_face(b: &[u8]) -> bool {
    let fits = |(w, h): (u32, u32)| w.max(h) <= MAX_FACE_SIDE;
    b.len() < SHORTEST || size(b).is_some_and(fits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let head = [&b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR"[..], &w.to_be_bytes()];
        [&head.concat()[..], &h.to_be_bytes(), &[8, 6, 0, 0, 0]].concat()
    }

    fn webp_of(kind: &[u8; 4], rest: &[u8]) -> Vec<u8> {
        [&b"RIFF\0\0\0\0WEBP"[..], kind, &[0; 4], rest].concat()
    }

    #[test]
    fn every_kind_says_how_large_it_is() {
        assert_eq!(size(&png(640, 480)), Some((640, 480)));
        let bits = (639u32 | (479 << 14)).to_le_bytes();
        let lossless = webp_of(b"VP8L", &[&[0x2f][..], &bits].concat());
        assert_eq!(size(&lossless), Some((640, 480)));
        let more = webp_of(b"VP8X", &[0, 0, 0, 0, 0x7f, 2, 0, 0xdf, 1, 0]);
        assert_eq!(size(&more), Some((640, 480)));
        let lossy = webp_of(b"VP8 ", &[0, 0, 0, 0x9d, 1, 0x2a, 0x80, 2, 0xe0, 1]);
        assert_eq!(size(&lossy), Some((640, 480)));
        // A part before it, a filler, and the frame itself.
        let jpeg = [
            &[0xff, 0xd8, 0xff, 0xe0, 0, 4, 0xff, 0xc0, 0xff, 0xff, 0xc2][..],
            &[0, 17, 8, 1, 0xe0, 2, 0x80, 3],
        ];
        assert_eq!(size(&jpeg.concat()), Some((640, 480)));
        let mut bmp = [&b"BM"[..], &[0; 12], &40u32.to_le_bytes()].concat();
        bmp.extend(640i32.to_le_bytes());
        bmp.extend((-480i32).to_le_bytes());
        assert_eq!(size(&bmp), Some((640, 480)));
        // (Its screen is 1 by 1, the picture on it is not.)
        let gif = [
            &b"GIF89a\x01\0\x01\0\x80\0\0"[..],
            &[0; 6],
            &[0x21, 0xf9, 4, 0, 0, 0, 0, 0],
            b"\x21\xfe\x07nothing\0",
            b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0",
            &[0x2c, 0, 0, 0, 0, 0x80, 2, 0xe0, 1, 0],
        ];
        assert_eq!(size(&gif.concat()), Some((640, 480)));
    }

    /// What can be read in two ways is not shown at all.
    #[test]
    fn a_header_that_is_not_where_it_belongs_counts_for_nothing() {
        let mut other_first = png(1, 1);
        other_first[12..16].copy_from_slice(b"prVt");
        assert_eq!(size(&other_first), None);
        let small = [0x2c, 0, 0, 0, 0, 1, 0, 1, 0];
        let gif = |before: &[u8]| {
            let whole = [&b"GIF89a\x01\0\x01\0\0\0\0"[..], before, &small].concat();
            size(&whole)
        };
        assert_eq!(gif(b"\x21\xf9\x04\0\0\0\0\0"), Some((1, 1)));
        for odd in [
            &b"\x21\xf9\0"[..],
            b"\x21\xf9\x05\0\0\0\0\0\0",
            b"\x21\xf9\x04\0\0\0\0\x04\0\0\0\0\0",
            b"\x21\xff\x0bNETSCAPE2.0\x01\x01\0",
            b"\x3b",
            b"\0",
        ] {
            assert_eq!(gif(odd), None, "{odd:?}");
        }
        // A container says one size, and what is in it has another.
        let avif = [&b"\0\0\0\x14ftypavif\0\0\0\0mif1"[..], b"ispe", &[0; 8]].concat();
        assert_eq!(size(&avif), None);
    }

    #[test]
    fn one_that_takes_too_much_to_draw_is_not_drawn() {
        assert!(can_be_shown(&png(8064, 6048)) && can_be_shown(&png(8192, 6144)));
        assert!(!can_be_shown(&png(23_000, 23_000)));
        assert!(!can_be_shown(&png(u32::MAX, u32::MAX)));
        assert!(!can_be_shown(&png(0, 5)));
        assert!(!can_be_shown(b"a text that is called picture.png"));
        assert!(can_be_a_face(&png(256, 256)) && can_be_a_face(&png(1024, 900)));
        assert!(!can_be_a_face(&png(1025, 2)));
        assert!(!can_be_a_face(b"\0\0\x01\0 an icon of some unknown size"));
    }

    #[test]
    fn a_header_that_is_cut_off_or_nonsense_is_no_picture() {
        for whole in [
            png(5, 5),
            webp_of(b"VP8X", &[0; 10]),
            b"GIF89a\x01\0\x01\0\xff\0\0\x21\xf9\xff\xff".to_vec(),
            vec![0xff, 0xd8, 0xff, 0xe0, 0xff, 0xff],
            vec![0xff; 40],
            b"BM\0\0\0\0\0\0\0\0\0\0\0\0\x28\0\0\0".to_vec(),
        ] {
            for n in 0..whole.len() {
                size(&whole[..n]);
            }
        }
        assert_eq!(size(&[0xff, 0xd8, 0xff, 0xe0, 0, 0]), None);
    }
}
