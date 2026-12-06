// SPDX-License-Identifier: GPL-3.0-or-later
//! One file per run (docs/DESIGN.md, "One file per run"): at the end of a run every raw file
//! moves into `data/`, the tool writes `<base>.html` (self-contained, the report embedded),
//! `<base>.png` (the result image) at the top of the run folder, `frame-time-log.csv` (the
//! measured pass's presents in PresentMon's CSV format, when Bench's present capture or the user's
//! PresentMon measured) and `<base>-mosaic.jpg` when the stills mosaic is on; then `data/` is
//! deleted unless raw data is kept (`[output] keep_raw`, the launcher's checkbox, `--keep-raw`),
//! the run failed, no shot was measured, or the HTML did not read back. A video (its own checkbox) is
//! kept in `data/` either way.

use bench_core::{card, htmlreport, mosaic, runfolder, score};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

pub const DATA: &str = "data";
/// The port's own data folder (VICTORY_DATA_DIR = `<run>/data`), moved aside as this inside `data/`.
pub const LAYER_DATA: &str = "layer-data";
const THUMB_W: u32 = 240;

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub keep_raw: bool,
    pub stills_mosaic: bool,
    /// the run recorded a video (kept in data/ when raw data is not)
    pub video: bool,
    /// the run finished without a failure
    pub run_ok: bool,
    /// The report did not pass its schema check (report-problems.txt): the raw data is kept.
    pub report_problems: bool,
    pub failure: Option<String>,
    /// "GTAVI-Bench 0.3.0", for the image's footer
    pub tool: String,
    /// The port as the run knew it (`provenance.layer`: profile id, identity), so even a run with
    /// no report is named by its port (1.0.25: "GTAVI-Bench layer.html", "unknown port")
    pub layer: Option<Value>,
}

#[derive(Clone, Debug, Default)]
pub struct Finalized {
    pub html: Option<PathBuf>,
    pub image: Option<PathBuf>,
    pub mosaic: Option<PathBuf>,
    /// where the raw files are (data/, or the run folder when they could not be moved)
    pub raw_dir: PathBuf,
    /// data/report.json while it exists
    pub report: Option<PathBuf>,
    pub raw_kept: bool,
    pub raw_note: String,
    pub display: Option<score::Display>,
    pub problems: Vec<String>,
}

impl Finalized {
    /// What the launcher shows (dto::RunFiles).
    pub fn to_dto(&self) -> crate::dto::RunFiles {
        let p = |o: &Option<PathBuf>| o.as_ref().map(|p| p.to_string_lossy().into_owned());
        crate::dto::RunFiles { html_path: p(&self.html), image_path: p(&self.image), mosaic_path: p(&self.mosaic),
            raw_kept: self.raw_kept, raw_note: self.raw_note.clone(), display: self.display.clone(), problems: self.problems.clone() }
    }
}

fn done() -> &'static Mutex<HashMap<PathBuf, Finalized>> {
    static D: std::sync::OnceLock<Mutex<HashMap<PathBuf, Finalized>>> = std::sync::OnceLock::new();
    D.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The result of [`finalize`] for a run folder, when it ran in this process.
pub fn get(run_dir: &Path) -> Option<Finalized> {
    done().lock().unwrap_or_else(|e| e.into_inner()).get(run_dir).cloned()
}

fn is_ours(name: &str) -> bool {
    (name.starts_with("GTAVI-Bench ") && (name.ends_with(".html") || name.ends_with(".png") || name.ends_with("-mosaic.jpg")))
        || name == bench_core::pmlog::FILE
        // the evidence screenshot stays beside the HTML (kept when data/ goes): the JPEG, or an
        // older run's PNG (1.0.27; never converted or deleted)
        || bench_core::runfolder::EVIDENCE_FILES.contains(&name)
}

/// How long a rename refused with "access denied" (os error 5) or "in use" (os error 32) is tried
/// again: a process the port started can hold a file of the run folder a moment after the port
/// ended (1.0.16; run of 2026-12-05 11:46: stdout.txt, os error 32).
pub(crate) const RENAME_RETRY: Duration = Duration::from_secs(5);

/// `std::fs::rename`, tried again for up to `limit` while Windows says the file is held (os error
/// 5 or 32); any other error at once.
pub(crate) fn rename_retry(from: &Path, to: &Path, limit: Duration) -> std::io::Result<()> {
    let t0 = std::time::Instant::now();
    loop {
        match std::fs::rename(from, to) {
            Err(e) if matches!(e.raw_os_error(), Some(5) | Some(32)) && t0.elapsed() < limit => std::thread::sleep(Duration::from_millis(100)),
            r => return r,
        }
    }
}

/// Move every top-level entry of the run folder into data/ (the port's own `data` folder as
/// data/layer-data). All or nothing: on any failure what moved goes back. Returns the names moved.
fn move_raw(run_dir: &Path) -> Result<Vec<String>, String> {
    let data = run_dir.join(DATA);
    let mut moved: Vec<(PathBuf, PathBuf)> = vec![];
    let aside = run_dir.join(".layer-data-moving");
    let undo = |moved: &[(PathBuf, PathBuf)]| {
        for (from, to) in moved.iter().rev() {
            // the port's data folder goes back where the new, still empty data/ is (1.0.16: before,
            // the rename back failed on it and left `.layer-data-moving` behind)
            if *to == aside {
                let _ = std::fs::remove_file(data.join(".gtavi-bench-raw"));
                let _ = std::fs::remove_dir(&data);
            }
            let _ = rename_retry(to, from, RENAME_RETRY);
        }
    };
    // the port's data folder sits where data/ goes: move it aside first
    if data.is_dir() && !data.join("run.json").is_file() && !data.join(".gtavi-bench-raw").is_file() {
        rename_retry(&data, &aside, RENAME_RETRY).map_err(|e| format!("the port's data folder could not be moved aside: {e}"))?;
        moved.push((data.clone(), aside.clone()));
    }
    if let Err(e) = std::fs::create_dir_all(&data) {
        undo(&moved);
        return Err(format!("data/ could not be made: {e}"));
    }
    let _ = std::fs::write(data.join(".gtavi-bench-raw"), "the run's raw files (GTAVI-Bench); the one file of the run is the HTML beside this folder\n");
    let mut names = vec![];
    let entries: Vec<_> = match std::fs::read_dir(run_dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
        Err(e) => {
            undo(&moved);
            return Err(e.to_string());
        }
    };
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == DATA || is_ours(&name) {
            continue;
        }
        let target = if name == ".layer-data-moving" { LAYER_DATA.to_string() } else { name.clone() };
        let to = data.join(&target);
        if let Err(err) = rename_retry(&e.path(), &to, RENAME_RETRY) {
            undo(&moved);
            return Err(format!("{name} could not be moved into data/: {err}"));
        }
        moved.push((e.path(), to));
        names.push(target);
    }
    Ok(names)
}

/// Delete the moved raw files (only those), keeping the video when one was recorded, and always the
/// first start's files of a run whose port was started once more (1.0.24: data/attempt-1, the
/// evidence of its crash; never deleted).
fn delete_raw(data: &Path, names: &[String], keep_video: bool) -> Result<(), String> {
    let keep = |n: &str| (keep_video && (n == "video.mp4" || n == "video-markers.json")) || n == bench_core::relaunch::ATTEMPT_DIR;
    for n in names.iter().filter(|n| !keep(n)) {
        let p = data.join(n);
        let r = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        r.map_err(|e| format!("{n}: {e}"))?;
    }
    let _ = std::fs::remove_file(data.join(".gtavi-bench-raw"));
    let _ = std::fs::remove_dir(data); // only when empty
    Ok(())
}

/// The HTML's graph data from the raw folder (embedded, so the graphs survive the raw data).
pub fn graphs_of(raw: &Path, rep: &Value) -> Option<Value> {
    let run = runfolder::load(raw, false).ok()?;
    Some(bench_core::graphs::build(rep, &run))
}

/// A still's path under `raw` from the report's `recording.video.stills` (1.0.19: only a relative
/// path that stays inside `raw`, see [`runfolder::still_under`]; any other is left out, and the
/// report's notes say so).
fn still_path(raw: &Path, rel: &str) -> Option<PathBuf> {
    runfolder::still_under(raw, rel)
}

/// The result image of a report (backdrop: the run's own game still in `raw`, when there).
pub fn render_card(rep: &Value, raw: Option<&Path>, tool: &str) -> Result<Vec<u8>, String> {
    let backdrop = backdrop_of(rep, raw, None);
    let shots = shot_images(rep, raw, &[]);
    card::render(rep, backdrop.as_ref(), &shots, tool)
}

/// The backdrop: a hero shot's still in `raw`, else the sharpest valid outdoor still there, else
/// the still embedded in the run's HTML (`embedded`, JPEG); None: the dark design.
pub fn backdrop_of(rep: &Value, raw: Option<&Path>, embedded: Option<&[u8]>) -> Option<bench_core::canvas::Rgb> {
    raw.and_then(|r| bench_win::imageio::backdrop(rep, r))
        .or_else(|| embedded.and_then(|b| bench_win::imageio::decode_bytes(b).ok()))
}

/// The HTML's small JPEG thumbnail of every shot still under `raw`: (shot id, bytes).
pub fn thumbs_of(rep: &Value, raw: &Path) -> Vec<(String, Vec<u8>)> {
    rep.pointer("/recording/video/stills").and_then(Value::as_array).into_iter().flatten()
        .filter_map(Value::as_str)
        .filter_map(|rel| {
            let id = bench_core::runfolder::still_shot_id(rel)?;
            bench_win::imageio::thumbnail(&still_path(raw, rel)?, THUMB_W).ok().map(|b| (id, b))
        }).collect()
}

/// Each shot's still for the image's per-shot strip: from `raw` (stills/), else the HTML's
/// embedded thumbnails.
pub fn shot_images(rep: &Value, raw: Option<&Path>, embedded: &[(String, Vec<u8>)]) -> Vec<(String, bench_core::canvas::Rgb)> {
    let from_raw = raw.map(|r| bench_win::imageio::shot_stills(rep, r, STRIP_THUMB_W)).unwrap_or_default();
    if !from_raw.is_empty() {
        return from_raw;
    }
    embedded.iter().filter_map(|(id, b)| bench_win::imageio::decode_bytes(b).ok().map(|i| (id.clone(), i))).collect()
}

const STRIP_THUMB_W: u32 = 480;

/// The backdrop as embedded in the HTML (at most 1920 pixels wide).
const BACKDROP_W: u32 = 1920;

/// The stills mosaic of a report from the stills in `raw`; None when there is no still.
pub fn render_mosaic(rep: &Value, raw: &Path, out: &Path) -> Result<Option<PathBuf>, String> {
    let mut imgs = vec![];
    for (rel, label) in mosaic::tiles(rep) {
        let Some(p) = still_path(raw, &rel) else { continue };
        if let Ok(img) = bench_win::imageio::decode(&p) {
            imgs.push((label, img));
        }
    }
    match mosaic::render(&imgs) {
        None => Ok(None),
        Some(img) => {
            bench_win::imageio::write_jpeg_file(out, &img)?;
            Ok(Some(out.to_path_buf()))
        }
    }
}

/// Write `html` and check it reads back: the same report, the same image. 1.0.19: written to a
/// temporary file beside `path`, read back from there, and only then renamed over `path`, so a
/// failed write or check never touches the file already there (`report --from` rewrites a run's
/// HTML, after a normal run the only copy of its data). The temporary file is removed on failure.
fn write_checked(path: &Path, html: &str, rep: &Value, png: Option<&[u8]>) -> Result<(), String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "report.html".into());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let check = || -> Result<(), String> {
        std::fs::write(&tmp, html).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let back = std::fs::read_to_string(&tmp).map_err(|e| e.to_string())?;
        let r = htmlreport::extract_report(&back)?;
        if &r != rep {
            return Err("the report read back from the HTML differs from report.json".into());
        }
        if htmlreport::extract_assets(&back).card_png.as_deref() != png {
            return Err("the result image read back from the HTML differs".into());
        }
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let r = check();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// How many shots of the report were measured in full: frames recorded over a window, not cut short.
pub fn recorded_in_full(rep: &Value) -> usize {
    rep.get("shots").and_then(Value::as_array).into_iter().flatten().filter(|s| {
        let frames = s.pointer("/frame_time/frames").and_then(Value::as_f64).unwrap_or(0.0);
        let cut = s.get("partial").and_then(Value::as_bool) == Some(true)
            || s.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|x| x.as_str() == Some("PARTIAL")));
        frames > 0.0 && !cut
    }).count()
}

fn append_event(dir: &Path, rec: &Value) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("events.jsonl")) {
        let _ = writeln!(f, "{rec}");
    }
}

/// Finish a run folder (once per folder and process; later calls return the first result).
pub fn finalize(run_dir: &Path, opt: &Options) -> Finalized {
    let mut map = done().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = map.get(run_dir) {
        return f.clone();
    }
    let fin = finalize_inner(run_dir, opt);
    map.insert(run_dir.to_path_buf(), fin.clone());
    fin
}

fn finalize_inner(run_dir: &Path, opt: &Options) -> Finalized {
    let mut fin = Finalized::default();
    let (raw, mut names) = match move_raw(run_dir) {
        Ok(n) => (run_dir.join(DATA), Some(n)),
        Err(e) => {
            fin.problems.push(format!("raw files left in place: {e}"));
            (run_dir.to_path_buf(), None)
        }
    };
    fin.raw_dir = raw.clone();
    let rep_path = raw.join("report.json");
    let rep: Option<Value> = std::fs::read_to_string(&rep_path).ok().and_then(|t| serde_json::from_str(&t).ok()).filter(Value::is_object);
    let Some(mut rep) = rep else {
        // no report: a small HTML that says why; every raw file stays
        let id = run_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut stub = json!({"schema": "gtavi-bench/no-report", "run": {"run_id": id}, "notes": [opt.failure.clone().unwrap_or_else(|| "the run did not produce a report".into())],
            "validity": {"valid": false, "flags": []}});
        if let Some(l) = opt.layer.as_ref().filter(|l| l.is_object()) {
            stub["provenance"] = json!({"layer": l});
        }
        fin.raw_kept = true;
        fin.raw_note = format!("This run produced no report ({}). Every raw file is kept in {}.", opt.failure.as_deref().unwrap_or("reason not recorded"),
            if names.is_some() { "data/" } else { "the run folder" });
        let p = run_dir.join(format!("{}.html", htmlreport::file_base(&stub)));
        // what exists still gets drawn (the game process's memory up to the crash)
        let html = htmlreport::render(&stub, &htmlreport::Assets { raw_note: fin.raw_note.clone(), graphs: graphs_of(&raw, &stub), ..Default::default() });
        match std::fs::write(&p, html) {
            Ok(()) => fin.html = Some(p),
            Err(e) => fin.problems.push(format!("the HTML could not be written: {e}")),
        }
        return fin;
    };
    score::attach(&mut rep);
    note_unsafe_stills(&mut rep);
    push_note(&mut rep, &format!("result image fonts: {}", card::fonts_used().join(", ")));
    // the frame-time log in PresentMon's format beside the HTML (kept), the whole capture's in
    // data/ (goes with it); without a measured capture the record says why (docs/DESIGN.md)
    let (log, made) = bench_core::pmlog::write_logs(&raw, run_dir, &rep);
    if rep["recording"].is_object() {
        rep["recording"]["frame_time_log"] = log;
    }
    if let Some(n) = names.as_mut() {
        n.extend(made);
    }
    let base = htmlreport::file_base(&rep);

    // owner, 2026-12-04: "dont render an image when cancelling a test & not a single run was
    // recorded in full": no result image and no mosaic then
    let any_full = recorded_in_full(&rep) > 0;
    if !any_full {
        append_event(&raw, &json!({"event": "no-image", "why": "no image: nothing was recorded in full"}));
    }
    // the stills mosaic (on by default since 1.0.14; after the run, from the stills it already took)
    if opt.stills_mosaic && any_full {
        let out = run_dir.join(format!("{base}-mosaic.jpg"));
        match render_mosaic(&rep, &raw, &out) {
            Ok(Some(p)) => {
                fin.mosaic = Some(p);
                // shots without a still are left out of the grid: say which count, never fail
                let total = rep["shots"].as_array().map_or(0, |a| a.len());
                let made = mosaic::tiles(&rep).len();
                if made < total {
                    push_note(&mut rep, &format!("stills mosaic: {made} of {total} shots have a still; the others are not in it"));
                }
            }
            Ok(None) => push_note(&mut rep, "stills mosaic: not made, the run captured no stills"),
            Err(e) => push_note(&mut rep, &format!("stills mosaic: not written ({e})")),
        }
    }
    let _ = std::fs::write(&rep_path, serde_json::to_string_pretty(&rep).unwrap_or_default());

    // the result image beside the HTML, on the run's own game still
    let backdrop = backdrop_of(&rep, Some(&raw), None);
    let backdrop_jpg = backdrop.as_ref().and_then(|b| bench_win::imageio::scaled_jpeg(b, BACKDROP_W).ok());
    let strip = shot_images(&rep, Some(&raw), &[]);
    let png = if !any_full { None } else { match card::render(&rep, backdrop.as_ref(), &strip, &opt.tool) {
        Ok(png) => {
            let p = run_dir.join(format!("{base}.png"));
            match std::fs::write(&p, &png) {
                Ok(()) => fin.image = Some(p),
                Err(e) => fin.problems.push(format!("the result image could not be written: {e}")),
            }
            Some(png)
        }
        Err(e) => {
            fin.problems.push(format!("the result image could not be drawn: {e}"));
            None
        }
    } };
    let thumbs = thumbs_of(&rep, &raw);
    let graphs = graphs_of(&raw, &rep);

    // what happens to data/
    let valid = rep.pointer("/validity/valid").and_then(Value::as_bool) == Some(true);
    let keep_why = if names.is_none() {
        Some("the raw files could not be moved into data/, so they stay in the run folder".to_string())
    } else if opt.keep_raw {
        Some("\"Keep raw data\" is on".to_string())
    } else if !opt.run_ok {
        Some(format!("the run did not complete ({})", opt.failure.as_deref().unwrap_or("reason not recorded")))
    } else if bench_core::report::port_ended_block(&rep).is_some() {
        // 1.0.26: a completed run whose port ended by itself at the end: its crash log is kept
        Some("the port ended by itself at the end of the run (its log stays in data/stdout.txt)".to_string())
    } else if opt.report_problems {
        Some("the report did not pass its schema check (report-problems.txt)".to_string())
    } else if !valid || recorded_in_full(&rep) == 0 {
        // 1.0.19: no validity verdict in words a user reads; what is missing, and why it is kept
        Some(if recorded_in_full(&rep) == 0 {
            "no shot was measured in full (no frame times in a whole shot window), so the raw files are kept to look into".to_string()
        } else {
            "the report was written by an older Bench that tagged the run (its numbers still count)".to_string()
        })
    } else {
        None
    };
    let video_kept = opt.video && raw.join("video.mp4").is_file();
    let attempt_kept = raw.join(bench_core::relaunch::ATTEMPT_DIR).is_dir();
    let mut assets = htmlreport::Assets { card_png: png.clone(), thumbs, frames: None, raw_note: String::new(), backdrop_jpg, graphs };
    assets.raw_note = match &keep_why {
        Some(w) => format!("The raw data (frame logs, samplers, events, stills{}) is kept in data/ because {w}.", if video_kept { ", video" } else { "" }),
        None if video_kept => "The raw data was deleted after this file was written and read back; the video is kept in data/video.mp4.".into(),
        None => "The raw data was deleted after this file was written and read back (tick \"Keep raw data\" to keep it).".into(),
    };
    if attempt_kept && keep_why.is_none() {
        assets.raw_note.push_str(&format!(" The port's first start, which crashed before the game world, keeps its files in data/{}.",
                                          bench_core::relaunch::ATTEMPT_DIR));
    }
    let html_path = run_dir.join(format!("{base}.html"));
    match write_checked(&html_path, &htmlreport::render(&rep, &assets), &rep, png.as_deref()) {
        Ok(()) => {
            fin.html = Some(html_path.clone());
            match (&keep_why, &names) {
                (None, Some(n)) => match delete_raw(&raw, n, video_kept) {
                    Ok(()) => fin.raw_kept = video_kept || attempt_kept,
                    Err(e) => {
                        fin.raw_kept = true;
                        fin.problems.push(format!("raw data not fully deleted: {e}"));
                    }
                },
                _ => fin.raw_kept = true,
            }
        }
        Err(e) => {
            fin.problems.push(format!("the HTML did not read back, raw data kept: {e}"));
            fin.raw_kept = true;
            assets.raw_note = format!("The raw data is kept in data/ because this file did not read back when it was written ({e}).");
            if std::fs::write(&html_path, htmlreport::render(&rep, &assets)).is_ok() {
                fin.html = Some(html_path.clone());
            }
        }
    }
    fin.raw_note = assets.raw_note.clone();
    fin.report = rep_path.is_file().then_some(rep_path);
    fin.display = Some(score::display(&rep));
    fin
}

/// 1.0.19: the report's listed stills that are not a path inside the run folder (`..`, a root, a
/// drive): left out of the image, the HTML and the mosaic, and named in the report's notes once.
fn note_unsafe_stills(rep: &mut Value) {
    let bad: Vec<String> = rep.pointer("/recording/video/stills").and_then(Value::as_array).into_iter().flatten()
        .filter_map(Value::as_str).filter(|s| runfolder::still_under(Path::new("."), s).is_none()).map(String::from).collect();
    if bad.is_empty() {
        return;
    }
    let note = format!("stills left out (not a path inside the run folder): {}", bad.join(", "));
    if !rep["notes"].as_array().is_some_and(|a| a.iter().any(|n| n.as_str() == Some(note.as_str()))) {
        push_note(rep, &note);
    }
}

fn push_note(rep: &mut Value, note: &str) {
    if !rep["notes"].is_array() {
        rep["notes"] = json!([]);
    }
    if let Some(a) = rep["notes"].as_array_mut() {
        a.push(json!(note));
    }
}

/// A report from a run folder (data/report.json or report.json), a report.json, or a run's HTML.
pub fn read_any(path: &Path) -> Result<(Value, Option<PathBuf>), String> {
    if path.is_dir() {
        for p in [path.join(DATA).join("report.json"), path.join("report.json")] {
            if p.is_file() {
                return read_any(&p);
            }
        }
        // the HTML of the run
        let html = std::fs::read_dir(path).map_err(|e| e.to_string())?.filter_map(|e| e.ok()).map(|e| e.path())
            .find(|p| p.file_name().map(|n| { let n = n.to_string_lossy(); n.starts_with("GTAVI-Bench ") && n.ends_with(".html") }).unwrap_or(false));
        return match html {
            Some(h) => read_any(&h),
            None => Err(format!("{}: no report.json, data/report.json or run HTML", path.display())),
        };
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let is_html = path.extension().map(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm")).unwrap_or(false)
        || text.trim_start().starts_with("<!DOCTYPE html");
    let v = if is_html { htmlreport::extract_report(&text)? } else { serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))? };
    let raw = path.parent().map(|p| if p.join(DATA).is_dir() { p.join(DATA) } else { p.to_path_buf() });
    Ok((v, raw))
}

/// The result image (PNG bytes) of a run's HTML or PNG: the embedded image, else drawn again.
pub fn image_of(path: &Path, tool: &str) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Ok(bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    if let Some(png) = htmlreport::extract_assets(&text).card_png {
        return Ok(png);
    }
    let (rep, raw) = read_any(path)?;
    if recorded_in_full(&rep) == 0 {
        return Err("no image: nothing was recorded in full".into());
    }
    render_card(&rep, raw.as_deref(), tool)
}

/// `report --from <file.html>`: read the run back from its HTML, score it again, and write the
/// HTML and the result image again (beside it, same base name). Returns (html, png).
pub fn regenerate(html_path: &Path, tool: &str) -> Result<(PathBuf, PathBuf, Value), String> {
    let text = std::fs::read_to_string(html_path).map_err(|e| format!("{}: {e}", html_path.display()))?;
    let mut rep = htmlreport::extract_report(&text)?;
    let mut assets = htmlreport::extract_assets(&text);
    score::attach(&mut rep);
    note_unsafe_stills(&mut rep);
    let dir = html_path.parent().unwrap_or(Path::new("."));
    let raw = dir.join(DATA);
    // the stills in data/ when kept, else the backdrop embedded in the HTML
    let backdrop = backdrop_of(&rep, raw.is_dir().then_some(raw.as_path()), assets.backdrop_jpg.as_deref());
    if assets.backdrop_jpg.is_none() {
        assets.backdrop_jpg = backdrop.as_ref().and_then(|b| bench_win::imageio::scaled_jpeg(b, BACKDROP_W).ok());
    }
    let strip = shot_images(&rep, raw.is_dir().then_some(raw.as_path()), &assets.thumbs);
    // the graphs: the embedded data, else from the raw data when it was kept
    if assets.graphs.is_none() && raw.is_dir() {
        assets.graphs = graphs_of(&raw, &rep);
    }
    let png = card::render(&rep, backdrop.as_ref(), &strip, tool)?;
    let stem = html_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| htmlreport::file_base(&rep));
    let png_path = dir.join(format!("{stem}.png"));
    std::fs::write(&png_path, &png).map_err(|e| format!("{}: {e}", png_path.display()))?;
    assets.card_png = Some(png.clone());
    write_checked(html_path, &htmlreport::render(&rep, &assets), &rep, Some(&png))?;
    Ok((html_path.to_path_buf(), png_path, rep))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gtavi-bench-resultfile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn report(valid: bool) -> Value {
        json!({"schema": "gtavi-bench/report/1.6.0", "run": {"run_id": "20261204-044214-standard-series-x-default", "started_utc": "2026-12-04T03:42:49.404Z"},
            "provenance": {"layer": {"name": "victory", "exe_sha256": "2899fece2b797dfb"}},
            "shots": [{"id": "a", "title": "Shot A", "area": "outdoor", "category": "outdoor-static", "valid": true, "flags": [],
                       "frame_time": {"frames": 600, "duration_s": 20.0, "mean_fps": 30.0, "median_ms": 33.0, "p95_ms": 40.0, "p99_ms": 45.0, "low_1pct_fps": 20.0,
                                      "stutter": {"count": 1}, "hitches": {"ge_100ms": {"count": 0}, "ge_250ms": {"count": 0}}}}],
            "recording": {"video": {"stills": ["stills/a.jpg"]}},
            "validity": {"valid": valid, "flags": []}, "notes": []})
    }

    /// A fake finished run folder: raw files, a still, the port's own data folder, a video.
    fn run_folder(name: &str, valid: bool) -> PathBuf {
        let d = tmp(name).join("20261204-044214-standard-series-x-default");
        std::fs::create_dir_all(d.join("stills")).unwrap();
        std::fs::create_dir_all(d.join("data").join("saves")).unwrap();
        std::fs::write(d.join("data").join("saves").join("slot.sav"), b"save").unwrap();
        std::fs::write(d.join("report.json"), serde_json::to_string(&report(valid)).unwrap()).unwrap();
        std::fs::write(d.join("run.json"), "{}").unwrap();
        std::fs::write(d.join("frames.csv"), "frame_ms\n33\n").unwrap();
        std::fs::write(d.join("video.mp4"), b"not really a video").unwrap();
        let img = bench_core::canvas::Rgb { w: 64, h: 36, px: vec![90; 64 * 36 * 3] };
        bench_win::imageio::write_jpeg_file(&d.join("stills").join("a.jpg"), &img).unwrap();
        d
    }

    /// A file held open without sharing delete (as the port's still-running children held
    /// stdout.txt, os error 32) for `hold`: the move waits for it (1.0.16).
    fn hold(p: &Path, hold: Duration) -> std::thread::JoinHandle<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new().read(true).share_mode(1 /* FILE_SHARE_READ only */).open(p).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(hold);
            drop(f);
        })
    }

    #[test]
    fn a_file_held_a_moment_after_the_port_is_moved_once_let_go() {
        let d = run_folder("held-briefly", true);
        let h = hold(&d.join("run.json"), Duration::from_millis(1200));
        let names = move_raw(&d).expect("moved after the retries");
        h.join().unwrap();
        assert!(names.contains(&"run.json".to_string()) && names.contains(&LAYER_DATA.to_string()), "{names:?}");
        assert!(d.join("data").join(LAYER_DATA).join("saves").join("slot.sav").is_file());
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    /// Held past the retries: everything goes back as it was, the port's data folder included
    /// (1.0.16: before, `.layer-data-moving` was left behind and the run folder half moved).
    #[test]
    fn a_file_held_past_the_retries_leaves_the_folder_as_it_was() {
        let d = run_folder("held-long", true);
        let h = hold(&d.join("run.json"), RENAME_RETRY + Duration::from_secs(3));
        let e = move_raw(&d).expect_err("still held");
        assert!(e.contains("run.json could not be moved into data/"), "{e}");
        assert!(!d.join(".layer-data-moving").exists(), "the port's data folder went back");
        assert!(d.join("data").join("saves").join("slot.sav").is_file());
        assert!(!d.join("data").join(".gtavi-bench-raw").exists());
        assert!(d.join("frames.csv").is_file() && d.join("report.json").is_file());
        h.join().unwrap();
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    fn opts(keep: bool, video: bool, mosaic: bool) -> Options {
        Options { keep_raw: keep, stills_mosaic: mosaic, video, run_ok: true, report_problems: false, failure: None, tool: "GTAVI-Bench test".into(), layer: None }
    }

    fn top(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// 1.0.19: `report --from` rewrote the run's HTML in place; a failed write or read-back never
    /// touches the file already there now, and leaves no temporary file.
    #[test]
    fn a_failed_rewrite_leaves_the_html_as_it_was() {
        let d = tmp("atomic");
        let p = d.join("GTAVI-Bench victory.html");
        let mut rep = report(true);
        score::attach(&mut rep);
        let first = htmlreport::render(&rep, &htmlreport::Assets::default());
        std::fs::write(&p, &first).unwrap();
        // a check that fails (another report than the one embedded): the original stays
        let other = report(false);
        assert!(write_checked(&p, &htmlreport::render(&rep, &htmlreport::Assets::default()), &other, None).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), first);
        assert_eq!(top(&d), vec!["GTAVI-Bench victory.html".to_string()], "no temporary file left");
        // a good one replaces it
        let mut rep2 = rep.clone();
        rep2["notes"] = json!(["rewritten"]);
        score::attach(&mut rep2);
        let second = htmlreport::render(&rep2, &htmlreport::Assets::default());
        write_checked(&p, &second, &rep2, None).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), second);
        assert_eq!(top(&d).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 1.0.19: a report's stills outside its run folder (`..`, a drive, a root) are never read: not
    /// in the thumbnails, the strip or the mosaic; the notes name them.
    #[test]
    fn stills_outside_the_run_folder_are_left_out_with_a_note() {
        let d = run_folder("unsafestills", true);
        let outside = d.parent().unwrap().join("secret.jpg");
        std::fs::copy(d.join("stills").join("a.jpg"), &outside).unwrap();
        let mut rep = report(true);
        rep["recording"]["video"]["stills"] = json!(["../secret.jpg", outside.to_string_lossy(), "stills/a.jpg"]);
        let thumbs = thumbs_of(&rep, &d);
        assert_eq!(thumbs.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), vec!["a"], "only the still inside the folder");
        assert_eq!(bench_win::imageio::shot_stills(&rep, &d, 64).len(), 1);
        note_unsafe_stills(&mut rep);
        note_unsafe_stills(&mut rep);
        let notes: Vec<&str> = rep["notes"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|n| n.starts_with("stills left out")).collect();
        assert_eq!(notes.len(), 1, "named once: {notes:?}");
        assert!(notes[0].contains("../secret.jpg") && !notes[0].contains("stills/a.jpg"), "{}", notes[0]);
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn keep_raw_moves_everything_into_data() {
        let d = run_folder("keep", true);
        let f = finalize(&d, &opts(true, true, true));
        assert!(f.problems.is_empty(), "{:?}", f.problems);
        let base = "GTAVI-Bench victory";
        assert_eq!(top(&d), vec![format!("{base}-mosaic.jpg"), format!("{base}.html"), format!("{base}.png"), "data".to_string()]);
        for n in ["report.json", "run.json", "frames.csv", "video.mp4", "stills", "layer-data"] {
            assert!(d.join("data").join(n).exists(), "{n}");
        }
        assert!(d.join("data").join("layer-data").join("saves").join("slot.sav").is_file());
        assert!(f.raw_kept);
        let html = std::fs::read_to_string(f.html.as_ref().unwrap()).unwrap();
        let rep = htmlreport::extract_report(&html).unwrap();
        assert_eq!(rep["score"]["version"], score::VERSION);
        let a = htmlreport::extract_assets(&html);
        assert_eq!(a.thumbs.len(), 1);
        assert_eq!(a.card_png.as_deref(), Some(&std::fs::read(f.image.unwrap()).unwrap()[..]));
        assert!(a.raw_note.contains("Keep raw data"));
        // once per folder
        assert_eq!(finalize(&d, &opts(false, false, false)).html, f.html);
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn the_frame_time_log_stays_beside_the_html_when_data_goes() {
        let d = run_folder("pmlog", true);
        let t0 = 1_796_000_000.0;
        let mut rep = report(true);
        rep["segments"] = json!([{"id": "a", "measured": true, "start_s": 1.0, "end_s": 3.0}]);
        std::fs::write(d.join("report.json"), serde_json::to_string(&rep).unwrap()).unwrap();
        std::fs::write(d.join("run.json"), json!({"process": {"name": "victory.exe", "pid": 77},
            "external_tools": {"present_etw": {"status": "measured"}}}).to_string()).unwrap();
        std::fs::write(d.join("markers.jsonl"), format!("{}\n", json!({"event": "t0", "t": t0}))).unwrap();
        let mut csv = format!("{}\n", bench_core::presents::PRESENTS_HEADER);
        for i in 0..500 {
            csv += &format!("{:.6},0.100,0.200,{},{},Composed: Flip,token-confirmed,DXGI,0x1234,0,0x0,7,\n", t0 + i as f64 * 0.01,
                if i % 5 == 4 { "" } else { "12.000" }, if i % 5 == 4 { "discarded" } else { "displayed" });
        }
        std::fs::write(d.join("presents.csv"), csv).unwrap();
        let f = finalize(&d, &opts(false, false, false));
        assert!(f.problems.is_empty(), "{:?}", f.problems);
        assert!(!f.raw_kept && !d.join("data").exists(), "raw data deleted, the whole capture's log with it");
        assert_eq!(top(&d), vec!["GTAVI-Bench victory.html".to_string(), "GTAVI-Bench victory.png".to_string(), bench_core::pmlog::FILE.to_string()]);
        let log = std::fs::read_to_string(d.join(bench_core::pmlog::FILE)).unwrap();
        assert!(log.starts_with(&format!("\u{feff}{}\r\n", bench_core::pmlog::HEADER)));
        assert_eq!(log.lines().count(), 1 + 200, "the measured pass: 2 s at 100 presents a second");
        let html = std::fs::read_to_string(f.html.as_ref().unwrap()).unwrap();
        assert!(html.contains("<a href=\"frame-time-log.csv\">frame-time-log.csv</a>"));
        let back = htmlreport::extract_report(&html).unwrap();
        assert_eq!(back["recording"]["frame_time_log"]["presents"], 200);
        assert_eq!(back["recording"]["frame_time_log"]["dropped"], 40);
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    /// 1.0.27: the evidence screenshot (a JPEG now, a PNG in older runs) stays beside the HTML
    /// when data/ goes; an older PNG is neither moved, converted nor deleted.
    #[test]
    fn the_evidence_screenshot_stays_beside_the_html_jpg_or_older_png() {
        let d = run_folder("evidence", true);
        std::fs::write(d.join("evidence-screenshot.jpg"), b"\xFF\xD8\xFF jpeg").unwrap();
        std::fs::write(d.join("evidence-screenshot.png"), b"\x89PNG older run").unwrap();
        let f = finalize(&d, &opts(false, false, false));
        assert!(f.problems.is_empty(), "{:?}", f.problems);
        let files = top(&d);
        assert!(files.contains(&"evidence-screenshot.jpg".to_string()) && files.contains(&"evidence-screenshot.png".to_string()), "{files:?}");
        assert_eq!(std::fs::read(d.join("evidence-screenshot.png")).unwrap(), b"\x89PNG older run");
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn cancelled_run_with_no_full_shot_gets_no_image_and_one_full_shot_does() {
        let d = run_folder("noimg", true);
        let mut rep = report(true);
        rep["shots"][0]["frame_time"]["frames"] = json!(0);
        std::fs::write(d.join("report.json"), serde_json::to_string(&rep).unwrap()).unwrap();
        let mut o = opts(true, false, true);
        o.run_ok = false;
        o.failure = Some("cancelled".into());
        let f = finalize(&d, &o);
        assert!(f.image.is_none() && f.mosaic.is_none(), "no picture");
        assert!(f.html.is_some());
        assert!(!top(&d).iter().any(|n| n.ends_with(".png") || n.ends_with(".jpg")), "{:?}", top(&d));
        let ev = std::fs::read_to_string(d.join("data").join("events.jsonl")).unwrap();
        assert!(ev.contains("no image: nothing was recorded in full"));
        assert!(image_of(&f.html.unwrap(), "t").is_err(), "no image drawn later either");
        let _ = std::fs::remove_dir_all(d.parent().unwrap());

        let d = run_folder("oneimg", true);
        let f = finalize(&d, &opts(true, false, false));
        assert!(f.image.is_some());
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn without_keep_raw_data_goes_but_the_video_stays() {
        let d = run_folder("nokeep", true);
        let f = finalize(&d, &opts(false, true, false));
        assert!(f.problems.is_empty(), "{:?}", f.problems);
        assert_eq!(top(&d.join("data")), vec!["video.mp4".to_string()]);
        assert!(f.raw_kept);
        // re-read from the HTML alone
        let html = f.html.unwrap();
        let (rep, _) = read_any(&html).unwrap();
        assert_eq!(rep["run"]["run_id"], "20261204-044214-standard-series-x-default");
        let _ = std::fs::remove_dir_all(d.parent().unwrap());

        let d = run_folder("novideo", true);
        // a run folder the graphs can read: the run's schema and the game process's memory samples
        std::fs::remove_file(d.join("frames.csv")).unwrap(); // no clock for it: a fixture, not a log
        std::fs::write(d.join("run.json"), format!("{{\"schema\": \"{}\"}}", runfolder::NATIVE_SCHEMA)).unwrap();
        std::fs::write(d.join("procmem.csv"), "epoch,working_set,private_working_set,private_bytes\n1000.0,1073741824,536870912,2147483648\n1001.0,1073741824,536870912,2147483648\n").unwrap();
        let f = finalize(&d, &opts(false, false, false));
        assert!(!d.join("data").exists(), "{:?}", top(&d));
        assert!(!f.raw_kept);
        assert_eq!(top(&d).len(), 2, "html + png: {:?}", top(&d));
        // the graphs' data was embedded before the raw data went, and reads back
        let html = std::fs::read_to_string(f.html.unwrap()).unwrap();
        assert!(html.contains("id=graph-frames") && html.contains("id=graph-memory"));
        let g = htmlreport::extract_assets(&html).graphs.expect("graph data embedded");
        assert_eq!(g["schema"], bench_core::graphs::SCHEMA);
        assert!(g["memory"]["process"].is_array(), "the memory samples survive the raw data: {g}");
        assert!(html.contains("Game process: private commit") && html.contains("video memory was not sampled in this run"));
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    /// 1.0.24: the first start of a run whose port was started once more keeps its files
    /// (data/attempt-1, the crash's evidence) when the rest of data/ goes.
    #[test]
    fn the_first_starts_files_stay_when_data_goes() {
        let d = run_folder("attempt", true);
        std::fs::create_dir_all(d.join(bench_core::relaunch::ATTEMPT_DIR)).unwrap();
        std::fs::write(d.join(bench_core::relaunch::ATTEMPT_DIR).join("stdout.txt"), "unhandled exception 0xc0000005").unwrap();
        let f = finalize(&d, &opts(false, false, false));
        assert!(f.problems.is_empty(), "{:?}", f.problems);
        assert!(!d.join(DATA).join("frames.csv").exists() && !d.join(DATA).join("run.json").exists(), "the rest of the raw data went");
        assert!(d.join(DATA).join(bench_core::relaunch::ATTEMPT_DIR).join("stdout.txt").is_file(), "the first start's log stays");
        assert!(f.raw_kept && f.raw_note.contains("data/attempt-1"), "{}", f.raw_note);
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn invalid_or_failed_runs_keep_their_data() {
        let d = run_folder("invalid", false);
        let f = finalize(&d, &opts(false, false, false));
        assert!(d.join("data").join("frames.csv").is_file());
        assert!(f.raw_note.contains("older Bench") && !f.raw_note.contains("not valid"), "{}", f.raw_note);
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
        let d = run_folder("failed", true);
        let mut o = opts(false, false, false);
        o.run_ok = false;
        o.failure = Some("the game closed early".into());
        let f = finalize(&d, &o);
        assert!(d.join("data").join("frames.csv").is_file());
        assert!(f.raw_note.contains("the game closed early"));
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn no_still_means_no_mosaic_and_a_note() {
        let d = run_folder("nostill", true);
        std::fs::remove_dir_all(d.join("stills")).unwrap();
        let f = finalize(&d, &opts(true, false, true));
        assert!(f.mosaic.is_none());
        let rep: Value = serde_json::from_str(&std::fs::read_to_string(d.join("data").join("report.json")).unwrap()).unwrap();
        assert!(rep["notes"].to_string().contains("no stills"), "{}", rep["notes"]);
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn regenerate_from_the_html_alone() {
        let d = run_folder("regen", true);
        let f = finalize(&d, &opts(false, false, false));
        let html = f.html.unwrap();
        std::fs::remove_file(f.image.as_ref().unwrap()).unwrap();
        let (h, p, rep) = regenerate(&html, "GTAVI-Bench test").unwrap();
        assert_eq!(h, html);
        assert!(p.is_file());
        assert_eq!(rep["score"]["version"], score::VERSION);
        assert_eq!(image_of(&html, "x").unwrap(), std::fs::read(&p).unwrap());
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn no_report_keeps_everything_and_says_why() {
        let d = run_folder("noreport", true);
        std::fs::remove_file(d.join("report.json")).unwrap();
        let mut o = opts(false, false, false);
        o.run_ok = false;
        o.failure = Some("the path did not start".into());
        let f = finalize(&d, &o);
        assert!(d.join("data").join("frames.csv").is_file());
        let html = std::fs::read_to_string(f.html.unwrap()).unwrap();
        assert!(html.contains("the path did not start"));
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }
}
