// SPDX-License-Identifier: GPL-3.0-or-later
//! Pin the rendered camera of the process we started, in its memory only (the file on disk is
//! never changed). Sites are found by address (a local camera map for one game build, rebased on
//! the title image's actual base) or by byte signature in the map's module, else the title image,
//! else every committed executable region (places cached per game and port build, see [`SigCache`]).
//! Original bytes are verified exactly before patching (a mismatch refuses
//! the pin); the process is suspended only for the writes; `restore` puts the originals back.

use std::path::Path;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Diagnostics::Debug::{FlushInstructionCache, ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32};
use windows::Win32::System::Memory::{VirtualProtectEx, VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SUSPEND_RESUME, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

use crate::util::{from_wide, OwnedHandle};

pub const MAP_SCHEMA: &str = "gtavi-bench/camera-map/1";
/// The fake game's camera marker, XOR-ed so the plain bytes are in no image (tests rebuild it).
pub const FAKE_MARKER_KEY: u8 = 0x5a;
pub const FAKE_MARKER_XORED: &[u8] = b"\x1d\x0e\x1b\x0c\x13\x77\x18\x1f\x14\x19\x12\x77\x1c\x1b\x11\x1f\x77\x19\x1b\x17";

// ------------------------------------------------------------------ signatures

/// A byte pattern with wildcards: "48 8B ?? 05" (`?` or `??` matches any byte).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature(pub Vec<Option<u8>>);

impl Signature {
    pub fn parse(text: &str) -> crate::Result<Signature> {
        let mut v = Vec::new();
        for tok in text.split_whitespace() {
            if tok == "?" || tok == "??" {
                v.push(None);
            } else {
                v.push(Some(u8::from_str_radix(tok, 16).map_err(|_| crate::Error(format!("bad signature byte {tok:?}")))?));
            }
        }
        if v.is_empty() || v.iter().all(|b| b.is_none()) {
            return Err("empty signature".into());
        }
        Ok(Signature(v))
    }

    pub fn exact(bytes: &[u8]) -> Signature {
        Signature(bytes.iter().map(|b| Some(*b)).collect())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn matches_at(&self, buf: &[u8], at: usize) -> bool {
        at + self.0.len() <= buf.len() && self.0.iter().enumerate().all(|(i, b)| b.map(|b| buf[at + i] == b).unwrap_or(true))
    }
}

/// Every offset in `buf` where `sig` matches.
pub fn find_signature(buf: &[u8], sig: &Signature) -> Vec<usize> {
    if sig.is_empty() || sig.len() > buf.len() {
        return vec![];
    }
    // anchor on the first concrete byte
    let (anchor_i, anchor) = sig.0.iter().enumerate().find_map(|(i, b)| b.map(|b| (i, b))).unwrap();
    let mut out = Vec::new();
    let last = buf.len() - sig.len();
    let mut i = anchor_i;
    while i <= last + anchor_i {
        match buf[i..=last + anchor_i].iter().position(|&b| b == anchor) {
            None => break,
            Some(p) => {
                let start = i + p - anchor_i;
                if sig.matches_at(buf, start) {
                    out.push(start);
                }
                i += p + 1;
            }
        }
    }
    out
}

/// Scan [start, start+len) for `sig` in `chunk`-byte windows that overlap by `sig.len() - 1`, so a
/// match across a window border is found. `read` returns the bytes only when the whole range was
/// read; a window that can't be read whole is scanned span by span over `spans(lo, hi)`, the
/// readable parts of the window (adjacent ones merged), so a match in a partly readable window is
/// neither missed nor, by its absence, makes another match look unique.
pub(crate) fn scan_chunked(start: u64, len: u64, sig: &Signature, max_hits: usize, chunk: u64,
                           read: &dyn Fn(u64, usize) -> Option<Vec<u8>>, spans: &dyn Fn(u64, u64) -> Vec<(u64, u64)>) -> Vec<u64> {
    let overlap = (sig.len() as u64).saturating_sub(1);
    let mut hits: Vec<u64> = Vec::new();
    let add = |base: u64, buf: &[u8], hits: &mut Vec<u64>| {
        for o in find_signature(buf, sig) {
            let a = base + o as u64;
            if !hits.contains(&a) {
                hits.push(a);
            }
        }
    };
    let end = start.saturating_add(len);
    let mut at = start;
    while at < end && hits.len() < max_hits {
        let n = (end - at).min(chunk + overlap);
        match read(at, n as usize) {
            Some(buf) if buf.len() == n as usize => add(at, &buf, &mut hits),
            _ => {
                for (lo, hi) in spans(at, at + n) {
                    let (lo, hi) = (lo.max(at), hi.min(at + n));
                    if hi > lo && hi - lo >= sig.len() as u64 {
                        if let Some(buf) = read(lo, (hi - lo) as usize).filter(|b| b.len() as u64 == hi - lo) {
                            add(lo, &buf, &mut hits);
                        }
                    }
                }
            }
        }
        at += chunk;
    }
    hits
}

// ------------------------------------------------------------------ process memory

#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    fn NtSuspendProcess(h: HANDLE) -> i32;
    fn NtResumeProcess(h: HANDLE) -> i32;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub base: u64,
    pub size: u64,
    pub protect: u32,
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Module {
    pub name: String,
    pub base: u64,
    pub size: u64,
}

/// Read/write another process's memory. Only ever opened on a process this tool started.
pub struct ProcessMemory {
    pub pid: u32,
    h: OwnedHandle,
}

unsafe impl Send for ProcessMemory {}
unsafe impl Sync for ProcessMemory {}

/// Resumes the process when dropped.
pub struct Suspended<'a>(&'a ProcessMemory);

impl Drop for Suspended<'_> {
    fn drop(&mut self) {
        unsafe {
            NtResumeProcess(self.0.h.0);
        }
    }
}

impl ProcessMemory {
    pub fn open(pid: u32) -> crate::Result<ProcessMemory> {
        let access = PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_QUERY_INFORMATION | PROCESS_SUSPEND_RESUME;
        let h = unsafe { OpenProcess(access, false, pid) }.map_err(|e| crate::Error(format!("OpenProcess({pid}) failed: {e}")))?;
        Ok(ProcessMemory { pid, h: OwnedHandle(h) })
    }

    pub fn read(&self, addr: u64, n: usize) -> crate::Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        let mut got = 0usize;
        unsafe { ReadProcessMemory(self.h.0, addr as *const _, buf.as_mut_ptr() as *mut _, n, Some(&mut got)) }
            .map_err(|e| crate::Error(format!("read {n} bytes at {addr:#x} failed: {e}")))?;
        if got != n {
            return Err(format!("read {n} bytes at {addr:#x}: got {got}").into());
        }
        Ok(buf)
    }

    /// Write; `code`: make the range writable for the write, restore its protection, flush the
    /// instruction cache.
    pub fn write(&self, addr: u64, data: &[u8], code: bool) -> crate::Result<()> {
        let mut old = PAGE_PROTECTION_FLAGS(0);
        unsafe {
            if code {
                VirtualProtectEx(self.h.0, addr as *const _, data.len(), PAGE_EXECUTE_READWRITE, &mut old)
                    .map_err(|e| crate::Error(format!("VirtualProtectEx {addr:#x} failed: {e}")))?;
            }
            let mut got = 0usize;
            let r = WriteProcessMemory(self.h.0, addr as *const _, data.as_ptr() as *const _, data.len(), Some(&mut got));
            if code {
                let mut tmp = PAGE_PROTECTION_FLAGS(0);
                let _ = VirtualProtectEx(self.h.0, addr as *const _, data.len(), old, &mut tmp);
                let _ = FlushInstructionCache(self.h.0, Some(addr as *const _), data.len());
            }
            r.map_err(|e| crate::Error(format!("write {} bytes at {addr:#x} failed: {e}", data.len())))?;
            if got != data.len() {
                return Err(format!("write at {addr:#x}: wrote {got} of {}", data.len()).into());
            }
        }
        Ok(())
    }

    /// Suspend every thread of the process until the guard drops.
    pub fn suspend(&self) -> crate::Result<Suspended<'_>> {
        let st = unsafe { NtSuspendProcess(self.h.0) };
        if st < 0 {
            return Err(format!("NtSuspendProcess failed: {st:#x}").into());
        }
        Ok(Suspended(self))
    }

    /// Committed regions (all, or executable ones only).
    pub fn regions(&self, executable_only: bool) -> Vec<Region> {
        let mut out = Vec::new();
        let mut addr: u64 = 0;
        loop {
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            let n = unsafe { VirtualQueryEx(self.h.0, Some(addr as *const _), &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
            if n == 0 {
                break;
            }
            let base = mbi.BaseAddress as u64;
            let size = mbi.RegionSize as u64;
            let prot = mbi.Protect.0;
            let exec = prot & 0xf0 != 0; // PAGE_EXECUTE*
            let guard_or_noaccess = prot & 0x100 != 0 || prot & 0x01 != 0 || prot == 0;
            if mbi.State == MEM_COMMIT && !guard_or_noaccess && (!executable_only || exec) {
                out.push(Region { base, size, protect: prot, executable: exec });
            }
            let next = base.saturating_add(size);
            if next <= addr {
                break;
            }
            addr = next;
        }
        out
    }

    /// Loaded modules (Toolhelp snapshot): name, base, size.
    pub fn modules(&self) -> Vec<Module> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, self.pid) else { return out };
            let snap = OwnedHandle(snap);
            let mut e = MODULEENTRY32W { dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
            let mut ok = Module32FirstW(snap.0, &mut e).is_ok();
            while ok {
                out.push(Module { name: from_wide(&e.szModule), base: e.modBaseAddr as u64, size: e.modBaseSize as u64 });
                ok = Module32NextW(snap.0, &mut e).is_ok();
            }
        }
        out
    }

    /// Scan [start, start+len) for `sig` in 1 MiB chunks with overlap. A chunk that can't be read
    /// whole is walked by region and its readable parts scanned; unreadable pages are skipped.
    pub fn scan_range(&self, start: u64, len: u64, sig: &Signature, max_hits: usize) -> Vec<u64> {
        scan_chunked(start, len, sig, max_hits, 1 << 20, &|a, n| self.read(a, n).ok(), &|lo, hi| self.readable_spans(lo, hi))
    }

    /// The end of the committed region holding `addr`, when there is one.
    pub fn region_end(&self, addr: u64) -> Option<u64> {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let n = unsafe { VirtualQueryEx(self.h.0, Some(addr as *const _), &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
        (n != 0 && mbi.State == MEM_COMMIT).then(|| (mbi.BaseAddress as u64).saturating_add(mbi.RegionSize as u64))
    }

    /// The readable parts of [lo, hi) (committed, not guard or no-access), adjacent regions merged.
    pub(crate) fn readable_spans(&self, lo: u64, hi: u64) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        let mut addr = lo;
        while addr < hi {
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            let n = unsafe { VirtualQueryEx(self.h.0, Some(addr as *const _), &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
            if n == 0 {
                break;
            }
            let next = (mbi.BaseAddress as u64).saturating_add(mbi.RegionSize as u64);
            let prot = mbi.Protect.0;
            let unreadable = prot & 0x100 != 0 || prot & 0x01 != 0 || prot == 0;
            if mbi.State == MEM_COMMIT && !unreadable {
                let (a, b) = (addr, next.min(hi));
                match out.last_mut() {
                    Some(last) if last.1 == a => last.1 = b,
                    _ => out.push((a, b)),
                }
            }
            if next <= addr {
                break;
            }
            addr = next;
        }
        out
    }

    /// Find `sig` in the named module (case-insensitive name), else in all committed executable regions.
    pub fn find(&self, sig: &Signature, module: Option<&str>, max_hits: usize) -> Vec<u64> {
        if let Some(m) = module {
            if let Some(md) = self.modules().into_iter().find(|x| x.name.eq_ignore_ascii_case(m)) {
                return self.scan_range(md.base, md.size, sig, max_hits);
            }
        }
        let mut hits = Vec::new();
        for r in self.regions(true) {
            hits.extend(self.scan_range(r.base, r.size, sig, max_hits - hits.len()));
            if hits.len() >= max_hits {
                break;
            }
        }
        hits
    }
}

// ------------------------------------------------------------------ camera map and pin

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapSite {
    pub name: String,
    /// Address at the preferred base (hex string), or absent when located by signature.
    #[serde(default)]
    pub va: Option<String>,
    /// Byte signature locating the site (wildcards allowed); `signature_offset` is added to the hit.
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub signature_offset: i64,
    pub original: String,
    pub patch: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapFrame {
    #[serde(default)]
    pub va: Option<String>,
    /// Frame located relative to the first site instead (bytes after the site's address).
    #[serde(default)]
    pub site_relative: Option<i64>,
    #[serde(default = "default_frame")]
    pub size: usize,
    /// Floats left out of the comparison; default the position's w (the title keeps sector words
    /// there), as in the Python tool.
    #[serde(default = "default_skip")]
    pub compare_skip: Vec<usize>,
    /// Float indices of the position and of the forward and up rows in the frame (a 4x4 of rows
    /// right, forward, up, position; for camera-hold.csv).
    #[serde(default = "default_position")]
    pub position_floats: [usize; 3],
    #[serde(default = "default_forward")]
    pub forward_floats: [usize; 3],
    #[serde(default = "default_up")]
    pub up_floats: [usize; 3],
}

fn default_frame() -> usize {
    64
}
fn default_skip() -> Vec<usize> {
    vec![15]
}
fn default_position() -> [usize; 3] {
    [12, 13, 14]
}
fn default_forward() -> [usize; 3] {
    [4, 5, 6]
}
fn default_up() -> [usize; 3] {
    [8, 9, 10]
}

/// camera-hold.csv's header (the Python tool writes the same columns).
pub const HOLD_HEADER: &str = "t,elapsed,x,y,z,fx,fy,fz,fov,clock_flag,clock_hms,max_abs_dev,identical,ux,uy,uz";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraMap {
    pub schema: String,
    #[serde(default)]
    pub game_build: String,
    #[serde(default)]
    pub preferred_base: Option<String>,
    /// Module to search for signatures (the title image); empty: executable regions.
    #[serde(default)]
    pub module: Option<String>,
    pub frame: MapFrame,
    /// The rendered field of view (f32), outside the frame; camera-hold.csv leaves it blank without.
    #[serde(default)]
    pub fov_va: Option<String>,
    pub sites: Vec<MapSite>,
    /// The title's time-of-day pause flag (one byte, set to `paused_value` to pause the clock)
    /// and its hours/minutes/seconds (three i32), at the image's preferred base like `va` sites.
    #[serde(default)]
    pub clock: Option<MapClock>,
    #[serde(default)]
    pub weather: Option<MapWeather>,
    /// The title's streaming focus (docs/DESIGN.md, "Streaming focus"): where the world is streamed
    /// and populated around. Absent: the title streams around the player only.
    #[serde(default)]
    pub focus: Option<MapFocus>,
    /// Camera state the pin locks or watches besides the frame (docs/DESIGN.md, "Camera state"):
    /// held values rewritten on drift, read-only watches that flag a shot or hold the timeline.
    #[serde(default)]
    pub state: Vec<MapState>,
    #[serde(default)]
    pub poses: std::collections::BTreeMap<String, String>,
    /// The title's profile settings written into the run's save copy before launch (dotted key
    /// path -> boolean or number; `bench_core::profset`). Absent: the bench's default set; `{}`:
    /// none.
    #[serde(default)]
    pub profile_settings: Option<serde_json::Map<String, serde_json::Value>>,
    /// Bench's own title press (docs/DESIGN.md, "Bench's own title press"): the title's pad field
    /// and the bits that are A, measured for this game build. Absent: the port's own channel only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_press: Option<crate::mempress::MapTitlePress>,
}

/// The streaming focus (a RAGE focus manager: GTA V's CFocusEntityMgr), located through the title's
/// own setter (the body of SET_FOCUS_POS_AND_VEL: a dword store of the "position" type, then the
/// position and velocity stores), found by its bytes: exactly one match, never a fixed address.
/// Each `*_rip` is [offset of the instruction's disp32 from the hit, offset of the instruction's end].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapFocus {
    pub signature: String,
    pub type_rip: [i64; 2],
    pub pos_rip: [i64; 2],
    pub vel_rip: [i64; 2],
    /// The type value meaning "a position set by script" (the setter's immediate).
    #[serde(default = "default_focus_type")]
    pub position_type: i32,
    /// Metres per sector word (x, y): world = frame position + sector words * this. The title's
    /// frame-to-world function applies (32, 32).
    #[serde(default = "default_sector_m")]
    pub sector_m: [f32; 2],
}

fn default_focus_type() -> i32 {
    2
}
fn default_sector_m() -> [f32; 2] {
    [32.0, 32.0]
}

/// The world position of a frame (rows right/forward/up, then position with the sector words in
/// its w): position + sector words * `sector_m`. None for a frame too short.
pub fn frame_world(frame: &[u8], position_floats: [usize; 3], sector_m: [f32; 2]) -> Option<[f32; 3]> {
    if frame.len() < 64 {
        return None;
    }
    let g = |i: usize| f32::from_le_bytes([frame[i * 4], frame[i * 4 + 1], frame[i * 4 + 2], frame[i * 4 + 3]]);
    let sx = i16::from_le_bytes([frame[60], frame[61]]) as f32;
    let sy = i16::from_le_bytes([frame[62], frame[63]]) as f32;
    Some([g(position_floats[0]) + sx * sector_m[0], g(position_floats[1]) + sy * sector_m[1], g(position_floats[2])])
}

/// The address a RIP-relative instruction inside `code` (read at `at`) refers to: `r` is [offset of
/// its disp32, offset of its end], both from `at`.
pub fn rip_target(code: &[u8], at: u64, r: [i64; 2]) -> crate::Result<u64> {
    let (d, e) = (r[0] as usize, r[1]);
    if r[0] < 0 || d + 4 > code.len() || e <= r[0] {
        return Err(format!("bad rip-relative field {r:?}").into());
    }
    let disp = i32::from_le_bytes([code[d], code[d + 1], code[d + 2], code[d + 3]]) as i64;
    Ok((at as i64 + e + disp) as u64)
}

/// Where a camera-state entry lives: a fixed address at the preferred base (`va`), a signature hit
/// (exactly one; plus `signature_offset`) followed through RIP-relative operands (`rips`: each
/// [disp32 offset, instruction end] from the current address, e.g. a call then a load), or an offset
/// into the frame; then `deref` pointer hops (read at every check: read a pointer, add the offset)
/// and `add`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MapLocator {
    #[serde(default)]
    pub va: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub signature_offset: i64,
    #[serde(default)]
    pub rips: Vec<[i64; 2]>,
    #[serde(default)]
    pub frame_offset: Option<i64>,
    #[serde(default)]
    pub deref: Vec<i64>,
    #[serde(default)]
    pub add: i64,
}

/// One camera-state entry. `mode` "hold": `value` is written when the camera is pinned (restored
/// with the pin unless `restore` is false) and rewritten whenever a check finds other bytes (each
/// rewrite raises `flag`). `mode` "watch": read only; raises `flag` while `flag_when` holds:
/// "equals" / "differs" (the bytes under `mask` against `value`) or "f32_above" (`threshold`).
/// A watch with `wait` holds the timeline before each measured segment until it no longer raises.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapState {
    pub name: String,
    pub at: MapLocator,
    pub size: usize,
    pub mode: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub mask: Option<String>,
    #[serde(default)]
    pub flag_when: Option<String>,
    #[serde(default)]
    pub threshold: Option<f32>,
    pub flag: String,
    /// "invalid" (default), "warn" or "info": what the flag does to a measured shot.
    #[serde(default = "default_severity")]
    pub severity: String,
    #[serde(default)]
    pub wait: bool,
    #[serde(default = "default_true")]
    pub restore: bool,
    /// The entry carries the camera's FOV (an f32 in degrees): a shot's `fov_deg` replaces its
    /// value for that shot (`CameraPin::set_fov`), the map's value applies to the others.
    #[serde(default)]
    pub fov: bool,
}

fn default_severity() -> String {
    "invalid".into()
}
fn default_true() -> bool {
    true
}

impl MapState {
    fn check(&self) -> Result<(), String> {
        let bytes = |h: &Option<String>| h.as_deref().map(parse_hex_bytes).transpose().map_err(|_| "bad hex".to_string());
        let (v, m) = (bytes(&self.value)?, bytes(&self.mask)?);
        if self.size == 0 || self.size > 256 {
            return Err("size must be 1..256".into());
        }
        if m.as_ref().is_some_and(|m| m.len() != self.size) || v.as_ref().is_some_and(|v| v.len() != self.size) {
            return Err("value and mask must have `size` bytes".into());
        }
        let l = &self.at;
        if [l.va.is_some(), l.signature.is_some(), l.frame_offset.is_some()].iter().filter(|x| **x).count() != 1 {
            return Err("`at` needs exactly one of va, signature, frame_offset".into());
        }
        let f = self.flag.as_bytes();
        if !(3..=64).contains(&f.len()) || !f[0].is_ascii_uppercase() || !f.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_') {
            return Err("flag must be 3-64 of A-Z, 0-9 and _, starting with a letter (the report's flag codes)".into());
        }
        if !["invalid", "warn", "info"].contains(&self.severity.as_str()) {
            return Err("severity must be invalid, warn or info".into());
        }
        if self.fov && (self.size != 4 || !(self.mode == "hold" || matches!(self.flag_when.as_deref(), Some("equals" | "differs")))) {
            return Err("an `fov` entry is 4 bytes (f32 degrees), a hold or an equals/differs watch".into());
        }
        match (self.mode.as_str(), self.flag_when.as_deref()) {
            ("hold", _) if v.is_none() => Err("a hold needs a value".into()),
            ("hold", _) => Ok(()),
            ("watch", Some("equals" | "differs")) if v.is_some() => Ok(()),
            ("watch", Some("f32_above")) if self.threshold.is_some() && self.size == 4 => Ok(()),
            ("watch", _) => Err("a watch needs flag_when equals/differs with a value, or f32_above with a threshold and size 4".into()),
            _ => Err("mode must be hold or watch".into()),
        }
    }
}

/// A camera-state entry resolved in the started process (`base`: the address before `deref`).
#[derive(Debug, Clone, PartialEq)]
pub struct StateEntry {
    pub m: MapState,
    pub base: u64,
    pub value: Option<Vec<u8>>,
    pub mask: Option<Vec<u8>>,
}

/// A state entry raising its flag at one check.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StateHit {
    pub name: String,
    pub flag: String,
    pub severity: String,
    pub detail: String,
    /// Not raised at the previous check (a hold's rewrite is always new).
    pub onset: bool,
    pub wait: bool,
}

/// `a` and `b` equal under `mask` (all bits when None).
fn masked_eq(a: &[u8], b: &[u8], mask: Option<&[u8]>) -> bool {
    a.len() == b.len() && a.iter().zip(b).enumerate().all(|(i, (x, y))| {
        let m = mask.map(|m| m[i]).unwrap_or(0xff);
        x & m == y & m
    })
}

/// A watch's verdict on the bytes read: Some(detail) when it raises its flag.
fn watch_hit(m: &MapState, value: Option<&[u8]>, mask: Option<&[u8]>, cur: &[u8]) -> Option<String> {
    match m.flag_when.as_deref() {
        Some("equals") => {
            let want = value?;
            masked_eq(cur, want, mask).then(|| format!("reads {}", hex(cur)))
        }
        Some("differs") => {
            let want = value?;
            (!masked_eq(cur, want, mask)).then(|| format!("reads {} (expected {} under mask)", hex(cur), hex(want)))
        }
        Some("f32_above") => {
            let (v, th) = (f32::from_le_bytes(cur.get(..4)?.try_into().ok()?), m.threshold?);
            (v > th).then(|| format!("{v} > {th}"))
        }
        _ => None,
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A resolved streaming focus in the started process.
#[derive(Debug, Clone, PartialEq)]
pub struct Focus {
    /// Where the setter's bytes matched (re-checked when a cached result is reused).
    pub setter: u64,
    pub type_addr: u64,
    pub pos_addr: u64,
    pub vel_addr: u64,
    pub position_type: i32,
    pub sector_m: [f32; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapClock {
    #[serde(default)]
    pub paused_flag_va: Option<String>,
    /// Hours, minutes, seconds: three little-endian i32, read for the report and written to set the time.
    #[serde(default)]
    pub hms_va: Option<String>,
    #[serde(default = "default_paused")]
    pub paused_value: u8,
    /// Further globals the title's own clock setter writes together with h/m/s (filled from static
    /// analysis per game build): each is written from the requested time with its `encoding`.
    #[serde(default)]
    pub set_fields: Vec<MapField>,
}

/// One field written when the time is set. `encoding`: `i32_hours`, `i32_minutes`, `i32_seconds`,
/// `i32_seconds_of_day`, `u32_ms_of_day`, `f32_hours` (h + m/60 + s/3600), or `bytes` (write `value`, hex).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapField {
    pub name: String,
    pub va: String,
    pub encoding: String,
    #[serde(default)]
    pub value: Option<String>,
    /// A pulse the title clears itself (e.g. its one-frame "clock was set" byte): written, saved and
    /// restored like the others, but not read back.
    #[serde(default)]
    pub optional: bool,
}

impl MapField {
    pub fn encode(&self, h: i32, m: i32, s: i32) -> crate::Result<Vec<u8>> {
        let sod = h * 3600 + m * 60 + s;
        Ok(match self.encoding.as_str() {
            "i32_hours" => h.to_le_bytes().to_vec(),
            "i32_minutes" => m.to_le_bytes().to_vec(),
            "i32_seconds" => s.to_le_bytes().to_vec(),
            "i32_seconds_of_day" => sod.to_le_bytes().to_vec(),
            "u32_ms_of_day" => ((sod as u32) * 1000).to_le_bytes().to_vec(),
            "f32_hours" => (h as f32 + m as f32 / 60.0 + s as f32 / 3600.0).to_le_bytes().to_vec(),
            "bytes" => parse_hex_bytes(self.value.as_deref().unwrap_or(""))?,
            e => return Err(format!("clock field {}: unknown encoding {e:?}", self.name).into()),
        })
    }
}

/// The weather globals and the bytes each named weather puts in them (per game build, from static
/// analysis). Setting writes every field of the named entry; the observed weather is the entry
/// whose bytes all match, else None.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapWeather {
    /// field name -> address (preferred base)
    pub fields: std::collections::BTreeMap<String, String>,
    /// weather name -> field name -> hex bytes
    pub values: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

/// The readback after setting the time or weather waits this long (several frames), so a value
/// the title rewrites on its next frame shows up as a mismatch. 1.0.26: 400 ms (was 1000): ten
/// frames at 25 fps; a later drift is still caught by each shot's end-of-window clock check
/// (CLOCK_NOT_HELD).
pub const READBACK_SETTLE_MS: u64 = 400;

/// "HH:MM" or "HH:MM:SS" -> (h, m, s), checked.
pub fn parse_time_of_day(t: &str) -> crate::Result<(i32, i32, i32)> {
    let p: Vec<&str> = t.trim().split(':').collect();
    let n = |i: usize| p.get(i).map(|x| x.parse::<i32>()).unwrap_or(Ok(0));
    let bad = || crate::Error(format!("time of day {t:?} must be HH:MM or HH:MM:SS"));
    if !(2..=3).contains(&p.len()) {
        return Err(bad());
    }
    let (h, m, s) = (n(0).map_err(|_| bad())?, n(1).map_err(|_| bad())?, n(2).map_err(|_| bad())?);
    if !(0..24).contains(&h) || !(0..60).contains(&m) || !(0..60).contains(&s) {
        return Err(bad());
    }
    Ok((h, m, s))
}

fn default_paused() -> u8 {
    1
}

pub fn parse_hex_u64(s: &str) -> crate::Result<u64> {
    u64::from_str_radix(s.trim().trim_start_matches("0x").trim_start_matches("0X"), 16).map_err(|_| crate::Error(format!("bad hex address {s:?}")))
}

pub fn parse_hex_bytes(s: &str) -> crate::Result<Vec<u8>> {
    hex::decode(s.replace(' ', "")).map_err(|_| crate::Error(format!("bad hex bytes {s:?}")))
}

impl CameraMap {
    pub fn load(path: &Path) -> crate::Result<CameraMap> {
        let m: CameraMap = serde_json::from_slice(&std::fs::read(path)?).map_err(|e| crate::Error(format!("camera map: {e}")))?;
        m.validate()?;
        Ok(m)
    }

    pub fn validate(&self) -> crate::Result<()> {
        let mut p = Vec::new();
        if self.schema != MAP_SCHEMA {
            p.push(format!("schema must be {MAP_SCHEMA}"));
        }
        if self.sites.is_empty() {
            p.push("no sites".into());
        }
        for s in &self.sites {
            match (parse_hex_bytes(&s.original), parse_hex_bytes(&s.patch)) {
                (Ok(a), Ok(b)) if a.len() == b.len() && !a.is_empty() => {}
                _ => p.push(format!("site {}: patch and original must be hex of the same length", s.name)),
            }
            if s.va.is_none() && s.signature.is_none() {
                p.push(format!("site {}: needs va or signature", s.name));
            }
        }
        if self.frame.va.is_none() && self.frame.site_relative.is_none() {
            p.push("frame needs va or site_relative".into());
        }
        if let Some(c) = &self.clock {
            for v in [&c.paused_flag_va, &c.hms_va].into_iter().flatten() {
                if parse_hex_u64(v).is_err() {
                    p.push(format!("clock: bad address {v:?}"));
                }
            }
            for f in &c.set_fields {
                if parse_hex_u64(&f.va).is_err() {
                    p.push(format!("clock field {}: bad address", f.name));
                }
                if let Err(e) = f.encode(0, 0, 0) {
                    p.push(e.0);
                }
            }
        }
        if let Some(w) = &self.weather {
            for (n, v) in &w.fields {
                if parse_hex_u64(v).is_err() {
                    p.push(format!("weather field {n}: bad address"));
                }
            }
            for (name, vals) in &w.values {
                for (f, hexv) in vals {
                    if !w.fields.contains_key(f) || parse_hex_bytes(hexv).map(|b| b.is_empty()).unwrap_or(true) {
                        p.push(format!("weather {name}: field {f} unknown or bad bytes"));
                    }
                }
            }
        }
        for st in &self.state {
            if let Err(e) = st.check() {
                p.push(format!("camera state {}: {e}", st.name));
            }
        }
        if let Some(t) = &self.title_press {
            if let Err(e) = t.check() {
                p.push(format!("title_press: {e}"));
            }
        }
        if p.is_empty() {
            Ok(())
        } else {
            Err(p.join("; ").into())
        }
    }
}

// ------------------------------------------------------------------ signature scans and their cache

/// Where the pin's signature scans look, the on-disk cache of their results, and what happened.
/// A map without `module` used to scan every committed executable region of the process: with a
/// layer that commits the guest's memory executable that is gigabytes per signature (58 s for the
/// pin in int1's run 20261204-093709). The title image (`image`, from the base the runner found)
/// is now searched first; the whole process only when the image does not hold the signature.
#[derive(Debug, Default)]
pub struct Scan {
    /// The map's `module` (a named module is searched alone, as before).
    pub module: Option<String>,
    /// The title image: base and size.
    pub image: Option<(u64, u64)>,
    /// Signature places from earlier runs of the same game and layer builds.
    pub cache: Option<SigCache>,
    pub report: ScanReport,
    /// Set (by the run's Stop) to end the lookups early: checked before each signature and between
    /// the regions of a whole-process scan; the resolve then fails and nothing is written.
    pub stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Scan {
    fn stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|s| s.load(std::sync::atomic::Ordering::SeqCst))
    }
}

/// What the pin's signature lookups did (the `camera-pin` event's `scan`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ScanReport {
    /// Signatures placed from the on-disk cache (their bytes checked in place).
    pub from_cache: u32,
    /// Cached places whose bytes no longer matched (scanned again).
    pub stale: u32,
    /// Signatures scanned for.
    pub scanned: u32,
    /// Of those, the ones not in the title image (all executable memory searched).
    pub whole_process: u32,
    /// Seconds spent scanning.
    pub scan_s: f64,
}

impl ScanReport {
    /// "used" (every signature from the cache), "partly", "missed" (a cache, nothing usable in
    /// it), or "off" (no cache: a build's hash unknown).
    pub fn cache_word(&self, had_cache: bool) -> &'static str {
        match (had_cache, self.from_cache, self.scanned) {
            (false, _, _) => "off",
            (true, 0, _) => "missed",
            (true, _, 0) => "used",
            _ => "partly",
        }
    }
}

/// The signature scans' results for one game build and one port build (both SHA-256), as
/// offsets from the title image's base: the image moves between runs, its bytes do not. A cached
/// place is used only after its bytes match the signature again in the running process (the
/// check a scan hit gets); otherwise the signature is scanned for and the entry replaced. Kept in
/// the tool's own folder (`<tool home>\cache\camera-scan\`), never in a port's or the owner's data.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SigCache {
    pub schema: String,
    pub key: String,
    /// The title image's size when the places were found (another size: nothing is reused).
    pub image_size: u64,
    /// Signature text -> its hits, as offsets from the image base.
    pub sigs: std::collections::BTreeMap<String, Vec<u64>>,
    #[serde(skip)]
    dirty: bool,
}

/// A cached signature's verdict.
#[derive(Debug, Clone, PartialEq)]
pub enum CacheLookup {
    /// Verified in place: the absolute addresses.
    Hit(Vec<u64>),
    /// Not cached (or cached for another image size).
    Miss,
    /// Cached, but the bytes there no longer match: dropped.
    Stale,
}

impl SigCache {
    pub const SCHEMA: &'static str = "gtavi-bench/camera-scan-cache/1";

    /// The cache key of a game build and a port build; None when either hash is unknown.
    pub fn key(game_sha256: &str, layer_sha256: &str) -> Option<String> {
        let (g, l) = (game_sha256.trim().to_ascii_lowercase(), layer_sha256.trim().to_ascii_lowercase());
        (!g.is_empty() && !l.is_empty()).then(|| format!("game={g};layer={l}"))
    }

    pub fn file(dir: &Path, key: &str) -> std::path::PathBuf {
        dir.join(format!("camera-scan-{}.json", &crate::clues::sha256_hex(key.as_bytes())[..16]))
    }

    /// The cache for `key` in `dir`; empty when there is none or it is unreadable or for another key.
    pub fn load(dir: &Path, key: &str) -> SigCache {
        let fresh = SigCache { schema: Self::SCHEMA.into(), key: key.into(), ..Default::default() };
        let Ok(text) = std::fs::read_to_string(Self::file(dir, key)) else { return fresh };
        match serde_json::from_str::<SigCache>(&text) {
            Ok(c) if c.schema == Self::SCHEMA && c.key == key => c,
            _ => fresh,
        }
    }

    /// Writes the cache when it changed (a temporary file, then renamed over the old one).
    pub fn save(&mut self, dir: &Path) -> crate::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        std::fs::create_dir_all(dir).map_err(|e| crate::Error(format!("cannot create {}: {e}", dir.display())))?;
        let path = Self::file(dir, &self.key);
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|e| crate::Error(e.to_string()))?;
        std::fs::write(&tmp, text).map_err(|e| crate::Error(format!("cannot write {}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, &path).map_err(|e| crate::Error(format!("cannot replace {}: {e}", path.display())))?;
        self.dirty = false;
        Ok(())
    }

    /// The cached places of `text` in the image at `image` (base, size), checked against `sig`
    /// with `read`. A place that no longer matches drops the entry.
    pub fn lookup(&mut self, text: &str, sig: &Signature, image: (u64, u64), read: &dyn Fn(u64, usize) -> Option<Vec<u8>>) -> CacheLookup {
        if self.image_size != image.1 {
            return CacheLookup::Miss;
        }
        let Some(offs) = self.sigs.get(text) else { return CacheLookup::Miss };
        let hits: Vec<u64> = offs.iter().map(|o| image.0.wrapping_add(*o)).collect();
        let ok = !hits.is_empty() && offs.iter().all(|o| o.saturating_add(sig.len() as u64) <= image.1)
            && hits.iter().all(|a| read(*a, sig.len()).is_some_and(|b| sig.matches_at(&b, 0)));
        if ok {
            return CacheLookup::Hit(hits);
        }
        self.sigs.remove(text);
        self.dirty = true;
        CacheLookup::Stale
    }

    /// Remembers a scan's hits when every one lies inside the image (else nothing is kept: a place
    /// outside it has no fixed offset).
    pub fn record(&mut self, text: &str, hits: &[u64], image: (u64, u64)) {
        if hits.is_empty() || !hits.iter().all(|a| *a >= image.0 && *a < image.0.saturating_add(image.1)) {
            return;
        }
        if self.image_size != image.1 {
            self.sigs.clear();
            self.image_size = image.1;
        }
        let offs: Vec<u64> = hits.iter().map(|a| a - image.0).collect();
        if self.sigs.get(text) != Some(&offs) {
            self.sigs.insert(text.to_string(), offs);
            self.dirty = true;
        }
    }
}

/// The size of the image at `base`: the loaded module starting there, else its PE header's SizeOfImage.
pub fn image_extent(mem: &ProcessMemory, base: u64) -> Option<u64> {
    if let Some(m) = mem.modules().into_iter().find(|m| m.base == base && m.size > 0) {
        return Some(m.size);
    }
    pe64_size_of_image(&mem.read(base, 0x400).ok()?)
}

/// SizeOfImage of a 64-bit PE header.
pub fn pe64_size_of_image(hdr: &[u8]) -> Option<u64> {
    if !is_pe64_header(hdr) {
        return None;
    }
    let lfanew = u32::from_le_bytes([hdr[0x3c], hdr[0x3d], hdr[0x3e], hdr[0x3f]]) as usize;
    let at = lfanew + 24 + 56;
    let b = hdr.get(at..at + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64).filter(|n| *n > 0)
}

/// `mem.find` for a map signature. In order: the on-disk cache (checked in place), the hits
/// remembered in this process (a map often names one signature for several entries: the
/// camera-motion stores, the letterbox block; reused while the signature still matches there),
/// then a scan: the named module, else the title image, else (not in the image) every committed
/// executable region.
fn find_cached(mem: &ProcessMemory, text: &str, scan: &mut Scan) -> crate::Result<Vec<u64>> {
    static CACHE: std::sync::Mutex<Vec<(u32, String, Vec<u64>)>> = std::sync::Mutex::new(Vec::new());
    let sig = Signature::parse(text)?;
    let remember = |hits: &Vec<u64>| {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        c.retain(|x| x.0 == mem.pid && x.1 != text);
        c.push((mem.pid, text.to_string(), hits.clone()));
    };
    let read = |a: u64, n: usize| mem.read(a, n).ok();
    if let (Some(c), Some(img)) = (scan.cache.as_mut(), scan.image) {
        match c.lookup(text, &sig, img, &read) {
            CacheLookup::Hit(h) => {
                scan.report.from_cache += 1;
                remember(&h);
                return Ok(h);
            }
            CacheLookup::Stale => scan.report.stale += 1,
            CacheLookup::Miss => {}
        }
    }
    let hit = CACHE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|c| c.0 == mem.pid && c.1 == text).map(|c| c.2.clone());
    if let Some(h) = hit {
        if !h.is_empty() && h.iter().all(|a| read(*a, sig.len()).is_some_and(|b| sig.matches_at(&b, 0))) {
            return Ok(h);
        }
    }
    let cancelled = || crate::Error("the camera setup was cancelled".into());
    if scan.stopped() {
        return Err(cancelled());
    }
    let t = std::time::Instant::now();
    let mut hits = vec![];
    if let (None, Some((b, n))) = (scan.module.as_deref(), scan.image) {
        hits = mem.scan_range(b, n, &sig, 4);
    }
    if hits.is_empty() {
        if scan.module.is_none() {
            scan.report.whole_process += 1;
        }
        if scan.module.is_none() && scan.stop.is_some() {
            // the whole process, region by region, so Stop ends it between regions
            for r in mem.regions(true) {
                if scan.stopped() {
                    scan.report.scan_s += t.elapsed().as_secs_f64();
                    return Err(cancelled());
                }
                hits.extend(mem.scan_range(r.base, r.size, &sig, 4 - hits.len()));
                if hits.len() >= 4 {
                    break;
                }
            }
        } else {
            hits = mem.find(&sig, scan.module.as_deref(), 4);
        }
    }
    scan.report.scanned += 1;
    scan.report.scan_s += t.elapsed().as_secs_f64();
    if let (Some(c), Some(img)) = (scan.cache.as_mut(), scan.image) {
        c.record(text, &hits, img);
    }
    remember(&hits);
    Ok(hits)
}

/// A resolved site in the running process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Site {
    pub name: String,
    pub addr: u64,
    pub original: Vec<u8>,
    pub patch: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SiteState {
    Original,
    Patched,
    Unknown,
}

pub struct CameraPin {
    pub mem: ProcessMemory,
    pub sites: Vec<Site>,
    pub frame_addr: u64,
    pub frame_size: usize,
    pub compare_skip: Vec<usize>,
    pub reference: Option<Vec<u8>>,
    pub position_floats: [usize; 3],
    pub forward_floats: [usize; 3],
    pub up_floats: [usize; 3],
    pub fov_addr: Option<u64>,
    /// The clock pause flag and hours/minutes/seconds, when the map has them.
    pub clock_flag_addr: Option<u64>,
    pub clock_hms_addr: Option<u64>,
    pub clock_paused_value: u8,
    /// The flag's byte before [`CameraPin::pause_clock`]; `Some` while the clock is held.
    pub clock_before: Option<u8>,
    /// Extra clock fields (resolved address, field), and the weather fields (name, address).
    pub clock_fields: Vec<(u64, MapField)>,
    pub weather_fields: Vec<(String, u64)>,
    pub weather_values: std::collections::BTreeMap<String, std::collections::BTreeMap<String, Vec<u8>>>,
    /// The title's streaming focus, when the map has it and it was found; else why not.
    pub focus: Option<Focus>,
    pub focus_error: Option<String>,
    /// Camera-state entries found, and why the others were not (never stops the pin).
    pub state: Vec<StateEntry>,
    pub state_errors: Vec<String>,
    /// Which entries raised their flag at the previous check.
    state_raised: std::sync::Mutex<Vec<bool>>,
    /// The shot's own FOV (f32 bytes) replacing the value of the entries marked `fov`; None: the map's.
    fov_override: std::sync::Mutex<Option<Vec<u8>>>,
    /// Bytes overwritten by `set_time_of_day` / `set_weather` / `set_focus` (address, original),
    /// restored first, in reverse order.
    saved: Vec<(u64, Vec<u8>)>,
    /// Sites are patched: [`Drop`] restores them (and the clock) if `restore` was never reached.
    pinned: bool,
}

/// Why the clock could not be paused (the report's `CLOCK_NOT_PINNED` reason).
pub fn clock_unavailable_reason(map: Option<&CameraMap>, profile_has_clock_pin: bool, camera_pinned: bool) -> Option<String> {
    if !profile_has_clock_pin {
        return Some("the port profile has no clock pin".into());
    }
    let Some(m) = map else { return Some("no camera map is configured ([camera] map), and the clock flag is in it".into()) };
    if m.clock.as_ref().and_then(|c| c.paused_flag_va.as_ref()).is_none() {
        return Some(format!("the camera map for {} has no clock section (clock.paused_flag_va)", if m.game_build.is_empty() { "this build" } else { &m.game_build }));
    }
    if !camera_pinned {
        return Some("the camera was not pinned, so the clock was not either".into());
    }
    None
}

/// How the title image's base was found in the started process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageLocation {
    pub base: u64,
    /// "module <name>" (Toolhelp) or "pe-header" (a committed region starting with a PE header)
    pub how: String,
    /// Distinct candidate bases whose bytes were compared (defect 28: was `candidates`)
    pub examined: usize,
    /// Candidates holding every site's original bytes (1 when a base is returned)
    pub matches: usize,
}

/// The map's address sites as (offset from the image base, original bytes): what a candidate base
/// must hold to be the title image. Signature sites are not used here.
pub fn site_probes(map: &CameraMap) -> crate::Result<Vec<(u64, Vec<u8>)>> {
    let pref = map.preferred_base.as_deref().map(parse_hex_u64).transpose()?
        .ok_or_else(|| crate::Error("the camera map has no preferred_base: the title image cannot be located by address".into()))?;
    let mut out = vec![];
    for s in &map.sites {
        if let Some(va) = &s.va {
            out.push((parse_hex_u64(va)?.wrapping_sub(pref), parse_hex_bytes(&s.original)?));
        }
    }
    if out.is_empty() {
        return Err("the camera map has no address sites to locate the title image with".into());
    }
    Ok(out)
}

/// Pick the title image among candidate bases (in order) by the map's own original bytes: every
/// address site must hold its original bytes at `base + offset`. Port-independent: no log line,
/// module name or layer switch is needed. Several distinct matches are refused (ambiguous).
pub fn pick_image_base(candidates: &[(u64, String)], probes: &[(u64, Vec<u8>)], read: &dyn Fn(u64, usize) -> Option<Vec<u8>>)
    -> crate::Result<ImageLocation> {
    let mut seen = std::collections::BTreeSet::new();
    let mut hits: Vec<(u64, String)> = vec![];
    for (base, how) in candidates {
        if !seen.insert(*base) {
            continue;
        }
        if probes.iter().all(|(off, orig)| read(base.wrapping_add(*off), orig.len()).as_deref() == Some(orig.as_slice())) {
            hits.push((*base, how.clone()));
        }
    }
    match hits.as_slice() {
        [(base, how)] => Ok(ImageLocation { base: *base, how: how.clone(), examined: seen.len(), matches: 1 }),
        [] => Err(format!("no mapped image holds the camera map's original bytes ({} examined): wrong game build, the port changed                            those bytes, or the title is not mapped yet", seen.len()).into()),
        many => Err(format!("{} mapped images hold the camera map's original bytes: ambiguous; not patching", many.len()).into()),
    }
}

/// True when `hdr` (the first bytes of a region) starts a 64-bit PE image.
pub fn is_pe64_header(hdr: &[u8]) -> bool {
    if hdr.len() < 0x40 || &hdr[0..2] != b"MZ" {
        return false;
    }
    let lfanew = u32::from_le_bytes([hdr[0x3c], hdr[0x3d], hdr[0x3e], hdr[0x3f]]) as usize;
    lfanew + 26 <= hdr.len() && &hdr[lfanew..lfanew + 4] == b"PE\0\0" && hdr[lfanew + 24..lfanew + 26] == [0x0b, 0x02]
}

/// Find the title image in the process we started, whatever the port: its loaded modules first
/// (names with "-image-" before the rest: every VIctory-family layer and Leonida map the title as
/// `<prefix>-image-<hash>.dll`), then every committed region that starts with a 64-bit PE header.
/// The base is the candidate holding the map's original bytes at every address site.
pub fn locate_title_image(map: &CameraMap, pid: u32) -> crate::Result<ImageLocation> {
    let probes = site_probes(map)?;
    let mem = ProcessMemory::open(pid)?;
    let mut mods = mem.modules();
    mods.sort_by_key(|m| !m.name.to_ascii_lowercase().contains("-image-"));
    let mut cands: Vec<(u64, String)> = mods.iter().map(|m| (m.base, format!("module {}", m.name))).collect();
    let read = |a: u64, n: usize| mem.read(a, n).ok();
    if let Ok(loc) = pick_image_base(&cands, &probes, &read) {
        return Ok(loc);
    }
    for r in mem.regions(false) {
        if r.base & 0xffff == 0 && read(r.base, 0x400).is_some_and(|h| is_pe64_header(&h)) {
            cands.push((r.base, "pe-header".into()));
        }
    }
    pick_image_base(&cands, &probes, &read)
}

/// The `va` rebase of [`CameraPin::resolve`] as a function (camera-state entries use it too).
fn rebase_state(base: Option<u64>, pref: u64) -> impl Fn(u64) -> crate::Result<u64> {
    move |va: u64| -> crate::Result<u64> {
        let b = base.ok_or_else(|| crate::Error("the image base is unknown: address entries cannot be placed".into()))?;
        Ok(b.wrapping_add(va.wrapping_sub(pref)))
    }
}

impl CameraPin {
    /// Resolve the map against the started process. `base`: the title image's actual base (from the
    /// layer log) for address sites; signature sites must match exactly once.
    pub fn resolve(map: &CameraMap, pid: u32, base: Option<u64>) -> crate::Result<CameraPin> {
        Self::resolve_with(map, pid, base, &mut Scan::default())
    }

    /// [`CameraPin::resolve`] with the signature scans' scope and cache in `scan` (its `module` is
    /// the map's; its `image`, when not given, is the image at `base`). `scan.report` says what the
    /// lookups did; `scan.cache` comes back with the places found (save it).
    pub fn resolve_with(map: &CameraMap, pid: u32, base: Option<u64>, scan: &mut Scan) -> crate::Result<CameraPin> {
        map.validate()?;
        let mem = ProcessMemory::open(pid)?;
        scan.module = map.module.clone();
        if scan.image.is_none() {
            scan.image = base.and_then(|b| image_extent(&mem, b).map(|n| (b, n)));
        }
        let pref = map.preferred_base.as_deref().map(parse_hex_u64).transpose()?.unwrap_or(0);
        let rebase = |va: u64| -> crate::Result<u64> {
            let b = base.ok_or_else(|| crate::Error("the image base is unknown: address sites cannot be placed".into()))?;
            Ok(b.wrapping_add(va.wrapping_sub(pref)))
        };
        let mut sites = Vec::new();
        for s in &map.sites {
            let addr = if let Some(sig) = &s.signature {
                let hits = find_cached(&mem, sig, scan)?;
                match hits.as_slice() {
                    [one] => one.wrapping_add(s.signature_offset as u64),
                    [] => return Err(format!("site {}: signature not found: wrong game build or map; not patching", s.name).into()),
                    _ => return Err(format!("site {}: signature found {} times: ambiguous; not patching", s.name, hits.len()).into()),
                }
            } else {
                rebase(parse_hex_u64(s.va.as_deref().unwrap_or("0"))?)?
            };
            sites.push(Site { name: s.name.clone(), addr, original: parse_hex_bytes(&s.original)?, patch: parse_hex_bytes(&s.patch)? });
        }
        let frame_addr = match (&map.frame.va, map.frame.site_relative) {
            (Some(va), _) => rebase(parse_hex_u64(va)?)?,
            (None, Some(off)) => sites[0].addr.wrapping_add(off as u64),
            _ => unreachable!(),
        };
        let clock_addr = |v: &Option<String>| -> crate::Result<Option<u64>> {
            v.as_deref().map(|s| rebase(parse_hex_u64(s)?)).transpose()
        };
        let (clock_flag_addr, clock_hms_addr, clock_paused_value) = match &map.clock {
            Some(c) => (clock_addr(&c.paused_flag_va)?, clock_addr(&c.hms_va)?, c.paused_value),
            None => (None, None, 1),
        };
        let mut clock_fields = vec![];
        for f in map.clock.as_ref().map(|c| c.set_fields.clone()).unwrap_or_default() {
            clock_fields.push((rebase(parse_hex_u64(&f.va)?)?, f));
        }
        let mut weather_fields = vec![];
        let mut weather_values = std::collections::BTreeMap::new();
        if let Some(w) = &map.weather {
            for (n, v) in &w.fields {
                weather_fields.push((n.clone(), rebase(parse_hex_u64(v)?)?));
            }
            for (name, vals) in &w.values {
                let mut m = std::collections::BTreeMap::new();
                for (f, hexv) in vals {
                    m.insert(f.clone(), parse_hex_bytes(hexv)?);
                }
                weather_values.insert(name.clone(), m);
            }
        }
        let fov_addr = clock_addr(&map.fov_va)?;
        // a focus that cannot be found never stops the pin: the run streams around the player
        let (focus, focus_error) = match &map.focus {
            Some(f) => match Self::resolve_focus(&mem, f, scan) {
                Ok(x) => (Some(x), None),
                Err(e) => (None, Some(e.to_string())),
            },
            None => (None, Some("the camera map has no focus section".into())),
        };
        Ok(CameraPin { mem, sites, frame_addr, frame_size: map.frame.size, compare_skip: map.frame.compare_skip.clone(), reference: None,
            position_floats: map.frame.position_floats, forward_floats: map.frame.forward_floats, up_floats: map.frame.up_floats, fov_addr,
            clock_flag_addr, clock_hms_addr, clock_paused_value, clock_before: None, clock_fields, weather_fields, weather_values,
            focus, focus_error, state: vec![], state_errors: vec![], state_raised: Default::default(), fov_override: Default::default(), saved: vec![], pinned: false }
            .with_state(map, scan, &rebase_state(base, pref)))
    }

    /// A second handle on the same resolved pin for another thread (the path player): its own
    /// process handle, the same addresses, no camera state and nothing to restore (dropping it
    /// writes nothing). Resolving the map again after pinning would not do: a signature that
    /// covers a patched site no longer matches.
    pub fn player_handle(&self) -> crate::Result<CameraPin> {
        Ok(CameraPin { mem: ProcessMemory::open(self.mem.pid)?, sites: self.sites.clone(), frame_addr: self.frame_addr,
            frame_size: self.frame_size, compare_skip: self.compare_skip.clone(), reference: self.reference.clone(),
            position_floats: self.position_floats, forward_floats: self.forward_floats, up_floats: self.up_floats, fov_addr: self.fov_addr,
            clock_flag_addr: self.clock_flag_addr, clock_hms_addr: self.clock_hms_addr, clock_paused_value: self.clock_paused_value,
            clock_before: None, clock_fields: self.clock_fields.clone(), weather_fields: self.weather_fields.clone(),
            weather_values: self.weather_values.clone(), focus: self.focus.clone(), focus_error: self.focus_error.clone(),
            state: vec![], state_errors: vec![], state_raised: Default::default(), fov_override: Default::default(), saved: vec![], pinned: false })
    }

    /// Resolve the map's camera-state entries (an entry not found is skipped with its reason).
    fn with_state(mut self, map: &CameraMap, scan: &mut Scan, rebase: &dyn Fn(u64) -> crate::Result<u64>) -> CameraPin {
        for m in &map.state {
            match self.resolve_state(m, scan, rebase) {
                Ok(e) => self.state.push(e),
                Err(e) => self.state_errors.push(format!("{}: {e}", m.name)),
            }
        }
        self.state_raised = std::sync::Mutex::new(vec![false; self.state.len()]);
        self
    }

    fn resolve_state(&self, m: &MapState, scan: &mut Scan, rebase: &dyn Fn(u64) -> crate::Result<u64>) -> crate::Result<StateEntry> {
        m.check().map_err(crate::Error)?;
        let l = &m.at;
        let mut addr = if let Some(off) = l.frame_offset {
            self.frame_addr.wrapping_add(off as u64)
        } else if let Some(va) = &l.va {
            rebase(parse_hex_u64(va)?)?
        } else {
            let hits = find_cached(&self.mem, l.signature.as_deref().unwrap_or(""), scan)?;
            match hits.as_slice() {
                [one] => one.wrapping_add(l.signature_offset as u64),
                [] => return Err("signature not found: wrong game build or map".into()),
                _ => return Err(format!("signature found {} times: ambiguous", hits.len()).into()),
            }
        };
        for r in &l.rips {
            let code = self.mem.read(addr, (r[1].max(0) as usize).max(8))?;
            addr = rip_target(&code, addr, *r)?;
        }
        let bytes = |h: &Option<String>| h.as_deref().map(parse_hex_bytes).transpose();
        Ok(StateEntry { m: m.clone(), base: addr, value: bytes(&m.value)?, mask: bytes(&m.mask)? })
    }

    /// The entry's address now (its pointer hops read from the process).
    pub fn state_addr(&self, e: &StateEntry) -> crate::Result<u64> {
        let mut a = e.base;
        for off in &e.m.at.deref {
            let p = self.mem.read(a, 8)?;
            let ptr = u64::from_le_bytes(p.try_into().unwrap());
            if ptr == 0 {
                return Err(format!("{}: null pointer", e.m.name).into());
            }
            a = ptr.wrapping_add(*off as u64);
        }
        Ok(a.wrapping_add(e.m.at.add as u64))
    }

    /// The entry's value now: the shot's FOV for an `fov` entry while one is set, else the map's.
    fn entry_value(&self, e: &StateEntry) -> Option<Vec<u8>> {
        let o = self.fov_override.lock().unwrap_or_else(|e| e.into_inner());
        match (&*o, e.m.fov) {
            (Some(v), true) => Some(v.clone()),
            _ => e.value.clone(),
        }
    }

    /// The held entries' bytes for the bytes now at `cur` (unmasked bits kept).
    fn held_bytes(value: Option<&[u8]>, mask: Option<&[u8]>, cur: &[u8]) -> Vec<u8> {
        let v = value.unwrap_or(cur);
        cur.iter().zip(v).enumerate().map(|(i, (c, v))| {
            let m = mask.map(|m| m[i]).unwrap_or(0xff);
            (c & !m) | (v & m)
        }).collect()
    }

    /// Use a shot's own FOV (degrees) for the entries marked `fov`, or the map's again with None.
    /// Held entries are written at once (their original was saved at the pin, so the restore is
    /// unchanged). Returns how many entries carry it; an error when `deg` is set and the map has
    /// no `fov` entry, or a write fails.
    pub fn set_fov(&self, deg: Option<f32>) -> Result<usize, String> {
        let entries: Vec<&StateEntry> = self.state.iter().filter(|e| e.m.fov).collect();
        if deg.is_some() && entries.is_empty() {
            return Err("the camera map has no FOV entry (a state entry with `fov: true`)".into());
        }
        if let Some(d) = deg {
            if !(d.is_finite() && d > 1.0 && d < 170.0) {
                return Err(format!("FOV {d} is outside 1..170 degrees"));
            }
        }
        *self.fov_override.lock().unwrap_or_else(|e| e.into_inner()) = deg.map(|d| d.to_le_bytes().to_vec());
        for e in entries.iter().filter(|e| e.m.mode == "hold") {
            let a = self.state_addr(e).map_err(|err| format!("{}: {err}", e.m.name))?;
            let cur = self.mem.read(a, e.m.size).map_err(|err| format!("{}: {err}", e.m.name))?;
            let want = Self::held_bytes(self.entry_value(e).as_deref(), e.mask.as_deref(), &cur);
            if want != cur {
                self.mem.write(a, &want, false).map_err(|err| format!("{}: {err}", e.m.name))?;
            }
        }
        Ok(entries.len())
    }

    /// Write the held entries (remembering the originals of those restored with the pin).
    /// Returns the entries that could not be written, with the reason.
    pub fn apply_state(&mut self) -> Vec<String> {
        let mut bad = vec![];
        let entries = self.state.clone();
        for e in entries.iter().filter(|e| e.m.mode == "hold") {
            let r = (|| -> crate::Result<()> {
                let a = self.state_addr(e)?;
                let cur = self.mem.read(a, e.m.size)?;
                let want = Self::held_bytes(self.entry_value(e).as_deref(), e.mask.as_deref(), &cur);
                if e.m.restore {
                    Self::write_saved(&self.mem, &mut self.saved, a, &want)
                } else {
                    self.mem.write(a, &want, false)
                }
            })();
            if let Err(err) = r {
                bad.push(format!("{}: {err}", e.m.name));
            }
        }
        bad
    }

    /// One check of every camera-state entry (every 250 ms during the path): held entries found
    /// changed are rewritten, watches evaluated. Returns the entries raising their flag now.
    pub fn check_state(&self) -> Vec<StateHit> {
        let mut raised = self.state_raised.lock().unwrap_or_else(|e| e.into_inner());
        let mut hits = vec![];
        for (i, e) in self.state.iter().enumerate() {
            let read = self.state_addr(e).and_then(|a| Ok((a, self.mem.read(a, e.m.size)?)));
            let detail = match (&read, e.m.mode.as_str()) {
                (Err(err), _) => Some((format!("unreadable: {err}"), false)),
                (Ok((a, cur)), "hold") => {
                    let want = Self::held_bytes(self.entry_value(e).as_deref(), e.mask.as_deref(), cur);
                    (want != *cur).then(|| {
                        let _ = self.mem.write(*a, &want, false);
                        (format!("changed to {} by the title; rewritten to {}", hex(cur), hex(&want)), true)
                    })
                }
                (Ok((_, cur)), _) => watch_hit(&e.m, self.entry_value(e).as_deref(), e.mask.as_deref(), cur).map(|d| (d, false)),
            };
            let was = raised.get(i).copied().unwrap_or(false);
            if let Some((detail, rewrite)) = detail {
                hits.push(StateHit { name: e.m.name.clone(), flag: e.m.flag.clone(), severity: if e.m.flag.starts_with("IDLE_CAMERA") { "info".into() } else { e.m.severity.clone() }, detail,
                    onset: rewrite || !was, wait: e.m.wait });
                if let Some(r) = raised.get_mut(i) {
                    *r = true;
                }
            } else if let Some(r) = raised.get_mut(i) {
                *r = false;
            }
        }
        hits
    }

    /// Find the focus setter by its bytes (exactly one match) and read its three RIP-relative stores.
    pub fn resolve_focus(mem: &ProcessMemory, f: &MapFocus, scan: &mut Scan) -> crate::Result<Focus> {
        // one scan per process and map entry (the run thread and the path player both resolve)
        static CACHE: std::sync::Mutex<Vec<(u32, MapFocus, Focus)>> = std::sync::Mutex::new(Vec::new());
        let cached = CACHE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|c| c.0 == mem.pid && c.1 == *f).map(|c| c.2.clone());
        if let Some(hit) = cached {
            let sig = Signature::parse(&f.signature)?;
            if mem.read(hit.setter, sig.len()).map(|b| sig.matches_at(&b, 0)).unwrap_or(false) {
                return Ok(hit);
            }
        }
        let focus = Self::scan_focus(mem, f, scan)?;
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        c.retain(|x| x.0 != mem.pid);
        c.push((mem.pid, f.clone(), focus.clone()));
        Ok(focus)
    }

    fn scan_focus(mem: &ProcessMemory, f: &MapFocus, scan: &mut Scan) -> crate::Result<Focus> {
        let sig = Signature::parse(&f.signature)?;
        let hits = find_cached(mem, &f.signature, scan)?;
        let at = match hits.as_slice() {
            [one] => *one,
            [] => return Err("focus: the setter's signature was not found: wrong game build or map".into()),
            _ => return Err(format!("focus: the setter's signature was found {} times: ambiguous", hits.len()).into()),
        };
        let code = mem.read(at, sig.len())?;
        let target = |r: [i64; 2]| -> crate::Result<u64> { rip_target(&code, at, r) };
        let focus = Focus { setter: at, type_addr: target(f.type_rip)?, pos_addr: target(f.pos_rip)?, vel_addr: target(f.vel_rip)?,
            position_type: f.position_type, sector_m: f.sector_m };
        if focus.vel_addr != focus.pos_addr + 16 {
            return Err("focus: the velocity does not follow the position: wrong map".into());
        }
        Ok(focus)
    }

    /// The world position the focus should take for a frame (see [`frame_world`]).
    pub fn focus_world(&self, frame: &[u8]) -> Option<[f32; 3]> {
        frame_world(frame, self.position_floats, self.focus.as_ref()?.sector_m)
    }

    /// (position and velocity, 32 bytes; the type, 4 bytes)
    fn focus_bytes(f: &Focus, world: [f32; 3], vel: [f32; 3]) -> (Vec<u8>, Vec<u8>) {
        let mut pv = Vec::with_capacity(32);
        for v in [world[0], world[1], world[2], 0.0, vel[0], vel[1], vel[2], 0.0] {
            pv.extend_from_slice(&v.to_le_bytes());
        }
        (pv, f.position_type.to_le_bytes().to_vec())
    }

    /// Point the title's streaming focus at `world` (the state the title's SET_FOCUS_POS_AND_VEL
    /// leaves: position, zero velocity, then the type), remembering the original bytes for
    /// [`CameraPin::restore`], which puts the type back first (the title focuses on the player again).
    pub fn set_focus(&mut self, world: [f32; 3]) -> crate::Result<()> {
        let f = self.focus.clone().ok_or_else(|| crate::Error("the camera map has no focus section".into()))?;
        let (pv, ty) = Self::focus_bytes(&f, world, [0.0; 3]);
        Self::write_saved(&self.mem, &mut self.saved, f.pos_addr, &pv)?;
        Self::write_saved(&self.mem, &mut self.saved, f.type_addr, &ty)?;
        Ok(())
    }

    /// Move a focus another handle set (the path player): position and velocity (m/s; streaming
    /// looks ahead with it), then the type again (should a script have cleared it). Nothing is
    /// remembered: the pin that set it restores it.
    pub fn move_focus(&self, world: [f32; 3], vel: [f32; 3]) -> crate::Result<()> {
        let f = self.focus.as_ref().ok_or_else(|| crate::Error("the camera map has no focus section".into()))?;
        let (pv, ty) = Self::focus_bytes(f, world, vel);
        self.mem.write(f.pos_addr, &pv, false)?;
        self.mem.write(f.type_addr, &ty, false)
    }

    /// The focus as the title holds it now: (type, position).
    pub fn focus_state(&self) -> Option<(i32, [f32; 3])> {
        let f = self.focus.as_ref()?;
        let t = self.mem.read(f.type_addr, 4).ok()?;
        let p = self.mem.read(f.pos_addr, 12).ok()?;
        let g = |i: usize| f32::from_le_bytes([p[i * 4], p[i * 4 + 1], p[i * 4 + 2], p[i * 4 + 3]]);
        Some((i32::from_le_bytes([t[0], t[1], t[2], t[3]]), [g(0), g(1), g(2)]))
    }

    /// Write bytes, remembering the original the first time an address is written (restored by
    /// [`CameraPin::restore_clock`]). Caller holds the suspension.
    fn write_saved(mem: &ProcessMemory, saved: &mut Vec<(u64, Vec<u8>)>, addr: u64, data: &[u8]) -> crate::Result<()> {
        if !saved.iter().any(|(a, _)| *a == addr) {
            let orig = mem.read(addr, data.len())?;
            saved.push((addr, orig));
        }
        mem.write(addr, data, false)
    }

    /// One camera-hold.csv row after `t,elapsed,` (columns of [`HOLD_HEADER`]) from a frame read
    /// and its reference: position, forward row, FOV (own address, blank when unmapped), clock,
    /// the largest deviation outside `compare_skip`, identical, up row. Returns (row, deviation).
    pub fn hold_row(&self, raw: &[u8], reference: &[u8]) -> (String, f32) {
        let floats = |b: &[u8]| -> Vec<f32> { b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect() };
        let (fl, rf) = (floats(raw), floats(reference));
        let dev = fl.iter().zip(rf.iter()).enumerate().filter(|(i, _)| !self.compare_skip.contains(i))
            .map(|(_, (a, b))| (a - b).abs()).fold(0f32, f32::max);
        let g = |i: usize| fl.get(i).copied().unwrap_or(0.0);
        let three = |ix: [usize; 3], prec: usize| ix.iter().map(|&i| format!("{:.*}", prec, g(i))).collect::<Vec<_>>().join(",");
        let fov = self.fov_addr.and_then(|a| self.mem.read(a, 4).ok()).map(|b| format!("{:.4}", f32::from_le_bytes([b[0], b[1], b[2], b[3]])))
            .unwrap_or_default();
        let (cflag, chms) = self.clock();
        let row = format!("{},{},{fov},{},{},{dev},{},{}", three(self.position_floats, 4), three(self.forward_floats, 5),
            cflag.map(|v| v.to_string()).unwrap_or_default(), chms.unwrap_or_default(), u8::from(raw == reference), three(self.up_floats, 5));
        (row, dev)
    }

    /// Set the time of day: h/m/s and every `set_fields` entry, in one suspension, then read back.
    /// Returns the observed "h:m:s"; Err when unmapped, a write fails, or the readback differs.
    pub fn set_time_of_day(&mut self, h: i32, m: i32, s: i32) -> crate::Result<String> {
        let hms = self.clock_hms_addr.ok_or_else(|| crate::Error("the camera map has no clock.hms_va to write the time to".into()))?;
        // The title's own setter order: the extra fields as listed (millisecond, ms into the minute,
        // pulses), then second, minute, hour. All inside one suspension.
        let mut writes: Vec<(u64, Vec<u8>, bool)> = vec![];
        for (a, f) in &self.clock_fields {
            writes.push((*a, f.encode(h, m, s)?, !f.optional));
        }
        writes.push((hms + 8, s.to_le_bytes().to_vec(), true));
        writes.push((hms + 4, m.to_le_bytes().to_vec(), true));
        writes.push((hms, h.to_le_bytes().to_vec(), true));
        {
            let _s = self.mem.suspend()?;
            for (a, d, _) in &writes {
                Self::write_saved(&self.mem, &mut self.saved, *a, d).map_err(|e| crate::Error(format!("write failed: {e}")))?;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(READBACK_SETTLE_MS));
        for (a, d, _) in writes.iter().filter(|w| w.2) {
            if self.mem.read(*a, d.len())? != *d {
                return Err(format!("readback mismatch at {a:#x}: the title changed the value right after the write").into());
            }
        }
        Ok(self.clock().1.unwrap_or_default())
    }

    /// Set the time of day again during the path (a shot's own `time_of_day`, path 0.6.0): the same
    /// writes as [`CameraPin::set_time_of_day`], without `&mut self`, so the runner can call it
    /// while its pin check holds the pin. Every address must already have its original saved by a
    /// first [`CameraPin::set_time_of_day`] (the run's own time, set at the pin): the restore then
    /// puts back the title's own time, never a shot's.
    pub fn retime(&self, h: i32, m: i32, s: i32) -> crate::Result<String> {
        let hms = self.clock_hms_addr.ok_or_else(|| crate::Error("the camera map has no clock.hms_va to write the time to".into()))?;
        let mut writes: Vec<(u64, Vec<u8>, bool)> = vec![];
        for (a, f) in &self.clock_fields {
            writes.push((*a, f.encode(h, m, s)?, !f.optional));
        }
        writes.push((hms + 8, s.to_le_bytes().to_vec(), true));
        writes.push((hms + 4, m.to_le_bytes().to_vec(), true));
        writes.push((hms, h.to_le_bytes().to_vec(), true));
        if let Some((a, _, _)) = writes.iter().find(|w| !self.saved.iter().any(|(sa, _)| *sa == w.0)) {
            return Err(crate::Error(format!("the run's time of day was not set first ({a:#x} has no saved original)")));
        }
        {
            let _s = self.mem.suspend()?;
            for (a, d, _) in &writes {
                self.mem.write(*a, d, false).map_err(|e| crate::Error(format!("write failed: {e}")))?;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(READBACK_SETTLE_MS));
        for (a, d, _) in writes.iter().filter(|w| w.2) {
            if self.mem.read(*a, d.len())? != *d {
                return Err(format!("readback mismatch at {a:#x}: the title changed the value right after the write").into());
            }
        }
        Ok(self.clock().1.unwrap_or_default())
    }

    /// Set a named weather from the map's values (one suspension), then read it back.
    pub fn set_weather(&mut self, name: &str) -> crate::Result<String> {
        let vals = self.weather_values.get(name).cloned()
            .ok_or_else(|| crate::Error(format!("the camera map has no bytes for weather {name:?}")))?;
        let writes: Vec<(u64, Vec<u8>)> = vals.iter().filter_map(|(f, b)| self.weather_fields.iter().find(|w| w.0 == *f).map(|w| (w.1, b.clone()))).collect();
        {
            let _s = self.mem.suspend()?;
            for (a, d) in &writes {
                Self::write_saved(&self.mem, &mut self.saved, *a, d).map_err(|e| crate::Error(format!("write failed: {e}")))?;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(READBACK_SETTLE_MS));
        match self.weather() {
            Some(w) if w == name => Ok(w),
            other => Err(format!("readback mismatch: weather reads as {}", other.unwrap_or_else(|| "unknown".into())).into()),
        }
    }

    /// The weather whose mapped bytes all match now (None: unmapped or no entry matches).
    pub fn weather(&self) -> Option<String> {
        if self.weather_fields.is_empty() {
            return None;
        }
        self.weather_values.iter().find(|(_, vals)| vals.iter().all(|(f, b)| {
            self.weather_fields.iter().find(|w| w.0 == *f).and_then(|w| self.mem.read(w.1, b.len()).ok()).map(|cur| cur == *b).unwrap_or(false)
        })).map(|(n, _)| n.clone())
    }

    /// The clock pause flag and "h:m:s" as the title holds them now (None where the map has no address).
    pub fn clock(&self) -> (Option<u8>, Option<String>) {
        let flag = self.clock_flag_addr.and_then(|a| self.mem.read(a, 1).ok()).map(|b| b[0]);
        let hms = self.clock_hms_addr.and_then(|a| self.mem.read(a, 12).ok()).map(|b| {
            let g = |i: usize| i32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
            format!("{}:{}:{}", g(0), g(1), g(2))
        });
        (flag, hms)
    }

    /// Pause the game clock: remember the flag's byte, write the paused value (suspended for the
    /// write). Restored by [`CameraPin::restore_clock`], [`CameraPin::restore`] or on drop.
    pub fn pause_clock(&mut self) -> crate::Result<u8> {
        let a = self.clock_flag_addr.ok_or_else(|| crate::Error("the camera map has no clock flag".into()))?;
        let before = self.mem.read(a, 1)?[0];
        {
            let _s = self.mem.suspend()?;
            self.mem.write(a, &[self.clock_paused_value], false)?;
        }
        if self.clock_before.is_none() {
            self.clock_before = Some(before);
        }
        Ok(before)
    }

    /// Put back the original h/m/s, extra clock fields and weather, then the pause flag's byte
    /// (no-op when nothing was written).
    pub fn restore_clock(&mut self) -> crate::Result<()> {
        if self.saved.is_empty() && self.clock_before.is_none() {
            return Ok(());
        }
        {
            let _s = self.mem.suspend()?;
            for (a, orig) in self.saved.iter().rev() {
                self.mem.write(*a, orig, false)?;
            }
            if let (Some(a), Some(b)) = (self.clock_flag_addr, self.clock_before) {
                self.mem.write(a, &[b], false)?;
            }
        }
        self.saved.clear();
        self.clock_before = None;
        Ok(())
    }

    pub fn site_states(&self) -> Vec<(String, SiteState)> {
        self.sites
            .iter()
            .map(|s| {
                let st = match self.mem.read(s.addr, s.original.len()) {
                    Ok(cur) if cur == s.original => SiteState::Original,
                    Ok(cur) if cur == s.patch => SiteState::Patched,
                    _ => SiteState::Unknown,
                };
                (s.name.clone(), st)
            })
            .collect()
    }

    /// Patch the sites (after verifying every one holds its original or patch bytes exactly) and
    /// optionally set the frame to `pose` bytes; suspended only for the writes.
    pub fn pin(&mut self, pose: Option<&[u8]>) -> crate::Result<Vec<(String, SiteState)>> {
        let bad: Vec<String> = self.site_states().into_iter().filter(|s| s.1 == SiteState::Unknown).map(|s| s.0).collect();
        if !bad.is_empty() {
            return Err(format!("unexpected bytes at camera sites {bad:?}: wrong game build or map; not patching").into());
        }
        if let Some(p) = pose {
            if p.len() != self.frame_size {
                return Err(format!("pose: {} bytes, the frame has {}", p.len(), self.frame_size).into());
            }
        }
        {
            let _s = self.mem.suspend()?;
            // `pinned` is set before the first write, so a failure at a later site still leaves
            // the earlier ones to `restore` / Drop / the undo plan (they put back only patch bytes)
            patch_sites(&self.mem, &self.sites, &mut self.pinned)?;
            if let Some(p) = pose {
                self.mem.write(self.frame_addr, p, false)?;
            }
            self.reference = Some(self.mem.read(self.frame_addr, self.frame_size)?);
        }
        Ok(self.site_states())
    }

    /// Why the pin does not hold now, or `None` when every site holds its patch bytes (the title
    /// no longer writes the camera). Read from the process each call: a site put back, a changed
    /// byte or an unreadable address all count as lost.
    pub fn lost(&self) -> Option<String> {
        if !self.pinned {
            return Some("the camera was never pinned".into());
        }
        if self.sites.is_empty() {
            return Some("the camera map has no sites to patch".into());
        }
        let off: Vec<String> = self.site_states().into_iter().filter(|s| s.1 != SiteState::Patched).map(|s| format!("{}: {:?}", s.0, s.1)).collect();
        (!off.is_empty()).then(|| format!("camera sites no longer patched ({})", off.join(", ")))
    }

    /// Verify a fresh pin by reading it back (the game running, `settle` after [`CameraPin::pin`]):
    /// every site holds its patch bytes, the frame still holds the pinned reference, and that
    /// reference is the pose written (floats outside `compare_skip`). Err names what failed.
    pub fn verify(&self, pose: Option<&[u8]>, settle: std::time::Duration) -> crate::Result<f32> {
        std::thread::sleep(settle);
        if let Some(why) = self.lost() {
            return Err(why.into());
        }
        let reference = self.reference.clone().ok_or_else(|| crate::Error("no frame was read back after pinning".into()))?;
        let floats = |b: &[u8]| -> Vec<f32> { b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect() };
        let differs = |a: &[f32], b: &[f32]| a.iter().zip(b).enumerate().filter(|(i, _)| !self.compare_skip.contains(i))
            .map(|(_, (x, y))| (x - y).abs()).fold(0f32, f32::max);
        if let Some(p) = pose {
            let d = differs(&floats(p), &floats(&reference));
            if d > 1e-4 {
                return Err(format!("the frame read back after pinning is not the pose written (off by {d})").into());
            }
        }
        let (_, dev) = self.read_back()?;
        if dev > 1e-4 {
            return Err(format!("the camera still moves after pinning (off by {dev} within {} ms)", settle.as_millis()).into());
        }
        Ok(dev)
    }

    /// Current frame bytes and the largest float deviation from the pinned reference (skip indices excluded).
    pub fn read_back(&self) -> crate::Result<(Vec<u8>, f32)> {
        let raw = self.mem.read(self.frame_addr, self.frame_size)?;
        let dev = match &self.reference {
            Some(r) => raw
                .chunks_exact(4)
                .zip(r.chunks_exact(4))
                .enumerate()
                .filter(|(i, _)| !self.compare_skip.contains(i))
                .map(|(_, (a, b))| (f32::from_le_bytes(a.try_into().unwrap()) - f32::from_le_bytes(b.try_into().unwrap())).abs())
                .fold(0.0f32, f32::max),
            None => 0.0,
        };
        Ok((raw, dev))
    }

    /// Put the clock flag and the original bytes back where the patch is (suspended for the writes).
    /// Every site is tried; `pinned` is cleared only when none is left patched, so Drop tries the
    /// rest again. Err names every site not put back (a warning for the run, with its reason).
    pub fn restore(&mut self) -> crate::Result<Vec<(String, SiteState)>> {
        let clock = self.restore_clock();
        let errors = match self.mem.suspend() {
            Ok(_s) => unpatch_sites(&self.mem, &self.sites),
            Err(e) => vec![format!("the process could not be suspended for the writes: {e}")],
        };
        if errors.is_empty() {
            self.pinned = false;
            self.reference = None;
        }
        match (errors.is_empty(), clock) {
            (true, Ok(())) => Ok(self.site_states()),
            (true, Err(c)) => Err(format!("the clock was not put back: {c}").into()),
            (false, c) => Err(format!("camera sites not put back ({}){}", errors.join("; "),
                                      c.err().map(|c| format!("; the clock was not put back: {c}")).unwrap_or_default()).into()),
        }
    }
}

/// Memory the camera sites are patched in: the game's ([`ProcessMemory`]) or a test's.
pub(crate) trait SiteMemory {
    fn read_bytes(&self, addr: u64, n: usize) -> crate::Result<Vec<u8>>;
    fn write_bytes(&self, addr: u64, data: &[u8], code: bool) -> crate::Result<()>;
}

impl SiteMemory for ProcessMemory {
    fn read_bytes(&self, addr: u64, n: usize) -> crate::Result<Vec<u8>> {
        self.read(addr, n)
    }
    fn write_bytes(&self, addr: u64, data: &[u8], code: bool) -> crate::Result<()> {
        self.write(addr, data, code)
    }
}

/// Patch every site holding its original bytes. `pinned` turns true before the first write is
/// attempted (a write that fails half way may still have changed bytes), so every site written so
/// far is restorable when a later one fails.
pub(crate) fn patch_sites(mem: &dyn SiteMemory, sites: &[Site], pinned: &mut bool) -> crate::Result<()> {
    for s in sites {
        if mem.read_bytes(s.addr, s.original.len())? == s.original {
            *pinned = true;
            mem.write_bytes(s.addr, &s.patch, true)?;
        }
    }
    Ok(())
}

/// Put the original bytes back at every site that holds its patch; every site is tried. Returns
/// why each site that may still hold its patch was not put back (empty: none is left patched).
pub(crate) fn unpatch_sites(mem: &dyn SiteMemory, sites: &[Site]) -> Vec<String> {
    let mut errors = Vec::new();
    for s in sites {
        match mem.read_bytes(s.addr, s.patch.len()) {
            Ok(cur) if cur == s.patch => {
                if let Err(e) = mem.write_bytes(s.addr, &s.original, true) {
                    errors.push(format!("{}: {e}", s.name));
                }
            }
            Ok(_) => {}
            Err(e) => errors.push(format!("{}: {e}", s.name)),
        }
    }
    errors
}

/// What [`CameraPin::restore`] would write back, as plain data another thread can apply with its
/// own process handle: the tool's fatal-error handler uses it when the run thread can no longer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UndoPlan {
    pub pid: u32,
    /// (address, original bytes, only when the current bytes equal these, code page)
    pub writes: Vec<(u64, Vec<u8>, Option<Vec<u8>>, bool)>,
}

impl UndoPlan {
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }

    /// Put the bytes back (process suspended for the writes). Returns the number written.
    pub fn apply(&self) -> crate::Result<usize> {
        if self.writes.is_empty() {
            return Ok(0);
        }
        let mem = ProcessMemory::open(self.pid)?;
        let _s = mem.suspend()?;
        let mut n = 0;
        for (addr, orig, only_if, code) in &self.writes {
            if let Some(expect) = only_if {
                if mem.read(*addr, expect.len()).ok().as_ref() != Some(expect) {
                    continue;
                }
            }
            mem.write(*addr, orig, *code)?;
            n += 1;
        }
        Ok(n)
    }
}

impl CameraPin {
    /// The restore as data (see [`UndoPlan`]); empty when nothing is pinned or held.
    pub fn undo_plan(&self) -> UndoPlan {
        let mut writes: Vec<(u64, Vec<u8>, Option<Vec<u8>>, bool)> = self.saved.iter().rev().map(|(a, o)| (*a, o.clone(), None, false)).collect();
        if let (Some(a), Some(b)) = (self.clock_flag_addr, self.clock_before) {
            writes.push((a, vec![b], None, false));
        }
        if self.pinned {
            for s in &self.sites {
                writes.push((s.addr, s.original.clone(), Some(s.patch.clone()), true));
            }
        }
        UndoPlan { pid: self.mem.pid, writes }
    }
}

// ------------------------------------------------------------------ the path player

/// The streaming focus follows a move this often (writes a second), with the velocity over this
/// many seconds of the path.
pub const FOCUS_HZ: f64 = 60.0;
pub const FOCUS_VEL_DT: f64 = 0.05;

/// The path's clock: timeline seconds since `t0`, which the streaming gate can hold at a moment of
/// the timeline (the player keeps that segment's pose meanwhile) and release, shifting the rest of
/// the timeline by the time held (docs/DESIGN.md, "Streaming focus"). A warm-up pass can also run
/// it faster than the host clock for a while ([`TimelineClock::set_rate`]: a moving shot played
/// faster while no shader is being made). Shared by the run thread and the path player.
pub struct TimelineClock {
    pub t0: f64,
    st: std::sync::Mutex<ClockState>,
}

#[derive(Debug, Clone, Copy)]
struct ClockState {
    /// At rate 1: timeline = wall - t0 - offset. At another rate, the timeline at `anchor` (wall)
    /// is `anchor - t0 - offset` and it runs `rate` timeline seconds per host second from there.
    offset: f64,
    hold: Option<f64>,
    rate: f64,
    anchor: f64,
}

impl ClockState {
    fn at(&self, t0: f64, wall: f64) -> f64 {
        if let Some(h) = self.hold {
            return h;
        }
        if self.rate == 1.0 {
            wall - t0 - self.offset
        } else {
            (self.anchor - t0 - self.offset) + (wall - self.anchor) * self.rate
        }
    }
}

impl TimelineClock {
    pub fn new(t0: f64) -> TimelineClock {
        TimelineClock { t0, st: std::sync::Mutex::new(ClockState { offset: 0.0, hold: None, rate: 1.0, anchor: t0 }) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ClockState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Timeline seconds at host time `wall` (the held moment while held).
    pub fn at(&self, wall: f64) -> f64 {
        self.state().at(self.t0, wall)
    }

    /// The host time timeline second `tl` falls on with the shift so far and the current rate (a
    /// moment past a hold moves on while held).
    pub fn wall(&self, tl: f64) -> f64 {
        let s = self.state();
        if s.rate == 1.0 || s.hold.is_some() {
            self.t0 + s.offset + tl
        } else {
            s.anchor + (tl - (s.anchor - self.t0 - s.offset)) / s.rate
        }
    }

    /// Seconds the timeline is behind the host clock so far (holds released, less what skips and
    /// faster play took off); at rate 1 it is constant between changes. Progress and time-left
    /// figures use it: `wall - t0 - offset()` is the timeline now.
    pub fn offset(&self) -> f64 {
        let s = *self.state();
        if s.rate == 1.0 || s.hold.is_some() {
            s.offset
        } else {
            let wall = now_epoch();
            wall - self.t0 - s.at(self.t0, wall)
        }
    }

    pub fn held(&self) -> bool {
        self.state().hold.is_some()
    }

    /// The timeline's rate now (1: the host clock's).
    pub fn rate(&self) -> f64 {
        let s = self.state();
        if s.hold.is_some() { 0.0 } else { s.rate }
    }

    /// From host time `wall` on, run the timeline `rate` times as fast as the host clock (1: as
    /// fast). Not while held (returns false); the timeline keeps the moment it reads at `wall`.
    pub fn set_rate(&self, wall: f64, rate: f64) -> bool {
        let rate = if rate.is_finite() && rate > 0.0 { rate } else { 1.0 };
        let mut s = self.state();
        if s.hold.is_some() {
            return false;
        }
        let tl = s.at(self.t0, wall);
        s.offset = wall - self.t0 - tl;
        s.anchor = wall;
        s.rate = rate;
        true
    }

    /// Move the timeline forward at host time `wall` so it reads `tl` (a warm-up pass cutting a
    /// settle or a still shot short). Not while held; never backwards. Returns the seconds skipped.
    pub fn skip_to(&self, wall: f64, tl: f64) -> f64 {
        let mut s = self.state();
        if s.hold.is_some() {
            return 0.0;
        }
        let at = s.at(self.t0, wall);
        if tl <= at {
            return 0.0;
        }
        s.offset = wall - self.t0 - tl;
        s.anchor = wall;
        tl - at
    }

    /// Hold the timeline at `tl` (a faster rate ends: the timeline continues at 1 after the release).
    pub fn hold(&self, tl: f64) {
        let mut s = self.state();
        s.hold = Some(tl);
        s.rate = 1.0;
    }

    /// Release a hold at host time `wall`: the timeline continues from the held moment.
    pub fn release(&self, wall: f64) {
        let mut s = self.state();
        if let Some(h) = s.hold.take() {
            s.offset = wall - self.t0 - h;
            s.anchor = wall;
            s.rate = 1.0;
        }
    }
}

fn now_epoch() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// camera-hold.csv's header when the path player owns the frame: [`HOLD_HEADER`] plus the
/// segment, its kind, the planned position, the deviation of the readback from the plan at the
/// moment of the read (`plan_dev`, floats the plan sets) and the player's write count so far.
/// `max_abs_dev` / `identical` compare with the bytes the player wrote last (a hold: its pose).
pub const PATH_HOLD_HEADER: &str = "t,elapsed,x,y,z,fx,fy,fz,fov,clock_flag,clock_hms,max_abs_dev,identical,ux,uy,uz,segment,kind,px,py,pz,plan_dev,writes";

#[derive(Debug, Clone, Copy)]
pub struct PlayerOptions {
    /// Frame writes per second during a move (no suspension: see docs/DESIGN.md, "Path player").
    pub write_hz: f64,
    /// Readback samples per second in holds and in moves.
    pub sample_hz_hold: f64,
    pub sample_hz_move: f64,
    /// Move the title's streaming focus with the camera (the pin must have set it first:
    /// [`CameraPin::set_focus`]; docs/DESIGN.md, "Streaming focus").
    pub focus: bool,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        PlayerOptions { write_hz: 500.0, sample_hz_hold: 4.0, sample_hz_move: 10.0, focus: false }
    }
}

/// Play `plan` into the pinned frame from `t0` (seconds on `clock`) until `stop`, writing
/// camera-hold.csv rows ([`PATH_HOLD_HEADER`]) to `csv`. A hold writes its pose's 64 bytes once
/// at the segment's start (a pose without bytes: nothing, the frame keeps what it holds); a move
/// writes its planned frame's first 60 bytes every 1/`write_hz` s, never the sector words. The
/// caller pins the camera first and joins this before restoring the sites. Returns a summary.
pub fn play_path(rp: &CameraPin, plan: &bench_core::campath::CameraPlan, t0: f64, clock: &dyn Fn() -> f64, stop: &std::sync::atomic::AtomicBool,
                 csv: &mut dyn std::io::Write, opts: PlayerOptions) -> serde_json::Value {
    play_path_on(rp, plan, &TimelineClock::new(t0), clock, stop, csv, opts)
}

/// [`play_path`] on a timeline the streaming gate can hold ([`TimelineClock`]).
pub fn play_path_on(rp: &CameraPin, plan: &bench_core::campath::CameraPlan, tl: &TimelineClock, clock: &dyn Fn() -> f64,
                    stop: &std::sync::atomic::AtomicBool, csv: &mut dyn std::io::Write, opts: PlayerOptions) -> serde_json::Value {
    use bench_core::campath::{deviation, SegPlan, TICK_BYTES};
    use std::sync::atomic::Ordering;
    let _ = writeln!(csv, "{PATH_HOLD_HEADER}");
    let write_dt = 1.0 / opts.write_hz.max(1.0);
    let (mut samples, mut changed, mut max_dev, mut max_plan_dev, mut writes, mut write_errors) = (0u64, 0u64, 0f32, 0f64, 0u64, 0u64);
    let (mut max_gap, mut move_ticks, mut focus_writes) = (0f64, 0u64, 0u64);
    let mut cur: Option<usize> = None;
    // the bytes the frame should hold: what we wrote last, or the frame at a pose-less hold's start
    let mut reference: Option<Vec<u8>> = None;
    let mut last_move_write: Option<f64> = None;
    let mut next_write = 0f64;
    let mut next_sample = 0f64;
    let mut next_focus = 0f64;
    let mut per_seg: Vec<serde_json::Value> = vec![];
    let mut seg_stats = (0u64, 0u64, 0f64); // samples, changed, max plan dev in the current segment
    let flush_seg = |i: Option<usize>, st: (u64, u64, f64), per: &mut Vec<serde_json::Value>| {
        if let Some(i) = i {
            let s = &plan.segs[i];
            per.push(serde_json::json!({"segment": s.id, "mode": match &s.plan { SegPlan::Hold(Some(_)) => "hold", SegPlan::Hold(None) => "hold-unmapped",
                SegPlan::Move(_) => "path", SegPlan::Unavailable(_) => "unavailable" }, "samples": st.0, "changed": st.1,
                "max_plan_dev": if st.2.is_finite() { serde_json::json!(st.2) } else { serde_json::Value::Null }}));
        }
    };
    let start = clock();
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let now = clock();
        let t = tl.at(now);
        let at = plan.at(t);
        let idx = at.as_ref().map(|a| a.0);
        if idx != cur && idx.is_some() {
            flush_seg(cur, seg_stats, &mut per_seg);
            seg_stats = (0, 0, 0.0);
            cur = idx;
            last_move_write = None;
            let (i, planned) = at.unwrap();
            match (planned, &plan.segs[i].plan) {
                (Some(f), _) => {
                    // the segment's first frame: all 64 bytes (a hold's pose, a move's first keyframe
                    // with its sector words), in one write
                    if rp.mem.write(rp.frame_addr, &f, false).is_ok() {
                        writes += 1;
                    } else {
                        write_errors += 1;
                    }
                    // the streaming focus follows the camera (when the map has one and the pin set it)
                    if opts.focus {
                        if let Some(w) = rp.focus_world(&f) {
                            if rp.move_focus(w, [0.0; 3]).is_ok() {
                                focus_writes += 1;
                            }
                        }
                    }
                    reference = Some(f.to_vec());
                }
                (None, _) => reference = rp.mem.read(rp.frame_addr, rp.frame_size).ok(),
            }
            next_sample = now;
            next_write = now + write_dt;
        }
        let moving = cur.map(|i| matches!(plan.segs[i].plan, SegPlan::Move(_))).unwrap_or(false);
        if moving && now >= next_write {
            if let Some((_, Some(f))) = &at {
                if rp.mem.write(rp.frame_addr, &f[..TICK_BYTES], false).is_ok() {
                    writes += 1;
                    move_ticks += 1;
                    if let Some(l) = last_move_write {
                        max_gap = max_gap.max(now - l);
                    }
                    last_move_write = Some(now);
                    if let Some(r) = reference.as_mut() {
                        r[..TICK_BYTES].copy_from_slice(&f[..TICK_BYTES]);
                    }
                } else {
                    write_errors += 1;
                }
            }
            next_write += write_dt;
            if next_write < now {
                next_write = now + write_dt; // late (scheduling): no burst of catch-up writes
            }
            if opts.focus && now >= next_focus {
                // a move carries the streaming focus along (60 Hz), with the path's velocity
                // (m/s, over the next 50 ms): the title's streaming looks ahead with it
                if let Some(SegPlan::Move(m)) = cur.map(|i| &plan.segs[i].plan) {
                    let ts = tl.at(now) - plan.segs[cur.unwrap()].start;
                    if let (Some(a), Some(b)) = (rp.focus_world(&m.at(ts)), rp.focus_world(&m.at(ts + FOCUS_VEL_DT))) {
                        // held: standing still; played faster (a warm-up): the camera moves that much faster
                        let k = (tl.rate() / FOCUS_VEL_DT) as f32;
                        let v = [(b[0] - a[0]) * k, (b[1] - a[1]) * k, (b[2] - a[2]) * k];
                        if rp.move_focus(a, v).is_ok() {
                            focus_writes += 1;
                        }
                    }
                }
                next_focus = now + 1.0 / FOCUS_HZ;
            }
        }
        if now >= next_sample {
            let Ok(raw) = rp.mem.read(rp.frame_addr, rp.frame_size) else { break };
            let tr = clock();
            let r = reference.get_or_insert_with(|| raw.clone()).clone();
            let (row, dev) = rp.hold_row(&raw, &r);
            let planned = cur.and_then(|i| match &plan.segs[i].plan {
                SegPlan::Hold(f) => *f,
                SegPlan::Move(m) => Some(m.at(tl.at(tr) - plan.segs[i].start)),
                SegPlan::Unavailable(_) => None,
            });
            let plan_dev = planned.map(|p| deviation(&raw, &p));
            if raw != r {
                changed += 1;
                seg_stats.1 += 1;
            }
            seg_stats.0 += 1;
            if let Some(d) = plan_dev {
                max_plan_dev = max_plan_dev.max(d);
                seg_stats.2 = seg_stats.2.max(d);
            }
            max_dev = max_dev.max(dev);
            let (seg, kind) = cur.map(|i| (plan.segs[i].id.as_str(), match &plan.segs[i].plan {
                SegPlan::Hold(_) => "hold", SegPlan::Move(_) => "move", SegPlan::Unavailable(_) => "unavailable" })).unwrap_or(("", ""));
            let pp = planned.map(|p| {
                let g = |i: usize| f32::from_le_bytes([p[i * 4], p[i * 4 + 1], p[i * 4 + 2], p[i * 4 + 3]]);
                format!("{:.4},{:.4},{:.4}", g(12), g(13), g(14))
            }).unwrap_or_else(|| ",,".into());
            let _ = writeln!(csv, "{tr:.3},{:.3},{row},{seg},{kind},{pp},{},{writes}", tr - start, plan_dev.map(|d| format!("{d:.6}")).unwrap_or_default());
            let _ = csv.flush();
            samples += 1;
            next_sample += 1.0 / if moving { opts.sample_hz_move } else { opts.sample_hz_hold };
            if next_sample < tr {
                next_sample = tr;
            }
        }
        // sleep to the next due tick (a write in a move, else the next sample or segment start),
        // in at most 50 ms steps so a stop is seen quickly
        let seg_end = cur.map(|i| tl.wall(plan.segs[i].end)).unwrap_or(f64::MAX);
        let next_start = plan.segs.iter().map(|s| tl.wall(s.start)).filter(|&s| s > now).fold(f64::MAX, f64::min);
        let mut due = next_sample.min(seg_end).min(next_start);
        if moving {
            due = due.min(next_write);
        }
        let wait = if tl.held() { 0.02 } else { (due - clock()).clamp(0.0, 0.05) };
        if wait > 0.0002 {
            std::thread::sleep(std::time::Duration::from_secs_f64(wait));
        }
    }
    flush_seg(cur, seg_stats, &mut per_seg);
    serde_json::json!({"samples": samples, "changed_samples": changed, "max_abs_dev": max_dev, "max_plan_dev": max_plan_dev,
                       "writes": writes, "write_errors": write_errors, "move_writes": move_ticks, "max_move_write_gap_ms": max_gap * 1e3,
                       "write_hz": opts.write_hz, "focus_writes": focus_writes, "segments": per_seg})
}

impl Drop for CameraPin {
    /// Every exit path (errors, early returns, a panic unwinding the run thread) puts the clock and
    /// the sites back while the process still exists.
    fn drop(&mut self) {
        if self.pinned || self.clock_before.is_some() || !self.saved.is_empty() {
            let _ = self.restore();
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn hold_row_uses_forward_up_position_and_own_fov() {
        // a frame of rows right / forward / up / position; float 15 holds sector words (skipped)
        let mut f = [0f32; 16];
        f[..4].copy_from_slice(&[1.0, 0.0, 0.0, 0.0]);
        f[4..8].copy_from_slice(&[0.0, 1.0, 0.0, 0.0]);
        f[8..12].copy_from_slice(&[0.0, 0.0, 1.0, 0.0]);
        f[12..16].copy_from_slice(&[10.5, -20.25, 30.0, 7.0]);
        let raw: Vec<u8> = f.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut moved = f;
        moved[15] = 99.0; // only the skipped float differs
        let moved: Vec<u8> = moved.iter().flat_map(|v| v.to_le_bytes()).collect();
        let fov: Box<f32> = Box::new(0.8125);
        let mem = ProcessMemory::open(std::process::id()).unwrap();
        let mut pin = CameraPin { mem, sites: vec![], frame_addr: 0, frame_size: 64, compare_skip: vec![15], reference: None,
            position_floats: [12, 13, 14], forward_floats: [4, 5, 6], up_floats: [8, 9, 10],
            fov_addr: Some(&*fov as *const f32 as u64), clock_flag_addr: None, clock_hms_addr: None, clock_paused_value: 1,
            clock_before: None, clock_fields: vec![], weather_fields: vec![], weather_values: Default::default(), focus: None, focus_error: None,
            state: vec![], state_errors: vec![], state_raised: Default::default(), fov_override: Default::default(), saved: vec![], pinned: false };
        let (row, dev) = pin.hold_row(&moved, &raw);
        assert_eq!(dev, 0.0);
        let cols: Vec<&str> = HOLD_HEADER.split(',').skip(2).collect();
        let vals: Vec<&str> = row.split(',').collect();
        assert_eq!(cols.len(), vals.len());
        let get = |c: &str| vals[cols.iter().position(|x| *x == c).unwrap()];
        assert_eq!((get("x"), get("y"), get("z")), ("10.5000", "-20.2500", "30.0000"));
        assert_eq!((get("fx"), get("fy"), get("fz")), ("0.00000", "1.00000", "0.00000"));
        assert_eq!((get("ux"), get("uy"), get("uz")), ("0.00000", "0.00000", "1.00000"));
        assert_eq!(get("fov"), "0.8125");
        assert_eq!(get("identical"), "0");
        pin.fov_addr = None;
        assert_eq!(get_col(&pin.hold_row(&raw, &raw).0, "fov"), "");
        assert_eq!(get_col(&pin.hold_row(&raw, &raw).0, "identical"), "1");
    }

    fn get_col(row: &str, col: &str) -> String {
        let cols: Vec<&str> = HOLD_HEADER.split(',').skip(2).collect();
        row.split(',').nth(cols.iter().position(|x| *x == col).unwrap()).unwrap().to_string()
    }
    use super::*;

    fn probe_map() -> CameraMap {
        serde_json::from_value(serde_json::json!({
            "schema": MAP_SCHEMA, "game_build": "t", "preferred_base": "0x140000000",
            "frame": {"va": "0x140002000", "size": 64},
            "sites": [{"name": "main", "va": "0x140001010", "original": "e881d84504", "patch": "0f1f440000"},
                      {"name": "alt", "va": "0x140001100", "original": "e8dd", "patch": "9090"}]})).unwrap()
    }

    /// A fake address space: (base, bytes) images.
    fn fake_read(images: &[(u64, Vec<u8>)]) -> impl Fn(u64, usize) -> Option<Vec<u8>> + '_ {
        move |a, n| images.iter().find(|(b, v)| a >= *b && a + n as u64 <= b + v.len() as u64)
            .map(|(b, v)| v[(a - b) as usize..(a - b) as usize + n].to_vec())
    }

    fn image_with_sites() -> Vec<u8> {
        let mut v = vec![0u8; 0x2000];
        v[0x1010..0x1015].copy_from_slice(&[0xe8, 0x81, 0xd8, 0x45, 0x04]);
        v[0x1100..0x1102].copy_from_slice(&[0xe8, 0xdd]);
        v
    }

    #[test]
    fn title_image_found_by_its_original_bytes_whatever_the_module_name() {
        let probes = site_probes(&probe_map()).unwrap();
        assert_eq!(probes[0].0, 0x1010);
        // Darner-like: the title is `darner-image-<hash>.dll`; another module holds other bytes
        let images = vec![(0x7ff6_0000_0000u64, vec![0u8; 0x2000]), (0x2_4000_0000u64, image_with_sites())];
        let read = fake_read(&images);
        let cands = vec![(0x7ff6_0000_0000, "module darner.exe".to_string()), (0x2_4000_0000, "module darner-image-0123456789abcdef.dll".to_string())];
        let loc = pick_image_base(&cands, &probes, &read).unwrap();
        assert_eq!(loc.base, 0x2_4000_0000);
        assert!(loc.how.contains("darner-image"));
        assert_eq!((loc.examined, loc.matches), (2, 1));
        // a port that changed a site's bytes: no match, refused
        let mut changed = image_with_sites();
        changed[0x1010] = 0x90;
        let images2 = vec![(0x2_4000_0000u64, changed)];
        let e = pick_image_base(&[(0x2_4000_0000, "pe-header".into())], &probes, &fake_read(&images2)).unwrap_err();
        assert!(e.to_string().contains("no mapped image"), "{e}");
        // two copies holding the bytes: ambiguous, refused; the same base listed twice is one candidate
        let images3 = vec![(0x1_0000_0000u64, image_with_sites()), (0x2_0000_0000u64, image_with_sites())];
        let r3 = fake_read(&images3);
        assert!(pick_image_base(&[(0x1_0000_0000, "a".into()), (0x2_0000_0000, "b".into())], &probes, &r3).unwrap_err().to_string().contains("ambiguous"));
        assert_eq!(pick_image_base(&[(0x1_0000_0000, "a".into()), (0x1_0000_0000, "pe-header".into())], &probes, &r3).unwrap().base, 0x1_0000_0000);
        // no address sites, or no preferred base: cannot locate
        let mut m = probe_map();
        m.preferred_base = None;
        assert!(site_probes(&m).is_err());
    }

    #[test]
    fn pe64_header_check() {
        let mut h = vec![0u8; 0x400];
        h[0..2].copy_from_slice(b"MZ");
        h[0x3c] = 0x80;
        h[0x84 - 4..0x84].copy_from_slice(b"PE\0\0");
        h[0x98..0x9a].copy_from_slice(&[0x0b, 0x02]);
        assert!(is_pe64_header(&h));
        h[0x99] = 0x01; // PE32
        assert!(!is_pe64_header(&h));
        assert!(!is_pe64_header(b"MZ"));
    }

    #[test]
    fn locate_title_image_in_this_process() {
        // this test binary's own image stands in for the title: 8 bytes of its header as the site
        let me = std::process::id();
        let mem = ProcessMemory::open(me).unwrap();
        let exe = mem.modules().into_iter().next().unwrap();
        let hdr = mem.read(exe.base, 0x400).unwrap();
        assert!(is_pe64_header(&hdr));
        let mut m = probe_map();
        m.sites.truncate(1);
        let lfanew = u32::from_le_bytes([hdr[0x3c], hdr[0x3d], hdr[0x3e], hdr[0x3f]]) as usize;
        m.sites[0].va = Some(format!("{:#x}", 0x140000000u64 + lfanew as u64));
        m.sites[0].original = hdr[lfanew..lfanew + 24].iter().map(|b| format!("{b:02x}")).collect();
        let loc = locate_title_image(&m, me).unwrap();
        assert_eq!(loc.base, exe.base);
    }

    #[test]
    fn signature_parse_and_find() {
        let s = Signature::parse("48 8B ?? 05").unwrap();
        assert_eq!(s.0, vec![Some(0x48), Some(0x8b), None, Some(0x05)]);
        assert!(Signature::parse("?? ??").is_err());
        assert!(Signature::parse("4G").is_err());
        let buf = [0x00, 0x48, 0x8b, 0x11, 0x05, 0x48, 0x8b, 0x22, 0x05, 0x48, 0x8b];
        assert_eq!(find_signature(&buf, &s), vec![1, 5]);
        // leading wildcard
        let w = Signature::parse("? 8B").unwrap();
        assert_eq!(find_signature(&buf, &w), vec![1, 5, 9]);
        assert_eq!(find_signature(&buf[..3], &s), Vec::<usize>::new());
        // a synthetic 3 MiB "image" with one site near a chunk edge
        let mut big = vec![0xccu8; 3 << 20];
        let site = [0x0f, 0x11, 0x41, 0x30, 0x0f, 0x11, 0x49, 0x40];
        big[(1 << 20) - 3..(1 << 20) + 5].copy_from_slice(&site);
        assert_eq!(find_signature(&big, &Signature::exact(&site)), vec![(1 << 20) - 3]);
    }

    #[test]
    fn map_validation() {
        let m: CameraMap = serde_json::from_value(serde_json::json!({
            "schema": MAP_SCHEMA, "frame": {"site_relative": 8},
            "sites": [{"name": "s", "signature": "0f 11", "original": "0f11", "patch": "9090"}]
        }))
        .unwrap();
        assert!(m.validate().is_ok());
        let mut bad = m.clone();
        bad.sites[0].patch = "90".into();
        assert!(bad.validate().is_err());
    }

    fn test_pin(frame_addr: u64) -> CameraPin {
        CameraPin { mem: ProcessMemory::open(std::process::id()).unwrap(), sites: vec![], frame_addr, frame_size: 64, compare_skip: vec![15],
            reference: None, position_floats: [12, 13, 14], forward_floats: [4, 5, 6], up_floats: [8, 9, 10], fov_addr: None,
            clock_flag_addr: None, clock_hms_addr: None, clock_paused_value: 1, clock_before: None, clock_fields: vec![],
            weather_fields: vec![], weather_values: Default::default(), focus: None, focus_error: None,
            state: vec![], state_errors: vec![], state_raised: Default::default(), fov_override: Default::default(), saved: vec![], pinned: false }
    }

    fn state(json: serde_json::Value) -> MapState {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn frame_world_adds_sector_words_times_the_scale() {
        let mut f = [0u8; 64];
        f[48..52].copy_from_slice(&10.0f32.to_le_bytes());
        f[52..56].copy_from_slice(&(-4.0f32).to_le_bytes());
        f[56..60].copy_from_slice(&30.0f32.to_le_bytes());
        f[60..62].copy_from_slice(&3i16.to_le_bytes());
        f[62..64].copy_from_slice(&(-2i16).to_le_bytes());
        assert_eq!(frame_world(&f, [12, 13, 14], [32.0, 32.0]), Some([106.0, -68.0, 30.0]));
        assert_eq!(frame_world(&f[..60], [12, 13, 14], [32.0, 32.0]), None);
    }

    #[test]
    fn rip_target_follows_the_displacement() {
        // c7 05 <disp32> 02 00 00 00 at 0x1000: the target is 0x1000 + 10 + disp
        let mut code = vec![0xc7, 0x05];
        code.extend_from_slice(&0x20i32.to_le_bytes());
        code.extend_from_slice(&[2, 0, 0, 0]);
        assert_eq!(rip_target(&code, 0x1000, [2, 10]).unwrap(), 0x102a);
        code[2..6].copy_from_slice(&(-0x10i32).to_le_bytes());
        assert_eq!(rip_target(&code, 0x1000, [2, 10]).unwrap(), 0x1000 + 10 - 0x10);
        assert!(rip_target(&code, 0x1000, [8, 12]).is_err());
    }

    #[test]
    fn timeline_clock_holds_and_shifts() {
        let c = TimelineClock::new(100.0);
        assert_eq!(c.at(105.0), 5.0);
        c.hold(5.0);
        assert!(c.held());
        assert_eq!(c.at(130.0), 5.0);
        c.release(130.0);
        assert!(!c.held());
        assert_eq!(c.offset(), 25.0);
        assert_eq!(c.at(131.0), 6.0);
        assert_eq!(c.wall(10.0), 135.0);
    }

    #[test]
    fn timeline_clock_runs_faster_and_back() {
        let c = TimelineClock::new(100.0);
        assert_eq!(c.rate(), 1.0);
        // at 102 (timeline 2) the path plays 2x: 4 host seconds later the timeline reads 10
        assert!(c.set_rate(102.0, 2.0));
        assert_eq!(c.at(102.0), 2.0);
        assert_eq!(c.at(106.0), 10.0);
        assert_eq!(c.wall(10.0), 106.0, "the end of a segment moves closer");
        assert_eq!(c.wall(14.0), 108.0);
        // back to 1x at 106: it runs on from 10 at the host's pace
        assert!(c.set_rate(106.0, 1.0));
        assert_eq!(c.at(107.0), 11.0);
        assert_eq!(c.offset(), -4.0, "4 s of the timeline were played in 2 s... ahead by 4");
        assert_eq!(c.wall(20.0), 116.0);
        // a hold ends a faster rate and is not changed by one
        c.set_rate(107.0, 3.0);
        c.hold(12.0);
        assert_eq!(c.rate(), 0.0);
        assert!(!c.set_rate(108.0, 2.0));
        c.release(110.0);
        assert_eq!((c.rate(), c.at(111.0)), (1.0, 13.0));
        // a skip while faster keeps the rate
        c.set_rate(111.0, 2.0);
        assert_eq!(c.skip_to(111.0, 20.0), 7.0);
        assert_eq!(c.at(112.0), 22.0);
        // nonsense rates are 1
        c.set_rate(112.0, f64::NAN);
        assert_eq!(c.at(113.0), 23.0);
    }

    #[test]
    fn timeline_clock_skips_forward_only() {
        let c = TimelineClock::new(100.0);
        assert_eq!(c.at(103.0), 3.0);
        // cut a settle ending at timeline 14 short, 3 s in: the timeline reads 14 at once
        assert_eq!(c.skip_to(103.0, 14.0), 11.0);
        assert_eq!(c.at(103.0), 14.0);
        assert_eq!(c.at(104.0), 15.0, "and runs on from there");
        assert_eq!(c.wall(14.0), 103.0);
        assert_eq!(c.skip_to(104.0, 10.0), 0.0, "never backwards");
        // not while held
        c.hold(15.0);
        assert_eq!(c.skip_to(110.0, 40.0), 0.0);
        c.release(110.0);
        assert_eq!(c.at(110.0), 15.0);
    }

    #[test]
    fn camera_state_holds_rewrites_and_restores() {
        let buf: Box<[u8; 0xa8]> = Box::new([0u8; 0xa8]);
        let addr = buf.as_ptr() as u64;
        let mut pin = test_pin(addr);
        // a held f32 at frame + 0x50 (1.0) and a masked byte at frame + 0xa4 (bit 0 forced clear)
        let maps = [state(serde_json::json!({"name": "fov", "at": {"frame_offset": 0x50}, "size": 4, "mode": "hold", "value": "0000803f", "flag": "CAMERA_STATE_DRIFT"})),
                    state(serde_json::json!({"name": "flags", "at": {"frame_offset": 0xa4}, "size": 1, "mode": "hold", "value": "00", "mask": "01", "flag": "CAMERA_STATE_DRIFT"}))];
        for m in &maps {
            let e = pin.resolve_state(m, &mut Scan::default(), &|v| Ok(v)).unwrap();
            pin.state.push(e);
        }
        pin.state_raised = std::sync::Mutex::new(vec![false; 2]);
        pin.mem.write(addr + 0xa4, &[0x07], false).unwrap();
        assert!(pin.apply_state().is_empty());
        assert_eq!(&buf[0x50..0x54], &1.0f32.to_le_bytes());
        assert_eq!(buf[0xa4], 0x06, "only the masked bit is written");
        assert!(pin.check_state().is_empty());
        // the title changes the FOV: the check rewrites it and raises the flag, every time
        pin.mem.write(addr + 0x50, &27.8f32.to_le_bytes(), false).unwrap();
        let hits = pin.check_state();
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].name.as_str(), hits[0].flag.as_str(), hits[0].onset), ("fov", "CAMERA_STATE_DRIFT", true));
        assert_eq!(&buf[0x50..0x54], &1.0f32.to_le_bytes());
        assert!(pin.check_state().is_empty());
        // the originals come back with the pin, last written first (checked through the undo plan:
        // restoring here would suspend this very process)
        let undo = pin.undo_plan();
        assert_eq!(undo.writes, vec![(addr + 0xa4, vec![0x07], None, false), (addr + 0x50, vec![0, 0, 0, 0], None, false)]);
        pin.saved.clear();
    }

    #[test]
    fn a_shots_fov_replaces_the_maps_and_comes_back() {
        let buf: Box<[u8; 0xa8]> = Box::new([0u8; 0xa8]);
        let addr = buf.as_ptr() as u64;
        let mut pin = test_pin(addr);
        // no `fov` entry yet: a shot's FOV cannot be set, the map's default needs nothing
        assert!(pin.set_fov(Some(67.0)).is_err());
        assert_eq!(pin.set_fov(None), Ok(0));
        let fov = state(serde_json::json!({"name": "fov", "at": {"frame_offset": 0x50}, "size": 4, "mode": "hold",
            "value": hex(&50.75f32.to_le_bytes()), "flag": "CAMERA_STATE_DRIFT", "fov": true}));
        let e = pin.resolve_state(&fov, &mut Scan::default(), &|v| Ok(v)).unwrap();
        pin.state.push(e);
        pin.state_raised = std::sync::Mutex::new(vec![false; 1]);
        assert!(pin.apply_state().is_empty());
        assert_eq!(&buf[0x50..0x54], &50.75f32.to_le_bytes());
        // the shot's FOV is written at once and held: the check rewrites the title's change to it
        assert_eq!(pin.set_fov(Some(67.0)), Ok(1));
        assert_eq!(&buf[0x50..0x54], &67.0f32.to_le_bytes());
        assert!(pin.check_state().is_empty(), "our own write is no drift");
        pin.mem.write(addr + 0x50, &50.75f32.to_le_bytes(), false).unwrap();
        assert_eq!(pin.check_state().len(), 1);
        assert_eq!(&buf[0x50..0x54], &67.0f32.to_le_bytes());
        // back to the map's FOV for the next shot; the original is still what the pin restores
        assert_eq!(pin.set_fov(None), Ok(1));
        assert_eq!(&buf[0x50..0x54], &50.75f32.to_le_bytes());
        assert!(pin.set_fov(Some(f32::NAN)).is_err());
        assert_eq!(pin.undo_plan().writes, vec![(addr + 0x50, vec![0, 0, 0, 0], None, false)]);
        pin.saved.clear();
        // an `fov` entry is an f32: another size is refused
        let mut bad = fov.clone();
        bad.size = 2;
        bad.value = Some("0000".into());
        assert!(bad.check().is_err());
    }

    #[test]
    fn camera_state_watches_through_a_pointer() {
        // a "director" object whose byte +0x3f6 says idle (0x13); a global pointing at it
        let obj: Box<[u8; 0x400]> = Box::new([0u8; 0x400]);
        let global: Box<u64> = Box::new(obj.as_ptr() as u64);
        let bars: Box<f32> = Box::new(0.0);
        let mut pin = test_pin(0);
        let idle = state(serde_json::json!({"name": "idle_camera", "at": {"va": format!("{:#x}", &*global as *const u64 as u64), "deref": [0x3f6]},
            "size": 1, "mode": "watch", "flag_when": "differs", "value": "11", "mask": "11", "flag": "IDLE_CAMERA_LOST", "wait": true}));
        let lb = state(serde_json::json!({"name": "letterbox", "at": {"va": format!("{:#x}", &*bars as *const f32 as u64)},
            "size": 4, "mode": "watch", "flag_when": "f32_above", "threshold": 0.01, "flag": "LETTERBOX_VISIBLE"}));
        for m in [&idle, &lb] {
            let e = pin.resolve_state(m, &mut Scan::default(), &|v| Ok(v)).unwrap();
            pin.state.push(e);
        }
        pin.state_raised = std::sync::Mutex::new(vec![false; 2]);
        let hits = pin.check_state();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].wait && hits[0].onset && hits[0].flag == "IDLE_CAMERA_LOST");
        assert!(!pin.check_state()[0].onset, "still raised: not a new onset");
        pin.mem.write(obj.as_ptr() as u64 + 0x3f6, &[0x13], false).unwrap();
        pin.mem.write(&*bars as *const f32 as u64, &0.5f32.to_le_bytes(), false).unwrap();
        let hits = pin.check_state();
        assert_eq!(hits.iter().map(|h| h.flag.as_str()).collect::<Vec<_>>(), ["LETTERBOX_VISIBLE"]);
        // a null pointer reads as unreadable (raised), never as a pass
        pin.mem.write(&*global as *const u64 as u64, &0u64.to_le_bytes(), false).unwrap();
        assert!(pin.check_state().iter().any(|h| h.name == "idle_camera" && h.detail.contains("null")));
    }

    #[test]
    fn camera_state_entries_are_validated() {
        let ok = state(serde_json::json!({"name": "a", "at": {"frame_offset": 0}, "size": 4, "mode": "hold", "value": "00000000", "flag": "CAMERA_STATE_DRIFT"}));
        assert!(ok.check().is_ok());
        let mut bad = ok.clone();
        bad.value = Some("00".into());
        assert!(bad.check().is_err());
        let mut bad = ok.clone();
        bad.at.va = Some("0x1".into());
        assert!(bad.check().is_err(), "two locations");
        let mut bad = ok.clone();
        bad.flag = "fov drift".into();
        assert!(bad.check().is_err(), "a flag code the report cannot carry");
        let mut bad = ok.clone();
        bad.mode = "watch".into();
        assert!(bad.check().is_err(), "a watch without a condition");
    }

    // ---- the signature scans' cache (the camera pin's 58 s in int1's run 20261204-093709)

    fn scan_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("gtavi-bench-scan-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn scan_cache_round_trip_follows_the_moved_image() {
        let dir = scan_dir("rt");
        let key = SigCache::key("AA11", "bb22").unwrap();
        assert_eq!(key, "game=aa11;layer=bb22");
        let mut c = SigCache::load(&dir, &key);
        assert!(c.sigs.is_empty(), "nothing on disk yet");
        c.record("01 02 ?? 04", &[0x1000_0040], (0x1000_0000, 0x1000));
        c.save(&dir).unwrap();
        assert!(SigCache::file(&dir, &key).is_file());
        let mut back = SigCache::load(&dir, &key);
        assert_eq!(back.sigs.get("01 02 ?? 04"), Some(&vec![0x40]), "kept as an offset from the image base");
        // the next run maps the image elsewhere: the same offset, its bytes checked there
        let sig = Signature::parse("01 02 ?? 04").unwrap();
        let read = |a: u64, n: usize| (a == 0x2000_0040 && n == 4).then(|| vec![1u8, 2, 9, 4]);
        assert_eq!(back.lookup("01 02 ?? 04", &sig, (0x2000_0000, 0x1000), &read), CacheLookup::Hit(vec![0x2000_0040]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_cache_is_invalidated_by_another_build_or_image() {
        let dir = scan_dir("inv");
        assert_eq!(SigCache::key("", "bb"), None, "an unknown game hash: no cache");
        assert_eq!(SigCache::key("aa", " "), None, "an unknown port hash: no cache");
        let key = SigCache::key("aa", "bb").unwrap();
        let mut c = SigCache::load(&dir, &key);
        c.record("01 02", &[0x1010], (0x1000, 0x100));
        c.save(&dir).unwrap();
        // another port build: another file, nothing reused
        assert!(SigCache::load(&dir, &SigCache::key("aa", "cc").unwrap()).sigs.is_empty());
        // a file holding another key (renamed by hand): not trusted
        std::fs::copy(SigCache::file(&dir, &key), SigCache::file(&dir, "game=aa;layer=dd")).unwrap();
        assert!(SigCache::load(&dir, "game=aa;layer=dd").sigs.is_empty());
        // an unreadable file: an empty cache, no error
        std::fs::write(SigCache::file(&dir, "game=x;layer=y"), "{not json").unwrap();
        assert!(SigCache::load(&dir, "game=x;layer=y").sigs.is_empty());
        // another image size: a miss, and the first new hit replaces the old entries
        let mut c = SigCache::load(&dir, &key);
        let sig = Signature::parse("01 02").unwrap();
        let read = |_: u64, _: usize| Some(vec![1u8, 2]);
        assert_eq!(c.lookup("01 02", &sig, (0x1000, 0x200), &read), CacheLookup::Miss);
        c.record("03 04", &[0x1020], (0x1000, 0x200));
        assert_eq!((c.image_size, c.sigs.len()), (0x200, 1));
        // a hit outside the image has no fixed offset: not kept
        c.record("05 06", &[0x9000], (0x1000, 0x200));
        c.record("07 08", &[], (0x1000, 0x200));
        assert_eq!(c.sigs.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_cache_entry_is_dropped() {
        let mut c = SigCache { schema: SigCache::SCHEMA.into(), key: "k".into(), image_size: 0x100, ..Default::default() };
        c.sigs.insert("01 02".into(), vec![0x10]);
        let sig = Signature::parse("01 02").unwrap();
        let read = |_: u64, _: usize| Some(vec![1u8, 3]);
        assert_eq!(c.lookup("01 02", &sig, (0x1000, 0x100), &read), CacheLookup::Stale);
        assert!(c.sigs.is_empty() && c.dirty, "dropped, and saved so");
        // an unreadable place is stale too, and so is one past the image's end
        c.sigs.insert("01 02".into(), vec![0x10]);
        assert_eq!(c.lookup("01 02", &sig, (0x1000, 0x100), &|_, _| None), CacheLookup::Stale);
        c.sigs.insert("01 02".into(), vec![0xff]);
        assert_eq!(c.lookup("01 02", &sig, (0x1000, 0x100), &|_, _| Some(vec![1u8, 2])), CacheLookup::Stale);
    }

    #[test]
    fn a_wrong_cached_place_falls_back_to_the_scan_then_the_cache_serves() {
        // a unique pattern in a buffer of this process, which stands for the title image
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 ^ std::process::id() as u64;
        let pat: Vec<u8> = (0..24u64).map(|i| (seed.rotate_left((i * 11) as u32) as u8) ^ (0xa5u8.wrapping_add((i as u8).wrapping_mul(37)))).collect();
        let mut buf = vec![0u8; 64 * 1024];
        buf[5000..5024].copy_from_slice(&pat);
        let text = pat.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
        let img = (buf.as_ptr() as u64, buf.len() as u64);
        let mem = ProcessMemory::open(std::process::id()).unwrap();
        let mut cache = SigCache { schema: SigCache::SCHEMA.into(), key: "k".into(), image_size: img.1, ..Default::default() };
        cache.sigs.insert(text.clone(), vec![100]); // not where the pattern is
        let mut scan = Scan { image: Some(img), cache: Some(cache), ..Default::default() };
        assert_eq!(find_cached(&mem, &text, &mut scan).unwrap(), vec![img.0 + 5000]);
        let r = scan.report.clone();
        assert_eq!((r.stale, r.scanned, r.whole_process, r.from_cache), (1, 1, 0, 0), "found in the image, not the whole process");
        assert_eq!(r.cache_word(true), "missed");
        assert_eq!(scan.cache.as_ref().unwrap().sigs[&text], vec![5000], "the entry was replaced");
        // the next run: placed from the cache, nothing scanned
        let mut next = Scan { image: Some(img), cache: scan.cache.take(), ..Default::default() };
        assert_eq!(find_cached(&mem, &text, &mut next).unwrap(), vec![img.0 + 5000]);
        assert_eq!((next.report.from_cache, next.report.scanned), (1, 0));
        assert_eq!(next.report.cache_word(true), "used");
        assert_eq!(ScanReport::default().cache_word(false), "off");
        drop(buf);
    }

    #[test]
    fn size_of_image_from_a_pe_header() {
        let mut h = vec![0u8; 0x400];
        h[0..2].copy_from_slice(b"MZ");
        h[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        h[0x80..0x84].copy_from_slice(b"PE\0\0");
        h[0x80 + 24..0x80 + 26].copy_from_slice(&[0x0b, 0x02]);
        h[0x80 + 24 + 56..0x80 + 24 + 60].copy_from_slice(&0x0123_4000u32.to_le_bytes());
        assert_eq!(pe64_size_of_image(&h), Some(0x0123_4000));
        h[0] = b'X';
        assert_eq!(pe64_size_of_image(&h), None);
    }
}

#[cfg(test)]
mod site_and_scan_tests {
    use super::*;
    use std::cell::RefCell;

    /// Fake process memory: bytes from `base`, some unreadable or unwritable.
    struct FakeMem {
        base: u64,
        bytes: RefCell<Vec<u8>>,
        unreadable: Vec<(u64, u64)>,
        unwritable: Vec<u64>,
    }

    impl FakeMem {
        fn new(base: u64, n: usize) -> FakeMem {
            FakeMem { base, bytes: RefCell::new(vec![0; n]), unreadable: vec![], unwritable: vec![] }
        }
        fn blocked(&self, a: u64, n: usize) -> bool {
            self.unreadable.iter().any(|&(lo, hi)| a < hi && a + n as u64 > lo)
        }
        fn get(&self, a: u64, n: usize) -> Vec<u8> {
            let o = (a - self.base) as usize;
            self.bytes.borrow()[o..o + n].to_vec()
        }
        fn put(&self, a: u64, d: &[u8]) {
            let o = (a - self.base) as usize;
            self.bytes.borrow_mut()[o..o + d.len()].copy_from_slice(d);
        }
        /// Readable parts of [lo, hi), as VirtualQueryEx would give them.
        fn spans(&self, lo: u64, hi: u64) -> Vec<(u64, u64)> {
            let mut out: Vec<(u64, u64)> = vec![];
            for a in lo..hi {
                if !self.blocked(a, 1) {
                    match out.last_mut() {
                        Some(l) if l.1 == a => l.1 = a + 1,
                        _ => out.push((a, a + 1)),
                    }
                }
            }
            out
        }
    }

    impl SiteMemory for FakeMem {
        fn read_bytes(&self, a: u64, n: usize) -> crate::Result<Vec<u8>> {
            if self.blocked(a, n) {
                return Err(format!("read at {a:#x} failed").into());
            }
            Ok(self.get(a, n))
        }
        fn write_bytes(&self, a: u64, d: &[u8], _code: bool) -> crate::Result<()> {
            if self.unwritable.contains(&a) {
                return Err(format!("write at {a:#x} failed").into());
            }
            self.put(a, d);
            Ok(())
        }
    }

    fn site(name: &str, addr: u64) -> Site {
        Site { name: name.into(), addr, original: vec![0x0f, 0x29], patch: vec![0x90, 0x90] }
    }

    #[test]
    fn a_failed_pin_leaves_the_written_sites_restorable() {
        let mem = FakeMem::new(0x1000, 0x40);
        let sites = [site("a", 0x1000), site("b", 0x1010)];
        for s in &sites {
            mem.put(s.addr, &s.original);
        }
        let mut mem = mem;
        mem.unwritable = vec![0x1010];
        let mut pinned = false;
        assert!(patch_sites(&mem, &sites, &mut pinned).is_err());
        assert!(pinned, "site a was written: the pin must be undoable");
        assert_eq!(mem.get(0x1000, 2), sites[0].patch);
        // the restore puts a back and leaves b (never patched) alone
        mem.unwritable.clear();
        assert!(unpatch_sites(&mem, &sites).is_empty());
        assert_eq!(mem.get(0x1000, 2), sites[0].original);
        assert_eq!(mem.get(0x1010, 2), sites[1].original);
        // nothing patched at all: not pinned
        let mut pinned = false;
        let mut other = FakeMem::new(0x1000, 0x40);
        other.unreadable = vec![(0x1000, 0x1002)];
        assert!(patch_sites(&other, &sites, &mut pinned).is_err());
        assert!(!pinned);
    }

    #[test]
    fn the_restore_tries_every_site_and_names_the_ones_left() {
        let mut mem = FakeMem::new(0x1000, 0x40);
        let sites = [site("a", 0x1000), site("b", 0x1010), site("c", 0x1020)];
        for s in &sites {
            mem.put(s.addr, &s.patch);
        }
        mem.unreadable = vec![(0x1000, 0x1002)];
        mem.unwritable = vec![0x1010];
        let errors = unpatch_sites(&mem, &sites);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].starts_with("a:") && errors[1].starts_with("b:"), "{errors:?}");
        assert_eq!(mem.get(0x1020, 2), sites[2].original, "a failure at a and b does not stop c");
        // the second try (Drop) finishes the job
        mem.unreadable.clear();
        mem.unwritable.clear();
        assert!(unpatch_sites(&mem, &sites).is_empty());
        assert!(sites.iter().all(|s| mem.get(s.addr, 2) == s.original));
    }

    #[test]
    fn the_scan_walks_a_partly_readable_chunk() {
        let base = 0x10_000u64;
        let mem = FakeMem::new(base, 256);
        let sig = Signature::exact(&[0xde, 0xad, 0xbe, 0xef]);
        // one match in a chunk with an unreadable hole, one across the 64-byte chunk border
        mem.put(base + 10, &[0xde, 0xad, 0xbe, 0xef]);
        mem.put(base + 126, &[0xde, 0xad, 0xbe, 0xef]);
        mem.put(base + 200, &[0xde, 0xad, 0xbe, 0xef]);
        let mut mem = mem;
        mem.unreadable = vec![(base + 30, base + 40), (base + 210, base + 220)];
        let read = |a: u64, n: usize| mem.read_bytes(a, n).ok();
        let spans = |lo: u64, hi: u64| mem.spans(lo, hi);
        let mut hits = scan_chunked(base, 256, &sig, 16, 64, &read, &spans);
        hits.sort();
        assert_eq!(hits, vec![base + 10, base + 126, base + 200]);
        // a match cut by the hole is no match
        mem.put(base + 28, &[0xde, 0xad, 0xbe, 0xef]);
        assert!(!scan_chunked(base, 256, &sig, 16, 64, &read, &spans).contains(&(base + 28)));
        // a match across the chunk border inside a partly readable window is still found
        mem.unreadable.push((base + 100, base + 104));
        let read = |a: u64, n: usize| mem.read_bytes(a, n).ok();
        let spans = |lo: u64, hi: u64| mem.spans(lo, hi);
        let hits = scan_chunked(base, 256, &sig, 16, 64, &read, &spans);
        assert!(hits.contains(&(base + 126)), "{hits:x?}");
    }
}
