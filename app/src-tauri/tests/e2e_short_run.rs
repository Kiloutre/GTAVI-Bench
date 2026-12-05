// SPDX-License-Identifier: GPL-3.0-or-later
//! The short run end to end through the real Service against bench-win's test-only `fake_game`
//! (never the real game, never a real port, no visible window, no desktop input): Warm shaders and
//! run with the short run ticked measures only the set's 4 shots, its estimate and progress follow
//! the 4 shots, the report records the set, and a short warm-up leaves the cache warm for the short
//! run only. The standard path is scaled to 10 % of its length.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const SHORT: [&str; 4] = ["kitchen-dolly", "house-yard-wide", "busy-road-streaming", "swamp-village-wide"];

#[test]
fn short_run_end_to_end_against_the_fake_game() {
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
        "[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n\n[collectors]\nnvidia_smi_path = \"{tool}\"\npresentmon_path = \"{tool}\"\n",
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

    // the launcher's checkbox: its label, and the set's timeline against the full run's
    let sets = svc.shot_sets().unwrap();
    let short = sets.iter().find(|s| s.id == "short").unwrap_or_else(|| panic!("{sets:?}"));
    assert_eq!(short.label, "Short run: 4 of the 10 scenes");
    assert_eq!(short.shots, SHOT_IDS());
    assert!(short.timeline_s > 0.0 && short.timeline_s < short.full_timeline_s / 2.0, "{short:?}");

    let req = RunRequest { short_run: true, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: true, video: false, evidence_screenshot: true, warmup: WarmupMode::WarmThenMeasure, advanced: AdvancedSettings::default(), port_env: Overrides::new() };
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink.clone()).unwrap();
    let r = rx.recv_timeout(Duration::from_secs(240)).expect("run finished");
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let report_path = PathBuf::from(r.report_path.clone().unwrap());
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());

    // only the 4 shots measured, in order; the set recorded in the report and run.json
    let ids: Vec<&str> = rep["shots"].as_array().unwrap().iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, SHORT, "{ids:?}");
    assert_eq!(rep["run_summary"]["shots_total"].as_u64(), Some(4));
    let set = &rep["run"]["shot_set"];
    assert_eq!(set["id"], "short", "{set}");
    assert_eq!(set["of"], 10, "{set}");
    assert_eq!(bench_core::report::shot_set_words(&rep).as_deref(), Some("Short run \u{00b7} 4 of 10 scenes"));
    let mdir = report_path.parent().unwrap();
    let rj: Value = serde_json::from_str(&std::fs::read_to_string(mdir.join("run.json")).unwrap()).unwrap();
    assert_eq!(rj["shot_set"]["id"], "short", "{}", rj["shot_set"]);
    // the timeline is the short one, and only its shots were played
    let short_len = set["fixed_length_s"].as_f64().unwrap();
    assert_eq!(rep["run_summary"]["timeline_s"].as_f64(), Some(short_len));
    let pin = path["timing"]["world_entry_to_pin_s"].as_f64().unwrap();
    assert!((short.timeline_s - (short_len + pin)).abs() < 1e-6, "{short_len} + {pin} vs {}", short.timeline_s);
    let mk = std::fs::read_to_string(mdir.join("markers.jsonl")).unwrap();
    for sh in path["shots"].as_array().unwrap() {
        let id = sh["id"].as_str().unwrap();
        let played = mk.contains(&format!("\"event\":\"segment-end\",\"id\":\"{id}\""));
        assert_eq!(played, SHORT.contains(&id), "{id}: {mk}");
    }
    // the estimate from the start counts the short timeline, not the full one
    let ev = std::fs::read_to_string(mdir.join("events.jsonl")).unwrap();
    let evs: Vec<Value> = ev.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect();
    // 1.0.12: the port's preload capped (VICTORY_PRELOAD_JOBS, half the logical processors, at
    // least 2), the port started below normal, back to normal for the measured pass only
    let want_jobs = bench_core::preloadcap::auto_jobs(bench_core::preloadcap::logical_processors()).to_string();
    let launch = evs.iter().find(|e| e["event"] == "launch").unwrap_or_else(|| panic!("launch: {ev}"));
    assert_eq!(launch["env"]["VICTORY_PRELOAD_JOBS"].as_str(), Some(want_jobs.as_str()), "{launch}");
    assert_eq!(launch["priority"], "below-normal", "{launch}");
    assert!(evs.iter().any(|e| e["event"] == "preload-cap" && e["cap"]["env"] == "VICTORY_PRELOAD_JOBS"), "{ev}");
    let normal: Vec<&Value> = evs.iter().filter(|e| e["event"] == "priority").collect();
    assert_eq!(normal.len(), 1, "back to normal once, for the measured pass: {normal:?}");
    assert!(normal[0]["priority"] == "normal" && normal[0]["ok"] == true, "{:?}", normal[0]);
    let measured_start = evs.iter().find(|e| e["event"] == "warm-then-measure" && e["phase"] == "measured pass start").expect("measured pass start");
    let warm_start = evs.iter().find(|e| e["event"] == "warm-then-measure" && e["phase"] == "warm-up route start").expect("warm-up start");
    let t_normal = normal[0]["t"].as_f64().unwrap();
    assert!(t_normal > warm_start["t"].as_f64().unwrap() && t_normal <= measured_start["t"].as_f64().unwrap() + 0.5,
            "normal priority only after the warm-up: {t_normal} vs {measured_start}");
    let plan = evs.iter().find(|e| e["event"] == "eta-plan" && e["phase"] == "start").unwrap_or_else(|| panic!("eta-plan: {ev}"));
    let full_len = path["fixed_length_s"].as_f64().unwrap();
    assert!(short_len < full_len / 2.0, "{short_len} vs {full_len}");
    // the timed part of the estimate is the short timeline and its pin, nothing of the full one
    let timed = plan["parts"]["timed_s"].as_f64().unwrap();
    assert!((timed - ((short_len + pin) * 10.0).round() / 10.0).abs() < 1e-6, "{plan}");
    assert!(plan["total_s"].as_f64().unwrap() > timed, "{plan}");
    // progress: never back, reaches the end
    let progress = sink.progress.lock().unwrap();
    let overall: Vec<f64> = progress.iter().filter_map(|p| p.overall_fraction).collect();
    assert!(overall.windows(2).all(|w| w[1] >= w[0] - 1e-9), "the bar went back: {overall:?}");
    assert!(overall.iter().any(|f| *f > 0.95), "{overall:?}");
    drop(progress);

    // the short warm-up left the cache warm for the short run only: a full run reads partial
    let short_state = svc.check_shader_cache_for(&layer, &game, "series-x-default", &Overrides::new(), true).unwrap();
    assert_eq!(short_state.state, CacheState::Warm, "{short_state:?}");
    let full_state = svc.check_shader_cache_for(&layer, &game, "series-x-default", &Overrides::new(), false).unwrap();
    assert_eq!(full_state.state, CacheState::Partial, "{full_state:?}");

    // the launcher's pre-run warnings judge the same cache the same way (never contradicting the
    // banner): Short run ticked, it is warm (no cache warning); unticked, it is partial (warned)
    let cache_warned = |short: bool| {
        let w = svc.plan_warnings_for(&layer, &game, "series-x-default", &Overrides::new(), short).unwrap();
        w.iter().any(|w| w.code == "CACHE_NOT_WARM")
    };
    assert!(!cache_warned(true), "short run ticked: the short-warmed cache is warm");
    assert!(cache_warned(false), "short run unticked: the short-warmed cache is partial, so warned");
    assert!(!svc.plan_warnings(&layer, &game, "series-x-default", &Overrides::new()).unwrap().is_empty(), "plan_warnings is the full run's");
}

#[allow(non_snake_case)]
fn SHOT_IDS() -> Vec<String> {
    SHORT.iter().map(|s| s.to_string()).collect()
}
