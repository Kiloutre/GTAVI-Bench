// SPDX-License-Identifier: GPL-3.0-or-later
//! The run's score (`score/1`, docs/DESIGN.md, "Score"): a playable percentage and points for
//! frame rate, smoothness, loading, streaming and memory, computed from a report alone, so anyone
//! can reproduce it from report.json.
//!
//! Every part is 1000 x the geometric mean of its measured components' ratios, where a ratio is
//! 1.0 at the component's anchor (the reference experience: a console-like 30 fps). Two forms:
//! - `ratio`: x / ref (higher is better) or ref / x (lower is better, x floored at ref / 20);
//!   unbounded, so better hardware always earns more;
//! - `harmonic`: 2 ref / (x + ref) for counts and excesses whose best value is 0: 2.0 at a
//!   perfect 0, 1.0 at the anchor, towards 0 as x grows.
//!
//! The total is sum(w x points) / sum(w) over the parts that were scored: with every part scored
//! the weights sum to 1 and it is the plain weighted sum. A missing input is "not scored" with
//! its reason, never 0 points; a part left out makes the total "partial". An invalid run makes it
//! "provisional". Invalid is only a tag (owner, 2026-12-05): every measured shot counts in every
//! part, valid or not; the tag and its reasons are shown next to the numbers.

use serde_json::{json, Value};

pub const VERSION: &str = "score/1";
/// 100 % playable.
pub const PLAYABLE_FPS: f64 = 30.0;

/// Shot flags that say the picture is not the scene the shot means: such a shot's picture is not
/// chosen for the card. Since 1.0.10 it still counts in every part of the score (Invalid is only
/// a tag, owner 2026-12-05).
pub const EXCLUDE_FLAGS: [&str; 3] = ["CAMERA_OVERRIDDEN", "FOCUS_UNAVAILABLE", "IMAGE_SOFTENED"];
/// Shot flags that say the world had not streamed in (counted by the streaming part).
pub const STREAM_FLAGS: [&str; 2] = ["STREAM_NOT_SETTLED", "STREAMING_NOT_READY"];
pub const STREAMING_CATEGORY: &str = "streaming";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Form {
    Higher,
    Lower,
    Harmonic,
}

impl Form {
    fn name(self) -> &'static str {
        match self {
            Form::Higher => "ratio: x / ref",
            Form::Lower => "ratio: ref / x (x at least ref / 20)",
            Form::Harmonic => "harmonic: 2 ref / (x + ref)",
        }
    }
    fn ratio(self, x: f64, r: f64) -> f64 {
        match self {
            Form::Higher => x / r,
            Form::Lower => r / x.max(r / 20.0),
            Form::Harmonic => 2.0 * r / (x.max(0.0) + r),
        }
    }
}

/// One part's definition: id, label, weight; in display order (loading and streaming last).
pub const PARTS: [(&str, &str, f64); 5] = [
    ("frame_rate", "Frame rate", 0.40),
    ("smoothness", "Smoothness (frame-time consistency)", 0.25),
    ("memory", "Memory", 0.10),
    ("loading", "Loading", 0.10),
    ("streaming", "Streaming", 0.15),
];

fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}
fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}
fn r4(x: f64) -> f64 {
    (x * 10000.0).round() / 10000.0
}

fn f(v: &Value, ptr: &str) -> Option<f64> {
    v.pointer(ptr).and_then(Value::as_f64).filter(|x| x.is_finite())
}

fn s<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr).and_then(Value::as_str)
}

/// A shot's flag codes (strings or `{code}` objects).
pub fn flag_codes(shot: &Value) -> Vec<String> {
    shot.get("flags").and_then(Value::as_array).into_iter().flatten()
        .filter_map(|f| f.as_str().map(String::from).or_else(|| f.get("code").and_then(Value::as_str).map(String::from)))
        .collect()
}

struct Comp {
    id: &'static str,
    label: &'static str,
    unit: &'static str,
    reference: f64,
    form: Form,
    input: Result<f64, String>,
    detail: Option<String>,
}

impl Comp {
    fn new(id: &'static str, label: &'static str, unit: &'static str, reference: f64, form: Form, input: Result<f64, String>) -> Comp {
        Comp { id, label, unit, reference, form, input, detail: None }
    }
    fn with(mut self, d: impl Into<String>) -> Comp {
        self.detail = Some(d.into());
        self
    }
    fn json(&self) -> Value {
        let mut o = json!({"id": self.id, "label": self.label, "unit": self.unit, "ref": self.reference, "form": self.form.name()});
        match &self.input {
            Ok(x) => {
                o["status"] = json!("scored");
                o["input"] = json!(r4(*x));
                o["ratio"] = json!(r4(self.form.ratio(*x, self.reference)));
            }
            Err(why) => {
                o["status"] = json!("not_scored");
                o["input"] = Value::Null;
                o["reason"] = json!(why);
            }
        }
        if let Some(d) = &self.detail {
            o["detail"] = json!(d);
        }
        o
    }
}

/// One part from its components: 1000 x the geometric mean of the scored ratios.
fn part(id: &str, label: &str, weight: f64, comps: &[Comp], none_reason: &str, notes: Vec<String>) -> Value {
    let rs: Vec<f64> = comps.iter().filter_map(|c| c.input.as_ref().ok().map(|x| c.form.ratio(*x, c.reference))).collect();
    let mut o = json!({"id": id, "label": label, "weight": weight, "components": comps.iter().map(Comp::json).collect::<Vec<_>>(), "notes": notes});
    if rs.is_empty() {
        o["status"] = json!("not_scored");
        o["points"] = Value::Null;
        o["reason"] = json!(none_reason);
    } else {
        let g = (rs.iter().map(|r| r.max(1e-9).ln()).sum::<f64>() / rs.len() as f64).exp();
        o["status"] = json!(if rs.len() == comps.len() { "scored" } else { "scored_partly" });
        o["points"] = json!(r1(1000.0 * g));
    }
    o
}

/// The shots the score uses, and those it leaves out (with why).
struct ShotSets<'a> {
    /// with frames (valid or not): steady-state (not the streaming category)
    steady: Vec<&'a Value>,
    /// with frames (valid or not), in the streaming category
    streaming: Vec<&'a Value>,
    /// every shot: for the streaming flags and settle times
    usable: Vec<&'a Value>,
    left_out: Vec<Value>,
}

fn shot_sets(rep: &Value) -> ShotSets<'_> {
    let mut out = ShotSets { steady: vec![], streaming: vec![], usable: vec![], left_out: vec![] };
    for sh in rep.get("shots").and_then(Value::as_array).into_iter().flatten() {
        let id = sh.get("id").and_then(Value::as_str).unwrap_or("?");
        // an Invalid shot is only tagged (owner, 2026-12-05: "invalid tag should just be a tag it
        // shouldnt fuck with any othe score and measured avg fps & percentage"): a measured shot
        // counts in every part whatever its validity or flags (camera moved, focus, softened
        // image: shown as tags with their reasons); only a shot without frames stays out
        out.usable.push(sh);
        let frames = f(sh, "/frame_time/frames").unwrap_or(0.0);
        let dur = f(sh, "/frame_time/duration_s").unwrap_or(0.0);
        if frames <= 0.0 || dur <= 0.0 {
            out.left_out.push(json!({"id": id, "reason": "no frame-time measurement"}));
            continue;
        }
        if sh.get("category").and_then(Value::as_str) == Some(STREAMING_CATEGORY) {
            out.streaming.push(sh);
        } else {
            out.steady.push(sh);
        }
    }
    out
}

/// Duration-weighted mean over the shots that have the value.
fn weighted(shots: &[&Value], g: impl Fn(&Value) -> Option<f64>) -> Option<f64> {
    let (mut sw, mut sx) = (0.0, 0.0);
    for sh in shots {
        if let (Some(x), Some(d)) = (g(sh), f(sh, "/frame_time/duration_s")) {
            sw += d;
            sx += d * x;
        }
    }
    (sw > 0.0).then(|| sx / sw)
}

/// Events per minute over the shots that have the count.
fn per_min(shots: &[&Value], ptr: &str) -> Option<f64> {
    let (mut n, mut d) = (0.0, 0.0);
    for sh in shots {
        if let (Some(c), Some(t)) = (f(sh, ptr), f(sh, "/frame_time/duration_s")) {
            n += c;
            d += t;
        }
    }
    (d > 0.0).then(|| n / d * 60.0)
}

fn need<T>(o: Option<T>, why: &str) -> Result<T, String> {
    o.ok_or_else(|| why.to_string())
}

/// Frames and seconds over the steady-state shots: the playable % input.
fn fps_of(shots: &[&Value]) -> Option<(f64, f64, f64)> {
    let frames: f64 = shots.iter().filter_map(|s| f(s, "/frame_time/frames")).sum();
    let secs: f64 = shots.iter().filter_map(|s| f(s, "/frame_time/duration_s")).sum();
    (frames > 0.0 && secs > 0.0).then(|| (frames / secs, frames, secs))
}

/// A loading time from `run.loading` (readyfix: phases / totals, `s` with status measured).
fn loading_entry(rep: &Value, list: &str, id: &str) -> Option<f64> {
    rep.pointer(&format!("/run/loading/{list}"))?.as_array()?.iter()
        .find(|p| p.get("id").and_then(Value::as_str) == Some(id) && p.get("status").and_then(Value::as_str) == Some("measured"))
        .and_then(|p| p.get("s")?.as_f64())
}

/// The shader cache state at launch: `run.loading.shader_cache_at_launch`, else
/// `shader_cache.before_run.state`.
fn cache_state(rep: &Value) -> Option<String> {
    s(rep, "/run/loading/shader_cache_at_launch").or_else(|| s(rep, "/shader_cache/before_run/state")).map(String::from)
}

fn loading_part(rep: &Value) -> Value {
    let (pid, label, w) = PARTS[3];
    let mut comps = vec![];
    let has_block = rep.pointer("/run/loading").is_some_and(Value::is_object);
    if has_block {
        let title = loading_entry(rep, "totals", "launch_to_title");
        let world = match (loading_entry(rep, "phases", "press_to_first_world_frame"), loading_entry(rep, "phases", "first_world_frame_to_ready")) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
        if title.is_some() || world.is_some() {
            comps.push(Comp::new("time_to_title", "Launch to title screen", "s", 20.0, Form::Lower,
                need(title, "run.loading has no measured launch_to_title total")));
            comps.push(Comp::new("world_load", "Title press to ready (world load)", "s", 45.0, Form::Lower,
                need(world, "run.loading has no measured press_to_first_world_frame and first_world_frame_to_ready phases")));
        }
    }
    if comps.is_empty() {
        // older reports (or no title press): one component, launch to ready
        let total = loading_entry(rep, "totals", "launch_to_ready").or_else(|| {
            match (f(rep, "/run/timeline_s/launch_to_first_3d_frame_s"), f(rep, "/run/timeline_s/first_3d_frame_to_ready_s")) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            }
        });
        comps.push(Comp::new("launch_to_ready", "Launch to ready", "s", 65.0, Form::Lower,
            need(total, "no launch-to-ready time in the report (run.loading or run.timeline_s)"))
            .with("used when the title and world-load phases are not recorded"));
    }
    let mut notes = vec![];
    match cache_state(rep) {
        Some(c) if c == "warm" => notes.push("the shader cache was warm at launch".to_string()),
        Some(c) => notes.push(format!("the shader cache was {c} at launch: compare loading only with runs that started with the same cache state")),
        None => notes.push("the shader cache state at launch is not recorded: compare loading with care".to_string()),
    }
    part(pid, label, w, &comps, "no loading time in the report", notes)
}

fn streaming_part(sets: &ShotSets) -> Value {
    let (pid, label, w) = PARTS[4];
    let settles: Vec<f64> = sets.usable.iter().filter_map(|s| s.get("stream_settle_s").and_then(Value::as_f64)).filter(|x| x.is_finite()).collect();
    let median = (!settles.is_empty()).then(|| {
        let mut v = settles.clone();
        v.sort_by(|a, b| a.total_cmp(b));
        let n = v.len();
        if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 }
    });
    let stream_flagged = |sh: &Value| flag_codes(sh).iter().any(|c| STREAM_FLAGS.contains(&c.as_str()) || c.starts_with("LATE_TEXTURE"));
    // a streaming shot counts as "streamed in" only when it was measured (it has frames): a shot
    // with no data is no evidence either way, never a full mark (a run stopped before its shots
    // scored 2000 here on 1.0.23); a streaming flag or a settle time is evidence of its own
    let has_frames = |sh: &Value| f(sh, "/frame_time/frames").unwrap_or(0.0) > 0.0 && f(sh, "/frame_time/duration_s").unwrap_or(0.0) > 0.0;
    let gated: Vec<&&Value> = sets.usable.iter()
        .filter(|s| s.get("stream_settle_s").is_some() || stream_flagged(s)
            || (s.get("category").and_then(Value::as_str) == Some(STREAMING_CATEGORY) && has_frames(s)))
        .collect();
    let share = (!gated.is_empty()).then(|| gated.iter().filter(|s| stream_flagged(s)).count() as f64 / gated.len() as f64);
    let none = "no streaming shot in this run";
    let comps = vec![
        Comp::new("settle_time", "Streaming settle time per camera jump (median)", "s", 5.0, Form::Lower,
            need(median, "no streaming settle time in the report (shots[].stream_settle_s)"))
            .with(format!("{} jump(s)", settles.len())),
        Comp::new("streaming_hitches_100ms", "Frames of 100 ms or more in streaming shots", "per minute", 6.0, Form::Harmonic,
            need(per_min(&sets.streaming, "/frame_time/hitches/ge_100ms/count"), none)),
        Comp::new("streaming_hitches_250ms", "Frames of 250 ms or more in streaming shots", "per minute", 1.0, Form::Harmonic,
            need(per_min(&sets.streaming, "/frame_time/hitches/ge_250ms/count"), none)),
        Comp::new("not_streamed_share", "Share of streaming shots whose world had not streamed in", "share", 0.1, Form::Harmonic,
            need(share, "no shot with a streaming gate or in the streaming category"))
            .with(format!("{} of {} flagged {} or LATE_TEXTURE*", gated.iter().filter(|s| stream_flagged(s)).count(), gated.len(), STREAM_FLAGS.join("/"))),
    ];
    part(pid, label, w, &comps, "no streaming measurement in this report (no streaming shot and no streaming settle time)", vec![])
}

fn memory_part(rep: &Value) -> Value {
    let (pid, label, w) = PARTS[2];
    // the measured pass's memory; for a run the commit guard stopped before any measured window,
    // the game's memory from the launch to the stop (the same figures the report shows), so the
    // part and the report agree: only missing data is "not measured"
    let has = |base: &str| ["private_commit_gib", "hard_faults", "gpu_dedicated_gib"].iter()
        .any(|k| s(rep, &format!("{base}/{k}/status")) == Some("measured"));
    // (1.0.25: or any other early end's, `run.ended_early`)
    let base = if has("/run_summary/memory") { "/run_summary/memory" }
        else if has("/run/commit_guard/memory") { "/run/commit_guard/memory" }
        else if has("/run/ended_early/memory") { "/run/ended_early/memory" }
        else { "/run_summary/memory" };
    let measured = |k: &str, v: &str| (s(rep, &format!("{base}/{k}/status")) == Some("measured")).then(|| f(rep, &format!("{base}/{k}/{v}"))).flatten();
    let commit = measured("private_commit_gib", "peak");
    let hard = measured("hard_faults", "per_s");
    let vram = measured("gpu_dedicated_gib", "peak");
    let shared = measured("gpu_shared_gib", "peak");
    let mut comps = vec![
        Comp::new("private_commit_peak", "Game process private commit, peak", "GiB", 16.0, Form::Lower,
            need(commit, "the game process's private commit was not measured")),
        Comp::new("hard_faults", "Game process hard faults (pages read from disk)", "per second", 20.0, Form::Harmonic,
            need(hard, "the game process's hard faults were not measured")),
        Comp::new("vram_peak", "Game process dedicated VRAM, peak", "GiB", 10.0, Form::Lower,
            need(vram, "the game process's dedicated GPU memory was not measured"))
            .with("10 GiB fits a 12 GB card with headroom"),
    ];
    // spill into system RAM: scored only when the per-process shared GPU counter was measured
    if let Some(sh) = shared {
        comps.push(Comp::new("gpu_shared_peak", "Game process shared GPU memory, peak (spill into system RAM)", "GiB", 2.0, Form::Lower, Ok(sh)));
    }
    let mut notes = vec!["the game process's own memory (combined game+port when they share a process), never the machine's".to_string()];
    if base == "/run/commit_guard/memory" {
        notes.insert(0, "from the launch to Bench's stop: the commit guard ended the port before any measured shot, so this is not the measured pass's memory and compares with no full run".to_string());
    } else if base == "/run/ended_early/memory" {
        notes.insert(0, "from the launch to the end of the run: the run ended before any measured shot, so this is not the measured pass's memory and compares with no full run".to_string());
    }
    match f(rep, "/system/ram/total_gib") {
        Some(g) => notes.push(format!("hard faults depend on the machine's RAM as well as the port: this machine has {g:.1} GiB; compare with care across machines")),
        None => notes.push("hard faults depend on the machine's RAM as well as the port (the machine's RAM is not recorded)".to_string()),
    }
    notes.push("VRAM use partly depends on the card's size: a bigger card may let a port keep more resident".to_string());
    part(pid, label, w, &comps, "no game-process memory measurement in the report", notes)
}

/// A score section's parts in display order (PARTS: loading and streaming last), also for
/// scores stored by older versions in another order.
pub fn parts_in_order(sc: &Value) -> Vec<&Value> {
    let mut v: Vec<&Value> = sc["parts"].as_array().into_iter().flatten().collect();
    v.sort_by_key(|p| PARTS.iter().position(|(id, _, _)| p["id"] == *id).unwrap_or(PARTS.len()));
    v
}

/// The `score` section for a report.
pub fn compute(rep: &Value) -> Value {
    let sets = shot_sets(rep);
    let fps = fps_of(&sets.steady);
    let no_shot = "no measured shot (outside the streaming category) with frame times";

    let (fid, flabel, fw) = PARTS[0];
    let frame_rate = part(fid, flabel, fw, &[
        Comp::new("mean_fps", "Average frame rate (frames / measured seconds)", "fps", PLAYABLE_FPS, Form::Higher, need(fps.map(|x| x.0), no_shot)),
    ], no_shot, vec![]);

    let (sid, slabel, sw) = PARTS[1];
    let steady = &sets.steady;
    let smooth = part(sid, slabel, sw, &[
        Comp::new("p95_over_median", "95th-percentile frame time over the median, minus 1 (per shot)", "excess", 0.25, Form::Harmonic,
            need(weighted(steady, |s| Some(f(s, "/frame_time/p95_ms")? / f(s, "/frame_time/median_ms").filter(|m| *m > 0.0)? - 1.0)), no_shot)),
        Comp::new("low_1pct", "Average fps over the 1 % low fps, minus 1 (per shot)", "excess", 0.5, Form::Harmonic,
            need(weighted(steady, |s| Some(f(s, "/frame_time/mean_fps")? / f(s, "/frame_time/low_1pct_fps").filter(|m| *m > 0.0)? - 1.0)), no_shot)),
        Comp::new("stutter", "Stutters (stutter/1)", "per minute", 6.0, Form::Harmonic, need(per_min(steady, "/frame_time/stutter/count"), no_shot)),
        Comp::new("hitches_100ms", "Frames of 100 ms or more", "per minute", 2.0, Form::Harmonic, need(per_min(steady, "/frame_time/hitches/ge_100ms/count"), no_shot)),
        Comp::new("hitches_250ms", "Frames of 250 ms or more", "per minute", 0.5, Form::Harmonic, need(per_min(steady, "/frame_time/hitches/ge_250ms/count"), no_shot)),
    ], no_shot, vec!["per shot, over the same shots as the frame rate, so different scenes' frame rates do not count as inconsistency".into()]);

    let parts = vec![frame_rate, smooth, memory_part(rep), loading_part(rep), streaming_part(&sets)];
    let scored: Vec<&Value> = parts.iter().filter(|p| p["points"].is_number()).collect();
    let wsum: f64 = scored.iter().map(|p| p["weight"].as_f64().unwrap_or(0.0)).sum();
    let total = (wsum > 0.0).then(|| scored.iter().map(|p| p["weight"].as_f64().unwrap_or(0.0) * p["points"].as_f64().unwrap_or(0.0)).sum::<f64>() / wsum);
    let not_scored: Vec<String> = parts.iter().filter(|p| !p["points"].is_number()).map(|p| p["id"].as_str().unwrap_or("").to_string()).collect();

    // provisional: the run is invalid (its run-wide invalid flags); an invalid shot is only dropped
    // (shots_left_out), it does not make the run's score provisional (owner, 2026-12-04)
    // Bench warns; it does not invalidate (owner, 2026-12-05): no flag makes the score provisional,
    // not even an "invalid" one in a report made before 1.0.11 (it is a note, like a warning). Only a
    // report with no validity block at all (missing data) is provisional.
    let mut prov = vec![];
    if rep.pointer("/validity/valid").is_none() {
        prov.push("the report has no validity verdict".to_string());
    }
    // comparability notes: the run's warnings (and an older report's invalid flags)
    let notes: Vec<String> = rep.pointer("/validity/flags").and_then(Value::as_array).into_iter().flatten()
        .filter(|f| matches!(f.get("severity").and_then(Value::as_str), Some("warn" | "invalid")))
        .map(|f| format!("{}: {}", f.get("code").and_then(Value::as_str).unwrap_or("?"), f.get("detail").and_then(Value::as_str).unwrap_or(""))).collect();

    let status = match (total, not_scored.is_empty()) {
        (None, _) => "not_scored",
        (Some(_), true) => "complete",
        (Some(_), false) => "partial",
    };
    json!({
        "version": VERSION,
        "definition": "docs/DESIGN.md, \"Score\" (score/1): every part is 1000 x the geometric mean of its components' ratios to their anchors; total = sum(weight x points) / sum(weight) over the scored parts",
        "status": status,
        "total": total.map(|t| t.round() as i64),
        "total_exact": total.map(r3),
        "provisional": !prov.is_empty(),
        "provisional_reasons": prov,
        "not_scored_parts": not_scored,
        "playable_pct": fps.map(|x| r1(100.0 * x.0 / PLAYABLE_FPS)),
        "mean_fps": fps.map(|x| r2(x.0)),
        "frames": fps.map(|x| x.1 as i64),
        "measured_s": fps.map(|x| r3(x.2)),
        "shots_scored": sets.steady.iter().chain(sets.streaming.iter()).filter_map(|s| s.get("id").cloned()).collect::<Vec<_>>(),
        "shots_left_out": sets.left_out,
        "parts": parts,
        "notes": notes,
    })
}

/// Add (or replace) the report's `score` section.
pub fn attach(rep: &mut Value) {
    if rep.is_object() {
        let sc = compute(rep);
        rep["score"] = sc;
    }
}

/// The score of a report: its own `score` section when it has one of this version, else computed.
pub fn of(rep: &Value) -> Value {
    match rep.get("score") {
        Some(sc) if sc.get("version").and_then(Value::as_str) == Some(VERSION) => sc.clone(),
        _ => compute(rep),
    }
}

// ---------------------------------------------------------------- display (plain words)

/// What the results screen, the result image and the HTML show: labelled lines, never bare numbers.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Display {
    /// "Score 539" or "Score: not scored"
    pub headline: String,
    /// "(partial: streaming not measured)", "(provisional: ...)", or empty
    pub qualifier: String,
    /// None when not scored, or withheld because the frame rate was not measured
    pub total: Option<i64>,
    /// the measured parts had a total, but without the frame rate it is not shown (the card's
    /// score tile reads "\u{2013}" over [`NOT_ENOUGH`])
    #[serde(default)]
    pub withheld: bool,
    pub provisional: bool,
    pub partial: bool,
    /// shots dropped by their own invalid flags while the run stays valid (owner, 2026-12-04)
    #[serde(default)]
    pub dropped: usize,
    /// "Playable: 59.8 % (17.9 fps average)"
    pub playable: String,
    pub playable_pct: Option<f64>,
    pub parts: Vec<PartLine>,
    /// key frame-time, loading and memory numbers, each a labelled sentence
    pub key_numbers: Vec<String>,
    /// layer, build, machine, settings, date
    pub about: Vec<(String, String)>,
    pub notes: Vec<String>,
    /// the game process's memory (the "Game RAM" tile); None: not measured
    #[serde(default)]
    pub game_ram: Option<GameRam>,
    /// the PC's available RAM (machine-wide context, never the game's usage)
    #[serde(default)]
    pub pc_ram: Option<PcRam>,
    /// the GPU's name with its dedicated VRAM ("RTX 5070 Ti 16 GB")
    #[serde(default)]
    pub gpu: Option<String>,
    /// CPU-bound, GPU-bound or mixed, from the busiest core and the GPU's utilisation
    #[serde(default)]
    pub bottleneck: Option<Bottleneck>,
    /// the game process's hard faults (paging)
    #[serde(default)]
    pub paging: Option<Paging>,
}

/// What limited the frame rate, from medians over the measured windows: GPU utilisation at
/// least [`GPU_BOUND_PCT`] is GPU-bound; else the busiest logical core at least
/// [`CPU_BOUND_CORE_PCT`] with the GPU under [`CPU_BOUND_GPU_BELOW_PCT`] is CPU-bound; else mixed.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bottleneck {
    /// "cpu", "gpu" or "mixed"
    pub kind: String,
    pub busiest_core_pct: f64,
    pub gpu_pct: f64,
    /// "CPU-bound: busiest core 94 %, GPU 68 %"
    pub text: String,
}

pub const GPU_BOUND_PCT: f64 = 90.0;
pub const CPU_BOUND_CORE_PCT: f64 = 90.0;
pub const CPU_BOUND_GPU_BELOW_PCT: f64 = 85.0;

/// The bottleneck from the run's busiest-core and GPU-utilisation medians; None when either
/// was not measured.
pub fn bottleneck(rep: &Value) -> Option<Bottleneck> {
    let measured = |p: &str| (s(rep, &format!("{p}/status")) == Some("measured")).then(|| f(rep, &format!("{p}/median"))).flatten();
    let core = measured("/run_summary/cpu/host_busiest_core_pct")?;
    let gpu = measured("/run_summary/gpu/utilisation_pct")?;
    let (kind, word) = if gpu >= GPU_BOUND_PCT {
        ("gpu", "GPU-bound")
    } else if core >= CPU_BOUND_CORE_PCT && gpu < CPU_BOUND_GPU_BELOW_PCT {
        ("cpu", "CPU-bound")
    } else {
        ("mixed", "Mixed")
    };
    Some(Bottleneck { kind: kind.into(), busiest_core_pct: core, gpu_pct: gpu,
        text: format!("{word}: busiest core {core:.0} %, GPU {gpu:.0} %") })
}

/// The game process's paging: hard faults per second (over the measured window) and in total.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Paging {
    pub per_s: f64,
    pub total: Option<f64>,
    /// at least [`PAGING_HIGH_PER_S`]: shown in amber
    pub high: bool,
    /// "paging 7.1 hard faults/s (game process, 1575 total)"
    pub text: String,
}

/// Hard faults per second at or over this are shown in amber: 2.5 times the memory part's
/// 20 per second reference (a POOR ratio of 0.57 on its own), about one read from disk or the
/// page file per frame at 50 fps, where paging shows up as hitches.
pub const PAGING_HIGH_PER_S: f64 = 50.0;

pub fn paging(rep: &Value) -> Option<Paging> {
    let h = &rep["run_summary"]["memory"]["hard_faults"];
    if h["status"].as_str() != Some("measured") {
        return None;
    }
    let per_s = f(h, "/per_s")?;
    let total = f(h, "/count");
    let high = per_s >= PAGING_HIGH_PER_S;
    let text = match total {
        Some(t) => format!("paging {per_s:.1} hard faults/s (game process, {t:.0} total)"),
        None => format!("paging {per_s:.1} hard faults/s (game process)"),
    };
    Some(Paging { per_s, total, high, text })
}

/// The GPU's short name and its total dedicated VRAM: "RTX 5070 Ti 16 GB" (the name alone when
/// the size is not recorded).
pub fn gpu_line(rep: &Value) -> Option<String> {
    let name = s(rep, "/system/gpus/0/model").or(s(rep, "/provenance/machine/gpu"))?;
    let gpus = rep.pointer("/system/gpus").and_then(Value::as_array);
    let mib = gpus.into_iter().flatten().find(|g| g["model"].as_str() == Some(name)).and_then(|g| f(g, "/vram_mib"))
        .or_else(|| f(rep, "/provenance/machine/gpu_memory_mib"));
    let short = name.replace("NVIDIA GeForce ", "").replace("AMD Radeon ", "Radeon ").replace("(TM)", "").replace("(R)", "");
    Some(match mib {
        Some(m) if m > 0.0 => format!("{} {:.0} GB", short.trim(), (m / 1024.0).round()),
        _ => short.trim().to_string(),
    })
}

/// The exact game/layer process's memory over the measured window (GiB). The big figure is the
/// private commit median (the backing the process holds); the rest are labelled median/peak pairs.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameRam {
    pub private_ws_median: Option<f64>,
    pub private_ws_peak: Option<f64>,
    pub ws_median: Option<f64>,
    pub ws_peak: Option<f64>,
    pub commit_median: Option<f64>,
    pub commit_peak: Option<f64>,
    pub vram_median: Option<f64>,
    pub vram_peak: Option<f64>,
    /// "25.3 GiB" (the private commit median; "12.2 GiB in RAM" or "5.5 GiB private" if only that was measured) or "not measured"
    pub value: String,
    /// "RAM committed (game process, private commit median)"
    pub label: String,
    /// "Private commit 25.3 / 26.0 GiB, in RAM now (working set) 12.2 / 12.6 GiB, private working set 5.5 / 5.8 GiB, dedicated VRAM 11.9 / 12.2 GiB (median / peak)"
    pub detail: String,
}

/// The PC's available physical RAM (host context, never the game's usage).
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcRam {
    pub total_gib: Option<f64>,
    /// available before the test (the pre-test sampler's median)
    pub at_start_gib: Option<f64>,
    pub median_gib: Option<f64>,
    pub lowest_gib: Option<f64>,
    /// available RAM went under [`LOW_AVAILABLE_GIB`] while measuring: shown in amber
    pub low: bool,
    /// "PC: 32 GB RAM, 16.6 GiB available at start, 0.5 GiB median, 0.4 GiB minimum available while measuring"
    pub text: String,
}

/// Available RAM under this while measuring explains hitches and paging (shown in amber).
pub const LOW_AVAILABLE_GIB: f64 = 1.5;

/// The judge words for a part's points against the 1000 reference: (lowest points, word,
/// colour), best first. Below the last threshold: BAD.
pub const JUDGES: [(f64, &str, u32); 4] = [
    (1400.0, "EXCELLENT", 0x14c8a8),
    (1000.0, "GOOD", 0x22c55e),
    (700.0, "MEH", 0xeab308),
    (400.0, "POOR", 0xf59e0b),
];
pub const JUDGE_BAD: (&str, u32) = ("BAD", 0xef4444);

/// A part's judge word and its colour (0xRRGGBB): EXCELLENT from 1400 points, GOOD from 1000,
/// MEH from 700, POOR from 400, else BAD. A part that is not measured has no word.
pub fn judge(points: f64) -> (&'static str, u32) {
    JUDGES.iter().find(|(min, _, _)| points >= *min).map(|(_, w, c)| (*w, *c)).unwrap_or(JUDGE_BAD)
}

const DOT: &str = " \u{00b7} ";

/// The game process's memory over the measured window; None when no counter was measured.
pub fn game_ram(rep: &Value) -> Option<GameRam> {
    game_ram_of(&rep["run_summary"]["memory"], "").or_else(|| {
        // an old (1.0.23/1.0.24) run stopped on low memory before any measured window: the memory from the
        // launch to the stop, labelled so (the memory part uses the same window, with a note)
        rep.pointer("/run/commit_guard/memory").and_then(|m| game_ram_of(m, ", from the launch to Bench's stop"))
            // 1.0.25: any other early end (a crash, the port closed, a timeout)
            .or_else(|| rep.pointer("/run/ended_early/memory").and_then(|m| game_ram_of(m, ", from the launch to the end of the run")))
    })
}

fn game_ram_of(m: &Value, window: &str) -> Option<GameRam> {
    let g = |k: &str, w: &str| f(m, &format!("/{k}/{w}"));
    let r = GameRam {
        private_ws_median: g("private_working_set_gib", "median"), private_ws_peak: g("private_working_set_gib", "peak"),
        ws_median: g("working_set_gib", "median"), ws_peak: g("working_set_gib", "peak"),
        commit_median: g("private_commit_gib", "median"), commit_peak: g("private_commit_gib", "peak"),
        vram_median: g("gpu_dedicated_gib", "median"), vram_peak: g("gpu_dedicated_gib", "peak"),
        ..Default::default()
    };
    if [r.private_ws_median, r.ws_median, r.commit_median, r.vram_median].iter().all(Option::is_none) {
        return None;
    }
    let pair = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => format!("{a:.1} / {b:.1} GiB"),
        (Some(a), None) | (None, Some(a)) => format!("{a:.1} GiB"),
        _ => "not measured".into(),
    };
    Some(GameRam {
        // the headline is the private commit (the backing the process holds; a guarantee, not what
        // is resident); the resident working set and private working set follow, then VRAM
        value: match (r.commit_median, r.ws_median, r.private_ws_median) {
            (Some(c), _, _) => format!("{c:.1} GiB"),
            (None, Some(w), _) => format!("{w:.1} GiB in RAM"),
            (None, None, Some(p)) => format!("{p:.1} GiB private"),
            _ => "not measured".into(),
        },
        label: if r.commit_median.is_some() { format!("RAM committed (game process, private commit median{window})") } else { format!("RAM in use (game process{window})") },
        detail: format!("Private commit {}{DOT}in RAM now (working set) {}{DOT}private working set {}{DOT}dedicated VRAM {} (median / peak)",
            pair(r.commit_median, r.commit_peak), pair(r.ws_median, r.ws_peak), pair(r.private_ws_median, r.private_ws_peak), pair(r.vram_median, r.vram_peak)),
        ..r
    })
}

/// The PC's available RAM before the test and over the measured window (host context).
pub fn pc_ram(rep: &Value) -> Option<PcRam> {
    let h = &rep["host_context"];
    let gib = |v: Option<f64>| v.map(|x| x / 1024.0);
    let r = PcRam {
        total_gib: f(rep, "/system/ram/total_gib"),
        at_start_gib: gib(f(h, "/before_test/available_physical_mib/median")),
        median_gib: gib(f(h, "/available_physical_mib/median")),
        lowest_gib: gib(f(h, "/available_physical_lowest_mib")),
        ..Default::default()
    };
    if r.total_gib.is_none() && r.at_start_gib.is_none() && r.median_gib.is_none() {
        return None;
    }
    let mut parts = vec![];
    if let Some(t) = r.total_gib {
        parts.push(format!("{t:.0} GB RAM"));
    }
    if let Some(a) = r.at_start_gib {
        parts.push(format!("{a:.1} GiB available at start"));
    }
    match (r.median_gib, r.lowest_gib) {
        (Some(m), Some(l)) => parts.push(format!("{m:.1} GiB median, {l:.1} GiB minimum available while measuring")),
        (Some(m), None) => parts.push(format!("{m:.1} GiB median available while measuring")),
        _ => {}
    }
    let low = r.lowest_gib.or(r.median_gib).is_some_and(|v| v < LOW_AVAILABLE_GIB);
    Some(PcRam { text: format!("PC: {}", parts.join(DOT)), low, ..r })
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartLine {
    pub id: String,
    pub label: String,
    pub points: Option<f64>,
    /// "598 points" or "not measured: ..."
    pub text: String,
    pub weight_pct: u32,
    /// the judge word for the points ("GOOD") and its colour ("#22c55e"); None when not measured
    #[serde(default)]
    pub judge: Option<String>,
    #[serde(default)]
    pub judge_colour: Option<String>,
}

/// Shown under the score when the frame rate was not measured and the total is withheld.
pub const NOT_ENOUGH: &str = "not enough measured";

fn label_of(id: &str) -> &str {
    PARTS.iter().find(|p| p.0 == id).map(|p| p.1).unwrap_or(id)
}

/// Shots tagged invalid by their own flags (`validity.dropped_shots`, only in reports made before
/// 1.0.11; 1.0.11 never invalidates); 0 for a run invalid as a whole. They still count in the score.
pub fn dropped_count(rep: &Value) -> usize {
    if rep.pointer("/validity/valid").and_then(Value::as_bool) == Some(false) {
        return 0;
    }
    match rep.pointer("/validity/dropped_shots").and_then(Value::as_array) {
        Some(d) => d.len(),
        // older reports: the measured shots not valid (a shot without frames is "not measured", not invalid)
        None => rep.get("shots").and_then(Value::as_array).into_iter().flatten()
            .filter(|s| s.get("valid").and_then(Value::as_bool) == Some(false) && f(s, "/frame_time/mean_fps").is_some()).count(),
    }
}

/// The plain-word display of a report's score and key numbers.
pub fn display(rep: &Value) -> Display {
    let sc = of(rep);
    // without the frame-rate part, a total of the other parts (loading and memory alone, say)
    // reads like a real result: the display withholds it ("\u{2013}", "not enough measured");
    // the report's `score.total` keeps the weighted mean of the scored parts
    let frame_rate_scored = sc["parts"].as_array().into_iter().flatten()
        .any(|p| p["id"] == PARTS[0].0 && p["points"].is_number());
    let withheld = sc["total"].is_number() && !frame_rate_scored;
    let total = sc["total"].as_i64().filter(|_| frame_rate_scored);
    let provisional = sc["provisional"].as_bool().unwrap_or(false);
    let not_scored: Vec<String> = sc["not_scored_parts"].as_array().into_iter().flatten().filter_map(|v| v.as_str())
        .map(|id| label_of(id).split(" (").next().unwrap_or(id).to_lowercase()).collect();
    let partial = total.is_some() && !not_scored.is_empty();
    let mut q = vec![];
    if provisional {
        let n = sc["provisional_reasons"].as_array().map(|a| a.len()).unwrap_or(0);
        let first = sc["provisional_reasons"][0].as_str().unwrap_or("");
        q.push(if n > 1 { format!("provisional: {first}, and {} more", n - 1) } else { format!("provisional: {first}") });
    }
    if partial || withheld {
        q.push(format!("{}{} not measured", if partial { "partial: " } else { "" }, not_scored.join(", ")));
    }
    let dropped = dropped_count(rep);
    if dropped > 0 {
        // shots an older Bench (before 1.0.11) tagged invalid: warnings, never a verdict
        q.push(format!("{dropped} shot{} with warnings", if dropped == 1 { "" } else { "s" }));
    }
    let qualifier = if q.is_empty() { String::new() } else { format!("({})", q.join("; ")) };
    let headline = match total {
        Some(t) => format!("Score {t}"),
        None if withheld => format!("Score \u{2013} ({NOT_ENOUGH}: no frame rate)"),
        None => "Score: not scored".into(),
    };
    let playable_pct = sc["playable_pct"].as_f64();
    let playable = match (playable_pct, sc["mean_fps"].as_f64()) {
        (Some(p), Some(fps)) => format!("Playable: {p:.1} % ({fps:.1} fps average)"),
        _ => "Playable: not measured (no measured shot)".into(),
    };
    let parts = parts_in_order(&sc).into_iter().map(|p| {
        let pts = p["points"].as_f64();
        PartLine {
            id: p["id"].as_str().unwrap_or("").into(),
            label: p["label"].as_str().unwrap_or("").into(),
            points: pts,
            text: match pts {
                Some(x) => format!("{} points", x.round() as i64),
                None => format!("not measured: {}", p["reason"].as_str().unwrap_or("no input")),
            },
            weight_pct: (p["weight"].as_f64().unwrap_or(0.0) * 100.0).round() as u32,
            judge: pts.map(|x| judge(x).0.to_string()),
            judge_colour: pts.map(|x| format!("#{:06x}", judge(x).1)),
        }
    }).collect();

    let ft = &rep["run_summary"]["frame_time"];
    // the run's row pools the steady-state shots only when the path has streaming shots: said on each line
    let ex = if crate::report::excludes_streaming(rep) { format!(" ({})", crate::report::EXCLUDING_STREAMING) } else { String::new() };
    let mut k = vec![];
    if let (Some(m), Some(p95)) = (f(ft, "/median_ms"), f(ft, "/p95_ms")) {
        k.push(format!("Frame time{ex}: {m:.1} ms median, {p95:.1} ms at the 95th percentile, {} ms at the 99th",
            f(ft, "/p99_ms").map(|x| format!("{x:.1}")).unwrap_or_else(|| "not measured".into())));
    }
    if let Some(l) = f(ft, "/low_1pct_fps") {
        k.push(format!("1 % low{ex}: {l:.1} fps"));
    }
    if let (Some(st), Some(h1), Some(h2)) = (f(ft, "/stutter/per_minute"), f(ft, "/hitches/ge_100ms/count"), f(ft, "/hitches/ge_250ms/count")) {
        let h3 = f(ft, "/hitches/ge_1000ms/count").map(|x| format!("; frames of 1 s or more: {x:.0}")).unwrap_or_default();
        k.push(format!("Stutters{ex}: {st:.1} per minute; frames of 100 ms or more: {h1:.0}; frames of 250 ms or more: {h2:.0}{h3}"));
    }
    for p in sc["parts"].as_array().into_iter().flatten().filter(|p| p["id"] == "loading") {
        for c in p["components"].as_array().into_iter().flatten().filter(|c| c["input"].is_number()) {
            k.push(format!("{}: {:.1} s", c["label"].as_str().unwrap_or(""), c["input"].as_f64().unwrap_or(0.0)));
        }
    }
    if let Some(c) = cache_state(rep) {
        k.push(format!("Shader cache at launch: {c}"));
    }
    if let Some(p) = paging(rep) {
        k.push(format!("Paging (game process): {:.1} hard faults per second{}{}", p.per_s,
            p.total.map(|t| format!(", {t:.0} in total")).unwrap_or_default(), if p.high { " (high)" } else { "" }));
    }
    if let Some(b) = bottleneck(rep) {
        k.push(format!("Bottleneck: {}", b.text));
    }

    let mut about = vec![];
    let layer = s(rep, "/provenance/layer/name").or(s(rep, "/provenance/layer/profile/id")).unwrap_or("unknown port");
    let build = s(rep, "/provenance/layer/exe_sha256").map(|h| h.chars().take(8).collect::<String>());
    let (lh, ld) = crate::layerid::card_lines(rep);
    about.push(("Port".into(), if rep.pointer("/provenance/layer/identity").is_some() {
        if ld.is_empty() { lh } else { format!("{lh} ({ld})") }
    } else {
        match (build, s(rep, "/provenance/layer/commit")) {
            (Some(b), Some(c)) => format!("{layer}, build {b} (commit {})", c.chars().take(8).collect::<String>()),
            (Some(b), None) => format!("{layer}, build {b}"),
            _ => layer.to_string(),
        }
    }));
    let g = &rep["system"]["gpus"][0];
    if let Some(m) = g.get("model").and_then(Value::as_str) {
        about.push(("GPU".into(), match g.get("vram_mib").and_then(Value::as_f64) {
            Some(v) => format!("{m} ({:.0} GiB)", v / 1024.0),
            None => m.to_string(),
        }));
    } else if let Some(m) = s(rep, "/provenance/machine/gpu") {
        about.push(("GPU".into(), m.to_string()));
    }
    if let Some(c) = s(rep, "/system/cpu/model") {
        let cores = match (f(rep, "/system/cpu/cores"), f(rep, "/system/cpu/threads")) {
            (Some(a), Some(b)) => format!(" ({a:.0} cores, {b:.0} threads)"),
            _ => String::new(),
        };
        about.push(("CPU".into(), format!("{}{cores}", c.trim())));
    }
    if let Some(r) = f(rep, "/system/ram/total_gib") {
        about.push(("RAM".into(), format!("{r:.1} GiB")));
    }
    // a closest-PortWatch run is named so (never "portwatch" alone: it is not a PortWatch result)
    let preset = if crate::portwatch::report_mismatches(rep).is_some() { crate::portwatch::CLOSEST_LABEL }
        else { s(rep, "/run/preset/name").or(s(rep, "/run/preset/id")).unwrap_or("unknown") };
    let rs = &rep["run"]["settings"]["resolved"];
    let mut bits = vec![];
    if let Some(r) = rs.get("output_resolution").and_then(Value::as_str) {
        bits.push(r.to_string());
    }
    if let Some(u) = rs.get("upscaler").and_then(Value::as_str) {
        bits.push(match rs.get("upscaler_mode").and_then(Value::as_str) {
            Some(m) => format!("{} {m}", u.to_uppercase()),
            None => u.to_uppercase(),
        });
    }
    if let Some(fg) = rs.get("framegen").and_then(Value::as_str) {
        bits.push(format!("frame generation {fg}"));
    }
    let custom = rep.pointer("/run/settings/custom").and_then(Value::as_bool) == Some(true);
    if let Some(l) = crate::report::frame_time_line(rep) {
        about.push(("Frame times".into(), l.trim_start_matches("Frame times: ").to_string()));
    }
    if let Some(l) = crate::report::frame_cross_check_line(rep) {
        about.push(("Cross-check".into(), l.trim_start_matches("Cross-check: ").to_string()));
    }
    about.push(("Settings".into(), format!("{preset}{}{}", if custom { " (custom)" } else { "" },
        if bits.is_empty() { String::new() } else { format!(": {}", bits.join(", ")) })));
    if let Some(d) = s(rep, "/run/started_utc") {
        about.push(("Date".into(), format!("{} UTC", d.get(..16).unwrap_or(d).replace('T', " "))));
    }
    let mut notes: Vec<String> = sc["provisional_reasons"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    notes.extend(sc["shots_left_out"].as_array().into_iter().flatten()
        .map(|lo| format!("shot {} left out: {}", lo["id"].as_str().unwrap_or("?"), lo["reason"].as_str().unwrap_or(""))));
    notes.extend(sc["notes"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)));
    let game_ram = game_ram(rep);
    let pc_ram = pc_ram(rep);
    match &game_ram {
        Some(g) => k.push(format!("{}: {}. {}", g.label, g.value, g.detail)),
        None => k.push("RAM committed (game process): not measured".into()),
    }
    if let Some(p) = &pc_ram {
        k.push(format!("{}{}", p.text, if p.low { " (low: explains hitches and paging)" } else { "" }));
    }
    Display { headline, qualifier, total, withheld, provisional, partial, dropped, playable, playable_pct, parts, key_numbers: k, about, notes, game_ram, pc_ram,
        gpu: gpu_line(rep), bottleneck: bottleneck(rep), paging: paging(rep) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(id: &str, cat: &str, frames: f64, dur: f64, med: f64, p95: f64, low: f64, stut: f64, h100: f64, h250: f64) -> Value {
        json!({"id": id, "category": cat, "valid": true, "flags": [],
            "frame_time": {"frames": frames, "duration_s": dur, "median_ms": med, "p95_ms": p95, "mean_fps": frames / dur, "low_1pct_fps": low,
                "stutter": {"count": stut}, "hitches": {"ge_100ms": {"count": h100}, "ge_250ms": {"count": h250}}}})
    }

    /// A report exactly at every anchor: every part 1000, total 1000, playable 100 %.
    fn at_anchor() -> Value {
        // 30 fps for 60 s; p95/median 1.25; mean/low1 1.5 (low 20); 6 stutters, 2 >=100 ms, 0.5 >=250 ms a minute
        json!({
            "shots": [shot("a", "outdoor-static", 900.0, 30.0, 32.0, 40.0, 20.0, 3.0, 1.0, 0.25),
                      shot("b", "indoor-static", 900.0, 30.0, 32.0, 40.0, 20.0, 3.0, 1.0, 0.25),
                      {"id": "run", "category": "streaming", "valid": true, "flags": [], "stream_settle_s": 5.0,
                       "frame_time": {"frames": 300, "duration_s": 10.0, "median_ms": 30.0, "p95_ms": 40.0, "mean_fps": 30.0, "low_1pct_fps": 10.0,
                                      "stutter": {"count": 2}, "hitches": {"ge_100ms": {"count": 1}, "ge_250ms": {"count": 0.1666666666666667}}}},
                      {"id": "jump", "category": "outdoor-static", "valid": false, "flags": ["STREAM_NOT_SETTLED"]}],
            "run": {"loading": {"phases": [
                        {"id": "press_to_first_world_frame", "status": "measured", "s": 30.0},
                        {"id": "first_world_frame_to_ready", "status": "measured", "s": 15.0}],
                    "totals": [{"id": "launch_to_title", "status": "measured", "s": 20.0}],
                    "shader_cache_at_launch": "warm"}},
            "run_summary": {"memory": {"private_commit_gib": {"status": "measured", "peak": 16.0}, "hard_faults": {"status": "measured", "per_s": 20.0},
                                       "gpu_dedicated_gib": {"status": "measured", "peak": 10.0}}},
            "system": {"ram": {"total_gib": 32.0}},
            "validity": {"valid": true, "flags": []},
        })
    }

    fn pts(sc: &Value, id: &str) -> Option<f64> {
        sc["parts"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap()["points"].as_f64()
    }

    #[test]
    fn anchors_give_1000_everywhere() {
        let mut r = at_anchor();
        // the invalid jump shot counts in the streaming flags share: 1 of 2 gated shots -> set it as not flagged
        r["shots"][3]["flags"] = json!([]);
        r["shots"][3]["stream_settle_s"] = json!(5.0);
        // share 0 of 2 would be 2.0: make the anchor share 0.1 impossible with 2 shots; drop the share component's input
        r["shots"].as_array_mut().unwrap().truncate(3);
        let sc = compute(&r);
        assert_eq!(sc["version"], VERSION);
        assert_eq!(sc["playable_pct"], json!(100.0));
        for id in ["frame_rate", "smoothness", "loading", "memory"] {
            assert_eq!(pts(&sc, id), Some(1000.0), "{id}: {}", sc);
        }
        // streaming: settle 1, hitches 1, 1 (per minute), share 0 of 1 -> 2.0: geomean 2^(1/4)
        let st = pts(&sc, "streaming").unwrap();
        assert!((st - 1000.0 * 2f64.powf(0.25)).abs() < 0.11, "{st}");
        assert_eq!(sc["status"], "complete");
        assert_eq!(sc["provisional"], false);
    }

    #[test]
    fn playable_is_fps_over_30() {
        let mut r = at_anchor();
        r["shots"] = json!([shot("a", "outdoor-static", 1200.0, 20.0, 16.0, 18.0, 50.0, 0.0, 0.0, 0.0)]);
        let sc = compute(&r);
        assert_eq!(sc["playable_pct"], json!(200.0));
        assert_eq!(pts(&sc, "frame_rate"), Some(2000.0)); // never saturates: 60 fps = 2000
        let d = display(&r);
        assert_eq!(d.playable, "Playable: 200.0 % (60.0 fps average)");
    }

    #[test]
    fn judge_words_at_their_boundaries() {
        assert_eq!(judge(2000.0).0, "EXCELLENT");
        assert_eq!(judge(1400.0).0, "EXCELLENT");
        assert_eq!(judge(1399.9).0, "GOOD");
        assert_eq!(judge(1000.0).0, "GOOD");
        assert_eq!(judge(999.9).0, "MEH");
        assert_eq!(judge(700.0).0, "MEH");
        assert_eq!(judge(699.9).0, "POOR");
        assert_eq!(judge(400.0).0, "POOR");
        assert_eq!(judge(399.9).0, "BAD");
        assert_eq!(judge(0.0), ("BAD", 0xef4444));
        assert_eq!(judge(1400.0).1, 0x14c8a8);
    }

    #[test]
    fn streaming_shots_do_not_count_in_playable() {
        let mut r = at_anchor();
        r["shots"][2]["frame_time"]["frames"] = json!(10_000);
        let sc = compute(&r);
        assert_eq!(sc["mean_fps"], json!(30.0));
    }

    #[test]
    fn missing_sections_are_not_scored_never_zero() {
        let r = json!({"shots": [shot("a", "outdoor-static", 600.0, 20.0, 33.0, 40.0, 20.0, 0.0, 0.0, 0.0)], "validity": {"valid": true}});
        let sc = compute(&r);
        assert_eq!(sc["status"], "partial");
        for id in ["memory", "loading", "streaming"] {
            let p = sc["parts"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap();
            assert_eq!(p["status"], "not_scored", "{id}");
            assert!(p["points"].is_null());
            assert!(p["reason"].as_str().unwrap().len() > 5);
        }
        // the total is the weighted mean of the scored parts only (not dragged towards 0)
        let fr = pts(&sc, "frame_rate").unwrap();
        let sm = pts(&sc, "smoothness").unwrap();
        let want = (0.40 * fr + 0.25 * sm) / 0.65;
        assert!((sc["total_exact"].as_f64().unwrap() - want).abs() < 0.01);
        let d = display(&r);
        assert_eq!(d.qualifier, "(partial: memory, loading, streaming not measured)");
        assert!(d.partial);
    }

    #[test]
    fn total_is_withheld_without_the_frame_rate() {
        // loading and memory only (int1, v0.4.0 showed "784 Score"): the report keeps the
        // weighted mean, the display shows no number
        let mut r = json!({});
        r["score"] = json!({"version": VERSION, "total": 784, "total_exact": 784.0, "status": "partial", "provisional": false,
            "not_scored_parts": ["frame_rate", "smoothness", "streaming"],
            "parts": [{"id": "frame_rate", "points": null}, {"id": "smoothness", "points": null}, {"id": "memory", "points": 700.0},
                {"id": "loading", "points": 900.0}, {"id": "streaming", "points": null}]});
        let d = display(&r);
        assert_eq!((d.total, d.withheld, d.partial), (None, true, false));
        assert_eq!(d.headline, "Score \u{2013} (not enough measured: no frame rate)");
        assert_eq!(d.qualifier, "(frame rate, smoothness, streaming not measured)");
        // the parts keep their points
        assert_eq!(d.parts.iter().filter(|p| p.points.is_some()).count(), 2);
        // with the frame rate, the same total is shown
        r["score"]["parts"][0]["points"] = json!(800.0);
        r["score"]["not_scored_parts"] = json!(["smoothness", "streaming"]);
        let d = display(&r);
        assert_eq!((d.total, d.withheld, d.partial), (Some(784), false, true));
        assert_eq!(d.headline, "Score 784");
    }

    #[test]
    fn empty_report_is_not_scored() {
        let sc = compute(&json!({}));
        assert_eq!(sc["status"], "not_scored");
        assert!(sc["total"].is_null());
        assert!(sc["playable_pct"].is_null());
        assert_eq!(sc["provisional"], true); // no validity verdict
        assert_eq!(display(&json!({})).headline, "Score: not scored");
    }

    #[test]
    fn an_older_invalid_run_is_not_provisional_its_flags_are_notes() {
        // 1.0.11 (owner, 2026-12-05): "Bench warns; it does not invalidate"
        let mut r = at_anchor();
        r["validity"] = json!({"valid": false, "flags": [{"code": "WRONG_BUILD", "severity": "invalid", "detail": "x"}, {"code": "HOST_LOAD", "severity": "warn", "detail": "busy"}]});
        let sc = compute(&r);
        assert_eq!(sc["provisional"], false);
        assert_eq!(sc["provisional_reasons"], json!([]));
        assert_eq!(sc["notes"], json!(["WRONG_BUILD: x", "HOST_LOAD: busy"]));
        assert_eq!(sc["mean_fps"], json!(30.0));
        assert_eq!(display(&r).qualifier, "");
        assert_eq!(display(&r).dropped, 0);
        // no validity block at all: missing data, still provisional
        r.as_object_mut().unwrap().remove("validity");
        assert_eq!(compute(&r)["provisional"], true);
    }

    #[test]
    fn an_invalid_shot_is_only_tagged_and_still_counts() {
        // owner, 2026-12-05: "invalid tag should just be a tag it shouldnt fuck with any othe
        // score and measured avg fps & percentage"
        let mut r = at_anchor();
        r["validity"] = json!({"valid": true, "flags": [{"code": "STREAM_NOT_SETTLED", "severity": "invalid", "detail": "x", "segments": ["jump"]}],
                               "dropped_shots": [{"id": "jump", "codes": ["STREAM_NOT_SETTLED"]}]});
        let base = compute(&at_anchor());
        let sc = compute(&r);
        assert_eq!(sc["provisional"], false);
        assert_eq!(sc["mean_fps"], json!(30.0));
        assert_eq!(sc["shots_scored"], base["shots_scored"], "the invalid shot stays in the score");
        assert_eq!(sc["shots_left_out"], base["shots_left_out"], "only the shot without frames is out");
        let d = display(&r);
        assert_eq!((d.dropped, d.qualifier.as_str()), (1, "(1 shot with warnings)"));
        assert!(!d.notes.iter().any(|n| n.contains("left out: invalid")), "{:?}", d.notes);
    }

    #[test]
    fn camera_flags_are_tags_and_the_shot_still_counts() {
        // 1.0.10 (owner, 2026-12-05): no flag takes a measured shot out of the score
        let mut r = at_anchor();
        r["shots"][0]["flags"] = json!([{"code": "CAMERA_OVERRIDDEN"}]);
        r["shots"][0]["frame_time"]["frames"] = json!(99_999);
        r["shots"][2]["flags"] = json!(["FOCUS_UNAVAILABLE"]);
        r["shots"][0]["valid"] = json!(false);
        r["shots"][2]["valid"] = json!(false);
        let sc = compute(&r);
        assert!(sc["mean_fps"].as_f64().unwrap() > 30.0, "the flagged shot's frames count: {}", sc["mean_fps"]);
        assert_eq!(sc["provisional"], false);
        let base = compute(&at_anchor());
        assert_eq!(sc["shots_left_out"], base["shots_left_out"], "only the shot without frames is out");
        assert_eq!(sc["shots_scored"], base["shots_scored"]);
        assert_eq!(sc["parts"][4]["components"], base["parts"][4]["components"], "streaming part unchanged");
    }

    #[test]
    fn a_fully_measured_run_invalid_run_wide_keeps_its_score() {
        // 1.0.8: a run-wide invalid flag (PRESET_MISMATCH on a locked build) showed "Not measured"
        let mut r = at_anchor();
        for s in r["shots"].as_array_mut().unwrap() {
            s["valid"] = json!(false);
        }
        r["validity"] = json!({"valid": false, "flags": [{"code": "PRESET_MISMATCH", "severity": "invalid", "detail": "upscaler: run 'dlss', wanted 'fsr'"}]});
        let base = compute(&at_anchor());
        let sc = compute(&r);
        assert_eq!((sc["total"].clone(), sc["mean_fps"].clone(), sc["playable_pct"].clone()), (base["total"].clone(), base["mean_fps"].clone(), base["playable_pct"].clone()));
        assert!(sc["total"].is_number());
        let d = display(&r);
        assert_eq!(d.total, display(&at_anchor()).total);
        assert_eq!(d.qualifier, "", "an older report's invalid verdict is not provisional");
        assert!(d.notes.iter().any(|n| n.starts_with("PRESET_MISMATCH: upscaler")), "{:?}", d.notes);
    }

    #[test]
    fn loading_falls_back_to_the_timeline() {
        let mut r = at_anchor();
        r["run"] = json!({"timeline_s": {"launch_to_first_3d_frame_s": 50.0, "first_3d_frame_to_ready_s": 15.0}});
        let sc = compute(&r);
        assert_eq!(pts(&sc, "loading"), Some(1000.0));
        let p = &sc["parts"][3];
        assert_eq!(p["components"][0]["id"], "launch_to_ready");
        assert!(p["notes"][0].as_str().unwrap().contains("not recorded"));
        // twice as fast -> twice the points (no ceiling)
        r["run"]["timeline_s"]["launch_to_first_3d_frame_s"] = json!(17.5);
        assert_eq!(pts(&compute(&r), "loading"), Some(2000.0));
    }

    #[test]
    fn vram_scores_in_memory_and_shared_only_when_measured() {
        let mut r = at_anchor();
        let comp = |sc: &Value, id: &str| sc["parts"][2]["components"].as_array().unwrap().iter().find(|c| c["id"] == id).cloned();
        let first = compute(&r);
        assert_eq!(sc_part_ids(&first), vec!["frame_rate", "smoothness", "memory", "loading", "streaming"]);
        // val9: 12.23 GiB peak -> 10 / 12.23 = 0.818 (about 818 points on its own)
        r["run_summary"]["memory"]["gpu_dedicated_gib"]["peak"] = json!(12.23);
        let sc = compute(&r);
        assert!((comp(&sc, "vram_peak").unwrap()["ratio"].as_f64().unwrap() - 0.8177).abs() < 0.001);
        assert!(comp(&sc, "gpu_shared_peak").is_none(), "no shared counter: no component");
        // 5 GiB is 2.0
        r["run_summary"]["memory"]["gpu_dedicated_gib"]["peak"] = json!(5.0);
        assert_eq!(comp(&compute(&r), "vram_peak").unwrap()["ratio"], json!(2.0));
        // the shared counter, when measured, adds a component at 2 GiB
        r["run_summary"]["memory"]["gpu_shared_gib"] = json!({"status": "measured", "peak": 2.0});
        assert_eq!(comp(&compute(&r), "gpu_shared_peak").unwrap()["ratio"], json!(1.0));
        // dedicated VRAM not measured: "not measured", the part still scored from the rest
        r["run_summary"]["memory"]["gpu_dedicated_gib"] = json!({"status": "not_measured"});
        let sc = compute(&r);
        assert_eq!(comp(&sc, "vram_peak").unwrap()["status"], "not_scored");
        assert!(pts(&sc, "memory").is_some());
    }

    fn sc_part_ids(sc: &Value) -> Vec<&str> {
        sc["parts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect()
    }

    #[test]
    fn bottleneck_paging_and_gpu_line() {
        let mut r = json!({"run_summary": {
            "cpu": {"host_busiest_core_pct": {"status": "measured", "median": 94.5}},
            "gpu": {"utilisation_pct": {"status": "measured", "median": 68.0}},
            "memory": {"hard_faults": {"status": "measured", "per_s": 7.063, "count": 1575}}},
            "system": {"gpus": [{"model": "NVIDIA GeForce RTX 5070 Ti", "vram_mib": 16303}]}});
        assert_eq!(bottleneck(&r).unwrap().text, "CPU-bound: busiest core 94 %, GPU 68 %");
        r["run_summary"]["gpu"]["utilisation_pct"]["median"] = json!(90.0);
        assert_eq!(bottleneck(&r).unwrap().kind, "gpu");
        r["run_summary"]["gpu"]["utilisation_pct"]["median"] = json!(85.0);
        assert_eq!(bottleneck(&r).unwrap().kind, "mixed", "core busy but the GPU at 85 %: mixed");
        r["run_summary"]["cpu"]["host_busiest_core_pct"]["median"] = json!(89.9);
        r["run_summary"]["gpu"]["utilisation_pct"]["median"] = json!(50.0);
        assert_eq!(bottleneck(&r).unwrap().kind, "mixed");
        r["run_summary"]["gpu"]["utilisation_pct"]["status"] = json!("not_measured");
        assert!(bottleneck(&r).is_none());
        let p = paging(&r).unwrap();
        assert_eq!(p.text, "paging 7.1 hard faults/s (game process, 1575 total)");
        assert!(!p.high);
        r["run_summary"]["memory"]["hard_faults"]["per_s"] = json!(50.0);
        assert!(paging(&r).unwrap().high);
        assert_eq!(gpu_line(&r).unwrap(), "RTX 5070 Ti 16 GB");
        r["system"]["gpus"][0]["vram_mib"] = Value::Null;
        assert_eq!(gpu_line(&r).unwrap(), "RTX 5070 Ti");
    }

    #[test]
    fn harmonic_ceiling_is_two_and_ratio_floor() {
        assert_eq!(Form::Harmonic.ratio(0.0, 6.0), 2.0);
        assert_eq!(Form::Harmonic.ratio(6.0, 6.0), 1.0);
        assert_eq!(Form::Lower.ratio(0.0, 20.0), 20.0);
        assert_eq!(Form::Higher.ratio(120.0, 30.0), 4.0);
    }

    #[test]
    fn stored_score_is_reused_and_attach_adds_it() {
        let mut r = at_anchor();
        attach(&mut r);
        assert_eq!(r["score"]["version"], VERSION);
        let mut stale = r.clone();
        stale["score"] = json!({"version": "score/0", "total": 1});
        assert_eq!(of(&stale)["version"], VERSION);
        assert_eq!(of(&r), r["score"]);
    }
}
