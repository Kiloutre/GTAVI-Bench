// SPDX-License-Identifier: GPL-3.0-or-later
//! The tool's own present capture end to end, against bench-win's test-only `fake_game` (hidden
//! window, never the real game or a real port, no desktop input). The fake game draws nothing,
//! so the ETW session is replaced by its synthetic source (`present_etw = "synthetic"`): made-up
//! DXGI, DxgKrnl and Win32k events of a composed flip at 120 fps with every tenth present
//! discarded, fed through the same tracker, files and report as a real capture. PresentMon is
//! turned off, so the native capture is the displayed-frames source.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[test]
fn native_present_capture_fills_displayed_frames_and_presents() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(d, 0.06);
    let path: Value = serde_json::from_str(&std::fs::read_to_string(defs.join("paths/fake-standard.json")).unwrap()).unwrap();
    let poses: Vec<String> = path["poses"].as_object().unwrap().keys().cloned().collect();
    let cmap = camera_map(d, &poses);
    let home = d.join("home");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    write(&home.join("config.toml"), format!(
        "[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n\n[collectors]\nnvidia_smi = false\npresentmon = false\npresent_etw = \"synthetic\"\n",
        fwd(&d.join("cache")), fwd(&d.join("saves")), fwd(&cmap)));
    let svc = RealService::with(home, TestOptions {
        legacy_layout: true,
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        cold_run_without_warmup: true,
        ..Default::default()
    });
    let req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: false, evidence_screenshot: true, warmup: WarmupMode::Proceed, advanced: AdvancedSettings::default(), port_env: Overrides::new() };
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink).unwrap();
    let r = rx.recv_timeout(Duration::from_secs(180)).expect("run finished");
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let report_path = PathBuf::from(r.report_path.clone().unwrap());
    let run_dir = report_path.parent().unwrap().to_path_buf();
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(rep["schema"], "gtavi-bench/report/1.6.0");
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());

    // run.json records the source and its outcome
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(run_dir.join("run.json")).unwrap()).unwrap();
    let etw = &meta["external_tools"]["present_etw"];
    assert_eq!(etw["status"], "measured", "{etw}");
    assert_eq!(etw["source"], "etw-native (synthetic test events)", "{etw}");
    assert_eq!(meta["present_trace"]["file"], "present-trace.csv", "{}", meta["present_trace"]);
    assert!(meta["collectors_enabled"].as_array().unwrap().iter().any(|c| c == "present_etw"), "{}", meta["collectors_enabled"]);

    // the files: every present, and the displayed ones as the framegen trace
    let presents = std::fs::read_to_string(run_dir.join("presents.csv")).unwrap();
    assert!(presents.starts_with(bench_core::presents::PRESENTS_HEADER), "{}", &presents[..presents.len().min(200)]);
    let rows = bench_core::presents::read_presents_csv(&presents);
    assert!(rows.len() > 100, "{} presents", rows.len());
    assert!(rows.iter().all(|r| r.mode == bench_core::presents::Mode::ComposedFlip));
    assert!(run_dir.join("present-trace.csv").is_file());

    // the report: displayed frames measured by the tool's own capture, no FG flag
    let flags = rep["validity"]["flags"].to_string();
    assert!(!flags.contains("FG_DISPLAYED_NOT_MEASURED") && !flags.contains("COLLECTOR_DROPPED"), "{flags}");
    assert_eq!(rep["present_capture"]["displayed_source"], "etw-native (synthetic test events)", "{}", rep["present_capture"]);
    assert_eq!(rep["present_capture"]["presentmon"]["status"], "disabled", "{}", rep["present_capture"]);
    let col = |n: &str| rep["collectors"].as_array().unwrap().iter().find(|c| c["name"] == n).unwrap()["status"].clone();
    assert_eq!(col("present_etw"), "measured");
    assert_eq!(col("presentmon"), "not_measured");
    let p = &rep["run_summary"]["presents"];
    let (presented, displayed, discarded) = (p["presented"].as_u64().unwrap(), p["displayed"].as_u64().unwrap(), p["discarded"].as_u64().unwrap());
    assert!(presented > 50 && presented == displayed + discarded + p["unknown"].as_u64().unwrap(), "{p}");
    // every tenth present is discarded: the summary adds up the steady windows (one per shot not
    // streaming), and each window cuts the sequence anywhere, so allow one either way per window
    let windows = rep["shots"].as_array().unwrap().len() as u64;
    assert!(discarded + windows >= presented / 10 && discarded <= presented / 10 + windows, "{p}");
    assert_eq!(p["modes"]["Composed: Flip"].as_u64(), Some(presented), "{p}");
    let fg = &rep["run_summary"]["framegen"];
    let shown = fg["displayed_frames"].as_u64().unwrap();
    assert!(shown + 2 >= displayed && shown <= displayed, "the displayed series is the capture's displayed presents: {fg} vs {p}");
    // each measured segment carries its own counts
    let segs: Vec<&Value> = rep["segments"].as_array().unwrap().iter().filter(|s| s["measured"] == true).collect();
    assert!(!segs.is_empty() && segs.iter().all(|s| s["presents"]["presented"].as_u64().unwrap_or(0) > 0), "segments have presents");
}
