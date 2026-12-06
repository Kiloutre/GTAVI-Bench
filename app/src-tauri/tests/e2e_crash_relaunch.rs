// SPDX-License-Identifier: GPL-3.0-or-later
//! 1.0.24, end to end against bench-win's test-only `fake_game` (hidden window, never the real game
//! or a real port, no desktop input): a port that crashes before the game world on its first start
//! is started once more and the run goes on in the same run folder (HITMAN-V7, 2026-12-06: a
//! slow start, a crash right after its window opened, a pass on the next start). The first start's
//! files are kept in `attempt-1`; the result carries the warning PORT_CRASHED_RELAUNCHED and every
//! number. A second crash ends the run, naming both; the config key turns it off.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::Service;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

struct Case {
    run: RunResult,
    dir: PathBuf,
    /// where the raw files are: the run folder (legacy layout) or its data/
    raw: PathBuf,
    events: Vec<Value>,
    warned: Vec<String>,
}

fn run_case(d: &Path, mode: &str, config_extra: &str, legacy: bool) -> Case {
    let layer = fake_victory(d);
    let game = d.join("game");
    write(&game.join("game_scarlett_master.exe"), b"MZ fake game: never run");
    write(&game.join("fake-game.txt"), mode);
    write(&d.join("saves/fake-save/save.bin"), b"save");
    let defs = definitions(d, 0.03);
    let path: Value = serde_json::from_str(&std::fs::read_to_string(defs.join("paths/fake-standard.json")).unwrap()).unwrap();
    let poses: Vec<String> = path["poses"].as_object().unwrap().keys().cloned().collect();
    let cmap = camera_map(d, &poses);
    let home = d.join("home");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    write(&home.join("config.toml"), format!(
        "[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n\n[collectors]\nnvidia_smi_path = \"\"\npresentmon_path = \"\"\n\n{config_extra}\n",
        fwd(&d.join("cache")), fwd(&d.join("saves")), fwd(&cmap)));
    let svc = RealService::with(home, TestOptions {
        legacy_layout: legacy,
        spawn_prefix: Some(vec![fake_game_exe().to_string_lossy().into_owned()]),
        allow_hidden_window: true,
        definitions: Some(defs),
        scenario: Some("fake-standard".into()),
        skip_system: true,
        pretest_seconds: Some(1.0),
        cold_run_without_warmup: true,
        ..Default::default()
    });
    let advanced = AdvancedSettings { keep_raw: true, ..AdvancedSettings::default() };
    let req = RunRequest { short_run: false, layer_path: layer.to_string_lossy().into_owned(), game_path: game.to_string_lossy().into_owned(),
        preset_id: "series-x-default".into(), overrides: Overrides::new(), output_dir: d.join("out").to_string_lossy().into_owned(),
        overlay: false, video: false, evidence_screenshot: false, warmup: WarmupMode::Proceed, advanced, port_env: Overrides::new() };
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink.clone()).unwrap();
    let run = rx.recv_timeout(Duration::from_secs(480)).expect("run finished");
    println!("{:?}: {}", run.status, run.message);
    let dir = PathBuf::from(run.run_folder.clone().expect("run folder"));
    let raw = if dir.join("data").join("events.jsonl").is_file() { dir.join("data") } else { dir.clone() };
    let events = std::fs::read_to_string(raw.join("events.jsonl")).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let warned = sink.progress.lock().unwrap().iter().rev().find(|p| !p.warnings.is_empty()).map(|p| p.warnings.clone()).unwrap_or_default();
    Case { run, dir, raw, events, warned }
}

fn events<'a>(c: &'a Case, name: &str) -> Vec<&'a Value> {
    c.events.iter().filter(|e| e["event"] == name).collect()
}

#[test]
fn a_crash_before_the_world_on_the_first_start_is_followed_by_one_more_start() {
    let tmp = tempfile::tempdir().unwrap();
    // 1.0.25: a config.toml from 1.0.22 to 1.0.24 that still sets the removed memory floor loads
    // with no error and no warning, and the key does nothing
    let c = run_case(tmp.path(), "crash_starts = 1\n", "[memory]\ncommit_floor_mib = 8192\n", false);
    assert_eq!(c.run.status, RunStatus::Completed, "{:?}", c.run);
    assert!(c.events.iter().all(|e| !e["event"].as_str().unwrap_or("").starts_with("commit-guard")), "no memory stop any more");
    assert!(!c.run.flags.iter().any(|f| f == "COMMIT_GUARD_STOP") && !c.warned.iter().any(|w| w.contains("commit_floor_mib") || w.contains("config.toml")),
            "{:?} {:?}", c.run.flags, c.warned);
    // one run folder, the first start's files kept in data/attempt-1 (never deleted)
    assert!(!c.dir.with_file_name(format!("{}-2", c.dir.file_name().unwrap().to_string_lossy())).exists(), "no second run folder");
    let first = c.raw.join("attempt-1");
    let log = std::fs::read_to_string(first.join("stdout.txt")).expect("the first start's log");
    assert!(log.contains("unhandled exception 0xc0000005"), "{log}");
    assert!(first.join("events.jsonl").is_file() && first.join("run.json").is_file(), "the first start's events and run.json");
    // 1.0.25: a first start that is started once more writes no early-end report of its own
    assert!(!first.join("report.json").exists() && !first.join("summary.md").exists(), "no report in attempt-1");
    assert!(events(&c, "run-ended-early").is_empty(), "the run did not end early");
    // both starts in events.jsonl, with their start number
    let crashed: Vec<&Value> = events(&c, "attempt-event").into_iter().filter(|e| e["record"]["event"] == "crash").collect();
    assert_eq!(crashed.len(), 1, "the first start's crash, as recorded: {:?}", c.events);
    assert_eq!(crashed[0]["attempt"], 1);
    assert_eq!(crashed[0]["record"]["exception"], "0xc0000005", "{}", crashed[0]);
    let launches = events(&c, "launch");
    assert_eq!(launches.len(), 1, "the second start's own launch");
    assert_eq!(launches[0]["attempt"], 2, "{}", launches[0]);
    assert!(events(&c, "crash").is_empty(), "the second start did not crash");
    let rl = events(&c, "relaunch");
    assert_eq!(rl.len(), 1);
    assert_eq!(rl[0]["cache_was_empty"], true, "{}", rl[0]);
    // the warning: on the run screen, as an event, in the report (a warning, never invalid)
    let w = events(&c, "warning").into_iter().find(|e| e["code"] == "PORT_CRASHED_RELAUNCHED").cloned().expect("the warning event");
    let text = w["text"].as_str().unwrap().to_string();
    assert!(text.starts_with("The port ended in a crash ") && text.contains("(exception 0xc0000005 at victory-image-0123456789abcdef.dll+0x2215eca), before the game world. \
        Bench started it once more and this result is from the second start. The first start's log is in data\\attempt-1\\stdout.txt in the run folder.")
        && text.ends_with("in the run folder.") && !text.contains("cache"), "{text}");
    assert!(c.warned.contains(&text), "{:?}", c.warned);
    assert!(c.run.flags.iter().any(|f| f == "PORT_CRASHED_RELAUNCHED"), "{:?}", c.run.flags);
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(c.raw.join("report.json")).unwrap()).unwrap();
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());
    let flag = rep["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == "PORT_CRASHED_RELAUNCHED").expect("the flag");
    assert_eq!(flag["severity"], "warn", "{flag}");
    assert!(rep["shots"].as_array().unwrap().iter().all(|s| s["frame_time"]["frames"].as_f64().unwrap_or(0.0) > 0.0), "every shot measured");
    assert!(c.run.message.starts_with("Done: "), "{}", c.run.message);
    // 1.0.25 graphs: the memory graph's data is the second start's (the run folder's samplers) and
    // says which start it is
    let html = std::fs::read_dir(&c.dir).unwrap().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "html")).expect("the HTML");
    let html = std::fs::read_to_string(html).unwrap();
    let at = html.find("gtavi-bench-graphs").expect("the graph data in the HTML");
    let body = &html[at..];
    let (a, b) = (body.find('>').unwrap() + 1, body.find("</script>").unwrap());
    let g: Value = serde_json::from_str(&body[a..b]).expect("graph data JSON");
    if g["memory"].is_object() {
        assert_eq!(g["memory"]["attempt"], 2, "{}", g["memory"]);
        assert!(html.contains("start 2 in this run"));
    }
}

#[test]
fn a_second_crash_ends_the_run_and_names_both() {
    let tmp = tempfile::tempdir().unwrap();
    let c = run_case(tmp.path(), "crash_starts = 2\n", "", true);
    assert_eq!(c.run.status, RunStatus::Failed, "{:?}", c.run);
    assert!(c.run.message.contains("The game crashed while loading") && c.run.message.contains("The first start had crashed too"), "{}", c.run.message);
    assert_eq!(events(&c, "crash").len(), 1, "the second start's crash");
    assert_eq!(events(&c, "crash")[0]["attempt"], 2);
    assert_eq!(events(&c, "launch").len(), 1);
    assert!(c.dir.join("attempt-1").join("stdout.txt").is_file());
    assert!(!c.dir.join("attempt-1").join("attempt-1").exists(), "never a third start");
    // 1.0.25: the run's final end gets the early-end report, which names both crashes
    let rep = early_end_report(&c);
    assert!(rep["validity"]["flags"].as_array().unwrap().iter().any(|f| f["code"] == "PORT_CRASHED_RELAUNCHED"), "{}", rep["validity"]["flags"]);
    let text = rep["run"]["ended_early"]["text"].as_str().unwrap_or_default();
    assert!(text.contains("The game crashed while loading") && text.contains("The first start had crashed too"), "{text}");
    assert_eq!(text.matches("The first start had crashed too").count(), 1, "named once: {text}");
    assert_eq!(c.run.message.matches("The first start had crashed too").count(), 1, "named once: {}", c.run.message);
}

/// The report of a run that ended early (1.0.25): valid, RUN_ENDED_EARLY a warning, every shot not measured.
fn early_end_report(c: &Case) -> Value {
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(c.raw.join("report.json")).expect("the early-end report")).unwrap();
    assert_eq!(bench_core::report::validate(&rep), Vec::<String>::new());
    let flag = rep["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == "RUN_ENDED_EARLY").cloned().expect("RUN_ENDED_EARLY");
    assert_eq!(flag["severity"], "warn", "{flag}");
    assert_eq!(rep["run"]["ended_early"]["kind"], "crash", "{}", rep["run"]["ended_early"]);
    assert_eq!(events(c, "run-ended-early").len(), 1);
    rep
}

#[test]
fn the_config_key_turns_it_off() {
    let tmp = tempfile::tempdir().unwrap();
    let c = run_case(tmp.path(), "crash_starts = 1\n", "[launch]\nrelaunch_after_early_crash = false\n", true);
    assert_eq!(c.run.status, RunStatus::Failed, "{:?}", c.run);
    assert!(!c.dir.join("attempt-1").exists());
    let skipped = events(&c, "relaunch-skipped");
    assert_eq!(skipped.len(), 1, "{:?}", c.events);
    assert_eq!(skipped[0]["why"], "[launch] relaunch_after_early_crash = false");
    assert!(events(&c, "relaunch").is_empty());
    // 1.0.25: with no second start, the first crash is the run's final end and gets the report
    let rep = early_end_report(&c);
    assert!(!rep["run"]["ended_early"]["text"].as_str().unwrap_or_default().contains("The first start had crashed too"));
}
