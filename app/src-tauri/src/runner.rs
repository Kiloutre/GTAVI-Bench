// SPDX-License-Identifier: GPL-3.0-or-later
//! The launch sequence (port of the Python `run.launch` + `engine.run_once`): one benchmark run,
//! from preflight to report.
//!
//!   preflight  refuse a cold cache without a decision; gates (no other port
//!              process, the game build); the PC's free memory recorded, never a
//!              refusal; host state before the test; system specs
//!   start      the port with the profile's command line, environment and settings file, in the
//!              background (no console, first window not activated, a kill-on-close Job), muted;
//!              the bundled save copied into the run folder
//!   world      exactly one A press on the title screen through the port's key file (no focus, no
//!              desktop input); world entry and readiness from the per-frame log or the 5 s stats
//!              line (>= 1000 draws/frame for 15 s, then quiet); `start.now` fallback
//!   path       camera pinned through the local camera map (4 Hz hold read-back), then the fixed
//!              shot timeline (<= 300 s) on the harness clock with markers; collectors throughout
//!   close      unmute, close request to the game's own window, wait, then stop that process only
//!   report     run.json, the report (validated) and its Markdown summary in the run folder
//!
//! A warm-up pass (results discarded) runs first when the cache is cold or stale, whatever was
//! asked, or when its state is unknown and the user chose it ([`warmup_decision`]).

use crate::dto::*;
use crate::real::{vstr, RealService, RunCtl};
use crate::service::RunSink;
use bench_core::defs::{self, Loaded};
use bench_core::{campath, layers, portwatch, report, runfolder, shadercache, summarize};
use bench_core::countdown;
use bench_core::status as st;
use bench_win::{audio, collectors, framewatch, gates, keyfile, winproc};
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const START_NOW: &str = "start.now";
const GIB: f64 = (1u64 << 30) as f64;
/// Seconds allowed past `close_graceful_s` for the steps around the close (camera back, unmute,
/// the forced stop's own wait).
const CLOSE_SLACK_S: f64 = 60.0;
/// The most [`Sampler::stop`] waits for its collector threads.
const SAMPLER_STOP: Duration = Duration::from_secs(5);
/// An MP4 the encoder could not finish (no index, it does not play) is kept under this name.
pub const UNFINISHED_MP4: &str = "video-unfinished.mp4";
/// Test seam ([`crate::real::TestOptions::fault`]): a post-run call that never returns.
pub const FAULT_HANG_AFTER_CLOSE: &str = "hang-after-close";
/// Tests only: the title takes its camera back (the sites' original bytes) a second into the path.
pub const FAULT_UNPIN_MID_RUN: &str = "unpin-mid-run";
/// The flag and failure prefix of a run without a verified camera pin.
pub const CAMERA_NOT_PINNED: &str = "CAMERA_NOT_PINNED";
/// The refusal of a run whose launch would name the user's own layer data (never allowed).
pub const OWNER_DATA_NAMED: &str = "OWNER_DATA_NAMED";

/// The words of that refusal, naming the variables (prewarmrun::owner_data_named).
fn owner_data_refusal(named: &[String]) -> String {
    format!("The run was not started: {} would name your own layer data (its folder under %LOCALAPPDATA% or the owner-layer \
             folders), which a test run must never use. Remove that from the port's profile or your environment.", named.join(", "))
}
/// How long the game runs after pinning before the pin is read back.
const PIN_SETTLE: Duration = Duration::from_millis(300);
/// A warm-up pass has no time limit (owner, 2026-12-04: "manual cancellation only"): its waits use this
/// stand-in, 30 days, which no pass reaches; only the game exiting or Cancel ends the pass early.
const WARMUP_NO_LIMIT_S: f64 = 30.0 * 86400.0;

/// A warm-up pass's limit for a wait before the world (window, title screen, world entry): twice
/// the measured pass's, never unlimited, so a world that is never detected ends the run with a
/// reason instead of waiting until the game is closed.
fn warmup_wait_cap_s(measured_s: Option<f64>) -> f64 {
    match measured_s {
        Some(s) if s > 0.0 && s < WARMUP_NO_LIMIT_S => 2.0 * s,
        _ => 1200.0,
    }
}

/// 1.0.25: past its limit, the wait for the world goes on while the port still shows progress:
/// files keep appearing or changing in the run's shader cache (larp on 2026-12-06 sat 20 min on its
/// title making 71,464 pipelines and was closed at the 1200 s limit while still making them). The
/// "world was not reached" failure fires only after the limit AND this long with no progress.
const WORLD_NO_PROGRESS_S: f64 = 180.0;
/// How often the cache is looked at (a listing of its folders, never every second).
const CACHE_PROGRESS_EVERY: Duration = Duration::from_secs(20);
/// Folder depth listed under the cache (larp: pipelines/blobs-*/<2 hex>/<file> = 3).
const CACHE_PROGRESS_DEPTH: usize = 4;

/// What the wait for the world does now ([`world_wait_verdict`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum WorldWait {
    /// within the limit
    Wait,
    /// past the limit, the port still makes progress: go on waiting
    Extended,
    /// past the limit and no progress for [`WORLD_NO_PROGRESS_S`]: the failure
    Fail,
    /// the user's Stop: at once, whatever else
    Cancelled,
}

/// The world wait's rule: `elapsed` since the wait began, its `limit`, seconds since the last sign
/// of progress (None: none seen in this wait).
pub(crate) fn world_wait_verdict(cancelled: bool, elapsed: f64, limit: f64, since_progress: Option<f64>, no_progress_s: f64) -> WorldWait {
    if cancelled {
        WorldWait::Cancelled
    } else if elapsed <= limit {
        WorldWait::Wait
    } else if since_progress.is_some_and(|s| s < no_progress_s) {
        WorldWait::Extended
    } else {
        WorldWait::Fail
    }
}

/// Files (count) and the newest modification time under `dir`, folders listed `depth` deep. One
/// listing per folder (larp: about 260 folders, 70k files: well under a second every 20 s).
fn cache_signature(dir: &Path, depth: usize) -> (u64, Option<std::time::SystemTime>) {
    let (mut files, mut newest) = (0u64, None::<std::time::SystemTime>);
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((d, level)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        if let Ok(m) = std::fs::metadata(&d).and_then(|m| m.modified()) {
            newest = newest.max(Some(m));
        }
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if level + 1 < depth {
                    stack.push((e.path(), level + 1));
                }
            } else {
                files += 1;
                // a file changed in place (a list appended to) near the top; deeper files are new
                // files, seen by the count and their folder's time
                if level < 2 {
                    if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                        newest = newest.max(Some(m));
                    }
                }
            }
        }
    }
    (files, newest)
}

/// Progress of the port in its shader cache while Bench waits for the world (1.0.25).
pub(crate) struct CacheProgress {
    dir: PathBuf,
    every: Duration,
    next: Instant,
    sig: (u64, Option<std::time::SystemTime>),
    first_files: u64,
    last_change: Option<Instant>,
}

impl CacheProgress {
    pub(crate) fn new(dir: &Path, every: Duration) -> CacheProgress {
        let sig = cache_signature(dir, CACHE_PROGRESS_DEPTH);
        CacheProgress { dir: dir.to_path_buf(), every, next: Instant::now() + every, first_files: sig.0, sig, last_change: None }
    }
    /// Look again when due; true when the cache changed since the last look.
    pub(crate) fn poll(&mut self) -> bool {
        if Instant::now() < self.next {
            return false;
        }
        self.next = Instant::now() + self.every;
        let sig = cache_signature(&self.dir, CACHE_PROGRESS_DEPTH);
        let changed = sig != self.sig;
        self.sig = sig;
        if changed {
            self.last_change = Some(Instant::now());
        }
        changed
    }
    /// Seconds since the cache last changed in this wait (None: not yet).
    pub(crate) fn since_progress(&self) -> Option<f64> {
        self.last_change.map(|t| t.elapsed().as_secs_f64())
    }
    pub(crate) fn files(&self) -> u64 {
        self.sig.0
    }
    /// Files added since the wait began (none removed is assumed; never below 0).
    pub(crate) fn new_files(&self) -> u64 {
        self.sig.0.saturating_sub(self.first_files)
    }
}

/// The failure when the world wait gives up (1.0.25 words: no progress, with its last time).
fn world_not_reached(limit: f64, elapsed: f64, p: &CacheProgress) -> String {
    match p.since_progress() {
        Some(s) => format!("the world was not reached: no progress for {:.0} s (the shader cache last changed {:.0} s into the wait, {} files in it); \
                            the wait's limit is {limit:.0} s", s, (elapsed - s).max(0.0), p.files()),
        None => format!("the world was not reached within {limit:.0} s (no progress: the shader cache did not change during the wait, {} files in it)", p.files()),
    }
}

/// The run's waits when the scenario's `[timeouts]` does not set them (seconds).
fn timeout_defaults() -> Value {
    json!({"window_s": 240.0, "world_entry_s": 600.0, "ready_s": 360.0, "close_graceful_s": 90.0, "play_log_s": 30.0,
           "post_run_s": 240.0, "run_slack_s": 1800.0,
           "warmup_drain_s": 300.0})
}
/// What the whole-run watchdog allows a port's own shader preload (it has no limit of its own).
const PRELOAD_WATCHDOG_S: f64 = 6.0 * 3600.0;
/// Wait lengths seen in this session's passes (streaming gates, the camera setup): the next pass's
/// TOTAL TIME LEFT starts from them (bench_core::countdown).
static LEARNED: Mutex<countdown::Learned> = Mutex::new(countdown::Learned::new());

/// Why a run cannot pin the camera, known before launch: the port's profile has no camera pin,
/// or no camera map is set. `None`: the pin is attempted (and verified) in the run.
fn pin_impossible(profile: &layers::Profile, map: Option<&Path>) -> Option<String> {
    if !profile.has("camera_pin") {
        return Some(format!("the {} port has no camera pin", profile.id));
    }
    match map {
        None => Some("no camera map is set (set [camera] map in config.toml to the camera map for this game build)".into()),
        Some(m) if !m.is_file() => Some(format!("the camera map {} does not exist", m.display())),
        Some(_) => None,
    }
}

/// Why a run that cannot pin the camera is refused, in plain words (owner, 2026-12-05: "no, refuse
/// such runs"; it was a warning for a day): "Can't pin the camera for this port (no camera map for
/// this game build), so the run can't be compared. Not started." The reason's first clause goes in
/// the brackets; anything after it (which map, what to set) follows.
pub(crate) fn camera_refusal(why: &str) -> String {
    let why = why.trim().trim_end_matches('.');
    let cut = [why.find(" ("), why.find(". "), why.find("; ")].into_iter().flatten().min().unwrap_or(why.len());
    let mut short = why[..cut].to_string();
    if let Some(c) = short.get(..1) {
        // "No camera map ..." reads "(no camera map ...)" in the brackets; a path or a name stays
        if c.chars().all(|c| c.is_ascii_uppercase()) && short.get(1..2).is_some_and(|n| n.chars().all(|n| n.is_ascii_lowercase())) {
            short = c.to_ascii_lowercase() + &short[1..];
        }
    }
    let rest = why[cut..].trim_start_matches(['.', ';', ' ']).trim();
    // "(details). More" reads "Details. More"
    let rest = match rest.strip_prefix('(').and_then(|r| r.find(')').map(|i| (&r[..i], r[i + 1..].trim_start_matches(['.', ' '])))) {
        Some((inner, "")) => inner.to_string(),
        Some((inner, after)) => format!("{}. {after}", inner.trim_end_matches('.')),
        None => rest.to_string(),
    };
    let more = if rest.is_empty() { String::new() } else { format!(" {}", end_sentence(&rest)) };
    format!("Can't pin the camera for this port ({short}), so the run can't be compared. Not started.{more}")
}

/// The warnings whose words the report and the result picture carry (`warning` events in
/// events.jsonl, read by bench_core::report::start_warnings_of). Every other warning of the plan
/// is shown in the launcher before Run, on the run screen and on the overlay only.
const REPORTED_WARNINGS: [&str; 3] = ["SETTINGS_SKIPPED", "PORTWATCH_NOT_MATCHED", NV_SHADER_HEAP_DEFAULT];
/// 1.0.19: NVIDIA's shader heap for the port's executable is below what its profile asks for
/// (`[launch] nv_shader_heap_min_mb`; larp: 1024 MB): read from the driver's profiles before Run,
/// never changed. A warning only (owner, 2026-12-05: "Bench warns; it does not invalidate").
pub const NV_SHADER_HEAP_DEFAULT: &str = "NV_SHADER_HEAP_DEFAULT";
/// Nothing presses A on the title screen for this port: the user does (known before the launch;
/// in the run it is shown while the title screen is waited for, not from the start).
pub const PRESS_A_YOURSELF: &str = "PRESS_A_YOURSELF";

/// "Press A on the title screen yourself: Bench cannot press it (<why>)", in the launcher before
/// Run and on the run screen while the title screen is waited for.
pub(crate) fn press_a_text(why: &str) -> String {
    format!("Press A on the title screen yourself: Bench cannot press it ({why})")
}

/// 1.0.15: Bench presses A through a key file the build may not take (Arbor-mix's locked releases:
/// a lower-case variable; `[launch] keys_taken_log`). Said before Run; in the run it is settled by
/// the port's play log (taken: nothing more to say; not taken: [`KEY_FILE_NOT_TAKEN`]).
pub const KEY_FILE_UNCONFIRMED: &str = "KEY_FILE_UNCONFIRMED";
/// The run's warning (and report flag) when the port's play log never showed the key file taken.
pub const KEY_FILE_NOT_TAKEN: &str = "KEY_FILE_NOT_TAKEN";

/// The line the port's play log writes when it opens the key file, when the profile names one.
fn keys_taken_marker(profile: &layers::Profile) -> Option<String> {
    profile.data.pointer("/launch/keys_taken_log").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from)
}

/// The before-Run words of [`KEY_FILE_UNCONFIRMED`].
pub(crate) fn key_file_unconfirmed_text() -> String {
    "Bench presses A on the title screen through this build's key file, which it takes only through a lower-case variable: \
     if the build's log does not show it taken, press A on the title screen yourself".into()
}

/// The press-A warning of a port that takes no key file, when the scenario's start needs a press;
/// for a port whose key file may not be taken, the words that say Bench presses and when it can't.
fn press_a_warning(profile: &layers::Profile, scenario: &Value) -> Option<Value> {
    let boot = scenario.pointer("/navigation/boot_press").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty());
    if !boot {
        return None;
    }
    if !profile.has("key_file_input") {
        // larp: no key file, but its own timed pad script (written by Bench before the launch)
        // presses: nobody has to press anything, so no warning at all (owner, 2026-12-06: "remove
        // the warning "the port presses A on the title screnn itself" from future builds")
        if self_title_press(profile).is_some() {
            return None;
        }
        return Some(json!({"code": PRESS_A_YOURSELF, "text": press_a_text("this port takes no key file")}));
    }
    keys_taken_marker(profile).map(|_| json!({"code": KEY_FILE_UNCONFIRMED, "text": key_file_unconfirmed_text()}))
}

/// How the port presses A itself (`[launch] self_title_press`, larp's timed pad script), when it
/// does: no title-press warning for such a port, before Run or in the run (1.0.25)
fn self_title_press(profile: &layers::Profile) -> Option<String> {
    profile.data.pointer("/launch/self_title_press").map(vstr).filter(|s| !s.is_empty())
}

/// How long presses wait for the port's play log to show the key file taken, from the first press
/// Bench would send (the title is on screen by then; the line comes at the title's GameInputCreate,
/// about 0.4 s after its image is mapped, 2026-12-05): then the title is left to the user.
const KEYS_TAKEN_GRACE_S: f64 = 10.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum KeysTakenState {
    /// not looked for yet, or not seen yet within the grace
    Unknown,
    Taken,
    NotTaken,
}

/// 1.0.15: whether the port took Bench's key file, from its play log (`[launch] keys_taken_log`).
/// A profile without the marker: taken (the switch line already said so). Presses wait for it, at
/// most [`KEYS_TAKEN_GRACE_S`] from the first one Bench would send; never a refusal, never invalid.
struct KeysTaken {
    marker: Option<String>,
    log: Option<PathBuf>,
    state: std::cell::Cell<KeysTakenState>,
    since: std::cell::Cell<Option<f64>>,
    last_read: std::cell::Cell<Option<f64>>,
    /// the run has been told (event, and for not taken a warning and the press-A note)
    reported: std::cell::Cell<bool>,
}

impl KeysTaken {
    fn new(marker: Option<String>, log: Option<PathBuf>) -> KeysTaken {
        let state = if marker.is_some() { KeysTakenState::Unknown } else { KeysTakenState::Taken };
        // nothing to tell for a profile without the marker
        let reported = marker.is_none();
        KeysTaken { marker, log, state: std::cell::Cell::new(state), since: std::cell::Cell::new(None),
                    last_read: std::cell::Cell::new(None), reported: std::cell::Cell::new(reported) }
    }

    /// Once: the state, when it was settled (taken or not) and not told yet.
    fn news(&self) -> Option<KeysTakenState> {
        let s = self.state.get();
        if self.reported.get() || s == KeysTakenState::Unknown {
            return None;
        }
        self.reported.set(true);
        Some(s)
    }

    /// A press may be sent at `t`: the key file is taken. False while the log is still looked at
    /// (the press waits) and for good once the grace is over.
    fn ready(&self, t: f64) -> bool {
        match self.state.get() {
            KeysTakenState::Taken => true,
            KeysTakenState::NotTaken => false,
            KeysTakenState::Unknown => {
                // the log's start is read at most twice a second while a press waits (the line
                // comes early: line 34 of the plain build's log)
                if self.last_read.get().is_some_and(|r| t - r < 0.5 && t - r >= 0.0) {
                    return false;
                }
                self.last_read.set(Some(t));
                let marker = self.marker.as_deref().unwrap_or("");
                let text = self.log.as_ref().map(|p| read_head(p, 4 << 20)).unwrap_or_default();
                if bench_core::runfolder::key_file_taken(&text, marker) {
                    self.state.set(KeysTakenState::Taken);
                    return true;
                }
                let since = self.since.get().unwrap_or(t);
                self.since.set(Some(since));
                if t - since >= KEYS_TAKEN_GRACE_S {
                    self.state.set(KeysTakenState::NotTaken);
                }
                false
            }
        }
    }

    fn not_taken(&self) -> bool {
        self.state.get() == KeysTakenState::NotTaken
    }

    /// Why, in plain words, once it is not taken.
    fn why(&self) -> String {
        match &self.log {
            Some(_) => format!("its play log never said \"{}\"", self.marker.as_deref().unwrap_or("")),
            None => "no play log to tell whether it was taken".into(),
        }
    }
}

/// The first `max` bytes of a file as text (a play log while the port writes it).
fn read_head(p: &Path, max: u64) -> String {
    std::fs::File::open(p).ok().map(|f| {
        let mut b = vec![];
        let _ = std::io::Read::read_to_end(&mut std::io::Read::take(f, max), &mut b);
        String::from_utf8_lossy(&b).into_owned()
    }).unwrap_or_default()
}

/// Bench's own title press (bench_win::mempress) for a port with no live input channel: the camera
/// map's measured `title_press` entry, enabled by the profile (`[title_press] memory`), after the
/// port's own input gate (`[title_press] after_log`: larp holds all pad input while it makes the
/// title's pipelines, and a write into the title's memory would get past that hold). Pressed when
/// the title gate asks for a press (as with a key file), at most its `max_presses`; the port's own
/// channel (larp's timed pad script) stays in place as the fallback. Any failure: nothing stays
/// written, one warning with its reason ([`bench_win::mempress::MEMORY_PRESS_FAILED`]), no more
/// memory presses.
struct MemPress {
    entry: bench_win::mempress::MapTitlePress,
    preferred: u64,
    pid: u32,
    gate: Option<bench_win::mempress::LogGate>,
    gate_told: bool,
    press: Option<bench_win::mempress::TitlePress>,
    done: bool,
}

impl MemPress {
    /// The memory press this run may use: None when the profile does not enable it or the camera
    /// map has no measured entry (nothing changes); Err(why) when it is enabled and measured but
    /// can't be used (its gate needs a play log there is none of).
    fn plan(profile: &layers::Profile, map: Option<&bench_win::camera::CameraMap>, play_log: Option<&Path>, pid: u32)
        -> Option<Result<MemPress, String>> {
        if profile.data.pointer("/title_press/memory").and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        let map = map?;
        let entry = map.title_press.clone()?;
        let preferred = match map.preferred_base.as_deref().map(bench_win::camera::parse_hex_u64).transpose() {
            Ok(p) => p.unwrap_or(0),
            Err(e) => return Some(Err(format!("the camera map's preferred base: {e}"))),
        };
        let after = profile.data.pointer("/title_press/after_log").map(vstr).filter(|s| !s.is_empty());
        let gate = match (after, play_log) {
            (None, _) => None,
            (Some(m), Some(p)) => Some(bench_win::mempress::LogGate::new(p, &m)),
            (Some(m), None) => return Some(Err(format!("no play log to see the port's input gate ({m:?}) in"))),
        };
        Some(Ok(MemPress { entry, preferred, pid, gate, gate_told: false, press: None, done: false }))
    }

    /// The port's input gate is open (no gate: always).
    fn gate_open(&mut self) -> bool {
        self.gate.as_mut().is_none_or(|g| g.open())
    }
}

/// The title-press probe (bench_win::pressprobe; a developer switch, off unless
/// `GTAVI_BENCH_PROBE_TITLE_PRESS` is set, e.g. by `launch --probe-title-press`): on the title
/// screen, before Bench's first press, the title image's writable memory is read at rest and while A
/// is held through the key file, the changed bytes are followed past the release, and the code is
/// scanned for their stores. Reads only. The record goes to `title-press-probe.json` in the run
/// folder; a probe that measures nothing is a warning with its reason, and the run goes on with
/// Bench's normal press. Returns when the hold began (a press, for the title gate), if it did.
#[allow(clippy::too_many_arguments)]
fn title_press_probe(prof: &layers::Profile, cmap: Option<&bench_win::camera::CameraMap>, pid: u32, play_log: Option<&Path>, run_dir: &Path,
                     layer_exe: &Path, layer_sha: &str, keys: &keyfile::KeyFile, w: &mut Watch, ev: &EventLog, warnings: &mut Vec<String>,
                     cancelled: &dyn Fn() -> bool, running: &dyn Fn() -> bool) -> Option<f64> {
    use bench_win::pressprobe::{self, ProbeConfig, ProbeIo, ProbeTick, PROBE_FILE, PROBE_SCHEMA, TITLE_PRESS_PROBE_FAILED};
    ev.ev(json!({"event": "title-press-probe-start", "note": "developer switch: the title image's memory is read at rest and while A is held through the key file; nothing is written into the process"}));
    let facts = json!({"port": prof.id, "port_exe": layer_exe.file_name().map(|n| n.to_string_lossy().into_owned()),
                       "port_sha256": layer_sha, "game_build": cmap.map(|m| m.game_build.clone()), "date": utc(now()),
                       "run_folder": run_dir.file_name().map(|n| n.to_string_lossy().into_owned()), "bench": env!("CARGO_PKG_VERSION")});
    let file = (1..100).map(|i| run_dir.join(if i == 1 { PROBE_FILE.to_string() } else { PROBE_FILE.replace(".json", &format!("-{i}.json")) }))
        .find(|p| !p.exists()).unwrap_or_else(|| run_dir.join(PROBE_FILE));
    let mut hold_t: Option<f64> = None;
    let result: Result<Value, String> = (|| {
        let map = cmap.ok_or("no camera map: the title image can't be located")?;
        let regex = prof.data["camera"]["base_log_regex"].as_str().unwrap_or("").to_string();
        let base = image_base(map, pid, play_log, &regex, ev, cancelled)?;
        let preferred = match map.preferred_base.as_deref().map(bench_win::camera::parse_hex_u64).transpose() {
            Ok(p) => p.unwrap_or(base),
            Err(e) => return Err(format!("the camera map's preferred base: {e}")),
        };
        let mem = bench_win::camera::ProcessMemory::open(pid).map_err(|e| e.to_string())?;
        let clock = now;
        let mut begin = |s: f64| -> Result<String, String> {
            let r = keys.hold_begin("a", s).map_err(|e| format!("the key file could not be written: {e}"));
            if let Ok(line) = &r {
                hold_t = Some(now());
                ev.ev(json!({"event": "key", "key": "Enter", "line": line, "channel": "key file", "hold_s": s,
                             "why": "the title-press probe's hold (developer switch), before Bench's first title press"}));
            }
            r
        };
        let mut end = || keys.hold_end().map_err(|e| e.to_string());
        let mut tick = || {
            w.poll();
            ProbeTick { left_t: w.nav.title.left_t,
                        stop: if cancelled() { Some("cancelled".into()) } else if !running() { Some("the process ended".into()) } else { None } }
        };
        let mut io = ProbeIo { mem: &mem, base, preferred, now: &clock, hold_begin: &mut begin, hold_end: &mut end, tick: &mut tick };
        pressprobe::run(&mut io, &ProbeConfig::default())
    })();
    match result {
        Ok(mut v) => {
            v["run"] = facts;
            let top = &v["candidates"][0];
            ev.ev(json!({"event": "title-press-probe", "file": file.file_name().map(|n| n.to_string_lossy().into_owned()),
                         "candidates": v["candidates"].as_array().map(|a| a.len()), "top_rva": top["rva"], "top_rest": top["rest"], "top_held": top["held"],
                         "top_returned": top["returned_after_release"], "edge": v["title"]["edge"], "hold_s": v["key"]["hold_s"],
                         "extra_title_s": v["probe"]["extra_title_s"], "store_site": v["answers"]["store_site"]}));
            if let Err(e) = std::fs::write(&file, serde_json::to_string_pretty(&v).unwrap_or_default()) {
                warnings.push(format!("the title-press probe's record could not be written ({e}) ({TITLE_PRESS_PROBE_FAILED})"));
            }
            warnings.push(format!("title-press probe on (developer switch): A was held {} s on the title screen before Bench's press, {} s spent there; \
                                   record in {} (not a measurement of the game's performance)",
                                  v["key"]["hold_s"], v["probe"]["extra_title_s"], file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        }
        Err(why) => {
            let _ = std::fs::write(&file, serde_json::to_string_pretty(&json!({"schema": PROBE_SCHEMA, "run": facts, "error": why})).unwrap_or_default());
            ev.ev(json!({"event": "title-press-probe-failed", "reason": why, "held": hold_t.is_some()}));
            warnings.push(format!("the title-press probe measured nothing ({why}): the run went on with Bench's normal press ({TITLE_PRESS_PROBE_FAILED})"));
        }
    }
    hold_t
}

/// What the frame times will lack without the right to read present events (Windows lets only
/// elevated programs and members of Performance Log Users read them): known before the launch.
/// A port that logs no frames gives its 5 s averages only; one that does still gets no
/// PresentMon-format log ([`bench_core::pmlog::NOT_ADMIN_LINE`]).
fn frame_log_warning(profile: &layers::Profile, present_capture: bool) -> Option<Value> {
    if present_capture {
        return None;
    }
    let s = |k: &str| profile.cap(k).map(|v| !vstr(v).is_empty()).unwrap_or(false);
    Some(if s("frame_log") {
        json!({"code": "NO_FRAME_TIME_LOG", "text": "No frame-time CSV (frame-time-log.csv, PresentMon format): Bench writes it only when it runs as administrator. \
                Frame times still come from the port's own log."})
    } else if s("frame_log_summary") {
        json!({"code": "NO_FRAME_TIMES", "text": "No per-frame times: this port logs none, and Bench needs administrator rights to time every frame \
                itself, so frame times will be the port's 5-second averages, with no stutter figures and no frame-time log. \
                Restart GTAVI-Bench as administrator to measure every frame."})
    } else {
        json!({"code": "NO_FRAME_TIMES", "text": "No frame times: this port logs none, and Bench needs administrator rights to time frames itself. \
                Restart GTAVI-Bench as administrator to measure them."})
    })
}

/// 1.0.19 review: a Windows whose present-event manifests differ from the layouts Bench decodes
/// (`problems`, from bench_win::etw::check_layouts: TDH reads only, no trace session, no rights
/// needed) gets no per-frame times from present events; the run used to say so only after it had
/// ended. Before Run now: what the run will measure instead (the port's own log, its 5 s averages,
/// or nothing). A warning only: the run goes ahead. None when the layouts match.
fn present_layout_warning(profile: &layers::Profile, problems: &[String]) -> Option<Value> {
    let first = problems.first()?;
    let more = if problems.len() > 1 { format!(", and {} more", problems.len() - 1) } else { String::new() };
    let s = |k: &str| profile.cap(k).map(|v| !vstr(v).is_empty()).unwrap_or(false);
    let instead = if s("frame_log") {
        "Frame times still come from the port's own log; there will be no frame-time CSV and no display data."
    } else if s("frame_log_summary") {
        "Frame times will be the port's 5-second averages, with no stutter figures, no frame-time CSV and no display data."
    } else {
        "This port logs no frame times, so the run will have none."
    };
    Some(json!({"code": "PRESENT_EVENTS_LAYOUT", "problems": problems,
        "text": format!("This Windows describes its present events differently from what Bench reads ({first}{more}), so Bench cannot time \
                         frames from them on this PC, even as administrator. {instead}")}))
}

/// NVIDIA's shader heap for the port's executable (1.0.19, `[launch] nv_shader_heap_min_mb`, for
/// ports that render through Direct3D 12), from the driver's profiles as `read` gave it for the
/// executable's full path (bench_win::nvdrs, read only): (the warning before Run when it is below
/// the profile's minimum, the run's `nv-shader-heap` event). (None, None) for a profile without the
/// key. No NVIDIA card or a failed read: no warning, the event says it was not checked and why.
/// Bench never changes a driver setting.
pub(crate) fn nv_heap_check(profile: &layers::Profile, exe_path: &str, nvidia: bool,
                            read: &dyn Fn(&str) -> Result<bench_win::nvdrs::HeapRead, String>) -> (Option<Value>, Option<Value>) {
    use bench_win::nvdrs::{HeapSource, SHADER_HEAP_SETTING};
    let Some(min_mb) = profile.data.pointer("/launch/nv_shader_heap_min_mb").and_then(|v| v.as_u64()).filter(|m| *m > 0) else {
        return (None, None);
    };
    // the wording names the program by its file name; the driver is asked with the full path
    let exe_name = bench_win::nvdrs::exe_name(exe_path);
    let not_checked = |why: String| (None, Some(json!({"event": "nv-shader-heap", "checked": false, "exe": exe_name, "min_mb": min_mb,
        "why": why, "line": format!("NVIDIA shader heap for {exe_name} not checked: {why}")})));
    if !nvidia {
        return not_checked("no NVIDIA graphics card found".into());
    }
    let r = match read(exe_path) {
        Ok(r) => r,
        Err(why) => return not_checked(why),
    };
    let mb = r.effective_mb();
    let (source, from) = match r.source {
        HeapSource::Application => ("application", "its own driver profile"),
        HeapSource::Global => ("global", "the global profile"),
        HeapSource::Base => ("base", "the driver's base profile"),
        HeapSource::Default => ("default", "the driver's own predefined value"),
        HeapSource::Unset => ("unset", "the driver's Direct3D 12 default"),
    };
    let low = u64::from(mb) < min_mb;
    let event = json!({"event": "nv-shader-heap", "checked": true, "exe": exe_name, "min_mb": min_mb, "mb": mb, "bytes": r.bytes,
        "source": source, "exe_in_profile": r.exe_in_profile, "warned": low,
        "line": format!("NVIDIA shader heap for {exe_name}: {mb} MB ({from}), at least {min_mb} MB asked by the port's profile")});
    if !low {
        return (None, Some(event));
    }
    let id = format!("driver setting {SHADER_HEAP_SETTING:#010x}");
    let now = match r.source {
        HeapSource::Unset => format!("NVIDIA's shader heap for {exe_name} is the driver's Direct3D 12 default, {mb} MB: {id} is set neither in \
                                      a driver profile for {exe_name} nor in the global profile."),
        HeapSource::Application => format!("NVIDIA's shader heap for {exe_name} is {mb} MB ({id}, in the driver profile that holds {exe_name})."),
        HeapSource::Global => format!("NVIDIA's shader heap for {exe_name} is {mb} MB ({id}, from the global profile)."),
        HeapSource::Base => format!("NVIDIA's shader heap for {exe_name} is {mb} MB ({id}, from the driver's base profile: set neither in a \
                                     driver profile for {exe_name} nor in the global profile)."),
        HeapSource::Default => format!("NVIDIA's shader heap for {exe_name} is {mb} MB ({id}, the driver's own predefined value: set in no \
                                        driver profile)."),
    };
    let mut advice = profile.data.pointer("/notes/shader_heap").and_then(|v| v.as_str()).map(end_sentence)
        .unwrap_or_else(|| format!("This port's profile asks for at least {min_mb} MB."));
    // 1.0.22: a port that makes the title's pipelines up front (`[launch] pipelines_up_front`), with
    // the heap at the driver's default: what Bench saw on such a run (`[notes] shader_heap_seen`)
    let at_default = matches!(r.source, HeapSource::Unset | HeapSource::Default | HeapSource::Base);
    if at_default && profile.data.pointer("/launch/pipelines_up_front").and_then(|v| v.as_bool()) == Some(true) {
        if let Some(seen) = profile.data.pointer("/notes/shader_heap_seen").and_then(|v| v.as_str()) {
            advice = format!("{advice} {}", end_sentence(seen));
        }
    }
    let text = format!("{now} {advice} The setting goes by program name: set it for {exe_name}, not for the game's executable, with NVIDIA Profile \
                        Inspector{}. Bench does not change driver settings; the run goes ahead.",
                       profile.data.pointer("/notes/shader_heap_tool").and_then(|v| v.as_str()).map(|t| format!(", or {t}")).unwrap_or_default());
    (Some(json!({"code": NV_SHADER_HEAP_DEFAULT, "text": text, "mb": mb, "min_mb": min_mb, "source": source})), Some(event))
}

/// 1.0.25: a port build known to stall with some NVIDIA drivers (`[launch.nv_driver_stall]`; larp
/// before 2026-12-06 with 616 to 620: one shader never finishes compiling). A warning before Run
/// when the executable lacks the fixed builds' string (`lacks_exe_string`; unreadable: no warning)
/// and an NVIDIA driver (`drivers`: the registry's DriverVersion of each NVIDIA card) lies in
/// `driver_from..=driver_to`. Never a refusal.
pub const NV_DRIVER_STALL: &str = "NV_DRIVER_STALL";
pub(crate) fn nv_driver_stall_check(profile: &layers::Profile, drivers: &[String], has_string: &dyn Fn(&str) -> Option<bool>) -> Option<Value> {
    let t = profile.data.pointer("/launch/nv_driver_stall")?;
    let hundredths = |s: &str| -> Option<u32> {
        let (a, b) = s.trim().split_once('.')?;
        Some(a.parse::<u32>().ok()? * 100 + b.parse::<u32>().ok()?)
    };
    let from = hundredths(t.get("driver_from")?.as_str()?)?;
    let to = hundredths(t.get("driver_to")?.as_str()?)?;
    let hit = drivers.iter().filter_map(|d| nvidia_driver_version(d)).find(|v| (from..=to).contains(v))?;
    if let Some(s) = t.get("lacks_exe_string").and_then(|v| v.as_str()) {
        if has_string(s) != Some(false) {
            return None;
        }
    }
    let text = t.get("text").and_then(|v| v.as_str())?;
    let driver = format!("{}.{:02}", hit / 100, hit % 100);
    Some(json!({"code": NV_DRIVER_STALL, "text": format!("{} This PC has NVIDIA driver {driver}; the run goes ahead.", end_sentence(text)),
                "driver": driver}))
}

/// NVIDIA's own driver number in hundredths from Windows' DriverVersion ("32.0.16.1664" -> 61664,
/// i.e. 616.64: the last five digits of the last two fields).
pub(crate) fn nvidia_driver_version(reg: &str) -> Option<u32> {
    let parts: Vec<&str> = reg.trim().split('.').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let tail = format!("{}{:0>4}", parts[parts.len() - 2], parts[parts.len() - 1]);
    if tail.len() < 5 {
        return None;
    }
    tail[tail.len() - 5..].parse().ok()
}

/// A run measured on shaders that are not warm (Run anyway), known before the launch. None when
/// the cache is warm, when the run warms it (Warm shaders and run, Warm up shaders), or when Run
/// first copies the shaders from the owner's play cache (`play_copy`: the copy decides).
pub(crate) fn cache_warning(state: &str, asked: WarmupMode, play_copy: bool) -> Option<Value> {
    (state != "warm" && !run_may_warm(asked) && !play_copy).then(|| json!({"code": "CACHE_NOT_WARM",
        "text": "Shaders aren't warmed for this port: they compile while the test measures, so it stutters and the frame times and score \
                 will be off. Warm shaders and run warms them first (not measured)."}))
}

/// What a run would start with, decided before the launch (owner, 2026-12-05: "camera not
/// pinned? ... why didn't it tell me before the run"): the port, the settings it applies (the
/// PortWatch plan, minus what the port cannot apply), the camera map, and every warning Bench can
/// know before the launch, in order ({"code", "text", ...}). [`start`] runs with it and the
/// launcher shows the same warnings before Run ([`plan_warnings`]): one source of truth.
pub(crate) struct RunPlan {
    pub det: bench_core::detect::Detection,
    pub profile: layers::Profile,
    pub layer_exe: PathBuf,
    /// The game executable (None only for the launcher's plan with no game folder known).
    pub game_exe: Option<PathBuf>,
    pub preset: Loaded,
    pub resolved: layers::Resolved,
    /// The PortWatch plan (None: another preset).
    pub pw_plan: Option<portwatch::Plan>,
    /// The camera map the pin uses (None only with a `blocker`).
    pub camera_map: Option<PathBuf>,
    pub warnings: Vec<Value>,
    /// Why the run is refused before the launch ([`camera_refusal`], or a launch variable naming
    /// the user's own layer data): the launcher disables Run with these words, `start` returns
    /// them as its error.
    pub blocker: Option<String>,
    /// The blocker's code: CAMERA_NOT_PINNED or OWNER_DATA_NAMED.
    pub blocker_code: &'static str,
    /// Checks made for the plan that the run records as events at its start, warned or not
    /// (1.0.19: `nv-shader-heap`, [`nv_heap_check`]).
    pub start_events: Vec<Value>,
}

/// The [`RunPlan`] of a run of `preset_id` with the port at `layer` on the game at `game` (its
/// folder or executable). `need_game`: a missing game executable is an error (a run); else the
/// game the launcher or config.toml knows is used, or none (the launcher's plan). The shader
/// cache is not part of it: [`cache_warning`] is added by the caller, which knows the cache as
/// the run will find it.
pub(crate) fn plan_run(svc: &RealService, layer: &Path, game: &Path, need_game: bool, preset_id: &str, overrides: &Overrides,
                       output_dir: &str) -> ServiceResult<RunPlan> {
    if !layer.exists() {
        return Err(err("unsupported-layer", "No port picked (or the path does not exist)."));
    }
    let (det, sup, _) = svc.detection(layer)?;
    if sup.level == "unsupported" {
        return Err(err("unsupported-layer", sup.reasons.first().cloned().unwrap_or_else(|| "This port is not supported.".into())));
    }
    let profile = det.profile.clone();
    let layer_exe = RealService::layer_exe(layer, &det).ok_or_else(|| err("unsupported-layer", "No port executable found: point the port field at the executable."))?;
    if !profile.launchable() {
        return Err(err("unsupported-layer", format!("The {} profile cannot launch yet.", profile.id)));
    }
    let cfg = svc.tool_config();
    let game_exe = match svc.find_game_exe(game) {
        Some(g) => Some(g),
        None if need_game => return Err(err("bad-game-folder", "The game folder does not hold the game executable.")),
        None => svc.known_game_exe(&cfg),
    };
    let preset = svc.load_preset(preset_id)?;
    svc.refuse_overrides(&preset, overrides)?;
    let mut warnings: Vec<Value> = vec![];
    // PortWatch first: the card maker's row when the port can apply it exactly, else the closest
    // settings it supports with every difference listed (owner, 2026-12-04: "serve a warning and
    // mention which setting doesn't match portwatch but still allow the run"); refused only when no
    // setting can help (an unknown card, a port made for other cards): then the run goes ahead with
    // the preset's own settings, warned and marked closest (owner, 2026-12-04: "Yes, warnings").
    // The tool never changes Windows' display settings. Then the settings this port cannot apply:
    // skipped, the run goes ahead with the rest (owner, 2026-12-04: "Yes, warnings"); a setting left
    // out is the port's own default. Both decided before the shader cache is checked: the settings
    // key it, and the plan and the launcher's cache check use the same computation
    // (RealService::run_settings), so the cache stamp a run writes is judged against the same settings.
    let rs = svc.run_settings(&preset, &profile, Some(&layer_exe));
    let resolved = rs.resolved;
    let pw_plan = rs.pw_plan;
    if let Some(plan) = &pw_plan {
        match &rs.pw_unmatched {
            Some(why) => warnings.push(json!({"code": "PORTWATCH_NOT_MATCHED", "why": why,
                "text": format!("PortWatch settings could not be matched: {} The run goes ahead with the preset's own settings and is marked closest, not exact.",
                                end_sentence(why))})),
            None => {
                if let Some(text) = plan.warning() {
                    warnings.push(json!({"code": "PORTWATCH_CLOSEST", "text": text}));
                } else if portwatch::fixed_by_build(&profile) {
                    // exact or not is the internal resolution in the port's log, after the run
                    warnings.push(json!({"code": "PORTWATCH_AFTER_RUN", "text": portwatch::fixed_by_build_warning()}));
                }
            }
        }
    }
    if !rs.skipped.is_empty() {
        let keys = &rs.skipped_keys;
        warnings.push(json!({"code": "SETTINGS_SKIPPED", "skipped": keys, "why": rs.skipped,
            "text": format!("This port cannot apply: {}. The run goes ahead without {} (the port's own default).",
                            rs.skipped.join(", "), if keys.len() == 1 { "it" } else { "them" })}));
    }
    // The camera pin: a port that cannot pin, no camera map or an unusable one refuses the run
    // before the launch (owner, 2026-12-05: "no, refuse such runs"): its numbers could not be
    // compared. A pin that fails or is lost in the run stops it too.
    // The map: [camera] map when set, else the one shipped for this game build (RealService::camera_map_for,
    // the same choice detection and the launch plan make).
    let (camera_map, map_problem) = match svc.camera_map_for(&cfg, game_exe.as_deref()) {
        Ok(m) => (Some(m), None),
        Err(why) => (None, Some(why)),
    };
    let blocker = pin_impossible(&profile, camera_map.as_deref())
        .map(|why| if profile.has("camera_pin") { map_problem.unwrap_or(why) } else { why })
        .map(|why| camera_refusal(&why));
    let camera_map = if blocker.is_some() { None } else { camera_map };
    let mut blocker_code = CAMERA_NOT_PINNED;
    // the user's own layer data must stay out of the run: a launch variable (or the start folder)
    // that names it refuses the run, for the CLI and the launcher alike (one check:
    // prewarmrun::owner_data_named, the seed guard's folders). The launch as the run makes it,
    // in this port build's own cache and home (read only)
    let blocker = blocker.or_else(|| {
        let (out_root, _) = svc.out_root(output_dir);
        let croot = svc.cache_root(&out_root);
        let dirs = svc.port_dirs(&croot, &out_root, &profile, Some(&layer_exe));
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let run = out_root.join("<run folder>");
        let (le, ge, rd, cd, hd, sd) = (s(&layer_exe), game_exe.as_deref().map(s).unwrap_or_default(), s(&run), s(&dirs.cache), s(&dirs.home),
                                        s(&run.join("data")));
        let paths = layers::LaunchPaths { layer_exe: &le, game_exe: &ge, run_dir: &rd, cache_dir: &cd, save_dir: Some(&sd), home_dir: Some(&hd) };
        let lp = layers::launch_plan(&profile, &resolved.settings, &paths, None);
        let extras = layers::launch_extras(&profile, &paths);
        let named = crate::prewarmrun::owner_data_named(&profile, &lp.env, extras.cwd.as_deref());
        (!named.is_empty()).then(|| {
            blocker_code = OWNER_DATA_NAMED;
            owner_data_refusal(&named)
        })
    });
    // nothing presses A for this port
    let scenario = defs::load_scenario(&svc.scenario_id(), &svc.src).map_err(|e| err("io", e.to_string()))?;
    warnings.extend(press_a_warning(&profile, &scenario.data));
    // frame times without the right to read present events
    warnings.extend(frame_log_warning(&profile, crate::real::host().present_capture));
    // present events this Windows describes differently from what Bench decodes (read once per
    // process from the manifests; no trace session is started)
    warnings.extend(present_layout_warning(&profile, &crate::real::present_layout_problems()));
    // a runtime the settings need that this build does not have (DLSS's files): looked for as the
    // run looks for it (the port's switch in Bench's environment, then beside the exe)
    if let Some(rt) = layers::find_runtime(&profile, &resolved.settings, &layer_exe.to_string_lossy(),
                                           &|k| std::env::var(k).ok().filter(|v| !v.is_empty()), &|p| p.is_file()) {
        if rt.dir.is_none() && rt.wanted {
            warnings.push(json!({"code": rt.flag, "text": format!("{} unavailable: {} (report flag {}).", portwatch::runtime_name(&rt.flag),
                                                                    rt.reason.clone().unwrap_or_default(), rt.flag)}));
        }
    }
    // the graphics card maker test override (the run is flagged GPU_VENDOR_OVERRIDDEN)
    if let Some(l) = svc.vendor_facts().override_line() {
        warnings.push(json!({"code": "GPU_VENDOR_OVERRIDE", "text": l}));
    }
    // 1.0.19: NVIDIA's shader heap for this port's executable, read from the driver (never changed)
    let mut start_events = vec![];
    // asked by the full path (NVIDIA: only that always gives the profile the driver applies)
    let exe_path = std::path::absolute(&layer_exe).unwrap_or_else(|_| layer_exe.clone()).to_string_lossy().replace('/', "\\");
    let nvidia = crate::real::host().gpu_vendors.iter().any(|v| v == "nvidia");
    let (heap_warning, heap_event) = nv_heap_check(&profile, &exe_path, nvidia, &bench_win::nvdrs::shader_heap);
    warnings.extend(heap_warning);
    start_events.extend(heap_event);
    // 1.0.25: a port build known to stall with this NVIDIA driver (read only; larp before 2026-12-06)
    if nvidia && profile.data.pointer("/launch/nv_driver_stall").is_some() {
        let drivers: Vec<String> = bench_win::sysinfo::gpus().into_iter().filter(|g| g.model.to_ascii_lowercase().contains("nvidia"))
            .filter_map(|g| g.driver_version).collect();
        warnings.extend(nv_driver_stall_check(&profile, &drivers, &|s| bench_win::shadercache::exe_contains(&layer_exe, s)));
    }
    Ok(RunPlan { det, profile, layer_exe, game_exe, preset, resolved, pw_plan, camera_map, warnings, blocker, blocker_code, start_events })
}

/// The warnings the launcher shows before Run (and again on the confirm) for this port, game
/// folder and preset: [`plan_run`]'s, and the shader cache's as Run would find it. Empty when no
/// run could start (the launcher says why elsewhere). `short_run`: the cache is judged for the short
/// run's shot set, as the cache banner judges it (a cache a short warm-up made is warm for it only).
/// `output`: the results folder the run would use (CLI `--output`), else the saved one. Nothing is
/// written ([`RealService::port_dirs`] only reads).
pub(crate) fn plan_warnings(svc: &RealService, layer: &Path, game: &Path, preset_id: &str, overrides: &Overrides, short_run: bool,
                            output: Option<&str>) -> Vec<PlanWarning> {
    let cfg_out = output.map(str::to_string)
        .unwrap_or_else(|| crate::service::Service::load_config(svc).ok().map(|c| c.output_dir).unwrap_or_default());
    let Ok(plan) = plan_run(svc, layer, game, false, preset_id, overrides, &cfg_out) else { return vec![] };
    // a refusal comes first: the launcher disables Run with its words
    if let Some(b) = &plan.blocker {
        return vec![PlanWarning { code: plan.blocker_code.into(), text: b.clone(), blocks: true }];
    }
    let mut w = plan.warnings;
    let (out_root, _) = svc.out_root(&cfg_out);
    let croot = svc.cache_root(&out_root);
    // the port build's own cache and home, as the run would pick them (docs/DESIGN.md, "Cache and home per port")
    let dirs = svc.port_dirs(&croot, &out_root, &plan.profile, Some(&plan.layer_exe));
    let (cache_dir, home) = (dirs.cache, dirs.home);
    let state = svc.cache_state(&plan.profile, Some(&plan.layer_exe), &json!(plan.resolved.settings), &cache_dir, &home, plan.game_exe.as_deref(),
                                short_run.then_some(defs::SHORT_SET));
    let word = state["state"].as_str().unwrap_or("unknown").to_string();
    let play_copy = word != "warm" && svc.play_offer(&plan.profile, &plan.layer_exe, &cache_dir, &croot, &word).is_ok();
    w.extend(cache_warning(&word, WarmupMode::Ask, play_copy));
    w.iter().map(|x| PlanWarning { code: vstr(&x["code"]), text: vstr(&x["text"]), blocks: false }).collect()
}

/// `s` as one sentence: a capital first letter and a final full stop.
fn end_sentence(s: &str) -> String {
    let t = s.trim().trim_end_matches('.');
    let mut c = t.chars();
    match c.next() {
        Some(f) => format!("{}{}.", f.to_uppercase(), c.as_str()),
        None => String::new(),
    }
}

/// The harness time asked for shot `shot`'s still (stills.json `all`, n 0), else the middle of
/// its segment from markers.jsonl (a still the worker never got to).
fn still_time(doc: &Value, run_dir: &Path, seg: &str, shot: &str) -> Option<f64> {
    let asked = doc["all"].as_array().into_iter().flatten().find(|s| s["shot"] == shot && s["n"] == 0).and_then(|s| s["asked"].as_f64());
    asked.or_else(|| {
        let marks: Vec<Value> = std::fs::read_to_string(run_dir.join("markers.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let at = |ev: &str| marks.iter().find(|m| m["event"] == ev && m["id"] == seg).and_then(|m| m["t"].as_f64().or_else(|| m["planned"].as_f64()));
        Some((at("segment-start")? + at("segment-end")?) / 2.0)
    })
}

fn has_still(doc: &Value, shot: &str) -> bool {
    doc["shots"].as_array().into_iter().flatten().any(|r| r["shot"] == shot)
}

/// Shot stills from the run's video for the measured shots the game window gave none
/// (stillstall, 2026-12-04): stills.json `shots` gets them with `method` "video" and `video_s`, a
/// `still-from-video` event (warn) each.
fn stills_from_video(doc: &mut Value, segs: &[(String, Option<String>)], run_dir: &Path, start_epoch: f64, size: (u32, u32), ev: &EventLog) {
    let mp4 = run_dir.join("video.mp4");
    for (seg, shot) in segs {
        let Some(shot) = shot.as_deref() else { continue };
        if has_still(doc, shot) {
            continue;
        }
        let Some(t) = still_time(doc, run_dir, seg, shot) else { continue };
        let vs = ((t - start_epoch) * 1000.0).round() / 1000.0;
        let grab_error = doc["all"].as_array().into_iter().flatten().find(|s| s["shot"] == shot && s["n"] == 0).map(|s| s["error"].clone()).unwrap_or(json!("the stills worker had not taken it"));
        match bench_win::stills::still_from_video(run_dir, &mp4, shot, vs, Some(size)) {
            Ok((file, w, h)) => {
                if let Some(list) = doc["shots"].as_array_mut() {
                    list.push(json!({"shot": shot, "segment": seg, "file": file, "width": w, "height": h, "method": "video", "video_s": vs}));
                }
                if let Some(s) = doc["all"].as_array_mut().and_then(|a| a.iter_mut().find(|s| s["shot"] == shot && s["n"] == 0)) {
                    s["method"] = json!("video");
                    s["file"] = json!(file);
                }
                ev.ev(json!({"event": "still-from-video", "severity": "warn", "shot": shot, "segment": seg, "video_s": vs, "file": file,
                             "grab_error": grab_error, "detail": "the game window gave no picture: the still is the video's frame at the shot's scheduled time"}));
            }
            Err(e) => {
                doc["video_errors"][shot] = json!(e);
            }
        }
    }
}

/// The measured shots still without a still: a `still-missing` event (warn) each, with why; their
/// "shot: why" list.
fn stills_missing(doc: &mut Value, segs: &[(String, Option<String>)], no_video: &str, ev: &EventLog) -> Vec<String> {
    let mut out = vec![];
    for (seg, shot) in segs {
        let Some(shot) = shot.as_deref() else { continue };
        if has_still(doc, shot) {
            continue;
        }
        let grab = doc["all"].as_array().into_iter().flatten().find(|s| s["shot"] == shot && s["n"] == 0)
            .map(|s| s["error"].as_str().unwrap_or("no picture").to_string())
            .unwrap_or_else(|| "the stills worker had not taken it when the run ended".into());
        let video = doc["video_errors"][shot].as_str().map(String::from).unwrap_or_else(|| no_video.to_string());
        let why = format!("game window: {grab}; video: {video}");
        ev.ev(json!({"event": "still-missing", "severity": "warn", "shot": shot, "segment": seg, "reason": why}));
        out.push(format!("{shot} ({why})"));
    }
    out
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// A crash dump written since `since` (epoch seconds) for the port (1.0.16, crash evidence for
/// bench_core::crash): any `.dmp` in the run folder, or one named after the port's exe in
/// Windows Error Reporting's folders (the user's `%LOCALAPPDATA%\CrashDumps`, read only, and the
/// one in the port's private home). Its file name, or None. Nothing is opened or moved.
pub(crate) fn crash_dump_since(layer_exe: &Path, dirs: &[PathBuf], since: f64) -> Option<String> {
    let exe = layer_exe.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut all: Vec<(PathBuf, bool)> = dirs.iter().map(|d| (d.clone(), false)).collect();
    if let Some(l) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        all.push((PathBuf::from(l).join("CrashDumps"), true));
    }
    for (dir, wer) in all {
        let named = wer || dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("CrashDumps"));
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let lower = name.to_lowercase();
            if !lower.ends_with(".dmp") || (named && (exe.is_empty() || !lower.starts_with(&exe))) {
                continue;
            }
            let modified = e.metadata().ok().and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            if modified >= since {
                return Some(name);
            }
        }
    }
    None
}

fn err(code: &str, msg: impl Into<String>) -> ServiceError {
    ServiceError::new(code, msg)
}

fn utc(t: f64) -> String {
    report::utc(Some(t)).as_str().unwrap_or_default().to_string()
}

fn local_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// A run's folder name (also its run id): the local time first, so folders sort by time, then the
/// layer (its identity's name and release, slugified, e.g. "kilo-nvidia-landing13"; left out when
/// there is none), the scenario and the preset: "20261204-093709-kilo-nvidia-landing13-standard-series-x-default".
pub(crate) fn run_folder_name(stamp: &str, identity: &Value, exe: &Path, scenario: &str, preset: &str, custom: bool) -> String {
    let exe_s = exe.to_string_lossy();
    let layer = bench_core::layerid::run_slug(identity, Some(&exe_s))
        .or_else(|| {
            // no identity: the exe's own name (a user-profile folder is never used)
            let stem = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            Some(bench_core::layerid::slugify(&stem, 32)).filter(|s| !s.is_empty())
        });
    let mut parts = vec![stamp.to_string()];
    parts.extend(layer);
    parts.push(scenario.to_string());
    parts.push(preset.to_string());
    format!("{}{}", parts.join("-"), if custom { "-custom" } else { "" })
}

/// Everything a run needs, resolved before the thread starts.
#[derive(Clone)]
pub(crate) struct Ctx {
    /// "Warm up shaders": the warm-up pass alone, no measured run follows.
    warm_only: bool,
    /// "Warm shaders and run" (owner, 2026-12-04): the measured run's own game process first plays
    /// the warm-up (precompile when there is one, then the route through every shot with the
    /// warm-up's shortened waits, not measured, then the wait for the shaders still being made),
    /// goes back to the route's start and runs the measured pass, without closing the game.
    warm_then_measure: bool,
    profile: layers::Profile,
    detection: Value,
    layer_exe: PathBuf,
    game_exe: PathBuf,
    scenario: Loaded,
    path: Loaded,
    preset: Loaded,
    overrides: IndexMap<String, Value>,
    settings: IndexMap<String, Value>,
    out_root: PathBuf,
    out_label: String,
    cache_dir: PathBuf,
    home: PathBuf,
    /// which cache and home folders this port build uses and why (event `cache-folders`)
    cache_folders: Value,
    cfg: Value,
    camera_map: Option<PathBuf>,
    /// The camera pin's signature-scan cache (`<tool home>\cache\camera-scan`, bench-win `SigCache`).
    scan_cache: PathBuf,
    /// The learned shader warm-up lengths (`<tool home>\cache\warmup-stats.json`, bench-core `warmstats`).
    warm_stats: PathBuf,
    /// The learned title-screen and world loading times (`<tool home>\cache\load-stats.json`, bench-core `loadstats`).
    load_stats: PathBuf,
    saves_root: Option<PathBuf>,
    overlay: bool,
    overlay_hide: bool,
    /// Record the game window (`[video] enabled` and the launcher's checkbox).
    video: bool,
    /// "Produce evidence screenshot" (owner, 2026-12-05; on by default): the path's
    /// `evidence_screenshot_shot` at its steady moment, saved beside the HTML.
    evidence_screenshot: bool,
    video_opt: bench_win::video::VideoOptions,
    /// The window's PresentMon path (Settings, Advanced); empty: config.toml, then PATH.
    presentmon_path: String,
    ready_timeout_s: Option<f64>,
    spawn_prefix: Option<Vec<String>>,
    require_visible: bool,
    skip_system: bool,
    pretest_s: f64,
    /// Tests only: an injected fault ([`FAULT_HANG_AFTER_CLOSE`]).
    fault: Option<String>,
    /// Tests only: the desktop the fake starts on ([`crate::real::TestOptions::desktop`]).
    desktop: Option<String>,
    /// Tests only: simulated focus and input for the input guard ([`crate::real::TestOptions::input_script`]).
    input_script: Option<bench_win::inputguard::Script>,
    /// Keep data/ after the HTML is written (`[output] keep_raw`, the checkbox, `--keep-raw`).
    keep_raw: bool,
    /// `<base>-mosaic.jpg` of the stills after the run (on by default; the checkbox, `--no-mosaic`,
    /// `[output] stills_mosaic = false`).
    stills_mosaic: bool,
    /// Tests only: no data/, HTML or image ([`crate::real::TestOptions::legacy_layout`]).
    legacy_layout: bool,
    /// The PortWatch preset: one full-resolution evidence picture of the game window in the world.
    portwatch: bool,
    /// What the pre-run output check found (logged in the run's events).
    portwatch_note: Option<String>,
    /// Closest PortWatch: run.json `portwatch.match`, `mismatches` and `settings_used`
    /// ([`portwatch::Plan::record`]); Null for other presets.
    portwatch_plan: Value,
    /// The port can't apply PortWatch exactly: the badge and the mismatches for the result.
    not_exact: Option<NotExact>,
    /// The graphics card maker the run used and whether a test override set it (run.json `gpu_vendor`).
    gpu_vendor: Value,
    /// The plain-words test-override line, shown as a warning for the whole run (None: no override).
    gpu_vendor_line: Option<String>,
    /// The port's own switches for this run ([`RunRequest::port_env`], checked in [`start`]): set in
    /// the launch's environment after the profile's, run.json `port_switches`, flag PORT_SWITCHES_SET.
    port_env: Overrides,
    /// What the run starts with despite it (owner, 2026-12-04: "Yes, warnings"): `warning` events
    /// ({"code", "text", ...}) for PortWatch not matched and settings skipped.
    start_warnings: Vec<Value>,
    /// Checks of the plan recorded as events at the start ([`RunPlan::start_events`]).
    start_events: Vec<Value>,
    /// The port's name and identity (report `provenance.layer.identity`, bench_core::layerid).
    layer_identity: Value,
    /// Why a warm-up pass runs or not (event `warmup-decision`, [`warmup_decision`]).
    warmup_decision: Value,
    /// The shader pre-warm (docs/DESIGN.md, "Shader pre-warm"); None: the profile has none.
    prewarm: Option<Arc<crate::prewarmrun::Plan>>,
    /// The cap on the port's own preload (1.0.12, bench_core::preloadcap): its jobs switch, set in
    /// the launch's variables; the port itself starts below normal until the measured pass.
    preload_cap: bench_core::preloadcap::Cap,
}

/// Whether a separate warm-up pass runs, and the record of why (event `warmup-decision`).
///
/// Owner rule (2026-12-04): **Run never warms shaders by itself.** Warming happens only through an
/// explicit action: "Warm up shaders" (`Only`: the warm-up pass alone) or "Warm shaders and run"
/// (`WarmThenMeasure`: the warm-up in the measured run's own process, no separate pass). A cache
/// that is not warm (cold, stale, partial or unknown) with no such choice is asked about (None:
/// the launcher's warning with Warm shaders and run / Run anyway / Cancel; the CLI refuses without
/// --warm-then-run or --no-warmup). Run anyway (`Anyway`, `Proceed`) measures with no warm-up and
/// the report flags the cache. A saved "warm up first" (`Warm`, from before the rule) asks too.
/// So the bool is true only for `Only`.
pub(crate) fn warmup_decision(cache: &str, asked: WarmupMode) -> Option<(bool, Value)> {
    let asked_word = match asked { WarmupMode::Ask => "ask", WarmupMode::Warm => "warm", WarmupMode::Proceed => "proceed", WarmupMode::Only => "only",
                                   WarmupMode::WarmThenMeasure => "warm-then-measure", WarmupMode::Anyway => "anyway" };
    let rec = |warm: bool, wtm: bool, why: &str| json!({"event": "warmup-decision", "shader_cache": cache, "asked": asked_word, "warmup_pass": warm,
                                                       "forced": false, "warm_then_measure": wtm, "reason": why});
    Some(match (cache, asked) {
        (_, WarmupMode::Only) => (true, rec(true, false, "only the warm-up pass was asked (Warm up shaders / --warmup-only): no measured pass follows")),
        // "Warm shaders and run": no separate warm-up pass; the warm-up runs in the measured run's
        // own game process, before its measured pass (Ctx::warm_then_measure)
        (_, WarmupMode::WarmThenMeasure) => (false, rec(false, true,
            "Warm shaders and run was asked: the warm-up (precompile when the port has one, then the route, not measured) runs first, then the measured pass in the same game process")),
        ("warm", _) => (false, rec(false, false, "the shader cache is warm: no warm-up is needed")),
        (_, WarmupMode::Anyway | WarmupMode::Proceed) => (false, rec(false, false,
            "the shader cache is not warm and Run anyway was chosen: no warm-up (Run never warms shaders by itself); shaders compile during the measured route and the report flags the cache")),
        (_, WarmupMode::Ask | WarmupMode::Warm) => return None,
    })
}

/// Owner rule (2026-12-04): a Run (anything but "Warm up shaders" and "Warm shaders and run") never
/// warms: no warm-up pass, no in-process warm-up, no precompile from the shader pre-warm while the
/// cache is not warm.
pub(crate) fn run_may_warm(asked: WarmupMode) -> bool {
    matches!(asked, WarmupMode::Only | WarmupMode::WarmThenMeasure)
}

/// The learned warm-up lengths' key (bench_core::warmstats): the path's game build and id.
fn warm_key(path: &Value) -> (String, String) {
    let s = |k: &str| path.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    // a short run's warm-up plays only its shots' route: learned apart ("standard#short")
    match defs::shot_set_of(path) {
        Some(_) => (s("game_build"), format!("{}#{}", s("id"), defs::shot_set_id(path))),
        None => (s("game_build"), s("id")),
    }
}

/// What this warm-up is expected to take: this layer's earlier warm-ups of this game build and
/// path, else other layers', else the shipped default (bench_core::warmstats); for a pass with
/// shortened waits, the world settle within its cap and the route's skipped part (what shortened
/// passes learned, else what the halved settles alone save). Returns it and the seconds skipped.
fn warm_expectation(ctx: &Ctx, skip: Option<bench_core::warmskip::SkipCfg>) -> (bench_core::warmstats::Expectation, f64) {
    let (build, path_id) = warm_key(&ctx.path.data);
    let mut expect = bench_core::warmstats::WarmStats::load(&ctx.warm_stats).expect(&build, &path_id, &ctx.profile.id);
    let saved = if skip.is_some() {
        if let Some(cap) = skip.and_then(|c| c.world_cap()) {
            expect.settle_s = expect.settle_s.min(cap);
        }
        if expect.route_saved_s > 0.0 { expect.route_saved_s } else {
            skip.map(|c| bench_core::warmskip::settle_saving_s(ctx.path.data["segments"].as_array().map(|v| v.as_slice()).unwrap_or(&[]), &c)).unwrap_or(0.0)
        }
    } else { 0.0 };
    expect.route_saved_s = saved;
    (expect, saved)
}

/// Words in a switch's name that make it a preload or a build of shaders before the game
/// (`{P}_PRELOAD`, Darner's `{P}_FIRST_START_PRELOAD`, ...): never passed (owner, 2026-12-05:
/// "for all layers: never build all shaders", no opt-in).
const PORT_ENV_PRELOAD_WORDS: [&str; 3] = ["PRELOAD", "PRECOMPILE", "PREWARM"];
/// Name endings of switches that name a folder or a file (`{P}_CONFIG`, `{P}_LOG`, `{P}_GAME_DIR`,
/// ...): never passed, so a run's switches can't point the port at the user's own folders or move
/// the logs Bench reads.
const PORT_ENV_PATH_ENDINGS: [&str; 10] = ["_DIR", "_HOME", "_FILE", "_PATH", "_LOG", "_CONFIG", "_CSV", "_CWD", "_TIMES", "_BOOK"];

/// Every switch name the profile has Bench set, whatever the settings (upper case): `[launch.env]`,
/// `[launch.set]`, the preload cap's jobs switch, `[launch.runtime] env`, every settings map's key
/// (the preset's own switches), and the shader pre-warm's (`[prewarm]` set, cold_env, commands'
/// env, omit_set).
fn tool_switches(profile: &layers::Profile) -> Vec<(String, &'static str)> {
    const OWN: &str = "the tool sets this one itself for every run";
    const PRESET: &str = "the preset sets this one (presets are not changed per run)";
    const PREWARM: &str = "the shader pre-warm sets this one";
    let mut out: Vec<(String, &'static str)> = vec![];
    let launch = &profile.data["launch"];
    for t in ["env", "set"] {
        for k in launch[t].as_object().into_iter().flatten().map(|(k, _)| k) {
            out.push((k.to_uppercase(), OWN));
        }
    }
    // the preload cap's jobs switch (`[launch] preload_jobs_env`, 1.0.12) and the DLSS runtime's folder
    for k in [&launch["preload_jobs_env"], &launch["runtime"]["env"]] {
        if let Some(k) = k.as_str().filter(|s| !s.is_empty()) {
            out.push((k.to_uppercase(), OWN));
        }
    }
    for m in profile.data["map"].as_array().into_iter().flatten() {
        if let Some(k) = m["key"].as_str().filter(|s| !s.is_empty()) {
            out.push((k.to_uppercase(), PRESET));
        }
    }
    fn walk(v: &Value, out: &mut Vec<(String, &'static str)>) {
        match v {
            Value::Object(o) => for (k, x) in o {
                match (k.as_str(), x) {
                    ("set" | "cold_env" | "env", Value::Object(t)) => out.extend(t.keys().map(|n| (n.to_uppercase(), PREWARM))),
                    ("omit_set", Value::Array(a)) => out.extend(a.iter().filter_map(|n| n.as_str()).map(|n| (n.to_uppercase(), PREWARM))),
                    _ => walk(x, out),
                }
            },
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    walk(&profile.data["prewarm"], &mut out);
    out
}

/// The port's own switches a run asks for (`--port-env`), checked: each an environment variable
/// with the profile's prefix (`LONGROAD_...`) that Bench never sets itself ([`tool_switches`]: its
/// home, cache and key file, the preset's settings, the pre-warm's), that builds no shaders before
/// the game (no preload) and names no folder or file. A locked build (`upscaling.fixed_by_build`)
/// takes none. Upper-cased, as Windows treats variable names.
pub(crate) fn port_switches(profile: &layers::Profile, asked: &Overrides) -> Result<Overrides, String> {
    if asked.is_empty() {
        return Ok(Overrides::new());
    }
    let prefix = profile.data["prefix"].as_str().unwrap_or("").to_uppercase();
    if prefix.is_empty() {
        return Err(format!("The {} profile has no switch prefix: --port-env is for ports with their own switches.", profile.id));
    }
    // owner rule: nothing a locked build drops is passed (its `--set` is left out, its switches cleared).
    // Locked is the profile's `upscaling.fixed_by_build` only: a port with no preset setting Bench can
    // choose (an empty `capabilities.settings`) still reads its own switches.
    if bench_core::portwatch::fixed_by_build(profile) {
        return Err(format!("{} plays its built-in settings and takes no switch from Bench: --port-env is refused for it.", profile.id));
    }
    let prefix = format!("{prefix}_");
    let tool = tool_switches(profile);
    let mut out = Overrides::new();
    for (k, v) in asked {
        let key = k.trim().to_uppercase();
        if key.len() <= prefix.len() || !key.starts_with(&prefix) || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(format!("{k}: a port switch is one of the port's own variables, {prefix}<NAME>."));
        }
        if let Some((_, why)) = tool.iter().find(|(n, _)| *n == key) {
            return Err(format!("{k}: {why}."));
        }
        if PORT_ENV_PRELOAD_WORDS.iter().any(|w| key[prefix.len()..].contains(w)) {
            return Err(format!("{k}: a preload switch: Bench never builds all shaders before the game."));
        }
        if PORT_ENV_PATH_ENDINGS.iter().any(|e| key.ends_with(e)) {
            return Err(format!("{k}: a switch that names a folder or a file is not passed."));
        }
        let v = v.trim();
        let b = v.as_bytes();
        if v.contains(['\\', '/', '%']) || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
            return Err(format!("{k}={v}: a port switch's value is never a path."));
        }
        out.insert(key, v.to_string());
    }
    Ok(out)
}

/// Puts the checked port switches ([`port_switches`]) into a launch, after the profile's own:
/// through the port's set flag where it has one (VIctory's `play` clears every inherited switch and
/// takes `--set NAME=VALUE` last), else into its environment. Returns how they went in.
pub(crate) fn apply_port_switches(argv: &mut Vec<String>, env: &mut IndexMap<String, String>, set_flag: Option<&str>, port_env: &Overrides) -> String {
    let set_flag = set_flag.filter(|f| !f.is_empty());
    for (k, v) in port_env {
        match set_flag {
            Some(f) => argv.extend([f.to_string(), format!("{k}={v}")]),
            None => {
                // one name per variable whatever its case (Windows names are case-insensitive)
                env.retain(|n, _| !n.eq_ignore_ascii_case(k));
                env.insert(k.clone(), v.clone());
            }
        }
    }
    set_flag.unwrap_or("environment").to_string()
}

pub fn start(svc: &RealService, req: RunRequest, sink: Arc<dyn RunSink>) -> ServiceResult<RunHandle> {
    // everything known before the launch, warnings included: the same plan the launcher showed
    // before Run (plan_warnings)
    let RunPlan { det, profile, layer_exe, game_exe, preset, resolved, pw_plan, camera_map, warnings: mut start_warnings, blocker, blocker_code,
                  start_events } =
        plan_run(svc, Path::new(&req.layer_path), Path::new(&req.game_path), true, &req.preset_id, &req.overrides, &req.output_dir)?;
    // refused before anything is launched (the launcher said so and disabled Run)
    if let Some(b) = blocker {
        return Err(err(if blocker_code == OWNER_DATA_NAMED { "owner-data-named" } else { "camera-not-pinned" }, b));
    }
    let game_exe = game_exe.ok_or_else(|| err("bad-game-folder", "The game folder does not hold the game executable."))?;
    let ctx_profile_family = family_of(&profile.title, &profile.id);
    let port_env = port_switches(&profile, &req.port_env).map_err(|why| err("bad-port-env", why))?;
    if !port_env.is_empty() {
        let list = port_env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
        start_warnings.push(json!({"code": "PORT_SWITCHES_SET", "switches": port_env,
            "text": format!("Port switches set for this run: {list}. The port does not run as it ships (report flag PORT_SWITCHES_SET){}.",
                if pw_plan.is_some() { "; not an exact PortWatch result" } else { "" })}));
    }
    let overrides = IndexMap::new();
    let portwatch_run = pw_plan.is_some();
    let sid = svc.scenario_id();
    let scenario = defs::load_scenario(&sid, &svc.src).map_err(|e| err("io", e.to_string()))?;
    let path = defs::load_path(scenario.data["path"].as_str().unwrap_or("standard"), &svc.src).map_err(|e| err("io", e.to_string()))?;
    // "Short run" (owner, 2026-12-05; CLI --short): only the short set's shots, measured and warmed;
    // everything planned from the path (timeline, shots, warm-up route, estimates) follows it
    let shot_set = req.short_run.then_some(defs::SHORT_SET);
    let path = defs::path_for_set(path, shot_set, &svc.src).map_err(|e| err("bad-config", e.to_string()))?;
    if scenario.data["status"] == "unscouted" || path.data["status"] == "unscouted" || path.data["status"] == "retired" {
        return Err(err("bad-config", format!("Scenario {sid} is not scouted yet.")));
    }
    let cfg = svc.tool_config();
    let (out_root, out_label) = svc.out_root(&req.output_dir);
    let croot = svc.cache_root(&out_root);
    // this port build's own cache and home (docs/DESIGN.md, "Cache and home per port")
    let dirs = svc.port_dirs_for_run(&croot, &out_root, &profile, Some(&layer_exe));
    let cache_folders = dirs.event();
    let (cache_dir, home) = (dirs.cache, dirs.home);
    let mut state = svc.cache_state(&profile, Some(&layer_exe), &json!(resolved.settings), &cache_dir, &home, Some(&game_exe), shot_set);
    // the port's identity hashes its exe: done before the run slot is taken, so Cancel and
    // (which look the run up in the slot) never wait behind it
    let custom = resolved.custom();
    let layer_identity = layer_identity(&layer_exe, &ctx_profile_family, &req.advanced.layer_names, &cfg);
    // a short run's folder says so: "...-standard-short-series-x-default"
    let scen_label = match shot_set { Some(s) => format!("{sid}-{s}"), None => sid.clone() };
    let folder = run_folder_name(&local_stamp(), &layer_identity, &layer_exe, &scen_label, &preset.id, custom);
    // the run slot is taken before the play-cache copy below (1.0.19: two quick Run requests both
    // copied into the same cache folder), and given back if the start is refused after it
    let run_id = folder.clone();
    let ctl = Arc::new(RunCtl { id: run_id.clone(), run_dir: out_root.join(&folder), cancel: AtomicBool::new(false),
                              helper_failure: Default::default() });
    let claim = SlotClaim::take(&svc.current, &ctl).ok_or_else(|| err("busy", "A run is already going."))?;
    // a cache that is not warm is first seeded from the owner's play cache for this port, when there
    // is one (docs/DESIGN.md, "Seed from the play cache"): the warm-up decision below sees the result.
    // The launcher normally did this already (with progress); this covers the CLI. Cancel stops it.
    let play_seed = {
        let _seed_lock = crate::prewarmrun::seed_lock(&cache_dir)
            .ok_or_else(|| err("busy", "Shaders are being copied into this port's cache from your play cache: wait for the copy to finish."))?;
        match svc.play_offer(&profile, &layer_exe, &cache_dir, &croot, state["state"].as_str().unwrap_or("unknown")) {
            Ok(offer) => {
                let registry = svc.home.join("cache").join(crate::prewarmrun::REGISTRY);
                let r = crate::prewarmrun::seed_from_play(&offer, &profile, &layer_exe, &json!(resolved.settings), &cache_dir, &croot, &registry,
                                                          Some(&game_exe), &mut |_, _| {}, &|| ctl.cancel.load(Ordering::SeqCst));
                state = svc.cache_state(&profile, Some(&layer_exe), &json!(resolved.settings), &cache_dir, &home, Some(&game_exe), shot_set);
                r
            }
            Err(why) => bench_core::playseed::skipped_event(&why, bench_win::shadercache::read_stamp(&cache_dir).as_ref()),
        }
    };
    if ctl.cancel.load(Ordering::SeqCst) {
        return Err(err("cancelled", "The run was cancelled before the game started."));
    }
    let mut cache_word = state["state"].as_str().unwrap_or("unknown").to_string();
    // the cache check does not know the port's switches for this run (--port-env), and some are part
    // of the port's shader translation: a cache that reads warm is not known to be warm for them, so
    // the run asks for Warm shaders and run (--warm-then-run) or Run anyway (--no-warmup), as for
    // any cache not known to be warm
    if !port_env.is_empty() && cache_word == "warm" {
        cache_word = "unknown".into();
    }
    let cold = cache_word != "warm";
    // measured on shaders that are not warm (Run anyway): said from the start (the play cache was
    // copied above when it could be)
    start_warnings.extend(cache_warning(&cache_word, req.warmup, false));
    // "Warm up shaders" / --warmup-only: the warm-up pass alone, whatever the cache state (no
    // measured pass, no measured report)
    let warmup_only = req.warmup == WarmupMode::Only;
    // Run never warms by itself (owner, 2026-12-04): a separate warm-up pass only for "Warm up
    // shaders"; a cache that is not warm with no choice made is refused (the launcher asks first)
    let mut warmup_decision = match warmup_decision(&cache_word, req.warmup) {
        Some((_, d)) => d,
        None => return Err(err("cache-not-warm",
            "The shaders aren't warmed for this port: choose Warm shaders and run, or Run anyway (the frame times and score will be wrong).")),
    };
    warmup_decision["play_seed"] = play_seed;
    if !port_env.is_empty() && state["state"] == "warm" {
        warmup_decision["cache_read"] = json!("warm, taken as unknown: the port switches set for this run may change the shader translation");
    }
    // shader pre-warm (docs/DESIGN.md, "Shader pre-warm"): a seed and the port's precompile for a
    // cache that is not warm, only when warming was asked; a Run anyway on a cold cache measures it
    // as it is (owner, 2026-12-04: Run never warms shaders by itself)
    let prewarm = if cold && !run_may_warm(req.warmup) {
        warmup_decision["prewarm"] = json!("not used: Run anyway measures the cache as it is (no seed, no precompile)");
        None
    } else {
        crate::prewarmrun::plan(&cfg, &svc.home, &profile, &layer_exe, &game_exe, &croot, &cache_dir, &cache_word,
                                crate::prewarmrun::full_preload_retired_line(&cfg, req.advanced.full_preload).is_some()).map(Arc::new)
    };
    if let Some(l) = crate::prewarmrun::full_preload_retired_line(&cfg, req.advanced.full_preload) {
        warmup_decision["full_preload_retired"] = json!(l);
    }
    let portwatch_note = pw_plan.as_ref().map(|p| p.note.clone());
    let mapping = layers::map_settings(&profile, &resolved.settings);
    if !mapping.unsupported.is_empty() {
        // only what skipping a setting cannot remove is still refused
        return Err(err("bad-setting", format!("This port cannot apply: {}.", mapping.unsupported.join(", "))));
    }
    let vendor_facts = svc.vendor_facts();
    let preload_cap = bench_core::preloadcap::plan(&profile, preload_jobs_setting(req.advanced.preload_jobs, &cfg),
        bench_core::preloadcap::logical_processors(), &|k| std::env::var(k).ok());
    let ctx = Ctx {
        preload_cap,
        warm_only: warmup_only,
        warm_then_measure: req.warmup == WarmupMode::WarmThenMeasure,
        detection: det.record(),
        profile, layer_exe, game_exe, scenario, path, preset, overrides, settings: resolved.settings.clone(),
        out_root: out_root.clone(), out_label, cache_dir, home, cache_folders, cfg: cfg.clone(), camera_map,
        scan_cache: svc.home.join("cache").join("camera-scan"),
        warm_stats: svc.home.join("cache").join("warmup-stats.json"),
        load_stats: svc.home.join("cache").join("load-stats.json"),
        saves_root: cfg["saves"]["root"].as_str().filter(|s| !s.is_empty()).map(PathBuf::from),
        overlay: req.overlay, overlay_hide: req.advanced.overlay_hide_during_measurement,
        video: video_wanted(req.video, &cfg),
        evidence_screenshot: req.evidence_screenshot,
        video_opt: video_options(&cfg),
        presentmon_path: req.advanced.presentmon_path.clone(),
        ready_timeout_s: (req.advanced.readiness_timeout_s > 0).then_some(f64::from(req.advanced.readiness_timeout_s)),
        spawn_prefix: svc.opts.spawn_prefix.clone(), require_visible: !svc.opts.allow_hidden_window,
        skip_system: svc.opts.skip_system,
        pretest_s: svc.opts.pretest_seconds.unwrap_or_else(|| cfg["collectors"]["pretest_seconds"].as_f64().unwrap_or(12.0)),
        fault: svc.opts.fault.clone(),
        desktop: svc.opts.desktop.as_ref().map(|d| d.1.clone()),
        input_script: svc.opts.input_script.clone(),
        keep_raw: req.advanced.keep_raw || cfg["output"]["keep_raw"].as_bool().unwrap_or(false),
        stills_mosaic: req.advanced.mosaic && cfg["output"]["stills_mosaic"].as_bool().unwrap_or(true),
        legacy_layout: svc.opts.legacy_layout,
        portwatch: portwatch_run, portwatch_note,
        portwatch_plan: pw_plan.as_ref().map(|p| p.record()).unwrap_or(Value::Null),
        not_exact: pw_plan.as_ref().filter(|p| !p.exact()).map(NotExact::of),
        layer_identity,
        warmup_decision,
        prewarm,
        gpu_vendor: vendor_facts.record(), gpu_vendor_line: vendor_facts.override_line(), start_warnings, start_events,
        port_env,
    };
    let test_desktop = svc.opts.desktop.as_ref().map(|d| d.0);
    let slot_owner = svc.current.clone();
    let run_dir = ctl.run_dir.to_string_lossy().into_owned();
    // the result reaches the sink once: from the run thread, or from the watchdog when the run
    // thread is stuck (the slot is freed either way, so the tool can finish or run again)
    let delivery = Arc::new(Delivery::new({
        let sink = sink.clone();
        move |r: &RunResult| {
            *slot_owner.lock().unwrap_or_else(|e| e.into_inner()) = None;
            sink.finished(r);
        }
    }));
    // the cache counts as used now, even when the run only reads it (the settings' old-cache list)
    crate::retention::mark_used(&ctx.cache_dir);
    std::thread::Builder::new().name("run".into()).spawn(move || {
        if let Some(h) = test_desktop {
            // tests only: before any window, so the fake's window is found and nothing shows
            let _ = bench_win::desktop::attach_thread(h);
        }
        // a panic of the run thread ends the run as FAILED (the run's own guard has put the game's
        // memory back and closed it while unwinding) instead of leaving it unanswered
        *ACTIVE_RUN.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctl.clone());
        set_this_run(Some(ctl.clone()));
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| if warmup_only {
            warm_only(&ctx, &ctl, &sink, &delivery, &folder)
        } else {
            execute(&ctx, &ctl, &sink, &delivery, &folder, cold)
        })) {
            Ok(r) => r,
            Err(p) => panicked_result(&ctl, &bench_win::crashguard::panic_text(p.as_ref())),
        };
        {
            // each pass clears its own crash registration by token (run_once's Disarm); this is the
            // safety net, and only while no newer run has started (a run thread that returns after
            // its watchdog answered and a new run began leaves that run's registration alone)
            let mut a = ACTIVE_RUN.lock().unwrap_or_else(|e| e.into_inner());
            if a.as_ref().is_some_and(|c| Arc::ptr_eq(c, &ctl)) {
                bench_win::crashguard::clear_run();
                *a = None;
            }
        }
        delivery.deliver(&result);
    }).map_err(|e| err("io", format!("the run thread could not start: {e}")))?;
    // the run thread owns the slot now (its delivery frees it)
    claim.keep();
    Ok(RunHandle { run_id, run_folder: run_dir })
}

/// The run slot taken by `start` before the run thread exists: given back when the start is
/// refused or fails after taking it (only while the slot still holds this run).
struct SlotClaim {
    slot: Arc<Mutex<Option<Arc<RunCtl>>>>,
    ctl: Arc<RunCtl>,
    kept: bool,
}

impl SlotClaim {
    fn take(slot: &Arc<Mutex<Option<Arc<RunCtl>>>>, ctl: &Arc<RunCtl>) -> Option<Self> {
        let mut s = slot.lock().unwrap_or_else(|e| e.into_inner());
        if s.is_some() {
            return None;
        }
        *s = Some(ctl.clone());
        Some(Self { slot: slot.clone(), ctl: ctl.clone(), kept: false })
    }

    fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for SlotClaim {
    fn drop(&mut self) {
        if !self.kept {
            let mut s = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            if s.as_ref().is_some_and(|c| Arc::ptr_eq(c, &self.ctl)) {
                *s = None;
            }
        }
    }
}

/// The answer for a run whose thread panicked: FAILED, with the panic's text (the full record is
/// in crash-<time>.log in the tool's home and the run folder).
fn panicked_result(ctl: &RunCtl, msg: &str) -> RunResult {
    RunResult { run_id: ctl.id.clone(), status: RunStatus::Failed,
        message: format!("The test failed: the tool hit an internal error ({msg}). The game the run started was asked to close; \
                          crash-<time>.log in the run folder has the details."),
        run_folder: Some(ctl.run_dir.to_string_lossy().into_owned()), report_path: None, shots: vec![],
        private_commit_peak_gib: None, working_set_peak_gib: None, flags: vec!["TOOL_ERROR".into()], flag_details: vec![],
        loading: vec![], loading_cache: None, result: None, not_exact: None }
}

/// The run going on (set by its thread): its helper threads report a panic to it.
static ACTIVE_RUN: Mutex<Option<Arc<RunCtl>>> = Mutex::new(None);

/// Spawn one of the run's helper threads: a panic in it stops the run (as a failure, through the
/// cancel flag, so the game is closed the ordinary way) and still reaches `join` as before.
/// The Advanced setting "Preload jobs" (0: automatic), else `[prewarm] preload_jobs` in config.toml.
pub(crate) fn preload_jobs_setting(advanced: u32, cfg: &Value) -> u32 {
    if advanced > 0 { advanced } else { cfg["prewarm"]["preload_jobs"].as_u64().map(|n| n.min(1024) as u32).unwrap_or(0) }
}

/// The port back at normal priority for the measured pass (it starts below normal, 1.0.12), so the
/// measurement is as before. Its preload's processes, if any still run, keep below normal.
fn to_normal_priority(proc: &winproc::Launched, ev: &EventLog, when: &str) {
    let ok = proc.set_priority(winproc::Priority::Normal);
    ev.ev(json!({"event": "priority", "priority": "normal", "ok": ok, "when": when, "t": now()}));
    // the processor limit went when the window opened; checked again: none in the measured pass
    if proc.cpu_rate().is_some() {
        lift_cpu_limit(proc, ev, when);
    }
}

/// The Job's processor hard cap off (1.0.13): when the game window opens, and again at the
/// measured pass's start if it is still there. Nothing of it remains (no affinity was changed).
fn lift_cpu_limit(proc: &winproc::Launched, ev: &EventLog, when: &str) {
    let r = proc.set_cpu_rate(None);
    ev.ev(json!({"event": "cpu-limit-lifted", "ok": r.is_ok(), "error": r.err(), "cpu_rate_now": proc.cpu_rate(), "when": when, "t": now()}));
}

thread_local! {
    /// The run this thread works for: set on the run thread, handed to the helpers it spawns.
    static THIS_RUN: std::cell::RefCell<Option<Arc<RunCtl>>> = const { std::cell::RefCell::new(None) };
}

fn set_this_run(ctl: Option<Arc<RunCtl>>) {
    THIS_RUN.with(|r| *r.borrow_mut() = ctl);
}

fn this_run() -> Option<Arc<RunCtl>> {
    THIS_RUN.with(|r| r.borrow().clone())
}

fn spawn_helper<T: Send + 'static>(name: String, f: impl FnOnce() -> T + Send + 'static) -> std::io::Result<std::thread::JoinHandle<T>> {
    let tname = name.clone();
    // the helper belongs to the run of the thread that spawns it, not to whatever run is active
    // when it fails (1.0.19: a late helper of a run the watchdog ended stopped the next run)
    // (spawned from a thread that is not the run's: the run going on when it is spawned)
    let owner = this_run().or_else(|| ACTIVE_RUN.lock().unwrap_or_else(|e| e.into_inner()).clone());
    std::thread::Builder::new().name(name).spawn(move || {
        set_this_run(owner.clone());
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(v) => v,
            Err(p) => {
                helper_panicked(owner.as_ref(), &tname, &bench_win::crashguard::panic_text(p.as_ref()));
                std::panic::resume_unwind(p)
            }
        }
    })
}

/// Record a helper thread's panic on its own run and stop that run (first failure wins).
fn helper_panicked(owner: Option<&Arc<RunCtl>>, thread: &str, msg: &str) {
    if let Some(ctl) = owner {
        let mut g = ctl.helper_failure.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(format!("the tool's {thread} thread failed: {msg}"));
        }
        drop(g);
        ctl.cancel.store(true, Ordering::SeqCst);
    }
}

/// "VIctory" from "VIctory, play front-end with ...", "Leonida" from "Leonida (mandy, kuma): ...".
fn family_of(title: &str, id: &str) -> String {
    let t = title.split([',', ':', '(']).next().unwrap_or("").trim();
    if t.is_empty() { id.to_string() } else { t.to_string() }
}

/// The port's identity: its name from the first source that has one (the user's label by exe
/// hash, the version resource, a README, the folder, the exe name) and its build details.
fn layer_identity(exe: &Path, family: &str, labels: &std::collections::BTreeMap<String, String>, cfg: &Value) -> Value {
    let mut i = bench_win::layerid::gather(exe, Some(family), None);
    if let Some(sha) = i.sha256.clone() {
        let key = sha.to_ascii_lowercase();
        i.user_label = labels.iter().find(|(k, v)| k.to_ascii_lowercase() == key && !v.trim().is_empty()).map(|(_, v)| v.clone())
            .or_else(|| cfg["layer_names"].as_object().and_then(|m| m.iter().find(|(k, _)| k.to_ascii_lowercase() == key))
                .and_then(|(_, v)| v.as_str()).filter(|v| !v.trim().is_empty()).map(String::from));
    }
    bench_core::layerid::identify(&i)
}

/// A measured run: one game process. Run never warms shaders by itself (owner, 2026-12-04): no
/// warm-up pass is ever scheduled here; "Warm shaders and run" warms inside this same process
/// ([`Ctx::warm_then_measure`], [`run_once`]), "Warm up shaders" is [`warm_only`].
fn execute(ctx: &Ctx, ctl: &Arc<RunCtl>, sink: &Arc<dyn RunSink>, delivery: &Arc<Delivery>, folder: &str, cold: bool) -> RunResult {
    // the seed for a cold cache (only planned when warming was asked), copied before the pass
    if let Some(p) = ctx.prewarm.as_deref() {
        let _ = p.do_seed(&ctx.cache_dir, &utc(now()));
    }
    let warmed = (cold && !ctx.warm_then_measure).then_some(false);
    let warm_prev: Option<Value> = None;
    if let Some(h) = ctl.helper_failure.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return panicked_result(ctl, &h);
    }
    if ctl.cancel.load(Ordering::SeqCst) {
        return RunResult { run_id: ctl.id.clone(), status: RunStatus::Cancelled, message: "The test was cancelled.".into(), run_folder: None,
            report_path: None, shots: vec![], private_commit_peak_gib: None, working_set_peak_gib: None, flags: vec!["CANCELLED".into()], flag_details: vec![],
            loading: vec![], loading_cache: None, result: None, not_exact: None };
    }
    let r = run_with_relaunch(ctx, ctl, sink, delivery, folder, false, warmed, warm_prev);
    finish(ctx, ctl, r, "")
}

/// [`run_once`], and once more when the port crashed before the game world on its first start
/// (1.0.24, [`bench_core::relaunch`]): the first start's files go into `attempt-1` inside the same
/// run folder, the second start goes on there with the same plan, settings, cache and port home
/// (as the first start left them), a fresh save copy and its own process, Job, guards, recorder
/// and watchdog. A second crash ends the run as a crash does, and its failure names both.
fn run_with_relaunch(ctx: &Ctx, ctl: &Arc<RunCtl>, sink: &Arc<dyn RunSink>, delivery: &Arc<Delivery>, folder: &str, warmup_pass: bool,
                     warmup_before: Option<bool>, warm_prev: Option<Value>) -> Outcome {
    let mut first = run_once(ctx, ctl, sink, delivery, folder, warmup_pass, warmup_before, warm_prev.clone(), None);
    // 1.0.25: the first start's early-end report, held for a second start that then did not happen
    // (a Stop while the first start's files were moved writes none: the user asked for nothing more)
    let report_due = |mut o: Outcome| -> Outcome {
        if let (Some(failure), Some(ev)) = (o.early_report_due.take(), o.ev.clone()) {
            if !ctl.cancel.load(Ordering::SeqCst) {
                let reason = o.reason.clone().unwrap_or_else(|| "the path did not start".into());
                let dir = o.run_dir.clone();
                early_report(ctx, &dir, &mut o, &ev, &reason, failure, warmup_pass);
            }
        }
        o
    };
    let Some(end) = first.attempt_end.clone() else { return report_due(first) };
    let facts = relaunch_facts(ctx, ctl, &end);
    let Some(ev) = first.ev.clone() else { return report_due(first) };
    if let Err(why) = bench_core::relaunch::decide(&facts) {
        // only a crash says why it was not followed by another start (anything else is as before)
        if end.ending == bench_core::relaunch::Ending::Crashed {
            ev.ev(json!({"event": "relaunch-skipped", "why": why}));
        }
        return report_due(first);
    }
    if ctl.helper_failure.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return report_due(first);
    }
    // the first start's files into attempt-1, under its log's lock (a late record of the first start
    // goes there too, never into the second start's files); all or nothing
    let dir = first.run_dir.clone();
    let to = dir.join(bench_core::relaunch::ATTEMPT_DIR);
    let moved = match ev.moving_to(&to, || move_attempt(&dir, &to)) {
        Ok(m) => m,
        Err(why) => {
            ev.ev(json!({"event": "relaunch-skipped", "why": format!("the first start's files could not be moved aside, so they are kept as they are: {why}")}));
            return report_due(first);
        }
    };
    // a Stop during the move ends the run for good: the first start's files go back where they were
    if ctl.cancel.load(Ordering::SeqCst) {
        let _ = ev.moving_to(&dir, || move_back(&dir, &to, &moved));
        return first;
    }
    // the second start goes ahead: the first start writes no report (its files are kept as they are)
    first.early_report_due = None;
    let first_events: Vec<Value> = std::fs::read_to_string(to.join("events.jsonl")).unwrap_or_default().lines()
        .filter_map(|l| serde_json::from_str(l).ok()).collect();
    let info = Relaunch { run_dir: dir, first: end, first_events, moved };
    let mut second = run_once(ctx, ctl, sink, delivery, folder, warmup_pass, warmup_before, warm_prev, Some(&info));
    // the second start crashed as well: the run ends as a crash does, naming both
    if second.attempt_end.as_ref().is_some_and(|e| e.ending == bench_core::relaunch::Ending::Crashed) {
        // (its early-end report already names both: run_once adds the sentence there)
        let also = info.first.crash.also_first();
        second.reason = second.reason.map(|r| if r.contains(&also) { r } else { format!("{r} {also}") });
        second.failure = second.failure.map(|r| if r.contains(&also) { r } else { format!("{r} {also}") });
    }
    second
}

/// Move every entry of the run folder into `to` (made here). All or nothing: on a failure what
/// moved goes back. Returns the names moved.
fn move_attempt(run_dir: &Path, to: &Path) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", bench_core::relaunch::ATTEMPT_DIR))?;
    let name_of_to = to.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    let entries: Vec<_> = std::fs::read_dir(run_dir).map_err(|e| e.to_string())?.filter_map(|e| e.ok())
        .filter(|e| e.file_name() != name_of_to).collect();
    let mut moved: Vec<String> = vec![];
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Err(err) = crate::resultfile::rename_retry(&e.path(), &to.join(&name), crate::resultfile::RENAME_RETRY) {
            let _ = move_back(run_dir, to, &moved);
            return Err(format!("{name}: {err}"));
        }
        moved.push(name);
    }
    Ok(moved)
}

/// Undo [`move_attempt`]: the names back from `to` into the run folder, then `to` itself when empty.
fn move_back(run_dir: &Path, to: &Path, moved: &[String]) -> Result<(), String> {
    let mut failed = vec![];
    for name in moved.iter().rev() {
        if crate::resultfile::rename_retry(&to.join(name), &run_dir.join(name), crate::resultfile::RENAME_RETRY).is_err() {
            failed.push(name.clone());
        }
    }
    let _ = std::fs::remove_dir(to); // only when empty
    if failed.is_empty() { Ok(()) } else { Err(format!("left in {}: {}", bench_core::relaunch::ATTEMPT_DIR, failed.join(", "))) }
}

/// "Warm up shaders" (launcher) / `--warmup-only` (CLI): the run's own warm-up pass (launch,
/// title, world, route, drain, graceful close: [`run_once`] with `warmup_pass`), then nothing:
/// no measured pass and no measured report. The warm-up pass keeps its own folder
/// (`<run>-warmup`, its log and warm-up record, as before a measured run). Completed when the pass
/// had no failure and either closed gracefully or grew the shader cache (the same bar
/// [`execute`] uses before a measured run).
fn warm_only(ctx: &Ctx, ctl: &Arc<RunCtl>, sink: &Arc<dyn RunSink>, delivery: &Arc<Delivery>, folder: &str) -> RunResult {
    let w = run_with_relaunch(ctx, ctl, sink, delivery, &format!("{folder}-warmup"), true, None, None);
    let cancelled = ctl.cancel.load(Ordering::SeqCst);
    let ok = !cancelled && w.failure.is_none() && (w.graceful || w.warm_cache_grew);
    let (status, message) = if cancelled {
        (RunStatus::Cancelled, "The warm-up was cancelled; the game was closed.".to_string())
    } else if ok {
        (RunStatus::Completed, warm_done_line(w.warm_summary.as_ref()))
    } else {
        (RunStatus::Failed, format!("The warm-up pass failed: {}",
            w.failure.clone().or_else(|| w.reason.clone()).unwrap_or_else(|| "it did not close gracefully and its shader cache did not grow".into())))
    };
    RunResult {
        run_id: ctl.id.clone(), status, message, run_folder: Some(w.run_dir.to_string_lossy().into_owned()),
        report_path: None, shots: vec![], private_commit_peak_gib: w.commit_peak, working_set_peak_gib: w.ws_peak,
        flags: if cancelled { vec!["CANCELLED".into()] } else { w.flags }, flag_details: if cancelled { vec![] } else { w.flag_details }, loading: w.loading, loading_cache: w.loading_cache, result: None, not_exact: None,
    }
}

/// The run folder's one file (`<base>.html`), its result image and what happens to data/
/// (docs/DESIGN.md, "One file per run"). Once per folder: the watchdog and a late run thread get
/// the same answer.
fn finalize_folder(ctx: &Ctx, o: &Outcome) -> Option<RunFiles> {
    if ctx.legacy_layout || !o.run_dir.is_dir() {
        return None;
    }
    let fin = crate::resultfile::finalize(&o.run_dir, &crate::resultfile::Options {
        keep_raw: ctx.keep_raw, stills_mosaic: ctx.stills_mosaic, video: ctx.video, run_ok: o.ok,
        failure: o.reason.clone().or_else(|| o.failure.clone()), tool: format!("GTAVI-Bench {}", crate::real::VERSION),
        report_problems: !o.report_problems.is_empty(),
        layer: Some(json!({"name": ctx.profile.title, "profile": {"id": ctx.profile.id},
                           "identity": if ctx.layer_identity.is_object() { ctx.layer_identity.clone() } else { Value::Null }})),
    });
    Some(fin.to_dto())
}

fn finish(ctx: &Ctx, ctl: &RunCtl, o: Outcome, prefix: &str) -> RunResult {
    // a helper thread's panic stopped the run through the cancel flag: a failure, not a cancel
    let helper = ctl.helper_failure.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // the allocator's last resort closed the game to get memory back (defect 33)
    let closed_for_memory = bench_win::crashguard::take_closed_game_for_memory();
    let cancelled = ctl.cancel.load(Ordering::SeqCst) && helper.is_none();
    let status = if cancelled { RunStatus::Cancelled } else if o.ok && helper.is_none() && !closed_for_memory { RunStatus::Completed } else { RunStatus::Failed };
    let mut message = if let Some(h) = &helper {
        format!("The test failed: {h}. The run was stopped and the game was closed.")
    } else if closed_for_memory {
        format!("The test failed: Windows ran out of memory (the commit limit was reached), so the tool closed the game to keep running ({}).",
                o.reason.clone().unwrap_or_else(|| "the game closed".into()))
    } else if o.ok {
        // 1.0.19: measured, never "valid" (a shot counts as measured when it has frame times)
        // 1.0.26: a port that ended by itself at the end is a warning on a completed run
        let ended = o.ended_at_end.as_ref().map(|t| format!(" Warning: {t}")).unwrap_or_default();
        format!("Done: {} of {} shots measured.{ended}{}", o.shots_valid, o.shots_total, report_problems_note(&o.report_problems))
    } else if cancelled {
        "The test was cancelled; the game was closed.".into()
    } else {
        format!("The test failed: {}", o.reason.clone().unwrap_or_else(|| "unknown reason".into()))
    };
    if !prefix.is_empty() {
        message = format!("{prefix} {message}");
    }
    let result = finalize_folder(ctx, &o);
    // older runs' raw files and videos past [retention] (docs/DESIGN.md, "Disk use"); never this run
    if !ctx.legacy_layout {
        let (root, pol, skip) = (ctx.out_root.clone(), bench_core::retention::policy(&ctx.cfg), o.run_dir.clone());
        std::thread::spawn(move || crate::retention::sweep(&root, &pol, chrono::Local::now().naive_local(), Some(skip.as_path())));
    }
    // report.json moved into data/ (or was deleted with it: then the HTML, which embeds it)
    let report_path = match &result {
        Some(r) => o.report.as_ref().map(|_| ()).and_then(|_| {
            let in_data = o.run_dir.join(crate::resultfile::DATA).join("report.json");
            if in_data.is_file() { Some(in_data.to_string_lossy().into_owned()) } else { r.html_path.clone() }
        }),
        None => o.report.map(|p| p.to_string_lossy().into_owned()),
    };
    RunResult {
        run_id: ctl.id.clone(), status, message, run_folder: Some(o.run_dir.to_string_lossy().into_owned()),
        report_path, shots: o.shots,
        private_commit_peak_gib: o.commit_peak, working_set_peak_gib: o.ws_peak, flags: o.flags, flag_details: o.flag_details,
        loading: o.loading, loading_cache: o.loading_cache, result,
        // closest PortWatch planned before the launch, and what the report found after the run
        not_exact: match (&ctx.not_exact, &o.pw_closest) {
            (Some(ne), Some(ms)) if ms.len() > ne.mismatches.len() => {
                let mut n = NotExact::from_mismatches(ms, portwatch::after_run_warning(ms));
                n.exact_hint = ne.exact_hint.clone();
                n.steps = ne.steps.clone();
                Some(n)
            }
            (Some(ne), _) => Some(ne.clone()),
            (None, Some(ms)) => Some(NotExact::from_mismatches(ms, portwatch::after_run_warning(ms))),
            (None, None) => None,
        },
    }
}

/// The result's note for a report that did not pass its schema check: the run's figures stand, the
/// report file says what to fix (data/report-problems.txt).
fn report_problems_note(problems: &[String]) -> String {
    match problems.first() {
        None => String::new(),
        Some(first) => format!(" The report has {} schema problem{} (data/report-problems.txt; the run's figures are kept): {first}{}",
            problems.len(), if problems.len() == 1 { "" } else { "s" }, if problems.len() > 1 { "; ..." } else { "" }),
    }
}

/// The run's answer to its sink, given once (the first caller wins).
pub(crate) struct Delivery {
    f: Mutex<Option<Box<dyn FnOnce(&RunResult) + Send>>>,
}

impl Delivery {
    fn new(f: impl FnOnce(&RunResult) + Send + 'static) -> Delivery {
        Delivery { f: Mutex::new(Some(Box::new(f))) }
    }

    /// Hand `r` over; false when the run was already answered for.
    fn deliver(&self, r: &RunResult) -> bool {
        let f = self.f.lock().unwrap_or_else(|e| e.into_inner()).take();
        match f {
            Some(f) => {
                f(r);
                true
            }
            None => false,
        }
    }
}

/// The whole-run watchdog (defect 23: a run hung after the game had closed, 44 minutes, until it
/// was killed). The runner names the step it is in and how long the run may still take; when that
/// passes, the handler runs once on the watchdog's own thread: it closes the game if needed, writes
/// run.json, report.json and summary.md from the run folder and answers for the run.
struct Watchdog {
    state: Arc<(Mutex<WdState>, Condvar)>,
    fired: Arc<AtomicBool>,
}

struct WdState {
    step: String,
    limit_s: f64,
    deadline: Instant,
    done: bool,
}

impl Watchdog {
    fn start(step: &str, limit_s: f64, on_fire: impl FnOnce(&str, f64) + Send + 'static) -> Watchdog {
        let state = Arc::new((Mutex::new(WdState { step: step.into(), limit_s, deadline: Instant::now() + Duration::from_secs_f64(limit_s.max(0.0)), done: false }),
                              Condvar::new()));
        let fired = Arc::new(AtomicBool::new(false));
        let (s2, f2) = (state.clone(), fired.clone());
        let _ = std::thread::Builder::new().name("run-watchdog".into()).spawn(move || {
            let (m, cv) = &*s2;
            let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if g.done {
                    return;
                }
                let now = Instant::now();
                if now >= g.deadline {
                    break;
                }
                let wait = g.deadline - now;
                g = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner()).0;
            }
            let (step, limit) = (g.step.clone(), g.limit_s);
            f2.store(true, Ordering::SeqCst);
            drop(g);
            on_fire(&step, limit);
        });
        Watchdog { state, fired }
    }

    /// A new step, which (with everything after it) may take `limit_s` from now.
    fn step(&self, step: &str, limit_s: f64) {
        let (m, cv) = &*self.state;
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        g.step = step.into();
        g.limit_s = limit_s;
        g.deadline = Instant::now() + Duration::from_secs_f64(limit_s.max(0.0));
        cv.notify_all();
    }

    /// Name the current step (for the watchdog's record); the deadline stays.
    fn note(&self, step: &str) {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner()).step = step.into();
    }

    fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let (m, cv) = &*self.state;
        m.lock().unwrap_or_else(|e| e.into_inner()).done = true;
        cv.notify_all();
    }
}

/// Run `f` on a thread of its own and wait at most `limit`; past it the thread is left behind and
/// the step is reported as not finished.
fn bounded<T: Send + 'static>(name: &str, limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (tx, rx) = sync_channel(1);
    if let Err(e) = std::thread::Builder::new().name(format!("bounded-{name}")).spawn(move || {
        let _ = tx.send(f());
    }) {
        return Err(format!("{name}: its thread could not start: {e}"));
    }
    match rx.recv_timeout(limit) {
        Ok(v) => Ok(v),
        Err(RecvTimeoutError::Timeout) => Err(format!("{name} did not finish within {} s and was left behind", limit.as_secs_f64())),
        Err(RecvTimeoutError::Disconnected) => Err(format!("{name} failed (its thread panicked)")),
    }
}

/// Join `h` within `limit`; None (the thread left behind) when it has not ended by then.
fn join_bounded<T>(h: std::thread::JoinHandle<T>, limit: Duration) -> Option<std::thread::Result<T>> {
    let t0 = Instant::now();
    while !h.is_finished() {
        if t0.elapsed() >= limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Some(h.join())
}

#[derive(Default)]
struct Outcome {
    ok: bool,
    run_dir: PathBuf,
    report: Option<PathBuf>,
    reason: Option<String>,
    failure: Option<String>,
    graceful: bool,
    shots: Vec<ShotResult>,
    shots_valid: u64,
    shots_total: u64,
    flags: Vec<String>,
    /// each report flag with its reason ("CODE: detail"), for the results screen
    flag_details: Vec<String>,
    commit_peak: Option<f64>,
    ws_peak: Option<f64>,
    /// A warm-up pass that reached its end without a failure but did not close gracefully, whose
    /// shader cache grew: it is stamped and the measured run goes on (defect 29)
    warm_cache_grew: bool,
    /// the report's loading phases, for the results screen
    loading: Vec<LoadingPhase>,
    loading_cache: Option<String>,
    /// A warm-up pass: its record (duration, route, drain wait, compile totals), carried into the
    /// measured run's run.json (`warmup_summary`) and so its report's `run.loading.warmup`
    warm_summary: Option<Value>,
    /// The report's schema or semantic problems (report-problems.txt). A completed run stays
    /// completed: the result names them instead of turning into "Failed" (mandy run 2026-12-04,
    /// readiness method "warmup-capped")
    report_problems: Vec<String>,
    /// The report says closest PortWatch (`run.preset.match`), planned before the launch or found
    /// after the run (DLSS_UNAVAILABLE, PORTWATCH_OUTPUT_NOT_4K): its mismatches
    pw_closest: Option<Vec<portwatch::Mismatch>>,
    /// 1.0.24: this start's event log (a relaunch moves the start's files aside under its lock)
    ev: Option<EventLog>,
    /// 1.0.24: how the port's process ended when it ended by itself during the run's waits and
    /// steps (not by the run's own close): what decides one more start
    attempt_end: Option<AttemptEnd>,
    /// 1.0.25: a first start that crashed before the game world and will be started once more
    /// writes no early-end report of its own (its files go into attempt-1 as 1.0.24 keeps them);
    /// should the second start not happen after all, [`run_with_relaunch`] writes it from this
    /// (the failure handed to the report)
    early_report_due: Option<Option<String>>,
    /// 1.0.26: the port ended by itself at the end of the run with every shot measured: the
    /// report's warning text (`run.port_ended`, PORT_CRASHED_AT_END / PORT_ENDED_AT_END); the run
    /// is completed and the result's message carries this text
    ended_at_end: Option<String>,
}

/// 1.0.24: a start of the port that ended by itself ([`bench_core::relaunch`]).
#[derive(Clone, Debug)]
struct AttemptEnd {
    ending: bench_core::relaunch::Ending,
    world_reached: bool,
    /// the crash in the warning's words (the exception is empty when there was no crash)
    crash: bench_core::relaunch::FirstCrash,
    /// the crash or port-ended event as recorded
    record: Value,
}

/// 1.0.24: what the second start of a run knows about the first.
struct Relaunch {
    run_dir: PathBuf,
    first: AttemptEnd,
    /// the first start's events (events.jsonl), copied into the second start's as `attempt-event` records
    first_events: Vec<Value>,
    /// the entries moved into `attempt-1`
    moved: Vec<String>,
}

/// The results screen's loading lines from the report's `run.loading`: each phase's time and its
/// main figures; a phase not measured says why.
fn loading_phases(ld: &Value) -> Vec<LoadingPhase> {
    let fx = |v: &Value, nd: usize| v.as_f64().map(|x| format!("{x:.nd$}"));
    ld["phases"].as_array().into_iter().flatten().map(|p| {
        if p["status"] != "measured" {
            return LoadingPhase { label: vstr(&p["label"]), seconds: None, detail: format!("not measured: {}", vstr(&p["reason"])) };
        }
        let st = &p["stats"];
        let mut d: Vec<String> = vec![];
        let ft = &st["frame_time"];
        if ft["status"] == "measured" {
            d.push(format!("{} frames, p95 {} ms, longest {} ms, {} frames of 250 ms or more", vstr(&ft["frames"]), fx(&ft["p95_ms"], 1).unwrap_or_default(),
                fx(&ft["longest_ms"], 0).unwrap_or_default(), vstr(&ft["ge_250ms"])));
        } else {
            d.push("frame times not measured".into());
        }
        let c = &st["memory"]["private_commit_gib"];
        if c["status"] == "measured" {
            d.push(format!("commit peak {} GiB", fx(&c["peak"], 2).unwrap_or_default()));
        }
        let io = &st["disk_read"];
        if io["status"] == "measured" {
            d.push(format!("disk read {} MiB/s median, {} MiB in all", fx(&io["mib_per_s_median"], 1).unwrap_or_default(), fx(&io["total_mib"], 0).unwrap_or_default()));
        }
        let cp = &st["compiles"];
        if cp["status"] == "measured" {
            d.push(format!("pipelines being made: up to {}", vstr(&cp["max_being_made"])));
        }
        LoadingPhase { label: vstr(&p["label"]), seconds: p["s"].as_f64(), detail: d.join("; ") }
    }).chain(warmup_line(&ld["warmup"])).collect()
}

/// The results screen's shader warm-up line from `run.loading.warmup` (none when no warm-up ran).
fn warmup_line(w: &Value) -> Option<LoadingPhase> {
    let label = "Shader warm-up pass (first world frame to the end of its route and compiles)".to_string();
    if w.is_null() {
        return None;
    }
    if w["status"] != "measured" {
        return Some(LoadingPhase { label, seconds: None, detail: format!("not measured: {}", vstr(&w["reason"])) });
    }
    let mut d = vec![format!("route {}", st::min_s(w["route_s"].as_f64().unwrap_or(0.0)))];
    match (w["drain_s"].as_f64(), w["drained"].as_bool()) {
        (Some(x), Some(true)) if x > 0.0 => d.push(format!("then {} waiting for the compiles to finish", st::min_s(x))),
        (Some(x), Some(false)) => d.push(format!("then {} waiting for the compiles, given up with {} still being made", st::min_s(x), vstr(&w["compiles"]["being_made_at_end"]))),
        _ => {}
    }
    let c = &w["compiles"];
    if c["status"] == "measured" {
        d.push(format!("up to {} pipelines being made", vstr(&c["max_being_made"])));
        if let Some(r) = c["peak_rate_per_s"].as_f64() {
            d.push(format!("up to {r:.1} made per second"));
        }
        if let Some(m) = c["made_total"].as_f64() {
            d.push(format!("{m:.0} made"));
        }
    } else {
        d.push("compile count not available for this port".into());
    }
    Some(LoadingPhase { label, seconds: w["duration_s"].as_f64(), detail: d.join("; ") })
}

/// Whether the shader cache folder holds any file besides the tool's stamp (stops at the first one).
fn has_any_file(dir: &Path) -> bool {
    fn walk(d: &Path, top: bool) -> bool {
        let Ok(rd) = std::fs::read_dir(d) else { return false };
        rd.filter_map(|e| e.ok()).any(|e| match e.file_type() {
            Ok(t) if t.is_dir() => walk(&e.path(), false),
            Ok(_) => !(top && e.file_name().to_string_lossy() == shadercache::STAMP),
            Err(_) => false,
        })
    }
    walk(dir, true)
}

/// Bytes of every file under the shader cache folder, the tool's stamp left out.
fn cache_bytes(dir: &Path) -> u64 {
    fn walk(d: &Path, top: bool) -> u64 {
        let Ok(rd) = std::fs::read_dir(d) else { return 0 };
        rd.filter_map(|e| e.ok()).map(|e| {
            let p = e.path();
            match e.metadata() {
                Ok(m) if m.is_dir() => walk(&p, false),
                Ok(m) if !(top && e.file_name().to_string_lossy() == shadercache::STAMP) => m.len(),
                _ => 0,
            }
        }).sum()
    }
    walk(dir, true)
}

/// events.jsonl / markers.jsonl
#[derive(Clone)]
struct EventLog {
    dir: PathBuf,
    lock: Arc<Mutex<()>>,
    /// Set when the watchdog ends the run (it then finalises the run folder: raw files into
    /// `data/`): from then on records are only appended to a file that exists, at the top or in
    /// `data/`, never a new `events.jsonl` beside the report (1.0.19).
    sealed: Arc<AtomicBool>,
    /// 1.0.24: the port's start this log belongs to, from the second on (each record gets
    /// `"attempt": n`); None for a run's only start (its records are as before)
    attempt: Option<u32>,
    /// Behind `lock`: where this log writes once its start's files were moved aside for the next
    /// start (`<run>\attempt-1`, [`move_attempt`]): a late record of the first start never lands
    /// in the second start's files
    moved_to: Arc<Mutex<Option<PathBuf>>>,
}

impl EventLog {
    fn new(dir: PathBuf) -> Self {
        Self { dir, lock: Arc::new(Mutex::new(())), sealed: Default::default(), attempt: None, moved_to: Default::default() }
    }
    fn with_attempt(mut self, attempt: Option<u32>) -> Self {
        self.attempt = attempt;
        self
    }
    fn seal(&self) {
        self.sealed.store(true, Ordering::SeqCst);
    }
    /// Run `f` (which moves this log's files to `to`) under the log's lock; when it succeeds, later
    /// records go to `to`.
    fn moving_to<T>(&self, to: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let r = f();
        if r.is_ok() {
            *self.moved_to.lock().unwrap_or_else(|e| e.into_inner()) = Some(to.to_path_buf());
        }
        r
    }
    fn write(&self, file: &str, mut rec: Value) -> Value {
        if rec.get("t").is_none() {
            let mut m = serde_json::Map::new();
            m.insert("t".into(), json!(now()));
            for (k, v) in rec.as_object().cloned().unwrap_or_default() {
                m.insert(k, v);
            }
            rec = Value::Object(m);
        }
        if let (Some(n), Some(o)) = (self.attempt, rec.as_object_mut()) {
            o.entry("attempt").or_insert(json!(n));
        }
        // never panics on a poisoned lock: the fatal-error handler writes through here while unwinding
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let moved = self.moved_to.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let dir = moved.as_deref().unwrap_or(&self.dir);
        let f = if self.sealed.load(Ordering::SeqCst) {
            let open = |p: PathBuf| std::fs::OpenOptions::new().append(true).open(p);
            open(dir.join(file)).or_else(|_| open(dir.join(crate::resultfile::DATA).join(file)))
        } else {
            std::fs::OpenOptions::new().create(true).append(true).open(dir.join(file))
        };
        if let Ok(mut f) = f {
            let _ = writeln!(f, "{}", rec);
        }
        rec
    }
    fn ev(&self, rec: Value) -> Value {
        self.write("events.jsonl", rec)
    }
    fn marker(&self, rec: Value) -> Value {
        self.write("markers.jsonl", rec)
    }
}

/// Replace machine paths in recorded command lines with labels (<run>, <cache>, <layer>, <game>).
struct Relabel(Vec<(String, String)>);

impl Relabel {
    fn new(pairs: &[(&str, &Path)]) -> Self {
        let mut v: Vec<(String, String)> = pairs.iter().map(|(l, p)| (p.to_string_lossy().into_owned(), l.to_string())).collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.0.len()));
        Relabel(v)
    }
    fn apply(&self, s: &str) -> String {
        let mut s = s.to_string();
        for (p, l) in &self.0 {
            s = s.replace(p.as_str(), &format!("<{l}>")).replace(&p.replace('\\', "/"), &format!("<{l}>"));
        }
        runfolder::scrub(&s)
    }
}

/// Live values shared between the sampler, the watchers and the progress reporter.
#[derive(Default)]
struct Live {
    commit_gib: Option<f64>,
    ws_gib: Option<f64>,
    /// private working set and dedicated video memory, latest (the overlay's "Game RAM" line)
    pws_gib: Option<f64>,
    vram_gib: Option<f64>,
    commit_peak: Option<f64>,
    ws_peak: Option<f64>,
    /// The input guard's live note: input or focus during a measured shot (shown as a warning).
    input_note: Option<String>,
    /// The measured pass's measured windows as they happen (the input guard's shot for an input):
    /// (host start, host end or None while it runs, shot number 1-based, shot name).
    measured_shots: Vec<MeasuredWindow>,
}

/// A measured shot's window on the host clock, as it actually ran: (start, end or None while it
/// runs, shot number 1-based, shot name).
type MeasuredWindow = (f64, Option<f64>, usize, String);

/// The measured shot running at host time `t` (its number and name): the windows as the measured
/// pass ran them (stream and camera-state gates hold the path's clock, so the planned timeline
/// drifts from the real one), none in a warm-up (its segments are not recorded).
fn measured_shot_at(windows: &[MeasuredWindow], t: f64) -> Option<(usize, String)> {
    windows.iter().rev().find(|w| w.0 <= t && w.1.is_none_or(|e| t < e)).map(|w| (w.2, w.3.clone()))
}

/// The user's own PresentMon and nvidia-smi, when installed (never bundled or downloaded), run
/// for the measured window: PresentMon's CSV becomes `present-trace.csv` (displayed frames for
/// `framegen`), nvidia-smi writes `gpu.csv` once a second. `[collectors] presentmon` /
/// `nvidia_smi = false` turn them off; `presentmon_path` / `nvidia_smi_path` (or the window's
/// PresentMon path) point at them, else PATH (and the NVIDIA driver's folders) are searched.
struct ExtTools {
    pm: Option<collectors::PresentMon>,
    pm_info: Value,
    /// The tool's own present capture (bench_win::etw), used when PresentMon does not run.
    etw: Option<bench_win::etw::PresentCapture>,
    etw_info: Value,
    /// (QPC ticks, ticks per second, epoch seconds) when PresentMon started
    qpc: (i64, i64, f64),
    nv_stop: Arc<AtomicBool>,
    nv: Option<std::thread::JoinHandle<(u64, u64)>>,
    nv_info: Value,
    /// 1.0.26: how long each part of the start took (event `frame-tools-start`): the measured pass
    /// of "Warm shaders and run" waited 13 to 26 s on this start on heavy ports
    start_s: Value,
}

impl ExtTools {
    /// `frames_from_presents`: the port logs no frames, so the tool's own present capture runs even
    /// beside PresentMon (its every-present times are the report's frame times).
    fn start(coll: &Value, presentmon_path: &str, pid: u32, run_dir: &Path, frames_from_presents: bool) -> ExtTools {
        let on = |k: &str| coll[k].as_bool() != Some(false);
        let t_start = Instant::now();
        let mut pm = None;
        let mut qpc = (0, 0, 0.0);
        let pm_info = if !on("presentmon") {
            json!({"status": "disabled", "reason": "turned off in config.toml ([collectors] presentmon = false)"})
        } else {
            let configured = if presentmon_path.trim().is_empty() { coll["presentmon_path"].as_str().unwrap_or("") } else { presentmon_path };
            match collectors::find_presentmon(configured) {
                // 1.0.27: no path set is no fault: Bench's own capture measures the presents
                Err(reason) if reason == collectors::PRESENTMON_NOT_SET => json!({"status": "not_used", "reason": reason}),
                Err(reason) => json!({"status": "not_found", "reason": reason}),
                Ok(t) => {
                    let (c, f) = collectors::qpc_now();
                    qpc = (c, f, now());
                    match collectors::PresentMon::start(&t.path, pid, &run_dir.join("presentmon.csv"), None) {
                        Ok(p) => {
                            pm = Some(p);
                            json!({"status": "running", "found": t.how, "tool": t.path.file_name().map(|n| n.to_string_lossy().into_owned())})
                        }
                        Err(e) => json!({"status": "failed", "found": t.how, "reason": format!("PresentMon could not be started: {e}")}),
                    }
                }
            }
        };
        let pm_s = t_start.elapsed().as_secs_f64();
        let (etw, etw_info) = native_presents(coll, pm.is_some() && !frames_from_presents, pid);
        let etw_s = t_start.elapsed().as_secs_f64() - pm_s;
        let nv_stop = Arc::new(AtomicBool::new(false));
        let mut nv = None;
        let nv_info = if !on("nvidia_smi") {
            json!({"status": "disabled", "reason": "turned off in config.toml ([collectors] nvidia_smi = false)"})
        } else {
            match collectors::find_nvidia_smi(coll["nvidia_smi_path"].as_str().unwrap_or("")) {
                Err(reason) => json!({"status": "not_found", "reason": reason}),
                Ok(t) => {
                    let (exe, stop, csv) = (t.path.to_string_lossy().into_owned(), nv_stop.clone(), run_dir.join("gpu.csv"));
                    nv = spawn_helper("nvidia-smi".into(), move || {
                        let (mut asked, mut rows) = (0u64, 0u64);
                        let Ok(mut f) = std::fs::File::create(&csv) else { return (0, 0) };
                        let _ = writeln!(f, "epoch,gpu_util_pct,gpu_clock_mhz,mem_clock_mhz,gpu_temp_c,gpu_power_w,vram_used_mib,vram_total_mib");
                        while !stop.load(Ordering::SeqCst) {
                            let t = now();
                            asked += 1;
                            if let Some(r) = collectors::nvidia_smi_once(&exe).into_iter().next() {
                                let o = |v: Option<f64>| v.map(|x| format!("{x}")).unwrap_or_default();
                                let _ = writeln!(f, "{t:.3},{},{},{},{},{},{},{}", o(r.gpu_util_pct), o(r.gpu_clock_mhz), o(r.mem_clock_mhz),
                                    o(r.gpu_temp_c), o(r.gpu_power_w), o(r.vram_used_mib), o(r.vram_total_mib));
                                let _ = f.flush();
                                rows += 1;
                            }
                            let end = t + 1.0;
                            while now() < end && !stop.load(Ordering::SeqCst) {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                        (asked, rows)
                    }).ok();
                    json!({"status": "running", "found": t.how})
                }
            }
        };
        let total = t_start.elapsed().as_secs_f64();
        let r = |x: f64| (x * 1000.0).round() / 1000.0;
        let start_s = json!({"total_s": r(total), "presentmon_s": r(pm_s), "present_events_s": r(etw_s), "nvidia_smi_s": r(total - pm_s - etw_s)});
        ExtTools { pm, pm_info, etw, etw_info, qpc, nv_stop, nv, nv_info, start_s }
    }

    /// Stop both and turn PresentMon's CSV into `present-trace.csv`. Returns run.json's
    /// `external_tools` and `present_trace` (or null).
    fn finish(mut self, run_dir: &Path) -> (Value, Value) {
        self.nv_stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.nv.take() {
            let (asked, rows) = t.join().unwrap_or((0, 0));
            self.nv_info = if rows > 0 { json!({"status": "measured", "found": self.nv_info["found"], "samples": rows, "asked": asked}) }
                else { json!({"status": "failed", "found": self.nv_info["found"], "reason": format!("nvidia-smi returned no rows ({asked} queries)")}) };
            if rows == 0 {
                let _ = std::fs::remove_file(run_dir.join("gpu.csv"));
            }
        }
        let mut trace = Value::Null;
        if let Some(mut p) = self.pm.take() {
            let early = p.exited();
            let csv = p.stop().unwrap_or_else(|_| run_dir.join("presentmon.csv"));
            let text = std::fs::read_to_string(&csv).unwrap_or_default();
            let found = self.pm_info["found"].clone();
            self.pm_info = match bench_core::framelogs::read_presentmon(&text) {
                Ok(t) if !t.displayed.is_empty() => {
                    let (c0, freq, e0) = self.qpc;
                    let (to_epoch, alignment): (Box<dyn Fn(f64) -> f64>, &str) = match t.unit.as_str() {
                        "qpc" if freq > 0 => (Box::new(move |v: f64| e0 + (v - c0 as f64) / freq as f64), "exact (QPC)"),
                        "s" => (Box::new(move |v: f64| e0 + v), "estimated (capture start)"),
                        _ => (Box::new(move |v: f64| e0 + v / 1000.0), "estimated (capture start)"),
                    };
                    match bench_core::framelogs::presentmon_trace_csv(&t, &*to_epoch) {
                        Some((out, origin)) if std::fs::write(run_dir.join("present-trace.csv"), &out).is_ok() => {
                            trace = json!({"file": "present-trace.csv", "column": 1, "origin_s": origin, "source": "PresentMon"});
                            json!({"status": "measured", "found": found, "rows": t.rows, "rows_all_swap_chains": t.rows_all,
                                   "displayed": t.displayed.len(), "frame_types": t.frame_types, "time_unit": t.unit, "alignment": alignment})
                        }
                        _ => json!({"status": "failed", "found": found, "reason": "present-trace.csv could not be written"}),
                    }
                }
                Ok(t) => json!({"status": "failed", "found": found, "reason": match early {
                    Some(code) => format!("PresentMon exited at once (code {code}); it needs administrator rights or membership of the Performance Log Users group"),
                    None => format!("PresentMon recorded no displayed present of the game ({} rows)", t.rows_all),
                }}),
                Err(e) => json!({"status": "failed", "found": found, "reason": match early {
                    Some(code) => format!("PresentMon exited at once (code {code}); it needs administrator rights or membership of the Performance Log Users group"),
                    None => format!("PresentMon's CSV could not be read: {e}"),
                }}),
            };
        }
        if let Some(c) = self.etw.take() {
            let (mut info, t) = c.stop().write(run_dir);
            if let Some(r) = self.etw_info.get("rights") {
                info["rights"] = r.clone();
            }
            if let Some(s) = self.etw_info.get("session") {
                info["session"] = s.clone();
            }
            self.etw_info = info;
            if trace.is_null() {
                trace = t;
            }
        }
        (json!({"presentmon": self.pm_info, "present_etw": self.etw_info, "nvidia_smi": self.nv_info}), trace)
    }
}

/// How `[collectors] present_etw` is set: `true` (always try), `false` (never) or auto (the default:
/// try on every run; missing rights are not an error). `"synthetic"` is the end-to-end test seam.
#[derive(Debug, PartialEq, Clone, Copy)]
enum EtwSetting {
    On,
    Off,
    Auto,
}

fn etw_setting(v: &Value) -> EtwSetting {
    match v {
        Value::Bool(true) => EtwSetting::On,
        Value::Bool(false) => EtwSetting::Off,
        Value::String(s) if s.eq_ignore_ascii_case("true") => EtwSetting::On,
        Value::String(s) if s.eq_ignore_ascii_case("false") => EtwSetting::Off,
        _ => EtwSetting::Auto,
    }
}

/// What to do about missing rights, in the report's words.
const ETW_HOW_TO: &str = "to measure every frame of a port that logs none, and displayed and generated frames, run GTAVI-Bench as administrator or add this account to the \"Performance Log Users\" group (then sign out and in)";

/// The tool's own present capture (`[collectors] present_etw`): an ETW real-time session on the
/// game PID, started when PresentMon is not measuring, and always for a port without a per-frame
/// log (`presentmon_running` is then passed as false): its presents are that run's frame times. Automatic by default: tried on every run,
/// and when Windows refuses (only administrators and Performance Log Users may start one) the run
/// goes on without it and says why (an info flag, never an error, never an elevation prompt).
/// `"synthetic"` (a test seam for the end-to-end tests) feeds made-up events; the report names that
/// source in `present_capture`.
fn native_presents(coll: &Value, presentmon_running: bool, pid: u32) -> (Option<bench_win::etw::PresentCapture>, Value) {
    use bench_win::etw;
    let setting = &coll["present_etw"];
    if setting.as_str() == Some("synthetic") {
        return (Some(etw::PresentCapture::synthetic(pid, 120.0, 10)), json!({"status": "running", "source": "etw-native (synthetic test events)"}));
    }
    let mode = etw_setting(setting);
    let rights = etw::rights();
    let rights_v = match &rights { Ok(how) => json!({"ok": true, "how": how}), Err(why) => json!({"ok": false, "why": why}) };
    if presentmon_running {
        return (None, json!({"status": "not_needed", "reason": "PresentMon is measuring the presents", "rights": rights_v}));
    }
    if mode == EtwSetting::Off {
        return (None, json!({"status": "disabled", "reason": "turned off in config.toml ([collectors] present_etw = false)", "rights": rights_v}));
    }
    if let Err(why) = &rights {
        // known up front: do not even try (no UAC, no error); the reason says how to enable it
        return (None, json!({"status": "no_rights", "reason": format!("{why}; {ETW_HOW_TO}"), "rights": rights_v}));
    }
    match etw::PresentCapture::start(pid) {
        // 1.0.25: the ETW session's name (one per Bench process since 1.0.23) goes into run.json
        Ok(c) => (Some(c), json!({"status": "running", "source": "etw-native", "rights": rights_v, "session": etw::session_name()})),
        Err(e) => {
            let reason = if e.status() == "no_rights" { format!("{}; {ETW_HOW_TO}", e.reason()) } else { e.reason().to_string() };
            (None, json!({"status": e.status(), "reason": reason, "rights": rights_v, "session": etw::session_name()}))
        }
    }
}

/// Per-second collectors of the run (exact PID scope): procmem.csv, gpumem.csv, host.csv. Each
/// collector has its own thread on a fixed tick schedule, so a slow one (the GPU process-memory
/// counters can take seconds while a game starts) never delays the others; late ticks are counted.
/// They stop by themselves when the game exits (defect 23: they kept writing for 44 minutes after
/// it), when their stop flag is set (the run's close, the watchdog) and when the sampler is dropped.
struct Sampler {
    stop: Arc<AtomicBool>,
    threads: Vec<(&'static str, std::thread::JoinHandle<Value>)>,
    interval: f64,
}

/// Whether this run records the game window: off unless the launcher's checkbox (or `--video`) asks
/// for it, or the tool config says `[video] enabled = true` (how an unattended harness turns it on).
/// Save the evidence screenshot after the measured pass (never during it): the window capture of
/// the path's evidence shot, resized to the run's output resolution when smaller (Lanczos-3), as
/// `evidence-screenshot.jpg` (1.0.27; a PNG before) beside the HTML. Its record goes to stills.json `evidence` (the report's
/// `recording.evidence_screenshot`); without a picture the record says why, and an event says so.
fn evidence_screenshot(ctx: &Ctx, run_dir: &Path, frame: Option<bench_win::stills::EvidenceFrame>, ev: &EventLog) -> Value {
    let shot = defs::evidence_shot(&ctx.path.data);
    let title = shot.as_deref().and_then(|id| defs::path_shots(&ctx.path.data).into_iter().find(|s| s["id"].as_str() == Some(id)))
        .and_then(|s| s["title"].as_str().map(String::from));
    let target = ctx.settings.get("output_resolution").and_then(Value::as_str).and_then(bench_core::resample::parse_size);
    let rec = match frame {
        None => json!({"file": null, "shot": shot, "error": "no picture of the shot was taken (the stills worker gave none for it)"}),
        Some(f) => match bench_win::stills::write_evidence(run_dir, &f, target, title.as_deref()) {
            Ok(r) => r,
            Err(e) => json!({"file": null, "shot": shot, "error": e}),
        },
    };
    let mut e = json!({"event": "evidence-screenshot"});
    if let (Some(m), Some(r)) = (e.as_object_mut(), rec.as_object()) {
        for k in ["file", "shot", "width", "height", "captured_width", "captured_height", "upscaled_from", "error"] {
            if let Some(v) = r.get(k) {
                m.insert(k.into(), v.clone());
            }
        }
    }
    if rec["file"].is_null() {
        e["severity"] = json!("warn");
    }
    ev.ev(e);
    rec
}

fn video_wanted(requested: bool, cfg: &Value) -> bool {
    requested || cfg["video"]["enabled"].as_bool().unwrap_or(false)
}

/// Run `f` every `interval` until `stop` or until `game` exits: ticks stay on the schedule
/// (start + k * interval); a tick that is missed is skipped and counted, not bunched up.
/// `init` runs on the collector's thread (handles that are not `Send` are opened there).
fn ticker<F: FnMut() -> bool>(name: &'static str, stop: Arc<AtomicBool>, game: Option<Arc<winproc::ProcessWatch>>, interval: f64,
                              init: impl FnOnce() -> Option<F> + Send + 'static) -> Option<std::thread::JoinHandle<Value>> {
    spawn_helper(format!("sampler-{name}"), move || {
        // above normal (1.0.12): a port's preload on every core must not stretch the 1 s samples
        let _ = bench_win::winproc::raise_current_thread();
        let Some(mut f) = init() else { return json!({"ticks": 0, "samples": 0, "error": "the collector could not open"}) };
        let step = Duration::from_secs_f64(interval);
        let mut next = Instant::now();
        let (mut ticks, mut ok, mut late, mut max_ms) = (0u64, 0u64, 0u64, 0f64);
        let exited = || game.as_ref().is_some_and(|g| g.exited());
        let mut ended = "stopped";
        while !stop.load(Ordering::SeqCst) {
            if exited() {
                ended = "game exited";
                break;
            }
            let t0 = Instant::now();
            if f() {
                ok += 1;
            }
            ticks += 1;
            max_ms = max_ms.max(t0.elapsed().as_secs_f64() * 1000.0);
            next += step;
            let now = Instant::now();
            while next <= now {
                next += step;
                late += 1;
            }
            while Instant::now() < next && !stop.load(Ordering::SeqCst) && !exited() {
                std::thread::sleep((next - Instant::now()).min(Duration::from_millis(50)));
            }
        }
        json!({"ticks": ticks, "samples": ok, "late_ticks": late, "max_collect_ms": (max_ms * 10.0).round() / 10.0, "ended": ended})
    }).ok()
}

/// `% Disk Time` overshoots 100 (it is a queue-length based ratio); busy = 100 - `% Idle Time`,
/// clamped, is what the disk-activity sample means by busy.
fn disk_busy_from_idle(idle: f64) -> f64 {
    (100.0 - idle).clamp(0.0, 100.0)
}

impl Sampler {
    fn start(run_dir: &Path, pid: u32, coll: &Value, live: Arc<Mutex<Live>>, stop: Arc<AtomicBool>) -> Sampler {
        // a handle held from the start: a reused PID never answers for the game
        let game = winproc::ProcessWatch::open(pid).map(Arc::new);
        let interval = coll["sample_interval_s"].as_f64().unwrap_or(1.0).max(0.2);
        let (pm_on, gpu_on, host_on) = (coll["process_memory"].as_bool().unwrap_or(true), coll["gpu_process_memory"].as_bool().unwrap_or(true),
                                        coll["host_state"].as_bool().unwrap_or(true));
        let open = |name: &str, header: &str| {
            let mut f = std::fs::File::create(run_dir.join(name)).ok()?;
            writeln!(f, "{header}").ok()?;
            Some(f)
        };
        let proc_cpu = Arc::new(Mutex::new(None::<f64>));
        let mut threads = Vec::new();
        if pm_on {
            if let Some(mut f) = open("procmem.csv", collectors::PROCMEM_HEADER) {
                let ncores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
                let mut last_cpu: Option<(f64, f64)> = None;
                let (live, proc_cpu) = (live.clone(), proc_cpu.clone());
                threads.extend(ticker("procmem", stop.clone(), game.clone(), interval, move || { let probe = collectors::ProcessProbe::open(pid).ok()?; Some(move || {
                    let t = now();
                    let Some(s) = probe.sample() else { return false };
                    let _ = writeln!(f, "{}", s.csv_row());
                    let _ = f.flush();
                    {
                        let mut l = live.lock().unwrap_or_else(|e| e.into_inner());
                        let (c, w) = (s.private_bytes as f64 / GIB, s.working_set as f64 / GIB);
                        l.commit_gib = Some(c);
                        l.ws_gib = Some(w);
                        l.pws_gib = Some(s.private_working_set as f64 / GIB);
                        l.commit_peak = Some(l.commit_peak.map_or(c, |p| p.max(c)));
                        l.ws_peak = Some(l.ws_peak.map_or(w, |p| p.max(w)));
                    }
                    if let Some(ct) = s.cpu_time_s {
                        if let Some((t0, c0)) = last_cpu {
                            if t > t0 {
                                *proc_cpu.lock().unwrap_or_else(|e| e.into_inner()) = Some(((ct - c0) / (t - t0) / ncores * 100.0).clamp(0.0, 100.0));
                            }
                        }
                        last_cpu = Some((t, ct));
                    }
                    true
                })}).map(|h| ("procmem", h)));
            }
        }
        if gpu_on {
            if let (Ok(g), Some(mut f)) = (collectors::GpuProcessMemory::new(pid), open("gpumem.csv", "epoch,dedicated_bytes,shared_bytes")) {
                let live = live.clone();
                threads.extend(ticker("gpumem", stop.clone(), game.clone(), interval, move || Some(move || {
                    let t = now();
                    let s = g.sample();
                    if let Some(d) = s.dedicated_bytes {
                        live.lock().unwrap_or_else(|e| e.into_inner()).vram_gib = Some(d / GIB);
                    }
                    let o = |v: Option<f64>| v.map(|x| format!("{x:.0}")).unwrap_or_default();
                    let _ = writeln!(f, "{:.3},{},{}", t, o(s.dedicated_bytes), o(s.shared_bytes));
                    let _ = f.flush();
                    true
                })).map(|h| ("gpumem", h)));
            }
        }
        if coll["gpu_engine"].as_bool().unwrap_or(true) {
            // PDH "GPU Engine" utilisation of the game PID, by engine kind (gpuengine.csv)
            if let (Ok(g), Some(mut f)) = (collectors::GpuEngineProcess::new(pid), open("gpuengine.csv", collectors::GPUENGINE_HEADER)) {
                let mut primed = false;
                threads.extend(ticker("gpuengine", stop.clone(), game.clone(), interval, move || Some(move || {
                    let s = g.sample();
                    if !primed {
                        // a rate counter: the first read has nothing to compare with
                        primed = true;
                        return true;
                    }
                    let _ = writeln!(f, "{}", s.csv_row());
                    let _ = f.flush();
                    true
                })).map(|h| ("gpuengine", h)));
            }
        }
        if host_on {
            let h = bench_win::pdh::Pdh::new(&[r"\Processor(_Total)\% Processor Time", r"\Processor(*)\% Processor Time", r"\PhysicalDisk(*)\% Idle Time"]);
            if let (Ok(h), Some(mut f)) = (h, open("host.csv", "epoch,host_cpu_pct,busiest_core_pct,disk_busy_pct,process_cpu_pct")) {
                let proc_cpu = proc_cpu.clone();
                let mut primed = false;
                threads.extend(ticker("host", stop.clone(), game.clone(), interval, move || Some(move || {
                    let t = now();
                    let r = h.read();
                    if !primed {
                        // the first read follows the query's opening collection by microseconds: its
                        // rates are meaningless (they read 100 %); it only primes the next one
                        primed = true;
                        return true;
                    }
                    let total = r.get(r"\Processor(_Total)\% Processor Time").and_then(|x| x.single());
                    let cores = r.get(r"\Processor(*)\% Processor Time").map(|x| x.instances()).unwrap_or_default();
                    let busiest = cores.iter().filter(|(k, _)| *k != "_Total").map(|(_, v)| *v).fold(None, |a: Option<f64>, v| Some(a.map_or(v, |a| a.max(v))));
                    let disks = r.get(r"\PhysicalDisk(*)\% Idle Time").map(|x| x.instances()).unwrap_or_default();
                    let disk = disks.iter().filter(|(k, _)| *k != "_Total").map(|(_, v)| disk_busy_from_idle(*v)).fold(None, |a: Option<f64>, v| Some(a.map_or(v, |a| a.max(v))));
                    let pc = *proc_cpu.lock().unwrap_or_else(|e| e.into_inner());
                    let o = |v: Option<f64>| v.map(|x| format!("{x:.1}")).unwrap_or_default();
                    let _ = writeln!(f, "{:.3},{},{},{},{}", t, o(total), o(busiest), o(disk), o(pc));
                    let _ = f.flush();
                    true
                })).map(|h| ("host", h)));
            }
        }
        Sampler { stop, threads, interval }
    }

    /// Stop and collect the per-collector counts; bounded by [`SAMPLER_STOP`] (a collector stuck in
    /// a counter query is left behind).
    fn stop(&mut self) -> Value {
        self.stop.store(true, Ordering::SeqCst);
        let t0 = Instant::now();
        let mut per = serde_json::Map::new();
        for (name, t) in self.threads.drain(..) {
            let r = match join_bounded(t, SAMPLER_STOP.saturating_sub(t0.elapsed())) {
                Some(r) => r.unwrap_or(json!({"error": "collector thread panicked"})),
                None => json!({"error": format!("did not stop within {} s; left behind", SAMPLER_STOP.as_secs())}),
            };
            per.insert(name.into(), r);
        }
        let samples = per.get("procmem").and_then(|v| v["samples"].as_u64()).unwrap_or(0);
        json!({"samples": samples, "interval_s": self.interval, "collectors": per})
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        // every exit path: the collectors stop (never waited for here)
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// World entry and readiness from the port's per-frame log (layer clock) or its 5 s stats line
/// (UTC-stamped play log), and the title gate: the tails here, the detectors in bench-core's
/// [`bench_core::nav::NavDetectors`] (replayed against recorded runs in its tests).
struct Watch {
    frames: Option<framewatch::FrameTail>,
    play: Option<framewatch::Tail>,
    nav: bench_core::nav::NavDetectors,
    /// how the play log's stamps map to epoch seconds when they are local times
    local: Option<bench_core::framelogs::LocalClock>,
    /// the game window, whose title some ports end with their draw counts (the fallback world
    /// signal, read once a second: `NavDetectors::window_title`)
    hwnd: Option<isize>,
    title_next: f64,
}

impl Watch {
    fn poll(&mut self) {
        self.poll_at(now());
    }

    /// Read what is new in the logs, seen at host time `seen_at` (the clock alignment's sample).
    fn poll_at(&mut self, seen_at: f64) {
        if let Some(ft) = self.frames.as_mut() {
            let lines = ft.tail.lines();
            let rows = if lines.is_empty() { vec![] } else { ft.feed(&lines, seen_at) };
            if !self.nav.frames_has_draws && ft.has_column(&ft.cols.draws.clone()) {
                self.nav.frames_has_draws = true;
            }
            self.nav.set_frames_origin(ft.origin);
            for r in &rows {
                self.nav.frame_row(r.elapsed_ms / 1000.0, r.seen_at, r.draws, r.frame_ms);
            }
        }
        if let Some(t) = self.play.as_mut() {
            for line in t.lines() {
                if !bench_core::framelogs::is_stats_line(&line) {
                    continue;
                }
                let Some(h) = bench_core::framelogs::parse_stats_line(&line) else { continue };
                let te = bench_core::framelogs::log_time(&line, self.local.as_ref()).unwrap_or(seen_at);
                self.nav.stats_line(te, h.draws, h.ms, h.making);
            }
        }
        // the window title, once a second, until a log has given a draw count (never read again
        // after that unless it is already the source)
        if let Some(h) = self.hwnd.filter(|_| seen_at >= self.title_next && (self.nav.title_active || !self.nav.log_draws_seen())) {
            self.title_next = seen_at + 1.0;
            if let Some(t) = winproc::window_text(h).as_deref().and_then(bench_core::framelogs::parse_title_stats) {
                self.nav.window_title(seen_at, t.draws, t.ms);
            }
        }
    }

    fn source(&self) -> Option<bench_core::nav::Source<'_>> {
        self.nav.source()
    }

    fn first_seen(&self) -> Option<f64> {
        self.frames.as_ref().and_then(|f| f.first_seen)
    }
}

/// Defect 30 (c, d): the state as each measured shot starts. The newest stats line (draws,
/// pipelines being made) from its own tail of the play log (Watch is not polled while measuring,
/// so the report's clock alignment is unchanged), and the picture: not uniform (black, faded) and
/// not one of the pictures seen before the world (loading art). A shot that starts not ready is
/// recorded (`shot-check`, ok false) and the report marks it SHOT_NOT_READY; the shot is not
/// extended or retried (the fixed timeline).
struct ShotProbe {
    play: Option<framewatch::Tail>,
    local: Option<bench_core::framelogs::LocalClock>,
    /// newest stats line: (UTC epoch, draws, pipelines being made)
    last: Option<(f64, f64, Option<i64>)>,
    before: bench_core::picture::BeforeWorld,
    pcrit: bench_core::picture::PictureCriteria,
    last_ref: f64,
    draws_min: f64,
}

impl ShotProbe {
    /// A stats line older than this at a shot's start is not judged.
    const STATS_MAX_AGE_S: f64 = 15.0;
    /// A recorder picture older than this is not judged.
    const PICTURE_MAX_AGE_S: f64 = 2.0;

    fn new(play: Option<framewatch::Tail>, local: Option<bench_core::framelogs::LocalClock>, draws_min: f64) -> ShotProbe {
        ShotProbe { play, local, last: None, before: Default::default(), pcrit: Default::default(), last_ref: 0.0, draws_min }
    }

    fn thumb(rec: Option<&bench_win::video::Recorder>, t: f64) -> Option<(f64, bench_core::picture::Thumb)> {
        let (pt, w, h, b) = rec?.latest_frame()?;
        if t - pt > Self::PICTURE_MAX_AGE_S {
            return None;
        }
        bench_core::picture::Thumb::from_nv12(&b, w as usize, h as usize).map(|th| (pt, th))
    }

    /// Keep the current picture as one seen before the world (at most once a second).
    fn before_world(&mut self, rec: Option<&bench_win::video::Recorder>, t: f64) {
        if t - self.last_ref < 1.0 {
            return;
        }
        self.last_ref = t;
        if let Some((pt, th)) = Self::thumb(rec, t) {
            self.before.add(pt, th, &self.pcrit);
        }
    }

    /// The `shot-check` event for a measured segment starting at `t`.
    fn check(&mut self, rec: Option<&bench_win::video::Recorder>, segment: &str, shot: Option<&str>, t: f64) -> Value {
        if let Some(tail) = self.play.as_mut() {
            for line in tail.lines() {
                if !bench_core::framelogs::is_stats_line(&line) {
                    continue;
                }
                if let Some(h) = bench_core::framelogs::parse_stats_line(&line) {
                    let te = bench_core::framelogs::log_time(&line, self.local.as_ref()).unwrap_or(t);
                    self.last = Some((te, h.draws, h.making));
                }
            }
        }
        let mut why: Vec<String> = vec![];
        let stats = self.last.filter(|l| t - l.0 <= Self::STATS_MAX_AGE_S);
        if let Some((_, d, mk)) = stats {
            if d < self.draws_min {
                why.push(format!("{d:.0} draws a frame in the newest stats line"));
            }
            if let Some(n) = mk.filter(|n| *n > 0) {
                why.push(format!("{n} pipelines being made"));
            }
        }
        let pic = Self::thumb(rec, t).map(|(_, th)| bench_core::picture::judge(&th, &self.before, &self.pcrit));
        if let Some(w) = pic.as_ref().and_then(|v| v.why.clone()) {
            why.push(w);
        }
        json!({"event": "shot-check", "t": t, "segment": segment, "shot": shot, "ok": why.is_empty(),
               "why": (!why.is_empty()).then(|| why.join("; ")),
               "stats": stats.map(|(te, d, mk)| json!({"t": te, "draws": d, "being_made": mk})),
               "picture": pic.map(|v| v.record()), "before_world_pictures": self.before.thumbs.len()})
    }
}

/// The streaming gate's own tails of the per-frame log and the play log (separate from [`Watch`]
/// for the same reason as [`NowSource`]): draws, frame times and pipelines being made after a
/// far camera move, fed to a [`bench_core::stream::SettleDetector`].
struct GateSource {
    frames: Option<framewatch::FrameTail>,
    play: Option<framewatch::Tail>,
}

impl GateSource {
    /// Read what is new into `det` (rows from before its move are ignored by it).
    fn poll(&mut self, det: &mut bench_core::stream::SettleDetector) {
        let host = now();
        if let Some(ft) = self.frames.as_mut() {
            let lines = ft.tail.lines();
            if !lines.is_empty() {
                for r in ft.feed(&lines, host) {
                    det.frame(r.seen_at, r.draws, r.frame_ms);
                }
            }
        }
        if let Some(t) = self.play.as_mut() {
            for line in t.lines().iter().filter(|l| bench_core::framelogs::is_stats_line(l)) {
                if let Some(h) = bench_core::framelogs::parse_stats_line(line) {
                    det.stats_line(host, Some(h.draws), h.making);
                }
            }
        }
    }
}

/// The shot whose frames count for its average fps (0-based): only in the measured pass, while a
/// measured segment runs. The warm-up of "Warm shaders and run" plays the same shots: never theirs.
fn shot_measured_now(shot: Option<u32>, warm_now: bool, s: &st::Status) -> Option<usize> {
    shot.map(|i| i as usize).filter(|_| !warm_now && s.stage == st::Stage::Measuring && s.segment.as_ref().is_some_and(|g| g.measured))
}

/// The span of a layer's average line (`frame_log_summary = "stats-line-5s"`).
const STATS_LINE_SPAN_S: f64 = 5.0;

/// The status line's "Now" value, from its own tail of the per-frame log (or of the play log's
/// average line when there is no per-frame log). Separate from [`Watch`] on purpose: refreshing it
/// while measuring never consumes Watch's rows or adds clock-alignment samples, so the report
/// (which reads the frame log file with Watch's alignment) is the same with or without it.
struct NowSource {
    frames: Option<framewatch::FrameTail>,
    play: Option<framewatch::Tail>,
    acc: st::NowFrames,
    last_poll: Option<Instant>,
    /// Per-frame rows with pipeline counts since the last take: (host epoch, queued, made)
    pipes: Vec<(f64, Option<f64>, Option<f64>)>,
    /// Per-shot average fps (measured shots only) and the shot being measured now.
    shot_fps: st::ShotFps,
    cur_shot: Option<usize>,
    /// Bench's own present capture while it runs (a layer without a per-frame log, elevated): the
    /// per-shot fps from the game's presents.
    presents: Option<bench_win::etw::LivePresents>,
    /// Per swap chain: presents seen, the last call start (epoch s).
    chains: std::collections::HashMap<u64, (u64, f64)>,
}

impl NowSource {
    /// The overlay refresh is 4 times a second: read the tail at most this often.
    const POLL_EVERY: Duration = Duration::from_millis(200);
    /// Rows with pipeline counts kept between takes (minutes of frames at a high frame rate).
    const PIPES_KEPT: usize = 100_000;

    fn new(frames: Option<framewatch::FrameTail>, play: Option<framewatch::Tail>) -> NowSource {
        NowSource { frames, play, acc: Default::default(), last_poll: None, pipes: vec![], shot_fps: Default::default(), cur_shot: None,
                    presents: None, chains: Default::default() }
    }

    /// The shot measured from host time `host_s` on (None: no measured shot): its measured window
    /// for the per-shot fps (presents and average lines are placed by time in these windows).
    fn set_shot(&mut self, shot: Option<usize>, host_s: f64) {
        if shot == self.cur_shot {
            return;
        }
        if let Some(i) = self.cur_shot {
            self.shot_fps.end(i, host_s);
        }
        if let Some(i) = shot {
            self.shot_fps.start(i, host_s);
        }
        self.cur_shot = shot;
    }

    /// Presents from Bench's capture: the time between consecutive presents on the main swap chain
    /// (the one with the most presents), as the report's frames from presents.csv
    /// (bench_core::presents::frames_from_presents), each placed in its shot by its own time.
    fn feed_presents(&mut self, mut got: Vec<(f64, u64)>) {
        got.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (t, sc) in got {
            let main = self.chains.iter().max_by_key(|(k, v)| (v.0, std::cmp::Reverse(**k))).map(|(k, _)| *k);
            let e = self.chains.entry(sc).or_insert((0, f64::NAN));
            e.0 += 1;
            let last = e.1;
            if t > last || last.is_nan() {
                e.1 = t;
            }
            // a frame counts when both its presents are in the same measured window (never the gap
            // from a present before the shot, a warm-up's or a gate's)
            if t > last && main.is_none_or(|m| m == sc) && self.shot_fps.shot_at(last) == self.shot_fps.shot_at(t) {
                self.shot_fps.push_at(t, (t - last) * 1000.0);
            }
        }
    }

    /// Read what is new, seen at host time `host_s`.
    fn poll_at(&mut self, host_s: f64) {
        if let Some(ft) = self.frames.as_mut() {
            let lines = ft.tail.lines();
            if !lines.is_empty() {
                let fed = ft.feed(&lines, host_s);
                let rows: Vec<(f64, f64)> = fed.iter().filter_map(|r| r.frame_ms.map(|m| (r.elapsed_ms, m))).collect();
                self.acc.push_frames(&rows, host_s);
                if let Some(i) = self.cur_shot {
                    let ms: Vec<f64> = rows.iter().map(|r| r.1).collect();
                    self.shot_fps.push(i, &ms);
                }
                // every row: a per-frame `pipe_made` (Darner's) is summed by the warm-up's estimator
                for r in fed.iter().filter(|r| r.pipe_queued.is_some() || r.pipe_made.is_some()) {
                    self.pipes.push((r.seen_at, r.pipe_queued, r.pipe_made));
                }
                if self.pipes.len() > Self::PIPES_KEPT {
                    let extra = self.pipes.len() - Self::PIPES_KEPT;
                    self.pipes.drain(..extra);
                }
            }
        } else {
            if let Some(p) = self.presents.as_ref() {
                let got = p.take();
                self.feed_presents(got);
            }
            if let Some(t) = self.play.as_mut() {
                for line in t.lines().iter().filter(|l| bench_core::framelogs::is_stats_line(l)) {
                    if let Some(h) = bench_core::framelogs::parse_stats_line(line) {
                        self.acc.push_average(h.ms, host_s);
                        // the per-shot fps's last resort (shown "≈"): the line's average over its 5 s
                        let fps = if h.fps > 0.0 { h.fps } else { 1000.0 / h.ms };
                        self.shot_fps.push_average(host_s, fps, STATS_LINE_SPAN_S);
                    }
                }
            }
        }
    }

    /// Refresh (throttled) and fill the status's Now fields.
    fn refresh(&mut self, s: &mut st::Status) {
        let host = now();
        if self.last_poll.is_none_or(|t| t.elapsed() >= Self::POLL_EVERY) {
            self.last_poll = Some(Instant::now());
            self.poll_at(host);
        }
        self.acc.apply(host, s);
    }
}

/// The `port-progress` events while the run waits for the game window (events.jsonl): what the
/// port is doing, throttled to one every [`PortProgressEvents::EVERY_S`], and at once when a
/// preload starts, changes step or ends.
#[derive(Default)]
struct PortProgressEvents {
    last_s: Option<f64>,
    key: String,
}

impl PortProgressEvents {
    const EVERY_S: f64 = 15.0;

    /// The event to write now, if one is due.
    fn due(&mut self, now_s: f64, t_launch: f64, preload: Option<&st::PreloadProgress>, says: Option<&str>, quiet_s: f64) -> Option<Value> {
        let key = preload.map(|p| format!("{}/{}", p.part, p.parts)).unwrap_or_else(|| "none".into());
        let changed = key != self.key;
        if !changed && self.last_s.is_some_and(|l| now_s - l < Self::EVERY_S) {
            return None;
        }
        self.last_s = Some(now_s);
        self.key = key;
        let r1 = |x: f64| (x * 10.0).round() / 10.0;
        Some(json!({"event": "port-progress", "after_s": r1(now_s - t_launch), "stage": "before-window",
                    "preload": preload.map(|p| json!({"percent": (!p.indeterminate).then(|| r1(p.fraction * 100.0)), "step": p.step, "part": p.part,
                                                      "parts": p.parts, "left_s": p.left_s.map(r1), "count": p.count, "elapsed_s": r1(p.elapsed_s)})),
                    "port_says": says, "quiet_s": r1(quiet_s)}))
    }
}

struct Progress<'a> {
    sink: &'a Arc<dyn RunSink>,
    run_id: String,
    t_start: Instant,
    shot_count: u32,
    live: Arc<Mutex<Live>>,
    warnings: Vec<String>,
    overlay: Option<bench_win::overlay::Overlay>,
    /// The game window the overlay follows, and when it was last placed.
    overlay_target: Option<(winproc::WindowInfo, std::cell::Cell<Instant>)>,
    /// The unmeasured warm-up pass, or the warm-up part of "Warm shaders and run" (cleared when its
    /// measured part starts).
    warmup: std::cell::Cell<bool>,
    /// "Warm shaders and run": one overall bar over the precompile, the warm-up route and the
    /// measured pass (bench_core::status::Overall::warm_then_measure).
    wtm: bool,
    /// "Warm shaders and run" has a precompile step (expected before the launch, or seen).
    wtm_pre: std::cell::Cell<bool>,
    /// "Warm shaders and run": the measured part's own progress so far (the bar never goes back).
    wtm_measured: std::cell::Cell<f64>,
    /// A precompile step was shown in this warm-up: one overall progress (precompile 0-50 %, the
    /// game route 50-100 %) from then on.
    precompiled: std::cell::Cell<bool>,
    /// TOTAL TIME LEFT: the waits still ahead (typical, then as seen), the gates, the smoothing.
    clock: std::cell::RefCell<countdown::TotalClock>,
    /// Seconds from ready to the game closing on its own: pin offset plus the timeline (scouting included).
    timed_s: std::cell::Cell<f64>,
    /// The camera is pinned (the path player owns it).
    pinned: std::cell::Cell<bool>,
    /// "12:00 held", "paused" (None: not held).
    time_of_day: std::cell::RefCell<Option<String>>,
    /// Human shot names, by shot index (from the path definition).
    shot_names: Vec<String>,
    /// Each shot's planned measured length (s), by shot index: the run screen's bar widths.
    shot_lens: Vec<f64>,
    /// The "Now" frame time (set once the logs are known).
    now_src: std::cell::RefCell<Option<NowSource>>,
    /// A warm-up pass: the shader warm-up's progress and time left (set once the logs are known).
    warm: std::cell::RefCell<Option<WarmTrack>>,
    /// The run's events (set once the run folder exists): TOTAL TIME LEFT's `eta-plan` at each step.
    ev: std::cell::RefCell<Option<EventLog>>,
    /// The step the last `eta-plan` was written for.
    eta_key: std::cell::RefCell<String>,
    /// Nothing presses A on the title screen for this port (no key file, a dropped one, or every
    /// press spent): the first line of the warnings until the world is reached.
    press_note: std::cell::RefCell<Option<String>>,
}

/// The warm-up pass's progress (owner, 2026-12-04: a progress % and the time left while the tool
/// warms shaders): its own tail of the play log's stats lines (Watch is not polled while the route
/// plays) and the per-frame log's `pipe_queued`/`pipe_made` (through [`NowSource`]) feed a
/// [`bench_core::warmprog::WarmEstimator`]. Started at the first world frame; the route is the
/// timed part after ready (pin offset and timeline); `draining` after the route while the pass
/// waits for the pipelines still being made.
struct WarmTrack {
    play: Option<framewatch::Tail>,
    local: Option<bench_core::framelogs::LocalClock>,
    est: bench_core::warmprog::WarmEstimator,
    /// (host epoch the route starts: ready, its length in seconds)
    route: Option<(f64, f64)>,
    draining: bool,
    last_poll: Option<Instant>,
    /// Seconds of the route skipped so far (settles shortened, still shots ended early:
    /// bench_core::warmskip), and what the learned passes expected to skip: the route still to
    /// play is the planned one less the larger of the two.
    skipped_s: f64,
    expect_saved_s: f64,
    /// Stream gates a warm-up ended early, and the most that saved (their time limits less their
    /// lengths: what the gates' own rule would have taken is unknown).
    gates_cut: u32,
    gate_saved_max_s: f64,
    /// Seconds the moving shots' faster play saved (part of `skipped_s`).
    move_saved_s: f64,
    /// The route as planned, with each segment's length at the quiet pace (set once the timeline
    /// is known): progress and time left follow the route's position (bench_core::warmprog::RoutePlan).
    plan: Option<bench_core::warmprog::RoutePlan>,
}

impl WarmTrack {
    const POLL_EVERY: Duration = Duration::from_millis(500);

    fn poll(&mut self) {
        if self.last_poll.is_some_and(|t| t.elapsed() < Self::POLL_EVERY) {
            return;
        }
        self.last_poll = Some(Instant::now());
        let Some(tail) = self.play.as_mut() else { return };
        for line in tail.lines() {
            if !bench_core::framelogs::is_stats_line(&line) {
                continue;
            }
            if let Some(h) = bench_core::framelogs::parse_stats_line(&line) {
                let te = bench_core::framelogs::log_time(&line, self.local.as_ref()).unwrap_or_else(now);
                self.est.stats_line(te, h.making);
            }
        }
    }

    /// The route played so far and its length, at `t`.
    fn route_at(&self, t: f64) -> (f64, f64) {
        match self.route {
            Some((start, planned)) => {
                let len = (planned - self.skipped_s.max(self.expect_saved_s)).max(0.0);
                ((t - start).clamp(0.0, len), len)
            }
            None => (0.0, 0.0),
        }
    }

    /// The progress at `t`; `planned_s`: the route's planned length (before ready).
    fn progress(&mut self, t: f64, planned_s: f64) -> st::WarmProgress {
        let (done, len) = self.route_at(t);
        if self.route.is_none() {
            // before ready: none of the planned route played yet
            return self.est.progress(t, 0.0, (planned_s - self.expect_saved_s).max(0.0), false);
        }
        self.est.progress(t, if self.draining { len } else { done }, len, self.draining)
    }
}

impl Progress<'_> {
    #[allow(clippy::too_many_arguments)]
    fn send(&self, phase: RunPhase, label: &str, detail: Option<String>, shot: Option<u32>, progress: Option<f64>, ends_in: Option<f64>, wait_left: Option<f64>,
            mut s: st::Status) {
        let l = self.live.lock().unwrap();
        let warm_now = self.warmup.get();
        s.warmup_pass = warm_now;
        // a warm-up pass has no time limit: no "gives up" text, whatever the step
        let wait_left = if warm_now { None } else { wait_left };
        if warm_now {
            s.wait_limit_s = None;
        }
        let mut shot_fps: Vec<Option<f64>> = vec![];
        let mut shot_fps_approx: Vec<bool> = vec![];
        if let Some(ns) = self.now_src.borrow_mut().as_mut() {
            // frames count for a shot only in the measured pass, while a measured segment runs
            ns.set_shot(shot_measured_now(shot, warm_now, &s), now());
            ns.refresh(&mut s);
            if !warm_now {
                let rates = ns.shot_fps.rates(self.shot_count as usize, now());
                shot_fps = rates.iter().map(|r| r.map(|r| r.fps)).collect();
                shot_fps_approx = rates.iter().map(|r| r.is_some_and(|r| r.approx)).collect();
            }
            let pipes = std::mem::take(&mut ns.pipes);
            if let Some(wt) = self.warm.borrow_mut().as_mut() {
                for (t, q, m) in pipes {
                    wt.est.frame_counts(t, q, m);
                }
            }
        }
        let mut warm_fraction = None;
        let mut warm_left = None;
        // a warm-up with a precompile step: one overall progress over both steps
        if warm_now {
            if let Some(p) = s.preload.as_ref().filter(|p| !p.indeterminate) {
                self.precompiled.set(true);
                let what = if p.starting { "starting".to_string() } else if p.step.is_empty() { "precompiling".to_string() } else { format!("precompiling, {}", p.step) };
                let o = if self.wtm {
                    self.wtm_pre.set(true);
                    st::Overall::warm_then_measure(st::WtmPart::Precompile, p.fraction, true, &what)
                } else {
                    st::Overall::precompile(p.fraction, &what)
                };
                warm_fraction = Some(o.fraction);
                s.overall = Some(o);
            }
        }
        if let Some(wt) = self.warm.borrow_mut().as_mut().filter(|w| w.est.started_s.is_some()) {
            wt.poll();
            if matches!(s.stage, st::Stage::Settling | st::Stage::CameraSetup | st::Stage::Measuring | st::Stage::Scouting | st::Stage::WarmupDrain) {
                // the route's position (shot index and the share of the shot, by planned time;
                // `progress` is the timeline's share played): the bar and the time left follow it
                if let Some(plan) = wt.plan.as_ref() {
                    let el = match s.stage {
                        st::Stage::Measuring | st::Stage::Scouting => progress.map(|p| p * plan.end_s),
                        _ => None,
                    };
                    let at = plan.at(el);
                    wt.est.set_route(at);
                }
                let w = wt.progress(now(), self.timed_s.get());
                // the warm-up's time left is the pass's: the game closes after it (the same
                // smoothed, clamped estimate before ready as after)
                warm_left = w.left_s;
                warm_fraction = Some(w.fraction);
                if warm_now && self.wtm {
                    let o = st::Overall::warm_then_measure(st::WtmPart::Warmup, w.fraction, self.wtm_pre.get(), "warm-up route");
                    warm_fraction = Some(o.fraction);
                    s.overall = Some(o);
                } else if warm_now && self.precompiled.get() {
                    let o = st::Overall::in_game(w.fraction);
                    warm_fraction = Some(o.fraction);
                    s.overall = Some(o);
                }
                s.warm = Some(w);
            }
        }
        s.warnings = self.warnings.clone();
        if let Some(n) = &l.input_note {
            s.warnings.insert(0, n.clone());
        }
        if let Some(n) = self.press_note.borrow().as_ref().filter(|_| matches!(s.stage, st::Stage::Launching | st::Stage::TitleWait | st::Stage::Title | st::Stage::WaitingWorld)) {
            s.warnings.insert(0, n.clone());
        }
        // TOTAL TIME LEFT (bench_core::countdown, the owner, 2026-12-04): every wait still ahead
        // estimated (dynamic: the gates seen so far), the wait going on named after the time, and
        // what is shown smoothed so it counts down without freezing or jumping
        if s.wait.is_none() {
            s.wait = countdown::WaitKind::for_stage(s.stage);
        }
        {
            let mut clock = self.clock.borrow_mut();
            // a precompile whose port gives no total: no time left is invented (the owner, 2026-12-04)
            let unknown_precompile = s.stage == st::Stage::Launching && s.wait == Some(countdown::WaitKind::Precompile)
                && s.preload.as_ref().is_some_and(|p| p.indeterminate || (p.starting && p.left_s.is_none()));
            let raw = if unknown_precompile { None } else { match warm_left {
                // "Warm shaders and run": back to the route's start, then the measured pass (the
                // route again, with its streaming gates) follows the warm-up
                Some(left) if self.wtm && warm_now => Some((left + clock.after_warmup_s(self.timed_s.get()), true)),
                Some(left) => Some((left, true)),
                None => clock.raw(countdown::At { stage: s.stage, wait: s.wait, so_far_s: s.wait_so_far_s.unwrap_or(0.0), timeline_left_s: s.total_left_s },
                    self.timed_s.get()),
            } };
            s.total_unknown = unknown_precompile;
            match raw {
                Some((v, est)) => {
                    let (shown, est) = clock.show(v, est, now());
                    s.total_left_s = Some(shown);
                    s.total_estimated = est;
                }
                None => s.total_left_s = None,
            }
            // each step's estimate and its parts, for auditing the estimate later (event eta-plan)
            let key = format!("{:?}|{:?}|{}", s.stage, s.wait, warm_now);
            if *self.eta_key.borrow() != key {
                *self.eta_key.borrow_mut() = key;
                if let Some(ev) = self.ev.borrow().as_ref() {
                    let r1 = |x: f64| (x * 10.0).round() / 10.0;
                    ev.ev(json!({"event": "eta-plan", "phase": "step", "stage": format!("{:?}", s.stage), "wait": s.wait, "warm": warm_now,
                                 "raw_s": raw.map(|r| r1(r.0)), "shown_s": s.total_left_s.map(r1), "warm_left_s": warm_left.map(r1),
                                 "elapsed_s": r1(self.t_start.elapsed().as_secs_f64()), "parts": clock.parts(self.timed_s.get())}));
                }
            }
        }
        // the launcher's "Test ends in" is the same total
        let ends_in = ends_in.map(|e| s.total_left_s.unwrap_or(e));
        if matches!(s.stage, st::Stage::Measuring | st::Stage::Scouting) {
            let moving = s.stage == st::Stage::Scouting && s.scout.as_ref().map(|c| c.what.starts_with("moving")).unwrap_or(false)
                || s.segment.as_ref().map(|g| g.moving).unwrap_or(false);
            s.camera = Some(match (self.pinned.get(), moving) {
                (true, true) => "moving (path)".into(),
                (true, false) => "pinned".into(),
                (false, _) => "not pinned (the game's own camera)".into(),
            });
            s.time_of_day = self.time_of_day.borrow().clone();
        }
        s.ram = Some(st::LiveRam { working_set_gib: l.ws_gib, private_ws_gib: l.pws_gib, commit_gib: l.commit_gib, vram_gib: l.vram_gib });
        // between the precompile and the route (window, title, world): the bar stays at the half
        if warm_now && !self.wtm && self.precompiled.get() && warm_fraction.is_none() {
            warm_fraction = Some(0.5);
        }
        // "Warm shaders and run": one bar from the start to the end, on screen throughout (owner,
        // 2026-12-04); the run screen's bar is this, not the warm-up's own
        let mut overall_fraction = None;
        if self.wtm {
            if s.overall.is_none() {
                let pre = self.wtm_pre.get();
                s.overall = Some(if warm_now {
                    // the loading waits: the precompile's start when one is expected and not yet
                    // shown, else the warm-up's start
                    if pre && !self.precompiled.get() {
                        st::Overall::warm_then_measure(st::WtmPart::Precompile, 0.0, true, "starting")
                    } else {
                        st::Overall::warm_then_measure(st::WtmPart::Warmup, 0.0, pre, "loading the game")
                    }
                } else {
                    let own = match (s.stage, progress) {
                        (st::Stage::Measuring | st::Stage::Scouting, Some(p)) => p.max(self.wtm_measured.get()),
                        (st::Stage::Closing | st::Stage::Reporting | st::Stage::Done, _) if self.wtm_measured.get() > 0.0 => 1.0,
                        _ => self.wtm_measured.get(),
                    };
                    self.wtm_measured.set(own);
                    st::Overall::warm_then_measure(st::WtmPart::Measured, own, pre, "measured")
                });
            }
            overall_fraction = s.overall.as_ref().map(|o| o.fraction);
            warm_fraction = None;
        }
        let lines = st::overlay_lines(&s);
        self.sink.progress(&RunProgress {
            run_id: self.run_id.clone(), phase, phase_label: label.into(), detail: detail.clone(), shot_index: shot, shot_count: self.shot_count,
            progress, ends_in_s: ends_in, wait_left_s: wait_left, elapsed_s: self.t_start.elapsed().as_secs_f64(),
            frame_time_ms: s.frame_ms.filter(|_| s.frames_stale_s.is_none()), private_commit_gib: l.commit_gib.map(|v| (v * 100.0).round() / 100.0),
            working_set_gib: l.ws_gib.map(|v| (v * 100.0).round() / 100.0), warnings: s.warnings.clone(), lines: lines.clone(),
            warmup_fraction: warm_fraction, overall_fraction,
            shot_fps, shot_fps_approx, shot_len_s: self.shot_lens.clone(),
            shot_progress: s.segment.as_ref().filter(|g| g.measured && g.len_s > 0.0).map(|g| (1.0 - g.left_s / g.len_s).clamp(0.0, 1.0)),
        });
        if let Some(o) = self.overlay.as_ref().filter(|o| o.failure().is_none()) {
            // follow moves and resizes of the game window (the overlay's own thread only paints)
            if let Some((h, last)) = self.overlay_target.as_ref().filter(|t| t.1.get().elapsed() >= Duration::from_secs(1)) {
                last.set(Instant::now());
                o.follow(winproc::hwnd_of(h));
            }
            o.set_lines(lines);
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// The `warmup` block of the cache stamp: whether the warm-up reached its end, how far it got and
/// why it stopped (owner, 2026-12-04: a warm-up that stopped must not leave the cache reading warm).
pub(crate) fn warm_block(complete: bool, fraction: Option<f64>, made: Option<f64>, expected: Option<f64>, why: Option<&str>, when_utc: &str) -> Value {
    let pct = if complete { Some(100.0) } else { fraction.map(|f| (f.clamp(0.0, 1.0) * 1000.0).round() / 10.0) };
    json!({"complete": complete, "percent": pct, "made": made, "expected": expected, "why": why, "written_utc": when_utc})
}

/// The `warmup` block a measured (not warm-up) pass leaves in the stamp it writes. A partial or
/// set-only block from before is kept (`prior_kept`, [`shadercache::keep_prior_warmup`]). A cache
/// that was warm for this run before it started keeps no block (warm for every shot, as before).
/// A cache that was not warm (cold, stale, partly warmed, no stamp) is warm afterwards only for the
/// shots this pass played: a shot set's pass marks its set (`shadercache::for_shot_set` then reads
/// the cache as partly warmed for a run of every shot), a pass of every shot played every shot.
/// Before 1.0.19 such a pass wrote no block, and a short "Run anyway" on a cold cache made the
/// cache read warm for every shot.
pub(crate) fn measured_pass_block(prior_kept: Option<Value>, cache_was_warm: bool, set: Option<&str>, when_utc: &str) -> Option<Value> {
    if prior_kept.is_some() || cache_was_warm {
        return prior_kept;
    }
    let mut b = warm_block(true, Some(1.0), None, None, None, when_utc);
    b["by"] = json!("measured pass");
    Some(shadercache::mark_shot_set(b, set, false))
}

/// A stopped warm-up's block made to say what the cache holds (owner, 2026-12-04: "about 0 %" for a
/// cache with hundreds of shaders): the pass's own fraction counts only what THIS pass made, so a
/// pass cancelled early read ~0 %. The cache only grows, so the percent is never below what an
/// earlier partial stamp (`prior`) said, and a cache with content is at least 1 % (and a stopped
/// warm-up is below 100 %). A finished block is left alone.
pub(crate) fn merge_partial(mut b: Value, prior: Option<&Value>, has_content: bool) -> Value {
    if b["complete"] == true {
        return b;
    }
    let mut pct = b["percent"].as_f64().unwrap_or(0.0);
    if let Some(p) = prior.and_then(|p| p["percent"].as_f64()) {
        pct = pct.max(p);
    }
    if has_content {
        pct = pct.max(1.0);
    }
    b["percent"] = if pct > 0.0 { json!(pct.min(99.0)) } else { Value::Null };
    b
}

/// Before a warm-up pass starts, a cache that is not already vouched for by a stamp of this build
/// and these settings gets a "partial" stamp: if the pass is killed (or the tool is), nothing
/// else could say the cache is incomplete. The pass's end replaces it.
fn mark_warmup_started(ctx: &Ctx, layer_sha: &str, prof_id: &str, ev: &EventLog) {
    if let Some(old) = bench_win::shadercache::read_stamp(&ctx.cache_dir) {
        // a build with its settings compiled in: its build alone (1.0.16, real::cache_settings)
        let same = old["layer_exe_sha256"].as_str() == Some(layer_sha) && (bench_core::portwatch::fixed_by_build(&ctx.profile)
            || old["settings_key"] == shadercache::stamp("", &json!(ctx.settings), "", "")["settings_key"]);
        if same && old["warmup"]["complete"] != false {
            return;
        }
    }
    let mut st = shadercache::stamp(layer_sha, &json!(ctx.settings), prof_id, &utc(now()));
    st["warmup"] = warm_block(false, Some(0.0), None, None, Some("the warm-up did not finish (the game or the tool was closed before its end)"), &utc(now()));
    // an earlier stopped warm-up's progress stays (the cache only grows)
    let same_cache = bench_win::shadercache::read_stamp(&ctx.cache_dir).filter(|o| o["layer_exe_sha256"].as_str() == Some(layer_sha)
        && o["settings_key"] == st["settings_key"] && o["warmup"]["complete"] == false).map(|o| o["warmup"].clone());
    st["warmup"] = merge_partial(st["warmup"].clone(), same_cache.as_ref(), cache_bytes(&ctx.cache_dir) > 0);
    let _ = std::fs::create_dir_all(&ctx.cache_dir);
    let ok = bench_win::shadercache::write_stamp(&ctx.cache_dir, &st).is_ok();
    ev.ev(json!({"event": "warmup-started-stamp", "written": ok}));
}

fn run_once(ctx: &Ctx, ctl: &Arc<RunCtl>, sink: &Arc<dyn RunSink>, delivery: &Arc<Delivery>, folder: &str, warmup_pass: bool, warmup_before: Option<bool>,
            warm_prev: Option<Value>, relaunch: Option<&Relaunch>) -> Outcome {
    let prof = &ctx.profile;
    let caps = prof.capabilities().clone();
    // defect 29: the profile's close request (longroad, ReVIctory and Leonida end only on SC_CLOSE)
    let close_method = winproc::CloseMethod::from_capability(caps["graceful_close"].as_str().unwrap_or("wm-close"));
    let shots = defs::path_shots(&ctx.path.data);
    let live = Arc::new(Mutex::new(Live::default()));
    // "Warm shaders and run": this measured run's own process plays the warm-up first
    let wtm = ctx.warm_then_measure && !warmup_pass;
    // the steps before the route are the warm-up's (no time limits, shortened settle, its progress)
    let warm_phase = warmup_pass || wtm;
    let mut pr = Progress { sink, run_id: ctl.id.clone(), t_start: Instant::now(), shot_count: shots.len() as u32, live: live.clone(), warnings: vec![], overlay: None, overlay_target: None,
        warmup: std::cell::Cell::new(warm_phase), wtm, wtm_pre: std::cell::Cell::new(false), wtm_measured: std::cell::Cell::new(0.0),
        precompiled: std::cell::Cell::new(false), timed_s: std::cell::Cell::new(0.0), pinned: std::cell::Cell::new(false),
        clock: std::cell::RefCell::new(countdown::TotalClock::new(&ctx.cfg["overlay"], clock_pretest_s(ctx.pretest_s, warmup_pass),
            bench_core::stream::SettleParams::from_config(&ctx.cfg["stream"]).timeout_s, &LEARNED.lock().unwrap_or_else(|e| e.into_inner()))),
        time_of_day: std::cell::RefCell::new(None), shot_names: shots.iter().map(st::shot_label).collect(), now_src: std::cell::RefCell::new(None),
        shot_lens: {
            let tl = defs::plan(&ctx.path.data);
            shots.iter().map(|s| tl.iter().filter(|e| e.measured && e.shot.as_deref() == Some(vstr(&s["id"]).as_str())).map(|e| (e.end - e.start).max(0.0)).sum()).collect()
        },
        warm: std::cell::RefCell::new(None), ev: std::cell::RefCell::new(None), eta_key: std::cell::RefCell::new(String::new()),
        press_note: std::cell::RefCell::new(None) };
    {
        // the timed part's length for the estimate: the path's timeline, plus the scouting survey when it will run
        let tl = defs::plan(&ctx.path.data);
        let fixed = tl.last().map(|s| s.end).unwrap_or(0.0);
        let scout_planned = ctx.cfg["scout"]["enabled"].as_bool().unwrap_or(false) && ctx.camera_map.is_some() && !warmup_pass;
        let scout_s = if scout_planned {
            campath::scout_survey(&campath::ScoutParams::from_config(&ctx.cfg["scout"]), fixed).0.last().map(|e| e.end - fixed).unwrap_or(0.0)
        } else {
            0.0
        };
        pr.timed_s.set(ctx.path.data["timing"]["world_entry_to_pin_s"].as_f64().unwrap_or(0.0) + fixed + scout_s);
    }
    let warm_label = if warmup_pass { " (warm-up pass)" } else if wtm { " (warm-up, not measured)" } else { "" };
    // a warm-up pass shortens its settles and ends still shots early; a measured pass never does
    // ("Warm shaders and run": its warm-up part does, its measured part does not)
    let skip = bench_core::warmskip::SkipCfg::from_config(&ctx.cfg).for_pass(warm_phase);
    let prep = |what: &str| st::Status { stage: st::Stage::Preparing, waiting_for: Some(what.into()), ..Default::default() };
    pr.send(RunPhase::Preflight, &format!("Preparing{warm_label}"), Some("the run folder and the save".into()), None, None, None, None, prep("the run folder and the save"));

    let nav_def = json!({"status": "unverified", "boot_press": [], "boot_press_after_s": 3.0, "world_draws_min": 1000.0, "world_stable_s": 15.0,
                         "ready_quiet_s": 5.0, "ready_frame_time_tolerance": 0.15, "no_detection_wait_s": 240.0,
                         // no draw count from the port's log this long into the world wait: the
                         // window title's (or, without those, the fixed wait at no_detection_wait_s)
                         "world_signal_fallback_s": 90.0,
                         "ready_compile_quiet_s": 10.0, "ready_max_frame_ms": 1000.0, "ready_settle_s": 30.0,
                         "world_draws_window_s": 1.0, "title_draws_min": 9.0, "title_peak_min": 20.0, "title_peak_median_min": 6.0, "title_settle_s": 3.0, "title_draws_window_s": 1.0,
                         "title_change_frac": 0.25, "title_change_min_draws": 3.0, "title_change_s": 0.5, "title_retry_s": 10.0,
                         "title_max_presses": 3.0, "title_timeout_s": 240.0,
                         // no title seen: timed presses (bench_core::title::TimedPressCriteria); a per-frame log
                         // that never starts is not waited on past frame_log_grace_s
                         "title_fallback_after_s": 90.0, "title_fallback_every_s": 5.0, "title_fallback_max_presses": 24.0,
                         "frame_log_grace_s": 60.0});
    // post_run_s: after the game has closed, the most the rest may take (recorder, collectors,
    // report) before the watchdog ends the run; run_slack_s: added to the sum of every phase's
    // limit for the whole run's
    let tmo_def = timeout_defaults();
    let merged = |base: &Value, over: Option<&Value>| {
        let mut b = base.as_object().cloned().unwrap_or_default();
        for (k, v) in over.and_then(|o| o.as_object()).into_iter().flatten() {
            b.insert(k.clone(), v.clone());
        }
        Value::Object(b)
    };
    let mut nav = merged(&nav_def, ctx.scenario.data.get("navigation"));
    let mut tmo = merged(&tmo_def, ctx.scenario.data.get("timeouts"));
    if let Some(r) = ctx.ready_timeout_s {
        tmo["ready_s"] = json!(r);
    }
    if warm_phase {
        // the warm-up pass's settle and drain end when it is done, when the game exits, or on
        // Cancel, not on a clock. The waits before the world keep a cap the user sees, twice the
        // measured pass's because a cold start loads longer: without one, a port whose world
        // was never detected sat at "waiting for the world" until the game was closed (owner
        // run 20261205-002020, 27 minutes)
        for k in ["ready_s", "warmup_drain_s"] {
            tmo[k] = json!(WARMUP_NO_LIMIT_S);
        }
        for k in ["window_s", "world_entry_s"] {
            tmo[k] = json!(warmup_wait_cap_s(tmo[k].as_f64()));
        }
        nav["title_timeout_s"] = json!(warmup_wait_cap_s(nav["title_timeout_s"].as_f64()));
        // the world is reached after a few seconds of drawn world, not the measured pass's 15
        // (bench_core::warmskip; owner, 2026-12-04: "improvements on the cache warming run speed")
        if let Some(st) = skip.and_then(|c| c.world_stable(nav["world_stable_s"].as_f64().unwrap_or(15.0))) {
            nav["world_stable_s"] = json!(st);
        }
    }
    let f = |v: &Value, k: &str| v[k].as_f64().unwrap_or(0.0);
    let coll = ctx.cfg["collectors"].clone();

    // 1.0.24: the second start of a run goes on in the same run folder (the first start's files
    // were moved into attempt-1 inside it)
    let mut run_dir = match relaunch {
        Some(r) => r.run_dir.clone(),
        None => ctx.out_root.join(folder),
    };
    let mut n = 1;
    while relaunch.is_none() && run_dir.exists() {
        n += 1;
        run_dir = ctx.out_root.join(format!("{folder}-{n}"));
    }
    let mut out = Outcome { run_dir: run_dir.clone(), ..Default::default() };
    if let Err(e) = std::fs::create_dir_all(&run_dir).and(std::fs::create_dir_all(&ctx.home)).and(std::fs::create_dir_all(&ctx.cache_dir)) {
        out.reason = Some(format!("the run folder could not be made: {e}"));
        return out;
    }
    let ev = EventLog::new(run_dir.clone()).with_attempt(relaunch.map(|_| 2));
    *pr.ev.borrow_mut() = Some(ev.clone());
    out.ev = Some(ev.clone());
    if let Some(r) = relaunch {
        // the first start's events first, each as it was, marked with its start; then why this
        // start, and the warning the report and the card show (Bench warns, it never invalidates)
        for e in &r.first_events {
            ev.ev(json!({"event": "attempt-event", "attempt": 1, "t": e.get("t").cloned().unwrap_or(Value::Null), "record": e}));
        }
        ev.ev(json!({"event": "relaunch", "attempt": 2, "first_start": r.first.record, "first_start_files": bench_core::relaunch::ATTEMPT_DIR,
                     "moved": r.moved, "cache_was_empty": r.first.crash.cache_was_empty,
                     "rule": "the port crashed before the game world on its first start: Bench starts it once more, once per run"}));
    }
    let rel = Relabel::new(&[("run", &run_dir), ("cache", &ctx.cache_dir), ("home", &ctx.home),
        ("layer", ctx.layer_exe.parent().unwrap_or(Path::new(""))), ("game", ctx.game_exe.parent().unwrap_or(Path::new(""))), ("output", &ctx.out_root)]);
    let save_dir = run_dir.join("data");
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let (le, ge, rd, cd, sd, hd) = (s(&ctx.layer_exe), s(&ctx.game_exe), s(&run_dir), s(&ctx.cache_dir), s(&save_dir), s(&ctx.home));
    let mut lp = layers::launch_plan(prof, &ctx.settings, &layers::LaunchPaths { layer_exe: &le, game_exe: &ge, run_dir: &rd, cache_dir: &cd,
        save_dir: Some(&sd), home_dir: Some(&hd) }, None);
    // the profile's argv_tail (larp: `-- -skipToIIS`) stays last: taken off here, put back after the
    // switches below are added (through a set flag they would otherwise go after `--`, to the title)
    let argv_tail = layers::take_argv_tail(prof, &mut lp.argv);
    // the port's own preload is capped (1.0.12): its jobs switch, set again after the scrub
    ctx.preload_cap.apply(&mut lp.env);
    ev.ev(json!({"event": "preload-cap", "cap": ctx.preload_cap.record(), "line": ctx.preload_cap.line()}));
    // the port's own switches for this run (--port-env), never one the tool sets ([`port_switches`]):
    // through the port's set flag where it has one, after the profile's (VIctory's `play` clears
    // every inherited switch and takes `--set NAME=VALUE` last), else in its environment after the
    // profile's, so the pre-launch commands and the game both get them
    if !ctx.port_env.is_empty() {
        let through = apply_port_switches(&mut lp.argv, &mut lp.env, prof.data["launch"]["set_flag"].as_str(), &ctx.port_env);
        ev.ev(json!({"event": "port-switches", "switches": ctx.port_env, "through": through}));
    }
    // what the run starts with despite it (owner, 2026-12-04: "Yes, warnings"): every warning of
    // the plan (the launcher's list before Run), in its order, on the run screen from the start;
    // the press-A note waits for the title screen. The report's flags and picture read the
    // REPORTED_WARNINGS from `warning` events in events.jsonl.
    // the plan's checks, warned or not (an NVIDIA shader heap not checked says why)
    for e in &ctx.start_events {
        ev.ev(e.clone());
    }
    for w in &ctx.start_warnings {
        let code = w["code"].as_str().unwrap_or("");
        // KEY_FILE_UNCONFIRMED is settled in the run by the port's play log (KEY_FILE_NOT_TAKEN)
        if code == PRESS_A_YOURSELF || code == KEY_FILE_UNCONFIRMED {
            continue;
        }
        pr.warnings.push(vstr(&w["text"]));
        if REPORTED_WARNINGS.contains(&code) {
            let mut e = w.clone();
            e["event"] = json!("warning");
            ev.ev(e);
        }
    }
    // 1.0.24: the second start says why it runs, after the plan's own warnings (a `warning` event:
    // the report's flag, the card, the HTML, summary.md, the app and the CLI read it)
    if let Some(r) = relaunch {
        let text = r.first.crash.warning();
        ev.ev(json!({"event": "warning", "code": bench_core::relaunch::FLAG, "text": text, "exception": r.first.crash.exception,
                     "at": r.first.crash.at, "after_window_s": r.first.crash.after_window_s, "fault_from_log": r.first.crash.fault_from_log, "cache_was_empty": r.first.crash.cache_was_empty,
                     "first_start_log": r.first.crash.log}));
        pr.warnings.push(text);
    }
    if let Some(l) = &ctx.gpu_vendor_line {
        ev.ev(json!({"event": "gpu-vendor-override", "gpu_vendor": ctx.gpu_vendor, "line": l}));
    }
    // closest PortWatch: the run goes on with the closest settings, warned for the whole run (the
    // plan's PORTWATCH_CLOSEST warning above)
    if let Some(ne) = &ctx.not_exact {
        ev.ev(json!({"event": "portwatch-closest", "portwatch": ctx.portwatch_plan, "warning": ne.warning}));
    }
    // A runtime the port loads from its home (DLSS for VIctory): the harness's home has none, so
    // the user's own copy is named through the port's switch; none found -> a warning and a flag.
    if let Some(rt) = layers::find_runtime(prof, &ctx.settings, &le, &|k| std::env::var(k).ok().filter(|v| !v.is_empty()), &|p| p.is_file()) {
        // not found: the plan's warning (its flag as the code) says so from the start
        if let Some(dir) = &rt.dir {
            lp.env.entry(rt.env.clone()).or_insert_with(|| dir.clone());
        }
        ev.ev(json!({"event": "layer-runtime", "env": rt.env, "found": rt.dir.is_some(), "dir": rt.dir.as_ref().map(|d| rel.apply(d)),
                     "how": rt.how, "reason": rt.reason, "wanted": rt.wanted, "flag": rt.flag}));
    }
    let mut vals = IndexMap::new();
    vals.insert("home".to_string(), hd.clone());
    vals.insert("run".to_string(), rd.clone());
    vals.insert("cache".to_string(), cd.clone());
    let launch_spec = prof.data.get("launch").cloned().unwrap_or(json!({}));

    // ---- shader cache before the run (a warm-up pass may have changed it)
    let layer_sha = bench_win::clues::sha256_file(&ctx.layer_exe).unwrap_or_default();
    let layer_version = crate::real::layer_version(&ctx.cfg, prof, &ctx.detection, &layer_sha);
    let cache_bytes_before = if warm_phase { cache_bytes(&ctx.cache_dir) } else { 0 };
    let svc_state = crate::real::cache_state_for(prof, Some(&ctx.layer_exe), &json!(ctx.settings), &ctx.cache_dir, &ctx.home,
        Some(&ctx.game_exe), &crate::real::cache_label(&ctx.cache_dir),
        defs::shot_set_of(&ctx.path.data).map(|_| defs::shot_set_id(&ctx.path.data)).as_deref());
    // 1.0.25: the run's cache state is the one at the start of the RUN: after a relaunch, what the
    // first start found (its run.json in attempt-1), not what it left (HITMAN-V7, 2026-12-06: an
    // empty cache read "partial" in the report); this start's own state is added as a note and still
    // decides this start's launch (svc_state)
    let run_cache_state = relaunch.and_then(|r| std::fs::read_to_string(r.run_dir.join(bench_core::relaunch::ATTEMPT_DIR).join("run.json")).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok()).map(|m| m["shader_cache"].clone()).filter(|s| s["state"].is_string())
        .map(|mut first| {
            let note = format!("the first start of this run found the cache {}; the second start (after the first start's crash) found it {}, as the first start left it",
                               first["state"].as_str().unwrap_or("?"), svc_state["state"].as_str().unwrap_or("?"));
            if !first["evidence"].is_object() {
                first["evidence"] = json!({});
            }
            match first["evidence"]["notes"].as_array_mut() {
                Some(n) => n.push(json!(note)),
                None => first["evidence"]["notes"] = json!([note]),
            }
            first
        })
        .unwrap_or_else(|| svc_state.clone());
    ev.ev(json!({"event": "prepare", "run_folder": run_dir.file_name().map(|n| n.to_string_lossy().into_owned()), "profile": prof.id,
                 "scenario": ctx.scenario.id, "warmup_pass": warmup_pass, "shader_cache": svc_state["state"], "harness": crate::real::VERSION}));
    ev.ev(ctx.cache_folders.clone());
    if warm_phase {
        mark_warmup_started(ctx, &layer_sha, &prof.id, &ev);
    }
    // the warm-up decision taken before the first pass (in the warm-up's events and the measured run's)
    ev.ev(ctx.warmup_decision.clone());
    // ---- shader pre-warm (docs/DESIGN.md, "Shader pre-warm"): the plan, the seed copied before the
    // first pass, the launch of a cache that is not warm
    let cache_warm_now = svc_state["state"] == "warm";
    // the launch's own pre-warm from what the cache holds now (after the seed): the port's preload
    // of the used list when it is long enough, else the base (translate only for the VIctory
    // family); never a full preload without the opt-in (owner, 2026-12-04)
    if let Some(p) = ctx.prewarm.as_deref() {
        p.settle(&crate::prewarmrun::cache_facts(&ctx.cache_dir), cache_warm_now);
    }
    // "Warm shaders and run": a precompile step before the game (the port's preload or its pre-launch
    // commands) gives the bar three parts, else two (owner, 2026-12-04)
    pr.wtm_pre.set(wtm && ctx.prewarm.as_deref().is_some_and(|p| p.preload_expected(cache_warm_now)
        || (p.spec().mode == bench_core::prewarm::Mode::Commands && p.gate_ok() && !cache_warm_now && ctx.spawn_prefix.is_none()
            && p.commands_to_run(&ctx.cache_dir) > 0)));
    let pw_rec = std::cell::RefCell::new(Value::Null);
    if let Some(p) = ctx.prewarm.as_deref() {
        let record = p.record_now();
        ev.ev(json!({"event": "prewarm-plan", "plan": record}));
        let seed = p.seed_result();
        if let Some(sd) = &seed {
            ev.ev(sd.clone());
        }
        let adj = bench_core::prewarm::adjust_launch(&mut lp.argv, &mut lp.env, launch_spec["set_flag"].as_str(), p.spec(), cache_warm_now, p.gate_ok());
        ev.ev(json!({"event": "prewarm-launch", "cache_state": svc_state["state"], "change": adj}));
        *pw_rec.borrow_mut() = json!({"plan": record, "seed": seed, "launch": adj, "preload": null, "commands": []});
    }
    // every switch is in: the profile's argv_tail goes last again
    lp.argv.extend(argv_tail);

    // ---- files the port reads
    for fl in launch_spec["clear_files"].as_array().into_iter().flatten() {
        let p = PathBuf::from(layers::expand(&vstr(fl), &vals));
        if p.is_file() && std::fs::remove_file(&p).is_ok() {
            ev.ev(json!({"event": "cleared", "file": rel.apply(&s(&p))}));
        }
    }
    if let Some(sf) = lp.settings_file.as_object().filter(|o| o.get("path").is_some()) {
        let p = PathBuf::from(vstr(&sf["path"]));
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let text: String = sf.get("entries").and_then(|e| e.as_object()).into_iter().flatten().map(|(k, v)| format!("{k}={}\n", vstr(v))).collect();
        let _ = std::fs::write(&p, text);
    }
    let keys_path = lp.files.iter().find(|(k, _)| k.ends_with("_keys_file")).map(|(_, v)| PathBuf::from(v));
    for (k, v) in &lp.files {
        if k.ends_with("_keys_file") || k.ends_with("_live_file") {
            let p = PathBuf::from(v);
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&p, "");
        }
    }
    let extras = layers::launch_extras(prof, &layers::LaunchPaths { layer_exe: &le, game_exe: &ge, run_dir: &rd, cache_dir: &cd,
        save_dir: Some(&sd), home_dir: Some(&hd) });
    for d in &extras.make_dirs {
        let _ = std::fs::create_dir_all(d);
    }
    for (path, text) in &extras.write_files {
        let p = PathBuf::from(path);
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&p, text);
        ev.ev(json!({"event": "wrote", "file": rel.apply(path)}));
    }
    let uses_save =["env", "set"].iter().any(|ch| launch_spec[*ch].as_object().map(|o| o.values().any(|v| vstr(v).contains("{save}"))).unwrap_or(false));
    let mut save_info = Value::Null;
    if let (true, Some(name)) = (uses_save, ctx.scenario.data.get("save").and_then(|v| v.as_str())) {
        let copied = match &ctx.saves_root {
            Some(root) => copy_tree(&root.join(name), &save_dir).map(|_| 0).map_err(|e| format!("frozen save {name:?} not found under the configured saves folder ({e})")),
            None => crate::saves::write_bundled(name, &save_dir).map_err(|e| format!("bundled save {name:?}: {e}")),
        };
        if let Err(r) = copied {
            ev.ev(json!({"event": "refused", "reason": r}));
            out.reason = Some(r);
            return out;
        }
        save_info = save_manifest(&save_dir, name, ctx.saves_root.is_none());
        ev.ev(json!({"event": "save-copied", "save": name, "sha256": save_info["sha256"], "files": save_info["files"].as_array().map(|a| a.len())}));
    }

    // ---- camera map (before launch): a map that does not load refuses the run, not wasted (owner,
    // 2026-12-05: "no, refuse such runs"; start() refused no map and no pin)
    let cmap = match pin_impossible(prof, ctx.camera_map.as_deref()).map(Err)
        .unwrap_or_else(|| bench_win::camera::CameraMap::load(ctx.camera_map.as_deref().unwrap()).map_err(|e| format!("the camera map is unusable: {e}"))) {
        Ok(m) => Some(m),
        Err(why) => {
            out.reason = Some(camera_refusal(&why));
            out.flags.push(CAMERA_NOT_PINNED.into());
            ev.ev(json!({"event": "refused", "reason": out.reason}));
            return out;
        }
    };
    {
        // TOTAL TIME LEFT counts the streaming gates the path will wait at from the start (the same
        // plan as the path loop's; corrected once the focus is set)
        let mut tl = defs::plan(&ctx.path.data);
        let fixed = tl.last().map(|s| s.end).unwrap_or(0.0);
        let scout = ctx.cfg["scout"]["enabled"].as_bool().unwrap_or(false) && cmap.is_some() && !warmup_pass;
        let (scout_entries, scout_poses, _) = if scout {
            campath::scout_survey(&campath::ScoutParams::from_config(&ctx.cfg["scout"]), fixed)
        } else {
            (vec![], vec![], Default::default())
        };
        tl.extend(scout_entries);
        let map_poses: std::collections::BTreeMap<String, Vec<u8>> = cmap.as_ref().map(|m| m.poses.iter()
            .filter_map(|(k, h)| bench_win::camera::parse_hex_bytes(h).ok().map(|b| (k.clone(), b))).collect()).unwrap_or_default();
        let (frames, _) = campath::resolve_poses(&ctx.path.data["poses"], &map_poses, &scout_poses);
        let plan = campath::CameraPlan::build(&tl, |_| "linear".to_string(), &frames);
        let gates = if ctx.cfg["camera"]["stream_focus"].as_bool().unwrap_or(true) {
            planned_gates(&tl, &plan, cmap.as_ref(), bench_core::stream::SettleParams::from_config(&ctx.cfg["stream"]).min_move_m)
        } else {
            vec![false; tl.len()]
        };
        pr.clock.borrow_mut().gates = gates;
    }
    // ---- TOTAL TIME LEFT from the very start (owner, 2026-12-04, on longroad's "Warm shaders and
    // run": "it said TOTAL TIME LEFT 8:50 at the very start, which is way off. Now it's at 9:30
    // after 2:04 of running, and it keeps increasing"): the precompile at its expected length (this
    // layer's cold translation, else other layers' cold ones scaled, else the shipped pace) and the
    // warm-up before the measured route (learned), with each part in the event eta-plan
    {
        let game_sha = crate::maps::game_exe_sha256(&ctx.game_exe);
        let pw = ctx.prewarm.as_deref();
        // 1.0.17: only commands that will run count (no `shaders` command any more; `warm --used`
        // needs the cache's pipeline book)
        let cmds = pw.filter(|p| p.spec().mode == bench_core::prewarm::Mode::Commands && p.gate_ok() && !cache_warm_now && ctx.spawn_prefix.is_none()
            && p.commands_to_run(&ctx.cache_dir) > 0);
        let in_launch = pw.filter(|p| p.preload_expected(cache_warm_now));
        // the translation's prior covers a translation only (a pipeline step's length is its own)
        let translate_only = match (cmds, in_launch) {
            (Some(p), _) => p.spec().commands.iter().all(|c| c.name == "shaders"),
            (None, Some(p)) => p.spec().steps.iter().all(|s| *s == bench_core::prewarm::Phase::Translate),
            _ => false,
        };
        let reusable = crate::prewarmrun::reusable_shader_files(&ctx.cache_dir, &svc_state);
        let prior = (cmds.is_some() || in_launch.is_some()).then(|| crate::prewarmrun::precompile_prior(game_sha.as_deref(), &prof.id, reusable)).flatten();
        let warm = wtm.then(|| warm_expectation(ctx, skip).0);
        let timed = pr.timed_s.get();
        let mut clock = pr.clock.borrow_mut();
        if cmds.is_some() || in_launch.is_some() {
            match prior.as_ref().filter(|_| translate_only) {
                Some(p) => clock.expect_precompile(p.seconds),
                None => clock.precompile_planned = true,
            }
        }
        // the warm-up after ready: with a warm cache, the route at its quiet pace (the skip rules:
        // moves at 2x, holds and still shots shortened), never the learned length of earlier cold
        // warm-ups (owner, 2026-12-04: "the original was 23min for some reason": it was the learned
        // route and drain of passes that compiled ~2800 shaders); a cold cache keeps the learned
        // length, which holds the compiles
        let quiet_route = skip.map(|c| (timed - bench_core::warmskip::quiet_saving_s(ctx.path.data["segments"].as_array().map(|v| v.as_slice()).unwrap_or(&[]), &c)).max(0.0));
        clock.warm = warm.map(|e| countdown::WarmPart { settle_s: e.settle_s,
            after_ready_s: match quiet_route.filter(|_| cache_warm_now) { Some(r) => r, None => e.after_ready_s(e.route_len_s(timed)) }, load_s: e.load_s });
        // the loading waits: this port's earlier runs, else the other ports' on this machine (the
        // owner, 2026-12-05: a first run showed 363 s and took 241 s), else the typical waits
        clock.load = bench_core::loadstats::LoadStats::load(&ctx.load_stats).expect(&ctx.profile.id);
        // the plan is known: TOTAL TIME LEFT starts from it, not from a total shown before it
        clock.replan();
        let total = clock.raw(countdown::At { stage: st::Stage::Preparing, ..Default::default() }, timed).map(|r| (r.0 * 10.0).round() / 10.0);
        ev.ev(json!({"event": "eta-plan", "phase": "start", "total_s": total, "parts": clock.parts(timed), "precompile_prior": prior,
                     "precompile_translate_only": translate_only, "cache_warm": cache_warm_now, "warmup_quiet_route_s": quiet_route,
                     "warmup_expected": warm.map(|e| json!({"basis": e.basis, "runs": e.runs, "settle_s": e.settle_s, "after_extra_s": e.after_extra_s,
                                                            "route_saved_s": e.route_saved_s, "load_s": e.load_s}))}));
    }

    // ---- the title's profile settings in the run's save copy (no idle camera, HUD off): the map's
    // set, else the bench's default; never the owner's data (docs/DESIGN.md, "Profile settings")
    if !save_info.is_null() && ctx.cfg["camera"]["profile_settings"].as_bool() != Some(false) {
        let sets: Result<Vec<(String, String)>, String> = match cmap.as_ref().and_then(|m| m.profile_settings.as_ref()) {
            Some(m) => m.iter().map(|(k, v)| bench_core::profset::value_text(v).map(|t| (k.clone(), t)).map_err(|e| format!("{k}: {e}"))).collect(),
            None => Ok(bench_core::profset::default_set()),
        };
        let res = sets.and_then(|s| if s.is_empty() { Ok(None) } else { bench_core::profset::apply_in_run(&run_dir, &save_dir, &s).map(Some) });
        match res {
            Ok(Some(a)) => {
                let hx = |c: [u32; 3]| c.iter().map(|v| format!("{v:08x}")).collect::<Vec<_>>();
                ev.ev(json!({"event": "profile-settings", "set": true, "container": rel.apply(&s(&a.container)), "edits": a.edits,
                             "checksums_before": hx(a.before), "checksums_after": hx(a.after),
                             "source": if cmap.as_ref().is_some_and(|m| m.profile_settings.is_some()) { "camera map" } else { "default" }}));
            }
            Ok(None) => {
                ev.ev(json!({"event": "profile-settings", "set": false, "reason": "the camera map's set is empty"}));
            }
            Err(r) => {
                ev.ev(json!({"event": "profile-settings", "set": false, "reason": r}));
            }
        }
    }

    // ---- pre-launch commands (`run --execute` layers, docs/DESIGN.md, "Shader pre-warm"): the
    // layer's own `warm --used` with the launch's environment, for a cache that is not warm. 1.0.17
    // (owner, 2026-12-05: "never build all shaders"): no command translates the whole game; the
    // warm-up route translates the shaders it uses
    if let Some(p) = ctx.prewarm.as_deref().filter(|p| p.spec().mode == bench_core::prewarm::Mode::Commands && p.gate_ok() && !cache_warm_now
        && p.commands_to_run(&ctx.cache_dir) == 0) {
        ev.ev(json!({"event": "prewarm-commands", "skipped": "nothing to run before the game: the warm-up route translates the shaders and makes the pipelines it uses",
                     "commands": p.spec().commands.iter().map(|c| c.name.clone()).collect::<Vec<_>>(), "retired": p.spec().retired}));
    }
    if let Some(p) = ctx.prewarm.as_deref().filter(|p| p.spec().mode == bench_core::prewarm::Mode::Commands && p.gate_ok() && !cache_warm_now
        && p.commands_to_run(&ctx.cache_dir) > 0) {
        if ctx.spawn_prefix.is_some() {
            ev.ev(json!({"event": "prewarm-commands", "skipped": "a test launch prefix replaces the port"}));
        } else {
            let parent_env = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
            let (env, env_clear) = match layers::scrubbed_env(parent_env, &extras.scrub_env, &lp.env) {
                Some(full) => (full.into_iter().collect(), true),
                None => (lp.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(), false),
            };
            let mut cvals = vals.clone();
            cvals.insert("game_exe".into(), ge.clone());
            cvals.insert("game_dir".into(), ctx.game_exe.parent().map(s).unwrap_or_default());
            let ce = crate::prewarmrun::CmdEnv {
                exe: ctx.layer_exe.clone(),
                cwd: extras.cwd.as_ref().map(PathBuf::from).or_else(|| ctx.layer_exe.parent().map(Path::to_path_buf)),
                env, env_clear, desktop: ctx.desktop.clone(), vals: cvals,
                expect: crate::prewarmrun::load_expect(crate::maps::game_exe_sha256(&ctx.game_exe).as_deref(), &prof.id,
                    crate::prewarmrun::reusable_shader_files(&ctx.cache_dir, &svc_state), None),
                reusable: bench_core::prewarm::shader_files_reusable(&svc_state).0,
                set_pairs: bench_core::prewarm::set_pairs(&lp.argv, launch_spec["set_flag"].as_str()),
                cpu_rate: ctx.preload_cap.cpu_rate(),
            };
            let stop = || ctl.cancel.load(Ordering::SeqCst);
            let recs = crate::prewarmrun::run_commands(p, &ce, &run_dir, &ctx.cache_dir, &now, &stop, &|v: Value| { ev.ev(v); }, &mut |name: &str, prog: &st::PreloadProgress| {
                pr.clock.borrow_mut().preload_left_s = prog.left_s;
                pr.send(RunPhase::Preflight, &format!("Precompiling shaders{warm_label}"), Some(format!("the port's {name} command, before the game starts")),
                    None, None, None, None,
                    st::Status { stage: st::Stage::Launching, wait: Some(countdown::WaitKind::Precompile), wait_so_far_s: Some(prog.elapsed_s),
                                 preload: Some(prog.clone()), ..Default::default() });
            });
            {
                let mut clock = pr.clock.borrow_mut();
                clock.preload_left_s = None;
                clock.precompile_done();
                let total: f64 = recs.iter().filter_map(|r| r["seconds"].as_f64()).sum();
                if total > 0.0 {
                    clock.preload.observe(total);
                }
            }
            crate::prewarmrun::remember_totals(crate::maps::game_exe_sha256(&ctx.game_exe).as_deref(), &prof.id,
                &recs.iter().filter(|r| r["outcome"] == "ok").map(|r| &r["watch"]).collect::<Vec<_>>());
            pw_rec.borrow_mut()["commands"] = json!(recs);
            if ctl.cancel.load(Ordering::SeqCst) {
                out.reason = Some("cancelled".into());
                return out;
            }
        }
    }

    // ---- preflight: gates, host state before the test, system specs
    pr.send(RunPhase::Preflight, &format!("Preparing{warm_label}"), Some("checking other ports".into()), None, None, None, None,
        prep("checking other ports"));
    let g = merged_gates(ctx.scenario.data.get("gates"), &ctx.cfg);
    let mut image_names: Vec<String> = prof.detect()["exe_names"].as_array().map(|a| a.iter().map(vstr).collect()).unwrap_or_default();
    // the port's own file name too: a renamed release exe (MiniVI.exe) is a port process as well
    let own = ctx.layer_exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !own.is_empty() && !image_names.iter().any(|n| n.eq_ignore_ascii_case(&own)) {
        image_names.push(own);
    }
    // the PC's free memory is recorded, never a reason to refuse (owner, 2026-12-04: "remove the gate")
    let host_memory = gates::host_memory();
    let mut checks = vec![gates::process_gate(&g, &image_names)];
    let want_sha = ctx.cfg["game"]["exe_sha256"].as_str().unwrap_or("").to_lowercase();
    let mut game_sha = None;
    if !want_sha.is_empty() {
        let got = bench_win::clues::sha256_file(&ctx.game_exe).unwrap_or_default();
        game_sha = Some(got.clone());
        checks.push(gates::Check { gate: "game_build".into(), ok: got == want_sha, checked: true, values: Default::default(),
            note: (got != want_sha).then(|| "the game executable is not the configured build".into()) });
    }
    let gate_ok = checks.iter().all(|c| c.ok);
    let _ = std::fs::write(run_dir.join("gate.json"), serde_json::to_string_pretty(&json!({"ok": gate_ok, "gates": g, "checks": checks, "host_memory": host_memory})).unwrap_or_default());
    if ctl.cancel.load(Ordering::SeqCst) {
        out.reason = Some("cancelled before launch".into());
        return out;
    }
    if !gate_ok {
        let failed: Vec<String> = checks.iter().filter(|c| !c.ok).map(|c| c.note.clone().unwrap_or_else(|| c.gate.clone())).collect();
        out.reason = Some(format!("preflight gate failed: {}", failed.join("; ")));
        ev.ev(json!({"event": "refused", "reason": out.reason}));
        return out;
    }
    if ctl.cancel.load(Ordering::SeqCst) {
        out.reason = Some("cancelled before launch".into());
        return out;
    }
    // a shader warm-up pass is not a measurement: no PC measurement, no system specs (no pretest.json / system.json;
    // readers fall back to "not measured"). The measured pass that follows does both.
    if measures_pc(warmup_pass) {
        let mut last_ev = -10.0;
        let pretest = pretest_summary(ctx.pretest_s, &mut |s: &collectors::HostSample, so_far: f64| {
            let what = format!("measuring the PC before the test: CPU {}, {} MiB free ({:.0} of {:.0} s)",
                s.cpu_total_pct.map(|v| format!("{v:.0} %")).unwrap_or_else(|| "?".into()),
                s.available_physical_mib.map(|v| format!("{v:.0}")).unwrap_or_else(|| "?".into()), so_far, ctx.pretest_s);
            pr.send(RunPhase::Preflight, &format!("Preparing{warm_label}"), Some(what.clone()), None, None, None, Some((ctx.pretest_s - so_far).max(0.0)),
                st::Status { stage: st::Stage::Preparing, waiting_for: Some(what), wait_so_far_s: Some(so_far), wait_limit_s: Some(ctx.pretest_s),
                    wait: Some(countdown::WaitKind::Pretest), ..Default::default() });
            if so_far - last_ev >= 5.0 {
                last_ev = so_far;
                ev.ev(json!({"event": "pretest-progress", "so_far_s": (so_far * 10.0).round() / 10.0, "window_s": ctx.pretest_s,
                             "cpu_pct": s.cpu_total_pct, "available_physical_mib": s.available_physical_mib}));
            }
        });
        let _ = std::fs::write(run_dir.join("pretest.json"), serde_json::to_string_pretty(&pretest).unwrap_or_default());
        pr.clock.borrow_mut().pretest_done();
        if !ctx.skip_system {
            pr.send(RunPhase::Preflight, &format!("Preparing{warm_label}"), Some("reading the system specs".into()), None, None, None, None, prep("reading the system specs"));
            let spec = bench_win::sysinfo::collect(ctx.game_exe.parent(), Some(&ctx.cache_dir), true);
            let _ = std::fs::write(run_dir.join("system.json"), serde_json::to_string_pretty(&spec).unwrap_or_default());
        }
    } else {
        pr.clock.borrow_mut().pretest_done();
        ev.ev(json!({"event": "pretest-skipped", "reason": "warm-up pass"}));
    }

    // ---- start
    // 1.0.24: recorded in the `relaunch` event as a plain fact (no text draws a conclusion from it)
    let cache_was_empty = !has_any_file(&ctx.cache_dir);
    pr.send(RunPhase::Launching, &format!("Starting the game{warm_label}"), Some("in the background, muted".into()), None, None, None, Some(f(&tmo, "window_s")),
        st::Status { stage: st::Stage::Launching, wait_limit_s: Some(f(&tmo, "window_s")), ..Default::default() });
    let mut argv = lp.argv.clone();
    if let Some(prefix) = &ctx.spawn_prefix {
        argv = prefix.iter().cloned().chain(argv.into_iter().skip(1)).collect();
    }
    // the user's own layer variables never reach a test run of a port that scrubs them
    let parent_env = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    let (env, env_clear) = match layers::scrubbed_env(parent_env, &extras.scrub_env, &lp.env) {
        Some(full) => (full.into_iter().collect(), true),
        None => (lp.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(), false),
    };
    let spec = winproc::LaunchSpec {
        exe: PathBuf::from(&argv[0]), args: argv[1..].to_vec(),
        cwd: extras.cwd.as_ref().map(PathBuf::from).or_else(|| ctx.layer_exe.parent().map(Path::to_path_buf)),
        env, env_clear, stdout_path: Some(run_dir.join("stdout.txt")), desktop: ctx.desktop.clone(),
    };
    // a port that preloads its whole pipeline book by itself before its window (Arbor-mix's locked
    // builds): its own mark, written in Bench's home before every launch, makes it skip that (1.0.13,
    // owner 2026-12-05: "never build all shaders"); the warm-up route makes what it uses
    if let Some(e) = crate::prewarmrun::skip_port_preload(prof, &ctx.home, &ctx.layer_exe, &ctx.game_exe, &ctx.cache_dir,
                                                          &chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()) {
        if e["ok"] == false {
            ev.ev(json!({"event": "warning", "code": "PORT_PRELOAD_NOT_SKIPPED", "text": e["warning"].as_str().unwrap_or_default(),
                         "error": e["error"].clone()}));
        }
        ev.ev(e);
    }
    // below normal until the measured pass (1.0.12): the port's preload and its warm-up (children
    // included) can't starve the PC; [`to_normal_priority`] puts it back before anything is measured.
    // The Job's processor hard cap (1.0.13) holds the port and every child until its game window
    // opens ([`lift_cpu_limit`]): nothing of it is left for the warm-up route or the measured pass
    let cpu_rate = ctx.preload_cap.cpu_rate();
    let proc = match winproc::launch_capped(&spec, winproc::Priority::BelowNormal, cpu_rate) {
        Ok((p, cap_err)) => {
            ev.ev(json!({"event": "cpu-limit", "for": "port", "cpu_rate": cpu_rate, "ok": cap_err.is_none(), "error": cap_err, "applied": p.cpu_rate(),
                         "until": "the game window opens"}));
            if let Some(e) = cap_err {
                ev.ev(json!({"event": "warning", "code": "CPU_LIMIT_NOT_SET",
                             "text": format!("The processor limit could not be set on the port ({e}); its start runs below normal priority only.")}));
            }
            p
        }
        Err(e) => {
            out.reason = Some(format!("the port could not be started: {e}"));
            ev.ev(json!({"event": "failed", "reason": out.reason}));
            return out;
        }
    };
    let pid = proc.pid;
    let t_launch = now();
    // for ports whose log stamps are local times of day (ReVIctory): the offset and the launch moment
    let log_local = bench_core::framelogs::LocalClock { utc_offset_s: f64::from(chrono::Local::now().offset().local_minus_utc()), near_s: t_launch };
    let settings_entries = lp.settings_file.get("entries").cloned().unwrap_or(json!({}));
    ev.ev(json!({"event": "launch", "t": t_launch, "pid": pid, "argv": lp.argv.iter().map(|a| rel.apply(a)).collect::<Vec<_>>(),
                 "env": lp.env.iter().map(|(k, v)| (k.clone(), json!(rel.apply(v)))).collect::<serde_json::Map<_, _>>(),
                 "settings_file": settings_entries, "cwd": spec.cwd.as_ref().map(|c| rel.apply(&c.to_string_lossy())),
                 "scrubbed_env_prefixes": extras.scrub_env, "priority": "below-normal", "preload_cap": ctx.preload_cap.record()}));

    let mute_stop = Arc::new(AtomicBool::new(false));
    let mute_state = Arc::new(Mutex::new((0usize, 0u64, None::<String>)));
    let muter = {
        let (stop, state) = (mute_stop.clone(), mute_state.clone());
        spawn_helper("mute-keeper".into(), move || {
            while !stop.load(Ordering::SeqCst) {
                let r = audio::set_process_mute(pid, true);
                {
                    let mut s = state.lock().unwrap();
                    s.0 = s.0.max(r.sessions as usize);
                    s.1 += 1;
                    s.2 = r.error.clone();
                }
                for _ in 0..20 {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }).expect("the mute keeper's thread could not start")
    };

    // ---- the tool's own fatal errors (an access violation, a console close, a main-thread panic):
    // put the game's memory back, unmute, ask the game to close and keep what the run has. The
    // kill-on-close Job stays the last resort. run.json is written now and again at the end.
    let undo = Arc::new(Mutex::new(bench_win::camera::UndoPlan::default()));
    // stops the camera path player (and the readback); the fatal-error handler sets it before
    // putting the sites back, so no frame write follows the restore
    let readback_stop = Arc::new(AtomicBool::new(false));
    let provisional = json!({
        "schema": runfolder::NATIVE_SCHEMA, "run_id": run_dir.file_name().map(|n| n.to_string_lossy().into_owned()),
        "harness": {"version": crate::real::VERSION},
        "process": {"name": ctx.layer_exe.file_name().map(|n| n.to_string_lossy().into_owned()), "pid": pid},
        "layer": {"profile": prof.id, "detection": ctx.detection, "version": layer_version},
        "scenario": ctx.scenario.id, "path": ctx.path.id, "shot_set": defs::shot_set_of(&ctx.path.data).cloned(), "preset": ctx.preset.id, "overrides": ctx.overrides,
        "output": {"root_label": ctx.out_label, "run_folder": run_dir.file_name().map(|n| n.to_string_lossy().into_owned())},
        "warmup_pass": warmup_pass, "warm_then_measure": wtm, "partial": true, "status": "running", "failure": null,
    });
    let _ = std::fs::write(run_dir.join("run.json"), serde_json::to_string_pretty(&provisional).unwrap_or_default());
    bench_win::emergency::install();
    // the crash notes (a panic, a failed allocation) go to this run's folder too, and the
    // allocator's last resort knows which game to ask to close
    // tokens: a run thread that outlives its run (the watchdog answered, a new run started) only
    // ever disarms or clears its own registration (1.0.19)
    let crash_token = bench_win::crashguard::set_run(pid, &run_dir);
    let fatal_token = {
        let (ev, undo, mute_stop, dir, player_stop) = (ev.clone(), undo.clone(), mute_stop.clone(), run_dir.clone(), readback_stop.clone());
        let grace = Duration::from_secs_f64(f(&tmo, "close_graceful_s"));
        let mut meta = provisional.clone();
        bench_win::emergency::arm(move |reason| {
            ev.ev(json!({"event": "tool-fatal", "reason": reason}));
            mute_stop.store(true, Ordering::SeqCst);
            player_stop.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20)); // the player's tick is 2 ms
            let plan = undo.lock().map(|g| g.clone()).unwrap_or_else(|e| e.into_inner().clone());
            if !plan.is_empty() {
                let r = plan.apply();
                ev.ev(json!({"event": "camera-restored", "by": "fatal-error handler", "writes": r.as_ref().ok(), "error": r.err().map(|e| e.to_string())}));
            }
            let um = audio::set_process_mute(pid, false);
            ev.ev(json!({"event": "mute", "by": "fatal-error handler", "unmuted_sessions": um.sessions, "error": um.error}));
            // the game window's minimize box back (bounded: a window thread that does not answer is left)
            let given = bench_win::winguard::put_all_back(Duration::from_secs(1));
            ev.ev(json!({"event": "window-guard-end", "by": "fatal-error handler", "minimize_box_given_back": given}));
            let close = winproc::close_pid_gracefully_with(pid, grace, close_method);
            let mut k = serde_json::to_value(&close).unwrap_or(json!({}));
            k["event"] = json!("kill");
            k["by"] = json!("fatal-error handler");
            ev.ev(k);
            meta["status"] = json!("tool-fatal");
            meta["failure"] = json!(format!("the tool itself failed during the run: {reason}"));
            meta["close"] = serde_json::to_value(&close).unwrap_or(Value::Null);
            let _ = std::fs::write(dir.join("run.json"), serde_json::to_string_pretty(&meta).unwrap_or_default());
        })
    };
    struct Disarm(u64, u64);
    impl Drop for Disarm {
        fn drop(&mut self) {
            if std::thread::panicking() {
                // the run thread panicked: put the game's memory back, unmute and ask the game to
                // close now, before unwinding drops the process (whose kill-on-close Job then
                // stops whatever is left of it); the run thread answers FAILED (see `start`)
                let why = bench_win::crashguard::last_panic().unwrap_or_else(|| "a panic".into());
                bench_win::emergency::run_if(self.0, &format!("panic on the run thread: {why}"));
            }
            bench_win::emergency::disarm_if(self.0);
            bench_win::crashguard::clear_run_if(self.1);
        }
    }
    let _disarm = Disarm(fatal_token, crash_token);

    // ---- the whole-run watchdog (defect 23): when the run stops making progress (a call that
    // never returns), it closes the game if that is still to do, writes run.json, report.json and
    // summary.md from the run folder and answers for the run, so the tool always finishes
    let post_run_s = f(&tmo, "post_run_s").max(5.0);
    let sampler_stop = Arc::new(AtomicBool::new(false));
    // the gates may hold the timeline up to their timeouts once per shot (streaming and the
    // camera-state wait run side by side)
    let gates_cap = if ctx.camera_map.is_some() {
        let stream = if ctx.cfg["camera"]["stream_focus"].as_bool().unwrap_or(true) {
            bench_core::stream::SettleParams::from_config(&ctx.cfg["stream"]).timeout_s
        } else {
            0.0
        };
        shots.len() as f64 * stream.max(ctx.cfg["camera"]["state_wait_s"].as_f64().filter(|x| x.is_finite() && *x > 0.0).unwrap_or(120.0))
    } else {
        0.0
    };
    // "Warm shaders and run": the measured part's own limit, from its start (the warm-up before it has none)
    let measured_cap = pr.timed_s.get() + gates_cap + f(&tmo, "close_graceful_s") + CLOSE_SLACK_S + post_run_s + f(&tmo, "run_slack_s");
    let (wd, run_cap_s) = {
        let run_cap = f(&tmo, "window_s") + nav["title_timeout_s"].as_f64().unwrap_or(240.0) + f(&tmo, "world_entry_s") + f(&tmo, "ready_s")
            + pr.timed_s.get() + f(&tmo, "close_graceful_s") + CLOSE_SLACK_S + post_run_s + f(&tmo, "run_slack_s")
            + if warmup_pass { f(&tmo, "warmup_drain_s") } else { 0.0 }
            // the port's own preload before its window has no limit (the watchdog still ends a call that never returns)
            + ctx.prewarm.as_deref().filter(|p| p.preload_expected(cache_warm_now)).map(|_| PRELOAD_WATCHDOG_S).unwrap_or(0.0)
            + gates_cap;
        let (ev, ctx2, dir, delivery, ctl, live) = (ev.clone(), ctx.clone(), run_dir.clone(), delivery.clone(), ctl.clone(), live.clone());
        let (sstop, mstop, rstop) = (sampler_stop.clone(), mute_stop.clone(), readback_stop.clone());
        let run_cap = if warm_phase { WARMUP_NO_LIMIT_S } else { run_cap };
        (Watchdog::start("the run, from the launch", run_cap, move |step: &str, limit_s: f64| {
            let reason = format!("the tool made no progress for {limit_s:.0} s ({step}); the watchdog ended the run");
            // the run folder is finalised below: the late run thread's events only go into a file
            // that exists (at the top until the move, then in data/), never a new one
            ev.seal();
            ev.ev(json!({"event": "watchdog", "step": step, "limit_s": limit_s, "reason": reason}));
            sstop.store(true, Ordering::SeqCst);
            rstop.store(true, Ordering::SeqCst);
            // stuck before the game was closed: the fatal-error cleanup (camera and clock back,
            // unmute, close request) runs now; once the run has closed the game it is disarmed
            bench_win::emergency::run_if(fatal_token, &reason);
            mstop.store(true, Ordering::SeqCst);
            // the latest run.json (interim, provisional or the fatal-error handler's), marked
            let mut meta: Value = std::fs::read_to_string(dir.join("run.json")).ok().and_then(|t| serde_json::from_str(&t).ok())
                .filter(|v: &Value| v.is_object()).unwrap_or(json!({}));
            meta["partial"] = json!(true);
            meta["status"] = json!("watchdog");
            meta["watchdog"] = json!({"step": step, "limit_s": limit_s});
            if meta["failure"].is_null() {
                meta["failure"] = json!(reason);
            }
            if meta["video"]["status"].as_str().is_some_and(|s| s.starts_with("recording")) {
                meta["video"]["status"] = json!("failed");
                meta["video"]["error"] = json!(format!("the recorder was not stopped: the watchdog ended the run ({step})"));
            }
            let _ = std::fs::write(dir.join("run.json"), serde_json::to_string_pretty(&meta).unwrap_or_default());
            let failure = meta["failure"].as_str().map(String::from).or(Some(reason));
            let mut out = Outcome { run_dir: dir.clone(), failure: failure.clone(), ..Default::default() };
            {
                let l = live.lock().unwrap_or_else(|e| e.into_inner());
                out.commit_peak = l.commit_peak.map(|v| (v * 100.0).round() / 100.0);
                out.ws_peak = l.ws_peak.map(|v| (v * 100.0).round() / 100.0);
            }
            write_report(&ctx2, &dir, &mut out, failure, warmup_pass);
            ev.ev(json!({"event": "watchdog-report", "report": out.report.as_ref().map(|_| "report.json"), "reason": out.reason}));
            let prefix = if warmup_pass { "The warm-up pass failed; the measured run was skipped." } else { "" };
            delivery.deliver(&finish(&ctx2, &ctl, out, prefix));
        }), run_cap)
    };
    let mut overlay_status = if ctx.overlay { "not started" } else { "off" }.to_string();
    let mut overlay_error: Option<String> = None;
    let mut recorder: Option<bench_win::video::Recorder> = None;
    // the game window kept from staying minimized (owner, 2026-12-04: pictures even if minimized):
    // no minimize box for the run, and a minimized window put back behind the others, unactivated
    let mut win_guard: Option<bench_win::winguard::WindowGuard> = None;
    // shot stills (independent of the video): two grabs per measured segment, judged and saved
    // off this thread; the measured segments they belong to, for the image-check events
    let mut stills: Option<bench_win::stills::Stills> = None;
    let mut still_segs: Vec<(String, Option<String>)> = vec![];
    // PortWatch: the full-resolution picture of the game window, taken in the world (kept in memory
    // until the report gives the fps to stamp on it)
    let mut evidence: Option<bench_win::video::FullFrame> = None;
    let mut evidence_error: Option<String> = None;
    let mut evidence_shot: Option<String> = None;
    let mut video_status = if ctx.video { "not started" } else { "off" }.to_string();
    let mut video_error: Option<String> = None;

    let mut sampler: Option<Sampler> = None;
    let mut watch: Option<Watch> = None;
    let mut probe = ShotProbe::new(None, None, 1000.0);
    let mut gate_src: Option<GateSource> = None;
    let mut pin: Option<bench_win::camera::CameraPin> = None;
    let mut title_base: Option<u64> = None;
    let mut readback: Option<std::thread::JoinHandle<Value>> = None;
    let mut ext_tools: Option<ExtTools> = None;
    let mut input_guard: Option<bench_win::inputguard::InputGuard> = None;
    let mut failure: Option<String> = None;
    let (mut t0, mut world_t, mut ready_t): (Option<f64>, Option<f64>, Option<f64>) = (None, None, None);
    let mut ready_info = json!({});
    let mut play_log: Option<PathBuf> = None;
    let mut frames_file: Option<String> = None;
    let manual_file = run_dir.join(START_NOW);
    let manual = || manual_file.exists();
    let cancelled = || ctl.cancel.load(Ordering::SeqCst);
    let mut window_visible = false;
    let mut title_presses: Vec<f64> = vec![];
    // the fallback's presses when no title was seen (bench_core::title::TimedPressCriteria)
    let mut timed_presses: Vec<f64> = vec![];
    let mut title_first_frame: Option<f64> = None;
    // a warm-up pass's record (duration, route, drain wait, compile totals): run.json's warmup_summary
    let warm_sum: std::cell::RefCell<Option<Value>> = std::cell::RefCell::new(None);
    // "Warm shaders and run": its warm-up reached its end (route played, shaders drained), and its
    // record for run.json (warm_then_measure_warmup: its length and the shaders it made)
    let wtm_warm_done = std::cell::Cell::new(false);
    let wtm_info: std::cell::RefCell<Value> = std::cell::RefCell::new(Value::Null);

    let window_opened_t: std::cell::Cell<Option<f64>> = std::cell::Cell::new(None);
    let body = (|| -> Result<(), String> {
        // the collectors from the launch on (loading is measured too: the owner, 2026-12-04), not
        // from the window or the recorder's start (val9: the recorder started 18 s after launch)
        sampler = Some(Sampler::start(&run_dir, pid, &coll, live.clone(), sampler_stop.clone()));
        // window
        // the port's own preload runs before its window (docs/DESIGN.md, "Shader pre-warm"): the
        // wait goes on while it does (no limit: it ends when the preload is done), with its own reason
        let pw_expect = ctx.prewarm.as_deref().filter(|p| p.preload_expected(cache_warm_now));
        let mk_tail = |steps: Vec<bench_core::prewarm::Phase>| {
            let mut t = crate::prewarmrun::Tail::new(run_dir.join("stdout.txt")).with_pipelines(&ctx.cache_dir);
            t.watch.expect = crate::prewarmrun::load_expect(crate::maps::game_exe_sha256(&ctx.game_exe).as_deref(), &prof.id,
                crate::prewarmrun::reusable_shader_files(&ctx.cache_dir, &svc_state), ctx.preload_cap.jobs_applied());
            // the jobs Bench capped the port's preload to (1.0.12); its own plan line replaces it
            t.watch.pipeline_jobs = ctx.preload_cap.jobs_applied();
            // the preload's sub-steps (translating, making pipelines, the library): the bar's
            // shares and the step shown (never "0 s left" while a later one runs)
            t.watch.steps = steps;
            t
        };
        // the port's console is read from the launch on, for every port (owner, 2026-12-05: Bench
        // sat at "waiting for its window", Elapsed frozen, while Arbor-mix's `play` preloaded for
        // 13 minutes: its plan expected no preload, so nothing read the console): a preload's own
        // lines give its progress, any other line is shown as what the port says
        let steps = pw_expect.map(|p| p.spec().steps.clone())
            .unwrap_or_else(|| vec![bench_core::prewarm::Phase::Translate, bench_core::prewarm::Phase::Warm, bench_core::prewarm::Phase::Library]);
        let mut pw_tail = Some(mk_tail(steps));
        // the port's preload or progress windows (`[launch] preload_window_classes`, e.g. Darner's
        // DarnerPreload): never the game window, and while one is up the wait stays in the
        // precompile step (Bench 0.5.23, 2026-12-04 17:41: Darner's preload window was taken as the
        // game window 4.8 s after the launch, the overlay sat on it and the run waited for the title)
        let preload_classes = crate::prewarmrun::preload_window_classes(&launch_spec);
        let mut preload_win_seen = false;
        // a status every second whatever the port does (the launcher's Elapsed, TOTAL TIME LEFT)
        let mut pw_tick = Instant::now() - Duration::from_secs(2);
        let mut pw_shown = false;
        let mut port_ev = PortProgressEvents::default();
        // the window wait's own time: from the launch, or from the end of a preload (None while one runs)
        let mut wait_from: Option<Instant> = Some(Instant::now());
        let mut wd_tick = Instant::now() - Duration::from_secs(10);
        let win = loop {
            if let Some(w) = winproc::game_window_with(pid, ctx.require_visible, &preload_classes) {
                break w;
            }
            if !proc.running() {
                return Err("the process exited before its window appeared".into());
            }
            if cancelled() {
                return Err("cancelled".into());
            }
            let mut held = false;
            if let Some(pwin) = winproc::preload_window(pid, &preload_classes) {
                if !preload_win_seen {
                    preload_win_seen = true;
                    ev.ev(json!({"event": "preload-window", "after_s": ((now() - t_launch) * 1000.0).round() / 1000.0, "info": pwin,
                                 "note": "the port's preload window: not the game window (no overlay, no video); the wait stays in the precompile step"}));
                }
                held = true;
            }
            if let Some(t) = pw_tail.as_mut() {
                let tnow = now();
                for e in t.poll(tnow) {
                    ev.ev(e);
                }
                let quiet = (tnow - t.latest_s.unwrap_or(t_launch)).max(0.0);
                let says = (!t.latest.is_empty()).then(|| t.latest.clone());
                if t.watch.active() {
                    held = true;
                    if pw_tick.elapsed() >= Duration::from_secs(1) {
                        pw_tick = Instant::now();
                        t.poll_pipelines(tnow);
                        pw_shown = true;
                        let prog = t.progress(tnow);
                        pr.clock.borrow_mut().preload_left_s = prog.left_s;
                        if let Some(e) = port_ev.due(tnow, t_launch, Some(&prog), says.as_deref(), quiet) {
                            ev.ev(e);
                        }
                        pr.send(RunPhase::Launching, &format!("Precompiling shaders{warm_label}"), Some("the port's own preload, before the game window".into()),
                            None, None, None, None,
                            st::Status { stage: st::Stage::Launching, wait: Some(countdown::WaitKind::Precompile), wait_so_far_s: Some(prog.elapsed_s),
                                         preload: Some(prog), port_says: says, port_quiet_s: Some(quiet), ..Default::default() });
                    }
                } else if pw_tick.elapsed() >= Duration::from_secs(1) {
                    pw_tick = Instant::now();
                    let detail = if pw_shown {
                        // the preload ended: its time left goes, the window wait starts from here
                        pw_shown = false;
                        pr.clock.borrow_mut().preload_left_s = None;
                        "the preload is done"
                    } else if held {
                        "the port's preload window is up"
                    } else {
                        "in the background, muted"
                    };
                    let limit = f(&tmo, "window_s");
                    let so_far = wait_from.map(|w| w.elapsed().as_secs_f64()).unwrap_or(tnow - t_launch);
                    if let Some(e) = port_ev.due(tnow, t_launch, None, says.as_deref(), quiet) {
                        ev.ev(e);
                    }
                    pr.send(RunPhase::Launching, &format!("Starting the game{warm_label}"), Some(detail.into()), None, None, None,
                        (!held).then_some((limit - so_far).max(0.0)),
                        st::Status { stage: st::Stage::Launching, wait_so_far_s: Some(so_far), wait_limit_s: (!held).then_some(limit),
                                     port_says: says, port_quiet_s: Some(quiet), ..Default::default() });
                }
            }
            // a preload (its lines or its window) has no limit: the window wait starts when it ends
            // (a warm-up pass's capped window_s included), and the whole-run watchdog's limit runs
            // from its end too (a preload no plan expected was not in its limit)
            if held {
                wait_from = None;
                if wd_tick.elapsed() >= Duration::from_secs(5) {
                    wd_tick = Instant::now();
                    wd.step("the port's own preload, before its window", run_cap_s);
                }
            } else if wait_from.is_none() {
                wait_from = Some(Instant::now());
            }
            if wait_from.is_some_and(|w| w.elapsed() > Duration::from_secs_f64(f(&tmo, "window_s"))) {
                return Err(format!("no window within {} s", f(&tmo, "window_s")));
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        window_visible = win.visible;
        // the pre-window phase is over: the processor limit goes (the warm-up route would stutter under it)
        lift_cpu_limit(&proc, &ev, "the game window opened");
        // a preload expected or seen: its record (a console read for nothing else leaves none)
        if let Some(t) = pw_tail.as_mut().filter(|t| pw_expect.is_some() || t.watch.started_s.is_some()) {
            for e in t.poll(now()) {
                ev.ev(e);
            }
            if t.watch.active() {
                ev.ev(t.watch.end("window", now(), ""));
            }
            let mut clock = pr.clock.borrow_mut();
            clock.preload_left_s = None;
            clock.precompile_done();
            if let Some(sec) = t.watch.seconds() {
                clock.preload.observe(sec);
            }
            drop(clock);
            let rec = t.watch.record();
            crate::prewarmrun::remember_totals(crate::maps::game_exe_sha256(&ctx.game_exe).as_deref(), &prof.id, &[&rec]);
            pw_rec.borrow_mut()["preload"] = rec;
        }
        window_opened_t.set(Some(now()));
        ev.ev(json!({"event": "window", "after_s": ((now() - t_launch) * 1000.0).round() / 1000.0, "info": win}));
        let hwnd = winproc::hwnd_of(&win);
        if win.visible {
            winproc::send_to_back(hwnd);
            // the real game window only (never the preload window: `game_window_with` above)
            win_guard = Some(start_window_guard(ctx, win.hwnd, &ev));
        }
        // the game window's video: Windows Graphics Capture of this window only, in the background
        if ctx.video && win.visible {
            match bench_win::video::Recorder::start(win.hwnd, &run_dir, "video.mp4", ctx.video_opt.clone()) {
                Ok(r) => {
                    video_status = "recording".into();
                    ev.ev(json!({"event": "recorder", "status": "recording", "start_epoch": r.start_epoch(), "fps": ctx.video_opt.fps,
                                 "max_width": ctx.video_opt.max_width}));
                    recorder = Some(r);
                }
                Err(e) => {
                    video_status = "failed".into();
                    video_error = Some(e.to_string());
                    ev.ev(json!({"event": "recorder", "status": "failed", "error": e.to_string(), "note": "the run goes on without a video"}));
                    pr.warnings.push(format!("the video recorder could not start, the run goes on without it: {e}"));
                }
            }
        } else if ctx.video {
            video_status = "not started".into();
            video_error = Some("the game window is hidden: Windows Graphics Capture needs a shown window".into());
            ev.ev(json!({"event": "recorder", "status": "not started", "error": video_error}));
        }
        if win.visible && !warmup_pass {
            let st = bench_win::stills::Stills::start(win.hwnd, pid, ctx.video_opt.source, &run_dir);
            // the evidence screenshot: the full-size grab of its shot's still (the shot's middle)
            if ctx.evidence_screenshot {
                st.keep_evidence(defs::evidence_shot(&ctx.path.data).as_deref());
            }
            stills = Some(st);
        }
        // the progress overlay on the game window only: never on a hidden, minimised, tiny, helper or
        // preload window, which would leave it on the desktop (owner, 2026-12-04: it sat over
        // Darner's preload window for the whole preload); the launcher shows the progress then
        let not_picture = winproc::not_the_game_picture(&win, &preload_classes);
        if ctx.overlay && win.visible && not_picture.is_some() {
            overlay_status = "not shown".into();
            overlay_error = not_picture.clone();
            ev.ev(json!({"event": "overlay", "status": "not shown", "why": not_picture, "info": win}));
        } else if ctx.overlay && win.visible {
            match bench_win::overlay::Overlay::start() {
                Ok(o) => {
                    // a stable panel width for the whole run: sized once to its longest lines
                    o.reserve(st::sizing_lines(&pr.shot_names));
                    o.follow(hwnd);
                    pr.overlay_target = Some((win.clone(), std::cell::Cell::new(Instant::now())));
                    o.show(true);
                    pr.overlay = Some(o);
                    overlay_status = "shown".into();
                    ev.ev(json!({"event": "overlay", "status": "shown"}));
                }
                Err(e) => {
                    overlay_status = "failed".into();
                    overlay_error = Some(e.to_string());
                    ev.ev(json!({"event": "overlay", "status": "failed", "error": e.to_string(), "note": "the run goes on without the overlay"}));
                    pr.warnings.push(format!("the overlay could not start, the run goes on without it: {e}"));
                }
            }
        } else if ctx.overlay {
            overlay_status = "not started: the game window is hidden".into();
        }

        if let Some(prefix) = launch_spec["play_log_stdout"].as_str().filter(|p| !p.is_empty()) {
            let deadline = Instant::now() + Duration::from_secs_f64(f(&tmo, "play_log_s"));
            while Instant::now() < deadline && proc.running() {
                let text = std::fs::read(run_dir.join("stdout.txt")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                // the prefix starts the line (VIctory: 'Log: <path>') or follows a banner (MiniVI 714cf5f
                // play.rs: 'MiniVI <version> | Log: <path>')
                if let Some(path) = text.lines().find_map(|l| l.find(prefix).map(|i| &l[i + prefix.len()..])) {
                    play_log = Some(PathBuf::from(path.trim()));
                    break;
                }
                // never a still screen while the port's log path is looked for
                pr.send(RunPhase::Loading, &format!("Loading into the world{warm_label}"), Some("finding the port's log".into()), None, None, None, None,
                    st::Status { stage: st::Stage::TitleWait, wait_so_far_s: Some(now() - t_launch), ..Default::default() });
                std::thread::sleep(Duration::from_millis(200));
            }
            ev.ev(json!({"event": "play-log", "found": play_log.is_some()}));
        }
        if play_log.is_none() && extras.play_log_is_stdout {
            play_log = Some(run_dir.join("stdout.txt"));
            ev.ev(json!({"event": "play-log", "found": true, "source": "stdout.txt (the port logs to stderr)"}));
        }
        let fl_spec = prof.data.get("frame_log").cloned().unwrap_or(json!({}));
        let nav_crit = bench_core::nav::NavCriteria::from_navigation(&nav);
        let crit = nav_crit.stats.clone();
        // ---- what the port took: a `play` front-end lists every switch it runs with on its play
        // log's first line, `--set` ones included. A key file or per-frame log it left out is
        // neither pressed into nor waited on (Arbor-mix's locked releases, arbor-mix-fps.exe and
        // arbor-mix-pw.exe: the profile is compiled in, `--set` and VICTORY_* switches are dropped,
        // so Bench waited 15 minutes for a frames.csv that never came, 2026-12-05)
        let keys_switch = lp.files.keys().find(|k| k.ends_with("_keys_file")).map(|k| k.to_uppercase());
        let frames_switch = (caps["frame_log"] == "csv-header").then(|| fl_spec["switch"].as_str().map(String::from)).flatten();
        let mut keys_dropped = false;
        let mut frames_dropped = false;
        if let Some(pl) = play_log.as_ref() {
            // only switches Bench passed on the command line (`play` lists those; inherited ones it may clear)
            let wanted: Vec<String> = [keys_switch.clone(), frames_switch.clone()].into_iter().flatten()
                .filter(|n| lp.argv.iter().any(|a| a.starts_with(&format!("{n}=")))).collect();
            // the switch line comes first (`play` writes it before printing "Log: "); the start of the log is read
            let head = std::fs::File::open(pl).ok().map(|f| {
                let mut b = vec![];
                let _ = std::io::Read::read_to_end(&mut std::io::Read::take(f, 64 << 10), &mut b);
                String::from_utf8_lossy(&b).into_owned()
            }).unwrap_or_default();
            let first_line = head.lines().find(|l| bench_core::runfolder::is_switch_line(l)).unwrap_or("").to_string();
            if let Some(dropped) = bench_core::runfolder::switches_dropped(&first_line, &wanted).filter(|d| !d.is_empty()) {
                keys_dropped = keys_switch.as_ref().is_some_and(|k| dropped.contains(k));
                frames_dropped = frames_switch.as_ref().is_some_and(|s| dropped.contains(s));
                let stdout = std::fs::read(run_dir.join("stdout.txt")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                let locked = stdout.lines().find(|l| l.contains("a locked build")).map(|l| l.trim().to_string());
                ev.ev(json!({"event": "switches-dropped", "switches": dropped, "locked_build": locked,
                             "note": "the port's play log lists the switches it runs with; these, passed by Bench, are not among them"}));
                let why = if locked.is_some() { "a locked build: it ignores Bench's switches" } else { "its play log does not list them" };
                let mut what = vec![];
                if keys_dropped {
                    what.push("no key file (press A on the title screen yourself)");
                }
                if frames_dropped {
                    what.push("no per-frame log (world entry and readiness from its 5 s stats line)");
                }
                pr.warnings.push(format!("the port dropped {} ({why}): {}", dropped.join(", "), what.join("; ")));
            }
        }
        let mut frames_path = None;
        if caps["frame_log"] == "csv-header" && !frames_dropped {
            if let Some(sw) = fl_spec["switch"].as_str() {
                frames_path = lp.files.get(&sw.to_lowercase()).cloned();
            }
        }
        let cols = &fl_spec["columns"];
        let fcols = framewatch::FrameColumns {
            frame_ms: cols["frame_ms"].as_str().unwrap_or("frame_ms").into(), elapsed_ms: cols["elapsed_ms"].as_str().unwrap_or("elapsed_ms").into(),
            epoch_us: cols["epoch_us"].as_str().map(String::from), draws: cols["draws"].as_str().unwrap_or("draws").into(),
        };
        let summary_kind = vstr(&caps["frame_log_summary"]);
        let use_play = play_log.is_some() && (summary_kind == "stats-line-5s" || summary_kind == "victory-play-log");
        frames_file = frames_path.as_ref().map(|p| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        *pr.now_src.borrow_mut() = Some(NowSource::new(frames_path.as_ref().map(|p| framewatch::FrameTail::new(Path::new(p), fcols.clone())),
            if use_play && frames_path.is_none() { play_log.as_ref().map(|p| framewatch::Tail::new(p)) } else { None }));
        gate_src = Some(GateSource { frames: frames_path.as_ref().map(|p| framewatch::FrameTail::new(Path::new(p), fcols.clone())),
            play: if use_play { play_log.as_ref().map(|p| framewatch::Tail::new(p)) } else { None } });
        watch = Some(Watch {
            frames: frames_path.as_ref().map(|p| framewatch::FrameTail::new(Path::new(p), fcols)),
            play: if use_play { play_log.as_ref().map(|p| framewatch::Tail::new(p)) } else { None },
            nav: bench_core::nav::NavDetectors::new(&nav_crit, frames_path.is_some(), use_play && play_log.is_some()),
            local: Some(log_local),
            hwnd: Some(win.hwnd),
            title_next: 0.0,
        });
        let w = watch.as_mut().unwrap();
        let detectable = w.frames.is_some() || w.play.is_some();
        probe = ShotProbe::new(w.play.clone(), Some(log_local), crit.draws_min);
        if warm_phase {
            let declared = vstr(&caps["shader_compile_log"]) == "stats-line-being-made" && w.play.is_some();
            // what this warm-up is expected to take: this port's earlier warm-ups of this game
            // build and path, else other ports', else the shipped default (bench_core::warmstats)
            let (build, path_id) = warm_key(&ctx.path.data);
            // a pass with shortened waits: the world settle ends within its cap, and the route's
            // skipped part is what shortened passes learned, else what the halved settles alone save
            let (expect, expect_saved) = warm_expectation(ctx, skip);
            let mut est = bench_core::warmprog::WarmEstimator::new(declared).with_expectation(expect);
            // no drain limit: the estimate's own bound (a multiple of the expected length) applies
            est.drain_cap_s = None;
            ev.ev(json!({"event": "warmup-expected", "basis": expect.basis, "runs": expect.runs, "settle_s": expect.settle_s,
                         "after_route_s": expect.after_extra_s, "route_s": pr.timed_s.get(), "route_saved_s": expect_saved,
                         "total_s": expect.total_s(expect.route_len_s(pr.timed_s.get())), "shortened_waits": skip.is_some(),
                         "game_build": build, "path": path_id, "layer": ctx.profile.id}));
            *pr.warm.borrow_mut() = Some(WarmTrack { play: w.play.clone(), local: Some(log_local), est, route: None, draining: false, last_poll: None,
                                        skipped_s: 0.0, expect_saved_s: expect_saved, gates_cut: 0, gate_saved_max_s: 0.0, move_saved_s: 0.0,
                                        plan: None });
        }
        pr.send(RunPhase::Loading, &format!("Loading into the world{warm_label}"), Some("title screen, intro and loading".into()), None, None, None,
            Some(f(&tmo, "world_entry_s")), st::Status { stage: st::Stage::TitleWait, wait_so_far_s: Some(now() - t_launch), ..Default::default() });

        // ---- the title gate, through the key file: wait for the title screen (draws held at its level
        // for title_settle_s), press A, press again when the draws have not left the title's level
        // title_retry_s later (at most title_max_presses). A port with no draw counts: one press a
        // fixed boot_press_after_s after its first frame. Either way, no title seen
        // title_fallback_after_s after the first frame: one A every title_fallback_every_s until the
        // title or the world is seen (bench_core::title::TimedPressCriteria), never a silent wait.
        let key_input = caps["key_file_input"].as_str().map(|s| !s.is_empty()).unwrap_or(false);
        let keys = match (&keys_path, key_input, keys_dropped) {
            (Some(p), true, false) => keyfile::KeyFile::with_format(p, keyfile::KeyFormat::from_profile(launch_spec["keys_file_format"].as_str().unwrap_or(""))).ok(),
            _ => None,
        };
        let boot: Vec<String> = nav["boot_press"].as_array().map(|a| a.iter().map(vstr).collect()).unwrap_or_default();
        // the title-press probe (developer switch): before the first press through the key file
        let mut probe_pending = false;
        if bench_win::pressprobe::enabled() && !boot.is_empty() {
            if keys.is_some() {
                probe_pending = true;
            } else {
                ev.ev(json!({"event": "title-press-probe-failed", "reason": "the port takes no key file from Bench", "held": false}));
                pr.warnings.push(format!("the title-press probe did not run: it holds A through the port's key file, and this port takes none from Bench ({})",
                                         bench_win::pressprobe::TITLE_PRESS_PROBE_FAILED));
            }
        }
        // Bench's own memory press (bench_win::mempress) for a port with no live channel, when the
        // profile enables it and the camera map has a measured entry (none shipped yet)
        let mut mem_press: Option<MemPress> = None;
        if keys.is_none() && !boot.is_empty() {
            match MemPress::plan(prof, cmap.as_ref(), play_log.as_deref(), pid) {
                None => {}
                Some(Ok(m)) => {
                    ev.ev(json!({"event": "title-press-memory-planned", "measured": m.entry.measured, "gate": m.gate.as_ref().map(|g| g.marker().to_string()),
                                 "sites": m.entry.sites.len(), "hold_ms": m.entry.hold_ms,
                                 "note": "Bench presses A by writing the title's pad field once the port takes input; the port's own presses stay the fallback"}));
                    mem_press = Some(m);
                }
                Some(Err(why)) => {
                    ev.ev(json!({"event": "title-press-memory-failed", "reason": why, "presses": 0,
                                 "note": "no memory press; the port's own channel presses"}));
                    pr.warnings.push(format!("Bench's own title press can't be used ({why}): the port's own presses pass the title screen ({})",
                                             bench_win::mempress::MEMORY_PRESS_FAILED));
                }
            }
        }
        if keys.is_none() && !boot.is_empty() && self_title_press(prof).is_some() {
            // the port presses A itself (larp: the timed pad script Bench wrote before the launch;
            // Bench's memory press, when planned, goes first); nothing is shown about it (no
            // warning, no "press A yourself": nobody has to press anything, owner 2026-12-06)
            let how = self_title_press(prof).unwrap_or_default();
            ev.ev(json!({"event": "title-press-port", "how": how, "note": "the port's own automation presses A; Bench waits for the world"}));
        } else if keys.is_none() && !boot.is_empty() && mem_press.is_none() {
            // nothing can press A for this port: say so plainly until the world is reached
            let why = if keys_dropped {
                "the port ignores Bench's key file"
            } else if !key_input {
                "this port takes no key file"
            } else {
                "the key file could not be made"
            };
            ev.ev(json!({"event": "title-press-unavailable", "why": why, "note": "the title screen is left to the user"}));
            *pr.press_note.borrow_mut() = Some(press_a_text(why));
        }
        if let (Some(k), false) = (&keys, boot.is_empty()) {
            let deadline = Instant::now() + Duration::from_secs_f64(f(&tmo, "world_entry_s"));
            // 1.0.25: the title wait's limit is passed only when the port also stopped adding to its
            // shader cache (as for the world wait below)
            let (title_wait_began, mut title_progress) = (now(), CacheProgress::new(&ctx.cache_dir, CACHE_PROGRESS_EVERY));
            let mut title_extended = false;
            // a port that never writes its per-frame log (dropped switch, crashed writer): the
            // title wait goes on from here after frame_log_grace_s, never a silent wait to the timeout
            let grace = nav["frame_log_grace_s"].as_f64().unwrap_or(60.0);
            let first_wait = Instant::now();
            loop {
                w.poll();
                let first = if w.frames.is_some() { w.first_seen().is_some() } else { true };
                if first {
                    break;
                }
                if first_wait.elapsed().as_secs_f64() >= grace {
                    let waited = (first_wait.elapsed().as_secs_f64() * 10.0).round() / 10.0;
                    ev.ev(json!({"event": "frame-log-missing", "waited_s": waited, "file": frames_file,
                                 "note": "no row in the port's per-frame log; the title wait goes on from now"}));
                    pr.warnings.push(format!("the port wrote no per-frame log ({}) within {waited:.0} s of its window: the title wait went on without it",
                        frames_file.clone().unwrap_or_default()));
                    break;
                }
                // 1.0.16: a process that ended is said so (its exit code and phase, below), never
                // "no frame before the timeout" (run of 2026-12-05 11:46: ended from outside 12 s in)
                if !proc.running() {
                    return Err("the process exited before its first frame".into());
                }
                if cancelled() {
                    return Err("cancelled".into());
                }
                if Instant::now() > deadline {
                    return Err("no frame from the port before the world-entry timeout".into());
                }
                // the title wait's time so far goes on while the first frame is awaited
                pr.send(RunPhase::Loading, &format!("Loading into the world{warm_label}"), Some("waiting for the port's first frame".into()), None, None, None,
                    Some((deadline - Instant::now()).as_secs_f64()), st::Status { stage: st::Stage::TitleWait, wait_so_far_s: Some(now() - t_launch), ..Default::default() });
                std::thread::sleep(Duration::from_millis(100));
            }
            let first_frame = w.first_seen().unwrap_or_else(now);
            title_first_frame = Some(first_frame);
            // 1.0.15: a build that takes the key file only through a lower-case variable (Arbor-mix's
            // locked releases, `[launch] keys_taken_log`): every press waits for its play log to show
            // the file taken, at most KEYS_TAKEN_GRACE_S from the first one; never seen, the title is
            // left to the user (KEY_FILE_NOT_TAKEN, a warning: the run goes on and stays valid)
            let kt = KeysTaken::new(keys_taken_marker(prof), play_log.clone());
            // true once the key file is known not taken: no more presses
            let keys_news = |pr: &mut Progress<'_>| -> bool {
                match kt.news() {
                    Some(KeysTakenState::Taken) => {
                        ev.ev(json!({"event": "key-file-taken", "line": kt.marker, "log": kt.log,
                                     "note": "the port's play log shows it opened Bench's key file"}));
                        false
                    }
                    Some(KeysTakenState::NotTaken) => {
                        let why = kt.why();
                        ev.ev(json!({"event": "key-file-not-taken", "reason": why, "waited_s": KEYS_TAKEN_GRACE_S, "log": kt.log,
                                     "note": "no press is sent into a key file the port does not read; the title screen is left to the user"}));
                        pr.warnings.push(format!("the port did not take Bench's key file ({why}): press A on the title screen yourself ({KEY_FILE_NOT_TAKEN})"));
                        *pr.press_note.borrow_mut() = Some(press_a_text(&format!("the port did not take its key file: {why}")));
                        true
                    }
                    _ => kt.not_taken(),
                }
            };
            let press = |why: String, presses: &mut Vec<f64>, detected: Option<f64>| {
                let t = now();
                // held while the port's log has not shown the key file taken (see `kt`)
                if !kt.ready(t) {
                    return;
                }
                match k.press_a() {
                    Ok(line) => {
                        presses.push(t);
                        ev.ev(json!({"event": "key", "key": "Enter", "line": line.trim(), "why": why, "press": presses.len(),
                                     "after_first_frame_s": ((t - first_frame) * 1000.0).round() / 1000.0,
                                     "after_title_detected_s": detected.map(|d| ((t - d) * 1000.0).round() / 1000.0)}));
                    }
                    Err(e) => {
                        ev.ev(json!({"event": "key-failed", "error": e.to_string()}));
                    }
                }
            };
            use bench_core::title::{Action, TimedAction};
            let timed_crit = nav_crit.timed.clone();
            let mut timed_exhausted = false;
            // one timed-press step (both paths below): true while presses may still come
            let mut timed_step = |w: &mut Watch, t: f64, title_presses: &Vec<f64>, timed_presses: &mut Vec<f64>, pr: &mut Progress<'_>| -> bool {
                let last = title_presses.last().copied().into_iter().chain(timed_presses.last().copied()).fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.max(b))));
                let world_drawn = w.nav.newest_draws_any().is_some_and(|d| d >= crit.draws_min);
                match timed_crit.next(t, first_frame, timed_presses, last, &w.nav.title, world_drawn) {
                    TimedAction::Press => {
                        // held until the port's log shows the key file taken (no warning meanwhile)
                        if !kt.ready(t) {
                            return !kt.not_taken();
                        }
                        if timed_presses.is_empty() {
                            ev.ev(json!({"event": "title-timed-presses", "after_first_frame_s": ((t - first_frame) * 10.0).round() / 10.0,
                                         "every_s": timed_crit.every_s, "max": timed_crit.max_presses,
                                         "note": "no title screen seen in the port's draw counts: one A every few seconds until the title or the world is seen"}));
                            pr.warnings.push(format!("no title screen seen in the port's draw counts after {:.0} s: Bench pressed A every {:.0} s instead",
                                timed_crit.after_s, timed_crit.every_s));
                        }
                        let n = timed_presses.len() + 1;
                        press(format!("timed press {n} of at most {} (no title screen seen)", timed_crit.max_presses), timed_presses, None);
                        true
                    }
                    TimedAction::Exhausted => {
                        if !timed_exhausted {
                            timed_exhausted = true;
                            ev.ev(json!({"event": "title-timed-presses-exhausted", "presses": timed_presses.len(),
                                         "note": "no title or world after every timed press; the title screen is left to the user"}));
                            *pr.press_note.borrow_mut() = Some(format!("Press A on the title screen yourself: Bench's {} presses were not taken", timed_presses.len()));
                        }
                        false
                    }
                    TimedAction::Done => false,
                    TimedAction::Wait => timed_crit.every_s > 0.0,
                }
            };
            let draws_known = w.nav.frames_has_draws || w.play.is_some();
            if probe_pending && !draws_known {
                probe_pending = false;
                ev.ev(json!({"event": "title-press-probe-failed", "reason": "the port shows no draw counts, so the title screen is not seen", "held": false}));
                pr.warnings.push(format!("the title-press probe did not run: this port shows no draw counts, so Bench can't see the title screen ({})",
                                         bench_win::pressprobe::TITLE_PRESS_PROBE_FAILED));
            }
            if !draws_known {
                std::thread::sleep(Duration::from_secs_f64(f(&nav, "boot_press_after_s")));
                // a key file the port may not take: the boot press waits for its play log (bounded)
                while !kt.ready(now()) && !kt.not_taken() && proc.running() && !cancelled() {
                    std::thread::sleep(Duration::from_millis(100));
                }
                let keys_refused = keys_news(&mut pr);
                if !keys_refused {
                    press("boot press (no draw counts from this port: one A a fixed time after the first frame)".into(), &mut title_presses, None);
                }
                // then the timed presses, until the window title shows the world or they run out;
                // with no draw count anywhere (not even the window title) none is sent: it could land
                // in the world, so the user is told instead
                loop {
                    w.poll();
                    if manual() || keys_refused || keys_news(&mut pr) {
                        break;
                    }
                    if now() - first_frame >= timed_crit.after_s && w.nav.newest_draws_any().is_none() {
                        ev.ev(json!({"event": "title-press-unavailable", "why": "no draw count from the port or its window title",
                                     "note": "one boot press only; the title screen is left to the user"}));
                        *pr.press_note.borrow_mut() = Some("If the game is still on the title screen, press A yourself: this port shows Bench no draw counts".into());
                        break;
                    }
                    if !timed_step(w, now(), &title_presses, &mut timed_presses, &mut pr) {
                        break;
                    }
                    if !proc.running() {
                        return Err("the process exited before the title screen was passed".into());
                    }
                    if cancelled() {
                        return Err("cancelled".into());
                    }
                    if Instant::now() > deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            } else {
                let mut detected_logged = false;
                loop {
                    w.poll();
                    if manual() || w.source().and_then(|s| s.0).is_some() {
                        break;
                    }
                    // the key file known not taken (KEY_FILE_NOT_TAKEN): the user presses; the
                    // world wait below goes on as for a port with no key file
                    if keys_news(&mut pr) {
                        break;
                    }
                    let t = now();
                    if let (false, Some(d)) = (detected_logged, w.nav.title.detected_t) {
                        detected_logged = true;
                        let r = |x: Option<f64>| x.map(|x| ((x - first_frame) * 1000.0).round() / 1000.0);
                        ev.ev(json!({"event": "title_detected", "t": d, "after_first_frame_s": r(Some(d)), "first_drawn_after_first_frame_s": r(w.nav.title.first_drawn_t),
                                     "title_draws": w.nav.title.title_draws}));
                    }
                    let timed_left = timed_step(w, t, &title_presses, &mut timed_presses, &mut pr);
                    match w.nav.title.next(t, first_frame, &title_presses) {
                        Action::Wait => {}
                        // the title-press probe first, once the port takes its key file; its hold
                        // counts as a press (the gate presses again only if the title stays up)
                        Action::Press if probe_pending && kt.ready(t) => {
                            probe_pending = false;
                            if let Some(h) = title_press_probe(prof, cmap.as_ref(), pid, play_log.as_deref(), &run_dir, &ctx.layer_exe, &layer_sha, k, w, &ev,
                                                               &mut pr.warnings, &cancelled, &|| proc.running()) {
                                title_presses.push(h);
                            }
                        }
                        Action::Press => {
                            let n = title_presses.len() + 1;
                            press(format!("title screen press {n} of at most {}", w.nav.title.crit.max_presses), &mut title_presses, w.nav.title.detected_t);
                        }
                        Action::Exhausted => {
                            ev.ev(json!({"event": "title-presses-exhausted", "presses": title_presses.len(),
                                         "note": "still on the title screen; waiting for the world without pressing again"}));
                            pr.warnings.push(format!("the title screen did not react to {} presses", title_presses.len()));
                            *pr.press_note.borrow_mut() = Some(format!("Press A on the title screen yourself: it did not react to Bench's {} presses", title_presses.len()));
                            break;
                        }
                        Action::Passed => {
                            ev.ev(json!({"event": "title-passed", "t": w.nav.title.left_t, "passed_by": w.nav.title.passed_by(&title_presses),
                                         "draws": w.nav.title.left_draws}));
                            break;
                        }
                        // timed presses under way: they go on until they run out or the world is seen
                        Action::NotReached if timed_left && !timed_presses.is_empty() => {}
                        Action::NotReached if !timed_presses.is_empty() => {
                            // the timed presses ran out (or the world is drawn): the world wait decides
                            ev.ev(json!({"event": "title-not-reached", "timed_presses": timed_presses.len(),
                                         "note": "no title screen seen; the world wait goes on (its own timeout) after the timed presses"}));
                            break;
                        }
                        Action::NotReached => {
                            return Err(format!("TITLE_NOT_REACHED: no title screen within {} s of the port's first frame (draws never held at a 1 s median of {} or more, or a maximum of {} with a median of {}, for {} s)",
                                w.nav.title.crit.timeout_s, w.nav.title.crit.draws_min, w.nav.title.crit.peak_min, w.nav.title.crit.peak_median_min,
                                w.nav.title.crit.settle_s));
                        }
                    }
                    if !proc.running() {
                        return Err("the process exited before the title screen was passed".into());
                    }
                    if cancelled() {
                        return Err("cancelled".into());
                    }
                    title_progress.poll();
                    let (limit, elapsed) = (f(&tmo, "world_entry_s"), now() - title_wait_began);
                    match world_wait_verdict(false, elapsed, limit, title_progress.since_progress(), WORLD_NO_PROGRESS_S) {
                        WorldWait::Fail => return Err(world_not_reached(limit, elapsed, &title_progress)),
                        WorldWait::Extended if !title_extended => {
                            title_extended = true;
                            ev.ev(json!({"event": "world-wait-extended", "stage": "title", "limit_s": limit, "waited_s": (elapsed * 10.0).round() / 10.0,
                                         "cache_files": title_progress.files(), "new_files": title_progress.new_files(), "no_progress_s": WORLD_NO_PROGRESS_S}));
                            pr.warnings.push(format!("the port was still building shaders at its title screen after Bench's {limit:.0} s limit: Bench waited on \
                                                      while its shader cache kept growing"));
                        }
                        _ => {}
                    }
                    if title_extended {
                        wd.step("waiting at the title screen while the port builds shaders", run_cap_s);
                    }
                    let what = if w.nav.title.detected_t.is_some() { "On the title screen" } else { "Waiting for the title screen" };
                    let on_title = w.nav.title.detected_t.is_some();
                    pr.send(RunPhase::Loading, &format!("{what}{warm_label}"), Some(format!("{} press(es) sent", title_presses.len() + timed_presses.len())), None, None, None,
                        Some((first_frame + w.nav.title.crit.timeout_s - t).max(0.0)),
                        st::Status { stage: if on_title { st::Stage::Title } else { st::Stage::TitleWait }, wait_so_far_s: Some((t - first_frame).max(0.0)),
                            wait_limit_s: Some(w.nav.title.crit.timeout_s), title_presses: title_presses.len() as u32,
                            title_max_presses: w.nav.title.crit.max_presses as u32, ..Default::default() });
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }

        // ---- in the world, then ready (quiet); a start.now file starts at once
        ready_info = json!({"criteria": crit.describe()});
        if detectable {
            ev.ev(json!({"event": "waiting", "note": format!("waiting for the world (create {START_NOW} in the run folder to start now)")}));
            // 1.0.25: past world_entry_s the wait goes on while the port adds to its shader cache;
            // it fails only after the limit and WORLD_NO_PROGRESS_S without a change
            let mut cache_progress = CacheProgress::new(&ctx.cache_dir, CACHE_PROGRESS_EVERY);
            let mut extended_at: Option<f64> = None;
            let mut wd_tick_world = Instant::now();
            // no draw count from the port's logs: the window title's, else a fixed wait, never a
            // silent wait to the timeout (bench_core::nav::WorldFallback)
            let wait_began = now();
            let mut fallback = bench_core::nav::WorldFallback::Wait;
            let hit = loop {
                w.poll();
                if w.nav.latest_draws().is_none_or(|d| d < crit.draws_min) || w.nav.latest_making().is_some_and(|n| n > 0) {
                    probe.before_world(recorder.as_ref(), now()); // defect 30: loading pictures
                }
                if manual() {
                    break Some((now(), true));
                }
                if let Some((Some(wt), _, _, _)) = w.source() {
                    break Some((wt, false));
                }
                if let Some(mp) = mem_press.as_mut().filter(|m| !m.done) {
                    // Bench's own title press: when the title gate asks for one and the port takes input
                    let t = now();
                    let first = *title_first_frame.get_or_insert(w.first_seen().unwrap_or(wait_began));
                    use bench_core::title::Action;
                    match w.nav.title.next(t, first, &title_presses) {
                        Action::Wait => {}
                        Action::Press => 'press: {
                            // the port still holds its input (larp: making the title's pipelines): wait
                            if !mp.gate_open() {
                                break 'press;
                            }
                            if !mp.gate_told {
                                mp.gate_told = true;
                                ev.ev(json!({"event": "title-input-open", "line": mp.gate.as_ref().map(|g| g.marker().to_string()),
                                             "after_first_frame_s": ((t - first) * 10.0).round() / 10.0}));
                            }
                            if mp.press.is_none() {
                                let regex = prof.data["camera"]["base_log_regex"].as_str().unwrap_or("").to_string();
                                let resolved = cmap.as_ref().ok_or_else(|| "no camera map".to_string())
                                    .and_then(|m| image_base(m, mp.pid, play_log.as_deref(), &regex, &ev, &cancelled))
                                    .and_then(|base| bench_win::mempress::TitlePress::resolve(&mp.entry, mp.pid, base, mp.preferred).map_err(|e| e.to_string()));
                                match resolved {
                                    Ok(p) => mp.press = Some(p),
                                    Err(why) => {
                                        mp.done = true;
                                        ev.ev(json!({"event": "title-press-memory-failed", "reason": why, "presses": title_presses.len(),
                                                     "note": "nothing was written; the port's own channel presses"}));
                                        pr.warnings.push(format!("Bench's own title press failed ({why}): the port's own presses pass the title screen ({})",
                                                                 bench_win::mempress::MEMORY_PRESS_FAILED));
                                    }
                                }
                            }
                            if let Some(p) = mp.press.as_mut() {
                                let stop = AtomicBool::new(cancelled());
                                match p.press(&stop) {
                                    Ok(r) => {
                                        title_presses.push(t);
                                        ev.ev(json!({"event": "key", "key": "A", "channel": "memory", "press": title_presses.len(),
                                                     "why": format!("title screen press {} of at most {} (Bench's own, in the title's memory)", title_presses.len(), w.nav.title.crit.max_presses),
                                                     "addr": format!("{:#x}", r.addr), "writes": r.writes, "held_reads": r.held_reads, "reads": r.reads,
                                                     "sites": r.sites, "held_ms": r.held_ms,
                                                     "after_first_frame_s": ((t - first) * 1000.0).round() / 1000.0,
                                                     "after_title_detected_s": w.nav.title.detected_t.map(|d| ((t - d) * 1000.0).round() / 1000.0)}));
                                    }
                                    Err(e) if e == "cancelled" => mp.done = true,
                                    Err(why) => {
                                        mp.done = true;
                                        mp.press = None;
                                        ev.ev(json!({"event": "title-press-memory-failed", "reason": why, "presses": title_presses.len(),
                                                     "note": "nothing stays written (unless the reason says otherwise); the port's own channel presses"}));
                                        pr.warnings.push(format!("Bench's own title press failed ({why}): the port's own presses pass the title screen ({})",
                                                                 bench_win::mempress::MEMORY_PRESS_FAILED));
                                    }
                                }
                            }
                        }
                        Action::Passed => {
                            mp.done = true;
                            let by = w.nav.title.passed_by(&title_presses);
                            let channel = match by {
                                Some("tool press") => "Bench's memory press",
                                Some("world first") => "no press needed",
                                _ => "the port's own presses (or the user's)",
                            };
                            ev.ev(json!({"event": "title-passed", "t": w.nav.title.left_t, "passed_by": by, "channel": channel, "draws": w.nav.title.left_draws}));
                        }
                        Action::Exhausted => {
                            mp.done = true;
                            ev.ev(json!({"event": "title-presses-exhausted", "presses": title_presses.len(), "channel": "memory",
                                         "note": "still on the title screen after Bench's memory presses; the port's own presses go on"}));
                        }
                        Action::NotReached => {
                            mp.done = true;
                            ev.ev(json!({"event": "title-press-memory-unused", "note": "no title screen seen in the draw counts; the port's own presses go on"}));
                        }
                    }
                }
                let fb = w.nav.world_fallback(&nav_crit, now() - wait_began);
                if fb != fallback && fb != bench_core::nav::WorldFallback::Wait {
                    let waited = ((now() - wait_began) * 10.0).round() / 10.0;
                    let watched = match (w.frames.is_some(), w.play.is_some()) {
                        (true, true) => "the per-frame log and the stats line",
                        (true, false) => "the per-frame log",
                        _ => "the stats line",
                    };
                    match fb {
                        bench_core::nav::WorldFallback::WindowTitle => {
                            w.nav.use_window_title();
                            ev.ev(json!({"event": "world-source-fallback", "source": bench_core::nav::WINDOW_TITLE, "waited_s": waited, "watched": watched,
                                         "note": "no draw count from the port's log; world entry and readiness are judged by the draw counts in the game window's title"}));
                            pr.warnings.push(format!("no draw count from the port's log ({watched}) after {waited:.0} s: world entry and readiness came from the game window's title (the port's log format may have changed)"));
                        }
                        bench_core::nav::WorldFallback::Missing => {
                            ev.ev(json!({"event": "world-signal-missing", "waited_s": waited, "watched": watched, "fixed_wait_s": nav_crit.fixed_wait_s,
                                         "note": "no draw count from the port's log or the game window's title; the timeline starts after the fixed wait unless one appears"}));
                        }
                        bench_core::nav::WorldFallback::FixedWait => {
                            pr.warnings.push(format!("no draw count from the port's log ({watched}) or the game window's title: the timeline started after a fixed wait of {waited:.0} s (the port's log format may have changed)"));
                            ev.ev(json!({"event": "world-signal-missing", "waited_s": waited, "watched": watched, "fixed_wait_s": nav_crit.fixed_wait_s, "starting": true}));
                            break None;
                        }
                        bench_core::nav::WorldFallback::Wait => {}
                    }
                    fallback = fb;
                }
                if !proc.running() {
                    return Err("the world was not reached (the process exited)".into());
                }
                if cancelled() {
                    return Err("cancelled".into());
                }
                let limit = f(&tmo, "world_entry_s");
                let elapsed = now() - wait_began;
                cache_progress.poll();
                match world_wait_verdict(cancelled(), elapsed, limit, cache_progress.since_progress(), WORLD_NO_PROGRESS_S) {
                    WorldWait::Cancelled => return Err("cancelled".into()),
                    WorldWait::Fail => {
                        if extended_at.is_some() {
                            ev.ev(json!({"event": "world-wait-ended", "waited_s": (elapsed * 10.0).round() / 10.0, "cache_files": cache_progress.files(),
                                         "no_progress_s": cache_progress.since_progress().map(|s| s.round())}));
                        }
                        return Err(world_not_reached(limit, elapsed, &cache_progress));
                    }
                    WorldWait::Extended => {
                        if extended_at.is_none() {
                            extended_at = Some(elapsed);
                            ev.ev(json!({"event": "world-wait-extended", "limit_s": limit, "waited_s": (elapsed * 10.0).round() / 10.0,
                                         "cache_files": cache_progress.files(), "new_files": cache_progress.new_files(), "no_progress_s": WORLD_NO_PROGRESS_S,
                                         "note": "the wait's limit is passed but the port still adds to its shader cache: Bench keeps waiting while it does \
                                                  (it gives up after this long with no change; Stop ends the run at once)"}));
                        }
                        // the whole-run watchdog's limit runs from the end of this wait (as after a preload)
                        if wd_tick_world.elapsed() >= Duration::from_secs(5) {
                            wd_tick_world = Instant::now();
                            wd.step("waiting for the world while the port builds shaders", run_cap_s);
                        }
                        pr.send(RunPhase::Loading, &format!("Waiting for the world: the port is still building shaders{warm_label}"),
                            Some(format!("{} new files in its shader cache, {:.0} min so far", cache_progress.new_files(), elapsed / 60.0)), None, None, None, None,
                            st::Status { stage: st::Stage::WaitingWorld, wait_so_far_s: Some(elapsed), wait_limit_s: None, ..Default::default() });
                    }
                    WorldWait::Wait => {
                        pr.send(RunPhase::Loading, &format!("Loading into the world{warm_label}"), Some("title screen, intro and loading".into()), None, None, None,
                            Some((limit - elapsed).max(0.0)),
                            st::Status { stage: st::Stage::WaitingWorld, wait_so_far_s: Some(elapsed), wait_limit_s: Some(limit), ..Default::default() });
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            // 1.0.25: a wait that went past its limit while the port built shaders: a warning, never a verdict
            if let Some(at) = extended_at {
                let took = now() - wait_began;
                ev.ev(json!({"event": "world-wait-ended", "waited_s": (took * 10.0).round() / 10.0, "extended_at_s": (at * 10.0).round() / 10.0,
                             "cache_files": cache_progress.files(), "new_files": cache_progress.new_files()}));
                pr.warnings.push(format!("the port took {:.0} min before its world, building shaders ({} new files in its shader cache): Bench waited \
                                          past its {:.0} s limit while the files kept coming", took / 60.0, cache_progress.new_files(), f(&tmo, "world_entry_s")));
            }
            match hit {
                Some((t, true)) => {
                    world_t = Some(t);
                    ready_t = Some(t);
                    ready_info["method"] = json!("manual");
                    ready_info["source"] = json!("manual start.now");
                    ev.ev(json!({"event": "ready", "t": t, "method": "manual", "source": "manual start.now", "note": format!("{START_NOW} found before world entry was detected")}));
                }
                Some((wt, false)) => {
                    world_t = Some(wt);
                    let src_name = w.source().map(|s| s.2).unwrap_or("");
                    ready_info["world_source"] = json!(src_name);
                    ev.ev(json!({"event": "first_3d_frame", "t": wt, "detected_at": now(), "source": format!("{src_name} draws")}));
                    // learn this run's loading (launch to the title screen, then to the world) for the next estimate
                    if let Some(td) = w.nav.title.detected_t.filter(|td| *td >= t_launch && wt >= *td) {
                        let mut ls = bench_core::loadstats::LoadStats::load(&ctx.load_stats);
                        ls.add(bench_core::loadstats::LoadRecord { at: wt, layer: ctx.profile.id.clone(), title_s: td - t_launch, world_s: wt - td });
                        let saved = ls.save(&ctx.load_stats);
                        ev.ev(json!({"event": "load-learned", "title_s": td - t_launch, "world_s": wt - td, "saved": saved.is_ok(), "error": saved.err().map(|e| e.to_string())}));
                    }
                    if let Some(w) = pr.warm.borrow_mut().as_mut() {
                        w.est.start(wt);
                    }
                    let deadline = Instant::now() + Duration::from_secs_f64(f(&tmo, "ready_s"));
                    let phase = if warm_phase { RunPhase::Warmup } else { RunPhase::Settling };
                    // a warm-up pass: the settle ends at its cap even when the gate has not (the scene
                    // settled earlier ends it earlier, as ever); a measured pass has no cap
                    let world_cap_at = skip.and_then(|c| c.world_cap()).map(|c| (Instant::now() + Duration::from_secs_f64(c), c));
                    let mut world_capped: Option<f64> = None;
                    // a warm-up pass: the settle also ends once the world is drawn and no pipeline has
                    // been made for a moment (bench_core::warmskip::world_quiet)
                    let world_detected = now();
                    let mut world_quiet_end: Option<f64> = None;
                    let rt = loop {
                        w.poll();
                        if w.nav.latest_draws().is_none_or(|d| d < crit.draws_min) || w.nav.latest_making().is_some_and(|n| n > 0) {
                            probe.before_world(recorder.as_ref(), now());
                        }
                        if let Some((_, Some(rt), _, _)) = w.source() {
                            break (rt, false);
                        }
                        if let Some((_, cap)) = world_cap_at.filter(|(at, _)| Instant::now() >= *at) {
                            world_capped = Some(cap);
                            break (now(), false);
                        }
                        if let Some(c) = skip.filter(|c| c.world_quiet_s > 0.0) {
                            let a = pr.warm.borrow().as_ref().map(|w| w.est.activity());
                            let drawn = w.nav.latest_draws().is_some_and(|d| d >= crit.draws_min);
                            if drawn && a.is_some_and(|a| bench_core::warmskip::world_quiet(&c, &a, world_detected, now())) {
                                world_quiet_end = Some(now() - world_detected);
                                break (now(), false);
                            }
                        }
                        if manual() {
                            break (now(), true);
                        }
                        if !proc.running() {
                            return Err("the scene did not settle (the process exited)".into());
                        }
                        if cancelled() {
                            return Err("cancelled".into());
                        }
                        if Instant::now() > deadline {
                            let lw = w.source().and_then(|s| s.3.last_wait.clone()).map(|l| format!(" ({l})")).unwrap_or_default();
                            return Err(format!("the scene did not settle within {} s after world entry{lw}", f(&tmo, "ready_s")));
                        }
                        let left = (deadline - Instant::now()).as_secs_f64();
                        let limit = f(&tmo, "ready_s");
                        pr.send(phase, if warm_phase { "Warming up shaders" } else { "Waiting for the scene to settle" },
                            Some("no pipelines being made, frame time stable".into()), None, None, None, Some(left),
                            st::Status { stage: st::Stage::Settling, wait_so_far_s: Some(limit - left), wait_limit_s: Some(limit), ..Default::default() });
                        std::thread::sleep(Duration::from_millis(100));
                    };
                    ready_t = Some(rt.0);
                    let (det, ready_src) = w.source().map(|s| (s.3, s.2)).unwrap();
                    let method = if rt.1 { "manual" } else if world_capped.is_some() { "warmup-capped" } else if world_quiet_end.is_some() { "warmup-quiet" } else { "automatic" };
                    let src_name = if rt.1 { "manual start.now" } else { ready_src };
                    if let Some(cap) = world_capped {
                        // the learned settle is what the cap saves, about
                        let learned = pr.warm.borrow().as_ref().map(|w| w.est.expect.settle_s);
                        ev.ev(json!({"event": "warmup-settle-capped", "cap_s": cap, "waited_s": rt.0 - wt, "note": "the scene had not settled by the gate; the warm-up pass goes on (owner, 2026-12-04: reduce the settling time)",
                                     "expected_settle_s": learned}));
                    }
                    if let Some(after) = world_quiet_end {
                        ev.ev(json!({"event": "warmup-settle-quiet", "after_detection_s": after, "waited_s": rt.0 - wt,
                                     "quiet_s": skip.map(|c| c.world_quiet_s), "world_stable_s": nav_crit.stats.stable_s,
                                     "reason": "the world was drawn and no shader was being made or newly made", "signal": pr.warm.borrow().as_ref().map(|w| w.est.source.name())}));
                    }
                    ready_info["method"] = json!(method);
                    ready_info["source"] = json!(src_name);
                    ready_info["checks"] = det.checks();
                    ready_info["resets"] = json!(det.resets);
                    ev.ev(json!({"event": "ready", "t": rt.0, "method": method, "source": src_name, "checks": det.checks(), "criteria": crit.describe()}));
                }
                None => {
                    // world_fallback: no draw count from anywhere, as a port with no ready signal
                    let t = now();
                    world_t = Some(t);
                    ready_t = Some(t);
                    ready_info["method"] = json!("fixed-wait");
                    ready_info["source"] = Value::Null;
                    ev.ev(json!({"event": "world-assumed", "t": t, "after_s": t - t_launch}));
                    ev.ev(json!({"event": "ready", "t": t, "method": "fixed-wait"}));
                }
            }
        } else {
            let wait = f(&nav, "no_detection_wait_s");
            ev.ev(json!({"event": "waiting", "note": format!("no ready signal from this port: fixed wait of {wait} s or {START_NOW}")}));
            let deadline = Instant::now() + Duration::from_secs_f64(wait);
            while Instant::now() < deadline && !manual() && proc.running() && !cancelled() {
                let left = (deadline - Instant::now()).as_secs_f64();
                pr.send(RunPhase::Loading, &format!("Loading into the world{warm_label}"), Some("no ready signal from this port: a fixed wait".into()), None, None, None, Some(left),
                    st::Status { stage: st::Stage::WaitingWorld, wait_so_far_s: Some(wait - left), wait_limit_s: Some(wait), ..Default::default() });
                std::thread::sleep(Duration::from_millis(200));
            }
            if !proc.running() {
                return Err("the process exited while waiting for the world".into());
            }
            let t = now();
            world_t = Some(t);
            ready_t = Some(t);
            let method = if manual() { "manual" } else { "fixed-wait" };
            ready_info["method"] = json!(method);
            ready_info["source"] = Value::Null;
            ev.ev(json!({"event": "world-assumed", "t": t, "after_s": t - t_launch}));
            ev.ev(json!({"event": "ready", "t": t, "method": method}));
        }

        if let Some(w) = pr.warm.borrow_mut().as_mut() {
            // the warm-up's route: from ready, the pin offset and the timeline
            w.est.start(world_t.unwrap_or(ready_t.unwrap()));
            w.est.ready(ready_t.unwrap());
            w.route = Some((ready_t.unwrap(), pr.timed_s.get()));
        }

        // ---- the path: the fixed timeline
        let pin_off = ctx.path.data["timing"]["world_entry_to_pin_s"].as_f64().unwrap_or(0.0);
        // 1.0.26: the path's pin offset is a fixed wait after the world is ready. A ready the
        // detector saw (the world drawn and settled: "automatic", "warmup-quiet") is already the
        // signal that wait stood in for, so it is not waited again (3 s at every run's camera
        // setup); a fixed-wait, manual or capped ready keeps it
        let ready_detected = matches!(ready_info["method"].as_str(), Some("automatic" | "warmup-quiet"));
        let pin_wait = if ready_detected { 0.0 } else { pin_off };
        let t_pin = ready_t.unwrap() + pin_wait;
        // ---- the camera setup (pin, focus, clock, time of day, the external tools): TOTAL TIME
        // LEFT keeps counting through it (the pin's signature scans took 58 s in int1's run
        // 20261204-093709, with nothing sent meanwhile)
        let t_cam = now();
        let cam_phase = if warm_phase { RunPhase::Warmup } else { RunPhase::Settling };
        let cam_label = if warm_phase { "Warming up shaders" } else { "Setting up the camera" };
        pr.send(cam_phase, cam_label, Some("pinning the camera at the first shot".into()), None, None, None, None, camera_setup_status(t_cam));
        sleep_until(t_pin, &proc, &cancelled).map_err(|_| stop_reason(cancelled(), "the process exited before the path started"))?;
        let mut timeline = defs::plan(&ctx.path.data);
        // ---- the camera plan: the map's pose bytes, the path's derived poses, and (opt-in,
        // `[scout] enabled = true`, never in a warm-up pass) the scouting survey after the fixed timeline
        let fixed_len = timeline.last().map(|s| s.end).unwrap_or(0.0);
        let scout_on = ctx.cfg["scout"]["enabled"].as_bool().unwrap_or(false) && cmap.is_some() && !warmup_pass;
        let (scout_entries, scout_poses, scout_interp) = if scout_on {
            campath::scout_survey(&campath::ScoutParams::from_config(&ctx.cfg["scout"]), fixed_len)
        } else {
            (vec![], vec![], Default::default())
        };
        timeline.extend(scout_entries.iter().cloned());
        let map_poses: std::collections::BTreeMap<String, Vec<u8>> = cmap.as_ref().map(|m| m.poses.iter()
            .filter_map(|(k, h)| bench_win::camera::parse_hex_bytes(h).ok().map(|b| (k.clone(), b))).collect()).unwrap_or_default();
        let (frames, pose_problems) = campath::resolve_poses(&ctx.path.data["poses"], &map_poses, &scout_poses);
        if !pose_problems.is_empty() && cmap.is_some() {
            ev.ev(json!({"event": "camera-poses", "problems": pose_problems}));
        }
        let path_segs = ctx.path.data["segments"].as_array().cloned().unwrap_or_default();
        let cam_plan = campath::CameraPlan::build(&timeline, |id| scout_interp.get(id).cloned()
            .or_else(|| path_segs.iter().find(|s| s["id"] == json!(id)).and_then(|s| s["interpolation"].as_str()).map(String::from))
            .unwrap_or_else(|| "linear".into()), &frames);
        let poses = |name: &str| frames.get(name).map(|f| f.to_vec());
        // (always a map here: a run without one is refused before the launch)
        if cmap.is_some() {
            // ---- the camera pin: established and verified by reading it back before t0, or nothing
            // is measured (the run stops, CAMERA_NOT_PINNED)
            let first = timeline.first().map(|s| s.pose.clone()).unwrap_or_default();
            // the signature scans' places from earlier runs of the same game and layer builds
            let mut scan = bench_win::camera::Scan::default();
            let mut had_cache = false;
            let (game_exe, scan_dir, t_scan) = (ctx.game_exe.clone(), ctx.scan_cache.clone(), now());
            // Stop ends the camera setup early (1.0.19: it waited for a scan of up to a minute):
            // checked between the image-base retries, between the signature scans and before the
            // pin, so a cancelled setup has written nothing into the port's memory
            let pin_stop = Arc::new(AtomicBool::new(cancelled()));
            scan.stop = Some(pin_stop.clone());
            // on a scoped thread: this one keeps the status (and TOTAL TIME LEFT) moving meanwhile
            let pinned = pumped(&pr, cam_phase, cam_label, &|| camera_setup_status(t_cam), &cancelled, &pin_stop,
                || -> Result<(bench_win::camera::CameraPin, Vec<(String, bench_win::camera::SiteState)>, f32), String> {
                let stopped = || pin_stop.load(Ordering::SeqCst);
                if stopped() {
                    return Err("cancelled".into());
                }
                let m = cmap.as_ref().ok_or("no camera map")?;
                if game_sha.is_none() {
                    game_sha = bench_win::clues::sha256_file(&game_exe);
                }
                if let Some(key) = bench_win::camera::SigCache::key(game_sha.as_deref().unwrap_or(""), &layer_sha) {
                    scan.cache = Some(bench_win::camera::SigCache::load(&scan_dir, &key));
                    had_cache = true;
                }
                let regex = prof.data["camera"]["base_log_regex"].as_str().unwrap_or("").to_string();
                // the title image, found in the process by the map's own bytes (any port); the
                // layer's log line is a cross-check
                let base = image_base(m, pid, play_log.as_deref(), &regex, &ev, &stopped)?;
                title_base = Some(base);
                let resolved = bench_win::camera::CameraPin::resolve_with(m, pid, Some(base), &mut scan);
                if let Some(c) = scan.cache.as_mut() {
                    let _ = c.save(&scan_dir);
                }
                if stopped() {
                    // nothing pinned yet: the resolved pin (if any) is dropped without a write
                    return Err("cancelled".into());
                }
                let mut p = resolved.map_err(|e| format!("the camera map does not match the game: {e}"))?;
                let pose = poses(&first);
                let states = p.pin(pose.as_deref()).map_err(|e| format!("the pin was refused: {e}"))?;
                let dev = p.verify(pose.as_deref(), PIN_SETTLE).map_err(|e| format!("the pin did not hold when read back: {e}"))?;
                Ok((p, states, dev))
            });
            // how long the pin took and whether the scan cache placed the signatures
            let scan_json = json!({"cache": scan.report.cache_word(had_cache), "pin_s": now() - t_scan,
                                   "from_cache": scan.report.from_cache, "stale": scan.report.stale, "scanned": scan.report.scanned,
                                   "whole_process": scan.report.whole_process, "scan_s": scan.report.scan_s});
            match pinned {
                Ok((p, states, dev)) => {
                    ev.ev(json!({"event": "camera-pin", "pinned": true, "verified": true, "pose": first, "readback_dev": dev,
                                 "sites": states.iter().map(|s| format!("{}: {:?}", s.0, s.1)).collect::<Vec<_>>(), "scan": scan_json}));
                    *undo.lock().unwrap_or_else(|e| e.into_inner()) = p.undo_plan();
                    pin = Some(p);
                    pr.pinned.set(true);
                }
                Err(why) if why == "cancelled" || cancelled() => {
                    // Stop during the camera setup: the run's cancelled path, not CAMERA_NOT_PINNED
                    ev.ev(json!({"event": "camera-pin", "pinned": false, "pose": first, "reason": "cancelled", "detail": why, "scan": scan_json}));
                    return Err("cancelled".into());
                }
                Err(why) => {
                    // the CameraPin (if any) was dropped: its sites are put back
                    ev.ev(json!({"event": "camera-pin", "pinned": false, "pose": first, "reason": why, "scan": scan_json}));
                    return Err(format!("{CAMERA_NOT_PINNED}: {why}"));
                }
            }
        }
        // ---- the streaming focus (docs/DESIGN.md, "Streaming focus"): the title streams, LODs and
        // populates the world around a focus position (by default the player). Pointed at the
        // pinned camera, the world is complete wherever the camera is; restored with the pin.
        pr.send(cam_phase, cam_label, Some("pointing the streaming focus at the camera".into()), None, None, None, None, camera_setup_status(t_cam));
        let stream_params = bench_core::stream::SettleParams::from_config(&ctx.cfg["stream"]);
        let focus_wanted = ctx.cfg["camera"]["stream_focus"].as_bool().unwrap_or(true);
        let mut focus_world: Option<[f32; 3]> = None;
        if let Some(p) = pin.as_mut() {
            let first_frame = timeline.first().and_then(|s| poses(&s.pose));
            let res: Result<[f32; 3], String> = if !focus_wanted {
                Err("turned off ([camera] stream_focus = false)".into())
            } else if p.focus.is_none() {
                Err(p.focus_error.clone().unwrap_or_else(|| "no focus".into()))
            } else {
                let frame = first_frame.or_else(|| p.mem.read(p.frame_addr, p.frame_size).ok()).unwrap_or_default();
                match p.focus_world(&frame) {
                    Some(w) => p.set_focus(w).map(|_| w).map_err(|e| format!("the focus could not be written: {e}")),
                    None => Err("the first pose has no frame bytes".into()),
                }
            };
            match res {
                Ok(w) => {
                    focus_world = Some(w);
                    ev.ev(json!({"event": "stream-focus", "set": true, "world": w,
                                 "type_addr": p.focus.as_ref().map(|f| format!("{:#x}", f.type_addr))}));
                    *undo.lock().unwrap_or_else(|e| e.into_inner()) = p.undo_plan();
                }
                Err(reason) => {
                    ev.ev(json!({"event": "stream-focus", "set": false, "reason": reason}));
                }
            }
            // ---- the rest of the camera's state (docs/DESIGN.md, "Camera state"): held values
            // written now and kept, watches read every 250 ms with the pin check; restored with the pin
            if !p.state.is_empty() || !p.state_errors.is_empty() {
                let unwritten = p.apply_state();
                ev.ev(json!({"event": "camera-state-setup",
                             "entries": p.state.iter().map(|e| json!({"name": e.m.name, "mode": e.m.mode, "flag": e.m.flag, "wait": e.m.wait})).collect::<Vec<_>>(),
                             "not_found": p.state_errors, "not_written": unwritten}));
                *undo.lock().unwrap_or_else(|e| e.into_inner()) = p.undo_plan();
            }
        }
        // the gates TOTAL TIME LEFT counts: none without a focus (the path loop gates only with one)
        pr.clock.borrow_mut().gates = if focus_world.is_some() && gate_src.is_some() {
            planned_gates(&timeline, &cam_plan, cmap.as_ref(), stream_params.min_move_m)
        } else {
            vec![false; timeline.len()]
        };
        pr.send(cam_phase, cam_label, Some("pausing the clock and setting the time of day".into()), None, None, None, None, camera_setup_status(t_cam));
        // ---- clock pin: the title's time-of-day pause flag (same camera map), held for the whole
        // path; restored with the camera (and by CameraPin's Drop on any other exit path).
        let tod_req = bench_core::report::time_of_day_request(&ctx.path.data);
        let clock_wanted = (ctx.path.data["requires"].as_array().map(|a| a.iter().any(|v| v == "clock_pin")).unwrap_or(false)
            && ctx.path.data["clock"]["pin_time_of_day"].as_bool().unwrap_or(false)) || tod_req.is_some();
        if clock_wanted {
            let reason = bench_win::camera::clock_unavailable_reason(cmap.as_ref(), prof.has("clock_pin"), pin.is_some());
            let outcome = match (reason, pin.as_mut()) {
                (None, Some(p)) => p.pause_clock().map(|before| (before, p.clock().1)).map_err(|e| format!("the clock flag could not be written: {e}")),
                (Some(r), _) => Err(r),
                (None, None) => Err("the camera was not pinned, so the clock was not either".into()),
            };
            match outcome {
                Ok((before, hms)) => {
                    *pr.time_of_day.borrow_mut() = Some(hms.as_deref().map(|h| format!("{h} held")).unwrap_or_else(|| "held".into()));
                    ev.ev(json!({"event": "clock-pin", "pinned": true, "flag_before": before, "hms": hms}));
                }
                Err(reason) => {
                    if tod_req.is_none() {
                        pr.warnings.push(format!("Game clock not paused: {reason} (report flag CLOCK_NOT_PINNED)."));
                    }
                    ev.ev(json!({"event": "clock-pin", "pinned": false, "reason": reason}));
                }
            }
        }
        // ---- time of day (and weather): set straight, after the pause, then read back
        let mut run_tod_set = false;
        if let Some((req, wreq)) = &tod_req {
            let paused = pin.as_ref().map(|p| p.clock_before.is_some()).unwrap_or(false);
            let unmapped = bench_win::camera::clock_unavailable_reason(cmap.as_ref(), prof.has("clock_pin"), pin.is_some())
                .or_else(|| cmap.as_ref().and_then(|m| m.clock.as_ref()).and_then(|c| c.hms_va.as_ref()).is_none()
                    .then(|| "no map: the camera map has no clock.hms_va to write the time to".to_string()));
            let res: Result<String, String> = match (unmapped, pin.as_mut()) {
                (Some(r), _) => Err(format!("no map: {r}")),
                (None, None) => Err("no map: the camera was not pinned".into()),
                (None, Some(_)) if !paused => Err("the clock could not be paused, so the time was not set".into()),
                (None, Some(p)) => bench_win::camera::parse_time_of_day(req).map_err(|e| e.to_string())
                    .and_then(|(h, m, s)| p.set_time_of_day(h, m, s).map_err(|e| {
                        let e = e.to_string();
                        if e.contains("readback mismatch") { e } else { format!("write failed: {e}") }
                    })),
            };
            run_tod_set = res.is_ok();
            match &res {
                Ok(obs) => {
                    *pr.time_of_day.borrow_mut() = Some(format!("{req} held"));
                    ev.ev(json!({"event": "time-of-day", "requested": req, "set": true, "observed": obs}))
                }
                Err(reason) => {
                    // recorded only: no warning (the owner, 2026-12-04)
                    ev.ev(json!({"event": "time-of-day", "requested": req, "set": false, "reason": reason,
                                 "observed": pin.as_ref().and_then(|p| p.clock().1)}))
                }
            };
            if let Some(w) = wreq {
                let wres: Result<String, String> = match pin.as_mut() {
                    Some(p) if cmap.as_ref().map(|m| m.weather.is_some()).unwrap_or(false) => p.set_weather(w).map_err(|e| e.to_string()),
                    _ => Err("no map: the camera map has no weather section".into()),
                };
                match &wres {
                    Ok(obs) => ev.ev(json!({"event": "weather", "requested": w, "set": true, "observed": obs})),
                    Err(reason) => {
                        ev.ev(json!({"event": "weather", "requested": w, "set": false, "reason": reason,
                                     "observed": pin.as_ref().and_then(|p| p.weather())}))
                    }
                };
            }
        }
        // the user's own PresentMon / nvidia-smi for the measured window (when installed; "Warm
        // shaders and run": at its measured part's start)
        if !wtm {
            pr.send(cam_phase, cam_label, Some("starting the frame-time tools".into()), None, None, None, None, camera_setup_status(t_cam));
            // a port that logs no frames gets its frame times from the game's presents (the tool's own capture)
            let layer_frames = caps["frame_log"].as_str().is_some_and(|s| !s.is_empty());
            ext_tools = Some(ExtTools::start(&coll, &ctx.presentmon_path, pid, &run_dir, !layer_frames));
            if let Some(x) = ext_tools.as_ref() {
                ev.ev(json!({"event": "frame-tools-start", "when": "camera setup", "seconds": x.start_s}));
            }
            // the per-shot fps from the game's presents while Bench captures them
            if let (Some(ns), Some(c)) = (pr.now_src.borrow_mut().as_mut(), ext_tools.as_ref().and_then(|x| x.etw.as_ref())) {
                ns.presents = Some(c.live());
            }
        } else {
            // 1.0.26: "Warm shaders and run" starts the frame-time tools at its measured pass; the
            // event layouts their start checks are read now, while the warm-up runs (once per process)
            let _ = std::thread::Builder::new().name("etw-layouts".into()).spawn(|| { let _ = bench_win::etw::check_layouts_once(); });
        }
        let tz = now();
        // how long the camera setup took (beyond the pin offset it waited): the next pass expects it
        LEARNED.lock().unwrap_or_else(|e| e.into_inner()).camera_s = Some((tz - t_cam - pin_wait).max(0.0));
        // the path's clock: the streaming gate holds it while the world streams in at a far pose.
        // "Warm shaders and run": one clock for both parts; holding it at 0 after the warm-up takes
        // the camera back to the route's start, and releasing it starts the measured part
        let tlc = Arc::new(bench_win::camera::TimelineClock::new(tz));
        if wtm {
            // the warm-up's route: no t0 marker (the report's t0 is the measured part's), its
            // segments recorded as warmup-* events, not markers
            ev.ev(json!({"event": "warm-then-measure", "phase": "warm-up route start", "warm_then_measure": true, "t": tz,
                         "note": "Warm shaders and run: the warm-up route (not measured), then the measured pass in this same game process"}));
        } else {
            t0 = Some(tz);
            if !warmup_pass {
                to_normal_priority(&proc, &ev, "measured pass start");
            }
            ev.marker(json!({"event": "t0", "t": tz, "source": if pin.is_some() { "camera pin" } else if detectable { "world entry plus the path's pin offset" } else { "fixed wait" }}));
            input_guard = Some(start_input_guard(ctx, pid, &ev, &live));
        }
        if pin.is_some() {
            // the path player on its own process handle: holds written at their segment's start,
            // moves at write_hz, the readback sampled into camera-hold.csv (4 Hz holds, 10 Hz moves)
            // a second handle on the resolved pin (resolving the map again after pinning would miss
            // signatures that cover patched sites)
            let handle = pin.as_ref().map(|p| p.player_handle());
            let stop = readback_stop.clone();
            let csv = run_dir.join("camera-hold.csv");
            let plan = cam_plan.clone();
            let opts = bench_win::camera::PlayerOptions { write_hz: ctx.cfg["camera"]["path_write_hz"].as_f64().unwrap_or(500.0).clamp(50.0, 2000.0),
                focus: focus_world.is_some(), ..Default::default() };
            let tl = tlc.clone();
            readback = spawn_helper("camera-path".into(), move || {
                let Some(Ok(rp)) = handle else { return json!({"samples": 0, "error": "no process handle for the path player"}) };
                let Ok(f) = std::fs::File::create(&csv) else { return json!({"samples": 0}) };
                let mut f = std::io::BufWriter::new(f);
                bench_win::camera::play_path_on(&rp, &plan, &tl, &now, &stop, &mut f, opts)
            }).ok();
            if scout_on {
                let cands: Vec<Value> = scout_entries.iter().map(|e| {
                    let derive = |n: &str| scout_poses.iter().find(|p| p.0 == n).map(|p| p.1["derive"].clone()).unwrap_or(Value::Null);
                    json!({"id": e.id, "kind": e.kind, "planned_start": tz + e.start, "planned_end": tz + e.end,
                           "derive": if e.kind == "hold" { derive(&e.pose) } else { Value::Null },
                           "keyframes": e.keyframes.as_ref().and_then(|k| k.as_array()).map(|ks| ks.iter().map(|k| json!({"t_s": k["t_s"],
                               "derive": derive(k["pose"].as_str().unwrap_or(""))})).collect::<Vec<_>>()),
                           "frame": frames.get(&e.pose).map(campath::describe)})
                }).collect();
                let doc = json!({"schema": "gtavi-bench/scout/1", "base_pose": ctx.cfg["scout"]["base_pose"].as_str().unwrap_or("kitchen"),
                                 "note": "candidate poses held after the fixed timeline; pick stills from the run's video at planned_start + 2 s",
                                 "t0": tz, "candidates": cands});
                let _ = std::fs::write(run_dir.join("scout.json"), serde_json::to_string_pretty(&doc).unwrap_or_default());
                ev.ev(json!({"event": "scout", "candidates": scout_entries.len(), "seconds": scout_entries.last().map(|e| e.end - fixed_len)}));
            }
        }
        let n_measured = shots.len().max(1) as f64;
        let _ = n_measured;
        let fixed_end = timeline.last().map(|s| s.end).unwrap_or(0.0);
        // the warm-up's route as planned and at its quiet pace (the skip rules): its progress
        // follows the route's position, its time left the route still to play (owner, 2026-12-04:
        // "why have it stuck at 33% when we're going through shots rapidly")
        if let Some(w) = pr.warm.borrow_mut().as_mut() {
            let quiet = |e: &defs::TimelineEntry| {
                let len = (e.end - e.start).max(0.0);
                match skip {
                    Some(c) => bench_core::warmskip::quiet_len_s(&c, &e.role, e.measured, e.kind == "move" || e.keyframes.is_some(), len),
                    None => len,
                }
            };
            w.plan = Some(bench_core::warmprog::RoutePlan::new(pr.timed_s.get() - fixed_end, timeline.iter().map(|e| (e.start, e.end, quiet(e))).collect()));
        }
        let shot_ids: Vec<String> = shots.iter().map(|s| vstr(&s["id"])).collect();
        // a shot's own FOV (`fov_deg`) replaces the map's FOV entry for its segments; the others
        // use the map's (docs/DESIGN.md, "Camera state")
        let shot_fov = |id: Option<&str>| -> Option<f32> {
            let id = id?;
            shots.iter().find(|sh| vstr(&sh["id"]) == id).and_then(|sh| sh["fov_deg"].as_f64()).map(|v| v as f32)
        };
        let mut fov_now: Option<f32> = None;
        // the shot stills come from the stills worker, never from the video (it may be off)
        let shot_title = |id: &str| shots.iter().find(|s| vstr(&s["id"]) == id).and_then(|s| s["title"].as_str().map(String::from))
            .unwrap_or_else(|| id.to_string());
        if let Some(p) = pin.as_ref() {
            // the clock, time of day and weather are set by now: the fatal-error handler's copy
            *undo.lock().unwrap_or_else(|e| e.into_inner()) = p.undo_plan();
        }
        if let Some(o) = &pr.overlay {
            o.show(!ctx.overlay_hide || !window_visible);
        }
        let pin_lost = |seg: &defs::TimelineEntry, why: String| -> String {
            ev.ev(json!({"event": "camera-pin-lost", "segment": seg.id, "shot": seg.shot, "measured": seg.measured, "reason": why}));
            format!("{CAMERA_NOT_PINNED}: the camera pin was lost during segment {}: {why}", seg.id)
        };
        let fault_unpin = ctx.fault.as_deref() == Some(FAULT_UNPIN_MID_RUN);
        // the camera-state flags raised at the latest check (re-recorded at each segment start, so
        // a flag raised before a segment and still up counts in it)
        let state_up: std::cell::RefCell<Vec<bench_win::camera::StateHit>> = Default::default();
        let state_event = |h: &bench_win::camera::StateHit, seg: Option<&str>| {
            ev.ev(json!({"event": "camera-state", "name": h.name, "flag": h.flag, "severity": h.severity, "detail": h.detail, "segment": seg}));
        };
        let pin_check = || -> Option<String> {
            let p = pin.as_ref()?;
            if fault_unpin && now() - tz > 1.0 {
                // test only: the title takes its camera back (the sites' original bytes)
                for s in &p.sites {
                    let _ = p.mem.write(s.addr, &s.original, true);
                }
            }
            if !p.state.is_empty() {
                let hits = p.check_state();
                for h in hits.iter().filter(|h| h.onset) {
                    state_event(h, None);
                }
                *state_up.borrow_mut() = hits;
            }
            p.lost()
        };
        // 0.6.0: each segment's time of day: its shot's own `time_of_day` (a transition takes the next
        // shot's), else the path's run clock. Set at the start of the segment, so a shot's settle is its
        // pre-roll and its measured window keeps one time.
        let path_tod = tod_req.as_ref().map(|t| t.0.clone());
        let shot_tod = |id: &str| shots.iter().find(|s| vstr(&s["id"]) == id).and_then(|s| s["time_of_day"].as_str().map(String::from));
        let seg_tods: Vec<Option<String>> = timeline.iter().enumerate().map(|(i, e)| {
            let shot = e.shot.clone().or_else(|| timeline[i + 1..].iter().find_map(|x| x.shot.clone()));
            shot.as_deref().and_then(shot_tod).or_else(|| path_tod.clone())
        }).collect();
        let mut cur_tod = path_tod.clone().filter(|_| run_tod_set);
        // the passes over the route: one; "Warm shaders and run": the warm-up, then the measured
        // pass, in this game process (owner, 2026-12-04)
        let passes: Vec<bool> = if wtm { vec![true, false] } else { vec![warmup_pass] };
        for pass_warm in passes {
        // the warm-up part of "Warm shaders and run": nothing in it is measured or reported
        let wtm_warm = wtm && pass_warm;
        if wtm && !pass_warm {
            // ---- "Warm shaders and run", the measured part: the camera is back at the route's
            // first pose (the timeline was held at 0 when the warm-up ended); the measured pass
            // keeps its normal settles and measured lengths
            *pr.warm.borrow_mut() = None;
            pr.warmup.set(false);
            // 1.0.26 (owner, 2026-12-06: "no need to setup the camera again"): nothing of the camera
            // setup is done again. The pin, the title's image base, the camera-state entries, the
            // streaming focus, the clock pin and the time of day stay as the warm-up set them (the
            // first segment's pose, FOV, time of day and stream gate come with the segment, as for
            // any shot); only the frame-time tools, the input guard and the priority start here.
            // The screen said "Setting up the camera" for up to 26 s meanwhile (larp, 2026-12-06).
            let t_m = now();
            pr.send(RunPhase::Settling, "Starting the measured pass", Some("back at the route's start; starting the frame-time tools".into()), None, None, None, None,
                measured_start_status(t_m));
            let layer_frames = caps["frame_log"].as_str().is_some_and(|s| !s.is_empty());
            ext_tools = Some(ExtTools::start(&coll, &ctx.presentmon_path, pid, &run_dir, !layer_frames));
            ev.ev(json!({"event": "measured-pass-setup", "seconds": now() - t_m,
                         "frame_tools_s": ext_tools.as_ref().map(|x| x.start_s.clone()),
                         "reused": {"camera_pin": pin.is_some(), "title_image": title_base.map(|b| format!("{b:#x}")),
                                    "camera_state_entries": pin.as_ref().map(|p| p.state.len()).unwrap_or(0),
                                    "streaming_focus": focus_world.is_some(),
                                    "clock_pin": pin.as_ref().is_some_and(|p| p.clock_before.is_some()),
                                    "time_of_day": cur_tod.clone()},
                         "started": ["frame-time tools", "input guard", "normal priority"],
                         "note": "after the warm-up in the same game process: the camera setup is not done again"}));
            // the per-shot fps from the game's presents while Bench captures them
            if let (Some(ns), Some(c)) = (pr.now_src.borrow_mut().as_mut(), ext_tools.as_ref().and_then(|x| x.etw.as_ref())) {
                ns.presents = Some(c.live());
            }
            wd.step("the measured pass, after the warm-up in the same process", measured_cap);
            to_normal_priority(&proc, &ev, "measured pass start, after the warm-up in the same process");
            tlc.release(now());
            let tz_m = tlc.wall(0.0);
            t0 = Some(tz_m);
            ev.marker(json!({"event": "t0", "t": tz_m, "source": "camera pin: the measured pass, after the warm-up in the same game process (Warm shaders and run)"}));
            ev.ev(json!({"event": "warm-then-measure", "phase": "measured pass start", "warm_then_measure": true, "t": tz_m}));
            input_guard = Some(start_input_guard(ctx, pid, &ev, &live));
            if let Some(o) = &pr.overlay {
                o.show(!ctx.overlay_hide || !window_visible);
            }
        }
        // the warm-up's shortcuts apply to its route only
        let seg_skip = skip.filter(|_| pass_warm);
        // an event of the warm-up part of "Warm shaders and run" is named warmup-*: the report reads
        // the measured pass's own (stream-gate, shot-fov, camera-path, ...)
        let evn = |name: &str| if wtm_warm { format!("warmup-{name}") } else { name.to_string() };
        for (si, seg) in timeline.iter().enumerate() {
            if wtm_warm && seg.start >= fixed_len - 1e-9 && si > 0 {
                break; // no scouting in the warm-up
            }
            // TOTAL TIME LEFT: this segment's gate is still ahead
            pr.clock.borrow_mut().gates_from = si;
            if let Err(lost) = wait_with_progress(tlc.wall(seg.start), &proc, &cancelled, &pr, tz + tlc.offset(), fixed_end, seg, &shot_ids, &timeline, pass_warm, &pin_check) {
                return Err(match lost {
                    Some(why) => pin_lost(seg, why),
                    None if cancelled() => "cancelled".into(),
                    None => format!("the process exited before segment {}", seg.id),
                });
            }
            // the segment's time of day (a shot's own, path 0.6.0): set once per change, inside the
            // streaming gate's hold when the segment is gated (its 0.4 s readback then overlaps the wait),
            // else just before the segment starts
            let set_tod = |cur_tod: &mut Option<String>| {
                let Some(want) = seg_tods[si].as_ref().filter(|w| cur_tod.as_ref() != Some(*w)) else { return };
                let res: Result<String, String> = match pin.as_ref() {
                    None => Err("no map: the camera was not pinned".into()),
                    Some(_) if !run_tod_set => Err("the run's own time of day was not set, so a shot's cannot be".into()),
                    Some(p) => bench_win::camera::parse_time_of_day(want).map_err(|e| e.to_string())
                        .and_then(|(h, m, s)| p.retime(h, m, s).map_err(|e| e.to_string())),
                };
                match &res {
                    Ok(obs) => {
                        *pr.time_of_day.borrow_mut() = Some(format!("{want} held"));
                        ev.ev(json!({"event": evn("shot-time-of-day"), "segment": seg.id, "shot": seg.shot, "requested": want, "set": true, "observed": obs}));
                    }
                    Err(reason) => {
                        ev.ev(json!({"event": evn("shot-time-of-day"), "segment": seg.id, "shot": seg.shot, "requested": want, "set": false, "reason": reason,
                                     "observed": pin.as_ref().and_then(|p| p.clock().1)}));
                    }
                }
                // one attempt per change: a failure is recorded, not retried every segment
                *cur_tod = Some(want.clone());
            };
            // ---- the shot's FOV, before the gates (a wider view streams more)
            let fov_want = shot_fov(seg.shot.as_deref());
            if let Some(p) = pin.as_ref().filter(|_| fov_want != fov_now) {
                match p.set_fov(fov_want) {
                    Ok(n) => {
                        fov_now = fov_want;
                        ev.ev(json!({"event": evn("shot-fov"), "segment": seg.id, "shot": seg.shot, "fov_deg": fov_want, "set": true, "entries": n}));
                    }
                    Err(reason) => {
                        ev.ev(json!({"event": evn("shot-fov"), "segment": seg.id, "shot": seg.shot, "fov_deg": fov_want, "set": false, "reason": reason}));
                    }
                }
            }
            // ---- the gates: a far jump of the camera (and so of the focus) holds the timeline at
            // this segment's first pose until the world has streamed in around it (the seconds it
            // took are a loading metric); a measured segment also waits while a camera-state watch
            // with `wait` is raised (the idle camera not yet on, say). docs/DESIGN.md, "Streaming
            // focus" and "Camera state".
            let seg_plan = cam_plan.segs.iter().find(|p| p.id == seg.id && p.start == seg.start).map(|p| &p.plan);
            let seg_world = |at_end: bool| -> Option<[f32; 3]> {
                let f = match seg_plan? {
                    campath::SegPlan::Hold(Some(f)) => *f,
                    campath::SegPlan::Move(m) => m.at(if at_end { seg.end - seg.start } else { 0.0 }),
                    _ => return None,
                };
                pin.as_ref()?.focus_world(&f)
            };
            let state_waits = || -> Vec<String> {
                state_up.borrow().iter().filter(|h| h.wait).map(|h| format!("{} ({}: {})", h.flag, h.name, h.detail)).collect()
            };
            let jump = match (focus_world, seg_world(false)) {
                (Some(fw), Some(w)) if gate_src.is_some() && bench_core::stream::distance(fw, w) >= stream_params.min_move_m => Some((bench_core::stream::distance(fw, w), w)),
                _ => None,
            };
            if seg.measured && pin.as_ref().is_some_and(|p| p.state.iter().any(|e| e.m.wait)) {
                if let Some(why) = pin_check() {
                    return Err(pin_lost(seg, why));
                }
            }
            let state_wait = seg.measured && !state_waits().is_empty();
            // TOTAL TIME LEFT: this segment's gate is now (or not at all), the later ones are ahead
            pr.clock.borrow_mut().gates_from = si + 1;
            if jump.is_some() || state_wait {
                tlc.hold(seg.start + 0.001);
                // drop what the logs wrote before the move (rows carry the time they are read)
                if let Some(gs) = gate_src.as_mut() {
                    gs.poll(&mut bench_core::stream::SettleDetector::new(stream_params, f64::INFINITY));
                }
                let t_move = now();
                let mut det = bench_core::stream::SettleDetector::new(stream_params, t_move);
                // a warm-up pass: a gate before a still shot also ends once nothing has been made for
                // a while some seconds after the jump (bench_core::warmskip::gate_may_end); a gate
                // before a moving shot keeps the gate's own rule
                let gate_warm = seg_skip.filter(|c| c.gate_quiet_s > 0.0 && jump.is_some()).filter(|_| {
                    timeline.iter().skip(si).find(|e| e.role == "measure")
                        .is_some_and(|e| e.shot == seg.shot && !(e.kind == "move" || e.keyframes.is_some()))
                });
                let mut gate_cut: Option<f64> = None;
                // with a per-frame log, a window without frames is a stalled game, never "settled"
                det.expect_frame_log(gate_src.as_ref().is_some_and(|g| g.frames.is_some()));
                if let Some((moved, w)) = jump {
                    ev.ev(json!({"event": evn("stream-gate"), "phase": "start", "segment": seg.id, "shot": seg.shot, "moved_m": moved, "world": w}));
                }
                if state_wait {
                    ev.ev(json!({"event": evn("state-gate"), "phase": "start", "segment": seg.id, "shot": seg.shot, "waiting_on": state_waits()}));
                }
                // the segment's time of day is set inside the hold, so its 0.4 s readback overlaps the
                // streaming wait (and the world streams in under the shot's own light)
                set_tod(&mut cur_tod);
                let shot = seg.shot.as_ref().and_then(|s| shot_ids.iter().position(|x| x == s)).map(|i| i as u32);
                let state_timeout = ctx.cfg["camera"]["state_wait_s"].as_f64().filter(|x| x.is_finite() && *x > 0.0).unwrap_or(120.0);
                let mut stream_verdict: Option<bench_core::stream::Verdict> = None;
                let mut stream_why = String::new();
                let mut state_cleared: Option<f64> = (!state_wait).then(now);
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    if !proc.running() || cancelled() {
                        tlc.release(now());
                        return Err(if cancelled() { "cancelled".into() } else { format!("the process exited while waiting before segment {}", seg.id) });
                    }
                    if let Some(why) = pin_check() {
                        tlc.release(now());
                        return Err(pin_lost(seg, why));
                    }
                    let t = now();
                    if jump.is_some() && stream_verdict.is_none() {
                        if let Some(gs) = gate_src.as_mut() {
                            gs.poll(&mut det);
                        }
                        match det.verdict(t) {
                            bench_core::stream::Verdict::Waiting(r) => stream_why = r,
                            v => stream_verdict = Some(v),
                        }
                    }
                    if let (Some(c), None) = (gate_warm, stream_verdict.as_ref()) {
                        let a = pr.warm.borrow().as_ref().map(|w| w.est.activity());
                        if a.is_some_and(|a| bench_core::warmskip::gate_may_end(&c, &a, t_move, t)) {
                            stream_verdict = Some(bench_core::stream::Verdict::Settled(t));
                            gate_cut = Some(t - t_move);
                        }
                    }
                    let waits = state_waits();
                    if state_cleared.is_none() && (waits.is_empty() || t - t_move >= state_timeout) {
                        state_cleared = Some(t);
                    }
                    if (jump.is_none() || stream_verdict.is_some()) && state_cleared.is_some() {
                        break;
                    }
                    let el = tlc.at(t);
                    let streaming = jump.is_some() && stream_verdict.is_none();
                    let what = match (&jump, streaming) {
                        (Some((moved, _)), true) => format!("streaming the world in, {moved:.0} m away: {stream_why}"),
                        _ => format!("waiting for {}", waits.join(", ")),
                    };
                    // the timeline is held: the total counts this gate (and the ones ahead) down, with its reason
                    let (kind, limit) = if streaming { (countdown::WaitKind::Stream, stream_params.timeout_s) } else { (countdown::WaitKind::CameraState, state_timeout) };
                    pr.send(RunPhase::Measuring, if pass_warm { "Warming up shaders" } else { "Getting the scene ready" },
                        Some(format!("{} ({what})", seg.id)), shot, Some((el / fixed_end.max(0.001)).clamp(0.0, 1.0)),
                        Some((fixed_end - el).max(0.0)), None,
                        st::Status { wait: Some(kind), wait_so_far_s: Some(t - t_move), wait_limit_s: Some(limit),
                            ..segment_status(el, fixed_end, seg, shot, &shot_ids, &timeline, &pr.shot_names) });
                }
                tlc.release(now());
                if let Some((moved, _)) = jump {
                    let (settled, at) = match stream_verdict {
                        Some(bench_core::stream::Verdict::Settled(a)) => (true, a),
                        Some(bench_core::stream::Verdict::TimedOut(a)) => (false, a),
                        _ => (false, now()),
                    };
                    let criterion = match (gate_cut, gate_warm) {
                        (Some(_), Some(c)) => json!(format!("warm-up: no shader made or being made for {} s, {} s or more after the jump", c.gate_quiet_s, c.gate_min_s)),
                        _ => json!(det.settled_by),
                    };
                    ev.ev(json!({"event": evn("stream-gate"), "phase": "end", "segment": seg.id, "shot": seg.shot, "moved_m": moved, "settled": settled,
                                 "seconds": at - t_move, "timeout_s": stream_params.timeout_s, "max_draws": det.max_draws,
                                 "criterion": criterion, "warmup_cut": gate_cut.is_some(), "reason": if settled { Value::Null } else { json!(stream_why) }}));
                    if let (Some(cut), Some(c)) = (gate_cut, gate_warm) {
                        // what the gate's own rule would have taken is unknown: at most its time limit
                        let at_most = (stream_params.timeout_s - cut).max(0.0);
                        let src = pr.warm.borrow().as_ref().map(|w| w.est.source.name());
                        if let Some(w) = pr.warm.borrow_mut().as_mut() {
                            w.gates_cut += 1;
                            w.gate_saved_max_s += at_most;
                        }
                        ev.ev(json!({"event": "warmup-gate-shortened", "segment": seg.id, "shot": seg.shot, "seconds": cut, "timeout_s": stream_params.timeout_s,
                                     "seconds_saved_at_most": at_most, "min_s": c.gate_min_s, "quiet_s": c.gate_quiet_s,
                                     "reason": "no shader was being made or newly made", "signal": src}));
                    }
                    // the next gates are expected to take about as long (this pass and the next); a
                    // warm-up's shortened gate teaches the measured pass's estimate nothing
                    pr.clock.borrow_mut().stream.observe(at - t_move);
                    if gate_cut.is_none() {
                        LEARNED.lock().unwrap_or_else(|e| e.into_inner()).add_stream(at - t_move);
                    }
                }
                if state_wait {
                    let waits = state_waits();
                    ev.ev(json!({"event": evn("state-gate"), "phase": "end", "segment": seg.id, "shot": seg.shot, "cleared": waits.is_empty(),
                                 "seconds": state_cleared.unwrap_or_else(now) - t_move, "timeout_s": state_timeout, "waiting_on": waits}));
                }
            }
            if let Some(w) = seg_world(true).filter(|_| focus_world.is_some()) {
                focus_world = Some(w);
            }
            if pin.is_some() {
                // the path player writes the frame; this records what it does in this segment
                match cam_plan.segs.iter().find(|p| p.id == seg.id && p.start == seg.start).map(|p| &p.plan) {
                    Some(campath::SegPlan::Move(_)) => {
                        ev.ev(json!({"event": evn("camera-path"), "segment": seg.id, "played": true, "by": "tool path player"}));
                    }
                    Some(campath::SegPlan::Unavailable(r)) => {
                        ev.ev(json!({"event": evn("camera-path"), "segment": seg.id, "played": false, "reason": r}));
                    }
                    Some(campath::SegPlan::Hold(Some(_))) => {
                        ev.ev(json!({"event": evn("camera-pose"), "pose": seg.pose, "applied": true}));
                    }
                    _ => {
                        ev.ev(json!({"event": evn("camera-pose"), "pose": seg.pose, "applied": false, "note": "no bytes for this pose in the camera map, and no derive"}));
                    }
                }
            }
            // an ungated segment's time of day (its write and 0.4 s readback): the timeline is held at the
            // segment's start meanwhile, so the segment starts on its (shifted) planned time
            if seg_tods[si].as_ref().is_some_and(|w| cur_tod.as_ref() != Some(w)) {
                tlc.hold(seg.start + 0.001);
                set_tod(&mut cur_tod);
                tlc.release(now());
            }
            if wtm_warm {
                ev.ev(json!({"event": "warmup-segment-start", "id": seg.id, "planned": tlc.wall(seg.start), "measured": false, "shot": seg.shot, "role": seg.role, "t": now()}));
            } else {
                ev.marker(json!({"event": "segment-start", "id": seg.id, "planned": tlc.wall(seg.start), "measured": seg.measured, "shot": seg.shot, "role": seg.role}));
            }
            // the input guard's shot: this measured window as it runs (a warm-up records none)
            let seg_shot_i = seg.shot.as_ref().and_then(|s| shot_ids.iter().position(|x| x == s)).filter(|_| seg.measured && !pass_warm);
            if let Some(i) = seg_shot_i {
                live.lock().unwrap_or_else(|p| p.into_inner()).measured_shots.push((now(), None, i + 1, pr.shot_names.get(i).cloned().unwrap_or_default()));
            }
            let close_window = || {
                if seg_shot_i.is_some() {
                    let mut l = live.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(w) = l.measured_shots.last_mut().filter(|w| w.1.is_none()) {
                        w.1 = Some(now());
                    }
                }
            };
            if seg.measured && !wtm_warm {
                ev.ev(probe.check(recorder.as_ref(), &seg.id, seg.shot.as_deref(), now()));
            }
            for h in state_up.borrow().iter() {
                state_event(h, Some(&seg.id));
            }
            if tod_req.is_some() && seg.measured && !wtm_warm {
                // the time the shot got at the start of its measured window (CLOCK_NOT_HELD compares it with the end)
                let (obs, wx) = pin.as_ref().map(|p| (p.clock().1, p.weather())).unwrap_or((None, None));
                ev.ev(json!({"event": "time-of-day-start", "segment": seg.id, "shot": seg.shot, "requested": seg_tods[si], "observed": obs, "weather": wx}));
            }
            // PortWatch: the evidence picture is taken in the middle of the first measured segment
            let want_evidence = ctx.portwatch && !pass_warm && window_visible && seg.measured && evidence.is_none() && evidence_error.is_none();
            // the stops inside the segment: (time, what) with 0 = the PortWatch evidence, 1 = still
            // 0 (the middle, the shot's still), 2 = still 1 (1.5 s before the end), 9 = the end
            let mid = tlc.wall((seg.start + seg.end) / 2.0);
            let mut stops: Vec<(f64, u8)> = vec![];
            if want_evidence {
                stops.push((mid, 0));
            }
            let take_stills = stills.is_some() && seg.measured && seg.shot.is_some() && !pass_warm;
            if take_stills {
                stops.push((mid, 1));
                if seg.end - seg.start >= 4.0 {
                    stops.push((tlc.wall(seg.end - 1.5), 2));
                }
                still_segs.push((seg.id.clone(), seg.shot.clone()));
            }
            stops.push((tlc.wall(seg.end), 9));
            // a warm-up pass cuts the wait at the segment's end short (bench_core::warmskip): an
            // unmeasured hold keeps part of its length; a still shot ends once no shader is being made
            let seg_moving = seg.kind == "move" || seg.keyframes.is_some();
            let seg_len = seg.end - seg.start;
            let settle_kept = seg_skip.filter(|_| bench_core::warmskip::is_settle_hold(&seg.role, seg.measured, seg_moving))
                .map(|c| c.settle_kept_s(seg_len)).filter(|k| *k < seg_len - 0.05);
            let still_quiet = seg_skip.filter(|c| c.still_quiet_s > 0.0 && bench_core::warmskip::is_still_shot(&seg.role, seg_moving) && !take_stills && !want_evidence)
                .map(|c| c.still_quiet_s);
            // a moving shot plays its path faster while no shader is being made (the path player's
            // timeline runs faster: every view is still visited; bench_core::warmskip::move_rate)
            let move_fast = seg_skip.filter(|c| c.move_fast_rate > 1.0 && seg_moving && seg.role == "measure" && pin.is_some() && !take_stills && !want_evidence);
            let seg_wall_start = tlc.wall(seg.start);
            for (until, what) in stops.iter().copied() {
                if what == 1 || what == 2 {
                    if let (Some(st), Some(shot)) = (stills.as_ref(), seg.shot.as_deref()) {
                        if wait_with_progress(until, &proc, &cancelled, &pr, tz + tlc.offset(), fixed_end, seg, &shot_ids, &timeline, pass_warm, &pin_check).is_ok() {
                            // a stall at the scheduled time: the first fresh frame up to the shot's end (plus a grace)
                            st.grab(shot, &shot_title(shot), &seg.id, (what - 1) as usize, tlc.wall(seg.end));
                        }
                    }
                    continue;
                }
                let waited = if let (9, Some(c)) = (what, move_fast) {
                    wait_move_fast(&c, seg_wall_start, &tlc, &proc, &cancelled, &pr, fixed_end, seg, &shot_ids, &timeline, &pin_check)
                } else if what == 9 && (settle_kept.is_some() || still_quiet.is_some()) {
                    wait_with_cut(until, seg_wall_start, settle_kept, still_quiet, seg_len, &tlc, &proc, &cancelled, &pr, fixed_end, seg, &shot_ids, &timeline, &pin_check)
                } else {
                    wait_with_progress(until, &proc, &cancelled, &pr, tz + tlc.offset(), fixed_end, seg, &shot_ids, &timeline, pass_warm, &pin_check).map(|_| None)
                };
                match waited {
                    Err(lost) => {
                        if wtm_warm {
                            ev.ev(json!({"event": "warmup-segment-end", "id": seg.id, "planned": tlc.wall(seg.end), "complete": false, "t": now()}));
                        } else {
                            ev.marker(json!({"event": "segment-end", "id": seg.id, "planned": tlc.wall(seg.end), "complete": false}));
                        }
                        close_window();
                        return Err(match lost {
                            Some(why) => pin_lost(seg, why),
                            None if cancelled() => "cancelled".into(),
                            None => format!("the process exited during segment {}", seg.id),
                        });
                    }
                    Ok(Some(cut)) => {
                        if let Some(w) = pr.warm.borrow_mut().as_mut() {
                            w.skipped_s += cut.saved_s;
                        }
                        let src = pr.warm.borrow().as_ref().map(|w| w.est.source.name());
                        if let Some(m) = cut.moved {
                            if let Some(w) = pr.warm.borrow_mut().as_mut() {
                                w.move_saved_s += cut.saved_s;
                            }
                            ev.ev(json!({"event": "warmup-move-faster", "segment": seg.id, "shot": seg.shot, "planned_s": seg_len, "played_s": m.played_s,
                                         "seconds_saved": cut.saved_s, "rate": move_fast.map(|c| c.move_fast_rate), "fast_s": m.fast_s, "rate_changes": m.changes,
                                         "quiet_s": move_fast.map(|c| c.move_quiet_s), "reason": "no shader was being made or newly made", "signal": src}));
                        } else if cut.still {
                            ev.ev(json!({"event": "warmup-shot-skipped", "segment": seg.id, "shot": seg.shot, "seconds_saved": cut.saved_s, "planned_s": seg_len,
                                         "quiet_s": still_quiet, "reason": "no shader was being made or newly made", "signal": src}));
                        } else {
                            ev.ev(json!({"event": "warmup-settle-shortened", "segment": seg.id, "shot": seg.shot, "role": seg.role, "planned_s": seg_len,
                                         "kept_s": seg_len - cut.saved_s, "seconds_saved": cut.saved_s}));
                        }
                    }
                    Ok(None) => {}
                }
                if want_evidence && what == 0 {
                    let (hw, source, limit) = (win.hwnd, ctx.video_opt.source, Duration::from_secs(20));
                    // the grab's thread joins this thread's desktop, as the recorder's capture thread
                    // does: a window on another desktop (a test's private desktop) cannot be read
                    // from a thread on the default one (BitBlt fails). Same desktop: nothing changes.
                    let desk = bench_win::desktop::current_thread_desktop();
                    match bounded("portwatch-capture", limit + Duration::from_secs(10), move || {
                        if let Some(d) = desk {
                            if bench_win::desktop::current_thread_desktop() != Some(d) {
                                let _ = bench_win::desktop::attach_thread(d);
                            }
                        }
                        bench_win::video::grab_full_frame(hw, source, limit)
                    }) {
                        Ok(Ok(f)) => {
                            ev.ev(json!({"event": "portwatch-frame", "width": f.width, "height": f.height, "segment": seg.id, "shot": seg.shot,
                                         "meets_4k": portwatch::frame_is_4k(f.width, f.height)}));
                            evidence_shot = seg.shot.clone();
                            evidence = Some(f);
                        }
                        Ok(Err(e)) => {
                            ev.ev(json!({"event": "portwatch-frame", "error": e.to_string()}));
                            pr.warnings.push(format!("the PortWatch evidence picture could not be captured: {e}"));
                            evidence_error = Some(e.to_string());
                        }
                        Err(why) => {
                            ev.ev(json!({"event": "portwatch-frame", "error": why}));
                            pr.warnings.push(format!("the PortWatch evidence picture could not be captured: {why}"));
                            evidence_error = Some(why);
                        }
                    }
                }
            }
            if wtm_warm {
                ev.ev(json!({"event": "warmup-segment-end", "id": seg.id, "planned": tlc.wall(seg.end), "complete": true, "t": now()}));
            } else {
                ev.marker(json!({"event": "segment-end", "id": seg.id, "planned": tlc.wall(seg.end), "complete": true}));
            }
            close_window();
            if tod_req.is_some() && seg.measured && !wtm_warm {
                let (obs, wx) = pin.as_ref().map(|p| (p.clock().1, p.weather())).unwrap_or((None, None));
                ev.ev(json!({"event": "time-of-day-check", "segment": seg.id, "shot": seg.shot, "requested": seg_tods[si], "observed": obs, "weather": wx}));
            }
        }
        if pass_warm {
            // the warm-up's last part (owner, 2026-12-04): the pipelines still being made when the
            // route ends finish before the close, with no time limit (owner, 2026-12-04: manual
            // cancellation only); a port without compile counts, or an empty queue, closes after
            // the route
            let t_route_end = now();
            let q_end = pr.warm.borrow().as_ref().and_then(|w| w.est.queue_at(t_route_end));
            if let Some(w) = pr.warm.borrow_mut().as_mut() {
                w.draining = true;
            }
            // the wait has no time limit: it ends only when the queue is empty (Some(true)), or by
            // returning (cancel, the game exited); None when nothing was being made at the route's end
            let drained = if q_end.is_some_and(|q| q > 0.0) {
                loop {
                    let so_far = now() - t_route_end;
                    let latest = pr.warm.borrow().as_ref().and_then(|w| w.est.latest_queue());
                    if latest.is_some_and(|(t, q)| t > t_route_end && q <= 0.0) {
                        break Some(true);
                    }
                    if cancelled() {
                        return Err("cancelled".into());
                    }
                    if !proc.running() {
                        return Err("the process exited while the warm-up waited for the shaders being made".into());
                    }
                    pr.send(RunPhase::Warmup, "Warming up shaders", Some("waiting for the shaders still being made".into()), None, None, None, None,
                        st::Status { stage: st::Stage::WarmupDrain, wait_so_far_s: Some(so_far), ..Default::default() });
                    std::thread::sleep(Duration::from_millis(250));
                }
            } else {
                None
            };
            let t_end = now();
            let left_at_end = pr.warm.borrow().as_ref().and_then(|w| w.est.latest_queue()).map(|l| l.1);
            ev.ev(json!({"event": "warmup-drain", "being_made_at_route_end": q_end, "waited_s": t_end - t_route_end, "drained": drained,
                         "being_made_at_end": left_at_end, "limit_s": null}));
            let summary = pr.warm.borrow().as_ref().map(|w| w.est.summary(t_end, (w.route.map(|r| r.1).unwrap_or(0.0) - w.skipped_s).max(0.0), Some(t_end - t_route_end), drained));
            if let Some(mut sm) = summary {
                if skip.is_some() {
                    // what the warm-up's shortcuts saved (bench_core::warmskip)
                    let w = pr.warm.borrow();
                    let (route, moves, gates, gate_max) = w.as_ref().map(|w| (w.skipped_s, w.move_saved_s, w.gates_cut, w.gate_saved_max_s)).unwrap_or_default();
                    sm["time_saved"] = json!({"route_s": route, "moves_s": moves, "gates_cut": gates, "gates_at_most_s": gate_max, "total_at_most_s": route + gate_max});
                }
                ev.ev(json!({"event": "warmup-summary", "summary": sm}));
                *warm_sum.borrow_mut() = Some(sm);
            }
            // learn this warm-up's length for the next estimate (bench_core::warmstats)
            // the route as played: the planned length less what the shortened waits skipped (the
            // next estimate learns both: bench_core::warmstats)
            let skipped = pr.warm.borrow().as_ref().map(|w| w.skipped_s).unwrap_or(0.0);
            let rec = pr.warm.borrow().as_ref().and_then(|w| w.est.record(&ctx.profile.id, t_end, (w.route.map(|r| r.1).unwrap_or(0.0) - w.skipped_s).max(0.0), Some(t_end - t_route_end), drained));
            if let Some(c) = skip {
                let (gates_cut, gate_max, move_saved) = pr.warm.borrow().as_ref().map(|w| (w.gates_cut, w.gate_saved_max_s, w.move_saved_s)).unwrap_or_default();
                // the total saved: the route's shortened waits and faster moves (measured on the
                // timeline), plus the gates ended early (at most their time limits less their lengths)
                ev.ev(json!({"event": "warmup-waits-shortened", "route_seconds_saved": skipped, "move_seconds_saved": move_saved,
                             "gates_cut": gates_cut, "gate_seconds_saved_at_most": gate_max, "total_seconds_saved_at_most": skipped + gate_max,
                             "world_settle_cap_s": c.world_cap(), "world_stable_s": c.world_stable_s, "world_quiet_s": c.world_quiet_s,
                             "settle_factor": c.settle_factor, "settle_min_s": c.settle_min_s, "still_quiet_s": c.still_quiet_s,
                             "gate_min_s": c.gate_min_s, "gate_quiet_s": c.gate_quiet_s, "move_fast_rate": c.move_fast_rate, "move_quiet_s": c.move_quiet_s}));
            }
            if let Some(mut rec) = rec {
                rec.shortened = skip.is_some();
                rec.route_saved_s = skipped;
                // the window to the first world frame: TOTAL TIME LEFT's loading part next time
                rec.load_s = window_opened_t.get().zip(pr.warm.borrow().as_ref().and_then(|w| w.est.started_s)).map(|(w, s)| (s - w).max(0.0));
                let (build, path_id) = warm_key(&ctx.path.data);
                let mut stats = bench_core::warmstats::WarmStats::load(&ctx.warm_stats);
                stats.add(&build, &path_id, rec.clone());
                let saved = stats.save(&ctx.warm_stats);
                ev.ev(json!({"event": "warmup-learned", "record": rec, "game_build": build, "path": path_id,
                             "saved": saved.is_ok(), "error": saved.err().map(|e| e.to_string())}));
            }
            if wtm_warm {
                // ---- "Warm shaders and run": the warm-up is done. Its record (length, shaders made)
                // for run.json, then back to the route's start without closing the game: the
                // timeline held at 0 makes the path player write the first shot's pose (and the
                // streaming focus) now; the measured pass starts from there
                let snap = pr.warm.borrow_mut().as_mut().map(|w| w.progress(t_end, pr.timed_s.get()));
                let sm = warm_sum.borrow().clone().unwrap_or(Value::Null);
                let made = sm.pointer("/compiles/made_total").filter(|v| v.is_number()).cloned()
                    .or_else(|| snap.as_ref().and_then(|p| p.made).map(|m| json!(m.round())));
                let info = json!({"same_process": true, "warmup_s": sm.get("duration_s").cloned().unwrap_or(Value::Null),
                                  "route_s": sm.get("route_s").cloned().unwrap_or(Value::Null), "drained": drained,
                                  "shaders_compiled": made, "shaders_expected": snap.as_ref().and_then(|p| p.made_expected)});
                ev.ev(json!({"event": "warm-then-measure", "phase": "warm-up done", "warm_then_measure": true, "warmup_s": info["warmup_s"],
                             "shaders_compiled": info["shaders_compiled"], "drained": drained,
                             "note": "back to the route's start; the measured pass follows in the same game process"}));
                *wtm_info.borrow_mut() = info;
                wtm_warm_done.set(true);
                if cancelled() {
                    return Err("cancelled".into());
                }
                if !proc.running() {
                    return Err("the process exited after the warm-up, before the measured pass".into());
                }
                // (the streaming focus is where the last segment ended: the first segment's gate waits
                // for the world around the route's start to stream in again)
                tlc.hold(0.0);
            }
        }
        }
        Ok(())
    })();
    // picture checks from the shot stills, one image-check event per measured segment that ran,
    // written before the report is built: letterbox bars (the idle camera), softening, the HUD
    // stills.json, kept for the video fallback once the recorder has stopped
    let mut stills_doc: Option<Value> = None;
    if stills.is_none() && !warmup_pass {
        // no stills worker: no shot gets a picture, and the run says why (never silently)
        let why = if window_visible { "the stills worker could not start" } else { "the game window was hidden or never shown: Windows Graphics Capture needs a shown window" };
        ev.ev(json!({"event": "stills", "taken": 0, "errors": 0, "status": "not taken", "severity": "warn", "reason": why}));
        pr.warnings.push(format!("no shot stills were taken: {why}"));
    }
    if let Some(st) = stills.take() {
        for (seg, shot) in &still_segs {
            let v = st.verdict(seg, Duration::from_secs(10));
            if v.samples > 0 {
                ev.ev(json!({"event": "image-check", "segment": seg, "shot": shot, "hud_visible": v.hud_visible(),
                             "letterbox": v.idle_camera(), "softened": v.softened(), "samples": v.samples, "detail": v.detail()}));
            } else {
                ev.ev(json!({"event": "image-check", "segment": seg, "shot": shot, "hud_visible": null, "letterbox": null,
                             "softened": null, "samples": 0, "detail": "no still could be taken"}));
            }
        }
        let evidence_frame = if ctx.evidence_screenshot { st.take_evidence(Duration::from_secs(10)) } else { None };
        let (all, contact) = st.finish(Duration::from_secs(20));
        let mut grab: Vec<f64> = all.iter().filter(|s| s.error.is_none()).map(|s| s.grab_ms).collect();
        grab.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let errors: Vec<String> = all.iter().filter_map(|s| s.error.as_ref().map(|e| format!("{} #{}: {e}", s.shot, s.n))).collect();
        let hero = defs::path_shots(&ctx.path.data).iter().find(|s| s.get("hero") == Some(&json!(true))).map(|s| vstr(&s["id"]));
        // each shot's still is its first one, `stills/<shot>-0.jpg` (no `<shot>.jpg` copy since 2026-12-04)
        let shots_rec: Vec<Value> = all.iter().filter(|s| s.n == 0 && s.file.is_some())
            .map(|s| json!({"shot": s.shot, "segment": s.segment, "file": s.file,
                            "width": s.width, "height": s.height})).collect();
        // no hero tag on the path: no hero still (the score card picks its own)
        let hero_rec = hero.as_ref().and_then(|h| shots_rec.iter().find(|r| r["shot"] == json!(h)).cloned());
        let mut doc = json!({"schema": "gtavi-bench/stills/1", "note": "shot stills grabbed from the game window (not the video): the middle of each measured segment, and 1.5 s before its end",
                         "shots": shots_rec, "all": all, "contact_sheet": contact, "hero": hero_rec, "errors": errors,
                         "grab_ms": {"median": grab.get(grab.len() / 2), "max": grab.last()}});
        if ctx.evidence_screenshot {
            doc["evidence"] = evidence_screenshot(&ctx, &run_dir, evidence_frame, &ev);
        }
        // once the watchdog has finalised the run folder, this late thread writes no file beside its report
        if !wd.fired() {
            let _ = std::fs::write(run_dir.join("stills.json"), serde_json::to_string_pretty(&doc).unwrap_or_default());
        }
        ev.ev(json!({"event": "stills", "taken": all.len() - errors.len(), "errors": errors.len(), "contact_sheet": contact,
                     "hero": doc["hero"]["file"], "grab_ms_median": doc["grab_ms"]["median"], "grab_ms_max": doc["grab_ms"]["max"]}));
        // a still that was not a fresh frame at its time is said so (late after a stall, or the
        // window's held picture), with its delay
        for s in all.iter().filter(|s| s.method.as_deref().is_some_and(|m| m != "normal")) {
            ev.ev(json!({"event": "still-not-normal", "severity": "warn", "shot": s.shot, "segment": s.segment, "n": s.n, "method": s.method,
                         "delay_s": s.delay_s, "attempts": s.attempts, "after_shot_end": s.taken.map(|t| t > s.shot_end),
                         "detail": match s.method.as_deref() {
                             Some("late") => "no fresh frame at the scheduled time (a stall): the first one after it",
                             _ => "no fresh frame until the shot's end: the window's held picture (the last frame the game presented)",
                         }}));
        }
        let n1_errors: Vec<&String> = errors.iter().filter(|e| !e.contains(" #0: ")).collect();
        if !n1_errors.is_empty() {
            pr.warnings.push(format!("{} picture-check still(s) could not be taken: {}", n1_errors.len(), n1_errors.iter().map(|e| e.as_str()).collect::<Vec<_>>().join("; ")));
        }
        stills_doc = Some(doc);
    }
    // 1.0.24: how the port ended when it ended by itself (decides one more start, bench_core::relaunch)
    let mut attempt_end: Option<AttemptEnd> = None;
    let body = body.map_err(|e| {
        // the process ended on its own: a crash (NTSTATUS exit code or an "unhandled exception" line) is said so
        if !e.contains("process exited") && !e.contains("(the process exited)") {
            return e;
        }
        // the first start's log as the user finds it at the end, should this start be followed by another
        let first_log = {
            let p = Path::new(bench_core::relaunch::ATTEMPT_DIR).join("stdout.txt");
            let p = if ctx.legacy_layout { p } else { Path::new(crate::resultfile::DATA).join(p) };
            p.to_string_lossy().into_owned()
        };
        let mut end = |crashed: bool, code: Option<u32>, crash: bench_core::relaunch::FirstCrash, record: &Value| {
            attempt_end = Some(AttemptEnd {
                ending: bench_core::relaunch::classify(cancelled(), false, crashed, code),
                world_reached: world_t.is_some(),
                crash: bench_core::relaunch::FirstCrash { cache_was_empty, log: first_log.clone(), ..crash },
                record: record.clone(),
            });
        };
        // the play log as it will be found: the run folder's raw files go into data/ at the end
        // (1.0.22; the text named <run>\stdout.txt, where the file no longer is)
        let log_path = run_dir.join("stdout.txt");
        let log_shown = if ctx.legacy_layout { log_path.clone() } else { run_dir.join(crate::resultfile::DATA).join("stdout.txt") };
        let text = std::fs::read(&log_path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let after = window_opened_t.get().map(|w| (now() - w).max(0.0));
        let stage = if e.contains("world") || e.contains("title") || e.contains("window") || e.contains("first frame") { "loading" } else { "running" };
        // 1.0.16: "crashed" only with crash evidence (an exception exit code, the log's exception
        // line, a crash dump); a process ended from outside is said as such (crate::crash)
        let dump = crash_dump_since(&ctx.layer_exe, &[run_dir.clone(), ctx.home.join("localappdata").join("CrashDumps")], t_launch);
        let code = proc.exit_code();
        match bench_core::crash::detect_with_dump(code, &text, dump.as_deref()) {
            Some(c) => {
                // 1.0.25: when the port's log shows the fault, its time and line (the process may end
                // long after, the game's own crash handler running); the exit time otherwise
                let fault = bench_core::crash::first_fault(&text);
                let msg = match &fault {
                    Some(f) => format!("{}{}", c.message(None, stage), bench_core::crash::fault_sentence(f, window_opened_t.get(), after)),
                    None => c.message(after, stage),
                };
                let mut rec = c.record(Some(&log_shown.to_string_lossy()));
                if let Some(f) = &fault {
                    rec["fault_line"] = json!(f.line);
                    rec["fault_after_t"] = json!(f.after_t);
                }
                let rec = ev.ev(rec);
                // the relaunch warning's time: the fault line's own time when the log has one (1.0.25)
                let fault_after = fault.as_ref().and_then(|f| f.after_t).zip(window_opened_t.get()).map(|(t, w)| (t - w).max(0.0));
                end(true, code, bench_core::relaunch::FirstCrash { exception: c.exception.clone(), at: c.at.clone(),
                                                                   after_window_s: fault_after.or(after), fault_from_log: fault_after.is_some(),
                                                                   ..Default::default() }, &rec);
                format!("{msg} Crash log: {}", log_shown.to_string_lossy())
            }
            None => {
                let rec = ev.ev(bench_core::crash::ended_record(code, stage));
                end(false, code, Default::default(), &rec);
                format!("{} Step: {e}.", bench_core::crash::ended_message(code, after, stage))
            }
        }
    });
    out.attempt_end = attempt_end;
    if let Err(e) = body {
        failure = Some(e.clone());
        ev.ev(json!({"event": "failed", "reason": e}));
        pr.warnings.push(e);
    }
    if t0.is_none() && failure.as_deref().is_some_and(|f| f.starts_with(CAMERA_NOT_PINNED)) {
        // nothing was measured: this t0 only places the path for the report, in which every shot
        // is invalid (CAMERA_NOT_PINNED) and holds no frame data
        let tz = now();
        t0 = Some(tz);
        ev.marker(json!({"event": "t0", "t": tz, "source": "none: the camera pin failed, nothing was measured"}));
    }
    if let Some(g) = input_guard.take() {
        // its `stop` event (counts) is written by the guard itself
        let _ = bounded("input guard", Duration::from_secs(5), move || g.stop());
    }
    ev.ev(json!({"event": "measure-end", "failure": failure}));
    wd.step("closing the game", f(&tmo, "close_graceful_s") + CLOSE_SLACK_S + post_run_s);

    // run.json from what is known (written now as an interim record, again after the close, and
    // final at the end): the watchdog's report reads the latest one
    let game_sha = game_sha.or_else(|| bench_win::clues::sha256_file(&ctx.game_exe)).unwrap_or_default();
    let pw_frame: Option<(u32, u32)> = evidence.as_ref().map(|f| (f.width, f.height));
    let make_meta = |video: Value, overlay_status: &str, overlay_error: &Option<String>, external_tools: &Value, present_trace: &Value,
                     failure: &Option<String>, watch: Option<&Watch>| -> Value {
        let mut menu = serde_json::Map::new();
        if let Some(p) = lp.settings_file.get("path").map(vstr).filter(|p| Path::new(p).is_file()) {
            for line in std::fs::read_to_string(&p).unwrap_or_default().lines() {
                if let (Some((k, v)), false) = (line.split_once('='), line.starts_with('#')) {
                    menu.insert(k.trim().into(), json!(runfolder::scrub(v.trim())));
                }
            }
        }
        let frames_watch = watch.and_then(|w| w.frames.as_ref());
        let fl = frames_watch.map(|_| json!({"kind": "csv-header", "file": frames_file.clone().unwrap_or_else(|| "frames.csv".into()),
                                              "columns": prof.data["frame_log"]["columns"].clone()}))
            // a per-frame file with host epoch stamps (Leonida's FRAME_TIMES): not watched live (the play
            // log's stats line drives navigation), read by the report when the port wrote it in the run folder
            .or_else(|| (caps["frame_log"] == "frame-epoch-us").then(|| prof.data["frame_log"]["switch"].as_str()).flatten()
                .and_then(|sw| lp.files.get(&sw.to_lowercase())).map(PathBuf::from)
                .filter(|p| p.is_file() && p.parent() == Some(run_dir.as_path()))
                .map(|p| json!({"kind": "frame-epoch-us", "file": p.file_name().map(|n| n.to_string_lossy().into_owned())})));
        let alignment = frames_watch.map(|f| serde_json::to_value(f.alignment()).unwrap_or(json!({}))).unwrap_or(json!({}));
        let mut clock = alignment.as_object().cloned().unwrap_or_default();
        clock.insert("log_local".into(), serde_json::to_value(log_local).unwrap_or(Value::Null));
        clock.insert("t0_s".into(), json!(t0));
        clock.insert("first_3d_frame_s".into(), json!(world_t));
        clock.insert("ready_s".into(), json!(ready_t));
        let has_play = watch.map(|w| w.play.is_some()).unwrap_or(false);
        let video_recorded = video["status"] == "recorded";
        let collectors_enabled: Vec<String> = collectors::registry().into_iter().filter(|c| {
            let on = c.name == "present_etw" || coll[&c.name].as_bool().unwrap_or(c.default_on); // present_etw: listed when it measured
            let ext_measured = |k: &str| external_tools[k]["status"] == "measured";
            c.implementation == "implemented" && on && (c.name != "layer_frame_log" || fl.is_some() || has_play)
                && (c.name != "nvidia_smi" || ext_measured("nvidia_smi")) && (c.name != "presentmon" || ext_measured("presentmon"))
                && (c.name != "present_etw" || ext_measured("present_etw"))
                && (c.name != "video" || video_recorded)
        }).map(|c| c.name).collect();
        let mut meta = json!({
            "schema": runfolder::NATIVE_SCHEMA, "run_id": run_dir.file_name().map(|n| n.to_string_lossy().into_owned()),
            "harness": {"version": crate::real::VERSION},
            "process": {"name": ctx.layer_exe.file_name().map(|n| n.to_string_lossy().into_owned()), "pid": pid},
            "layer": {"profile": prof.id, "detection": ctx.detection, "version": layer_version},
            "provenance": {"layer_exe_sha256": layer_sha, "game_exe_sha256": game_sha},
            "scenario": ctx.scenario.id, "path": ctx.path.id, "preset": ctx.preset.id,
            // the short run (or another named shot set): which shots this run measured; null for a full run
            "shot_set": defs::shot_set_of(&ctx.path.data).cloned(),
            "overrides": ctx.overrides,
            "output": {"root_label": ctx.out_label, "run_folder": run_dir.file_name().map(|n| n.to_string_lossy().into_owned())},
            "menu": menu, "frame_log": fl, "clock": clock,
            "readiness": if ready_info.as_object().map(|o| o.is_empty()).unwrap_or(true) { Value::Null } else { ready_info.clone() },
            "overlay": {"enabled": ctx.overlay, "visible_during_measurement": ctx.overlay && !ctx.overlay_hide && overlay_status == "shown"},
            // outside "overlay", whose report copy has a closed schema; read by the OVERLAY_FAILED flag
            "overlay_status": {"status": overlay_status, "error": overlay_error},
            // the recorder (read by the VIDEO_MISSING and VIDEO_COST_HIGH flags)
            "video": video,
            "save": save_info, "shader_cache": run_cache_state,
            "warmup_pass": warmup_pass,
            // "Warm shaders and run": the warm-up ran before the measured pass in this game process
            "warmup_before": if wtm { Some(wtm_warm_done.get()) } else { warmup_before },
            // the warm-up's record: this pass's own, the pass before this measured run, or the warm-up
            // in this same process (report run.loading.warmup)
            "warmup_summary": if warm_phase { warm_sum.borrow().clone() } else { warm_prev.clone() },
            // "Warm shaders and run" (owner, 2026-12-04): the report says the measured pass followed a
            // warm-up in the same process (its commit and working set include the warm-up's residue)
            "warm_then_measure": wtm,
            "warm_then_measure_warmup": if wtm { wtm_info.borrow().clone() } else { Value::Null },
            "collectors_enabled": collectors_enabled,
            "external_tools": external_tools, "present_trace": present_trace,
            // whether Bench itself ran elevated, and what its own present capture did (the report's
            // frame_time_source and the result image say it in words)
            "bench_elevated": bench_win::etw::elevated(),
            "present_capture": bench_core::report::present_capture_state(external_tools),
            "navigation": {"status": nav["status"], "boot_press": nav["boot_press"],
                           "title": watch.filter(|w| w.nav.title.detected_t.is_some() || !title_presses.is_empty() || w.nav.title.left_t.is_some())
                                         .map(|w| w.nav.title.record(title_first_frame, &title_presses)),
                           "timed_presses": (!timed_presses.is_empty()).then(|| json!({
                               "presses": timed_presses.len(),
                               "press_times_s": timed_presses.iter().map(|p| title_first_frame.map(|f| ((p - f) * 1000.0).round() / 1000.0)).collect::<Vec<_>>()}))},
            "failure": failure,
        });
        // the graphics card maker (a test override makes the report invalid: GPU_VENDOR_OVERRIDDEN)
        meta["gpu_vendor"] = ctx.gpu_vendor.clone();
        // the port's own switches for this run (report flag PORT_SWITCHES_SET)
        if !ctx.port_env.is_empty() {
            meta["port_switches"] = json!(ctx.port_env);
        }
        // the shader pre-warm: seed, launch changes, preload or pre-launch commands (report shader_cache.prewarm)
        if !pw_rec.borrow().is_null() {
            meta["prewarm"] = pw_rec.borrow().clone();
        }
        if ctx.portwatch {
            meta["portwatch"] = json!({"required": format!("{}x{}", portwatch::REQUIRED.0, portwatch::REQUIRED.1), "note": ctx.portwatch_note,
                "frame": pw_frame.map(|(w, h)| json!({"width": w, "height": h})), "error": evidence_error, "evidence_file": evidence_file(ctx)});
            // closest PortWatch: match "closest", the mismatches and the settings used (report run.preset, PORTWATCH_CLOSEST)
            if let (Some(m), Some(r)) = (meta["portwatch"].as_object_mut(), ctx.portwatch_plan.as_object()) {
                m.extend(r.clone());
            }
        }
        meta
    };
    let interim = |mut meta: Value, stage: &str| {
        meta["partial"] = json!(true);
        meta["status"] = json!(stage);
        let _ = std::fs::write(run_dir.join("run.json"), serde_json::to_string_pretty(&meta).unwrap_or_default());
    };
    let video_now = |status: &str, error: &Option<String>, recorder: &Value| json!({"enabled": ctx.video, "status": status, "error": error, "recorder": recorder});
    let recording_status = if recorder.is_some() { "recording (not stopped yet)" } else { video_status.as_str() };
    interim(make_meta(video_now(recording_status, &video_error, &Value::Null), &overlay_status, &overlay_error, &Value::Null, &Value::Null, &failure, watch.as_ref()),
            "closing");

    // ---- close (always: keep the evidence). Every step is bounded; the watchdog is the last resort.
    // Each step is said under the final message with its time so far (the run screen and the
    // overlay tick it), never a still screen while the tools, the recorder and the game stop.
    let close_t0 = Instant::now();
    let final_status = {
        let n = pr.shot_count;
        match &failure {
            None if warmup_pass => st::Status { stage: st::Stage::Done, result: Some(format!("{}. {}", warm_done_line(warm_sum.borrow().as_ref()),
                if ctx.warm_only { "The game closes now." } else { "The game closes now; the measured run starts next." })), ..Default::default() },
            None => st::Status { stage: st::Stage::Done, result: Some(format!("all {n} shot{} recorded. The game will close now.", if n == 1 { "" } else { "s" })), ..Default::default() },
            Some(e) if e == "cancelled" => st::Status { stage: st::Stage::Failed, result: Some("cancelled. The game will close now.".into()), ..Default::default() },
            Some(e) => st::Status { stage: st::Stage::Failed, result: Some(format!("{e}. The game will close now.")), ..Default::default() },
        }
    };
    let close_status = |what: &str| st::Status { waiting_for: Some(what.into()), wait_so_far_s: Some(close_t0.elapsed().as_secs_f64()), ..final_status.clone() };
    macro_rules! closing {
        ($what:expr) => {{
            let what: &str = $what;
            wd.note(what);
            pr.send(RunPhase::Closing, "Closing the game", Some(what.into()), None, None, None, None, close_status(what));
        }};
    }
    pr.send(RunPhase::Closing, "Closing the game", Some("asking the game to close".into()), None, None, None, Some(f(&tmo, "close_graceful_s")),
            close_status("starting"));
    let (external_tools, present_trace) = match ext_tools.take() {
        Some(x) => {
            closing!("stopping PresentMon and nvidia-smi");
            let dir = run_dir.clone();
            let (e, t) = match bounded("external-tools", Duration::from_secs(60), move || x.finish(&dir)) {
                Ok(r) => r,
                Err(why) => {
                    let e = json!({"status": "failed", "reason": why});
                    (json!({"presentmon": e, "present_etw": e, "nvidia_smi": e}), Value::Null)
                }
            };
            ev.ev(json!({"event": "external-tools", "tools": e}));
            for (k, what) in [("presentmon", "PresentMon (displayed frames)"), ("nvidia_smi", "nvidia-smi (GPU clocks, power, memory)")] {
                if let Some(w) = external_tool_warning(what, &e[k]) {
                    pr.warnings.push(w);
                }
            }
            // Bench's own present capture: why it gave no frame times (a start refused on this
            // PC's event layouts included), or what its frame times lack (lost events)
            if let Some(w) = external_tool_warning("Windows present events (per-frame times)", &e["present_etw"]) {
                pr.warnings.push(w);
            } else if let Some(w) = e["present_etw"]["warning"].as_str() {
                // 1.0.23: a session that ended before the run stopped it, in plain words (the
                // stale-session sweep's result is in this event's present_etw.sweep)
                if e["present_etw"]["ended_early_at"].is_number() {
                    pr.warnings.push(format!("Windows present events (Bench's per-frame times) stopped early: {w}. The shots after that use the port's own averages (approximate); the run and every number are kept (report flag PRESENT_EVENTS_GAP)"));
                } else {
                    pr.warnings.push(format!("Windows present events (per-frame times) measured with a gap: {w} (report flag PRESENT_EVENTS_GAP)"));
                }
            }
            (e, t)
        }
        None => (Value::Null, Value::Null),
    };
    readback_stop.store(true, Ordering::SeqCst);
    if let Some(t) = readback.take() {
        closing!("stopping the camera path player");
        match join_bounded(t, Duration::from_secs(10)) {
            Some(r) => {
                let r = r.unwrap_or(json!({}));
                ev.ev(json!({"event": "camera-readback", "samples": r["samples"], "changed_samples": r["changed_samples"], "max_abs_dev": r["max_abs_dev"],
                             "player": r}));
            }
            None => {
                ev.ev(json!({"event": "camera-readback", "error": "the camera path player did not stop within 10 s; left behind"}));
                pr.warnings.push("the camera path player did not stop within 10 s".into());
            }
        }
    }
    *undo.lock().unwrap_or_else(|e| e.into_inner()) = bench_win::camera::UndoPlan::default();
    if let Some(mut p) = pin.take() {
        if proc.running() {
            closing!("putting the camera and clock back");
            let clock_held = p.clock_before.is_some();
            let r = p.restore();
            // report flag CAMERA_NOT_RESTORED reads this event
            let _ = ev.ev(json!({"event": "camera-restore", "ok": r.is_ok(), "error": r.as_ref().err().map(|e| e.to_string())}));
            if let Err(e) = &r {
                pr.warnings.push(format!("the camera was not fully put back after the run: {e} (report flag CAMERA_NOT_RESTORED)"));
            }
            if clock_held {
                let _ = ev.ev(json!({"event": "clock-restored", "ok": r.is_ok(), "flag": p.clock().0, "error": r.err().map(|e| e.to_string())}));
            }
        }
    }
    closing!("unmuting the game");
    mute_stop.store(true, Ordering::SeqCst);
    if join_bounded(muter, Duration::from_secs(5)).is_none() {
        pr.warnings.push("the mute keeper did not stop within 5 s".into());
    }
    let unmute = if proc.running() {
        bounded("unmute", Duration::from_secs(10), move || audio::set_process_mute(pid, false))
            .unwrap_or_else(|why| audio::MuteResult { error: Some(why), ..Default::default() })
    } else {
        audio::MuteResult { error: Some("process gone".into()), ..Default::default() }
    };
    {
        let m = mute_state.lock().unwrap_or_else(|e| e.into_inner());
        ev.ev(json!({"event": "mute", "muted_sessions": m.0, "attempts": m.1, "unmuted_sessions": unmute.sessions, "error": m.2.clone().or(unmute.error.clone())}));
    }
    if let Some(g) = win_guard.take() {
        closing!("giving the game window its minimize box back");
        // bounded inside (2 s); its own window-guard-end event says what was given back
        if !g.stop() {
            ev.ev(json!({"event": "window-guard-end", "error": "the guard did not stop within 2 s (the game window did not answer); left behind"}));
        }
    }
    closing!("asking the game to close");
    // bounded inside: the close request, `close_graceful_s`, then the process is stopped
    let close = winproc::close_gracefully_with(&proc, Duration::from_secs_f64(f(&tmo, "close_graceful_s")), close_method);
    // the overlay showed the final message until the game closed
    if let Some(o) = pr.overlay.take() {
        closing!("closing the overlay");
        if let Some(e) = o.failure() {
            overlay_status = "failed".into();
            ev.ev(json!({"event": "overlay", "status": "failed", "error": e, "note": "turned off; the run went on without it"}));
            pr.warnings.push(format!("the overlay failed and was turned off: {e}"));
            overlay_error = Some(e);
        }
        o.close(); // bounded inside (3 s)
    }
    let mut kill = serde_json::to_value(&close).unwrap_or(json!({}));
    kill["event"] = json!("kill");
    ev.ev(kill);
    bench_win::emergency::disarm_if(fatal_token);
    // 1.0.16: a process the port started (a compile worker, a crash reporter) can hold files of the
    // run folder a moment after the port ended (os error 5 or 32 when the folder is tidied, run of
    // 2026-12-05 11:46): its Job is waited on, bounded; the tidy-up retries as well
    // (resultfile::move_raw). Nothing is stopped here.
    if !proc.wait_all_exited(Duration::from_secs(10)) {
        ev.ev(json!({"event": "port-children", "gone": false, "waited_s": 10,
                     "note": "a process the port started still ran 10 s after the port; the run goes on"}));
    }
    wd.step("after the game closed", post_run_s);
    if ctx.fault.as_deref() == Some(FAULT_HANG_AFTER_CLOSE) {
        // tests only: a post-run call that never returns (defect 23); the watchdog ends the run
        wd.note("test fault: a call that never returns, after the game closed");
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    // the collectors stopped by themselves when the game exited; this collects their counts
    if let Some(mut s) = sampler.take() {
        closing!("stopping the collectors");
        let r = s.stop();
        ev.ev(json!({"event": "sampler", "samples": r["samples"], "interval_s": r["interval_s"], "collectors": r["collectors"]}));
    }
    interim(make_meta(video_now(recording_status, &video_error, &Value::Null), &overlay_status, &overlay_error, &external_tools, &present_trace, &failure,
                      watch.as_ref()), "closed");
    let mut video_result = Value::Null;
    if let Some(r) = recorder.take() {
        closing!("stopping the video recorder");
        // bounded inside (`[video]` stop timeout for the MP4, then the stills); the outer bound
        // covers the stills and a stop that never returned
        let limit = ctx.video_opt.stop_timeout + Duration::from_secs(90);
        let res = match bounded("video-stop", limit, move || r.stop()) {
            Ok(res) => res,
            Err(why) => bench_win::video::VideoResult { status: "failed".into(), error: Some(why), stuck: Some("the recorder's stop".into()),
                                                        path: Some("video.mp4".into()), ..Default::default() },
        };
        video_status = res.status.clone();
        if res.status != "recorded" {
            video_error = res.error.clone().or(Some("recording failed".into()));
            // an MP4 without its index does not play: kept beside the run under another name, so
            // the report does not count it as the run's video
            let mp4 = run_dir.join("video.mp4");
            if !res.mp4_finished && mp4.is_file() {
                let kept = match std::fs::rename(&mp4, run_dir.join(UNFINISHED_MP4)) {
                    Ok(()) => format!(" (the unfinished file is kept as {UNFINISHED_MP4})"),
                    Err(e) => format!(" (the unfinished video.mp4 could not be renamed: {e})"),
                };
                video_error = video_error.map(|e| format!("{e}{kept}"));
            }
            pr.warnings.push(format!("the video recording failed: {}", video_error.clone().unwrap_or_default()));
        } else if res.cost_high {
            pr.warnings.push(format!("the video recorder cost {:.0} % of a core and dropped {} of {} frames (report flag VIDEO_COST_HIGH)",
                                     res.cpu_core_share * 100.0, res.frames_dropped, res.ticks));
        }
        if let (Some(s), "recorded") = (&res.stuck, res.status.as_str()) {
            pr.warnings.push(format!("the video recorder left a thread behind that did not stop ({s}); the MP4 is complete"));
        }
        if let Some(t) = res.start_epoch {
            let marks: Vec<Value> = std::fs::read_to_string(run_dir.join("markers.jsonl")).unwrap_or_default().lines()
                .filter_map(|l| serde_json::from_str(l).ok()).collect();
            let shot_names: Vec<(String, String)> = defs::path_shots(&ctx.path.data).iter()
                .map(|s| (vstr(&s["id"]), s["title"].as_str().map(String::from).unwrap_or_else(|| vstr(&s["id"])))).collect();
            let vm = bench_win::video::video_markers(&marks, t, res.duration_s, &shot_names);
            if !wd.fired() {
                let _ = std::fs::write(run_dir.join("video-markers.json"), serde_json::to_string_pretty(&vm).unwrap_or_default());
            }
        }
        // a measured shot with no still from the window gets one from the video (the last resort)
        if let (Some(doc), Some(t), true) = (stills_doc.as_mut(), res.start_epoch, res.status == "recorded") {
            stills_from_video(doc, &still_segs, &run_dir, t, (res.width, res.height), &ev);
        }
        video_result = serde_json::to_value(&res).unwrap_or(Value::Null);
        ev.ev(json!({"event": "recorder-stopped", "status": res.status, "error": video_error, "frames_written": res.frames_written,
                     "frames_dropped": res.frames_dropped, "cpu_core_share": res.cpu_core_share, "stills": res.stills.len(),
                     "stop_s": res.stop_s, "stuck": res.stuck, "mp4_finished": res.mp4_finished}));
    }
    // every measured shot without a picture is said so, with why (never silently)
    if let Some(doc) = stills_doc.as_mut() {
        let no_video = if video_status == "recorded" { "the video has no frame there".to_string() } else {
            format!("no video to take it from ({}{})", video_status, video_error.as_deref().map(|e| format!(": {e}")).unwrap_or_default())
        };
        let missing = stills_missing(doc, &still_segs, &no_video, &ev);
        if !wd.fired() {
            let _ = std::fs::write(run_dir.join("stills.json"), serde_json::to_string_pretty(&*doc).unwrap_or_default());
        }
        if !missing.is_empty() {
            pr.warnings.push(format!("{} shot(s) have no still: {}", missing.len(), missing.join("; ")));
        }
        let from_video: Vec<String> = doc["shots"].as_array().into_iter().flatten().filter(|r| r["method"] == "video").filter_map(|r| r["shot"].as_str().map(String::from)).collect();
        if !from_video.is_empty() {
            pr.warnings.push(format!("{} shot still(s) came from the video (the game window gave no picture): {}", from_video.len(), from_video.join(", ")));
        }
    }
    if let Some(w) = watch.as_mut() {
        w.poll();
    }

    // ---- collect and record
    wd.note("writing the report");
    // a warm-up pass has no report worth showing: its "Shaders warmed" line stays until the next pass
    let reporting = match (&failure, warmup_pass) {
        (None, true) => st::Status { stage: st::Stage::Done, result: Some(warm_done_line(warm_sum.borrow().as_ref())), ..Default::default() },
        _ => st::Status { stage: st::Stage::Reporting, wait_so_far_s: Some(0.0), ..Default::default() },
    };
    pr.send(RunPhase::Reporting, "Writing the report", None, None, None, None, None, reporting);
    if let Some(p) = play_log.as_ref().filter(|p| p.is_file() && !wd.fired()) {
        let _ = std::fs::copy(p, run_dir.join("play-log.log"));
    }
    let meta = make_meta(video_now(&video_status, &video_error, &video_result), &overlay_status, &overlay_error, &external_tools, &present_trace,
                         &failure, watch.as_ref());
    if wd.fired() {
        // the watchdog already wrote the report and answered for this run
        ev.ev(json!({"event": "late-finish", "note": "the run's own close path finished after the watchdog had ended the run; nothing rewritten"}));
        out.failure = Some(failure.unwrap_or_else(|| "the watchdog ended the run".into()));
        // the watchdog answered for the run: no second start (bench_core::relaunch)
        out.attempt_end = None;
        return out;
    }
    let _ = std::fs::write(run_dir.join("run.json"), serde_json::to_string_pretty(&meta).unwrap_or_default());
    out.graceful = close.graceful;
    out.failure = failure.clone();
    {
        let l = live.lock().unwrap_or_else(|e| e.into_inner());
        out.commit_peak = l.commit_peak.map(|v| (v * 100.0).round() / 100.0);
        out.ws_peak = l.ws_peak.map(|v| (v * 100.0).round() / 100.0);
    }
    // defect 29: a warm-up pass that closed ungracefully (its title ignored the close request) but
    // ran to its end and grew the cache still warmed it: stamped, and the measured run goes on
    if warmup_pass && !close.graceful && failure.is_none() {
        let after = cache_bytes(&ctx.cache_dir);
        out.warm_cache_grew = after > cache_bytes_before;
        ev.ev(json!({"event": "warmup-cache", "graceful": false, "bytes_before": cache_bytes_before, "bytes_after": after,
                     "grew": out.warm_cache_grew, "measured_run": if out.warm_cache_grew { "goes on" } else { "skipped" },
                     "note": "the warm-up did not close gracefully; its cache counts as warmed only when it grew"}));
    }
    // a warm-up pass says how far it got: complete only when it reached its end (route played, queue
    // drained, game closed or cache grown); a failed, cancelled or killed one is "partial"
    // "Warm shaders and run": its warm-up is complete when it reached its end (route, drain) and the
    // game then closed cleanly or the cache grew, whatever became of the measured pass after it
    let wtm_complete = wtm && wtm_warm_done.get() && (close.graceful || cache_bytes(&ctx.cache_dir) > cache_bytes_before);
    let warm_done = if wtm { wtm_complete } else { failure.is_none() && (close.graceful || out.warm_cache_grew) };
    // a measured run keeps a partial or short-run-only warm-up block (the cache is no warmer for it)
    let prior_stamp = bench_win::shadercache::read_stamp(&ctx.cache_dir);
    let prior_partial = if warm_phase { None } else { shadercache::keep_prior_warmup(prior_stamp.as_ref().and_then(|s| s.get("warmup"))) };
    // a short run's warm-up warms only its shots' places: its block says so, unless the cache was
    // already warm for every shot (shadercache::for_shot_set reads it before the next run)
    // (a build with its settings compiled in: its build alone, 1.0.16, real::cache_settings)
    let prior_full_warm = shadercache::full_warm_stamp(prior_stamp.as_ref(), prior_stamp.as_ref().is_some_and(|o| o["layer_exe_sha256"].as_str() == Some(layer_sha.as_str())
        && (bench_core::portwatch::fixed_by_build(&ctx.profile) || o["settings_key"] == shadercache::stamp("", &json!(ctx.settings), "", "")["settings_key"])));
    let set_id = defs::shot_set_of(&ctx.path.data).map(|_| defs::shot_set_id(&ctx.path.data));
    let warm_block_now = if warmup_pass || (wtm && !wtm_complete) {
        let snap = pr.warm.borrow_mut().as_mut().map(|w| w.progress(now(), pr.timed_s.get()));
        let why = (if wtm && wtm_warm_done.get() { None } else { failure.clone() })
            .or_else(|| (!warm_done).then(|| "the game did not close cleanly after the warm-up".to_string()));
        let prior = bench_win::shadercache::read_stamp(&ctx.cache_dir).map(|s| s["warmup"].clone());
        Some(merge_partial(warm_block(warm_done, snap.as_ref().map(|p| p.fraction), snap.as_ref().and_then(|p| p.made), snap.as_ref().and_then(|p| p.made_expected),
                        why.as_deref(), &utc(now())), prior.as_ref(), cache_bytes(&ctx.cache_dir) > 0))
    } else if wtm {
        let i = wtm_info.borrow();
        Some(warm_block(true, Some(1.0), i["shaders_compiled"].as_f64(), i["shaders_expected"].as_f64(), None, &utc(now())))
    } else {
        measured_pass_block(prior_partial, cache_warm_now, set_id.as_deref(), &utc(now()))
    };
    let warm_block_now = if warm_phase { warm_block_now.map(|b| shadercache::mark_shot_set(b, set_id.as_deref(), prior_full_warm)) } else { warm_block_now };
    if (close.graceful && failure.is_none()) || out.warm_cache_grew || (warmup_pass && !warm_done) || wtm {
        let mut st = shadercache::stamp(&layer_sha, &json!(ctx.settings), &prof.id, &utc(now()));
        if let Some(b) = &warm_block_now {
            st["warmup"] = b.clone();
        }
        // where the cache's pipeline list came from (B) and the translator (F): docs/DESIGN.md, "Shader pre-warm"
        let folder_name = run_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        crate::prewarmrun::stamp_extras(&mut st, ctx.prewarm.as_deref(), (failure.is_none() && t0.is_some()) || wtm_complete, &ctx.game_exe, &ctx.cache_dir,
                                        warm_phase, &folder_name);
        let _ = bench_win::shadercache::write_stamp(&ctx.cache_dir, &st);
        // a partial warm-up's cache is no seed for other caches
        if let (Some(p), true) = (ctx.prewarm.as_deref(), !warm_phase || warm_done) {
            crate::prewarmrun::register(&p.registry, &ctx.cache_dir, &prof.id, &utc(now()));
        }
    }
    // which shot or loading phase each raw row belongs to: segment/shot/role/phase columns in the
    // per-frame and sampler CSVs (the collectors have stopped; the per-frame file only once the
    // game has exited)
    let game_gone = !proc.running();
    match runfolder::load(&run_dir, false) {
        Ok(rd) => {
            let w = report::segment_windows(&rd, &ctx.path.data).unwrap_or_default();
            let phases = report::load_marks(&rd).phase_windows();
            let files = bench_core::segcols::annotate_folder(&run_dir, &rd.meta, &w, &phases, game_gone);
            ev.ev(json!({"event": "segment-columns", "columns": bench_core::segcols::COLUMNS, "segments": w.len(), "loading_phases": phases.len(), "files": files}));
            // 1.0.17: shaders the measured pass set up for the first time (the port's "shader
            // translated" lines), where the port prints them; a count above 0 is a warning on the card
            if !warmup_pass {
                if let Some(e) = report::measured_pass_shaders_event(&rd, &w) {
                    ev.ev(e);
                }
            }
        }
        Err(e) => {
            ev.ev(json!({"event": "segment-columns", "skipped": format!("the run folder did not load: {e}")}));
        }
    }
    if t0.is_none() {
        if failure.as_deref().is_some_and(|f| f.starts_with("TITLE_NOT_REACHED")) {
            out.flags.push("TITLE_NOT_REACHED".into());
        }
        // 1.0.25: every run that ends early (a crash, the port closed, a timeout) gets its report as a
        // guard-stopped one does: the port named, the reason first, the memory sampled, the shots
        // "not measured"; a cancel by the user does not (it asked for nothing more)
        let mut reason = failure.clone().unwrap_or_else(|| "the path did not start".into());
        if cancelled() || reason == "cancelled" {
            out.reason = Some(reason);
            return out;
        }
        // the second start crashed as well: its report names both crashes (run_with_relaunch adds
        // the same sentence to the run's message only when it is not there yet)
        let mut failure = failure;
        if let Some(r) = relaunch.filter(|_| out.attempt_end.as_ref().is_some_and(|e| e.ending == bench_core::relaunch::Ending::Crashed)) {
            let also = r.first.crash.also_first();
            reason = format!("{reason} {also}");
            failure = failure.map(|f| format!("{f} {also}"));
            out.failure = failure.clone();
        }
        out.reason = Some(reason.clone());
        out.warm_summary = warm_sum.borrow().clone();
        // a first start that will be started once more: its report waits for the run's final end
        // (the first start's files go into attempt-1 as 1.0.24 keeps them)
        if relaunch.is_none() && out.attempt_end.as_ref().is_some_and(|e| relaunch_allowed(ctx, ctl, e)) {
            out.early_report_due = Some(failure);
            return out;
        }
        early_report(ctx, &run_dir, &mut out, &ev, &reason, failure, warmup_pass);
        return out;
    }
    out.warm_summary = warm_sum.borrow().clone();
    write_report(ctx, &run_dir, &mut out, failure, warmup_pass);
    if ctx.portwatch && !warmup_pass {
        finish_portwatch(ctx, &run_dir, evidence, evidence_shot.as_deref(), evidence_error.as_deref(), &mut out);
    }
    out
}

/// The report of a run that ended early (1.0.25): the `run-ended-early` event (the reason first),
/// then the report as for any run (bench_core::report: RUN_ENDED_EARLY, `run.ended_early`).
fn early_report(ctx: &Ctx, run_dir: &Path, out: &mut Outcome, ev: &EventLog, reason: &str, failure: Option<String>, warmup_pass: bool) {
    ev.ev(json!({"event": "run-ended-early", "t": now(), "kind": early_end_kind(reason), "text": reason}));
    write_report(ctx, run_dir, out, failure, warmup_pass);
}

/// Would this start's end be followed by one more start (1.0.24, [`bench_core::relaunch::decide`]),
/// as far as it is known when the start ends (a failed move of its files is found only later).
fn relaunch_allowed(ctx: &Ctx, ctl: &Arc<RunCtl>, end: &AttemptEnd) -> bool {
    bench_core::relaunch::decide(&relaunch_facts(ctx, ctl, end)).is_ok()
        && ctl.helper_failure.lock().unwrap_or_else(|e| e.into_inner()).is_none()
}

fn relaunch_facts(ctx: &Ctx, ctl: &Arc<RunCtl>, end: &AttemptEnd) -> bench_core::relaunch::Facts {
    bench_core::relaunch::Facts {
        // a Stop pressed while the first start was ending wins over its crash
        ending: if ctl.cancel.load(Ordering::SeqCst) { bench_core::relaunch::Ending::Cancelled } else { end.ending },
        world_reached: end.world_reached, attempt: 1, enabled: bench_core::relaunch::enabled(&ctx.cfg), watchdog_fired: false,
    }
}

/// What ended a run early, from its reason's words (`run-ended-early` `kind`, 1.0.25): "crash"
/// (bench_core::crash), "closed_from_outside", "ended", "timeout" or "failed".
fn early_end_kind(reason: &str) -> &'static str {
    let r = reason.to_ascii_lowercase();
    if r.starts_with("the game crashed") {
        "crash"
    } else if r.contains("closed from outside") {
        "closed_from_outside"
    } else if r.starts_with("the port's process") {
        "ended"
    } else if r.starts_with("title_not_reached") || r.contains("timed out") || r.contains("timeout") {
        "timeout"
    } else {
        "failed"
    }
}

fn add_flag(out: &mut Outcome, code: &str) {
    if !out.flags.iter().any(|f| f == code) {
        out.flags.push(code.into());
    }
}

/// PortWatch, after the report: stamp the picture with the tool's own fps reading (the report's
/// average of the shot it was taken in), save it as `portwatch-evidence.png`, read the saved file's
/// size back and flag a picture that is not 3840x2160 (`PORTWATCH_OUTPUT_NOT_4K`: the game window,
/// scaled by Windows from the port's output; never what makes a run closest) or missing
/// (`PORTWATCH_NO_EVIDENCE`). `portwatch.json` records what was found, with the port's internal
/// and output resolution from its log ([`portwatch::render_seen_in`]).
/// The evidence picture's name: `portwatch-closest-evidence.png` for a closest run, so it can never
/// pass for an exact PortWatch picture.
fn evidence_file(ctx: &Ctx) -> &'static str {
    if ctx.not_exact.is_some() { portwatch::EVIDENCE_FILE_CLOSEST } else { portwatch::EVIDENCE_FILE }
}

fn finish_portwatch(ctx: &Ctx, run_dir: &Path, frame: Option<bench_win::video::FullFrame>, shot: Option<&str>, error: Option<&str>, out: &mut Outcome) {
    // closest when planned so, or when the report found it after the run (DLSS_UNAVAILABLE, the
    // port's log showing another internal resolution): such a picture never passes for an exact
    // PortWatch one. The window's size alone never decides (owner, 2026-12-04: "look as long as
    // internal res is good then i'm good").
    let closest = ctx.not_exact.is_some() || out.pw_closest.is_some();
    let file = if closest { portwatch::EVIDENCE_FILE_CLOSEST } else { portwatch::EVIDENCE_FILE };
    let png = run_dir.join(file);
    let seen = portwatch::render_seen_in(&ctx.profile, run_dir);
    let mut rec = json!({"file": file, "match": if closest { "closest" } else { "exact" }, "required": format!("{}x{}", portwatch::REQUIRED.0, portwatch::REQUIRED.1), "note": ctx.portwatch_note,
                         "shot": shot, "frame_error": error, "gpu_vendor": ctx.gpu_vendor,
                         "internal": seen.as_ref().map(|r| r.render_words()),
                         "output": seen.as_ref().and_then(|r| r.output).map(|(w, h)| format!("{w}x{h}")),
                         "resolution_source": seen.as_ref().map(|_| "the port's log"),
                         "resolution": portwatch::resolution_words(seen.as_ref(), frame.as_ref().map(|f| (f.width, f.height)))});
    if ctx.not_exact.is_none() {
        if let Some(ms) = &out.pw_closest {
            rec["found_after_run"] = json!(true);
            rec["mismatches"] = json!(ms);
        }
    }
    let mut problem: Option<String> = None;
    match frame {
        None => problem = Some(error.unwrap_or("no picture was captured").to_string()),
        Some(mut f) => {
            let shots: Vec<(String, bool, f64)> = out.shots.iter().map(|s| (s.name.clone(), s.valid, s.fps_mean.unwrap_or(0.0))).collect();
            let fps = portwatch::evidence_fps(shot, &shots);
            // the upscaler the run really had: not DLSS when the report found its runtime missing
            let mut used = ctx.settings.clone();
            if ctx.not_exact.is_none() && out.pw_closest.as_ref().is_some_and(|ms| ms.iter().any(|m| m.setting == "upscaler")) {
                used.shift_remove("upscaler");
                used.shift_remove("upscaler_mode");
            }
            let mut text = portwatch::stamp_text(fps, &used, f.width, f.height);
            // the window is not the port's output: the internal and output sizes its log shows
            if let Some(r) = &seen {
                let out = r.output.map(|(w, h)| format!(" \u{2192} {w}\u{d7}{h}")).unwrap_or_default();
                text = format!("{text} \u{b7} internal {}\u{d7}{}{out}", r.render.0, r.render.1);
            }
            if let Some(t) = portwatch::override_stamp(&ctx.gpu_vendor) {
                text = format!("{text} \u{b7} {t}");
            }
            // a closest run's picture says so on its face
            if closest {
                text = format!("{text} \u{b7} {} \u{b7} NOT EXACT", portwatch::CLOSEST_LABEL);
            }
            rec["stamp"] = json!(text);
            rec["fps_average"] = json!(fps);
            rec["frame"] = json!({"width": f.width, "height": f.height});
            rec["meets_4k"] = json!(portwatch::frame_is_4k(f.width, f.height));
            if fps.is_none() {
                problem = Some("no fps was measured in the run to stamp on the picture".into());
            }
            match bench_win::video::stamp_bgra(&mut f.bgra, f.width, f.height, &text)
                .and_then(|_| bench_win::video::write_png_bgra(&png, &f.bgra, f.width, f.height)) {
                Err(e) => problem = Some(format!("the picture could not be saved: {e}")),
                Ok(()) => {
                    // what the saved file says, not what was meant to be saved
                    let saved = bench_win::video::png_size(&png);
                    rec["saved_size"] = json!(saved.map(|(w, h)| json!({"width": w, "height": h})));
                    if saved != Some((f.width, f.height)) {
                        let _ = std::fs::remove_file(&png);
                        problem = Some(format!("the saved file is {saved:?}, not {}x{}", f.width, f.height));
                    } else if !portwatch::frame_is_4k(f.width, f.height) {
                        add_flag(out, portwatch::FLAG_NOT_4K);
                    }
                }
            }
        }
    }
    if let Some(p) = &problem {
        add_flag(out, portwatch::FLAG_NO_EVIDENCE);
        rec["problem"] = json!(p);
    }
    rec["ok"] = json!(problem.is_none() && !closest);
    let _ = std::fs::write(run_dir.join("portwatch.json"), serde_json::to_string_pretty(&rec).unwrap_or_default());
}

/// The report from the run folder: report.json and summary.md (and report-problems.txt when it
/// does not validate), and the outcome's figures from it. Used at the end of a run and by the
/// watchdog.
fn write_report(ctx: &Ctx, run_dir: &Path, out: &mut Outcome, failure: Option<String>, warmup_pass: bool) {
    let built = (|| -> Result<(Value, Vec<String>), String> {
        let rd = runfolder::load(run_dir, true)?;
        let opt = report::BuildOptions { layer: Some(ctx.profile.id.clone()), overrides: Some(ctx.overrides.clone()),
            output: Some(json!({"root_label": ctx.out_label, "run_folder": run_dir.file_name().map(|n| n.to_string_lossy().into_owned())})),
            git_commit: Some(format!("gtavi-bench {}", crate::real::VERSION)), ..Default::default() };
        let src = bench_core::defs::Source::embedded();
        let mut rep = report::build(&rd, &ctx.scenario, &ctx.path, &ctx.preset, &src, &opt)?;
        if ctx.layer_identity.is_object() && rep["provenance"]["layer"].is_object() {
            rep["provenance"]["layer"]["identity"] = ctx.layer_identity.clone();
        }
        // the score (score/1), from the report alone (docs/DESIGN.md, "Score")
        bench_core::score::attach(&mut rep);
        let problems = report::validate(&rep);
        Ok((rep, problems))
    })();
    match built {
        Err(e) => {
            out.reason = Some(match failure {
                Some(f) => format!("{f}; report not built: {e}"),
                None => format!("report not built: {e}"),
            });
        }
        Ok((rep, problems)) => {
            let _ = std::fs::write(run_dir.join("report.json"), serde_json::to_string_pretty(&rep).unwrap_or_default());
            let _ = std::fs::write(run_dir.join("summary.md"), summarize::summarize(&rep));
            out.report = Some(run_dir.join("report.json"));
            // the run's own codes from before the report (TITLE_NOT_REACHED when the title was never
            // reached) stay: 1.0.25 replaced them with the early-end report's (e2e_title)
            let before = std::mem::take(&mut out.flags);
            out.flags = rep["validity"]["flags"].as_array().into_iter().flatten().filter_map(|f| f["code"].as_str().map(String::from)).collect();
            out.flags.extend(before);
            // each warning with its reason (owner, 2026-12-05: no stealth): "CODE: detail"; info flags are
            // left to the report, except where the frame times came from when they are approximate
            // (1.0.17: the port's averages overlapping each shot)
            out.flag_details = rep["validity"]["flags"].as_array().into_iter().flatten()
                .filter(|f| f["severity"] != "info" || f["code"] == "APPROXIMATE_FRAME_TIMES")
                .filter_map(|f| f["code"].as_str().map(|c| match f["detail"].as_str().filter(|d| !d.is_empty()) {
                    Some(d) => format!("{c}: {d}"),
                    None => c.to_string(),
                })).collect();
            out.flags.sort();
            out.flags.dedup();
            out.loading = loading_phases(&rep["run"]["loading"]);
            out.loading_cache = rep["run"]["loading"]["shader_cache_at_launch"].as_str().map(String::from);
            out.shots_total = rep["run_summary"]["shots_total"].as_u64().unwrap_or(0);
            out.shots_valid = rep["run_summary"]["shots_valid"].as_u64().unwrap_or(0);
            out.shots = rep["shots"].as_array().into_iter().flatten().map(|s| {
                let ft = &s["frame_time"];
                ShotResult {
                    name: vstr(&s["id"]), valid: s["valid"].as_bool().unwrap_or(false),
                    frame_time_median_ms: ft["median_ms"].as_f64(), frame_time_p95_ms: ft["p95_ms"].as_f64(),
                    frame_time_p99_ms: ft["p99_ms"].as_f64(), fps_mean: ft["mean_fps"].as_f64(),
                    flags: s["flags"].as_array().into_iter().flatten().map(|f| f.as_str().map(String::from).unwrap_or_else(|| vstr(&f["code"]))).collect(),
                }
            }).collect();
            out.pw_closest = portwatch::report_mismatches(&rep);
            // a report that does not pass its schema check is still the run's report: the problems
            // go to report-problems.txt and the result's message, and never fail a run that
            // completed (a value the schema did not know yet is the tool's fault, not the run's)
            // 1.0.26: the port ended by itself at the end of the run (during the last shot, after
            // it, or while Bench closed it) and every shot has frame times: the run completed, with
            // the report's warning (PORT_CRASHED_AT_END) saying when; that end is no failure (owner,
            // 2026-12-06: "game crashed on closure so it shouldn't say 'test didnt complete'").
            // Only the port's own end is cleared this way (its run step failed because the process
            // was gone): a cancel, the watchdog or a tool error keep their failure.
            let ended = bench_core::report::port_ended_block(&rep)
                .and_then(|b| b["text"].as_str().map(|t| format!("{t} ({})", b["code"].as_str().unwrap_or("PORT_CRASHED_AT_END"))));
            let (failure, step_failed) = match failure {
                Some(f) if ended.is_some() && !warmup_pass
                    && out.attempt_end.as_ref().is_some_and(|e| e.world_reached && e.ending != bench_core::relaunch::Ending::Cancelled) => (None, Some(f)),
                f => (f, None),
            };
            if ended.is_some() && failure.is_none() && !warmup_pass {
                // run.json says so too: completed, the port's end kept as a record (not a failure)
                let p = run_dir.join("run.json");
                if let Some(mut meta) = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
                    meta["status"] = json!("completed");
                    meta["failure"] = Value::Null;
                    meta["port_ended"] = json!({"warning": ended, "step": step_failed});
                    let _ = std::fs::write(&p, serde_json::to_string_pretty(&meta).unwrap_or_default());
                }
            }
            out.ended_at_end = ended;
            out.failure = failure.clone();
            out.ok = failure.is_none() && (warmup_pass || out.shots_valid > 0);
            out.reason = failure.or_else(|| (!out.ok).then(|| format!("no shot was measured: {}", out.flags.join(", "))));
            if !problems.is_empty() {
                let _ = std::fs::write(run_dir.join("report-problems.txt"), problems.join("\n"));
            }
            out.report_problems = problems;
        }
    }
}

/// `[video]` (`[recording] fps` is still read when `[video] fps` is not set).
pub(crate) fn video_options(cfg: &Value) -> bench_win::video::VideoOptions {
    let v = &cfg["video"];
    let d = bench_win::video::VideoOptions::default();
    bench_win::video::VideoOptions {
        fps: v["fps"].as_u64().or_else(|| cfg["recording"]["fps"].as_u64()).map(|f| f.clamp(1, 30) as u32).unwrap_or(d.fps),
        max_width: v["max_width"].as_u64().map(|w| w.clamp(160, 3840) as u32).unwrap_or(d.max_width),
        cost_high_core_share: v["cost_high_core_share"].as_f64().filter(|f| *f > 0.0).unwrap_or(d.cost_high_core_share),
        // tests only (a window on a private desktop cannot be captured by Windows Graphics Capture)
        source: if v["source"].as_str() == Some("window-dc") { bench_win::video::Source::WindowDc } else { d.source },
        ..d
    }
}

/// The input guard for the timed part (see `bench_win::inputguard`): its events go to
/// events.jsonl, and input or focus inside a measured shot becomes the live warning. Real input is
/// never blocked; when the port leaves physical devices out (`real_input_ignored`, e.g.
/// `VICTORY_SCRIPTED_INPUT_ONLY=1`), pads are not watched, since the game cannot read them.
#[allow(clippy::too_many_arguments)]
/// The guard on the game window for the run (bench_win::winguard): minimizing blocked, and a
/// minimized window put back behind the other windows without activation, except in exclusive
/// fullscreen, where a restore without focus brings nothing back (recorded only).
fn start_window_guard(ctx: &Ctx, hwnd: isize, ev: &EventLog) -> bench_win::winguard::WindowGuard {
    use bench_win::winguard::{GuardOptions, WindowGuard};
    let exclusive = ctx.settings.get("window_mode").and_then(|v| v.as_str()).is_some_and(bench_core::defs::exclusive_fullscreen_asked);
    let opt = GuardOptions { auto_restore: !exclusive, no_restore_why: exclusive.then(|| bench_core::defs::EXCLUSIVE_FULLSCREEN_WARNING.to_string()),
                             ..Default::default() };
    let ev = ev.clone();
    WindowGuard::start(hwnd, opt, Arc::new(now), move |e| {
        ev.ev(e);
    })
}

fn start_input_guard(ctx: &Ctx, pid: u32, ev: &EventLog, live: &Arc<Mutex<Live>>) -> bench_win::inputguard::InputGuard {
    use bench_win::inputguard::{InputGuard, Options, WinProbe};
    let ignored = ctx.profile.cap("real_input_ignored").filter(|_| ctx.profile.has("real_input_ignored")).map(vstr);
    let opts = Options { pads: ignored.is_none(), real_input_ignored: ignored, ..Default::default() };
    let probe: Box<dyn bench_win::inputguard::Probe> = match &ctx.input_script {
        Some(s) => Box::new(s.probe()),
        None => Box::new(WinProbe::default()),
    };
    // the shot is the one measured at the input's time, from the measured windows as they ran
    // (Live::measured_shots, recorded by the segment loop of the measured pass): never the planned
    // timeline from t0, which stream gates push back, nor a warm-up's segments
    let (ev, live) = (ev.clone(), live.clone());
    InputGuard::start(pid, probe, opts, Arc::new(now), move |e| {
        ev.ev(e.clone());
        let t = e["t"].as_f64().unwrap_or(0.0);
        let kind = e["kind"].as_str().unwrap_or("");
        let mut l = live.lock().unwrap_or_else(|p| p.into_inner());
        let Some((n, name)) = measured_shot_at(&l.measured_shots, t) else { return };
        let note = match kind {
            "input" => format!("your input reached the game in shot {n} ({name})"),
            "focus" if e["foreground"] == json!(true) => format!("the game window came to the front in shot {n} ({name}): don't touch it"),
            _ => return,
        };
        // an input note is never replaced by a focus note
        if kind == "input" || !l.input_note.as_deref().is_some_and(|x| x.starts_with("your input")) {
            l.input_note = Some(note);
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn wait_with_progress(until: f64, proc: &winproc::Launched, cancelled: &dyn Fn() -> bool, pr: &Progress, t0: f64, fixed_end: f64,
                      seg: &defs::TimelineEntry, shot_ids: &[String], timeline: &[defs::TimelineEntry], warmup: bool,
                      pin_lost: &dyn Fn() -> Option<String>) -> Result<(), Option<String>> {
    let mut last = Instant::now() - Duration::from_secs(2);
    loop {
        let left = until - now();
        if left <= 0.0 {
            return Ok(());
        }
        if !proc.running() || cancelled() {
            return Err(None);
        }
        if last.elapsed() >= Duration::from_millis(250) {
            last = Instant::now();
            // the camera pin, every 250 ms: lost means the run stops (a process gone is reported
            // as that, not as a lost pin)
            if let Some(why) = pin_lost() {
                return Err(if proc.running() { Some(why) } else { None });
            }
            let el = now() - t0;
            let shot = seg.shot.as_ref().and_then(|s| shot_ids.iter().position(|x| x == s)).map(|i| i as u32);
            let status = segment_status(el, fixed_end, seg, shot, shot_ids, timeline, &pr.shot_names);
            pr.send(RunPhase::Measuring, if warmup { "Warming up shaders" } else { "Measuring" },
                Some(format!("{} ({})", seg.id, if seg.measured { "measured" } else { seg.role.as_str() })), shot,
                Some((el / fixed_end.max(0.001)).clamp(0.0, 1.0)), Some((fixed_end - el).max(0.0)), None, status);
        }
        std::thread::sleep(Duration::from_secs_f64(left.min(0.05)));
    }
}

/// A cut made to a segment's wait in a warm-up pass.
struct SegCut {
    saved_s: f64,
    /// A still shot ended early (else an unmeasured hold shortened, or a move played faster).
    still: bool,
    /// A moving shot played faster for a while.
    moved: Option<MoveFast>,
}

/// How a moving shot's faster play went.
struct MoveFast {
    /// Host seconds the shot took, of which at the faster rate.
    played_s: f64,
    fast_s: f64,
    /// Switches between 1x and the faster rate.
    changes: u32,
    /// The shot's planned length less `played_s`.
    saved_s: f64,
}

/// A warm-up's moving shot to its end (the timeline reaching `seg.end`): its path plays
/// `move_fast_rate` times faster while the port has made no shader for `move_quiet_s`, at 1x again
/// as soon as one is made or being made (bench_core::warmskip::move_rate), checked every 250 ms.
/// The path player follows the timeline's rate ([`bench_win::camera::TimelineClock::set_rate`]),
/// so every view of the path is drawn; the camera pin is checked as in [`wait_with_progress`].
/// `Ok(None)`: it played at 1x throughout.
#[allow(clippy::too_many_arguments)]
fn wait_move_fast(c: &bench_core::warmskip::SkipCfg, seg_wall_start: f64, tlc: &bench_win::camera::TimelineClock, proc: &winproc::Launched,
                  cancelled: &dyn Fn() -> bool, pr: &Progress, fixed_end: f64, seg: &defs::TimelineEntry, shot_ids: &[String],
                  timeline: &[defs::TimelineEntry], pin_lost: &dyn Fn() -> Option<String>) -> Result<Option<SegCut>, Option<String>> {
    let activity = |_: f64| pr.warm.borrow().as_ref().map(|w| w.est.activity()).unwrap_or_default();
    let m = play_move_fast(c, seg_wall_start, seg, tlc, activity,
                           |until, t0| wait_with_progress(until, proc, cancelled, pr, t0, fixed_end, seg, shot_ids, timeline, true, pin_lost))?;
    Ok((m.changes > 0).then_some(SegCut { saved_s: m.saved_s, still: false, moved: Some(m) }))
}

/// [`wait_move_fast`]'s work, with the compile signal at a host time (`activity`) and the wait
/// (`wait(until, t0)`) given: plays `seg` to its end, faster while quiet. The timeline is back at
/// 1x when it returns, error or not.
fn play_move_fast<E>(c: &bench_core::warmskip::SkipCfg, seg_wall_start: f64, seg: &defs::TimelineEntry, tlc: &bench_win::camera::TimelineClock,
                     activity: impl Fn(f64) -> bench_core::warmskip::Activity, wait: impl FnMut(f64, f64) -> Result<(), E>) -> Result<MoveFast, E> {
    let start = now();
    let tl_start = tlc.at(start).min(seg.end);
    let (mut rate, mut fast_s, mut changes, mut last) = (1.0f64, 0.0f64, 0u32, start);
    let r = move_fast_loop(seg, tlc, |n| {
        if rate > 1.0 {
            fast_s += n - last;
        }
        last = n;
        let want = bench_core::warmskip::move_rate(c, &activity(n), seg_wall_start, n);
        if want != rate && tlc.set_rate(n, want) {
            rate = want;
            changes += 1;
        }
    }, wait);
    // the next segment starts at 1x, whatever happened
    tlc.set_rate(now(), 1.0);
    r?;
    let played_s = now() - start;
    Ok(MoveFast { played_s, fast_s, changes, saved_s: ((seg.end - tl_start) - played_s).max(0.0) })
}

/// The loop of [`wait_move_fast`]: waits in steps of at most 250 ms (`wait(until, t0)`, `t0` the
/// host time of timeline 0 for progress) until the timeline reaches `seg.end`, calling `tick(now)`
/// after each step (where the rate is chosen).
fn move_fast_loop<E>(seg: &defs::TimelineEntry, tlc: &bench_win::camera::TimelineClock, mut tick: impl FnMut(f64),
                     mut wait: impl FnMut(f64, f64) -> Result<(), E>) -> Result<(), E> {
    loop {
        let n = now();
        let end_wall = tlc.wall(seg.end);
        if n >= end_wall || tlc.at(n) >= seg.end {
            return Ok(());
        }
        wait((n + 0.25).min(end_wall), n - tlc.at(n))?;
        let n2 = now();
        if tlc.at(n2) >= seg.end {
            return Ok(());
        }
        tick(n2);
    }
}

/// [`wait_with_progress`] to a segment's end with the warm-up's shortcuts (bench_core::warmskip):
/// an unmeasured hold ends after `settle_kept` seconds; a still shot ends when the port has made no
/// shader for `still_quiet` seconds (no signal: its full length). The timeline then jumps to the
/// segment's end so the next segment starts at once. `Ok(None)`: the full wait ran.
#[allow(clippy::too_many_arguments)]
fn wait_with_cut(until: f64, seg_wall_start: f64, settle_kept: Option<f64>, still_quiet: Option<f64>, _seg_len: f64, tlc: &bench_win::camera::TimelineClock,
                 proc: &winproc::Launched, cancelled: &dyn Fn() -> bool, pr: &Progress, fixed_end: f64, seg: &defs::TimelineEntry, shot_ids: &[String],
                 timeline: &[defs::TimelineEntry], pin_lost: &dyn Fn() -> Option<String>) -> Result<Option<SegCut>, Option<String>> {
    let t0 = || tlc.t0 + tlc.offset();
    let cut = |still: bool, note: &str| {
        let el = now() - t0();
        let shot = seg.shot.as_ref().and_then(|s| shot_ids.iter().position(|x| x == s)).map(|i| i as u32);
        pr.send(RunPhase::Measuring, "Warming up shaders", Some(format!("{} ({note})", seg.id)), shot, Some((el / fixed_end.max(0.001)).clamp(0.0, 1.0)),
            Some((fixed_end - el).max(0.0)), None, segment_status(el, fixed_end, seg, shot, shot_ids, timeline, &pr.shot_names));
        Some(SegCut { saved_s: tlc.skip_to(now(), seg.end), still, moved: None })
    };
    if let Some(kept) = settle_kept {
        let target = (seg_wall_start + kept).min(until);
        wait_with_progress(target, proc, cancelled, pr, t0(), fixed_end, seg, shot_ids, timeline, true, pin_lost)?;
        return Ok(cut(false, "settle shortened"));
    }
    let Some(quiet_s) = still_quiet else { return Ok(None) };
    loop {
        let step = (now() + 0.25).min(until);
        wait_with_progress(step, proc, cancelled, pr, t0(), fixed_end, seg, shot_ids, timeline, true, pin_lost)?;
        if now() >= until {
            return Ok(None);
        }
        let a = pr.warm.borrow().as_ref().map(|w| w.est.activity());
        if a.is_some_and(|a| bench_core::warmskip::still_quiet(&a, seg_wall_start, now(), quiet_s)) {
            return Ok(cut(true, "no new shaders, next shot"));
        }
    }
}

/// The overlay status of the timed part at `el` s after t0: a shot, an unmeasured segment (with
/// the next shot), or the scouting survey (never counted as a shot).
fn segment_status(el: f64, fixed_end: f64, seg: &defs::TimelineEntry, shot: Option<u32>, shot_ids: &[String], timeline: &[defs::TimelineEntry],
                  names: &[String]) -> st::Status {
    let n = shot_ids.len() as u32;
    let total = Some((fixed_end - el).max(0.0));
    if seg.role == "scout" {
        let scouts: Vec<&defs::TimelineEntry> = timeline.iter().filter(|e| e.role == "scout").collect();
        let i = scouts.iter().position(|e| e.id == seg.id && e.start == seg.start).unwrap_or(0);
        let scout_end = scouts.last().map(|e| e.end).unwrap_or(fixed_end);
        return st::Status { stage: st::Stage::Scouting, total_left_s: total,
            scout: Some(st::Scout { n: i as u32 + 1, of: scouts.len() as u32, what: st::scout_what(&seg.id), left_s: (scout_end - el).max(0.0) }), ..Default::default() };
    }
    let name = |i: u32| names.get(i as usize).cloned().unwrap_or_default();
    let next = (!seg.measured).then(|| timeline.iter().find(|e| e.start >= seg.start && e.measured && e.role != "scout")
        .and_then(|e| e.shot.as_ref().and_then(|s| shot_ids.iter().position(|x| x == s)).map(|i| (i as u32, e.start)))).flatten();
    st::Status { stage: st::Stage::Measuring, total_left_s: total, segment: Some(st::Segment {
        shot: shot.filter(|_| seg.measured).map(|i| (i + 1, n)), shot_name: shot.map(name).unwrap_or_default(), measured: seg.measured,
        role: seg.role.clone(), id: seg.id.clone(), left_s: (seg.end - el).max(0.0), len_s: seg.end - seg.start,
        moving: seg.kind == "move" || seg.keyframes.is_some(),
        next_shot: next.map(|(i, _)| (i + 1, n)), next_name: next.map(|(i, _)| name(i)).unwrap_or_default(), next_in_s: next.map(|(_, s)| (s - el).max(0.0)).unwrap_or(0.0),
    }), ..Default::default() }
}

/// The camera setup's status (ready to the shots' start).
fn camera_setup_status(since: f64) -> st::Status {
    st::Status { stage: st::Stage::CameraSetup, wait_so_far_s: Some((now() - since).max(0.0)), wait: Some(countdown::WaitKind::Camera), ..Default::default() }
}

/// 1.0.26: the measured pass's start after the warm-up in the same process: the camera setup's
/// place in the countdown, but said as what it is (the camera, the clock and the time of day are
/// kept from the warm-up; only the frame-time tools start).
fn measured_start_status(since: f64) -> st::Status {
    st::Status { camera_kept: true, ..camera_setup_status(since) }
}

/// Run a blocking step on a scoped thread while this thread sends `status()` every 250 ms, so the
/// overlay and TOTAL TIME LEFT never freeze while it runs.
/// `cancelled` is polled meanwhile and raises `stop`, which the work checks to end early.
fn pumped<T: Send>(pr: &Progress, phase: RunPhase, label: &str, status: &dyn Fn() -> st::Status, cancelled: &dyn Fn() -> bool, stop: &AtomicBool,
                   work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|sc| {
        let h = sc.spawn(work);
        while !h.is_finished() {
            if cancelled() {
                stop.store(true, Ordering::SeqCst);
            }
            pr.send(phase, label, None, None, None, None, None, status());
            std::thread::sleep(Duration::from_millis(250));
        }
        match h.join() {
            Ok(v) => v,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// The streaming gates the path loop will wait at, per timeline segment (`countdown::stream_gates`
/// over the camera plan's world positions, as the pin's `focus_world` computes them); none
/// without a camera map focus.
fn planned_gates(timeline: &[defs::TimelineEntry], plan: &campath::CameraPlan, cmap: Option<&bench_win::camera::CameraMap>, min_move_m: f64) -> Vec<bool> {
    let Some((m, focus)) = cmap.and_then(|m| m.focus.as_ref().map(|f| (m, f))) else { return vec![false; timeline.len()] };
    let worlds: Vec<(Option<[f32; 3]>, Option<[f32; 3]>)> = timeline.iter().map(|seg| {
        let at = |end: bool| -> Option<[f32; 3]> {
            let f = match &plan.segs.iter().find(|p| p.id == seg.id && p.start == seg.start)?.plan {
                campath::SegPlan::Hold(Some(f)) => *f,
                campath::SegPlan::Move(mv) => mv.at(if end { seg.end - seg.start } else { 0.0 }),
                _ => return None,
            };
            bench_win::camera::frame_world(&f, m.frame.position_floats, focus.sector_m)
        };
        (at(false), at(true))
    }).collect();
    countdown::stream_gates(&worlds, min_move_m)
}

/// Why a wait that stopped early (`sleep_until` and the like) ended: "cancelled" when Stop was
/// pressed (the run's cancelled path: no crash check on a game that is still running), else
/// `exited`.
fn stop_reason(cancelled: bool, exited: &str) -> String {
    if cancelled { "cancelled".into() } else { exited.into() }
}

fn sleep_until(t: f64, proc: &winproc::Launched, cancelled: &dyn Fn() -> bool) -> Result<(), ()> {
    loop {
        let left = t - now();
        if left <= 0.0 {
            return Ok(());
        }
        if !proc.running() || cancelled() {
            return Err(());
        }
        std::thread::sleep(Duration::from_secs_f64(left.min(0.05)));
    }
}

/// The title image's base in the started process, for the camera map's address sites. First the
/// layer-independent way (the loaded image whose bytes match the map's originals, found among the
/// process's modules and PE headers), then the port's own log line (`[camera] base_log_regex`).
/// Retried for up to 10 s (the title may still be mapping).
/// Stop (`stopped`) ends the retries ("cancelled").
fn image_base(m: &bench_win::camera::CameraMap, pid: u32, play_log: Option<&Path>, regex: &str, ev: &EventLog, stopped: &dyn Fn() -> bool) -> Result<u64, String> {
    let mut last = String::new();
    for _ in 0..50 {
        if stopped() {
            return Err("cancelled".into());
        }
        match bench_win::camera::locate_title_image(m, pid) {
            Ok(loc) => {
                let from_log = play_log.and_then(|p| base_from_log(p, regex));
                ev.ev(json!({"event": "title-image", "base": format!("{:#x}", loc.base), "how": loc.how, "examined": loc.examined, "matches": loc.matches,
                             "log_base": from_log.map(|b| format!("{b:#x}")), "log_agrees": from_log.map(|b| b == loc.base)}));
                return Ok(loc.base);
            }
            Err(e) => last = e.to_string(),
        }
        if let Some(b) = play_log.and_then(|p| base_from_log(p, regex)) {
            ev.ev(json!({"event": "title-image", "base": format!("{b:#x}"), "how": "port log", "locate_error": last}));
            return Ok(b);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    ev.ev(json!({"event": "title-image", "base": null, "error": last}));
    Err(format!("the title image was not found in the process: {last}; cannot pin the camera"))
}

fn base_from_log(log: &Path, regex: &str) -> Option<u64> {
    if regex.is_empty() {
        return None;
    }
    let rx = regex::Regex::new(regex).ok()?;
    let text = std::fs::read(log).ok()?;
    let text = String::from_utf8_lossy(&text);
    for line in text.lines().take(4000) {
        let line = bench_core::framelogs::strip_ansi(line);
        if let Some(m) = rx.captures(&line) {
            return u64::from_str_radix(m.get(1)?.as_str().trim_start_matches("0x"), 16).ok();
        }
    }
    None
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    if !src.is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("{} is not a folder", src.display())));
    }
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let p = e.path();
        if e.file_type()?.is_dir() {
            copy_tree(&p, &dst.join(e.file_name()))?;
        } else {
            std::fs::copy(&p, dst.join(e.file_name()))?;
        }
    }
    Ok(())
}

/// SHA-256 of every file of the save copy (relative paths) and one hash over that list (as Python).
fn save_manifest(folder: &Path, name: &str, bundled: bool) -> Value {
    let mut files = vec![];
    let mut stack = vec![folder.to_path_buf()];
    let mut all = vec![];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().filter_map(|e| e.ok()) {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                all.push(p);
            }
        }
    }
    all.sort();
    let mut whole = String::new();
    let mut settings = Value::Null;
    for p in all {
        let rel = p.strip_prefix(folder).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let data = std::fs::read(&p).unwrap_or_default();
        let sha = bench_win::clues::sha256_hex(&data);
        whole.push_str(&format!("{sha}  {rel}\n"));
        if rel.ends_with("storage/settings/settings.xml") {
            settings = json!(sha);
        }
        files.push(json!({"path": rel, "bytes": data.len(), "sha256": sha}));
    }
    json!({"name": name, "source": if bundled { "bundled" } else { "configured" }, "sha256": bench_win::clues::sha256_hex(whole.as_bytes()),
           "settings_xml_sha256": settings, "files": files})
}

fn stat(vals: &[f64], nd: usize, lowest: bool) -> Value {
    if vals.is_empty() {
        return if lowest { json!({"status": "not_measured", "median": null, "lowest": null, "samples": 0}) }
               else { json!({"status": "not_measured", "median": null, "peak": null, "samples": 0}) };
    }
    let r = |v: f64| bench_core::pyfmt::round(v, nd);
    let med = bench_core::pyfmt::median(vals);
    if lowest {
        json!({"status": "measured", "median": r(med), "lowest": r(vals.iter().cloned().fold(f64::INFINITY, f64::min)), "samples": vals.len()})
    } else {
        json!({"status": "measured", "median": r(med), "peak": r(vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max)), "samples": vals.len()})
    }
}

/// Host state before the test (secondary, machine-wide): `collectors.summarize_pretest` of the Python tool.
fn pretest_summary(seconds: f64, tick: &mut dyn FnMut(&collectors::HostSample, f64)) -> Value {
    let samples = collectors::pretest_samples_with(seconds, 1.0, tick).unwrap_or_default();
    let col = |f: &dyn Fn(&collectors::HostSample) -> Option<f64>| samples.iter().filter_map(f).collect::<Vec<f64>>();
    let mib = (1u64 << 20) as f64;
    let mut disks: Vec<String> = samples.iter().flat_map(|s| s.disk_read_bytes_per_s.keys().cloned()).collect();
    disks.sort();
    disks.dedup();
    let mut d = serde_json::Map::new();
    let letters = if disks.is_empty() { Default::default() } else { collectors::disk_letters() };
    for k in &disks {
        d.insert(collectors::disk_name_with_letters(k, &letters), json!({
            "read_mib_per_s": stat(&col(&|s| Some(s.disk_read_bytes_per_s.get(k).copied().unwrap_or(0.0) / mib)), 2, false),
            "write_mib_per_s": stat(&col(&|s| Some(s.disk_write_bytes_per_s.get(k).copied().unwrap_or(0.0) / mib)), 2, false),
            "queue": stat(&col(&|s| Some(s.disk_queue.get(k).copied().unwrap_or(0.0))), 1, false),
        }));
    }
    let top = |get: &dyn Fn(&collectors::HostSample) -> &Vec<(String, f64)>, nd: usize| {
        let mut m: IndexMap<String, Vec<f64>> = IndexMap::new();
        for s in &samples {
            for (n, v) in get(s) {
                m.entry(n.split('#').next().unwrap_or("").to_string()).or_default().push(*v);
            }
        }
        let mut v: Vec<(String, f64)> = m.into_iter().map(|(k, v)| (k, bench_core::pyfmt::median(&v))).collect();
        v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        v.into_iter().take(5).map(|(k, m)| json!({"name": k, "median": bench_core::pyfmt::round(m, nd)})).collect::<Vec<_>>()
    };
    json!({
        "label": "before test (secondary: machine-wide, not the game)",
        "window_s": seconds, "samples": samples.len(),
        "available_physical_mib": stat(&col(&|s| s.available_physical_mib), 0, true),
        "commit_headroom_mib": stat(&col(&|s| s.commit_headroom_mib), 0, true),
        "cpu_total_pct": stat(&col(&|s| s.cpu_total_pct), 1, false),
        "cpu_busiest_core_pct": stat(&col(&|s| s.cpu_core_pct.values().cloned().fold(None, |a: Option<f64>, v| Some(a.map_or(v, |a| a.max(v))))), 1, false),
        "gpu_3d_utilisation_pct": stat(&col(&|s| s.gpu_3d_utilisation_pct), 1, false),
        "gpu_dedicated_in_use_mib": stat(&col(&|s| s.gpu_dedicated_in_use_mib), 0, false),
        "disks": d,
        "top_processes_cpu_pct": top(&|s| &s.top_cpu, 1),
        "top_processes_private_ws_mib": top(&|s| &s.top_private_ws_mib, 0),
    })
}

/// The preflight gates: defaults, the scenario's `[gates]`, then config `[run]` (where older
/// examples put them), then config `[gates]` (preferred). Unknown keys are ignored, among them the
/// removed memory floors and quiet-window settings of older files.
pub(crate) fn merged_gates(scenario: Option<&Value>, cfg: &Value) -> gates::Gates {
    let g = gates::Gates::default();
    let mut gv = serde_json::to_value(&g).unwrap_or(json!({}));
    for src in [scenario, cfg.get("run"), cfg.get("gates")] {
        for (k, v) in src.and_then(|x| x.as_object()).into_iter().flatten() {
            if gv.get(k).is_some() {
                gv[k] = v.clone();
            }
        }
    }
    serde_json::from_value::<gates::Gates>(gv).unwrap_or(g)
}

/// Whether a pass measures the PC and reads the system specs before the launch: measured passes only.
/// The end of a warm-up pass in a few words: "Shaders warmed · 563 shaders · 9 min 24 s" (the
/// shader count only when the port logs a running total). Said when the pass ends, in the app and
/// the overlay, so a good end is never mistaken for an error.
pub(crate) fn warm_done_line(summary: Option<&Value>) -> String {
    let mut parts = vec!["Shaders warmed".to_string()];
    if let Some(sm) = summary.filter(|s| s["status"] == "measured") {
        if let Some(n) = sm["compiles"]["made_total"].as_f64().filter(|n| *n >= 1.0) {
            parts.push(format!("{n:.0} shaders"));
        }
        if let Some(d) = sm["duration_s"].as_f64() {
            parts.push(st::min_s(d));
        }
    }
    parts.join(" \u{b7} ")
}

/// What the run screen says about a helper tool (PresentMon, nvidia-smi) after the run: only a tool
/// that was started and broke is a warning. One that is not installed, switched off or not allowed
/// is already in the report's flags, so repeating it as the game closes would look like an error
/// at the end of a good run.
pub(crate) fn external_tool_warning(what: &str, info: &Value) -> Option<String> {
    (info["status"] == "failed").then(|| format!("{what} not measured: {}", info["reason"].as_str().unwrap_or("")))
}

fn measures_pc(warmup_pass: bool) -> bool {
    !warmup_pass
}

/// The PC-measurement seconds the total-time estimate counts: none for a warm-up pass.
fn clock_pretest_s(pretest_s: f64, warmup_pass: bool) -> f64 {
    if measures_pc(warmup_pass) { pretest_s } else { 0.0 }
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    fn profile(id: &str) -> layers::Profile {
        let src = defs::Source::embedded();
        layers::load_profiles(&src).unwrap().get(id).unwrap_or_else(|| panic!("no profile {id}")).clone()
    }

    fn scenario() -> Value {
        defs::load_scenario("standard", &defs::Source::embedded()).unwrap().data
    }

    #[test]
    fn a_port_with_no_key_file_says_press_a_before_the_run() {
        // a port with no key file (here victory-locked with its key file taken away): the user
        // presses A, said before Run
        let mut none = profile("victory-locked");
        none.data["capabilities"]["key_file_input"] = json!("");
        let w = press_a_warning(&none, &scenario()).expect("a press-A warning");
        assert_eq!(w["code"], PRESS_A_YOURSELF);
        assert_eq!(w["text"], "Press A on the title screen yourself: Bench cannot press it (this port takes no key file)");
        // the same words the run shows on the title screen
        assert_eq!(w["text"], press_a_text("this port takes no key file"));
        // 1.0.15: Arbor-mix's locked release takes the key file through a lower-case variable:
        // Bench presses, and says the user does when the build's log never shows it taken
        let w = press_a_warning(&profile("victory-locked"), &scenario()).expect("the key-file note");
        assert_eq!(w["code"], KEY_FILE_UNCONFIRMED);
        assert_eq!(w["text"], key_file_unconfirmed_text());
        assert!(vstr(&w["text"]).starts_with("Bench presses A") && vstr(&w["text"]).contains("press A on the title screen yourself"), "{w}");
        // VIctory's key file presses it; a scenario with no boot press needs none
        assert!(press_a_warning(&profile("victory"), &scenario()).is_none());
        assert!(press_a_warning(&profile("victory-locked"), &json!({"navigation": {"boot_press": []}})).is_none());
    }

    /// larp (no key file): its own timed pad script presses, so no title-press warning at all:
    /// neither "the port presses A itself" (owner, 2026-12-06: removed) nor "press A yourself"
    #[test]
    fn a_port_that_presses_a_itself_gets_no_title_press_warning() {
        assert!(self_title_press(&profile("larp")).is_some());
        assert!(press_a_warning(&profile("larp"), &scenario()).is_none());
    }

    /// Bench's own memory press is planned only when the profile enables it and the camera map has
    /// a measured entry; a gate line with no play log is said, never a silent press without it.
    #[test]
    fn the_memory_press_needs_the_profile_and_a_measured_map_entry() {
        let shipped: bench_win::camera::CameraMap = serde_json::from_str(include_str!("../../../maps/camera-map-1.0.2.1-worldfocus.json")).unwrap();
        assert!(shipped.title_press.is_none(), "no title_press entry is shipped until one is measured in game");
        let larp = profile("larp");
        assert_eq!(larp.data.pointer("/title_press/memory"), Some(&json!(true)));
        assert!(MemPress::plan(&larp, Some(&shipped), None, 1).is_none(), "no entry: nothing changes");
        let mut measured = shipped.clone();
        measured.title_press = Some(serde_json::from_value(json!({"field": {"va": "0x140001000"}, "size": 1, "value": "04", "measured": "test"})).unwrap());
        measured.validate().unwrap();
        let e = MemPress::plan(&larp, Some(&measured), None, 1).expect("enabled").err().expect("no play log for larp's gate");
        assert!(e.contains("the title gets its input"), "{e}");
        let log = std::env::temp_dir().join("gtavi-bench-mempress-plan.txt");
        let m = MemPress::plan(&larp, Some(&measured), Some(&log), 7).expect("enabled").expect("planned");
        assert_eq!((m.pid, m.preferred), (7, 0x1_4000_0000));
        assert_eq!(m.gate.as_ref().map(|g| g.marker()), Some("pipelines: every queued one is made, the title gets its input"));
        assert!(MemPress::plan(&profile("victory"), Some(&measured), Some(&log), 7).is_none(), "a port that does not enable it");
        // an unmeasured entry is refused by the map itself
        let mut guessed = measured.clone();
        guessed.title_press.as_mut().unwrap().measured = String::new();
        assert!(guessed.validate().is_err());
    }

    /// 1.0.15: presses wait for the play log's "taken" line; without it within the grace, the key
    /// file is not taken (the user presses); a profile without the marker is taken at once.
    #[test]
    fn a_key_file_is_taken_only_when_the_play_log_says_so() {
        let d = std::env::temp_dir().join(format!("gtavi-bench-keys-taken-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let log = d.join("play.log");
        std::fs::write(&log, "# console=series-x build=release switches: VICTORY_LOCKED=Arbor-mix PortWatch\n").unwrap();
        let marker = Some("keys are read from a file as it grows".to_string());
        // not there yet: held, then not taken once the grace is over
        let kt = KeysTaken::new(marker.clone(), Some(log.clone()));
        assert!(!kt.ready(100.0) && kt.news().is_none());
        assert!(!kt.ready(100.0 + KEYS_TAKEN_GRACE_S - 1.0) && !kt.not_taken());
        assert!(!kt.ready(100.0 + KEYS_TAKEN_GRACE_S) && kt.not_taken());
        assert_eq!(kt.news(), Some(KeysTakenState::NotTaken));
        assert_eq!(kt.news(), None, "told once");
        assert!(kt.why().contains("keys are read from a file as it grows"), "{}", kt.why());
        // the line comes while a press waits: taken, and the press goes
        let kt = KeysTaken::new(marker.clone(), Some(log.clone()));
        assert!(!kt.ready(200.0));
        std::fs::write(&log, "x\n2026-12-05T08:15:36Z  INFO victory_hle::modules::gameinput::host: keys are read from a file as it grows (VICTORY_KEYS_FILE) file=C:\\Users\\Alex\\r1/keys.txt\n").unwrap();
        assert!(!kt.ready(200.2), "read at most twice a second");
        assert!(kt.ready(200.6));
        assert_eq!(kt.news(), Some(KeysTakenState::Taken));
        assert!(kt.ready(500.0) && !kt.not_taken(), "taken for good");
        // no play log at all: not taken after the grace, and said so
        let kt = KeysTaken::new(marker, None);
        assert!(!kt.ready(0.0) && !kt.ready(KEYS_TAKEN_GRACE_S));
        assert!(kt.not_taken() && kt.why().contains("no play log"));
        // a profile without the marker (every other port): taken, nothing to tell
        let kt = KeysTaken::new(None, None);
        assert!(kt.ready(0.0) && kt.news().is_none());
        // the profiles: only the locked build names the line
        assert!(keys_taken_marker(&profile("victory-locked")).is_some_and(|m| m == "keys are read from a file as it grows"));
        assert!(keys_taken_marker(&profile("victory")).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn frame_times_without_administrator_rights_are_said_before_the_run() {
        for id in ["victory", "victory-locked"] {
            assert!(frame_log_warning(&profile(id), true).is_none(), "{id}: with the rights, nothing to say");
        }
        // the locked build logs no frames: 5 s averages only
        let w = frame_log_warning(&profile("victory-locked"), false).unwrap();
        assert_eq!(w["code"], "NO_FRAME_TIMES");
        assert!(vstr(&w["text"]).contains("5-second averages") && vstr(&w["text"]).contains("administrator"), "{w}");
        // VIctory logs every frame: only the PresentMon-format log is missing
        let w = frame_log_warning(&profile("victory"), false).unwrap();
        assert_eq!(w["code"], "NO_FRAME_TIME_LOG");
        assert!(vstr(&w["text"]).contains("Frame times still come from the port's own log"), "{w}");
    }

    /// 1.0.19 review: a present-event layout this Windows describes differently was said only after
    /// the run. The plan says it before Run, with what the run measures instead; a warning only.
    #[test]
    fn a_present_event_layout_mismatch_is_a_warning_before_run() {
        assert!(present_layout_warning(&profile("victory"), &[]).is_none(), "matching layouts: nothing to say");
        let probs = vec!["DxgKrnl 184 (Present) v1: not in the manifest (has v2)".to_string(), "Win32k 46 (TokenStateChanged): no event information".to_string()];
        let w = present_layout_warning(&profile("victory-locked"), &probs).unwrap();
        assert_eq!(w["code"], "PRESENT_EVENTS_LAYOUT");
        let t = vstr(&w["text"]);
        assert!(t.contains("DxgKrnl 184 (Present) v1: not in the manifest (has v2), and 1 more"), "{t}");
        assert!(t.contains("even as administrator") && t.contains("5-second averages"), "{t}");
        let t = vstr(&present_layout_warning(&profile("victory"), &probs).unwrap()["text"]);
        assert!(t.contains("Frame times still come from the port's own log"), "{t}");
        // never a refusal: it is not a blocker code and carries no `blocks`
        assert!(w.get("blocks").is_none());
    }

    #[test]
    fn a_run_that_cannot_pin_the_camera_is_refused_in_plain_words() {
        // owner, 2026-12-05: "no, refuse such runs"
        assert_eq!(camera_refusal(&crate::maps::no_map_message(&"ab".repeat(32))),
                   "Can't pin the camera for this port (no camera map for this game build), so the run can't be compared. Not started. \
                    Game executable SHA-256 abababababab\u{2026}; the tool has maps for build 1.0.2.1. Set [camera] map in config.toml to a camera map made for this build.");
        let p = profile("victory-locked");
        assert_eq!(pin_impossible(&p, None).map(|w| camera_refusal(&w)).as_deref(),
                   Some("Can't pin the camera for this port (no camera map is set), so the run can't be compared. Not started. \
                         Set [camera] map in config.toml to the camera map for this game build."));
        let mut no_pin = p.clone();
        no_pin.data["capabilities"]["camera_pin"] = json!("");
        assert_eq!(camera_refusal(&pin_impossible(&no_pin, None).unwrap()),
                   "Can't pin the camera for this port (the victory-locked port has no camera pin), so the run can't be compared. Not started.");
        assert_eq!(camera_refusal("the camera map is unusable: bad header"),
                   "Can't pin the camera for this port (the camera map is unusable: bad header), so the run can't be compared. Not started.");
    }

    #[test]
    fn a_cache_that_is_not_warm_is_said_unless_the_run_warms_it() {
        let w = cache_warning("cold", WarmupMode::Proceed, false).expect("Run anyway on a cold cache");
        assert_eq!(w["code"], "CACHE_NOT_WARM");
        assert!(vstr(&w["text"]).starts_with("Shaders aren't warmed for this port"), "{w}");
        assert!(cache_warning("unknown", WarmupMode::Ask, false).is_some());
        assert!(cache_warning("warm", WarmupMode::Proceed, false).is_none());
        assert!(cache_warning("cold", WarmupMode::WarmThenMeasure, false).is_none(), "the run warms it first");
        assert!(cache_warning("cold", WarmupMode::Only, false).is_none());
        assert!(cache_warning("cold", WarmupMode::Ask, true).is_none(), "Run copies the play cache first");
    }

    #[test]
    fn only_the_reported_warnings_reach_the_report() {
        // the report reads `warning` events and words them (report::start_warning_words): the
        // launcher-only warnings must never be written as such events
        for c in REPORTED_WARNINGS {
            assert!(["SETTINGS_SKIPPED", "PORTWATCH_NOT_MATCHED", NV_SHADER_HEAP_DEFAULT].contains(&c));
        }
        // a run that cannot pin the camera is refused, never warned (owner, 2026-12-05)
        for c in [CAMERA_NOT_PINNED, PRESS_A_YOURSELF, KEY_FILE_UNCONFIRMED, bench_win::mempress::MEMORY_PRESS_FAILED, "NO_FRAME_TIMES", "NO_FRAME_TIME_LOG", "CACHE_NOT_WARM", "PORTWATCH_CLOSEST", "PORTWATCH_AFTER_RUN", "GPU_VENDOR_OVERRIDE"] {
            assert!(!REPORTED_WARNINGS.contains(&c), "{c}");
        }
    }

    #[test]
    fn the_nvidia_shader_heap_is_warned_below_the_profiles_minimum_and_never_otherwise() {
        use bench_win::nvdrs::{HeapRead, HeapSource};
        let larp = profile("larp");
        const EXE: &str = r"C:\Users\Alex\larp\bin\larp.exe";
        // the driver is asked with the full path; the words name the file
        let read = |bytes: Option<u32>, source: HeapSource| move |p: &str| {
            assert_eq!(p, EXE, "the driver is asked with the executable's full path");
            Ok::<_, String>(HeapRead { bytes, source: source.clone(), exe_in_profile: false })
        };
        // unset (this PC on 2026-12-05): the driver's default 512 MB, warned with what to do
        let (w, e) = nv_heap_check(&larp, EXE, true, &read(None, HeapSource::Unset));
        let w = w.expect("512 MB is below larp's 1024");
        assert_eq!(w["code"], NV_SHADER_HEAP_DEFAULT);
        let t = vstr(&w["text"]);
        for part in ["for larp.exe is the driver's Direct3D 12 default, 512 MB", "0x001abc0f", "1024 MB", "2048 MB",
                     "larp.exe, not for the game's executable", "NVIDIA Profile Inspector", "larp nv-profile", "Bench does not change driver settings"] {
            assert!(t.contains(part), "{part}: {t}");
        }
        assert!(!t.contains(r"C:\Users"), "the words name the file, not the path: {t}");
        // 1.0.22: larp makes the title's pipelines up front: what Bench saw on its run at the default
        assert!(t.contains("26 GB to 61 GB in about 3 minutes") && t.contains("cause unproven"), "{t}");
        let (w, _) = nv_heap_check(&larp, EXE, true, &read(Some(0x2000_0000), HeapSource::Application));
        assert!(!vstr(&w.unwrap()["text"]).contains("61 GB"), "a heap set in its own profile is not the default");
        assert_eq!(e.as_ref().unwrap()["checked"], true);
        assert_eq!(e.as_ref().unwrap()["exe"], "larp.exe");
        assert_eq!(e.unwrap()["warned"], true);
        // set high enough, wherever: no warning, the event says so
        for src in [HeapSource::Application, HeapSource::Global, HeapSource::Base, HeapSource::Default] {
            let (w, e) = nv_heap_check(&larp, EXE, true, &read(Some(0x4000_0000), src));
            assert!(w.is_none());
            assert_eq!(e.unwrap()["mb"], 1024);
        }
        // set, but too small: each place the driver reports has its own words
        for (src, words) in [(HeapSource::Application, "is 512 MB (driver setting 0x001abc0f, in the driver profile that holds larp.exe)"),
                             (HeapSource::Global, "is 512 MB (driver setting 0x001abc0f, from the global profile)"),
                             (HeapSource::Base, "is 512 MB (driver setting 0x001abc0f, from the driver's base profile"),
                             (HeapSource::Default, "is 512 MB (driver setting 0x001abc0f, the driver's own predefined value")] {
            let (w, e) = nv_heap_check(&larp, EXE, true, &read(Some(0x2000_0000), src.clone()));
            assert!(vstr(&w.unwrap()["text"]).contains(words), "{src:?}");
            assert!(!vstr(&e.unwrap()["line"]).contains("global") || src == HeapSource::Global, "{src:?}");
        }
        // no NVIDIA card, or the driver can't be read: no warning, an event saying why
        let (w, e) = nv_heap_check(&larp, EXE, false, &read(None, HeapSource::Unset));
        assert!(w.is_none());
        assert_eq!(e.as_ref().unwrap()["checked"], false);
        assert_eq!(e.unwrap()["why"], "no NVIDIA graphics card found");
        let (w, e) = nv_heap_check(&larp, EXE, true, &|_: &str| Err("no nvapi64.dll in System32 (no NVIDIA driver)".to_string()));
        assert!(w.is_none());
        assert!(vstr(&e.unwrap()["line"]).contains("not checked: no nvapi64.dll"));
        // a profile without the key is never checked
        let mut other = larp.clone();
        other.data["launch"].as_object_mut().unwrap().remove("nv_shader_heap_min_mb");
        assert_eq!(nv_heap_check(&other, r"C:\Users\Alex\v\victory.exe", true, &read(None, HeapSource::Unset)), (None, None));
    }

    #[test]
    fn a_larp_build_without_the_616_fix_is_warned_on_nvidia_616_to_620_and_never_refused() {
        assert_eq!(nvidia_driver_version("32.0.16.1664"), Some(61664));
        assert_eq!(nvidia_driver_version("32.0.15.6614"), Some(56614));
        assert_eq!(nvidia_driver_version("32.0.16.2099"), Some(62099));
        assert_eq!(nvidia_driver_version("31.0.101.5186"), Some(15186));
        assert_eq!(nvidia_driver_version("bad"), None);
        let larp = profile("larp");
        let d = |v: &str| vec![v.to_string()];
        let old = |s: &str| { assert_eq!(s, "LARP_NVIDIA_SHADOW_REPLACE"); Some(false) };
        // an old build (85b5b41, the 2026-12-05 release) on 616.64 (this PC): warned, with the driver
        let w = nv_driver_stall_check(&larp, &d("32.0.16.1664"), &old).expect("warned");
        assert_eq!(w["code"], NV_DRIVER_STALL);
        let t = vstr(&w["text"]);
        for part in ["This larp build can stall forever on its title screen with NVIDIA driver 616 to 620", "Update larp (fixed upstream on 2026-12-06, after v1.1.6)",
                     "NVIDIA driver 616.64", "the run goes ahead"] {
            assert!(t.contains(part), "{part}: {t}");
        }
        assert_eq!(nv_driver_stall_check(&larp, &d("32.0.16.2099"), &old).unwrap()["driver"], "620.99");
        // a fixed build (459db13 and later), another driver, an unreadable exe, no NVIDIA driver: nothing
        assert!(nv_driver_stall_check(&larp, &d("32.0.16.1664"), &|_| Some(true)).is_none());
        assert!(nv_driver_stall_check(&larp, &d("32.0.16.1664"), &|_| None).is_none());
        assert!(nv_driver_stall_check(&larp, &d("32.0.15.6614"), &old).is_none());
        assert!(nv_driver_stall_check(&larp, &d("32.0.16.2100"), &old).is_none());
        assert!(nv_driver_stall_check(&larp, &[], &old).is_none());
        // a profile without the table is never checked
        assert!(nv_driver_stall_check(&profile("victory"), &d("32.0.16.1664"), &old).is_none());
        // a warning, never a refusal: not one of the run's blocker codes
        assert!(![CAMERA_NOT_PINNED, OWNER_DATA_NAMED].contains(&NV_DRIVER_STALL));
    }

    /// larp has no key file: its own timed pad script presses A, and larp drops (does not queue)
    /// presses while it makes its pipelines (tens of thousands on a cold first start). The script
    /// must go on as long as Bench waits for the world: from the start, the window wait and then
    /// the world wait, both doubled on a warm-up pass.
    #[test]
    fn larps_pad_script_lasts_as_long_as_bench_waits_for_the_world() {
        let larp = profile("larp");
        let text = larp.data["launch"]["write_file"][0]["text"].as_str().expect("larp's pad script");
        let last = text.lines().filter_map(|l| l.trim().strip_suffix("s press A")).filter_map(|n| n.parse::<f64>().ok()).fold(0.0, f64::max);
        let (sc, def) = (scenario(), timeout_defaults());
        let t = |k: &str| sc["timeouts"][k].as_f64().or_else(|| def[k].as_f64()).unwrap();
        let measured = t("window_s") + t("world_entry_s");
        let warm_up = warmup_wait_cap_s(Some(t("window_s"))) + warmup_wait_cap_s(Some(t("world_entry_s")));
        assert!(warm_up >= measured);
        assert!(last >= warm_up, "the pad script ends at {last} s, Bench waits up to {warm_up} s for the world");
        // and no gap longer than 30 s after the first minute
        let times: Vec<f64> = text.lines().filter_map(|l| l.trim().strip_suffix("s press A")).filter_map(|n| n.parse().ok()).collect();
        assert!(times.windows(2).all(|w| w[1] > w[0] && (w[0] < 60.0 || w[1] - w[0] <= 30.0)), "{times:?}");
        // 1.0.25: past its limit Bench waits on while larp makes pipelines: the script goes on for 4 h
        assert!(last >= 4.0 * 3600.0, "{last}");
    }

    /// 1.0.25 (launch 25: larp made 71,464 pipelines on its title for 20 min and Bench closed it at
    /// the 1200 s limit): the world wait goes on past its limit while the shader cache grows.
    #[test]
    fn the_world_wait_goes_on_while_the_port_builds_shaders_and_fails_only_without_progress() {
        let v = |c, e, s| world_wait_verdict(c, e, 1200.0, s, WORLD_NO_PROGRESS_S);
        // within the limit: wait, progress or not
        assert_eq!(v(false, 600.0, None), WorldWait::Wait);
        assert_eq!(v(false, 1200.0, Some(500.0)), WorldWait::Wait);
        // past the limit with recent progress: keep waiting, with no upper bound of its own
        assert_eq!(v(false, 1201.0, Some(5.0)), WorldWait::Extended);
        assert_eq!(v(false, 6.0 * 3600.0, Some(WORLD_NO_PROGRESS_S - 1.0)), WorldWait::Extended);
        // past the limit and no progress for WORLD_NO_PROGRESS_S (or never): the failure
        assert_eq!(v(false, 1201.0, Some(WORLD_NO_PROGRESS_S)), WorldWait::Fail);
        assert_eq!(v(false, 1201.0, None), WorldWait::Fail);
        assert_eq!(v(false, 3.0 * 3600.0, Some(400.0)), WorldWait::Fail);
        // Stop during the extended wait (or any time): at once
        assert_eq!(v(true, 2.0 * 3600.0, Some(1.0)), WorldWait::Cancelled);
        assert_eq!(v(true, 10.0, None), WorldWait::Cancelled);
    }

    #[test]
    fn the_shader_caches_progress_is_seen_in_new_files_deep_in_its_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let blobs = tmp.path().join("pipelines").join("blobs-windows-v1-x-y-plain").join("3f");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join("a.bin"), b"x").unwrap();
        let mut p = CacheProgress::new(tmp.path(), Duration::ZERO);
        assert_eq!((p.files(), p.new_files(), p.since_progress()), (1, 0, None));
        assert!(!p.poll(), "nothing changed");
        assert_eq!(p.since_progress(), None);
        std::fs::write(blobs.join("b.bin"), b"y").unwrap();
        assert!(p.poll(), "a new file three folders down is progress");
        assert_eq!((p.files(), p.new_files()), (2, 1));
        assert!(p.since_progress().is_some_and(|s| s < 5.0));
        // the failure says how long without progress and when it last changed
        let t = world_not_reached(1200.0, 1500.0, &p);
        assert!(t.starts_with("the world was not reached: no progress for ") && t.contains("2 files"), "{t}");
        let q = CacheProgress::new(tmp.path(), Duration::ZERO);
        assert!(world_not_reached(1200.0, 1300.0, &q).contains("did not change during the wait"));
        // a missing cache folder is no progress, never an error
        let mut none = CacheProgress::new(&tmp.path().join("missing"), Duration::ZERO);
        assert!(!none.poll() && none.files() == 0);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn port_switches_are_the_ports_own_and_never_the_tools() {
        let src = bench_core::defs::Source::embedded();
        let all = bench_core::layers::load_profiles(&src).unwrap();
        let lr = all.get("longroad").expect("the longroad profile");
        let asked = |pairs: &[(&str, &str)]| -> crate::dto::Overrides { pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        // none: nothing to check
        assert!(super::port_switches(lr, &asked(&[])).unwrap().is_empty());
        // the port's own, upper-cased as Windows treats names
        let ok = super::port_switches(lr, &asked(&[("longroad_heap_twin", "1"), ("LONGROAD_LEAVE_OUT", "none")])).unwrap();
        assert_eq!(ok.get("LONGROAD_HEAP_TWIN").map(String::as_str), Some("1"));
        assert_eq!(ok.get("LONGROAD_LEAVE_OUT").map(String::as_str), Some("none"));
        // another program's variable, a bare prefix, an odd name: refused
        for k in ["PATH", "DARNER_HEAP_TWIN", "LONGROAD_", "LONGROAD_A B"] {
            let e = super::port_switches(lr, &asked(&[(k, "1")])).unwrap_err();
            assert!(e.contains("LONGROAD_<NAME>"), "{k}: {e}");
        }
        // one the tool sets itself for every run (its key file, its cache): refused
        for k in ["LONGROAD_KEYS_FILE", "LONGROAD_CACHE_DIR", "LONGROAD_PRELOAD_JOBS", "LONGROAD_STREAMLINE_DIR", "longroad_home"] {
            let e = super::port_switches(lr, &asked(&[(k, "x")])).unwrap_err();
            assert!(e.contains("sets this one itself"), "{k}: {e}");
        }
        // one the preset sets (any settings map's key): presets are not changed per run
        for k in ["LONGROAD_HW_RT", "LONGROAD_BVH_BUILDER", "LONGROAD_AMBIENT", "LONGROAD_FULLSCREEN"] {
            let e = super::port_switches(lr, &asked(&[(k, "0")])).unwrap_err();
            assert!(e.contains("the preset sets this one"), "{k}: {e}");
        }
        // a preload or a build of shaders before the game: never (owner: "never build all shaders")
        let darner = all.get("darner").expect("the darner profile");
        for (p, k) in [(lr, "LONGROAD_PRELOAD"), (darner, "DARNER_FIRST_START_PRELOAD"), (lr, "LONGROAD_PRECOMPILE_ALL")] {
            let e = super::port_switches(p, &asked(&[(k, "1")])).unwrap_err();
            assert!(e.contains("preload switch"), "{k}: {e}");
        }
        // a folder or a file, by its name or its value: never (the user's own folders stay out)
        for k in ["LONGROAD_CONFIG", "LONGROAD_LOG", "LONGROAD_GAME_DIR", "LONGROAD_MENU_CWD", "LONGROAD_TRACE_FILE"] {
            let e = super::port_switches(lr, &asked(&[(k, "x")])).unwrap_err();
            assert!(e.contains("names a folder or a file"), "{k}: {e}");
        }
        for v in [r"C:\Users\Alex\AppData\Local\longroad", "D:x", "../up", "%LOCALAPPDATA%"] {
            let e = super::port_switches(lr, &asked(&[("LONGROAD_HEAP_TWIN", v)])).unwrap_err();
            assert!(e.contains("never a path"), "{v}: {e}");
        }
        // a locked build takes nothing Bench decides: refused whatever the name (upper or lower case)
        let locked = all.get("victory-locked").expect("the victory-locked profile");
        for k in ["VICTORY_HEAP_TWIN", "victory_heap_twin"] {
            let e = super::port_switches(locked, &asked(&[(k, "1")])).unwrap_err();
            assert!(e.contains("takes no switch from Bench"), "{k}: {e}");
        }
        // no preset setting Bench can choose is not a locked build: its own switches still go in
        let mut bare = lr.clone();
        bare.data["capabilities"]["settings"] = serde_json::json!([]);
        assert!(!bench_core::portwatch::fixed_by_build(&bare));
        let ok = super::port_switches(&bare, &asked(&[("LONGROAD_HEAP_TWIN", "1")])).unwrap();
        assert_eq!(ok.get("LONGROAD_HEAP_TWIN").map(String::as_str), Some("1"));
        // a port with no switch prefix of its own: refused
        let generic = all.get("generic").expect("the generic profile");
        assert!(super::port_switches(generic, &asked(&[("VICTORY_X", "1")])).unwrap_err().contains("no switch prefix"));
    }

    #[test]
    fn port_switches_go_in_after_the_profiles_own() {
        let sw: crate::dto::Overrides = [("LONGROAD_HEAP_TWIN".to_string(), "1".to_string())].into_iter().collect();
        // through the set flag, last on the command line (VIctory's `play` takes --set last)
        let mut argv = vec!["play".to_string(), "--set".into(), "LONGROAD_KEYS_FILE=k".into()];
        let mut env = IndexMap::new();
        assert_eq!(super::apply_port_switches(&mut argv, &mut env, Some("--set"), &sw), "--set");
        assert_eq!(argv[argv.len() - 2..], ["--set".to_string(), "LONGROAD_HEAP_TWIN=1".to_string()]);
        assert!(env.is_empty());
        // no set flag (an empty one counts as none): the environment, one name whatever its case
        let mut argv = vec!["run".to_string()];
        let mut env: IndexMap<String, String> = [("longroad_heap_twin".to_string(), "0".to_string())].into_iter().collect();
        assert_eq!(super::apply_port_switches(&mut argv, &mut env, Some(""), &sw), "environment");
        assert_eq!(argv, ["run"]);
        assert_eq!(env.len(), 1);
        assert_eq!(env.get("LONGROAD_HEAP_TWIN").map(String::as_str), Some("1"));
    }

    #[test]
    fn a_warm_up_wait_before_the_world_always_has_a_cap() {
        assert_eq!(super::warmup_wait_cap_s(Some(600.0)), 1200.0);
        assert_eq!(super::warmup_wait_cap_s(Some(240.0)), 480.0);
        // no value, a zero or an already unlimited one: still a finite cap
        for v in [None, Some(0.0), Some(super::WARMUP_NO_LIMIT_S)] {
            assert_eq!(super::warmup_wait_cap_s(v), 1200.0);
        }
    }

    #[test]
    fn a_shot_without_a_still_is_never_silent() {
        let dir = std::env::temp_dir().join(format!("gtavi-bench-stillmiss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("markers.jsonl"), concat!(
            "{\"event\":\"segment-start\",\"id\":\"c\",\"t\":100.0}
",
            "{\"event\":\"segment-end\",\"id\":\"c\",\"t\":116.0}
")).unwrap();
        let ev = EventLog::new(dir.clone());
        // a: taken; b: its grabs failed; c: the worker never got to it
        let mut doc = json!({"shots": [{"shot": "a", "file": "stills/a-0.jpg"}],
            "all": [{"shot": "a", "n": 0, "asked": 10.0}, {"shot": "b", "n": 0, "asked": 50.0, "error": "no frame from the game window within 4 s"}]});
        let segs = vec![("a".to_string(), Some("a".to_string())), ("b".to_string(), Some("b".to_string())),
                        ("c".to_string(), Some("c".to_string())), ("t".to_string(), None)];
        assert_eq!(still_time(&doc, &dir, "b", "b"), Some(50.0));
        assert_eq!(still_time(&doc, &dir, "c", "c"), Some(108.0));
        // the video could not give b's (an error is kept per shot)
        doc["video_errors"]["b"] = json!("no video frame at 40.0 s");
        let missing = stills_missing(&mut doc, &segs, "no video to take it from (failed)", &ev);
        assert_eq!(missing, vec!["b (game window: no frame from the game window within 4 s; video: no video frame at 40.0 s)".to_string(),
                                 "c (game window: the stills worker had not taken it when the run ended; video: no video to take it from (failed))".to_string()]);
        let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert_eq!(events.matches("\"still-missing\"").count(), 2, "{events}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;

    /// A warm-up's moving shot plays 2x while nothing is made and 1x again as soon as something is
    /// (bench_core::warmskip::move_rate through the path's TimelineClock), then 2x once quiet again.
    #[test]
    fn a_warmup_move_speeds_up_when_quiet_and_slows_on_compiles() {
        use bench_core::warmskip::{Activity, SkipCfg};
        let t0 = now();
        let tlc = bench_win::camera::TimelineClock::new(t0);
        let seg = defs::TimelineEntry { id: "flyover".into(), kind: "move".into(), measured: true, start: 0.0, end: 4.0, pose: String::new(),
                                        keyframes: None, shot: Some("flyover".into()), role: "measure".into() };
        // a fresh observation every tick; pipelines being made from 1.2 s to 1.6 s after the start
        let activity = |n: f64| {
            let e = n - t0;
            Activity { last_seen_s: Some(n), last_active_s: (e >= 1.2).then(|| t0 + e.min(1.6)) }
        };
        let mut rates: Vec<f64> = vec![];
        let c = SkipCfg { move_quiet_s: 0.5, ..SkipCfg::default() };
        let m = play_move_fast(&c, t0, &seg, &tlc, activity, |until, _| {
            rates.push(tlc.rate());
            std::thread::sleep(Duration::from_secs_f64((until - now()).max(0.0)));
            Ok::<(), ()>(())
        }).unwrap();
        // 1x to 0.5 s, 2x to 1.25 s (timeline 2), 1x to 2.25 s (timeline 3), 2x to the end (2.75 s)
        let mut seen: Vec<f64> = rates.clone();
        seen.dedup();
        assert_eq!(seen, vec![1.0, 2.0, 1.0, 2.0], "{rates:?}");
        assert_eq!(m.changes, 3);
        assert!((m.saved_s - 1.25).abs() < 0.3, "{}", m.saved_s);
        assert!(m.fast_s > 0.8 && m.fast_s < 1.6, "{}", m.fast_s);
        assert_eq!(tlc.rate(), 1.0, "the next segment starts at 1x");
        assert!(tlc.at(now()) >= 4.0 - 0.05);
        // no signal: it plays at 1x throughout
        let tlc = bench_win::camera::TimelineClock::new(now());
        let seg = defs::TimelineEntry { end: 0.6, ..seg };
        let m = play_move_fast(&c, tlc.t0, &seg, &tlc, |_| Activity::default(), |until, _| {
            std::thread::sleep(Duration::from_secs_f64((until - now()).max(0.0)));
            Ok::<(), ()>(())
        }).unwrap();
        assert_eq!((m.changes, m.fast_s), (0, 0.0));
    }

    fn measuring(measured: bool) -> st::Status {
        st::Status { stage: st::Stage::Measuring, segment: Some(st::Segment { measured, ..Default::default() }), ..Default::default() }
    }

    /// "Warm shaders and run" on a layer without a per-frame log (longroad), elevated: the warm-up
    /// plays the same shots (not counted), then the measured pass; each finished measured shot has
    /// its fps, from the game's presents placed in its measured window, or from the 5 s averages
    /// ("≈") when no present was captured for it.
    #[test]
    fn warm_then_measure_feeds_the_measured_pass_segments_to_the_shot_fps() {
        let mut ns = NowSource::new(None, None);
        let send = |ns: &mut NowSource, shot: Option<u32>, warm: bool, measured: bool, t: f64| {
            ns.set_shot(shot_measured_now(shot, warm, &measuring(measured)), t);
        };
        let presents = |from: f64, to: f64, fps: f64| -> Vec<(f64, u64)> {
            let n = ((to - from) * fps).round() as usize;
            (0..n).map(|k| (from + k as f64 / fps, 0xabc)).collect()
        };
        // the warm-up route: shot 1 measured segment at 10-20 s, shot 2 at 30-40 s, 300 fps of presents
        // (Bench's capture starts with the measured pass; fed here anyway, they must not count)
        send(&mut ns, Some(0), true, true, 10.0);
        ns.feed_presents(presents(10.0, 20.0, 300.0));
        ns.shot_fps.push_average(15.0, 300.0, 5.0);
        send(&mut ns, Some(1), true, true, 30.0);
        ns.feed_presents(presents(30.0, 40.0, 300.0));
        send(&mut ns, None, true, false, 40.0);
        assert_eq!(ns.shot_fps.rates(3, 41.0), vec![None, None, None], "nothing of the warm-up counts");
        // the measured pass: shot 1 at 100-110 s (presents: 60 fps), its settle before it
        send(&mut ns, Some(0), false, false, 95.0);
        send(&mut ns, Some(0), false, true, 100.0);
        ns.feed_presents(presents(100.0, 105.0, 60.0));
        send(&mut ns, Some(0), false, true, 105.0);
        // the presents arrive late: the rest of shot 1's after its end, with the transition's
        send(&mut ns, None, false, false, 110.0);
        ns.feed_presents(presents(105.0, 118.0, 60.0));
        // shot 2 at 120-130 s: no present captured for it (PresentMon ran, say), the 5 s lines only
        send(&mut ns, Some(1), false, true, 120.0);
        ns.shot_fps.push_average(125.0, 48.0, 5.0);
        ns.shot_fps.push_average(130.0, 52.0, 5.0);
        send(&mut ns, None, false, false, 130.0);
        let r = ns.shot_fps.rates(3, 131.0);
        let r0 = r[0].unwrap();
        assert!((r0.fps - 60.0).abs() < 0.01 && !r0.approx, "{r:?}");
        let r1 = r[1].unwrap();
        assert!((r1.fps - 50.0).abs() < 1e-9 && r1.approx, "{r:?}");
        assert_eq!(r[2], None, "not reached");
        // the finished shots keep their values while shot 3 runs
        send(&mut ns, Some(2), false, true, 140.0);
        ns.feed_presents(presents(140.0, 141.0, 30.0));
        let r = ns.shot_fps.rates(3, 141.0);
        assert!((r[0].unwrap().fps - 60.0).abs() < 0.01 && (r[1].unwrap().fps - 50.0).abs() < 1e-9 && r[2].is_some(), "{r:?}");
    }

    #[test]
    fn presents_count_on_the_main_swap_chain_only() {
        let mut ns = NowSource::new(None, None);
        ns.set_shot(Some(0), 0.0);
        // a second chain (an overlay, say) with a few presents: not the game's frames
        let mut got: Vec<(f64, u64)> = (0..100).map(|k| (k as f64 * 0.01, 1)).collect();
        got.extend((0..5).map(|k| (0.5 + k as f64 * 0.001, 2)));
        ns.feed_presents(got);
        let r = ns.shot_fps.rates(1, 1.0)[0].unwrap();
        assert!((r.fps - 100.0).abs() < 0.01, "{r:?}");
    }

    /// The owner's run (2026-12-04, longroad, Warm shaders and run, 0.5.17): input at 502.53 while
    /// the measured pass was between shot 6 and shot 7 was named "shot 9" (the planned timeline from
    /// the measured pass's t0, which the stream gates had pushed back). The windows as they ran say
    /// no shot; an input inside one names it; the warm-up records none.
    #[test]
    fn input_is_placed_in_the_measured_pass_windows_as_they_ran() {
        let base = 1796396000.0;
        let w = |s: f64, e: Option<f64>, n: usize, name: &str| (base + s, e.map(|e| base + e), n, name.to_string());
        // the measured pass's measured segments (markers.jsonl of that run)
        let mut windows: Vec<MeasuredWindow> = vec![
            w(292.41, Some(308.41), 1, "kitchen"), w(316.41, Some(332.41), 2, "yard"), w(349.16, Some(365.16), 3, "road overhead"),
            w(376.84, Some(386.84), 4, "road streaming"), w(409.69, Some(450.68), 5, "flyover"), w(482.98, Some(493.98), 6, "city road"),
        ];
        assert_eq!(measured_shot_at(&windows, base + 502.53), None, "between shots: no shot");
        assert_eq!(measured_shot_at(&windows, base + 490.0), Some((6, "city road".into())));
        assert_eq!(measured_shot_at(&windows, base + 493.98), None, "the end is outside");
        // shot 7 running (open window)
        windows.push(w(524.24, None, 7, "city centre"));
        assert_eq!(measured_shot_at(&windows, base + 530.0), Some((7, "city centre".into())));
        assert_eq!(measured_shot_at(&windows, base + 520.0), None, "its gate and settle are not measured");
        // the warm-up (before the measured pass) has no windows: an input then is no shot's
        assert_eq!(measured_shot_at(&windows, base + 256.7), None);
    }

    #[test]
    fn the_end_of_a_warmup_pass_is_a_short_good_line() {
        let sm = json!({"status": "measured", "duration_s": 563.7, "compiles": {"made_total": 563.0}});
        assert_eq!(warm_done_line(Some(&sm)), "Shaders warmed \u{b7} 563 shaders \u{b7} 9 min 24 s");
        let none = json!({"status": "measured", "duration_s": 60.0, "compiles": {"made_total": {"status": "not_measured"}}});
        assert_eq!(warm_done_line(Some(&none)), "Shaders warmed \u{b7} 1 min");
        assert_eq!(warm_done_line(None), "Shaders warmed");
    }

    #[test]
    fn a_missing_or_disabled_helper_tool_is_not_a_warning_at_the_end_of_a_run() {
        for status in ["not_found", "disabled", "no_rights", "measured"] {
            assert_eq!(external_tool_warning("PresentMon", &json!({"status": status, "reason": "x"})), None, "{status}");
        }
        assert!(external_tool_warning("PresentMon", &json!({"status": "failed", "reason": "exited"})).unwrap().contains("exited"));
    }

    #[test]
    fn a_warmup_pass_neither_measures_the_pc_nor_counts_it_in_the_total() {
        assert!(measures_pc(false));
        assert!(!measures_pc(true));
        assert_eq!(clock_pretest_s(12.0, false), 12.0);
        assert_eq!(clock_pretest_s(12.0, true), 0.0);
    }

    #[test]
    fn run_folder_names_carry_the_layer_after_the_time() {
        let exe = Path::new(r"C:\Users\Someone\layers\kilo-nvidia\target\release\victory.exe");
        let id = json!({"name": "kilo-nvidia", "git": {"release": "landing13", "commit": "b52df860"}});
        assert_eq!(run_folder_name("20261204-093709", &id, exe, "standard", "series-x-default", false),
            "20261204-093709-kilo-nvidia-landing13-standard-series-x-default");
        assert_eq!(run_folder_name("20261204-093709", &id, exe, "standard", "fg-2x", true),
            "20261204-093709-kilo-nvidia-landing13-standard-fg-2x-custom");
        // no identity: the exe's name; never the user's name from the path
        assert_eq!(run_folder_name("20261204-093709", &json!({}), exe, "standard", "series-x-default", false),
            "20261204-093709-victory-standard-series-x-default");
        let id = json!({"name": "Someone"});
        assert_eq!(run_folder_name("20261204-093709", &id, exe, "standard", "series-x-default", false),
            "20261204-093709-victory-standard-series-x-default");
        // nothing usable at all: the old name
        assert_eq!(run_folder_name("20261204-093709", &json!({}), Path::new("###.exe"), "standard", "series-x-default", false),
            "20261204-093709-standard-series-x-default");
    }

    #[test]
    fn a_short_measured_run_on_a_cold_cache_leaves_it_warm_for_its_shots_only() {
        let short = Some(defs::SHORT_SET);
        // "Run anyway" short (4 scenes) on a cold cache that closed cleanly: its stamp says the
        // short set only, so the next full run reads "partly warmed" and is warned before Run
        let b = measured_pass_block(None, false, short, "t").expect("a block");
        assert_eq!((b["complete"].as_bool(), b["shot_set"].as_str(), b["by"].as_str()), (Some(true), short, Some("measured pass")));
        let mut st = shadercache::stamp("sha", &json!({}), "victory", "t");
        st["warmup"] = b;
        assert!(!shadercache::full_warm_stamp(Some(&st), true), "never warm for every shot");
        let warm = || json!({"state": "warm", "evidence": {"notes": []}});
        let full = shadercache::for_shot_set(warm(), Some(&st), None);
        assert_eq!(full["state"], "partial", "{full}");
        assert_eq!(shadercache::for_shot_set(warm(), Some(&st), short)["state"], "warm", "the short run's own shots were played");
        // a later short measured run keeps that block (the cache is no warmer for every shot)
        assert_eq!(shadercache::keep_prior_warmup(st.get("warmup")).as_ref(), st.get("warmup"));
        // before 1.0.19 the stamp had no block at all: read warm for every shot
        let old = shadercache::stamp("sha", &json!({}), "victory", "t");
        assert!(shadercache::full_warm_stamp(Some(&old), true));
        // a run of every shot played every shot; a cache already warm keeps no block (as before);
        // a partial or set-only block from before is kept
        let all = measured_pass_block(None, false, None, "t").unwrap();
        assert!(all.get("shot_set").is_none() && all["complete"] == true);
        assert!(measured_pass_block(None, true, short, "t").is_none());
        let partial = warm_block(false, Some(0.3), None, None, Some("cancelled"), "t");
        assert_eq!(measured_pass_block(Some(partial.clone()), false, short, "t"), Some(partial));
    }

    #[test]
    fn a_wait_stopped_by_cancel_is_cancelled_not_a_game_exit() {
        assert_eq!(stop_reason(true, "the process exited before the path started"), "cancelled");
        assert_eq!(stop_reason(false, "the process exited before the path started"), "the process exited before the path started");
    }

    #[test]
    fn late_events_after_the_watchdog_never_make_a_new_file_beside_the_report() {
        let dir = std::env::temp_dir().join(format!("gtavi-bench-seal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(crate::resultfile::DATA)).unwrap();
        let ev = EventLog::new(dir.clone());
        ev.ev(json!({"event": "prepare"}));
        // the watchdog fires (seal), then finalises the folder: raw files into data/
        let late = ev.clone();
        ev.seal();
        ev.ev(json!({"event": "watchdog"}));
        std::fs::rename(dir.join("events.jsonl"), dir.join(crate::resultfile::DATA).join("events.jsonl")).unwrap();
        late.ev(json!({"event": "late-finish"}));
        late.marker(json!({"event": "late-marker"}));
        assert!(!dir.join("events.jsonl").exists() && !dir.join("markers.jsonl").exists());
        let text = std::fs::read_to_string(dir.join(crate::resultfile::DATA).join("events.jsonl")).unwrap();
        assert_eq!(text.lines().count(), 3, "{text}");
        assert!(text.contains("late-finish"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn warm_block_says_how_far_and_why() {
        let b = warm_block(false, Some(0.4), Some(900.0), Some(2200.0), Some("cancelled"), "t");
        assert_eq!((b["complete"].as_bool(), b["percent"].as_f64(), b["why"].as_str()), (Some(false), Some(40.0), Some("cancelled")));
        assert_eq!(warm_block(true, Some(0.4), None, None, None, "t")["percent"], 100.0, "a finished warm-up is whole");
    }

    #[test]
    fn a_stopped_warm_up_never_reads_zero_percent_for_a_cache_with_content() {
        let stopped = || warm_block(false, Some(0.0), None, None, Some("cancelled"), "t");
        // a pass cancelled at once over a cache that has content: at least 1 %
        assert_eq!(merge_partial(stopped(), None, true)["percent"].as_f64(), Some(1.0));
        // nothing in the cache and nothing made: no number at all, not 0
        assert!(merge_partial(stopped(), None, false)["percent"].is_null());
        // an earlier pass got to 55 %: a pass cancelled early keeps it
        let prior = warm_block(false, Some(0.55), None, None, Some("cancelled"), "t");
        assert_eq!(merge_partial(stopped(), Some(&prior), true)["percent"].as_f64(), Some(55.0));
        // a better pass wins; a stopped warm-up is never 100 %
        assert_eq!(merge_partial(warm_block(false, Some(0.7), None, None, None, "t"), Some(&prior), true)["percent"].as_f64(), Some(70.0));
        assert_eq!(merge_partial(warm_block(false, Some(1.0), None, None, None, "t"), None, true)["percent"].as_f64(), Some(99.0));
        // a finished one is left alone
        assert_eq!(merge_partial(warm_block(true, None, None, None, None, "t"), None, true)["percent"].as_f64(), Some(100.0));
    }

    #[test]
    fn run_never_schedules_a_warm_up_pass() {
        // owner, 2026-12-04: Run never warms shaders by itself. Whatever the cache state and
        // whatever the saved setting asked, no mode but the warm-up-only one gets a warm-up pass
        // of its own; a cache that is not warm is asked about (the launcher's dialog), never warmed.
        let all = [WarmupMode::Ask, WarmupMode::Warm, WarmupMode::Proceed, WarmupMode::Only, WarmupMode::WarmThenMeasure, WarmupMode::Anyway];
        for cache in ["warm", "cold", "stale", "partial", "unknown"] {
            for asked in all {
                let d = warmup_decision(cache, asked);
                if asked == WarmupMode::Only {
                    let (warm, d) = d.unwrap();
                    assert!(warm && d["asked"] == "only" && d["forced"] == false, "{cache}: {d}");
                    continue;
                }
                match d {
                    Some((warm, d)) => {
                        assert!(!warm, "{cache} {asked:?}: Run scheduled a warm-up pass: {d}");
                        assert_eq!(d["event"], "warmup-decision");
                        assert_eq!(d["forced"], false, "{d}");
                        assert_eq!(d["warm_then_measure"], asked == WarmupMode::WarmThenMeasure, "{d}");
                    }
                    None => assert!(cache != "warm" && matches!(asked, WarmupMode::Ask | WarmupMode::Warm),
                        "{cache} {asked:?}: only a cache that is not warm, with nothing chosen, is asked about"),
                }
            }
            // Run anyway (and the old --no-warmup) measures as it is
            for asked in [WarmupMode::Anyway, WarmupMode::Proceed] {
                assert!(!warmup_decision(cache, asked).unwrap().0, "{cache} {asked:?}");
            }
        }
        // a cache that is not warm with nothing chosen: asked, not warmed (and the old auto modes too)
        for cache in ["cold", "stale", "partial", "unknown"] {
            assert!(warmup_decision(cache, WarmupMode::Ask).is_none(), "{cache}");
            assert!(warmup_decision(cache, WarmupMode::Warm).is_none(), "{cache}: the old auto mode no longer warms");
        }
        // only the explicit actions may warm (and so precompile or seed for a cold cache)
        for asked in all {
            assert_eq!(run_may_warm(asked), matches!(asked, WarmupMode::Only | WarmupMode::WarmThenMeasure), "{asked:?}");
        }
    }

    #[test]
    fn warm_shaders_and_run_is_one_process_with_the_warm_up_first() {
        // Warm shaders and run: no separate warm-up pass (no "-warmup" run, no second launch); the
        // warm-up happens inside the same run, flagged in its decision
        for cache in ["warm", "cold", "stale", "partial", "unknown"] {
            let (separate_pass, d) = warmup_decision(cache, WarmupMode::WarmThenMeasure).unwrap();
            assert!(!separate_pass, "{cache}: no separate warm-up launch");
            assert_eq!(d["warm_then_measure"], true);
            assert_eq!(d["asked"], "warm-then-measure");
        }
    }

    #[test]
    fn video_is_off_by_default_and_the_config_can_turn_it_on() {
        assert!(!video_wanted(false, &json!({"video": {"enabled": false}})));
        assert!(!video_wanted(false, &json!({})));
        assert!(video_wanted(true, &json!({"video": {"enabled": false}})));
        assert!(video_wanted(false, &json!({"video": {"enabled": true}})));
    }

    #[test]
    fn present_etw_setting_defaults_to_auto() {
        assert_eq!(etw_setting(&json!("auto")), EtwSetting::Auto);
        assert_eq!(etw_setting(&Value::Null), EtwSetting::Auto);
        assert_eq!(etw_setting(&json!(true)), EtwSetting::On);
        assert_eq!(etw_setting(&json!("false")), EtwSetting::Off);
        assert_eq!(etw_setting(&json!(false)), EtwSetting::Off);
    }

    #[test]
    fn present_etw_off_and_presentmon_win_and_auto_never_errors() {
        let off = json!({"present_etw": false});
        let (c, info) = native_presents(&off, false, 1);
        assert!(c.is_none());
        assert_eq!(info["status"], "disabled");
        let (c, info) = native_presents(&json!({"present_etw": "auto"}), true, 1);
        assert!(c.is_none());
        assert_eq!(info["status"], "not_needed");
        // auto on an account without rights: refused with the how-to, no capture, no error
        if etw_rights_missing() {
            let (c, info) = native_presents(&json!({}), false, 1);
            assert!(c.is_none());
            assert_eq!(info["status"], "no_rights");
            assert!(info["reason"].as_str().unwrap().contains("Performance Log Users"), "{info}");
        }
    }

    fn etw_rights_missing() -> bool {
        bench_win::etw::rights().is_err()
    }

    #[test]
    fn gate_overrides_from_run_and_gates_sections() {
        let scen = json!({"no_other_layer_process": false});
        assert!(!merged_gates(Some(&scen), &json!({})).no_other_layer_process);
        // [run] (older examples) still read
        assert!(merged_gates(Some(&scen), &json!({"run": {"no_other_layer_process": true}})).no_other_layer_process);
        // [gates] wins over [run]
        let cfg = json!({"run": {"no_other_layer_process": true}, "gates": {"no_other_layer_process": false}});
        assert!(!merged_gates(Some(&scen), &cfg).no_other_layer_process);
    }

    #[test]
    fn old_memory_floors_and_quiet_keys_are_ignored() {
        // a 1.0.6 scenario or config with the removed keys still loads, and nothing in them can refuse a run
        let old = json!({"min_available_physical_gib": 1e9, "min_commit_headroom_gib": 1e9, "disk_quiet_s": 15,
                         "disk_busy_max_pct": 10.0, "max_host_cpu_pct": 25.0, "quiet_timeout_s": 600});
        let g = merged_gates(Some(&old), &json!({"run": old.clone(), "gates": old.clone()}));
        assert_eq!(g, gates::Gates::default());
        assert_eq!(serde_json::to_value(&g).unwrap(), json!({"no_other_layer_process": true}));
    }
}

#[cfg(test)]
mod sampler_tests {
    use super::*;

    #[test]
    fn disk_busy_is_the_complement_of_idle_clamped() {
        assert!((disk_busy_from_idle(98.2) - 1.8).abs() < 1e-9);
        assert_eq!(disk_busy_from_idle(130.0), 0.0);
        assert_eq!(disk_busy_from_idle(-5.0), 100.0);
    }

    #[test]
    fn a_slow_collector_does_not_slow_the_others() {
        let stop = Arc::new(AtomicBool::new(false));
        let slow = ticker("slow", stop.clone(), None, 0.2, || {
            Some(|| {
                std::thread::sleep(Duration::from_millis(700));
                true
            })
        })
        .unwrap();
        let fast = ticker("fast", stop.clone(), None, 0.2, || Some(|| true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        stop.store(true, Ordering::SeqCst);
        let (s, f) = (slow.join().unwrap(), fast.join().unwrap());
        assert!(f["samples"].as_u64().unwrap() >= 6, "{f}");
        assert!(s["late_ticks"].as_u64().unwrap() >= 3, "{s}");
        assert!(s["max_collect_ms"].as_f64().unwrap() >= 650.0, "{s}");
    }

    /// bench-win's test-only fake game (hidden window, never shown), built beside the test binary.
    fn fake_game_exe() -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        exe.ancestors().map(|a| a.join("fake_game.exe")).find(|p| p.is_file())
            .unwrap_or_else(|| panic!("build bench-win's fake_game first (not found above {})", exe.display()))
    }

    #[test]
    fn the_collectors_stop_by_themselves_when_the_game_exits() {
        let dir = tempfile::tempdir().unwrap();
        let spec = winproc::LaunchSpec { exe: fake_game_exe(), args: vec!["--exit-after".into(), "1.5".into()], cwd: Some(dir.path().to_path_buf()),
                                         stdout_path: Some(dir.path().join("stdout.txt")), ..Default::default() };
        let p = winproc::launch(&spec).expect("fake game");
        let game = winproc::ProcessWatch::open(p.pid).map(Arc::new);
        assert!(game.is_some());
        let stop = Arc::new(AtomicBool::new(false));
        let t = ticker("probe", stop.clone(), game, 0.2, || Some(|| true)).unwrap();
        let t0 = Instant::now();
        // the stop flag is never set: only the game's exit ends the collector
        let r = join_bounded(t, Duration::from_secs(20)).expect("the collector stopped after the game exited").unwrap();
        assert!(!p.running());
        assert_eq!(r["ended"], "game exited", "{r}");
        assert!(r["samples"].as_u64().unwrap() >= 3, "{r}");
        assert!(t0.elapsed() < Duration::from_secs(15), "{:?}", t0.elapsed());
        assert!(!stop.load(Ordering::SeqCst));
    }

    #[test]
    fn a_step_that_never_returns_is_bounded() {
        let t0 = Instant::now();
        let r: Result<(), String> = bounded("stuck", Duration::from_millis(300), || loop {
            std::thread::sleep(Duration::from_secs(3600));
        });
        assert!(r.unwrap_err().contains("did not finish within 0.3 s"));
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!(bounded("quick", Duration::from_secs(5), || 7), Ok(7));
        let h = std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(3600));
        });
        assert!(join_bounded(h, Duration::from_millis(200)).is_none());
        assert_eq!(join_bounded(std::thread::spawn(|| 3), Duration::from_secs(5)).map(|r| r.unwrap()), Some(3));
    }

    #[test]
    fn a_helper_panic_fails_the_run_instead_of_vanishing() {
        let ctl = Arc::new(RunCtl { id: "t".into(), run_dir: PathBuf::from("x"), cancel: AtomicBool::new(false),
                                    helper_failure: Default::default() });
        *ACTIVE_RUN.lock().unwrap() = Some(ctl.clone());
        let ok = spawn_helper("sampler-ok".into(), || 5).unwrap().join();
        assert_eq!(ok.unwrap(), 5);
        assert!(!ctl.cancel.load(Ordering::SeqCst));
        let h = spawn_helper("camera-path".into(), || -> u32 {
            let s = "TÉLÉPHONE";
            let n: usize = s.len() - 9; // 2: inside the first É
            s[..n].len() as u32
        }).unwrap();
        assert!(h.join().is_err(), "the panic still reaches join");
        assert!(ctl.cancel.load(Ordering::SeqCst), "the run is stopped");
        let why = ctl.helper_failure.lock().unwrap().clone().unwrap();
        assert!(why.starts_with("the tool's camera-path thread failed: "), "{why}");
        assert!(why.contains("char boundary"), "{why}");
        // a second failure keeps the first
        let _ = spawn_helper("nvidia-smi".into(), || panic!("second")).unwrap().join();
        assert!(ctl.helper_failure.lock().unwrap().as_ref().unwrap().contains("camera-path"));
        let r = panicked_result(&ctl, &why);
        assert!(matches!(r.status, RunStatus::Failed));
        assert!(r.message.contains("camera-path thread failed") && r.flags == vec!["TOOL_ERROR".to_string()]);
        // 1.0.19: a helper of a run the watchdog ended fails after a new run started: it stops its
        // own run, never the new one (the run a helper belongs to is the one that spawned it)
        let mk = |id: &str| Arc::new(RunCtl { id: id.into(), run_dir: PathBuf::from("x"), cancel: AtomicBool::new(false),
                                              helper_failure: Default::default() });
        let (old, new) = (mk("old"), mk("new"));
        set_this_run(Some(old.clone()));
        *ACTIVE_RUN.lock().unwrap() = Some(new.clone());
        let h = spawn_helper("sampler-late".into(), || {
            // a helper the helper spawns belongs to the same run
            spawn_helper("nvidia-smi".into(), || panic!("late")).unwrap().join().is_err()
        }).unwrap();
        assert!(h.join().unwrap());
        assert!(old.cancel.load(Ordering::SeqCst) && old.helper_failure.lock().unwrap().as_ref().unwrap().contains("nvidia-smi"));
        assert!(!new.cancel.load(Ordering::SeqCst), "the new run goes on");
        assert!(new.helper_failure.lock().unwrap().is_none());
        set_this_run(None);
        *ACTIVE_RUN.lock().unwrap() = None;
    }

    #[test]
    fn the_watchdog_fires_once_past_its_step_limit_and_never_after_it_is_dropped() {
        let (tx, rx) = std::sync::mpsc::channel::<(String, f64)>();
        let tx2 = tx.clone();
        let wd = Watchdog::start("starting", 0.3, move |step: &str, limit: f64| {
            let _ = tx2.send((step.to_string(), limit));
        });
        // a new step moves the deadline
        wd.step("measuring", 1.0);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!wd.fired());
        wd.note("measuring, shot 2");
        let (step, limit) = rx.recv_timeout(Duration::from_secs(5)).expect("fired");
        assert_eq!((step.as_str(), limit), ("measuring, shot 2", 1.0));
        assert!(wd.fired());
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "once");
        let wd2 = Watchdog::start("quiet", 0.3, move |s: &str, l: f64| {
            let _ = tx.send((s.to_string(), l));
        });
        drop(wd2);
        assert!(rx.recv_timeout(Duration::from_millis(800)).is_err(), "a dropped watchdog never fires");
    }
}

#[cfg(test)]
mod now_tests {
    use super::*;

    /// The port's per-frame log, written as the game would (layer clock origin at host `origin`).
    struct Log {
        path: PathBuf,
        el: f64,
        n: u64,
    }

    impl Log {
        fn add(&mut self, count: usize, ms: impl Fn(u64) -> f64) {
            let mut f = std::fs::OpenOptions::new().append(true).open(&self.path).unwrap();
            for _ in 0..count {
                self.n += 1;
                let m = ms(self.n);
                self.el += m;
                writeln!(f, "{},{:.3},{m:.3},3000", self.n, self.el).unwrap();
            }
        }
    }

    fn watch(p: &Path) -> Watch {
        let crit = bench_core::nav::NavCriteria::from_navigation(&json!({}));
        Watch { frames: Some(framewatch::FrameTail::new(p, framewatch::FrameColumns::default())), play: None,
                nav: bench_core::nav::NavDetectors::new(&crit, true, false), local: None, hwnd: None, title_next: 0.0 }
    }

    /// What the report reads: the frame log file placed with Watch's clock alignment (run.json
    /// `clock`), the measured window's frames, their statistics.
    fn report_frames(p: &Path, w: &Watch, t0: f64, t1: f64) -> (Value, bench_core::stats::FrameStats) {
        let al = w.frames.as_ref().unwrap().alignment();
        let rows = bench_core::framelogs::read_csv_header(&std::fs::read_to_string(p).unwrap(), "frame_ms", None, "elapsed_ms", al.frames_epoch_origin_s).unwrap();
        let ms: Vec<f64> = rows.iter().filter(|r| r.0 >= t0 && r.0 <= t1).map(|r| r.1).collect();
        (serde_json::to_value(&al).unwrap(), bench_core::stats::frame_stats(&ms))
    }

    #[test]
    fn the_now_value_refreshed_mid_run_leaves_the_report_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("frames.csv");
        std::fs::write(&p, "frame,elapsed_ms,frame_ms,draws\n").unwrap();
        let origin = 1000.0;
        let mut log = Log { path: p.clone(), el: 0.0, n: 0 };
        // A: the runner before the fix (no polling while measuring); B: the same plus the Now value
        // refreshed through the whole measurement; C: a naive fix that polls Watch itself mid-run
        let (mut a, mut b, mut c) = (watch(&p), watch(&p), watch(&p));
        let mut now_b = NowSource::new(Some(framewatch::FrameTail::new(&p, framewatch::FrameColumns::default())), None);
        // waiting for the world and settling: polled 50 ms after the rows are written
        for _ in 0..5 {
            log.add(30, |_| 16.667);
            let t = origin + log.el / 1000.0 + 0.05;
            for w in [&mut a, &mut b, &mut c] {
                w.poll_at(t);
            }
            now_b.poll_at(t);
        }
        let t0 = origin + log.el / 1000.0;
        // measuring: 60 fps-ish, then 25 fps; the Now value is refreshed 10 ms after each batch
        for i in 0..20 {
            log.add(15, |n| if i < 10 { 16.0 + (n % 5) as f64 } else { 40.0 });
            let t = origin + log.el / 1000.0 + 0.01;
            now_b.poll_at(t);
            c.poll_at(t);
            let v = now_b.acc.value(t);
            if i == 9 {
                assert_eq!(v, st::NowValue::Frames { ms: 18.0, basis: "last second" });
            }
            if i == 19 {
                assert_eq!(v, st::NowValue::Frames { ms: 40.0, basis: "last second" });
            }
        }
        let t1 = origin + log.el / 1000.0;
        let tf = t1 + 0.5;
        for w in [&mut a, &mut b, &mut c] {
            w.poll_at(tf);
        }
        let (al_a, st_a) = report_frames(&p, &a, t0, t1);
        let (al_b, st_b) = report_frames(&p, &b, t0, t1);
        assert_eq!(al_a, al_b, "the clock alignment the report uses");
        assert_eq!(st_a, st_b, "the measured window's frame statistics");
        assert!((295..=305).contains(&st_a.frames), "{st_a:?}");
        assert_eq!(a.frames.as_ref().unwrap().rows, b.frames.as_ref().unwrap().rows);
        // the control: polling Watch's own tail mid-run would have moved the report's clock
        let (al_c, _) = report_frames(&p, &c, t0, t1);
        assert_ne!(al_c["frames_epoch_origin_s"], al_a["frames_epoch_origin_s"], "{al_c} vs {al_a}");
        // after the game stops writing: no stale number
        match now_b.acc.value(t1 + 3.0) {
            st::NowValue::Stale { for_s } => assert!((for_s - 2.99).abs() < 1e-6, "{for_s}"),
            v => panic!("{v:?}"),
        }
    }
}

#[cfg(test)]
mod port_progress_tests {
    use super::*;

    #[test]
    fn port_progress_is_throttled_but_a_new_step_goes_out_at_once() {
        let mut p = PortProgressEvents::default();
        let e = p.due(100.0, 90.0, None, Some("victory_gpu::host: host D3D12 device ready"), 3.0).expect("the first");
        assert_eq!(e["event"], "port-progress");
        assert_eq!(e["after_s"], 10.0);
        assert_eq!(e["port_says"], "victory_gpu::host: host D3D12 device ready");
        assert!(e["preload"].is_null());
        assert!(p.due(101.0, 90.0, None, None, 4.0).is_none(), "throttled");
        let pre = st::PreloadProgress { fraction: 0.25, step: "translating shaders: 23,000 of about 25,769".into(), part: 1, parts: 3, left_s: Some(700.0), ..Default::default() };
        let e = p.due(102.0, 90.0, Some(&pre), None, 0.0).expect("a preload started: at once");
        assert_eq!(e["preload"]["percent"], 25.0);
        assert_eq!(e["preload"]["parts"], 3);
        assert!(p.due(110.0, 90.0, Some(&pre), None, 0.0).is_none());
        assert!(p.due(117.5, 90.0, Some(&pre), None, 0.0).is_some(), "every 15 s");
        let next = st::PreloadProgress { part: 2, ..pre.clone() };
        assert!(p.due(118.0, 90.0, Some(&next), None, 0.0).is_some(), "a new step: at once");
    }
}
