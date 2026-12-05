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

/// "Everything except this process" here is every application stream on the sink the
/// call plays into, captured one by one with ours left out — and it is used only while
/// the far end's own shared audio is playing on this machine.
///
/// Otherwise system audio stays the monitor of that sink with the echo canceller
/// behind it, which is field-proven on this platform and is what a one-way share still
/// gets. With both ends sharing, what this machine plays is no longer only a voice but
/// the other share's music or game, continuously, and that is where the canceller is
/// weakest. Measured on a private PipeWire with a music programme being shared
/// (`media_shell::twoway_test`): it took 6 dB out of the far end's share where 30 had
/// been assumed, and with music on both sides and nobody talking it held the right delay
/// less than half the time. Taken this way, nothing of theirs is in the capture to begin
/// with.
pub(super) fn exclude_self() -> bool {
    super::peer_share_playing() && pulse::reachable()
}

/// How system audio is taken as "everything except us" here, when it is: always the
/// backend's own construction, whenever [`exclude_self`] says so.
pub(super) fn everything(
    _exclude_usable: bool,
    _forced: Option<super::Forced>,
) -> Option<super::Everything> {
    exclude_self().then_some(super::Everything::Exclude)
}

/// Nothing on this platform comes between the two.
pub(super) fn why_not_exclude(_forced: Option<super::Forced>) -> Option<String> {
    None
}

/// The output device is this platform's ordinary way while only one end shares.
pub(super) fn why_endpoint() -> Option<String> {
    None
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
///
/// Any one sign is enough. The process id is the server's to report and is not always
/// ours to trust: a stream played through cpal's PulseAudio host arrives carrying the
/// *server's* process id, and the name cpal gave it is the only thing left that says
/// whose it is (see [`pulse::cpal_pid`]). Trusting the id alone offered the call's own
/// playout as "cpal-pulseaudio-…", one tick away from going back to the far end.
fn ours(s: &Stream) -> bool {
    if s.pid.is_some_and(descends_from_us) || pulse::cpal_pid(&s.app).is_some_and(descends_from_us)
    {
        return true;
    }
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()));
    (!s.binary.is_empty() && Some(&s.binary) == exe.as_ref()) || s.app.eq_ignore_ascii_case("sona")
}

/// Every application stream on the sink the call plays into, ours left out — or why that
/// cannot be worked out.
///
/// Nothing is captured unless the call's own playout is positively there: a stream this
/// very process plays. If it cannot be found it cannot be told apart from anyone
/// else's, and with no canceller on this route a mistake is the far end's voice sent
/// straight back. The call's sink and no other, because that is what the monitor would
/// have carried; it also keeps out a stream that re-plays the sink elsewhere (an
/// effects host's output, a combined sink's legs), which would carry our playout too.
fn everything_but_us(snap: &Snapshot) -> Result<Vec<&Stream>, String> {
    let me = std::process::id();
    let sinks: Vec<u32> = snap
        .streams
        .iter()
        .filter(|s| s.pid == Some(me) || pulse::cpal_pid(&s.app) == Some(me))
        .map(|s| s.sink)
        .collect();
    if sinks.is_empty() {
        return Err("the call's own playout is not among the sound server's streams, so it could not be left out".into());
    }
    Ok(snap
        .streams
        .iter()
        .filter(|s| sinks.contains(&s.sink) && !ours(s))
        .collect())
}

/// How long the call's own playout may go unseen on the sound server, *while the call
/// is playing*, before "everything but us" is set aside for the output device and its
/// canceller. Our own device switch drops the playout and reopens it, and a reconnect
/// drops it for good; in both the call is not playing meanwhile (its reference stands
/// still), which never counts. What does count is a call that plays on while its stream
/// cannot be found — through a path the server does not show, or under a name nothing
/// here recognises — and three seconds of that is a fact, not a moment.
const GRACE: Duration = Duration::from_secs(3);
/// The call is playing if its reference moved this recently. Passes run at least every
/// quarter second; the playout publishes every device period.
const PLAYING: Duration = Duration::from_millis(500);

/// What one pass of "everything but us" makes of what the server shows.
#[derive(Debug)]
enum Verdict<'a> {
    /// Capture exactly these.
    Capture(Vec<&'a Stream>),
    /// Our playout is not there to be left out: open nothing new, keep the captures
    /// already running of other applications, and look again next pass.
    Hold(String),
    /// It has stayed away while the call played on: use the output device instead,
    /// until it is found again.
    SetAside(String),
}

/// `absent`: since when the playout has been missing while the call was playing — the
/// pass's memory, reset whenever the playout is found or the call stops playing.
fn judge<'a>(
    snap: &'a Snapshot,
    absent: &mut Option<Instant>,
    now: Instant,
    playing: bool,
) -> Verdict<'a> {
    match everything_but_us(snap) {
        Ok(streams) => {
            *absent = None;
            Verdict::Capture(streams)
        }
        Err(why) if !playing => {
            *absent = None;
            Verdict::Hold(why)
        }
        Err(why) => {
            let since = *absent.get_or_insert(now);
            if now.duration_since(since) >= GRACE {
                Verdict::SetAside(why)
            } else {
                Verdict::Hold(why)
            }
        }
    }
}

/// Is the call's own playout on the sound server, where it can be left out? `None`:
/// the server did not answer. For the look-again while system audio waits on it.
pub(super) fn playout_visible() -> Option<bool> {
    let snap = Survey::open()?.snapshot()?;
    Some(everything_but_us(&snap).is_ok())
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
    /// Capturing everything but us, as of the last pass (for saying so once).
    everything: bool,
    /// Our playout missing while the call played: since when (see [`judge`]).
    absent: Option<Instant>,
    /// Holding for it, as of the last pass (for saying so once).
    holding: bool,
    /// The call's reference write head as last seen, and when it last moved.
    head: (u64, Instant),
    /// Under "everything", since when the sound server has not answered.
    unanswered: Option<Instant>,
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
            everything: false,
            absent: None,
            holding: false,
            head: (crate::aec::reference().wpos(), Instant::now()),
            unanswered: None,
        }
    }

    /// Is the call playing — has its reference moved lately?
    fn playing(&mut self) -> bool {
        let at = crate::aec::reference().wpos();
        if at != self.head.0 {
            self.head = (at, Instant::now());
        }
        self.head.1.elapsed() < PLAYING
    }

    pub(super) fn reconcile(&mut self, want: &Want) -> Outcome {
        let mut out = Outcome::default();
        if want.apps.is_empty() && !want.everything_else {
            // Nothing ticked: hold no captures and no connections.
            self.taps.clear();
            self.strikes.clear();
            self.missing.clear();
            self.watch = None;
            self.survey = None;
            self.everything = false;
            self.absent = None;
            self.holding = false;
            self.unanswered = None;
            return out;
        }
        // What is no longer ticked stops now, before anything that can fail: an untick
        // must not have to wait for the sound server to answer a question.
        if !want.everything_else {
            self.taps.retain(|_, (id, _)| want.apps.contains(id));
        }
        if self.survey.is_none() {
            self.survey = Survey::open();
        }
        let Some(snap) = self.survey.as_mut().and_then(|s| s.snapshot()) else {
            // The server did not answer. Captures that are running keep running — they
            // end themselves if it has really gone — and the next pass asks again. Under
            // "everything" a server that stays silent is a share that stays silent, which
            // the output device might not be: after the grace, try that instead.
            self.survey = None;
            if want.everything_else {
                let since = *self.unanswered.get_or_insert_with(Instant::now);
                if since.elapsed() >= GRACE {
                    self.taps.clear();
                    out.everything_else_unavailable =
                        Some("the sound server stopped answering".into());
                }
            }
            return out;
        };
        self.unanswered = None;
        if self.watch.is_none() {
            self.watch = Watch::start(super::wake);
        }

        // What is to be captured: the ticked applications, or everything but us.
        let wanted: Vec<&Stream> = if want.everything_else {
            let playing = self.playing();
            match judge(&snap, &mut self.absent, Instant::now(), playing) {
                Verdict::Capture(streams) => {
                    self.holding = false;
                    streams
                }
                Verdict::Hold(why) => {
                    if !std::mem::replace(&mut self.holding, true) {
                        crate::diag!(
                            "[media] share-audio: {why} — capturing nothing new until it is back ({} running)",
                            self.taps.len()
                        );
                    }
                    // What runs is other applications' audio, checked when our playout
                    // was there to be told apart from it: still theirs while it lasts.
                    self.taps.retain(|index, (id, tap)| {
                        !tap.ended()
                            && snap.streams.iter().any(|s| {
                                s.index == *index && id_of(s.pid, &s.app) == *id && !ours(s)
                            })
                    });
                    return out;
                }
                Verdict::SetAside(why) => {
                    self.taps.clear();
                    self.everything = false;
                    self.holding = false;
                    out.everything_else_unavailable = Some(why);
                    return out;
                }
            }
        } else {
            snap.streams
                .iter()
                .filter(|s| !ours(s) && want.apps.contains(&id_of(s.pid, &s.app)))
                .collect()
        };
        let entering = want.everything_else && !self.everything;
        self.everything = want.everything_else;
        if entering {
            crate::diag!(
                "[media] share-audio: the far end is sharing audio too — capturing every other application on the call's sink one by one ({} now), so nothing of theirs is in what is sent back",
                wanted.len()
            );
        }

        // A capture stays only while its stream is still there, still wanted, still the
        // application it was started for, and its thread is alive. The third one is not
        // paranoia: it is the check that a capture is of what it was started for.
        self.taps.retain(|index, (id, tap)| {
            !tap.ended()
                && wanted
                    .iter()
                    .any(|s| s.index == *index && id_of(s.pid, &s.app) == *id)
        });
        self.strikes
            .retain(|index, _| snap.streams.iter().any(|s| s.index == *index));

        let mut refused = None;
        for s in &wanted {
            if self.taps.contains_key(&s.index) {
                continue;
            }
            let id = id_of(s.pid, &s.app);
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
                    refused = Some(e.clone());
                    // One stream that will not open is only the application's fault
                    // if nothing else of it is being captured either. Under "everything"
                    // nobody ticked it, so there is no row to grey out.
                    if *strikes == STRIKES
                        && !want.everything_else
                        && !self.taps.values().any(|(t, _)| *t == id)
                    {
                        out.failed.push((id, e));
                    }
                }
            }
        }

        // Every application on the call's sink refused, and nothing is being captured:
        // under "everything" that is a silent share for as long as the far end shares,
        // where the output device would have carried the sound.
        if want.everything_else
            && !wanted.is_empty()
            && self.taps.is_empty()
            && wanted
                .iter()
                .all(|s| self.strikes.get(&s.index).is_some_and(|n| *n >= STRIKES))
        {
            out.everything_else_failed = Some(format!(
                "the sound server refused to capture any of the {} applications on the call's sink ({})",
                wanted.len(),
                refused.unwrap_or_else(|| "refused earlier".into())
            ));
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
            sink: 0,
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

    /// cpal's PulseAudio host: the server reports its own process id for the stream, and
    /// only the name cpal gave the connection says it is ours.
    #[test]
    fn the_calls_playout_through_cpals_pulse_host_is_ours() {
        let me = std::process::id();
        let snap = Snapshot {
            streams: vec![
                stream(1, Some(1), &format!("cpal-pulseaudio-{me}"), "playback"),
                stream(2, Some(1), "cpal-pulseaudio-1", "someone else's cpal"),
            ],
            clients: Vec::new(),
        };
        let rows = rows(&snap);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].name, "cpal-pulseaudio-1");
    }

    #[test]
    fn everything_but_us_needs_our_playout_and_keeps_to_its_sink() {
        let me = std::process::id();
        let on = |index, sink, pid, app: &str| Stream {
            sink,
            ..stream(index, pid, app, "")
        };
        let snap = Snapshot {
            streams: vec![
                on(1, 5, Some(me), "PipeWire ALSA [sona]"),
                on(2, 5, Some(900_001), "Firefox"),
                on(3, 5, Some(900_002), "mpv"),
                // Another sink: what the monitor of ours would not have carried either —
                // an effects host's output, re-playing everything including us.
                on(4, 6, Some(900_003), "easyeffects"),
            ],
            clients: Vec::new(),
        };
        let got: Vec<u32> = everything_but_us(&snap)
            .unwrap()
            .iter()
            .map(|s| s.index)
            .collect();
        assert_eq!(got, vec![2, 3]);
        // Through cpal's PulseAudio host: found by name, the id being the server's.
        let snap = Snapshot {
            streams: vec![
                on(1, 7, Some(1), &format!("cpal-pulseaudio-{me}")),
                on(2, 7, Some(900_001), "Firefox"),
            ],
            clients: Vec::new(),
        };
        assert_eq!(everything_but_us(&snap).unwrap().len(), 1);
        // Our playout not there: nothing at all, rather than everything including what
        // might be us under a name not recognised.
        let snap = Snapshot {
            streams: vec![on(2, 5, Some(900_001), "Firefox")],
            clients: Vec::new(),
        };
        assert!(everything_but_us(&snap).is_err());
    }

    fn on(index: u32, sink: u32, pid: Option<u32>, app: &str) -> Stream {
        Stream {
            sink,
            ..stream(index, pid, app, "")
        }
    }

    /// What a verdict captures, by stream index; `None` for "capture nothing new".
    fn captured(v: &Verdict) -> Option<Vec<u32>> {
        match v {
            Verdict::Capture(streams) => Some(streams.iter().map(|s| s.index).collect()),
            _ => None,
        }
    }

    /// Picking another output in the call settings drops the call's playout and reopens
    /// it — here on another sink, through cpal's PulseAudio host. The gap is waited out
    /// whatever its length while the call is not playing, and so is a short stretch
    /// where it plays before its stream is listed; then the *new* sink is the call's.
    #[test]
    fn an_output_switch_is_waited_out_and_the_new_sink_followed() {
        let me = std::process::id();
        let others = || {
            vec![
                on(2, 5, Some(900_001), "Firefox"),
                on(3, 6, Some(900_002), "mpv"),
            ]
        };
        let snap = |ours: Option<Stream>| Snapshot {
            streams: ours.into_iter().chain(others()).collect(),
            clients: Vec::new(),
        };
        let (before, gap, after) = (
            snap(Some(on(1, 5, Some(me), "PipeWire ALSA [sona]"))),
            snap(None),
            snap(Some(on(4, 6, Some(1), &format!("cpal-pulseaudio-{me}")))),
        );
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut absent = None;
        assert_eq!(
            captured(&judge(&before, &mut absent, at(0), true)),
            Some(vec![2])
        );
        for k in 1..=40 {
            let v = judge(&gap, &mut absent, at(k * 250), false);
            assert!(matches!(v, Verdict::Hold(_)), "pass {k}: {v:?}");
        }
        for ms in [10_250, 11_000, 12_500] {
            let v = judge(&gap, &mut absent, at(ms), true);
            assert!(matches!(v, Verdict::Hold(_)), "at {ms} ms: {v:?}");
        }
        assert_eq!(
            captured(&judge(&after, &mut absent, at(12_750), true)),
            Some(vec![3]),
            "the old sink's streams are not the call's any more"
        );
        assert_eq!(absent, None);
    }

    /// Playing on, through something the server does not show us: set aside after the
    /// grace, and not a pass before. A pause in the playing starts the count again.
    #[test]
    fn a_playout_that_plays_on_unseen_is_set_aside_after_the_grace() {
        let gap = Snapshot {
            streams: vec![on(2, 5, Some(900_001), "Firefox")],
            clients: Vec::new(),
        };
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut absent = None;
        assert!(matches!(
            judge(&gap, &mut absent, at(0), true),
            Verdict::Hold(_)
        ));
        assert!(matches!(
            judge(&gap, &mut absent, at(2_900), true),
            Verdict::Hold(_)
        ));
        assert!(matches!(
            judge(&gap, &mut absent, at(3_100), false),
            Verdict::Hold(_)
        ));
        assert!(matches!(
            judge(&gap, &mut absent, at(3_200), true),
            Verdict::Hold(_)
        ));
        assert!(matches!(
            judge(&gap, &mut absent, at(6_100), true),
            Verdict::Hold(_)
        ));
        let v = judge(&gap, &mut absent, at(6_300), true);
        assert!(matches!(v, Verdict::SetAside(_)), "{v:?}");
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
