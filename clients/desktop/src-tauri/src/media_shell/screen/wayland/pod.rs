//! The parameters a screen-cast stream is negotiated with, as SPA "pods": PipeWire's
//! typed, 8-byte-aligned binary values. What we can read is written here, and the format
//! the producer settled on is read back.
//!
//! The library's own builder and parser are inline C, which a library opened at run time
//! does not export. Four objects are written and one is read, so they are spelled out, and
//! the tests hold the written ones against what the C builder makes of the same values.

use super::pwffi::{
    PodHeader, DATA_MEM_FD, DATA_MEM_PTR, META_HEADER, META_VIDEO_CROP, META_VIDEO_TRANSFORM,
};
use crate::media_shell::pixels::Order;

const TYPE_ID: u32 = 3;
const TYPE_INT: u32 = 4;
const TYPE_RECTANGLE: u32 = 10;
const TYPE_FRACTION: u32 = 11;
const TYPE_OBJECT: u32 = 15;
const TYPE_CHOICE: u32 = 19;
const OBJECT_FORMAT: u32 = 0x40003;
const OBJECT_BUFFERS: u32 = 0x40004;
const OBJECT_META: u32 = 0x40005;
const CHOICE_RANGE: u32 = 1;
const CHOICE_ENUM: u32 = 3;
const CHOICE_FLAGS: u32 = 4;

const PARAM_ENUM_FORMAT: u32 = 3;
pub(super) const PARAM_FORMAT: u32 = 4;
const PARAM_BUFFERS: u32 = 5;
const PARAM_META: u32 = 6;

const MEDIA_TYPE: u32 = 1;
const MEDIA_SUBTYPE: u32 = 2;
const MEDIA_VIDEO: u32 = 2;
const MEDIA_RAW: u32 = 1;
const VIDEO_FORMAT: u32 = 0x20001;
const VIDEO_SIZE: u32 = 0x20003;
const VIDEO_FRAMERATE: u32 = 0x20004;
const VIDEO_MAX_FRAMERATE: u32 = 0x20005;

/// The fastest useful share. The share's own ladder never goes above it, and a compositor
/// told so copies no frame that would only be thrown away here.
const MAX_CAPTURE_FPS: u32 = 30;
/// The largest side taken. A sanity bound (8K is 7680), not a target: a frame is scaled
/// down to what the encoder is asked for right after it arrives.
pub(super) const MAX_SIDE: u32 = 16_384;
/// The largest picture taken, in pixels: twice an 8K screen, or eight 4K ones.
/// Four bytes each, and several pictures are held at a time.
pub(super) const MAX_PIXELS: u32 = 1 << 26;

/// The 32-bit layouts the conversion takes, by `enum spa_video_format`, most common first
/// (the order is our preference; the producer's list decides). The names are the bytes'
/// order in memory: `BGRx` is B, G, R, X. Alpha is ignored where there is one.
const FORMATS: [(u32, Order); 8] = [
    (8, Order::Bgrx),  // BGRx
    (12, Order::Bgrx), // BGRA
    (7, Order::Rgbx),  // RGBx
    (11, Order::Rgbx), // RGBA
    (9, Order::Xrgb),  // xRGB
    (13, Order::Xrgb), // ARGB
    (10, Order::Xbgr), // xBGR
    (14, Order::Xbgr), // ABGR
];

/// One finished pod, on the 8-byte boundary the library reads it at.
pub(super) struct Pod(Vec<u64>);

impl Pod {
    fn new(bytes: &[u8]) -> Pod {
        let words = bytes.chunks(8).map(|c| {
            let mut word = [0u8; 8];
            word[..c.len()].copy_from_slice(c);
            u64::from_ne_bytes(word)
        });
        Pod(words.collect())
    }

    pub(super) fn as_ptr(&self) -> *const PodHeader {
        self.0.as_ptr().cast()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> Vec<u8> {
        self.0.iter().flat_map(|w| w.to_ne_bytes()).collect()
    }
}

fn value(kind: u32, body: &[u32]) -> Vec<u32> {
    let mut v = vec![4 * body.len() as u32, kind];
    v.extend_from_slice(body);
    v
}

/// A choice: the default first, then the alternatives (or the range's two ends). `N`
/// 32-bit words an item.
fn choice<const N: usize>(choice: u32, kind: u32, items: &[[u32; N]]) -> Vec<u32> {
    let mut body = vec![choice, 0, 4 * N as u32, kind];
    body.extend(items.iter().flatten());
    value(TYPE_CHOICE, &body)
}

fn object(kind: u32, id: u32, props: &[(u32, Vec<u32>)]) -> Pod {
    let mut body = vec![kind, id];
    for (key, value) in props {
        body.extend([*key, 0]);
        body.extend(value);
        if body.len() % 2 == 1 {
            body.push(0); // every property starts on 8 bytes
        }
    }
    let words = value(TYPE_OBJECT, &body);
    Pod::new(
        &words
            .iter()
            .flat_map(|w| w.to_ne_bytes())
            .collect::<Vec<_>>(),
    )
}

/// What we can take: any size, any of [`FORMATS`], and any frame rate — a damage-driven
/// producer says 0 and puts its real limit in the maximum, which is where ours goes.
/// `size` is only the default a choice has to have; the compositor knows the real one.
pub(super) fn formats((width, height): (u32, u32)) -> Pod {
    let mut list = vec![[FORMATS[0].0]]; // the default
    list.extend(FORMATS.iter().map(|(id, _)| [*id]));
    object(
        OBJECT_FORMAT,
        PARAM_ENUM_FORMAT,
        &[
            (MEDIA_TYPE, value(TYPE_ID, &[MEDIA_VIDEO])),
            (MEDIA_SUBTYPE, value(TYPE_ID, &[MEDIA_RAW])),
            (VIDEO_FORMAT, choice(CHOICE_ENUM, TYPE_ID, &list)),
            (
                VIDEO_SIZE,
                choice(
                    CHOICE_RANGE,
                    TYPE_RECTANGLE,
                    &[
                        [width.clamp(1, MAX_SIDE), height.clamp(1, MAX_SIDE)],
                        [1, 1],
                        [MAX_SIDE, MAX_SIDE],
                    ],
                ),
            ),
            (
                VIDEO_FRAMERATE,
                choice(
                    CHOICE_RANGE,
                    TYPE_FRACTION,
                    &[[MAX_CAPTURE_FPS, 1], [0, 1], [1000, 1]],
                ),
            ),
            (
                VIDEO_MAX_FRAMERATE,
                choice(
                    CHOICE_RANGE,
                    TYPE_FRACTION,
                    &[[MAX_CAPTURE_FPS, 1], [1, 1], [MAX_CAPTURE_FPS, 1]],
                ),
            ),
        ],
    )
}

/// Buffers in memory a CPU can read. Without this a compositor may hand over a DMA-BUF,
/// whose bytes can be tiled for the GPU rather than being rows of pixels. Size and stride
/// are left out: a producer pads its rows as it likes.
pub(super) fn buffers() -> Pod {
    object(
        OBJECT_BUFFERS,
        PARAM_BUFFERS,
        &[
            (1, choice(CHOICE_RANGE, TYPE_INT, &[[4], [2], [16]])), // how many
            (2, value(TYPE_INT, &[1])),                             // data blocks in each
            (
                6, // memory types
                choice(
                    CHOICE_FLAGS,
                    TYPE_INT,
                    &[[(1 << DATA_MEM_PTR) | (1 << DATA_MEM_FD)]],
                ),
            ),
        ],
    )
}

/// What a producer may put beside a frame, asked for or not given: whether it is damaged,
/// the part of the buffer that is the picture (GNOME gives a shared window a buffer the
/// size of its monitor), and how it is turned (a rotated monitor under wlroots).
pub(super) fn metas() -> [Pod; 3] {
    [
        (META_HEADER, 32),
        (META_VIDEO_CROP, 16),
        (META_VIDEO_TRANSFORM, 4),
    ]
    .map(|(kind, size)| {
        object(
            OBJECT_META,
            PARAM_META,
            &[(1, value(TYPE_ID, &[kind])), (2, value(TYPE_INT, &[size]))],
        )
    })
}

/// The format a producer settled on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Format {
    pub order: Order,
    pub width: u32,
    pub height: u32,
}

/// Read a negotiated format: `bytes` is the whole pod, header included. Anything that is
/// not raw video in one of [`FORMATS`] at a sane size is an error worth naming; anything
/// malformed ends the read, never runs past the end.
pub(super) fn parse_format(bytes: &[u8]) -> Result<Format, String> {
    let malformed = || "Your desktop described its picture in a way Sona cannot read.".to_string();
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let [size, TYPE_OBJECT, OBJECT_FORMAT, _id, props @ ..] = &words[..] else {
        return Err(malformed());
    };
    // The body holds the two words already taken.
    let len = (*size as usize / 4).checked_sub(2).ok_or_else(malformed)?;
    let mut props = props.get(..len).ok_or_else(malformed)?;
    let (mut video, mut raw, mut format, mut side) = (false, false, None, None);
    while let [key, _flags, size, kind, rest @ ..] = props {
        let n = (*size as usize).div_ceil(4);
        let body = rest.get(..n).ok_or_else(malformed)?;
        // A settled value may still be wrapped as a choice of one: the default is it.
        let (kind, body) = match (*kind, body) {
            (TYPE_CHOICE, [_, _, _, kind, items @ ..]) => (*kind, items),
            (kind, body) => (kind, body),
        };
        match (*key, kind, body) {
            (MEDIA_TYPE, TYPE_ID, [v, ..]) => video = *v == MEDIA_VIDEO,
            (MEDIA_SUBTYPE, TYPE_ID, [v, ..]) => raw = *v == MEDIA_RAW,
            (VIDEO_FORMAT, TYPE_ID, [v, ..]) => format = Some(*v),
            (VIDEO_SIZE, TYPE_RECTANGLE, [w, h, ..]) => side = Some((*w, *h)),
            _ => {}
        }
        // Padded to 8 bytes; the last property may end without it.
        props = rest.get(n + n % 2..).unwrap_or(&[]);
    }
    let (Some(format), Some((width, height)), true, true) = (format, side, video, raw) else {
        return Err(malformed());
    };
    let order = FORMATS.iter().find(|(id, _)| *id == format);
    let Some((_, order)) = order else {
        return Err(format!(
            "Your desktop's pixel format ({format}) is not supported."
        ));
    };
    let sides = 1..=MAX_SIDE;
    if !sides.contains(&width) || !sides.contains(&height) || width * height > MAX_PIXELS {
        return Err(format!("A {width}×{height} picture cannot be shared."));
    }
    Ok(Format {
        order: *order,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(pod: &Pod) -> String {
        pod.bytes().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The written parameters are, byte for byte, what the library's own C builder makes
    /// of the same values (`spa_pod_builder_add_object`, spa 0.2 of PipeWire 1.0.5, on a
    /// little-endian machine).
    #[test]
    #[cfg(target_endian = "little")]
    fn parameters_are_what_the_c_builder_writes() {
        assert_eq!(
            hex(&buffers()),
            "780000000f000000040004000500000001000000000000001c0000001300000001000000\
             000000000400000004000000040000000200000010000000000000000200000000000000\
             040000000400000001000000000000000600000000000000140000001300000004000000\
             0000000004000000040000000600000000000000"
        );
        assert_eq!(
            hex(&metas()[1]),
            "380000000f0000000500040006000000010000000000000004000000030000000200000000\
             000000020000000000000004000000040000001000000000000000"
        );
        // (The reference was made with the largest side at 16384, as here.)
        assert_eq!(
            hex(&formats((640, 480))),
            "280100000f000000030004000300000001000000000000000400000003000000020000000000\
             0000020000000000000004000000030000000100000000000000010002000000000034000000\
             130000000300000000000000040000000300000008000000080000000c000000070000000b00\
             0000090000000d0000000a0000000e0000000000000003000200000000002800000013000000\
             0100000000000000080000000a00000080020000e00100000100000001000000004000000040\
             00000400020000000000280000001300000001000000000000000800\
             00000b0000001e000000010000000000000001000000e80300000100\
             000005000200000000002800000013000000010000000000000008000000\
             0b0000001e0000000100000001000000010000001e00000001000000"
        );
    }

    fn settled(props: &[(u32, Vec<u32>)]) -> Vec<u8> {
        object(OBJECT_FORMAT, PARAM_FORMAT, props).bytes()
    }

    fn plain(format: u32, w: u32, h: u32) -> Vec<(u32, Vec<u32>)> {
        vec![
            (MEDIA_TYPE, value(TYPE_ID, &[MEDIA_VIDEO])),
            (MEDIA_SUBTYPE, value(TYPE_ID, &[MEDIA_RAW])),
            (VIDEO_FORMAT, value(TYPE_ID, &[format])),
            (VIDEO_SIZE, value(TYPE_RECTANGLE, &[w, h])),
            (VIDEO_FRAMERATE, value(TYPE_FRACTION, &[0, 1])),
        ]
    }

    #[test]
    fn a_settled_format_is_read_back() {
        for (id, order) in FORMATS {
            assert_eq!(
                parse_format(&settled(&plain(id, 1366, 768))),
                Ok(Format {
                    order,
                    width: 1366,
                    height: 768
                })
            );
        }
        // Properties we do not know (a colour matrix, an unpadded odd-sized one) are
        // stepped over, and a value still wrapped as a choice is its default.
        let mut props = plain(8, 640, 480);
        props.insert(2, (0x2000f, value(TYPE_ID, &[3])));
        props[3].1 = choice(0, TYPE_ID, &[[7]]);
        assert_eq!(
            parse_format(&settled(&props)).map(|f| f.order),
            Ok(Order::Rgbx)
        );
    }

    #[test]
    fn a_format_we_cannot_take_is_refused_and_a_broken_one_never_overruns() {
        assert!(parse_format(&settled(&plain(2, 640, 480))).is_err(), "I420");
        assert!(parse_format(&settled(&plain(8, 0, 480))).is_err());
        assert!(parse_format(&settled(&plain(8, 640, MAX_SIDE + 1))).is_err());
        // Long or large, but not both: every monitor in one picture, and 8K.
        assert!(parse_format(&settled(&plain(8, MAX_SIDE, 2160))).is_ok());
        assert!(parse_format(&settled(&plain(8, 7680, 4320))).is_ok());
        assert!(parse_format(&settled(&plain(8, MAX_SIDE, MAX_SIDE))).is_err());
        assert!(parse_format(&settled(&plain(8, 640, 480)[..3])).is_err());
        let good = settled(&plain(8, 640, 480));
        // Cut anywhere, and with every size word in turn claiming more than there is.
        for n in 0..good.len() {
            let _ = parse_format(&good[..n]);
        }
        for at in (0..good.len()).step_by(4) {
            for lie in [u32::MAX, u32::MAX - 3, 1 << 31, 7] {
                let mut bad = good.clone();
                bad[at..at + 4].copy_from_slice(&lie.to_ne_bytes());
                let _ = parse_format(&bad);
            }
        }
    }
}
