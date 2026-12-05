// SPDX-License-Identifier: GPL-3.0-or-later
//! End to end through the real Service: `start_run` against bench-win's test-only `fake_game` (a
//! stand-in for "layer + game": hidden window, play log with stats lines, per-frame CSV, key file,
//! camera block, pipeline cache on close). Never the real game, never a real port, never a
//! visible window, no desktop input. The standard path is scaled to 10 % of its length.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[test]
fn start_run_end_to_end_against_the_fake_game() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(d, 0.1);
    let path: Value = serde_json::from_str(&std::fs::read_to_string(defs.join("paths/fake-standard.json")).unwrap()).unwrap();
    let poses: Vec<String> = path["poses"].as_object().unwrap().keys().cloned().collect();
    let cmap = camera_map(d, &poses);
    let home = d.join("home");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    write(&home.join("config.toml"), format!(
        "[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n\n[scout]\nenabled = true\ndirections = 2\ndistances_m = [15]\nlooks = [\"back\"]\nhold_s = 1\nmove_s = 2\n\n[collectors]\nnvidia_smi_path = \"{tool}\"\npresentmon_path = \"{tool}\"\n",
        fwd(&d.join("cache")), fwd(&d.join("saves")), fwd(&cmap), tool = fwd(&fake_game_exe())));
    let svc = RealService::with(home, TestOptions {
        legacy_layout: true,
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        ..Default::default()
    });

    let det = svc.detect_layer(&layer).unwrap();
    assert_eq!(det.profile_id, "victory", "{det:?}");
    assert_ne!(det.support.level, SupportLevel::Unsupported, "{det:?}");
    let cache = svc.check_shader_cache(&layer, &game, "series-x-default", &Overrides::new()).unwrap();
    assert_eq!(cache.state, CacheState::Cold, "{cache:?}");

    let mut req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: true, video: true, evidence_screenshot: true, warmup: WarmupMode::Ask, advanced: AdvancedSettings::default(), port_env: Overrides::new() };
    // Run never warms shaders by itself (owner, 2026-12-04): with a cold cache and nothing chosen,
    // Run is refused before anything starts (the launcher shows its dialog instead)
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    let e = svc.start_run(req.clone(), sink.clone()).unwrap_err();
    assert_eq!(e.code, "cache-not-warm", "{e:?}");
    assert!(std::fs::read_dir(d.join("out")).map(|r| r.count() == 0).unwrap_or(true), "nothing started");
    // Warm shaders and run: the warm-up, then the measured pass in the same game process
    req.warmup = WarmupMode::WarmThenMeasure;
    let req2 = req.clone();
    let h = svc.start_run(req.clone(), sink.clone()).unwrap();
    let r = rx.recv_timeout(Duration::from_secs(240)).expect("run finished");
    assert_eq!(r.run_id, h.run_id);
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let report_path = PathBuf::from(r.report_path.clone().unwrap());
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(rep["schema"], "gtavi-bench/report/1.6.0");
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());
    let runs: Vec<String> = std::fs::read_dir(d.join("out")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(runs.iter().filter(|n| n.ends_with("-warmup")).count(), 0, "no separate warm-up run: {runs:?}");
    // one overall bar (owner, 2026-12-04): never back, 0..1, the warm-up part labelled "not measured"
    // and only the measured part "measured, don't touch the game"
    {
        let progress = sink.progress.lock().unwrap();
        let overall: Vec<f64> = progress.iter().filter_map(|p| p.overall_fraction).collect();
        assert!(!overall.is_empty(), "no overall progress");
        assert!(overall.iter().all(|f| (0.0..=1.0).contains(f)), "{overall:?}");
        assert!(overall.windows(2).all(|w| w[1] >= w[0] - 1e-9), "the bar went back: {overall:?}");
        assert!(overall.iter().any(|f| *f < 0.5) && overall.iter().any(|f| *f >= 0.5), "both parts shown: {overall:?}");
        assert!(progress.iter().all(|p| p.warmup_fraction.is_none()), "one bar: no separate warm-up fraction");
        let texts: Vec<String> = progress.iter().flat_map(|p| p.lines.iter().map(|l| l.text.clone())).collect();
        assert!(texts.iter().any(|t| t.contains("warm-up, not measured")), "{texts:?}");
        assert!(texts.iter().any(|t| t.contains("measured, don't touch the game")), "{texts:?}");
        assert!(texts.iter().any(|t| t.starts_with("Progress: ")), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("NaN") || t.contains("inf")), "{texts:?}");
        // while the warm-up runs, the lines never say measured
        for p in progress.iter().filter(|p| p.overall_fraction.is_some_and(|f| f < 0.5)) {
            assert!(!p.lines.iter().any(|l| l.text.contains("measured, don't touch")), "{:?}", p.lines);
        }
    }
    let mdir = report_path.parent().unwrap().to_path_buf();
    let mev = std::fs::read_to_string(mdir.join("events.jsonl")).unwrap();
    assert_eq!(warmup_decision(&mev), (Some("cold".into()), Some("warm-then-measure".into()), Some(false), Some(false)), "{mev}");
    // one game process: one launch, the warm-up route, back to the start, then the measured pass
    let evs: Vec<Value> = mev.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect();
    assert_eq!(evs.iter().filter(|e| e["event"] == "launch").count(), 1, "one launch: {mev}");
    let phases: Vec<&str> = evs.iter().filter(|e| e["event"] == "warm-then-measure").filter_map(|e| e["phase"].as_str()).collect();
    assert_eq!(phases, ["warm-up route start", "warm-up done", "measured pass start"], "{mev}");
    assert!(mev.contains("\"event\":\"warmup-drain\""), "{mev}");
    // the estimate's parts from the start: the warm-up route and the way back to the start counted
    let plan = evs.iter().find(|e| e["event"] == "eta-plan" && e["phase"] == "start").unwrap_or_else(|| panic!("eta-plan start: {mev}"));
    assert!(plan["total_s"].as_f64().is_some_and(|t| t > 0.0), "{plan}");
    assert!(plan["parts"]["warmup_after_ready_s"].as_f64().is_some(), "{plan}");
    assert!(plan["parts"]["return_to_start_s"].as_f64().is_some(), "{plan}");
    assert!(plan["warmup_expected"]["basis"].is_string(), "{plan}");
    assert!(evs.iter().filter(|e| e["event"] == "eta-plan" && e["phase"] == "step").count() >= 3, "eta-plan steps: {mev}");
    let rj: Value = serde_json::from_str(&std::fs::read_to_string(mdir.join("run.json")).unwrap()).unwrap();
    assert_eq!(rj["warm_then_measure"], true, "{rj}");
    let w = &rj["warm_then_measure_warmup"];
    assert_eq!(w["same_process"], true, "{w}");
    assert!(w["warmup_s"].as_f64().unwrap() > 0.0, "{w}");
    // only the measured pass is in the markers: t0 once, every shot once
    let mk0 = std::fs::read_to_string(mdir.join("markers.jsonl")).unwrap();
    assert_eq!(mk0.lines().filter(|l| l.contains("\"event\":\"t0\"")).count(), 1, "{mk0}");
    // the report says so
    let flags = rep["validity"]["flags"].to_string();
    assert!(flags.contains("WARM_THEN_MEASURE"), "{flags}");
    assert_eq!(rep["shader_cache"]["warm_then_measure"]["same_process"], true, "{}", rep["shader_cache"]);
    assert!(rep["shader_cache"]["warm_then_measure"]["note"].as_str().unwrap().contains("measured after a warm-up in the same process"));
    let mw = &rep["run"]["loading"]["warmup"];
    assert_eq!(mw["pass"], "a warm-up in the same game process, just before this measured pass", "{mw}");
    let summary = bench_core::summarize::summarize(&rep);
    assert!(summary.contains("Measured after a warm-up in the same process"), "{summary}");
    // the shot counter counts the path's shots (the scouting survey is not a shot)
    let path_shots = path["shots"].as_array().unwrap();
    assert_eq!(rep["run_summary"]["shots_total"].as_u64(), Some(path_shots.len() as u64));
    assert_eq!(rep["shots"].as_array().unwrap().len(), path_shots.len());
    assert!(rep["run_summary"]["shots_valid"].as_u64().unwrap() >= path_shots.len() as u64 / 2, "{}", rep["run_summary"]);
    // every shot played at its planned time, the whole timeline within its fixed length
    let flags_now = rep["validity"]["flags"].to_string();
    assert!(!flags_now.contains("SEGMENT_TIMING_DEVIATION") && !flags_now.contains("SEGMENT_INCOMPLETE"), "{flags_now}");
    assert!(!flags_now.contains("CAPABILITY_MISSING"), "the tool's own path player plays the moves (defect 18): {flags_now}");
    assert_eq!(rep["run_summary"]["timeline_s"], path["fixed_length_s"]);
    let mk = std::fs::read_to_string(report_path.parent().unwrap().join("markers.jsonl")).unwrap();
    for sh in path_shots {
        let id = sh["id"].as_str().unwrap();
        let end = mk.lines().find(|l| l.contains(&format!("\"event\":\"segment-end\",\"id\":\"{id}\""))).unwrap_or_else(|| panic!("{id} not played: {mk}"));
        assert!(end.contains("\"complete\":true"), "{end}");
    }
    // per-category summaries (indoor/outdoor x static/moving); the traffic shots carry their note
    let cats = &rep["run_summary"]["categories"];
    let mut counted = 0;
    // the categories the path has (the 12-shot standard has no indoor-static shot)
    for c in ["indoor-static", "indoor-moving", "outdoor-static", "outdoor-moving"] {
        if !path_shots.iter().any(|s| s["category"] == c) {
            continue;
        }
        let n = cats[c]["shots_total"].as_u64().unwrap();
        assert!(n >= 1, "{c}: {cats}");
        assert!(cats[c]["frame_time"]["frames"].as_u64().unwrap() > 30 * n, "{c}: {cats}");
        counted += n;
    }
    let four = ["indoor-static", "indoor-moving", "outdoor-static", "outdoor-moving"];
    assert_eq!(counted, path_shots.iter().filter(|s| four.iter().any(|c| s["category"] == *c)).count() as u64);
    for sh in path_shots.iter().filter(|s| s.get("dynamic_content").is_some()) {
        let row = rep["shots"].as_array().unwrap().iter().find(|r| r["id"] == sh["id"]).unwrap();
        assert_eq!(row["dynamic_content"], "traffic", "{}", row["id"]);
    }
    // the warm-up pass's settle ends at the readiness gate, or earlier once the world is drawn and
    // quiet (bench_core::warmskip::world_quiet): which comes first is timing (a slow CI runner
    // reached the quiet end first), both are the automatic detector
    let method = rep["run"]["readiness"]["method"].as_str().unwrap_or("");
    assert!(method == "automatic" || method == "warmup-quiet", "{}", rep["run"]["readiness"]);
    assert_eq!(rep["run"]["exit"]["graceful"], true, "{}", rep["run"]["exit"]);
    for s in rep["shots"].as_array().unwrap() {
        assert!(s["frame_time"]["frames"].as_u64().unwrap() > 30, "{}", s["id"]);
        assert!(s.get("framegen").is_some());
    }
    assert!(rep["run_summary"].get("framegen").is_some());
    let events = std::fs::read_to_string(report_path.parent().unwrap().join("events.jsonl")).unwrap();
    // which shot each raw row belongs to: segment/shot/role columns in frames.csv and the sampler
    // CSVs; a row inside a shot's played window carries that shot
    let run_dir = report_path.parent().unwrap();
    let rj: Value = serde_json::from_str(&std::fs::read_to_string(run_dir.join("run.json")).unwrap()).unwrap();
    let origin = rj["clock"]["frames_epoch_origin_s"].as_f64().expect("the frame log's clock origin");
    let windows: Vec<(String, f64, f64)> = path_shots.iter().map(|sh| {
        let id = sh["id"].as_str().unwrap().to_string();
        let t = |ev: &str| mk.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|m| m["event"] == ev && m["id"].as_str() == Some(id.as_str())).and_then(|m| m["t"].as_f64()).unwrap();
        let (a, b) = (t("segment-start"), t("segment-end"));
        (id, a, b)
    }).collect();
    for (file, time_col) in [("procmem.csv", "epoch"), ("host.csv", "epoch"), ("frames.csv", "")] {
        let text = std::fs::read_to_string(run_dir.join(file)).unwrap();
        let head: Vec<&str> = text.lines().next().unwrap().split(',').collect();
        assert_eq!(&head[head.len() - 4..], ["segment", "shot", "role", "phase"], "{file}: {head:?}");
        let mut inside = 0;
        for l in text.lines().skip(1).filter(|l| !l.trim().is_empty()) {
            let c: Vec<&str> = l.split(',').collect();
            let get = |n: &str| c[head.iter().position(|h| *h == n).unwrap()];
            let t: f64 = if time_col.is_empty() { origin + get("elapsed_ms").parse::<f64>().unwrap() / 1000.0 } else { get(time_col).parse().unwrap() };
            // 0.2 s from each played boundary (planned and played times differ by a few ms)
            if let Some((id, _, _)) = windows.iter().find(|(_, a, b)| t > a + 0.2 && t < b - 0.2) {
                assert_eq!((get("segment"), get("shot"), get("role")), (id.as_str(), id.as_str(), "measure"), "{file}: {l}");
                inside += 1;
            }
        }
        assert!(inside > 0, "{file}: no row inside a shot");
    }
    // loading: the samplers run from the launch, so the loading phases have their rows and figures
    let pm = std::fs::read_to_string(run_dir.join("procmem.csv")).unwrap();
    assert!(pm.lines().skip(1).any(|l| l.ends_with(",first_world_frame_to_ready") || l.ends_with(",press_to_first_world_frame")), "{pm}");
    let ld = &rep["run"]["loading"];
    let ph = |id: &str| ld["phases"].as_array().unwrap().iter().find(|p| p["id"] == id).cloned().unwrap();
    for id in ["launch_to_window", "window_to_title", "press_to_first_world_frame", "first_world_frame_to_ready"] {
        assert_eq!(ph(id)["status"], "measured", "{id}: {ld}");
        assert!(ph(id)["s"].as_f64().unwrap() >= 0.0, "{id}: {ld}");
    }
    let settle = ph("first_world_frame_to_ready");
    assert_eq!(settle["stats"]["frame_time"]["status"], "measured", "{settle}");
    assert_eq!(settle["stats"]["memory"]["private_commit_gib"]["status"], "measured", "{settle}");
    assert!(ld["totals"].as_array().unwrap().iter().all(|t| t["status"] == "measured"), "{ld}");
    assert_eq!(ld["title_presses"], 1, "{ld}");
    assert!(events.contains("\"event\":\"segment-columns\""), "{events}");
    // the overlay is asked for, the fake game's window is hidden: never started, never failed
    let run_json: Value = serde_json::from_str(&std::fs::read_to_string(report_path.parent().unwrap().join("run.json")).unwrap()).unwrap();
    assert_eq!(run_json["overlay_status"]["status"], "not started: the game window is hidden", "{}", run_json["overlay_status"]);
    assert!(run_json.get("partial").is_none(), "the final run.json replaces the provisional one");
    // the video: asked for, but Windows Graphics Capture needs a shown window; VIDEO_MISSING says why
    assert_eq!(run_json["video"]["status"], "not started", "{}", run_json["video"]);
    let vm = rep["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == "VIDEO_MISSING").cloned().expect("VIDEO_MISSING");
    assert!(vm["detail"].as_str().unwrap().contains("hidden"), "{vm}");
    assert!(!rep["validity"]["flags"].to_string().contains("COLLECTOR_DROPPED"), "{}", rep["validity"]["flags"]);
    assert!(!events.contains("tool-fatal") && !bench_win::emergency::is_armed(), "the fatal-error handler is disarmed after the run");
    assert!(events.contains("\"collectors\":{"), "per-collector sampler stats: {events}");
    let keys = events.lines().filter(|l| l.contains("\"event\":\"key\"")).count();
    assert_eq!(keys, 1, "exactly one A press per launch");
    assert_eq!(rep["run"]["title_gate"]["passed_by"], "tool press", "{}", rep["run"]["title_gate"]);
    assert!(report_path.parent().unwrap().join("summary.md").is_file());
    let hold = std::fs::read_to_string(report_path.parent().unwrap().join("camera-hold.csv")).unwrap();
    // the clock pin: paused for the whole path (flag 1, one h:m:s), restored at the end
    assert!(events.contains("\"event\":\"clock-pin\",\"pinned\":true") || events.contains("\"pinned\":true"), "{events}");
    let clocks: Vec<(String, String)> = hold.lines().skip(1).map(|l| { let c: Vec<&str> = l.split(',').collect(); (c[9].to_string(), c[10].to_string()) }).collect();
    // each shot's own time of day (path 0.6.0) or the path's 12:00: "06:15" reads back as 6:15:0
    let hms = |t: &str| { let v: Vec<u32> = t.split(':').map(|x| x.parse().unwrap()).collect(); format!("{}:{}:0", v[0], v[1]) };
    let want_tod = |sh: &Value| hms(sh["time_of_day"].as_str().unwrap_or("12:00"));
    let allowed: std::collections::BTreeSet<String> = path_shots.iter().map(want_tod).chain(["12:0:0".to_string()]).collect();
    assert!(clocks.len() > 10 && clocks.iter().all(|c| c.0 == "1" && allowed.contains(&c.1)), "{allowed:?} {:?}", &clocks[..clocks.len().min(5)]);
    assert!(events.contains("\"event\":\"clock-restored\""), "{events}");
    assert!(!rep["validity"]["flags"].to_string().contains("CLOCK_NOT_PINNED"), "{}", rep["validity"]["flags"]);
    // the path's fixed time of day (12:00) set straight and held to the end of every shot
    let tod = &rep["run"]["time_of_day"];
    assert_eq!((tod["requested"].as_str(), tod["set"].as_bool(), tod["observed_at_pin"].as_str()), (Some("12:00"), Some(true), Some("12:0:0")), "{tod}");
    for s in rep["shots"].as_array().unwrap() {
        let sh = path_shots.iter().find(|p| p["id"] == s["id"]).unwrap();
        assert_eq!(s["time_of_day"]["observed_at_end"], json!(want_tod(sh)), "{}: {}", s["id"], s["time_of_day"]);
    }
    assert!(!rep["validity"]["flags"].to_string().contains("TIME_OF_DAY_NOT_SET"), "{}", rep["validity"]["flags"]);
    assert!(!rep["validity"]["flags"].to_string().contains("CLOCK_NOT_HELD"), "{}", rep["validity"]["flags"]);
    // the path player: both moves played (keyframes from the map), the readback follows the plan
    let moves: Vec<&str> = path_shots.iter().filter(|s| s["camera"] == "moving").map(|s| s["id"].as_str().unwrap()).collect();
    assert!((3..=4).contains(&moves.len()), "{moves:?}");
    for m in &moves {
        assert!(events.contains(&format!("\"event\":\"camera-path\",\"segment\":\"{m}\",\"played\":true")), "{m}: {events}");
    }
    assert!(!rep["validity"]["flags"].to_string().contains("CAMERA_PATH_UNAVAILABLE"), "{}", rep["validity"]["flags"]);
    let head: Vec<&str> = hold.lines().next().unwrap().split(',').collect();
    assert_eq!(head.join(","), bench_win::camera::PATH_HOLD_HEADER);
    let col = |l: &str, c: &str| l.split(',').nth(head.iter().position(|h| *h == c).unwrap()).unwrap_or("").to_string();
    let moving: Vec<&str> = hold.lines().skip(1).filter(|l| col(l, "segment") == moves[0]).collect();
    assert!(moving.len() >= 5, "{hold}");
    let xs: Vec<f64> = moving.iter().map(|l| col(l, "x").parse().unwrap()).collect();
    assert!(xs.first() != xs.last(), "the camera moved: {xs:?}");
    assert!(moving.iter().all(|l| col(l, "identical") == "1" && col(l, "plan_dev").parse::<f64>().unwrap() < 0.05), "{hold}");
    // the opt-in scouting survey after the fixed timeline: 2 holds + 4 moves, scout.json
    let scout: Value = serde_json::from_str(&std::fs::read_to_string(report_path.parent().unwrap().join("scout.json")).unwrap()).unwrap();
    let cands = scout["candidates"].as_array().unwrap();
    assert_eq!(cands.len(), 6, "{scout}");
    assert_eq!(cands[0]["id"], "scout-d15-az000-back");
    assert!(cands[0]["derive"]["look_at_offset_m"].is_array() && cands[0]["frame"]["position"].is_array(), "{scout}");
    let markers = std::fs::read_to_string(report_path.parent().unwrap().join("markers.jsonl")).unwrap();
    assert_eq!(markers.lines().filter(|l| l.contains("\"event\":\"segment-start\"") && l.contains("\"role\":\"scout\"")).count(), 6, "{markers}");
    assert!(hold.lines().any(|l| col(l, "segment") == "scout-move-outdoor-orbit-b"), "the player ran through the survey");
    // the user's own PresentMon and nvidia-smi (stand-ins here): displayed frames and GPU telemetry
    let flags = rep["validity"]["flags"].to_string();
    assert!(!flags.contains("FG_DISPLAYED_NOT_MEASURED") && !flags.contains("GPU_TELEMETRY_NOT_MEASURED"), "{flags}");
    let fg = &rep["run_summary"]["framegen"];
    let (rendered, displayed) = (fg["rendered_frames"].as_u64().unwrap(), fg["displayed_frames"].as_u64().unwrap());
    assert!(displayed > rendered + rendered / 2, "{fg}");
    assert_eq!(rep["run_summary"]["gpu"]["source"], "nvidia-smi", "{}", rep["run_summary"]["gpu"]);
    assert_eq!(rep["run_summary"]["gpu"]["memory_used_mib"]["median"].as_f64(), Some(6000.0), "{}", rep["run_summary"]["gpu"]);
    let pm = rep["collectors"].as_array().unwrap().iter().find(|c| c["name"] == "presentmon").unwrap().clone();
    assert_eq!(pm["status"], "measured", "{pm}");
    let progress = sink.progress.lock().unwrap();
    assert!(progress.iter().any(|p| p.phase == RunPhase::Measuring && p.progress.is_some()));
    assert!(progress.iter().any(|p| p.private_commit_gib.is_some()));
    drop(progress);

    // --no-overlay (the CLI's flag is RunRequest.overlay = false): the cache is warm now, one run
    req.warmup = WarmupMode::Ask;
    req.overlay = false;
    req.video = false;
    let (tx2, rx2) = mpsc::channel();
    let sink2 = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx2)) });
    svc.start_run(req, sink2).unwrap();
    let r2 = rx2.recv_timeout(Duration::from_secs(240)).expect("second run finished");
    assert_eq!(r2.status, RunStatus::Completed, "{r2:?}");
    let dir2 = PathBuf::from(r2.run_folder.clone().unwrap());
    let rj2: Value = serde_json::from_str(&std::fs::read_to_string(dir2.join("run.json")).unwrap()).unwrap();
    assert_eq!(rj2["overlay"]["enabled"], false, "{}", rj2["overlay"]);
    assert_eq!(rj2["overlay_status"]["status"], "off", "{}", rj2["overlay_status"]);
    let ev2 = std::fs::read_to_string(dir2.join("events.jsonl")).unwrap();
    assert!(!ev2.contains("\"event\":\"overlay\""), "no overlay events with --no-overlay");
    assert_eq!(warmup_decision(&ev2), (Some("warm".into()), Some("ask".into()), Some(false), Some(false)), "a warm cache: no warm-up pass");
    assert_eq!(rj2["video"]["status"], "off", "{}", rj2["video"]);
    let rep2: Value = serde_json::from_str(&std::fs::read_to_string(dir2.join("report.json")).unwrap()).unwrap();
    assert!(rep2["validity"]["flags"].to_string().contains("turned off"), "{}", rep2["validity"]["flags"]);
    println!("report: {}\nshots valid {}/{}; flags {:?}", report_path.display(), rep["run_summary"]["shots_valid"], rep["run_summary"]["shots_total"], r.flags);

    // presets: the base preset run is recorded as base, with its settings hash
    let base = &rep["run"]["preset"];
    assert_eq!((base["kind"].as_str(), base["name"].as_str()), (Some("base"), Some("series-x-default")), "{base}");
    assert!(base.get("based_on").is_none(), "{base}");
    // a base preset is locked: per-setting changes are refused, before anything starts
    let mut locked = req2.clone();
    locked.overrides.insert("framegen".into(), "2x".into());
    let e = svc.start_run(locked, sink.clone()).unwrap_err();
    assert_eq!(e.code, "preset-locked", "{e:?}");
    assert!(e.message.contains("custom preset"), "{}", e.message);
    // a custom preset made from it, changed, then run
    let made = svc.create_custom_preset("fg-borderless", "series-x-default").unwrap();
    assert_eq!((made.kind.as_str(), made.locked), ("custom", false));
    assert_eq!(svc.create_custom_preset("SERIES-X-DEFAULT", "series-x-default").unwrap_err().code, "bad-preset-name");
    let mut ch = Overrides::new();
    ch.insert("window_mode".into(), "borderless".into());
    let edited = svc.edit_custom_preset("fg-borderless", &ch).unwrap();
    assert_eq!(edited.version, "2");
    assert_eq!(svc.edit_custom_preset("series-x-default", &ch).unwrap_err().code, "preset-locked");
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    let mut creq = req2.clone();
    creq.preset_id = "fg-borderless".into();
    // the cache was warmed with the base preset's settings, so it is stale for the custom preset:
    // Run asks (refused without a choice), and Run anyway measures with no warm-up pass at all
    creq.warmup = WarmupMode::Ask;
    assert_eq!(svc.start_run(creq.clone(), sink.clone()).unwrap_err().code, "cache-not-warm");
    creq.warmup = WarmupMode::Anyway;
    svc.start_run(creq, sink).unwrap();
    let r2 = rx.recv_timeout(Duration::from_secs(400)).expect("custom run finished");
    let cdir = PathBuf::from(r2.run_folder.clone().unwrap());
    let cev = std::fs::read_to_string(cdir.join("events.jsonl")).unwrap();
    assert_eq!(warmup_decision(&cev), (Some("stale".into()), Some("anyway".into()), Some(false), Some(false)), "{cev}");
    assert!(!PathBuf::from(format!("{}-warmup", cdir.display())).exists(), "Run never warms by itself");
    assert!(!cev.contains("\"event\":\"warm-then-measure\""), "{cev}");
    let rep2: Value = serde_json::from_str(&std::fs::read_to_string(r2.report_path.clone().unwrap()).unwrap()).unwrap();
    assert_eq!(bench_core::report::validate(&rep2), Vec::<String>::new());
    let p = &rep2["run"]["preset"];
    assert_eq!((p["kind"].as_str(), p["name"].as_str(), p["version"].as_str()), (Some("custom"), Some("fg-borderless"), Some("2")), "{p}");
    assert_eq!(p["based_on"]["name"], "series-x-default");
    assert_eq!(p["based_on"]["settings_hash"], base["settings_hash"], "made from the base preset as it was");
    assert_ne!(p["settings_hash"], base["settings_hash"], "the custom preset changed a setting");
    let c = bench_core::summarize::compare(&rep, &rep2);
    assert!(c.contains("different preset settings: A base series-x-default") && c.contains("B custom fg-borderless 2"), "{c}");
    println!("custom preset report: {}", r2.report_path.unwrap());

    // a definitions-folder preset may not shadow a base preset
    let shadow = d.join("defs").join("presets");
    std::fs::create_dir_all(&shadow).unwrap();
    std::fs::write(shadow.join("Series-X-Default.toml"), std::fs::read(format!("{REPO}/presets/series-x-default.toml")).unwrap()).unwrap();
    // the base preset stays the built-in one; the shadowing file is rejected and never used
    let eff = svc.effective_settings("series-x-default", &Overrides::new(), None).unwrap();
    assert_eq!(eff.settings_hash, base["settings_hash"].as_str().unwrap());
    assert!(!svc.list_presets().unwrap().iter().any(|p| p.id == "Series-X-Default"));
    let (ok, text) = svc.check_definitions().unwrap();
    assert!(!ok && text.contains("Series-X-Default") && text.contains("base presets are locked"), "{text}");
    let e = svc.effective_settings("Series-X-Default", &Overrides::new(), None).unwrap_err();
    assert_eq!(e.code, "unknown-preset", "{e:?}");
}

/// The `warmup-decision` event of a run's events.jsonl: (shader_cache, asked, warmup_pass, forced).
fn warmup_decision(events: &str) -> (Option<String>, Option<String>, Option<bool>, Option<bool>) {
    let d = events.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|e| e["event"] == "warmup-decision").unwrap_or_default();
    (d["shader_cache"].as_str().map(String::from), d["asked"].as_str().map(String::from), d["warmup_pass"].as_bool(), d["forced"].as_bool())
}
