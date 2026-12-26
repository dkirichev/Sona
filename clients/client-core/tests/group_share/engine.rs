//! The group media engine (`run_group_media`) as a mesh member: the seam `mesh.rs`'s module
//! doc sketches. One [`GroupMedia`] may serve every member of a call; what each member
//! watches is its own [`Watch`] ([`GroupMedia::watches`]), moved by a test with an
//! [`super::mesh::Action::Call`].
//!
//! [`GroupMedia::new`] is a member as versions before `gcam1` are (0.1.73 to 0.1.75): it
//! advertises `gshare1` alone, is sent a thumbnail of every share, asks for the full stream
//! of what its page has on the stage ([`GroupMedia::focus`]) and knows no cameras. The gates
//! from before cameras run with it, unchanged: those versions stay in use, and what they get
//! must stay what it was. [`GroupMedia::watching`] is a member of this version.

// Parts of it serve only some of the tests.
#![allow(dead_code)]

use std::sync::Arc;

use client_core::groupshare::api::{
    GroupMediaEvent, GroupMediaIo, GroupMediaShared, GroupMediaSink, Layer, ShareFocus, Viewing,
    Watch,
};
use client_core::groupshare::run::run_group_media;
use client_core::groupshare::{PeerCaps, GROUP_CAMERA_CAP, GROUP_SHARE_CAP};
use client_core::media::{video, EncoderFactory, NoScreenAudio, Track, SCREEN_AUDIO_SAMPLES};
use tokio::sync::mpsc::unbounded_channel;

use super::mesh::{Engine, EngineFuture, MemberEvent, MemberRun};
use super::video::FrameLog;
use super::voice::MAX_MEMBERS;

impl GroupMediaSink for FrameLog {
    fn video(&mut self, peer_key: &str, track: Track, frame: video::Frame) {
        FrameLog::video(self, peer_key, track, frame);
    }

    fn video_off(&mut self, peer_key: &str, track: Track) {
        FrameLog::video_off(self, peer_key, track);
    }

    fn screen_audio(&mut self, peer_key: &str, _pcm: &[i16; SCREEN_AUDIO_SAMPLES]) {
        FrameLog::screen_audio(self, peer_key);
    }
}

/// The group media engine, for any member of a call.
pub struct GroupMedia {
    /// Member `i`'s page: how it shows each sharer's share (`Full` unless a test says).
    pub focus: Vec<ShareFocus>,
    /// What member `i` watches (nothing until a test says) — or none of these: members as
    /// before `gcam1`, by [`GroupMedia::focus`].
    pub watches: Vec<Watch>,
    /// Members whose shell never learnt anyone's caps from an offer (a join that raced its
    /// offers): only a peer's control cells can show it capable (`Capable`).
    pub deaf: Vec<usize>,
    /// The encoders every member's share is made with, as a shell's hardware ones are
    /// handed in (`None`: the software encoder).
    pub encoders: Option<EncoderFactory>,
}

impl GroupMedia {
    fn staged() -> GroupMedia {
        GroupMedia {
            focus: (0..MAX_MEMBERS).map(|_| ShareFocus::default()).collect(),
            watches: Vec::new(),
            deaf: Vec::new(),
            encoders: None,
        }
    }

    /// Members as before `gcam1` (see the module docs).
    pub fn new() -> Arc<GroupMedia> {
        Arc::new(GroupMedia::staged())
    }

    /// Members of this version, watching nothing.
    pub fn watching() -> Arc<GroupMedia> {
        GroupMedia::watching_with(Vec::new(), None)
    }

    /// As [`GroupMedia::watching`], with `deaf` members, and every stream made with
    /// `encoders`.
    pub fn watching_with(deaf: Vec<usize>, encoders: Option<EncoderFactory>) -> Arc<GroupMedia> {
        Arc::new(GroupMedia {
            watches: (0..MAX_MEMBERS).map(|_| Watch::default()).collect(),
            deaf,
            encoders,
            ..GroupMedia::staged()
        })
    }

    /// As [`GroupMedia::new`], with `deaf` members learning no caps from offers.
    pub fn deaf(deaf: Vec<usize>) -> Arc<GroupMedia> {
        Arc::new(GroupMedia {
            deaf,
            ..GroupMedia::staged()
        })
    }

    /// As [`GroupMedia::new`], every share made with `encoders`.
    pub fn with_encoders(encoders: EncoderFactory) -> Arc<GroupMedia> {
        Arc::new(GroupMedia {
            encoders: Some(encoders),
            ..GroupMedia::staged()
        })
    }

    /// Member `viewer`'s page shows member `owner`'s share as `layer`.
    pub fn show(&self, viewer: usize, owner: usize, layer: Layer) {
        self.focus[viewer].set(&format!("m{owner}"), layer);
    }

    /// Member `viewer` clicks "Watch" on `what`: a member's camera or screen, or stops.
    pub fn watch(&self, viewer: usize, what: Option<(usize, Track)>) {
        match what {
            Some((owner, track)) => self.watches[viewer].set(&format!("m{owner}"), track),
            None => self.watches[viewer].stop(),
        }
    }
}

impl Engine for GroupMedia {
    fn label(&self) -> &'static str {
        "gshare"
    }

    fn caps(&self) -> Vec<String> {
        let mut caps = vec![GROUP_SHARE_CAP.to_string()];
        if !self.watches.is_empty() {
            caps.push(GROUP_CAMERA_CAP.to_string());
        }
        caps
    }

    fn run(&self, m: MemberRun) -> EngineFuture {
        let viewing = match self.watches.get(m.index) {
            Some(watch) => Viewing::Watch(watch.clone()),
            None => Viewing::Stage(self.focus[m.index].clone()),
        };
        let deaf = self.deaf.contains(&m.index);
        let encoders = self.encoders.clone();
        Box::pin(async move {
            // What each peer's offer said, learnt before its leg is handed over (as the
            // shell learns it from the offer), and what a leg proves later (`Capable`).
            let caps = PeerCaps::default();
            let (leg_tx, leg_rx) = unbounded_channel();
            let mut legs = m.legs;
            let learn = caps.clone();
            tokio::spawn(async move {
                while let Some(l) = legs.recv().await {
                    if !deaf {
                        learn.learn(&l.leg.peer_key, &l.peer_caps);
                    }
                    if leg_tx.send(l.leg).is_err() {
                        break;
                    }
                }
            });
            let (ev_tx, mut ev_rx) = unbounded_channel();
            let events = m.events;
            let proved = caps.clone();
            tokio::spawn(async move {
                while let Some(e) = ev_rx.recv().await {
                    let e = match e {
                        GroupMediaEvent::PeerConnected { peer_key } => {
                            MemberEvent::Connected(peer_key)
                        }
                        GroupMediaEvent::PeerLeft { peer_key } => MemberEvent::Left(peer_key),
                        GroupMediaEvent::Ended => MemberEvent::Ended,
                        GroupMediaEvent::Capable { peer_key, cap } => {
                            proved.proved(&peer_key, cap);
                            MemberEvent::Note(format!("Capable {peer_key} {cap}"))
                        }
                        other => MemberEvent::Note(format!("{other:?}")),
                    };
                    let _ = events.send(e);
                }
            });
            run_group_media(
                leg_rx,
                GroupMediaIo {
                    audio: m.audio,
                    camera: m.camera,
                    screen: m.screen,
                    screen_audio: NoScreenAudio,
                    sink: m.sink,
                    encoders,
                },
                GroupMediaShared {
                    toggles: m.toggles,
                    gains: m.gains,
                    caps,
                    viewing,
                },
                m.stop,
                ev_tx,
            )
            .await
        })
    }
}
