// SPDX-License-Identifier: GPL-3.0-or-later
//! Headless tests of the command layer: the Tauri commands through the mock runtime's IPC (no window
//! is ever shown: tauri::test uses a fake runtime), the mock service, and the CLI dispatch.

use gtavi_bench_app::dto::*;
use gtavi_bench_app::mock::MockService;
use gtavi_bench_app::service::{RunSink, Service};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
use tauri::webview::InvokeRequest;

fn svc(dir: &Path) -> Arc<MockService> {
    Arc::new(MockService::with(dir.to_path_buf(), 0.0005))
}

fn app(dir: &Path) -> (tauri::App<tauri::test::MockRuntime>, tauri::WebviewWindow<tauri::test::MockRuntime>) {
    let app = gtavi_bench_app::builder(mock_builder(), svc(dir)).build(mock_context(noop_assets())).expect("app builds");
    let w = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().expect("mock window");
    (app, w)
}

fn invoke(w: &tauri::WebviewWindow<tauri::test::MockRuntime>, cmd: &str, args: Value) -> Result<Value, Value> {
    let r = get_ipc_response(w, InvokeRequest {
        cmd: cmd.into(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: "http://tauri.localhost".parse().unwrap(),
        body: InvokeBody::Json(args),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_string(),
    });
    r.map(|b| b.deserialize::<Value>().unwrap())
}

#[test]
fn ipc_commands_answer_with_camel_case_json() {
    let tmp = tempfile::tempdir().unwrap();
    let (_app, w) = app(tmp.path());

    let info = invoke(&w, "app_info", json!({})).unwrap();
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info["service"], "mock");

    let det = invoke(&w, "detect_layer", json!({"path": "C:\\layers\\victory\\victory.exe"})).unwrap();
    assert_eq!(det["support"]["level"], "supported");
    assert_eq!(det["profileId"], "victory");
    assert_eq!(det["kind"], "build");

    let src = invoke(&w, "detect_layer", json!({"path": "C:\\layers\\my-layer\\src"})).unwrap();
    assert_eq!(src["kind"], "source");
    assert_eq!(src["support"]["level"], "unsupported");
    // nothing built in it: the hint says where a build usually is (a built one would be picked instead)
    assert!(src["support"]["suggestion"].is_null());
    assert!(src["support"]["reasons"][0].as_str().unwrap().starts_with("This is source code, not a build: pick the built exe (usually target\\release\\"), "{}", src["support"]);

    let game = invoke(&w, "validate_game_folder", json!({"path": "D:\\Games\\GTAVI"})).unwrap();
    assert_eq!(game["ok"], true);

    let presets = invoke(&w, "list_presets", json!({})).unwrap();
    assert_eq!(presets.as_array().unwrap().len(), 5);
    assert_eq!(presets.as_array().unwrap().iter().filter(|p| p["default"] == true).count(), 1);
    // PortWatch is the default (owner, 2026-12-04), listed first
    assert_eq!((presets[0]["id"].as_str(), presets[0]["default"].as_bool()), (Some("portwatch"), Some(true)));
    // closest PortWatch is known before Run: the "Not exact" badge and the warning under the preset,
    // Run allowed (the mock's 1440p port stands for a 2560x1440 desktop and a port that cannot set
    // the resolution); a port made for another card maker has no PortWatch match (xmem): Run is
    // allowed too, with the preset's own settings, marked closest (owner, 2026-12-04: "Yes,
    // warnings"); others: neither
    let pw = invoke(&w, "effective_settings", json!({"presetId": "portwatch", "overrides": {}, "layer": "C:\\layers\\victory-1440p\\victory.exe"})).unwrap();
    assert!(pw["runBlocker"].is_null(), "{pw}");
    assert_eq!(pw["notExact"]["badge"], "Not exact", "{pw}");
    assert_eq!(pw["notExact"]["warning"], "Not exact PortWatch: output 2560x1440 instead of 3840x2160 (your desktop is 2560x1440).", "{pw}");
    assert!(pw["notExact"]["exactHint"].as_str().unwrap().starts_with("set your desktop to 3840x2160"), "{pw}");
    assert!(pw["notExact"]["steps"].as_str().unwrap().contains("DSR"), "{pw}");
    assert!(pw["notExact"]["title"].as_str().unwrap().contains("output 2560x1440 instead of 3840x2160"), "{pw}");
    // the warnings before Run (owner, 2026-12-05: "why didn't it tell me before the run")
    let plan = invoke(&w, "plan_warnings", json!({"layer": "C:\\layers\\victory-1440p\\victory.exe", "game": "D:\\Games\\GTAVI", "presetId": "portwatch", "overrides": {}})).unwrap();
    assert_eq!(plan[0], json!({"code": "PORTWATCH_CLOSEST", "text": pw["notExact"]["warning"], "blocks": false}), "{plan}");
    let locked = invoke(&w, "plan_warnings", json!({"layer": "C:\\layers\\cold-locked\\victory-fps.exe", "game": "D:\\Games\\GTAVI", "presetId": "series-x-default", "overrides": {}})).unwrap();
    let codes: Vec<&str> = locked.as_array().unwrap().iter().map(|x| x["code"].as_str().unwrap()).collect();
    assert_eq!(codes, ["PRESS_A_YOURSELF", "CACHE_NOT_WARM"], "{locked}");
    // a camera that can't be pinned: a refusal, not a warning (owner, 2026-12-05: "no, refuse such runs")
    let refused = invoke(&w, "plan_warnings", json!({"layer": "C:\\layers\\nomap\\victory.exe", "game": "D:\\Games\\GTAVI", "presetId": "series-x-default", "overrides": {}})).unwrap();
    assert_eq!(refused, json!([{"code": "CAMERA_NOT_PINNED", "blocks": true,
        "text": "Can't pin the camera for this port (no camera map for this game build), so the run can't be compared. Not started."}]), "{refused}");
    let no = invoke(&w, "effective_settings", json!({"presetId": "portwatch", "overrides": {}, "layer": "C:\\layers\\xmem\\victory.exe"})).unwrap();
    assert!(no["runBlocker"].is_null(), "{no}");
    assert_eq!(no["notExact"]["badge"], "Not exact", "{no}");
    assert!(no["notExact"]["line"].as_str().unwrap().contains("the preset's own settings"), "{no}");
    let ok = invoke(&w, "effective_settings", json!({"presetId": "portwatch", "overrides": {}, "layer": "C:\\layers\\victory\\victory.exe"})).unwrap();
    assert!(ok["runBlocker"].is_null() && ok["notExact"].is_null(), "{ok}");

    assert!(presets.as_array().unwrap().iter().all(|p| p["kind"] == "base" && p["locked"] == true));
    let eff = invoke(&w, "effective_settings", json!({"presetId": "series-x-default", "overrides": {}, "layer": null})).unwrap();
    assert_eq!(eff["custom"], false);
    assert_eq!(eff["kind"], "base");
    // Base presets are locked: per-setting changes are refused.
    let locked = invoke(&w, "effective_settings", json!({"presetId": "series-x-default", "overrides": {"upscaler_mode": "balanced"}, "layer": null})).unwrap_err();
    assert_eq!(locked["code"], "preset-locked");

    let cache = invoke(&w, "check_shader_cache", json!({"layer": "C:\\cold\\victory.exe", "game": "D:\\Games\\GTAVI", "presetId": "series-x-default", "overrides": {}})).unwrap();
    assert_eq!(cache["state"], "cold");

    let up = invoke(&w, "check_updates", json!({"channel": "stable", "repo": ""})).unwrap();
    assert_eq!(up["status"], "disabled");
    let inst = invoke(&w, "install_update", json!({"channel": "prerelease", "repo": "someone/gtavi-bench"})).unwrap();
    assert_eq!(inst["restartRequired"], true);
    let none = invoke(&w, "install_update", json!({"channel": "stable", "repo": ""})).unwrap();
    assert_eq!(none["restartRequired"], false);

    let shots = invoke(&w, "shots", json!({})).unwrap();
    assert_eq!(shots.as_array().unwrap().len(), 4);

    // config round trip through the commands (in the temp folder)
    let mut cfg = invoke(&w, "load_config", json!({})).unwrap();
    assert_eq!(cfg["overlay"], true);
    cfg["layerPath"] = json!("C:\\layers\\victory\\victory.exe");
    cfg["advanced"]["warmup"] = json!("warm");
    invoke(&w, "save_config", json!({"cfg": cfg})).unwrap();
    let back = invoke(&w, "load_config", json!({})).unwrap();
    assert_eq!(back["layerPath"], "C:\\layers\\victory\\victory.exe");
    assert_eq!(back["advanced"]["warmup"], "warm");
    assert!(tmp.path().join("app-config.json").is_file());
}

#[test]
fn ipc_run_refuses_until_the_cache_question_is_answered() {
    let tmp = tempfile::tempdir().unwrap();
    let (_app, w) = app(tmp.path());
    let req = json!({"layerPath": "C:\\layers\\victory-xmem\\victory.exe", "gamePath": "D:\\Games\\GTAVI", "presetId": "series-x-default",
        "overrides": {}, "outputDir": "", "overlay": true, "warmup": "ask"});
    let e = invoke(&w, "start_run", json!({"req": req})).unwrap_err();
    assert_eq!(e["code"], "cache-not-warm");
    let mut req2 = req.clone();
    req2["layerPath"] = json!("C:\\elsewhere\\notalayer.exe");
    assert_eq!(invoke(&w, "start_run", json!({"req": req2})).unwrap_err()["code"], "unsupported-layer");
}

#[derive(Default)]
struct Collect {
    progress: Mutex<Vec<RunProgress>>,
    done: Mutex<Option<mpsc::Sender<RunResult>>>,
}

impl RunSink for Collect {
    fn progress(&self, p: &RunProgress) {
        self.progress.lock().unwrap().push(p.clone());
    }
    fn finished(&self, r: &RunResult) {
        self.done.lock().unwrap().take().unwrap().send(r.clone()).unwrap();
    }
}

fn request(layer: &str, warmup: WarmupMode) -> RunRequest {
    RunRequest { short_run: false, layer_path: layer.into(), game_path: r"D:\Games\GTAVI".into(), preset_id: "series-x-default".into(),
        overrides: Overrides::new(), output_dir: r"D:\out".into(), overlay: true, video: true, evidence_screenshot: true, warmup, advanced: AdvancedSettings::default(), port_env: Overrides::new() }
}

#[test]
fn mock_run_reports_progress_and_a_result() {
    let tmp = tempfile::tempdir().unwrap();
    let s = svc(tmp.path());
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { done: Mutex::new(Some(tx)), ..Default::default() });
    // Run never warms by itself: a cold cache with nothing chosen (or the old auto setting) is refused
    for asked in [WarmupMode::Ask, WarmupMode::Warm] {
        let e = s.start_run(request("C:\\cold\\victory.exe", asked), Arc::new(Collect::default())).unwrap_err();
        assert_eq!(e.code, "cache-not-warm", "{asked:?}");
        assert!(e.message.contains("Warm shaders and run") && e.message.contains("Run anyway"), "{}", e.message);
    }
    let h = s.start_run(request("C:\\cold\\victory.exe", WarmupMode::WarmThenMeasure), sink.clone()).unwrap();
    assert!(h.run_folder.starts_with("D:\\out\\"));
    let r = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(r.status, RunStatus::Completed);
    assert_eq!(r.shots.len(), 4);
    assert!(r.flags.contains(&"WARM_THEN_MEASURE".to_string()), "{:?}", r.flags);
    assert!(!r.flags.contains(&"WARMUP_PASS".to_string()), "the measured result is not a warm-up pass: {:?}", r.flags);
    let p = sink.progress.lock().unwrap();
    assert!(p.iter().any(|x| x.phase == RunPhase::Warmup));
    let measuring: Vec<_> = p.iter().filter(|x| x.phase == RunPhase::Measuring).collect();
    assert_eq!(measuring.first().unwrap().shot_index, Some(0));
    assert_eq!(measuring.last().unwrap().shot_index, Some(3));
    assert!(measuring.iter().all(|x| x.ends_in_s.is_some() && x.progress.is_some() && x.private_commit_gib.is_some()));
    assert!(p.iter().filter(|x| x.phase == RunPhase::Preflight).all(|x| x.progress.is_none()));
}

#[test]
fn warm_up_only_stops_before_measuring_and_writes_no_report() {
    let tmp = tempfile::tempdir().unwrap();
    let s = svc(tmp.path());
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { done: Mutex::new(Some(tx)), ..Default::default() });
    s.start_run(request("C:\\cold\\victory.exe", WarmupMode::Only), sink.clone()).unwrap();
    let r = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert!(r.message.starts_with("Shaders warmed"), "{}", r.message);
    assert!(r.report_path.is_none() && r.result.is_none() && r.shots.is_empty(), "{r:?}");
    let p = sink.progress.lock().unwrap();
    assert!(p.iter().any(|x| x.phase == RunPhase::Warmup), "the warm-up pass ran");
    assert!(!p.iter().any(|x| matches!(x.phase, RunPhase::Settling | RunPhase::Measuring | RunPhase::Reporting)), "nothing measured or reported");
    assert_eq!(p.last().unwrap().phase, RunPhase::Closing);
    // over IPC the request says "only"
    assert_eq!(serde_json::to_value(WarmupMode::Only).unwrap(), "only");
}

#[test]
fn mock_run_can_be_cancelled_and_only_one_runs_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(MockService::with(tmp.path().to_path_buf(), 0.01));
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { done: Mutex::new(Some(tx)), ..Default::default() });
    let h = s.start_run(request("C:\\layers\\victory\\victory.exe", WarmupMode::Ask), sink).unwrap();
    let (tx2, _rx2) = mpsc::channel();
    let busy = s.start_run(request("C:\\layers\\victory\\victory.exe", WarmupMode::Ask),
        Arc::new(Collect { done: Mutex::new(Some(tx2)), ..Default::default() })).unwrap_err();
    assert_eq!(busy.code, "busy");
    assert_eq!(s.cancel_run("nope").unwrap_err().code, "no-such-run");
    s.cancel_run(&h.run_id).unwrap();
    let r = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(r.status, RunStatus::Cancelled);
}

fn cli(args: &[&str]) -> (i32, String) {
    let tmp = tempfile::tempdir().unwrap();
    let s = svc(tmp.path());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = gtavi_bench_app::cli::run(s.as_ref(), args.iter().copied(), &mut out, &mut err);
    (code, String::from_utf8_lossy(&out).into_owned() + &String::from_utf8_lossy(&err))
}

#[test]
fn cli_update_checks_then_installs_only_with_yes() {
    let (c, o) = cli(&["update"]);
    assert_eq!(c, 0, "{o}");
    assert!(o.contains("Updates are off"), "{o}");
    let (c, o) = cli(&["update", "--channel", "prerelease", "--repo", "someone/gtavi-bench"]);
    assert_eq!(c, 0, "{o}");
    assert!(o.contains("is available") && o.contains("update --yes") && !o.contains("Updated"), "{o}");
    let (c, o) = cli(&["update", "--yes", "--channel", "prerelease", "--repo", "someone/gtavi-bench"]);
    assert_eq!(c, 0, "{o}");
    assert!(o.contains("Updated"), "{o}");
    let (c, o) = cli(&["update", "--rollback"]);
    assert_eq!(c, 1, "the mock cannot roll back: {o}");
}

#[test]
fn cli_dispatches_to_the_service() {
    let (c, o) = cli(&["selftest"]);
    assert_eq!(c, 0, "{o}");
    assert!(o.contains("selftest: ok"));

    let (c, o) = cli(&["detect", "C:\\layers\\victory-xmem\\victory.exe"]);
    assert_eq!(c, 0);
    assert!(o.starts_with("[PARTIAL] victory-xmem"), "{o}");

    let (c, o) = cli(&["detect", "C:\\x\\other.exe"]);
    assert_eq!(c, 1);
    assert!(o.contains("[UNSUPPORTED]"));

    let (c, o) = cli(&["launch", "--layer", "C:\\layers\\victory\\victory.exe", "--game", "D:\\Games\\GTAVI", "--set", "upscaler_mode=balanced"]);
    assert_ne!(c, 0, "{o}");   // --set on a base preset is refused, with the way to a custom preset
    assert!(o.contains("locked") && o.contains("custom preset"), "{o}");

    let (c, o) = cli(&["launch", "--layer", "C:\\layers\\victory\\victory.exe", "--game", "D:\\Games\\GTAVI", "--no-warmup"]);
    assert_eq!(c, 0, "{o}");
    assert!(o.contains("plan ready"));

    // --warmup-only: the warm-up pass whatever the cache state (the plan says so)
    let (c, o) = cli(&["launch", "--layer", "C:\\layers\\victory\\victory.exe", "--game", "D:\\Games\\GTAVI", "--warmup-only"]);
    assert_eq!(c, 0, "{o}");
    assert!(o.contains("warm-up pass: yes: only the warm-up pass was asked"), "{o}");
    let (c, _) = cli(&["launch", "--layer", "C:\\layers\\victory\\victory.exe", "--game", "D:\\Games\\GTAVI", "--warmup-only", "--no-warmup"]);
    assert_ne!(c, 0, "--warmup-only conflicts with --no-warmup");
    // --warm-then-run: the warm-up, then the measured pass in the same game process
    let (c, o) = cli(&["launch", "--layer", "C:\\layers\\victory\\victory.exe", "--game", "D:\\Games\\GTAVI", "--warm-then-run"]);
    assert_eq!(c, 0, "{o}");
    assert!(o.contains("warm-up pass: in the same game process"), "{o}");
    let (c, _) = cli(&["launch", "--layer", "C:\\layers\\victory\\victory.exe", "--game", "D:\\Games\\GTAVI", "--warm-then-run", "--no-warmup"]);
    assert_ne!(c, 0, "--warm-then-run conflicts with --no-warmup");

    let tmp = tempfile::tempdir().unwrap();
    let good = tmp.path().join("good.json");
    let bad = tmp.path().join("bad.json");
    std::fs::write(&good, r#"{"schema": "gtavi-bench/report/1.1.0"}"#).unwrap();
    std::fs::write(&bad, "{}").unwrap();
    let (c, o) = cli(&["validate", good.to_str().unwrap(), bad.to_str().unwrap()]);
    assert_eq!(c, 1);
    assert!(o.contains(": ok") && o.contains("1 error(s)"), "{o}");

    let (c, o) = cli(&["report-from-run", "D:\\runs\\x", "--scenario", "standard"]);
    assert_eq!(c, 1);
    assert!(o.contains("needs the real service"), "{o}");

    let (c, _) = cli(&["no-such-command"]);
    assert_eq!(c, 2);
}

#[test]
fn ui_assets_are_embedded_in_the_binary() {
    let ctx: tauri::Context<tauri::test::MockRuntime> = tauri::generate_context!();
    for f in ["index.html", "app.css", "app.js", "logic.js", "preview.js"] {
        let bytes = ctx.assets().get(&f.into()).unwrap_or_else(|| panic!("{f} is not embedded"));
        assert!(!bytes.is_empty());
    }
    assert_eq!(ctx.package_info().version.to_string(), env!("CARGO_PKG_VERSION"));
}
