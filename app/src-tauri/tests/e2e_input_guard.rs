// SPDX-License-Identifier: GPL-3.0-or-later
//! The input guard end to end through the real Service against bench-win's test-only `fake_game`
//! (hidden window, no desktop input). Focus and input are simulated by the injected
//! `TestOptions::input_script` (bench-win `inputguard::Script`): nothing is read from, or sent to,
//! the user's desktop. The standard path is scaled to 10 % of its length.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::Service;
use bench_win::inputguard::{PadState, Script, Step};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[test]
fn input_and_focus_during_shots_are_flagged_and_the_layer_is_told_to_ignore_real_input() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(d, 0.1);
    // no shot's own time of day: its write and readback hold the timeline (and so shift the later
    // shots), while this script's times are fixed from t0
    let pf = defs.join("paths/fake-standard.json");
    let mut path: Value = serde_json::from_str(&std::fs::read_to_string(&pf).unwrap()).unwrap();
    for sh in path["shots"].as_array_mut().unwrap() {
        sh.as_object_mut().unwrap().remove("time_of_day");
    }
    std::fs::write(&pf, serde_json::to_string_pretty(&path).unwrap()).unwrap();
    let path = path;
    let poses: Vec<String> = path["poses"].as_object().unwrap().keys().cloned().collect();
    let cmap = camera_map(d, &poses);
    let home = d.join("home");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    write(&home.join("config.toml"), format!(
        "[run]\nallow_launch = true\nclose_apps = []\n\n[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n",
        fwd(&d.join("cache")), fwd(&d.join("saves")), fwd(&cmap)));

    // the guard starts at t0; the first two measured shots get the simulated input
    let measured: Vec<bench_core::TimelineEntry> = bench_core::defs::plan(&path).into_iter().filter(|e| e.measured && e.shot.is_some()).collect();
    assert!(measured.len() >= 3, "{measured:?}");
    let (s1, s2) = (&measured[0], &measured[1]);
    assert!(s1.end - s1.start >= 0.6 && s2.end - s2.start >= 0.6, "shots too short for the script: {s1:?} {s2:?}");
    let mid = |e: &bench_core::TimelineEntry| (e.start + e.end) / 2.0;
    let rest = Some(PadState::default());
    let press = Some(PadState { buttons: 0x1000, ..Default::default() });
    let step = |at_s: f64, foreground: bool, tick: u32, pad: Option<PadState>| Step { at_s, foreground, tick, pad };
    let script = Script { steps: vec![
        step(0.0, false, 1, rest),
        // shot 1: the game window comes to the front and a key is pressed, then it goes behind again
        step(mid(s1) - 0.2, true, 1, rest),
        step(mid(s1), true, 2, rest),
        step(mid(s1) + 0.2, false, 2, rest),
        // typing in another window: not the game's business
        step(mid(s1) + 0.25, false, 3, rest),
        // shot 2: a controller button with the game window behind (layers read pads anyway)
        step(mid(s2), false, 3, press),
        step(mid(s2) + 0.2, false, 3, rest),
    ] };

    let svc = RealService::with(home, TestOptions {
        legacy_layout: true,
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        input_script: Some(script),
        cold_run_without_warmup: true,
        ..Default::default()
    });
    let req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: false, evidence_screenshot: true, warmup: WarmupMode::Proceed, advanced: AdvancedSettings::default(), port_env: Overrides::new() };
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink.clone()).unwrap();
    let r = rx.recv_timeout(Duration::from_secs(240)).expect("run finished");
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let report_path = PathBuf::from(r.report_path.clone().unwrap());
    let dir = report_path.parent().unwrap();
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());

    // the port was told to leave real input out (its key file still works: the title press)
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let launch = events.lines().find(|l| l.contains("\"event\":\"launch\"")).unwrap_or_default();
    assert!(launch.contains("VICTORY_SCRIPTED_INPUT_ONLY=1"), "the profile sets the switch for runs (the launch's --set): {launch}");
    assert_eq!(events.lines().filter(|l| l.contains("\"event\":\"key\"")).count(), 1, "the key file press still went through");
    // this fake executable lacks the switch's name, so the guard watches pads too
    assert!(events.contains("\"kind\":\"start\"") && events.contains("\"pads_watched\":true"), "{events}");
    assert!(events.contains("\"kind\":\"stop\""), "{events}");

    let flag = |code: &str| rep["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == code).cloned()
        .unwrap_or_else(|| panic!("{code}: {}", rep["validity"]["flags"]));
    let u = flag("USER_INPUT_DURING_SHOT");
    assert_eq!((u["severity"].as_str(), u["segments"].clone()), (Some("warn"), json!([s1.id, s2.id])), "{u}");
    let w = flag("WINDOW_FOCUSED_DURING_SHOT");
    assert_eq!((w["severity"].as_str(), w["segments"].clone()), (Some("warn"), json!([s1.id])), "{w}");
    for s in rep["shots"].as_array().unwrap() {
        let hit = s["id"] == json!(s1.shot) || s["id"] == json!(s2.shot);
        assert_eq!(s["flags"].as_array().unwrap().contains(&json!("USER_INPUT_DURING_SHOT")), hit, "{}", s["id"]);
        // input is a warning (owner, 2026-12-04): the shot's validity comes from its other flags
    }
    assert_eq!(rep["input_guard"]["shots_with_input"], json!([s1.shot, s2.shot]), "{}", rep["input_guard"]);
    // the launcher and overlay were told while it ran
    let progress = sink.progress.lock().unwrap();
    assert!(progress.iter().any(|p| p.warnings.iter().any(|w| w.starts_with("your input reached the game in shot 1"))),
        "a live warning names the shot");
    assert!(progress.iter().any(|p| p.lines.iter().any(|l| l.text.contains("(measured: don't touch the game)"))));
}
