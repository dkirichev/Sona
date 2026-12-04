//! Platforms with no way to capture one application's audio (macOS has no loopback of
//! any kind without a virtual driver).

use std::sync::Arc;

use super::mix::Mixer;
use super::{Candidate, Outcome, Want};

pub(super) fn unsupported() -> Option<String> {
    Some("Sharing a single app's audio is not available on this system.".into())
}

pub(super) fn exclude_self() -> bool {
    false
}

/// Only Linux ever waits on finding its own playout (see `routing`); nothing to look at.
pub(super) fn playout_visible() -> Option<bool> {
    None
}

pub(super) fn candidates() -> Result<Vec<Candidate>, String> {
    Ok(Vec::new())
}

pub(super) struct Captures;

impl Captures {
    pub(super) fn new(_mixer: Arc<Mixer>) -> Captures {
        Captures
    }

    pub(super) fn reconcile(&mut self, want: &Want) -> Outcome {
        Outcome {
            failed: want
                .apps
                .iter()
                .map(|id| (id.clone(), "not available on this system".to_string()))
                .collect(),
            ..Outcome::default()
        }
    }
}
