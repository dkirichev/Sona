//! The steps of quality a video track moves between.

/// One step of quality.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rung {
    /// What the encoder aims for, bits per second.
    pub bitrate: u32,
    /// Capture width the source should decimate to; 0 = leave the source alone.
    pub width: u32,
    /// Frames per second the leg may send.
    pub fps: f32,
}

/// Screen share, best first.
///
/// Steps of roughly 0.7x: finer ones would only flap. A rung's width is the *least*
/// resolution worth carrying at its bitrate — what the share falls back to when the link
/// stays that small — and the way back up is guarded separately ([`super::Path::width`]).
pub const SCREEN_LADDER: [Rung; 9] = [
    Rung {
        bitrate: 3_000_000,
        width: 1920,
        fps: 20.0,
    },
    Rung {
        bitrate: 2_200_000,
        width: 1920,
        fps: 20.0,
    },
    Rung {
        bitrate: 1_600_000,
        width: 1920,
        fps: 20.0,
    },
    Rung {
        bitrate: 1_150_000,
        width: 1440,
        fps: 20.0,
    },
    Rung {
        bitrate: 800_000,
        width: 1440,
        fps: 15.0,
    },
    Rung {
        bitrate: 550_000,
        width: 1280,
        fps: 15.0,
    },
    Rung {
        bitrate: 380_000,
        width: 1280,
        fps: 10.0,
    },
    Rung {
        bitrate: 260_000,
        width: 960,
        fps: 10.0,
    },
    Rung {
        bitrate: 170_000,
        width: 960,
        fps: 6.0,
    },
];

/// Camera, best first. The source is VGA-ish and stays that way; only rate moves.
pub const CAMERA_LADDER: [Rung; 5] = [
    Rung {
        bitrate: 600_000,
        width: 0,
        fps: 30.0,
    },
    Rung {
        bitrate: 420_000,
        width: 0,
        fps: 24.0,
    },
    Rung {
        bitrate: 290_000,
        width: 0,
        fps: 15.0,
    },
    Rung {
        bitrate: 190_000,
        width: 0,
        fps: 10.0,
    },
    Rung {
        bitrate: 120_000,
        width: 0,
        fps: 7.0,
    },
];

/// Roughly what a keyframe of a screen costs at each width, bytes — a page of text at
/// the quantiser the encoder opens with. Used until this share has produced one of its
/// own to scale from.
pub(super) fn typical_key_bytes(width: u32) -> f64 {
    46_000.0 * (width.max(320) as f64 / 960.0).powf(1.6)
}

/// The best rung of a ladder whose bitrate fits a budget; the last one if none does.
pub(super) fn best_rung(ladder: &[Rung], budget: f64) -> usize {
    ladder
        .iter()
        .position(|r| r.bitrate as f64 <= budget)
        .unwrap_or(ladder.len() - 1)
}
