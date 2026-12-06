// SPDX-License-Identifier: GPL-3.0-or-later
//! The tool's own crash record, and its survival of a full commit limit (defect 33).
//!
//! 2026-12-04 10:33 the app died during a Darner warm-up pass with 0xc0000409 / fast-fail 7 at
//! `std::alloc::rust_oom` (std `alloc.rs:449`): an allocation failed because the system's commit
//! limit was reached (Darner held 27.8 GB of private commit while compiles ran beside it; System
//! log event 2004 at 10:33:19). Rust aborts on a failed allocation, so neither the panic hook nor
//! the unhandled-exception filter ran, nothing was written and the game was left to the
//! kill-on-close Job (a hard stop half a minute later, after Windows Error Reporting).
//!
//! What this module adds:
//! - [`GuardAlloc`], the app's global allocator: the system allocator, plus a slow path for a
//!   failed allocation. It gives back a reserve committed at start, then retries for
//!   [`RETRY_MS`] (a commit peak from another program usually passes within seconds). If memory
//!   still does not come back during a run, it writes a crash note (without allocating), asks the
//!   run's game to close (WM_CLOSE: the game's own commit is what frees the system) and waits for
//!   it, then tries once more; only then does Rust's abort follow.
//! - [`install`]: a panic hook that writes the message, thread name and backtrace to
//!   `<tool home>\crash-<time>.log` and to the active run folder.
//! - [`set_run`] / [`clear_run`]: the run the notes and the close request are about.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// How long a failed allocation is retried before the run's game is asked to close.
pub const RETRY_MS: u64 = 20_000;
/// How long the game gets to close (and give its commit back) before the last try.
pub const CLOSE_WAIT_MS: u32 = 30_000;
/// Committed at start and given back at the first failed allocation.
pub const RESERVE_BYTES: usize = 64 << 20;
/// A failed request this large is a wrong size, not a commit peak: no retries, no close request
/// (the tool's largest buffers are full-resolution frames of tens of MB). A fallible caller
/// (`try_reserve`) gets its error at once.
pub const HOPELESS_BYTES: usize = 4 << 30;

#[repr(C)]
#[derive(Default, Clone, Copy)]
#[allow(dead_code)] // the Win32 SYSTEMTIME layout: every field is written, not all are read
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    ms: u16,
}

// Raw imports: nothing on the failed-allocation path may allocate (the windows crate's Result and
// Error types are avoided there).
#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *mut c_void, disposition: u32, flags: u32, template: isize) -> isize;
    fn WriteFile(h: isize, buf: *const u8, n: u32, written: *mut u32, ov: *mut c_void) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn GetLocalTime(st: *mut SystemTime);
    fn GetTickCount64() -> u64;
    fn Sleep(ms: u32);
    fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(addr: *mut c_void, size: usize, kind: u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn WaitForSingleObject(h: isize, ms: u32) -> u32;
}

#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    fn EnumWindows(cb: unsafe extern "system" fn(isize, isize) -> i32, lp: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn PostMessageW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> i32;
}

const FILE_APPEND_DATA: u32 = 0x0004;
const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
const OPEN_ALWAYS: u32 = 4;
const INVALID_HANDLE: isize = -1;
const MEM_COMMIT_RESERVE: u32 = 0x1000 | 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const PAGE_READWRITE: u32 = 0x04;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_OBJECT_0: u32 = 0;
const WM_CLOSE: u32 = 0x0010;

/// A wide path set from ordinary code and read on the failed-allocation path (leaked on purpose:
/// one small buffer per run).
struct WidePath {
    ptr: AtomicPtr<u16>,
    len: AtomicUsize,
}

impl WidePath {
    const fn new() -> WidePath {
        WidePath { ptr: AtomicPtr::new(std::ptr::null_mut()), len: AtomicUsize::new(0) }
    }
    fn set(&self, p: Option<&Path>) {
        match p {
            Some(p) => {
                let w: Vec<u16> = p.as_os_str().encode_wide().collect();
                let b: &'static mut [u16] = Box::leak(w.into_boxed_slice());
                self.len.store(0, Ordering::SeqCst);
                self.ptr.store(b.as_mut_ptr(), Ordering::SeqCst);
                self.len.store(b.len(), Ordering::SeqCst);
            }
            None => {
                self.len.store(0, Ordering::SeqCst);
                self.ptr.store(std::ptr::null_mut(), Ordering::SeqCst);
            }
        }
    }
    fn get(&self) -> Option<&'static [u16]> {
        let len = self.len.load(Ordering::SeqCst);
        let ptr = self.ptr.load(Ordering::SeqCst);
        (len > 0 && !ptr.is_null()).then(|| unsafe { std::slice::from_raw_parts(ptr, len) })
    }
}

static HOME: WidePath = WidePath::new();
static RUN_DIR: WidePath = WidePath::new();
static RUN_PID: AtomicU32 = AtomicU32::new(0);
/// The token of the run registered now (0: none), and the next one `set_run` hands out.
static RUN_TOKEN: AtomicU64 = AtomicU64::new(0);
static NEXT_RUN_TOKEN: AtomicU64 = AtomicU64::new(1);
static RUN_SET: Mutex<()> = Mutex::new(());
static RESERVE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static VERSION: Mutex<&'static str> = Mutex::new("");
static LAST_PANIC: Mutex<Option<String>> = Mutex::new(None);
static RUN_HOME: Mutex<Option<(PathBuf, Option<PathBuf>)>> = Mutex::new(None);

/// Failed allocations seen, the ones that came back by retrying, and whether the guard closed a
/// run's game to get memory back.
static OOM_FAILS: AtomicU64 = AtomicU64::new(0);
static OOM_RECOVERED: AtomicU64 = AtomicU64::new(0);
static OOM_CLOSED_GAME: AtomicBool = AtomicBool::new(false);
static GIVING_UP: AtomicBool = AtomicBool::new(false);

/// Set up the crash record: the tool's home (for `crash-<time>.log`), the panic hook and the
/// memory reserve. Idempotent; call it first thing in `main`.
pub fn install(home: &Path, version: &'static str) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    HOME.set(Some(home));
    *RUN_HOME.lock().unwrap_or_else(|e| e.into_inner()) = Some((home.to_path_buf(), None));
    *VERSION.lock().unwrap_or_else(|e| e.into_inner()) = version;
    ONCE.call_once(|| {
        let r = unsafe { VirtualAlloc(std::ptr::null_mut(), RESERVE_BYTES, MEM_COMMIT_RESERVE, PAGE_READWRITE) };
        RESERVE.store(r, Ordering::SeqCst);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            record_panic(info);
            prev(info);
        }));
    });
}

/// The run that is going on: its game's PID (asked to close if memory never comes back) and its
/// folder (which gets a copy of every crash note).
/// Returns the registration's token for [`clear_run_if`].
pub fn set_run(pid: u32, run_dir: &Path) -> u64 {
    // RUN_SET orders registrations and token-checked clears (the panic record never takes it)
    let _g = RUN_SET.lock().unwrap_or_else(|e| e.into_inner());
    let token = NEXT_RUN_TOKEN.fetch_add(1, Ordering::SeqCst);
    RUN_DIR.set(Some(run_dir));
    RUN_PID.store(pid, Ordering::SeqCst);
    RUN_TOKEN.store(token, Ordering::SeqCst);
    if let Some(h) = RUN_HOME.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        h.1 = Some(run_dir.to_path_buf());
    }
    token
}

/// The run's game is closed (or the run is over): no close request from the guard any more.
pub fn clear_run() {
    let _g = RUN_SET.lock().unwrap_or_else(|e| e.into_inner());
    clear_registered();
}

/// [`clear_run`], only while the run registered is the one `set_run` gave `token` (a run thread
/// that outlived its run never clears the next run's registration). True when it cleared.
pub fn clear_run_if(token: u64) -> bool {
    let _g = RUN_SET.lock().unwrap_or_else(|e| e.into_inner());
    if RUN_TOKEN.load(Ordering::SeqCst) != token {
        return false;
    }
    clear_registered();
    true
}

fn clear_registered() {
    RUN_PID.store(0, Ordering::SeqCst);
    RUN_TOKEN.store(0, Ordering::SeqCst);
    RUN_DIR.set(None);
    if let Some(h) = RUN_HOME.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        h.1 = None;
    }
}

/// The game PID registered now (0: none).
pub fn run_pid() -> u32 {
    RUN_PID.load(Ordering::SeqCst)
}

/// The latest panic: "thread 'name': message at file:line".
pub fn last_panic() -> Option<String> {
    LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// (failed allocations, recovered by retrying)
pub fn oom_counts() -> (u64, u64) {
    (OOM_FAILS.load(Ordering::SeqCst), OOM_RECOVERED.load(Ordering::SeqCst))
}

/// True once (then false) after the guard closed a run's game to get memory back.
pub fn take_closed_game_for_memory() -> bool {
    OOM_CLOSED_GAME.swap(false, Ordering::SeqCst)
}

fn payload_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(a panic without a text message)".into())
}

/// The text of a caught panic's payload (`catch_unwind`'s Err).
pub fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    payload_text(p)
}

fn record_panic(info: &std::panic::PanicHookInfo<'_>) {
    let thread = std::thread::current().name().unwrap_or("<unnamed>").to_string();
    let msg = payload_text(info.payload());
    let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_else(|| "?".into());
    let summary = format!("thread '{thread}': {msg} at {at}");
    *LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()) = Some(summary);
    let bt = std::backtrace::Backtrace::force_capture();
    let version = *VERSION.lock().unwrap_or_else(|e| e.into_inner());
    let st = local_time();
    let text = format!(
        "GTAVI-Bench {version}: panic\ntime: {}\nthread: {thread}\nat: {at}\nmessage: {msg}\nrun: pid {}\n\nbacktrace:\n{bt}\n",
        stamp(&st, true),
        RUN_PID.load(Ordering::SeqCst)
    );
    let name = format!("crash-{}.log", stamp(&st, false));
    let dirs = RUN_HOME.lock().map(|g| g.clone()).unwrap_or_else(|e| e.into_inner().clone());
    if let Some((home, run)) = dirs {
        for d in std::iter::once(home).chain(run) {
            let _ = std::fs::create_dir_all(&d);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(d.join(&name)) {
                use std::io::Write;
                let _ = f.write_all(text.as_bytes());
            }
        }
    }
}

fn local_time() -> SystemTime {
    let mut st = SystemTime::default();
    unsafe { GetLocalTime(&mut st) };
    st
}

/// "20261204-103322" (file names) or "2026-12-04 10:33:22.123".
fn stamp(st: &SystemTime, long: bool) -> StackText<32> {
    let mut s = StackText::<32>::new();
    if long {
        let _ = write!(s, "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}", st.year, st.month, st.day, st.hour, st.minute, st.second, st.ms);
    } else {
        let _ = write!(s, "{:04}{:02}{:02}-{:02}{:02}{:02}", st.year, st.month, st.day, st.hour, st.minute, st.second);
    }
    s
}

/// Text formatted on the stack (truncated when full): nothing here allocates.
pub struct StackText<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackText<N> {
    pub fn new() -> Self {
        StackText { buf: [0; N], len: 0 }
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(self.as_bytes()).unwrap_or("")
    }
}

impl<const N: usize> Default for StackText<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> std::fmt::Write for StackText<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let room = N - self.len;
        let mut n = s.len().min(room);
        while n > 0 && !s.is_char_boundary(n) {
            n -= 1;
        }
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

impl<const N: usize> std::fmt::Display for StackText<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Append `text` to `<dir>\crash-<time>.log` without allocating.
fn append_note(dir: &[u16], st: &SystemTime, text: &[u8]) {
    let mut path = [0u16; 1100];
    let name = {
        let s = stamp(st, false);
        let mut n = StackText::<48>::new();
        let _ = write!(n, "\\crash-{s}.log");
        n
    };
    let nb = name.as_bytes();
    if dir.len() + nb.len() + 1 > path.len() {
        return;
    }
    path[..dir.len()].copy_from_slice(dir);
    for (i, b) in nb.iter().enumerate() {
        path[dir.len() + i] = *b as u16;
    }
    path[dir.len() + nb.len()] = 0;
    unsafe {
        let h = CreateFileW(path.as_ptr(), FILE_APPEND_DATA, FILE_SHARE_READ_WRITE, std::ptr::null_mut(), OPEN_ALWAYS, 0x80, 0);
        if h == INVALID_HANDLE || h == 0 {
            return;
        }
        let mut w = 0u32;
        let _ = WriteFile(h, text.as_ptr(), text.len() as u32, &mut w, std::ptr::null_mut());
        CloseHandle(h);
    }
}

fn note_everywhere(text: &[u8]) {
    let st = local_time();
    if let Some(h) = HOME.get() {
        append_note(h, &st, text);
    }
    if let Some(r) = RUN_DIR.get() {
        append_note(r, &st, text);
    }
}

/// The wait before try `n` (1-based) of a failed allocation: 50 ms doubling to 1 s.
pub fn backoff_ms(n: u32) -> u32 {
    (25u32 << n.min(6)).min(1000)
}

/// Try `attempt` until it gives memory or `budget_ms` has passed (by `now_ms`), waiting with
/// `sleep` between tries. Returns the pointer (null when it never came) and the tries made.
pub fn retry_alloc(mut attempt: impl FnMut() -> *mut u8, budget_ms: u64, mut now_ms: impl FnMut() -> u64,
                   mut sleep: impl FnMut(u32)) -> (*mut u8, u32) {
    let start = now_ms();
    let mut tries = 0u32;
    loop {
        let p = attempt();
        tries += 1;
        if !p.is_null() {
            return (p, tries);
        }
        let spent = now_ms().saturating_sub(start);
        if spent >= budget_ms {
            return (p, tries);
        }
        sleep(backoff_ms(tries).min((budget_ms - spent) as u32).max(1));
    }
}

unsafe extern "system" fn post_close(hwnd: isize, lp: isize) -> i32 {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == lp as u32 && IsWindowVisible(hwnd) != 0 {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
    1
}

/// The slow path of a failed allocation: the reserve back, retries, then (during a run) the
/// game asked to close. Null: give up (Rust aborts next).
fn recover(size: usize, mut attempt: impl FnMut() -> *mut u8) -> *mut u8 {
    OOM_FAILS.fetch_add(1, Ordering::SeqCst);
    if size >= HOPELESS_BYTES {
        let mut t = StackText::<300>::new();
        let _ = write!(t, "{}: an allocation of {size} bytes failed (too large to wait for)\r\n", stamp(&local_time(), true));
        note_everywhere(t.as_bytes());
        return std::ptr::null_mut();
    }
    let r = RESERVE.swap(std::ptr::null_mut(), Ordering::SeqCst);
    if !r.is_null() {
        unsafe { VirtualFree(r, 0, MEM_RELEASE) };
    }
    let t0 = unsafe { GetTickCount64() };
    let (p, tries) = retry_alloc(&mut attempt, RETRY_MS, || unsafe { GetTickCount64() }, |ms| unsafe { Sleep(ms) });
    if !p.is_null() {
        OOM_RECOVERED.fetch_add(1, Ordering::SeqCst);
        let mut t = StackText::<400>::new();
        let _ = write!(t, "{}: an allocation of {size} bytes failed (commit limit reached?); it succeeded after {} ms ({tries} tries)\r\n",
            stamp(&local_time(), true), unsafe { GetTickCount64() } - t0);
        note_everywhere(t.as_bytes());
        return p;
    }
    // one thread does the close; the others keep retrying meanwhile
    if GIVING_UP.swap(true, Ordering::SeqCst) {
        let (p, _) = retry_alloc(&mut attempt, CLOSE_WAIT_MS as u64 + 10_000, || unsafe { GetTickCount64() }, |ms| unsafe { Sleep(ms) });
        return p;
    }
    let pid = RUN_PID.load(Ordering::SeqCst);
    let mut t = StackText::<700>::new();
    let _ = write!(t, "{}: GTAVI-Bench: an allocation of {size} bytes failed and still failed after {} ms of retries: Windows' commit limit is \
                     reached (see event 2004 of Resource-Exhaustion-Detector in the System log for the programs holding it).\r\n",
        stamp(&local_time(), true), unsafe { GetTickCount64() } - t0);
    if pid != 0 {
        let _ = write!(t, "  the run's game (PID {pid}) is asked to close (WM_CLOSE) to give memory back; the run fails.\r\n");
    } else {
        let _ = write!(t, "  no run is going on; the tool ends now (Rust aborts on a failed allocation).\r\n");
    }
    note_everywhere(t.as_bytes());
    let mut p = std::ptr::null_mut();
    if pid != 0 {
        unsafe {
            EnumWindows(post_close, pid as isize);
            let h = OpenProcess(SYNCHRONIZE, 0, pid);
            let closed = h != 0 && WaitForSingleObject(h, CLOSE_WAIT_MS) == WAIT_OBJECT_0;
            if h != 0 {
                CloseHandle(h);
            }
            p = retry_alloc(&mut attempt, 10_000, || GetTickCount64(), |ms| Sleep(ms)).0;
            let mut t = StackText::<300>::new();
            let _ = write!(t, "  the game {} within {} s; the allocation {}\r\n", if closed { "closed" } else { "did not close" },
                CLOSE_WAIT_MS / 1000, if p.is_null() { "still failed: the tool ends now" } else { "then succeeded: the tool goes on" });
            note_everywhere(t.as_bytes());
        }
        if !p.is_null() {
            OOM_CLOSED_GAME.store(true, Ordering::SeqCst);
            OOM_RECOVERED.fetch_add(1, Ordering::SeqCst);
        }
    }
    GIVING_UP.store(false, Ordering::SeqCst);
    p
}

/// The app's global allocator: the system's, plus [`recover`] when an allocation fails.
pub struct GuardAlloc;

unsafe impl GlobalAlloc for GuardAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            return p;
        }
        recover(layout.size(), || unsafe { System.alloc(layout) })
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(layout);
        if !p.is_null() {
            return p;
        }
        recover(layout.size(), || unsafe { System.alloc_zeroed(layout) })
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = System.realloc(ptr, layout, new_size);
        if !p.is_null() {
            return p;
        }
        // a failed realloc leaves the old block untouched, so trying again is sound
        recover(new_size, || unsafe { System.realloc(ptr, layout, new_size) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fmt::Write as _;

    #[test]
    fn a_late_run_never_clears_the_next_runs_registration() {
        let old = set_run(111, Path::new(r"C:\Users\Alex\runs\old"));
        let new = set_run(222, Path::new(r"C:\Users\Alex\runs\new"));
        assert_ne!(old, new);
        assert!(!clear_run_if(old), "the old run's thread returns late");
        assert_eq!(run_pid(), 222, "the new run's game is still the one to close");
        assert!(clear_run_if(new));
        assert_eq!(run_pid(), 0);
        assert!(!clear_run_if(new));
    }

    #[test]
    fn backoff_doubles_to_one_second() {
        assert_eq!((1..=8).map(backoff_ms).collect::<Vec<_>>(), vec![50, 100, 200, 400, 800, 1000, 1000, 1000]);
    }

    #[test]
    fn a_failed_allocation_is_retried_until_memory_comes_back() {
        // the 10:33 case: commit came back within seconds
        let clock = Cell::new(0u64);
        let mut fails_left = 4;
        let mut block = [0u8; 8];
        let (p, tries) = retry_alloc(|| if fails_left > 0 { fails_left -= 1; std::ptr::null_mut() } else { block.as_mut_ptr() },
            RETRY_MS, || clock.get(), |ms| clock.set(clock.get() + ms as u64));
        assert!(!p.is_null());
        assert_eq!(tries, 5);
        assert_eq!(clock.get(), 50 + 100 + 200 + 400);
    }

    #[test]
    fn retries_stop_at_the_budget() {
        let clock = Cell::new(0u64);
        let mut sleeps = vec![];
        let (p, tries) = retry_alloc(std::ptr::null_mut, 3_000, || clock.get(), |ms| { sleeps.push(ms); clock.set(clock.get() + ms as u64) });
        assert!(p.is_null());
        assert_eq!(clock.get(), 3_000, "never sleeps past the budget");
        assert_eq!(sleeps, vec![50, 100, 200, 400, 800, 1000, 450]);
        assert_eq!(tries, 8);
    }

    #[test]
    fn stack_text_truncates_on_a_char_boundary() {
        let mut t = StackText::<5>::new();
        let _ = write!(t, "TÉLÉPHONE 20 °C");
        assert_eq!(t.as_str(), "TÉL", "É needs two bytes: cut before it, not inside");
        let mut t = StackText::<32>::new();
        let _ = write!(t, "{} bytes", 123456789usize);
        assert_eq!(t.as_str(), "123456789 bytes");
    }

    #[test]
    fn the_stamp_is_a_file_name() {
        let st = SystemTime { year: 2026, month: 12, day: 4, hour: 10, minute: 33, second: 22, ms: 7, day_of_week: 4 };
        assert_eq!(stamp(&st, false).as_str(), "20261204-103322");
        assert_eq!(stamp(&st, true).as_str(), "2026-12-04 10:33:22.007");
    }

    #[test]
    fn a_note_lands_in_the_folder() {
        let dir = std::env::temp_dir().join(format!("gtavi-bench-crashguard-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let w: Vec<u16> = dir.as_os_str().encode_wide().collect();
        let st = SystemTime { year: 2026, month: 12, day: 4, hour: 10, minute: 33, second: 22, ms: 0, day_of_week: 4 };
        append_note(&w, &st, b"first\r\n");
        append_note(&w, &st, b"second\r\n");
        let text = std::fs::read_to_string(dir.join("crash-20261204-103322.log")).unwrap();
        assert_eq!(text, "first\r\nsecond\r\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
