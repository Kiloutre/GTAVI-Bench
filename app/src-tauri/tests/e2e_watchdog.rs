// SPDX-License-Identifier: GPL-3.0-or-later
//! Defect 23 end to end against bench-win's test-only `fake_game` (hidden window, never the real
//! game or a real port, no desktop input): after the game has closed, a post-run call never
//! returns (an injected fault, the shape of the recorder's stop in val8). The collectors stop by
//! themselves when the game exits, the whole-run watchdog ends the run after `post_run_s`, and
//! run.json, report.json and summary.md are written; the run is answered for (not left hanging).

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::runner::FAULT_HANG_AFTER_CLOSE;
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// The last row's epoch of a sampler CSV (first column).
fn last_epoch(p: &Path) -> Option<f64> {
    std::fs::read_to_string(p).ok()?.lines().skip(1).filter_map(|l| l.split(',').next()?.parse::<f64>().ok()).last()
}

#[test]
fn a_post_run_step_that_never_returns_still_ends_with_a_report() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(d, 0.05);
    // the post-run limit of this scenario: 8 s after the game has closed
    let sc_path = defs.join("scenarios/fake-standard.toml");
    let sc = std::fs::read_to_string(&sc_path).unwrap().replace("close_graceful_s = 15\n", "close_graceful_s = 15\npost_run_s = 8\n");
    assert!(sc.contains("post_run_s = 8"));
    write(&sc_path, sc);
    let path: Value = serde_json::from_str(&std::fs::read_to_string(defs.join("paths/fake-standard.json")).unwrap()).unwrap();
    let poses: Vec<String> = path["poses"].as_object().unwrap().keys().cloned().collect();
    let cmap = camera_map(d, &poses);
    let home = d.join("home");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    write(&home.join("config.toml"), format!(
        "[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n\n[collectors]\nnvidia_smi_path = \"\"\npresentmon_path = \"\"\n",
        fwd(&d.join("cache")), fwd(&d.join("saves")), fwd(&cmap)));
    let svc = RealService::with(home, TestOptions {
        legacy_layout: true,
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        fault: Some(FAULT_HANG_AFTER_CLOSE.into()),
        desktop: None,
        cold_run_without_warmup: true,
        ..Default::default()
    });
    let req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: true, evidence_screenshot: true, warmup: WarmupMode::Proceed, advanced: AdvancedSettings::default(), port_env: Overrides::new() };
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    let h = svc.start_run(req, sink.clone()).unwrap();
    let t0 = Instant::now();
    let r = rx.recv_timeout(Duration::from_secs(240)).expect("the run was answered for, though its thread is stuck");
    println!("answered after {:.1} s: {:?}: {}", t0.elapsed().as_secs_f64(), r.status, r.message);
    assert_eq!(r.run_id, h.run_id);
    assert_eq!(r.status, RunStatus::Failed, "{r:?}");
    assert!(r.message.contains("watchdog"), "{}", r.message);
    let run = std::path::PathBuf::from(r.run_folder.clone().unwrap());

    // the report and its summary, written by the watchdog
    let report_path = std::path::PathBuf::from(r.report_path.clone().expect("a report"));
    assert_eq!(report_path, run.join("report.json"));
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());
    assert!(rep["run_summary"]["shots_total"].as_u64().unwrap() > 0, "{}", rep["run_summary"]);
    assert!(run.join("summary.md").is_file());
    // frame times are still there: the interim run.json written at the close carried the frame log
    assert!(rep["shots"].as_array().unwrap().iter().any(|s| s["frame_time"]["frames"].as_u64().unwrap_or(0) > 10), "{}", rep["shots"]);
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(run.join("run.json")).unwrap()).unwrap();
    assert_eq!(meta["status"], "watchdog", "{meta}");
    assert!(meta["watchdog"]["step"].as_str().unwrap().contains("test fault"), "{meta}");
    assert_eq!(meta["watchdog"]["limit_s"], 8.0, "{meta}");
    let events = std::fs::read_to_string(run.join("events.jsonl")).unwrap();
    let ev: Vec<Value> = events.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let at = |name: &str| ev.iter().find(|e| e["event"] == name).unwrap_or_else(|| panic!("no {name} event: {events}"))["t"].as_f64().unwrap();
    let (kill_t, wd_t) = (at("kill"), at("watchdog"));
    assert!(ev.iter().any(|e| e["event"] == "kill" && e["graceful"] == true), "{events}");
    assert!(ev.iter().any(|e| e["event"] == "watchdog-report" && e["report"] == "report.json"), "{events}");
    assert!((7.0..20.0).contains(&(wd_t - kill_t)), "the watchdog fired {:.1} s after the close", wd_t - kill_t);
    assert!(!ev.iter().any(|e| e["event"] == "sampler"), "the run thread never reached the collectors' stop");
    assert!(!bench_win::emergency::is_armed());

    // the collectors stopped by themselves when the game exited, not 44 minutes later
    for name in ["procmem.csv", "host.csv"] {
        let last = last_epoch(&run.join(name)).unwrap_or_else(|| panic!("{name} has rows"));
        assert!(last <= kill_t + 2.5, "{name}: last row {:.2} s after the game closed", last - kill_t);
    }
    let sizes = |n: &str| std::fs::metadata(run.join(n)).map(|m| m.len()).unwrap_or(0);
    let before = (sizes("procmem.csv"), sizes("host.csv"), sizes("gpumem.csv"));
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(before, (sizes("procmem.csv"), sizes("host.csv"), sizes("gpumem.csv")), "nothing writes after the run");
}
