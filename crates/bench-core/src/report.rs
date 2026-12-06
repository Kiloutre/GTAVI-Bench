// SPDX-License-Identifier: GPL-3.0-or-later
//! Build a `gtavi-bench/report/1.5.0` document from a recorded run and its definitions, validate it
//! (JSON Schema + semantic checks), port of report.py and validate.py.

use crate::defs::{self, Loaded, Source};
use crate::layers::{self, Profile};
use crate::pyfmt::{fixed, median, num, opt_num, py_str, pysum, round, truthy};
use crate::runfolder::RunData;
use crate::shadercache::compiles_in;
use crate::stats::{empty_stats, framegen_stats, frame_stats, series_stat, summary_stats, FrameStats, SeriesStat, STATS_DEFINITIONS};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

pub const SCHEMA_ID: &str = "gtavi-bench/report/1.6.0";
/// Earlier report versions, checked against `schema/report-1.4.schema.json`.
pub const OLD_SCHEMA_IDS: [&str; 4] = ["gtavi-bench/report/1.1.0", "gtavi-bench/report/1.2.0", "gtavi-bench/report/1.3.0", "gtavi-bench/report/1.4.0"];
/// The program's version, from the one place it is set: `[workspace.package] version`.
pub const GENERATOR_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The run set some of the port's own switches (`launch --port-env`): it did not run as it ships.
pub const FLAG_PORT_SWITCHES: &str = "PORT_SWITCHES_SET";
/// 1.0.19: Bench's own present capture lost events or could not trace some presents (run.json
/// `external_tools.present_etw.warning`); its frames are kept.
pub const FLAG_PRESENT_EVENTS_GAP: &str = "PRESENT_EVENTS_GAP";
/// 1.0.19: the camera or clock pin was not fully undone after the run (event `camera-restore`).
pub const FLAG_CAMERA_NOT_RESTORED: &str = "CAMERA_NOT_RESTORED";
/// Run folders from 1.0.22 to 1.0.24 only: Bench stopped the port on low memory (event
/// `commit-guard-stop`). Removed in 1.0.25; read back, never made.
pub const FLAG_COMMIT_GUARD_STOP: &str = "COMMIT_GUARD_STOP";
const GIB: f64 = (1u64 << 30) as f64;
const HOST_CPU_WARN_PCT: f64 = 90.0;
const DISK_BUSY_WARN_PCT: f64 = 50.0;
const LOG_GAP_S: f64 = 2.0;
const SAMPLE_GAP_FACTOR: f64 = 3.0;
const CAMERA_DEV_EPS: f64 = 1e-4;
const TIMING_TOLERANCE_S: f64 = 0.05;
const READY_DRAWS: f64 = 1000.0;
/// A frame this long (ms) in a measured window makes the shot not ready (defect 30, Run 13).
pub const SHOT_STALL_MS: f64 = 2000.0;
/// Flags from the title's idle camera (IDLE_CAMERA_ACTIVE, IDLE_CAMERA_NOT_ACTIVE, a map's own):
/// information only, never on the card, never in the score (owner, 2026-12-04).
pub const IDLE_CAMERA_PREFIX: &str = "IDLE_CAMERA";
/// A frame still in progress at a window's end belongs to the window too when at least this much
/// of it lies inside (a hitch: int1, 2026-12-04, a 14.9 s frame began 7 s before a shot's end and
/// was counted nowhere).
pub const TAIL_FRAME_MIN_S: f64 = 0.1;

/// Frame `f` (present time, ms) belongs to [a, b): presented inside it, or still in progress at
/// its end with at least [`TAIL_FRAME_MIN_S`] of it inside the window.
pub fn frame_in(f: &(f64, f64), a: f64, b: f64) -> bool {
    (a <= f.0 && f.0 < b) || (f.0 >= b && b - (f.0 - f.1 / 1000.0).max(a) >= TAIL_FRAME_MIN_S)
}

/// [`frame_in`] where a frame counts in one measured window at most: the tail rule (a frame in
/// progress at the window's end) does not apply when the frame presents inside one of `measured`
/// (stillstall, 2026-12-04: a 10 s stall presented 3.3 s into a shot was also the settle before
/// it's tail frame). A stall that presents in an unmeasured segment or after the last one still
/// counts in the measured window where it was under way.
pub fn frame_in_once(f: &(f64, f64), a: f64, b: f64, measured: &[(f64, f64)]) -> bool {
    (a <= f.0 && f.0 < b) || (frame_in(f, a, b) && !measured.iter().any(|(x, y)| *x <= f.0 && f.0 < *y))
}

/// 1.0.23: the measured shots in which Bench's present events (the frame-time source) have fewer
/// than 2 presents, in words for PRESENT_EVENTS_GAP; None when every shot has them. `frames`: the
/// present events as (present time, ms); `windows`: (shot id, start, end) of the measured shots.
/// A 1.0.22 MiniVI run had 11 presents, all 10 s before its first shot (its session was stopped
/// from outside), and the warning said only "1 of 11 presents could not be followed".
pub fn present_shortfall(frames: &[(f64, f64)], windows: &[(String, f64, f64)]) -> Option<String> {
    let mw: Vec<(f64, f64)> = windows.iter().map(|(_, a, b)| (*a, *b)).collect();
    let counts: Vec<(&str, usize)> = windows.iter()
        .map(|(id, a, b)| (id.as_str(), frames.iter().filter(|f| frame_in_once(f, *a, *b, &mw)).count())).collect();
    let empty: Vec<&str> = counts.iter().filter(|(_, n)| *n < 2).map(|(id, _)| *id).collect();
    if empty.is_empty() {
        return None;
    }
    let inside: usize = counts.iter().map(|(_, n)| n).sum();
    let measured_s: f64 = mw.iter().map(|(a, b)| (b - a).max(0.0)).sum();
    let last = frames.iter().map(|f| f.0).fold(f64::NEG_INFINITY, f64::max);
    let end = mw.iter().map(|w| w.1).fold(f64::NEG_INFINITY, f64::max);
    let stopped = if frames.is_empty() {
        "the capture recorded no present at all".to_string()
    } else if last < end {
        format!("the capture's {} presents end {:.0} s before the last measured shot ended (its event session probably stopped early: \
                 another GTAVI-Bench run, or Bench's own test suite, on this PC at the same time ends it)", frames.len(), end - last)
    } else {
        format!("the capture recorded {} presents in all", frames.len())
    };
    let what = if empty.len() == windows.len() {
        format!("got almost nothing for the measured shots: {inside} presents in {measured_s:.0} s of measured shots")
    } else {
        format!("has no frame in {} of {} measured shots ({})", empty.len(), windows.len(), empty.join(", "))
    };
    Some(format!("{PRESENT_EVENTS_WORDS} (Bench's per-frame times) {what}; {stopped}. Those shots use the port's own averages instead \
                  (approximate, FRAMES_FROM_SUMMARY); the run and every shot's numbers are kept"))
}

/// A report document. It is kept as JSON (its schema is the contract); see `schema/report.schema.json`.
pub type Report = Value;

/// The collectors the harness knows (name, implementation status, source, interval, external tool).
pub const COLLECTORS: [(&str, &str, &str, Option<f64>, Option<&str>); 10] = [
    ("host_state", "implemented", "GlobalMemoryStatusEx + PDH counters", Some(1.0), None),
    ("process_memory", "implemented", "GetProcessMemoryInfo + system process list + GetProcessIoCounters", Some(1.0), None),
    ("gpu_process_memory", "implemented", "PDH GPU Process Memory", Some(1.0), None),
    ("layer_frame_log", "implemented", "port per-frame CSV (adapter profile frame_log)", None, None),
    ("nvidia_smi", "implemented", "nvidia-smi --query-gpu", Some(1.0), Some("nvidia-smi")),
    ("presentmon", "implemented", "PresentMon CSV (displayed presents, for framegen)", None, Some("PresentMon")),
    ("shader_compiles", "stub", "port log pattern", None, None),
    ("video", "implemented", "Windows Graphics Capture of the game window, Media Foundation H.264", None, None),
    // 1.6.0
    ("gpu_engine", "implemented", "PDH GPU Engine utilisation of the game PID", Some(1.0), None),
    ("present_etw", "implemented", "ETW real-time session: DXGI, DxgKrnl and Win32k present events of the game PID", None, None),
];

/// `datetime.fromtimestamp(t, utc)` formatted `%Y-%m-%dT%H:%M:%S.mmmZ` (milliseconds, truncated).
pub fn utc(t: Option<f64>) -> Value {
    let Some(t) = t else { return Value::Null };
    let micros = (t * 1e6).round() as i64;
    let dt = chrono::DateTime::from_timestamp_micros(micros).unwrap();
    json!(format!("{}.{:03}Z", dt.format("%Y-%m-%dT%H:%M:%S"), dt.timestamp_subsec_micros() / 1000))
}

#[derive(Default)]
struct Flags {
    items: IndexMap<String, (String, String, Vec<String>)>,
}

impl Flags {
    fn add(&mut self, code: &str, severity: &str, detail: impl Into<String>, segment: Option<&str>) {
        // Bench warns; it does not invalidate (owner, 2026-12-05: "DO NOT FUCKING INVALIDATE OVER YOUR
        // FUCKING RETARDED STANDARDS / you are TOO STRICT"). Only missing data is "not measured" (a
        // shot without frames). Any "invalid" severity (a camera map's watch, an event) is a warning.
        let severity = if severity == "invalid" { "warn" } else { severity };
        let order = |s: &str| match s { "info" => 0, "warn" => 1, _ => 2 };
        let detail = detail.into();
        let f = self.items.entry(code.to_string()).or_insert_with(|| (severity.to_string(), detail.clone(), vec![]));
        if order(severity) > order(&f.0) {
            f.0 = severity.into();
            f.1 = detail;
        }
        if let Some(s) = segment {
            if !f.2.iter().any(|x| x == s) {
                f.2.push(s.into());
            }
        }
    }
    /// Replace a flag's detail: for a flag added once per shot whose first shot's detail would
    /// otherwise read as covering all its listed shots.
    fn set_detail(&mut self, code: &str, detail: String) {
        if let Some(f) = self.items.get_mut(code) {
            f.1 = detail;
        }
    }
    fn out(&self) -> Value {
        Value::Array(self.items.iter().map(|(code, (sev, det, segs))| {
            let mut m = Map::new();
            m.insert("code".into(), json!(code));
            m.insert("severity".into(), json!(sev));
            m.insert("detail".into(), json!(det));
            if !segs.is_empty() {
                m.insert("segments".into(), json!(segs));
            }
            Value::Object(m)
        }).collect())
    }
    fn any_invalid(&self) -> bool {
        self.items.values().any(|f| f.0 == "invalid")
    }
    fn run_wide_invalid(&self) -> bool {
        self.items.values().any(|f| f.0 == "invalid" && f.2.is_empty())
    }
}

fn ser<T: serde::Serialize>(t: &T) -> Value {
    serde_json::to_value(t).unwrap()
}

fn sstat(v: &[f64], nd: usize) -> Value {
    ser(&series_stat(v, nd))
}

fn interval(times: &[f64]) -> Option<f64> {
    if times.len() < 2 {
        return None;
    }
    let d: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    Some(round(median(&d), 3))
}

fn memory_block(run: &RunData, a: f64, b: f64) -> (Value, Vec<String>) {
    let rows: Vec<&crate::runfolder::ProcMem> = run.procmem.iter().filter(|r| a <= r.t && r.t < b).collect();
    let times: Vec<f64> = rows.iter().map(|r| r.t).collect();
    let col = |n: &str| -> Vec<f64> { rows.iter().filter_map(|r| r.get(n)).map(|x| x / GIB).collect() };
    let faults = |n: &str, note: &str| -> Value {
        let vals: Vec<f64> = rows.iter().filter_map(|r| r.get(n)).collect();
        if vals.len() < 2 {
            return json!({"status": "not_measured", "count": null, "per_s": null, "note": note});
        }
        let span = times[times.len() - 1] - times[0];
        let n = (vals[vals.len() - 1] - vals[0]) as i64;
        json!({"status": "measured", "count": n, "per_s": if span > 0.0 { num(round(n as f64 / span, 3)) } else { Value::Null }, "note": note})
    };
    let gpu: Vec<&(f64, Option<f64>, Option<f64>)> = run.gpumem.iter().filter(|g| a <= g.0 && g.0 < b).collect();
    let iv = interval(&times);
    let mem = json!({
        "interval_s": opt_num(iv),
        "private_commit_gib": sstat(&col("private_bytes"), 3),
        "working_set_gib": sstat(&col("working_set"), 3),
        "private_working_set_gib": sstat(&col("private_working_set"), 3),
        "shared_commit_gib": sstat(&col("shared_commit"), 3),
        "hard_faults": faults("hard_faults", "process hard faults (pages read from disk or the page file), cumulative counter difference"),
        "page_faults_all": faults("page_faults", "soft and hard faults together: a churn signal, not paging"),
        "paged_out": {"status": "not_measured", "note": "bytes stored in the page file are not measured; never inferred from commit minus working set"},
        "gpu_dedicated_gib": sstat(&gpu.iter().filter_map(|g| g.1).map(|x| x / GIB).collect::<Vec<_>>(), 3),
        "gpu_shared_gib": sstat(&gpu.iter().filter_map(|g| g.2).map(|x| x / GIB).collect::<Vec<_>>(), 3),
    });
    let mut notes = vec![];
    if let Some(iv) = iv.filter(|x| *x != 0.0) {
        let gaps: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).filter(|g| *g > SAMPLE_GAP_FACTOR * iv).collect();
        if !gaps.is_empty() {
            notes.push(format!("{} memory sample gaps, longest {:.1} s", gaps.len(), gaps.iter().copied().fold(f64::MIN, f64::max)));
        }
    }
    (mem, notes)
}

fn cpu_block(run: &RunData, a: f64, b: f64) -> Value {
    let w = |v: &[(f64, f64)]| v.iter().filter(|x| a <= x.0 && x.0 < b).map(|x| x.1).collect::<Vec<_>>();
    json!({"process_pct_of_all_logical": sstat(&w(&run.proc_cpu), 2), "host_busiest_core_pct": sstat(&w(&run.busiest_core), 1)})
}

const GPU_FIELDS: [(&str, &str); 5] = [("utilisation_pct", "gpu_util_pct"), ("clock_mhz", "gpu_clock_mhz"), ("memory_clock_mhz", "mem_clock_mhz"),
    ("temperature_c", "gpu_temp_c"), ("power_w", "gpu_power_w")];

fn gpu_block(run: &RunData, a: f64, b: f64) -> Value {
    let rows: Vec<&IndexMap<String, Option<f64>>> = run.gpu_telemetry.iter().filter(|r| r.get("t").copied().flatten().map(|t| a <= t && t < b).unwrap_or(false)).collect();
    let mut m = Map::new();
    m.insert("source".into(), if rows.is_empty() { Value::Null } else { json!("nvidia-smi") });
    for (name, k) in GPU_FIELDS {
        m.insert(name.into(), sstat(&rows.iter().filter_map(|r| r.get(k).copied().flatten()).collect::<Vec<_>>(), 1));
    }
    // 1.3.0: card memory in use, only when nvidia-smi gave it
    let vram: Vec<f64> = rows.iter().filter_map(|r| r.get("vram_used_mib").copied().flatten()).collect();
    if !vram.is_empty() {
        m.insert("memory_used_mib".into(), sstat(&vram, 1));
    }
    // 1.6.0: the game PID's own GPU engine utilisation (PDH "GPU Engine"), when sampled
    let eng: Vec<&IndexMap<String, Option<f64>>> = run.gpu_engine.iter().filter(|r| r.get("t").copied().flatten().map(|t| a <= t && t < b).unwrap_or(false)).collect();
    if !eng.is_empty() {
        let mut e = Map::new();
        e.insert("source".into(), json!("PDH GPU Engine (game PID; each kind is its busiest engine)"));
        for k in ["engine_3d_pct", "compute_pct", "copy_pct", "video_decode_pct", "video_encode_pct", "busiest_pct"] {
            e.insert(k.into(), sstat(&eng.iter().filter_map(|r| r.get(k).copied().flatten()).collect::<Vec<_>>(), 1));
        }
        m.insert("process_engines".into(), Value::Object(e));
    }
    Value::Object(m)
}

/// 1.6.0: where displayed frames came from: the user's PresentMon, else the tool's own ETW capture
/// (`[collectors] present_etw`), with each one's status and reason as the runner recorded them.
/// The input guard's record (events `{"event": "input-guard"}`, see bench-win's `inputguard`):
/// whether it ran, what the port did about real input, the input events and the periods the game
/// window was in front. None for runs made without it.
struct InputGuard {
    start: Value,
    /// (t, source)
    inputs: Vec<(f64, String)>,
    /// periods the game window was in front (start, end; end infinite while it stayed there)
    front: Vec<(f64, f64)>,
}

impl InputGuard {
    fn from_run(run: &RunData) -> Option<InputGuard> {
        let evs: Vec<&Value> = run.events.iter().filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("input-guard")).collect();
        let start = evs.iter().find(|e| e["kind"] == "start")?;
        let mut front = vec![];
        let mut since = (start["foreground"] == json!(true)).then(|| start["t"].as_f64().unwrap_or(0.0));
        let mut inputs = vec![];
        for e in &evs {
            let t = e["t"].as_f64().unwrap_or(0.0);
            match e["kind"].as_str() {
                Some("focus") if e["foreground"] == json!(true) => { since.get_or_insert(t); }
                Some("focus") | Some("stop") => {
                    if let Some(a) = since.take() {
                        front.push((a, t));
                    }
                }
                Some("input") => inputs.push((t, py_str(&e["source"]))),
                _ => {}
            }
        }
        if let Some(a) = since {
            front.push((a, f64::INFINITY));
        }
        Some(InputGuard { start: (*start).clone(), inputs, front })
    }
    fn inputs_in(&self, a: f64, b: f64) -> Vec<&str> {
        let mut v: Vec<&str> = self.inputs.iter().filter(|x| a <= x.0 && x.0 < b).map(|x| x.1.as_str()).collect();
        v.sort();
        v.dedup();
        v
    }
    fn front_in(&self, a: f64, b: f64) -> f64 {
        self.front.iter().map(|w| (w.1.min(b) - w.0.max(a)).max(0.0)).sum()
    }
}

fn present_capture(run: &RunData) -> Option<Value> {
    let ext = run.meta.get("external_tools")?;
    let etw = ext.get("present_etw").filter(|v| truthy(v))?;
    let pm = ext.get("presentmon").cloned().unwrap_or(Value::Null);
    let have = run.presents.as_ref().map(|p| !p.is_empty()).unwrap_or(false);
    let source = if !have { Value::Null } else if pm["status"] == "measured" { json!("presentmon") } else if etw["status"] == "measured" { etw.get("source").cloned().unwrap_or(json!("etw-native")) } else { Value::Null };
    let brief = |v: &Value| json!({"status": v.get("status").cloned().unwrap_or(Value::Null), "reason": v.get("reason").cloned().unwrap_or(Value::Null)});
    let mut e = brief(etw);
    for k in ["source", "events_lost", "rights"] {
        if let Some(x) = etw.get(k) {
            e[k] = x.clone();
        }
    }
    Some(json!({"displayed_source": source, "presentmon": brief(&pm), "present_etw": e}))
}

/// 1.6.0: the presents of the game PID with their call time in any of `windows` (presents.csv,
/// the tool's own ETW capture): how many were displayed, discarded or of unknown fate, by mode.
fn presents_block(run: &RunData, windows: &[(f64, f64)]) -> Option<Value> {
    let rows = run.present_rows.as_ref()?;
    let inside = |t: f64| windows.iter().any(|(a, b)| *a <= t && t < *b);
    let c = crate::presents::counts(rows.iter().filter(|r| inside(r.t)).map(|r| (r.state.as_str(), r.mode)));
    let lat: Vec<f64> = rows.iter().filter(|r| inside(r.t) && r.state == "displayed").filter_map(|r| r.display_latency_ms).collect();
    Some(json!({
        "source": run.meta.pointer("/external_tools/present_etw/source").cloned().unwrap_or(json!("etw-native")),
        "presented": c.presented, "displayed": c.displayed, "discarded": c.discarded, "unknown": c.unknown,
        "modes": c.modes, "display_latency_ms": sstat(&lat, 2),
    }))
}

fn io_block(run: &RunData, a: f64, b: f64) -> Value {
    let rows: Vec<&crate::runfolder::ProcMem> = run.procmem.iter().filter(|r| a <= r.t && r.t < b).collect();
    let mut m = Map::new();
    for (name, k) in [("read_mib_per_s", "io_read_bytes"), ("write_mib_per_s", "io_write_bytes")] {
        let pts: Vec<(f64, f64)> = rows.iter().filter_map(|r| r.get(k).map(|v| (r.t, v))).collect();
        let rates: Vec<f64> = pts.windows(2).filter(|w| w[1].0 > w[0].0).map(|w| (w[1].1 - w[0].1) / (w[1].0 - w[0].0) / (1u64 << 20) as f64).collect();
        m.insert(name.into(), sstat(&rates, 2));
    }
    Value::Object(m)
}

/// 1.0.19: a window the per-frame source has no frame in, but the port's summary lines (its 5 s
/// averages or per-second summaries) overlap: a per-frame log that is empty or stopped mid-run. Its
/// numbers come from those lines (owner, 1.0.17: a shot the game rendered always gets frame times).
pub fn frames_from_summary(run: &RunData, a: f64, b: f64, measured: &[(f64, f64)]) -> bool {
    let Some(frames) = &run.frames else { return false };
    !frames.iter().any(|f| frame_in_once(f, a, b, measured))
        && !lines_for_window(run, run.summary_lines.as_deref().unwrap_or(&[]), a, b, measured).lines.is_empty()
}

fn frame_block(run: &RunData, a: f64, b: f64, measured: &[(f64, f64)]) -> (FrameStats, Option<f64>, Option<f64>, u64) {
    if let Some(frames) = run.frames.as_ref().filter(|_| !frames_from_summary(run, a, b, measured)) {
        let sel: Vec<&(f64, f64)> = frames.iter().filter(|f| frame_in_once(f, a, b, measured)).collect();
        let st = if sel.is_empty() { empty_stats("exact_per_frame") } else { frame_stats(&sel.iter().map(|f| f.1).collect::<Vec<_>>()) };
        // a frame in progress at the end covers the window up to its end; a long frame (a stall,
        // at least TAIL_FRAME_MIN_S) under way at the start covers it from the start, as does a
        // frame in progress at the end that presents after it (stillstall, 2026-12-04: a 10 s
        // frame presented 3.3 s into a shot gave the shot SEGMENT_INCOMPLETE, and the settle
        // before it, where it was in progress at the end, a start after its end)
        let start = sel.first().map(|f| {
            let began = f.0 - f.1 / 1000.0;
            if f.0 >= b || (began < a && f.1 / 1000.0 >= TAIL_FRAME_MIN_S) { began.max(a) } else { f.0 }
        });
        return (st, start, sel.last().map(|f| f.0.min(b)), 0);
    }
    let lines = run.summary_lines.as_deref().unwrap_or(&[]);
    let picked = lines_for_window(run, lines, a, b, measured);
    let st = if picked.lines.is_empty() { empty_stats("approx_per_second_summary") } else { averaged_stats(run, &picked.lines) };
    let (s0, s1) = picked.covered.map_or((None, None), |(s0, s1)| (Some(s0), Some(s1)));
    (st, s0, s1, picked.excluded)
}

/// The summary lines one window [a, b) takes, and how its boundary lines were handled.
struct WindowLines {
    /// whole lines inside the window, and the parts inside it of lines straddling a boundary
    lines: Vec<crate::stats::SummaryLine>,
    /// lines straddling a boundary that were left out (per-second summaries with whole seconds inside)
    excluded: u64,
    /// lines straddling a boundary that count by their part inside the window
    weighted: u64,
    /// the part of the window the lines that overlap it observed (first start, last end, clipped to
    /// the window): the data's coverage, whether or not an edge average counts in the numbers
    covered: Option<(f64, f64)>,
}

/// The middle of summary line `l`'s interval.
fn line_mid(l: &crate::stats::SummaryLine) -> f64 {
    l.t_end - l.span_s / 2.0
}

/// 1.0.20: whether window [a, b) holds the middle of line `l`: more than half of an average that
/// straddles one of its edges lies inside it (exactly half goes to the window that starts there).
fn holds_mid(l: &crate::stats::SummaryLine, a: f64, b: f64) -> bool {
    let m = line_mid(l);
    a <= m && m < b
}

/// 1.0.19: the window among `owners` that holds the slow-frame marks of summary line `l`: 1.0.20, the
/// one holding the line's middle (the window that counts the average, see [`lines_for_window`]), else
/// the one whose overlap with the line is largest (ties to the earlier window). None when no owner
/// overlaps it.
fn marks_owner(l: &crate::stats::SummaryLine, owners: &[(f64, f64)]) -> Option<(f64, f64)> {
    let (l0, l1) = (l.t_end - l.span_s, l.t_end);
    let mut sorted: Vec<(f64, f64)> = owners.to_vec();
    sorted.sort_by(|x, y| x.0.total_cmp(&y.0));
    if let Some(w) = sorted.iter().find(|(a, b)| holds_mid(l, *a, *b)) {
        return Some(*w);
    }
    let mut best: Option<(f64, (f64, f64))> = None;
    for (a, b) in sorted {
        let ov = l1.min(b) - l0.max(a);
        if ov > 0.0 && best.is_none_or(|(bo, _)| ov > bo) {
            best = Some((ov, (a, b)));
        }
    }
    best.map(|(_, w)| w)
}

/// Whether window [a, b) holds the marks of line `l` it straddles: the owner window's overlap with
/// the line (its middle) lies in [a, b); with no owner overlapping the line, every window does.
fn holds_marks(l: &crate::stats::SummaryLine, a: f64, b: f64, owners: &[(f64, f64)]) -> bool {
    match marks_owner(l, owners) {
        None => true,
        Some((oa, ob)) => {
            let mid = ((l.t_end - l.span_s).max(oa) + l.t_end.min(ob)) / 2.0;
            a <= mid && mid < b
        }
    }
}

/// The part of summary line `l` inside [a, b), its frames scaled by the share of its interval that
/// falls inside; None when they do not overlap. A line wholly inside comes back as is. An average's
/// hitch marks (its mean over 50/100 ms: 0 or 1) go whole to one part only, the one with the largest
/// overlap among the windows `owners` (1.0.19: they were kept in every part, so one slow average
/// counted once per shot it overlapped); the other parts get `marks_elsewhere`. A per-second line's
/// counts scale.
fn clip_line(l: &crate::stats::SummaryLine, a: f64, b: f64, average: bool, owners: &[(f64, f64)]) -> Option<crate::stats::SummaryLine> {
    let (lo, hi) = ((l.t_end - l.span_s).max(a), l.t_end.min(b));
    if !(hi > lo) || !(l.span_s > 0.0) {
        return None;
    }
    if lo == l.t_end - l.span_s && hi == l.t_end {
        return Some(l.clone());
    }
    let share = (hi - lo) / l.span_s;
    let scale = |n: u64| (n as f64 * share).round() as u64;
    let mine = !average || holds_marks(l, a, b, owners);
    let count = |n: u64| if !average { scale(n) } else if mine { n } else { 0 };
    Some(crate::stats::SummaryLine { t_end: hi, span_s: hi - lo, frames: scale(l.frames),
        over_50: count(l.over_50), over_100: count(l.over_100), marks_elsewhere: !mine, ..l.clone() })
}

/// 1.0.17 (owner, 2026-12-05: a shot the game rendered is measured): the summary lines of a window.
/// The port's stats-line averages (one every ~5 s) count by time overlap: a line whose interval
/// overlaps the window contributes the frames of the part inside it, at the line's mean, so a shot
/// shorter than two averages still gets every average that covers it (it got one or none when only
/// lines wholly inside counted). Per-second summaries keep their rule (whole seconds inside) and
/// fall back to the overlapping parts only when no second lies wholly inside the window.
/// `owners`: the run's measured windows, which decide the one part of a straddling average that
/// keeps its slow-frame marks (see [`clip_line`]).
///
/// 1.0.20: an average straddling a shot's start or end counts only when more than half of it lies
/// inside the shot (the window holds its middle). One that lies mostly outside covers the teleport or
/// load next to the shot: its mean is mostly that stall's, and counting it by its part inside put the
/// stall in the shot (HITMAN-V7 on 1.0.17: a 838 ms average over the load after a shot set the shot's
/// longest frame and pulled the score from 879 to 501). An average can't be split, so it is the shot's
/// or it is not. A window no average's middle falls in (shorter than an average) takes the one that
/// overlaps it most: a rendered shot is never "not measured" while any average overlaps it.
fn lines_for_window(run: &RunData, lines: &[crate::stats::SummaryLine], a: f64, b: f64, owners: &[(f64, f64)]) -> WindowLines {
    let is_inside = |l: &crate::stats::SummaryLine| l.t_end - l.span_s >= a && l.t_end <= b;
    let overlaps = |l: &crate::stats::SummaryLine| l.t_end > a && l.t_end - l.span_s < b;
    let straddling = |l: &crate::stats::SummaryLine| !is_inside(l) && overlaps(l);
    let inside: Vec<crate::stats::SummaryLine> = lines.iter().filter(|l| is_inside(l)).cloned().collect();
    let straddle = lines.iter().filter(|l| straddling(l)).count() as u64;
    if !run.summary_from_stats && !inside.is_empty() {
        let covered = inside.first().map(|l| l.t_end - l.span_s).zip(inside.last().map(|l| l.t_end));
        return WindowLines { lines: inside, excluded: straddle, weighted: 0, covered };
    }
    // the stats-line averages this window counts: whole ones inside, edge ones whose middle it holds;
    // with none, the one overlapping it most (ties to the earlier). Per-second summaries: every
    // overlapping part (only when no whole second lies inside, above).
    let counted: Vec<&crate::stats::SummaryLine> = if run.summary_from_stats {
        let held: Vec<&crate::stats::SummaryLine> = lines.iter().filter(|l| overlaps(l) && (is_inside(l) || holds_mid(l, a, b))).collect();
        if held.is_empty() {
            let ov = |l: &crate::stats::SummaryLine| l.t_end.min(b) - (l.t_end - l.span_s).max(a);
            lines.iter().filter(|l| overlaps(l)).fold(None, |best: Option<&crate::stats::SummaryLine>, l| match best {
                Some(x) if ov(x) >= ov(l) => Some(x),
                _ => Some(l),
            }).into_iter().collect()
        } else {
            held
        }
    } else {
        lines.iter().collect()
    };
    // (part, whether it is only part of its line)
    let mut clipped: Vec<(crate::stats::SummaryLine, bool)> = counted.into_iter()
        .filter_map(|l| clip_line(l, a, b, run.summary_from_stats, owners).map(|c| (c, straddling(l)))).collect();
    // a sliver under half a frame at an edge adds no frame (and no time: it would raise the mean
    // fps); only when nothing else overlaps does each part count as at least one frame
    if clipped.iter().any(|(l, _)| l.frames > 0) {
        clipped.retain(|(l, _)| l.frames > 0);
    } else {
        clipped.iter_mut().for_each(|(l, _)| l.frames = 1);
    }
    let weighted = clipped.iter().filter(|(_, part)| *part).count() as u64;
    // the data's coverage of the window: the counted parts and, for averages, the parts inside it of
    // edge averages left out (they observed the shot too; leaving their stall out is no gap in the data)
    let mut spans: Vec<(f64, f64)> = clipped.iter().map(|(l, _)| (l.t_end - l.span_s, l.t_end)).collect();
    if run.summary_from_stats {
        spans.extend(lines.iter().filter(|l| straddling(l))
            .filter_map(|l| clip_line(l, a, b, true, &[]).filter(|c| c.frames > 0)).map(|c| (c.t_end - c.span_s, c.t_end)));
    }
    let covered = spans.iter().map(|p| p.0).reduce(f64::min).zip(spans.iter().map(|p| p.1).reduce(f64::max));
    WindowLines { lines: clipped.into_iter().map(|(l, _)| l).collect(), excluded: straddle - weighted, weighted, covered }
}

/// The typical interval (s) of the port's stats-line averages (their median span), rounded to 0.1 s.
fn average_interval_s(run: &RunData) -> Option<f64> {
    if !run.summary_from_stats {
        return None;
    }
    let spans: Vec<f64> = run.summary_lines.as_deref().unwrap_or(&[]).iter().map(|l| l.span_s).filter(|s| *s > 0.0).collect();
    (!spans.is_empty()).then(|| round(median(&spans), 1))
}

/// "5 s", "2.5 s": an interval in words.
fn secs_words(s: f64) -> String {
    if (s - s.round()).abs() < 0.05 { format!("{:.0} s", s) } else { format!("{:.1} s", s) }
}

/// The longest frame (ms) in [a, b): per frame by present time; from stats-line averages, the longest
/// of the averages the window counts; else the longest of every per-second summary line whose
/// interval overlaps the window (a long frame straddling its start counts).
fn longest_frame_in(run: &RunData, a: f64, b: f64, measured: &[(f64, f64)]) -> Option<f64> {
    if let Some(frames) = run.frames.as_ref().filter(|_| !frames_from_summary(run, a, b, measured)) {
        return frames.iter().filter(|f| frame_in_once(f, a, b, measured)).map(|f| f.1).reduce(f64::max);
    }
    // 1.0.20: the averages the window counts (an edge average mostly outside it is the stall next to it)
    if run.summary_from_stats {
        return lines_for_window(run, run.summary_lines.as_deref().unwrap_or(&[]), a, b, measured).lines.iter().map(|l| l.longest_ms).reduce(f64::max);
    }
    run.summary_lines.as_deref().unwrap_or(&[]).iter().filter(|l| l.t_end > a && l.t_end - l.span_s < b).map(|l| l.longest_ms).reduce(f64::max)
}

/// `frame_time_source.label`: where the report's frame times come from, in words.
pub const FRAMES_LABEL_LAYER: &str = "from the port's log";
pub const FRAMES_LABEL_LAYER_AVERAGES: &str = "from the port's log (its 5 s averages overlapping each shot: approximate)";
pub const FRAMES_LABEL_LAYER_SUMMARY: &str = "from the port's log (per-second summaries: approximate)";
pub const FRAMES_LABEL_BENCH: &str = "Windows present events, measured by Bench";
pub const FRAMES_LABEL_PRESENTMON: &str = "Windows present events, measured by PresentMon (its displayed frames)";
/// The words for the run's own present events as the frame-time source (result image, HTML, summary).
pub const PRESENT_EVENTS_WORDS: &str = "Windows present events";
const ADMIN_WORDS: &str = "run as administrator";
/// The HTML and summary's note on a run that was not elevated (never on the result image: owner, 2026-12-04).
pub const NOT_ADMIN_NOTE: &str = "not run as administrator: run Bench as administrator for present-event timing and display data";

/// `present_capture` (run.json and `frame_time_source`): what Bench's own present capture did:
/// `measured`, `no_rights` (Windows refused it: not elevated, not in Performance Log Users),
/// `failed` (any other error or no events) or `off` (turned off, not needed or not recorded).
pub fn present_capture_state(external_tools: &Value) -> &'static str {
    match external_tools["present_etw"]["status"].as_str() {
        Some("measured") => "measured",
        Some("no_rights") => "no_rights",
        Some("disabled") | Some("not_needed") | Some("not_found") | None => "off",
        Some(_) => "failed",
    }
}

pub const DISPLAY_NOT_MEASURED_TEXT: &str = "Display data not measured (not elevated): displayed and dropped frames, display latency and the presentation mode need administrator rights";

/// The source of the frame times in a few words (no elevation wording): "Windows present events",
/// "from the port's log", "the port's 5 s averages overlapping each shot (approximate)" (a report of
/// 1.0.17 or later: `average_s`; an older one's numbers took only averages wholly inside a shot: "5 s
/// averages only") or "per-second summaries only".
fn frame_source_words(src: &Value) -> String {
    if src["by"] == "bench" {
        PRESENT_EVENTS_WORDS.into()
    } else if src["exact"] == true {
        "from the port's log".into()
    } else if src["kind"] == "per_second_log_summary" {
        "per-second summaries only".into()
    } else {
        // 1.0.17: the averages that overlap each shot, weighted by the part inside it
        match src["average_s"].as_f64() {
            Some(n) => format!("the port's {} averages overlapping each shot (approximate)", secs_words(n)),
            None => "5 s averages only".into(),
        }
    }
}

/// The one readable line about where the frame times came from and whether Bench ran elevated, for
/// the HTML report and summary, from a built report's `frame_time_source` (None when the report
/// predates it): "Frame times: Windows present events (run as administrator)", "Frame times: from
/// the port's log (not run as administrator: run Bench as administrator for present-event timing
/// and display data)", "Frame times: from the port's log (present events not used: <why>)".
pub fn frame_time_line(rep: &Value) -> Option<String> {
    let src = rep.get("frame_time_source").filter(|v| v.is_object())?;
    let elevated = src["bench_elevated"].as_bool();
    let words = frame_source_words(src);
    let note = if src["by"] == "bench" {
        if elevated == Some(true) { format!(" ({ADMIN_WORDS})") } else { String::new() }
    } else if elevated == Some(false) {
        // a run that was not elevated has no present events: no present timing, displayed/dropped frames, latency or mode
        format!(" ({NOT_ADMIN_NOTE})")
    } else if let Some(why) = src["fallback_reason"].as_str() {
        format!(" (present events not used: {why})")
    } else {
        String::new()
    };
    Some(format!("Frame times: {words}{note}"))
}

/// 1.0.17: where a run's per-shot numbers come from when the source is the port's stats-line
/// averages, one clause per measured shot: "Approximate: each shot's numbers come from the port's 5 s
/// averages overlapping it, each weighted by the part inside the shot; an average more than half
/// outside the shot ... is left out (kitchen-dolly: 3 averages, 1 in part, 1 mostly outside left
/// out; ...)". None for any other source and for reports older than 1.0.17 (no `average_s`).
pub fn averages_note(rep: &Value) -> Option<String> {
    let src = rep.get("frame_time_source").filter(|v| v["kind"] == "stats_line_average")?;
    let every = src["average_s"].as_f64()?;
    let segs = rep.get("segments").and_then(Value::as_array);
    let per: Vec<String> = rep.get("shots").and_then(Value::as_array).into_iter().flatten().filter_map(|sh| {
        let mid = sh["measured_segment"].as_str()?;
        let ctx = &segs?.iter().find(|s| s["id"] == mid)?["context"];
        let n = ctx["summary_lines"].as_u64()?;
        let part = ctx["boundary_units_weighted"].as_u64().unwrap_or(0);
        // 1.0.20: edge averages mostly outside the shot (the load or teleport next to it), left out
        let out = ctx["boundary_units_excluded"].as_u64().unwrap_or(0);
        let id = sh["id"].as_str().unwrap_or(mid);
        Some(if n == 0 { format!("{id}: no average overlaps it") } else {
            format!("{id}: {n} average{}{}{}", if n == 1 { "" } else { "s" }, if part > 0 { format!(", {part} in part") } else { String::new() },
                if out > 0 { format!(", {out} mostly outside left out") } else { String::new() })
        })
    }).collect();
    Some(format!("Approximate: each shot's numbers come from the port's {} averages overlapping it, each weighted by the part of its interval inside the shot; an average more than half outside the shot (the load or teleport next to it) is left out{}",
        secs_words(every), if per.is_empty() { String::new() } else { format!(" ({})", per.join("; ")) }))
}

/// The result image's frame-time line: the source, and "(run as administrator)" only when Bench ran
/// elevated and the frame times are its present events. Nothing about elevation otherwise (owner,
/// 2026-12-04: "mention administrator only when the run was elevated"); the HTML report and the
/// JSON keep the elevation state and why the present events were not used.
pub fn frame_time_card_line(rep: &Value) -> Option<String> {
    let src = rep.get("frame_time_source").filter(|v| v.is_object())?;
    let admin = src["by"] == "bench" && src["bench_elevated"].as_bool() == Some(true);
    Some(format!("Frame times: {}{}", frame_source_words(src), if admin { format!(" ({ADMIN_WORDS})") } else { String::new() }))
}

/// The cross-check in words, when the present events replaced the port's log: "Cross-check: the
/// port's log agrees (largest difference: median 0.1 ms, p95 0.4 ms)", or "... disagrees ...".
pub fn frame_cross_check_line(rep: &Value) -> Option<String> {
    let xc = rep.pointer("/frame_time_source/cross_check").filter(|v| v.is_object())?;
    let ms = |k: &str| xc[k].as_f64().map(|v| format!("{v:.1} ms")).unwrap_or_else(|| "n/a".into());
    Some(format!("Cross-check: the port's log {} (largest difference: median {}, p95 {})",
        if xc["agree"] == true { "agrees" } else { "disagrees" }, ms("max_abs_median_diff_ms"), ms("max_abs_p95_diff_ms")))
}

/// Present events no fewer than this share of the port's frames in a measured segment, and no more
/// than [`PRESENT_MAX_COUNT_RATIO`] (more presents than rendered frames: frame generation), or the
/// port's log stays the source.
pub const PRESENT_MIN_COUNT_RATIO: f64 = 0.5;
pub const PRESENT_MAX_COUNT_RATIO: f64 = 1.5;
/// The present events span at least this share of the time the port's frames span in a segment.
pub const PRESENT_MIN_SPAN_RATIO: f64 = 0.9;
/// The cross-check agrees when the medians differ by at most max(1 ms, 5 %) and the p95s by at
/// most max(2 ms, 10 %) of the port's value, in every measured segment.
pub const XCHECK_MEDIAN_MS: f64 = 1.0;
pub const XCHECK_MEDIAN_PCT: f64 = 5.0;
pub const XCHECK_P95_MS: f64 = 2.0;
pub const XCHECK_P95_PCT: f64 = 10.0;

/// Which frame times the report uses, decided before the segments are measured.
#[derive(Debug, PartialEq)]
pub enum PresentChoice {
    /// the run's own present events replace the port's per-frame log
    Use,
    /// the port's log (or the stats lines) stay the source, for this reason
    Fallback(String),
    /// nothing to choose: the frame times already are present events, or the run recorded nothing
    /// about Bench's own present capture (older runs)
    Unrecorded,
}

/// The frame-time source precedence (coordinator, 2026-12-04): the game's present events from
/// Bench's own ETW capture are the source for every port when the capture was measured (Bench
/// elevated, or its user in Performance Log Users) and they cover every measured segment like the
/// port's log does: at least [`PRESENT_MIN_COUNT_RATIO`] and at most [`PRESENT_MAX_COUNT_RATIO`]
/// of its frames, over at least [`PRESENT_MIN_SPAN_RATIO`] of the time they span. Else the port's
/// per-frame log, then its stats lines, with the reason. `windows`: (segment id, start, end) of the
/// measured segments, on the harness clock.
pub fn present_choice(run: &RunData, windows: &[(String, f64, f64)]) -> PresentChoice {
    if run.frames_by.is_some() {
        return PresentChoice::Unrecorded;
    }
    let e = &run.meta["external_tools"]["present_etw"];
    let Some(status) = e["status"].as_str() else { return PresentChoice::Unrecorded };
    let reason = e["reason"].as_str().filter(|r| !r.is_empty());
    let with = |what: &str| match reason { Some(r) => format!("{what} ({r})"), None => what.to_string() };
    let why = match status {
        "measured" => None,
        "no_rights" => Some("Bench was not run as administrator, so Windows gave it no present events".to_string()),
        "disabled" | "not_needed" | "not_found" => Some(with("Bench's own present capture was off")),
        _ => Some(with("Bench's own present capture failed")),
    };
    if let Some(w) = why {
        return PresentChoice::Fallback(w);
    }
    let (Some(port), Some(pres)) = (&run.frames, &run.present_frames) else {
        return PresentChoice::Fallback("the present capture recorded fewer than 2 presents on the game's main swap chain".into());
    };
    let mw: Vec<(f64, f64)> = windows.iter().map(|(_, a, b)| (*a, *b)).collect();
    for (id, a, b) in windows {
        let inside = |f: &[(f64, f64)]| -> (usize, f64) {
            let sel: Vec<&(f64, f64)> = f.iter().filter(|x| frame_in_once(x, *a, *b, &mw)).collect();
            let span = match (sel.first(), sel.last()) {
                (Some(f0), Some(f1)) if sel.len() >= 2 => f1.0.min(*b) - (f0.0 - f0.1 / 1000.0).max(*a),
                _ => 0.0,
            };
            (sel.len(), span)
        };
        let (np, sp) = inside(port);
        if np < 2 {
            continue; // the port's log has nothing to compare there either
        }
        let (ne, se) = inside(pres);
        let ratio = ne as f64 / np as f64;
        if ratio < PRESENT_MIN_COUNT_RATIO || se < sp * PRESENT_MIN_SPAN_RATIO {
            return PresentChoice::Fallback(format!("the present events were too sparse in {id}: {ne} presents over {se:.1} s against the port's {np} frames over {sp:.1} s"));
        }
        if ratio > PRESENT_MAX_COUNT_RATIO {
            return PresentChoice::Fallback(format!("the game presented more frames than the port logged in {id} ({ne} presents against {np} frames: frame generation?)"));
        }
    }
    PresentChoice::Use
}

/// The port's per-frame log against the present events, per measured segment (median and p95 of
/// each, and their difference: present events minus the port's log), with the agreement verdict
/// (see [`XCHECK_MEDIAN_MS`]). None when the present events are not the source over a port's log.
fn frame_cross_check(run: &RunData, windows: &[(String, f64, f64)]) -> Option<(Value, Vec<String>)> {
    let (Some(pres), Some(port)) = (&run.frames, &run.layer_frames) else { return None };
    let mw: Vec<(f64, f64)> = windows.iter().map(|(_, a, b)| (*a, *b)).collect();
    let mut rows = vec![];
    let mut off = vec![];
    let mut all = true;
    for (id, a, b) in windows {
        let pick = |f: &[(f64, f64)]| -> Vec<f64> { f.iter().filter(|x| frame_in_once(x, *a, *b, &mw)).map(|x| x.1).collect() };
        let (e, p) = (pick(pres), pick(port));
        if e.is_empty() || p.is_empty() {
            continue;
        }
        let (se, sp) = (frame_stats(&e), frame_stats(&p));
        let (Some(em), Some(pm), Some(e95), Some(p95)) = (se.median_ms, sp.median_ms, se.p95_ms, sp.p95_ms) else { continue };
        let ok = (em - pm).abs() <= XCHECK_MEDIAN_MS.max(pm * XCHECK_MEDIAN_PCT / 100.0) && (e95 - p95).abs() <= XCHECK_P95_MS.max(p95 * XCHECK_P95_PCT / 100.0);
        if !ok {
            all = false;
            off.push(format!("{id} (median {em:.1} vs {pm:.1} ms, p95 {e95:.1} vs {p95:.1} ms)"));
        }
        rows.push(json!({"segment": id, "present_frames": e.len(), "log_frames": p.len(),
            "present_median_ms": num(em), "log_median_ms": num(pm), "median_diff_ms": num(em - pm),
            "present_p95_ms": num(e95), "log_p95_ms": num(p95), "p95_diff_ms": num(e95 - p95), "agree": ok}));
    }
    let max_abs = |k: &str| rows.iter().filter_map(|r| r[k].as_f64()).map(f64::abs).reduce(f64::max).map(num).unwrap_or(Value::Null);
    Some((json!({"against": "the port's per-frame log", "agree": all,
        "thresholds": {"median_ms": XCHECK_MEDIAN_MS, "median_pct": XCHECK_MEDIAN_PCT, "p95_ms": XCHECK_P95_MS, "p95_pct": XCHECK_P95_PCT},
        "max_abs_median_diff_ms": max_abs("median_diff_ms"), "max_abs_p95_diff_ms": max_abs("p95_diff_ms"), "segments": rows}), off))
}

/// Why the tool's own present capture gave no frame times, appended to APPROXIMATE_FRAME_TIMES
/// (empty when the run recorded nothing about it, as older runs did).
fn present_capture_note(meta: &Value) -> String {
    let e = &meta["external_tools"]["present_etw"];
    let Some(status) = e["status"].as_str() else { return String::new() };
    if status == "no_rights" {
        return format!("; {}", crate::presents::NO_CAPTURE_RIGHTS);
    }
    match e["reason"].as_str().filter(|r| !r.is_empty()) {
        Some(r) => format!("; Bench's own present capture gave no frame times ({status}: {r})"),
        None => format!("; Bench's own present capture gave no frame times ({status})"),
    }
}

pub const FRAME_GEN_SOURCE: &str = "present trace (displayed) + layer per-frame log (rendered)";

/// Rendered frames (the port's per-frame log) against displayed frames (its present trace,
/// generated frames included) with their present time in any of `windows`.
fn framegen_block(run: &RunData, windows: &[(f64, f64)]) -> Value {
    let inside = |t: f64| windows.iter().any(|(a, b)| *a <= t && t < *b);
    let mut reasons: Vec<String> = vec![];
    let frame_log_is_trace = run.meta.get("frame_log").and_then(|v| v.get("kind")).and_then(|v| v.as_str()) == Some("present-trace");
    // when the present events are the frame times, the port's own log (kept aside) still gives the rendered frames
    let (port_log, by_presents) = match &run.layer_frames {
        Some(l) => (Some(l), false),
        None => (run.frames.as_ref(), run.frames_by.is_some()),
    };
    let rendered: Option<Vec<f64>> = match port_log {
        None => {
            reasons.push("no per-frame log, so rendered frames are not counted".into());
            None
        }
        Some(_) if by_presents => {
            reasons.push("the port logs no frames: the frame times are its presents, so rendered frames are not counted separately".into());
            None
        }
        Some(_) if frame_log_is_trace => {
            reasons.push("the frame log is the present trace, so rendered frames are not counted separately".into());
            None
        }
        Some(f) => Some(f.iter().filter(|x| inside(x.0)).map(|x| x.1).collect()),
    };
    let displayed: Option<Vec<f64>> = match &run.presents {
        None => {
            reasons.push(run.presents_reason.clone().unwrap_or_else(|| "no present trace recorded".into()));
            None
        }
        Some(p) => Some(p.iter().filter(|x| inside(x.0)).map(|x| x.1).collect()),
    };
    if rendered.as_ref().map(|r| r.is_empty()).unwrap_or(false) && displayed.is_some() {
        reasons.push("no rendered frames in the window".into());
    }
    let (generated, ratio) = match (&rendered, &displayed) {
        (Some(r), Some(d)) => {
            let g = framegen_stats(r, d);
            (g.generated_frames, g.ratio)
        }
        _ => (None, None),
    };
    json!({"rendered_frames": rendered.map(|r| r.len()), "displayed_frames": displayed.map(|d| d.len()),
           "generated_frames": generated, "ratio": ratio.map(num).unwrap_or(Value::Null),
           "source": FRAME_GEN_SOURCE, "reason": if reasons.is_empty() { Value::Null } else { json!(reasons.join("; ")) }})
}

/// The path's requested time of day ("HH:MM[:SS]") and weather, when it names one.
pub fn time_of_day_request(path: &Value) -> Option<(String, Option<String>)> {
    let c = path.get("clock")?;
    let t = c.get("time_of_day")?.as_str().filter(|s| !s.trim().is_empty())?;
    let w = c.get("weather").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(str::to_string);
    Some((t.trim().to_string(), w))
}

fn camera_block(run: &RunData, a: f64, b: f64) -> Value {
    let cam: Vec<&crate::runfolder::CameraSample> = run.camera.iter().filter(|c| a <= c.t && c.t < b).collect();
    if cam.is_empty() {
        return json!({"pinned": null, "samples": 0, "max_abs_dev": null, "clock_pinned": null, "clock_hms": null});
    }
    let mut hms: Vec<Option<String>> = cam.iter().map(|c| c.clock_hms.clone()).collect();
    hms.sort();
    hms.dedup();
    json!({"pinned": cam.iter().all(|c| c.identical), "samples": cam.len(),
           "max_abs_dev": num(cam.iter().map(|c| c.max_abs_dev).fold(f64::MIN, f64::max)),
           // no clock data at all (a map without a clock section): unknown, not "moved"
           "clock_pinned": if cam.iter().all(|c| c.clock_flag.is_none() && c.clock_hms.is_none()) { Value::Null }
                           else { json!(cam.iter().all(|c| c.clock_flag == Some(1)) && hms.len() == 1) },
           "clock_hms": if hms.len() == 1 { json!(hms[0]) } else { Value::Null }})
}

/// A disk column's name in words: `disk_busy_pct` is the busiest physical disk of each sample
/// (100 - % Idle Time), `<x>_disktime_pct` one disk's.
pub fn disk_label(col: &str) -> String {
    match col.strip_suffix("_disktime_pct") {
        _ if col == "disk_busy_pct" => "busiest disk".into(),
        Some(d) => format!("disk {d}"),
        None => col.into(),
    }
}

fn disk_cols(run: &RunData, a: f64, b: f64) -> IndexMap<String, Vec<f64>> {
    let mut out: IndexMap<String, Vec<f64>> = IndexMap::new();
    for r in &run.disk {
        let Some(t) = r.get("epoch").copied() else { continue };
        if !(a <= t && t < b) {
            continue;
        }
        for (k, v) in r {
            if k.ends_with("disktime_pct") || k == "disk_busy_pct" {
                out.entry(k.clone()).or_default().push(*v);
            }
        }
    }
    out
}

fn collectors_report(run: &RunData) -> Vec<Value> {
    let have = |n: &str| match n {
        "host_state" => !run.host_cpu.is_empty() || !run.disk.is_empty() || run.pretest.as_ref().map(truthy).unwrap_or(false),
        "process_memory" => !run.procmem.is_empty(),
        "gpu_process_memory" => !run.gpumem.is_empty(),
        "layer_frame_log" => run.layer_frames.is_some() || (run.frames.is_some() && run.frames_by.is_none()) || run.summary_lines.as_ref().map(|l| !l.is_empty()).unwrap_or(false),
        "nvidia_smi" => !run.gpu_telemetry.is_empty(),
        "presentmon" => run.meta.pointer("/external_tools/presentmon/status").and_then(|v| v.as_str()) == Some("measured") && run.presents.is_some(),
        "video" => run.video.get("present").map(truthy).unwrap_or(false),
        "gpu_engine" => !run.gpu_engine.is_empty(),
        "present_etw" => run.meta.pointer("/external_tools/present_etw/status").and_then(|v| v.as_str()) == Some("measured") && run.presents.is_some(),
        _ => false,
    };
    COLLECTORS.iter().map(|(n, imp, src, iv, tool)| json!({"name": n, "implementation": imp,
        "status": if have(n) { "measured" } else { "not_measured" }, "source": src, "interval_s": iv, "external_tool": tool})).collect()
}

/// The loading marks on the run's clock: launch, window, title shown (`title_detected`), the
/// press that took the game off its title (the last tool press before `title-passed`), first
/// world frame, ready.
pub struct LoadMarks {
    pub launch: Option<f64>,
    pub window: Option<f64>,
    pub title: Option<f64>,
    pub press: Option<f64>,
    pub world: Option<f64>,
    pub ready: Option<f64>,
}

pub fn load_marks(run: &RunData) -> LoadMarks {
    let ev_t = |name: &str| run.event(name, &[]).and_then(|e| e["t"].as_f64());
    let presses: Vec<f64> = run.events.iter().filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("key")).filter_map(|e| e["t"].as_f64()).collect();
    let press = match ev_t("title-passed") {
        Some(p) => presses.iter().copied().filter(|k| *k <= p).last(),
        None => presses.last().copied(),
    };
    LoadMarks { launch: run.t_launch(), window: ev_t("window"), title: ev_t("title_detected"), press, world: run.t_first_3d_frame(), ready: ev_t("ready") }
}

/// The loading phases measured like the shots: (id, label, start mark, end mark).
pub const LOAD_PHASES: [(&str, &str, &str, &str); 4] = [
    ("launch_to_window", "Launch to game window", "launch", "window"),
    ("window_to_title", "Game window to title screen shown", "window", "title"),
    ("press_to_first_world_frame", "Title press to first world frame (the world load)", "press", "world"),
    ("first_world_frame_to_ready", "First world frame to ready (the scene settling)", "world", "ready"),
];

impl LoadMarks {
    fn get(&self, name: &str) -> Option<f64> {
        match name {
            "launch" => self.launch,
            "window" => self.window,
            "title" => self.title,
            "press" => self.press,
            "world" => self.world,
            "ready" => self.ready,
            _ => None,
        }
    }
    /// Why a mark is missing.
    fn why(name: &str) -> &'static str {
        match name {
            "launch" => "no launch event in the run",
            "window" => "no window event (the game window was not found)",
            "title" => "no title_detected event (no title gate: the port has no draw counts, or the world came first)",
            "press" => "no tool press on the title (the title gate never pressed, or the port pressed by itself)",
            "world" => "no first world frame (the run never reached the world)",
            "ready" => "no ready event (the run stopped before the scene settled)",
            _ => "not recorded",
        }
    }
    /// The window [start, end) between two marks, or why there is none.
    pub fn window(&self, from: &str, to: &str) -> Result<(f64, f64), String> {
        match (self.get(from), self.get(to)) {
            (Some(a), Some(b)) if b >= a => Ok((a, b)),
            (Some(_), Some(_)) => Err(format!("its end ({to}) came before its start ({from})")),
            (None, _) => Err(Self::why(from).into()),
            (_, None) => Err(Self::why(to).into()),
        }
    }
    /// The loading phases with both ends recorded, for the CSVs' `phase` column.
    pub fn phase_windows(&self) -> Vec<(String, f64, f64)> {
        LOAD_PHASES.iter().filter_map(|(id, _, a, b)| self.window(a, b).ok().map(|(x, y)| (id.to_string(), x, y))).collect()
    }
}

fn nm(reason: impl Into<String>) -> Value {
    json!({"status": "not_measured", "reason": reason.into()})
}

/// Median and peak of `v`, or not_measured with `reason`.
fn med_peak(v: &[f64], nd: usize, reason: &str) -> Value {
    if v.is_empty() {
        return nm(reason);
    }
    let st = series_stat(v, nd);
    json!({"status": "measured", "median": st.median, "peak": st.peak, "samples": st.samples})
}

/// The shots' measurements over one loading phase [a, b): frame times, the game PID's memory,
/// hard faults, CPU, GPU, disk reads and pipeline compiles. Anything not recorded is not_measured
/// with the reason, never 0.
fn load_phase_stats(run: &RunData, profile: &Profile, a: f64, b: f64) -> Value {
    // the port's own log when it has one: the present events' coverage is checked over the measured segments only
    let frame_time = match run.layer_frames.as_ref().or(run.frames.as_ref()) {
        None => nm(if run.summary_lines.is_some() { "the port logs no per-frame times (only interval averages)" } else { "no per-frame log from this port" }),
        Some(fr) => {
            let ms: Vec<f64> = fr.iter().filter(|f| a <= f.0 && f.0 < b).map(|f| f.1).collect();
            if ms.is_empty() {
                nm("no frame in this phase (the port logs from its first presented frame)")
            } else {
                let st = frame_stats(&ms);
                let ge = |lim: f64| ms.iter().filter(|m| **m >= lim).count();
                json!({"status": "measured", "frames": st.frames, "mean_ms": st.mean_ms, "p95_ms": st.p95_ms, "p99_ms": st.p99_ms,
                       "ge_100ms": ge(100.0), "ge_250ms": ge(250.0), "ge_1000ms": ge(1000.0), "longest_ms": st.max_ms})
            }
        }
    };
    let rows: Vec<&crate::runfolder::ProcMem> = run.procmem.iter().filter(|r| a <= r.t && r.t < b).collect();
    let no_mem = if run.procmem.is_empty() { "no process memory samples in this run" } else { "no process memory sample in this phase" };
    let col = |n: &str| -> Vec<f64> { rows.iter().filter_map(|r| r.get(n)).map(|x| x / GIB).collect() };
    let hard: Vec<(f64, f64)> = rows.iter().filter_map(|r| r.get("hard_faults").map(|v| (r.t, v))).collect();
    let hard_faults = if hard.len() < 2 { nm("fewer than two hard-fault samples in this phase") } else {
        let n = hard[hard.len() - 1].1 - hard[0].1;
        let span = hard[hard.len() - 1].0 - hard[0].0;
        json!({"status": "measured", "count": n as i64, "per_s": if span > 0.0 { num(round(n / span, 1)) } else { Value::Null }})
    };
    let w = |v: &[(f64, f64)]| v.iter().filter(|x| a <= x.0 && x.0 < b).map(|x| x.1).collect::<Vec<_>>();
    let gpu_rows: Vec<&IndexMap<String, Option<f64>>> = run.gpu_telemetry.iter().filter(|r| r.get("t").copied().flatten().is_some_and(|t| a <= t && t < b)).collect();
    let gpu_util: Vec<f64> = gpu_rows.iter().filter_map(|r| r.get("gpu_util_pct").copied().flatten()).collect();
    let eng: Vec<f64> = run.gpu_engine.iter().filter(|r| r.get("t").copied().flatten().is_some_and(|t| a <= t && t < b))
        .filter_map(|r| r.get("busiest_pct").copied().flatten()).collect();
    let gm: Vec<&(f64, Option<f64>, Option<f64>)> = run.gpumem.iter().filter(|g| a <= g.0 && g.0 < b).collect();
    let io: Vec<(f64, f64)> = rows.iter().filter_map(|r| r.get("io_read_bytes").map(|v| (r.t, v))).collect();
    let mib = (1u64 << 20) as f64;
    let disk_read = if io.len() < 2 { nm("fewer than two process I/O samples in this phase") } else {
        let rates: Vec<f64> = io.windows(2).filter(|p| p[1].0 > p[0].0).map(|p| (p[1].1 - p[0].1) / (p[1].0 - p[0].0) / mib).collect();
        let st = series_stat(&rates, 2);
        json!({"status": "measured", "mib_per_s_median": st.median, "mib_per_s_peak": st.peak, "total_mib": num(round((io[io.len() - 1].1 - io[0].1) / mib, 1)),
               "note": "all reads of the game process (files and paging), between the first and last sample of the phase"})
    };
    let compiles = if !profile.has("shader_compile_log") { nm("the port profile has no pipeline count in its stats line") } else {
        let c = compiles_in(&run.compile_lines(), a, b);
        if c["status"] == "measured" {
            json!({"status": "measured", "lines": c["lines"], "lines_with_compiles": c["lines_with_compiles"], "max_being_made": c["max_being_made"],
                   "total_made": nm("the stats line gives the pipelines being made at that moment, not a running total")})
        } else {
            nm("no stats line with a pipeline count in this phase")
        }
    };
    json!({
        "frame_time": frame_time,
        "memory": {
            "private_commit_gib": med_peak(&col("private_bytes"), 3, no_mem),
            "working_set_gib": med_peak(&col("working_set"), 3, no_mem),
            "private_working_set_gib": med_peak(&col("private_working_set"), 3, no_mem),
        },
        "hard_faults": hard_faults,
        "cpu": {
            "process_pct_of_all_logical": med_peak(&w(&run.proc_cpu), 1, "no process CPU sample in this phase"),
            "host_busiest_core_pct": med_peak(&w(&run.busiest_core), 1, "no host CPU sample in this phase"),
        },
        "gpu": {
            "utilisation_pct": med_peak(&gpu_util, 1, "no nvidia-smi sample in this phase"),
            "process_busiest_engine_pct": med_peak(&eng, 1, "no GPU engine sample of the game process in this phase"),
            "dedicated_gib": med_peak(&gm.iter().filter_map(|g| g.1).map(|x| x / GIB).collect::<Vec<_>>(), 3, "no GPU memory sample of the game process in this phase"),
            "shared_gib": med_peak(&gm.iter().filter_map(|g| g.2).map(|x| x / GIB).collect::<Vec<_>>(), 3, "no GPU memory sample of the game process in this phase"),
        },
        "disk_read": disk_read,
        "compiles": compiles,
    })
}

/// Loading (the owner, 2026-12-04: "do we measure & save load time? time to get into world?", "perf
/// during the loading of the game is actually pretty important"): each phase's wall-clock time
/// between the run's events and the shots' measurements over it, plus the totals; kept apart from
/// the frame-time statistics. A phase or a figure that was not recorded is not_measured with the
/// reason, never 0.
pub fn loading_block(run: &RunData, profile: &Profile, meta: &Value, t0: f64, title_gate: Option<&Value>) -> Value {
    let m = load_marks(run);
    let phases: Vec<Value> = LOAD_PHASES.iter().map(|(id, label, from, to)| match m.window(from, to) {
        Ok((a, b)) => json!({"id": id, "label": label, "status": "measured", "s": num(round(b - a, 3)), "stats": load_phase_stats(run, profile, a, b)}),
        Err(why) => json!({"id": id, "label": label, "status": "not_measured", "s": null, "reason": why}),
    }).collect();
    let total = |id: &str, label: &str, to: &str| {
        let end = if to == "t0" { Some(t0) } else { m.get(to) };
        match (m.launch, end) {
            (Some(a), Some(b)) if b >= a => json!({"id": id, "label": label, "status": "measured", "s": num(round(b - a, 3))}),
            (Some(_), Some(_)) => json!({"id": id, "label": label, "status": "not_measured", "s": null, "reason": format!("its end ({to}) came before the launch")}),
            (None, _) => json!({"id": id, "label": label, "status": "not_measured", "s": null, "reason": LoadMarks::why("launch")}),
            (_, None) => json!({"id": id, "label": label, "status": "not_measured", "s": null, "reason": LoadMarks::why(to)}),
        }
    };
    let totals = vec![
        total("launch_to_title", "Launch to title screen shown", "title"),
        total("launch_to_first_world_frame", "Launch to first world frame", "world"),
        total("launch_to_ready", "Launch to ready", "ready"),
        total("launch_to_t0", "Launch to the path's start (t0)", "t0"),
    ];
    let cache = meta.pointer("/shader_cache/state").filter(|v| truthy(v)).cloned().unwrap_or(json!("unknown"));
    let presses = run.events.iter().filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("key")).count() as u64;
    let n_press = title_gate.and_then(|t| t.get("presses")).and_then(|v| v.as_u64()).or_else(|| (presses > 0).then_some(presses));
    let mut out = json!({
        "kind": "loading",
        "note": "wall-clock seconds between the run's events, and the shots' measurements over each phase; load times and loading performance, not the shots' frame-time statistics. Comparable only between runs with the same shader cache state",
        "phases": phases,
        "totals": totals,
        "shader_cache_at_launch": cache,
        "warmup_pass_before": meta.get("warmup_before").cloned().unwrap_or(Value::Null),
        "title_presses": n_press,
    });
    if let Some(w) = warmup_record(meta) {
        out["warmup"] = w;
    }
    out
}

/// The shader warm-up's record (owner, 2026-12-04): its duration from the first world frame, the
/// route, the wait for the pipelines still being made and the compile totals, from run.json's
/// `warmup_summary` (the warm-up pass's own, or the pass before a measured run). None when no
/// warm-up pass ran.
fn warmup_record(meta: &Value) -> Option<Value> {
    let this = meta.get("warmup_pass").map(truthy).unwrap_or(false);
    let wtm = warm_then_measure(meta);
    let before = meta.get("warmup_before").map(truthy).unwrap_or(false);
    match meta.get("warmup_summary").filter(|v| v.is_object()) {
        Some(w) => {
            let mut w = w.clone();
            w["pass"] = json!(if this { "this run (the warm-up pass)" } else if wtm { WTM_PASS } else { "the warm-up pass before this run" });
            Some(w)
        }
        None if this || before => Some(json!({"status": "not_measured", "pass": if this { "this run (the warm-up pass)" } else if wtm { WTM_PASS } else { "the warm-up pass before this run" },
            "reason": "no warm-up record: the pass stopped before the end of its route, or the tool predates the record"})),
        None => None,
    }
}

/// The warm-up record's `pass` for "Warm shaders and run".
const WTM_PASS: &str = "a warm-up in the same game process, just before this measured pass";

/// "Warm shaders and run" (owner, 2026-12-04): the measured pass followed a shader warm-up in the
/// same game process (run.json `warm_then_measure`).
pub fn warm_then_measure(meta: &Value) -> bool {
    meta.get("warm_then_measure").map(truthy).unwrap_or(false)
}

/// "Warm shaders and run" whose warm-up never finished (run.json `warmup_before` false: the run
/// ended during it, e.g. the commit guard's stop): nothing was measured after a warm-up.
pub fn wtm_cut_short(meta: &Value) -> bool {
    warm_then_measure(meta) && meta.get("warmup_before") == Some(&Value::Bool(false))
}

/// The note of a warm-up cut short (the shader cache record, summary.md).
pub const WTM_CUT_NOTE: &str = "the warm-up in this game process was started and cut short before it finished: no shot was measured after a finished warm-up";

/// The run's frame-time row (`run_summary.frame_time`) pools the steady-state shots only: the
/// streaming shots (fast camera runs) are measured on their own. Its label says so wherever it is
/// shown next to the shots (mandy 2026-12-04: the run row's 3 frames of 1 s or more against 6 in
/// the shot table).
pub const EXCLUDING_STREAMING: &str = "excluding streaming shots";

/// "Short run · 4 of 10 scenes" for a report whose run measured a shot set (None: a full run):
/// shown near the score on the result card and in the HTML.
pub fn shot_set_words(rep: &Value) -> Option<String> {
    defs::shot_set_of(&rep["run"]).and_then(defs::shot_set_words)
}

/// What a shot set's label means (the HTML's hover, the summary).
pub const SHOT_SET_NOTE: &str = "Only these scenes were measured, so this score compares only with runs of the same scenes (other short runs), never with a full run.";

/// The warnings a run started with (events.jsonl `warning` events, written before the launch):
/// (code, text, the record for the report's `run.warnings`: the event without `event` and `t`) in
/// order, each code once. A camera that could not be pinned is never one (owner, 2026-12-05: "no,
/// refuse such runs"): the CAMERA_NOT_PINNED warnings of runs made by 1.0.7 before that are left
/// out, and their shots are invalid for the missing pin like any unpinned shot.
pub fn start_warnings_of(events: &[Value]) -> Vec<(String, String, Value)> {
    let mut out: Vec<(String, String, Value)> = vec![];
    for e in events.iter().filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("warning")) {
        if let (Some(c), Some(t)) = (e["code"].as_str(), e["text"].as_str()) {
            if c != "CAMERA_NOT_PINNED" && !out.iter().any(|o| o.0 == c) {
                let mut rec = e.clone();
                if let Some(o) = rec.as_object_mut() {
                    o.remove("event");
                    o.remove("t");
                }
                out.push((c.to_string(), t.to_string(), rec));
            }
        }
    }
    out
}

/// The short words of each warning a run started with (report `run.warnings`), for the result
/// picture and the HTML: "settings skipped: …", "PortWatch not matched". Empty for a run without
/// such warnings.
pub fn start_warning_words(rep: &Value) -> Vec<String> {
    rep.pointer("/run/warnings").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|w| {
        let text = w["text"].as_str().unwrap_or("");
        Some(match w["code"].as_str()? {
            "SETTINGS_SKIPPED" => format!("settings skipped: {}", w["skipped"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
                .filter(|s| !s.is_empty()).unwrap_or_else(|| text.to_string())),
            "PORTWATCH_NOT_MATCHED" => "PortWatch not matched: the preset's own settings".to_string(),
            // 1.0.19: read from the driver before Run, never changed by Bench
            "NV_SHADER_HEAP_DEFAULT" => match (w["mb"].as_u64(), w["min_mb"].as_u64()) {
                (Some(mb), Some(min)) => format!("NVIDIA shader heap {mb} MB, below the {min} MB the port's authors advise"),
                _ => text.to_string(),
            },
            "PORT_SWITCHES_SET" => format!("port switches: {}", w["switches"].as_object().map(|m| m.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default())).collect::<Vec<_>>().join(", "))
                .filter(|s| !s.is_empty()).unwrap_or_else(|| text.to_string())),
            _ => text.to_string(),
        })
    }).collect()
}

/// True when the run's frame-time row leaves streaming shots out (the path has some).
pub fn excludes_streaming(rep: &Value) -> bool {
    rep.pointer("/run_summary/categories/streaming/shots_total").and_then(|v| v.as_u64()).unwrap_or(0) > 0
}

/// The report's line for a measured pass that followed a warm-up in the same process.
pub const WTM_NOTE: &str = "measured after a warm-up in the same process: the warm-up's shaders were compiled in this game process just before, and the measured pass's commit and working set include the warm-up's residue";

/// The `SHADERS_TRANSLATED_DURING_MEASUREMENT` detail: the total over the measured shots, with
/// each shot's count when more than one has any; None when no shot has any.
fn first_use_detail(rows: &[Value]) -> Option<String> {
    let counts: Vec<(&str, u64)> = rows.iter().filter_map(|r| Some((r["id"].as_str()?, r["count"].as_u64()?))).filter(|c| c.1 > 0).collect();
    let total: u64 = counts.iter().map(|c| c.1).sum();
    if total == 0 {
        return None;
    }
    let per_shot = if counts.len() > 1 {
        format!(" ({})", counts.iter().map(|(id, n)| format!("{id} {n}")).collect::<Vec<_>>().join(", "))
    } else {
        String::new()
    };
    let (were, them) = if total == 1 { (" was", "it") } else { ("s were", "them") };
    Some(format!("{total} shader{were} set up for the first time during measurement{per_shot} \
        (the port's \"shader translated\" lines: translated, or read from the shader cache, while a shot ran); \
        no earlier part of this game process had used {them}"))
}

/// Shaders first used in the game process between `a` and `b` (the port's "shader translated"
/// lines, [`crate::runfolder::is_shader_first_use`]); None when the port's log has no such line at
/// all (it does not print them: nothing can be counted).
pub fn shaders_first_used_in(run: &RunData, a: f64, b: f64) -> Option<usize> {
    (!run.shader_first_uses.is_empty()).then(|| run.shader_first_uses.iter().filter(|t| a <= **t && **t < b).count())
}

/// The `measured_pass_shaders` block (1.0.17): None when the port prints no "shader translated" line.
pub fn measured_pass_shaders(run: &RunData, rows: Vec<Value>) -> Option<Value> {
    if run.shader_first_uses.is_empty() {
        return None;
    }
    let total: u64 = rows.iter().filter_map(|r| r["count"].as_u64()).sum();
    Some(json!({"status": "measured", "total": total, "in_run": run.shader_first_uses.len(), "per_segment": rows,
                "definition": "shaders set up for the first time in the game process inside each measured segment: the port's \"shader translated\" lines \
                               (a shader translated, or read from the shader cache, before its pipelines are made); nothing is translated before the launch \
                               (1.0.17), so the warm-up route translates what it uses and a measured shot should find none left"}))
}

/// The `measured-pass-shaders` run event (1.0.17): the measured segments' first-used shaders from a
/// loaded run folder and its segment windows; None when the port prints no "shader translated" line.
pub fn measured_pass_shaders_event(run: &RunData, windows: &[crate::segcols::SegWindow]) -> Option<Value> {
    let rows: Vec<Value> = windows.iter().filter(|w| w.measured)
        .filter_map(|w| shaders_first_used_in(run, w.start, w.end).map(|n| json!({"id": w.id, "count": n}))).collect();
    let block = measured_pass_shaders(run, rows)?;
    Some(json!({"event": "measured-pass-shaders", "total": block["total"], "in_run": block["in_run"], "per_segment": block["per_segment"],
                "warning": (block["total"].as_u64().unwrap_or(0) > 0).then_some("SHADERS_TRANSLATED_DURING_MEASUREMENT")}))
}

fn shader_cache_block(meta: &Value, profile: &Profile, rows: Vec<Value>, first_uses: Option<Value>) -> Value {
    let before = meta.get("shader_cache").filter(|v| truthy(v)).cloned()
        .unwrap_or(json!({"state": "unknown", "evidence": {"notes": ["not recorded for this run"]}}));
    let src = profile.cap("shader_compile_log").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null);
    let mut b = json!({
        "before_run": before,
        "warmup_pass_before": meta.get("warmup_before").cloned().unwrap_or(Value::Null),
        "this_run_is_warmup": meta.get("warmup_pass").map(truthy).unwrap_or(false),
        "compiles": {"source": src, "per_segment": rows,
                     "definition": "lines of the port's 5 s stats line ending inside the segment; 'being made' is the number of pipelines compiling at that moment (a line covers about the 5 s before its stamp)"},
    });
    // the shader pre-warm before the launch (docs/DESIGN.md, "Shader pre-warm"): only when recorded
    if let Some(p) = meta.get("prewarm").filter(|v| truthy(v)) {
        b["prewarm"] = p.clone();
    }
    b["measured_pass_shaders"] = first_uses.unwrap_or_else(|| json!({"status": "not_measured",
        "reason": "the port's play log has no \"shader translated\" line (missing, or a port that does not print them)"}));
    // "Warm shaders and run": the warm-up in the same process (its length and the shaders it made)
    if warm_then_measure(meta) {
        let w = meta.get("warm_then_measure_warmup").cloned().unwrap_or(json!({}));
        let cut = wtm_cut_short(meta);
        b["warm_then_measure"] = json!({"same_process": true, "warmup_s": w.get("warmup_s").cloned().unwrap_or(Value::Null),
            "shaders_compiled": w.get("shaders_compiled").cloned().unwrap_or(Value::Null), "note": if cut { WTM_CUT_NOTE } else { WTM_NOTE }});
        if cut {
            b["warm_then_measure"]["finished"] = json!(false);
        }
    }
    b
}

/// The port precompiled its shaders before the game started (its own preload finished, or every
/// pre-launch command did): the pre-warm record's outcome.
fn prewarm_preloaded(meta: &Value) -> bool {
    let Some(p) = meta.get("prewarm") else { return false };
    let preload_ok = p.pointer("/preload/outcome").and_then(|v| v.as_str()) == Some("ok");
    let cmds = p.get("commands").and_then(|v| v.as_array()).filter(|a| !a.is_empty());
    let cmds_ok = cmds.map(|a| a.iter().all(|c| c.get("outcome").and_then(|v| v.as_str()) == Some("ok"))).unwrap_or(false);
    preload_ok || cmds_ok
}

/// Options of `build` beyond the run and its definitions.
#[derive(Default, Clone)]
pub struct BuildOptions {
    /// profile id (default: the run's recorded profile, else "victory")
    pub layer: Option<String>,
    pub t0: Option<f64>,
    pub game_build: Option<String>,
    /// per-setting overrides (default: those the run recorded)
    pub overrides: Option<IndexMap<String, Value>>,
    /// {"root_label", "run_folder"}
    pub output: Option<Value>,
    /// the generator's git commit, if known
    pub git_commit: Option<String>,
    /// fixed generation time (epoch seconds) for reproducible output; default: now
    pub generated_at: Option<f64>,
    /// the version written as the generator's and harness's (default: [`GENERATOR_VERSION`];
    /// the golden tests pin the Python prototype's)
    pub generator_version: Option<String>,
}

fn sha_list(run: &RunData) -> Vec<Value> {
    run.files.iter().map(|f| f["sha256"].clone()).collect()
}

/// Python's json.dumps (default separators) of the report-id inputs.
fn id_inputs(run: &RunData, sc: &Loaded, path: &Loaded, preset: &Loaded) -> String {
    let files: Vec<String> = sha_list(run).iter().map(|s| format!("\"{}\"", py_str(s))).collect();
    format!("[\"{}\", \"{}\", \"{}\", \"{}\", [{}]]", run.run_id, sc.sha256, path.sha256, preset.sha256, files.join(", "))
}

const T0_FALLBACK_SOURCE: &str = "world_entry_plus_offset";
/// t0 of an old (1.0.22 to 1.0.24) run Bench stopped on low memory before the path could start: the stop.
const T0_GUARD_SOURCE: &str = "commit_guard_stop";

/// t0 of a run that ended early for another reason (crash, closed, timeout) before the path could
/// start: the end (1.0.25).
const T0_EARLY_SOURCE: &str = "run_ended_early";
/// A run that ended before its path (1.0.25): a crash, the port's process ending or closed from outside, a timeout.
pub const FLAG_RUN_ENDED_EARLY: &str = "RUN_ENDED_EARLY";

/// 1.0.26: the port crashed by itself at the end of the run (during the last shot, after it, or
/// while Bench was closing it) with every shot measured: the run is complete, with this warning.
pub const FLAG_PORT_CRASHED_AT_END: &str = "PORT_CRASHED_AT_END";
/// 1.0.26: as [`FLAG_PORT_CRASHED_AT_END`] for a port that ended with no sign of a crash (closed by
/// itself or from outside).
pub const FLAG_PORT_ENDED_AT_END: &str = "PORT_ENDED_AT_END";

/// 1.0.26: how the port ended by itself once the path had started (no early end): the `crash` or
/// `port-ended` event the runner wrote when the port's process was gone during the run's steps,
/// else the close's `kill` record (gone before the close request, or a crash exit code while
/// Bench closed it).
struct LateEnd {
    crash: bool,
    /// it ended while Bench was closing it (after the close request)
    closing: bool,
    /// "The game crashed (exception 0x887A0005: the graphics device was removed (device lost))"
    what: String,
    /// for the follow-on warnings: "the game crashed", "the port's process ended"
    cause: &'static str,
    kind: &'static str,
    exception: Option<String>,
    exit_code_hex: Option<String>,
    log: Option<String>,
}

fn late_end(run: &RunData) -> Option<LateEnd> {
    let hex = |v: &Value| v.as_u64().map(|c| format!("0x{:08X}", c as u32));
    let exc_words = |exc: &str| match crate::crash::exception_words(exc) {
        Some(w) => format!(" (exception {exc}: {w})"),
        None => format!(" (exception {exc})"),
    };
    let ended = run.events.iter().find(|e| matches!(e.get("event").and_then(|v| v.as_str()), Some("crash" | "port-ended")));
    if let Some(e) = ended {
        if e["event"] == json!("crash") {
            let exc = e["exception"].as_str().unwrap_or("?").to_string();
            let at = e["at"].as_str().map(|a| format!(" at {a}")).unwrap_or_default();
            return Some(LateEnd { crash: true, closing: false, what: format!("The game crashed{}{at}", exc_words(&exc)), cause: "the game crashed",
                                  kind: "crash", exit_code_hex: hex(&e["exit_code"]), exception: Some(exc),
                                  log: e["log"].as_str().filter(|l| !l.is_empty()).map(String::from) });
        }
        let code = hex(&e["exit_code"]);
        let outside = e["closed_from_outside"] == json!(true);
        let what = if outside {
            format!("The port was closed from outside (exit code {})", code.as_deref().unwrap_or("unknown"))
        } else if e["exit_code"].as_u64() == Some(0) {
            "The port's process closed by itself (exit code 0, no sign of a crash)".to_string()
        } else {
            format!("The port's process ended with no sign of a crash (exit code {})", code.as_deref().unwrap_or("unknown"))
        };
        return Some(LateEnd { crash: false, closing: false, what, cause: if outside { "the port was closed from outside" } else { "the port's process ended" },
                              kind: if outside { "closed_from_outside" } else { "ended" }, exception: None, exit_code_hex: code, log: None });
    }
    let k = run.event("kill", &[])?;
    let gone_before = k["graceful_skipped"].as_str() == Some("already exited");
    let code = k["exit_code"].as_u64().map(|c| c as u32);
    let crashed = code.is_some_and(crate::crash::is_crash_code);
    if !gone_before && !crashed {
        return None;
    }
    let exc = code.map(|c| format!("0x{c:08X}"));
    let what = match (crashed, &exc) {
        (true, Some(x)) => format!("The game crashed{}", exc_words(x)),
        _ if code == Some(0) => "The port's process closed by itself (exit code 0, no sign of a crash)".to_string(),
        _ if code.is_some_and(crate::crash::is_terminate_code) => format!("The port was closed from outside (exit code {})", exc.as_deref().unwrap_or("unknown")),
        _ => format!("The port's process ended with no sign of a crash (exit code {})", exc.as_deref().unwrap_or("unknown")),
    };
    let outside = !crashed && code.is_some_and(crate::crash::is_terminate_code);
    Some(LateEnd { crash: crashed, closing: !gone_before, what,
                   cause: if crashed { "the game crashed" } else if outside { "the port was closed from outside" } else { "the port's process ended" },
                   kind: if crashed { "crash" } else if outside { "closed_from_outside" } else { "ended" },
                   exception: if crashed { exc.clone() } else { None }, exit_code_hex: exc, log: None })
}

/// The warning's text for a port that ended by itself at the end of the run (1.0.26), and when:
/// "during_last_shot", "after_last_shot" or "while_closing". `last`: the last measured segment's
/// shot, its window and its last frame.
fn late_end_text(l: &LateEnd, last: Option<&(String, f64, f64, Option<f64>)>, measured: usize, total: usize) -> (&'static str, String, Value) {
    let shots = if total == 1 { "the shot has frame times".to_string() } else { format!("all {total} shots have frame times") };
    let log = l.log.as_ref().map(|p| format!(" Crash log: {p}.")).unwrap_or_default();
    let _ = measured;
    match last {
        Some((shot, a, b, Some(end))) if !l.closing && *end < *b - 0.5 => {
            let (rec, len, before) = (end - a, b - a, b - end);
            let text = format!("{} about {} s before the end of the last shot ({shot}), before Bench asked it to close. Bench does not count this against the run: \
                                {shots}; the last shot holds {rec:.1} s of its {len:.0} s and is scored on what it holds.{log}",
                               l.what, (before.round() as i64).max(1));
            ("during_last_shot", text, json!({"last_shot": shot, "last_shot_recorded_s": num(round(rec, 1)), "last_shot_planned_s": num(round(len, 1)),
                                              "seconds_before_end": num(round(before, 1))}))
        }
        _ if l.closing => ("while_closing", format!("{} while Bench was closing it, after the last shot. Bench does not count this against the run: {shots}, in full.{log}", l.what), json!({})),
        _ => ("after_last_shot", format!("{} after the last shot, before Bench asked it to close. Bench does not count this against the run: {shots}, in full.{log}", l.what), json!({})),
    }
}

const GUARD_TEXT_FALLBACK: &str = "Bench stopped the port to keep the PC from running out of memory";
const GUARD_EXIT: &str = "the commit guard ended the port at once to keep the PC from running out of memory (no graceful close was asked)";
/// Read side only (run folders from 1.0.22 to 1.0.24, whose port Bench stopped on low memory):
/// 1.0.22-1.0.23 stop texts carried this sentence whatever was measured.
const GUARD_OLD_SHOTS: &str = " Shots measured before the stop keep their numbers.";

/// An old run's stored stop in words (read side only), with what the shots kept:
/// "keep their numbers" only when shots were measured before the stop (1.0.23 said it after a stop
/// during the warm-up, before any shot).
pub fn guard_text(stop: &str, measured: usize, total: usize) -> String {
    ended_text(stop, measured, total, "the stop")
}

/// [`guard_text`] for any early end (`at`: "the stop", "the end of the run").
pub fn ended_text(reason: &str, measured: usize, total: usize, at: &str) -> String {
    let base = reason.trim_end().strip_suffix(GUARD_OLD_SHOTS.trim_start()).map(str::trim_end).unwrap_or(reason.trim_end()).to_string();
    let base = if base.ends_with('.') { base } else { format!("{base}.") };
    match (measured, total) {
        (0, 0) => base,
        (0, t) => format!("{base} No shot had been measured before {at} (0 of {t})."),
        (m, t) => format!("{base} The {m} of {t} shot{} measured before {at} keep their numbers.", if t == 1 { "" } else { "s" }),
    }
}

/// How a run ended before its measured shots (1.0.25): an old run's stored stop (event
/// `commit-guard-stop`, 1.0.22 to 1.0.24) or an early end the runner recorded (`run-ended-early`: a crash, the
/// port's process ending or closed from outside, a timeout). The follow-on warnings name it as
/// their cause instead of reading like separate faults.
struct EarlyEnd {
    t: f64,
    guard: bool,
    /// "the commit guard stopped the run", "the game crashed", ...
    cause: &'static str,
    ev: Value,
}

fn early_end(run: &RunData) -> Option<EarlyEnd> {
    let find = |name: &str| run.events.iter().find(|e| e.get("event").and_then(|v| v.as_str()) == Some(name));
    if let Some(e) = find("commit-guard-stop") {
        return Some(EarlyEnd { t: e["t"].as_f64()?, guard: true, cause: "the commit guard stopped the run", ev: e.clone() });
    }
    let e = find("run-ended-early")?;
    let cause = match e["kind"].as_str() {
        Some("crash") => "the game crashed",
        Some("closed_from_outside") => "the port was closed from outside",
        Some("ended") => "the port's process ended",
        Some("timeout") => "a step of the run timed out",
        _ => "the run ended early",
    };
    Some(EarlyEnd { t: e["t"].as_f64()?, guard: false, cause, ev: e.clone() })
}

/// The heading of an early end (summary.md, the HTML), by `run.ended_early.kind`.
fn ended_heading(kind: &str) -> &'static str {
    match kind {
        "crash" => "The game crashed before the measured shots",
        "closed_from_outside" => "The port was closed from outside before the measured shots",
        "ended" => "The port's process ended before the measured shots",
        "timeout" => "A step timed out before the measured shots",
        _ => "The run ended before the measured shots",
    }
}

/// The early end's block of a report: `run.commit_guard` or `run.ended_early` (1.0.25), with its
/// heading, the reason text, and the memory from the launch to the end.
pub fn early_block(rep: &Value) -> Option<(&Value, &'static str)> {
    if let Some(b) = rep.pointer("/run/commit_guard").filter(|b| b.is_object()) {
        return Some((b, "Stopped by Bench to keep the PC from running out of memory"));
    }
    let b = rep.pointer("/run/ended_early").filter(|b| b.is_object())?;
    Some((b, ended_heading(b["kind"].as_str().unwrap_or(""))))
}

/// 1.0.26: `run.port_ended` of a report whose port ended by itself at the end of the run with every
/// shot measured (PORT_CRASHED_AT_END / PORT_ENDED_AT_END): the run is complete; its heading and
/// text say when the port ended.
pub fn port_ended_block(rep: &Value) -> Option<&Value> {
    rep.pointer("/run/port_ended").filter(|b| b.is_object() && b["completed"] == json!(true))
}

/// `run.ended_early` (1.0.25): the reason, what ended the run, and the game process's memory from
/// the launch to the end.
fn ended_early_block(run: &RunData, e: &Value, text: String) -> Value {
    let t = e["t"].as_f64().unwrap_or(0.0);
    let launch = load_marks(run).launch;
    let kind = e["kind"].as_str().unwrap_or("failed");
    let mut b = json!({"text": text, "kind": kind, "heading": ended_heading(kind),
                       "after_launch_s": launch.map(|l| num(round(t - l, 1))).unwrap_or(Value::Null)});
    if let Some(l) = launch {
        b["memory"] = memory_block(run, l, t + 1.0).0;
        b["memory_window"] = json!("from the launch to the end of the run");
    }
    b
}

/// An old run's stored stop (`run.commit_guard`, 1.0.23/1.0.24 run folders; read side only): what
/// was recorded and the game process's memory from the launch to the stop.
fn commit_guard_block(run: &RunData, e: &Value) -> Value {
    let t = e["t"].as_f64().unwrap_or(0.0);
    let launch = load_marks(run).launch;
    let gib = |k: &str| e[k].as_f64().map(|b| num(round(b / GIB, 2))).unwrap_or(Value::Null);
    let held: Vec<Value> = e["held"].as_array().into_iter().flatten().map(|h| json!({
        "pid": h["pid"], "name": h["name"], "private_commit_gib": h["private_bytes"].as_f64().map(|b| num(round(b / GIB, 2))).unwrap_or(Value::Null)})).collect();
    let mut b = json!({
        "text": e["text"],
        "after_launch_s": launch.map(|l| num(round(t - l, 1))).unwrap_or(Value::Null),
        "floor_gib": gib("floor_bytes"), "free_gib": gib("free_bytes"), "limit_gib": gib("limit_bytes"),
        "free_after_gib": gib("free_after_bytes"), "free_after_s": e.get("free_after_s").cloned().unwrap_or(Value::Null),
        "held": held,
    });
    if let Some(l) = launch {
        // the sample just after the stop still sees the process: up to the stop and one second more
        b["memory"] = memory_block(run, l, t + 1.0).0;
        b["memory_window"] = json!("from the launch to Bench's stop");
    }
    b
}

/// The path's t0 (epoch seconds) and where it came from: `given`, else the camera-pin event (a
/// `t0` marker wins), else world entry plus the path's pin offset (`world_entry_plus_offset`).
pub fn find_t0(run: &RunData, path: &Value, given: Option<f64>) -> (Option<f64>, &'static str) {
    let mut t0 = given;
    let mut t0_source = "camera_pin_event";
    if t0.is_none() {
        t0 = run.t_pin();
        if let Some(m) = run.markers.iter().find(|m| m.get("event").and_then(|v| v.as_str()) == Some("t0")) {
            t0 = m["t"].as_f64();
            t0_source = "markers";
        }
    }
    if t0.is_none() {
        if let Some(w) = run.t_first_3d_frame() {
            t0 = Some(w + path.pointer("/timing/world_entry_to_pin_s").and_then(|v| v.as_f64()).unwrap_or(0.0));
            t0_source = T0_FALLBACK_SOURCE;
        }
    }
    (t0, t0_source)
}

/// The path's segments placed on the run's clock, as the report cuts them (each segment's window
/// from its markers when the runner wrote them, a streaming gate shifts the rest of the timeline;
/// else planned from t0; a frame or sample belongs to the segment whose `[start, end)` holds its
/// time). None when the run has no t0.
pub fn segment_windows(run: &RunData, path: &Value) -> Option<Vec<crate::segcols::SegWindow>> {
    let t0 = find_t0(run, path, None).0?;
    Some(defs::plan(path).into_iter().map(|s| {
        let (start, end) = seg_window(run, &s, t0);
        crate::segcols::SegWindow { id: s.id, shot: s.shot, role: s.role, measured: s.measured, start, end }
    }).collect())
}

/// Build the report from a loaded run folder.
pub fn build(run: &RunData, scenario: &Loaded, path: &Loaded, preset: &Loaded, src: &Source, opt: &BuildOptions) -> Result<Report, String> {
    let mut flags = Flags::default();
    let notes: Vec<String> = vec![];
    let meta = &run.meta;
    let layer = opt.layer.clone().or_else(|| meta.pointer("/layer/profile").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from))
        .unwrap_or_else(|| "victory".into());
    let profile = layers::get_profile(&layer, src).map_err(|e| e.0)?;
    let ov = match &opt.overrides {
        Some(o) => o.clone(),
        None => layers::overrides_from_value(meta.get("overrides").unwrap_or(&Value::Null))?,
    };
    let mut resolved = layers::resolve(preset, &ov);
    // closest PortWatch: the run applied the closest settings the port supports, not the preset's
    // (run.json portwatch.settings_used); never an exact PortWatch result (PORTWATCH_CLOSEST)
    let pw_meta = meta.get("portwatch").filter(|p| p.is_object());
    let pw_planned = pw_meta.filter(|p| p.get("match").and_then(|v| v.as_str()) == Some("closest"));
    let mut pw_mismatches: Vec<crate::portwatch::Mismatch> = pw_planned.and_then(|p| p.get("mismatches"))
        .and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    // what the run itself shows (mandy 2026-12-04): a runtime the settings asked for was missing
    // (DLSS_UNAVAILABLE), or the port's log shows another internal resolution or mode than asked
    // (profile [portwatch] render_log). The captured window never decides (owner, 2026-12-04: "look
    // as long as internal res is good then i'm good"). Such a run is never an exact PortWatch result.
    let pw_seen = pw_meta.and_then(|_| crate::portwatch::render_seen_in(&profile, &run.folder));
    let mut pw_after = pw_meta.map(|pw| crate::portwatch::found_after_run(pw, &run.events, &pw_mismatches, pw_seen.as_ref())).unwrap_or_default();
    // the port's own switches set for this run (`launch --port-env`): the port did not run as it
    // ships, so the run is never an exact PortWatch result (PORTWATCH_CLOSEST, a warning)
    let port_switches = meta.get("port_switches").and_then(|v| v.as_object()).filter(|m| !m.is_empty())
        .map(|ps| ps.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default())).collect::<Vec<_>>().join(", "));
    if let (Some(_), Some(list)) = (pw_meta, &port_switches) {
        pw_after.push(crate::portwatch::Mismatch { setting: "port_switches".into(), asked: "none".into(), used: list.clone(),
            why: format!("port switches set for this run (launch --port-env): {list}; the port did not run as it ships"),
            plain: "set for this run".into() });
    }
    let pw_closest = pw_meta.filter(|_| pw_planned.is_some() || !pw_after.is_empty());
    if let Some(used) = pw_closest.and_then(|p| p.get("settings_used")).and_then(|v| v.as_object()) {
        // a setting left to the port's own default is absent there: null here (the schema lists every setting)
        resolved.settings = resolved.settings.keys().map(|k| (k.clone(), used.get(k).cloned().unwrap_or(Value::Null))).collect();
    }
    if pw_after.iter().any(|m| m.setting == "upscaler") {
        // its runtime was missing: the port ran its own upscaling, whatever the switch said
        for k in ["upscaler", "upscaler_mode"] {
            if resolved.settings.contains_key(k) {
                resolved.settings.insert(k.into(), Value::Null);
            }
        }
    }
    if pw_planned.is_some() {
        pw_mismatches.extend(pw_after.iter().cloned());
        flags.add(crate::portwatch::FLAG_CLOSEST, "warn", format!("not exact PortWatch: this port can't run PortWatch exactly, so the run used the closest settings ({}); \
            the score is shown but is not a PortWatch result and is never ranked as one", crate::portwatch::short_line(&pw_mismatches)), None);
    } else if !pw_after.is_empty() {
        pw_mismatches = pw_after.clone();
        flags.add(crate::portwatch::FLAG_CLOSEST, "warn", format!("not exact PortWatch: the run was planned as the exact PortWatch, but it ran with other settings ({}); \
            the score is shown but is not a PortWatch result and is never ranked as one", crate::portwatch::short_line(&pw_mismatches)), None);
    }
    if resolved.custom() {
        flags.add("CUSTOM_SETTINGS", "info", format!("settings changed from the preset: {}", resolved.overrides.iter()
            .map(|o| format!("{} {} -> {}", o.key, py_str(&o.preset_value), py_str(&o.value))).collect::<Vec<_>>().join(", ")), None);
    }
    if profile.status == "fallback" {
        flags.add("LAYER_UNKNOWN", "warn", "no adapter profile recognised the port: settings and camera were not controlled", None);
    }
    let unc: Vec<&String> = resolved.settings.keys().filter(|k| !profile.supports_setting(k)).collect();
    if !unc.is_empty() {
        flags.add("SETTINGS_UNCONTROLLED", "warn", format!("the port cannot set these, so they ran at its own defaults: {}",
            unc.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")), None);
    }
    let sc_before = meta.pointer("/shader_cache/state").and_then(|v| v.as_str());
    // the commit guard's stop (1.0.22), read once: the follow-on warnings say when it is their cause
    let early = early_end(run);
    let guard_stop = early.as_ref().filter(|e| e.guard).map(|e| &e.ev);
    let end_t = early.as_ref().map(|e| e.t);
    let cause = early.as_ref().map(|e| e.cause).unwrap_or("");
    let wtm_cut = wtm_cut_short(meta);
    if matches!(sc_before, Some("cold" | "stale" | "partial" | "unknown")) && !meta.get("warmup_before").map(truthy).unwrap_or(false) {
        if wtm_cut {
            // 1.0.25: one true statement (it said "no warm-up pass ran" next to "measured after a
            // warm-up" on a larp run the guard stopped during the warm-up)
            flags.add("SHADER_CACHE_NOT_WARM", "warn", format!("the shader cache was {} before the run; the warm-up in this game process (Warm shaders and run) was started and cut short {} before it finished, so no shot was measured after a finished warm-up",
                sc_before.unwrap(), if guard_stop.is_some() { "by the commit guard's stop".to_string() } else if early.is_some() { format!("when {cause}") } else { "by the end of the run".to_string() }), None);
        } else if prewarm_preloaded(meta) {
            // the port precompiled before its window: pipelines outside its list may still compile in the world (see compiles)
            flags.add("SHADER_CACHE_PRELOADED", "info", format!("the shader cache was {} before the run; no warm-up pass ran, the port precompiled its shaders and listed pipelines before the game started (shader_cache.prewarm); pipelines outside its list may still compile in the world", sc_before.unwrap()), None);
        } else {
            flags.add("SHADER_CACHE_NOT_WARM", "warn", format!("the shader cache was {} before the run and no warm-up pass ran", sc_before.unwrap()), None);
        }
    }
    if meta.get("warmup_pass").map(truthy).unwrap_or(false) {
        flags.add("WARMUP_PASS", "warn", "this run was a shader warm-up pass, not a regular measured run", None);
    }
    if warm_then_measure(meta) && !wtm_cut {
        flags.add("WARM_THEN_MEASURE", "info", WTM_NOTE, None);
    }
    let requires: Vec<String> = path.data.get("requires").and_then(|v| v.as_array()).into_iter().flatten().map(py_str).collect();
    let tool_player = profile.has("camera_pin")
        || run.events.iter().any(|e| e.get("event").and_then(|v| v.as_str()) == Some("camera-path") && e["played"] == json!(true));
    for req in &requires {
        // the tool's own path player plays the moves through the camera pin: no port player needed
        if req == "camera_path_player" && tool_player {
            continue;
        }
        if req != "camera_pin" && !profile.has(req) {
            flags.add("CAPABILITY_MISSING", "warn", format!("the path needs {req}, which the {} adapter does not provide", profile.id), None);
        }
    }

    // --- t0
    let (t0, mut t0_source) = find_t0(run, &path.data, opt.t0);
    if t0_source == T0_FALLBACK_SOURCE {
        flags.add("T0_FALLBACK", "warn", "no camera-pin event: t0 is world entry plus the path's pin offset", None);
    }
    // a run that ended before its world still gets its report (1.0.25): the path is placed at the
    // end, so every shot is "not measured" (no frames), and the memory from the launch to the end
    // is in `run.ended_early`; read side only: a run folder from 1.0.22 to 1.0.24 whose port Bench
    // stopped on low memory regenerates the same way, with `run.commit_guard`
    let t0 = match (t0, early.as_ref()) {
        (Some(t), _) => t,
        (None, Some(e)) => {
            t0_source = if e.guard { T0_GUARD_SOURCE } else { T0_EARLY_SOURCE };
            e.t
        }
        (None, None) => return Err("cannot place the path: no camera-pin event, marker or world entry in the run".into()),
    };

    let shots = defs::path_shots(&path.data);
    let shot_of: IndexMap<String, &Value> = shots.iter().map(|s| (py_str(&s["id"]), s)).collect();
    let pstatus = path.data.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if !["scouted", "partial"].contains(&pstatus) {
        flags.add("PATH_UNSCOUTED", "warn", format!("path {} is {pstatus}: its poses are placeholders", path.id), None);
    }

    // --- frame-time source: the game's present events over the port's own log when they cover the
    // measured segments (coordinator, 2026-12-04), the same boundary rule for both
    let measured_windows: Vec<(String, f64, f64)> = defs::plan(&path.data).iter().filter(|s| s.measured)
        .map(|s| { let (a, b) = seg_window(run, s, t0); (s.id.clone(), a, b) }).collect();
    let choice = present_choice(run, &measured_windows);
    // a frame counts in one measured window at most (frame_in_once)
    let mw: Vec<(f64, f64)> = measured_windows.iter().map(|(_, a, b)| (*a, *b)).collect();
    let promoted: RunData;
    let run: &RunData = if choice == PresentChoice::Use {
        let mut r = run.clone();
        crate::runfolder::use_present_frames(&mut r);
        promoted = r;
        &promoted
    } else {
        run
    };
    let no_capture = present_capture_note(meta);
    let mut source = if let Some(by) = &run.frames_by {
        let (clock, label) = if by == crate::runfolder::FRAMES_BY_PRESENTMON {
            ("the user's PresentMon: call times of the game's displayed presents (QPC), placed on the harness clock", FRAMES_LABEL_PRESENTMON)
        } else {
            ("the tool's own ETW capture: call times of the game process's Present calls on its main swap chain (QPC), placed on the harness clock", FRAMES_LABEL_BENCH)
        };
        json!({"kind": "present_events", "clock": clock, "boundary_rule": "a frame belongs to the segment containing its present's call time",
               "exact": true, "by": "bench", "label": label})
    } else if run.frames.is_some() {
        json!({"kind": "per_frame_csv", "clock": "port present timestamps, aligned to the harness clock by the run's recorded origin",
               "boundary_rule": "a frame belongs to the segment containing its present time", "exact": true, "by": "layer", "label": FRAMES_LABEL_LAYER})
    } else if run.summary_from_stats {
        let every = average_interval_s(run);
        let n = every.map(secs_words).unwrap_or_else(|| "few-second".into());
        flags.add("APPROXIMATE_FRAME_TIMES", "info", format!("frame times come from the port's stats lines (one average every {n}; it logs no per-frame or per-second times): each shot's numbers come from the {n} averages overlapping it, each weighted by the part of its interval inside the shot (an average more than half outside a shot covers the teleport or load next to it and is left out, unless no other average covers the shot), and every frame of an average counts at its mean, so percentiles, lows, the longest frame and hitch counts are estimates{no_capture}"), None);
        json!({"kind": "stats_line_average", "clock": "port stats lines stamped in UTC, one every few seconds; segment boundaries on the same wall clock",
               "boundary_rule": "every stats line whose interval overlaps the segment counts, its frames scaled by the share of its interval inside the segment (1.0.17; before, only lines wholly inside counted); 1.0.20: a line straddling a segment edge counts only when its middle lies inside the segment, else the line overlapping it most", "exact": false,
               "by": "layer", "label": FRAMES_LABEL_LAYER_AVERAGES, "average_s": every})
    } else {
        flags.add("APPROXIMATE_FRAME_TIMES", "info", format!("frame times come from per-second summaries: percentiles and lows are reconstructed, p1/p5, jitter and stutter are unavailable, >=250/1000 ms counts are lower bounds{no_capture}"), None);
        json!({"kind": "per_second_log_summary", "clock": "port log lines stamped in UTC; segment boundaries on the same wall clock (about 1 s resolution)",
               "boundary_rule": "a summary line counts when the second it covers lies wholly inside the segment; when no second does, the lines overlapping it count by their part inside (1.0.17)", "exact": false,
               "by": "layer", "label": FRAMES_LABEL_LAYER_SUMMARY})
    };
    if let PresentChoice::Fallback(why) = &choice {
        source["fallback_reason"] = json!(why);
    }
    // 1.0.19: rows of the port's per-frame log that could not be read are skipped, not fatal
    if run.frame_rows_skipped > 0 {
        let n = run.frame_rows_skipped;
        flags.add("FRAME_ROWS_SKIPPED", "warn", format!("{n} row{} of the port's per-frame log could not be read (a frame time that is not a number above 0, such as NaN or inf, or a time that is not a number) and {} left out of the frame times",
            if n == 1 { "" } else { "s" }, if n == 1 { "was" } else { "were" }), None);
    }
    // 1.0.19: Bench's own present capture measured with a gap (lost events, presents it could not
    // trace): its frames are kept, the gap is a warning with its reason
    let tracker_gap = run.meta.pointer("/external_tools/present_etw").filter(|e| e["status"].as_str() == Some("measured"))
        .and_then(|e| e["warning"].as_str()).filter(|w| !w.is_empty()).map(String::from);
    // 1.0.23: Bench's present events are the frame-time source but some or all measured shots have
    // none of them (the session ended early, e.g. stopped from outside): said in plain words, with
    // the shots that use the port's averages instead; nothing is dropped
    let shortfall = if run.frames_by.as_deref() == Some(crate::runfolder::FRAMES_BY_ETW) {
        present_shortfall(run.frames.as_deref().unwrap_or(&[]), &measured_windows)
    } else {
        None
    };
    match (shortfall, tracker_gap) {
        (Some(s), Some(w)) => flags.add(FLAG_PRESENT_EVENTS_GAP, "warn", format!("{s}; the capture also says: {w}"), None),
        (Some(s), None) => flags.add(FLAG_PRESENT_EVENTS_GAP, "warn", s, None),
        (None, Some(w)) => flags.add(FLAG_PRESENT_EVENTS_GAP, "warn", format!("{PRESENT_EVENTS_WORDS} (per-frame times) measured with a gap: {w}"), None),
        (None, None) => {}
    }
    // 1.0.19: the camera (or the clock) not fully put back in the game after the run
    if let Some(e) = run.events.iter().rev().find(|e| e.get("event").and_then(|v| v.as_str()) == Some("camera-restore") && e["ok"] == json!(false)) {
        flags.add(FLAG_CAMERA_NOT_RESTORED, "warn", format!("the camera was not fully put back in the game after the run (the measurement is not affected): {}",
            e["error"].as_str().unwrap_or("no reason recorded")), None);
    }
    // read side only (run folders from 1.0.22 to 1.0.24): the stored stop, a warning with its stored text
    if let Some(e) = guard_stop {
        // the detail gets what the shots kept once they are counted (below)
        flags.add(FLAG_COMMIT_GUARD_STOP, "warn", e["text"].as_str().unwrap_or(GUARD_TEXT_FALLBACK).to_string(), None);
    } else if let Some(e) = early.as_ref() {
        // 1.0.25: any other early end, its reason first (the runner's words); a warning, never a verdict
        flags.add(FLAG_RUN_ENDED_EARLY, "warn", e.ev["text"].as_str().unwrap_or(e.cause).to_string(), None);
    }

    // --- segments
    let timeline = defs::plan(&path.data);
    let live_sets: Vec<f64> = run.events.iter().filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("live-set")).filter_map(|e| e["t"].as_f64()).collect();
    let guard = InputGuard::from_run(run);
    let minimized = minimized_spans(&run.events);
    let (mut shots_input, mut shots_front): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let pinned_needed = requires.iter().any(|r| r == "camera_pin");
    let clock_needed = requires.iter().any(|r| r == "clock_pin");
    // The user's own PresentMon / nvidia-smi (never bundled): the runner records whether it found
    // and ran them (run.json `external_tools`); older runs say nothing and get no flag.
    for (tool, code, what) in [("presentmon", "FG_DISPLAYED_NOT_MEASURED", "displayed frames (and so generated frames) were not measured"),
                               ("nvidia_smi", "GPU_TELEMETRY_NOT_MEASURED", "GPU clocks, power, temperature and memory were not measured")] {
        if let Some(t) = run.meta.pointer(&format!("/external_tools/{tool}")) {
            let status = t["status"].as_str().unwrap_or("");
            let have_presents = run.presents.as_ref().map(|p| !p.is_empty()).unwrap_or(false);
            // displayed frames come from PresentMon or, when it is not used, the tool's own ETW capture (1.6.0)
            let etw = run.meta.pointer("/external_tools/present_etw");
            let etw_measured = tool == "presentmon" && etw.and_then(|e| e["status"].as_str()) == Some("measured");
            let measured = (status == "measured" || etw_measured) && (tool != "presentmon" || have_presents);
            if !measured {
                let mut why = t["reason"].as_str().unwrap_or(status).to_string();
                if let Some(e) = etw.filter(|_| tool == "presentmon") {
                    let es = e["status"].as_str().unwrap_or("");
                    why = format!("PresentMon: {why}; the tool's own capture: {}", e["reason"].as_str().unwrap_or(es));
                }
                flags.add(code, "info", format!("{what}: {why}"), None);
            }
        }
    }
    // A runtime the port loads from its home (DLSS) was not found for the harness's layer home:
    // a warning when the settings ask for it, else information.
    for e in run.events.iter().filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("layer-runtime") && e["found"] == json!(false)) {
        let wanted = e["wanted"] == json!(true);
        let flag = e["flag"].as_str().unwrap_or("DLSS_UNAVAILABLE");
        let what = crate::portwatch::runtime_name(flag);
        flags.add(flag, if wanted { "warn" } else { "info" },
            format!("{}: {}", if wanted { format!("the settings ask for {what}, but its runtime is unavailable") } else { format!("{what}'s runtime is unavailable") },
                e["reason"].as_str().unwrap_or("no reason recorded")), None);
    }
    // 1.4.0: the path's fixed time of day (and weather), set straight after the pause; requested
    // and observed at pin and at the end of each measured segment, as plain data: no flag and no
    // effect on validity (the owner, 2026-12-04: the TIME_OF_DAY_NOT_SET warning is removed), and
    // no CLOCK_NOT_PINNED either when the path names a time.
    let tod = time_of_day_request(&path.data);
    let tod_ev = run.event("time-of-day", &[]);
    let wx_ev = run.event("weather", &[]);
    let mut run_tod = Value::Null;
    if let Some((req, wreq)) = &tod {
        let set = tod_ev.map(|e| e["set"] == json!(true)).unwrap_or(false);
        let reason = |e: Option<&Value>| e.map(|e| e["reason"].as_str().unwrap_or("no reason recorded").to_string())
            .unwrap_or_else(|| "the run recorded no attempt to set it".into());
        let wset = wreq.as_ref().map(|_| wx_ev.map(|e| e["set"] == json!(true)).unwrap_or(false));
        run_tod = json!({"requested": req, "set": set, "observed_at_pin": tod_ev.map(|e| e["observed"].clone()).unwrap_or(Value::Null),
                         "weather_requested": wreq, "weather_set": wset,
                         "weather_at_pin": wx_ev.map(|e| e["observed"].clone()).unwrap_or(Value::Null),
                         "reason": if set { Value::Null } else { json!(reason(tod_ev)) }});
    }
    if clock_needed && tod.is_none() {
        if let Some(e) = run.event("clock-pin", &[("pinned", json!(false))]) {
            flags.add("CLOCK_NOT_PINNED", "warn", format!("the game clock was not paused: {}", e["reason"].as_str().unwrap_or("no reason recorded")), None);
        }
    }
    // A verified camera pin is a precondition of measurement (the owner, 2026-12-04): a pin that
    // failed before t0 means nothing was measured; one lost during the path ends the measurement
    // there (the run stopped). Data after that moment are not counted.
    let why = |e: &Value| e["reason"].as_str().unwrap_or("no reason recorded").to_string();
    let pin_failed = run.event("camera-pin", &[("pinned", json!(false))]).map(why);
    let pin_lost = run.event("camera-pin-lost", &[]).map(|e| (e["t"].as_f64().unwrap_or(t0), py_str(&e["segment"]), why(e)));
    if let Some(w) = &pin_failed {
        flags.add("CAMERA_NOT_PINNED", "warn", format!("the camera could not be pinned, so nothing was measured: {w}"), None);
    }
    let pin_cut = if pin_failed.is_some() { Some(t0) } else { pin_lost.as_ref().map(|l| l.0) };
    // what a run started with despite it (owner, 2026-12-04: "Yes, warnings"): PortWatch not
    // matched, settings this port cannot apply. Each is a warning; the run stays valid. (A camera
    // that cannot be pinned refuses the run instead: owner, 2026-12-05.)
    let started_with = start_warnings_of(&run.events);
    for (code, text, _) in &started_with {
        flags.add(code, "warn", text.clone(), None);
    }
    let compile_lines = run.compile_lines();
    let mut segments: Vec<Value> = vec![];
    let mut compile_rows = vec![];
    // 1.0.17: shaders first used in the process during each measured segment (the port's "shader
    // translated" lines), where the port prints them
    let mut first_use_rows: Vec<Value> = vec![];
    let mut windows: Vec<(f64, f64)> = vec![];
    let mut xcheck_windows: Vec<(String, f64, f64)> = vec![];
    // the streaming focus: asked for but not set means the world streamed around the player only
    if let Some(e) = run.event("stream-focus", &[("set", json!(false))]) {
        let off = e["reason"].as_str().is_some_and(|r| r.starts_with("turned off"));
        flags.add("STREAM_FOCUS_NOT_SET", if off { "info" } else { "warn" }, format!("the world was streamed around the player, not the camera: {}", e["reason"].as_str().unwrap_or("no reason recorded")), None);
    }
    // no quiet window before the launch: the test started anyway (the owner's PC is never fully quiet)
    if let Some(e) = run.event("host-not-quiet", &[]) {
        let pct = |v: &Value| v.as_f64().map(|x| format!("{x:.0} %")).unwrap_or_else(|| "not measured".into());
        let disks = e["disk_busy_avg_pct"].as_object().map(|m| m.iter().map(|(d, v)| format!("{d} {}", pct(v))).collect::<Vec<_>>().join(", ")).filter(|s| !s.is_empty())
            .unwrap_or_else(|| "not measured".into());
        flags.add("HOST_NOT_QUIET", "warn", format!("no {} s quiet window (disks under {} % busy, CPU under {} %) came within {} s, so the test started anyway; over the wait: CPU {} on average, disks busy {} on average",
            e["window_s"].as_f64().unwrap_or(0.0), e["disk_busy_max_pct"].as_f64().unwrap_or(0.0), e["max_host_cpu_pct"].as_f64().unwrap_or(0.0),
            e["waited_s"].as_f64().map(|w| format!("{w:.0}")).unwrap_or_else(|| "?".into()), pct(&e["cpu_avg_pct"]), disks), None);
    }
    // the title's profile settings (no idle camera, HUD off) could not be written into the save copy:
    // the pictures' own checks (HUD_VISIBLE, IDLE_CAMERA_ACTIVE) still judge each shot
    if let Some(e) = run.event("profile-settings", &[("set", json!(false))]) {
        flags.add("PROFILE_SETTINGS_NOT_SET", "warn", format!("the title's profile settings were not written: {}", e["reason"].as_str().unwrap_or("no reason recorded")), None);
    }
    // 1.0.15: a key file the port never showed it took (Arbor-mix's locked releases read it through a
    // lower-case variable; a build that stops doing so): Bench sent no press, the user pressed A. A
    // warning with its reason, never invalid (owner, 2026-12-05: "Bench warns; it does not invalidate")
    if let Some(e) = run.event("key-file-not-taken", &[]) {
        flags.add("KEY_FILE_NOT_TAKEN", "warn", format!("the port did not take Bench's key file ({}), so the title screen was left to the user",
            e["reason"].as_str().unwrap_or("no reason recorded")), None);
    }
    // Bench's own title press (bench_win::mempress, a measured camera-map entry): it could not be made
    // or was never seen held, so the port's own channel (larp: its timed pad script) or the user
    // passed the title. Nothing stays written in the port; a warning with its reason, never invalid
    if let Some(e) = run.event("title-press-memory-failed", &[]) {
        flags.add("MEMORY_PRESS_FAILED", "warn", format!("Bench's own title press failed ({}), so the port's own presses passed the title screen",
            e["reason"].as_str().unwrap_or("no reason recorded")), None);
    }
    // the title-press probe (bench_win::pressprobe, a developer switch): it held A on the title
    // screen before Bench's press, or could not measure; a warning with its reason either way
    if let Some(e) = run.event("title-press-probe", &[]) {
        flags.add("TITLE_PRESS_PROBE", "warn", format!("the title-press probe ran (developer switch): A was held {} s on the title screen before Bench's press,             {} s spent there; its record is {} (not a performance measurement)", e["hold_s"], e["extra_title_s"], e["file"].as_str().unwrap_or("in the run folder")), None);
    }
    if let Some(e) = run.event("title-press-probe-failed", &[]) {
        flags.add("TITLE_PRESS_PROBE_FAILED", "warn", format!("the title-press probe (developer switch) measured nothing ({}); the run went on with Bench's normal press",
            e["reason"].as_str().unwrap_or("no reason recorded")), None);
    }
    let gate_of = |id: &str| run.events.iter().find(|e| e.get("event").and_then(|v| v.as_str()) == Some("stream-gate") && e["phase"] == json!("end") && e["segment"] == json!(id));
    // the steady-state windows: every measured window but the streaming shots' (fast camera runs measured on their own)
    let mut steady: Vec<(f64, f64)> = vec![];
    // 0.6.0: each measured segment's clock (its shot's own time of day, else the path's), by segment id
    let mut seg_clock: IndexMap<String, Value> = IndexMap::new();
    // 0.6.0: the streaming focus (the world streamed around the camera, not the player): set when the run recorded
    // a stream-focus event that set it; else why not
    let focus_set = run.event("stream-focus", &[("set", json!(true))]).is_some();
    let focus_why = run.event("stream-focus", &[]).and_then(|e| e["reason"].as_str()).unwrap_or("the run recorded no streaming focus").to_string();
    // a stream gate that timed out on a segment that is not measured (a transition, no shot): its
    // warning goes to the next measured shot instead (coordinator, 2026-12-04)
    let mut carried_stream: Option<String> = None;
    // 1.0.26: the port ended by itself once the path had started (no early end), and the last
    // measured segment's shot, window and last frame (when it ended relative to the run)
    let late = if early.is_none() { late_end(run) } else { None };
    let mut last_cov: Option<(String, f64, f64, Option<f64>)> = None;
    for seg in &timeline {
        let (a, b) = seg_window(run, seg, t0);
        // without a held pin from `cut` on, the segment's data stop there
        let unpinned = pin_cut.filter(|c| *c < b);
        let b = unpinned.map(|c| c.max(a)).unwrap_or(b);
        let id = seg.id.as_str();
        let mut sf: Vec<&str> = vec![];
        if let Some(g) = gate_of(id) {
            if g["settled"] == json!(false) && !seg.measured {
                carried_stream = Some(format!("streaming had not settled during the move before this shot ({:.0} s at {}: {})",
                    g["seconds"].as_f64().unwrap_or(0.0), id, g["reason"].as_str().unwrap_or("no reason recorded")));
            } else if g["settled"] == json!(false) {
                // a warning, not an invalid shot (coordinator for the owner, 2026-12-04): the shot stays in the
                // score and its card shows a STREAMING badge
                flags.add("STREAM_NOT_SETTLED", "warn", format!("the world had not finished streaming in after {:.0} s at this pose ({})",
                    g["seconds"].as_f64().unwrap_or(0.0), g["reason"].as_str().unwrap_or("no reason recorded")), Some(id));
                sf.push("STREAM_NOT_SETTLED");
            }
        }
        if seg.measured {
            if let Some(why) = carried_stream.take() {
                if !sf.contains(&"STREAM_NOT_SETTLED") {
                    flags.add("STREAM_NOT_SETTLED", "warn", why, Some(id));
                    sf.push("STREAM_NOT_SETTLED");
                }
            }
        }
        // what the stills checker saw in the shot's pictures (`image-check` events written by the
        // tool after each measured segment)
        if seg.measured {
            for e in run.events.iter().filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("image-check") && e["segment"] == json!(id)) {
                let why = e["detail"].as_str().map(|d| format!(" ({d})")).unwrap_or_default();
                // owner, 2026-12-04: the HUD is a warning (the shot keeps its place in the score, the card shows
                // a HUD badge); the idle camera's letterbox is information only; a softened picture is a warning
                for (key, code, sev, what) in [("hud_visible", "HUD_VISIBLE", "warn", "the game's HUD (minimap or money text) shows in the shot's picture"),
                                               ("letterbox", "IDLE_CAMERA_ACTIVE", "info", "letterbox bars in the shot's picture: the title's idle camera"),
                                               ("softened", "IMAGE_SOFTENED", "warn", "the shot's picture is softened (depth of field or blur)")] {
                    // softened is judged on held shots only: a moving shot's view changes between its stills
                    if e[key] == json!(true) && (code != "IMAGE_SOFTENED" || seg.kind == "hold") {
                        flags.add(code, sev, format!("{what}{why}"), Some(id));
                        sf.push(code);
                    }
                }
            }
            // the shot's own FOV could not be set: the view is not the one the path asks for
            for e in run.events.iter().filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("shot-fov") && e["segment"] == json!(id) && e["set"] == json!(false)) {
                flags.add("SHOT_FOV_NOT_SET", "warn", format!("the shot's FOV ({} degrees) was not set: {}",
                    e["fov_deg"].as_f64().map(|v| format!("{v}")).unwrap_or_else(|| "map default".into()), e["reason"].as_str().unwrap_or("no reason recorded")), Some(id));
                sf.push("SHOT_FOV_NOT_SET");
            }
        }
        // the camera state the map locks or watches (camera-state events, checked every 250 ms):
        // counted in measured segments only
        let mut state_codes: Vec<String> = vec![];
        for e in run.events.iter().filter(|e| seg.measured && e.get("event").and_then(|v| v.as_str()) == Some("camera-state")
            && e["t"].as_f64().map(|t| a <= t && t < b).unwrap_or(false)) {
            let code = e["flag"].as_str().unwrap_or("CAMERA_STATE_DRIFT");
            // the idle camera's flags are information only, whatever the map says (owner, 2026-12-04)
            let sev = if code.starts_with(IDLE_CAMERA_PREFIX) { "info" } else { e["severity"].as_str().unwrap_or("warn") };
            flags.add(code, sev, format!("{}: {}", e["name"].as_str().unwrap_or("?"), e["detail"].as_str().unwrap_or("")), Some(id));
            state_codes.push(code.to_string());
        }
        // 1.0.25: the run ended (the commit guard's stop, a crash, ...) before this segment began, or
        // during it: the follow-on warnings say so instead of reading like separate faults (each still shown)
        let stopped_before = end_t.is_some_and(|g| g <= a);
        let stopped_in = end_t.filter(|g| a < *g && *g < b);
        let (ft, s_start, s_end, straddle) = frame_block(run, a, b, &mw);
        if seg.measured {
            last_cov = Some((seg.shot.clone().unwrap_or_else(|| id.to_string()), a, b, s_end));
        }
        // the summary lines behind the segment's numbers (no per-frame source): how many, and how
        // many straddle a boundary and count by their part inside it
        let from_summary = frames_from_summary(run, a, b, &mw);
        let per_frame = run.frames.is_some() && !from_summary;
        let (n_lines, n_weighted) = if !per_frame {
            let wl = lines_for_window(run, run.summary_lines.as_deref().unwrap_or(&[]), a, b, &mw);
            (Some(wl.lines.len() as u64), Some(wl.weighted))
        } else {
            (None, None)
        };
        let (mem, mem_notes) = memory_block(run, a, b);
        let cam = camera_block(run, a, b);
        let draws: Vec<f64> = run.host_lines.iter().filter(|h| a <= h.t && h.t < b).map(|h| h.draws).collect();
        let compiles = if profile.has("shader_compile_log") { compiles_in(&compile_lines, a, b) } else {
            json!({"status": "not_measured", "lines": null, "lines_with_compiles": null, "max_being_made": null})
        };
        let mut row = Map::new();
        row.insert("id".into(), json!(id));
        row.insert("measured".into(), json!(seg.measured));
        for (k, v) in compiles.as_object().unwrap() {
            row.insert(k.clone(), v.clone());
        }
        compile_rows.push(Value::Object(row));
        let shot = seg.shot.as_ref().and_then(|s| shot_of.get(s));
        let streaming = shot.map(|s| is_streaming(s)).unwrap_or(false);
        if seg.measured {
            if let Some(sh) = shot {
                if sh.get("status").and_then(|v| v.as_str()) != Some("scouted") && !sh.get("implicit").map(truthy).unwrap_or(false) {
                    flags.add("SHOT_UNSCOUTED", "warn", "the shot's poses are placeholders: it ran its time slot unmeasurable", Some(id));
                    sf.push("SHOT_UNSCOUTED");
                }
            }
            // the tool's own path player (a pinned camera) records a played camera-path event;
            // without one, only a port's own path player moves the camera
            let played = run.events.iter().any(|e| e.get("event").and_then(|v| v.as_str()) == Some("camera-path")
                && e["segment"] == json!(id) && e["played"] == json!(true));
            if seg.kind == "move" && !played && !profile.has("camera_path_player") {
                let why = run.events.iter().find(|e| e.get("event").and_then(|v| v.as_str()) == Some("camera-path") && e["segment"] == json!(id))
                    .and_then(|e| e["reason"].as_str()).map(|r| format!("the path player could not play it ({r}): the camera held still"))
                    .unwrap_or_else(|| "no path player in the port: the moving shot held its first keyframe instead of moving".into());
                flags.add("CAMERA_PATH_UNAVAILABLE", "warn", why, Some(id));
                sf.push("CAMERA_PATH_UNAVAILABLE");
            }
            let mut not_ready: Vec<String> = vec![];
            if !draws.is_empty() {
                let mn = draws.iter().copied().fold(f64::MAX, f64::min);
                if mn < READY_DRAWS {
                    not_ready.push(format!("down to {:.0} draws a frame", mn));
                }
            }
            // int1 (2026-12-04, coordinator decision): a multi-second frame in the window is a real
            // stall of the port or game under test, a performance result. It stays in the shot's
            // statistics and is flagged LONG_STALL (warn). Only a streaming shot, which measures the
            // world arriving, still reads it as the world not being ready. The shot is not ready only
            // by the draws check above or the runner's `shot-check` as it started below.
            let long_stall = longest_frame_in(run, a, b, &mw).filter(|ms| *ms >= SHOT_STALL_MS);
            if let Some(ms) = long_stall.filter(|_| streaming) {
                not_ready.push(format!("a frame of {:.1} s{}", ms / 1000.0, if per_frame { "" } else { " (an interval average)" }));
            }
            // defect 30: the runner's check as the shot started (draws, pipelines, the picture)
            if let Some(e) = run.events.iter().find(|e| e.get("event").and_then(|v| v.as_str()) == Some("shot-check") && e["segment"] == json!(id) && e["ok"] == json!(false)) {
                not_ready.push(format!("at its start: {}", e["why"].as_str().unwrap_or("not ready")));
            }
            if !not_ready.is_empty() && streaming {
                // a streaming shot measures the world arriving: not ready is what it measures
                flags.add("STREAMING_NOT_READY", "warn", format!("the world was not ready during the streaming run ({}): what a streaming shot measures, not a fault", not_ready.join("; ")), Some(id));
                sf.push("STREAMING_NOT_READY");
            } else if !not_ready.is_empty() {
                flags.add("SHOT_NOT_READY", "warn", format!("the scene was not ready in the measured window ({}); the harness never extends a shot", not_ready.join("; ")), Some(id));
                sf.push("SHOT_NOT_READY");
            }
            if let Some(ms) = long_stall.filter(|_| !streaming) {
                flags.add("LONG_STALL", "warn", format!("a frame of {:.1} s fell in the measured window{}: a stall of the port or game, counted in this shot's frame-time, smoothness and stutter statistics (the shot's readiness held at its start)",
                    ms / 1000.0, if per_frame { "" } else { " (an interval average)" }), Some(id));
                sf.push("LONG_STALL");
            }
            if compiles["status"] == "measured" && compiles["lines_with_compiles"].as_u64().unwrap_or(0) > 0 {
                flags.add("SHADERS_COMPILED_DURING_MEASUREMENT", "warn", format!("pipelines were being compiled during measurement ({} of {} stats lines, up to {} at once)",
                    compiles["lines_with_compiles"], compiles["lines"], compiles["max_being_made"]), Some(id));
                sf.push("SHADERS_COMPILED_DURING_MEASUREMENT");
            }
            // 1.0.17 (no whole-game translation before the launch): a shader the warm-up route did
            // not reach is translated (or read) and its pipelines made while the shot is measured.
            // A warning with its count, never an invalid shot (owner, 2026-12-05)
            if let Some(n) = shaders_first_used_in(run, a, b) {
                first_use_rows.push(json!({"id": id, "count": n}));
                if n > 0 {
                    // the detail is written once all shots are counted (the run's total)
                    flags.add("SHADERS_TRANSLATED_DURING_MEASUREMENT", "warn", "", Some(id));
                    sf.push("SHADERS_TRANSLATED_DURING_MEASUREMENT");
                }
            }
            // a shot that needs the streaming focus (`requires: ["focus"]`, a far view whose world must stream around
            // the camera) in a run without it measured the player's surroundings: a warning (1.0.11), still pooled
            let no_focus = shot.map(|s| needs_focus(s)).unwrap_or(false) && !focus_set;
            if no_focus {
                let why = if stopped_before && run.event("stream-focus", &[]).is_none() { format!("{cause} before the streaming focus was set") } else { focus_why.clone() };
                flags.add("FOCUS_UNAVAILABLE", "warn", format!("the shot needs the world streamed around the camera and the run had no streaming focus: {why}"), Some(id));
                sf.push("FOCUS_UNAVAILABLE");
            }
            windows.push((a, b));
            xcheck_windows.push((id.to_string(), a, b));
            // a flag never takes a shot out of the pools (owner, 2026-12-05): FOCUS_UNAVAILABLE is a warning
            if !streaming {
                steady.push((a, b));
            }
            // 1.0.19: the per-frame log has no row in this shot (empty, or it stopped mid-run): its
            // numbers come from the port's summary lines, said on the card, in the app and the HTML
            if from_summary {
                let what = if run.summary_from_stats { "the port's stats-line averages (one every few seconds)" } else { "the port's per-second summaries" };
                // 1.0.23: say whose per-frame data is missing (Bench's present events, or the port's log)
                let missing = match run.frames_by.as_deref() {
                    Some(crate::runfolder::FRAMES_BY_ETW) => "Bench's present events (its per-frame times) have no frame in these shots (the capture is empty there or stopped before them)",
                    Some(_) => "the per-frame times (PresentMon's presents) have no frame in these shots",
                    None => "the port's per-frame log has no frame in these shots (the log is empty or stopped before them)",
                };
                flags.add("FRAMES_FROM_SUMMARY", "warn", format!("{missing}, so their frame times come from {what}: approximate; the run's pooled frame times count only the shots with per-frame data"), Some(id));
                sf.push("FRAMES_FROM_SUMMARY");
            }
            if ft.frames == 0 {
                flags.add("SEGMENT_INCOMPLETE", "warn", if stopped_before { format!("no frame data: {cause} before this shot") } else if stopped_in.is_some() {
                    format!("no frame data: {cause} during this shot") } else { "a measured segment has no frame data".to_string() }, Some(id));
                sf.push("SEGMENT_INCOMPLETE");
            } else if let (Some(s0), Some(s1)) = (s_start, s_end) {
                if s1 - s0 < (b - a) * 0.9 {
                    let why = match (stopped_in, late.as_ref()) {
                        (Some(g), _) => format!("frame data end where {cause}, {:.1} s into this shot", g - a),
                        // 1.0.26: the port ended by itself at the end of the run: the shot keeps what it holds
                        (None, Some(l)) if s1 < b - 0.5 => format!("frame data end {:.1} s into this {:.0} s shot, where {}; the shot is scored on the {:.1} s it holds",
                                                                   s1 - a, b - a, l.cause, s1 - s0),
                        _ => "frame data cover less than 90% of a measured segment".into(),
                    };
                    flags.add("SEGMENT_INCOMPLETE", "warn", why, Some(id));
                    sf.push("SEGMENT_INCOMPLETE");
                }
            }
            if let Some(ms) = run.markers.iter().find(|m| m.get("event").and_then(|v| v.as_str()) == Some("segment-start") && m.get("id").and_then(|v| v.as_str()) == Some(id)) {
                let mt = ms["t"].as_f64().unwrap_or(a);
                if (mt - a).abs() > TIMING_TOLERANCE_S {
                    flags.add("SEGMENT_TIMING_DEVIATION", "warn", format!("segment started {:+.3} s off its planned time", mt - a), Some(id));
                    sf.push("SEGMENT_TIMING_DEVIATION");
                }
            }
            if mem["private_commit_gib"]["samples"] == 0 {
                flags.add("MEMORY_NOT_SAMPLED", "warn", if stopped_before { format!("no process memory samples: {cause} before this shot (the memory from the launch to the end is in the report)") }
                    else { "no process memory samples in a measured segment".to_string() }, Some(id));
                sf.push("MEMORY_NOT_SAMPLED");
            }
            if !mem_notes.is_empty() {
                flags.add("SAMPLES_DROPPED", "warn", mem_notes.join("; "), Some(id));
                sf.push("SAMPLES_DROPPED");
            }
            let samples = cam["samples"].as_u64().unwrap_or(0);
            if let Some(c) = unpinned {
                let msg = match (&pin_failed, &pin_lost) {
                    (Some(w), _) => format!("the camera could not be pinned: {w}"),
                    (None, Some((_, sid, w))) if c > a => format!("the camera pin was lost {:.1} s into this segment ({sid}): {w}", c - a),
                    (None, Some((_, sid, w))) => format!("the run stopped before this segment: the camera pin was lost in {sid}: {w}"),
                    (None, None) => "the camera was not pinned".into(),
                };
                flags.add("CAMERA_NOT_PINNED", "warn", msg, Some(id));
                sf.push("CAMERA_NOT_PINNED");
            } else if pinned_needed && !profile.has("camera_pin") {
                flags.add("CAMERA_UNCONTROLLED", "warn", format!("the {} adapter cannot pin the camera: segments ran with the game's own camera", profile.id), Some(id));
                sf.push("CAMERA_UNCONTROLLED");
            } else if pinned_needed {
                if samples == 0 && run.event("camfreeze", &[("action", json!("patch"))]).is_none() && run.event("camera-pinned", &[]).is_none() {
                    flags.add("CAMERA_NOT_PINNED", "warn", if stopped_before { format!("no camera pin: {cause} before the camera was pinned") }
                        else { "the path needs a pinned camera and the run has no pin".to_string() }, Some(id));
                    sf.push("CAMERA_NOT_PINNED");
                } else if samples > 0 && cam["max_abs_dev"].as_f64().unwrap_or(0.0) > CAMERA_DEV_EPS {
                    flags.add("CAMERA_DRIFT", "warn", format!("camera moved {} from its pose", py_str(&cam["max_abs_dev"])), Some(id));
                    sf.push("CAMERA_DRIFT");
                }
            }
            if clock_needed && tod.is_none() && samples > 0 && cam["clock_pinned"] == json!(false) {
                flags.add("CLOCK_NOT_PINNED", "warn", "the game clock moved during a measured segment", Some(id));
                sf.push("CLOCK_NOT_PINNED");
            }
            if let Some(g) = guard.as_ref() {
                let src = g.inputs_in(a, b);
                if !src.is_empty() {
                    let ignored = g.start["real_input_ignored"].as_str().map(|s| format!(" (the port was told to ignore real input: {s}; its menu and panel keys still work)")).unwrap_or_default();
                    // a warning, not an invalid shot (owner, 2026-12-04): the shot card shows an INPUT badge
                    flags.add("USER_INPUT_DURING_SHOT", "warn", format!("input from the PC's own keyboard, mouse or controller during a measured shot ({}){ignored}: the player or menus may have moved", src.join(", ")), Some(id));
                    sf.push("USER_INPUT_DURING_SHOT");
                    shots_input.push(seg.shot.clone().unwrap_or_else(|| id.to_string()));
                }
                let s = g.front_in(a, b);
                if s > 0.0 {
                    flags.add("WINDOW_FOCUSED_DURING_SHOT", "warn", "the game window was in front during a measured shot: keys and mouse could reach the game", Some(id));
                    sf.push("WINDOW_FOCUSED_DURING_SHOT");
                    shots_front.push(seg.shot.clone().unwrap_or_else(|| id.to_string()));
                }
            }
            // the game window minimized inside the shot (owner, 2026-12-04: pictures even if
            // minimized): put back behind the other windows by Bench's window guard (a warning:
            // its stills and video frames from that time may be stale), or left minimized
            // (exclusive fullscreen, or never restored: presents may be throttled, invalid)
            for (s0, s1) in minimized.iter().filter(|(s0, s1)| *s0 < b && s1.is_none_or(|e| e > a)) {
                match s1 {
                    Some(e) if !sf.contains(&"WINDOW_MINIMIZED_RESTORED") => {
                        flags.add("WINDOW_MINIMIZED_RESTORED", "warn", format!("the game window was minimized for {:.1} s during this shot and was put back behind the other windows without taking focus (its stills and video frames from that time may be stale)", e - s0), Some(id));
                        sf.push("WINDOW_MINIMIZED_RESTORED");
                    }
                    None if !sf.contains(&"WINDOW_MINIMIZED") => {
                        flags.add("WINDOW_MINIMIZED", "warn", "the game window was minimized during this shot and stayed minimized (presents may be throttled, no pictures)", Some(id));
                        sf.push("WINDOW_MINIMIZED");
                    }
                    _ => {}
                }
            }
            if live_sets.iter().any(|t| a <= *t && *t < b) {
                flags.add("SETTING_CHANGED_IN_SEGMENT", "warn", "a port switch was changed live inside a measured segment", Some(id));
                sf.push("SETTING_CHANGED_IN_SEGMENT");
            }
            // records missing: a gap the next record's own frame time does not explain (a long frame
            // is a hitch, counted in the frame times, not missing data)
            // the port's own records (present events, when they are the frame times, have no gaps by construction)
            let gaps: Vec<f64> = match run.layer_frames.as_ref().or(run.frames.as_ref()) {
                Some(fr) => fr.windows(2).filter(|w| a <= w[0].0 && w[0].0 < b && w[1].0 - w[0].0 - w[1].1 / 1000.0 > LOG_GAP_S).map(|w| w[1].0 - w[0].0).collect(),
                None => run.log_times.windows(2).filter(|w| a <= w[0] && w[0] < b && w[1] - w[0] > LOG_GAP_S).map(|w| w[1] - w[0]).collect(),
            };
            if !gaps.is_empty() {
                flags.add("FRAMES_MISSING", "warn", format!("port records stop for up to {:.1} s", gaps.iter().copied().fold(f64::MIN, f64::max)), Some(id));
                sf.push("FRAMES_MISSING");
            }
            let cpu_host: Vec<f64> = run.host_cpu.iter().filter(|x| a <= x.0 && x.0 < b).map(|x| x.1).collect();
            if !cpu_host.is_empty() && median(&cpu_host) > HOST_CPU_WARN_PCT {
                flags.add("HOST_LOAD", "warn", format!("whole-machine CPU median {:.0}%", median(&cpu_host)), Some(id));
                sf.push("HOST_LOAD");
            }
            for (col, vals) in disk_cols(run, a, b) {
                if !vals.is_empty() && median(&vals) > DISK_BUSY_WARN_PCT {
                    // 1.0.16: says its window, so it agrees with the host context's run-wide median
                    flags.add("DISK_ACTIVITY", "warn", format!("{} {:.0} % busy (median over this shot; the host context's figure is the \
                        median over the whole measured run)", disk_label(&col), median(&vals)), Some(id));
                    sf.push("DISK_ACTIVITY");
                }
            }
            if run.pressure_times.iter().any(|t| a <= *t && *t < b) {
                flags.add("LAYER_MEMORY_PRESSURE", "warn", "the port reported host memory pressure (it limits prefetch)", Some(id));
                sf.push("LAYER_MEMORY_PRESSURE");
            }
            // 0.6.0: the shot's time of day (its own, else the path's): requested, set, read at the start and the end
            // of the window; a time that was set and then drifted is CLOCK_NOT_HELD (a time that could not be set is
            // recorded, not flagged)
            let req = shot.and_then(|s| s.get("time_of_day")).and_then(|v| v.as_str()).filter(|t| !t.trim().is_empty())
                .map(|t| t.trim().to_string()).or_else(|| tod.as_ref().map(|t| t.0.clone()));
            if let Some(req) = req {
                let (c, drift) = shot_clock(run, &timeline, id, &req, tod_ev);
                if let Some(msg) = drift {
                    flags.add("CLOCK_NOT_HELD", "warn", msg, Some(id));
                    sf.push("CLOCK_NOT_HELD");
                }
                seg_clock.insert(id.to_string(), c);
            }
        }
        let mut sfs: Vec<String> = sf.iter().map(|s| s.to_string()).chain(state_codes).collect();
        sfs.sort();
        sfs.dedup();
        let draw_stat: SeriesStat = series_stat(&draws, 0);
        segments.push(json!({
            "id": id, "kind": seg.kind, "measured": seg.measured, "shot": seg.shot, "role": seg.role,
            "planned_start_s": num(round(seg.start, 3)), "planned_end_s": num(round(seg.end, 3)),
            "start_s": s_start.map(|s| num(round(s - t0, 3))).unwrap_or(Value::Null),
            "end_s": s_end.map(|s| num(round(s - t0, 3))).unwrap_or(Value::Null),
            "frame_time": ser(&ft), "framegen": framegen_block(run, &[(a, b)]), "memory": mem, "cpu": cpu_block(run, a, b), "camera": cam,
            "gpu": gpu_block(run, a, b), "process_io": io_block(run, a, b),
            "context": {"draws_per_frame": ser(&draw_stat), "boundary_units_excluded": straddle,
                        "summary_lines": n_lines, "boundary_units_weighted": n_weighted},
            "flags": sfs,
        }));
        if let Some(p) = presents_block(run, &[(a, b)]) {
            segments.last_mut().unwrap()["presents"] = p;
        }
    }

    // the port's per-frame log as a cross-check of the present events that replaced it
    if let Some((xc, off)) = frame_cross_check(run, &xcheck_windows) {
        if !off.is_empty() {
            flags.add("FRAME_SOURCES_DISAGREE", "warn", format!("the port's log and the Windows present events disagree on frame times in {} (the report uses the present events)", off.join(", ")), None);
        }
        source["cross_check"] = xc;
    }

    // --- run summary
    let run_ft = pooled_frame_time(run, &steady, &mw);
    let wa = windows.iter().map(|w| w.0).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x)))).unwrap_or(t0);
    let wb = windows.iter().map(|w| w.1).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x)))).unwrap_or(t0);
    let (run_mem, _) = memory_block(run, wa, wb);

    // --- shots
    let flag_hits = |flags: &Flags, ids: &[&str]| -> (Vec<String>, bool) {
        let mut codes: Vec<String> = flags.items.iter().filter(|(_, f)| f.2.iter().any(|s| ids.contains(&s.as_str()))).map(|(c, _)| c.clone()).collect();
        codes.sort();
        let bad = flags.items.values().any(|f| f.0 == "invalid" && f.2.iter().any(|s| ids.contains(&s.as_str())));
        (codes, bad)
    };
    let rwi = flags.run_wide_invalid();
    let mut shot_rows: Vec<Value> = vec![];
    let mut shot_segs: Vec<(String, Vec<String>)> = vec![];
    for sh in &shots {
        let sid = py_str(&sh["id"]);
        let mine: Vec<&defs::TimelineEntry> = timeline.iter().filter(|x| x.shot.as_deref() == Some(sid.as_str())).collect();
        let meas = mine.iter().find(|x| x.measured);
        let ids: Vec<&str> = mine.iter().map(|x| x.id.as_str()).collect();
        let (codes, bad) = flag_hits(&flags, &ids);
        shot_segs.push((sid.clone(), ids.iter().map(|x| x.to_string()).collect()));
        let m = meas.and_then(|me| segments.iter().find(|s| s["id"] == json!(me.id)));
        let ser_or = |k: &str, f: &dyn Fn() -> Value| m.map(|s| s[k].clone()).unwrap_or_else(|| f());
        shot_rows.push(json!({
            "id": sid, "title": sh.get("title").cloned().unwrap_or(Value::Null), "area": sh["area"], "camera": sh["camera"],
            "category": shot_category(sh),
            "dynamic_content": sh.get("dynamic_content").cloned().unwrap_or(Value::Null), "status": sh["status"],
            "planned": {
                "start_s": if mine.is_empty() { num(0.0) } else { num(round(mine.iter().map(|x| x.start).fold(f64::MAX, f64::min), 3)) },
                "settle_s": num(round(pysum(mine.iter().filter(|x| !x.measured).map(|x| x.end - x.start)), 3)),
                "measured_s": meas.map(|x| num(round(x.end - x.start, 3))).unwrap_or(num(0.0)),
                "end_s": if mine.is_empty() { num(0.0) } else { num(round(mine.iter().map(|x| x.end).fold(f64::MIN, f64::max), 3)) },
            },
            "measured_segment": meas.map(|x| json!(x.id)).unwrap_or(Value::Null),
            // a shot is valid when it was measured (frames in its window): flags are warnings, never a
            // verdict (owner, 2026-12-05); `bad`/`rwi` stay false since no flag is invalid
            "valid": m.is_some_and(|s| s["frame_time"]["frames"].as_f64().unwrap_or(0.0) > 0.0) && !bad && !rwi, "flags": codes,
            "frame_time": ser_or("frame_time", &|| ser(&empty_stats("exact_per_frame"))),
            "framegen": ser_or("framegen", &|| framegen_block(run, &[])),
            "memory": ser_or("memory", &|| memory_block(run, t0, t0).0),
            "cpu": ser_or("cpu", &|| cpu_block(run, t0, t0)),
            "gpu": ser_or("gpu", &|| gpu_block(run, t0, t0)),
            "camera_hold": ser_or("camera", &|| camera_block(run, t0, t0)),
        }));
        // seconds from the camera's jump to a settled world (the streaming gate, a loading metric)
        // and the wait for camera-state watches: present only when a gate held this shot
        let gate_secs = |name: &str| mine.iter().find_map(|x| run.events.iter().find(|e| e.get("event").and_then(|v| v.as_str()) == Some(name)
            && e["phase"] == json!("end") && e["segment"] == json!(x.id))).and_then(|g| g["seconds"].as_f64());
        for (k, ev) in [("stream_settle_s", "stream-gate"), ("state_wait_s", "state-gate")] {
            if let Some(v) = gate_secs(ev) {
                shot_rows.last_mut().unwrap()[k] = num(round(v, 2));
            }
        }
        if sh.get("hero") == Some(&json!(true)) {
            shot_rows.last_mut().unwrap()["hero"] = json!(true);
        }
        // 0.6.0: the shot's clock (requested, lighting, set, read at the start and the end of its window)
        let req = sh.get("time_of_day").and_then(|v| v.as_str()).filter(|t| !t.trim().is_empty()).map(|t| t.trim().to_string())
            .or_else(|| tod.as_ref().map(|t| t.0.clone()));
        if let Some(req) = req {
            let c = meas.and_then(|me| seg_clock.get(&me.id).cloned()).unwrap_or_else(|| json!({
                "requested": req, "lighting": lighting_of(&req), "set": false, "reason": "the shot has no measured window",
                "observed_at_start": null, "observed_at_end": null, "weather_at_end": null}));
            shot_rows.last_mut().unwrap()["time_of_day"] = c;
        }
    }
    let mut summary = json!({
        "segments_measured": windows.len(), "window_s": num(round(pysum(windows.iter().map(|(a, b)| b - a)), 3)),
        "shots_total": shot_rows.len(), "shots_valid": shot_rows.iter().filter(|s| s["valid"] == json!(true)).count(),
        "fixed_length_s": path.data.get("fixed_length_s").cloned().unwrap_or(Value::Null),
        "timeline_s": num(round(timeline.iter().map(|x| x.end).fold(0.0f64, f64::max), 3)),
        "frame_time": ser(&run_ft), "framegen": framegen_block(run, &steady), "memory": run_mem, "cpu": cpu_block(run, wa, wb), "gpu": gpu_block(run, wa, wb),
        "process_io": io_block(run, wa, wb),
    });
    summary["categories"] = categories(run, &shot_rows, &timeline, t0, pin_cut, &mw);
    if shot_rows.iter().any(|r| r.get("time_of_day").is_some()) {
        summary["lighting"] = lighting(run, &shot_rows, &timeline, t0, pin_cut, &mw);
    }
    if let Some(p) = presents_block(run, &steady) {
        summary["presents"] = p;
    }

    // --- host context
    let in_w = |t: f64| wa <= t && t < wb;
    let mut disk = Map::new();
    for (k, v) in disk_cols(run, wa, wb) {
        disk.insert(k, sstat(&v, 1));
    }
    let avail: Vec<f64> = run.procmem.iter().filter(|r| in_w(r.t)).filter_map(|r| r.host_available_mb).collect();
    let host = json!({
        "secondary": true,
        "note": "Machine-wide context over the measured window. Not the game's usage; never evidence of a saving.",
        "available_physical_mib": sstat(&avail, 0),
        // the minimum over the window (the stat's "peak" is the largest sample)
        "available_physical_lowest_mib": avail.iter().copied().reduce(f64::min).map(|v| round(v, 0)),
        "host_pages_input_per_s": sstat(&run.procmem.iter().filter(|r| in_w(r.t)).filter_map(|r| r.host_pages_input_s).collect::<Vec<_>>(), 1),
        "host_cpu_pct": sstat(&run.host_cpu.iter().filter(|x| in_w(x.0)).map(|x| x.1).collect::<Vec<_>>(), 1),
        "disk_busy_pct": disk,
        "layer_memory_pressure_events": run.pressure_times.iter().filter(|t| in_w(**t)).count(),
        "before_test": run.pretest.clone().filter(truthy).unwrap_or(json!({"label": "before test", "status": "not_measured"})),
    });

    if let Some(detail) = first_use_detail(&first_use_rows) {
        flags.set_detail("SHADERS_TRANSLATED_DURING_MEASUREMENT", detail);
    }

    // --- provenance and settings
    let eff_map = layers::effective_settings(&profile, &run.readback_input());
    // Settings the port could not apply were skipped at start (a SETTINGS_SKIPPED warning): the
    // run used the port's own value for them on purpose, so they are not a preset mismatch.
    let skipped: Vec<String> = started_with.iter().filter(|w| w.0 == "SETTINGS_SKIPPED")
        .flat_map(|w| w.2["skipped"].as_array().cloned().unwrap_or_default())
        .filter_map(|v| v.as_str().map(str::to_string)).collect();
    // Settings the port cannot set at all (not in its profile's `settings`: every setting of a
    // locked build such as Arbor-mix's release exes) ran at the port's own values by design: they
    // are SETTINGS_UNCONTROLLED (a warning), never a preset mismatch (1.0.10: a locked build's
    // built-in DLSS read back against an FSR preset made the whole run invalid).
    let uncontrolled = |m: &String| layers::setting_keys().any(|k| !profile.supports_setting(k) && m.starts_with(&format!("{k}: ")));
    let mism: Vec<String> = layers::compare_settings(&eff_map, &resolved.settings).into_iter()
        .filter(|m| !skipped.iter().any(|k| m.starts_with(&format!("{k}: "))))
        .filter(|m| !uncontrolled(m)).collect();
    let mut eff: Map<String, Value> = eff_map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let any_known = eff_map.values().any(|v| !v.is_null());
    eff.insert("matches_requested".into(), if any_known { json!(mism.is_empty()) } else { Value::Null });
    eff.insert("mismatches".into(), json!(mism));
    if !mism.is_empty() {
        flags.add("PRESET_MISMATCH", "warn", mism.join("; "), None);
    }
    let commit = run.provenance.get("layer_commit").filter(|v| truthy(v)).cloned()
        .or_else(|| meta.pointer("/layer/version/commit").filter(|v| truthy(v)).cloned());
    if commit.is_none() {
        flags.add("LAYER_COMMIT_UNKNOWN", "info", "the run folder does not record the port's source commit", None);
    }

    // --- launch/exit timeline and window state
    let launch = run.t_launch();
    let world = run.t_first_3d_frame();
    let win = run.event("window", &[]);
    let menu = run.event("screen", &[("phase", json!("menu"))]).or_else(|| run.event("menu", &[]));
    let kill = run.event("kill", &[]);
    let ready_ev = run.event("ready", &[]);
    let readiness = meta.get("readiness").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null);
    let det_rec = meta.pointer("/layer/detection").filter(|v| truthy(v)).cloned().unwrap_or(json!({}));
    if det_rec.get("chosen_by_hand").map(truthy).unwrap_or(false) {
        let det = det_rec.get("detected_profile").filter(|v| truthy(v)).map(py_str).unwrap_or_else(|| "unknown".into());
        flags.add("PROFILE_FORCED", "warn", format!("the port profile was forced with --force-profile (detected: {det})"), None);
    }
    let ov = meta.get("overlay").filter(|v| truthy(v)).cloned().unwrap_or(json!({}));
    if ov.get("enabled").map(truthy).unwrap_or(false) && ov.get("visible_during_measurement").map(truthy).unwrap_or(false) {
        flags.add("OVERLAY_VISIBLE_DURING_MEASUREMENT", "info",
            "the progress overlay was shown on the game during measurement (its effect on frame pacing is not yet validated)", None);
    }
    let ovs = meta.get("overlay_status").cloned().unwrap_or(json!({}));
    if ovs.get("status").and_then(|v| v.as_str()) == Some("failed") {
        let why = ovs.get("error").and_then(|v| v.as_str()).unwrap_or("unknown");
        flags.add("OVERLAY_FAILED", "warn", format!("the progress overlay failed and was turned off; the run went on without it ({why})"), None);
    }
    // load times and loading performance compare only between runs with the same cache state
    let cache_state = meta.pointer("/shader_cache/state").and_then(|v| v.as_str()).unwrap_or("unknown");
    if cache_state != "warm" {
        flags.add("LOAD_CACHE_NOT_WARM", "info", format!("the shader cache was {cache_state} at launch: this run's load times and loading performance compare only with runs that started with the same cache state"), None);
    }
    let title_gate = meta.pointer("/navigation/title").filter(|v| v.is_object()).cloned();
    if let Some(tg) = title_gate.as_ref() {
        // 1.0.16: only the presses sent before the title was left count (a press that went out
        // after it, its draw counts not yet read, was no retry: run of 2026-12-05 12:45)
        let n = tg.get("presses_before_left").or(tg.get("presses")).and_then(|v| v.as_u64()).unwrap_or(0);
        if n > 1 {
            flags.add("TITLE_PRESS_RETRIED", "info", format!("the title screen needed {n} presses (the first was not taken)"), None);
        }
        // a port that presses A on its title screen itself (`[launch] self_title_press`: ReVIctory's
        // VICTORY_BENCH script, larp's pad script) leaves it after its own press, not Bench's: that
        // is the expected way through, not a press by hand (the plan said so: PORT_PRESSES_A)
        let port_presses = profile.data.pointer("/launch/self_title_press").and_then(|v| v.as_str()).is_some_and(|s| !s.trim().is_empty());
        if tg.get("passed_by").and_then(|v| v.as_str()) == Some("not after a tool press") && !port_presses {
            flags.add("TITLE_GATE_MANUAL", "warn", "the title screen was left, but not right after one of the tool's presses (a press by hand, or the game moved on by itself)", None);
        }
    }
    match ready_ev.and_then(|e| e.get("method")).and_then(|v| v.as_str()) {
        Some("manual") => flags.add("MANUAL_START", "warn", "the timeline was started by hand (start.now), not by the ready detector", None),
        Some("fixed-wait") => flags.add("READY_NOT_DETECTED", "warn", "the port gives no ready signal: the timeline started after a fixed wait", None),
        _ => {}
    }
    if ready_ev.and_then(|e| e.get("source")).and_then(|v| v.as_str()) == Some(crate::nav::WINDOW_TITLE) {
        flags.add("READY_FROM_WINDOW_TITLE", "warn", "the port's log gave no draw count: world entry and readiness were judged by the draw counts in the game window's title", None);
    }
    let info = win.and_then(|w| w.get("info")).cloned().unwrap_or(json!({}));
    if info.get("minimized").map(truthy).unwrap_or(false) {
        flags.add("WINDOW_MINIMIZED", "warn", "the game window was minimised (presents may be throttled)", None);
    }
    if info.get("foreground").map(truthy).unwrap_or(false) {
        flags.add("WINDOW_FOREGROUND", "info", "the game window had focus at launch", None);
    }
    let mut exit = json!({"graceful": null, "method": null, "graceful_s": null, "forced": null});
    if let Some(k) = kill {
        let graceful = k.get("graceful").map(truthy).unwrap_or(false);
        exit = json!({"graceful": k.get("graceful").cloned().unwrap_or(Value::Null),
                      "method": if k.get("close_via").map(truthy).unwrap_or(false) { "window close request" } else { "forced" },
                      "graceful_s": k.get("graceful_s").cloned().unwrap_or(Value::Null), "forced": !graceful});
        if !graceful {
            // 1.0.26: a port that ended by itself at the end is said so ("did not close on request
            // and was stopped" was said of a larp run whose port had crashed before the close)
            let late_words = late.as_ref().map(|l| if l.closing { format!("{} while Bench was closing it (no graceful close)", l.cause) }
                else { format!("{} before Bench asked it to close (no graceful close)", l.cause) });
            flags.add("UNGRACEFUL_EXIT", "warn", if guard_stop.is_some() { GUARD_EXIT.to_string() } else if early.is_some() { format!("{cause} before Bench asked it to close (no graceful close)") }
                else if let Some(w) = late_words { w } else { "the game did not close on request and was stopped".to_string() }, None);
        }
    } else {
        flags.add("UNGRACEFUL_EXIT", "warn", if guard_stop.is_some() { GUARD_EXIT.to_string() } else if early.is_some() { format!("{cause} before Bench asked it to close (no graceful close)") } else { "no record of how the game was closed".to_string() }, None);
    }
    let vmeta = meta.get("video").cloned().unwrap_or(Value::Null);
    let video_file = run.video.get("sha256").map(truthy).unwrap_or(false) || run.video.get("present").map(truthy).unwrap_or(false);
    // a file the recorder reports as failed (an MP4 it could not finish) is not the run's video
    let video_failed = vmeta.get("status").and_then(|v| v.as_str()) == Some("failed");
    if !video_file || video_failed {
        // the recorder's own reason when it recorded one (off, window hidden, capture refused, ...)
        let why = match (vmeta.get("status").and_then(|v| v.as_str()), vmeta.get("error").and_then(|v| v.as_str())) {
            (Some("off"), _) => " (not recorded: turned off; tick \"Record a video of the game window\" to record)".to_string(),
            (_, Some(e)) => format!(" ({e})"),
            (Some(s), None) => format!(" (recorder: {s})"),
            _ => String::new(),
        };
        let what = if video_file { "no finished recording of the run" } else { "no recording of the run" };
        // a recording that was never asked for (the default) is information, not a warning
        let asked = vmeta.get("status").and_then(|v| v.as_str()) != Some("off");
        flags.add("VIDEO_MISSING", if asked { "warn" } else { "info" }, format!("{what}{why}"), None);
    }
    let rec = vmeta.get("recorder").cloned().unwrap_or(Value::Null);
    if rec.get("cost_high").map(truthy).unwrap_or(false) {
        flags.add("VIDEO_COST_HIGH", "warn", format!("the video recorder used {} % of one core and dropped {} of {} frames; its cost may have affected the measurement",
            fixed(rec["cpu_core_share"].as_f64().unwrap_or(0.0) * 100.0, 1), py_str(&rec["frames_dropped"]), py_str(&rec["ticks"])), None);
    }
    // A test override of the graphics card maker (--gpu-vendor, [dev] gpu_vendor): the run tested
    // the tool's AMD or Intel path, not that card, so its figures are not a result
    if let Some(gv) = meta.get("gpu_vendor").filter(|g| g["overridden"] == json!(true)) {
        let name = |k: &str| crate::portwatch::Vendor::from_key(gv[k].as_str().unwrap_or("")).map(|v| v.name()).unwrap_or("unknown");
        flags.add(crate::portwatch::FLAG_VENDOR_OVERRIDDEN, "warn",
            format!("TEST OVERRIDE: the graphics card maker was taken as {} ({}), but this computer's main card is {}: the settings followed the {} row, \
                     so this run is a test of the tool, not a result", name("used"), gv["override_source"].as_str().unwrap_or("override"), name("detected"), name("used")), None);
    }
    // The port's own switches set for this run (`launch --port-env`): a developer's comparison of
    // the port's switches, so the port did not run as it ships
    if let Some(list) = &port_switches {
        flags.add(FLAG_PORT_SWITCHES, "warn",
            format!("port switches set for this run: {list}; the port did not run as it ships{}", if pw_meta.is_some() { " (not an exact PortWatch result)" } else { "" }), None);
    }
    // PortWatch: the picture is the game window on the desktop, which Windows scales down from the
    // port's output on a smaller desktop: noted (info), with the internal resolution the port's log
    // shows; whether the run is exact is decided above, by that internal resolution
    if let Some(pw) = meta.get("portwatch").filter(|v| v.is_object()) {
        match (pw.pointer("/frame/width").and_then(|v| v.as_u64()), pw.pointer("/frame/height").and_then(|v| v.as_u64())) {
            (Some(w), Some(h)) => {
                if !crate::portwatch::frame_is_4k(w as u32, h as u32) {
                    flags.add(crate::portwatch::FLAG_NOT_4K, "info", format!("the evidence picture is the game window, {w}x{h}, not {}x{}: {}",
                        crate::portwatch::REQUIRED.0, crate::portwatch::REQUIRED.1,
                        crate::portwatch::resolution_words(pw_seen.as_ref(), Some((w as u32, h as u32)))), None);
                }
            }
            _ => {
                let why = pw.get("error").and_then(|v| v.as_str()).unwrap_or("not captured");
                flags.add(crate::portwatch::FLAG_NO_EVIDENCE, "warn", format!("no full-resolution picture of the game window was captured ({why})"), None);
            }
        }
    }
    let collectors = collectors_report(run);
    let enabled: Vec<String> = meta.get("collectors_enabled").and_then(|v| v.as_array()).into_iter().flatten().map(py_str).collect();
    let dropped: Vec<String> = collectors.iter().filter(|c| enabled.contains(&py_str(&c["name"])) && c["status"] != "measured").map(|c| py_str(&c["name"])).collect();
    if !dropped.is_empty() {
        flags.add("COLLECTOR_DROPPED", "warn", format!("enabled collectors delivered no data: {}", dropped.join(", ")), None);
    }
    // no flag drops a shot or invalidates the run (owner, 2026-12-05); a run where no shot has
    // frames says so, as a warning: its numbers are "not measured"
    let dropped = dropped_shots(&flags, &shot_rows, &shot_segs);
    let measured_shots = shot_rows.iter().filter(|r| r["valid"] == json!(true)).count();
    let shot_total = shot_rows.len();
    if !shot_rows.is_empty() && measured_shots == 0 {
        flags.add("NO_VALID_SHOTS", "warn", if early.is_some() {
            format!("no shot was measured: {cause} before any of the {} shots had frame times", shot_rows.len())
        } else {
            format!("no shot was measured (no frame times in any of the {} shots)", shot_rows.len())
        }, None);
    }
    // 1.0.26: the port ended by itself at the end of the run with every shot measured (larp,
    // 2026-12-06: device lost about 1 s before the last shot's end): a completed run with a
    // warning that says when, never "did not complete" (owner: "game crashed on closure so it
    // shouldn't say 'test didnt complete'"). With shots missing, the run's failure stands (1.0.25).
    let mut port_ended: Option<Value> = None;
    if let Some(l) = late.as_ref().filter(|_| shot_total > 0 && measured_shots == shot_total) {
        let (when, text, extra) = late_end_text(l, last_cov.as_ref(), measured_shots, shot_total);
        let code = if l.crash { FLAG_PORT_CRASHED_AT_END } else { FLAG_PORT_ENDED_AT_END };
        flags.add(code, "warn", text.clone(), None);
        let heading = if l.crash { "The game crashed at the end of the run: the test is complete" } else { "The port ended at the end of the run: the test is complete" };
        let mut b = json!({"completed": true, "code": code, "kind": l.kind, "when": when, "heading": heading, "text": text,
                           "exception": l.exception, "exception_words": l.exception.as_deref().and_then(crate::crash::exception_words),
                           "exit_code_hex": l.exit_code_hex, "log": l.log, "shots_measured": measured_shots, "shots_total": shot_total});
        if let (Some(m), Some(x)) = (b.as_object_mut(), extra.as_object()) {
            m.extend(x.clone());
        }
        port_ended = Some(b);
    }
    // 1.0.25: the stop's text says what the shots kept only when some were measured before it
    if let Some(e) = guard_stop {
        flags.set_detail(FLAG_COMMIT_GUARD_STOP, guard_text(e["text"].as_str().unwrap_or(GUARD_TEXT_FALLBACK), measured_shots, shot_rows.len()));
    } else if let Some(e) = early.as_ref() {
        flags.set_detail(FLAG_RUN_ENDED_EARLY, ended_text(e.ev["text"].as_str().unwrap_or(e.cause), measured_shots, shot_rows.len(), "the end of the run"));
    }
    let rwi = flags.run_wide_invalid();
    for row in shot_rows.iter_mut() {
        let v = row["valid"] == json!(true) && !rwi;
        row["valid"] = json!(v);
    }
    let run_valid = if shot_rows.is_empty() { !flags.any_invalid() } else { !rwi };
    summary["shots_valid"] = json!(shot_rows.iter().filter(|s| s["valid"] == json!(true)).count());

    let inputs = id_inputs(run, scenario, path, preset);
    let report_id = format!("{}/{}/{}", run.run_id, scenario.id, &defs::sha256_hex(inputs.as_bytes())[..12]);
    let generated = opt.generated_at.unwrap_or_else(|| chrono::Utc::now().timestamp_micros() as f64 / 1e6);
    let r3 = |x: Option<f64>| x.map(|v| num(round(v, 3))).unwrap_or(Value::Null);
    let pv = |k: &str| run.provenance.get(k).cloned().unwrap_or(Value::Null);
    let sorted = |m: &IndexMap<String, String>| -> Value {
        let mut v: Vec<(&String, &String)> = m.iter().collect();
        v.sort();
        Value::Object(v.into_iter().map(|(k, x)| (k.clone(), json!(x))).collect())
    };
    let pref = preset.reference();
    let mut preset_ref = pref.clone();
    if let (Some(m), Value::Object(b)) = (preset_ref.as_object_mut(), crate::presets::preset_block(preset, &resolved)) {
        m.extend(b);
        if pw_closest.is_some() {
            m.insert("match".into(), json!("closest"));
            m.insert("mismatches".into(), json!(pw_mismatches));
        }
    }
    let report = json!({
        "schema": SCHEMA_ID,
        "report_id": report_id,
        "generated_utc": utc(Some(generated)),
        "generator": {"name": "gtavi-bench", "version": opt.generator_version.as_deref().unwrap_or(GENERATOR_VERSION), "git_commit": opt.git_commit, "stats_definitions": STATS_DEFINITIONS},
        "run": {
            "run_id": run.run_id, "source_layout": run.layout, "source_files": run.files,
            "started_utc": utc(launch), "scenario": scenario.reference(), "path": path.reference(), "preset": preset_ref,
            "settings": {"base_preset": pref, "overrides": ser(&resolved.overrides), "custom": resolved.custom(), "resolved": ser(&resolved.settings)},
            "output": opt.output.clone().or_else(|| meta.get("output").filter(|v| truthy(v)).cloned()).unwrap_or(json!({"root_label": null, "run_folder": null})),
            "t0_utc": utc(Some(t0)), "t0_source": t0_source,
            "timeline_s": {
                "launch_to_window_s": win.and_then(|w| w.get("after_s")).cloned().unwrap_or(Value::Null),
                "launch_to_menu_s": match (menu, launch.filter(|l| *l != 0.0)) { (Some(m), Some(l)) => r3(m["t"].as_f64().map(|t| t - l)), _ => Value::Null },
                "launch_to_first_3d_frame_s": match (world.filter(|w| *w != 0.0), launch.filter(|l| *l != 0.0)) { (Some(w), Some(l)) => r3(Some(w - l)), _ => Value::Null },
                "first_3d_frame_to_ready_s": match (ready_ev, world.filter(|w| *w != 0.0)) { (Some(r), Some(w)) => r3(r["t"].as_f64().map(|t| t - w)), _ => Value::Null },
                "first_3d_frame_to_t0_s": match world.filter(|w| *w != 0.0) { Some(w) => r3(Some(t0 - w)), None => Value::Null },
                "t0_to_close_s": kill.map(|k| r3(k["t"].as_f64().map(|t| t - t0))).unwrap_or(Value::Null),
            },
            "exit": exit,
            "readiness": readiness,
            "overlay": meta.get("overlay").cloned().unwrap_or(Value::Null),
        },
        "provenance": {
            "save": meta.get("save").cloned().unwrap_or(Value::Null),
            "game": {"exe_sha256": pv("game_exe_sha256"), "build": opt.game_build.clone().map(Value::from).or_else(|| path.data.get("game_build").cloned()).unwrap_or(Value::Null),
                     "build_label": pv("game_build_label"), "build_id": pv("game_build_id")},
            "layer": {"name": profile.id, "exe_sha256": pv("layer_exe_sha256"), "commit": commit.clone().unwrap_or(Value::Null),
                      "commit_status": if commit.is_some() { "recorded" } else { "unknown" },
                      "profile": {"id": profile.id, "version": profile.version, "status": profile.status},
                      "detection": meta.pointer("/layer/detection").cloned().unwrap_or(Value::Null),
                      "capabilities": profile.capability_matrix()},
            "effective_settings": eff,
            "env": sorted(&run.switches),
            "menu_file": sorted(&run.menu),
            "machine": {"os": pv("os"), "cpu": pv("cpu"), "logical_processors": pv("logical_processors"), "gpu": run.adapter,
                        "gpu_memory_mib": pv("gpu_memory_mib"), "ram_gib": pv("ram_gib")},
            "harness": {"version": opt.generator_version.as_deref().unwrap_or(GENERATOR_VERSION)},
        },
        "system": run.system.clone().filter(truthy).unwrap_or(json!({"status": "not_measured"})),
        "collectors": collectors,
        "shader_cache": shader_cache_block(meta, &profile, compile_rows, measured_pass_shaders(run, first_use_rows)),
        "frame_time_source": source,
        "process_scope": {"pid": run.pid, "process_name": run.process_name, "label": "combined game+port (the title runs inside the port's process)",
                          "auxiliary_processes": []},
        "segments": segments,
        "shots": shot_rows,
        "run_summary": summary,
        "host_context": host,
        "validity": {"valid": run_valid, "flags": flags.out()},
        "recording": match crate::runfolder::evidence_screenshot(&run.folder) {
            Some(e) => json!({"video": run.video, "evidence_screenshot": e}),
            None => json!({"video": run.video}),
        },
        "notes": notes,
    });
    // Python's dict literal has "save" twice in provenance: the later value wins, the first position stays
    let mut report = report;
    if !started_with.is_empty() {
        report["run"]["warnings"] = json!(started_with.iter().map(|w| w.2.clone()).collect::<Vec<_>>());
    }
    // runs from 0.5.16 on record whether Bench ran elevated (older ones stay as they were)
    if let Some(el) = meta.get("bench_elevated").filter(|v| v.is_boolean()) {
        if let Some(src) = report["frame_time_source"].as_object_mut() {
            src.insert("bench_elevated".into(), el.clone());
            src.insert("present_capture".into(), json!(present_capture_state(&meta["external_tools"])));
        }
        report["run"]["bench_elevated"] = el.clone();
    }
    if !run_tod.is_null() {
        report["run"]["time_of_day"] = run_tod;
    }
    if let Some(e) = guard_stop {
        report["run"]["commit_guard"] = commit_guard_block(run, e);
        report["run"]["commit_guard"]["text"] = json!(guard_text(e["text"].as_str().unwrap_or(GUARD_TEXT_FALLBACK), measured_shots, shot_total));
    } else if let Some(e) = early.as_ref() {
        report["run"]["ended_early"] = ended_early_block(run, &e.ev, ended_text(e.ev["text"].as_str().unwrap_or(e.cause), measured_shots, shot_total, "the end of the run"));
    }
    if let Some(b) = port_ended {
        report["run"]["port_ended"] = b;
    }
    // a short run (or another named shot set): which shots it measured, of how many; compared only
    // with runs of the same set (summarize::caveats); a full run has none
    if let Some(set) = defs::shot_set_of(&path.data) {
        report["run"]["shot_set"] = set.clone();
    }
    report["run"]["loading"] = loading_block(run, &profile, meta, t0, title_gate.as_ref());
    if let Some(tg) = title_gate {
        report["run"]["title_gate"] = tg;
    }
    if let Some(pc) = present_capture(run) {
        report["present_capture"] = pc;
    }
    if let Some(g) = guard.as_ref() {
        let stop = run.events.iter().find(|e| e.get("event").and_then(|v| v.as_str()) == Some("input-guard") && e["kind"] == "stop");
        report["input_guard"] = json!({
            "watched": true,
            "real_input_ignored": g.start.get("real_input_ignored").cloned().unwrap_or(Value::Null),
            "keyboard_mouse_watched": g.start["keyboard_mouse_watched"] == json!(true),
            "pads_watched": g.start["pads_watched"] == json!(true),
            "shots_with_input": shots_input,
            "shots_with_window_in_front": shots_front,
            "input_events": g.inputs.len(),
            "stopped": stop.is_some(),
        });
    }
    if !dropped.is_empty() {
        report["validity"]["dropped_shots"] = json!(dropped);
    }
    report["provenance"]["save"] = json!({"name": scenario.data.get("save").cloned().unwrap_or(Value::Null), "tree_sha256": pv("save_tree_sha256")});
    Ok(report)
}

/// The shots tagged by their own invalid flags (`validity.dropped_shots`): id and the invalid
/// codes on its segments. Since 1.0.11 no flag is invalid, so this is empty (and left out).
fn dropped_shots(flags: &Flags, rows: &[Value], segs: &[(String, Vec<String>)]) -> Vec<Value> {
    rows.iter().zip(segs).filter_map(|(r, (_, ids))| {
        let codes: Vec<&String> = flags.items.iter().filter(|(_, f)| f.0 == "invalid" && f.2.iter().any(|s| ids.contains(s))).map(|(c, _)| c).collect();
        (!codes.is_empty()).then(|| json!({"id": r["id"], "codes": codes}))
    }).collect()
}

/// Checks a schema cannot express.
pub fn semantic_errors(r: &Value) -> Vec<String> {
    let mut out = vec![];
    let flags = r.pointer("/validity/flags").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    // an invalid flag on shots drops those shots only (owner, 2026-12-04); a run-wide one (no
    // segments) makes the run invalid, and an invalid run has at least one invalid flag
    let sev = |f: &Value| f.get("severity").and_then(|v| v.as_str()) == Some("invalid");
    let invalid = flags.iter().any(sev);
    let run_wide = flags.iter().any(|f| sev(f) && f.get("segments").and_then(|v| v.as_array()).is_none_or(|a| a.is_empty()));
    let valid = r.pointer("/validity/valid").and_then(|v| v.as_bool());
    if (run_wide && valid == Some(true)) || (!invalid && valid == Some(false)) {
        out.push("validity.valid disagrees with the flags' severities".into());
    }
    for d in r.pointer("/validity/dropped_shots").and_then(|v| v.as_array()).into_iter().flatten() {
        let id = d.get("id").cloned().unwrap_or(Value::Null);
        if !r.get("shots").and_then(|v| v.as_array()).into_iter().flatten().any(|s| s["id"] == id && s["valid"] == json!(false)) {
            out.push(format!("validity.dropped_shots names {id}, which is not an invalid shot"));
        }
    }
    let codes: Vec<String> = flags.iter().map(|f| py_str(f.get("code").unwrap_or(&Value::Null))).collect();
    let mut prev_end: Option<f64> = None;
    for s in r.get("segments").and_then(|v| v.as_array()).into_iter().flatten() {
        let id = py_str(&s["id"]);
        let (ps, pe) = (s["planned_start_s"].as_f64().unwrap_or(0.0), s["planned_end_s"].as_f64().unwrap_or(0.0));
        if pe <= ps {
            out.push(format!("segment {id}: planned end before start"));
        }
        if let Some(p) = prev_end {
            if (ps - p).abs() > 1e-6 {
                out.push(format!("segment {id}: planned start {} does not follow the previous end {}", py_str(&s["planned_start_s"]), crate::pyfmt::repr_f64(p)));
            }
        }
        prev_end = Some(pe);
        for c in s.get("flags").and_then(|v| v.as_array()).into_iter().flatten() {
            if !codes.contains(&py_str(c)) {
                out.push(format!("segment {id}: flag {} has no entry in validity.flags", py_str(c)));
            }
        }
        let ft = &s["frame_time"];
        let seq: Vec<f64> = ["p1_ms", "p5_ms", "median_ms", "p95_ms", "p99_ms", "p99_9_ms", "max_ms"].iter().filter_map(|k| ft[*k].as_f64()).collect();
        if seq.windows(2).any(|w| w[1] < w[0] - 1e-9) {
            out.push(format!("segment {id}: percentiles not in increasing order"));
        }
        for k in ft["unavailable_fields"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
            if !k.contains('.') {
                if let Some(v) = ft.get(k) {
                    if !v.is_null() && !v.is_object() {
                        out.push(format!("segment {id}: {k} listed unavailable but has a value"));
                    }
                }
            }
        }
    }
    // 1.5.0 `framegen`; 1.2.0 to 1.4.0 `frame_generation`
    let fg_of = |v: &'_ Value| -> Option<Value> { v.get("framegen").or_else(|| v.get("frame_generation")).cloned() };
    let mut fgs: Vec<(String, Value)> = r.get("segments").and_then(|v| v.as_array()).into_iter().flatten()
        .filter_map(|s| fg_of(s).map(|fg| (format!("segment {}", py_str(&s["id"])), fg))).collect();
    if let Some(fg) = r.get("run_summary").and_then(fg_of) {
        fgs.push(("run_summary".into(), fg));
    }
    for (place, fg) in fgs {
        let missing = ["rendered_frames", "displayed_frames", "generated_frames", "ratio"].iter().any(|k| fg[*k].is_null());
        if missing && !truthy(&fg["reason"]) {
            out.push(format!("{place}: framegen has a missing count and no reason"));
        }
    }
    if r.pointer("/frame_time_source/exact") == Some(&json!(true)) && codes.iter().any(|c| c == "APPROXIMATE_FRAME_TIMES") {
        out.push("exact frame source but APPROXIMATE_FRAME_TIMES flag".into());
    }
    if r.pointer("/host_context/secondary") != Some(&json!(true)) {
        out.push("host_context must be marked secondary".into());
    }
    out
}

/// Frames pooled over measured windows (exact per frame, else the per-second summary lines).
/// `owners`: the run's measured windows (which window keeps a straddling average's slow-frame marks).
fn pooled_frame_time(run: &RunData, windows: &[(f64, f64)], owners: &[(f64, f64)]) -> Value {
    let st = if let Some(frames) = &run.frames {
        let pooled: Vec<f64> = frames.iter().filter(|f| windows.iter().any(|(a, b)| frame_in(f, *a, *b))).map(|f| f.1).collect();
        if pooled.is_empty() { empty_stats("exact_per_frame") } else { frame_stats(&pooled) }
    } else {
        let lines = run.summary_lines.as_deref().unwrap_or(&[]);
        let pooled: Vec<crate::stats::SummaryLine> = windows.iter().flat_map(|(a, b)| lines_for_window(run, lines, *a, *b, owners).lines).collect();
        if pooled.is_empty() { empty_stats("approx_per_second_summary") } else { averaged_stats(run, &pooled) }
    };
    ser(&st)
}

/// Statistics over summary lines, labelled as stats-line averages when they came from them (defect 31).
fn averaged_stats(run: &RunData, lines: &[crate::stats::SummaryLine]) -> FrameStats {
    let mut st = summary_stats(lines);
    if run.summary_from_stats {
        crate::stats::mark_averaged(&mut st);
    }
    st
}

/// A segment's host-time window: where the runner actually started and ended it (its markers'
/// `planned` times: a streaming gate before a segment shifts the rest of the timeline), else where
/// the plan put it after t0.
fn seg_window(run: &RunData, seg: &defs::TimelineEntry, t0: f64) -> (f64, f64) {
    let marker_at = |ev: &str| run.markers.iter()
        .find(|m| m.get("event").and_then(|v| v.as_str()) == Some(ev) && m.get("id").and_then(|v| v.as_str()) == Some(seg.id.as_str()))
        .and_then(|m| m["planned"].as_f64());
    let a = marker_at("segment-start").unwrap_or(t0 + seg.start);
    let b = marker_at("segment-end").filter(|e| *e > a).unwrap_or(a + (seg.end - seg.start));
    (a, b)
}

pub const CATEGORIES: [&str; 4] = ["indoor-static", "indoor-moving", "outdoor-static", "outdoor-moving"];
/// 0.6.0 paths: a fast camera run that measures streaming (hitches, disk reads, texture uploads). Its shots are
/// summarised in their own category and left out of the run's steady-state frame_time, framegen and presents.
pub const STREAMING: &str = "streaming";

fn is_streaming(shot: &Value) -> bool {
    shot.get("category").and_then(|v| v.as_str()) == Some(STREAMING)
}

/// A shot's category: the path's `streaming`, else area x camera.
fn shot_category(shot: &Value) -> String {
    if is_streaming(shot) { STREAMING.into() } else { format!("{}-{}", py_str(&shot["area"]), py_str(&shot["camera"])) }
}

/// 0.6.0: a shot that needs the streaming focus (`requires: ["focus"]`).
fn needs_focus(shot: &Value) -> bool {
    shot.get("requires").and_then(|v| v.as_array()).map(|a| a.iter().any(|x| x == "focus")).unwrap_or(false)
}

/// The times the game window was minimized during the run, from the window guard's
/// `window-minimized` and `window-restored` events: (from, until), until None when it was never
/// put back. Runs without the guard have none.
pub fn minimized_spans(events: &[Value]) -> Vec<(f64, Option<f64>)> {
    let mut out: Vec<(f64, Option<f64>)> = vec![];
    for e in events {
        let Some(t) = e["t"].as_f64() else { continue };
        match e.get("event").and_then(|v| v.as_str()) {
            Some("window-minimized") if !out.last().is_some_and(|s| s.1.is_none()) => out.push((t, None)),
            Some("window-restored") => match out.last_mut().filter(|s| s.1.is_none()) {
                Some(s) => s.1 = Some(t),
                None => out.push((e["minimized_t"].as_f64().unwrap_or(t), Some(t))),
            },
            _ => {}
        }
    }
    out
}

/// A shot row flagged FOCUS_UNAVAILABLE: left out of the pooled frames (categories, lighting).
/// Never true since 1.0.11: FOCUS_UNAVAILABLE is a warning and the shot stays in every pool
/// (owner, 2026-12-05: no flag drops a shot from the averages).
fn no_focus_row(_r: &Value) -> bool {
    false
}

/// 0.6.0: the lighting conditions in run order, and how far (game minutes) a held clock may move
/// before CLOCK_NOT_HELD.
pub const LIGHTINGS: [&str; 4] = ["dawn", "day", "dusk", "night"];
pub const CLOCK_HOLD_TOLERANCE_MIN: i64 = 5;

/// "h:m[:s]" -> minutes of the day (seconds dropped); None when it is not a clock reading.
fn clock_minutes(t: &str) -> Option<i64> {
    let p: Vec<i64> = t.trim().split(':').map(|x| x.trim().parse::<i64>().ok()).collect::<Option<Vec<_>>>()?;
    if !(2..=3).contains(&p.len()) || !(0..24).contains(&p[0]) || !(0..60).contains(&p[1]) {
        return None;
    }
    Some(p[0] * 60 + p[1])
}

/// Minutes between two clock readings, the short way round midnight.
fn clock_gap(a: i64, b: i64) -> i64 {
    let d = (a - b).rem_euclid(1440);
    d.min(1440 - d)
}

/// The lighting a time of day gives: dawn 05:00-07:59, day 08:00-17:59, dusk 18:00-20:59, night otherwise.
pub fn lighting_of(t: &str) -> Value {
    match clock_minutes(t).map(|m| m / 60) {
        Some(5..=7) => json!("dawn"),
        Some(8..=17) => json!("day"),
        Some(18..=20) => json!("dusk"),
        Some(_) => json!("night"),
        None => Value::Null,
    }
}

/// A measured segment's clock: the time requested, its lighting, whether it was set (the last clock change at or
/// before the segment in the timeline, else the run's own setting), the clock read at the start and at the end of
/// the window, and a CLOCK_NOT_HELD message when a time that was set moved more than CLOCK_HOLD_TOLERANCE_MIN
/// (start or end against the request, or start against end).
fn shot_clock(run: &RunData, timeline: &[defs::TimelineEntry], id: &str, req: &str, run_set: Option<&Value>) -> (Value, Option<String>) {
    let ev = |name: &str| run.events.iter().find(|e| e.get("event").and_then(|v| v.as_str()) == Some(name) && e["segment"] == json!(id));
    let pos = |s: &str| timeline.iter().position(|x| x.id == s);
    let here = pos(id).unwrap_or(usize::MAX);
    let change = run.events.iter()
        .filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("shot-time-of-day"))
        .filter(|e| e["segment"].as_str().and_then(pos).map(|p| p <= here).unwrap_or(false))
        .last();
    let (set, reason) = match change.or(run_set) {
        None => (false, json!("the run recorded no attempt to set it")),
        Some(e) if e["requested"].as_str().map(str::trim) != Some(req) =>
            (false, json!(format!("the clock in force was {}", e["requested"].as_str().unwrap_or("not set")))),
        Some(e) if e["set"] == json!(true) => (true, Value::Null),
        Some(e) => (false, json!(e["reason"].as_str().unwrap_or("no reason recorded"))),
    };
    let (start, end) = (ev("time-of-day-start"), ev("time-of-day-check"));
    let obs = |e: Option<&Value>| e.map(|e| e["observed"].clone()).unwrap_or(Value::Null);
    let mins = |e: Option<&Value>| e.and_then(|e| e["observed"].as_str()).and_then(clock_minutes);
    let (ms, me, mr) = (mins(start), mins(end), clock_minutes(req));
    let worst = [(ms, mr), (me, mr), (ms, me)].iter().filter_map(|(a, b)| Some(clock_gap((*a)?, (*b)?))).max();
    let drift = match worst {
        Some(w) if set && w > CLOCK_HOLD_TOLERANCE_MIN => Some(format!(
            "the clock was not held at {req}: {} at the start of the window, {} at the end ({w} game minutes off; tolerance {CLOCK_HOLD_TOLERANCE_MIN})",
            obs(start).as_str().unwrap_or("not read"), obs(end).as_str().unwrap_or("not read"))),
        _ => None,
    };
    (json!({"requested": req, "lighting": lighting_of(req), "set": set, "reason": reason,
            "observed_at_start": obs(start), "observed_at_end": obs(end),
            "weather_at_end": end.map(|e| e["weather"].clone()).unwrap_or(Value::Null)}), drift)
}

/// 0.6.0: the shots summarised by lighting (from each shot's time of day): ids, counts, the times requested,
/// and the steady-state shots' measured time and frames pooled over their windows (streaming shots are listed
/// but not pooled, as in the run's frame_time). Only the conditions the path has, in run order.
fn lighting(run: &RunData, shot_rows: &[Value], timeline: &[defs::TimelineEntry], t0: f64, cut: Option<f64>, owners: &[(f64, f64)]) -> Value {
    let mut out = Map::new();
    for l in LIGHTINGS {
        let rows: Vec<&Value> = shot_rows.iter().filter(|r| r.pointer("/time_of_day/lighting") == Some(&json!(l))).collect();
        if rows.is_empty() {
            continue;
        }
        let mut times: Vec<String> = rows.iter().filter_map(|r| r.pointer("/time_of_day/requested").and_then(|v| v.as_str()).map(String::from)).collect();
        times.sort();
        times.dedup();
        let windows: Vec<(f64, f64)> = rows.iter().filter(|r| r["category"] != json!(STREAMING) && !no_focus_row(r))
            .filter_map(|r| r["measured_segment"].as_str().and_then(|m| timeline.iter().find(|x| x.id == m)))
            .map(|x| (t0 + x.start, cut.map(|c| c.max(t0 + x.start)).unwrap_or(f64::MAX).min(t0 + x.end))).collect();
        out.insert(l.into(), json!({
            "shots": rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
            "shots_total": rows.len(),
            "shots_valid": rows.iter().filter(|r| r["valid"] == json!(true)).count(),
            "times": times,
            "streaming_shots": rows.iter().filter(|r| r["category"] == json!(STREAMING)).map(|r| r["id"].clone()).collect::<Vec<_>>(),
            "measured_s": num(round(pysum(windows.iter().map(|(a, b)| b - a)), 3)),
            "frame_time": pooled_frame_time(run, &windows, owners),
        }));
    }
    Value::Object(out)
}

/// The shots summarised by category (area x camera): ids, counts, measured time and frames pooled
/// over their measured windows (cut where the camera pin failed or was lost: `cut`).
fn categories(run: &RunData, shot_rows: &[Value], timeline: &[defs::TimelineEntry], t0: f64, cut: Option<f64>, owners: &[(f64, f64)]) -> Value {
    let mut out = Map::new();
    let streaming = shot_rows.iter().any(|r| r["category"] == json!(STREAMING));
    for cat in CATEGORIES.iter().copied().chain(streaming.then_some(STREAMING)) {
        let rows: Vec<&Value> = shot_rows.iter().filter(|r| r["category"] == json!(cat)).collect();
        let windows: Vec<(f64, f64)> = rows.iter().filter(|r| !no_focus_row(r))
            .filter_map(|r| r["measured_segment"].as_str().and_then(|m| timeline.iter().find(|x| x.id == m)))
            .map(|x| { let (a, b) = seg_window(run, x, t0); (a, cut.map(|c| c.max(a)).unwrap_or(f64::MAX).min(b)) }).collect();
        out.insert(cat.into(), json!({
            "shots": rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
            "shots_total": rows.len(),
            "shots_valid": rows.iter().filter(|r| r["valid"] == json!(true)).count(),
            "measured_s": num(round(pysum(windows.iter().map(|(a, b)| b - a)), 3)),
            "dynamic_content_shots": rows.iter().filter(|r| truthy(&r["dynamic_content"])).map(|r| r["id"].clone()).collect::<Vec<_>>(),
            "frame_time": pooled_frame_time(run, &windows, owners),
        }));
    }
    Value::Object(out)
}

/// The schema file for a report's `schema` version: 1.1.0 to 1.4.0 use `report-1.4.schema.json`.
pub fn schema_file(r: &Value) -> &'static str {
    match r.get("schema").and_then(|v| v.as_str()) {
        Some(v) if OLD_SCHEMA_IDS.contains(&v) => "report-1.4.schema.json",
        _ => "report.schema.json",
    }
}

/// Schema errors, else semantic errors (empty: valid).
pub fn validate(r: &Value) -> Vec<String> {
    let e = defs::validate_against(r, schema_file(r));
    if e.is_empty() { semantic_errors(r) } else { e }
}

/// `report-from-run`: load the run folder, the scenario (and its path and preset) and build the report.
pub fn report_from_run(run_dir: &std::path::Path, scenario: &str, src: &Source, preset: Option<&str>, hash_video: bool, opt: &BuildOptions)
    -> Result<(Report, Vec<String>), String> {
    let run = crate::runfolder::load(run_dir, hash_video)?;
    let sc = defs::load_scenario(scenario, src).map_err(|e| e.0)?;
    let path = defs::load_path(sc.data["path"].as_str().unwrap_or_default(), src).map_err(|e| e.0)?;
    let pr = defs::load_preset(preset.unwrap_or(sc.data["preset"].as_str().unwrap_or_default()), src).map_err(|e| e.0)?;
    // a short run (or another named shot set) is rebuilt with the same set: its run.json says which
    let set = run.meta.get("shot_set").and_then(|s| s.get("id")).and_then(|v| v.as_str()).map(String::from);
    let path = defs::path_for_set(path, set.as_deref(), src).map_err(|e| e.0)?;
    let r = build(&run, &sc, &path, &pr, src, opt)?;
    let errs = validate(&r);
    Ok((r, errs))
}

#[cfg(test)]
mod nv_heap_words_tests {
    use super::*;

    /// 1.0.19: the shader heap warning a run started with: a warn flag with its full text, and
    /// short words for the card and the HTML (no stealth: the reason is always shown).
    #[test]
    fn the_nvidia_shader_heap_warning_has_its_words_and_is_a_warn_flag() {
        let ev = json!({"event": "warning", "code": "NV_SHADER_HEAP_DEFAULT", "text": "NVIDIA's shader heap for larp.exe is the driver's default, 512 MB.",
                        "mb": 512, "min_mb": 1024, "source": "unset", "t": 1.0});
        let started = start_warnings_of(&[ev]);
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].0, "NV_SHADER_HEAP_DEFAULT");
        let rep = json!({"run": {"warnings": [started[0].2.clone()]}});
        assert_eq!(start_warning_words(&rep), vec!["NVIDIA shader heap 512 MB, below the 1024 MB the port's authors advise".to_string()]);
    }
}

#[cfg(test)]
mod minimized_tests {
    use super::*;

    #[test]
    fn minimized_spans_from_the_window_guard() {
        let ev = vec![
            json!({"event": "window-guard", "t": 10.0}),
            json!({"event": "window-minimized", "t": 20.0, "will_restore": true}),
            json!({"event": "window-restored", "t": 20.3, "minimized_t": 20.0, "by": "bench"}),
            json!({"event": "window-minimized", "t": 30.0, "will_restore": false}),
        ];
        assert_eq!(minimized_spans(&ev), vec![(20.0, Some(20.3)), (30.0, None)]);
        // a restore without its minimized event (older order) still gives a span from minimized_t
        assert_eq!(minimized_spans(&[json!({"event": "window-restored", "t": 5.5, "minimized_t": 5.0})]), vec![(5.0, Some(5.5))]);
        assert!(minimized_spans(&[json!({"event": "window", "t": 1.0})]).is_empty());
    }
}

#[cfg(test)]
mod capture_start_tests {
    use super::*;

    /// The run of 2026-12-04 20:27 (stillstall): a 10 s frame under way when Bench's present
    /// capture started, presented 3.279 s into kitchen-dolly ([2, 18) s); the capture's first
    /// present came two frames later. The port's log: the stall and 259 frames to 17.98 s.
    fn stalled_start() -> (RunData, Vec<(String, f64, f64)>) {
        let t0 = 1000.0;
        let mut log: Vec<(f64, f64)> = (0..300).map(|i| (t0 - 10.0 + i as f64 * 0.016, 16.0)).filter(|f| f.0 < t0 - 4.73).collect();
        let stall_end = t0 + 5.279;
        log.push((stall_end, 10009.153));
        let d = (t0 + 17.98 - stall_end) / 259.0;
        let after: Vec<f64> = (1..=259).map(|i| stall_end + i as f64 * d).collect();
        let mut prev = stall_end;
        for t in &after {
            log.push((*t, (t - prev) * 1000.0));
            prev = *t;
        }
        // the presents: from the port's third frame after the stall on
        let pres_t: Vec<f64> = after[1..].to_vec();
        let presents: Vec<(f64, f64)> = pres_t.windows(2).map(|w| (w[1], (w[1] - w[0]) * 1000.0)).collect();
        let run = RunData {
            meta: json!({"external_tools": {"present_etw": {"status": "measured"}}}),
            frames: Some(log),
            present_frames: Some(presents),
            ..Default::default()
        };
        (run, vec![("kitchen-dolly".to_string(), t0 + 2.0, t0 + 18.0)])
    }

    #[test]
    fn a_stall_before_the_capture_is_not_sparse_presents() {
        let (mut run, w) = stalled_start();
        assert_eq!(present_choice(&run, &w),
                   PresentChoice::Fallback("the present events were too sparse in kitchen-dolly: 257 presents over 12.6 s against the port's 260 frames over 16.0 s".into()));
        // the reader fills the time before the capture's first present from the port's log
        let (filled, n) = crate::presents::fill_capture_start(run.present_frames.take().unwrap(), run.frames.as_deref().unwrap());
        assert_eq!(n, 3, "the stall, the frame after it and the first present's own");
        run.present_frames = Some(filled);
        assert_eq!(present_choice(&run, &w), PresentChoice::Use);
        // the presents as the source keep the stall in the shot
        assert!(crate::runfolder::use_present_frames(&mut run));
        let (st, s0, s1, _) = frame_block(&run, 1002.0, 1018.0, &[(1002.0, 1018.0)]);
        assert_eq!(st.frames, 260);
        assert_eq!(st.max_ms, Some(10009.153));
        // the stall covers the shot from its start: no SEGMENT_INCOMPLETE
        assert_eq!((s0, s1.map(|v| (v * 1000.0).round() / 1000.0)), (Some(1002.0), Some(1017.98)));
        // the settle before it, where the stall was in progress at the end: the stall presents in
        // the measured shot and counts there only
        let (st, s0, s1, _) = frame_block(&run, 1000.0, 1002.0, &[(1002.0, 1018.0)]);
        assert_eq!((st.frames, s0, s1), (0, None, None));
        // without a measured window holding its present time it is the settle's tail frame: the
        // settle starts at its start, not after its end
        let (st, s0, s1, _) = frame_block(&run, 1000.0, 1002.0, &[]);
        assert_eq!(st.frames, 1);
        assert_eq!((s0, s1), (Some(1000.0), Some(1002.0)));
    }

    #[test]
    fn nothing_from_the_log_without_a_log_frame_at_the_capture_start() {
        let pres = vec![(10.016, 16.0), (10.032, 16.0)];
        assert_eq!(crate::presents::fill_capture_start(pres.clone(), &[]), (pres.clone(), 0));
        // loading frames long before the capture stay out
        assert_eq!(crate::presents::fill_capture_start(pres.clone(), &[(5.0, 16.0)]), (pres, 0));
    }
}

#[cfg(test)]
mod present_shortfall_tests {
    use super::*;

    fn shots() -> Vec<(String, f64, f64)> {
        vec![("a".into(), 100.0, 116.0), ("b".into(), 130.0, 146.0), ("c".into(), 160.0, 176.0)]
    }

    /// presents every 50 ms from `from` to `to`
    fn presents(from: f64, to: f64) -> Vec<(f64, f64)> {
        (0..).map(|i| from + i as f64 * 0.05).take_while(|t| *t < to).map(|t| (t, 50.0)).collect()
    }

    #[test]
    fn every_shot_covered_is_no_shortfall() {
        assert_eq!(present_shortfall(&presents(90.0, 180.0), &shots()), None);
    }

    #[test]
    fn a_capture_that_ends_before_the_shots_says_almost_nothing() {
        // the 1.0.22 MiniVI run: 11 presents, all before the first shot
        let w = present_shortfall(&presents(89.2, 89.72), &shots()).expect("a shortfall");
        assert!(w.contains("got almost nothing for the measured shots: 0 presents in 48 s") && w.contains("11 presents end 86 s before"), "{w}");
        assert!(w.contains("use the port's own averages") && w.contains("kept"), "{w}");
        let none = present_shortfall(&[], &shots()).expect("a shortfall");
        assert!(none.contains("no present at all"), "{none}");
    }

    #[test]
    fn a_capture_that_stops_mid_run_names_the_shots() {
        // the 1.0.21 ReVIctory run: the presents stopped before its last shot
        let w = present_shortfall(&presents(90.0, 150.0), &shots()).expect("a shortfall");
        assert!(w.contains("has no frame in 1 of 3 measured shots (c)") && w.contains("end 26 s before"), "{w}");
    }
}

#[cfg(test)]
mod overlap_tests {
    use super::*;
    use crate::stats::SummaryLine;

    /// The port's stats-line averages (HITMAN-V7 unelevated): one every 5 s.
    fn averages() -> RunData {
        // (t, fps, ms): the first point only anchors the first interval
        let pts = [(1000.0, 30.0, 33.3), (1005.0, 20.0, 50.0), (1010.0, 10.0, 100.0), (1015.0, 30.0, 33.3), (1020.0, 30.0, 33.3)];
        RunData { summary_lines: Some(crate::stats::summary_from_averages(&pts)), summary_from_stats: true, ..Default::default() }
    }

    #[test]
    fn a_shot_takes_every_average_overlapping_it_weighted_by_the_part_inside() {
        let run = averages();
        // averages [1000, 1005) 20 fps, [1005, 1010) 10 fps, [1010, 1015) and [1015, 1020) 30 fps. A 10 s
        // shot from 1007 to 1017: 3 s of the 10 fps average (more than half of it inside), all of
        // [1010, 1015); [1015, 1020) has only 2 s inside and is left out (1.0.20; 1.0.17 counted its
        // 2 s; before 1.0.17: [1010, 1015) alone, 150 frames over 5 s)
        let (st, s0, s1, excluded) = frame_block(&run, 1007.0, 1017.0, &[(1007.0, 1017.0)]);
        assert_eq!((st.frames, st.duration_s), (30 + 150, Some(8.0)));
        assert_eq!(st.method, crate::stats::AVERAGED_METHOD);
        assert_eq!((s0, s1, excluded), (Some(1007.0), Some(1017.0), 1), "the data cover the whole shot; one edge average left out");
        let wl = lines_for_window(&run, run.summary_lines.as_deref().unwrap(), 1007.0, 1017.0, &[]);
        assert_eq!((wl.lines.len(), wl.weighted), (2, 1));
        // a shot inside one average (shorter than its interval) is measured, never "not measured"
        let (st, ..) = frame_block(&run, 1006.0, 1009.0, &[(1006.0, 1009.0)]);
        assert_eq!((st.frames, st.median_ms), (30, Some(100.0)));
        // a sliver under half a frame at an edge adds nothing; alone, it still measures the window
        assert_eq!(frame_block(&run, 1007.0, 1015.01, &[]).0.frames, 30 + 150);
        assert_eq!(frame_block(&run, 1009.99, 1010.0, &[]).0.frames, 1);
        // adjacent windows share an average: it counts in the one holding its middle only (never twice)
        let a = frame_block(&run, 1000.0, 1007.0, &[]).0.frames;
        let b = frame_block(&run, 1007.0, 1020.0, &[]).0.frames;
        assert_eq!((a, b), (100, 30 + 150 + 150), "[1005, 1010) counts in the second window only");
        // the run's pool over two shots takes the same parts
        let pooled = pooled_frame_time(&run, &[(1007.0, 1017.0)], &[(1007.0, 1017.0)]);
        assert_eq!(pooled["frames"], json!(180));
        assert_eq!(average_interval_s(&run), Some(5.0));
    }

    fn hitch(st: &Value, k: &str) -> u64 {
        st["hitches"][k]["count"].as_u64().unwrap()
    }

    /// 1.0.19: a slow average straddling two shots counts its marks once: with the shot that has the
    /// larger part of it (1.0.20: the shot holding its middle, which alone counts it), in the shots, in
    /// the run's pool and so in the score.
    #[test]
    fn a_slow_average_counts_once_with_the_shot_that_has_most_of_it() {
        // [1000, 1005) 30 fps, [1005, 1010) 150 ms (over 50 and 100), [1010, 1015) 30 fps
        let pts = [(1000.0, 30.0, 33.3), (1005.0, 30.0, 33.3), (1010.0, 6.667, 150.0), (1015.0, 30.0, 33.3)];
        let run = RunData { summary_lines: Some(crate::stats::summary_from_averages(&pts)), summary_from_stats: true, ..Default::default() };
        let shots = [(1000.0, 1007.0), (1007.0, 1015.0)];
        let one = ser(&frame_block(&run, shots[0].0, shots[0].1, &shots).0);
        let two = ser(&frame_block(&run, shots[1].0, shots[1].1, &shots).0);
        // 2 s of it in the first shot, 3 s in the second: the second has the marks
        assert_eq!((hitch(&one, "ge_50ms"), hitch(&one, "ge_100ms")), (0, 0), "{one}");
        assert_eq!((hitch(&two, "ge_50ms"), hitch(&two, "ge_100ms")), (1, 1), "{two}");
        let pooled = pooled_frame_time(&run, &shots, &shots);
        assert_eq!((hitch(&pooled, "ge_50ms"), hitch(&pooled, "ge_100ms")), (1, 1), "once in the run: {pooled}");
        // 1.0.20: the slow average counts only in the second shot (its middle), by its 3 s part there
        assert_eq!((one["frames"].as_u64().unwrap(), two["frames"].as_u64().unwrap()), (150, 20 + 150));
        // exactly half each side: the average goes to the shot that starts at its middle, marks too
        let tie = [(1000.0, 1007.5), (1007.5, 1015.0)];
        let (a, b) = (ser(&frame_block(&run, tie[0].0, tie[0].1, &tie).0), ser(&frame_block(&run, tie[1].0, tie[1].1, &tie).0));
        assert_eq!((hitch(&a, "ge_100ms"), hitch(&b, "ge_100ms")), (0, 1));
        // without the run's windows (a lone window) the part keeps the marks, as before
        assert_eq!(hitch(&ser(&frame_block(&run, 1007.0, 1015.0, &[]).0), "ge_100ms"), 1);
    }

    /// 1.0.19: the 250 ms / 1000 ms lower bounds count a straddling average's certain frame once too
    /// (a sliver of it forced to one frame in a shot counted it again).
    #[test]
    fn the_lower_bounds_count_a_straddling_stall_once() {
        // [1000, 1005): a 1.2 s average (4 frames)
        let pts = [(995.0, 30.0, 33.3), (1000.0, 30.0, 33.3), (1005.0, 0.8333, 1200.0)];
        let run = RunData { summary_lines: Some(crate::stats::summary_from_averages(&pts)), summary_from_stats: true, ..Default::default() };
        let whole = ser(&summary_stats(&run.summary_lines.as_ref().unwrap()[1..]));
        assert_eq!(hitch(&whole, "ge_1000ms"), 2);
        let shots = [(1000.0, 1000.3), (1000.3, 1005.0)];
        let one = ser(&frame_block(&run, shots[0].0, shots[0].1, &shots).0);
        let two = ser(&frame_block(&run, shots[1].0, shots[1].1, &shots).0);
        assert_eq!(hitch(&one, "ge_1000ms") + hitch(&two, "ge_1000ms"), 2, "{one} {two}");
        assert_eq!(hitch(&pooled_frame_time(&run, &shots, &shots), "ge_1000ms"), 2);
    }

    /// 1.0.20: the HITMAN-V7 shape. Three 15 fps averages, then one over the teleport after the shot
    /// (838 ms), then 15 fps again in the next shot.
    fn stall_after() -> RunData {
        let pts = [(995.0, 15.0, 66.7), (1000.0, 15.0, 66.7), (1005.0, 15.0, 66.7), (1010.0, 15.0, 66.7), (1015.0, 15.0, 66.7),
                   (1020.0, 1.193, 838.0), (1025.0, 15.0, 66.7)];
        RunData { summary_lines: Some(crate::stats::summary_from_averages(&pts)), summary_from_stats: true, ..Default::default() }
    }

    /// 1.0.20: an average straddling a shot's end with less than half of it inside covers the load
    /// after the shot: it is left out, with its longest frame; more than half inside, it counts.
    #[test]
    fn an_average_mostly_after_the_shots_end_is_left_out() {
        let run = stall_after();
        let shots = [(1003.0, 1016.0)];
        // [1015, 1020) has 1 s inside: left out; [1000, 1005) has 2 s inside (start straddle): left out too
        let (st, s0, s1, excluded) = frame_block(&run, 1003.0, 1016.0, &shots);
        assert_eq!((st.frames, st.duration_s, st.max_ms), (150, Some(10.0), Some(66.7)), "the stall stays out");
        assert_eq!(excluded, 2);
        // the averages still cover the whole shot: no gap in the data (no SEGMENT_INCOMPLETE)
        assert_eq!((s0, s1), (Some(1003.0), Some(1016.0)));
        assert_eq!(longest_frame_in(&run, 1003.0, 1016.0, &shots), Some(66.7));
        // (1.0.19 counted the stall's 1 s part: 1 frame at 838 ms, the shot's longest frame)
        // more than half inside: the end average counts by its part (3 s of 6 frames: 4 at 838 ms)
        let (st, ..) = frame_block(&run, 1005.0, 1018.0, &[(1005.0, 1018.0)]);
        assert_eq!((st.frames, st.max_ms), (150 + 4, Some(838.0)));
        assert_eq!(longest_frame_in(&run, 1005.0, 1018.0, &[(1005.0, 1018.0)]), Some(838.0));
        // the run's pool takes the same averages
        assert_eq!(pooled_frame_time(&run, &shots, &shots)["frames"], json!(150));
    }

    /// 1.0.20: the same at a shot's start: an average mostly before the start is left out, one mostly
    /// after it counts by its part inside.
    #[test]
    fn an_average_mostly_before_the_shots_start_is_left_out() {
        let run = stall_after();
        // the stall [1015, 1020) straddles the start of a shot from 1018: 2 s inside, left out
        let (st, s0, _, excluded) = frame_block(&run, 1018.0, 1025.0, &[(1018.0, 1025.0)]);
        assert_eq!((st.frames, st.max_ms, excluded), (75, Some(66.7), 1));
        assert_eq!(s0, Some(1018.0));
        // from 1016: 4 s inside, it counts (5 of its 6 frames)
        let (st, ..) = frame_block(&run, 1016.0, 1025.0, &[(1016.0, 1025.0)]);
        assert_eq!((st.frames, st.max_ms), (5 + 75, Some(838.0)));
    }

    /// 1.0.20: a shot no average's middle falls in still takes the average overlapping it most: a
    /// rendered shot is never "not measured" while any average overlaps it.
    #[test]
    fn a_shot_without_a_held_average_takes_the_one_overlapping_it_most() {
        let run = stall_after();
        // inside the stall, away from its middle (1017.5): the stall is all there is, so it counts
        let (st, ..) = frame_block(&run, 1015.5, 1017.0, &[(1015.5, 1017.0)]);
        assert_eq!((st.frames, st.max_ms), (2, Some(838.0)));
        // across [1010, 1015) (0.5 s) and the stall (0.4 s), neither middle inside: the larger part
        let (st, ..) = frame_block(&run, 1014.5, 1015.4, &[(1014.5, 1015.4)]);
        assert_eq!((st.frames, st.max_ms), (8, Some(66.7)));
        assert_eq!(longest_frame_in(&run, 1014.5, 1015.4, &[]), Some(66.7));
        // a per-frame log with no row there: the shot still takes the average (FRAMES_FROM_SUMMARY)
        assert!(frames_from_summary(&RunData { frames: Some(vec![]), ..stall_after() }, 1015.5, 1017.0, &[]));
    }

    /// 1.0.20: two shots sharing one average: it counts in the shot holding its middle only, by its
    /// part there, marks included; the other shot leaves it out. Once in the run's pool.
    #[test]
    fn two_shots_sharing_an_average_count_it_once() {
        let run = stall_after();
        let shots = [(1005.0, 1016.0), (1016.0, 1025.0)];
        let one = ser(&frame_block(&run, shots[0].0, shots[0].1, &shots).0);
        let two = ser(&frame_block(&run, shots[1].0, shots[1].1, &shots).0);
        assert_eq!((one["frames"].as_u64(), one["max_ms"].as_f64()), (Some(150), Some(66.7)), "{one}");
        assert_eq!((two["frames"].as_u64(), two["max_ms"].as_f64()), (Some(5 + 75), Some(838.0)), "{two}");
        assert_eq!((hitch(&one, "ge_100ms"), hitch(&two, "ge_100ms")), (0, 1));
        let pooled = pooled_frame_time(&run, &shots, &shots);
        assert_eq!((pooled["frames"].as_u64(), hitch(&pooled, "ge_100ms")), (Some(150 + 80), 1));
    }

    /// 1.0.19: a per-frame log with no row in a shot (empty, or it stopped mid-run) no longer makes
    /// the shot "not measured" when the port's summary lines cover it.
    #[test]
    fn a_shot_the_per_frame_log_misses_takes_the_summary_lines() {
        let mut run = averages();
        // per-frame rows only up to 1007 (the log stopped)
        run.frames = Some((0..210).map(|i| (1000.0 + (i as f64 + 1.0) / 30.0, 33.3)).collect());
        let shots = [(1001.0, 1006.0), (1010.0, 1015.0)];
        assert!(!frames_from_summary(&run, 1001.0, 1006.0, &shots));
        let (st, ..) = frame_block(&run, 1001.0, 1006.0, &shots);
        assert_eq!(st.method, "exact_per_frame");
        assert!(frames_from_summary(&run, 1010.0, 1015.0, &shots));
        let (st, s0, s1, _) = frame_block(&run, 1010.0, 1015.0, &shots);
        assert_eq!((st.method.as_str(), st.frames, s0, s1), (crate::stats::AVERAGED_METHOD, 150, Some(1010.0), Some(1015.0)));
        // no summary line either: still "not measured" (the per-frame route, no frame)
        assert!(!frames_from_summary(&run, 2000.0, 2005.0, &[]));
        assert_eq!(frame_block(&run, 2000.0, 2005.0, &[]).0.frames, 0);
    }

    #[test]
    fn per_second_summaries_keep_whole_seconds_and_fall_back_to_the_overlap() {
        let line = |t: f64| SummaryLine { t_end: t, span_s: 1.0, frames: 30, median_ms: 33.0, p95_ms: 40.0, p99_ms: 45.0, longest_ms: 60.0, over_50: 2, over_100: 0, marks_elsewhere: false };
        let run = RunData { summary_lines: Some((1001..=1010).map(|t| line(t as f64)).collect()), ..Default::default() };
        // whole seconds inside: unchanged (two lines, the two straddling ones left out)
        let (st, s0, s1, excluded) = frame_block(&run, 1000.5, 1003.5, &[]);
        assert_eq!((st.frames, s0, s1, excluded), (60, Some(1001.0), Some(1003.0), 2));
        // no whole second inside: the overlapping part counts instead of nothing
        let (st, s0, s1, excluded) = frame_block(&run, 1000.2, 1000.8, &[]);
        assert_eq!((st.frames, s0, s1, excluded), (18, Some(1000.2), Some(1000.8), 0));
        // no line at all: still "not measured"
        assert_eq!(frame_block(&run, 2000.0, 2010.0, &[]).0.frames, 0);
    }

    #[test]
    fn the_note_names_the_averages_behind_each_shot() {
        let rep = json!({
            "frame_time_source": {"kind": "stats_line_average", "average_s": 5.0},
            "segments": [{"id": "a", "context": {"summary_lines": 3, "boundary_units_weighted": 2}},
                         {"id": "b", "context": {"summary_lines": 1, "boundary_units_weighted": 0, "boundary_units_excluded": 1}}],
            "shots": [{"id": "a", "measured_segment": "a"}, {"id": "b", "measured_segment": "b"}],
        });
        assert_eq!(averages_note(&rep).as_deref(), Some("Approximate: each shot's numbers come from the port's 5 s averages overlapping it, \
            each weighted by the part of its interval inside the shot; an average more than half outside the shot (the load or teleport \
            next to it) is left out (a: 3 averages, 2 in part; b: 1 average, 1 mostly outside left out)"));
        // a report from before 1.0.17 (no average_s), or another source: no note
        assert_eq!(averages_note(&json!({"frame_time_source": {"kind": "stats_line_average"}})), None);
        assert_eq!(averages_note(&json!({"frame_time_source": {"kind": "per_frame_csv", "average_s": 5.0}})), None);
        assert_eq!(frame_source_words(&json!({"kind": "stats_line_average", "average_s": 5.0})), "the port's 5 s averages overlapping each shot (approximate)");
        assert_eq!(frame_source_words(&json!({"kind": "stats_line_average", "average_s": 2.5})), "the port's 2.5 s averages overlapping each shot (approximate)");
    }
}

#[cfg(test)]
mod first_use_detail_tests {
    use super::first_use_detail;
    use serde_json::json;

    /// The Darner run of 2026-12-05: the warning said "16 shaders" (the first shot's) for 93.
    #[test]
    fn the_detail_gives_the_total_and_each_shot() {
        let rows = vec![json!({"id": "kitchen-dolly", "count": 16}), json!({"id": "house-yard-wide", "count": 1}),
            json!({"id": "busy-road-streaming", "count": 76}), json!({"id": "swamp-village-wide", "count": 0})];
        let d = first_use_detail(&rows).unwrap();
        assert!(d.starts_with("93 shaders were set up for the first time during measurement (kitchen-dolly 16, house-yard-wide 1, busy-road-streaming 76) "), "{d}");
        assert!(!d.contains("swamp"), "{d}");
        let one = first_use_detail(&[json!({"id": "a", "count": 1})]).unwrap();
        assert!(one.starts_with("1 shader was set up for the first time during measurement ("), "{one}");
        assert!(one.contains("had used it") && !one.contains("(a 1)"), "{one}");
        assert_eq!(first_use_detail(&[json!({"id": "a", "count": 0})]), None);
    }
}
