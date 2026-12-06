// SPDX-License-Identifier: GPL-3.0-or-later
//! The commit guard (1.0.22): while a port runs under Bench, Bench watches the PC's free system
//! commit (what Windows can still promise programs: RAM plus the page file). When it stays under a
//! floor, Bench ends the port's processes (its Job: only what the run started) before the PC runs
//! out, and says why: which process held how much, and how much was free at the stop.
//!
//! Why (2026-12-06): a larp run's private commit grew from 26 GB to 61 GB in about three minutes,
//! until Windows' commit limit was reached (0.2 GB free); larp then aborted on a failed allocation,
//! and every other program on the PC was refused memory for those seconds (the tool's own allocator
//! retried twice, `crate::crashguard`).
//!
//! The trigger ([`Trigger`]): free commit under the floor on two samples in a row, at most
//! [`PAIR_MAX_GAP_S`] apart, with the commit limit not grown between them. A limit that grows is a
//! page file Windows is still enlarging: that makes room by itself, so the guard waits for it. The
//! samples come every second, every [`FAST_MS`] once free commit is under [`fast_below`] (a port that
//! grows by a few hundred MB a second crosses the last GiB in seconds). The floor is the config's
//! `[memory] commit_floor_mib` (default [`DEFAULT_FLOOR_MIB`]; 0: off). A normal run never gets near
//! it: a PC with less than 1 GiB of commit left is failing allocations already.
//!
//! The stop path allocates nothing until the port is ended: the Job's process list, their memory
//! and names are read into fixed buffers on the stack, the Job is ended, and only then (with the
//! port's memory given back) is the record made. The thread itself is started with the port.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::winproc::Launched;

/// The report flag and warning of a run the guard stopped.
pub const FLAG: &str = "COMMIT_GUARD_STOP";
/// How the guard's reason starts (the results screen tells it from a failure by it).
pub const MESSAGE_START: &str = "Bench stopped the port to keep the PC from running out of memory";
/// The floor when the config does not set one: 1 GiB of free system commit.
pub const DEFAULT_FLOOR_MIB: u64 = 1024;
/// Two samples under the floor count only this close together (seconds).
pub const PAIR_MAX_GAP_S: f64 = 1.5;
/// The sampling interval, and the faster one once free commit is low.
pub const SLOW_MS: u64 = 1000;
pub const FAST_MS: u64 = 500;
/// Processes read at the stop (a port and its helpers: a handful).
const MAX_ROWS: usize = 32;
/// A Job's process list read at the stop: at most this many.
const MAX_PIDS: usize = 64;

const GIB: f64 = (1u64 << 30) as f64;

/// Free commit under which the guard samples every [`FAST_MS`]: four times the floor, at least 4 GiB.
pub fn fast_below(floor: u64) -> u64 {
    floor.saturating_mul(4).max(4 << 30)
}

/// The floor from the config: `[memory] commit_floor_mib` (0: off), else [`DEFAULT_FLOOR_MIB`]. In bytes;
/// None when off. A value above 64 GiB is taken as 64 GiB (a floor above the PC's commit would stop every run).
pub fn floor_from_config(cfg: &serde_json::Value) -> Option<u64> {
    let mib = match cfg.pointer("/memory/commit_floor_mib") {
        Some(v) => v.as_u64().or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as u64)).unwrap_or(DEFAULT_FLOOR_MIB),
        None => DEFAULT_FLOOR_MIB,
    };
    (mib > 0).then(|| mib.min(64 * 1024) << 20)
}

/// One reading of the PC's commit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// Seconds on any steady clock.
    pub t: f64,
    /// Free commit (bytes).
    pub avail: u64,
    /// The commit limit (bytes).
    pub limit: u64,
}

/// The guard's decision, from the samples alone (no Windows call: tested as it is).
#[derive(Debug, Clone)]
pub struct Trigger {
    floor: u64,
    prev: Option<Sample>,
}

impl Trigger {
    pub fn new(floor: u64) -> Trigger {
        Trigger { floor, prev: None }
    }

    pub fn floor(&self) -> u64 {
        self.floor
    }

    /// True when the port is to be stopped now: this sample and the one before are under the floor,
    /// at most [`PAIR_MAX_GAP_S`] apart, and the commit limit did not grow between them.
    pub fn feed(&mut self, s: Sample) -> bool {
        let fire = s.avail < self.floor
            && self.prev.is_some_and(|p| p.avail < self.floor && s.t - p.t <= PAIR_MAX_GAP_S && s.t >= p.t && s.limit <= p.limit);
        self.prev = Some(s);
        fire
    }

    /// The wait before the next sample.
    pub fn interval(&self, avail: u64) -> Duration {
        Duration::from_millis(if avail < fast_below(self.floor) { FAST_MS } else { SLOW_MS })
    }

    /// The sample before the latest (for the record).
    pub fn previous(&self) -> Option<Sample> {
        self.prev
    }
}

// Raw imports: the stop path runs while Windows may refuse memory, so nothing on it allocates (the
// windows crate's Result and Error types are avoided there).
#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn GetCurrentProcess() -> isize;
    fn DuplicateHandle(src_proc: isize, src: isize, dst_proc: isize, dst: *mut isize, access: u32, inherit: i32, options: u32) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn QueryInformationJobObject(job: isize, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn TerminateJobObject(job: isize, code: u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn K32GetProcessMemoryInfo(h: isize, pmc: *mut Pmc, cb: u32) -> i32;
    fn QueryFullProcessImageNameW(h: isize, flags: u32, name: *mut u16, len: *mut u32) -> i32;
    fn GlobalMemoryStatusEx(m: *mut MemStatus) -> i32;
}

const DUPLICATE_SAME_ACCESS: u32 = 2;
const JOB_BASIC_PROCESS_ID_LIST: u32 = 3;
const JOB_BASIC_ACCOUNTING: u32 = 1;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
/// The exit code of a process the guard ended (shown as the port's exit code).
pub const EXIT_CODE: u32 = 0xC0DE_0C0F;

#[repr(C)]
#[derive(Default)]
struct Pmc {
    cb: u32,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged: usize,
    quota_paged: usize,
    quota_peak_nonpaged: usize,
    quota_nonpaged: usize,
    pagefile: usize,
    peak_pagefile: usize,
    private_usage: usize,
}

#[repr(C)]
#[derive(Default)]
struct MemStatus {
    len: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_ext_virtual: u64,
}

#[repr(C)]
struct PidList {
    assigned: u32,
    in_list: u32,
    ids: [usize; MAX_PIDS],
}

#[repr(C)]
#[derive(Default)]
struct Accounting {
    total_user: i64,
    total_kernel: i64,
    this_user: i64,
    this_kernel: i64,
    page_faults: u32,
    total_processes: u32,
    active_processes: u32,
    terminated_processes: u32,
}

/// The PC's commit now (free, limit), without allocating.
pub fn commit_now() -> Option<(u64, u64)> {
    let mut m = MemStatus { len: std::mem::size_of::<MemStatus>() as u32, ..Default::default() };
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some((m.avail_page_file, m.total_page_file))
}

/// A second handle on a started port's Job, owned by the guard's thread: it lists the Job's
/// processes and ends them, nothing else.
pub struct JobRef(isize);

unsafe impl Send for JobRef {}
unsafe impl Sync for JobRef {}

impl JobRef {
    pub fn of(p: &Launched) -> Option<JobRef> {
        let src = p.job_handle().0 as isize;
        let mut dup = 0isize;
        let ok = unsafe { DuplicateHandle(GetCurrentProcess(), src, GetCurrentProcess(), &mut dup, 0, 0, DUPLICATE_SAME_ACCESS) };
        (ok != 0 && dup != 0).then_some(JobRef(dup))
    }

    /// Processes in the Job now (into `out`; their count).
    fn pids(&self, out: &mut [u32; MAX_PIDS]) -> usize {
        let mut list = PidList { assigned: 0, in_list: 0, ids: [0; MAX_PIDS] };
        let ok = unsafe {
            QueryInformationJobObject(self.0, JOB_BASIC_PROCESS_ID_LIST, &mut list as *mut PidList as *mut c_void,
                                      std::mem::size_of::<PidList>() as u32, std::ptr::null_mut())
        };
        // a Job with more processes than the list holds answers ERROR_MORE_DATA with the list filled
        let n = (list.in_list as usize).min(MAX_PIDS);
        if ok == 0 && n == 0 {
            return 0;
        }
        for i in 0..n {
            out[i] = list.ids[i] as u32;
        }
        n
    }

    fn active(&self) -> Option<u32> {
        let mut a = Accounting::default();
        let ok = unsafe {
            QueryInformationJobObject(self.0, JOB_BASIC_ACCOUNTING, &mut a as *mut Accounting as *mut c_void,
                                      std::mem::size_of::<Accounting>() as u32, std::ptr::null_mut())
        };
        (ok != 0).then_some(a.active_processes)
    }

    fn kill(&self) -> bool {
        unsafe { TerminateJobObject(self.0, EXIT_CODE) != 0 }
    }
}

impl Drop for JobRef {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// One process read at the stop, on the stack.
#[derive(Clone, Copy)]
struct Row {
    pid: u32,
    private: u64,
    name: [u16; 128],
    len: usize,
}

impl Row {
    const EMPTY: Row = Row { pid: 0, private: 0, name: [0; 128], len: 0 };

    fn read(pid: u32) -> Row {
        let mut r = Row { pid, ..Row::EMPTY };
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 {
                return r;
            }
            let mut pmc = Pmc { cb: std::mem::size_of::<Pmc>() as u32, ..Default::default() };
            if K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) != 0 {
                r.private = pmc.private_usage as u64;
            }
            let mut full = [0u16; 520];
            let mut n = full.len() as u32;
            if QueryFullProcessImageNameW(h, 0, full.as_mut_ptr(), &mut n) != 0 {
                let full = &full[..n as usize];
                let start = full.iter().rposition(|c| *c == b'\\' as u16 || *c == b'/' as u16).map_or(0, |i| i + 1);
                let base = &full[start..];
                let k = base.len().min(r.name.len());
                r.name[..k].copy_from_slice(&base[..k]);
                r.len = k;
            }
            CloseHandle(h);
        }
        r
    }
}

/// A process the port's Job held at the stop.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Held {
    pub pid: u32,
    pub name: String,
    pub private_bytes: u64,
}

/// What the guard did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GuardStop {
    pub floor_bytes: u64,
    /// Free commit and the commit limit at the sample that stopped the port, and at the one before.
    pub free_bytes: u64,
    pub limit_bytes: u64,
    pub previous_free_bytes: Option<u64>,
    /// The Job's processes, most private commit first.
    pub held: Vec<Held>,
    /// The Job was ended; and it was empty within the wait after.
    pub ended: bool,
    pub job_empty: bool,
    /// Free commit once the port's processes were gone and their commit was given back (half of what
    /// they held or more, within [`RELEASE_WAIT`]), and seconds from the end of the Job's wait to
    /// that sample; None when it did not come back in that time (the text then gives the free commit
    /// at the stop only).
    pub free_after_bytes: Option<u64>,
    pub free_after_s: Option<f64>,
    /// Seconds the guard watched before the stop.
    pub after_s: f64,
}

fn gib(b: u64) -> String {
    format!("{:.1} GiB", b as f64 / GIB)
}

impl GuardStop {
    /// The run's reason in plain words (results screen, CLI, the HTML).
    pub fn message(&self) -> String {
        // a console host (conhost.exe, a port started with a console) is named as such, not counted
        // as a process of the port (1.0.25: larp's "1 other process of the port 0.0 GiB")
        let (consoles, port): (Vec<&Held>, Vec<&Held>) = self.held.iter().partition(|h| h.is_console_host());
        let who = match port.first() {
            Some(h) => {
                let mut s = format!("{} (PID {}) held {} of private commit", h.name_or_pid(), h.pid, gib(h.private_bytes));
                let others: u64 = port.iter().skip(1).map(|h| h.private_bytes).sum();
                if port.len() > 1 {
                    s.push_str(&format!(", {} other process{} of the port {}", port.len() - 1,
                                        if port.len() == 2 { "" } else { "es" }, gib(others)));
                }
                if !consoles.is_empty() {
                    let c: u64 = consoles.iter().map(|h| h.private_bytes).sum();
                    s.push_str(&format!(", its console window{} (conhost.exe) {}", if consoles.len() == 1 { "" } else { "s" }, gib(c)));
                }
                s
            }
            None if !consoles.is_empty() => "only the port's console window (conhost.exe) was left in its Job".into(),
            None => "the port's processes could not be read".into(),
        };
        let ended = if self.ended { "Bench ended the port's processes at once (no time for a graceful close)" } else { "Bench could not end the port's processes" };
        let after = match (self.free_after_bytes, self.free_after_s) {
            (Some(b), Some(s)) => format!("; {} free {s:.1} s after, once their memory was given back", gib(b)),
            (Some(b), None) => format!("; {} free after", gib(b)),
            _ => String::new(),
        };
        // what the shots kept is added by the runner and the report, which know whether any was
        // measured (bench_core::report::guard_text)
        format!("{MESSAGE_START}: free system commit (what Windows can still promise programs, \
                 memory plus page file) stayed under {} ({} free of {} at the stop); {who}. {ended}{after}.",
                gib(self.floor_bytes), gib(self.free_bytes), gib(self.limit_bytes))
    }

    /// The run's `commit-guard-stop` event (events.jsonl; the report's flag reads it).
    pub fn record(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or(serde_json::json!({}));
        v["event"] = serde_json::json!("commit-guard-stop");
        v["flag"] = serde_json::json!(FLAG);
        v["text"] = serde_json::json!(self.message());
        v
    }
}

impl Held {
    /// Windows' console window host, which a console program (a port started with `--console`)
    /// gets in its Job: not a process of the port.
    pub fn is_console_host(&self) -> bool {
        self.name.eq_ignore_ascii_case("conhost.exe")
    }

    fn name_or_pid(&self) -> String {
        if self.name.is_empty() { format!("process {}", self.pid) } else { self.name.clone() }
    }
}

/// The plan's line about the guard (information before Run; it never refuses a run).
pub fn plan_line(cfg: &serde_json::Value) -> String {
    match floor_from_config(cfg) {
        Some(f) => format!("commit guard: on, floor {:.1} GiB ([memory] commit_floor_mib = {}): while the port runs, free system commit under it on two \
                            samples in a row ends the port's processes (COMMIT_GUARD_STOP); it refuses no run", f as f64 / GIB, f / (1 << 20)),
        None => "commit guard: off ([memory] commit_floor_mib = 0): nothing stops the port if the PC runs out of memory".into(),
    }
}

/// The longest wait for an ended port's commit to come back ([`wait_released`]).
pub const RELEASE_WAIT: Duration = Duration::from_secs(5);

/// Free commit once the ended processes' commit came back: sampled every 100 ms until free commit
/// is at least `at_stop` plus half of `held` (what they held), for at most `max`. Returns the free
/// commit and the seconds waited; None if it did not come back in time.
pub fn wait_released(mut read: impl FnMut() -> Option<(u64, u64)>, at_stop: u64, held: u64, max: Duration) -> Option<(u64, f64)> {
    let began = Instant::now();
    let target = at_stop.saturating_add(held / 2);
    loop {
        if let Some((avail, _)) = read() {
            if avail >= target {
                return Some((avail, began.elapsed().as_secs_f64()));
            }
        }
        if began.elapsed() >= max {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The guard's thread and what it found.
pub struct CommitGuard {
    floor: u64,
    stop: Arc<AtomicBool>,
    fired: Arc<AtomicBool>,
    result: Arc<Mutex<Option<GuardStop>>>,
    thread: Option<JoinHandle<()>>,
}

impl CommitGuard {
    /// Start watching for the port in `job` with `floor` bytes. `on_stop` runs once, after the port
    /// was ended (memory is back then), with the record.
    pub fn start(floor: u64, job: JobRef, on_stop: impl FnOnce(&GuardStop) + Send + 'static) -> std::io::Result<CommitGuard> {
        Self::start_with(floor, job, commit_now, on_stop)
    }

    /// [`CommitGuard::start`] with the commit read by `read` (tests).
    pub fn start_with(floor: u64, job: JobRef, read: fn() -> Option<(u64, u64)>, on_stop: impl FnOnce(&GuardStop) + Send + 'static)
                      -> std::io::Result<CommitGuard> {
        let stop = Arc::new(AtomicBool::new(false));
        let fired = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let (s, f, r) = (stop.clone(), fired.clone(), result.clone());
        let thread = std::thread::Builder::new().name("commit-guard".into()).spawn(move || {
            let t0 = Instant::now();
            let mut trig = Trigger::new(floor);
            // everything the stop path writes into is made now
            let mut pids = [0u32; MAX_PIDS];
            let mut rows = [Row::EMPTY; MAX_ROWS];
            while !s.load(Ordering::SeqCst) {
                let Some((avail, limit)) = read() else {
                    std::thread::park_timeout(Duration::from_millis(SLOW_MS));
                    continue;
                };
                let now = t0.elapsed().as_secs_f64();
                let before = trig.previous();
                if trig.feed(Sample { t: now, avail, limit }) && !s.load(Ordering::SeqCst) {
                    let n = job.pids(&mut pids);
                    if n == 0 {
                        // the port is gone already: nothing to stop
                        std::thread::park_timeout(trig.interval(avail));
                        continue;
                    }
                    f.store(true, Ordering::SeqCst);
                    let mut k = 0;
                    for pid in pids.iter().take(n) {
                        if k < MAX_ROWS {
                            rows[k] = Row::read(*pid);
                            k += 1;
                        }
                    }
                    let ended = job.kill();
                    // memory comes back as the processes end; then the record (allocations from here)
                    let gone_by = Instant::now() + Duration::from_secs(10);
                    let mut job_empty = false;
                    while Instant::now() < gone_by {
                        if job.active() == Some(0) {
                            job_empty = true;
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    crate::crashguard::refill_reserve();
                    // the commit of ended processes comes back a moment after the Job is empty (on the
                    // 2026-12-06 larp run a sample taken at once still read 7.3 GiB free; 60.9 GB
                    // seconds later): wait for it, bounded, and say "free after" only once it is back
                    let held_total: u64 = rows[..k].iter().map(|r| r.private).sum();
                    let released = if job_empty { wait_released(read, avail, held_total, RELEASE_WAIT) } else { None };
                    let mut held: Vec<Held> = rows[..k].iter().map(|r| Held { pid: r.pid, name: String::from_utf16_lossy(&r.name[..r.len]),
                                                                            private_bytes: r.private }).collect();
                    held.sort_by(|a, b| b.private_bytes.cmp(&a.private_bytes));
                    let rec = GuardStop {
                        floor_bytes: floor, free_bytes: avail, limit_bytes: limit,
                        previous_free_bytes: before.map(|p| p.avail), held, ended, job_empty,
                        free_after_bytes: released.map(|r| r.0), free_after_s: released.map(|r| (r.1 * 10.0).round() / 10.0), after_s: now,
                    };
                    on_stop(&rec);
                    *r.lock().unwrap_or_else(|e| e.into_inner()) = Some(rec);
                    return;
                }
                std::thread::park_timeout(trig.interval(avail));
            }
        })?;
        Ok(CommitGuard { floor, stop, fired, result, thread: Some(thread) })
    }

    pub fn floor(&self) -> u64 {
        self.floor
    }

    /// True once the guard has started to end the port.
    pub fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }

    /// The record when the guard ended the port, waiting up to `wait` for it once it has fired;
    /// None when it has not fired.
    pub fn outcome(&self, wait: Duration) -> Option<GuardStop> {
        if !self.fired() {
            return None;
        }
        let until = Instant::now() + wait;
        loop {
            if let Some(r) = self.result.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Some(r);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Stop watching (the run's own close is next) and return the record if the guard fired.
    pub fn finish(mut self) -> Option<GuardStop> {
        self.end();
        self.result.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn end(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

impl Drop for CommitGuard {
    fn drop(&mut self) {
        self.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 1 << 30;

    fn s(t: f64, avail_gib: f64, limit_gib: f64) -> Sample {
        Sample { t, avail: (avail_gib * G as f64) as u64, limit: (limit_gib * G as f64) as u64 }
    }

    #[test]
    fn two_samples_under_the_floor_close_together_stop_the_port() {
        let mut t = Trigger::new(G);
        assert!(!t.feed(s(0.0, 3.0, 78.8)));
        assert!(!t.feed(s(0.5, 0.9, 78.8)), "one sample under the floor is not enough");
        assert!(t.feed(s(1.0, 0.8, 78.8)));
    }

    #[test]
    fn a_dip_that_comes_back_never_stops_the_port() {
        let mut t = Trigger::new(G);
        assert!(!t.feed(s(0.0, 0.5, 78.8)));
        assert!(!t.feed(s(0.5, 2.0, 78.8)));
        assert!(!t.feed(s(1.0, 0.5, 78.8)));
        assert!(!t.feed(s(1.5, 1.5, 78.8)));
    }

    #[test]
    fn samples_too_far_apart_do_not_pair() {
        let mut t = Trigger::new(G);
        assert!(!t.feed(s(0.0, 0.5, 78.8)));
        assert!(!t.feed(s(3.0, 0.5, 78.8)), "a gap (a stalled thread) is not two samples in a row");
        assert!(t.feed(s(3.5, 0.5, 78.8)));
    }

    #[test]
    fn a_page_file_that_is_still_growing_is_waited_for() {
        let mut t = Trigger::new(G);
        assert!(!t.feed(s(0.0, 0.5, 70.0)));
        assert!(!t.feed(s(0.5, 0.6, 72.0)), "the limit grew: Windows is making room");
        assert!(!t.feed(s(1.0, 2.5, 74.0)));
        // the page file at its largest: the limit stays, free commit stays low
        assert!(!t.feed(s(1.5, 0.4, 74.0)));
        assert!(t.feed(s(2.0, 0.3, 74.0)));
    }

    #[test]
    fn the_samples_come_faster_once_commit_is_low() {
        let t = Trigger::new(G);
        assert_eq!(t.interval(20 * G), Duration::from_millis(SLOW_MS));
        assert_eq!(t.interval(3 * G), Duration::from_millis(FAST_MS));
        assert_eq!(fast_below(2 * G), 8 * G);
    }

    #[test]
    fn the_larp_run_of_2026_12_06_would_have_been_stopped_before_the_limit() {
        // free commit as sampled in that run (GiB, about every 5 s, then the last seconds)
        let free = [10.2, 7.4, 3.7, 2.3, 1.4, 0.9, 0.7, 0.2];
        let mut t = Trigger::new(DEFAULT_FLOOR_MIB << 20);
        let mut at = 0.0;
        let mut stopped_at = None;
        for (i, f) in free.iter().enumerate() {
            at += if *f < 4.0 { 0.5 } else { 1.0 };
            if t.feed(s(at, *f, 78.8)) {
                stopped_at = Some(i);
                break;
            }
        }
        assert_eq!(stopped_at, Some(6), "stopped at 0.7 GiB free, before the 0.2 GiB that failed larp's allocation");
    }

    #[test]
    fn the_floor_comes_from_the_config_and_zero_turns_it_off() {
        assert_eq!(floor_from_config(&serde_json::json!({})), Some(G));
        assert_eq!(floor_from_config(&serde_json::json!({"memory": {"commit_floor_mib": 2048}})), Some(2 * G));
        assert_eq!(floor_from_config(&serde_json::json!({"memory": {"commit_floor_mib": 0}})), None);
        assert_eq!(floor_from_config(&serde_json::json!({"memory": {"commit_floor_mib": 1_000_000}})), Some(64 * G));
        assert_eq!(floor_from_config(&serde_json::json!({"memory": {"commit_floor_mib": "x"}})), Some(G), "a wrong value keeps the default");
    }

    #[test]
    fn the_plan_says_the_guard_is_on_and_its_floor() {
        let on = plan_line(&serde_json::json!({"memory": {"commit_floor_mib": 8192}}));
        assert!(on.starts_with("commit guard: on, floor 8.0 GiB ([memory] commit_floor_mib = 8192)") && on.contains("it refuses no run"), "{on}");
        assert!(plan_line(&serde_json::json!({})).contains("floor 1.0 GiB"));
        assert!(plan_line(&serde_json::json!({"memory": {"commit_floor_mib": 0}})).starts_with("commit guard: off"));
        assert!(!on.contains("WARNING"), "information, not a warning");
    }

    #[test]
    fn the_message_names_the_process_its_commit_and_the_free_commit() {
        let g = GuardStop {
            floor_bytes: G, free_bytes: 7 * G / 10, limit_bytes: (78.8 * G as f64) as u64, previous_free_bytes: Some(9 * G / 10),
            held: vec![Held { pid: 6616, name: "larp.exe".into(), private_bytes: (61.2 * G as f64) as u64 }],
            ended: true, job_empty: true, free_after_bytes: Some(60 * G), free_after_s: Some(1.2), after_s: 200.0,
        };
        let m = g.message();
        assert!(m.contains("larp.exe (PID 6616) held 61.2 GiB of private commit"), "{m}");
        assert!(m.contains("stayed under 1.0 GiB (0.7 GiB free of 78.8 GiB at the stop)"), "{m}");
        assert!(m.contains("keep the PC from running out of memory"), "{m}");
        assert!(m.contains("60.0 GiB free 1.2 s after, once their memory was given back"), "{m}");
        let at_stop_only = GuardStop { free_after_bytes: None, free_after_s: None, ..g.clone() };
        assert!(!at_stop_only.message().contains("free after") && !at_stop_only.message().contains("s after"), "{}", at_stop_only.message());
        assert!(!m.to_lowercase().contains("invalid"), "a warning, never a verdict: {m}");
        // what the shots kept is said by the runner and the report, which know (1.0.25)
        assert!(!m.contains("keep their numbers"), "{m}");
        // a console host is named as such, not counted as a process of the port (larp --console)
        let with_console = GuardStop { held: vec![g.held[0].clone(), Held { pid: 7000, name: "conhost.exe".into(), private_bytes: G / 100 }], ..g.clone() };
        let mc = with_console.message();
        assert!(!mc.contains("other process") && mc.contains("its console window (conhost.exe) 0.0 GiB"), "{mc}");
        let two = GuardStop { held: vec![g.held[0].clone(), Held { pid: 7001, name: "helper.exe".into(), private_bytes: G }, Held { pid: 7000, name: "CONHOST.EXE".into(), private_bytes: 0 }], ..g.clone() };
        assert!(two.message().contains(", 1 other process of the port 1.0 GiB, its console window (conhost.exe) 0.0 GiB"), "{}", two.message());
        let r = g.record();
        assert_eq!(r["event"], "commit-guard-stop");
        assert_eq!(r["flag"], FLAG);
        assert_eq!(r["held"][0]["name"], "larp.exe");
    }

    #[test]
    fn free_after_is_read_once_the_ended_ports_commit_is_back() {
        // the 2026-12-06 run: 7.3 GiB free at the stop, 51.6 GiB held, back a moment later
        let mut seq = [7.3, 7.4, 20.0, 60.9].into_iter().map(|g: f64| (g * G as f64) as u64);
        let (free, waited) = wait_released(|| seq.next().map(|a| (a, 80 * G)), (7.3 * G as f64) as u64, (51.6 * G as f64) as u64,
                                           Duration::from_secs(5)).expect("came back");
        assert_eq!(free, (60.9 * G as f64) as u64, "not the 20 GiB sample: half of what larp held is 25.8 GiB more than at the stop");
        assert!(waited < 2.0, "{waited}");
        // never back within the wait: None, and the text keeps the free commit at the stop only
        let t = Instant::now();
        assert_eq!(wait_released(|| Some((7 * G, 80 * G)), 7 * G, 50 * G, Duration::from_millis(300)), None);
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    fn launch_waiting_child() -> Launched {
        let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let spec = crate::winproc::LaunchSpec {
            exe: std::path::PathBuf::from(format!(r"{windir}\System32\cmd.exe")),
            args: vec!["/c".into(), "ping".into(), "-n".into(), "60".into(), "127.0.0.1".into()],
            ..Default::default()
        };
        crate::winproc::launch(&spec).expect("cmd.exe starts")
    }

    #[test]
    fn the_guard_ends_only_its_ports_job_and_says_so() {
        let p = launch_waiting_child();
        // a floor above any PC's commit: the guard fires at its second sample
        let seen = Arc::new(Mutex::new(None::<GuardStop>));
        let s2 = seen.clone();
        let g = CommitGuard::start(u64::MAX, JobRef::of(&p).unwrap(), move |r| *s2.lock().unwrap() = Some(r.clone())).unwrap();
        assert!(p.wait(Duration::from_secs(15)), "the port's process was ended");
        let r = g.outcome(Duration::from_secs(15)).expect("the guard's record");
        assert!(r.ended && r.job_empty, "{r:?}");
        assert!(r.held.iter().any(|h| h.name.eq_ignore_ascii_case("cmd.exe")), "{r:?}");
        assert_eq!(p.exit_code(), Some(EXIT_CODE));
        assert_eq!(seen.lock().unwrap().as_ref(), Some(&r), "on_stop ran with the same record");
        assert_eq!(g.finish(), Some(r));
        assert!(winproc_alive_self(), "the tool itself is untouched");
    }

    fn winproc_alive_self() -> bool {
        crate::winproc::alive(std::process::id())
    }

    #[test]
    fn a_guard_that_never_fires_stops_quietly() {
        let p = launch_waiting_child();
        let g = CommitGuard::start_with(G, JobRef::of(&p).unwrap(), || Some((40 * G, 80 * G)), |_| panic!("never")).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!g.fired());
        assert_eq!(g.outcome(Duration::from_millis(10)), None);
        assert_eq!(g.finish(), None);
        assert!(p.running(), "the port runs on");
        p.kill();
        assert!(p.wait(Duration::from_secs(10)));
    }
}
