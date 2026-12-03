//! Linux: one PulseAudio/PipeWire record stream per application stream (see
//! [`super::pulse`] for the protocol and for why those streams are pinned in place).
//!
//! An *application* here is a process, as the sound server knows it: a browser with
//! six tabs playing is one row, and ticking it shares all six — including the seventh
//! it opens a minute later. That is the reason this side looks again whenever the
//! server says a stream appeared, rather than capturing the streams that existed when
//! the box was ticked: a player opens a new stream for every track, and a share that
//! went quiet at the end of each song would be useless.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::mix::Mixer;
use super::pulse::{self, Snapshot, Stream, Survey, Tap, Watch};
use super::{Candidate, Outcome, Want};

pub(super) fn unsupported() -> Option<String> {
    (!pulse::reachable()).then(|| {
        "Sharing a single app's audio needs PulseAudio or PipeWire, and neither is running."
            .to_string()
    })
}

/// "Everything except this process" is not one capture here; system audio stays the
/// monitor source and the echo canceller, which is field-proven on this platform.
pub(super) fn exclude_self() -> bool {
    false
}

/// The id of the application a stream belongs to: its process and its name.
///
/// Both, because either alone is wrong somewhere. A process id is reused by the kernel
/// and means nothing across a restart; a name is shared by two windows of the same
/// player. Streams whose owner never said which process it is fall back to the name
/// alone (`0:`).
fn id_of(pid: Option<u32>, app: &str) -> String {
    format!("{}:{app}", pid.unwrap_or(0))
}

/// Is `pid` this process or one it started (the webview's helpers)?
fn descends_from_us(mut pid: u32) -> bool {
    let me = std::process::id();
    // Bounded: a process tree is not this deep, and a broken one must not spin.
    for _ in 0..32 {
        if pid == me {
            return true;
        }
        if pid <= 1 {
            return false;
        }
        let parent = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            // `pid (comm) state ppid …` — and comm may itself contain spaces and
            // parentheses, so count from the *last* one.
            .and_then(|s| {
                s.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse::<u32>().ok())
            });
        match parent {
            Some(p) => pid = p,
            None => return false,
        }
    }
    false
}

/// Never offer our own audio. Sharing the call's playout back into the call is the
/// echo this whole module exists to make impossible.
fn ours(s: &Stream) -> bool {
    if let Some(pid) = s.pid {
        return descends_from_us(pid);
    }
    // No process id to go on: recognise ourselves by name, as the monitor lookup does.
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()));
    (!s.binary.is_empty() && Some(&s.binary) == exe.as_ref()) || s.app.eq_ignore_ascii_case("sona")
}

fn name_of(s: &Stream) -> String {
    [&s.app, &s.binary]
        .into_iter()
        .find(|n| !n.is_empty())
        .cloned()
        .unwrap_or_else(|| "Unknown application".into())
}

fn rows(snap: &Snapshot) -> Vec<Candidate> {
    let mut rows: Vec<(Candidate, usize)> = Vec::new();
    for s in snap.streams.iter().filter(|s| !ours(s)) {
        let id = id_of(s.pid, &s.app);
        match rows.iter_mut().find(|(c, _)| c.id == id) {
            Some((_, n)) => *n += 1,
            None => rows.push((
                Candidate {
                    id,
                    name: name_of(s),
                    // "Playback" and its relatives say nothing; a tab title does.
                    detail: Some(s.media.clone())
                        .filter(|m| {
                            !m.is_empty()
                                && ![
                                    "playback",
                                    "playback stream",
                                    "alsa playback",
                                    "audiostream",
                                    "audio stream",
                                    "playstream",
                                ]
                                .contains(&m.to_lowercase().as_str())
                        })
                        .unwrap_or_default(),
                },
                1,
            )),
        }
    }
    rows.into_iter()
        .map(|(mut c, n)| {
            if n > 1 {
                c.detail = if c.detail.is_empty() {
                    format!("{n} streams")
                } else {
                    format!("{} + {} more", c.detail, n - 1)
                };
            }
            c
        })
        .collect()
}

pub(super) fn candidates() -> Result<Vec<Candidate>, String> {
    let snap = Survey::open()
        .and_then(|mut s| s.snapshot())
        .ok_or("The sound server is not answering.")?;
    Ok(rows(&snap))
}

/// How long a ticked application may be absent from the server before it is taken to
/// have exited. A player that reconnects (some do between tracks) is gone for a moment.
const GONE_AFTER: Duration = Duration::from_secs(3);
/// Attempts at capturing one stream before saying it cannot be done.
const STRIKES: u8 = 3;

pub(super) struct Captures {
    mixer: Arc<Mixer>,
    survey: Option<Survey>,
    watch: Option<Watch>,
    /// Running captures by stream index, with the application each belongs to.
    taps: HashMap<u32, (String, Tap)>,
    strikes: HashMap<u32, u8>,
    /// When each ticked application was first found missing.
    missing: HashMap<String, Instant>,
}

impl Captures {
    pub(super) fn new(mixer: Arc<Mixer>) -> Captures {
        Captures {
            mixer,
            survey: None,
            watch: None,
            taps: HashMap::new(),
            strikes: HashMap::new(),
            missing: HashMap::new(),
        }
    }

    pub(super) fn reconcile(&mut self, want: &Want) -> Outcome {
        let mut out = Outcome::default();
        if want.apps.is_empty() {
            // Nothing ticked: hold no captures and no connections.
            self.taps.clear();
            self.strikes.clear();
            self.missing.clear();
            self.watch = None;
            self.survey = None;
            return out;
        }
        // What is no longer ticked stops now, before anything that can fail: an untick
        // must not have to wait for the sound server to answer a question.
        self.taps.retain(|_, (id, _)| want.apps.contains(id));
        if self.survey.is_none() {
            self.survey = Survey::open();
        }
        let Some(snap) = self.survey.as_mut().and_then(|s| s.snapshot()) else {
            // The server did not answer. Captures that are running keep running — they
            // end themselves if it has really gone — and the next pass asks again.
            self.survey = None;
            return out;
        };
        if self.watch.is_none() {
            self.watch = Watch::start(super::wake);
        }

        // A capture stays only while its stream is still there, still belongs to a
        // ticked application, and its thread is alive. The middle one is not paranoia:
        // it is the check that a capture is of what it was started for.
        self.taps.retain(|index, (id, tap)| {
            !tap.ended()
                && want.apps.contains(id)
                && snap
                    .streams
                    .iter()
                    .any(|s| s.index == *index && id_of(s.pid, &s.app) == *id)
        });
        self.strikes
            .retain(|index, _| snap.streams.iter().any(|s| s.index == *index));

        for s in snap.streams.iter().filter(|s| !ours(s)) {
            let id = id_of(s.pid, &s.app);
            if !want.apps.contains(&id) || self.taps.contains_key(&s.index) {
                continue;
            }
            let strikes = self.strikes.entry(s.index).or_insert(0);
            if *strikes >= STRIKES {
                continue;
            }
            match Tap::open(s.index, &self.mixer) {
                Ok(tap) => {
                    crate::diag!(
                        "[media] share-audio: capturing {} (stream #{})",
                        name_of(s),
                        s.index
                    );
                    self.taps.insert(s.index, (id, tap));
                }
                Err(e) => {
                    *strikes += 1;
                    // One stream that will not open is only the application's fault
                    // if nothing else of it is being captured either.
                    if *strikes == STRIKES && !self.taps.values().any(|(t, _)| *t == id) {
                        out.failed.push((id, e));
                    }
                }
            }
        }

        for id in &want.apps {
            let pid = id.split(':').next().and_then(|p| p.parse::<u32>().ok());
            let alive = snap.streams.iter().any(|s| id_of(s.pid, &s.app) == *id)
                || snap.clients.iter().any(|c| match pid {
                    // Connected but not playing: paused, between tracks.
                    Some(pid) if pid != 0 => c.pid == Some(pid),
                    _ => id_of(None, &c.app) == *id,
                });
            if alive {
                self.missing.remove(id);
            } else if self
                .missing
                .entry(id.clone())
                .or_insert_with(Instant::now)
                .elapsed()
                >= GONE_AFTER
            {
                out.gone.push(id.clone());
            }
        }
        self.missing.retain(|id, _| want.apps.contains(id));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(index: u32, pid: Option<u32>, app: &str, media: &str) -> Stream {
        Stream {
            index,
            pid,
            app: app.into(),
            binary: String::new(),
            media: media.into(),
        }
    }

    #[test]
    fn one_row_per_application_however_many_streams_it_has_open() {
        let snap = Snapshot {
            streams: vec![
                stream(1, Some(900_001), "Firefox", "Some video"),
                stream(2, Some(900_001), "Firefox", "AudioStream"),
                stream(3, Some(900_002), "mpv", "Playback"),
                stream(4, Some(900_003), "mpv", "film.mkv"),
            ],
            clients: Vec::new(),
        };
        let rows = rows(&snap);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[0].name, "Firefox");
        assert_eq!(rows[0].detail, "Some video + 1 more");
        // Two players are two rows, told apart by what they are playing — and a media
        // name that says nothing is not shown as if it did.
        assert_eq!(
            (rows[1].name.as_str(), rows[1].detail.as_str()),
            ("mpv", "")
        );
        assert_eq!(rows[2].detail, "film.mkv");
        assert_ne!(rows[1].id, rows[2].id);
    }

    #[test]
    fn our_own_audio_is_never_offered() {
        let me = std::process::id();
        let snap = Snapshot {
            streams: vec![
                stream(1, Some(me), "ALSA plug-in [sona-desktop]", "playback"),
                stream(2, None, "Sona", "ringtone"),
                stream(3, Some(900_001), "Sonata", "a different program entirely"),
            ],
            clients: Vec::new(),
        };
        let rows = rows(&snap);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].name, "Sonata");
    }

    #[test]
    fn a_child_of_this_process_counts_as_this_process() {
        // Our own parent is not us; we are.
        assert!(descends_from_us(std::process::id()));
        assert!(!descends_from_us(1));
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        assert!(descends_from_us(child.id()));
        let _ = child.kill();
        let _ = child.wait();
    }
}
