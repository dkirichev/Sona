//! When a frame was captured, carried inside the frame.
//!
//! The receiver cannot smooth what it cannot time. Frames leave the sender at whatever
//! moments capture, the encoder and the uplink gate allow, and reach the far end at
//! whatever moments the network allows; from the arrival times alone there is no telling
//! a frame that was *sent* late from one that *travelled* slowly, and only the second
//! kind should be held back to even out the motion. So each access unit carries its
//! capture time, in milliseconds on the sender's own clock, and [`super::playout`] works
//! in differences of those — no clock is ever compared with another.
//!
//! It rides as an H.264 **SEI** message (user-data-unregistered, type 5): a NAL unit
//! decoders are required to skip when they do not recognise its UUID. That is what makes
//! this free to ship. A client from before this existed feeds the whole access unit to
//! its decoder exactly as it always did and never knows the stamp was there — which the
//! tests check against the real decoder rather than against the spec.
//!
//! Every byte of the unit is non-zero by construction: the UUID is ASCII and the time is
//! written in seven-bit groups with the top bit set. So no start code can appear inside
//! it and no emulation-prevention bytes are ever needed, on the way in or out.

/// `start code || NAL header (SEI) || payload type 5 || payload size`.
const HEAD: [u8; 7] = [0, 0, 0, 1, 0x06, 0x05, PAYLOAD as u8];
/// Identifies the message as ours. ASCII, so it contains no zero byte.
const UUID: [u8; 16] = *b"SonaCaptureStamp";
/// Format of what follows the UUID. Bumped if the layout ever changes; a receiver that
/// does not know the version ignores the stamp, which costs it smoothing and nothing else.
const VERSION: u8 = 1;
/// Seven-bit groups needed for a `u32`.
const GROUPS: usize = 5;
const PAYLOAD: usize = UUID.len() + 1 + GROUPS;
/// The whole unit, including the RBSP stop bit.
pub(crate) const LEN: usize = HEAD.len() + PAYLOAD + 1;

/// Put `ms` in front of an encoded access unit.
pub(crate) fn attach(ms: u32, access_unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(LEN + access_unit.len());
    out.extend_from_slice(&HEAD);
    out.extend_from_slice(&UUID);
    out.push(VERSION);
    for group in (0..GROUPS).rev() {
        out.push(0x80 | ((ms >> (7 * group)) & 0x7f) as u8);
    }
    out.push(0x80); // rbsp_trailing_bits
    out.extend_from_slice(access_unit);
    out
}

/// The capture time an access unit carries, if it carries one of ours.
///
/// Only ever looks at the front of the unit, where [`attach`] put it. Anything else —
/// no stamp, another sender's SEI, a version from the future — is `None`, and the frame
/// is simply shown as it arrives.
pub(crate) fn read(access_unit: &[u8]) -> Option<u32> {
    let unit = access_unit.get(..LEN)?;
    if unit[..HEAD.len()] != HEAD || unit[HEAD.len()..HEAD.len() + UUID.len()] != UUID {
        return None;
    }
    let body = &unit[HEAD.len() + UUID.len()..];
    if body[0] != VERSION {
        return None;
    }
    let mut ms = 0u64;
    for b in &body[1..1 + GROUPS] {
        if b & 0x80 == 0 {
            return None;
        }
        ms = (ms << 7) | (b & 0x7f) as u64;
    }
    u32::try_from(ms).ok()
}

/// Is this access unit a keyframe?
///
/// A keyframe opens with parameter sets or an IDR slice; anything else opens with an
/// ordinary slice. Looking at the first NAL unit is enough for every encoder this engine
/// drives, and being wrong only makes the uplink's picture of "an ordinary frame" a
/// little noisier.
pub(crate) fn is_keyframe(access_unit: &[u8]) -> bool {
    let nal = match access_unit {
        [0, 0, 0, 1, nal, ..] | [0, 0, 1, nal, ..] => nal & 0x1f,
        _ => return false,
    };
    // 5 = IDR slice, 7 = SPS, 8 = PPS.
    matches!(nal, 5 | 7 | 8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::video;

    #[test]
    fn a_stamp_round_trips_and_never_contains_a_zero_byte() {
        for ms in [0u32, 1, 127, 128, 65_535, 86_400_000, u32::MAX] {
            let au = attach(ms, &[0, 0, 0, 1, 0x65, 9, 9]);
            assert_eq!(read(&au), Some(ms));
            // Past the start code there is nothing a parser could mistake for another.
            assert!(
                au[4..LEN].iter().all(|b| *b != 0),
                "a zero byte inside the stamp for {ms}"
            );
            assert_eq!(&au[LEN..], &[0, 0, 0, 1, 0x65, 9, 9]);
        }
    }

    #[test]
    fn anything_that_is_not_our_stamp_reads_as_none() {
        assert_eq!(read(&[]), None);
        assert_eq!(read(&[0, 0, 0, 1, 0x67, 1, 2, 3]), None);
        // Somebody else's user-data SEI.
        let mut other = attach(5, &[]);
        other[HEAD.len()] ^= 0x20;
        assert_eq!(read(&other), None);
        // A version this build does not know.
        let mut future = attach(5, &[]);
        future[HEAD.len() + UUID.len()] = VERSION + 1;
        assert_eq!(read(&future), None);
        // Truncated.
        let whole = attach(5, &[]);
        assert_eq!(read(&whole[..whole.len() - 1]), None);
    }

    /// The property that makes this free to ship: a decoder that has never heard of the
    /// stamp decodes a stamped stream exactly as it decodes an unstamped one. Checked
    /// against the real decoder — the same one every released client uses — on keyframes
    /// and on the frames between them.
    #[test]
    fn a_decoder_that_knows_nothing_of_the_stamp_is_undisturbed_by_it() {
        let mut enc = video::Encoder::realtime(video::Content::Screen).unwrap();
        let mut plain = video::Decoder::new().unwrap();
        let mut stamped = video::Decoder::new().unwrap();
        let (w, h) = (320usize, 240usize);
        let mut shown = 0;
        for i in 0..20u32 {
            let mut i420 = vec![128u8; w * h * 3 / 2];
            for y in 0..h {
                for x in 0..w {
                    i420[y * w + x] = ((x + y) as u32 + i * 9) as u8;
                }
            }
            let au = enc
                .encode(&video::Frame {
                    width: w,
                    height: h,
                    i420,
                })
                .unwrap();
            if au.is_empty() {
                continue;
            }
            assert_eq!(is_keyframe(&au), i == 0, "frame {i}");
            let with = attach(i * 50, &au);
            assert_eq!(read(&with), Some(i * 50));
            let a = plain.decode(&au).unwrap();
            let b = stamped.decode(&with).unwrap();
            match (a, b) {
                (Some(a), Some(b)) => {
                    assert_eq!(a.i420, b.i420, "frame {i} decoded differently");
                    shown += 1;
                }
                (None, None) => {}
                _ => panic!("frame {i}: the stamp changed whether a picture came out"),
            }
        }
        assert!(shown >= 15, "only {shown} frames decoded");
    }
}
