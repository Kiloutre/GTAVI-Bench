// SPDX-License-Identifier: GPL-3.0-or-later
//! The command line (same exe): `GTAVI-Bench.exe <command> ...`, dispatched to the [`Service`].

use crate::dto::*;
use crate::service::{RunSink, Service};
use clap::{Args, Parser, Subcommand};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

#[derive(Parser, Debug)]
#[command(name = "GTAVI-Bench", version, about = "Game benchmark harness: launcher, reports, checks, comparisons.")]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,
    /// Test only: take the main graphics card's maker as this one (the AMD and Intel paths on
    /// another card). Hidden; runs made with it are flagged GPU_VENDOR_OVERRIDDEN (invalid).
    #[arg(long, global = true, hide = true, value_parser = ["nvidia", "amd", "intel"])]
    pub gpu_vendor: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Self-test (no game, no network)
    Selftest,
    /// Check reports against the schema (exit 1 on any error)
    Validate {
        #[arg(required = true)]
        reports: Vec<PathBuf>,
    },
    /// Markdown summary of a report
    Summarize {
        report: PathBuf,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Per-segment deltas of two reports, with noise caveats
    Compare {
        a: PathBuf,
        b: PathBuf,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Build a report from a recorded run folder
    ReportFromRun(ReportFromRunArgs),
    /// A run's score; --image writes its result image, --html its one file, --from re-reads a run's HTML
    Report(ReportArgs),
    /// Identify a port folder or executable and show its capabilities
    Detect {
        path: PathBuf,
        /// Also print the full detection record as JSON
        #[arg(long)]
        json: bool,
    },
    /// Plan a run from port, game, preset and settings; --run starts it
    Launch(LaunchArgs),
    /// System specs as a report records them (JSON)
    Sysinfo,
    /// The port profiles and their capabilities
    #[command(alias = "ports")]
    Layers,
    /// The settings a preset maps to on a port profile
    Settings {
        #[arg(long, default_value = crate::real::DEFAULT_PRESET)]
        preset: String,
        #[arg(long)]
        profile: Option<String>,
        /// Refused: presets are not changed per run (create a custom preset: `preset create`)
        #[arg(long = "set", value_name = "KEY=VALUE", hide = true)]
        set: Vec<String>,
    },
    /// Check every definition file (presets, scenarios, paths, profiles)
    CheckDefinitions,
    /// Presets: list them; create, edit, rename and delete custom presets (base presets are locked)
    #[command(subcommand)]
    Preset(PresetCmd),
    /// Check for a newer release; --yes downloads, verifies and installs it (restart to use it)
    Update {
        /// Install without asking
        #[arg(long, conflicts_with = "rollback")]
        yes: bool,
        /// Put the previous exe back (only before the new one's first start)
        #[arg(long)]
        rollback: bool,
        /// Release channel
        #[arg(long, value_parser = ["stable", "prerelease"])]
        channel: Option<String>,
        /// "owner/name" of the release repository (default: the one in Settings)
        #[arg(long)]
        repo: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum PresetCmd {
    /// Every preset: base (locked), custom, and definitions-folder ones
    List,
    /// Show a preset's settings and settings hash
    Show { name: String },
    /// Make a custom preset by duplicating a base preset
    Create {
        name: String,
        /// The base preset to start from
        #[arg(long)]
        from: String,
        /// Change settings of the new preset right away (repeatable)
        #[arg(long = "set", value_name = "KEY=VALUE")]
        set: Vec<String>,
    },
    /// Change settings of a custom preset
    Edit {
        name: String,
        #[arg(long = "set", value_name = "KEY=VALUE", required = true)]
        set: Vec<String>,
    },
    /// Rename a custom preset
    Rename { name: String, new_name: String },
    /// Delete a custom preset
    Delete { name: String },
}

#[derive(Args, Debug)]
pub struct ReportFromRunArgs {
    pub run_dir: PathBuf,
    #[arg(long)]
    pub scenario: String,
    #[arg(long)]
    pub preset: Option<String>,
    #[arg(long)]
    pub definitions: Option<PathBuf>,
    #[arg(long = "set", value_name = "KEY=VALUE")]
    pub set: Option<Vec<String>>,
    #[arg(long, alias = "port")]
    pub layer: Option<String>,
    #[arg(long)]
    pub t0: Option<f64>,
    #[arg(long)]
    pub no_video_hash: bool,
    #[arg(short, long)]
    pub out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct ReportArgs {
    /// A run folder (data/report.json, report.json or its HTML), a report.json or a run's HTML
    pub source: Option<PathBuf>,
    /// Read the run back from its HTML (or the run folder holding it) and write the HTML and the
    /// result image again beside it, same base name
    #[arg(long)]
    pub from: Option<PathBuf>,
    /// Write the result image (PNG) here; `--image` alone: beside the source, `<base>.png`
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    pub image: Option<PathBuf>,
    /// Write a self-contained run HTML for the source here
    #[arg(long)]
    pub html: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct LaunchArgs {
    /// Port folder or executable
    #[arg(long, alias = "port")]
    pub layer: Option<String>,
    /// Game folder or executable
    #[arg(long)]
    pub game: Option<String>,
    /// Preset name, base or custom (default: the remembered one, else the default preset)
    #[arg(long)]
    pub preset: Option<String>,
    /// Refused: presets are not changed per run (create a custom preset: `preset create`)
    #[arg(long = "set", value_name = "KEY=VALUE", hide = true)]
    pub set: Vec<String>,
    /// Results folder (default: Documents\GTAVI-Bench)
    #[arg(long)]
    pub output: Option<String>,
    /// A switch of the port's own for this run, as an environment variable with the port's prefix
    /// (LONGROAD_..., DARNER_...; repeatable), set after the inherited ones are scrubbed: for
    /// comparing a port's switches. Not saved; the report is flagged PORT_SWITCHES_SET
    #[arg(long = "port-env", value_name = "KEY=VALUE")]
    pub port_env: Vec<String>,
    /// Do not show the overlay on the game
    #[arg(long)]
    pub no_overlay: bool,
    /// Record the game window's video (off by default)
    #[arg(long, conflicts_with = "no_video")]
    pub video: bool,
    /// Do not record the game window's video (the default; `[video] enabled = true` in config.toml overrides)
    #[arg(long)]
    pub no_video: bool,
    /// Do not produce the evidence screenshot (one screenshot of the path's evidence shot at the
    /// run's output resolution; on by default, the launcher's "Produce evidence screenshot")
    #[arg(long)]
    pub no_evidence_screenshot: bool,
    /// Short run: measure only 4 of the 10 scenes (Kitchen, House yard, Busy road (streaming), Swamp
    /// village; the path's `short` shot set), and warm only their places. Its results compare only
    /// with other short runs. Only this flag asks for it: the launcher's saved checkbox does not.
    #[arg(long)]
    pub short: bool,
    /// Same as --warm-then-run (kept for older scripts): warm the shaders, then measure in the same game process
    #[arg(long, conflicts_with = "no_warmup")]
    pub warmup: bool,
    /// Run anyway: measure with no warm-up even when the shader cache is not warm (the report flags
    /// the cache). Run never warms shaders by itself: without --warm-then-run or this flag, a cache
    /// that is not warm refuses the run
    #[arg(long)]
    pub no_warmup: bool,
    /// Only warm up the shaders: the warm-up pass (launch, title, world, route, drain), then close
    /// the game. Nothing is measured and no report is written (not in the launcher, which only offers Run and Warm shaders and run)
    #[arg(long, conflicts_with_all = ["warmup", "no_warmup"])]
    pub warmup_only: bool,
    /// Warm shaders and run (the launcher's button): the warm-up (precompile when the port has
    /// one, then the route, not measured), then back to the route's start and the measured pass in
    /// the same game process, without closing it. Whatever the shader cache's state
    #[arg(long, conflicts_with_all = ["warmup", "no_warmup", "warmup_only"])]
    pub warm_then_run: bool,
    /// Keep the raw files (data/) after the run's HTML is written
    #[arg(long)]
    pub keep_raw: bool,
    /// Write `<run>-mosaic.jpg`: every shot's still, labelled with its name and fps. On by
    /// default since 1.0.14, so this changes nothing (kept for older scripts)
    #[arg(long, alias = "stills-mosaic", conflicts_with = "no_mosaic")]
    pub mosaic: bool,
    /// Don't write the stills mosaic after the run (it is on by default)
    #[arg(long)]
    pub no_mosaic: bool,
    /// Retired in 1.0.13: accepted and ignored (no port builds its whole pipeline book through Bench)
    #[arg(long, hide = true)]
    pub full_preload: bool,
    /// Jobs for the port's own shader preload (threads and processes; its switch, e.g.
    /// VICTORY_PRELOAD_JOBS). 0 or absent: Advanced settings, else your own variable, else half the
    /// logical processors (at least 2) ([prewarm] preload_jobs)
    #[arg(long, value_name = "N")]
    pub preload_jobs: Option<u32>,
    /// Start the run (otherwise only the plan is printed)
    #[arg(long)]
    pub run: bool,
}

fn emit(out: &mut dyn Write, text: &str, file: Option<&Path>) -> std::io::Result<()> {
    match file {
        Some(f) => {
            std::fs::write(f, text)?;
            writeln!(out, "wrote {}", f.display())
        }
        None => out.write_all(text.as_bytes()),
    }
}

fn parse_sets(items: &[String]) -> Result<Overrides, String> {
    items.iter().map(|i| match i.split_once('=') {
        Some((k, v)) => Ok((k.trim().to_string(), v.trim().to_string())),
        None => Err(format!("override {i:?} needs key=value")),
    }).collect()
}

/// Parse `args` (without the program name) and run the command. Returns the exit code.
pub fn run<I, T>(svc: &dyn Service, args: I, out: &mut dyn Write, err: &mut dyn Write) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let cli = match Cli::try_parse_from(std::iter::once(std::ffi::OsString::from("GTAVI-Bench")).chain(args.into_iter().map(Into::into))) {
        Ok(c) => c,
        Err(e) => {
            let code = if e.use_stderr() { 2 } else { 0 };
            let _ = if e.use_stderr() { write!(err, "{}", e.render()) } else { write!(out, "{}", e.render()) };
            return code;
        }
    };
    if let Some(v) = &cli.gpu_vendor {
        // read by the service's vendor facts (and so by every check and run of this process)
        std::env::set_var(bench_core::portwatch::VENDOR_OVERRIDE_ENV, v);
    }
    match dispatch(svc, cli.cmd, out) {
        Ok(code) => code,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}

fn dispatch(svc: &dyn Service, cmd: Cmd, out: &mut dyn Write) -> Result<i32, Box<dyn std::error::Error>> {
    match cmd {
        Cmd::Selftest => {
            let r = svc.selftest()?;
            for l in &r.lines {
                writeln!(out, "{l}")?;
            }
            writeln!(out, "selftest: {}", if r.ok { "ok" } else { "FAILED" })?;
            Ok(if r.ok { 0 } else { 1 })
        }
        Cmd::Validate { reports } => {
            let paths: Vec<&Path> = reports.iter().map(PathBuf::as_path).collect();
            let mut bad = false;
            for r in svc.validate_reports(&paths)? {
                if r.errors.is_empty() {
                    writeln!(out, "{}: ok", r.path)?;
                } else {
                    bad = true;
                    writeln!(out, "{}: {} error(s)", r.path, r.errors.len())?;
                    for e in r.errors.iter().take(50) {
                        writeln!(out, "  {e}")?;
                    }
                }
            }
            Ok(i32::from(bad))
        }
        Cmd::Summarize { report, out: file } => {
            emit(out, &svc.summarize(&report)?, file.as_deref())?;
            Ok(0)
        }
        Cmd::Compare { a, b, out: file } => {
            emit(out, &svc.compare(&a, &b)?, file.as_deref())?;
            Ok(0)
        }
        Cmd::ReportFromRun(a) => {
            let req = ReportFromRunRequest {
                run_dir: a.run_dir.to_string_lossy().into_owned(),
                scenario: a.scenario,
                preset: a.preset,
                definitions: a.definitions.map(|d| d.to_string_lossy().into_owned()),
                overrides: a.set.as_deref().map(parse_sets).transpose()?,
                layer: a.layer,
                t0: a.t0,
                hash_video: !a.no_video_hash,
            };
            let built = svc.report_from_run(&req)?;
            emit(out, &(built.json + "\n"), a.out.as_deref())?;
            if built.errors.is_empty() {
                Ok(0)
            } else {
                writeln!(out, "the report does not validate:")?;
                for e in built.errors.iter().take(20) {
                    writeln!(out, "  {e}")?;
                }
                Ok(1)
            }
        }
        Cmd::Detect { path, json } => {
            let d = svc.detect_layer(&path)?;
            print_detection(out, &d)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&d)?)?;
            }
            Ok(i32::from(d.support.level == SupportLevel::Unsupported))
        }
        Cmd::Launch(a) => launch(svc, a, out),
        Cmd::Report(a) => report_cmd(a, out),
        Cmd::Sysinfo => {
            writeln!(out, "{}", svc.sysinfo()?)?;
            Ok(0)
        }
        Cmd::Layers => {
            write!(out, "{}", svc.layers_text()?)?;
            Ok(0)
        }
        Cmd::Settings { preset, profile, set } => {
            write!(out, "{}", svc.settings_text(&preset, profile.as_deref(), &parse_sets(&set)?)?)?;
            Ok(0)
        }
        Cmd::Preset(p) => preset_cmd(svc, p, out),
        Cmd::CheckDefinitions => {
            let (ok, text) = svc.check_definitions()?;
            write!(out, "{text}")?;
            Ok(i32::from(!ok))
        }
        Cmd::Update { yes, rollback, channel, repo } => {
            if rollback {
                writeln!(out, "{}", svc.rollback_update()?)?;
                return Ok(0);
            }
            let cfg = svc.load_config().unwrap_or_default();
            let channel = match channel.as_deref() {
                Some("prerelease") => UpdateChannel::Prerelease,
                Some(_) => UpdateChannel::Stable,
                None => cfg.advanced.update_channel,
            };
            let repo = repo.unwrap_or(cfg.advanced.update_repo);
            let info = svc.check_updates(channel, &repo)?;
            writeln!(out, "{}", info.message)?;
            match info.status {
                UpdateStatus::Available if yes => {
                    let r = svc.install_update(channel, &repo)?;
                    writeln!(out, "{}", r.message)?;
                    Ok(0)
                }
                UpdateStatus::Available => {
                    writeln!(out, "Install it with: GTAVI-Bench.exe update --yes")?;
                    Ok(0)
                }
                UpdateStatus::Error => Ok(1),
                _ => Ok(0),
            }
        }
    }
}

fn level_word(l: SupportLevel) -> &'static str {
    match l {
        SupportLevel::Supported => "SUPPORTED",
        SupportLevel::Partial => "PARTIAL",
        SupportLevel::Unsupported => "UNSUPPORTED",
    }
}

fn print_detection(out: &mut dyn Write, d: &LayerDetection) -> std::io::Result<()> {
    writeln!(out, "[{}] {}: {}", level_word(d.support.level), d.profile_id, d.profile_title)?;
    for r in &d.support.reasons {
        writeln!(out, "  - {r}")?;
    }
    if let Some(s) = &d.support.suggestion {
        writeln!(out, "  use instead: {s}")?;
    }
    writeln!(out, "  detection: family {}, confidence {:?}, score {}, kind {:?}", d.family, d.confidence, d.score, d.kind)?;
    if !d.capabilities.is_empty() {
        writeln!(out, "  capabilities:")?;
        for c in &d.capabilities {
            writeln!(out, "    {} [{:?}]: {}", c.name, c.state, c.note)?;
        }
    }
    Ok(())
}

struct ConsoleSink {
    out: Mutex<Box<dyn Write + Send>>,
    done: Mutex<Option<mpsc::Sender<RunResult>>>,
    last_phase: Mutex<Option<RunPhase>>,
}

impl RunSink for ConsoleSink {
    fn progress(&self, p: &RunProgress) {
        let mut last = self.last_phase.lock().unwrap();
        if *last != Some(p.phase) {
            *last = Some(p.phase);
            let _ = writeln!(self.out.lock().unwrap(), "{}{}", p.phase_label, p.detail.as_deref().map(|d| format!(": {d}")).unwrap_or_default());
        }
    }
    fn finished(&self, r: &RunResult) {
        if let Some(tx) = self.done.lock().unwrap().take() {
            let _ = tx.send(r.clone());
        }
    }
}

fn print_preset(out: &mut dyn Write, p: &PresetInfo) -> std::io::Result<()> {
    let origin = match &p.based_on {
        Some(b) => format!(", from {} {}", b.name, b.version),
        None => String::new(),
    };
    writeln!(out, "{:24} {:6} {}{}{}  {}", p.id, p.kind, p.version, if p.locked { ", locked" } else { "" }, origin, p.title)
}

fn preset_cmd(svc: &dyn Service, c: PresetCmd, out: &mut dyn Write) -> Result<i32, Box<dyn std::error::Error>> {
    match c {
        PresetCmd::List => {
            for p in svc.list_presets()? {
                print_preset(out, &p)?;
            }
        }
        PresetCmd::Show { name } => {
            let eff = svc.effective_settings(&name, &Overrides::new(), None)?;
            writeln!(out, "preset {} {} ({}), settings hash {}", eff.preset_id, eff.preset_version, eff.kind, eff.settings_hash)?;
            if let Some(b) = &eff.based_on {
                writeln!(out, "based on {} {} (settings hash {})", b.name, b.version, b.settings_hash)?;
            }
            for s in &eff.settings {
                writeln!(out, "  {:24} {}{}", s.key, s.value, if s.overridden { format!(" (base {})", s.preset_value) } else { String::new() })?;
            }
        }
        PresetCmd::Create { name, from, set } => {
            let mut p = svc.create_custom_preset(&name, &from)?;
            if !set.is_empty() {
                p = svc.edit_custom_preset(&p.id, &parse_sets(&set)?)?;
            }
            print_preset(out, &p)?;
        }
        PresetCmd::Edit { name, set } => print_preset(out, &svc.edit_custom_preset(&name, &parse_sets(&set)?)?)?,
        PresetCmd::Rename { name, new_name } => print_preset(out, &svc.rename_custom_preset(&name, &new_name)?)?,
        PresetCmd::Delete { name } => {
            svc.delete_custom_preset(&name)?;
            writeln!(out, "deleted custom preset {name}")?;
        }
    }
    Ok(0)
}

fn launch(svc: &dyn Service, a: LaunchArgs, out: &mut dyn Write) -> Result<i32, Box<dyn std::error::Error>> {
    let cfg = svc.load_config().unwrap_or_default();
    let layer = a.layer.unwrap_or(cfg.layer_path);
    let game = a.game.unwrap_or(cfg.game_path);
    let presets = svc.list_presets()?;
    let preset = a.preset.or(Some(cfg.preset_id).filter(|p| !p.is_empty()))
        .or_else(|| presets.iter().find(|p| p.default).map(|p| p.id.clone()))
        .ok_or("no preset")?;
    let overrides = parse_sets(&a.set)?;
    // Presets are not changed per run: --set is refused here, before anything else is checked.
    svc.effective_settings(&preset, &overrides, None)?;
    // the port's own switches for this run (checked against the port's prefix when the run starts)
    let port_env = parse_sets(&a.port_env)?;
    let det = svc.detect_layer(Path::new(&layer))?;
    print_detection(out, &det)?;
    let g = svc.validate_game_folder(Path::new(&game))?;
    writeln!(out, "game: {} ({})", if g.ok { "ok" } else { "not usable" }, g.message)?;
    let eff = svc.effective_settings(&preset, &overrides, Some(Path::new(&layer)))?;
    writeln!(out, "preset {} {} ({}): {}", eff.preset_id, eff.preset_version, eff.kind, eff.summary)?;
    for s in &eff.settings {
        writeln!(out, "  {:24} {}{}{}", s.key, s.value, if s.overridden { format!(" (base {})", s.preset_value) } else { String::new() },
            if s.supported_by_layer { "" } else { "  [not applied by this port]" })?;
    }
    for (k, v) in &port_env {
        writeln!(out, "  port switch {k}={v}  (this run only: the report is flagged PORT_SWITCHES_SET)")?;
    }
    let mut blockers = vec![];
    if det.support.level == SupportLevel::Unsupported {
        blockers.push(format!("port: {}", det.support.reasons.first().cloned().unwrap_or_default()));
    }
    if !g.ok {
        blockers.push(format!("game folder: {}", g.message));
    }
    // Run never warms by itself (owner, 2026-12-04): warming only with --warm-then-run (or its old
    // name --warmup) or --warmup-only; a saved setting never warms (the config's choice can only ask)
    let mut warmup = if a.warmup_only { WarmupMode::Only } else if a.warm_then_run || a.warmup { WarmupMode::WarmThenMeasure }
        else if a.no_warmup { WarmupMode::Proceed } else if cfg.advanced.warmup == WarmupMode::Proceed { WarmupMode::Proceed } else { WarmupMode::Ask };
    if blockers.is_empty() {
        let c = svc.check_shader_cache_for(Path::new(&layer), Path::new(&game), &preset, &overrides, a.short)?;
        writeln!(out, "shader cache: {:?}: {}", c.state, c.message)?;
        let word = match c.state { CacheState::Warm => "warm", CacheState::Cold => "cold", CacheState::Stale => "stale", CacheState::Partial => "partial", CacheState::Unknown => "unknown" };
        match crate::runner::warmup_decision(word, warmup) {
            Some((warm, d)) => {
                writeln!(out, "warm-up pass: {}: {}", if d["warm_then_measure"] == true { "in the same game process" } else if warm { "yes" } else { "no" },
                         d["reason"].as_str().unwrap_or(""))?;
                if c.state == CacheState::Warm && !matches!(warmup, WarmupMode::Only | WarmupMode::WarmThenMeasure) {
                    warmup = WarmupMode::Proceed;
                }
            }
            None => blockers.push("the shaders aren't warmed for this port: pass --warm-then-run (warm up, then measure in the same game) or --no-warmup (run anyway: the frame times and score will be wrong, the report is flagged)".into()),
        }
    }
    if det.support.level != SupportLevel::Unsupported {
        let pv = svc.launch_preview(Path::new(&layer), Path::new(&game), &preset)?;
        if !pv.lines.is_empty() {
            writeln!(out, "launch plan:")?;
            for l in &pv.lines {
                // --preload-jobs wins over the saved setting the preview read
                let l = match (a.preload_jobs.filter(|n| *n > 0), l.strip_prefix("preload jobs: ").and_then(|r| r.split_once('='))) {
                    (Some(n), Some((k, _))) => format!("preload jobs: {k}={n} (--preload-jobs)"),
                    _ => l.clone(),
                };
                writeln!(out, "  {l}")?;
            }
        }
        blockers.extend(pv.blockers);
    }
    if !blockers.is_empty() {
        writeln!(out, "cannot run yet:")?;
        for b in &blockers {
            writeln!(out, "  - {b}")?;
        }
        return Ok(1);
    }
    if a.full_preload {
        writeln!(out, "--full-preload is retired (1.0.13): ignored; no port builds its whole pipeline book through Bench")?;
    }
    if !a.run {
        writeln!(out, "plan ready; add --run to start it")?;
        return Ok(0);
    }
    let output = a.output.unwrap_or(cfg.output_dir);
    let mut advanced = cfg.advanced;
    advanced.keep_raw |= a.keep_raw;
    if a.no_mosaic {
        advanced.mosaic = false;
    }
    // the retired full preload (1.0.13) is never asked, whatever an old saved setting says
    advanced.full_preload = false;
    if let Some(n) = a.preload_jobs.filter(|n| *n > 0) {
        advanced.preload_jobs = n;
    }
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ConsoleSink { out: Mutex::new(Box::new(std::io::stdout())), done: Mutex::new(Some(tx)), last_phase: Mutex::new(None) });
    let h = svc.start_run(RunRequest {
        layer_path: layer, game_path: game, preset_id: preset, overrides, output_dir: output,
        overlay: !a.no_overlay, video: a.video || (!a.no_video && cfg.video),
        evidence_screenshot: !a.no_evidence_screenshot && cfg.evidence_screenshot, warmup, advanced,
        short_run: a.short, port_env,
    }, sink)?;
    writeln!(out, "run {} -> {}", h.run_id, h.run_folder)?;
    let r = rx.recv()?;
    writeln!(out, "{:?}: {}", r.status, r.message)?;
    for s in &r.shots {
        writeln!(out, "  {:16} median {:.1} ms  p95 {:.1} ms  p99 {:.1} ms{}", s.name, s.frame_time_median_ms, s.frame_time_p95_ms,
            s.frame_time_p99_ms, if s.valid { "" } else { "  NOT VALID" })?;
    }
    if !r.flags.is_empty() {
        writeln!(out, "  flags: {}", r.flags.join(", "))?;
    }
    if let Some(f) = &r.result {
        if let Some(d) = &f.display {
            print_score(out, d)?;
        }
        for (what, p) in [("run file", &f.html_path), ("result image", &f.image_path), ("stills mosaic", &f.mosaic_path)] {
            if let Some(p) = p {
                writeln!(out, "{what}: {p}")?;
            }
        }
        writeln!(out, "{}", f.raw_note)?;
        for p in &f.problems {
            writeln!(out, "  problem: {p}")?;
        }
    }
    Ok(if r.status == RunStatus::Completed { 0 } else { 1 })
}
/// The score in plain words (the results screen's lines).
fn print_score(out: &mut dyn Write, d: &bench_core::score::Display) -> std::io::Result<()> {
    writeln!(out, "{}{}", d.headline, if d.qualifier.is_empty() { String::new() } else { format!(" {}", d.qualifier) })?;
    writeln!(out, "{}", d.playable)?;
    for p in &d.parts {
        writeln!(out, "  {} ({} %): {}", p.label, p.weight_pct, p.text)?;
    }
    for k in &d.key_numbers {
        writeln!(out, "  {k}")?;
    }
    Ok(())
}

/// The run HTML in a folder ("GTAVI-Bench <layer>.html"; older runs: "GTAVI-Bench <layer> <date>.html").
fn run_html_in(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
        p.file_name().map(|n| { let n = n.to_string_lossy(); n.starts_with("GTAVI-Bench ") && n.ends_with(".html") }).unwrap_or(false)
    })
}

/// `report`: the score of a run, its result image and its HTML (docs/DESIGN.md, "One file per run").
fn report_cmd(a: ReportArgs, out: &mut dyn Write) -> Result<i32, Box<dyn std::error::Error>> {
    use crate::resultfile;
    let tool = format!("GTAVI-Bench {}", crate::real::VERSION);
    // --from: read the run back from its HTML and write the HTML and image again beside it
    if let Some(from) = &a.from {
        let html = if from.is_dir() { run_html_in(from) } else { Some(from.clone()) };
        if let Some(html) = html.filter(|h| h.extension().is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))) {
            let (h, png, rep) = resultfile::regenerate(&html, &tool)?;
            writeln!(out, "wrote {}", h.display())?;
            writeln!(out, "wrote {}", png.display())?;
            if let Some(img) = a.image.as_ref().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::copy(&png, img)?;
                writeln!(out, "wrote {}", img.display())?;
            }
            print_score(out, &bench_core::score::display(&rep))?;
            return Ok(0);
        }
    }
    let src = a.from.clone().or(a.source.clone()).ok_or("give a run folder, a report.json or a run's HTML (or --from <file.html>)")?;
    let (mut rep, raw) = resultfile::read_any(&src)?;
    bench_core::score::attach(&mut rep);
    let base = bench_core::htmlreport::file_base(&rep);
    let beside = if src.is_dir() { src.clone() } else { src.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")) };
    // with --from on a folder without its HTML (an older run), --image defaults to beside it
    let image = a.image.clone().or_else(|| a.from.as_ref().map(|_| PathBuf::new()));
    let mut png: Option<Vec<u8>> = None;
    if let Some(img) = image {
        let path = if img.as_os_str().is_empty() { beside.join(format!("{base}.png")) } else { img };
        let bytes = resultfile::render_card(&rep, raw.as_deref(), &tool)?;
        std::fs::write(&path, &bytes)?;
        writeln!(out, "wrote {}", path.display())?;
        png = Some(bytes);
    }
    if let Some(h) = &a.html {
        let card = match png {
            Some(p) => p,
            None => resultfile::render_card(&rep, raw.as_deref(), &tool)?,
        };
        let backdrop = resultfile::backdrop_of(&rep, raw.as_deref(), None);
        let thumbs = raw.as_deref().map(|r| resultfile::thumbs_of(&rep, r)).unwrap_or_default();
        let assets = bench_core::htmlreport::Assets {
            card_png: Some(card), thumbs, frames: None,
            raw_note: "Written by `GTAVI-Bench report --html` from an existing report; the per-frame graph needs the run's raw frames.".into(),
            backdrop_jpg: backdrop.as_ref().and_then(|b| bench_win::imageio::scaled_jpeg(b, 1920).ok()),
        };
        std::fs::write(h, bench_core::htmlreport::render(&rep, &assets))?;
        writeln!(out, "wrote {}", h.display())?;
    }
    print_score(out, &bench_core::score::display(&rep))?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn gpu_vendor_is_a_hidden_test_option_of_every_command_limited_to_three_makers() {
        let c = Cli::try_parse_from(["GTAVI-Bench", "launch", "--gpu-vendor", "amd"]).unwrap();
        assert_eq!(c.gpu_vendor.as_deref(), Some("amd"));
        let c = Cli::try_parse_from(["GTAVI-Bench", "--gpu-vendor", "intel", "settings", "--preset", "portwatch"]).unwrap();
        assert_eq!(c.gpu_vendor.as_deref(), Some("intel"));
        assert_eq!(Cli::try_parse_from(["GTAVI-Bench", "launch"]).unwrap().gpu_vendor, None);
        assert!(Cli::try_parse_from(["GTAVI-Bench", "launch", "--gpu-vendor", "matrox"]).is_err(), "only nvidia, amd or intel");
        // not shown in the help of the tool or of a command
        let mut cmd = Cli::command();
        cmd.build();
        assert!(!cmd.render_long_help().to_string().contains("gpu-vendor"));
        assert!(!cmd.find_subcommand_mut("launch").unwrap().render_long_help().to_string().contains("gpu-vendor"));
    }

    #[test]
    fn the_mosaic_flags() {
        fn launch(extra: &[&str]) -> Result<LaunchArgs, clap::Error> {
            let mut v = vec!["GTAVI-Bench", "launch"];
            v.extend_from_slice(extra);
            match Cli::try_parse_from(v)?.cmd {
                Cmd::Launch(a) => Ok(a),
                _ => unreachable!(),
            }
        }
        // on by default: nothing to pass; --mosaic and the older --stills-mosaic still parse and change nothing
        let a = launch(&[]).unwrap();
        assert!(!a.no_mosaic && !a.mosaic);
        assert!(launch(&["--mosaic"]).unwrap().mosaic);
        assert!(launch(&["--stills-mosaic"]).unwrap().mosaic);
        assert!(launch(&["--no-mosaic"]).unwrap().no_mosaic);
        assert!(launch(&["--mosaic", "--no-mosaic"]).is_err());
    }
}
