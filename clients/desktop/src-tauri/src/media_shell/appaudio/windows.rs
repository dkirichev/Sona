//! Windows: WASAPI *process loopback*.
//!
//! `ActivateAudioInterfaceAsync` on the virtual device `VAD\Process_Loopback` hands back
//! an `IAudioClient` that captures the audio of one process tree — or of everything
//! *except* one process tree. Both are used:
//!
//! * **Everything except us** ([`Mode::Exclude`] on this process) is the system-audio
//!   path where it is available. The call's own playout is rendered by this process, so
//!   it is not in the capture, and the echo canceller that the endpoint loopback needs
//!   has nothing to do. The webview's helper processes are children of this one and go
//!   with it.
//! * **One application** ([`Mode::Include`] on its root process) is a row in the
//!   tick-list. No injection into the other process, no driver: the audio engine does
//!   the routing, which is also why elevation and anti-cheat are not obstacles here the
//!   way they are for a hook.
//!
//! ## Which Windows
//!
//! Microsoft documents the API from build 20348, which for a desktop means Windows 11.
//! It is present and works on Windows 10 from version 2004 (build 19041) — OBS has
//! shipped its per-application capture on exactly that floor since OBS 28 — so the
//! tick-list is offered from 19041 and "everything except us" from Windows 11, where it
//! is documented. Neither is trusted on the strength of a version number: activation
//! that fails is reported, and a system capture that stays silent while other
//! applications are audibly playing is abandoned for the endpoint loopback (see
//! [`Captures::reconcile`]). A share with an echo canceller behind it is a working
//! share; a silent one is not.
//!
//! The virtual device has no mix format of its own (`GetMixFormat` is not implemented),
//! so the format is ours to state: 48 kHz stereo 16-bit, which is what the share is
//! encoded from.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::core::{implement, IUnknown, Interface, Ref, HRESULT};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, RPC_E_CHANGED_MODE, S_OK, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eRender, ActivateAudioInterfaceAsync, AudioSessionStateExpired,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use super::mix::{Feed, Mixer};
use super::{Candidate, Outcome, Want};

/// Windows 10 version 2004: where process loopback first works.
const BUILD_PER_APP: u32 = 19_041;
/// Windows 11: where it is documented, and where the system path relies on it.
const BUILD_EXCLUDE_SELF: u32 = 22_000;

/// The real OS build number. `GetVersionEx` reports whatever the manifest claims
/// compatibility with; `RtlGetVersion` does not lie.
fn os_build() -> u32 {
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }
    static BUILD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut info = OsVersionInfo {
            size: std::mem::size_of::<OsVersionInfo>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            csd: [0; 128],
        };
        // SAFETY: `info` is a correctly sized, writable OSVERSIONINFOW, and the
        // function writes nothing beyond `size` bytes.
        if unsafe { RtlGetVersion(&mut info) } == 0 {
            info.build
        } else {
            0
        }
    })
}

pub(super) fn unsupported() -> Option<String> {
    (os_build() < BUILD_PER_APP)
        .then(|| "Sharing a single app's audio needs Windows 10 version 2004 or newer.".to_string())
}

pub(super) fn exclude_self() -> bool {
    os_build() >= BUILD_EXCLUDE_SELF
}

/// Only Linux ever waits on finding its own playout (see `routing`); nothing to look at.
pub(super) fn playout_visible() -> Option<bool> {
    None
}

/// COM for the current thread, released when dropped.
struct Com(bool);

impl Com {
    fn enter() -> Com {
        // SAFETY: plain COM initialisation; paired with `CoUninitialize` in `Drop` only
        // when this call is the one that succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // A thread someone else already made single-threaded still has COM; it is just
        // not ours to release.
        Com(hr.is_ok() && hr != RPC_E_CHANGED_MODE)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful `CoInitializeEx` in `enter`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Every process: its parent and its executable's name.
fn processes() -> HashMap<u32, (u32, String)> {
    let mut map = HashMap::new();
    // SAFETY: the snapshot handle is used only by the two iteration calls below and
    // closed before returning; `entry.dwSize` is set as the API requires.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return map;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len());
                map.insert(
                    entry.th32ProcessID,
                    (
                        entry.th32ParentProcessID,
                        String::from_utf16_lossy(&entry.szExeFile[..len]),
                    ),
                );
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

/// Is `pid` this process or one it started (WebView2's helpers)?
fn descends_from_us(procs: &HashMap<u32, (u32, String)>, mut pid: u32) -> bool {
    let me = std::process::id();
    for _ in 0..32 {
        if pid == me {
            return true;
        }
        match procs.get(&pid) {
            Some((parent, _)) if *parent != 0 && *parent != pid => pid = *parent,
            _ => return false,
        }
    }
    false
}

/// Is this process inside the tree rooted at `root`?
///
/// A process-tree capture of an ancestor of ours is a capture of us: the call's own
/// playout, with no canceller on this route, sent straight back to the far end. It is
/// not an exotic case — an app started from a terminal, an IDE or a game launcher has
/// exactly such an ancestor, and any of those can own an audio session.
fn contains_us(procs: &HashMap<u32, (u32, String)>, root: u32) -> bool {
    let mut pid = std::process::id();
    for _ in 0..32 {
        if pid == root {
            return true;
        }
        match procs.get(&pid) {
            Some((parent, _)) if *parent != 0 && *parent != pid => pid = *parent,
            _ => return false,
        }
    }
    false
}

/// The top of the application `pid` belongs to: the furthest ancestor running the same
/// executable. A browser renders audio from a helper process, and what the user means
/// by "Chrome" is the whole family — which is also what a process-*tree* capture of
/// the root delivers.
fn root_of(procs: &HashMap<u32, (u32, String)>, pid: u32) -> u32 {
    let Some((_, exe)) = procs.get(&pid) else {
        return pid;
    };
    let mut root = pid;
    for _ in 0..32 {
        match procs.get(&root) {
            Some((parent, _))
                if *parent != 0
                    && *parent != root
                    && procs
                        .get(parent)
                        .is_some_and(|(_, e)| e.eq_ignore_ascii_case(exe)) =>
            {
                root = *parent
            }
            _ => break,
        }
    }
    root
}

fn display_name(exe: &str) -> String {
    let stem = exe
        .rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
        .map_or(exe, |(stem, _)| stem);
    if stem.is_empty() {
        "Unknown application".into()
    } else {
        stem.to_string()
    }
}

/// One audio session on a render endpoint: who owns it, and how loud it is right now.
struct Session {
    pid: u32,
    peak: f32,
}

/// Every live audio session on every active output device.
///
/// SAFETY (for the whole body): COM calls on interfaces obtained in this function and
/// released when they go out of scope; the caller holds a [`Com`] guard for the thread.
fn sessions() -> Result<Vec<Session>, String> {
    let mut found = Vec::new();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let devices = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .map_err(|e| e.to_string())?;
        for d in 0..devices.GetCount().unwrap_or(0) {
            // One endpoint that will not answer must not empty the whole list.
            let Ok(device) = devices.Item(d) else {
                continue;
            };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(list) = manager.GetSessionEnumerator() else {
                continue;
            };
            for i in 0..list.GetCount().unwrap_or(0) {
                let Ok(control) = list.GetSession(i) else {
                    continue;
                };
                if control
                    .GetState()
                    .is_ok_and(|s| s == AudioSessionStateExpired)
                {
                    continue;
                }
                let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                // The "system sounds" session belongs to no application.
                if control2.IsSystemSoundsSession() == S_OK {
                    continue;
                }
                let pid = control2.GetProcessId().unwrap_or(0);
                if pid == 0 {
                    continue;
                }
                let peak = control
                    .cast::<IAudioMeterInformation>()
                    .and_then(|m| m.GetPeakValue())
                    .unwrap_or(0.0);
                found.push(Session { pid, peak });
            }
        }
    }
    Ok(found)
}

fn id_of(root: u32) -> String {
    format!("pid:{root}")
}

fn pid_of(id: &str) -> Option<u32> {
    id.strip_prefix("pid:")?.parse().ok()
}

pub(super) fn candidates() -> Result<Vec<Candidate>, String> {
    let _com = Com::enter();
    let procs = processes();
    let mut rows: Vec<Candidate> = Vec::new();
    for s in sessions()? {
        if descends_from_us(&procs, s.pid) {
            continue; // never our own audio: that is the echo
        }
        let root = root_of(&procs, s.pid);
        if contains_us(&procs, root) {
            continue; // whatever launched us: its tree includes us
        }
        let id = id_of(root);
        if rows.iter().any(|r| r.id == id) {
            continue;
        }
        let name = procs
            .get(&root)
            .map(|(_, exe)| display_name(exe))
            .unwrap_or_else(|| format!("Process {root}"));
        rows.push(Candidate {
            id,
            name,
            detail: String::new(),
        });
    }
    // Two instances of one program are two rows with one name; say which is which.
    let names: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
    for r in rows.iter_mut() {
        if names.iter().filter(|n| **n == r.name).count() > 1 {
            r.detail = format!("process {}", pid_of(&r.id).unwrap_or(0));
        }
    }
    Ok(rows)
}

// ── Capture ─────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// This process tree and nothing else.
    Include,
    /// Everything but this process tree.
    Exclude,
}

/// Signalled by Windows when the asynchronous activation has finished.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Arc<(Mutex<bool>, Condvar)>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        if let Ok(mut done) = self.0 .0.lock() {
            *done = true;
            self.0 .1.notify_all();
        }
        Ok(())
    }
}

/// How long to wait for Windows to finish activating the loopback device.
const ACTIVATE_TIMEOUT: Duration = Duration::from_secs(5);

/// An `IAudioClient` for the process loopback of `pid`.
///
/// SAFETY: the activation parameters are heap-allocated and outlive the operation —
/// they are deliberately leaked if it has not completed by the time we stop waiting,
/// because Windows may still read them. The caller holds a [`Com`] guard.
unsafe fn activate(pid: u32, mode: Mode) -> Result<IAudioClient, String> {
    let params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: match mode {
                    Mode::Include => PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                    Mode::Exclude => PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                },
            },
        },
    });
    let params = Box::into_raw(params);
    // A PROPVARIANT holding a blob that points at the parameters. Built by hand and
    // never cleared: clearing would have Windows free a pointer it did not allocate.
    let mut prop = Box::new(PROPVARIANT::default());
    (*prop.Anonymous.Anonymous).vt = VT_BLOB;
    (*prop.Anonymous.Anonymous).Anonymous.blob = BLOB {
        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        pBlobData: params.cast(),
    };
    let prop = Box::into_raw(prop);

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(gate.clone()).into();
    let operation = match ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(prop.cast_const()),
        &handler,
    ) {
        Ok(op) => op,
        Err(e) => {
            drop(Box::from_raw(prop));
            drop(Box::from_raw(params));
            return Err(format!("process loopback is not available ({e})"));
        }
    };

    let finished = {
        let (lock, cv) = &*gate;
        let mut done = lock.lock().map_err(|_| "activation state poisoned")?;
        let deadline = Instant::now() + ACTIVATE_TIMEOUT;
        while !*done {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            done = cv
                .wait_timeout(done, left)
                .map_err(|_| "activation state poisoned")?
                .0;
        }
        *done
    };
    if !finished {
        // Still in flight: the parameters stay allocated for whenever it lands.
        return Err("Windows did not finish activating process loopback".into());
    }
    drop(Box::from_raw(prop));
    drop(Box::from_raw(params));

    let mut result = HRESULT(0);
    let mut interface: Option<IUnknown> = None;
    operation
        .GetActivateResult(&mut result, &mut interface)
        .map_err(|e| e.to_string())?;
    result
        .ok()
        .map_err(|e| format!("process loopback was refused ({e})"))?;
    interface
        .ok_or("process loopback returned no audio client")?
        .cast::<IAudioClient>()
        .map_err(|e| e.to_string())
}

/// The capture format: what the share is encoded from, so nothing is converted twice.
fn capture_format() -> WAVEFORMATEX {
    const CHANNELS: u16 = 2;
    const BITS: u16 = 16;
    let rate = client_core::call::SAMPLE_RATE;
    let align = CHANNELS * BITS / 8;
    WAVEFORMATEX {
        wFormatTag: 1, // WAVE_FORMAT_PCM
        nChannels: CHANNELS,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * align as u32,
        nBlockAlign: align,
        wBitsPerSample: BITS,
        cbSize: 0,
    }
}

/// 200 ms, in the 100 ns units WASAPI counts buffers in.
///
/// Capacity, not latency: the stream is event-driven and each packet is taken as it is
/// signalled. What the size buys is room for this thread to be late — a buffer of one
/// 20 ms period overflows the first time the scheduler holds it back for two.
const BUFFER_HNS: i64 = 2_000_000;

/// An initialised, not yet started, capture of `pid`.
///
/// Tried twice, on a fresh client each time: first asking the engine to convert to our
/// format, which is what the virtual device is meant to do; then with the bare
/// loopback flags, for a build that does not accept the first set.
unsafe fn open_client(pid: u32, mode: Mode) -> Result<IAudioClient, String> {
    let format = capture_format();
    let base = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    let mut last = String::new();
    for flags in [
        base | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        base,
    ] {
        let client = activate(pid, mode)?;
        match client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            BUFFER_HNS,
            0,
            &format,
            None,
        ) {
            Ok(()) => return Ok(client),
            Err(e) => last = format!("the loopback stream could not be opened ({e})"),
        }
    }
    Err(last)
}

/// A sample this far from zero counts as sound (about −60 dBFS).
const AUDIBLE: i16 = 32;

/// A running capture of one process tree (or of everything but one).
struct ProcTap {
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    /// Why the capture thread ended, when it ended on an error.
    error: Arc<Mutex<Option<String>>>,
    /// Packets that carried audible sound. The system path's self-check reads it.
    heard: Arc<AtomicU64>,
    feed: Arc<Feed>,
}

impl ProcTap {
    /// Start capturing. Returns once the stream is running, so a failure is known here
    /// rather than as silence later.
    fn open(pid: u32, mode: Mode, mixer: &Arc<Mixer>) -> Result<ProcTap, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        let heard = Arc::new(AtomicU64::new(0));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<Arc<Feed>, String>>();
        let (t_stop, t_done, t_error, t_heard, t_mixer) = (
            stop.clone(),
            done.clone(),
            error.clone(),
            heard.clone(),
            mixer.clone(),
        );
        std::thread::Builder::new()
            .name("sona-proctap".into())
            .spawn(move || {
                let _com = Com::enter();
                // SAFETY: see `capture`; COM is initialised on this thread for its life.
                let ended = unsafe { capture(pid, mode, &t_mixer, &ready_tx, &t_stop, &t_heard) };
                if let Err(e) = ended {
                    // Before the stream was up this is the answer `open` is waiting
                    // for; after, it is why the audio stopped.
                    let _ = ready_tx.send(Err(e.clone()));
                    if let Ok(mut slot) = t_error.lock() {
                        *slot = Some(e);
                    }
                }
                t_done.store(true, Ordering::Relaxed);
            })
            .map_err(|e| e.to_string())?;
        let feed = match ready_rx.recv_timeout(ACTIVATE_TIMEOUT * 3) {
            Ok(Ok(feed)) => feed,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                return Err("the loopback capture did not start".into());
            }
        };
        Ok(ProcTap {
            stop,
            done,
            error,
            heard,
            feed,
        })
    }

    fn ended(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }

    fn error(&self) -> String {
        self.error
            .lock()
            .ok()
            .and_then(|e| e.clone())
            .unwrap_or_else(|| "the loopback capture stopped".into())
    }
}

impl Drop for ProcTap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.feed.close();
    }
}

/// An event handle, closed when dropped.
struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateEventW` and is closed exactly once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The capture thread's body: open, start, and pump packets into a feed until told to
/// stop.
///
/// SAFETY: every pointer handed to WASAPI is to a live local; the buffer returned by
/// `GetBuffer` is read only between that call and the matching `ReleaseBuffer`, for
/// exactly the frame count it reported, in the 16-bit stereo layout the stream was
/// initialised with.
unsafe fn capture(
    pid: u32,
    mode: Mode,
    mixer: &Arc<Mixer>,
    ready: &std::sync::mpsc::Sender<Result<Arc<Feed>, String>>,
    stop: &AtomicBool,
    heard: &AtomicU64,
) -> Result<(), String> {
    let client = open_client(pid, mode)?;
    let event = Event(CreateEventW(None, false, false, None).map_err(|e| e.to_string())?);
    client.SetEventHandle(event.0).map_err(|e| e.to_string())?;
    let packets: IAudioCaptureClient = client.GetService().map_err(|e| e.to_string())?;
    client.Start().map_err(|e| e.to_string())?;

    let feed = mixer.add();
    let _ = ready.send(Ok(feed.clone()));
    let mut silence = Vec::<i16>::new();
    let mut pump = || -> Result<(), String> {
        while !stop.load(Ordering::Relaxed) {
            // Nothing playing means no events at all, so the wait is bounded and a
            // timeout is the ordinary case, not a fault.
            let woke = WaitForSingleObject(event.0, 200);
            if woke != WAIT_OBJECT_0 && woke != WAIT_TIMEOUT {
                return Err("waiting for audio failed".into());
            }
            loop {
                let pending = packets.GetNextPacketSize().map_err(|e| e.to_string())?;
                if pending == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut::<u8>();
                let mut frames = 0u32;
                let mut flags = 0u32;
                packets
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|e| e.to_string())?;
                let samples = frames as usize * 2;
                if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    // "Silent" packets carry no valid data but still occupy time.
                    silence.clear();
                    silence.resize(samples, 0);
                    feed.push(&silence);
                } else {
                    let pcm = std::slice::from_raw_parts(data.cast::<i16>(), samples);
                    if pcm.iter().any(|s| s.unsigned_abs() > AUDIBLE as u16) {
                        heard.fetch_add(1, Ordering::Relaxed);
                    }
                    feed.push(pcm);
                }
                packets.ReleaseBuffer(frames).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    };
    let ended = pump();
    let _ = client.Stop();
    feed.close();
    ended
}

/// Another application this loud is audibly playing (about −34 dBFS peak).
const OTHERS_AUDIBLE: f32 = 0.02;
/// Consecutive one-second checks in which other applications were audible and the
/// system capture heard nothing, before it is declared not to be working.
const DEAF_CHECKS: u32 = 4;

pub(super) struct Captures {
    mixer: Arc<Mixer>,
    _com: Com,
    /// Everything except this process.
    everything: Option<ProcTap>,
    /// One per ticked application, with the executable it was when ticked.
    taps: HashMap<String, (ProcTap, String)>,
    /// The system capture's self-check: when it last ran, what the capture had heard
    /// by then, and how many checks in a row came up deaf.
    checked: Instant,
    heard_then: u64,
    deaf: u32,
}

impl Captures {
    pub(super) fn new(mixer: Arc<Mixer>) -> Captures {
        Captures {
            mixer,
            _com: Com::enter(),
            everything: None,
            taps: HashMap::new(),
            checked: Instant::now(),
            heard_then: 0,
            deaf: 0,
        }
    }

    pub(super) fn reconcile(&mut self, want: &Want) -> Outcome {
        let mut out = Outcome::default();

        // ── Everything except us ──
        if !want.everything_else {
            self.everything = None;
            self.deaf = 0;
        } else if self.everything.is_none() {
            match ProcTap::open(std::process::id(), Mode::Exclude, &self.mixer) {
                Ok(tap) => {
                    crate::diag!(
                        "[media] share-audio: capturing everything except this app (process loopback) — the call's own playout is not in it, so there is no echo to cancel"
                    );
                    self.everything = Some(tap);
                    self.checked = Instant::now();
                    self.heard_then = 0;
                    self.deaf = 0;
                }
                Err(e) => out.everything_else_failed = Some(e),
            }
        } else if let Some(tap) = &self.everything {
            if tap.ended() {
                out.everything_else_failed = Some(tap.error());
                self.everything = None;
            } else if self.checked.elapsed() >= Duration::from_secs(1) {
                // Is it actually hearing anything? A capture that opened and delivers
                // nothing looks, from here, exactly like a quiet machine — unless
                // something else on the machine is demonstrably making sound.
                self.checked = Instant::now();
                let heard = tap.heard.load(Ordering::Relaxed);
                let procs = processes();
                let others = sessions()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|s| !descends_from_us(&procs, s.pid))
                    .fold(0f32, |m, s| m.max(s.peak));
                if others >= OTHERS_AUDIBLE && heard == self.heard_then {
                    self.deaf += 1;
                } else {
                    self.deaf = 0;
                }
                self.heard_then = heard;
                if self.deaf >= DEAF_CHECKS {
                    out.everything_else_failed = Some(
                        "it captured silence while other applications were audibly playing".into(),
                    );
                    self.everything = None;
                }
            }
        }

        // ── Ticked applications ──
        self.taps.retain(|id, _| want.apps.contains(id));
        if want.apps.is_empty() {
            return out;
        }
        let procs = processes();
        for id in &want.apps {
            let Some(pid) = pid_of(id) else {
                out.failed.push((id.clone(), "not an application".into()));
                continue;
            };
            if descends_from_us(&procs, pid) || contains_us(&procs, pid) {
                out.failed
                    .push((id.clone(), "this app's own audio is never shared".into()));
                continue;
            }
            let exe_now = procs.get(&pid).map(|(_, exe)| exe.clone());
            match self.taps.get(id) {
                Some((tap, exe)) => {
                    // Exited — or exited and had its process id handed to something
                    // else, which must not inherit the tick.
                    if exe_now.as_deref() != Some(exe.as_str()) {
                        self.taps.remove(id);
                        out.gone.push(id.clone());
                    } else if tap.ended() {
                        let why = tap.error();
                        self.taps.remove(id);
                        out.failed.push((id.clone(), why));
                    }
                }
                None => {
                    let Some(exe) = exe_now else {
                        out.gone.push(id.clone());
                        continue;
                    };
                    match ProcTap::open(pid, Mode::Include, &self.mixer) {
                        Ok(tap) => {
                            crate::diag!(
                                "[media] share-audio: capturing {} (process {pid})",
                                display_name(&exe)
                            );
                            self.taps.insert(id.clone(), (tap, exe));
                        }
                        Err(e) => out.failed.push((id.clone(), e)),
                    }
                }
            }
        }
        out
    }
}
