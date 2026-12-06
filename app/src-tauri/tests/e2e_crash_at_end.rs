// SPDX-License-Identifier: GPL-3.0-or-later
//! 1.0.26, end to end against bench-win's test-only `fake_game` (hidden window, never the real game
//! or a real port, no desktop input): a port that crashes by itself at the end of the run, once
//! every shot has frame times, gives a completed run with the warning PORT_CRASHED_AT_END (larp,
//! 2026-12-06: the graphics device was lost about 2 s before the end of the last shot and 1.0.25
//! said "The test did not complete"). The test makes the fake game crash at a moment it picks:
//! it watches the run's markers and writes `fake-crash.txt` next to the game exe.
//! (a) during the last shot, after a warm-up in the same process (the measured pass keeps the
//! warm-up's camera setup: `measured-pass-setup`, one pin); (b) after the last shot, while the
//! scouting survey plays, before Bench's close; (c) with the last shot still to come: the 1.0.25
//! failure stands and the measured shots keep their numbers.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const LAST_SHOT: &str = "swamp-village-wide";

/// When the fake game crashes: at the `segment-start` marker that `trigger` accepts, `after_s` later.
struct Crash {
    trigger: fn(&Value) -> bool,
    after_s: f64,
}

struct Case {
    run: RunResult,
    dir: PathBuf,
    raw: PathBuf,
    events: Vec<Value>,
    /// the marker the crash was armed at, when it was
    armed: Option<Value>,
}

fn run_case(d: &Path, crash: Crash, warm_then_measure: bool, scout: bool) -> Case {
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    write(&game.join("fake-game.txt"), "");
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(d, 0.1);
    let path: Value = serde_json::from_str(&std::fs::read_to_string(defs.join("paths/fake-standard.json")).unwrap()).unwrap();
    assert_eq!(path["segments"].as_array().unwrap().last().unwrap()["id"], LAST_SHOT, "the path's last segment is its last shot");
    let poses: Vec<String> = path["poses"].as_object().unwrap().keys().cloned().collect();
    let cmap = camera_map(d, &poses);
    let home = d.join("home");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let scout_toml = if scout { "[scout]\nenabled = true\ndirections = 2\ndistances_m = [15]\nlooks = [\"back\"]\nhold_s = 1\nmove_s = 2\n\n" } else { "" };
    write(&home.join("config.toml"), format!(
        "[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n\n{scout_toml}[collectors]\nnvidia_smi_path = \"\"\npresentmon_path = \"\"\n",
        fwd(&d.join("cache")), fwd(&d.join("saves")), fwd(&cmap)));
    let svc = RealService::with(home, TestOptions {
        legacy_layout: false,
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        cold_run_without_warmup: !warm_then_measure,
        ..Default::default()
    });
    let advanced = AdvancedSettings { keep_raw: true, ..AdvancedSettings::default() };
    let req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: false, evidence_screenshot: false,
        warmup: if warm_then_measure { WarmupMode::WarmThenMeasure } else { WarmupMode::Proceed },
        advanced, port_env: Overrides::new() };
    // the watcher: the run folder's markers (only the measured pass writes them), the crash armed once
    let done = Arc::new(AtomicBool::new(false));
    let armed: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let watcher = {
        let (done, armed, out, file) = (done.clone(), armed.clone(), d.join("out"), game.join("fake-crash.txt"));
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) && armed.lock().unwrap().is_none() {
                let markers = std::fs::read_dir(&out).into_iter().flatten().flatten().map(|e| e.path().join("markers.jsonl"))
                    .filter_map(|p| std::fs::read_to_string(p).ok()).collect::<Vec<_>>().join("\n");
                if let Some(m) = markers.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .find(|m| m["event"] == "segment-start" && (crash.trigger)(m)) {
                    std::fs::write(&file, format!("{}", crash.after_s)).unwrap();
                    *armed.lock().unwrap() = Some(m);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink).unwrap();
    let run = rx.recv_timeout(Duration::from_secs(480)).expect("run finished");
    done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    println!("{:?}: {}", run.status, run.message);
    let dir = PathBuf::from(run.run_folder.clone().expect("run folder"));
    let raw = if dir.join("data").join("events.jsonl").is_file() { dir.join("data") } else { dir.clone() };
    let events = std::fs::read_to_string(raw.join("events.jsonl")).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let armed = armed.lock().unwrap().clone();
    Case { run, dir, raw, events, armed }
}

fn events<'a>(c: &'a Case, name: &str) -> Vec<&'a Value> {
    c.events.iter().filter(|e| e["event"] == name).collect()
}

fn report(c: &Case) -> Value {
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(c.raw.join("report.json")).expect("report.json")).unwrap();
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());
    rep
}

/// (a) and (b): a completed run, every shot counted, the warning with its reason, run.json
/// completed, the result file read back by the app's result code.
fn assert_completed_with_warning(c: &Case, when: &str) -> Value {
    assert!(c.armed.is_some(), "the crash was armed");
    assert_eq!(events(c, "crash").len(), 1, "the port crashed once: {:?}", c.events);
    assert_eq!(c.run.status, RunStatus::Completed, "{:?}", c.run);
    assert!(c.run.message.starts_with("Done: 10 of 10 shots measured. Warning: The game crashed"), "{}", c.run.message);
    assert!(c.run.message.contains("(PORT_CRASHED_AT_END)") && !c.run.message.contains("did not complete") && !c.run.message.contains("failed"),
            "{}", c.run.message);
    assert!(c.run.flags.iter().any(|f| f == "PORT_CRASHED_AT_END"), "{:?}", c.run.flags);
    // no second start after a crash once the world was reached
    assert!(events(c, "relaunch").is_empty(), "{:?}", c.events);
    let rep = report(c);
    assert_eq!((rep["run_summary"]["shots_valid"].as_u64(), rep["run_summary"]["shots_total"].as_u64()), (Some(10), Some(10)), "{}", rep["run_summary"]);
    assert!(rep["shots"].as_array().unwrap().iter().all(|s| s["frame_time"]["frames"].as_f64().unwrap_or(0.0) > 0.0), "every shot measured");
    let flag = rep["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == "PORT_CRASHED_AT_END").cloned().expect("PORT_CRASHED_AT_END");
    assert_eq!(flag["severity"], "warn", "{flag}");
    let detail = flag["detail"].as_str().unwrap();
    // the exception as the port's log wrote it (the fake game's line: lower case), with its words
    assert!(detail.starts_with("The game crashed (exception 0xc0000005: an access violation)") && detail.contains("all 10 shots have frame times")
            && detail.contains("Crash log: "),
            "{detail}");
    let pe = &rep["run"]["port_ended"];
    assert_eq!((pe["completed"].as_bool(), pe["code"].as_str(), pe["kind"].as_str(), pe["when"].as_str()),
               (Some(true), Some("PORT_CRASHED_AT_END"), Some("crash"), Some(when)), "{pe}");
    assert!(rep["run"].get("ended_early").is_none_or(|v| v.is_null()), "{}", rep["run"]);
    assert!(!rep["validity"]["flags"].to_string().contains("RUN_ENDED_EARLY"), "{}", rep["validity"]["flags"]);
    // run.json: completed, the port's end kept as a record, no failure
    let rj: Value = serde_json::from_str(&std::fs::read_to_string(c.raw.join("run.json")).unwrap()).unwrap();
    assert_eq!(rj["status"], "completed", "{rj}");
    assert!(rj["failure"].is_null(), "{}", rj["failure"]);
    assert!(rj["port_ended"]["warning"].as_str().is_some_and(|w| w.contains("PORT_CRASHED_AT_END")), "{}", rj["port_ended"]);
    // summary.md and the result file say the test is complete
    let summary = std::fs::read_to_string(c.raw.join("summary.md")).unwrap();
    assert!(summary.contains("**The game crashed at the end of the run: the test is complete.**") && !summary.contains("did not complete"), "{summary}");
    let f = c.run.result.clone().unwrap_or_else(|| panic!("no result files: {:?}", c.run));
    let html = PathBuf::from(f.html_path.clone().expect("html"));
    let (back, _) = gtavi_bench_app::resultfile::read_any(&html).unwrap();
    assert_eq!(back["run"]["port_ended"]["code"], "PORT_CRASHED_AT_END", "the app reads the result file back");
    let text = std::fs::read_to_string(&html).unwrap();
    assert!(text.contains("The game crashed at the end of the run: the test is complete") && !text.contains("did not complete"));
    assert!(c.raw.join("stdout.txt").is_file(), "the crash log is kept in data/");
    rep
}

#[test]
fn a_crash_during_the_last_shot_is_a_completed_run_with_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    // the last shot is 1.6 s at this scale: the crash about 0.9 s before its end
    let c = run_case(tmp.path(), Crash { trigger: |m| m["id"] == LAST_SHOT, after_s: 0.7 }, true, false);
    let rep = assert_completed_with_warning(&c, "during_last_shot");
    let pe = &rep["run"]["port_ended"];
    assert_eq!(pe["last_shot"], LAST_SHOT, "{pe}");
    let (got, planned) = (pe["last_shot_recorded_s"].as_f64().unwrap(), pe["last_shot_planned_s"].as_f64().unwrap());
    assert!(got > 0.0 && got < planned - 0.5, "{pe}");
    assert!(pe["text"].as_str().unwrap().contains(&format!("the last shot holds {got:.1} s of its {planned:.0} s")), "{pe}");
    let inc = rep["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == "SEGMENT_INCOMPLETE").cloned().expect("SEGMENT_INCOMPLETE");
    assert!(inc["detail"].as_str().unwrap().contains("where the game crashed"), "{inc}");
    // the measured pass after the warm-up kept the warm-up's camera setup: one pin, and the step says what it reused
    let pins = events(&c, "camera-pin").into_iter().filter(|e| e["pinned"] == true).count();
    assert_eq!(pins, 1, "the camera is pinned once, for the warm-up: {:?}", events(&c, "camera-pin"));
    assert_eq!(events(&c, "clock-pin").iter().filter(|e| e["pinned"] == true).count(), 1, "{:?}", events(&c, "clock-pin"));
    let mps = events(&c, "measured-pass-setup");
    assert_eq!(mps.len(), 1, "{:?}", c.events);
    assert_eq!((mps[0]["reused"]["camera_pin"].as_bool(), mps[0]["reused"]["clock_pin"].as_bool()), (Some(true), Some(true)), "{}", mps[0]);
    assert!(mps[0]["seconds"].as_f64().is_some_and(|s| s >= 0.0) && mps[0]["frame_tools_s"].is_object(), "{}", mps[0]);
    let phases: Vec<&str> = events(&c, "warm-then-measure").iter().filter_map(|e| e["phase"].as_str()).collect();
    assert_eq!(phases, ["warm-up route start", "warm-up done", "measured pass start"], "{phases:?}");
}

#[test]
fn a_crash_after_the_last_shot_before_the_close_is_a_completed_run_with_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    // the scouting survey plays after the last shot: the crash in its first segment
    let c = run_case(tmp.path(), Crash { trigger: |m| m["role"] == "scout", after_s: 0.2 }, false, true);
    let rep = assert_completed_with_warning(&c, "after_last_shot");
    assert!(!rep["validity"]["flags"].to_string().contains("SEGMENT_INCOMPLETE"), "{}", rep["validity"]["flags"]);
    assert!(rep["run"]["port_ended"]["text"].as_str().unwrap().contains("after the last shot, before Bench asked it to close"), "{}", rep["run"]["port_ended"]);
}

#[test]
fn a_crash_before_the_last_shot_keeps_the_failure() {
    let tmp = tempfile::tempdir().unwrap();
    // the crash in the shot before the last: the last shot is never measured
    let c = run_case(tmp.path(), Crash { trigger: |m| m["id"] == "swamp-aerial", after_s: 0.3 }, false, false);
    assert!(c.armed.is_some(), "the crash was armed");
    assert_eq!(c.run.status, RunStatus::Failed, "{:?}", c.run);
    // the 1.0.25 failure text: the crash in words, its log
    assert!(c.run.message.starts_with("The test failed: The game crashed") && c.run.message.contains("Crash log: "), "{}", c.run.message);
    assert!(!c.run.flags.iter().any(|f| f == "PORT_CRASHED_AT_END" || f == "PORT_ENDED_AT_END"), "{:?}", c.run.flags);
    let rep = report(&c);
    assert!(rep["run"].get("port_ended").is_none_or(|v| v.is_null()), "{}", rep["run"]);
    // the measured shots keep their numbers; the last shot has none
    let shots = rep["shots"].as_array().unwrap();
    let before: Vec<&Value> = shots.iter().filter(|s| s["id"] != LAST_SHOT && s["id"] != "swamp-aerial").collect();
    assert_eq!(before.len(), 8);
    assert!(before.iter().all(|s| s["valid"] == true && s["frame_time"]["median_ms"].as_f64().is_some()), "{shots:?}");
    let last = shots.iter().find(|s| s["id"] == LAST_SHOT).unwrap();
    assert_ne!(last["valid"], true, "{last}");
    let rj: Value = serde_json::from_str(&std::fs::read_to_string(c.raw.join("run.json")).unwrap()).unwrap();
    assert!(rj["failure"].as_str().is_some_and(|f| f.contains("crashed")), "{}", rj["failure"]);
    assert_ne!(rj["status"], "completed", "{rj}");
    assert!(c.dir.is_dir());
}
