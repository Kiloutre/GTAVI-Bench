// SPDX-License-Identifier: GPL-3.0-or-later
//! The camera pin, end to end against bench-win's test-only `fake_game` (hidden window, never the
//! real game or a real port, no desktop input):
//!
//! - no camera map (none set, none shipped for the game build): the run is refused before anything
//!   is launched (owner, 2026-12-05: "no, refuse such runs"), and the launcher's plan says so first
//!   as a blocker that disables Run;
//! - the pin is refused (the camera map's site bytes do not match the "game"): nothing is
//!   measured, the game the run started is closed gracefully, report.json and summary.md say why
//!   (CAMERA_NOT_PINNED), and the command line exits non-zero;
//! - the pin is lost a second into the path (an injected fault puts the site bytes back): the run
//!   stops there, the shot in progress and every later one are invalid (CAMERA_NOT_PINNED); a shot
//!   finished before the loss keeps its pinned measurement.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::runner::FAULT_UNPIN_MID_RUN;
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

struct Setup {
    _tmp: tempfile::TempDir,
    d: PathBuf,
    layer: PathBuf,
    game: PathBuf,
}

/// The fake layer, game, save and definitions; `cmap`: given the camera map's path for the poses,
/// what the config's `[camera] map` holds (None: no map).
fn setup(cmap: impl Fn(&Path, &[String]) -> Option<PathBuf>) -> (Setup, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().to_path_buf();
    let layer = fake_victory(&d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(&d, 0.05);
    let path: Value = serde_json::from_str(&std::fs::read_to_string(defs.join("paths/fake-standard.json")).unwrap()).unwrap();
    let poses: Vec<String> = path["poses"].as_object().unwrap().keys().cloned().collect();
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let camera = cmap(&d, &poses).map(|m| format!("\n[camera]\nmap = \"{}\"\n", fwd(&m))).unwrap_or_default();
    write(&d.join("home/config.toml"), format!(
        "[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n{camera}\n[collectors]\nnvidia_smi_path = \"\"\npresentmon_path = \"\"\n",
        fwd(&d.join("cache")), fwd(&d.join("saves"))));
    (Setup { _tmp: tmp, d, layer, game }, defs)
}

fn service(s: &Setup, defs: PathBuf, fault: Option<&str>) -> RealService {
    RealService::with(s.d.join("home"), TestOptions {
        legacy_layout: true,
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        fault: fault.map(String::from),
        desktop: None,
        cold_run_without_warmup: true,
        ..Default::default()
    })
}

fn request(s: &Setup) -> RunRequest {
    RunRequest { short_run: false, layer_path: s.layer.to_string_lossy().into_owned(), game_path: s.game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: s.d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: false, evidence_screenshot: true, warmup: WarmupMode::Proceed, advanced: AdvancedSettings::default(), port_env: Overrides::new() }
}

fn lines(p: &Path) -> Vec<Value> {
    std::fs::read_to_string(p).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn the_run_folder(out: &Path) -> PathBuf {
    let runs: Vec<PathBuf> = std::fs::read_dir(out).unwrap().flatten().map(|e| e.path()).filter(|p| p.join("events.jsonl").is_file()).collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    runs[0].clone()
}

fn report(run: &Path) -> Value {
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(run.join("report.json")).expect("report.json")).unwrap();
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());
    assert!(run.join("summary.md").is_file());
    rep
}

fn codes(flags: &Value) -> Vec<String> {
    flags.as_array().into_iter().flatten().filter_map(|f| f["code"].as_str().or(f.as_str()).map(String::from)).collect()
}

#[test]
fn no_camera_map_refuses_the_run_before_launch() {
    let (s, defs) = setup(|_, _| None);
    let svc = service(&s, defs, None);
    // the launcher knows it as soon as the port and preset are picked: a blocker, Run disabled with
    // these words (owner, 2026-12-05: "no, refuse such runs")
    let planned = svc.plan_warnings(&s.layer, &s.game, "series-x-default", &Overrides::new()).expect("plan warnings");
    assert_eq!(planned.len(), 1, "{planned:?}");
    assert_eq!((planned[0].code.as_str(), planned[0].blocks), ("CAMERA_NOT_PINNED", true), "{planned:?}");
    assert!(planned[0].text.starts_with("Can't pin the camera for this port (no camera map for this game build), so the run can't be compared. Not started."),
            "{}", planned[0].text);
    // and the run refuses with the same words, before anything is launched
    let (tx, _rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    let e = svc.start_run(request(&s), sink).expect_err("refused");
    assert_eq!(e.code, "camera-not-pinned", "{e:?}");
    assert_eq!(e.message, planned[0].text);
    assert!(!s.d.join("out").exists() || std::fs::read_dir(s.d.join("out")).unwrap().next().is_none(), "nothing was started");
}

#[test]
fn a_refused_pin_measures_nothing_and_says_why() {
    // the main site's original bytes differ from the fake game's: the pin refuses to patch
    let (s, defs) = setup(|d, poses| {
        let m = camera_map(d, poses);
        let t = std::fs::read_to_string(&m).unwrap().replace("e881d84504", "e881d84505");
        write(&m, t);
        Some(m)
    });
    let svc = service(&s, defs, None);
    let out = s.d.join("out");
    let args: Vec<String> = ["launch", "--layer", &s.layer.to_string_lossy(), "--game", &s.game.to_string_lossy(), "--preset", "series-x-default",
        "--output", &out.to_string_lossy(), "--no-overlay", "--no-video", "--no-warmup", "--run"].iter().map(|a| a.to_string()).collect();
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = gtavi_bench_app::cli::run(&svc, args, &mut o, &mut e);
    let text = format!("{}{}", String::from_utf8_lossy(&o), String::from_utf8_lossy(&e));
    println!("{text}");
    assert_ne!(code, 0, "the command line fails: {text}");
    assert!(text.contains("CAMERA_NOT_PINNED"), "{text}");

    let run = the_run_folder(&out);
    let ev = lines(&run.join("events.jsonl"));
    let pin = ev.iter().find(|e| e["event"] == "camera-pin").expect("a camera-pin event");
    assert_eq!(pin["pinned"], false, "{pin}");
    assert!(pin["reason"].as_str().unwrap().contains("unexpected bytes"), "{pin}");
    assert!(ev.iter().any(|e| e["event"] == "kill" && e["graceful"] == true), "the game it started was closed gracefully");
    // nothing measured: no segment started, no frame data in any shot
    assert!(!lines(&run.join("markers.jsonl")).iter().any(|m| m["event"] == "segment-start"), "no segment started");
    let rep = report(&run);
    assert!(codes(&rep["validity"]["flags"]).contains(&"CAMERA_NOT_PINNED".to_string()), "{}", rep["validity"]);
    assert_eq!(rep["run_summary"]["shots_valid"], 0, "{}", rep["run_summary"]);
    for sh in rep["shots"].as_array().unwrap() {
        assert_eq!(sh["valid"], false, "{sh}");
        assert_eq!(sh["frame_time"]["frames"].as_u64().unwrap_or(0), 0, "{}: {}", sh["id"], sh["frame_time"]);
    }
    let flag = rep["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == "CAMERA_NOT_PINNED").expect("CAMERA_NOT_PINNED");
    // a warning since 1.0.11 (owner: "Bench warns; it does not invalidate"); the shots are "not
    // measured" because they have no frames, not because of the flag
    assert_eq!(flag["severity"], "warn", "{flag}");
    assert!(flag["detail"].as_str().unwrap().contains("nothing was measured") && flag["detail"].as_str().unwrap().contains("unexpected bytes"), "{flag}");
    let summary = std::fs::read_to_string(run.join("summary.md")).unwrap();
    assert!(summary.contains("CAMERA_NOT_PINNED"), "{summary}");
}

#[test]
fn a_pin_lost_during_the_path_stops_the_run() {
    let (s, defs) = setup(|d, poses| Some(camera_map(d, poses)));
    let svc = service(&s, defs, Some(FAULT_UNPIN_MID_RUN));
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(request(&s), sink).unwrap();
    let r = rx.recv_timeout(Duration::from_secs(240)).expect("the run ended");
    println!("{:?}: {}", r.status, r.message);
    assert_eq!(r.status, RunStatus::Failed, "{r:?}");
    assert!(r.message.contains("CAMERA_NOT_PINNED") && r.message.contains("lost"), "{}", r.message);
    assert!(r.flags.contains(&"CAMERA_NOT_PINNED".to_string()), "{:?}", r.flags);

    let run = PathBuf::from(r.run_folder.unwrap());
    let ev = lines(&run.join("events.jsonl"));
    assert!(ev.iter().any(|e| e["event"] == "camera-pin" && e["pinned"] == true && e["verified"] == true), "pinned and verified first");
    let lost = ev.iter().find(|e| e["event"] == "camera-pin-lost").expect("a camera-pin-lost event");
    assert!(lost["reason"].as_str().unwrap().contains("no longer patched"), "{lost}");
    assert!(ev.iter().any(|e| e["event"] == "kill" && e["graceful"] == true));
    let markers = lines(&run.join("markers.jsonl"));
    let started: Vec<&Value> = markers.iter().filter(|m| m["event"] == "segment-start").collect();
    assert!(!started.is_empty(), "the path started (the pin was verified first)");
    let rep = report(&run);
    // shots finished before the loss keep their (pinned) measurement; the one in progress and every
    // later one are invalid, with no frame data after the loss
    let shots = rep["shots"].as_array().unwrap();
    let k = shots.iter().position(|sh| sh["flags"].to_string().contains("CAMERA_NOT_PINNED")).expect("a shot flagged CAMERA_NOT_PINNED");
    if let Some(shot) = lost["shot"].as_str() {
        assert_eq!(shots[k]["id"], shot, "the shot in progress is the first one flagged");
    }
    // since 1.0.11 the flag is a warning: a shot is valid exactly when it has frames (the one in
    // progress keeps its frames from before the loss); the later ones are "not measured"
    for sh in &shots[k..] {
        let frames = sh["frame_time"]["frames"].as_u64().unwrap_or(0);
        assert_eq!(sh["valid"], frames > 0, "{sh}");
        assert!(sh["flags"].to_string().contains("CAMERA_NOT_PINNED"), "{}: {}", sh["id"], sh["flags"]);
    }
    for sh in &shots[k + 1..] {
        assert_eq!(sh["frame_time"]["frames"].as_u64().unwrap_or(0), 0, "not reached: {}: {}", sh["id"], sh["frame_time"]);
    }
    assert!(k < shots.len() && rep["run_summary"]["shots_valid"].as_u64().unwrap() <= k as u64 + 1, "{}", rep["run_summary"]);
    println!("{} of {} shots measured before the pin was lost in {}", k, shots.len(), lost["segment"]);
}
