// SPDX-License-Identifier: GPL-3.0-or-later
//! Measurement collectors: the pre-test host sampler (machine-wide, secondary context), per-process
//! memory/paging/IO/CPU of the started process, per-process GPU memory, and the optional external
//! tools (nvidia-smi from the driver install; PresentMon at a path the user gives). None of them
//! sends input, takes focus or captures the desktop.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetProcessIoCounters, GetProcessTimes, OpenProcess, IO_COUNTERS, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::pdh::Pdh;
use crate::sysinfo::memory_status;
use crate::util::{epoch_s, run_hidden, OwnedHandle};

const MIB: f64 = (1u64 << 20) as f64;

// ------------------------------------------------------------------ registry of collectors

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectorInfo {
    pub name: String,
    /// implemented | stub
    pub implementation: String,
    pub source: String,
    pub interval_s: Option<f64>,
    pub external_tool: Option<String>,
    pub default_on: bool,
}

pub fn registry() -> Vec<CollectorInfo> {
    let c = |n: &str, st: &str, src: &str, iv: Option<f64>, tool: Option<&str>, on: bool| CollectorInfo {
        name: n.into(),
        implementation: st.into(),
        source: src.into(),
        interval_s: iv,
        external_tool: tool.map(|s| s.into()),
        default_on: on,
    };
    vec![
        c("host_state", "implemented", "GlobalMemoryStatusEx + PDH counters", Some(1.0), None, true),
        c("process_memory", "implemented", "GetProcessMemoryInfo + system process list + GetProcessIoCounters", Some(1.0), None, true),
        c("gpu_process_memory", "implemented", "PDH GPU Process Memory", Some(1.0), None, true),
        c("layer_frame_log", "implemented", "port per-frame CSV (adapter profile frame_log)", None, None, true),
        c("nvidia_smi", "implemented", "nvidia-smi --query-gpu", Some(1.0), Some("nvidia-smi"), false),
        c("gpu_engine", "implemented", "PDH GPU Engine utilisation of the game PID", Some(1.0), None, true),
        c("presentmon", "implemented", "PresentMon CSV (runner only; the CSV is read by bench-core)", None, Some("PresentMon"), false),
        c("present_etw", "implemented", "ETW real-time session: DXGI, DxgKrnl and Win32k present events of the game PID", None, None, false),
        c("shader_compiles", "stub", "port log pattern", None, None, true),
        c("video", "implemented", "Windows Graphics Capture of the game window, Media Foundation H.264", None, None, true),
    ]
}

// ------------------------------------------------------------------ pre-test host state

pub const HOST_COUNTERS: &[(&str, &str)] = &[
    ("cpu_total", r"\Processor(_Total)\% Processor Time"),
    ("cpu_cores", r"\Processor(*)\% Processor Time"),
    ("disk_read", r"\PhysicalDisk(*)\Disk Read Bytes/sec"),
    ("disk_write", r"\PhysicalDisk(*)\Disk Write Bytes/sec"),
    ("disk_queue", r"\PhysicalDisk(*)\Current Disk Queue Length"),
    ("gpu_engine", r"\GPU Engine(*)\Utilization Percentage"),
    ("gpu_dedicated", r"\GPU Adapter Memory(*)\Dedicated Usage"),
    ("proc_cpu", r"\Process(*)\% Processor Time"),
    ("proc_private_ws", r"\Process(*)\Working Set - Private"),
];

/// One machine-wide sample (process names only).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostSample {
    pub t: f64,
    pub available_physical_mib: Option<f64>,
    pub commit_headroom_mib: Option<f64>,
    pub cpu_total_pct: Option<f64>,
    pub cpu_core_pct: BTreeMap<String, f64>,
    pub gpu_3d_utilisation_pct: Option<f64>,
    pub gpu_dedicated_in_use_mib: Option<f64>,
    pub disk_read_bytes_per_s: BTreeMap<String, f64>,
    pub disk_write_bytes_per_s: BTreeMap<String, f64>,
    pub disk_queue: BTreeMap<String, f64>,
    pub top_cpu: Vec<(String, f64)>,
    pub top_private_ws_mib: Vec<(String, f64)>,
}

pub fn host_pdh() -> crate::Result<Pdh> {
    Pdh::new(&HOST_COUNTERS.iter().map(|c| c.1).collect::<Vec<_>>())
}

pub fn host_sample(pdh: &Pdh) -> HostSample {
    let r = pdh.read();
    let get = |k: &str| HOST_COUNTERS.iter().find(|c| c.0 == k).and_then(|c| r.get(c.1));
    let inst = |k: &str| get(k).map(|x| x.instances()).unwrap_or_default();
    let ms = memory_status();
    let cores: BTreeMap<String, f64> = inst("cpu_cores").into_iter().filter(|(k, _)| k != "_Total").collect();
    let engines = inst("gpu_engine");
    let eng3d: f64 = engines.iter().filter(|(k, _)| k.ends_with("engtype_3D")).map(|(_, v)| v).sum();
    let nproc = cores.len().max(1) as f64;
    let mut procs: Vec<(String, f64)> = inst("proc_cpu").into_iter().filter(|(k, _)| k != "_Total" && k != "Idle").map(|(k, v)| (k, v / nproc)).collect();
    procs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    procs.truncate(5);
    let mut ws: Vec<(String, f64)> = inst("proc_private_ws").into_iter().filter(|(k, _)| k != "_Total").map(|(k, v)| (k, v / MIB)).collect();
    ws.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ws.truncate(5);
    let disks = |k: &str| inst(k).into_iter().filter(|(k, _)| k != "_Total").collect::<BTreeMap<_, _>>();
    let gd = inst("gpu_dedicated");
    HostSample {
        t: epoch_s(),
        available_physical_mib: ms.map(|m| m.avail_phys as f64 / MIB),
        commit_headroom_mib: ms.map(|m| m.commit_avail as f64 / MIB),
        cpu_total_pct: get("cpu_total").and_then(|x| x.single()),
        cpu_core_pct: cores,
        gpu_3d_utilisation_pct: (!engines.is_empty()).then(|| eng3d.min(100.0)),
        gpu_dedicated_in_use_mib: (!gd.is_empty()).then(|| gd.values().sum::<f64>() / MIB),
        disk_read_bytes_per_s: disks("disk_read"),
        disk_write_bytes_per_s: disks("disk_write"),
        disk_queue: disks("disk_queue"),
        top_cpu: procs,
        top_private_ws_mib: ws,
    }
}

/// Physical disk number -> the letters of the volumes on it ("F:"), from each lettered volume's
/// disk extents. PDH names a physical disk "2" when it cannot say its letters; the pretest adds them.
pub fn disk_letters() -> BTreeMap<u32, Vec<String>> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{CreateFileW, GetLogicalDrives, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::Ioctl::VOLUME_DISK_EXTENTS;
    // CTL_CODE(IOCTL_VOLUME_BASE, 0, METHOD_BUFFERED, FILE_ANY_ACCESS) (winioctl.h)
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    use windows::Win32::System::IO::DeviceIoControl;
    let mut out: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = format!("{}:", (b'A' + i as u8) as char);
        // fixed volumes only: a network, removable or optical letter can block for seconds
        let root: Vec<u16> = format!("{letter}\\").encode_utf16().chain([0]).collect();
        if unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 {
            continue; // DRIVE_FIXED
        }
        let wide: Vec<u16> = format!(r"\\.\{letter}").encode_utf16().chain([0]).collect();
        // no access rights asked: enough for the extents query, never touches the volume's data
        let Ok(h) = (unsafe { CreateFileW(PCWSTR(wide.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) })
        else { continue };
        let h = OwnedHandle(h);
        let mut buf = vec![0u64; 64];
        let mut got = 0u32;
        let ok = unsafe {
            DeviceIoControl(h.0, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None, 0, Some(buf.as_mut_ptr() as *mut _), (buf.len() * 8) as u32, Some(&mut got), None)
        }.is_ok();
        if !ok {
            continue;
        }
        let ext = buf.as_ptr() as *const VOLUME_DISK_EXTENTS;
        let n = unsafe { (*ext).NumberOfDiskExtents } as usize;
        let first = unsafe { std::ptr::addr_of!((*ext).Extents) } as *const windows::Win32::System::Ioctl::DISK_EXTENT;
        for k in 0..n.min(16) {
            let d = unsafe { (*first.add(k)).DiskNumber };
            let v = out.entry(d).or_default();
            if !v.contains(&letter) {
                v.push(letter.clone());
            }
        }
    }
    out
}

/// A PDH physical-disk instance name with its letters: "2" -> "2 F:"; names that already carry
/// letters ("0 C:") are kept.
pub fn disk_name_with_letters(instance: &str, letters: &BTreeMap<u32, Vec<String>>) -> String {
    let mut parts = instance.split_whitespace();
    let num = parts.next().and_then(|n| n.parse::<u32>().ok());
    match (num, parts.next()) {
        (Some(n), None) => match letters.get(&n).filter(|l| !l.is_empty()) {
            Some(l) => format!("{n} {}", l.join(" ")),
            None => instance.to_string(),
        },
        _ => instance.to_string(),
    }
}

/// Sample the host for `seconds` before a launch (reads counters only). bench-core summarises the
/// samples (median/peak; lowest for headroom) exactly as `collectors.summarize_pretest` did.
pub fn pretest_samples(seconds: f64, interval_s: f64) -> crate::Result<Vec<HostSample>> {
    pretest_samples_with(seconds, interval_s, &mut |_, _| {})
}

/// [`pretest_samples`] with a callback after each sample (the sample, seconds since the start), so
/// the caller can show progress: the window is never silent.
pub fn pretest_samples_with(seconds: f64, interval_s: f64, tick: &mut dyn FnMut(&HostSample, f64)) -> crate::Result<Vec<HostSample>> {
    let pdh = host_pdh()?;
    let mut out = Vec::new();
    let start = std::time::Instant::now();
    let end = start + std::time::Duration::from_secs_f64(seconds);
    std::thread::sleep(std::time::Duration::from_secs_f64(interval_s.min(1.0)));
    while std::time::Instant::now() < end {
        let s = host_sample(&pdh);
        tick(&s, start.elapsed().as_secs_f64());
        out.push(s);
        std::thread::sleep(std::time::Duration::from_secs_f64(interval_s));
    }
    Ok(out)
}

// ------------------------------------------------------------------ per-process memory

/// PROCESS_MEMORY_COUNTERS_EX2 (Windows 10 1809+).
#[repr(C)]
#[derive(Default)]
struct PmcEx2 {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
    private_working_set_size: usize,
    shared_commit_usage: u64,
}

/// One per-process sample (bytes and cumulative counts). Scope: exactly the PID given.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProcessSample {
    pub epoch: f64,
    pub pid: u32,
    pub working_set: u64,
    pub private_working_set: u64,
    /// Private commit (Private Bytes / PrivateUsage).
    pub private_bytes: u64,
    pub shared_commit: u64,
    pub peak_working_set: u64,
    /// All page faults (soft and hard): a churn signal only.
    pub page_faults: u64,
    /// Cumulative hard faults from the system process list (None if unreadable).
    pub hard_faults: Option<u64>,
    pub io_read_bytes: Option<u64>,
    pub io_write_bytes: Option<u64>,
    /// Kernel + user CPU time, seconds (cumulative; divide deltas by wall time and cores for %).
    pub cpu_time_s: Option<f64>,
    /// Host context only, not the game's usage.
    pub host_available_mib: Option<f64>,
}

/// The `procmem.csv` header the Python tool wrote (kept for report compatibility).
pub const PROCMEM_HEADER: &str = "epoch,working_set,private_working_set,private_bytes,shared_commit,page_faults,host_pages_input_s,host_page_reads_s,host_available_mb,proc_hard_faults,io_read_bytes,io_write_bytes";

impl ProcessSample {
    pub fn csv_row(&self) -> String {
        let o = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_default();
        format!(
            "{:.3},{},{},{},{},{},,,{},{},{},{}",
            self.epoch,
            self.working_set,
            self.private_working_set,
            self.private_bytes,
            self.shared_commit,
            self.page_faults,
            self.host_available_mib.map(|v| format!("{v:.0}")).unwrap_or_default(),
            o(self.hard_faults),
            o(self.io_read_bytes),
            o(self.io_write_bytes)
        )
    }
}

/// A query handle on one process (PROCESS_QUERY_LIMITED_INFORMATION; read-only).
pub struct ProcessProbe {
    pid: u32,
    h: OwnedHandle,
}

impl ProcessProbe {
    pub fn open(pid: u32) -> crate::Result<ProcessProbe> {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }?;
        Ok(ProcessProbe { pid, h: OwnedHandle(h) })
    }

    pub fn handle(&self) -> HANDLE {
        self.h.0
    }

    pub fn sample(&self) -> Option<ProcessSample> {
        let mut m = PmcEx2 { cb: std::mem::size_of::<PmcEx2>() as u32, ..Default::default() };
        unsafe { GetProcessMemoryInfo(self.h.0, &mut m as *mut PmcEx2 as *mut PROCESS_MEMORY_COUNTERS, m.cb) }.ok()?;
        let mut io = IO_COUNTERS::default();
        let has_io = unsafe { GetProcessIoCounters(self.h.0, &mut io) }.is_ok();
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let cpu = unsafe { GetProcessTimes(self.h.0, &mut c, &mut e, &mut k, &mut u) }.ok().map(|_| {
            let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
            ft(k) + ft(u)
        });
        Some(ProcessSample {
            epoch: epoch_s(),
            pid: self.pid,
            working_set: m.working_set_size as u64,
            private_working_set: m.private_working_set_size as u64,
            private_bytes: m.private_usage as u64,
            shared_commit: m.shared_commit_usage,
            peak_working_set: m.peak_working_set_size as u64,
            page_faults: m.page_fault_count as u64,
            hard_faults: hard_faults(self.pid),
            io_read_bytes: has_io.then_some(io.ReadTransferCount),
            io_write_bytes: has_io.then_some(io.WriteTransferCount),
            cpu_time_s: cpu,
            host_available_mib: memory_status().map(|m| m.avail_phys as f64 / MIB),
        })
    }
}

#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut core::ffi::c_void, len: u32, ret: *mut u32) -> i32;
}

/// Cumulative hard faults of `pid` from SYSTEM_PROCESS_INFORMATION (no handle to the process).
/// x64 offsets: NextEntryOffset 0, HardFaultCount 16, UniqueProcessId 80.
pub fn hard_faults(pid: u32) -> Option<u64> {
    let mut size: usize = 4 << 20;
    let buf = loop {
        let mut buf = vec![0u64; size / 8];
        let mut need: u32 = 0;
        let st = unsafe { NtQuerySystemInformation(5, buf.as_mut_ptr() as *mut _, (buf.len() * 8) as u32, &mut need) };
        if st == 0xC000_0004u32 as i32 {
            size = (need as usize).max(size) * 2;
            continue;
        }
        if st < 0 {
            return None;
        }
        break buf;
    };
    let raw = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len() * 8) };
    let mut at = 0usize;
    loop {
        let rd = |o: usize, n: usize| -> Option<u64> {
            let s = raw.get(at + o..at + o + n)?;
            let mut b = [0u8; 8];
            b[..n].copy_from_slice(s);
            Some(u64::from_le_bytes(b))
        };
        if rd(80, 8)? == pid as u64 {
            return rd(16, 4);
        }
        let next = rd(0, 4)? as usize;
        if next == 0 {
            return None;
        }
        at += next;
    }
}

// ------------------------------------------------------------------ per-process GPU memory

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuProcessSample {
    pub epoch: f64,
    pub dedicated_bytes: Option<f64>,
    pub shared_bytes: Option<f64>,
    /// GPU adapters/instances that reported the process.
    pub instances: usize,
}

/// PDH "GPU Process Memory(pid_<pid>_*)" dedicated and shared usage for one process.
pub struct GpuProcessMemory {
    pdh: Pdh,
    ded: String,
    sha: String,
}

impl GpuProcessMemory {
    pub fn new(pid: u32) -> crate::Result<Self> {
        let ded = format!(r"\GPU Process Memory(pid_{pid}_*)\Dedicated Usage");
        let sha = format!(r"\GPU Process Memory(pid_{pid}_*)\Shared Usage");
        Ok(GpuProcessMemory { pdh: Pdh::new(&[&ded, &sha])?, ded, sha })
    }

    pub fn sample(&self) -> GpuProcessSample {
        let r = self.pdh.read();
        let d = r.get(&self.ded).map(|x| x.instances()).unwrap_or_default();
        let s = r.get(&self.sha).map(|x| x.instances()).unwrap_or_default();
        GpuProcessSample {
            epoch: epoch_s(),
            dedicated_bytes: (!d.is_empty()).then(|| d.values().sum()),
            shared_bytes: (!s.is_empty()).then(|| s.values().sum()),
            instances: d.len().max(s.len()),
        }
    }
}

// ------------------------------------------------------------------ per-process GPU engine use

/// One per-process GPU engine sample: the busiest engine of each kind, percent (PDH "GPU Engine",
/// the counters Task Manager's GPU columns read). None: the process had no engine of that kind.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuEngineSample {
    pub epoch: f64,
    pub engine_3d_pct: Option<f64>,
    pub compute_pct: Option<f64>,
    pub copy_pct: Option<f64>,
    pub video_decode_pct: Option<f64>,
    pub video_encode_pct: Option<f64>,
    /// the busiest engine of any kind
    pub busiest_pct: Option<f64>,
    /// engine instances that reported the process
    pub engines: usize,
}

/// The `gpuengine.csv` header.
pub const GPUENGINE_HEADER: &str = "epoch,engine_3d_pct,compute_pct,copy_pct,video_decode_pct,video_encode_pct,busiest_pct,engines";

impl GpuEngineSample {
    pub fn csv_row(&self) -> String {
        let o = |v: Option<f64>| v.map(|x| format!("{x:.1}")).unwrap_or_default();
        format!("{:.3},{},{},{},{},{},{},{}", self.epoch, o(self.engine_3d_pct), o(self.compute_pct), o(self.copy_pct),
                o(self.video_decode_pct), o(self.video_encode_pct), o(self.busiest_pct), self.engines)
    }
}

/// Group "GPU Engine" instances (`pid_<pid>_luid_<hi>_<lo>_phys_<n>_eng_<n>_engtype_<kind>`) by engine
/// kind: 3D, Compute (Compute_N, Cuda), Copy, VideoDecode, VideoEncode; each kind's value is its
/// busiest engine (an engine's own value is capped at 100). Instances of other processes are ignored.
pub fn engine_summary(pid: u32, inst: &BTreeMap<String, f64>) -> GpuEngineSample {
    let prefix = format!("pid_{pid}_");
    let mut s = GpuEngineSample { epoch: epoch_s(), ..Default::default() };
    let up = |slot: &mut Option<f64>, v: f64| *slot = Some(slot.map_or(v, |x: f64| x.max(v)));
    for (name, v) in inst {
        if !name.starts_with(&prefix) {
            continue;
        }
        let Some(kind) = name.rsplit_once("_engtype_").map(|x| x.1) else { continue };
        let v = v.clamp(0.0, 100.0);
        s.engines += 1;
        let k = kind.to_ascii_lowercase();
        if k == "3d" {
            up(&mut s.engine_3d_pct, v);
        } else if k.starts_with("compute") || k == "cuda" {
            up(&mut s.compute_pct, v);
        } else if k == "copy" {
            up(&mut s.copy_pct, v);
        } else if k == "videodecode" {
            up(&mut s.video_decode_pct, v);
        } else if k == "videoencode" {
            up(&mut s.video_encode_pct, v);
        }
        up(&mut s.busiest_pct, v);
    }
    s
}

/// PDH "GPU Engine(pid_<pid>_*)\Utilization Percentage" for one process (a rate: the first
/// reading after opening covers the time since [`GpuEngineProcess::new`]).
pub struct GpuEngineProcess {
    pid: u32,
    pdh: Pdh,
    path: String,
}

impl GpuEngineProcess {
    pub fn new(pid: u32) -> crate::Result<Self> {
        let path = format!(r"\GPU Engine(pid_{pid}_*)\Utilization Percentage");
        let pdh = Pdh::new(&[&path])?;
        if pdh.paths().is_empty() {
            return Err("the GPU Engine performance counters are not available".into());
        }
        Ok(GpuEngineProcess { pid, pdh, path })
    }

    pub fn sample(&self) -> GpuEngineSample {
        let r = self.pdh.read();
        engine_summary(self.pid, &r.get(&self.path).map(|x| x.instances()).unwrap_or_default())
    }
}

// ------------------------------------------------------------------ nvidia-smi (optional)

pub const NVSMI_FIELDS: &[&str] = &["utilization.gpu", "clocks.gr", "clocks.mem", "temperature.gpu", "power.draw", "memory.used", "memory.total"];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NvSmiRow {
    pub gpu_util_pct: Option<f64>,
    pub gpu_clock_mhz: Option<f64>,
    pub mem_clock_mhz: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub gpu_power_w: Option<f64>,
    pub vram_used_mib: Option<f64>,
    pub vram_total_mib: Option<f64>,
}

/// Rows of `nvidia-smi --query-gpu=<NVSMI_FIELDS> --format=csv,noheader,nounits` ("[N/A]" -> None).
pub fn parse_nvidia_smi(text: &str) -> Vec<NvSmiRow> {
    text.lines()
        .filter_map(|l| {
            let v: Vec<Option<f64>> = l.split(',').map(|x| x.trim().parse::<f64>().ok()).collect();
            (v.len() == NVSMI_FIELDS.len()).then(|| NvSmiRow {
                gpu_util_pct: v[0],
                gpu_clock_mhz: v[1],
                mem_clock_mhz: v[2],
                gpu_temp_c: v[3],
                gpu_power_w: v[4],
                vram_used_mib: v[5],
                vram_total_mib: v[6],
            })
        })
        .collect()
}

/// One nvidia-smi query (windowless); empty when the tool is missing or fails.
pub fn nvidia_smi_once(exe: &str) -> Vec<NvSmiRow> {
    let q = format!("--query-gpu={}", NVSMI_FIELDS.join(","));
    match run_hidden(exe, &[&q, "--format=csv,noheader,nounits"], std::time::Duration::from_secs(10)) {
        Some((0, out)) => parse_nvidia_smi(&out),
        _ => Vec::new(),
    }
}

// ------------------------------------------------------------------ PresentMon (external tool)

/// Default arguments for PresentMon 2.x; `{pid}` and `{csv}` are replaced.
/// `--qpc_time` writes CPUStartTime as performance-counter ticks, which [`qpc_now`] places on the
/// harness clock exactly.
pub const PRESENTMON_ARGS: &[&str] = &[
    "--process_id", "{pid}", "--output_file", "{csv}", "--no_console_stats", "--stop_existing_session", "--session_name", "gtavi-bench",
    "--qpc_time",
];

/// (QueryPerformanceCounter ticks, ticks per second) now.
pub fn qpc_now() -> (i64, i64) {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (c, f)
}

// ------------------------------------------------------------------ finding the user's own tools

/// Where an external tool was found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolFound {
    pub path: PathBuf,
    /// "config" (the user's path), "path" (on PATH) or "driver" (the NVIDIA driver's own folder).
    pub how: String,
}

/// Why PresentMon is not used when no path is set (1.0.27): a plain fact, nothing to fix.
pub const PRESENTMON_NOT_SET: &str = "no path set in config.toml ([collectors] presentmon_path); Bench measures the presents itself";

/// The user's PresentMon, only from the configured path (an exe, or a folder holding one whose
/// name starts with "PresentMon": PresentMon.exe, PresentMon-2.3.0-x64.exe...). Since 1.0.27 PATH is
/// not searched: Bench's own present capture measures the same presents with the same rights
/// (administrator or Performance Log Users), so PresentMon is only an opt-in alternative.
/// Never downloaded or bundled. Err: why it is not used.
pub fn find_presentmon(configured: &str) -> std::result::Result<ToolFound, String> {
    if configured.trim().trim_matches('"').is_empty() {
        return Err(PRESENTMON_NOT_SET.to_string());
    }
    find_tool(configured, "PresentMon", &|n: &str| { let n = n.to_ascii_lowercase(); n.starts_with("presentmon") && n.ends_with(".exe") }, &[])
}

/// The user's nvidia-smi: the configured path, else PATH, else the driver's own copies
/// (`%SystemRoot%\System32`, `%ProgramFiles%\NVIDIA Corporation\NVSMI`). Never bundled. Without a
/// configured path the search runs once per Bench process (1.0.27; it ran at every start).
pub fn find_nvidia_smi(configured: &str) -> std::result::Result<ToolFound, String> {
    static FOUND: std::sync::OnceLock<std::result::Result<ToolFound, String>> = std::sync::OnceLock::new();
    let search = || {
        let mut extra = vec![];
        if let Some(r) = std::env::var_os("SystemRoot") {
            extra.push(PathBuf::from(r).join("System32"));
        }
        if let Some(p) = std::env::var_os("ProgramFiles") {
            extra.push(PathBuf::from(p).join("NVIDIA Corporation").join("NVSMI"));
        }
        find_tool(configured, "nvidia-smi", &|n: &str| n.eq_ignore_ascii_case("nvidia-smi.exe"), &extra)
    };
    if !configured.trim().trim_matches('"').is_empty() {
        return search();
    }
    FOUND.get_or_init(search).clone()
}

fn find_tool(configured: &str, label: &str, matches: &dyn Fn(&str) -> bool, extra_dirs: &[PathBuf]) -> std::result::Result<ToolFound, String> {
    // 1.0.26: the name is checked before the file is looked at (`is_file` opens each file: it was
    // asked of every file in every PATH folder, System32's thousands included, at the measured
    // pass's start; that start took 13 to 26 s on PCs whose file cache a large port had filled)
    let in_dir = |d: &Path| -> Option<PathBuf> {
        let mut hits: Vec<PathBuf> = std::fs::read_dir(d).ok()?.filter_map(|e| e.ok())
            .filter(|e| matches(&e.file_name().to_string_lossy())).map(|e| e.path())
            .filter(|p| p.is_file()).collect();
        hits.sort();
        hits.pop() // the highest version name sorts last
    };
    let c = configured.trim().trim_matches('"');
    if !c.is_empty() {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Ok(ToolFound { path: p, how: "config".into() });
        }
        if p.is_dir() {
            if let Some(x) = in_dir(&p) {
                return Ok(ToolFound { path: x, how: "config".into() });
            }
        }
        return Err(format!("the configured {label} path does not exist or holds no {label} executable"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&path) {
            if let Some(x) = in_dir(&d) {
                return Ok(ToolFound { path: x, how: "path".into() });
            }
        }
    }
    for d in extra_dirs {
        if let Some(x) = in_dir(d) {
            return Ok(ToolFound { path: x, how: "driver".into() });
        }
    }
    Err(format!("{label} is not installed (not on PATH, and no path is set in config.toml)"))
}

/// A PresentMon capture of one process; stopped (killed: PresentMon flushes per line) on `stop`.
pub struct PresentMon {
    child: std::process::Child,
    pub csv: PathBuf,
}

impl PresentMon {
    /// Start the user-supplied PresentMon on `pid`, writing `csv`. `args`: None for [`PRESENTMON_ARGS`].
    pub fn start(exe: &Path, pid: u32, csv: &Path, args: Option<&[String]>) -> crate::Result<PresentMon> {
        use std::os::windows::process::CommandExt;
        let default: Vec<String> = PRESENTMON_ARGS.iter().map(|s| s.to_string()).collect();
        let args: Vec<String> = args.map(|a| a.to_vec()).unwrap_or(default).iter()
            .map(|a| a.replace("{pid}", &pid.to_string()).replace("{csv}", &csv.to_string_lossy()))
            .collect();
        let child = std::process::Command::new(exe)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()?;
        Ok(PresentMon { child, csv: csv.to_path_buf() })
    }

    /// `Some(code)` when PresentMon has already exited (for example without the rights to start an
    /// event trace session: administrator or Performance Log Users).
    pub fn exited(&mut self) -> Option<i32> {
        self.child.try_wait().ok().flatten().map(|st| st.code().unwrap_or(-1))
    }

    pub fn stop(mut self) -> crate::Result<PathBuf> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(self.csv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_names_get_their_letters() {
        let mut m = BTreeMap::new();
        m.insert(2u32, vec!["F:".to_string(), "G:".to_string()]);
        assert_eq!(disk_name_with_letters("2", &m), "2 F: G:");
        assert_eq!(disk_name_with_letters("0 C:", &m), "0 C:");
        assert_eq!(disk_name_with_letters("3", &m), "3");
        // the machine's own disks: the system volume sits on some physical disk
        let l = disk_letters();
        assert!(l.values().any(|v| v.iter().any(|d| std::path::Path::new(&format!("{d}/Windows")).is_dir())), "{l:?}");
    }

    #[test]
    fn presentmon_is_used_only_from_a_configured_path() {
        // no path set: not searched on PATH, a plain reason (1.0.27)
        assert_eq!(find_presentmon(""), Err(PRESENTMON_NOT_SET.to_string()));
        assert_eq!(find_presentmon("  \"\" "), Err(PRESENTMON_NOT_SET.to_string()));
        // a configured folder holding one: found there
        let d = std::env::temp_dir().join(format!("gtavi-bench-pm-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("PresentMon-2.3.0-x64.exe"), b"MZ").unwrap();
        let f = find_presentmon(&d.to_string_lossy()).unwrap();
        assert_eq!((f.how.as_str(), f.path.file_name().unwrap().to_string_lossy().into_owned()), ("config", "PresentMon-2.3.0-x64.exe".to_string()));
        assert!(find_presentmon(&d.join("missing").to_string_lossy()).unwrap_err().contains("configured PresentMon path"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nvsmi_parse() {
        let r = parse_nvidia_smi("45, 1800, 9501, 61, 210.5, 6000, 12288\n[N/A], 1, 2, 3, 4, 5, 6\nbad\n");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].gpu_power_w, Some(210.5));
        assert_eq!(r[1].gpu_util_pct, None);
    }

    #[test]
    fn own_process_sample() {
        let p = ProcessProbe::open(std::process::id()).unwrap();
        let s = p.sample().unwrap();
        assert!(s.working_set > 0 && s.private_bytes > 0);
        assert!(s.hard_faults.is_some());
        assert!(s.cpu_time_s.unwrap() >= 0.0);
        assert_eq!(s.csv_row().split(',').count(), PROCMEM_HEADER.split(',').count());
        let g = GpuProcessMemory::new(std::process::id()).unwrap().sample();
        assert!(g.dedicated_bytes.unwrap_or(0.0) >= 0.0);
    }

    #[test]
    fn gpu_engine_instances_grouped_by_kind() {
        let mut m = BTreeMap::new();
        for (k, v) in [("pid_42_luid_0x00000000_0x0000D1A3_phys_0_eng_0_engtype_3D", 61.5),
                       ("pid_42_luid_0x00000000_0x0000D1A3_phys_0_eng_1_engtype_Copy", 3.0),
                       ("pid_42_luid_0x00000000_0x0000D1A3_phys_0_eng_2_engtype_Copy", 12.0),
                       ("pid_42_luid_0x00000000_0x0000D1A3_phys_0_eng_5_engtype_Compute_0", 140.0),
                       ("pid_42_luid_0x00000000_0x0000D1A3_phys_0_eng_7_engtype_VideoDecode", 0.0),
                       ("pid_42_luid_0x00000000_0x0000D1A3_phys_0_eng_9_engtype_Graphics_1", 1.0),
                       ("pid_420_luid_0x00000000_0x0000D1A3_phys_0_eng_0_engtype_3D", 99.0),
                       ("pid_42_luid_0x00000000_0x0000D1A3_phys_0_eng_3", 50.0)] {
            m.insert(k.to_string(), v);
        }
        let s = engine_summary(42, &m);
        assert_eq!((s.engine_3d_pct, s.copy_pct, s.compute_pct, s.video_decode_pct, s.video_encode_pct), (Some(61.5), Some(12.0), Some(100.0), Some(0.0), None));
        assert_eq!((s.busiest_pct, s.engines), (Some(100.0), 6));
        assert_eq!(s.csv_row().split(',').count(), GPUENGINE_HEADER.split(',').count());
        assert_eq!(engine_summary(7, &m).engines, 0);
        // the live counters for this test process (it may own no engine: zero instances is fine)
        let g = GpuEngineProcess::new(std::process::id()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(g.sample().busiest_pct.unwrap_or(0.0) <= 100.0);
    }

    #[test]
    fn host_sample_reads() {
        let p = host_pdh().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(250));
        let s = host_sample(&p);
        assert!(s.available_physical_mib.unwrap() > 0.0);
        assert!(s.cpu_total_pct.is_some());
    }
}
