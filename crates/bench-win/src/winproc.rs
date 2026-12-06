// SPDX-License-Identifier: GPL-3.0-or-later
//! Process and window control for the launch sequence.
//!
//! Rules: never sends mouse or keyboard input, never activates or focuses a window, never captures
//! the desktop, and only closes or stops the process this crate started. The started process runs
//! in its own Job object, so the forced stop ends that process and its children and nothing else.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HWND, LPARAM, RECT, SetHandleInformation, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{CreateFileW, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, InitializeProcThreadAttributeList, OpenProcess, ResumeThread,
    UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, InternalGetWindowText, GetClientRect, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    PostMessageW, SetWindowPos, HWND_BOTTOM, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE, WM_CLOSE, WM_SYSCOMMAND, SC_CLOSE,
};

use crate::util::{from_wide, wide, wide_os, OwnedHandle};

pub const STILL_ACTIVE: u32 = 259;
/// Top-level windows of a port process that are not the game's picture.
pub const NOT_THE_PICTURE: &[&str] = &["ConsoleWindowClass", "IME", "MSCTFIME UI", "VictoryBackdrop"];

/// Is the process running (by PID; a query handle only).
pub fn alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return false };
    let h = OwnedHandle(h);
    let mut code = 0u32;
    unsafe { GetExitCodeProcess(h.0, &mut code) }.is_ok() && code == STILL_ACTIVE
}

/// Has a process exited, by a handle held from the start (a reused PID never answers for it).
/// Shareable between threads: the samplers stop on it when the game exits.
pub struct ProcessWatch(OwnedHandle);

unsafe impl Send for ProcessWatch {}
unsafe impl Sync for ProcessWatch {}

impl ProcessWatch {
    /// A synchronize handle to `pid`; None when it cannot be opened (already gone, or no access).
    pub fn open(pid: u32) -> Option<ProcessWatch> {
        use windows::Win32::System::Threading::PROCESS_SYNCHRONIZE;
        if pid == 0 {
            return None;
        }
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok().map(|h| ProcessWatch(OwnedHandle(h)))
    }

    pub fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(self.0 .0, 0) == WAIT_OBJECT_0 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub class: String,
    pub rect: [i32; 4],
    pub client: [i32; 2],
    pub visible: bool,
    pub minimized: bool,
    pub foreground: bool,
}

pub fn window_info(hwnd: HWND) -> WindowInfo {
    let (mut r, mut c) = (RECT::default(), RECT::default());
    let mut cls = [0u16; 256];
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
        let _ = GetClientRect(hwnd, &mut c);
        GetClassNameW(hwnd, &mut cls);
        WindowInfo {
            hwnd: hwnd.0 as isize,
            class: from_wide(&cls),
            rect: [r.left, r.top, r.right, r.bottom],
            client: [c.right, c.bottom],
            visible: IsWindowVisible(hwnd).as_bool(),
            minimized: IsIconic(hwnd).as_bool(),
            foreground: GetForegroundWindow() == hwnd,
        }
    }
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
    let st = &mut *(lp.0 as *mut (u32, Vec<HWND>));
    let mut owner = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut owner));
    if owner == st.0 {
        st.1.push(hwnd);
    }
    BOOL(1)
}

/// Every top-level window of `pid` (visible or not), read-only.
pub fn windows_of(pid: u32) -> Vec<WindowInfo> {
    let mut st: (u32, Vec<HWND>) = (pid, Vec::new());
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut st as *mut _ as isize));
    }
    st.1.into_iter().map(window_info).collect()
}

/// A window's title text, read without a message to its thread (`InternalGetWindowText`: a game
/// thread that does not pump never stalls the caller); None for no window or an empty title.
pub fn window_text(hwnd: isize) -> Option<String> {
    let mut buf = [0u16; 512];
    let n = unsafe { InternalGetWindowText(HWND(hwnd as *mut _), &mut buf) };
    let n = (n.max(0) as usize).min(buf.len());
    let t = String::from_utf16_lossy(&buf[..n]);
    (!t.is_empty()).then_some(t)
}

pub fn hwnd_of(w: &WindowInfo) -> HWND {
    HWND(w.hwnd as *mut _)
}

/// The game's window: the largest visible top-level window with a client area that is not a helper.
pub fn game_window(pid: u32, require_visible: bool) -> Option<WindowInfo> {
    game_window_with(pid, require_visible, &[])
}

/// [`game_window`], with the port's own non-picture windows left out too (`not_picture`: window
/// classes from the profile's `[launch] preload_window_classes`, e.g. Darner's "DarnerPreload", the
/// small progress window its preload shows before the game window exists).
pub fn game_window_with(pid: u32, require_visible: bool, not_picture: &[String]) -> Option<WindowInfo> {
    pick_game_window(windows_of(pid), require_visible, not_picture)
}

/// Is this class one of the port's non-picture windows (the built-in helpers or `not_picture`)?
pub fn is_helper_class(class: &str, not_picture: &[String]) -> bool {
    NOT_THE_PICTURE.contains(&class) || not_picture.iter().any(|c| c.eq_ignore_ascii_case(class))
}

/// The choice of [`game_window_with`] among `wins` (pure, for the tests).
pub fn pick_game_window(wins: Vec<WindowInfo>, require_visible: bool, not_picture: &[String]) -> Option<WindowInfo> {
    let mut wins: Vec<WindowInfo> = wins.into_iter().filter(|w| !is_helper_class(&w.class, not_picture)).collect();
    if require_visible {
        wins.retain(|w| w.visible && w.client[0] as i64 * w.client[1] as i64 > 0);
    }
    wins.into_iter().max_by_key(|w| (w.visible, w.client[0] as i64 * w.client[1] as i64))
}

/// A window of the port's that shows a preload's progress (a `not_picture` class), if one is up.
pub fn preload_window(pid: u32, not_picture: &[String]) -> Option<WindowInfo> {
    if not_picture.is_empty() {
        return None;
    }
    windows_of(pid).into_iter().find(|w| not_picture.iter().any(|c| c.eq_ignore_ascii_case(&w.class)))
}

/// The smallest client area taken as the game's picture for the overlay, stills and video (a
/// fallback behind the classes): the game's own window is not this small (its smallest output is
/// 1280x720), a progress window is (Darner's preload window: 600x262). The tests' visible fake
/// game window (640x360 outside, about 624x321 inside) still passes.
pub const MIN_PICTURE_CLIENT: [i32; 2] = [480, 270];

/// Why `w` is not the game's picture, so nothing may be drawn on it or follow it (the overlay
/// must never sit on the desktop over a preload, progress or helper window: owner, 2026-12-04);
/// None: it may be. `not_picture`: the profile's extra non-picture classes.
pub fn not_the_game_picture(w: &WindowInfo, not_picture: &[String]) -> Option<String> {
    if is_helper_class(&w.class, not_picture) {
        return Some(format!("window class {} is the port's helper or progress window, not the game's picture", w.class));
    }
    if !w.visible {
        return Some("the window is hidden".into());
    }
    if w.minimized {
        return Some("the window is minimised".into());
    }
    if w.client[0] < MIN_PICTURE_CLIENT[0] || w.client[1] < MIN_PICTURE_CLIENT[1] {
        return Some(format!("the window's client area ({}x{}) is smaller than any game picture ({}x{})", w.client[0], w.client[1],
                            MIN_PICTURE_CLIENT[0], MIN_PICTURE_CLIENT[1]));
    }
    None
}

/// Where to send the close request: the game window, else any non-helper top-level window.
pub fn close_target(pid: u32) -> (Option<WindowInfo>, String) {
    if let Some(w) = game_window(pid, true) {
        return (Some(w), "game window".into());
    }
    let mut wins: Vec<WindowInfo> = windows_of(pid).into_iter().filter(|w| !NOT_THE_PICTURE.contains(&w.class.as_str())).collect();
    wins.sort_by_key(|w| !w.visible);
    match wins.into_iter().next() {
        Some(w) => {
            let why = format!("top-level window class={} visible={}", w.class, w.visible);
            (Some(w), why)
        }
        None => (None, "no top-level window".into()),
    }
}

/// Bottom of the Z-order without activation (no focus change). 1.0.24: posted to the window's own
/// thread (`SWP_ASYNCWINDOWPOS`), never waited on: a game whose window thread hangs (HITMAN-V7's
/// first start, 2026-12-06, a crash right after its window opened) held the run here for ~32 s,
/// until its process ended.
pub fn send_to_back(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
    }
}

/// What to start.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LaunchSpec {
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Variables set on top of the inherited environment (or of an empty one with `env_clear`).
    pub env: BTreeMap<String, String>,
    pub env_clear: bool,
    /// stdout and stderr go to this file (created/truncated); None: discarded.
    pub stdout_path: Option<PathBuf>,
    /// `WinSta0\<name>`: start on that desktop (tests use a private one); None: the caller's.
    pub desktop: Option<String>,
}

/// Quote one argument by the MSVC command-line rules.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '\n', '\x0b', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut bs = 0usize;
    for ch in a.chars() {
        match ch {
            '\\' => bs += 1,
            '"' => {
                out.push_str(&"\\".repeat(bs * 2 + 1));
                out.push('"');
                bs = 0;
            }
            c => {
                out.push_str(&"\\".repeat(bs));
                bs = 0;
                out.push(c);
            }
        }
    }
    out.push_str(&"\\".repeat(bs * 2));
    out.push('"');
    out
}

pub fn command_line(exe: &Path, args: &[String]) -> String {
    std::iter::once(quote_arg(&exe.to_string_lossy())).chain(args.iter().map(|a| quote_arg(a))).collect::<Vec<_>>().join(" ")
}

fn env_block(spec: &LaunchSpec) -> Vec<u16> {
    // case-insensitive keys, sorted as Windows expects
    let mut m: BTreeMap<String, (String, String)> = BTreeMap::new();
    if !spec.env_clear {
        for (k, v) in std::env::vars_os() {
            let k = k.to_string_lossy().into_owned();
            m.insert(k.to_uppercase(), (k, v.to_string_lossy().into_owned()));
        }
    }
    for (k, v) in &spec.env {
        m.insert(k.to_uppercase(), (k.clone(), v.clone()));
    }
    let mut out: Vec<u16> = Vec::new();
    for (_, (k, v)) in m {
        out.extend(format!("{k}={v}").encode_utf16());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

/// A process this crate started (in its own Job object).
pub struct Launched {
    pub pid: u32,
    process: OwnedHandle,
    job: OwnedHandle,
}

unsafe impl Send for Launched {}

impl Launched {
    pub fn handle(&self) -> HANDLE {
        self.process.0
    }

    /// Changes this process's priority class (its running children keep theirs). True when done.
    pub fn set_priority(&self, priority: Priority) -> bool {
        unsafe { windows::Win32::System::Threading::SetPriorityClass(self.process.0, priority.class()) }.is_ok()
    }

    /// This process's priority class now (None: not readable).
    pub fn priority(&self) -> Option<Priority> {
        use windows::Win32::System::Threading::{GetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS};
        match unsafe { GetPriorityClass(self.process.0) } {
            c if c == BELOW_NORMAL_PRIORITY_CLASS.0 => Some(Priority::BelowNormal),
            c if c == NORMAL_PRIORITY_CLASS.0 => Some(Priority::Normal),
            _ => None,
        }
    }

    /// Exit code, or None while running.
    pub fn exit_code(&self) -> Option<u32> {
        let mut code = 0u32;
        unsafe { GetExitCodeProcess(self.process.0, &mut code) }.ok()?;
        (code != STILL_ACTIVE).then_some(code)
    }

    pub fn running(&self) -> bool {
        self.exit_code().is_none()
    }

    /// Wait up to `timeout`; true when it has exited.
    pub fn wait(&self, timeout: Duration) -> bool {
        unsafe { WaitForSingleObject(self.process.0, timeout.as_millis().min(u32::MAX as u128 - 1) as u32) == WAIT_OBJECT_0 }
    }

    /// Wait up to `timeout` for this process and everything in its Job to be gone (a precompile
    /// command's workers may outlive the command by a moment); true when the Job is empty.
    pub fn wait_all_exited(&self, timeout: Duration) -> bool {
        use windows::Win32::System::JobObjects::{JobObjectBasicAccountingInformation, QueryInformationJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION};
        let t0 = Instant::now();
        let _ = self.wait(timeout);
        loop {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            let ok = unsafe {
                QueryInformationJobObject(Some(self.job.0), JobObjectBasicAccountingInformation, &mut info as *mut _ as *mut _,
                                          std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32, None)
            }.is_ok();
            if !ok || info.ActiveProcesses == 0 {
                return true;
            }
            if t0.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The Job's processor limit (1.0.13): `Some(rate)` caps everything in the Job (this process
    /// and every child, the driver's compile processes included) at `rate` hundredths of a percent
    /// of the whole PC's processor time (a hard cap: `JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP`);
    /// `None` lifts it, leaving nothing behind (no affinity, no other limit). Err: Windows refused
    /// (an old Windows, or a Job this one is nested in that forbids it).
    pub fn set_cpu_rate(&self, rate: Option<u32>) -> Result<(), String> {
        set_job_cpu_rate(&self.job, rate)
    }

    /// The Job's processor hard cap now, in hundredths of a percent (None: no cap, or unreadable).
    pub fn cpu_rate(&self) -> Option<u32> {
        use windows::Win32::System::JobObjects::{QueryInformationJobObject, JobObjectCpuRateControlInformation, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
                                                 JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP};
        let mut info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(Some(self.job.0), JobObjectCpuRateControlInformation, &mut info as *mut _ as *mut _,
                                      std::mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32, None).ok()?;
            let on = info.ControlFlags.0 & JOB_OBJECT_CPU_RATE_CONTROL_ENABLE.0 != 0 && info.ControlFlags.0 & JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP.0 != 0;
            on.then_some(info.Anonymous.CpuRate)
        }
    }

    /// The Job's handle (borrowed: closed with this value). The commit guard duplicates it for its
    /// own thread (`crate::commitguard::JobRef`).
    pub fn job_handle(&self) -> HANDLE {
        self.job.0
    }

    /// Forced stop of this process and its children (the Job), nothing else.
    pub fn kill(&self) {
        unsafe {
            let _ = TerminateJobObject(self.job.0, 1);
        }
    }
}

/// Start without a console window, stdin closed, the first window shown without activation, in a
/// kill-on-close Job object.
pub fn launch(spec: &LaunchSpec) -> crate::Result<Launched> {
    launch_at(spec, Priority::Normal)
}

/// The priority class a process is started at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Priority {
    Normal,
    /// Below normal (1.0.12): a port's preload or a pre-launch command can't starve the PC. Its
    /// children inherit it (a child of a below-normal process starts below normal unless it asks
    /// otherwise), so the preload's worker processes stay below normal too.
    BelowNormal,
}

impl Priority {
    fn class(self) -> windows::Win32::System::Threading::PROCESS_CREATION_FLAGS {
        use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS};
        match self {
            Priority::Normal => NORMAL_PRIORITY_CLASS,
            Priority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
        }
    }
}

fn set_job_cpu_rate(job: &OwnedHandle, rate: Option<u32>) -> Result<(), String> {
    use windows::Win32::System::JobObjects::{JobObjectCpuRateControlInformation, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOB_OBJECT_CPU_RATE_CONTROL,
                                             JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP};
    let mut info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
    if let Some(r) = rate {
        info.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL(JOB_OBJECT_CPU_RATE_CONTROL_ENABLE.0 | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP.0);
        // 1..=10000: hundredths of a percent of all the processors
        info.Anonymous.CpuRate = r.clamp(1, 10_000);
    }
    unsafe {
        SetInformationJobObject(job.0, JobObjectCpuRateControlInformation, &info as *const _ as *const _,
                                std::mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32)
    }.map_err(|e| e.to_string())
}

/// A one-handle `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`: the only handle a started process inherits.
struct HandleList {
    buf: Vec<u64>,
    handles: Box<[HANDLE; 1]>,
}

impl HandleList {
    /// None when the list can't be made (the launch then goes on as before).
    unsafe fn new(h: HANDLE) -> Option<HandleList> {
        unsafe {
            let mut size = 0usize;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u64; size.div_ceil(8)];
            InitializeProcThreadAttributeList(Some(LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr() as *mut _)), 1, None, &mut size).ok()?;
            let me = HandleList { buf, handles: Box::new([h]) }; // the Vec's storage does not move
            UpdateProcThreadAttribute(me.list(), 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, Some(me.handles.as_ptr() as *const _),
                                      std::mem::size_of::<HANDLE>(), None, None).ok()?;
            Some(me)
        }
    }
    fn list(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.buf.as_ptr() as *mut _)
    }
}

impl Drop for HandleList {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.list()) }
    }
}

/// [`launch`] at a priority class.
pub fn launch_at(spec: &LaunchSpec, priority: Priority) -> crate::Result<Launched> {
    launch_capped(spec, priority, None).map(|(p, _)| p)
}

/// [`launch_at`] with the Job's processor hard cap (`cpu_rate`: hundredths of a percent of the PC,
/// [`Launched::set_cpu_rate`]) set before the process runs its first instruction, so its children
/// are covered from the start. The second value: why the cap could not be set (the process still
/// starts: a warning, never a refusal).
pub fn launch_capped(spec: &LaunchSpec, priority: Priority, cpu_rate: Option<u32>) -> crate::Result<(Launched, Option<String>)> {
    unsafe {
        let job = OwnedHandle(CreateJobObjectW(None, windows::core::PCWSTR::null())?);
        let mut lim = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        lim.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, &lim as *const _ as *const _, std::mem::size_of_val(&lim) as u32)?;
        let cap_error = cpu_rate.and_then(|r| set_job_cpu_rate(&job, Some(r)).err());

        let mut si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        si.dwFlags = STARTF_USESHOWWINDOW;
        si.wShowWindow = SW_SHOWNOACTIVATE.0 as u16;
        let mut desk_w = spec.desktop.as_deref().map(crate::util::wide);
        if let Some(d) = desk_w.as_mut() {
            si.lpDesktop = windows::core::PWSTR(d.as_mut_ptr());
        }
        let mut out_handle: Option<OwnedHandle> = None;
        if let Some(p) = &spec.stdout_path {
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, bInheritHandle: BOOL(1), ..Default::default() };
            let wp = wide_os(p.as_os_str());
            let h = CreateFileW(
                crate::util::pcwstr(&wp),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&sa),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )?;
            SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
            si.dwFlags |= STARTF_USESTDHANDLES;
            si.hStdOutput = h;
            si.hStdError = h;
            si.hStdInput = HANDLE::default();
            out_handle = Some(OwnedHandle(h));
        }
        let mut cmd = wide(&command_line(&spec.exe, &spec.args));
        let envb = env_block(spec);
        let cwd = spec.cwd.as_ref().map(|c| wide_os(c.as_os_str()));
        let exe = wide_os(spec.exe.as_os_str());
        let mut pi = PROCESS_INFORMATION::default();
        // 1.0.19: the game inherits only its output handle, not every inheritable handle Bench has
        // open (without the list, all of them). Should the list not be made, the old way still starts it.
        let handle_list = out_handle.as_ref().and_then(|h| HandleList::new(h.0));
        let mut flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | priority.class();
        let mut six = STARTUPINFOEXW { StartupInfo: si, lpAttributeList: LPPROC_THREAD_ATTRIBUTE_LIST(std::ptr::null_mut()) };
        if let Some(l) = &handle_list {
            six.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            six.lpAttributeList = l.list();
            flags |= EXTENDED_STARTUPINFO_PRESENT;
        }
        CreateProcessW(
            crate::util::pcwstr(&exe),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            out_handle.is_some(),
            flags,
            Some(envb.as_ptr() as *const _),
            match &cwd {
                Some(c) => crate::util::pcwstr(c),
                None => windows::core::PCWSTR::null(),
            },
            &six.StartupInfo,
            &mut pi,
        )?;
        drop(handle_list);
        drop(out_handle); // the child has its own copy
        let thread = OwnedHandle(pi.hThread);
        let process = OwnedHandle(pi.hProcess);
        if let Err(e) = AssignProcessToJobObject(job.0, process.0) {
            let _ = windows::Win32::System::Threading::TerminateProcess(process.0, 1);
            return Err(e.into());
        }
        ResumeThread(thread.0);
        note_started(pi.dwProcessId);
        Ok((Launched { pid: pi.dwProcessId, process, job }, cap_error))
    }
}

/// How a port's window is asked to close (profile capability `graceful_close`). Defect 29:
/// longroad (also ReVIctory and Leonida) ends only on WM_SYSCOMMAND / SC_CLOSE; WM_CLOSE goes to
/// the title's own window procedure, which ignores it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloseMethod {
    #[default]
    WmClose,
    ScClose,
}

impl CloseMethod {
    /// From the capability value: "sc-close", else WM_CLOSE ("wm-close", the default).
    pub fn from_capability(v: &str) -> CloseMethod {
        if v.trim().eq_ignore_ascii_case("sc-close") { CloseMethod::ScClose } else { CloseMethod::WmClose }
    }
    pub fn name(self) -> &'static str {
        match self {
            CloseMethod::WmClose => "wm-close",
            CloseMethod::ScClose => "sc-close",
        }
    }
    fn other(self) -> CloseMethod {
        match self {
            CloseMethod::WmClose => CloseMethod::ScClose,
            CloseMethod::ScClose => CloseMethod::WmClose,
        }
    }
    /// Post the request to `hwnd`.
    fn post(self, hwnd: HWND) -> bool {
        unsafe {
            match self {
                CloseMethod::WmClose => PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)),
                CloseMethod::ScClose => PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0)),
            }
        }
        .is_ok()
    }
}

/// The share of the close timeout given to the profile's method before the other one is posted.
pub const CLOSE_FALLBACK_SHARE: f64 = 1.0 / 3.0;

/// What is left of the close timeout after `elapsed`: always waited, whether or not the fallback
/// request could be posted.
fn rest_of_close_timeout(timeout: Duration, elapsed: Duration) -> Duration {
    timeout.saturating_sub(elapsed)
}

/// `CloseResult::fallback`: "<method> after <s> s", with the reason when it could not be posted.
fn fallback_note(other: CloseMethod, elapsed: Duration, posted: bool) -> String {
    let base = format!("{} after {:.1} s", other.name(), elapsed.as_secs_f64());
    if posted { base } else { format!("{base} not posted (PostMessageW failed: the window is gone); waited for the exit") }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CloseResult {
    pub pid: u32,
    pub close_via: Option<String>,
    /// The close request posted first ("wm-close" or "sc-close")
    #[serde(default)]
    pub method: Option<String>,
    /// The other request, posted when the process had not exited after the first's share of the
    /// timeout; "<method> after <s> s"
    #[serde(default)]
    pub fallback: Option<String>,
    pub graceful: bool,
    pub graceful_s: Option<f64>,
    pub graceful_skipped: Option<String>,
    pub stopped: bool,
    pub exit_code: Option<u32>,
}

/// Ask the started process to close (WM_CLOSE to its own window), wait, then stop that process (and
/// its children, via its Job) if it is still running. Never touches any other process.
pub fn close_gracefully(p: &Launched, timeout: Duration) -> CloseResult {
    close_gracefully_with(p, timeout, CloseMethod::WmClose)
}

/// [`close_gracefully`] with the profile's close request first; when the process has not exited
/// after [`CLOSE_FALLBACK_SHARE`] of `timeout`, the other request is posted (recorded in
/// `fallback`) and the rest of the timeout waited.
pub fn close_gracefully_with(p: &Launched, timeout: Duration, method: CloseMethod) -> CloseResult {
    let mut res = CloseResult { pid: p.pid, method: Some(method.name().into()), ..Default::default() };
    let (target, why) = if p.running() { close_target(p.pid) } else { (None, "already exited".into()) };
    match target {
        Some(w) if method.post(hwnd_of(&w)) => {
            res.close_via = Some(why);
            let t0 = Instant::now();
            p.wait(timeout.mul_f64(CLOSE_FALLBACK_SHARE));
            if p.running() {
                // 1.0.19: the rest of the timeout is waited even when the fallback can't be posted
                // (the window is already gone while the game still writes its caches).
                res.fallback = Some(fallback_note(method.other(), t0.elapsed(), method.other().post(hwnd_of(&w))));
                p.wait(rest_of_close_timeout(timeout, t0.elapsed()));
            }
            res.graceful = !p.running();
            res.graceful_s = Some((t0.elapsed().as_secs_f64() * 100.0).round() / 100.0);
        }
        Some(_) => res.graceful_skipped = Some("PostMessageW failed".into()),
        None => res.graceful_skipped = Some(why),
    }
    if p.running() {
        p.kill();
        p.wait(Duration::from_secs(15));
    }
    res.stopped = !p.running();
    res.exit_code = p.exit_code();
    res
}

/// The close request by PID alone (no [`Launched`]): WM_CLOSE to the process's own window, then wait
/// up to `timeout` for it to exit. Never forces anything (the Job does, when the tool exits). For
/// the fatal-error handler, which cannot reach the run thread's handles.
pub fn close_pid_gracefully(pid: u32, timeout: Duration) -> CloseResult {
    close_pid_gracefully_with(pid, timeout, CloseMethod::WmClose)
}

/// [`close_pid_gracefully`] with the profile's close request first and the other as a fallback
/// (as [`close_gracefully_with`]).
pub fn close_pid_gracefully_with(pid: u32, timeout: Duration, method: CloseMethod) -> CloseResult {
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    let mut res = CloseResult { pid, method: Some(method.name().into()), ..Default::default() };
    let h = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(h) => OwnedHandle(h),
        Err(_) => {
            res.graceful_skipped = Some("already exited".into());
            res.stopped = true;
            return res;
        }
    };
    let exited = |ms: u32| unsafe { WaitForSingleObject(h.0, ms) } == windows::Win32::Foundation::WAIT_OBJECT_0;
    if exited(0) {
        res.graceful_skipped = Some("already exited".into());
        res.stopped = true;
        return res;
    }
    let ms = |d: Duration| d.as_millis().min(u32::MAX as u128 - 1) as u32;
    match close_target(pid) {
        (Some(w), why) if method.post(hwnd_of(&w)) => {
            res.close_via = Some(why);
            let t0 = Instant::now();
            res.graceful = exited(ms(timeout.mul_f64(CLOSE_FALLBACK_SHARE)));
            if !res.graceful {
                res.fallback = Some(fallback_note(method.other(), t0.elapsed(), method.other().post(hwnd_of(&w))));
                res.graceful = exited(ms(rest_of_close_timeout(timeout, t0.elapsed())));
            }
            res.graceful_s = Some((t0.elapsed().as_secs_f64() * 100.0).round() / 100.0);
        }
        (Some(_), _) => res.graceful_skipped = Some("PostMessageW failed".into()),
        (None, why) => res.graceful_skipped = Some(why),
    }
    res.stopped = res.graceful;
    res
}

/// Processes this program started: (pid, creation time as a FILETIME). A process is "ours" only
/// when both match, so a reused PID is not taken for ours.
static STARTED: std::sync::Mutex<Vec<(u32, u64)>> = std::sync::Mutex::new(Vec::new());

fn note_started(pid: u32) {
    if let Some(d) = process_details(pid) {
        if let Some(ft) = d.start_ft {
            let mut v = STARTED.lock().unwrap();
            v.retain(|e| e.0 != pid);
            v.push((pid, ft));
        }
    }
}

/// Did this program start the process `pid` (created at `start_ft`)?
pub fn started_by_us(pid: u32, start_ft: Option<u64>) -> bool {
    STARTED.lock().unwrap().iter().any(|e| e.0 == pid && start_ft.map(|f| f == e.1).unwrap_or(true))
}

/// What is known of a running process, to name it in a message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcDetails {
    pub path: Option<String>,
    pub start_ft: Option<u64>,
    /// local clock time of the start, "14:01"
    pub started: Option<String>,
}

pub fn process_details(pid: u32) -> Option<ProcDetails> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Threading::{GetProcessTimes, QueryFullProcessImageNameW, PROCESS_NAME_WIN32};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if pid == 0 {
        return None;
    }
    let h = OwnedHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let mut d = ProcDetails::default();
    let mut buf = vec![0u16; 1024];
    let mut n = buf.len() as u32;
    if unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n) }.is_ok() {
        d.path = Some(String::from_utf16_lossy(&buf[..n as usize]));
    }
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    if unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) }.is_ok() {
        d.start_ft = Some(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64);
        let (mut utc, mut loc) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        if unsafe { FileTimeToSystemTime(&c, &mut utc) }.is_ok() && unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc) }.is_ok() {
            d.started = Some(format!("{:02}:{:02}", loc.wHour, loc.wMinute));
        }
    }
    Some(d)
}

/// (pid, image name) of every process (Toolhelp snapshot; names only).
pub fn processes() -> Vec<(u32, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let snap = OwnedHandle(snap);
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap.0, &mut e).is_ok();
        while ok {
            out.push((e.th32ProcessID, from_wide(&e.szExeFile)));
            ok = Process32NextW(snap.0, &mut e).is_ok();
        }
    }
    out
}

/// The calling thread above normal priority (1.0.12): Bench's 1 s samplers keep their pace while a
/// port's preload fills every core (they slowed to one sample per 7-9 s on 2026-12-05). They are
/// cheap (a few reads a second), so this takes nothing measurable from the game. True when set.
pub fn raise_current_thread() -> bool {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_waits_the_rest_whether_or_not_the_fallback_posts() {
        let t = Duration::from_secs(30);
        let first = t.mul_f64(CLOSE_FALLBACK_SHARE);
        assert_eq!(rest_of_close_timeout(t, first), Duration::from_secs(20));
        assert_eq!(rest_of_close_timeout(t, Duration::from_secs(31)), Duration::ZERO);
        assert_eq!(fallback_note(CloseMethod::ScClose, first, true), "sc-close after 10.0 s");
        let not = fallback_note(CloseMethod::WmClose, first, false);
        assert!(not.starts_with("wm-close after 10.0 s") && not.contains("PostMessageW failed"), "{not}");
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_arg("a"), "a");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg("x\\\"y"), "\"x\\\\\\\"y\"");
        assert_eq!(quote_arg("c:\\dir\\"), "c:\\dir\\");
        assert_eq!(quote_arg("c:\\my dir\\"), "\"c:\\my dir\\\\\"");
        assert_eq!(quote_arg(""), "\"\"");
    }

    #[test]
    fn details_of_this_process() {
        let d = process_details(std::process::id()).unwrap();
        assert!(d.path.unwrap().to_lowercase().contains(".exe"));
        assert!(d.started.unwrap().contains(':'));
        assert!(!started_by_us(std::process::id(), d.start_ft));
    }

    #[test]
    fn process_list_has_us() {
        let me = std::process::id();
        assert!(processes().iter().any(|p| p.0 == me));
        assert!(alive(me));
        assert!(!alive(0));
    }

    fn win(class: &str, client: [i32; 2], visible: bool) -> WindowInfo {
        WindowInfo { hwnd: 1, class: class.into(), rect: [0, 0, client[0], client[1]], client, visible, minimized: false, foreground: false }
    }

    /// Bench 0.5.23, 2026-12-04 17:41 (Darner, Warm shaders and run): Darner's preload window
    /// (class DarnerPreload, 600x262) was taken as the game window 4.8 s after the launch and the
    /// overlay sat on it in the middle of the desktop; with the profile's class it is not the game
    /// window, and the overlay refuses it whatever the class list says.
    #[test]
    fn a_preload_window_is_not_the_game_window() {
        let classes = vec!["DarnerPreload".to_string()];
        let pre = win("DarnerPreload", [600, 262], true);
        assert_eq!(pick_game_window(vec![pre.clone()], true, &[]).map(|w| w.class), Some("DarnerPreload".into()), "the old choice");
        assert_eq!(pick_game_window(vec![pre.clone()], true, &classes), None);
        assert_eq!(pick_game_window(vec![pre.clone()], false, &classes), None);
        // the class is compared without case; the console stays left out
        assert_eq!(pick_game_window(vec![pre.clone(), win("ConsoleWindowClass", [1000, 600], true)], true, &["darnerpreload".into()]), None);
        // once the game window is there, it is the one
        let game = win("VictoryWindow", [1920, 1080], true);
        assert_eq!(pick_game_window(vec![pre.clone(), game.clone()], true, &classes), Some(game.clone()));
        // the overlay: never on the preload window, a tiny window, a hidden or minimised one, a helper
        assert!(not_the_game_picture(&pre, &classes).is_some_and(|w| w.contains("DarnerPreload")));
        assert!(not_the_game_picture(&pre, &[]).is_some_and(|w| w.contains("600x262")), "too small even without the class");
        assert_eq!(not_the_game_picture(&win("FakeGameWindow", [624, 321], true), &[]), None, "the tests' visible fake game window");
        assert!(not_the_game_picture(&win("Other", [320, 200], true), &[]).is_some());
        assert!(not_the_game_picture(&win("VictoryWindow", [1920, 1080], false), &[]).is_some());
        let mut min = game.clone();
        min.minimized = true;
        assert!(not_the_game_picture(&min, &[]).is_some());
        assert!(not_the_game_picture(&win("VictoryBackdrop", [3840, 2160], true), &[]).is_some());
        assert_eq!(not_the_game_picture(&game, &classes), None);
        assert_eq!(not_the_game_picture(&win("VictoryWindow", [1280, 720], true), &classes), None);
    }
}

