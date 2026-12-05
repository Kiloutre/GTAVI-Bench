// SPDX-License-Identifier: GPL-3.0-or-later
//! The PortWatch preset end to end against bench-win's test-only `fake_game` (never the real game
//! or a real port, no desktop input). The machine's graphics card and desktop mode are injected
//! (the desktop is "3840x2160", so the output check passes). Two runs:
//!
//! - the fake's window is shown on a private desktop that is never switched to (nothing appears on
//!   the user's screen), captured through the recorder's test-only window-DC source: the run saves
//!   the evidence at the window's own size, stamped, and, as the fake's window is not 3840x2160,
//!   flags `PORTWATCH_OUTPUT_NOT_4K` in the report and the result. The window's size alone never
//!   makes the run closest (owner, 2026-12-04: "look as long as internal res is good then i'm
//!   good"); the fake logs no internal resolution, so it is "not confirmed";
//! - the window is hidden (nothing can be captured): `PORTWATCH_NO_EVIDENCE`, no picture.

mod common;
use common::*;
use bench_win::desktop::TestDesktop;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{PortwatchHost, RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

struct Case {
    run: RunResult,
    dir: PathBuf,
    events: Vec<Value>,
}

fn run_case(d: &Path, desk: Option<&TestDesktop>) -> Case {
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    if desk.is_some() {
        // 1280x720: room for a closest run's longer stamp (on a machine without DLSS files, such
        // as a CI runner, the run is closest and its stamp does not fit a 640x360 window)
        write(&game.join("fake-game.txt"), "visible = 1\nwindow = 1280x720\n");
    }
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(d, 0.03);
    let path: Value = serde_json::from_str(&std::fs::read_to_string(defs.join("paths/fake-standard.json")).unwrap()).unwrap();
    let poses: Vec<String> = path["poses"].as_object().unwrap().keys().cloned().collect();
    let cmap = camera_map(d, &poses);
    let home = d.join("home");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    write(&home.join("config.toml"), format!(
        "[run]\nallow_launch = true\nclose_apps = []\n\n[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n\n[collectors]\nnvidia_smi_path = \"\"\npresentmon_path = \"\"\n\n[video]\nsource = \"window-dc\"\n",
        fwd(&d.join("cache")), fwd(&d.join("saves")), fwd(&cmap)));
    let svc = RealService::with(home, TestOptions {
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: desk.is_none(),
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        desktop: desk.map(|d| (d.handle, d.startup_name())),
        portwatch_host: Some(PortwatchHost { gpus: vec![("NVIDIA GeForce RTX 4080".into(), Some(16384))], desktop: (Some(3840), Some(2160)) }),
        legacy_layout: true,
        cold_run_without_warmup: true,
        ..Default::default()
    });
    let req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "portwatch".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: true, evidence_screenshot: true, warmup: WarmupMode::Proceed, advanced: AdvancedSettings::default(), port_env: Overrides::new() };
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink).unwrap();
    let run = rx.recv_timeout(Duration::from_secs(180)).expect("run finished");
    let dir = PathBuf::from(run.run_folder.clone().expect("run folder"));
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    Case { run, dir, events }
}

fn report_flags(dir: &Path) -> Vec<String> {
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("report.json")).unwrap()).unwrap();
    rep["validity"]["flags"].as_array().unwrap().iter().map(|f| f["code"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_visible_window_gives_a_stamped_picture_at_its_own_size_and_the_not_4k_flag() {
    let desk = TestDesktop::create("portwatch").expect("private desktop");
    let tmp = tempfile::tempdir().unwrap();
    let c = run_case(tmp.path(), Some(&desk));
    assert_eq!(c.run.status, RunStatus::Completed, "{:?}", c.run);
    let frame = c.events.iter().find(|e| e["event"] == "portwatch-frame").unwrap_or_else(|| panic!("no portwatch-frame event: {:?}", c.events));
    assert!(frame["error"].is_null(), "{frame}");
    let (w, h) = (frame["width"].as_u64().unwrap() as u32, frame["height"].as_u64().unwrap() as u32);
    assert_eq!(frame["meets_4k"], false, "the fake's window is not 3840x2160");
    // the saved file says the size of the window's client area; not 3840x2160, which alone never
    // makes the run closest: only a missing DLSS runtime can here (this machine's DLSS files)
    let closest = c.run.not_exact.is_some();
    let (name, other) = if closest { ("portwatch-closest-evidence.png", "portwatch-evidence.png") } else { ("portwatch-evidence.png", "portwatch-closest-evidence.png") };
    assert!(!c.dir.join(other).exists());
    let png = c.dir.join(name);
    assert!(png.is_file(), "{:?}", std::fs::read_dir(&c.dir).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>());
    assert_eq!(bench_win::video::png_size(&png), Some((w, h)));
    let pw: Value = serde_json::from_str(&std::fs::read_to_string(c.dir.join("portwatch.json")).unwrap()).unwrap();
    assert_eq!(pw["saved_size"], serde_json::json!({"width": w, "height": h}), "{pw}");
    let stamp = pw["stamp"].as_str().unwrap();
    // DLSS Quality, or the closest upscaler when this machine has no DLSS files for the fake port
    assert!(stamp.starts_with("GTAVI-Bench \u{b7} ") && stamp.contains(" fps average \u{b7} "), "{stamp}");
    if closest {
        assert!(stamp.ends_with(&format!("{w}\u{d7}{h} \u{b7} PortWatch (closest) \u{b7} NOT EXACT")), "{stamp}");
    } else {
        assert!(stamp.ends_with(&format!("{w}\u{d7}{h}")), "{stamp}");
    }
    assert_eq!(pw["match"].as_str(), Some(if closest { "closest" } else { "exact" }), "{pw}");
    // the fake writes no internal-resolution line: not confirmed, and the window is said to be one
    assert_eq!(pw["resolution"].as_str(), Some(format!("internal resolution not confirmed (no log line), shown in a {w}x{h} window").as_str()), "{pw}");
    assert!(pw["internal"].is_null(), "{pw}");
    assert!(pw["fps_average"].as_f64().unwrap() > 0.0, "{pw}");
    assert_eq!(pw["ok"], !closest, "{pw}");
    // the flag is in the report and in the run's result
    assert!(report_flags(&c.dir).contains(&"PORTWATCH_OUTPUT_NOT_4K".to_string()), "{:?}", report_flags(&c.dir));
    assert!(c.run.flags.contains(&"PORTWATCH_OUTPUT_NOT_4K".to_string()), "{:?}", c.run.flags);
    assert!(!c.run.flags.contains(&"PORTWATCH_NO_EVIDENCE".to_string()), "{:?}", c.run.flags);
    assert_eq!(report_flags(&c.dir).contains(&"PORTWATCH_CLOSEST".to_string()), closest, "{:?}", report_flags(&c.dir));
    if let Some(ne) = c.run.not_exact.as_ref() {
        assert!(!ne.line.contains("(captured)"), "never the window's size: {ne:?}");
    }
    drop(desk);
}

#[test]
fn a_hidden_window_gives_no_picture_and_the_no_evidence_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let c = run_case(tmp.path(), None);
    assert_eq!(c.run.status, RunStatus::Completed, "{:?}", c.run);
    assert!(!c.dir.join("portwatch-evidence.png").exists());
    assert!(report_flags(&c.dir).contains(&"PORTWATCH_NO_EVIDENCE".to_string()), "{:?}", report_flags(&c.dir));
    assert!(c.run.flags.contains(&"PORTWATCH_NO_EVIDENCE".to_string()), "{:?}", c.run.flags);
    let pw: Value = serde_json::from_str(&std::fs::read_to_string(c.dir.join("portwatch.json")).unwrap()).unwrap();
    assert_eq!(pw["ok"], false);
    assert!(pw["problem"].is_string(), "{pw}");
}
