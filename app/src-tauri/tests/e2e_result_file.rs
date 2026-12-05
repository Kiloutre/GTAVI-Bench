// SPDX-License-Identifier: GPL-3.0-or-later
//! One file per run, end to end against bench-win's test-only `fake_game` (hidden window, never
//! the real game or a real port, no desktop input): the run folder ends with `<run>.html` (the
//! report embedded, read back), `<run>.png` (the result image) and, without "keep raw data", no
//! raw files unless the run is invalid or failed (then data/ stays and the note says why). With
//! "keep raw data" data/ holds them, and the run folder still loads through data/.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn run_case(d: &Path, keep_raw: bool) -> (RunResult, PathBuf) {
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    write(&game.join("fake-game.txt"), "");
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
        legacy_layout: false,
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        ..Default::default()
    });
    let advanced = AdvancedSettings { keep_raw, ..AdvancedSettings::default() };
    let req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: false, evidence_screenshot: true, warmup: WarmupMode::Proceed, advanced, port_env: Overrides::new() };
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink).unwrap();
    let run = rx.recv_timeout(Duration::from_secs(180)).expect("run finished");
    let dir = PathBuf::from(run.run_folder.clone().expect("run folder"));
    (run, dir)
}

fn check_files(run: &RunResult, dir: &Path) -> (RunFiles, Value) {
    let f = run.result.clone().unwrap_or_else(|| panic!("no result files: {run:?}"));
    let html = PathBuf::from(f.html_path.clone().expect("html"));
    let png = PathBuf::from(f.image_path.clone().expect("png"));
    assert_eq!(html.parent().unwrap(), dir, "the HTML is at the top of the run folder");
    assert_eq!(png.with_extension("html"), html, "<run>.png beside <run>.html");
    let bytes = std::fs::read(&png).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let text = std::fs::read_to_string(&html).unwrap();
    assert!(text.contains("gtavi-bench-report"), "the report is embedded");
    let (rep, _) = gtavi_bench_app::resultfile::read_any(&html).unwrap();
    assert!(rep["score"]["version"].is_string(), "the embedded report has its score section");
    assert!(f.display.is_some(), "the results screen gets the score in plain words");
    assert!(!f.raw_note.is_empty());
    (f, rep)
}

#[test]
fn without_keep_raw_only_the_html_and_image_stay() {
    let tmp = tempfile::tempdir().unwrap();
    let (run, dir) = run_case(tmp.path(), false);
    let (f, rep) = check_files(&run, &dir);
    let data = dir.join("data");
    let usable = run.status == RunStatus::Completed && rep["validity"]["valid"] == true;
    if usable {
        assert!(!data.join("run.json").exists(), "raw files deleted after the read-back: {}", f.raw_note);
        assert!(!f.raw_kept);
        assert!(run.report_path.as_deref().is_some_and(|p| p.ends_with(".html")), "{:?}", run.report_path);
    } else {
        // an invalid or failed run keeps its raw files, and says why
        assert!(data.join("run.json").is_file(), "{}", f.raw_note);
        assert!(f.raw_note.contains("kept"), "{}", f.raw_note);
    }
    assert!(!dir.join("run.json").exists(), "nothing raw at the top of the run folder");
}

#[test]
fn keep_raw_keeps_data_and_the_folder_still_loads() {
    let tmp = tempfile::tempdir().unwrap();
    let (run, dir) = run_case(tmp.path(), true);
    let (f, _) = check_files(&run, &dir);
    assert!(f.raw_kept, "{}", f.raw_note);
    assert!(dir.join("data").join("run.json").is_file());
    assert!(dir.join("data").join("report.json").is_file());
    // the run folder (not data/) is enough to load it again
    assert_eq!(bench_core::runfolder::raw_folder(&dir), dir.join("data"));
    assert!(bench_core::runfolder::load(&dir, false).is_ok());
}
