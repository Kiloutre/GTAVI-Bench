// SPDX-License-Identifier: GPL-3.0-or-later
//! Defect 32 end to end: one tool process, three launches with the video recorder and the overlay
//! on, through the real Service: a warm-up-only launch, then a measured launch (run 13's shape: a
//! warm-up launch, then the measured one; since 2026-12-04 Run never warms by itself, so the two
//! are asked for separately) and one more run. Run 13 (HITMAN-V7) died with an access violation 25 s into its
//! measured launch: the warm-up launch's video capture thread had been the only thread in the
//! multithreaded COM apartment, its `CoUninitialize` unloaded GraphicsCapture.dll, and the next
//! recorder called the capture statics through the `windows` crate's cached factory.
//!
//! bench-win's test-only `fake_game` stands in for "layer + game" (never the real game or a real
//! layer, no desktop input). Its window is visible, so the run takes its visible-window paths
//! (Windows Graphics Capture recorder, overlay), but only on a private desktop that is never
//! switched to: the run thread moves onto it and the fake starts on it, so nothing appears on the
//! user's screen. Windows Graphics Capture refuses a window on a desktop that is not shown, after
//! the capture statics have been used; the run goes on without a video, as designed. This test is
//! its own binary so that no other test thread holds the apartment open.

mod common;
use common::*;
use bench_win::desktop::TestDesktop;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn run(svc: &RealService, req: &RunRequest, what: &str) -> RunResult {
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req.clone(), sink).unwrap();
    let r = rx.recv_timeout(Duration::from_secs(240)).unwrap_or_else(|_| panic!("{what} finished"));
    assert_eq!(r.status, RunStatus::Completed, "{what}: {r:?}");
    r
}

#[test]
fn warm_up_measured_and_one_more_launch_in_one_process_with_video_and_overlay() {
    let desk = TestDesktop::create("relaunch").expect("private desktop");
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    // the fake's window is shown (it honours this only on a private test desktop)
    write(&game.join("fake-game.txt"), "visible = 1\n");
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(d, 0.03);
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
        allow_hidden_window: false,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        desktop: Some((desk.handle, desk.startup_name())),
        ..Default::default()
    });
    let mut req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: true, video: true, evidence_screenshot: true, warmup: WarmupMode::Only, advanced: AdvancedSettings::default(), port_env: Overrides::new() };
    assert_eq!(svc.check_shader_cache(&layer, &game, "series-x-default", &Overrides::new()).unwrap().state, CacheState::Cold);
    // launches 1 and 2: the warm-up pass, then the measured launch (run 13's shape)
    run(&svc, &req, "the --warmup-only run");
    req.warmup = WarmupMode::Proceed;
    run(&svc, &req, "the measured run");
    // launch 3: one more launch in the same process
    run(&svc, &req, "the next run");

    let mut folders: Vec<PathBuf> = std::fs::read_dir(d.join("out")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
    folders.sort();
    assert_eq!(folders.len(), 3, "three launches: {folders:?}");
    assert_eq!(folders.iter().filter(|p| p.to_string_lossy().ends_with("-warmup")).count(), 1, "{folders:?}");
    let mut recorder = vec![];
    for f in &folders {
        let events = std::fs::read_to_string(f.join("events.jsonl")).unwrap();
        assert!(!events.contains("tool-fatal"), "{}: {events}", f.display());
        let ev: Vec<Value> = events.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let win = ev.iter().find(|e| e["event"] == "window").unwrap_or_else(|| panic!("{}: no window event", f.display()));
        assert_eq!(win["info"]["visible"], true, "{}: the fake's window is shown on the private desktop: {win}", f.display());
        // every launch starts its own recorder (Windows Graphics Capture, through the capture statics)
        let rec: Vec<&Value> = ev.iter().filter(|e| e["event"] == "recorder").collect();
        assert_eq!(rec.len(), 1, "{}: {rec:?}", f.display());
        assert!(rec[0]["status"] == "recording" || rec[0]["status"] == "failed", "{}: {}", f.display(), rec[0]);
        recorder.push(rec[0]["status"].as_str().unwrap().to_string());
        // and its own overlay, on the run thread's (private) desktop
        let rj: Value = serde_json::from_str(&std::fs::read_to_string(f.join("run.json")).unwrap()).unwrap();
        assert_ne!(rj["overlay_status"]["status"], "not started: the game window is hidden", "{}: {}", f.display(), rj["overlay_status"]);
        eprintln!("{}: recorder {} ({}), overlay {}", f.file_name().unwrap().to_string_lossy(), rec[0]["status"],
                  rec[0]["error"].as_str().unwrap_or(""), rj["overlay_status"]);
    }
    assert!(recorder.iter().all(|s| s == &recorder[0]), "every launch meets the same capture: {recorder:?}");
    drop(desk);
}
