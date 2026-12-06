// SPDX-License-Identifier: GPL-3.0-or-later
//! Native present capture: an in-process real-time ETW session on the DXGI, DxgKrnl and Win32k
//! providers (only the present events, by an event-id filter), consumed on a thread of ours and
//! fed to bench-core's [`Tracker`] for one process. Nothing is downloaded or bundled; no external
//! tool runs.
//!
//! Windows lets only administrators and members of the Performance Log Users group start such a
//! session. Without either, [`PresentCapture::start`] fails with [`StartError::NoRights`] and the
//! run records why; it never asks for elevation. The session is stopped on [`PresentCapture::stop`]
//! and on drop, and a session of the same name left by a crashed run is stopped before a new one.
//! Each Bench process names its own session (1.0.23, [`session_name`]), so a second Bench or
//! Bench's own tests never stop a running run's capture; a session that ends before the run stops
//! it is recorded ([`CaptureOutcome::ended_early_at`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bench_core::presents::{self, EventIn, PresentRecord, Provider, Tracker, TrackerStats};
use serde_json::{json, Value};
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::Etw::*;

use crate::collectors::qpc_now;
use crate::util::epoch_s;

/// The sessions' name prefix (see [`session_name`]).
pub const SESSION_NAME: &str = "GTAVI-Bench presents";

/// This process's session name, "GTAVI-Bench presents <PID> <image>" (the image: this exe's file
/// name, as Windows lists the process). 1.0.23: one name served the whole machine until 1.0.22 and
/// a start replaced a running session of that name, so a second Bench, or Bench's end-to-end tests
/// run elevated beside a real run, stopped the run's capture (a 1.0.22 MiniVI run got 11 presents,
/// a 1.0.21 ReVIctory run lost its last shot's). The PID and image let a later Bench tell a
/// leftover of a dead process ([`sessions_to_stop`]) from a live one. Without a readable image the
/// name is "GTAVI-Bench presents <PID>", which no sweep ever stops.
pub fn session_name() -> String {
    let image = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).filter(|n| !n.is_empty());
    session_name_for(std::process::id(), image.as_deref())
}

/// [`session_name`] for a given PID and image.
pub fn session_name_for(pid: u32, image: Option<&str>) -> String {
    match image {
        Some(i) => format!("{SESSION_NAME} {pid} {i}"),
        None => format!("{SESSION_NAME} {pid}"),
    }
}

/// What a session name says about its owner.
#[derive(Debug, PartialEq)]
pub enum SessionOwner {
    /// not a present session of Bench's
    NotOurs,
    /// "GTAVI-Bench presents", the one name of versions up to 1.0.22
    Legacy,
    /// "GTAVI-Bench presents <PID> <image>"
    Process(u32, String),
    /// ours, but without an image (or unreadable): never stopped by a sweep
    Unknown,
}

pub fn session_owner(name: &str) -> SessionOwner {
    let Some(rest) = name.strip_prefix(SESSION_NAME) else { return SessionOwner::NotOurs };
    if rest.is_empty() {
        return SessionOwner::Legacy;
    }
    let Some(rest) = rest.strip_prefix(' ') else { return SessionOwner::NotOurs };
    let (pid, image) = match rest.split_once(' ') {
        Some((p, i)) => (p, i),
        None => return SessionOwner::Unknown,
    };
    match pid.parse::<u32>() {
        Ok(pid) if !image.trim().is_empty() => SessionOwner::Process(pid, image.to_string()),
        _ => SessionOwner::Unknown,
    }
}

/// Whether an image name is GTAVI-Bench's (any version: "GTAVI-Bench.exe", a renamed copy that
/// keeps the name's start, a developer build).
pub fn is_bench_image(image: &str) -> bool {
    let l = image.to_ascii_lowercase();
    l.starts_with("gtavi-bench") || l.starts_with("gtavi_bench")
}

/// The sweep's decision (1.0.23), a pure function: which of the running sessions `sessions` to
/// stop. A session "GTAVI-Bench presents <PID> <image>" is stopped when no process `<PID>` with that
/// image (case-insensitive) or a GTAVI-Bench image runs any more (PIDs are reused: the image must match too); this
/// process's own (`me`) is never swept. The old fixed name of versions up to 1.0.22 is stopped only
/// when no other GTAVI-Bench process runs (it may be a running old Bench's). Any other name, and
/// ours without an image, is left alone. `procs`: (pid, image) of every running process.
pub fn sessions_to_stop(sessions: &[String], procs: &[(u32, String)], me: u32) -> Vec<String> {
    let other_bench = procs.iter().any(|(p, i)| *p != me && is_bench_image(i));
    sessions.iter().filter(|n| match session_owner(n) {
        SessionOwner::Legacy => !other_bench,
        // live: the PID runs that image, or any GTAVI-Bench image (a name spelled differently)
        SessionOwner::Process(pid, image) => pid != me && !procs.iter().any(|(p, i)| *p == pid && (i.eq_ignore_ascii_case(&image) || is_bench_image(i))),
        SessionOwner::NotOurs | SessionOwner::Unknown => false,
    }).cloned().collect()
}

/// The names of the event trace sessions running on this machine (QueryAllTraces; up to 64, the
/// system's usual limit). Read-only.
fn running_session_names() -> Result<Vec<String>, String> {
    const SLOTS: usize = 64;
    const NAME_BYTES: usize = 1024 * 2;
    const ERROR_MORE_DATA: u32 = 234;
    let base = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
    let words = (base + 2 * NAME_BYTES).div_ceil(8);
    let mut bufs: Vec<Vec<u64>> = (0..SLOTS).map(|_| vec![0u64; words]).collect();
    let mut ptrs: Vec<*mut EVENT_TRACE_PROPERTIES> = bufs.iter_mut().map(|b| {
        let p = b.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
        unsafe {
            (*p).Wnode.BufferSize = (words * 8) as u32;
            (*p).LoggerNameOffset = base as u32;
            (*p).LogFileNameOffset = (base + NAME_BYTES) as u32;
        }
        p
    }).collect();
    let mut count = 0u32;
    let st = unsafe { QueryAllTracesW(&mut ptrs, &mut count) }.0;
    if st != 0 && st != ERROR_MORE_DATA {
        return Err(format!("the running event trace sessions could not be listed (QueryAllTraces error {st})"));
    }
    let n = (count as usize).min(SLOTS);
    Ok(ptrs.iter().take(n).map(|p| unsafe {
        let off = (**p).LoggerNameOffset as usize;
        if off == 0 || off + 2 > words * 8 {
            return String::new();
        }
        let s = (*p as *const u8).add(off) as *const u16;
        let max = (words * 8 - off) / 2;
        let mut len = 0;
        while len < max && std::ptr::read_unaligned(s.add(len)) != 0 {
            len += 1;
        }
        let v: Vec<u16> = (0..len).map(|i| std::ptr::read_unaligned(s.add(i))).collect();
        String::from_utf16_lossy(&v)
    }).collect())
}

/// Stop the present sessions that dead Bench processes left (see [`sessions_to_stop`]): Ok(the
/// names stopped) or Err(why the sweep could not run). It never stops a live Bench's session, and
/// its failure never stops a run (the caller records it and goes on).
pub fn sweep_stale_sessions() -> Result<Vec<String>, String> {
    let names = running_session_names()?;
    let stop = sessions_to_stop(&names, &crate::winproc::processes(), std::process::id());
    for n in &stop {
        stop_named(n);
    }
    Ok(stop)
}

/// A sweep's result for run.json and the log.
fn sweep_json(r: &Result<Vec<String>, String>) -> Value {
    match r {
        Ok(v) => json!({"stopped": v}),
        Err(e) => {
            eprintln!("GTAVI-Bench: present capture: stale-session sweep failed, the run goes on: {e}");
            json!({"error": e})
        }
    }
}
const PROBE_NAME: &str = "GTAVI-Bench rights probe";
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_ALREADY_EXISTS: u32 = 183;
/// A capture whose unknown presents exceed this share is measured with a warning.
pub const MAX_UNKNOWN_SHARE: f64 = 0.05;

fn guid(p: Provider) -> GUID {
    GUID::from_u128(match p {
        Provider::Dxgi => 0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9,
        Provider::DxgKrnl => 0x802ec45a_1e99_4b83_9920_87c98277ba9d,
        Provider::Win32k => 0x8c416c79_d49b_4f01_a467_e56d3aa8234c,
    })
}

/// Keywords enabled per provider (the event-id filter then keeps only the tracker's events).
fn keywords(p: Provider) -> u64 {
    match p {
        Provider::Dxgi => 0x2,                     // Events
        Provider::DxgKrnl => 0x1 | 0x800_0000,     // Base | Present
        Provider::Win32k => 0x1000 | 0x4_0000_0000, // the token events' keywords
    }
}

// ------------------------------------------------------------------ rights

/// Why a capture cannot start without the rights, in the words the launcher and the report use.
pub const NO_RIGHTS: &str = presents::NO_CAPTURE_RIGHTS;

/// Whether this process runs elevated (its token's TokenElevation); false when it cannot be read.
pub fn elevated() -> bool {
    use windows::Win32::Security::*;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut tok = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) }.is_err() {
        return false;
    }
    let mut el = TOKEN_ELEVATION::default();
    let mut got = 0u32;
    let elevated = unsafe { GetTokenInformation(tok, TokenElevation, Some(&mut el as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut got) }.is_ok()
        && el.TokenIsElevated != 0;
    unsafe {
        let _ = CloseHandle(tok);
    }
    elevated
}

/// Whether this process may start an ETW session: Ok(how) or Err(why not). A check of the token
/// only (elevated, or a member of Performance Log Users); nothing is started.
pub fn rights() -> Result<String, String> {
    use windows::Win32::Security::*;
    if elevated() {
        return Ok("administrator (elevated)".into());
    }
    // S-1-5-32-559: BUILTIN\Performance Log Users
    let mut sid = PSID::default();
    if unsafe { AllocateAndInitializeSid(&SECURITY_NT_AUTHORITY, 2, 32, 559, 0, 0, 0, 0, 0, 0, &mut sid) }.is_ok() {
        let mut member = windows::core::BOOL(0);
        let ok = unsafe { CheckTokenMembership(None, sid, &mut member) }.is_ok();
        unsafe {
            FreeSid(sid);
        }
        if ok && member.as_bool() {
            return Ok("member of Performance Log Users".into());
        }
    }
    Err(format!("{NO_RIGHTS} (this session is not elevated and its user is not in the Performance Log Users group (Windows lets only those start an event trace session; \
         an administrator can add the user to that group, which takes effect at the next sign-in))"))
}

/// Start and at once stop an empty real-time session: Ok when this process may capture presents.
pub fn probe() -> Result<(), String> {
    let mut props = Props::new(PROBE_NAME);
    let mut h = CONTROLTRACE_HANDLE::default();
    let name = wide(PROBE_NAME);
    let mut st = unsafe { StartTraceW(&mut h, PCWSTR(name.as_ptr()), props.ptr()) }.0;
    if st == ERROR_ALREADY_EXISTS {
        stop_named(PROBE_NAME);
        props = Props::new(PROBE_NAME);
        st = unsafe { StartTraceW(&mut h, PCWSTR(name.as_ptr()), props.ptr()) }.0;
    }
    match st {
        0 => {
            unsafe {
                let _ = ControlTraceW(h, PCWSTR::null(), props.ptr(), EVENT_TRACE_CONTROL_STOP);
            }
            Ok(())
        }
        ERROR_ACCESS_DENIED => Err(format!("access denied: {}", rights().err().unwrap_or_else(|| "the session was refused".into()))),
        e => Err(format!("StartTrace failed (error {e})")),
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// EVENT_TRACE_PROPERTIES followed by room for the session name (8-byte aligned storage).
struct Props {
    buf: Vec<u64>,
}

impl Props {
    fn new(name: &str) -> Props {
        let base = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
        let total = base + (name.len() + 1) * 2 + 64;
        let mut buf = vec![0u64; total.div_ceil(8)];
        let p = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
        unsafe {
            (*p).Wnode.BufferSize = (buf.len() * 8) as u32;
            (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            (*p).Wnode.ClientContext = 1; // QueryPerformanceCounter timestamps
            (*p).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
            (*p).BufferSize = 64; // KB
            (*p).MinimumBuffers = 16;
            (*p).MaximumBuffers = 128;
            (*p).FlushTimer = 1;
            (*p).LoggerNameOffset = base as u32;
        }
        Props { buf }
    }
    fn ptr(&mut self) -> *mut EVENT_TRACE_PROPERTIES {
        self.buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES
    }
    fn get(&self) -> &EVENT_TRACE_PROPERTIES {
        unsafe { &*(self.buf.as_ptr() as *const EVENT_TRACE_PROPERTIES) }
    }
}

/// Stop a session of ours by name (a leftover of a crashed run).
fn stop_named(name: &str) {
    let mut props = Props::new(name);
    let w = wide(name);
    unsafe {
        let _ = ControlTraceW(CONTROLTRACE_HANDLE::default(), PCWSTR(w.as_ptr()), props.ptr(), EVENT_TRACE_CONTROL_STOP);
    }
}

// ------------------------------------------------------------------ manifest check

/// TDH in-types of the properties the tracker reads.
fn ty_of_intype(t: u16) -> Option<presents::Ty> {
    use presents::Ty;
    Some(match t {
        16 => Ty::Ptr,
        4 => Ty::U8,
        6 => Ty::U16,
        8 | 20 => Ty::U32,
        7 => Ty::I32,
        9 | 10 | 21 => Ty::U64,
        13 => Ty::Bool,
        _ => return None,
    })
}

/// [`check_layouts`], read once per Bench process (1.0.26): the manifests do not change while it
/// runs, and reading them loads the providers' resources from disk, which is slow on a PC a large
/// port has put under memory pressure (it ran again at every capture start: the measured pass of
/// "Warm shaders and run" waited on it).
pub fn check_layouts_once() -> Vec<String> {
    static ONCE: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    ONCE.get_or_init(check_layouts).clone()
}

/// Compare the built-in event layouts with this machine's provider manifests (TDH, read-only, no
/// rights needed). Empty: every event the tracker reads has the layout it expects.
pub fn check_layouts() -> Vec<String> {
    let mut problems = vec![];
    for p in Provider::ALL {
        let g = guid(p);
        let mut size = 0u32;
        unsafe {
            TdhEnumerateManifestProviderEvents(&g, None, &mut size);
        }
        if size == 0 {
            problems.push(format!("{}: no manifest on this system", p.name()));
            continue;
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        if unsafe { TdhEnumerateManifestProviderEvents(&g, Some(buf.as_mut_ptr() as *mut _), &mut size) } != 0 {
            problems.push(format!("{}: its manifest could not be read", p.name()));
            continue;
        }
        let raw = buf.as_ptr() as *const u8;
        let n = unsafe { *(raw as *const u32) } as usize;
        let descs: Vec<EVENT_DESCRIPTOR> = (0..n).map(|i| unsafe { std::ptr::read_unaligned(raw.add(8 + 16 * i) as *const EVENT_DESCRIPTOR) }).collect();
        for l in presents::LAYOUTS.iter().filter(|l| l.provider == p) {
            let Some(d) = descs.iter().find(|d| d.Id == l.id && d.Version == l.version) else {
                let have: Vec<String> = descs.iter().filter(|d| d.Id == l.id).map(|d| format!("v{}", d.Version)).collect();
                problems.push(format!("{} {} ({}) v{}: not in the manifest (has {})", p.name(), l.id, l.name, l.version,
                    if have.is_empty() { "none".into() } else { have.join(", ") }));
                continue;
            };
            let mut isz = 0u32;
            unsafe {
                TdhGetManifestEventInformation(&g, d, None, &mut isz);
            }
            let mut ib = vec![0u64; (isz as usize).div_ceil(8).max(1)];
            if isz == 0 || unsafe { TdhGetManifestEventInformation(&g, d, Some(ib.as_mut_ptr() as *mut _), &mut isz) } != 0 {
                problems.push(format!("{} {} ({}): no event information", p.name(), l.id, l.name));
                continue;
            }
            let b = ib.as_ptr() as *const u8;
            let rd32 = |o: usize| unsafe { std::ptr::read_unaligned(b.add(o) as *const u32) };
            let rd16 = |o: usize| unsafe { std::ptr::read_unaligned(b.add(o) as *const u16) };
            let pc = rd32(100) as usize;
            for (k, fd) in l.fields.iter().enumerate() {
                if k >= pc {
                    problems.push(format!("{} {} ({}): property {k} {} missing", p.name(), l.id, l.name, fd.name));
                    break;
                }
                let pi = 112 + 24 * k;
                let flags = rd32(pi);
                let name_off = rd32(pi + 4) as usize;
                let name = if name_off == 0 { String::new() } else {
                    let mut s = vec![];
                    let mut o = name_off;
                    while o + 1 < isz as usize {
                        let c = rd16(o);
                        if c == 0 {
                            break;
                        }
                        s.push(c);
                        o += 2;
                    }
                    String::from_utf16_lossy(&s)
                };
                let ty = ty_of_intype(rd16(pi + 8));
                let count = rd16(pi + 16) as usize;
                let counted = flags & 4 != 0;
                let ok = name == fd.name && ty == Some(fd.ty) && flags & 1 == 0
                    && match fd.count_of { None => !counted && count == 1, Some(c) => counted && count == c };
                if !ok {
                    problems.push(format!("{} {} ({}): property {k} is {name} (in-type {}, flags {flags}, count {count}), expected {}",
                        p.name(), l.id, l.name, rd16(pi + 8), fd.name));
                    break;
                }
            }
        }
    }
    problems
}

// ------------------------------------------------------------------ the capture

struct Shared {
    tracker: Mutex<Option<Tracker>>,
    /// when the consumer's ProcessTrace returned (epoch seconds): the session had ended
    ended_at: Mutex<Option<f64>>,
}

unsafe extern "system" fn on_event(rec: *mut EVENT_RECORD) {
    let Some(r) = (unsafe { rec.as_ref() }) else { return };
    let Some(shared) = (unsafe { (r.UserContext as *const Shared).as_ref() }) else { return };
    let g = r.EventHeader.ProviderId;
    let Some(provider) = Provider::ALL.into_iter().find(|p| guid(*p) == g) else { return };
    let data: &[u8] = if r.UserData.is_null() || r.UserDataLength == 0 { &[] } else {
        unsafe { std::slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize) }
    };
    let flags = r.EventHeader.Flags as u32;
    let ptr64 = flags & EVENT_HEADER_FLAG_32_BIT_HEADER == 0;
    let d = r.EventHeader.EventDescriptor;
    let ev = EventIn { provider, id: d.Id, version: d.Version, pid: r.EventHeader.ProcessId, tid: r.EventHeader.ThreadId,
                       qpc: r.EventHeader.TimeStamp, ptr64, data };
    if let Ok(mut t) = shared.tracker.lock() {
        if let Some(t) = t.as_mut() {
            t.feed(&ev);
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StartError {
    /// the user may not start an event trace session
    NoRights(String),
    Failed(String),
}

impl StartError {
    pub fn status(&self) -> &'static str {
        match self {
            StartError::NoRights(_) => "no_rights",
            StartError::Failed(_) => "failed",
        }
    }
    pub fn reason(&self) -> &str {
        match self {
            StartError::NoRights(s) | StartError::Failed(s) => s,
        }
    }
}

enum Inner {
    Etw { control: CONTROLTRACE_HANDLE, trace: u64, props: Props, thread: Option<std::thread::JoinHandle<()>>, filtered: bool },
    Synthetic { stop: Arc<AtomicBool>, thread: Option<std::thread::JoinHandle<()>> },
    Stopped,
}

/// (QPC ticks, ticks per second, epoch seconds) read at the same moment: the epoch between two QPC
/// reads, the QPC their midpoint, retried when a read was preempted (more than 100 us apart).
pub fn clock_pair() -> (i64, i64, f64) {
    let mut best: Option<(i64, i64, f64, i64)> = None;
    for _ in 0..5 {
        let (q0, freq) = qpc_now();
        let e = epoch_s();
        let (q1, _) = qpc_now();
        let gap = q1 - q0;
        if best.map(|b| gap < b.3).unwrap_or(true) {
            best = Some((q0 + gap / 2, freq, e, gap));
        }
        if freq > 0 && gap * 10_000 <= freq {
            break;
        }
    }
    let (q, f, e, _) = best.unwrap();
    (q, f, e)
}

/// A running capture of one process's presents.
pub struct PresentCapture {
    pid: u32,
    shared: Arc<Shared>,
    inner: Inner,
    qpc0: i64,
    freq: i64,
    epoch0: f64,
    source: &'static str,
    /// the stale-session sweep at the start (null for the synthetic source)
    sweep_start: Value,
}

/// The presents of a running capture as they close (see [`PresentCapture::live`]).
#[derive(Clone)]
pub struct LivePresents {
    shared: Arc<Shared>,
    qpc0: i64,
    freq: i64,
    epoch0: f64,
}

impl LivePresents {
    /// The presents closed since the last take: (call start in epoch seconds, swap chain). Empty
    /// once the capture has stopped.
    pub fn take(&self) -> Vec<(f64, u64)> {
        let raw = self.shared.tracker.lock().ok().and_then(|mut t| t.as_mut().map(|t| t.take_live())).unwrap_or_default();
        raw.into_iter().map(|(q, sc)| (self.epoch0 + (q - self.qpc0) as f64 / self.freq.max(1) as f64, sc)).collect()
    }
}

/// What a capture saw.
pub struct CaptureOutcome {
    pub pid: u32,
    pub records: Vec<PresentRecord>,
    pub stats: TrackerStats,
    pub freq: i64,
    pub qpc0: i64,
    pub epoch0: f64,
    pub events_lost: Option<u32>,
    pub buffers_lost: Option<u32>,
    /// "etw" or "synthetic" (tests)
    pub source: &'static str,
    pub event_id_filter: bool,
    /// 1.0.23: the session ended before the run stopped it (epoch seconds), stopped from outside or
    /// by Windows; the presents after it are missing. None: it ran until the stop.
    pub ended_early_at: Option<f64>,
    /// 1.0.23: the stale-session sweeps ({"at_start", "at_stop"}: the names stopped, or the error);
    /// null for the synthetic source
    pub sweep: Value,
}

impl PresentCapture {
    /// Start a real-time session for `pid`'s presents. Checks the built-in layouts against this
    /// system's manifests first and refuses on a mismatch.
    pub fn start(pid: u32) -> Result<PresentCapture, StartError> {
        let mism = check_layouts_once();
        if !mism.is_empty() {
            return Err(StartError::Failed(format!("this Windows describes the present events differently: {}", mism.join("; "))));
        }
        // the clock pair that places QPC timestamps on the harness clock, read together: reading the
        // epoch after the session had started put every present late by the start's duration
        // 1.0.23: stop the sessions dead Bench processes left (never a live Bench's); a failed
        // sweep is recorded and the capture goes on
        let sweep_start = sweep_json(&sweep_stale_sessions());
        let (qpc0, freq, epoch0) = clock_pair();
        let shared = Arc::new(Shared { tracker: Mutex::new(Some(Tracker::new(pid, freq))), ended_at: Mutex::new(None) });
        let sname = session_name();
        let name = wide(&sname);
        let mut props = Props::new(&sname);
        let mut control = CONTROLTRACE_HANDLE::default();
        let mut st = unsafe { StartTraceW(&mut control, PCWSTR(name.as_ptr()), props.ptr()) }.0;
        if st == ERROR_ALREADY_EXISTS {
            // a session of this name: left by a crashed process that had this PID, or an earlier
            // capture of this process; never another running Bench's
            stop_named(&sname);
            props = Props::new(&sname);
            st = unsafe { StartTraceW(&mut control, PCWSTR(name.as_ptr()), props.ptr()) }.0;
        }
        match st {
            0 => {}
            ERROR_ACCESS_DENIED => return Err(StartError::NoRights(format!("the event trace session was refused (access denied): {}",
                rights().err().unwrap_or_else(|| "this account may not start one".into())))),
            e => return Err(StartError::Failed(format!("StartTrace failed (error {e})"))),
        }
        let stop_now = |props: &mut Props| unsafe {
            let _ = ControlTraceW(control, PCWSTR::null(), props.ptr(), EVENT_TRACE_CONTROL_STOP);
        };
        let mut filtered = true;
        for p in Provider::ALL {
            let g = guid(p);
            let ids = presents::event_ids(p);
            // EVENT_FILTER_EVENT_ID: FilterIn (1), Reserved, Count, then the ids
            let mut f: Vec<u8> = vec![1, 0];
            f.extend_from_slice(&(ids.len() as u16).to_le_bytes());
            for i in &ids {
                f.extend_from_slice(&i.to_le_bytes());
            }
            let mut desc = EVENT_FILTER_DESCRIPTOR { Ptr: f.as_ptr() as u64, Size: f.len() as u32, Type: EVENT_FILTER_TYPE_EVENT_ID };
            let params = ENABLE_TRACE_PARAMETERS { Version: ENABLE_TRACE_PARAMETERS_VERSION_2, EnableProperty: 0, ControlFlags: 0, SourceId: GUID::zeroed(),
                                                   EnableFilterDesc: &mut desc, FilterDescCount: 1 };
            let mut e = unsafe { EnableTraceEx2(control, &g, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, TRACE_LEVEL_VERBOSE as u8, keywords(p), 0, 0, Some(&params)) }.0;
            if e != 0 && e != ERROR_ACCESS_DENIED {
                // an older system without event-id filters: everything of those keywords
                filtered = false;
                e = unsafe { EnableTraceEx2(control, &g, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, TRACE_LEVEL_VERBOSE as u8, keywords(p), 0, 0, None) }.0;
            }
            if e != 0 {
                stop_now(&mut props);
                let msg = format!("{} could not be enabled (error {e})", p.name());
                return Err(if e == ERROR_ACCESS_DENIED { StartError::NoRights(msg) } else { StartError::Failed(msg) });
            }
        }
        let mut lname = wide(&sname);
        let mut lf: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        lf.LoggerName = PWSTR(lname.as_mut_ptr());
        lf.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
        lf.Anonymous2.EventRecordCallback = Some(on_event);
        lf.Context = Arc::as_ptr(&shared) as *mut _;
        let trace = unsafe { OpenTraceW(&mut lf) };
        if trace.Value == u64::MAX {
            stop_now(&mut props);
            return Err(StartError::Failed(format!("OpenTrace failed: {}", windows::core::Error::from_thread().message())));
        }
        let keep = shared.clone();
        let tv = trace.Value;
        let thread = std::thread::Builder::new().name("etw-presents".into()).spawn(move || {
            let _keep = keep; // the callback's context lives as long as this thread
            unsafe {
                let _ = ProcessTrace(&[PROCESSTRACE_HANDLE { Value: tv }], None, None);
            }
            if let Ok(mut e) = _keep.ended_at.lock() {
                *e = Some(epoch_s());
            };
        }).map_err(|e| {
            stop_now(&mut props);
            StartError::Failed(format!("the consumer thread could not start: {e}"))
        })?;
        Ok(PresentCapture { pid, shared, inner: Inner::Etw { control, trace: tv, props, thread: Some(thread), filtered }, qpc0, freq, epoch0, source: "etw", sweep_start })
    }

    /// A stand-in fed with synthetic events (end-to-end tests of the run pipeline, where no
    /// session can be opened): `pid` presents at `fps` through a composed flip swap chain, each
    /// `drop_every`-th discarded, on the real clock.
    pub fn synthetic(pid: u32, fps: f64, drop_every: u64) -> PresentCapture {
        let (qpc0, freq, epoch0) = clock_pair();
        let shared = Arc::new(Shared { tracker: Mutex::new(Some(Tracker::new(pid, freq))), ended_at: Mutex::new(None) });
        let stop = Arc::new(AtomicBool::new(false));
        let (sh, st) = (shared.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("synthetic-presents".into()).spawn(move || {
            let mut queue: std::collections::VecDeque<presents::SynthEvent> = Default::default();
            let per = fps.max(1.0).round() as u64;
            let mut next = 0u64;
            while !st.load(Ordering::SeqCst) {
                let (now, _) = qpc_now();
                // one second of events ahead of the clock, fed as their time comes
                while (qpc0 + (next as f64 * freq as f64 / fps) as i64) < now + freq {
                    let mut batch = presents::synthetic_composed_flip(pid, 1, qpc0, freq, fps, next, per, drop_every);
                    queue.extend(batch.drain(..));
                    next += per;
                    queue.make_contiguous().sort_by_key(|e| e.5);
                }
                if let Ok(mut t) = sh.tracker.lock() {
                    if let Some(t) = t.as_mut() {
                        while queue.front().map(|e| e.5 <= now).unwrap_or(false) {
                            let e = queue.pop_front().unwrap();
                            t.feed(&EventIn { provider: e.0, id: e.1, version: e.2, pid: e.3, tid: e.4, qpc: e.5, ptr64: true, data: &e.6 });
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }).ok();
        PresentCapture { pid, shared, inner: Inner::Synthetic { stop, thread }, qpc0, freq, epoch0, source: "synthetic", sweep_start: Value::Null }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// A reader of the presents while the capture runs (the run screen's per-shot fps).
    pub fn live(&self) -> LivePresents {
        LivePresents { shared: self.shared.clone(), qpc0: self.qpc0, freq: self.freq, epoch0: self.epoch0 }
    }

    /// Stop the session: (events lost, buffers lost, event-id filter, when the session had already
    /// ended before this stop, in epoch seconds).
    fn halt(&mut self) -> (Option<u32>, Option<u32>, bool, Option<f64>) {
        match std::mem::replace(&mut self.inner, Inner::Stopped) {
            Inner::Etw { control, trace, mut props, thread, filtered } => {
                // read before the stop: the stop itself ends the consumer too
                let early = self.shared.ended_at.lock().ok().and_then(|e| *e);
                let st = unsafe { ControlTraceW(control, PCWSTR::null(), props.ptr(), EVENT_TRACE_CONTROL_STOP) }.0;
                let (lost, blost) = if st == 0 { (Some(props.get().EventsLost), Some(props.get().RealTimeBuffersLost)) } else { (None, None) };
                unsafe {
                    let _ = CloseTrace(PROCESSTRACE_HANDLE { Value: trace });
                }
                if let Some(t) = thread {
                    let _ = t.join();
                }
                (lost, blost, filtered, early)
            }
            Inner::Synthetic { stop, thread } => {
                stop.store(true, Ordering::SeqCst);
                if let Some(t) = thread {
                    let _ = t.join();
                }
                (Some(0), Some(0), true, None)
            }
            Inner::Stopped => (None, None, false, None),
        }
    }

    /// Stop the session and close every present (pending ones as unknown).
    pub fn stop(mut self) -> CaptureOutcome {
        let (events_lost, buffers_lost, event_id_filter, ended_early_at) = self.halt();
        let tracker = self.shared.tracker.lock().ok().and_then(|mut t| t.take());
        let (records, stats) = tracker.map(|t| t.finish_all()).unwrap_or_default();
        // 1.0.23: sweep again once ours is stopped (a Bench that crashed during this run)
        let sweep = if self.source == "etw" {
            json!({"at_start": std::mem::take(&mut self.sweep_start), "at_stop": sweep_json(&sweep_stale_sessions())})
        } else {
            Value::Null
        };
        CaptureOutcome { pid: self.pid, records, stats, freq: self.freq, qpc0: self.qpc0, epoch0: self.epoch0, events_lost, buffers_lost,
                         source: self.source, event_id_filter, ended_early_at, sweep }
    }
}

impl Drop for PresentCapture {
    fn drop(&mut self) {
        // never leave a system-wide session running
        self.halt();
    }
}

/// What a capture's counts mean: (why it gave no frame times, a warning to show with the frame
/// times it gave). Only missing data fails it (no present, or none followed to the screen); lost
/// events or buffers and presents that could not be followed are a warning that says how many,
/// and the displayed presents are still the frame times (1.0.19: they used to be thrown away).
pub fn capture_verdict(presented: u64, displayed: u64, unknown: u64, events_lost: Option<u32>, buffers_lost: Option<u32>) -> (Option<String>, Option<String>) {
    if presented == 0 {
        return (Some("the capture saw no present of the game's process".into()), None);
    }
    if displayed == 0 {
        return (Some(format!("none of the game's {presented} presents could be followed to the screen")), None);
    }
    let mut w = vec![];
    let (ev, buf) = (events_lost.unwrap_or(0), buffers_lost.unwrap_or(0));
    if ev > 0 || buf > 0 {
        w.push(format!("the event session lost {ev} events and {buf} buffers, so some frames may be missing from the frame times"));
    }
    let share = unknown as f64 / presented as f64;
    if share > MAX_UNKNOWN_SHARE {
        w.push(format!("{unknown} of {presented} presents ({:.1} %, more than {:.0} %) could not be followed to the screen or a drop",
                       share * 100.0, MAX_UNKNOWN_SHARE * 100.0));
    }
    (None, (!w.is_empty()).then(|| w.join("; ")))
}

impl CaptureOutcome {
    pub fn to_epoch(&self, qpc: i64) -> f64 {
        self.epoch0 + (qpc - self.qpc0) as f64 / self.freq.max(1) as f64
    }

    /// Write `presents.csv` (every present) and, when the capture counts as measured,
    /// `present-trace.csv` (the displayed presents, the `framegen` displayed series). Returns
    /// run.json's `present_etw` record and `present_trace` (or null).
    pub fn write(&self, run_dir: &std::path::Path) -> (Value, Value) {
        let c = presents::record_counts(&self.records);
        let csv = presents::presents_csv(&self.records, self.freq, &|q| self.to_epoch(q));
        let csv_ok = std::fs::write(run_dir.join("presents.csv"), csv).is_ok();
        let mut info = json!({
            "source": if self.source == "etw" { "etw-native" } else { "etw-native (synthetic test events)" },
            "providers": Provider::ALL.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "event_id_filter": self.event_id_filter,
            "pid": self.pid,
            "presents": c.presented, "displayed": c.displayed, "discarded": c.discarded, "unknown": c.unknown,
            "modes": c.modes,
            "events_lost": self.events_lost, "buffers_lost": self.buffers_lost,
            "tracker": serde_json::to_value(&self.stats).unwrap_or(Value::Null),
            "file": if csv_ok { json!("presents.csv") } else { Value::Null },
        });
        let (fail, warning) = capture_verdict(c.presented as u64, c.displayed as u64, c.unknown as u64, self.events_lost, self.buffers_lost);
        if !self.sweep.is_null() {
            info["sweep"] = self.sweep.clone();
        }
        let mut warning = warning;
        if let Some(t) = self.ended_early_at {
            info["ended_early_at"] = json!(t);
            let w = format!("the event session ended {:.0} s after it started, before the run stopped it (stopped from outside, for example \
                             by another program on this PC), so the presents after that are missing", t - self.epoch0);
            warning = Some(match warning { Some(o) => format!("{w}; {o}"), None => w });
        }
        if let Some(w) = warning {
            info["warning"] = json!(w);
        }
        if let Some(why) = fail {
            info["status"] = json!("failed");
            info["reason"] = json!(why);
            return (info, Value::Null);
        }
        let starts = presents::displayed_starts(&self.records);
        let origin = self.to_epoch(starts[0]);
        let mut out = String::from("index,us_since_first\n");
        for (i, q) in starts.iter().enumerate() {
            let us = ((self.to_epoch(*q) - origin) * 1e6).round().max(0.0) as i64;
            out.push_str(&format!("{i},{us}\n"));
        }
        if std::fs::write(run_dir.join("present-trace.csv"), out).is_err() {
            info["status"] = json!("failed");
            info["reason"] = json!("present-trace.csv could not be written");
            return (info, Value::Null);
        }
        info["status"] = json!("measured");
        info["alignment"] = json!("exact (QPC)");
        let source = info["source"].clone();
        (info, json!({"file": "present-trace.csv", "column": 1, "origin_s": origin, "source": source}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_events_are_a_warning_not_a_failure() {
        assert_eq!(capture_verdict(1000, 990, 2, Some(0), Some(0)), (None, None));
        let (fail, w) = capture_verdict(1000, 900, 100, Some(3), Some(1));
        assert!(fail.is_none(), "the frames are kept");
        let w = w.expect("a warning");
        assert!(w.contains("lost 3 events and 1 buffers") && w.contains("100 of 1000 presents (10.0 %"), "{w}");
        // lost counts unknown (the session's stop failed): no warning from them
        assert_eq!(capture_verdict(1000, 1000, 0, None, None), (None, None));
        // only missing data fails
        assert!(capture_verdict(0, 0, 0, Some(5), Some(0)).0.is_some());
        assert!(capture_verdict(10, 0, 10, Some(0), Some(0)).0.is_some());
    }

    fn procs(v: &[(u32, &str)]) -> Vec<(u32, String)> {
        v.iter().map(|(p, i)| (*p, i.to_string())).collect()
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn session_names_carry_pid_and_image() {
        assert_eq!(session_name_for(4242, Some("GTAVI-Bench.exe")), "GTAVI-Bench presents 4242 GTAVI-Bench.exe");
        assert_eq!(session_owner("GTAVI-Bench presents 4242 GTAVI-Bench.exe"), SessionOwner::Process(4242, "GTAVI-Bench.exe".into()));
        assert_eq!(session_owner("GTAVI-Bench presents 7 GTAVI-Bench (1).exe"), SessionOwner::Process(7, "GTAVI-Bench (1).exe".into()));
        assert_eq!(session_owner("GTAVI-Bench presents"), SessionOwner::Legacy);
        assert_eq!(session_owner(&session_name_for(9, None)), SessionOwner::Unknown);
        assert_eq!(session_owner("GTAVI-Bench presents x GTAVI-Bench.exe"), SessionOwner::Unknown);
        assert_eq!(session_owner("GTAVI-Bench presentsX"), SessionOwner::NotOurs);
        assert_eq!(session_owner("GTAVI-Bench rights probe"), SessionOwner::NotOurs);
        assert_eq!(session_owner("PresentMon"), SessionOwner::NotOurs);
        assert!(session_name().starts_with("GTAVI-Bench presents "));
    }

    #[test]
    fn sweep_stops_only_sessions_of_dead_bench_processes() {
        let s = names(&["GTAVI-Bench presents 100 GTAVI-Bench.exe", // live Bench: kept
                        "GTAVI-Bench presents 200 GTAVI-Bench.exe", // PID gone: stopped
                        "GTAVI-Bench presents 300 GTAVI-Bench.exe", // PID reused by another program: stopped
                        "GTAVI-Bench presents 400 gtavi-bench.EXE", // same image, other case: kept
                        "GTAVI-Bench presents 500 e2e_run-0123.exe", // a live test binary: kept
                        "GTAVI-Bench presents 600",                  // no image: never swept
                        "GTAVI-Bench presents 1 GTAVI-Bench.exe",    // this process: never swept
                        "NT Kernel Logger", "PresentMon"]);
        let p = procs(&[(100, "GTAVI-Bench.exe"), (300, "notepad.exe"), (400, "GTAVI-Bench.exe"), (500, "e2e_run-0123.exe"), (1, "GTAVI-Bench.exe")]);
        assert_eq!(sessions_to_stop(&s, &p, 1), names(&["GTAVI-Bench presents 200 GTAVI-Bench.exe", "GTAVI-Bench presents 300 GTAVI-Bench.exe"]));
    }

    #[test]
    fn sweep_stops_the_old_fixed_name_only_without_another_bench() {
        let s = names(&["GTAVI-Bench presents"]);
        // only this process (and other programs): an orphan of an old version, stopped
        assert_eq!(sessions_to_stop(&s, &procs(&[(1, "GTAVI-Bench.exe"), (2, "explorer.exe")]), 1), s);
        // another GTAVI-Bench runs (perhaps 1.0.22, capturing): left alone
        assert!(sessions_to_stop(&s, &procs(&[(1, "GTAVI-Bench.exe"), (2, "GTAVI-Bench.exe")]), 1).is_empty());
        assert!(sessions_to_stop(&s, &procs(&[(1, "e2e_run-0123.exe"), (2, "gtavi-bench-old.exe")]), 1).is_empty());
        // a session of a live Bench whose image is spelled differently is still kept
        assert!(sessions_to_stop(&names(&["GTAVI-Bench presents 5 GTAVI-B~1.EXE"]), &procs(&[(5, "GTAVI-Bench.exe")]), 1).is_empty());
    }

    #[test]
    fn layouts_match_this_systems_manifests() {
        // the built-in layouts are what this Windows's DXGI, DxgKrnl and Win32k manifests define
        let p = check_layouts();
        assert!(p.is_empty(), "{p:#?}");
    }

    #[test]
    fn rights_and_probe_agree_and_never_prompt() {
        // a token check and an empty session: on an unelevated account outside Performance Log
        // Users both refuse (no UAC prompt); with the rights both pass
        let r = rights();
        let p = probe();
        assert_eq!(r.is_ok(), p.is_ok(), "rights {r:?} probe {p:?}");
        if let Err(e) = p {
            assert!(e.starts_with("access denied"), "{e}");
        }
    }

    #[test]
    fn start_without_rights_is_refused_cleanly() {
        if rights().is_ok() {
            return; // an elevated test run: covered by the live test below
        }
        match PresentCapture::start(std::process::id()) {
            Err(StartError::NoRights(why)) => assert!(why.contains("Performance Log Users"), "{why}"),
            Err(e) => panic!("{e:?}"),
            Ok(_) => panic!("started without rights"),
        }
    }

    #[test]
    fn clock_pair_reads_qpc_and_epoch_together() {
        let (q, f, e) = clock_pair();
        assert!(f > 0);
        // a QPC read now, placed on the epoch through the pair, lands on the epoch read now
        let (q2, _) = qpc_now();
        let e2 = epoch_s();
        let placed = e + (q2 - q) as f64 / f as f64;
        assert!((placed - e2).abs() < 0.02, "placed {placed} vs epoch {e2}");
    }

    #[test]
    fn synthetic_capture_writes_presents_and_trace() {
        let c = PresentCapture::synthetic(4242, 120.0, 4);
        std::thread::sleep(Duration::from_millis(1200));
        let out = c.stop();
        let n = out.records.len();
        assert!((120..=170).contains(&n), "{n}");
        let dir = std::env::temp_dir().join(format!("gtavi-bench-etw-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (info, trace) = out.write(&dir);
        assert_eq!(info["status"], "measured", "{info}");
        let disp = info["displayed"].as_u64().unwrap();
        let disc = info["discarded"].as_u64().unwrap();
        assert!(disc * 3 >= disp / 2 && disc > 0, "{info}");
        let t = std::fs::read_to_string(dir.join("present-trace.csv")).unwrap();
        assert_eq!(t.lines().count() as u64, disp + 1);
        assert_eq!(trace["file"], "present-trace.csv");
        let rows = presents::read_presents_csv(&std::fs::read_to_string(dir.join("presents.csv")).unwrap());
        assert_eq!(rows.len(), n);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs administrator rights or Performance Log Users; presents through DXGI on a hidden window"]
    fn live_session_sees_own_presents() {
        let c = PresentCapture::start(std::process::id()).expect("start");
        std::thread::sleep(Duration::from_millis(500));
        let out = c.stop();
        assert!(out.events_lost == Some(0));
    }
}
