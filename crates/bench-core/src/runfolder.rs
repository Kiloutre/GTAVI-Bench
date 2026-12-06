// SPDX-License-Identifier: GPL-3.0-or-later
//! Read a recorded run folder (`gtavi-bench/run/1` or the legacy bench layout) into `RunData`.
//! Files only (std::fs); nothing starts or attaches to a process.

use crate::framelogs::{self, parse_stats_line};
use crate::pyfmt::truthy;
use crate::shadercache::CompileLine;
use crate::stats::SummaryLine;
use chrono::NaiveDateTime;
use indexmap::IndexMap;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const NATIVE_SCHEMA: &str = "gtavi-bench/run/1";
pub const WORLD_DRAWS: f64 = 1000.0;

fn rx(c: &'static OnceLock<regex::Regex>, p: &str) -> &'static regex::Regex {
    c.get_or_init(|| regex::Regex::new(p).unwrap())
}

/// Remove machine-specific details (absolute paths, machine names, user folders) from text.
pub fn scrub(text: &str) -> String {
    static W: OnceLock<regex::Regex> = OnceLock::new();
    static U: OnceLock<regex::Regex> = OnceLock::new();
    static S: OnceLock<regex::Regex> = OnceLock::new();
    static B: OnceLock<regex::Regex> = OnceLock::new();
    let t = rx(&W, r#"(?:\\\\\?\\)?\b[A-Za-z]:(?:\\\\|\\|/)[^\s"'<>|,;=]*"#).replace_all(text, |c: &regex::Captures| {
        let p = c[0].trim_end_matches(['\\', '/']);
        let base = rx(&B, r"[\\/]+").split(p).last().unwrap_or("").to_string();
        format!("<path>/{}", if c[0].is_empty() { c[0].to_string() } else { base })
    });
    // \\NAME\ (not \\?\) -> \\HOST\  (the regex crate has no look-ahead: check the name by hand)
    let t = rx(&U, r"\\\\([A-Za-z0-9_.?-]+)\\").replace_all(&t, |c: &regex::Captures| {
        if c[1].starts_with('?') { c[0].to_string() } else { "\\\\HOST\\".to_string() }
    });
    rx(&S, r"(?i)(users[\\/]+)[^\\/\s\x22']+").replace_all(&t, "${1}<user>").into_owned()
}

#[derive(Clone, Debug, Default)]
pub struct ProcMem {
    pub t: f64,
    pub working_set: Option<f64>,
    pub private_working_set: Option<f64>,
    pub private_bytes: Option<f64>,
    pub shared_commit: Option<f64>,
    pub page_faults: Option<f64>,
    pub hard_faults: Option<f64>,
    pub host_available_mb: Option<f64>,
    pub host_pages_input_s: Option<f64>,
    pub io_read_bytes: Option<f64>,
    pub io_write_bytes: Option<f64>,
}

impl ProcMem {
    pub fn get(&self, name: &str) -> Option<f64> {
        match name {
            "working_set" => self.working_set,
            "private_working_set" => self.private_working_set,
            "private_bytes" => self.private_bytes,
            "shared_commit" => self.shared_commit,
            "page_faults" => self.page_faults,
            "hard_faults" => self.hard_faults,
            "host_available_mb" => self.host_available_mb,
            "host_pages_input_s" => self.host_pages_input_s,
            "io_read_bytes" => self.io_read_bytes,
            "io_write_bytes" => self.io_write_bytes,
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HostLine {
    pub t: f64,
    pub fps: f64,
    pub ms: f64,
    pub draws: f64,
    pub making: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct CameraSample {
    pub t: f64,
    pub max_abs_dev: f64,
    pub identical: bool,
    pub clock_flag: Option<i64>,
    pub clock_hms: Option<String>,
}

/// Everything the report builder reads from a run folder.
#[derive(Clone, Debug, Default)]
pub struct RunData {
    pub layout: String,
    pub folder: PathBuf,
    pub run_id: String,
    pub process_name: String,
    pub pid: Option<i64>,
    pub frames: Option<Vec<(f64, f64)>>,
    /// `frames` were measured by the tool from the game's presents, not read from the port's log
    /// (the port logs none per frame): [`FRAMES_BY_ETW`] or [`FRAMES_BY_PRESENTMON`]; None: the port's own
    pub frames_by: Option<String>,
    /// The game's presents as frame times (the tool's own ETW capture, main swap chain), kept beside a
    /// port's own per-frame log: the report makes them the frame-time source when they cover the
    /// measured segments (see [`use_present_frames`]); None when not captured or already in `frames`
    pub present_frames: Option<Vec<(f64, f64)>>,
    /// The port's own per-frame log once the present events took its place in `frames`: the
    /// cross-check, the rendered frames of the framegen counts and the loading phases' frame times
    pub layer_frames: Option<Vec<(f64, f64)>>,
    /// present-trace.csv (displayed frames, generated ones included), when recorded
    pub presents: Option<Vec<(f64, f64)>>,
    /// why `presents` is None
    pub presents_reason: Option<String>,
    pub summary_lines: Option<Vec<SummaryLine>>,
    /// `summary_lines` were built from the stats lines' averages (no `frame times:` lines; defect 31)
    pub summary_from_stats: bool,
    pub host_lines: Vec<HostLine>,
    pub procmem: Vec<ProcMem>,
    pub gpumem: Vec<(f64, Option<f64>, Option<f64>)>,
    /// gpuengine.csv: PDH "GPU Engine" utilisation of the game PID by engine kind (epoch + columns)
    pub gpu_engine: Vec<IndexMap<String, Option<f64>>>,
    /// presents.csv: one row per present of the game PID (the tool's own ETW capture)
    pub present_rows: Option<Vec<crate::presents::PresentRow>>,
    pub proc_cpu: Vec<(f64, f64)>,
    pub host_cpu: Vec<(f64, f64)>,
    pub disk: Vec<IndexMap<String, f64>>,
    pub camera: Vec<CameraSample>,
    pub events: Vec<Value>,
    pub markers: Vec<Value>,
    pub switches: IndexMap<String, String>,
    pub menu: IndexMap<String, String>,
    pub console: Option<String>,
    pub output_size: Option<(i64, i64)>,
    pub adapter: Option<String>,
    pub log_times: Vec<f64>,
    pub pressure_times: Vec<f64>,
    /// Times of the port's "shader translated" lines (1.0.17): the VIctory family prints one when a
    /// shader is first set up in the process (translated, or read from the shader cache), e.g.
    /// HITMAN-V7 pipeline.rs:173, Arbor pipeline.rs:176, MiniVI pipeline.rs:205. Empty when the port
    /// prints none: then nothing can be counted.
    pub shader_first_uses: Vec<f64>,
    /// 1.0.19: rows of the port's per-frame log that could not be read (a frame time that is not a
    /// finite number above 0, or a time that is not a number): skipped, counted, and reported as
    /// the FRAME_ROWS_SKIPPED warning
    pub frame_rows_skipped: u64,
    pub provenance: serde_json::Map<String, Value>,
    pub gpu_telemetry: Vec<IndexMap<String, Option<f64>>>,
    pub busiest_core: Vec<(f64, f64)>,
    pub system: Option<Value>,
    pub pretest: Option<Value>,
    pub meta: Value,
    pub video: Value,
    pub files: Vec<Value>,
}

fn match_ev(e: &Value, name: &str, m: &[(&str, Value)]) -> bool {
    e.get("event").and_then(|v| v.as_str()) == Some(name) && m.iter().all(|(k, v)| e.get(*k).map(|x| x == v).unwrap_or(v.is_null()))
}

impl RunData {
    pub fn event(&self, name: &str, m: &[(&str, Value)]) -> Option<&Value> {
        self.events.iter().find(|e| match_ev(e, name, m))
    }
    pub fn t_launch(&self) -> Option<f64> {
        self.event("launch", &[]).and_then(|e| e["t"].as_f64())
    }
    pub fn t_first_3d_frame(&self) -> Option<f64> {
        if let Some(e) = self.event("nav-done", &[]).or_else(|| self.event("first_3d_frame", &[])).or_else(|| self.event("world", &[])) /* "world": run folders before the rename */ {
            return e["t"].as_f64();
        }
        self.host_lines.iter().find(|h| h.draws >= WORLD_DRAWS).map(|h| h.t)
    }
    pub fn t_pin(&self) -> Option<f64> {
        self.event("camfreeze", &[("action", json!("patch"))]).or_else(|| self.event("camera-pinned", &[])).and_then(|e| e["t"].as_f64())
    }
    pub fn compile_lines(&self) -> Vec<CompileLine> {
        self.host_lines.iter().map(|h| CompileLine { t: h.t, making: h.making }).collect()
    }
    pub fn readback_input(&self) -> crate::layers::ReadbackInput {
        crate::layers::ReadbackInput { switches: self.switches.clone(), menu: self.menu.clone(), console: self.console.clone(), output_size: self.output_size }
    }
}

/// The folder holding a run's raw files: `folder` itself, or its `data/` when the run was
/// finalized into one HTML file (docs/DESIGN.md, "One file per run") and kept its raw files.
pub fn raw_folder(folder: &Path) -> std::path::PathBuf {
    let data = folder.join("data");
    let has = |d: &Path| d.join("run.json").is_file() || (d.join("events.jsonl").is_file() && d.join("play-log.log").is_file());
    if !has(folder) && has(&data) { data } else { folder.to_path_buf() }
}

pub fn detect_layout(folder: &Path) -> Result<String, String> {
    let folder = &raw_folder(folder);
    let rj = folder.join("run.json");
    if rj.is_file() {
        let v: Value = serde_json::from_str(&read_text(&rj)).map_err(|e| e.to_string())?;
        let s = v.get("schema").and_then(|s| s.as_str());
        if s == Some(NATIVE_SCHEMA) {
            return Ok(NATIVE_SCHEMA.into());
        }
        return Err(format!("{}: unknown run schema {}", rj.display(), crate::pyfmt::py_repr(v.get("schema").unwrap_or(&Value::Null))));
    }
    if folder.join("events.jsonl").is_file() && folder.join("play-log.log").is_file() {
        return Ok("legacy-bench".into());
    }
    Err(format!("{}: neither a {NATIVE_SCHEMA} run (run.json) nor a legacy bench run (events.jsonl + play-log.log)", folder.display()))
}

fn read_text(p: &Path) -> String {
    let b = std::fs::read(p).unwrap_or_default();
    let s = String::from_utf8_lossy(&b).into_owned();
    s.strip_prefix('\u{feff}').map(String::from).unwrap_or(s)
}

pub fn sha256_file(p: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(p).unwrap_or_default()))
}

pub fn load(folder: &Path, hash_video: bool) -> Result<RunData, String> {
    let folder = &raw_folder(folder);
    let layout = detect_layout(folder)?;
    let mut run = if layout == NATIVE_SCHEMA { load_native(folder)? } else { load_legacy(folder)? };
    load_present_trace(&mut run, folder);
    frames_from_presents(&mut run);
    for (name, which) in [("system.json", 0), ("pretest.json", 1)] {
        let f = folder.join(name);
        if f.is_file() {
            let v: Value = serde_json::from_str(&read_text(&f)).map_err(|e| e.to_string())?;
            if which == 0 { run.system = Some(v) } else { run.pretest = Some(v) }
        }
    }
    run.files = file_list(folder);
    run.video = video(folder, hash_video);
    video_details(folder, &run.meta, &mut run.video);
    Ok(run)
}

/// Frame times measured by the tool from the game's presents (its own ETW capture's `presents.csv`).
pub const FRAMES_BY_ETW: &str = "etw-native";
/// Frame times taken from the user's own PresentMon (its displayed frames, `present-trace.csv`).
pub const FRAMES_BY_PRESENTMON: &str = "PresentMon";

/// A port without a per-frame log: the frame times come from the game's presents, measured by the
/// tool itself, so the report's statistics are per frame and exact instead of the port's 5 s
/// averages. Only from a capture the runner recorded as `measured` (run.json `external_tools`): the
/// tool's own ETW capture (every Present call of the main swap chain, `MsBetweenPresents`), else the
/// user's PresentMon (displayed frames only). A port with its own per-frame log keeps it in `frames`
/// and gets the ETW frames in `present_frames`: the report decides which is the source (it prefers
/// the present events when they cover the measured segments; coordinator, 2026-12-04).
fn frames_from_presents(run: &mut RunData) {
    let measured = |k: &str| run.meta.pointer(&format!("/external_tools/{k}/status")).and_then(|v| v.as_str()) == Some("measured");
    if run.frames.is_some() {
        if measured("present_etw") {
            // the time before the capture's first present comes from the port's log (a game
            // stalled when the capture started: crate::presents::fill_capture_start)
            let log = run.frames.as_deref().unwrap_or(&[]);
            run.present_frames = run.present_rows.as_deref().map(crate::presents::frames_from_presents).filter(|f| !f.is_empty())
                .map(|f| crate::presents::fill_capture_start(f, log).0);
        }
        return;
    }
    if measured("present_etw") {
        let f = run.present_rows.as_deref().map(crate::presents::frames_from_presents).unwrap_or_default();
        if !f.is_empty() {
            run.frames = Some(f);
            run.frames_by = Some(FRAMES_BY_ETW.into());
            return;
        }
    }
    if measured("presentmon") {
        if let Some(p) = run.presents.as_ref().filter(|p| !p.is_empty()) {
            run.frames = Some(p.clone());
            run.frames_by = Some(FRAMES_BY_PRESENTMON.into());
        }
    }
}

/// Make the game's present events (`present_frames`) the run's frame times, keeping the port's own
/// per-frame log in `layer_frames`. False (nothing changed) without present frames.
pub fn use_present_frames(run: &mut RunData) -> bool {
    let Some(p) = run.present_frames.take() else { return false };
    run.layer_frames = run.frames.replace(p);
    run.frames_by = Some(FRAMES_BY_ETW.into());
    true
}

/// The port's present trace (one row per Present call, generated frames included), for the
/// framegen counts. run.json may name it (`present_trace`: file, column, origin_s); the
/// default is `present-trace.csv`, column 4, placed on the clock by `clock.frames_epoch_origin_s`.
fn load_present_trace(run: &mut RunData, folder: &Path) {
    let spec = run.meta.get("present_trace").filter(|v| truthy(v)).cloned().unwrap_or(json!({}));
    let name = spec.get("file").and_then(|v| v.as_str()).unwrap_or("present-trace.csv").to_string();
    let p = folder.join(&name);
    if !p.is_file() {
        run.presents_reason = Some("no present trace recorded".into());
        return;
    }
    let origin = match spec.get("origin_s") {
        Some(v) => v.as_f64(),
        None => run.meta.pointer("/clock/frames_epoch_origin_s").and_then(|v| v.as_f64()),
    };
    let Some(origin) = origin else {
        run.presents_reason = Some(format!("{name} has no clock origin (run.json clock.frames_epoch_origin_s)"));
        return;
    };
    let column = spec.get("column").and_then(|v| v.as_u64()).unwrap_or(4) as usize;
    run.presents = Some(framelogs::read_present_trace(&read_text(&p), origin, column));
}

const KEEP: [&str; 23] = ["run.json", "frames.csv", "markers.jsonl", "procmem.csv", "gpumem.csv", "host.csv", "events.jsonl",
    "play-log.log", "pidmem.csv", "mem.csv", "hostcpu.csv", "dsamp.csv", "camera-hold.csv", "gate.json",
    "victory-settings.txt", "source.json", "system.json", "pretest.json", "gpu.csv", "frame-times.txt", "present-trace.csv",
    "gpuengine.csv", "presents.csv"];

fn file_list(folder: &Path) -> Vec<Value> {
    KEEP.iter().filter_map(|n| {
        let p = folder.join(n);
        let md = std::fs::metadata(&p).ok().filter(|m| m.is_file())?;
        Some(json!({"name": n, "bytes": md.len(), "sha256": sha256_file(&p)}))
    }).collect()
}

fn video(folder: &Path, hash: bool) -> Value {
    let p = folder.join("video.mp4");
    if let Ok(md) = std::fs::metadata(&p) {
        if md.is_file() {
            return json!({"path": "video.mp4", "present": true, "bytes": md.len(), "sha256": if hash { json!(sha256_file(&p)) } else { Value::Null }});
        }
    }
    let r = folder.join("video.ref.json");
    if r.is_file() {
        let d: Value = serde_json::from_str(&read_text(&r)).unwrap_or(json!({}));
        return json!({"path": d.get("path").cloned().unwrap_or(json!("video.mp4")), "present": false,
                      "bytes": d.get("bytes").cloned().unwrap_or(Value::Null), "sha256": d.get("sha256").cloned().unwrap_or(Value::Null),
                      "note": "recording kept with the source run, not in this folder"});
    }
    json!({"path": null, "present": false, "bytes": null, "sha256": null, "note": "no recording found"})
}

/// What the tool's own recorder wrote beside the video (run.json `video.recorder`, the markers
/// file, the stills and their contact sheet), added to `recording.video` when present.
fn video_details(folder: &Path, meta: &Value, v: &mut Value) {
    let rec = meta.pointer("/video/recorder").filter(|r| r.is_object());
    if let Some(r) = rec {
        let keep = ["width", "height", "fps", "encoder", "duration_s", "frames_written", "frames_dropped", "frames_captured",
                    "capture_cpu_s", "encoder_cpu_s", "worker_cpu_s", "cpu_core_share", "cost_high", "border_disabled"];
        let mut m = serde_json::Map::new();
        for k in keep {
            if let Some(x) = r.get(k) {
                m.insert(k.into(), x.clone());
            }
        }
        v["recorder"] = Value::Object(m);
    }
    if folder.join("video-markers.json").is_file() {
        v["markers"] = json!("video-markers.json");
    }
    // the shot stills: the stills worker's stills.json (2026-12-04, independent of the video), or an
    // older run's recorder stills
    let sj: Option<Value> = folder.join("stills.json").is_file().then(|| serde_json::from_str(&read_text(&folder.join("stills.json"))).ok()).flatten();
    let from_json: Vec<String> = sj.as_ref().and_then(|d| d["shots"].as_array()).into_iter().flatten()
        .filter_map(|s| s["file"].as_str()).filter(|f| folder.join(f).is_file()).map(String::from).collect();
    let stills: Vec<String> = if !from_json.is_empty() { from_json } else {
        rec.and_then(|r| r["stills"].as_array()).into_iter().flatten()
            .filter_map(|s| s["file"].as_str()).filter(|f| folder.join(f).is_file()).map(String::from).collect()
    };
    if let Some(h) = sj.as_ref().and_then(|d| d["hero"]["file"].as_str()).filter(|f| folder.join(f).is_file()) {
        v["hero_still"] = json!(h);
    }
    if !stills.is_empty() {
        v["stills"] = json!(stills);
    }
    if folder.join("stills").join("contact.jpg").is_file() {
        v["contact_sheet"] = json!("stills/contact.jpg");
    }
}

/// The evidence screenshot's file since 1.0.27 (owner, 2026-12-06: "evidence screenshots should
/// be jpg from now on"), beside the run's HTML.
pub const EVIDENCE_JPG: &str = "evidence-screenshot.jpg";
/// The evidence screenshot's file in runs made before 1.0.27: still read and linked.
pub const EVIDENCE_PNG: &str = "evidence-screenshot.png";
/// The evidence screenshot's names in the order they are looked for: the JPEG, then the PNG.
pub const EVIDENCE_FILES: [&str; 2] = [EVIDENCE_JPG, EVIDENCE_PNG];

/// The evidence screenshot's record (stills.json `evidence`, owner 2026-12-05) for the report's
/// `recording.evidence_screenshot`: its file (beside the HTML; the run folder during the run, the
/// folder above data/ after it), the saved and captured sizes and "upscaled from WxH" when
/// resized. The file is looked for as `evidence-screenshot.jpg`, then as an older run's
/// `evidence-screenshot.png`. A record whose file is gone keeps its sizes with `present: false`;
/// None: none asked.
pub fn evidence_screenshot(folder: &Path) -> Option<Value> {
    let sj: Value = serde_json::from_str(&read_text(&folder.join("stills.json"))).ok()?;
    let e = sj.get("evidence").filter(|e| e.is_object())?;
    let keep = ["file", "shot", "shot_title", "source", "width", "height", "captured_width", "captured_height", "upscaled_from", "filter", "target", "error"];
    let mut m = serde_json::Map::new();
    for k in keep {
        if let Some(v) = e.get(k).filter(|v| !v.is_null()) {
            m.insert(k.into(), v.clone());
        }
    }
    if let Some(f) = e["file"].as_str() {
        let here = |n: &str| folder.join(n).is_file() || folder.parent().is_some_and(|p| p.join(n).is_file());
        // 1.0.27: the JPEG first, then an older run's PNG (never converted or deleted)
        let names: Vec<&str> = if EVIDENCE_FILES.contains(&f) { EVIDENCE_FILES.to_vec() } else { vec![f] };
        match names.into_iter().find(|n| here(n)) {
            Some(n) => {
                m.insert("file".into(), json!(n));
                m.insert("present".into(), json!(true));
            }
            None => {
                m.insert("present".into(), json!(false));
            }
        }
    } else {
        m.insert("file".into(), Value::Null);
    }
    Some(Value::Object(m))
}

/// The shot a listed still belongs to, from its file name: `stills/<shot>-0.jpg` (the stills
/// worker's first still, 2026-12-04: the `<shot>.jpg` copy is no longer written) or an older
/// run's `stills/<shot>.jpg`.
pub fn still_shot_id(rel: &str) -> Option<String> {
    let name = rel.rsplit(['/', '\\']).next()?.strip_suffix(".jpg")?;
    Some(name.strip_suffix("-0").unwrap_or(name).to_string())
}

/// 1.0.19: a still listed in a report (`recording.video.stills`) as a path under the run's raw
/// folder: only a relative path that stays inside it (no `..`, no root, no drive, no UNC or device
/// prefix). None otherwise: a report from a shared folder could name any image on the PC, which
/// `report` would then read and embed.
pub fn still_under(raw: &Path, rel: &str) -> Option<PathBuf> {
    use std::path::Component;
    let ok = !rel.trim().is_empty() && !rel.contains(':') && !rel.starts_with(['/', '\\'])
        && rel.split(['/', '\\']).all(|c| c != "..")
        && Path::new(rel).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    ok.then(|| raw.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)))
}

fn read_events(p: &Path) -> Vec<Value> {
    if !p.is_file() {
        return vec![];
    }
    read_text(p).lines().filter(|l| !l.trim().is_empty()).filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// csv.DictReader rows (header -> value); short rows miss the trailing keys.
fn dict_rows(text: &str) -> Vec<IndexMap<String, String>> {
    let mut rdr = csv::ReaderBuilder::new().flexible(true).has_headers(true).from_reader(text.as_bytes());
    let Ok(h) = rdr.headers().cloned() else { return vec![] };
    rdr.records().flatten().filter(|r| !(r.len() == 1 && r.get(0) == Some("")) && r.len() > 0)
        .map(|r| h.iter().zip(r.iter()).map(|(k, v)| (k.to_string(), v.to_string())).collect()).collect()
}

fn simple_csv(p: &Path) -> Vec<IndexMap<String, String>> {
    if !p.is_file() {
        return vec![];
    }
    dict_rows(&read_text(p))
}

fn fl(s: &str) -> Option<f64> {
    s.trim().parse().ok()
}

fn read_pidmem(p: &Path) -> Vec<ProcMem> {
    let mut out = vec![];
    for r in simple_csv(p) {
        let opt = |k: &str| -> Result<Option<f64>, ()> {
            match r.get(k) {
                Some(v) if !v.is_empty() => fl(v).map(Some).ok_or(()),
                _ => Ok(None),
            }
        };
        let req = |k: &str| -> Result<f64, ()> { r.get(k).and_then(|v| fl(v)).ok_or(()) };
        let row = (|| -> Result<ProcMem, ()> {
            Ok(ProcMem {
                t: req("epoch")?,
                working_set: Some(req("working_set")?),
                private_working_set: opt("private_working_set")?,
                private_bytes: Some(req("private_bytes")?),
                shared_commit: opt("shared_commit")?,
                page_faults: opt("page_faults")?,
                hard_faults: match r.get("proc_hard_faults").map(|s| s.as_str()) {
                    None | Some("") | Some("-1") => None,
                    Some(v) => Some(fl(v).ok_or(())?),
                },
                host_available_mb: opt("host_available_mb")?,
                host_pages_input_s: opt("host_pages_input_s")?,
                io_read_bytes: opt("io_read_bytes")?,
                io_write_bytes: opt("io_write_bytes")?,
            })
        })();
        if let Ok(row) = row {
            out.push(row);
        }
    }
    out
}

/// GPU dedicated/shared bytes and process CPU from a typeperf CSV (first header: time zone bias).
fn read_typeperf(p: &Path) -> (Vec<(f64, Option<f64>, Option<f64>)>, Vec<(f64, f64)>) {
    if !p.is_file() {
        return (vec![], vec![]);
    }
    let text = read_text(p);
    let mut rdr = csv::ReaderBuilder::new().flexible(true).has_headers(false).from_reader(text.as_bytes());
    let rows: Vec<Vec<String>> = rdr.records().flatten().map(|r| r.iter().map(String::from).collect()).collect();
    let Some(head) = rows.first() else { return (vec![], vec![]) };
    static BIAS: OnceLock<regex::Regex> = OnceLock::new();
    let bias: i64 = rx(&BIAS, r#"\((-?\d+)\)"?$"#).captures(head[0].trim()).and_then(|c| c[1].parse().ok()).unwrap_or(0);
    let ded = head.iter().position(|h| h.ends_with("\\Dedicated Usage"));
    let sha = head.iter().position(|h| h.ends_with("\\Shared Usage"));
    let cpu = head.iter().position(|h| { let l = h.to_lowercase(); l.contains("processor") || l.contains("processeur") });
    let (mut gpu, mut proc) = (vec![], vec![]);
    for r in &rows[1..] {
        let Some(t0) = r.first().and_then(|s| NaiveDateTime::parse_from_str(s, "%m/%d/%Y %H:%M:%S%.f").ok()) else { continue };
        let t = (t0 + chrono::Duration::minutes(bias)).and_utc().timestamp_micros() as f64 / 1e6;
        let num = |i: Option<usize>| i.and_then(|i| r.get(i)).filter(|s| !s.trim().is_empty()).and_then(|s| fl(s));
        if ded.is_some() || sha.is_some() {
            gpu.push((t, num(ded), num(sha)));
        }
        if let Some(c) = num(cpu) {
            proc.push((t, c));
        }
    }
    (gpu, proc)
}


/// Whether `line` is a `play` front-end's switch line: '# console=series-x build=release switches:
/// A=1 B=2', or MiniVI's '# version=v2026.12.04.10 console=series-x build=release switches: ...'
/// (MiniVI 714cf5f apps/victory/src/play.rs prepare(): its version comes first).
pub fn is_switch_line(line: &str) -> bool {
    match line.strip_prefix("# ") {
        Some(rest) => {
            let rest = match rest.strip_prefix("version=") {
                Some(v) => v.split_once(' ').map_or("", |(_, r)| r),
                None => rest,
            };
            rest.starts_with("console=") && line.contains("switches:")
        }
        None => false,
    }
}

/// '# console=series-x build=release switches: A=1 B=2' -> (console, switches)
pub fn parse_switch_line(line: &str) -> (Option<String>, IndexMap<String, String>) {
    static C: OnceLock<regex::Regex> = OnceLock::new();
    static N: OnceLock<regex::Regex> = OnceLock::new();
    let console = rx(&C, r"console=(\S+)").captures(line).map(|c| c[1].to_string());
    let mut sw = IndexMap::new();
    if let Some((_, rest)) = line.split_once("switches:") {
        let rest = rest.trim();
        // a value runs up to the next ' VICTORY_NAME=' at the top level
        let names: Vec<regex::Match> = rx(&N, r"(?:^| )(VICTORY_[A-Z0-9_]+)=").find_iter(rest).collect();
        for (i, m) in names.iter().enumerate() {
            let s = m.as_str().trim_start();
            let name = &s[..s.len() - 1];
            let end = names.get(i + 1).map(|n| n.start()).unwrap_or(rest.len());
            sw.insert(name.to_string(), scrub(rest[m.end()..end].trim()));
        }
    }
    (console, sw)
}

/// The switches of `wanted` (names, e.g. `VICTORY_KEYS_FILE`) that a `play` front-end's first
/// play-log line ('# console=... switches: A=1 B=2', every switch it took, `--set` ones included)
/// does not list: the port left them out. None when `line` is not such a line (nothing can be
/// told). An Arbor-mix locked release drops every `--set` and `VICTORY_*` switch but its
/// folders, so its key file and per-frame log never exist (report of 2026-12-05).
pub fn switches_dropped(line: &str, wanted: &[String]) -> Option<Vec<String>> {
    let line = line.trim_end_matches(['\n', '\r']);
    if !is_switch_line(line) {
        return None;
    }
    let (_, rest) = line.split_once("switches:")?;
    let taken: std::collections::HashSet<&str> =
        rest.split_whitespace().filter_map(|t| t.split_once('=').map(|(k, _)| k)).collect();
    Some(wanted.iter().filter(|w| !w.is_empty() && !taken.contains(w.as_str())).cloned().collect())
}

/// Whether a port's play log shows that it opened Bench's key file: a line holding `marker`
/// (`[launch] keys_taken_log`). 1.0.15: Arbor-mix's locked releases take the key file only through
/// a lower-case variable (`victory_KEYS_FILE`); their switch line never lists it, but their input
/// module logs "keys are read from a file as it grows (VICTORY_KEYS_FILE) file=..." when it opens
/// it. ANSI colours (a log copied from stdout) are ignored; an empty marker is never found.
pub fn key_file_taken(log: &str, marker: &str) -> bool {
    !marker.is_empty() && log.lines().any(|l| framelogs::strip_ansi(l).contains(marker))
}

/// A port's line for a shader set up for the first time in its process (1.0.17): the VIctory
/// family's `tracing::info!(stage, hash, ..., "shader translated")` in its pipeline module
/// ("INFO victory_gpu::pipeline: shader translated stage=\"pixel\" hash=..."). Not the shader
/// cache's debug line "shader translated and cached" (the same shader, counted once).
pub fn is_shader_first_use(line: &str) -> bool {
    line.contains("shader translated") && !line.contains("translated and cached")
}

fn parse_play_log(run: &mut RunData, p: &Path, local: Option<&framelogs::LocalClock>) {
    static TIMES: OnceLock<regex::Regex> = OnceLock::new();
    static WIN: OnceLock<regex::Regex> = OnceLock::new();
    static AD: OnceLock<regex::Regex> = OnceLock::new();
    let times = rx(&TIMES, r"frame times: (\d+) frames, median ([\d.]+) ms, p95 ([\d.]+), p99 ([\d.]+), longest ([\d.]+); (\d+) over 50 ms, (\d+) over 100 ms");
    let mut prev_t: Option<f64> = None;
    let mut lines = vec![];
    for raw in read_text(p).split_inclusive('\n') {
        let line = &*framelogs::strip_ansi(raw);
        if is_switch_line(line) && run.switches.is_empty() {
            let (c, s) = parse_switch_line(line.trim_end_matches(['\n', '\r']));
            run.console = c;
            run.switches = s;
            continue;
        }
        let Some(t) = framelogs::log_time(line, local) else { continue };
        run.log_times.push(t);
        if line.contains("frame times:") {
            if let Some(m) = times.captures(line) {
                let span = prev_t.map(|p| t - p);
                prev_t = Some(t);
                // 1.0.19: a value that does not parse ("1.2.3", a count too large) leaves this
                // line out (it still ends the previous interval); it never stops the report
                let f = |i: usize| m[i].parse::<f64>().ok().filter(|v| v.is_finite());
                let n = |i: usize| m[i].parse::<u64>().ok();
                let parsed = (|| Some(SummaryLine { t_end: t, span_s: span?, frames: n(1)?, median_ms: f(2)?, p95_ms: f(3)?, p99_ms: f(4)?,
                    longest_ms: f(5)?, over_50: n(6)?, over_100: n(7)?, marks_elsewhere: false }))();
                if let Some(l) = parsed {
                    lines.push(l);
                }
            }
            continue;
        }
        if framelogs::is_stats_line(line) {
            if let Some(h) = parse_stats_line(line) {
                run.host_lines.push(HostLine { t, fps: h.fps, ms: h.ms, draws: h.draws.trunc(), making: h.making });
                continue;
            }
        }
        if line.contains("host memory pressure: limiting") {
            run.pressure_times.push(t);
            continue;
        }
        if is_shader_first_use(line) {
            run.shader_first_uses.push(t);
            continue;
        }
        if let Some(m) = rx(&WIN, r"presenting to a window width=(\d+) height=(\d+)").captures(line) {
            // a size too large to read is skipped, never a panic (1.0.19)
            if let (None, Ok(w), Ok(h)) = (run.output_size, m[1].parse(), m[2].parse()) {
                run.output_size = Some((w, h));
                continue;
            }
        }
        if let Some(m) = rx(&AD, r"adapter=(.+?) own_memory_mb=(\d+)").captures(line) {
            if run.adapter.is_none() {
                run.adapter = Some(m[1].trim().to_string());
            }
        }
    }
    // Defect 31: no per-second `frame times:` lines (HITMAN-V7, ReVIctory, Leonida): the frame
    // collector reads the same stats lines readiness reads, as interval averages.
    if lines.is_empty() && run.host_lines.len() > 1 {
        let pts: Vec<(f64, f64, f64)> = run.host_lines.iter().map(|h| (h.t, h.fps, h.ms)).collect();
        lines = crate::stats::summary_from_averages(&pts);
        run.summary_from_stats = !lines.is_empty();
    }
    run.summary_lines = Some(lines);
}

fn read_camera_hold(run: &mut RunData, p: &Path) {
    for r in simple_csv(p) {
        let s = (|| -> Option<CameraSample> {
            let _ = (fl(r.get("x")?)?, fl(r.get("y")?)?, fl(r.get("z")?)?);
            Some(CameraSample {
                t: fl(r.get("t")?)?,
                max_abs_dev: fl(r.get("max_abs_dev")?)?,
                identical: r.get("identical")? == "1",
                clock_flag: match r.get("clock_flag").map(|s| s.as_str()) { None | Some("") => None, Some(v) => Some(v.trim().parse().ok()?) },
                clock_hms: r.get("clock_hms").filter(|s| !s.is_empty()).cloned(),
            })
        })();
        if let Some(s) = s {
            run.camera.push(s);
        }
    }
}

fn load_legacy(folder: &Path) -> Result<RunData, String> {
    let mut run_id = folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let src = folder.join("source.json");
    if src.is_file() {
        let v: Value = serde_json::from_str(&read_text(&src)).map_err(|e| e.to_string())?;
        if let Some(s) = v.get("source_run").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) {
            run_id = s.into();
        }
    }
    let mut run = RunData { layout: "legacy-bench".into(), folder: folder.into(), run_id, process_name: "victory.exe".into(), meta: json!({}), ..Default::default() };
    run.events = read_events(&folder.join("events.jsonl"));
    run.pid = run.event("launch", &[]).and_then(|e| e.get("pid")).and_then(|v| v.as_i64());
    parse_play_log(&mut run, &folder.join("play-log.log"), None);
    run.procmem = read_pidmem(&folder.join("pidmem.csv"));
    run.gpumem = read_typeperf(&folder.join("mem.csv")).0;
    for r in simple_csv(&folder.join("hostcpu.csv")) {
        if let (Some(t), Some(h), Some(v)) = (r.get("epoch").and_then(|s| fl(s)), r.get("host_cpu_pct").and_then(|s| fl(s)), r.get("victory_cpu_pct").and_then(|s| fl(s))) {
            run.host_cpu.push((t, h));
            run.proc_cpu.push((t, v));
        }
    }
    for r in simple_csv(&folder.join("dsamp.csv")) {
        let row: Option<IndexMap<String, f64>> = r.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| fl(v).map(|x| (k.clone(), x))).collect();
        if let Some(row) = row {
            run.disk.push(row);
        }
    }
    read_camera_hold(&mut run, &folder.join("camera-hold.csv"));
    let menu = folder.join("victory-settings.txt");
    if menu.is_file() {
        for l in read_text(&menu).lines() {
            if let Some((k, v)) = l.split_once('=').filter(|_| !l.starts_with('#')) {
                run.menu.insert(k.trim().into(), scrub(v.trim()));
            }
        }
    }
    let gate = folder.join("gate.json");
    if gate.is_file() {
        let g: Value = serde_json::from_str(&read_text(&gate)).map_err(|e| e.to_string())?;
        let h = |k: &str| g.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| json!(s.to_lowercase())).unwrap_or(Value::Null);
        run.provenance.insert("layer_exe_sha256".into(), h("layer_sha256"));
        run.provenance.insert("game_exe_sha256".into(), h("game_sha256"));
    }
    let so = folder.join("stdout.txt");
    if so.is_file() {
        static B: OnceLock<regex::Regex> = OnceLock::new();
        for l in read_text(&so).lines().take(40) {
            if let Some(m) = rx(&B, r"^build\s+(.+?)\s+\(([0-9a-f]{64})\)").captures(l.trim()) {
                run.provenance.insert("game_build_label".into(), json!(&m[1]));
                run.provenance.insert("game_build_id".into(), json!(&m[2]));
            }
        }
    }
    Ok(run)
}

fn load_native(folder: &Path) -> Result<RunData, String> {
    let meta: Value = serde_json::from_str(&read_text(&folder.join("run.json"))).map_err(|e| e.to_string())?;
    let s = |v: Option<&Value>| v.and_then(|x| x.as_str()).map(String::from);
    let mut run = RunData {
        layout: NATIVE_SCHEMA.into(),
        folder: folder.into(),
        run_id: s(meta.get("run_id")).unwrap_or_else(|| folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
        process_name: s(meta.pointer("/process/name")).unwrap_or_else(|| "victory.exe".into()),
        pid: meta.pointer("/process/pid").and_then(|v| v.as_i64()),
        ..Default::default()
    };
    run.events = read_events(&folder.join("events.jsonl"));
    run.markers = read_events(&folder.join("markers.jsonl"));
    for (k, target) in [("switches", 0), ("menu", 1)] {
        for (kk, v) in meta.get(k).and_then(|m| m.as_object()).into_iter().flatten() {
            let v = scrub(&crate::pyfmt::py_str(v));
            if target == 0 { run.switches.insert(kk.clone(), v) } else { run.menu.insert(kk.clone(), v) };
        }
    }
    run.console = s(meta.get("console"));
    if let Some(a) = meta.get("output_size").and_then(|v| v.as_array()).filter(|a| a.len() == 2) {
        run.output_size = Some((a[0].as_i64().unwrap_or(0), a[1].as_i64().unwrap_or(0)));
    }
    run.adapter = s(meta.get("adapter"));
    if let Some(p) = meta.get("provenance").and_then(|p| p.as_object()) {
        run.provenance.extend(p.clone());
    }
    let origin = meta.pointer("/clock/frames_epoch_origin_s").and_then(|v| v.as_f64());
    let spec = meta.get("frame_log").filter(|v| !v.is_null()).cloned()
        .unwrap_or(json!({"kind": "csv-header", "file": "frames.csv", "columns": {"frame_ms": "frame_ms", "elapsed_ms": "elapsed_ms"}}));
    if folder.join("play-log.log").is_file() {
        let local: Option<framelogs::LocalClock> = meta.pointer("/clock/log_local").and_then(|v| serde_json::from_value(v.clone()).ok());
        parse_play_log(&mut run, &folder.join("play-log.log"), local.as_ref());
    }
    let flog = folder.join(spec.get("file").and_then(|v| v.as_str()).unwrap_or("frames.csv"));
    let kind = spec.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    if ["csv-header", "frame-epoch-us", "present-trace"].contains(&kind) && flog.is_file() {
        // 1.0.19: unreadable rows are skipped and counted (FRAME_ROWS_SKIPPED), never fatal; a log
        // with no readable row is no per-frame source (the summary lines or the present events are)
        let (frames, skipped) = framelogs::read_counted(kind, &read_text(&flog), &spec, origin)?;
        run.frame_rows_skipped = skipped;
        if !frames.is_empty() {
            run.log_times = frames.iter().map(|f| f.0).collect();
            run.frames = Some(frames);
        }
    }
    run.procmem = read_pidmem(&folder.join("procmem.csv"));
    for r in simple_csv(&folder.join("gpumem.csv")) {
        let o = |k: &str| r.get(k).filter(|s| !s.is_empty()).and_then(|s| fl(s));
        if let Some(t) = r.get("epoch").and_then(|s| fl(s)) {
            run.gpumem.push((t, o("dedicated_bytes"), o("shared_bytes")));
        }
    }
    for r in simple_csv(&folder.join("host.csv")) {
        let Some(t) = r.get("epoch").and_then(|s| fl(s)) else { continue };
        let o = |k: &str| r.get(k).filter(|s| !s.is_empty()).and_then(|s| fl(s));
        if let Some(v) = o("host_cpu_pct") { run.host_cpu.push((t, v)) }
        if let Some(v) = o("process_cpu_pct") { run.proc_cpu.push((t, v)) }
        if let Some(v) = o("disk_busy_pct") {
            let mut m = IndexMap::new();
            m.insert("epoch".into(), t);
            m.insert("disk_busy_pct".into(), v);
            run.disk.push(m);
        }
        if let Some(v) = o("busiest_core_pct") { run.busiest_core.push((t, v)) }
    }
    for r in simple_csv(&folder.join("gpu.csv")) {
        let Some(t) = r.get("epoch").and_then(|s| fl(s)) else { continue };
        let mut rec = IndexMap::new();
        rec.insert("t".to_string(), Some(t));
        for (k, v) in &r {
            if k != "epoch" {
                rec.insert(k.clone(), fl(v));
            }
        }
        run.gpu_telemetry.push(rec);
    }
    for r in simple_csv(&folder.join("gpuengine.csv")) {
        let Some(t) = r.get("epoch").and_then(|s| fl(s)) else { continue };
        let mut rec = IndexMap::new();
        rec.insert("t".to_string(), Some(t));
        for (k, v) in &r {
            if k != "epoch" {
                rec.insert(k.clone(), fl(v));
            }
        }
        run.gpu_engine.push(rec);
    }
    let presents = folder.join("presents.csv");
    if presents.is_file() {
        run.present_rows = Some(crate::presents::read_presents_csv(&read_text(&presents)));
    }
    read_camera_hold(&mut run, &folder.join("camera-hold.csv"));
    run.meta = meta;
    Ok(run)
}

#[cfg(test)]
mod raw_folder_tests {
    use super::*;

    #[test]
    fn a_finalized_run_reads_its_data_folder() {
        let d = std::env::temp_dir().join(format!("gtavi-bench-rawfolder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("data")).unwrap();
        assert_eq!(raw_folder(&d), d, "nothing there: the folder itself");
        std::fs::write(d.join("data").join("run.json"), "{}").unwrap();
        assert_eq!(raw_folder(&d), d.join("data"));
        std::fs::write(d.join("run.json"), "{}").unwrap();
        assert_eq!(raw_folder(&d), d, "an old layout with run.json at the top keeps it");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Arbor-mix's locked release (arbor-mix-fps.exe, 2026-12-05): its `play` takes the profile it
    /// was built with and drops `--set`, so the play log's switch line has no key file or frame log.
    #[test]
    fn a_play_log_tells_which_switches_the_port_dropped() {
        let want = vec!["VICTORY_KEYS_FILE".to_string(), "VICTORY_BENCH_CSV".to_string()];
        let locked = "# console=series-x build=release switches: VICTORY_DLSS=quality VICTORY_HOME=C:\\Users\\Alex\\b\\home VICTORY_LOCKED=Arbor-mix FPS VICTORY_READBACK_POOL=1\n";
        assert_eq!(switches_dropped(locked, &want), Some(want.clone()));
        let taken = "# console=series-x build=release switches: VICTORY_BENCH_CSV=C:\\Users\\Alex\\My Runs\\r1/frames.csv VICTORY_DLSS=quality VICTORY_KEYS_FILE=C:\\Users\\Alex\\My Runs\\r1/keys.txt\r\n";
        assert_eq!(switches_dropped(taken, &want), Some(vec![]));
        // not a switch line: nothing can be told
        assert_eq!(switches_dropped("2026-12-05T00:00:00Z  INFO victory: started", &want), None);
        assert_eq!(switches_dropped("", &want), None);
        // MiniVI (714cf5f play.rs prepare()) writes its version first: still a switch line
        let minivi = "# version=714cf5f console=series-x build=release switches: VICTORY_DLSS=1 VICTORY_KEYS_FILE=C:\\Users\\Alex\\r1/keys.txt VICTORY_MENU_CONSOLE=series-x\n";
        assert!(is_switch_line(minivi) && !is_switch_line("# version=714cf5f"));
        assert_eq!(switches_dropped(minivi, &want), Some(vec!["VICTORY_BENCH_CSV".to_string()]));
        let (console, sw) = parse_switch_line(minivi.trim_end());
        assert_eq!((console.as_deref(), sw.get("VICTORY_MENU_CONSOLE").map(String::as_str)), (Some("series-x"), Some("series-x")));
    }

    /// 1.0.15: a locked Arbor-mix build takes the key file through `victory_KEYS_FILE`; its switch
    /// line does not list it, its input module's line does (the plain Arbor-mix v1.0.1 run of
    /// 2026-12-05, play log lines 33-34, user folder renamed).
    #[test]
    fn a_play_log_tells_whether_the_key_file_was_taken() {
        let marker = "keys are read from a file as it grows";
        let log = "# console=series-x build=release switches: VICTORY_DLSS=quality VICTORY_LOCKED=Arbor-mix PortWatch\n\
            2026-12-05T08:15:36.928359Z  INFO victory_hle::modules::gameinput: GameInputCreate\n\
            2026-12-05T08:15:36.928625Z  INFO victory_hle::modules::gameinput::host: keys are read from a file as it grows (VICTORY_KEYS_FILE) file=C:\\Users\\Alex\\r1/keys.txt\n";
        assert!(key_file_taken(log, marker));
        // the switch line alone says nothing of it: not taken
        assert!(!key_file_taken(log.lines().next().unwrap(), marker));
        assert!(!key_file_taken("", marker));
        // coloured, as on stdout
        assert!(key_file_taken("\x1b[2m2026-12-05T08:15:36Z\x1b[0m \x1b[32m INFO\x1b[0m \x1b[2mvictory_hle::modules::gameinput::host\x1b[0m\x1b[2m:\x1b[0m keys are read from a file as it grows (VICTORY_KEYS_FILE)", marker));
        // no marker in the profile: never "taken" by accident
        assert!(!key_file_taken(log, ""));
    }

    #[test]
    fn a_still_names_its_shot_with_or_without_the_first_still_suffix() {
        assert_eq!(still_shot_id("stills/pier-0.jpg").as_deref(), Some("pier"));
        assert_eq!(still_shot_id("stills/pier.jpg").as_deref(), Some("pier"), "an older run's copy");
        assert_eq!(still_shot_id("stills/pier-10.jpg").as_deref(), Some("pier-10"));
        assert_eq!(still_shot_id("stills/contact.png"), None);
    }

    /// Defect 31 (Run 13, HITMAN-V7): stats lines every ~5 s and no `frame times:` lines gave the
    /// frame collector nothing (COLLECTOR_DROPPED layer_frame_log, frames n=0) while readiness read
    /// the same lines.
    #[test]
    fn stats_lines_feed_the_frame_collector_when_there_are_no_frame_times_lines() {
        let dir = std::env::temp_dir().join(format!("gtavi-bench-d31-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("play-log.log");
        let line = |ts: &str, fps: &str, ms: &str, making: u32| format!(
            "{ts}  INFO victory_gpu::host: {fps} fps, {ms} ms/frame (0.3 preparing: copies 0.1 ms 0.1 MB), 2400 draws/frame, dropped 0 without a host pipeline ({making} being made) and 0 indirect; heap buffers 0.0
");
        let log = [line("2026-12-04T04:20:00.000000Z", "14.5", "69.2", 0), line("2026-12-04T04:20:05.000000Z", "14.5", "69.2", 0),
                   line("2026-12-04T04:20:15.111000Z", "0.1", "10111.0", 17), line("2026-12-04T04:20:20.111000Z", "60.0", "16.7", 0)].concat();
        std::fs::write(&p, log).unwrap();
        let mut run = RunData::default();
        parse_play_log(&mut run, &p, None);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(run.host_lines.len(), 4);
        assert!(run.summary_from_stats);
        let l = run.summary_lines.as_deref().unwrap();
        assert_eq!(l.len(), 3);
        assert_eq!((l[0].frames, l[0].median_ms, l[0].over_50, l[0].over_100), (73, 69.2, 1, 0));
        assert_eq!((l[1].frames, l[1].longest_ms, l[1].over_100), (1, 10111.0, 1));
        assert!((l[1].span_s - 10.111).abs() < 1e-6);
        assert_eq!(l[2].frames, 300);
        let mut st = crate::stats::summary_stats(l);
        crate::stats::mark_averaged(&mut st);
        assert_eq!(st.method, crate::stats::AVERAGED_METHOD);
        assert_eq!(st.frames, 374);
        assert_eq!(st.max_ms, Some(10111.0));
        assert!(st.hitches.values().all(|h| h.bound == "estimate"));
    }

    /// Run 14 (ReVIctory): local 'HH:MM:SS.mmm' stamps and its own stats-line format, 116 lines in
    /// stdout.txt and none collected.
    #[test]
    fn revictory_stats_lines_feed_the_frame_collector() {
        let dir = std::env::temp_dir().join(format!("gtavi-bench-d31c-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("play-log.log");
        std::fs::write(&p, "05:38:15.956 INFO  [gpu] 2.7 fps | 363.9ms (prep 193.4ms, gpu 163.7ms, readback 28.6ms) | draws=6423 | pipe=0 making, 142 dropped, 2 indirect_dropped
05:38:21.295 INFO  [gpu] 1.7 fps | 584.2ms (prep 395.1ms, gpu 56.3ms, readback 26.4ms) | draws=6346 | pipe=0 making, 1695 dropped, 2 indirect_dropped
05:38:28.557 INFO  [gpu] 0.4 fps | 2758.0ms (prep 2705.7ms, gpu 44.2ms, readback 14.0ms) | draws=0
05:38:33.601 INFO  [gpu] 0.7 fps | 1434.4ms (prep 1305.7ms, gpu 120.7ms, readback 16.3ms) | draws=0
").unwrap();
        let local = framelogs::LocalClock { utc_offset_s: 3600.0, near_s: 1796358536.5349584 };
        let mut run = RunData::default();
        parse_play_log(&mut run, &p, Some(&local));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(run.host_lines.len(), 4, "{:?}", run.host_lines);
        assert!(run.summary_from_stats);
        let l = run.summary_lines.as_deref().unwrap();
        assert_eq!(l.len(), 3);
        assert!((l[0].span_s - 5.339).abs() < 1e-3, "{l:?}");
        assert_eq!((l[1].frames, l[1].longest_ms), (3, 2758.0));
        // the draws=0 lines are real (Run 14, flame-tree-crane): the port drew nothing
        assert_eq!(run.host_lines[2].draws, 0.0);
    }

    #[test]
    fn frame_times_lines_win_over_stats_lines() {
        let dir = std::env::temp_dir().join(format!("gtavi-bench-d31b-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("play-log.log");
        let mut log = String::new();
        for s in 0..3 {
            log += &format!("2026-12-04T04:20:0{s}.000000Z  INFO victory_gpu::host: 60.0 fps, 16.7 ms/frame (0.3 preparing), 2400 draws/frame, dropped 0 without a host pipeline (0 being made) and 0 indirect
");
            log += &format!("2026-12-04T04:20:0{s}.500000Z  INFO victory_gpu::host: frame times: 60 frames, median 16.6 ms, p95 17.0, p99 18.0, longest 20.0; 0 over 50 ms, 0 over 100 ms
");
        }
        std::fs::write(&p, log).unwrap();
        let mut run = RunData::default();
        parse_play_log(&mut run, &p, None);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!run.summary_from_stats);
        assert_eq!(run.summary_lines.as_deref().unwrap().len(), 2);
    }

    /// 1.0.19: a summary value that matches the pattern but does not parse ("1.2.3") left the
    /// report to a panic; the line is now left out and the others are read.
    #[test]
    fn a_frame_times_line_that_does_not_parse_is_left_out() {
        let dir = std::env::temp_dir().join(format!("gtavi-bench-badsum-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("play-log.log");
        let mut log = String::new();
        for (s, median) in [(0, "16.6"), (1, "1.2.3"), (2, "16.6"), (3, "16.6")] {
            log += &format!("2026-12-04T04:20:0{s}.500000Z  INFO victory_gpu::host: frame times: 60 frames, median {median} ms, p95 17.0, p99 18.0, longest 20.0; 0 over 50 ms, 0 over 100 ms\n");
        }
        log += "2026-12-04T04:20:04.500000Z  INFO victory_gpu::host: frame times: 99999999999999999999999 frames, median 16.6 ms, p95 17.0, p99 18.0, longest 20.0; 0 over 50 ms, 0 over 100 ms\n";
        std::fs::write(&p, log).unwrap();
        let mut run = RunData::default();
        parse_play_log(&mut run, &p, None);
        let _ = std::fs::remove_dir_all(&dir);
        let lines = run.summary_lines.as_deref().unwrap();
        // the first line only opens the first interval; 1.2.3 and the oversized count are left out
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines.iter().all(|l| (l.span_s - 1.0).abs() < 1e-6 && l.median_ms == 16.6), "{lines:?}");
    }

    /// 1.0.17: the ports' "shader translated" lines (a shader's first use in the process) are kept
    /// with their times; the cache's "translated and cached" line is the same shader and not counted.
    #[test]
    fn shader_first_uses_are_read_and_counted_per_measured_segment() {
        let dir = std::env::temp_dir().join(format!("gtavi-bench-firstuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("play-log.log");
        let t = |s: u32, what: &str| format!("2026-12-05T10:47:{s:02}.000000Z  INFO victory_gpu::pipeline: {what}\n");
        let log = [t(0, "shader translated stage=\"vertex\" hash=0123456789abcdef"),
                   t(1, "shader translated stage=\"pixel\" hash=fedcba9876543210"),
                   format!("2026-12-05T10:47:01.500000Z DEBUG victory_gpu::shader_cache: shader translated and cached hash=fedcba9876543210\n"),
                   t(12, "shader translated stage=\"compute\" hash=00000000000000aa")].concat();
        std::fs::write(&p, log).unwrap();
        let mut run = RunData::default();
        parse_play_log(&mut run, &p, None);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(run.shader_first_uses.len(), 3, "{:?}", run.shader_first_uses);
        let t0 = run.shader_first_uses[0];
        let w = |id: &str, measured: bool, a: f64, b: f64| crate::segcols::SegWindow { id: id.into(), shot: None, role: "measure".into(), measured, start: t0 + a, end: t0 + b };
        let windows = [w("warmup", false, 0.0, 10.0), w("kitchen", true, 10.0, 20.0), w("yard", true, 20.0, 30.0)];
        assert_eq!(crate::report::shaders_first_used_in(&run, t0 + 10.0, t0 + 20.0), Some(1));
        let ev = crate::report::measured_pass_shaders_event(&run, &windows).unwrap();
        assert_eq!((ev["total"].as_u64(), ev["in_run"].as_u64()), (Some(1), Some(3)));
        assert_eq!(ev["per_segment"], serde_json::json!([{"id": "kitchen", "count": 1}, {"id": "yard", "count": 0}]));
        assert_eq!(ev["warning"], "SHADERS_TRANSLATED_DURING_MEASUREMENT");
        // a port that prints no such line: nothing can be counted (not 0)
        let none = RunData::default();
        assert_eq!(crate::report::shaders_first_used_in(&none, 0.0, 1e12), None);
        assert!(crate::report::measured_pass_shaders_event(&none, &windows).is_none());
    }

    /// 1.0.19: a report's stills are read only from inside the run's raw folder.
    #[test]
    fn a_still_is_only_a_relative_path_inside_the_run_folder() {
        let raw = Path::new("C:\\Users\\Alex\\run\\data");
        assert_eq!(still_under(raw, "stills/kitchen-0.jpg"), Some(raw.join("stills").join("kitchen-0.jpg")));
        assert!(still_under(raw, "./stills/a.jpg").is_some());
        for bad in ["../secret.jpg", "stills/../../x.jpg", "stills\\..\\..\\x.jpg", "C:\\Users\\Alex\\Pictures\\x.jpg", "C:x.jpg", "/x.jpg", "\\x.jpg",
                    "\\\\server\\share\\x.jpg", "\\\\?\\C:\\x.jpg", "", "  "] {
            assert_eq!(still_under(raw, bad), None, "{bad}");
        }
    }

    /// 1.0.27: the evidence screenshot is a JPEG; an older run folder's PNG still opens and is
    /// linked (looked for after the JPEG; never converted or deleted).
    #[test]
    fn the_evidence_screenshot_is_found_as_jpg_then_as_an_older_png() {
        let root = std::env::temp_dir().join(format!("gtavi-bench-evidence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rec = |file: &str| json!({"evidence": {"file": file, "shot": "house-yard-wide", "width": 3840, "height": 2160}}).to_string();
        // an older run, after the run: data/ holds stills.json, the PNG is beside the HTML
        let old = root.join("old");
        std::fs::create_dir_all(old.join("data")).unwrap();
        std::fs::write(old.join("data").join("stills.json"), rec(EVIDENCE_PNG)).unwrap();
        std::fs::write(old.join(EVIDENCE_PNG), b"png").unwrap();
        let e = evidence_screenshot(&old.join("data")).unwrap();
        assert_eq!((e["file"].as_str(), e["present"].as_bool()), (Some(EVIDENCE_PNG), Some(true)));
        assert!(old.join(EVIDENCE_PNG).is_file(), "the old PNG stays as it is");
        assert!(!old.join(EVIDENCE_JPG).exists(), "nothing is converted");
        // a new run, during the run: the JPEG in the run folder
        let new = root.join("new");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("stills.json"), rec(EVIDENCE_JPG)).unwrap();
        std::fs::write(new.join(EVIDENCE_JPG), b"jpg").unwrap();
        let e = evidence_screenshot(&new).unwrap();
        assert_eq!((e["file"].as_str(), e["present"].as_bool()), (Some(EVIDENCE_JPG), Some(true)));
        // both present: the JPEG first
        std::fs::write(new.join(EVIDENCE_PNG), b"png").unwrap();
        assert_eq!(evidence_screenshot(&new).unwrap()["file"], EVIDENCE_JPG);
        // gone: the recorded name kept, present false
        let gone = root.join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::write(gone.join("stills.json"), rec(EVIDENCE_PNG)).unwrap();
        let e = evidence_screenshot(&gone).unwrap();
        assert_eq!((e["file"].as_str(), e["present"].as_bool()), (Some(EVIDENCE_PNG), Some(false)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
