// SPDX-License-Identifier: GPL-3.0-or-later
//! The status line's "Now: N fps, M ms per frame" end to end against bench-win's test-only
//! `fake_game` (hidden window, never the real game or a real port, no desktop input): the fake
//! game changes its frame rate in the middle of the measurement (`fake-frame-ms.txt`), and the
//! Now value sent with the progress (the very lines the overlay draws) follows within 2 s.

mod common;
use common::*;
use gtavi_bench_app::dto::*;
use gtavi_bench_app::real::{RealService, TestOptions};
use gtavi_bench_app::service::{RunSink, Service};
use serde_json::Value;
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

struct Timed {
    progress: Mutex<Vec<(Instant, RunProgress)>>,
    done: Mutex<Option<mpsc::Sender<RunResult>>>,
}

impl RunSink for Timed {
    fn progress(&self, p: &RunProgress) {
        self.progress.lock().unwrap().push((Instant::now(), p.clone()));
    }
    fn finished(&self, r: &RunResult) {
        if let Some(tx) = self.done.lock().unwrap().take() {
            let _ = tx.send(r.clone());
        }
    }
}

/// The ms of a "Now: N fps, M ms per frame (last second)" line.
fn now_ms(p: &RunProgress) -> Option<f64> {
    let l = p.lines.iter().find(|l| l.text.starts_with("Now: "))?;
    assert!(l.text.ends_with(" ms per frame (last second)") || l.text.starts_with("Now: no new frames"), "{}", l.text);
    l.text.split(", ").nth(1)?.split(' ').next()?.parse().ok()
}

/// Waits (at most `limit`) for a measuring progress sent after `after` whose Now value is in
/// `range`; returns how long after `after` it was sent.
fn follow(sink: &Timed, after: Instant, range: std::ops::RangeInclusive<f64>, limit: Duration) -> Result<Duration, String> {
    let deadline = after + limit;
    loop {
        let seen: Vec<(Instant, Option<f64>, Option<f64>)> = sink.progress.lock().unwrap().iter()
            .filter(|(t, p)| *t > after && p.phase == RunPhase::Measuring).map(|(t, p)| (*t, now_ms(p), p.frame_time_ms)).collect();
        if let Some((t, _, ft)) = seen.iter().find(|s| s.1.is_some_and(|m| range.contains(&m))) {
            let ft = ft.unwrap_or(0.0);
            assert!(ft >= *range.start() - 1.0 && ft <= *range.end() + 1.0, "the launcher's frame time agrees with the line: {ft}");
            return Ok(*t - after);
        }
        if Instant::now() > deadline {
            return Err(format!("no Now value in {range:?} within {limit:?}: {:?}", seen.iter().map(|s| s.1).collect::<Vec<_>>()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_now_value_follows_the_frame_rate_while_measuring() {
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
        "[cache]\nroot = \"{}\"\n\n[saves]\nroot = \"{}\"\n\n[camera]\nmap = \"{}\"\n\n[collectors]\nnvidia_smi_path = \"\"\npresentmon_path = \"\"\n",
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
    let sink = Arc::new(Timed { progress: Mutex::new(vec![]), done: Mutex::new(Some(tx)) });
    svc.start_run(req, sink.clone()).unwrap();

    // the measurement starts; 1.5 s of 60 fps in it
    let t_start = Instant::now();
    let measuring = loop {
        if let Some((t, _)) = sink.progress.lock().unwrap().iter().find(|(_, p)| p.phase == RunPhase::Measuring) {
            break *t;
        }
        assert!(t_start.elapsed() < Duration::from_secs(120), "the measurement never started");
        std::thread::sleep(Duration::from_millis(50));
    };
    std::thread::sleep((measuring + Duration::from_millis(1500)).saturating_duration_since(Instant::now()));
    let at60 = follow(&sink, measuring, 15.0..=19.0, Duration::from_secs(3)).unwrap();
    // 25 fps from now on: the value follows (the median of the last second, refreshed 4 times a second)
    let slow = Instant::now();
    write(&game.join("fake-frame-ms.txt"), "40");
    let to25 = follow(&sink, slow, 38.0..=46.0, Duration::from_secs(4)).unwrap();
    // and back to 60 fps
    let fast = Instant::now();
    write(&game.join("fake-frame-ms.txt"), "16.667");
    let to60 = follow(&sink, fast, 15.0..=19.0, Duration::from_secs(4)).unwrap();
    println!("Now at 60 fps {at60:?} into the measurement; followed 25 fps after {to25:?}, 60 fps again after {to60:?}");
    // within 2 s (about 0.75 s expected: a one-second median refreshed 4 times a second); a CI
    // runner's two shared cores get 3 s (a GitHub run took 2.02 s)
    let bound = if on_ci() { Duration::from_secs(3) } else { Duration::from_secs(2) };
    assert!(to25 <= bound && to60 <= bound, "{to25:?} {to60:?} (bound {bound:?})");
    // still measuring when it followed (the timeline did not end first)
    let r = rx.recv_timeout(Duration::from_secs(120)).expect("run finished");
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let progress = sink.progress.lock().unwrap();
    let values: std::collections::BTreeSet<i64> = progress.iter().filter(|(_, p)| p.phase == RunPhase::Measuring)
        .filter_map(|(_, p)| now_ms(p)).map(|m| m as i64).collect();
    assert!(values.len() >= 2, "the Now value changed while measuring: {values:?}");
}
