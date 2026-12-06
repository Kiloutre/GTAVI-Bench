// SPDX-License-Identifier: GPL-3.0-or-later
//! A stand-in for a port process, for end-to-end tests of launch, close, tailing, mute and the
//! camera pin. It opens a hidden top-level window (never shown), writes a VIctory-format per-frame
//! CSV (`frame_ms,elapsed_ms,draws`) about 60 times a second, and exits with code 0 on WM_CLOSE.
//!
//! Arguments: `--frame-log <path>` (optional), `--exit-after <s>` (optional safety timeout, default
//! 120), `--camera` (allocate a fake camera site and frame in executable memory; see below),
//! `--ready-file <path>` (written once the window exists), `--visible` (show the window: honoured
//! only on a private test desktop, see `bench_win::desktop`), `--camera-log <path>` (a renderer
//! thread logs every read of the frame while pinned, see `renderer`), `--paint` (a visible window
//! paints a changing picture for the video recorder's test), `--size WxH` (window size, default
//! 640x360).
//!
//! The fake camera: an executable region holding the marker bytes (built at run time so they are
//! not in this file's image), then 8 "original" instruction bytes, then a 64-byte frame of floats.
//! The frame is rewritten every tick from the site bytes: while the site holds its original bytes
//! the "game" keeps moving the camera; once patched, the frame is left alone.
//!
//! Play mode (a Rust port of `tests/fakegame.py`, which is its spec): invoked like the VIctory
//! layer, `fake_game play <game exe> --set NAME=VALUE ...` (or `run <game exe>`, which skips the
//! key wait). The prefix P is the part before `_KEYS_FILE` of a `--set *_KEYS_FILE=`, default
//! VICTORY. It prints `Log: <path>` first (`{P}_HOME/logs/play-<pid>.log`), writes the image-base,
//! switches, window-size and adapter lines, then a stats line a second; writes `{P}_BENCH_CSV`
//! (`frame,elapsed_ms,frame_ms,draws`, ~60 rows/s); polls `{P}_KEYS_FILE` every 50 ms (menu: 11
//! draws a frame on average, cycling 11/22/0 like landing11's title, an `Enter` line: 0.5 s load at 0 draws, then the world at 3000); keeps a camera block
//! at the image base like fakegame.py; on WM_CLOSE saves a pipeline cache into `{P}_CACHE_DIR`
//! and exits 0; exits 3 after `FAKEGAME_MAX_S` seconds (default 300).
//!
//! Boot modes, from an optional `fake-game.txt` (`key = value` lines) next to the game exe:
//! `title_after_s` (a boot screen at 1 draw for this long after the first frame, where an Enter is
//! lost, then the title; default 0), `ignore_presses` (the title ignores this many Enter lines;
//! default 0), `world_low_every` (in the world every Nth frame draws 95: the interleaved low-draw
//! frames of a real port; 0 = none), `visible` (1: show a 640x360 window, honoured only on a
//! private test desktop, so a run takes its visible-window paths; default hidden), `window` (`WxH`:
//! the visible window's size; default 640x360). The stats line
//! keeps the world's level, like the port's.
//! `loading_s` (defect 30: after the 0.5 s load, a loading screen this long that draws the world's
//! 3000 a frame while pipelines are made in bursts, 40 being made on two stats lines in three, like
//! longroad's; default 0), `stats_wording = host-pipeline` (longroad's / HITMAN-V7's "dropped N
//! without a host pipeline (K being made)"), `close = sc` (the title ends only on WM_SYSCOMMAND
//! SC_CLOSE, WM_CLOSE is ignored: longroad, ReVIctory, mandy) or `close = wm` (only on WM_CLOSE);
//! by default both end it.
//! `locked = 1` (an Arbor-mix locked release: its profile compiled in): every `--set` is dropped,
//! so no key file is read and no per-frame log written, the switch line lists none of them and
//! stdout says it is a locked build; a lower-case `victory_KEYS_FILE` in the environment is still
//! read, as Arbor-mix v1.0.1 does (`locked_keys = 0`: not read, a build that closed that gap); the
//! play log says "keys are read from a file as it grows" when a key file is read;
//! `self_start_s` (the user's own press: the title is left this
//! long after the first frame, key file or not; default never); `title_draws` (the title draws this
//! many a frame instead of landing11's 11/22/0 cycle: a title the gate cannot see; default 0 = the
//! cycle); `end_after_s` and `end_code` (the process ends that long after its start with that exit
//! code and writes nothing: a port stopped from outside, 4294967295 for TerminateProcess(-1)).
//! `crash_starts` and `crash_after_s` (1.0.24: the first N starts sharing a `{P}_CACHE_DIR` crash
//! that long after their start, default 1.5 s, with an exception line and exit code 0xC0000005).
//! A `fake-crash.txt` next to the game exe (1.0.26; a number of seconds) makes the process crash
//! that long after the file appears, as `crash_starts` does (a test picks the moment).
//! A `fake-frame-ms.txt` next to the game exe (read every 100 ms; a number of ms) sets the frame
//! interval from then on (default 16.667): a test changes the frame rate mid-run with it.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE};
use windows::Win32::UI::WindowsAndMessaging::*;

use bench_win::camera::{FAKE_MARKER_KEY as MARKER_KEY, FAKE_MARKER_XORED as MARKER_XORED};



unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            let _ = DestroyWindow(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1).cloned())
}

/// Stand-ins for the user's own tools in tests (never bundled; the real ones are never downloaded):
/// `--query-gpu=...` answers like nvidia-smi; `--output_file <csv>` writes a PresentMon 2.x CSV
/// with `--qpc_time` ticks, 120 presents a second alternating Application / generated, until killed.
fn fake_tools(argv: &[String]) {
    if argv.iter().any(|a| a.starts_with("--query-gpu=")) {
        println!("45, 2700, 10501, 61, 210.5, 6000, 16303");
        std::process::exit(0);
    }
    if let Some(csv) = arg("--output_file") {
        let mut f = std::fs::File::create(csv).expect("presentmon csv");
        let _ = writeln!(f, "Application,ProcessID,SwapChainAddress,PresentRuntime,SyncInterval,PresentFlags,AllowsTearing,PresentMode,FrameType,CPUStartTime,MsBetweenPresents,MsUntilDisplayed");
        let pid = arg("--process_id").unwrap_or_default();
        let t_end = Instant::now() + Duration::from_secs(300);
        let mut i = 0u64;
        while Instant::now() < t_end {
            let (c, _) = bench_win::collectors::qpc_now();
            let kind = if i % 2 == 0 { "Application" } else { "Fake FG" };
            let _ = writeln!(f, "victory.exe,{pid},0x1234,DXGI,0,0,1,Hardware: Independent Flip,{kind},{c},8.33,4.0");
            let _ = f.flush();
            i += 1;
            std::thread::sleep(Duration::from_micros(8333));
        }
        std::process::exit(0);
    }
}

/// `--camera-log <path>`: a "renderer" thread reads the 64-byte frame the way a title's renderer
/// does (four 16-byte row loads, no lock) every 100 us while the site is patched, and logs every
/// read: `elapsed_us,site_patched,f0..f14,w15_hex`. The path-player tests check these reads for
/// torn frames, smoothness and untouched sector words.
fn renderer(site: usize, log: PathBuf) {
    std::thread::spawn(move || {
        let mut f = std::io::BufWriter::new(std::fs::File::create(log).expect("camera log"));
        let t0 = Instant::now();
        let mut last_flush = Instant::now();
        loop {
            let patched = unsafe { std::ptr::read_volatile(site as *const u8) } != 0x0f;
            let frame = site + 8;
            let mut rows = [[0u32; 4]; 4];
            for (i, r) in rows.iter_mut().enumerate() {
                *r = unsafe { std::ptr::read_volatile((frame + 16 * i) as *const [u32; 4]) };
            }
            if patched {
                let fl: Vec<String> = rows.iter().flatten().take(15).map(|b| format!("{}", f32::from_bits(*b))).collect();
                let _ = writeln!(f, "{},{},{},{:08x}", t0.elapsed().as_micros(), u8::from(patched), fl.join(","), rows[3][3]);
            }
            if last_flush.elapsed() > Duration::from_millis(20) {
                let _ = f.flush();
                last_flush = Instant::now();
            }
            std::thread::sleep(Duration::from_micros(100));
        }
    });
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    fake_tools(&argv);
    if matches!(argv.get(1).map(String::as_str), Some("play") | Some("run")) {
        play::main(&argv[1..]);
    }
    let exit_after = arg("--exit-after").and_then(|s| s.parse::<f64>().ok()).unwrap_or(120.0);
    let mut log = arg("--frame-log").map(|p| {
        let mut f = std::fs::File::create(p).expect("frame log");
        f.write_all(b"frame_ms,elapsed_ms,draws\n").unwrap();
        f
    });
    let camera: Option<*mut u8> = std::env::args().any(|a| a == "--camera").then(|| unsafe {
        let p = VirtualAlloc(None, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
        let marker: Vec<u8> = MARKER_XORED.iter().map(|b| b ^ MARKER_KEY).collect();
        std::ptr::copy_nonoverlapping(marker.as_ptr(), p, marker.len());
        let site = p.add(marker.len());
        std::ptr::copy_nonoverlapping([0x0fu8, 0x11, 0x41, 0x30, 0x0f, 0x11, 0x49, 0x40].as_ptr(), site, 8);
        p
    });
    if let (Some(p), Some(log)) = (camera, arg("--camera-log")) {
        renderer(p as usize + MARKER_XORED.len(), PathBuf::from(log));
    }
    unsafe {
        let inst = GetModuleHandleW(PCWSTR::null()).unwrap();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: w!("FakeGameWindow"), ..Default::default() };
        RegisterClassW(&wc);
        // WS_OVERLAPPEDWINDOW without WS_VISIBLE, and ShowWindow is never called: the window stays
        // hidden. `--visible` shows it, but only on a private test desktop (never the user's).
        let visible = std::env::args().any(|a| a == "--visible") && bench_win::desktop::on_test_desktop();
        let (x, y) = if visible { (40, 30) } else { (-32000, -32000) };
        // `--size WxH`: the window size (default 640x360)
        let (ww, wh) = arg("--size").and_then(|s| s.split_once('x').and_then(|(a, b)| Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))))
            .unwrap_or((640, 360));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("FakeGameWindow"), w!("fake game"), WS_OVERLAPPEDWINDOW,
            x, y, ww, wh, None, None, Some(inst.into()), None,
        )
        .expect("window");
        if visible {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let paint = visible && std::env::args().any(|a| a == "--paint");
        SetTimer(Some(hwnd), 1, 16, None);
        if let Some(p) = arg("--ready-file") {
            let _ = std::fs::write(p, format!("{}", std::process::id()));
        }
        let t0 = Instant::now();
        let mut last = Instant::now();
        let mut frame = 0u64;
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                let now = Instant::now();
                frame += 1;
                if let Some(f) = log.as_mut() {
                    let _ = writeln!(f, "{:.3},{:.3},{}", (now - last).as_secs_f64() * 1e3, (now - t0).as_secs_f64() * 1e3, 1000 + frame % 7);
                    let _ = f.flush();
                }
                last = now;
                if let Some(p) = camera {
                    let site = p.add(MARKER_XORED.len());
                    let frame_ptr = site.add(8) as *mut f32;
                    if *site == 0x0f {
                        // the "game" still writes its camera: position drifts every frame
                        for i in 0..16 {
                            *frame_ptr.add(i) = (frame as f32) * 0.01 + i as f32;
                        }
                    }
                }
                if paint {
                    paint_frame(hwnd, frame);
                }
                if t0.elapsed() > Duration::from_secs_f64(exit_after) {
                    std::process::exit(3);
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// `--paint` (visible windows only): a changing picture for the video recorder's tests, a
/// background colour that cycles once a second and a white bar crossing the client area.
fn paint_frame(hwnd: HWND, frame: u64) {
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, GetDC, ReleaseDC};
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let dc = GetDC(Some(hwnd));
        let phase = (frame % 60) as u32 * 4;
        let bg = CreateSolidBrush(COLORREF(phase | (255 - phase) << 8 | 0x60 << 16));
        FillRect(dc, &rc, bg);
        let _ = DeleteObject(bg.into());
        let x = (frame as i32 * 4) % rc.right.max(1);
        let bar = CreateSolidBrush(COLORREF(0x00FF_FFFF));
        FillRect(dc, &RECT { left: x, top: 0, right: x + 24, bottom: rc.bottom }, bar);
        let _ = DeleteObject(bar.into());
        ReleaseDC(Some(hwnd), dc);
    }
}

/// Play mode: see the module documentation and `tests/fakegame.py`.
mod play {
    use super::*;

    const PREFERRED: u64 = 0x1_4000_0000;
    const SITE_MAIN: usize = 0x10;
    const SITE_ALT: usize = 0x20;
    const FRAME: usize = 0x40;
    const CLOCK_FLAG: usize = 0x90;
    const CLOCK_HMS: usize = 0xA0;
    const TITLE_OWNED: usize = 0xE0;
    /// The title's pad byte (Bench's title-press probe finds it): 0x10 while `Enter` is held
    /// through the key file (its line's hold, default 0.2 s), else 0, written every frame. Off
    /// 0xC0..0xC8, which the play-mode test maps as the weather fields.
    const PAD: usize = 0xD0;
    const BLOCK: usize = 0x100;
    const SITE_MAIN_BYTES: [u8; 5] = [0xe8, 0x81, 0xd8, 0x45, 0x04];
    const SITE_ALT_BYTES: [u8; 5] = [0xe8, 0xdd, 0x0f, 0x33, 0x05];
    /// The title's level (its stats line's mean); its frames cycle 11/22/0 like landing11's.
    const MENU_DRAWS: u32 = 11;
    const WORLD_DRAWS: u32 = 3000;

    static STOP: AtomicBool = AtomicBool::new(false);
    /// `close` boot mode: 0 both, 1 SC_CLOSE only, 2 WM_CLOSE only
    static CLOSE_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    static LOG: OnceLock<Mutex<std::fs::File>> = OnceLock::new();

    /// UTC `YYYY-MM-DDTHH:MM:SS.ffffffZ`, as fakegame.py's `ts()`.
    fn ts() -> String {
        let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let secs = d.as_secs() as i64;
        let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
        // civil-from-days (H. Hinnant)
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z", rem / 3600, rem % 3600 / 60, rem % 60, d.subsec_micros())
    }

    fn raw(text: &str) {
        if let Some(l) = LOG.get() {
            let mut f = l.lock().unwrap();
            let _ = f.write_all(text.as_bytes());
            let _ = f.flush();
        }
    }

    fn line(text: &str) {
        raw(&format!("{}  INFO {text}\n", ts()));
    }

    struct Block(*mut u8);
    unsafe impl Send for Block {}
    unsafe impl Sync for Block {}
    impl Block {
        fn read(&self, off: usize, n: usize) -> Vec<u8> {
            (0..n).map(|i| unsafe { std::ptr::read_volatile(self.0.add(off + i)) }).collect()
        }
        fn write(&self, off: usize, b: &[u8]) {
            for (i, v) in b.iter().enumerate() {
                unsafe { std::ptr::write_volatile(self.0.add(off + i), *v) }
            }
        }
        fn camera_tick(&self, t: f64) {
            // a global the "title" owns and rewrites every frame (tests the time-of-day readback)
            self.write(TITLE_OWNED, &[0x7f, 0, 0, 0]);
            if self.read(SITE_MAIN, 5) == SITE_MAIN_BYTES {
                let yaw = (t * 0.5) as f32;
                let rows = [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 10.0 + yaw, -5.0, 7.5, 0.0];
                let bytes: Vec<u8> = rows.iter().flat_map(|v| v.to_le_bytes()).collect();
                self.write(FRAME, &bytes);
            }
        }
        fn clock_tick(&self) {
            if self.read(CLOCK_FLAG, 1)[0] == 0 {
                let b = self.read(CLOCK_HMS, 12);
                let g = |i: usize| i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
                let (h, mut m, mut s) = (g(0), g(1), g(2));
                s += 1;
                m += s.div_euclid(60);
                s = s.rem_euclid(60);
                let h = (h + m.div_euclid(60)).rem_euclid(24);
                m = m.rem_euclid(60);
                let out: Vec<u8> = [h, m, s].iter().flat_map(|v| v.to_le_bytes()).collect();
                self.write(CLOCK_HMS, &out);
            }
        }
    }

    /// fakegame.py's `effective_switches`, with the prefix generalised.
    fn effective_switches(px: &str, sets: &BTreeMap<String, String>, home: &Path) -> (String, BTreeMap<String, String>, (u32, u32)) {
        let mut menu = BTreeMap::new();
        if let Ok(t) = std::fs::read_to_string(home.join("victory-settings.txt")) {
            for l in t.lines() {
                if let Some((k, v)) = l.split_once('=').filter(|_| !l.starts_with('#')) {
                    menu.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
        let key = |s: &str| format!("{px}_{s}");
        let get = |s: &str, d: &str| menu.get(&key(s)).cloned().unwrap_or_else(|| d.to_string());
        let mut sw: BTreeMap<String, String> = sets
            .iter()
            // the real `play` lists every `--set` it took; the key file and the per-frame log as well
            .filter(|(k, _)| k.starts_with(&format!("{px}_")) && ((!k.ends_with("_FILE") && !k.ends_with("_CSV")) || k.ends_with("_KEYS_FILE") || k.ends_with("_BENCH_CSV")))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let dlss = get("MENU_DLSS", "off");
        if dlss != "off" {
            sw.insert(key("DLSS"), "1".into());
            sw.insert(key("DLSS_MODE"), dlss);
        }
        let fps: i64 = get("MENU_FPS", "60").trim().parse().unwrap_or(60);
        let interval = if fps < 1000 && fps > 0 { format!("{}", (1_000_000.0 / fps as f64).round_ties_even() as i64) } else { "0".into() };
        sw.insert(key("FRAME_INTERVAL_US"), interval);
        let fg = get("MENU_FRAMEGEN", "0");
        if fg != "0" {
            sw.insert(key("FRAMEGEN"), "1".into());
            sw.insert(key("FRAMEGEN_X"), fg);
        }
        let console = get("MENU_CONSOLE", "series-x");
        let size = if console == "series-x" {
            match get("MENU_RES", "1440").as_str() {
                "4k" => (3840, 2160),
                _ => (2560, 1440),
            }
        } else {
            (1920, 1080)
        };
        (console, sw, size)
    }

    #[derive(Default, Clone)]
    struct Boot {
        title_after_s: f64,
        ignore_presses: u32,
        world_low_every: u64,
        /// Show the window (only on a private test desktop, see `bench_win::desktop`).
        visible: bool,
        /// The visible window's size (`window = WxH`), when not the default 640x360.
        window: Option<(i32, i32)>,
        loading_s: f64,
        host_pipeline_wording: bool,
        locked: bool,
        /// `locked_keys = 0`: a locked build that also ignores a lower-case key-file variable (one
        /// that closed the gap Bench uses since 1.0.15); default: it reads it, as Arbor-mix v1.0.1
        locked_ignores_lower_keys: bool,
        self_start_s: Option<f64>,
        title_draws: u32,
        /// `fake-frame-ms.txt` next to the game exe: the frame interval in ms, when present.
        frame_ms_file: Option<PathBuf>,
        /// `title_on_release = 1`: the title takes `Enter` when its hold ends (on the way up), not
        /// when it is read
        title_on_release: bool,
        /// `end_after_s` and `end_code` (1.0.16): the process ends this long after its start with
        /// this exit code, no log line, no dump, as a port stopped from outside leaves it
        /// (TerminateProcess(-1): 4294967295)
        end_after_s: Option<f64>,
        end_code: u32,
        /// `crash_starts` and `crash_after_s` (1.0.24): the first `crash_starts` starts that share a
        /// cache folder ({P}_CACHE_DIR; counted in its `fake-starts.txt`) crash `crash_after_s`
        /// after their start (default 1.5 s: after the window, before the world) with an exception
        /// line in stdout and exit code 0xC0000005; later starts run normally
        crash_starts: u32,
        crash_after_s: f64,
        /// `fake-crash.txt` next to the game exe (1.0.26; read every 100 ms; a number of seconds):
        /// the process crashes that long after the file appears (it is deleted when read), with an
        /// exception line in stdout and exit code 0xC0000005: a test ends the port at a moment of
        /// the run it picks (a crash at the end of the run)
        crash_file: Option<PathBuf>,
    }

    fn boot_mode(game_exe: Option<&String>) -> Boot {
        let mut b = Boot { crash_after_s: 1.5, ..Default::default() };
        let Some(dir) = game_exe.and_then(|g| Path::new(g).parent().map(Path::to_path_buf)) else { return b };
        b.frame_ms_file = Some(dir.join("fake-frame-ms.txt"));
        b.crash_file = Some(dir.join("fake-crash.txt"));
        for l in std::fs::read_to_string(dir.join("fake-game.txt")).unwrap_or_default().lines() {
            let Some((k, v)) = l.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "title_after_s" => b.title_after_s = v.parse().unwrap_or(0.0),
                "ignore_presses" => b.ignore_presses = v.parse().unwrap_or(0),
                "world_low_every" => b.world_low_every = v.parse().unwrap_or(0),
                "visible" => b.visible = v == "1",
                "window" => b.window = v.split_once('x').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?))),
                "loading_s" => b.loading_s = v.parse().unwrap_or(0.0),
                "stats_wording" => b.host_pipeline_wording = v == "host-pipeline",
                "locked" => b.locked = v == "1",
                "locked_keys" => b.locked_ignores_lower_keys = v == "0",
                "self_start_s" => b.self_start_s = v.parse().ok(),
                "title_draws" => b.title_draws = v.parse().unwrap_or(0),
                "end_after_s" => b.end_after_s = v.parse().ok(),
                "end_code" => b.end_code = v.parse().unwrap_or(0),
                "crash_starts" => b.crash_starts = v.parse().unwrap_or(0),
                "crash_after_s" => b.crash_after_s = v.parse().unwrap_or(1.5),
                "title_on_release" => b.title_on_release = v == "1",
                "close" => CLOSE_MODE.store(match v { "sc" => 1, "wm" => 2, _ => 0 }, Ordering::SeqCst),
                _ => {}
            }
        }
        b
    }

    fn frames(run_mode: bool, csv: Option<PathBuf>, keys: Option<PathBuf>, block: &Block, boot: Boot) {
        let mut out = csv.and_then(|p| std::fs::File::create(p).ok()).map(std::io::BufWriter::new);
        if let Some(o) = out.as_mut() {
            let _ = o.write_all(b"frame,elapsed_ms,frame_ms,draws\n");
            let _ = o.flush();
        }
        let (mut keys_pos, mut entered_at, mut n) = (0u64, None::<Instant>, 0u64);
        let mut ignored = 0u32;
        // the pad's A: held until; a press the title takes when that hold ends (title_on_release)
        let (mut held_until, mut on_release) = (None::<Instant>, None::<Instant>);
        let t_first = Instant::now();
        let mut last = t_first;
        let (mut next_stats, mut next_clock, mut next_keys) = (t_first, t_first, t_first);
        let mut next_frame = t_first;
        let (mut interval_us, mut next_interval) = (16_667u64, t_first);
        let mut stats_n = 0u64;
        while !STOP.load(Ordering::SeqCst) {
            if let Some(f) = boot.frame_ms_file.as_ref().filter(|_| Instant::now() >= next_interval) {
                next_interval = Instant::now() + Duration::from_millis(100);
                if let Some(c) = boot.crash_file.as_ref().filter(|c| c.is_file()) {
                    let after = std::fs::read_to_string(c).ok().and_then(|t| t.trim().parse::<f64>().ok()).unwrap_or(0.0);
                    let _ = std::fs::remove_file(c);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs_f64(after.clamp(0.0, 60.0)));
                        println!("VIctory: unhandled exception 0xc0000005 at victory-image-0123456789abcdef.dll+0x2215eca");
                        let _ = std::io::stdout().flush();
                        unsafe {
                            let _ = windows::Win32::System::Threading::TerminateProcess(windows::Win32::System::Threading::GetCurrentProcess(), 0xC000_0005);
                        }
                    });
                }
                if let Some(ms) = std::fs::read_to_string(f).ok().and_then(|t| t.trim().parse::<f64>().ok()).filter(|m| *m > 0.0 && *m < 10_000.0) {
                    interval_us = (ms * 1000.0).round() as u64;
                }
            }
            next_frame += Duration::from_micros(interval_us);
            let now = Instant::now();
            if next_frame > now {
                std::thread::sleep(next_frame - now);
            } else {
                next_frame = now;
            }
            let now = Instant::now();
            if let Some(kp) = keys.as_ref().filter(|_| now >= next_keys) {
                next_keys = now + Duration::from_millis(50);
                let mut new = String::new();
                if let Ok(mut f) = std::fs::File::open(kp) {
                    if f.seek(SeekFrom::Start(keys_pos)).is_ok() {
                        let mut b = Vec::new();
                        if f.read_to_end(&mut b).is_ok() {
                            keys_pos += b.len() as u64;
                            new = String::from_utf8_lossy(&b).into_owned();
                        }
                    }
                }
                let on_title = (now - t_first).as_secs_f64() >= boot.title_after_s;
                for l in new.lines().filter(|l| l.split_whitespace().next() == Some("Enter")) {
                    line("victory_hle::gameinput: scripted key Enter");
                    let hold = l.split_whitespace().nth(1).and_then(|h| h.parse::<f64>().ok()).unwrap_or(0.2).clamp(0.0, 60.0);
                    let until = now + Duration::from_secs_f64(hold);
                    held_until = Some(until);
                    if entered_at.is_some() || !on_title {
                        continue; // lost on the boot screen
                    }
                    if ignored < boot.ignore_presses {
                        ignored += 1;
                        continue;
                    }
                    if boot.title_on_release {
                        on_release = Some(until);
                    } else {
                        entered_at = Some(now);
                    }
                }
            }
            block.write(PAD, &[if held_until.is_some_and(|u| now < u) { 0x10 } else { 0 }]);
            if let Some(r) = on_release.filter(|r| now >= *r && entered_at.is_none()) {
                entered_at = Some(r);
                on_release = None;
            }
            if let (None, Some(s)) = (entered_at, boot.self_start_s) {
                if (now - t_first).as_secs_f64() >= s {
                    entered_at = Some(now); // the user pressed A
                }
            }
            if run_mode && entered_at.is_none() {
                entered_at = Some(t_first); // the generic form has no key file: straight into the world
            }
            let since = entered_at.map(|e| (now - e).as_secs_f64());
            let level = match since {
                None if (now - t_first).as_secs_f64() < boot.title_after_s => 1,
                None => MENU_DRAWS,
                Some(s) if s < 0.5 => 0,
                Some(_) => WORLD_DRAWS,
            };
            let draws = if level == WORLD_DRAWS && boot.world_low_every > 0 && (n + 1) % boot.world_low_every == 0 {
                95
            } else if level == MENU_DRAWS && boot.title_draws > 0 {
                boot.title_draws
            } else if level == MENU_DRAWS {
                // landing11's title cycles 11, 22, 0 a frame (2/3 at 11: median and mean 11)
                [11, 11, 11, 11, 22, 0][(n % 6) as usize]
            } else {
                level
            };
            let frame_ms = (now - last).as_secs_f64() * 1000.0;
            last = now;
            n += 1;
            if let Some(o) = out.as_mut() {
                let _ = writeln!(o, "{n},{:.3},{frame_ms:.3},{draws}", (now - t_first).as_secs_f64() * 1000.0);
                if n % 5 == 0 {
                    let _ = o.flush();
                }
            }
            block.camera_tick((now - t_first).as_secs_f64());
            if now >= next_clock {
                next_clock = now + Duration::from_secs(1);
                block.clock_tick();
            }
            if now >= next_stats {
                next_stats = now + Duration::from_secs(1);
                // pipelines are still being made during the first 2 s in the world (the ready detector
                // waits); a loading screen makes them in bursts with a 0 line between (defect 30)
                stats_n += 1;
                let loading = since.is_some_and(|s| s >= 0.5 && s < 0.5 + boot.loading_s);
                let making = if loading {
                    if stats_n % 3 == 0 { 0 } else { 40 }
                } else if since.is_some_and(|s| s < 2.5 + boot.loading_s) {
                    2
                } else {
                    0
                };
                let dropped = if boot.host_pipeline_wording { "dropped 300 without a host pipeline" } else { "dropped 300 draws or dispatches" };
                line(&format!(
                    "victory_gpu::host: 60.0 fps, {frame_ms:.1} ms/frame (cpu 1.0 ms), {level} draws/frame, {dropped} ({making} being made)"
                ));
            }
        }
        if let Some(mut o) = out {
            let _ = o.flush();
        }
    }

    fn save_cache(cache: Option<PathBuf>) {
        let Some(c) = cache else { return };
        let p = c.join("pipelines");
        let _ = std::fs::create_dir_all(&p);
        let _ = std::fs::write(p.join("known-pipelines.bin"), vec![1u8; 4096]);
        let mut host = vec![2u8; 1 << 20];
        host.extend(std::iter::repeat_n(3u8, 4096));
        let _ = std::fs::write(p.join("host-pipelines.bin"), host);
    }

    unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let mode = CLOSE_MODE.load(Ordering::SeqCst);
        match msg {
            WM_CLOSE if mode == 1 => {
                line("victory::play: WM_CLOSE ignored (this title ends only on SC_CLOSE)");
                LRESULT(0)
            }
            WM_SYSCOMMAND if (wp.0 & 0xFFF0) == SC_CLOSE as usize && mode == 2 => {
                line("victory::play: SC_CLOSE ignored (this title ends only on WM_CLOSE)");
                LRESULT(0)
            }
            WM_SYSCOMMAND if (wp.0 & 0xFFF0) == SC_CLOSE as usize && mode == 1 => {
                line("victory::play: close requested (SC_CLOSE); saving the pipeline cache");
                STOP.store(true, Ordering::SeqCst);
                let _ = DestroyWindow(h);
                LRESULT(0)
            }
            WM_CLOSE => {
                line("victory::play: close requested; saving the pipeline cache");
                STOP.store(true, Ordering::SeqCst);
                let _ = DestroyWindow(h);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }

    pub fn main(args: &[String]) -> ! {
        let run_mode = args[0] == "run";
        let mut sets = BTreeMap::new();
        let mut i = 2;
        while i < args.len() {
            if args[i] == "--set" && i + 1 < args.len() {
                let (k, v) = args[i + 1].split_once('=').unwrap_or((args[i + 1].as_str(), ""));
                sets.insert(k.to_string(), v.to_string());
                i += 2;
            } else {
                i += 1;
            }
        }
        let px = sets.keys().find_map(|k| k.strip_suffix("_KEYS_FILE")).unwrap_or("VICTORY").to_string();
        let env = |s: &str| std::env::var(format!("{px}_{s}")).or_else(|_| std::env::var(format!("VICTORY_{s}"))).ok().filter(|v| !v.is_empty());
        let home = env("HOME").map(PathBuf::from).unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cache = env("CACHE_DIR").map(PathBuf::from);
        let logs = home.join("logs");
        let _ = std::fs::create_dir_all(&logs);
        let log_path = logs.join(format!("play-{}.log", std::process::id()));
        let _ = LOG.set(Mutex::new(std::fs::File::create(&log_path).expect("play log")));

        // the camera block: leaked so its address stays valid for the whole process
        let block = Block(Box::leak(vec![0u8; BLOCK].into_boxed_slice()).as_mut_ptr());
        block.write(SITE_MAIN, &SITE_MAIN_BYTES);
        block.write(SITE_ALT, &SITE_ALT_BYTES);
        let base = block.0 as usize;

        let boot = boot_mode(args.get(1));
        if boot.locked {
            // Arbor-mix's locked `play`: the profile's switches, `--set` left out
            println!("Fake Arbor: a locked build; it plays the profile it was built with and nothing else.");
            sets.clear();
            sets.insert(format!("{px}_LOCKED"), "Fake Arbor".into());
        }
        // as the real `play`: the switch line is the log's first, written before "Log: " is printed
        let (console, sw, size) = effective_switches(&px, &sets, &home);
        let sws: Vec<String> = sw.iter().map(|(k, v)| format!("{k}={v}")).collect();
        raw(&format!("# console={console} build=release switches: {}\n", sws.join(" ")));
        println!("Log: {}", log_path.display());
        let _ = std::io::stdout().flush();
        line(&format!(
            "victory::loader: image mapped base={base:#x} preferred={PREFERRED:#x} path=fake\\victory-image-0123456789abcdef.dll"
        ));
        line(&format!("victory_gpu::host: presenting to a window width={} height={}", size.0, size.1));
        line("victory_gpu::host: adapter=Test Adapter own_memory_mb=1024");

        let limit = std::env::var("FAKEGAME_MAX_S").ok().and_then(|s| s.parse::<f64>().ok()).unwrap_or(300.0);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(limit.max(0.0)));
            std::process::exit(3);
        });
        if let Some(s) = boot.end_after_s {
            let code = boot.end_code;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs_f64(s.max(0.0)));
                // TerminateProcess on itself: the exit code a stop from outside leaves, nothing written
                unsafe {
                    let _ = windows::Win32::System::Threading::TerminateProcess(windows::Win32::System::Threading::GetCurrentProcess(), code);
                }
            });
        }
        if boot.crash_starts > 0 {
            // a port that crashes on its first start(s) and runs on a later one (HITMAN-V7,
            // 2026-12-06): the starts are counted in its cache folder
            let n = cache.as_ref().map(|c| {
                let f = c.join("fake-starts.txt");
                let n = std::fs::read_to_string(&f).ok().and_then(|t| t.trim().parse::<u32>().ok()).unwrap_or(0) + 1;
                let _ = std::fs::create_dir_all(c);
                let _ = std::fs::write(&f, n.to_string());
                n
            }).unwrap_or(1);
            if n <= boot.crash_starts {
                let s = boot.crash_after_s;
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs_f64(s.max(0.0)));
                    println!("VIctory: unhandled exception 0xc0000005 at victory-image-0123456789abcdef.dll+0x2215eca");
                    let _ = std::io::stdout().flush();
                    unsafe {
                        let _ = windows::Win32::System::Threading::TerminateProcess(windows::Win32::System::Threading::GetCurrentProcess(), 0xC000_0005);
                    }
                });
            }
        }
        let csv = sets.get(&format!("{px}_BENCH_CSV")).filter(|v| !v.is_empty()).map(PathBuf::from);
        // Arbor-mix's locked `play` (fddcfab play.rs:1070-1073) clears only names that start with the
        // upper-case prefix, and its input module reads `{P}_KEYS_FILE` in any case (Windows'
        // environment): a lower-case `victory_KEYS_FILE` survives (Bench 1.0.15)
        let lower_keys = (boot.locked && !boot.locked_ignores_lower_keys).then(|| std::env::vars()
            .find(|(k, v)| k.eq_ignore_ascii_case(&format!("{px}_KEYS_FILE")) && !k.starts_with(&format!("{px}_")) && !v.is_empty())
            .map(|(_, v)| PathBuf::from(v))).flatten();
        let keys = sets.get(&format!("{px}_KEYS_FILE")).filter(|v| !v.is_empty()).map(PathBuf::from).or(lower_keys);
        if let Some(k) = &keys {
            // as victory-hle gameinput.rs live() logs it when it opens the file
            line(&format!("victory_hle::modules::gameinput::host: keys are read from a file as it grows ({px}_KEYS_FILE) file={}", k.display()));
        }
        let visible = boot.visible && bench_win::desktop::on_test_desktop();
        let (ww, wh) = boot.window.unwrap_or((640, 360));
        let block = std::sync::Arc::new(block);
        let worker = {
            let block = block.clone();
            std::thread::spawn(move || frames(run_mode, csv, keys, &block, boot))
        };

        unsafe {
            let inst = GetModuleHandleW(PCWSTR::null()).unwrap();
            let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: w!("GtaviBenchFakeGame"), ..Default::default() };
            RegisterClassW(&wc);
            // Never shown (no WS_VISIBLE, no ShowWindow): nothing appears on the desktop or the taskbar;
            // `visible = 1` shows it, but only on a private test desktop (never the user's)
            let hwnd = if visible {
                CreateWindowExW(WS_EX_NOACTIVATE, w!("GtaviBenchFakeGame"), w!("fake game"), WS_OVERLAPPEDWINDOW,
                                40, 30, ww, wh, None, None, Some(inst.into()), None)
            } else {
                CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("GtaviBenchFakeGame"), w!("fake game"), WS_POPUP,
                                0, 0, 0, 0, None, None, Some(inst.into()), None)
            };
            if let (true, Ok(h)) = (visible, hwnd.as_ref()) {
                let _ = ShowWindow(*h, SW_SHOWNOACTIVATE);
            }
            line(&format!("victory::play: title window created (hidden test window {})", if hwnd.is_ok() { "True" } else { "False" }));
            let mut msg = MSG::default();
            while !STOP.load(Ordering::SeqCst) && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        STOP.store(true, Ordering::SeqCst);
        let _ = worker.join();
        save_cache(cache);
        line("victory::play: the title ended");
        std::process::exit(0);
    }
}
