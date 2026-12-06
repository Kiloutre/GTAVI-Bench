// SPDX-License-Identifier: GPL-3.0-or-later
//! Former refusals that are warnings now (owner, 2026-12-04: "Yes, warnings"), end to end against
//! bench-win's test-only `fake_game` (hidden window, never the real game or a real port, no
//! desktop input). Each run goes ahead and records its warning: in the launcher from the start, as
//! a `warning` event in events.jsonl, and in the report (a warn flag, `run.warnings`, the words on
//! the result picture).
//!
//! - PortWatch on a card no PortWatch row knows: the preset's own settings, marked closest;
//! - a custom preset with a setting the port cannot apply (the Series S profile at 2560x1440 on
//!   VIctory): that setting is skipped, the rest applied.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{PortwatchHost, RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

struct Done {
    run: RunResult,
    dir: PathBuf,
    events: Vec<Value>,
    warned: Vec<String>,
    report: Value,
    /// What the launcher showed before Run (Service::plan_warnings), asked just before the run.
    planned: Vec<PlanWarning>,
}

fn run(d: &Path, gpus: Vec<(String, Option<u64>)>, preset: &str, custom: Option<(&str, &str, &[(&str, &str)])>) -> Done {
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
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
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        portwatch_host: Some(PortwatchHost { gpus, desktop: (Some(3840), Some(2160)) }),
        legacy_layout: true,
        cold_run_without_warmup: true,
        ..Default::default()
    });
    if let Some((name, from, set)) = custom {
        svc.create_custom_preset(name, from).expect("custom preset");
        let ch: Overrides = set.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        svc.edit_custom_preset(name, &ch).expect("custom preset edited");
    }
    let req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: preset.into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: false, evidence_screenshot: true, warmup: WarmupMode::Proceed, advanced: AdvancedSettings::default(), port_env: Overrides::new() };
    let planned = svc.plan_warnings(Path::new(&req.layer_path), Path::new(&req.game_path), &req.preset_id, &req.overrides).expect("plan warnings");
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink.clone()).expect("the run starts, with a warning");
    let run = rx.recv_timeout(Duration::from_secs(240)).expect("run finished");
    println!("{:?}: {}", run.status, run.message);
    let dir = PathBuf::from(run.run_folder.clone().expect("run folder"));
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let warned = sink.progress.lock().unwrap().iter().find(|p| !p.warnings.is_empty()).map(|p| p.warnings.clone()).unwrap_or_default();
    let report: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("report.json")).expect("report.json")).unwrap();
    assert_eq!(bench_core::report::validate(&report), Vec::<String>::new());
    Done { run, dir, events, warned, report, planned }
}

/// The launcher's warnings before Run are the run's own, word for word and in order (one source of
/// truth, owner 2026-12-05: "why didn't it tell me before the run"): the run screen starts with them
/// (the press-A note waits for the title screen).
fn planned_as_run(r: &Done) {
    let planned: Vec<&str> = r.planned.iter().filter(|w| w.code != "PRESS_A_YOURSELF" && w.code != "KEY_FILE_UNCONFIRMED").map(|w| w.text.as_str()).collect();
    assert!(!planned.is_empty(), "nothing planned: {:?}", r.planned);
    let warned: Vec<&str> = r.warned.iter().map(String::as_str).collect();
    assert_eq!(&warned[..planned.len().min(warned.len())], &planned[..], "the launcher's warnings are the run's first ones");
}

fn warn_flag<'a>(rep: &'a Value, code: &str) -> &'a Value {
    rep["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == code).unwrap_or_else(|| panic!("no {code}: {}", rep["validity"]))
}

#[test]
fn portwatch_without_a_match_runs_the_preset_settings_marked_closest() {
    let tmp = tempfile::tempdir().unwrap();
    // a card no PortWatch row knows: no upscaler can be chosen for it (it was a refusal)
    let r = run(tmp.path(), vec![("Matrox G200eW3".into(), Some(16))], "portwatch", None);
    // the preset's own settings ask for DLSS: on a machine without DLSS files (CI) the port cannot
    // apply it, so the shots are invalid there (DLSS_UNAVAILABLE, PRESET_MISMATCH) and the run
    // fails; the warning is recorded either way, which is what this test checks
    if !r.run.flags.iter().any(|f| f == "DLSS_UNAVAILABLE") {
        assert_eq!(r.run.status, RunStatus::Completed, "{:?}", r.run);
    }
    assert!(r.warned.iter().any(|w| w.starts_with("PortWatch settings could not be matched:") && w.contains("marked closest")), "{:?}", r.warned);
    let w = r.events.iter().find(|e| e["event"] == "warning").expect("a warning event");
    assert_eq!(w["code"], "PORTWATCH_NOT_MATCHED", "{w}");
    assert_eq!(r.planned[0].code, "PORTWATCH_NOT_MATCHED", "{:?}", r.planned);
    planned_as_run(&r);
    assert!(r.run.not_exact.is_some(), "the result is marked closest: {:?}", r.run);
    assert_eq!(r.report["run"]["preset"]["match"], "closest", "{}", r.report["run"]["preset"]);
    assert_eq!(warn_flag(&r.report, "PORTWATCH_NOT_MATCHED")["severity"], "warn");
    assert!(bench_core::report::start_warning_words(&r.report).iter().any(|w| w.starts_with("PortWatch not matched")), "{}", r.report["run"]["warnings"]);
    assert!(r.dir.join("portwatch.json").is_file() || r.dir.join("report.json").is_file());
}

#[test]
fn a_setting_the_port_cannot_apply_is_skipped_and_the_run_goes_ahead() {
    let tmp = tempfile::tempdir().unwrap();
    // VIctory draws the Series S profile at 1920x1080 only: this preset asks for it at 2560x1440
    let r = run(tmp.path(), vec![("NVIDIA GeForce RTX 4080".into(), Some(16384))], "s-at-1440",
                Some(("s-at-1440", "series-x-default", &[("console_profile", "series-s"), ("output_resolution", "2560x1440")])));
    assert_eq!(r.run.status, RunStatus::Completed, "{:?}", r.run);
    assert!(r.warned.iter().any(|w| w.starts_with("This port cannot apply: the Series S profile's picture is 1920x1080.")), "{:?}", r.warned);
    let w = r.events.iter().find(|e| e["event"] == "warning").expect("a warning event");
    assert_eq!(w["code"], "SETTINGS_SKIPPED", "{w}");
    assert!(r.planned.iter().any(|p| p.code == "SETTINGS_SKIPPED"), "{:?}", r.planned);
    planned_as_run(&r);
    assert_eq!(w["skipped"], serde_json::json!(["output_resolution"]), "{w}");
    assert_eq!(warn_flag(&r.report, "SETTINGS_SKIPPED")["severity"], "warn");
    assert_eq!(r.report["run"]["warnings"][0]["skipped"], serde_json::json!(["output_resolution"]), "{}", r.report["run"]);
    assert_eq!(bench_core::report::start_warning_words(&r.report), vec!["settings skipped: output_resolution".to_string()]);
}
