// SPDX-License-Identifier: GPL-3.0-or-later
//! The launch plans of the ports the owner builds (Darner, longroad, ReVIctory, HITMAN-V7,
//! Leonida/mandy): isolated from the user's own data, a play log the tool can read, a title press,
//! and a camera the tool can pin. From the profiles alone (nothing is started).

use bench_core::defs::{self, Source};
use bench_core::layers::{self, LaunchPaths};
use indexmap::IndexMap;

const RUN: &str = r"C:\out\run1";
const HOME: &str = r"C:\cache\home-x";

fn plan(id: &str) -> (layers::Profile, layers::LaunchPlan, layers::LaunchExtras) {
    let src = Source::embedded();
    let all = layers::load_profiles(&src).unwrap();
    let p = all.get(id).unwrap_or_else(|| panic!("no profile {id}")).clone();
    let preset = defs::load_preset("series-x-default", &src).unwrap();
    let res = layers::resolve(&preset, &IndexMap::new());
    let paths = LaunchPaths { layer_exe: r"D:\layers\x\target\release\x.exe", game_exe: r"F:\G\game_scarlett_master.exe", run_dir: RUN,
        cache_dir: r"C:\cache\standard-x", save_dir: Some(r"C:\out\run1\data"), home_dir: Some(HOME) };
    let lp = layers::launch_plan(&p, &res.settings, &paths, None);
    let ex = layers::launch_extras(&p, &paths);
    (p, lp, ex)
}

fn common(id: &str, prefix: &str) -> (layers::Profile, layers::LaunchPlan, layers::LaunchExtras) {
    let (p, lp, ex) = plan(id);
    assert!(lp.supported, "{id}");
    // isolation: LOCALAPPDATA in the tool's home, which is made before the start; the user's own
    // switches scrubbed; the port starts in the run folder
    assert_eq!(lp.env.get("LOCALAPPDATA").map(String::as_str), Some(r"C:\cache\home-x/localappdata"), "{id}");
    assert!(ex.make_dirs.iter().any(|d| d == r"C:\cache\home-x/localappdata"), "{id}");
    assert!(ex.scrub_env.iter().any(|s| s == &format!("{prefix}_")), "{id}: {:?}", ex.scrub_env);
    assert_eq!(ex.cwd.as_deref(), Some(RUN), "{id}");
    // no variable names the user's own layer data
    for (k, v) in &lp.env {
        let v = v.to_lowercase();
        assert!(!v.contains(r"\victory") || v.contains("home-x") || v.contains("run1"), "{id}: {k}={v}");
    }
    // the save is the run's own copy, the cache the tool's
    assert!(lp.env.values().any(|v| v == r"C:\out\run1\data"), "{id}");
    assert!(lp.env.values().any(|v| v == r"C:\cache\standard-x"), "{id}");
    // the camera can be pinned (external, by the camera map), with a log cross-check for the base
    assert!(p.has("camera_pin") && p.has("clock_pin"), "{id}");
    let rx = regex::Regex::new(p.data["camera"]["base_log_regex"].as_str().unwrap()).unwrap();
    let line = format!("image mapped base=0x7ffb7d5b0000 preferred=0x140000000 path=C:\\h\\{}-image-b99f876b74d4a77f.dll", prefix.to_lowercase());
    assert_eq!(rx.captures(&line).map(|c| c[1].to_string()).as_deref(), Some("0x7ffb7d5b0000"), "{id}: {line}");
    (p, lp, ex)
}

#[test]
fn darner_plan() {
    let (p, lp, ex) = common("darner", "DARNER");
    assert_eq!(lp.argv[1], "play");
    for want in ["DARNER_KEYS_FILE=C:\\out\\run1/keys.txt", "DARNER_BENCH_CSV=C:\\out\\run1/frames.csv", "DARNER_WARMUP_RESTART=0",
                 "DARNER_MOUSE_CAPTURE=0", "DARNER_ADVISOR_FIRST=0"] {
        assert!(lp.argv.iter().any(|a| a == want), "{want}: {:?}", lp.argv);
    }
    assert_eq!(lp.env["DARNER_HOME"], HOME);
    assert_eq!(lp.env["DARNER_UPDATE_CHECK"], "0");
    assert!(ex.scrub_env.contains(&"VICTORY_".to_string()), "Darner copies VICTORY_* into DARNER_*");
    assert_eq!(p.data["launch"]["play_log_stdout"], "Log: ");
    assert!(lp.files.contains_key("darner_keys_file") && lp.files.contains_key("darner_bench_csv"));
    assert_eq!(p.data["frame_log"]["kind"], "csv-header");
    assert_eq!(p.data["launch"]["runtime"]["env"], "DARNER_STREAMLINE_DIR");
}

/// Darner's "Warm shaders and run" translates only (its `shaders` command, with the launch's
/// `--set` pairs for the translation's key); play's first-start preload of every pipeline in the
/// book (DARNER_FIRST_START_PRELOAD=1: `darner preload --all`, 76,631 to make in run
/// 20261204-174101) only with the opt-in. Its preload window is never the game window.
#[test]
fn darner_warm_and_run_translates_only() {
    use bench_core::prewarm::{Mode, Spec};
    let (p, _, _) = plan("darner");
    assert_eq!(p.data["launch"]["preload_window_classes"], serde_json::json!(["DarnerPreload"]));
    let s = Spec::from_profile(&p.data).unwrap();
    assert_eq!(s.mode, Mode::Commands);
    assert!(!s.full_available && !s.full);
    assert_eq!(s.commands.len(), 1);
    assert_eq!((s.commands[0].name.as_str(), s.commands[0].args.clone()), ("shaders", vec!["shaders".to_string(), "{game_dir}".into()]));
    assert!(s.commands[0].launch_set_env && !s.commands[0].needs_book);
    assert!(s.set.is_empty() && s.omit_set.is_empty(), "no first-start preload: {:?}", s.set);
    assert!(s.requires_exe_string.is_none());
    // the retired opt-in (1.0.13): the same spec, no first-start preload switch
    assert_eq!(Spec::from_profile_with(&p.data, true).unwrap(), s);
    assert!(p.data["prewarm"].get("full").is_none(), "no [prewarm.full] table left");
    // longroad and VIctory translate only too
    assert_eq!(Spec::from_profile(&plan("longroad").0.data).unwrap().mode, Mode::Commands);
    assert_eq!(Spec::from_profile(&plan("victory").0.data).unwrap().mode, Mode::Commands);
}

/// The VIctory family (kilo-nvidia, VIctory-NVIDIA: profile `victory`): "Warm shaders and run"
/// runs `victory shaders <game>` with the launch's `--set` pairs and keeps the restart key (play
/// preloads nothing); with a used list of 1000 or more play's own preload makes only those; the
/// preload of every pipeline in the book only with the opt-in (owner, 2026-12-04).
#[test]
fn victory_warm_and_run_translates_only() {
    use bench_core::prewarm::{adjust_launch, choose_path, CacheFacts, Mode, Spec};
    let (p, lp, _) = plan("victory");
    let s = Spec::from_profile(&p.data).unwrap();
    assert_eq!((s.mode, s.path_name()), (Mode::Commands, "translate-only"));
    assert_eq!(s.commands.len(), 1);
    assert_eq!((s.commands[0].name.as_str(), s.commands[0].args.clone()), ("shaders", vec!["shaders".to_string(), "{game_dir}".into()]));
    assert!(s.commands[0].launch_set_env && !s.commands[0].needs_book);
    assert!(s.set.is_empty() && s.omit_set.is_empty() && s.cold_env.is_empty());
    assert_eq!(s.requires_exe_string.as_deref(), Some("has no pipelines made for this version"));
    assert!(!s.full_available && s.used_available && !s.full);
    // the launch: the restart key stays for the cold cache without a list
    let set = bench_core::prewarm::set_pairs(&lp.argv, Some("--set"));
    assert!(set.iter().any(|(k, v)| k == "VICTORY_WARMUP_RESTART" && v == "0"), "{set:?}");
    let u = Spec::used_from_profile(&p.data).unwrap();
    assert_eq!((u.mode, u.used_min, u.path_name()), (Mode::PlayPreload, 1000, "used-preload"));
    assert_eq!(u.omit_set, vec!["VICTORY_WARMUP_RESTART".to_string()]);
    assert!(u.commands.is_empty() && u.set.is_empty());
    let cold = CacheFacts { book: true, used_lines: 120, made_pipelines: false };
    assert!(!choose_path(&s, Some(&u), &cold, false).0);
    let (mut argv, mut env) = (lp.argv.clone(), lp.env.clone());
    adjust_launch(&mut argv, &mut env, Some("--set"), &s, false, true);
    assert_eq!(argv, lp.argv);
    // a used list of 1000: play's preload of those only (the restart key left out)
    let listed = CacheFacts { book: true, used_lines: 1000, made_pipelines: false };
    assert!(choose_path(&s, Some(&u), &listed, false).0);
    let mut argv = lp.argv.clone();
    adjust_launch(&mut argv, &mut env, Some("--set"), &u, false, true);
    assert!(!argv.iter().any(|a| a.starts_with("VICTORY_WARMUP_RESTART")), "{argv:?}");
    // the retired opt-in (1.0.13): the same spec, play's preload of the book never asked
    assert_eq!(Spec::from_profile_with(&p.data, true).unwrap(), s);
    // NVIctory's warm-up dialog (a precompile before the window) is skipped by its own switch
    assert_eq!(lp.env.get("VICTORY_SKIP_WARM_DIALOG").map(String::as_str), Some("1"));
}

/// No profile makes every pipeline before the game without the opt-in (owner, 2026-12-04: "Warm
/// shaders and run" translates the shaders, the warm-up route makes the pipelines it uses): every
/// `[prewarm]` and `[prewarm.used]` table, and the plain launch of every `play` front-end keeps
/// the restart key (without it, play preloads a book without made pipelines) and sets no preload
/// switch.
#[test]
fn no_profile_does_a_full_preload_without_the_opt_in() {
    use bench_core::prewarm::{does_full_preload, Spec};
    let src = Source::embedded();
    let all = layers::load_profiles(&src).unwrap();
    let mut table = vec![];
    for (id, p) in &all {
        let prefix = p.data["prefix"].as_str().unwrap_or("");
        let base = Spec::from_profile(&p.data);
        if let Some(s) = &base {
            assert!(!s.full, "{id}");
            assert_eq!(does_full_preload(s, prefix), None, "{id}: [prewarm] without the opt-in");
        }
        let used = Spec::used_from_profile(&p.data);
        if let Some(u) = &used {
            assert_eq!(does_full_preload(u, prefix), None, "{id}: [prewarm.used]");
            assert!(u.used_min >= bench_core::prewarm::USED_LIST_MIN, "{id}");
        }
        // the full preload is retired (1.0.13): no `[prewarm.full]` table, and the old opt-in
        // changes nothing
        assert!(p.data.get("prewarm").and_then(|t| t.get("full")).is_none(), "{id}: a [prewarm.full] table");
        assert_eq!(Spec::from_profile_with(&p.data, true), base, "{id}: the retired opt-in");
        // the plain launch (no pre-warm adjustment): a `play` front-end keeps its restart key
        let argv: Vec<String> = p.data["launch"]["argv"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
        let set = p.data["launch"]["set"].as_object().cloned().unwrap_or_default();
        if argv.iter().any(|a| a == "play") && !prefix.is_empty() {
            assert!(set.contains_key(&format!("{prefix}_WARMUP_RESTART")), "{id}: play without the restart key preloads by itself");
        }
        for (k, v) in &set {
            let name = k.strip_prefix(&format!("{prefix}_")).unwrap_or(k);
            assert!(!((name == "PRELOAD" || name == "FIRST_START_PRELOAD") && v != "0"), "{id}: {k}={v} in the plain launch");
        }
        table.push(format!("{id}: {}", base.as_ref().map(|b| b.path_name()).unwrap_or("no pre-warm")));
    }
    eprintln!("{}", table.join("
"));
    assert!(table.len() > 10, "{table:?}");
    for want in ["victory: translate-only", "darner: translate-only", "longroad: translate-only"] {
        assert!(table.iter().any(|t| t == want), "{want}: {table:?}");
    }
}

#[test]
fn longroad_plan() {
    let (p, lp, _) = common("longroad", "LONGROAD");
    assert!(lp.argv.iter().any(|a| a == "LONGROAD_WARMUP_RESTART=0"), "no self-restart: {:?}", lp.argv);
    assert!(lp.argv.iter().any(|a| a == "LONGROAD_KEYS_FILE=C:\\out\\run1/keys.txt"));
    assert_eq!(lp.env["LONGROAD_HOME"], HOME);
    assert_eq!(p.data["launch"]["play_log_stdout"], "Log: ");
    assert!(p.has("key_file_input"));
}

/// MiniVI 714cf5f (PR #1): the reference's `play` front-end as `MiniVI.exe`. Its `play` clears every
/// `VICTORY_*` but its KEPT list, so the key file goes through `--set`; it never asks a question on
/// its console; its `shaders` gets the four `play` defaults that key its translations.
#[test]
fn minivi_plan() {
    use bench_core::prewarm::{Mode, Spec};
    let (p, lp, ex) = plan("minivi");
    // the family's isolation (victory_play_profiles_keep_out_of_the_users_folders): private
    // LOCALAPPDATA with the home inside it, the user's VICTORY_* scrubbed, the run folder as cwd
    assert!(lp.supported);
    assert_eq!(lp.env.get("LOCALAPPDATA").map(String::as_str), Some(r"C:\cache\home-x/localappdata"));
    assert_eq!(ex.scrub_env, vec!["VICTORY_".to_string()]);
    assert_eq!(ex.cwd.as_deref(), Some(RUN));
    // the camera pin's base cross-check matches MiniVI's own line (victory-loader windows.rs, prepare.rs)
    assert!(p.has("camera_pin") && p.has("clock_pin"));
    let rx = regex::Regex::new(p.data["camera"]["base_log_regex"].as_str().unwrap()).unwrap();
    let line = r"2026-12-05T07:00:00.1Z  INFO victory_loader::windows: image mapped base=0x7ffb7d5b0000 preferred=0x140000000 path=C:\h\images\victory-image-b99f876b74d4a77f.dll";
    assert_eq!(rx.captures(line).map(|c| c[1].to_string()).as_deref(), Some("0x7ffb7d5b0000"));
    assert_eq!(lp.argv[1], "play");
    for want in ["VICTORY_KEYS_FILE=C:\\out\\run1/keys.txt", "VICTORY_WARMUP_RESTART=0", "VICTORY_MOUSE_CAPTURE=0"] {
        assert!(lp.argv.iter().any(|a| a == want), "{want}: {:?}", lp.argv);
    }
    assert!(!lp.argv.iter().any(|a| a.starts_with("VICTORY_BENCH_CSV=")), "no per-frame log: {:?}", lp.argv);
    // the switches MiniVI's source (714cf5f) does not have are not passed to it
    for gone in ["VICTORY_LIVE_FILE", "VICTORY_SCRIPTED_INPUT_ONLY", "VICTORY_ADVISOR_FIRST"] {
        assert!(!lp.argv.iter().any(|a| a.starts_with(&format!("{gone}="))), "{gone} passed to MiniVI: {:?}", lp.argv);
    }
    assert!(!lp.files.contains_key("victory_live_file"), "no live file for MiniVI: {:?}", lp.files);
    assert_eq!(lp.env["VICTORY_HOME"], r"C:\cache\home-x/localappdata/victory");
    assert_eq!(lp.env["VICTORY_NO_CONSOLE"], "1");
    assert_eq!(p.data["launch"]["play_log_stdout"], "Log: ");
    assert!(p.has("key_file_input") && !p.has("live_settings"));
    let s = Spec::from_profile(&p.data).unwrap();
    assert_eq!((s.mode, s.path_name()), (Mode::Commands, "translate-only"));
    let env: std::collections::BTreeMap<_, _> = s.commands[0].env.iter().cloned().collect();
    assert_eq!(env.get("VICTORY_EARLY_DEPTH").map(String::as_str), Some("1"));
    assert_eq!(env.get("VICTORY_NAN_SCRUB").map(String::as_str), Some("1"));
    assert_eq!(env.get("VICTORY_BVH_MISS").map(String::as_str), Some("1"));
    assert_eq!(env.get("VICTORY_EXACT64").map(String::as_str), Some("71883e40620a567a+7168dd781ca7efb9"));
    assert!(s.commands[0].launch_set_env);
    let f = Spec::from_profile_with(&p.data, true).unwrap();
    assert!(!f.full && !f.cold_env.iter().any(|(k, _)| k == "VICTORY_PRELOAD"), "the retired opt-in");
    // no warm-up mark is ever written under Bench, and the reference's home is not its play cache
    assert_eq!(p.data["shader_cache"]["warm_marks"], "");
    assert_eq!(p.data["shader_cache"]["play_cache"]["candidates"], serde_json::json!([]));
}

/// longroad's ray tracing is the card's: hardware sets LONGROAD_HW_RT=1 with the software BVH
/// builder off and no stand-in ambient light, as longroad's own launcher does; software is refused.
#[test]
fn longroad_ray_tracing_is_the_cards_alone() {
    let src = Source::embedded();
    let all = layers::load_profiles(&src).unwrap();
    let p = all.get("longroad").unwrap().clone();
    let preset = defs::load_preset("portwatch", &src).unwrap();
    let mut res = layers::resolve(&preset, &IndexMap::new());
    res.settings.insert("ray_tracing".into(), serde_json::json!("hardware"));
    let paths = LaunchPaths { layer_exe: r"D:\layers\x\target\release\x.exe", game_exe: r"F:\G\game_scarlett_master.exe", run_dir: RUN,
        cache_dir: r"C:\cache\standard-x", save_dir: Some(r"C:\out\run1\data"), home_dir: Some(HOME) };
    let lp = layers::launch_plan(&p, &res.settings, &paths, None);
    for want in ["LONGROAD_HW_RT=1", "LONGROAD_BVH_BUILDER=0", "LONGROAD_AMBIENT=0"] {
        assert!(lp.argv.iter().any(|a| a == want), "{want}: {:?}", lp.argv);
    }
    assert!(!lp.argv.iter().any(|a| a == "LONGROAD_BVH_BUILDER=1"), "{:?}", lp.argv);
    res.settings.insert("ray_tracing".into(), serde_json::json!("software"));
    let m = layers::map_settings(&p, &res.settings);
    assert!(m.unsupported.iter().any(|u| u.contains("hardware only")), "{:?}", m.unsupported);
}

#[test]
fn revictory_plan() {
    let (p, lp, ex) = common("revictory", "VICTORY");
    assert_eq!(&lp.argv[1..], ["run", r"F:\G\game_scarlett_master.exe", "--execute", "--console", "series-x"]);
    assert!(ex.play_log_is_stdout);
    assert_eq!(lp.env["VICTORY_STATS_LOG"], "1", "its 5 s line is off unless asked for");
    assert!(!lp.env.contains_key("VICTORY_KEYS_FILE") && !lp.env.contains_key("VICTORY_HOME"));
    // its own runner presses A until the player is in the world, and then does nothing more
    assert_eq!(lp.env["VICTORY_BENCH"], r"C:\out\run1/layer-bench.toml");
    let (path, text) = &ex.write_files[0];
    assert_eq!(path, r"C:\out\run1/layer-bench.toml");
    assert!(text.contains("auto_exit = false") && text.contains("type = \"wait_world\"") && text.contains("press_a = true"), "{text}");
    assert!(!p.has("key_file_input"));
    assert!(p.data["launch"]["self_title_press"].as_str().is_some_and(|s| !s.is_empty()), "the port presses A itself");
}

#[test]
fn hitman_plan() {
    let (p, lp, ex) = common("hitman-v7", "VICTORY");
    assert!(ex.play_log_is_stdout);
    assert_eq!(lp.env["VICTORY_LOG"], "info");
    assert_eq!(lp.env["VICTORY_DLSS"], "1");
    assert_eq!(lp.env["VICTORY_DLSS_MODE"], "quality");
    assert!(lp.env["VICTORY_KEYS"].starts_with("15:Enter,20:Enter"), "the timed title presses");
    assert!(!lp.env.contains_key("VICTORY_KEYS_FILE"));
    assert!(lp.mapping.unsupported.is_empty(), "{:?}", lp.mapping.unsupported);
    assert!(!p.has("key_file_input"));
    assert!(p.data["launch"]["self_title_press"].as_str().is_some_and(|s| !s.is_empty()), "the port presses A itself");
}

#[test]
fn leonida_plan() {
    let (p, lp, ex) = common("leonida", "LEONIDA");
    assert!(ex.play_log_is_stdout);
    assert_eq!(lp.env["LEONIDA_OUTPUT"], "2560x1440");
    // the key file and the per-frame file go through its environment: the tool still makes/reads them
    assert_eq!(lp.files.get("leonida_keys_file").map(String::as_str), Some(r"C:\out\run1/keys.txt"));
    assert_eq!(lp.files.get("leonida_frame_times").map(String::as_str), Some(r"C:\out\run1/frame-times.txt"));
    assert_eq!(p.data["frame_log"]["kind"], "frame-epoch-us");
    assert_eq!(p.data["launch"]["runtime"]["flag"], "DLSS_UNAVAILABLE");
}

#[test]
fn scrubbed_environment() {
    let parent = vec![("Path".to_string(), "C:\\W".to_string()), ("VICTORY_DLSS".into(), "1".into()), ("darner_home".into(), "X".into()),
                      ("LOCALAPPDATA".into(), "C:\\U\\AppData\\Local".into())];
    let mut set = IndexMap::new();
    set.insert("LOCALAPPDATA".to_string(), "C:\\cache\\home\\localappdata".to_string());
    set.insert("DARNER_HOME".to_string(), "C:\\cache\\home".to_string());
    let env = layers::scrubbed_env(parent.clone(), &["VICTORY_".into(), "DARNER_".into()], &set).unwrap();
    assert_eq!(env, vec![("Path".to_string(), "C:\\W".to_string()), ("LOCALAPPDATA".into(), "C:\\cache\\home\\localappdata".into()),
                         ("DARNER_HOME".into(), "C:\\cache\\home".into())]);
    assert!(layers::scrubbed_env(parent, &[], &set).is_none());
}

#[test]
fn owner_builds_name_their_commit() {
    // run.json layer.version: the owner-built executables are known by their hash (owner-layers/README.md)
    let src = Source::embedded();
    let all = layers::load_profiles(&src).unwrap();
    for (id, sha, commit) in [
        ("darner", "51156bb24a2c56a79ed666c407c714e58de01d29c647c522a03182bcfe73ed04", "8a7ff4c02b9616a2a772b2a1389b94cb1d361390"),
        ("longroad", "fd1d78f981d2de049d7e867b63728c46b63ac3bb758c1f0d1fc2e29e0ebf57d0", "87feabed8efd2c7879181cf007f2d049db961648"),
        ("revictory", "824832b675082e93e0acd6675f7630732f33b4a9828dcb416f7e88878b4a3001", "631b2ed4f2c3e41b7115198913c857a9310389c7"),
        ("hitman-v7", "7ff846e20f2d3cc3b44ab143100e1ab087f92f997bb298a8e50462728e8f311e", "b8012aca69653ba7f77af5255168151aa8544f70"),
        ("leonida", "bc62e6bf5da527678b6cc7bd3aa13c1ae290ad6338c0b7bd23dbbcd728926adf", "d9b618f10150f275c30088e4769c1acbf1d8d689"),
    ] {
        let p = &all[id];
        let known = bench_core::builds::profile_builds(id, &p.data);
        let v = bench_core::builds::layer_version(&serde_json::json!({}), sha, &known);
        assert_eq!((v["commit"].as_str(), v["how"].as_str()), (Some(commit), Some("known-build")), "{id}");
        // the table belongs to its own variant only
        for other in ["darner", "longroad", "revictory", "hitman-v7", "leonida"].iter().filter(|o| **o != id) {
            assert!(!bench_core::builds::profile_builds(other, &all[*other].data).iter().any(|b| b.sha256 == sha), "{other} has {id}'s build");
        }
    }
}

/// The VIctory profiles launched through the port's `play` front-end (`victory`, `victory-menu`,
/// `victory-intel`; kilo-nvidia among them): a private LOCALAPPDATA with the port's home inside
/// it, so forks that ignore `VICTORY_HOME` (fxceless-victory, victory-tapin) and the first-start
/// mark (`%LOCALAPPDATA%\victory\advisor-shown`) stay in the tool's home; the user's own
/// `VICTORY_*` scrubbed with every variable the tool sets still reaching `play`; the run folder as
/// the working folder; no first-start panel. The user's `%LOCALAPPDATA%` is still where the
/// read-only lookups (DLSS runtime, play cache, warm marks) look (port folder audit 2026-12-04, F1).
#[test]
fn victory_play_profiles_keep_out_of_the_users_folders() {
    const OWNER: &str = r"C:\Users\Alex\AppData\Local";
    let lad = format!("{HOME}/localappdata");
    let vhome = format!("{HOME}/localappdata/victory");
    for id in ["victory", "victory-menu", "victory-intel"] {
        let (p, mut lp, ex) = plan(id);
        assert!(lp.supported && lp.argv[1] == "play", "{id}");
        // the private LOCALAPPDATA, made before the start, and VICTORY_HOME = %LOCALAPPDATA%\victory
        assert_eq!(lp.env.get("LOCALAPPDATA"), Some(&lad), "{id}");
        assert_eq!(lp.env.get("VICTORY_HOME"), Some(&vhome), "{id}");
        assert!(ex.make_dirs.iter().any(|d| d == &vhome), "{id}: {:?}", ex.make_dirs);
        // the cache and the save copy unchanged
        assert_eq!(lp.env["VICTORY_CACHE_DIR"], r"C:\cache\standard-x", "{id}");
        assert_eq!(lp.env["VICTORY_DATA_DIR"], r"C:\out\run1\data", "{id}");
        // the menu file and the warm marks in that home (where `play` reads and writes them)
        assert_eq!(lp.settings_file["path"].as_str(), Some(format!("{vhome}/victory-settings.txt").as_str()), "{id}");
        let mut vals = IndexMap::new();
        vals.insert("home".to_string(), HOME.to_string());
        let marks = p.data["shader_cache"]["warm_marks"].as_str().unwrap();
        assert_eq!(layers::expand(marks, &vals), format!("{vhome}/warmed"), "{id}");
        assert_eq!(layers::expand(p.data["shader_cache"]["old_warm_marks"].as_str().unwrap(), &vals), format!("{HOME}/warmed"), "{id}");
        // the run folder as the working folder, the user's VICTORY_* scrubbed
        assert_eq!(ex.cwd.as_deref(), Some(RUN), "{id}");
        assert_eq!(ex.scrub_env, vec!["VICTORY_".to_string()], "{id}");
        // no first-start explainer panel (`--set`: play clears an inherited one)
        assert!(lp.argv.iter().any(|a| a == "VICTORY_ADVISOR_FIRST=0"), "{id}: {:?}", lp.argv);
        // the read-only lookups expand {localappdata} from the tool's own environment: the user's folder
        let getenv = |k: &str| match k {
            "LOCALAPPDATA" => Some(OWNER.to_string()),
            "VICTORY_CONFIG" => Some(format!(r"{OWNER}\victory\victory.toml")),
            _ => None,
        };
        let sdk = format!(r"{OWNER}\victory\nvidia-sdk\Streamline\bin\x64");
        let rt = layers::find_runtime(&p, &IndexMap::new(), r"D:\layers\x\target\release\x.exe", &getenv,
            &|f| f.to_string_lossy().eq_ignore_ascii_case(&format!(r"{sdk}\sl.interposer.dll"))).unwrap();
        assert_eq!(rt.dir.as_deref(), Some(sdk.as_str()), "{id}");
        let seed = bench_core::playseed::Spec::from_profile(&p.data).unwrap();
        let found = bench_core::playseed::candidates(&seed, &getenv, r"D:\layers\x\target\release");
        assert!(found.iter().any(|(_, d)| d == &format!(r"{OWNER}\victory\cache")), "{id}: {found:?}");
        assert!(p.data["shader_cache"]["user_warm_marks"].as_str().unwrap().starts_with("{localappdata}/"), "{id}");
        // the launch as the runner makes it: the runtime named through its switch, the parent's
        // VICTORY_* gone, every variable the tool sets present with its value
        lp.env.insert(rt.env.clone(), rt.dir.clone().unwrap());
        let parent = vec![("Path".to_string(), r"C:\W".to_string()), ("LOCALAPPDATA".into(), OWNER.into()),
                          ("VICTORY_HOME".into(), format!(r"{OWNER}\victory")), ("VICTORY_CONFIG".into(), format!(r"{OWNER}\victory\victory.toml")),
                          ("victory_adapter".into(), "1".into()), ("VICTORY_ADVISOR_FIRST".into(), "1".into())];
        let env = layers::scrubbed_env(parent, &ex.scrub_env, &lp.env).expect("scrubbed");
        let get = |k: &str| env.iter().filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
        for (k, v) in &lp.env {
            assert_eq!(get(k), vec![v.as_str()], "{id}: {k}");
        }
        assert!(get("VICTORY_CONFIG").is_empty() && get("VICTORY_ADAPTER").is_empty() && get("VICTORY_ADVISOR_FIRST").is_empty(), "{id}: {env:?}");
        assert_eq!(get("Path"), vec![r"C:\W"], "{id}");
        // only the DLSS runtime (loaded, never written) names the user's folder
        for (k, v) in &env {
            assert!(k == &rt.env || !v.to_lowercase().starts_with(&OWNER.to_lowercase()), "{id}: {k}={v}");
        }
    }
}

/// G6: the generic profile (refused today: no camera pin) carries the env lineage's isolation, so
/// it stays out of the user's folders if it is ever allowed to run.
#[test]
fn generic_profile_is_isolated() {
    let (_, lp, ex) = plan("generic");
    assert!(lp.supported);
    assert_eq!(lp.env.get("LOCALAPPDATA").map(String::as_str), Some(r"C:\cache\home-x/localappdata"));
    assert!(ex.make_dirs.iter().any(|d| d == r"C:\cache\home-x/localappdata"));
    assert_eq!(lp.env["VICTORY_HOME"], HOME);
    assert_eq!(lp.env["VICTORY_CACHE_DIR"], r"C:\cache\standard-x");
    assert_eq!(lp.env["VICTORY_DATA_DIR"], r"C:\out\run1\data");
    assert_eq!(ex.scrub_env, vec!["VICTORY_".to_string()]);
    assert_eq!(ex.cwd.as_deref(), Some(RUN));
}

/// Arbor-mix's locked releases (victory-locked, the owner's victory-fps.exe of 2026-12-05): the
/// launcher said "The victory-locked layer cannot pin the camera" before a run. Bench's pin is its
/// own (an in-memory patch of the title's camera publish, the image found by the camera map's
/// bytes), so the locked build gets the same pin as `victory`: its `--set` switches being ignored
/// does not matter. The log cross-check reads the same loader line: the lines below are the
/// owner's Arbor-mix play log of 2026-12-05 01:42 (victory_loader::windows "image mapped", from
/// the same source tree; only the user folder renamed), as play-log.log and as stdout.txt (ANSI).
#[test]
fn arbor_mix_locked_pins_the_camera_like_victory() {
    let (p, lp, _) = plan("victory-locked");
    let (v, _, _) = plan("victory");
    assert!(lp.supported);
    for k in ["camera_pin", "clock_pin"] {
        assert!(p.has(k) && v.has(k), "{k}");
        assert!(p.cap(k).and_then(|c| c.as_str()).unwrap_or("").starts_with("external:"), "{k}: Bench's own, not the port's");
    }
    assert_eq!(p.data["camera"]["base_log_regex"], v.data["camera"]["base_log_regex"], "the same loader line");
    assert_eq!(p.data["launch"]["play_log_stdout"], "Log: ", "the locked build prints its play log's path too");
    // still no key file and no setting (the pin changes none of that)
    assert!(!p.has("key_file_input") && !p.supports_setting("upscaler"));
    let rx = regex::Regex::new(p.data["camera"]["base_log_regex"].as_str().unwrap()).unwrap();
    let dir = r"C:\Users\Alex\Documents\GTAVI-Bench\cache\standard\images/native-1440p-upscaler-quality-sdr";
    let play_log = [
        "# console=series-x build=release switches: VICTORY_AMBIENT=0.8".to_string(),
        format!(r"2026-12-05T00:42:35.540421Z  INFO victory_loader::windows: image mapped base=0x7ff924e90000 preferred=0x140000000 path={dir}\victory-image-b99f876b74d4a77f.dll"),
        format!(r"2026-12-05T00:42:35.577948Z  INFO victory_loader::windows: image mapped base=0x7ff9a5fa0000 preferred=0x180000000 path={dir}\victory-image-2d3fbea0ca5034e7.dll"),
        format!(r"2026-12-05T00:42:35.598198Z  INFO victory_loader::windows: image mapped base=0x7ffa29c40000 preferred=0x180000000 path={dir}\victory-image-f2a1938cf34f2ba6.dll"),
    ];
    let stdout = format!("\x1b[2m2026-12-05T00:42:35.540415Z\x1b[0m \x1b[32m INFO\x1b[0m \x1b[2mvictory_loader::windows\x1b[0m\x1b[2m:\x1b[0m image mapped \
                          \x1b[3mbase\x1b[0m\x1b[2m=\x1b[0m0x7ff924e90000 \x1b[3mpreferred\x1b[0m\x1b[2m=\x1b[0m0x140000000 \x1b[3mpath\x1b[0m\x1b[2m=\x1b[0m{dir}\\victory-image-b99f876b74d4a77f.dll");
    // as the runner reads it (runner::base_from_log): the first matching line, ANSI codes stripped
    let first = |lines: &[String]| lines.iter().find_map(|l| rx.captures(&bench_core::framelogs::strip_ansi(l)).map(|c| c[1].to_string()));
    assert_eq!(first(&play_log).as_deref(), Some("0x7ff924e90000"), "the title's own image (preferred 0x140000000) comes first");
    assert_eq!(first(&[stdout]).as_deref(), Some("0x7ff924e90000"));
}
