// SPDX-License-Identifier: GPL-3.0-or-later
//! Markdown summary of one report (`summarize`) and the comparison of two (`compare`), with the
//! same text as the Python implementation.

use crate::pyfmt::{fixed, py_repr, py_str, truthy};
use serde_json::Value;

fn f(x: &Value, nd: usize) -> String {
    match x.as_f64() {
        None => "n/a".into(),
        Some(v) => fixed(v, nd),
    }
}

fn hitch(h: &Value) -> String {
    if h["count"].is_null() {
        return "n/a".into();
    }
    let p = if h["bound"] == "lower_bound" { ">=" } else { "" };
    format!("{p}{}", py_str(&h["count"]))
}

fn stat(s: &Value, nd: usize) -> String {
    if s["status"] != "measured" {
        return "not measured".into();
    }
    format!("{} / {}", f(&s["median"], nd), f(&s["peak"], nd))
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().map(py_str).collect()
}

fn sh12(v: &Value) -> String {
    let s = if v.is_null() || !truthy(v) { "n/a".to_string() } else { py_str(v) };
    s.chars().take(12).collect()
}

/// What was measured (1.0.19): the shots with frame times, and those without by name ("not
/// measured" is a fact about missing data, never a verdict).
fn measured_line(r: &Value) -> String {
    let shots: Vec<&Value> = r["shots"].as_array().into_iter().flatten().collect();
    let missing: Vec<String> = shots.iter().filter(|s| s["frame_time"]["median_ms"].is_null()).map(|s| py_str(&s["id"])).collect();
    let tail = if missing.is_empty() { String::new() } else { format!("; not measured (no frame times): {}", missing.join(", ")) };
    // 1.0.23: how many of them are per frame and how many come from the port's averages
    let have = shots.len() - missing.len();
    let avg = shots_from_summary(r).len().min(have);
    let how = if avg == 0 { String::new() } else { format!(" ({} per frame, {avg} from the port's averages, approximate)", have - avg) };
    format!("- Measured: {have} of {} shots have frame times{how}{tail}", shots.len())
}

/// 1.0.23: the shots whose frame times come from the port's averages because the per-frame source
/// had no frame in them (shot flag FRAMES_FROM_SUMMARY), by id.
fn shots_from_summary(r: &Value) -> Vec<String> {
    r["shots"].as_array().into_iter().flatten()
        .filter(|s| s["flags"].as_array().into_iter().flatten().any(|c| c.as_str() == Some("FRAMES_FROM_SUMMARY")))
        .map(|s| py_str(&s["id"])).collect()
}

/// The summary's frame-time source line: what the shots really used (1.0.23: a 1.0.22 MiniVI run
/// said "present_events, exact" although every shot took the port's averages).
fn frame_source_line(r: &Value) -> String {
    let src = &r["frame_time_source"];
    let exact = if truthy(&src["exact"]) { "exact" } else { "approximate" };
    // 1.6.x: who measured them (the port's log, or Bench from the game's present events)
    let words = match src["label"].as_str() {
        Some(l) => format!("{l} ({}, {exact})", py_str(&src["kind"])),
        None => format!("{} ({exact})", py_str(&src["kind"])),
    };
    let n = r["shots"].as_array().map(|a| a.len()).unwrap_or(0);
    let avg = shots_from_summary(r);
    if avg.is_empty() {
        format!("- Frame times: {words}")
    } else if avg.len() >= n {
        format!("- Frame times: the port's own averages for every shot (approximate); the per-frame source, {words}, had no frame in the measured shots (FRAMES_FROM_SUMMARY)")
    } else {
        format!("- Frame times: {words}, except {} of {n} shots, which use the port's own averages (approximate, FRAMES_FROM_SUMMARY): {}", avg.len(), avg.join(", "))
    }
}

/// The settings in the summary's fixed order; `missing` stands for a value that isn't there.
fn settings_words(v: &Value, missing: &str) -> String {
    let get = |k: &str| v.get(k).filter(|x| !x.is_null());
    let word = |k: &str, name: &str| get(k).map(py_str).unwrap_or_else(|| format!("{name} {missing}"));
    let upscaler = match (get("upscaler"), get("upscaler_mode")) {
        (None, None) => format!("upscaler {missing}"),
        _ => format!("{} {}", word("upscaler", "upscaler"), word("upscaler_mode", "mode")),
    };
    let framegen = get("framegen").or_else(|| get("frame_generation")).map(py_str).unwrap_or_else(|| missing.into());
    let cap = match get("frame_cap_fps") {
        Some(c) if c.as_f64() == Some(0.0) => "none".to_string(),
        Some(c) => py_str(c),
        None => missing.into(),
    };
    format!("{}, {}, {upscaler}, framegen {framegen}, cap {cap}, {}",
        word("console_profile", "console profile"), word("output_resolution", "output resolution"), word("window_mode", "window mode"))
}

/// The summary's settings line. A value the run could not read back is said in words, never
/// printed as "None". When nothing was read back (a port whose profile has no read-back) the line
/// gives what was asked for and claims neither a match nor a difference.
fn settings_line(eff: &Value, asked: &Value) -> String {
    let mism = strs(&eff["mismatches"]);
    let read_any = eff.as_object().into_iter().flatten().any(|(k, v)| k != "matches_requested" && k != "matches_preset" && k != "mismatches" && !v.is_null());
    if !mism.is_empty() {
        return format!("- Settings used: {} (DIFFERS: {})", settings_words(eff, "not read back"), mism.join("; "));
    }
    if truthy(&eff["matches_requested"]) {
        return format!("- Settings used: {} (as requested)", settings_words(eff, "not read back"));
    }
    if read_any {
        return format!("- Settings used: {} (not compared with the request)", settings_words(eff, "not read back"));
    }
    match asked.as_object() {
        Some(a) if !a.is_empty() => format!("- Settings: not read back from this run, so not checked; asked for: {}", settings_words(asked, "not set")),
        _ => "- Settings: not read back from this run, so not checked".to_string(),
    }
}

pub fn summarize(r: &Value) -> String {
    let (run, prov) = (&r["run"], &r["provenance"]);
    let eff = &prov["effective_settings"];
    let v = &r["validity"];
    let mut out: Vec<String> = vec![format!("# {} - {}", py_str(&run["scenario"]["id"]), py_str(&run["run_id"])), String::new()];
    let sc = r.get("shader_cache").cloned().unwrap_or(Value::Null);
    if sc.get("this_run_is_warmup").map(truthy).unwrap_or(false) {
        out.push("> **WARM-UP PASS: these results are discarded by design; do not compare them.**".into());
        out.push(String::new());
    }
    // 1.0.25: a run that ended early (a crash, the port closed, a timeout): said first, with the
    // game process's memory up to the end (a warning, not a verdict); an old (1.0.23/1.0.24) run
    // Bench stopped on low memory: its stored reason the same way (read side only)
    if let Some((g, _)) = crate::report::early_block(r) {
        out.push(format!("> **{}**", py_str(&g["text"])));
        let m = &g["memory"];
        if m.is_object() {
            let to = if run.get("commit_guard").is_some_and(Value::is_object) { "the stop" } else { "the end of the run" };
            out.push(format!(">\n> Game process from the launch to {to} (median / peak): private commit {} GiB, working set {} GiB, private working set {} GiB, hard faults {}.",
                stat(&m["private_commit_gib"], 1), stat(&m["working_set_gib"], 1), stat(&m["private_working_set_gib"], 1),
                if m["hard_faults"]["status"] == "measured" { format!("{} ({} per s)", py_str(&m["hard_faults"]["count"]), py_str(&m["hard_faults"]["per_s"])) } else { "not measured".into() }));
        }
        out.push(String::new());
    }
    // 1.0.26: the port ended by itself at the end with every shot measured: a completed run, said
    // first with when it ended (a warning, PORT_CRASHED_AT_END / PORT_ENDED_AT_END)
    if let Some(b) = crate::report::port_ended_block(r) {
        out.push(format!("> **{}.** {} ({})", py_str(&b["heading"]), py_str(&b["text"]), py_str(&b["code"])));
        out.push(String::new());
    }
    let hot: Vec<&Value> = sc.pointer("/compiles/per_segment").and_then(|v| v.as_array()).into_iter().flatten()
        .filter(|x| truthy(&x["measured"]) && x.get("lines_with_compiles").map(truthy).unwrap_or(false)).collect();
    if !hot.is_empty() {
        out.push(format!("> **WARNING: SHADERS COMPILED DURING MEASUREMENT** in {}. Hitches in these segments may be compile stalls, not steady-state performance.",
            hot.iter().map(|x| format!("{} (up to {} pipelines at once)", py_str(&x["id"]), py_str(&x["max_being_made"]))).collect::<Vec<_>>().join(", ")));
        out.push(String::new());
    }
    let wtm_cut = sc.pointer("/warm_then_measure/finished") == Some(&Value::Bool(false));
    if wtm_cut {
        // 1.0.25: a warm-up the run ended during (the commit guard's stop): one true statement
        out.push(format!("> **Warm-up cut short** (Warm shaders and run): {}.", crate::report::WTM_CUT_NOTE));
        out.push(String::new());
    } else if sc.get("warm_then_measure").map(truthy).unwrap_or(false) {
        // "Warm shaders and run" (owner, 2026-12-04): said up front, with the memory caveat
        out.push(format!("> **Measured after a warm-up in the same process** (Warm shaders and run): {}.", crate::report::WTM_NOTE));
        out.push(String::new());
    }
    if let Some(before) = sc.get("before_run").filter(|b| truthy(b)) {
        if before.get("state").map(py_str).as_deref() != Some("warm") {
            let notes = strs(before.pointer("/evidence/notes").unwrap_or(&Value::Null)).join("; ");
            let wp = match sc.get("warmup_pass_before") {
                Some(Value::Bool(true)) if sc.get("warm_then_measure").map(truthy).unwrap_or(false) => "; a warm-up ran first in the same game process.",
                Some(Value::Bool(true)) => "; a warm-up pass ran first.",
                Some(Value::Bool(false)) if wtm_cut => "; a warm-up in the same game process was started and cut short.",
                Some(Value::Bool(false)) => "; no warm-up pass ran first.",
                _ => "; warm-up pass: not recorded.",
            };
            out.push(format!("> **Shader cache before the run: {}**{}{}", py_str(before.get("state").unwrap_or(&Value::Null)),
                if notes.is_empty() { String::new() } else { format!(" ({notes})") }, wp));
            out.push(String::new());
        }
    }
    out.push(format!("- Report `{}` ({}), generated {} by gtavi-bench {}", py_str(&r["report_id"]), py_str(&r["schema"]), py_str(&r["generated_utc"]), py_str(&r["generator"]["version"])));
    out.push(format!("- Scenario {} v{}, path {} v{} ({}), preset {} v{}", py_str(&run["scenario"]["id"]), py_str(&run["scenario"]["version"]),
        py_str(&run["path"]["id"]), py_str(&run["path"]["version"]), py_str(&run["path"]["status"]), py_str(&run["preset"]["id"]), py_str(&run["preset"]["version"])) + &preset_note(run));
    if let Some(w) = crate::defs::shot_set_of(run).and_then(crate::defs::shot_set_words) {
        out.push(format!("- **{w}** ({}): {}", run["shot_set"]["shots"].as_array().into_iter().flatten().map(py_str).collect::<Vec<_>>().join(", "),
            crate::report::SHOT_SET_NOTE));
    }
    out.extend(closest_lines(run));
    let st = &run["settings"];
    let custom = if truthy(&st["custom"]) {
        format!(" CUSTOM: {}", st["overrides"].as_array().into_iter().flatten()
            .map(|o| format!("{} {} -> {}", py_str(&o["key"]), py_str(&o["preset_value"]), py_str(&o["value"]))).collect::<Vec<_>>().join(", "))
    } else { String::new() };
    out.push(format!("{}{}", settings_line(eff, &st["resolved"]), custom));
    let l = &prov["layer"];
    // the port's adapter line, else the PC's first GPU (1.0.27: larp prints no adapter line and the
    // summary said "GPU n/a" though system.json named the card)
    let gpu = prov["machine"].get("gpu").filter(|g| truthy(g)).map(py_str)
        .or_else(|| r.pointer("/system/gpus/0/model").filter(|g| truthy(g)).map(py_str))
        .unwrap_or_else(|| "n/a".into());
    out.push(format!("- Port profile {} ({}), exe {}, commit {}; game build {} exe {}; GPU {}", py_str(&l["profile"]["id"]), py_str(&l["profile"]["status"]),
        sh12(&l["exe_sha256"]), if truthy(&l["commit"]) { py_str(&l["commit"]) } else { "unknown".into() }, py_str(&prov["game"]["build"]),
        sh12(&prov["game"]["exe_sha256"]), gpu));
    let sysd = r.get("system").cloned().unwrap_or(Value::Null);
    if sysd.get("status").map(py_str).as_deref() == Some("measured") {
        let g = sysd["gpus"].as_array().into_iter().flatten().map(|x| format!("{} {} MiB", py_str(&x["model"]), py_str(x.get("vram_mib").unwrap_or(&Value::Null)))).collect::<Vec<_>>().join(", ");
        let o = |a: &Value, k: &str| py_str(a.get(k).unwrap_or(&Value::Null));
        out.push(format!("- System: {} ({} threads), {} GiB RAM, {}; {} {}", o(&sysd["cpu"], "model"), o(&sysd["cpu"], "threads"), o(&sysd["ram"], "total_gib"), g,
            o(&sysd["os"], "name"), o(&sysd["os"], "build")));
    } else {
        out.push("- System specs: not recorded for this run".into());
    }
    let tl = &run["timeline_s"];
    let ex = &run["exit"];
    let gr = match ex["graceful"] { Value::Bool(true) => "graceful", Value::Bool(false) => "NOT graceful", _ => if truthy(&ex["graceful"]) { "graceful" } else { "unknown" } };
    out.push(format!("- Launch to first 3D frame {} s; exit {} ({} s)", f(if tl.get("launch_to_first_3d_frame_s").is_some() { &tl["launch_to_first_3d_frame_s"] } else { &tl["launch_to_world_s"] }, 1), gr, f(&ex["graceful_s"], 1)));
    let src = &r["frame_time_source"];
    out.push(frame_source_line(r));
    if let Some(line) = crate::report::frame_time_line(r).filter(|_| src.get("bench_elevated").is_some()) {
        out.push(format!("- {line}; Bench elevated: {}; own present capture: {}", match src["bench_elevated"].as_bool() { Some(true) => "yes", Some(false) => "no", None => "not recorded" },
            src["present_capture"].as_str().unwrap_or("not recorded")));
    }
    if let Some(line) = crate::report::frame_cross_check_line(r) {
        out.push(format!("- {line}"));
    }
    if let Some(fg) = r["run_summary"].get("framegen").or_else(|| r["run_summary"].get("frame_generation")).filter(|v| truthy(v)) {
        if !fg["rendered_frames"].is_null() && !fg["displayed_frames"].is_null() {
            let gen = if fg["generated_frames"].is_null() { "n/a".to_string() } else { py_str(&fg["generated_frames"]) };
            out.push(format!("- Framegen (measured windows): {} rendered, {} displayed, {gen} generated, ratio {}",
                py_str(&fg["rendered_frames"]), py_str(&fg["displayed_frames"]), f(&fg["ratio"], 3)));
        }
    }
    // 1.6.0: where displayed frames came from, and the presents of the tool's own capture
    if let Some(pc) = r.get("present_capture").filter(|v| truthy(v)) {
        let e = &pc["present_etw"];
        let src = if pc["displayed_source"].is_null() { "not measured".to_string() } else { py_str(&pc["displayed_source"]) };
        let why = |t: &Value| if t["reason"].is_null() { py_str(&t["status"]) } else { format!("{} ({})", py_str(&t["status"]), py_str(&t["reason"])) };
        // 1.0.27: Bench's own capture measured and PresentMon was not used: one plain line (a
        // missing PresentMon is nothing to fix)
        let pm = pc["presentmon"]["status"].as_str().unwrap_or("");
        if e["status"] == "measured" && pm != "measured" && pm != "failed" {
            out.push(format!("- Displayed frames: {src} (Bench's own present capture)"));
        } else {
            out.push(format!("- Displayed frames: {src}; PresentMon {}; own ETW capture {}", why(&pc["presentmon"]), why(e)));
        }
    }
    if let Some(p) = r["run_summary"].get("presents").filter(|v| truthy(v)) {
        let modes: Vec<String> = p["modes"].as_object().into_iter().flatten().map(|(k, v)| format!("{k} {}", py_str(v))).collect();
        out.push(format!("- Presents (measured windows): {} presented, {} displayed, {} discarded, {} unknown; {}; present to screen ms (median / peak) {}",
            py_str(&p["presented"]), py_str(&p["displayed"]), py_str(&p["discarded"]), py_str(&p["unknown"]),
            if modes.is_empty() { "no mode".to_string() } else { modes.join(", ") }, stat(&p["display_latency_ms"], 2)));
    }
    // 1.0.19: what was measured and the warnings, never a validity verdict (owner, 2026-12-05:
    // "Bench warns; it does not invalidate"; only missing data is "not measured")
    out.push(measured_line(r));
    let n_flags = v["flags"].as_array().map(|a| a.len()).unwrap_or(0);
    out.push(if n_flags == 0 { "- Warnings: none".to_string() } else { format!("- Warnings and notes ({n_flags}):") });
    // shots an older Bench tagged (a tag only, still counted)
    let dropped: Vec<String> = v["dropped_shots"].as_array().into_iter().flatten()
        .map(|d| format!("{} ({})", py_str(&d["id"]), strs(&d["codes"]).join(", "))).collect();
    if !dropped.is_empty() {
        out.push(format!("  - shots with warnings (still counted): {}", dropped.join("; ")));
    }
    for fl in v["flags"].as_array().into_iter().flatten() {
        let seg = fl.get("segments").filter(|s| truthy(s)).map(|s| format!(" [{}]", strs(s).join(", "))).unwrap_or_default();
        out.push(format!("  - {} {}{}: {}", py_str(&fl["severity"]), py_str(&fl["code"]), seg, py_str(&fl["detail"])));
    }
    // loading: each phase's time and its measurements, apart from the shots (not measured says why, never 0)
    if let Some(ld) = run.get("loading").filter(|v| truthy(v)) {
        out.extend(loading_section(ld));
    }
    out.extend(["".into(), "## Frame times (measured segments)".into(), "".into(),
        "| segment | frames | mean ms | median | p95 | p99 | p99.9 | max | fps | 1% low | 0.1% low | >=50 | >=100 | >=250 | >=1000 | stutter/min |".into(),
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|".into()]);
    let segs: Vec<&Value> = r["segments"].as_array().into_iter().flatten().filter(|s| truthy(&s["measured"])).collect();
    let mut rows: Vec<(String, &Value)> = segs.iter().map(|s| (py_str(&s["id"]), &s["frame_time"])).collect();
    rows.push((run_row_label(r), &r["run_summary"]["frame_time"]));
    for (sid, ft) in rows {
        let h = &ft["hitches"];
        out.push(format!("| {sid} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |", py_str(&ft["frames"]), f(&ft["mean_ms"], 2),
            f(&ft["median_ms"], 2), f(&ft["p95_ms"], 2), f(&ft["p99_ms"], 2), f(&ft["p99_9_ms"], 2), f(&ft["max_ms"], 1), f(&ft["mean_fps"], 2),
            f(&ft["low_1pct_fps"], 2), f(&ft["low_0_1pct_fps"], 2), hitch(&h["ge_50ms"]), hitch(&h["ge_100ms"]), hitch(&h["ge_250ms"]), hitch(&h["ge_1000ms"]),
            f(&ft["stutter"]["per_minute"], 2)));
    }
    if !truthy(&src["exact"]) {
        out.push(String::new());
        out.push("Approximate: percentiles and lows are reconstructed from per-second summaries; '>=50' and '>=100' count frames strictly over the threshold; '>=' marks a lower bound.".into());
    }
    shot_tables(r, &mut out);
    let ps = &r["process_scope"];
    out.extend(["".into(), format!("## Process memory: pid {} {}, {}", py_str(&ps["pid"]), py_str(&ps["process_name"]), py_str(&ps["label"])), "".into(),
        "median / peak over each window, GiB".into(), "".into(),
        "| window | private commit | working set | private WS | hard faults (count, /s) | GPU dedicated | GPU shared |".into(),
        "|---|---|---|---|---|---|---|".into()]);
    let mut mrows: Vec<(String, &Value)> = segs.iter().map(|s| (py_str(&s["id"]), &s["memory"])).collect();
    mrows.push(("**run**".into(), &r["run_summary"]["memory"]));
    for (sid, m) in mrows {
        let hf = &m["hard_faults"];
        let hft = if hf["status"] != "measured" { "not measured".to_string() } else { format!("{}, {}", py_str(&hf["count"]), f(&hf["per_s"], 2)) };
        out.push(format!("| {sid} | {} | {} | {} | {hft} | {} | {} |", stat(&m["private_commit_gib"], 2), stat(&m["working_set_gib"], 2),
            stat(&m["private_working_set_gib"], 2), stat(&m["gpu_dedicated_gib"], 2), stat(&m["gpu_shared_gib"], 2)));
    }
    out.push(String::new());
    out.push("Paged-out bytes: not measured. Shared GPU memory is system RAM and is not added to the working set.".into());
    out.push(format!("Process CPU (% of all logical processors, median / peak): {}", stat(&r["run_summary"]["cpu"]["process_pct_of_all_logical"], 1)));
    if let Some(e) = r["run_summary"]["gpu"].get("process_engines").filter(|v| truthy(v)) {
        out.push(format!("Process GPU engines (% busy, median / peak): 3D {}, compute {}, copy {}, video decode {}, busiest {}",
            stat(&e["engine_3d_pct"], 1), stat(&e["compute_pct"], 1), stat(&e["copy_pct"], 1), stat(&e["video_decode_pct"], 1), stat(&e["busiest_pct"], 1)));
    }
    let hc = &r["host_context"];
    out.extend(["".into(), "## Host context (secondary: not the game's usage)".into(), "".into()]);
    if let Some(a) = hc.get("available_physical_mib") {
        out.push(format!("- Available physical memory, MiB (median / highest): {}", stat(a, 0)));
    }
    if let Some(a) = hc.get("host_cpu_pct") {
        out.push(format!("- Whole-machine CPU %: {}", stat(a, 1)));
    }
    for (k, s) in hc.get("disk_busy_pct").and_then(|v| v.as_object()).into_iter().flatten() {
        // 1.0.16: the window says why a shot's DISK_ACTIVITY can be far above it
        out.push(format!("- {} % busy over the whole measured run (median / peak; a shot's DISK_ACTIVITY is its own median): {}",
            crate::report::disk_label(k), stat(s, 1)));
    }
    out.push(format!("- Port memory-pressure events: {}", py_str(hc.get("layer_memory_pressure_events").unwrap_or(&Value::Null))));
    let bt = hc.get("before_test").cloned().unwrap_or(Value::Null);
    if bt.get("samples").map(truthy).unwrap_or(false) {
        out.push(format!("- Before the test ({} s): available RAM MiB median {}, lowest {}; CPU {} %; GPU memory in use MiB {}", py_str(&bt["window_s"]),
            py_str(&bt["available_physical_mib"]["median"]), py_str(&bt["available_physical_mib"]["lowest"]), stat(&bt["cpu_total_pct"], 1),
            stat(&bt["gpu_dedicated_in_use_mib"], 0)));
    } else {
        out.push("- Before the test: not measured".into());
    }
    out.extend(["".into(), "## Collectors".into(), "".into()]);
    for c in r.get("collectors").and_then(|v| v.as_array()).into_iter().flatten() {
        out.push(format!("- {}: {} ({}; {})", py_str(&c["name"]), py_str(&c["status"]), py_str(&c["implementation"]), py_str(&c["source"])));
    }
    let vid = &r["recording"]["video"];
    let mut line = format!("Recording: {}", vid.get("path").filter(|p| truthy(p)).map(py_str).unwrap_or_else(|| "none".into()));
    if vid.get("sha256").map(truthy).unwrap_or(false) {
        line += &format!(" (sha256 {}, {} bytes)", sh12(&vid["sha256"]), py_str(&vid["bytes"]));
    }
    if !vid.get("present").map(truthy).unwrap_or(false) {
        line += &format!(" - {}", vid.get("note").map(py_str).unwrap_or_else(|| "not present".into()));
    }
    out.push(String::new());
    out.push(line);
    let rec = &vid["recorder"];
    if rec.is_object() {
        out.push(format!("Video: {}x{} at {} fps, {} s, {} frames ({} dropped); recorder CPU {} % of one core{}",
            py_str(&rec["width"]), py_str(&rec["height"]), py_str(&rec["fps"]), f(&rec["duration_s"], 1), py_str(&rec["frames_written"]),
            py_str(&rec["frames_dropped"]), f(&json_mul(&rec["cpu_core_share"], 100.0), 1),
            if truthy(&rec["cost_high"]) { " (VIDEO_COST_HIGH)" } else { "" }));
    }
    let mut extra = vec![];
    if let Some(m) = vid.get("markers").filter(|m| truthy(m)) {
        extra.push(format!("markers {}", py_str(m)));
    }
    if let Some(st) = vid.get("stills").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
        extra.push(format!("{} stills in stills/", st.len()));
    }
    if let Some(c) = vid.get("contact_sheet").filter(|m| truthy(m)) {
        extra.push(format!("contact sheet {}", py_str(c)));
    }
    if !extra.is_empty() {
        out.push(format!("Video files: {}", extra.join(", ")));
    }
    out.join("\n") + "\n"
}

fn json_mul(v: &Value, k: f64) -> Value {
    v.as_f64().map(|x| serde_json::json!(x * k)).unwrap_or(Value::Null)
}

/// "indoor-static" -> "indoor static".
fn category_name(c: &str) -> String {
    c.replace('-', " ")
}

/// The run's frame-time row: "**run**", or "**run** (excluding streaming shots)" when its pooled
/// frames leave the streaming shots out ([`crate::report::excludes_streaming`]).
fn run_row_label(r: &Value) -> String {
    if crate::report::excludes_streaming(r) { format!("**run** ({})", crate::report::EXCLUDING_STREAMING) } else { "**run**".into() }
}

/// The category table (indoor/outdoor x static/moving, then the run) and one row per shot with its
/// name and traffic note, when the report has them (1.5.0 and later).
fn shot_tables(r: &Value, out: &mut Vec<String>) {
    let cats = &r["run_summary"]["categories"];
    if let Some(cm) = cats.as_object().filter(|m| !m.is_empty()) {
        out.extend(["".into(), "## Categories (measured shots, frames pooled per category)".into(), "".into(),
            "| category | shots | valid | measured s | frames | median ms | p95 | p99 | fps | 1% low | >=50 | >=100 | traffic shots |".into(),
            "|---|---|---|---|---|---|---|---|---|---|---|---|---|".into()]);
        let row = |name: String, shots: String, valid: String, secs: String, ft: &Value, traffic: String| {
            let h = &ft["hitches"];
            format!("| {name} | {shots} | {valid} | {secs} | {} | {} | {} | {} | {} | {} | {} | {} | {traffic} |", py_str(&ft["frames"]), f(&ft["median_ms"], 2),
                f(&ft["p95_ms"], 2), f(&ft["p99_ms"], 2), f(&ft["mean_fps"], 2), f(&ft["low_1pct_fps"], 2), hitch(&h["ge_50ms"]), hitch(&h["ge_100ms"]))
        };
        let n_traffic = |c: &Value| c["dynamic_content_shots"].as_array().map(|a| a.len()).unwrap_or(0);
        let shown = |n: usize| if n == 0 { "-".to_string() } else { n.to_string() };
        for (k, c) in cm {
            out.push(row(category_name(k), py_str(&c["shots_total"]), py_str(&c["shots_valid"]), f(&c["measured_s"], 1), &c["frame_time"], shown(n_traffic(c))));
        }
        let rs = &r["run_summary"];
        let all: usize = cm.values().map(n_traffic).sum();
        out.push(row(run_row_label(r), py_str(&rs["shots_total"]), py_str(&rs["shots_valid"]), f(&rs["window_s"], 1), &rs["frame_time"], shown(all)));
    }
    let shots: Vec<&Value> = r["shots"].as_array().into_iter().flatten().filter(|s| s.get("category").is_some()).collect();
    if shots.is_empty() {
        return;
    }
    out.extend(["".into(), "## Shots".into(), "".into(),
        "| # | shot | category | valid | median ms | p95 | p99 | fps | 1% low | flags | note |".into(),
        "|---|---|---|---|---|---|---|---|---|---|---|".into()]);
    for (i, s) in shots.iter().enumerate() {
        let ft = &s["frame_time"];
        let title = s.get("title").filter(|t| truthy(t)).map(py_str).unwrap_or_else(|| py_str(&s["id"]));
        let flags = strs(&s["flags"]);
        let note = match s["dynamic_content"].as_str() {
            Some("traffic") => "traffic: passing vehicles, higher run-to-run variance".to_string(),
            Some(d) => format!("{d}: higher run-to-run variance"),
            None => String::new(),
        };
        out.push(format!("| {} | {title} (`{}`) | {} | {} | {} | {} | {} | {} | {} | {} | {note} |", i + 1, py_str(&s["id"]),
            category_name(&py_str(&s["category"])), if truthy(&s["valid"]) { "yes" } else { "NO" }, f(&ft["median_ms"], 2), f(&ft["p95_ms"], 2),
            f(&ft["p99_ms"], 2), f(&ft["mean_fps"], 2), f(&ft["low_1pct_fps"], 2), if flags.is_empty() { "-".into() } else { flags.join(", ") }));
    }
    if shots.iter().any(|s| s["dynamic_content"].as_str() == Some("traffic")) {
        out.push(String::new());
        out.push("Traffic: shots marked traffic film the road, where vehicles pass at random; their frame times vary more from run to run than the other shots'.".into());
    }
}

// ---------------------------------------------------------------- compare

pub const FRAME_NOISE_MS: f64 = 2.0;
pub const FRAME_NOISE_PCT: f64 = 3.0;
pub const MEM_NOISE_GIB: f64 = 0.5;
pub const MEM_NOISE_PCT: f64 = 10.0;
const FRAME_METRICS: [(&str, &str); 6] = [("mean_ms", "lower"), ("median_ms", "lower"), ("p95_ms", "lower"), ("p99_ms", "lower"), ("mean_fps", "higher"), ("low_1pct_fps", "higher")];
const MEM_METRICS: [(&str, &str); 5] = [("private_commit_gib", "lower"), ("private_working_set_gib", "info"), ("working_set_gib", "info"), ("gpu_dedicated_gib", "lower"), ("gpu_shared_gib", "lower")];

fn verdict(a: Option<f64>, b: Option<f64>, better: &str, abs_floor: f64, pct_floor: f64, fps: bool) -> String {
    let (Some(a), Some(b)) = (a, b) else { return "n/a".into() };
    let d = b - a;
    let pct = if a != 0.0 { 100.0 * d / a } else { 0.0 };
    let small = if fps {
        if a == 0.0 || b == 0.0 {
            return "n/a".into();
        }
        let (am, bm) = (1000.0 / a, 1000.0 / b);
        (bm - am).abs() < abs_floor || (100.0 * (bm - am) / am).abs() < pct_floor
    } else {
        d.abs() < abs_floor || pct.abs() < pct_floor
    };
    if better == "info" {
        return "information only".into();
    }
    if small {
        return "within noise".into();
    }
    let good = if better == "lower" { d < 0.0 } else { d > 0.0 };
    if good { "candidate better".into() } else { "candidate worse".into() }
}

fn row(name: &str, a: &Value, b: &Value, verdict: &str, nd: usize) -> String {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => {
            let d = y - x;
            let pct = if x != 0.0 { format!("{:+.1}%", 100.0 * d / x) } else { "n/a".into() };
            format!("| {name} | {} | {} | {:+.*} | {pct} | {verdict} |", fixed(x, nd), fixed(y, nd), nd, d)
        }
        _ => format!("| {name} | {} | {} | n/a | n/a | {verdict} |", if a.is_null() { "n/a".into() } else { py_str(a) }, if b.is_null() { "n/a".into() } else { py_str(b) }),
    }
}

/// " (base, settings abcdef123456)" or " (custom from <base> <version>, settings ...)"; empty before 1.5.0.
pub fn preset_note(run: &Value) -> String {
    let p = &run["preset"];
    if p.get("kind").is_none() {
        return String::new();
    }
    let h: String = py_str(&p["settings_hash"]).chars().take(12).collect();
    if is_closest(p) {
        return format!(" ({}, {}: not exact PortWatch, settings {h})", crate::portwatch::CLOSEST_LABEL, crate::portwatch::NOT_EXACT.to_lowercase());
    }
    if p["kind"] == "base" {
        return format!(" (base, settings {h})");
    }
    match p.get("based_on").filter(|b| !b.is_null()) {
        Some(b) => format!(" (custom from {} {}, settings {h})", py_str(&b["name"]), py_str(&b["version"])),
        None => format!(" (custom, settings {h})"),
    }
}

/// A closest-PortWatch run's preset (`match` "closest"): never an exact PortWatch result.
fn is_closest(p: &Value) -> bool {
    p.get("match").and_then(|v| v.as_str()) == Some("closest")
}

/// The full list of a closest-PortWatch run's mismatches, for the summary (empty otherwise).
pub fn closest_lines(run: &Value) -> Vec<String> {
    let p = &run["preset"];
    if !is_closest(p) {
        return vec![];
    }
    let ms: Vec<crate::portwatch::Mismatch> = serde_json::from_value(p["mismatches"].clone()).unwrap_or_default();
    let mut out = vec![format!("- **{} ({})**: this port can't run PortWatch exactly; the run used the closest settings it supports \
                               (flag {}), so the score is not a PortWatch result:", crate::portwatch::CLOSEST_LABEL, crate::portwatch::NOT_EXACT,
                               crate::portwatch::FLAG_CLOSEST)];
    for m in &ms {
        out.push(format!("  - {}: {}", m.short(), m.why));
    }
    out
}

/// Setting names before 1.5.0, read as today's.
fn new_key(k: &str) -> &str {
    match k {
        "frame_generation" => "framegen",
        "frame_generation_type" => "framegen_type",
        _ => k,
    }
}

fn preset_text(p: &Value) -> String {
    let kind = p.get("kind").map(py_str).unwrap_or_else(|| "kind not recorded".into());
    let kind = if is_closest(p) { format!("{kind} (closest, not exact)") } else { kind };
    let hash = p.get("settings_hash").map(|h| format!(" (settings {})", py_str(h).chars().take(12).collect::<String>())).unwrap_or_default();
    format!("{kind} {} {}{hash}", py_str(&p["id"]), py_str(&p["version"]))
}

/// Presets: equal settings hashes are directly comparable (same base preset: like for like);
/// different presets or hashes are warned about. Reports before 1.5.0 carry no hash.
pub fn preset_caveats(ra: &Value, rb: &Value) -> Vec<String> {
    let (pa, pb) = (&ra["preset"], &rb["preset"]);
    let (ha, hb) = (pa.get("settings_hash"), pb.get("settings_hash"));
    // a closest-PortWatch run is never like for like with an exact one (whatever its settings hash)
    if is_closest(pa) != is_closest(pb) {
        return vec![format!("not like for like: A {} vs B {} - a closest run is not an exact PortWatch result", preset_text(pa), preset_text(pb))];
    }
    if let (Some(ha), Some(hb)) = (ha, hb) {
        let same_name = pa["id"] == pb["id"];
        let h12: String = py_str(ha).chars().take(12).collect();
        if ha == hb {
            if same_name && pa["kind"] == "base" && pb["kind"] == "base" {
                return vec![format!("same base preset {} (settings {h12}): directly comparable", py_str(&pa["id"]))];
            }
            if same_name && pa["kind"] == pb["kind"] {
                return vec![format!("same {} preset {} and settings (settings {h12})", py_str(&pa["kind"]), py_str(&pa["id"]))];
            }
            return vec![format!("different presets with the same settings: A {} vs B {}", preset_text(pa), preset_text(pb))];
        }
        return vec![format!("different preset settings: A {} vs B {} - not like for like", preset_text(pa), preset_text(pb))];
    }
    let mut out = vec![];
    if ha.is_some() || hb.is_some() {
        out.push(format!("presets: A {} vs B {}; one report predates preset kinds and hashes (1.5.0)", preset_text(pa), preset_text(pb)));
    }
    let major = |v: &Value| py_str(v).split('.').next().unwrap_or("").to_string();
    if pa["id"] != pb["id"] {
        out.push(format!("different preset: {} vs {} - not comparable", py_str(&pa["id"]), py_str(&pb["id"])));
    } else if major(&pa["version"]) != major(&pb["version"]) {
        out.push(format!("preset major versions differ ({} vs {}) - not comparable", py_str(&pa["version"]), py_str(&pb["version"])));
    } else if pa["sha256"] != pb["sha256"] {
        out.push("preset files differ (same id and major version)".into());
    }
    out
}

/// Two runs' shot sets (the short run, or every shot of the path): equal sets compare as usual;
/// different sets never compare as equal (owner, 2026-12-05: the short run "results compare only
/// with other short runs"), so the run's totals are not compared and this says why.
pub fn shot_set_caveat(ra: &Value, rb: &Value) -> Option<String> {
    let (sa, sb) = (crate::defs::shot_set_id(ra), crate::defs::shot_set_id(rb));
    let words = |r: &Value| crate::defs::shot_set_of(r).and_then(crate::defs::shot_set_words).unwrap_or_else(|| "full run (every shot)".into());
    let shots = |r: &Value| crate::defs::shot_set_of(r).map(|s| s["shots"].clone());
    if sa != sb {
        return Some(format!("different shot sets: A {} vs B {} - not comparable: the run totals are left out, only the shots both measured are shown", words(ra), words(rb)));
    }
    // the same set name with other shots (an edited set file): not like for like either
    if shots(ra) != shots(rb) {
        return Some(format!("shot set {sa} differs between the runs (other shots) - not comparable: the run totals are left out"));
    }
    None
}

pub fn caveats(a: &Value, b: &Value) -> Vec<String> {
    let mut out = vec![];
    let (ra, rb) = (&a["run"], &b["run"]);
    out.extend(shot_set_caveat(ra, rb));
    for k in ["scenario", "path"] {
        let major = |v: &Value| py_str(v).split('.').next().unwrap_or("").to_string();
        if ra[k]["id"] != rb[k]["id"] {
            out.push(format!("different {k}: {} vs {} - not comparable", py_str(&ra[k]["id"]), py_str(&rb[k]["id"])));
        } else if major(&ra[k]["version"]) != major(&rb[k]["version"]) {
            out.push(format!("{k} major versions differ ({} vs {}) - not comparable", py_str(&ra[k]["version"]), py_str(&rb[k]["version"])));
        } else if ra[k]["sha256"] != rb[k]["sha256"] {
            out.push(format!("{k} files differ (same id and major version)"));
        }
    }
    out.extend(preset_caveats(ra, rb));
    let norm = |v: &Value| -> serde_json::Map<String, Value> {
        v.as_object().into_iter().flatten().map(|(k, x)| (new_key(k).to_string(), x.clone())).collect()
    };
    let (ea, eb) = (norm(&a["provenance"]["effective_settings"]), norm(&b["provenance"]["effective_settings"]));
    let diff: Vec<String> = ea.iter().filter(|(k, v)| *k != "matches_preset" && *k != "mismatches" && !crate::pyfmt::py_eq(v, eb.get(*k).unwrap_or(&Value::Null)))
        .map(|(k, v)| format!("{k} {} vs {}", py_repr(v), py_repr(eb.get(k).unwrap_or(&Value::Null)))).collect();
    if !diff.is_empty() {
        out.push(format!("effective settings differ: {}", diff.join(", ")));
    }
    if !truthy(&a["frame_time_source"]["exact"]) || !truthy(&b["frame_time_source"]["exact"]) {
        out.push("at least one side has approximate frame times (per-second summaries): compare medians and means only".into());
    }
    for (side, r) in [("A", a), ("B", b)] {
        if !truthy(&r["validity"]["valid"]) {
            let inv = |wide: bool| -> Vec<String> { r["validity"]["flags"].as_array().into_iter().flatten()
                .filter(|f| f["severity"] == "invalid" && (!wide || !f.get("segments").map(truthy).unwrap_or(false))).map(|f| py_str(&f["code"])).collect() };
            // the run-wide reasons (shot flags only drop shots); a report from before 2026-12-04: every invalid code
            let codes = Some(inv(true)).filter(|c| !c.is_empty()).unwrap_or_else(|| inv(false));
            // 1.0.19: a report from an older Bench; worded as its warnings, not a verdict
            out.push(format!("{side} has warnings an older Bench counted against the run: {}", codes.join(", ")));
        }
    }
    out.push("one run per side: a 'candidate' difference needs repeated alternating runs (A B B A) before it is established".into());
    out
}

pub fn compare(a: &Value, b: &Value) -> String {
    let mut out = vec![format!("# Compare: A {} vs B {}", py_str(&a["run"]["run_id"]), py_str(&b["run"]["run_id"])), "".into(), "## Caveats".into(), "".into()];
    out.extend(caveats(a, b).into_iter().map(|c| format!("- {c}")));
    let empty = vec![];
    let segs_b = b["segments"].as_array().unwrap_or(&empty);
    let mut pairs: Vec<(String, Value, Option<Value>)> = a["segments"].as_array().unwrap_or(&empty).iter().filter(|s| truthy(&s["measured"]))
        .map(|s| (py_str(&s["id"]), s.clone(), segs_b.iter().find(|x| x["id"] == s["id"]).cloned())).collect();
    let rs = |r: &Value| serde_json::json!({"frame_time": r["run_summary"]["frame_time"], "memory": r["run_summary"]["memory"]});
    // a short run against a full one: the run's totals are over different shots, never set side by side
    let same_set = shot_set_caveat(&a["run"], &b["run"]).is_none();
    if same_set {
        pairs.push(("run".into(), rs(a), Some(rs(b))));
    }
    for (sid, sa, sb) in pairs {
        out.extend(["".into(), format!("## {sid}"), "".into()]);
        let Some(sb) = sb else {
            out.push("missing in B".into());
            continue;
        };
        out.push("| metric | A | B | B-A | % | verdict |".into());
        out.push("|---|---|---|---|---|---|".into());
        for (k, better) in FRAME_METRICS {
            let (va, vb) = (&sa["frame_time"][k], &sb["frame_time"][k]);
            out.push(row(k, va, vb, &verdict(va.as_f64(), vb.as_f64(), better, FRAME_NOISE_MS, FRAME_NOISE_PCT, k.ends_with("fps")), 2));
        }
        for t in ["ge_50ms", "ge_100ms", "ge_250ms"] {
            let (ha, hb) = (&sa["frame_time"]["hitches"][t], &sb["frame_time"]["hitches"][t]);
            out.push(format!("| hitches {t} | {} | {} | | | count ({} / {}) |", py_str(&ha["count"]), py_str(&hb["count"]), py_str(&ha["bound"]), py_str(&hb["bound"])));
        }
        for (k, better) in MEM_METRICS {
            let (va, vb) = (&sa["memory"][k]["median"], &sb["memory"][k]["median"]);
            out.push(row(&format!("{k} median"), va, vb, &verdict(va.as_f64(), vb.as_f64(), better, MEM_NOISE_GIB, MEM_NOISE_PCT, false), 3));
        }
    }
    out.join("\n") + "\n"
}

/// The summary's Loading section from the report's `run.loading` (1.6.0): each phase's time and
/// its measurements, apart from the shots (not measured says why, never 0), and the shader warm-up.
pub fn loading_section(ld: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let m = |x: &Value, k: &str, nd: usize| if x["status"] == "measured" { f(&x[k], nd) } else { "n/m".into() };
    let mp = |x: &Value, nd: usize| if x["status"] == "measured" { format!("{} / {}", f(&x["median"], nd), f(&x["peak"], nd)) } else { "n/m".into() };
    out.extend(["".into(), "## Loading (load times and loading performance, not the shots' frame times)".into(), "".into(),
        "| phase | seconds | frames | mean ms | p95 | p99 | >=100 | >=250 | >=1000 | longest ms | commit GiB med / peak | WS GiB med / peak | private WS GiB med / peak | hard faults | process CPU % med / peak | busiest core % med / peak | GPU % med / peak | VRAM GiB dedicated / shared peak | disk read MiB/s med / peak | MiB read | compile lines (with compiles) | max being made |".into(),
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|".into()]);
    let mut missing = vec![];
    for p in ld["phases"].as_array().into_iter().flatten() {
        if p["status"] != "measured" {
            out.push(format!("| {} | n/m |{}", py_str(&p["label"]), " n/m |".repeat(20)));
            missing.push(format!("{}: {}", py_str(&p["label"]), py_str(&p["reason"])));
            continue;
        }
        let st = &p["stats"];
        let (ft, mem, cpu, gpu, io, c) = (&st["frame_time"], &st["memory"], &st["cpu"], &st["gpu"], &st["disk_read"], &st["compiles"]);
        let vram = if gpu["dedicated_gib"]["status"] == "measured" || gpu["shared_gib"]["status"] == "measured" {
            format!("{} / {}", m(&gpu["dedicated_gib"], "peak", 2), m(&gpu["shared_gib"], "peak", 2))
        } else { "n/m".into() };
        let gpu_pct = if gpu["utilisation_pct"]["status"] == "measured" { mp(&gpu["utilisation_pct"], 0) } else { mp(&gpu["process_busiest_engine_pct"], 0) };
        out.push(format!("| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {vram} | {} | {} | {} | {} |",
            py_str(&p["label"]), f(&p["s"], 1), m(ft, "frames", 0), m(ft, "mean_ms", 1), m(ft, "p95_ms", 1), m(ft, "p99_ms", 1), m(ft, "ge_100ms", 0),
            m(ft, "ge_250ms", 0), m(ft, "ge_1000ms", 0), m(ft, "longest_ms", 0), mp(&mem["private_commit_gib"], 2), mp(&mem["working_set_gib"], 2),
            mp(&mem["private_working_set_gib"], 2), m(&st["hard_faults"], "count", 0), mp(&cpu["process_pct_of_all_logical"], 0),
            mp(&cpu["host_busiest_core_pct"], 0), gpu_pct, if io["status"] == "measured" { format!("{} / {}", f(&io["mib_per_s_median"], 1), f(&io["mib_per_s_peak"], 1)) } else { "n/m".into() },
            m(io, "total_mib", 0), if c["status"] == "measured" { format!("{} ({})", py_str(&c["lines"]), py_str(&c["lines_with_compiles"])) } else { "n/m".into() },
            m(c, "max_being_made", 0)));
    }
    out.push(String::new());
    let tot: Vec<String> = ld["totals"].as_array().into_iter().flatten().map(|t| format!("{} {}", py_str(&t["label"]).to_lowercase(),
        if t["status"] == "measured" { format!("{} s", f(&t["s"], 1)) } else { "not measured".into() })).collect();
    out.push(format!("Totals: {}.", tot.join("; ")));
    let pr = if ld["title_presses"].is_null() { "not recorded".to_string() } else { py_str(&ld["title_presses"]) };
    out.push(format!("Shader cache at launch: {} (load times compare only between equal cache states); title presses: {pr}. n/m = not measured.",
        py_str(&ld["shader_cache_at_launch"])));
    if !missing.is_empty() {
        out.push(format!("Not measured: {}.", missing.join("; ")));
    }
    let w = &ld["warmup"];
    if w.is_object() {
        let pass = py_str(&w["pass"]);
        if w["status"] == "measured" {
            let c = &w["compiles"];
            let comp = if c["status"] == "measured" {
                let made = if c["made_total"].is_number() { format!(", {} made", f(&c["made_total"], 0)) } else { String::new() };
                let rate = if c["peak_rate_per_s"].is_number() { format!(", up to {} made per second", f(&c["peak_rate_per_s"], 1)) } else { String::new() };
                format!("up to {} pipelines being made{rate}{made} ({})", f(&c["max_being_made"], 0), py_str(&c["source"]))
            } else {
                format!("compiles not measured: {}", py_str(&c["reason"]))
            };
            let drain = match (w["drain_s"].as_f64(), w["drained"].as_bool()) {
                (Some(_), Some(true)) => format!(", then {} s until the compiles finished", f(&w["drain_s"], 1)),
                (Some(_), Some(false)) => format!(", then {} s waiting for the compiles (given up, {} still being made)", f(&w["drain_s"], 1), py_str(&c["being_made_at_end"])),
                _ => String::new(),
            };
            out.push(format!("Shader warm-up ({pass}): {} s from the first world frame (route {} s{drain}); {comp}.",
                f(&w["duration_s"], 1), f(&w["route_s"], 1)));
        } else {
            out.push(format!("Shader warm-up ({pass}): not measured: {}.", py_str(&w["reason"])));
        }
    }
    out
}

#[cfg(test)]
mod settings_line_tests {
    use super::settings_line;
    use serde_json::json;

    const KEYS: [&str; 9] = ["console_profile", "output_resolution", "upscaler", "upscaler_mode", "framegen", "framegen_type", "ray_tracing", "frame_cap_fps", "window_mode"];

    /// A port without a settings read-back (Darner, longroad): the line printed "None, None, ...
    /// (DIFFERS: )" up to 1.0.17.
    #[test]
    fn nothing_read_back_says_so_and_gives_the_request() {
        let mut eff: serde_json::Map<String, serde_json::Value> = KEYS.iter().map(|k| (k.to_string(), json!(null))).collect();
        eff.insert("matches_requested".into(), json!(null));
        eff.insert("mismatches".into(), json!([]));
        let asked = json!({"console_profile": "series-x", "output_resolution": "3840x2160", "upscaler": "dlss", "upscaler_mode": "quality",
            "framegen": "off", "frame_cap_fps": 0, "window_mode": "windowed"});
        let line = settings_line(&json!(eff), &asked);
        assert_eq!(line, "- Settings: not read back from this run, so not checked; asked for: series-x, 3840x2160, dlss quality, framegen off, cap none, windowed");
        assert_eq!(settings_line(&json!(eff), &json!(null)), "- Settings: not read back from this run, so not checked");
    }

    #[test]
    fn a_partial_read_back_never_prints_none_or_an_empty_differs() {
        let eff = json!({"console_profile": "series-x", "output_resolution": null, "upscaler": "dlss", "upscaler_mode": null,
            "framegen": null, "frame_cap_fps": null, "window_mode": "windowed", "matches_requested": true, "mismatches": []});
        let line = settings_line(&eff, &json!({}));
        assert_eq!(line, "- Settings used: series-x, output resolution not read back, dlss mode not read back, framegen not read back, cap not read back, windowed (as requested)");
    }
}
