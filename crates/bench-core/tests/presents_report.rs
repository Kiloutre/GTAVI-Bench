// SPDX-License-Identifier: GPL-3.0-or-later
//! 1.6.0: the tool's own present capture and the game PID's GPU engine utilisation, from the run
//! folder (presents.csv, gpuengine.csv) to the report and summary.md (Rust only: the Python
//! prototype has no counterpart).

use bench_core::presents::{self, Mode, PresentRow};
use bench_core::*;
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn synthetic_run() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/synthetic-run")
}

fn build(run: &runfolder::RunData) -> Value {
    let fixture = Source::dir(repo().join("tests/fixtures/definitions"));
    let sc = defs::load_scenario("indoor", &fixture).unwrap();
    let path = defs::load_path(sc.data["path"].as_str().unwrap(), &fixture).unwrap();
    let preset = defs::load_preset(sc.data["preset"].as_str().unwrap(), &fixture).unwrap();
    let opt = BuildOptions { generated_at: Some(1767225600.0), generator_version: Some("0.1.0".into()), ..Default::default() };
    report::build(run, &sc, &path, &preset, &fixture, &opt).unwrap()
}

fn codes(r: &Value) -> Vec<String> {
    r["validity"]["flags"].as_array().unwrap().iter().map(|f| f["code"].as_str().unwrap().to_string()).collect()
}

/// A present every 1/120 s over the run's frames, every tenth discarded, every fiftieth of unknown fate.
fn rows(run: &runfolder::RunData) -> Vec<PresentRow> {
    let f = run.frames.as_ref().unwrap();
    let (a, b) = (f.first().unwrap().0, f.last().unwrap().0);
    let n = ((b - a) * 120.0) as usize;
    (0..n).map(|i| {
        let state = if i % 10 == 9 { "discarded" } else if i % 50 == 25 { "unknown" } else { "displayed" };
        PresentRow { t: a + i as f64 / 120.0, state: state.into(), mode: if i % 2 == 0 { Mode::ComposedFlip } else { Mode::HardwareIndependentFlip },
                     display_latency_ms: (state == "displayed").then_some(12.5), swap_chain: None }
    }).collect()
}

fn engines(run: &mut runfolder::RunData) {
    let f = run.frames.as_ref().unwrap();
    let (a, b) = (f.first().unwrap().0, f.last().unwrap().0);
    let mut t = a;
    while t < b {
        let mut r = IndexMap::new();
        r.insert("t".to_string(), Some(t));
        for (k, v) in [("engine_3d_pct", Some(87.0)), ("compute_pct", Some(12.0)), ("copy_pct", Some(3.0)), ("video_decode_pct", None),
                       ("video_encode_pct", None), ("busiest_pct", Some(87.0)), ("engines", Some(6.0))] {
            r.insert(k.to_string(), v);
        }
        run.gpu_engine.push(r);
        t += 1.0;
    }
}

#[test]
fn native_capture_measures_displayed_frames_and_presents() {
    let mut run = runfolder::load(&synthetic_run(), false).unwrap();
    run.meta["external_tools"] = json!({
        "presentmon": {"status": "not_found", "reason": "PresentMon is not on PATH and no presentmon_path is set"},
        "present_etw": {"status": "measured", "source": "etw-native", "events_lost": 0, "rights": {"ok": true, "how": "elevated"}},
    });
    run.present_rows = Some(rows(&run));
    engines(&mut run);
    let r = build(&run);
    assert_eq!(r["schema"], report::SCHEMA_ID);
    assert_eq!(report::validate(&r), Vec::<String>::new());
    assert!(!codes(&r).contains(&"FG_DISPLAYED_NOT_MEASURED".to_string()), "{:?}", codes(&r));
    assert_eq!(r["present_capture"]["displayed_source"], "etw-native", "{}", r["present_capture"]);
    assert_eq!(r["present_capture"]["presentmon"]["status"], "not_found");
    assert_eq!(r["present_capture"]["present_etw"]["rights"]["how"], "elevated");
    let col = |n: &str| r["collectors"].as_array().unwrap().iter().find(|c| c["name"] == n).unwrap()["status"].clone();
    assert_eq!((col("present_etw"), col("gpu_engine"), col("presentmon")), (json!("measured"), json!("measured"), json!("not_measured")));

    let p = &r["run_summary"]["presents"];
    let (n, d, x, u) = (p["presented"].as_u64().unwrap(), p["displayed"].as_u64().unwrap(), p["discarded"].as_u64().unwrap(), p["unknown"].as_u64().unwrap());
    assert!(n > 1000 && n == d + x + u, "{p}");
    assert!(x * 10 >= n - 10 && x * 10 <= n + 10, "every tenth discarded: {p}");
    assert_eq!(p["modes"]["Composed: Flip"].as_u64().unwrap() + p["modes"]["Hardware: Independent Flip"].as_u64().unwrap(), n);
    assert_eq!(p["display_latency_ms"]["median"].as_f64(), Some(12.5));
    let measured: Vec<&Value> = r["segments"].as_array().unwrap().iter().filter(|s| s["measured"] == true).collect();
    let per_seg: u64 = measured.iter().map(|s| s["presents"]["presented"].as_u64().unwrap()).sum();
    assert_eq!(per_seg, n, "the run's presents are the measured segments' presents");

    let e = &r["run_summary"]["gpu"]["process_engines"];
    assert_eq!(e["engine_3d_pct"]["median"].as_f64(), Some(87.0), "{e}");
    assert_eq!(e["video_decode_pct"]["status"], "not_measured", "{e}");
    assert!(r["run_summary"]["gpu"]["source"].is_null(), "the card-level source stays nvidia-smi only");

    let s = summarize::summarize(&r);
    // 1.0.27: Bench's own capture measured, PresentMon not used: one plain line, nothing to fix
    assert!(s.contains("- Displayed frames: etw-native (Bench's own present capture)") && !s.contains("PresentMon not_found"), "{s}");
    assert!(s.contains(&format!("- Presents (measured windows): {n} presented, {d} displayed, {x} discarded, {u} unknown")), "{s}");
    assert!(s.contains("Process GPU engines (% busy, median / peak): 3D 87.0 / 87.0"), "{s}");
}

#[test]
fn failed_or_disabled_capture_keeps_the_flag_with_both_reasons() {
    let mut run = runfolder::load(&synthetic_run(), false).unwrap();
    run.presents = None;
    run.presents_reason = Some("no present trace recorded".into());
    run.meta["external_tools"] = json!({
        "presentmon": {"status": "not_found", "reason": "PresentMon is not on PATH"},
        "present_etw": {"status": "no_rights", "reason": "access denied: this account is not an administrator"},
    });
    let r = build(&run);
    assert_eq!(report::validate(&r), Vec::<String>::new());
    let f = r["validity"]["flags"].as_array().unwrap().iter().find(|f| f["code"] == "FG_DISPLAYED_NOT_MEASURED").unwrap().clone();
    let detail = f["detail"].as_str().unwrap();
    assert!(detail.contains("PresentMon: PresentMon is not on PATH") && detail.contains("the tool's own capture: access denied"), "{detail}");
    assert_eq!(f["severity"], "info");
    assert!(r["present_capture"]["displayed_source"].is_null());
    assert_eq!(r["present_capture"]["present_etw"]["status"], "no_rights");
    assert!(r["run_summary"].get("presents").is_none() && r["run_summary"]["gpu"].get("process_engines").is_none());
    // a 1.5.0 report (no new fields) still validates
    let mut old = r.clone();
    old["schema"] = json!("gtavi-bench/report/1.5.0");
    old.as_object_mut().unwrap().remove("present_capture");
    assert_eq!(report::validate(&old), Vec::<String>::new());
}

#[test]
fn the_run_folder_loads_presents_and_gpu_engines() {
    let dir = std::env::temp_dir().join(format!("gtavi-bench-presents-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(synthetic_run()).unwrap() {
        let e = e.unwrap();
        if e.file_name() != "video.mp4" {
            std::fs::copy(e.path(), dir.join(e.file_name())).unwrap();
        }
    }
    std::fs::write(dir.join("gpuengine.csv"), "epoch,engine_3d_pct,compute_pct,copy_pct,video_decode_pct,video_encode_pct,busiest_pct,engines\n\
        1000000.000,55.5,,1.0,,,55.5,4\n1000001.000,60.0,2.0,,,,60.0,4\n").unwrap();
    let recs = vec![
        presents::PresentRecord { qpc_start: 1_000, qpc_stop: Some(1_100), tid: 7, runtime: "DXGI".into(), swapchain: 0xab, sync_interval: Some(1), flags: 0,
            mode: Mode::ComposedFlip, state: presents::State::Displayed, qpc_display: Some(9_000), basis: Some(presents::Basis::TokenConfirmed), qpc_ready: None, note: None },
        presents::PresentRecord { qpc_start: 2_000, qpc_stop: Some(2_100), tid: 7, runtime: "DXGI".into(), swapchain: 0xab, sync_interval: Some(1), flags: 0,
            mode: Mode::ComposedFlip, state: presents::State::Discarded, qpc_display: None, basis: None, qpc_ready: None, note: Some("replaced before scan-out".into()) },
    ];
    std::fs::write(dir.join("presents.csv"), presents::presents_csv(&recs, 1_000_000, &|q| 1_000_000.0 + q as f64 / 1e6)).unwrap();
    let run = runfolder::load(&dir, false).unwrap();
    assert_eq!(run.gpu_engine.len(), 2);
    assert_eq!(run.gpu_engine[0]["engine_3d_pct"], Some(55.5));
    assert_eq!(run.gpu_engine[0]["compute_pct"], None);
    let p = run.present_rows.as_ref().unwrap();
    assert_eq!(p.len(), 2);
    assert_eq!((p[0].state.as_str(), p[1].state.as_str()), ("displayed", "discarded"));
    assert_eq!(p[0].display_latency_ms, Some(8.0));
    let names: Vec<String> = run.files.iter().map(|f| f["name"].as_str().unwrap().to_string()).collect();
    assert!(names.contains(&"gpuengine.csv".to_string()) && names.contains(&"presents.csv".to_string()), "{names:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn html_report_shows_display_data_per_shot_or_says_it_was_not_measured() {
    let mut run = runfolder::load(&synthetic_run(), false).unwrap();
    run.meta["external_tools"] = json!({
        "presentmon": {"status": "not_found"},
        "present_etw": {"status": "measured", "source": "etw-native", "rights": {"ok": true, "how": "elevated"}},
    });
    run.meta["bench_elevated"] = json!(true);
    run.present_rows = Some(rows(&run));
    engines(&mut run);
    let r = build(&run);
    let html = htmlreport::render(&r, &htmlreport::Assets::default());
    assert!(html.contains("<h2>Display data per shot</h2>"), "elevated run: the per-shot table");
    assert!(html.contains("Composed: Flip") || html.contains("Hardware: Independent Flip"), "mode shown");
    assert!(html.contains("<td class=n>12.5</td>"), "display latency shown");
    // not elevated: no table, one line saying so
    let mut plain = runfolder::load(&synthetic_run(), false).unwrap();
    plain.meta["bench_elevated"] = json!(false);
    let r = build(&plain);
    let html = htmlreport::render(&r, &htmlreport::Assets::default());
    assert!(!html.contains("Display data per shot"));
    assert!(html.contains("Display data not measured (not elevated)"), "{}", html.len());
    assert!(html.contains(report::NOT_ADMIN_NOTE), "the Frame times line too");
}
