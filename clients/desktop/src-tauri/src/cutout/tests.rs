use super::*;

/// A picture from a function of position; what it returns is `[r, g, b, a]`.
pub(super) fn picture(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| f(x, y))
        .collect()
}

/// A small generator with a fixed seed: the same "random" bytes in every run.
pub(super) struct Noise(pub(super) u64);
impl Noise {
    pub(super) fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
    pub(super) fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

fn decode(webp: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(webp)).expect("a WebP file");
    let (w, h) = d.dimensions();
    let mut out = vec![0; d.output_buffer_size().expect("a size")];
    d.read_image(&mut out).expect("a picture");
    if !d.has_alpha() {
        out = out
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
    }
    (w, h, out)
}

/// A red disc with a soft rim on nothing, in the middle of a `w` × `h` picture.
fn disc(w: u32, h: u32, r: f32) -> Vec<u8> {
    picture(w, h, |x, y| {
        let d = (x as f32 + 0.5 - w as f32 / 2.0).hypot(y as f32 + 0.5 - h as f32 / 2.0);
        // The colour under the transparent part is a loud green that must never be seen.
        let a = ((r - d + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
        if a == 0 {
            [0, 255, 0, 0]
        } else {
            [200, 30, 40, a]
        }
    })
}

#[test]
fn a_sticker_is_trimmed_scaled_and_passes_the_check() {
    let s = encode_sticker(&disc(1280, 960, 300.0), 1280, 960, 30_000).unwrap();
    assert_eq!((s.w, s.h), (512, 512), "the disc alone, longer side 512");
    assert!(s.webp.len() <= 30_000);
    assert!(check_sticker(&s.webp, s.w, s.h));
}

#[test]
fn a_small_picture_is_not_scaled_up() {
    let s = encode_sticker(&disc(100, 60, 20.0), 100, 60, 30_000).unwrap();
    assert_eq!((s.w, s.h), (40, 40));
    assert!(check_sticker(&s.webp, s.w, s.h));
}

#[test]
fn the_outline_keeps_its_colour() {
    let s = encode_sticker(&disc(700, 700, 250.0), 700, 700, 30_000).unwrap();
    let (_, _, out) = decode(&s.webp);
    for p in out.chunks_exact(4).filter(|p| p[3] > 24) {
        assert!(
            p[0].abs_diff(200) < 16 && p[1].abs_diff(30) < 16 && p[2].abs_diff(40) < 16,
            "the green underneath shows: {p:?}"
        );
    }
}

#[test]
fn any_byte_limit_is_met_or_refused() {
    let mut noise = Noise(7);
    let loud: Vec<u8> = (0..600 * 600)
        .flat_map(|_| {
            let v = noise.next().to_le_bytes();
            [v[0], v[1], v[2], 255]
        })
        .collect();
    let mut last = u32::MAX;
    for limit in [60_000, 30_000, 12_000, 4_000] {
        let s = encode_sticker(&loud, 600, 600, limit).unwrap();
        assert!(s.webp.len() <= limit, "{} > {limit}", s.webp.len());
        assert!(check_sticker(&s.webp, s.w, s.h));
        assert!(s.w <= last, "less room never makes a larger picture");
        last = s.w;
    }
    assert_eq!(
        encode_sticker(&loud, 600, 600, 100),
        Err(CutError::TooLarge)
    );
}

#[test]
fn nothing_visible_is_no_sticker() {
    let clear = picture(40, 30, |_, _| [9, 9, 9, 0]);
    assert_eq!(encode_sticker(&clear, 40, 30, 30_000), Err(CutError::Empty));
}

#[test]
fn a_buffer_that_does_not_match_its_size_is_refused() {
    for (len, w, h) in [
        (0, 0, 0),
        (4, 0, 1),
        (15, 2, 2),
        (17, 2, 2),
        (4, u32::MAX, u32::MAX),
    ] {
        let bytes = vec![1u8; len];
        assert_eq!(find_subject(&bytes, w, h), Err(CutError::BadPicture));
        assert_eq!(
            encode_sticker(&bytes, w, h, 9999),
            Err(CutError::BadPicture)
        );
    }
}

#[test]
fn every_shape_of_picture_is_packed() {
    for (w, h) in [
        (1, 1),
        (1, 2),
        (2, 1),
        (3, 5),
        (1, 640),
        (640, 1),
        (17, 900),
        (1280, 40),
    ] {
        let rgba = picture(w, h, |x, y| [x as u8, y as u8, 90, 255]);
        let made = encode_sticker(&rgba, w, h, 30_000).unwrap();
        assert!(made.w <= w && made.h <= h && made.w > 0 && made.h > 0);
        assert!(check_sticker(&made.webp, made.w, made.h), "{w}x{h}");
    }
}

/// A file from chunks, with every length right.
fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for (tag, data) in chunks {
        body.extend_from_slice(*tag);
        body.extend((data.len() as u32).to_le_bytes());
        body.extend_from_slice(data);
        if data.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut file = b"RIFF".to_vec();
    file.extend((body.len() as u32).to_le_bytes());
    file.extend(body);
    file
}

/// The chunks of a file we made ourselves.
fn chunks(webp: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let (mut at, mut out) = (12, Vec::new());
    while at < webp.len() {
        let len = u32::from_le_bytes(webp[at + 4..at + 8].try_into().unwrap()) as usize;
        out.push((
            webp[at..at + 4].try_into().unwrap(),
            webp[at + 8..at + 8 + len].to_vec(),
        ));
        at += 8 + len + len % 2;
    }
    out
}

#[test]
fn only_one_still_picture_of_the_declared_size_passes() {
    let s = encode_sticker(&disc(300, 200, 90.0), 300, 200, 30_000).unwrap();
    let (w, h) = (s.w, s.h);
    assert!(check_sticker(&s.webp, w, h));
    // Declared sizes that are not the picture's.
    for (w, h) in [
        (w + 1, h),
        (w, h - 1),
        (0, 0),
        (w, 0),
        (u32::MAX, u32::MAX),
        (512, 512),
    ] {
        assert!(!check_sticker(&s.webp, w, h));
    }
    // Every cut of the file, and anything behind it.
    for len in 0..s.webp.len() {
        assert!(!check_sticker(&s.webp[..len], w, h), "cut to {len} bytes");
    }
    for tail in [&[0u8][..], &[0, 0], b"JUNKdata"] {
        assert!(!check_sticker(&[&s.webp, tail].concat(), w, h));
    }

    let parts = chunks(&s.webp);
    let tags: Vec<_> = parts.iter().map(|(t, _)| *t).collect();
    assert_eq!(
        tags,
        [*b"VP8X", *b"ALPH", *b"VP8 "],
        "what the encoder writes"
    );
    let [head, alpha, colour] = &parts[..] else {
        unreachable!()
    };
    let rebuilt = riff(&[
        (b"VP8X", &head.1),
        (b"ALPH", &alpha.1),
        (b"VP8 ", &colour.1),
    ]);
    assert!(
        check_sticker(&rebuilt, w, h),
        "the parts put together again"
    );

    // The canvas says one thing, the picture in it another.
    let mut lying = head.1.clone();
    lying[4] ^= 1;
    let file = riff(&[(b"VP8X", &lying), (b"ALPH", &alpha.1), (b"VP8 ", &colour.1)]);
    assert!(!check_sticker(&file, w, h));
    assert!(!check_sticker(&file, u32::from(lying[4]) + 1, h));
    // A canvas of 16384 x 16384 around it.
    let mut giant = head.1.clone();
    giant[4..10].copy_from_slice(&[0xff, 0x3f, 0, 0xff, 0x3f, 0]);
    let file = riff(&[(b"VP8X", &giant), (b"ALPH", &alpha.1), (b"VP8 ", &colour.1)]);
    assert!(!check_sticker(&file, 16384, 16384) && !check_sticker(&file, w, h));
    // The flags of an animation, a profile and metadata, with and without what they announce.
    for flag in [0x02u8, 0x04, 0x08, 0x20, 0x01, 0x80] {
        let mut flags = head.1.clone();
        flags[0] |= flag;
        let file = riff(&[(b"VP8X", &flags), (b"ALPH", &alpha.1), (b"VP8 ", &colour.1)]);
        assert!(!check_sticker(&file, w, h), "flag {flag:#x}");
    }
    // Chunks that have no business here, and an order that is wrong.
    for extra in [
        b"EXIF", b"XMP ", b"ICCP", b"ANIM", b"ANMF", b"ABCD", b"VP8 ", b"ALPH",
    ] {
        let first = riff(&[
            (b"VP8X", &head.1),
            (extra, &[1; 16]),
            (b"ALPH", &alpha.1),
            (b"VP8 ", &colour.1),
        ]);
        let last = riff(&[
            (b"VP8X", &head.1),
            (b"ALPH", &alpha.1),
            (b"VP8 ", &colour.1),
            (extra, &[1; 16]),
        ]);
        assert!(!check_sticker(&first, w, h) && !check_sticker(&last, w, h));
    }
    assert!(!check_sticker(
        &riff(&[(b"VP8 ", &colour.1), (b"ALPH", &alpha.1)]),
        w,
        h
    ));
    assert!(!check_sticker(
        &riff(&[(b"VP8X", &head.1), (b"ALPH", &alpha.1)]),
        w,
        h
    ));
    assert!(!check_sticker(&riff(&[(b"VP8X", &head.1)]), w, h));
    // Transparency that is not announced.
    let mut opaque = head.1.clone();
    opaque[0] = 0;
    let file = riff(&[
        (b"VP8X", &opaque),
        (b"ALPH", &alpha.1),
        (b"VP8 ", &colour.1),
    ]);
    assert!(!check_sticker(&file, w, h));
    // A picture whose data stops in the middle while every length agrees.
    let file = riff(&[
        (b"VP8X", &head.1),
        (b"ALPH", &alpha.1[..3]),
        (b"VP8 ", &colour.1),
    ]);
    assert!(!check_sticker(&file, w, h));
    // Transparency stored plainly is a byte a pixel, and hides nothing behind them.
    let plain = |extra: usize| {
        let bytes = [vec![0], vec![200; (w * h) as usize + extra]].concat();
        riff(&[(b"VP8X", &head.1), (b"ALPH", &bytes), (b"VP8 ", &colour.1)])
    };
    assert!(check_sticker(&plain(0), w, h));
    assert!(!check_sticker(&plain(2), w, h));
    // The colour alone is a picture too: a sticker need not be transparent.
    assert!(check_sticker(&riff(&[(b"VP8 ", &colour.1)]), w, h));
}

#[test]
fn other_formats_do_not_pass() {
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0";
    let gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\0\0\0!\xf9\x04\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x01D\0;";
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>1</script></svg>";
    let wav = b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0";
    for other in [
        &png[..],
        gif,
        svg,
        wav,
        b"",
        b"RIFF",
        b"RIFF\0\0\0\0WEBP",
        b"RIFF\x04\0\0\0WEBP",
    ] {
        assert!(!check_sticker(other, 1, 1));
    }
    assert!(!check_sticker(&vec![0; 1 << 20], 1, 1));
}

/// Whatever the bytes, the check answers and the program lives.
#[test]
fn damaged_stickers_never_break_the_check() {
    let good = encode_sticker(&disc(120, 90, 40.0), 120, 90, 30_000).unwrap();
    let mut noise = Noise(42);
    for round in 0..3000 {
        let mut bad = good.webp.clone();
        for _ in 0..=noise.below(6) {
            let at = if round % 2 == 0 {
                noise.below(60)
            } else {
                noise.below(bad.len())
            };
            bad[at] = noise.next() as u8;
        }
        if round % 5 == 0 {
            bad.truncate(noise.below(bad.len()));
        }
        let _ = check_sticker(&bad, good.w, good.h);
    }
}
