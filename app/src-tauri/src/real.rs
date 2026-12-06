// SPDX-License-Identifier: GPL-3.0-or-later
//! The real [`Service`]: bench-core (definitions, detection scoring, settings, shader-cache verdicts,
//! reports) over bench-win (detection clues, processes, collectors, updater). The run pipeline is in
//! [`crate::runner`].

use crate::dto::*;
use crate::platform;
use crate::service::{RunSink, Service};
use bench_core::defs::{self, Source};
use bench_core::{detect, layers, portwatch, presets, report, shadercache, summarize};
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The default preset (owner, 2026-12-04: "portwatch should be the default preset"). A preset the
/// user picked and the launcher remembered (or `--preset`) still wins.
pub const DEFAULT_PRESET: &str = "portwatch";
pub const GAME_EXE: &str = "game_scarlett_master.exe";
pub const SCENARIO: &str = "standard";

/// Test seams (never set by the app or the CLI): the end-to-end tests run bench-win's `fake_game`
/// in place of the port executable, with test definitions and gates.
#[derive(Clone, Debug, Default)]
pub struct TestOptions {
    /// Replaces the port executable (argv[0]) in the launch command.
    pub spawn_prefix: Option<Vec<String>>,
    /// The fake's window is never shown.
    pub allow_hidden_window: bool,
    /// Definitions folder (scenarios/, paths/, presets/, adapters/), else the embedded ones.
    pub definitions: Option<PathBuf>,
    pub scenario: Option<String>,
    pub skip_system: bool,
    pub pretest_seconds: Option<f64>,
    /// An injected fault (`runner::FAULT_HANG_AFTER_CLOSE`): the watchdog's test.
    pub fault: Option<String>,
    /// A private desktop that is never shown (`bench_win::desktop::TestDesktop`: its handle and
    /// `WinSta0\<name>`): the run thread moves onto it before any window exists and the fake
    /// starts on it, where its `--visible` window is shown, so the run takes its visible-window
    /// paths (video recorder, overlay) with nothing on the user's screen. None: the tool's own.
    pub desktop: Option<(isize, String)>,
    /// Simulated focus and input for the input guard (`bench_win::inputguard::Script`), in place of
    /// the real foreground window, last-input tick and pads. None: the real ones (read only).
    pub input_script: Option<bench_win::inputguard::Script>,
    /// The run folder stays as the run wrote it: no data/, HTML or result image (docs/DESIGN.md,
    /// "One file per run"). The tests written before that layout read the raw files in place.
    pub legacy_layout: bool,
    /// PortWatch: the graphics cards and desktop mode the checks see (None: read from Windows).
    pub portwatch_host: Option<PortwatchHost>,
    /// Kept for the older tests that set it: since 2026-12-04 Run never warms shaders by itself
    /// (`runner::warmup_decision`), so "Run anyway" is always one launch and this changes nothing.
    pub cold_run_without_warmup: bool,
    /// The graphics card maker override (nvidia, amd, intel), as `--gpu-vendor` would set it: runs
    /// made with it are flagged GPU_VENDOR_OVERRIDDEN (invalid).
    pub gpu_vendor: Option<String>,
    /// The play-cache seed (docs/DESIGN.md, "Seed from the play cache") reads the user's own
    /// environment for the profile's play-cache places. Off by default so tests never read (or copy)
    /// the user's play caches; [`RealService::new`] turns it on.
    pub real_play_caches: bool,
    /// Tests: the environment the play-cache places are read with (e.g. LOCALAPPDATA in a temp
    /// folder), used when `real_play_caches` is off.
    pub play_env: Option<std::collections::BTreeMap<String, String>>,
    /// 1.0.23: Bench's own present capture (an ETW session, `[collectors] present_etw`) defaults to
    /// "auto" only with this on ([`RealService::new`]); tests get `false` unless their config.toml
    /// sets it (e2e_presents: "synthetic"), so a test suite run elevated never starts a real
    /// session beside a real run (before 1.0.23 one stopped a real run's capture).
    pub real_present_capture: bool,
}

/// What the PortWatch checks read from the machine: adapters (description, video memory MiB) and
/// the primary display's mode.
#[derive(Clone, Debug, Default)]
pub struct PortwatchHost {
    pub gpus: Vec<(String, Option<u64>)>,
    pub desktop: (Option<u32>, Option<u32>),
}

pub struct RealService {
    pub(crate) src: Source,
    pub(crate) home: PathBuf,
    pub(crate) opts: TestOptions,
    pub(crate) current: Arc<Mutex<Option<Arc<RunCtl>>>>,
    /// Stop pressed while the launcher copies the play cache ([`Service::cancel_seed`]): the copy
    /// stops at its next file and removes its own folder; the Bench cache stays as it was.
    pub(crate) seed_cancel: Arc<AtomicBool>,
}

pub struct RunCtl {
    pub id: String,
    pub run_dir: PathBuf,
    pub cancel: AtomicBool,
    /// Set when one of the run's helper threads panicked (it also sets `cancel`): the run ends as
    /// FAILED with this text, not as cancelled.
    pub helper_failure: std::sync::Mutex<Option<String>>,
}

fn err(code: &str, msg: impl Into<String>) -> ServiceError {
    ServiceError::new(code, msg)
}

fn io_err(p: &Path, e: impl std::fmt::Display) -> ServiceError {
    err("io", format!("{} could not be read: {e}", p.display()))
}

impl Default for RealService {
    fn default() -> Self {
        Self::new()
    }
}

impl RealService {
    pub fn new() -> Self {
        Self::with(platform::user_dir(), TestOptions { real_play_caches: true, real_present_capture: true, ..TestOptions::default() })
    }

    /// The environment the profile's play-cache places are read with: the tool's own, or the
    /// tests' (None everywhere when neither is set: no play cache is ever found).
    pub(crate) fn play_getenv(&self) -> impl Fn(&str) -> Option<String> + '_ {
        move |k: &str| {
            if self.opts.real_play_caches {
                std::env::var(k).ok().filter(|v| !v.is_empty())
            } else {
                self.opts.play_env.as_ref().and_then(|m| m.get(k).cloned())
            }
        }
    }

    /// The play cache a Bench cache in `state` would be seeded from (or why none).
    pub(crate) fn play_offer(&self, profile: &layers::Profile, layer_exe: &Path, cache_dir: &Path, croot: &Path, state: &str)
        -> Result<crate::prewarmrun::PlayOffer, String> {
        let getenv = self.play_getenv();
        crate::prewarmrun::play_offer(&self.tool_config(), profile, layer_exe, cache_dir, croot, state, &getenv)
    }

    /// 1.0.17: what a "Warm shaders and run" would copy into a cache that is not warm from another
    /// GTAVI-Bench cache of the profile (the run's own seed choice, `prewarmrun::plan`), read only;
    /// None for a warm cache, one the play cache would be copied into first, or no seed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn seed_preview(&self, profile: &layers::Profile, layer_exe: &Path, game_exe: &Path, settings: &Value, croot: &Path,
                               cache_dir: &Path, home: &Path) -> Option<crate::prewarmrun::SeedPreview> {
        let state = self.cache_state(profile, Some(layer_exe), settings, cache_dir, home, Some(game_exe), None);
        let word = state["state"].as_str().unwrap_or("unknown").to_string();
        if word == "warm" || self.play_offer(profile, layer_exe, cache_dir, croot, &word).is_ok() {
            return None;
        }
        let plan = crate::prewarmrun::plan(&self.tool_config(), &self.home, profile, layer_exe, game_exe, croot, cache_dir, &word, false)?;
        plan.seed_preview(cache_dir)
    }

    pub fn with(home: PathBuf, opts: TestOptions) -> Self {
        let src = match &opts.definitions {
            Some(d) => Source::dir(d.clone()),
            None => Source::embedded(),
        };
        Self { src, home, opts, current: Arc::new(Mutex::new(None)), seed_cancel: Arc::new(AtomicBool::new(false)) }
    }

    pub fn config_path(&self) -> PathBuf {
        self.home.join("app-config.json")
    }

    /// The tool configuration (`config.toml` beside the remembered choices; Python sections).
    pub fn tool_config(&self) -> Value {
        let mut cfg = json!({
            "game": {"exe_name": GAME_EXE, "exe_sha256": ""},
            "cache": {"root": ""}, "saves": {"root": ""}, "camera": {"map": ""},
            "video": {"enabled": false, "fps": 10, "max_width": 1280, "cost_high_core_share": 0.25},
            "run": {},
            "collectors": {"host_state": true, "process_memory": true, "gpu_process_memory": true, "layer_frame_log": true,
                           "nvidia_smi": true, "nvidia_smi_path": "", "presentmon": true, "presentmon_path": "",
                           "gpu_engine": true, "present_etw": "auto",
                           "pretest_seconds": 12, "sample_interval_s": 1.0},
            "update": {"repo": "", "channel": "stable"},
        });
        if !self.opts.real_present_capture {
            // tests: no real ETW session unless the test's config.toml asks (see TestOptions)
            cfg["collectors"]["present_etw"] = json!(false);
        }
        let p = self.home.join("config.toml");
        if let Ok(text) = std::fs::read_to_string(&p) {
            // Notepad and PowerShell 5 write a UTF-8 BOM: never let it make the file silently ignored
            let parsed = defs::parse_toml(strip_bom(&text));
            if let Err(e) = &parsed {
                let msg = format!("config.toml could not be read, its settings are NOT in effect: {e}");
                eprintln!("GTAVI-Bench: {msg}");
                cfg["config_error"] = json!(msg);
            }
            if let Ok(mut user) = parsed {
                for k in drop_retired_keys(&mut user) {
                    eprintln!("GTAVI-Bench: config.toml: [run] {k} no longer exists and is ignored");
                }
                for (sec, vals) in user.as_object().into_iter().flatten() {
                    match (cfg.get_mut(sec), vals) {
                        (Some(Value::Object(base)), Value::Object(over)) => {
                            for (k, v) in over {
                                base.insert(k.clone(), v.clone());
                            }
                        }
                        _ => {
                            cfg[sec] = vals.clone();
                        }
                    }
                }
            }
        }
        cfg
    }

    pub fn scenario_id(&self) -> String {
        self.opts.scenario.clone().unwrap_or_else(|| SCENARIO.into())
    }

    pub fn default_output(&self) -> PathBuf {
        platform::documents_dir().join("GTAVI-Bench")
    }

    /// The custom presets (`<home>\presets\<name>.toml`).
    pub fn custom_store(&self) -> presets::CustomStore {
        presets::CustomStore::new(self.home.join("presets"))
    }

    /// The facts the PortWatch preset depends on: the main graphics card's maker and the primary
    /// display's mode (read from Windows unless a test supplies them).
    /// The graphics card maker is the test override's when one is set (see [`Self::vendor_facts`]).
    pub(crate) fn portwatch_facts(&self) -> (Option<portwatch::Vendor>, (Option<u32>, Option<u32>)) {
        let (_, desktop) = self.machine_facts();
        (self.vendor_facts().used, desktop)
    }

    /// The main graphics card's maker and the primary display's mode as the machine reports them.
    fn machine_facts(&self) -> (Option<portwatch::Vendor>, (Option<u32>, Option<u32>)) {
        if let Some(h) = &self.opts.portwatch_host {
            return (portwatch::primary_vendor(h.gpus.iter().map(|(m, v)| (m.as_str(), *v))), h.desktop);
        }
        let gpus = bench_win::sysinfo::gpus();
        let d = bench_win::sysinfo::display();
        (portwatch::primary_vendor(gpus.iter().map(|g| (g.model.as_str(), g.vram_mib))), (d.width, d.height))
    }

    /// The graphics card maker runs use: the machine's, unless a hidden test override is set (the
    /// AMD and Intel paths checked on an NVIDIA box). The override is, first found: the test option,
    /// `--gpu-vendor` (the GTAVI_BENCH_GPU_VENDOR process variable it sets), `[dev] gpu_vendor` in
    /// config.toml. A run made with it is flagged GPU_VENDOR_OVERRIDDEN (invalid).
    pub(crate) fn vendor_facts(&self) -> portwatch::VendorFacts {
        let (detected, _) = self.machine_facts();
        let cfg = self.tool_config();
        let ov: Option<(String, &str)> = self.opts.gpu_vendor.clone().map(|v| (v, "the test option gpu_vendor"))
            .or_else(|| std::env::var(portwatch::VENDOR_OVERRIDE_ENV).ok().filter(|v| !v.trim().is_empty()).map(|v| (v, "--gpu-vendor")))
            .or_else(|| cfg["dev"]["gpu_vendor"].as_str().filter(|v| !v.trim().is_empty()).map(|v| (v.to_string(), "[dev] gpu_vendor in config.toml")));
        portwatch::VendorFacts::new(detected, ov.as_ref().map(|(v, f)| (v.as_str(), *f)))
    }

    /// The `[vendor.<key>]` table a preset's settings take on this machine (only presets that have
    /// vendor tables read the graphics card).
    pub(crate) fn vendor_key(&self, p: &defs::Loaded) -> Option<&'static str> {
        p.data.get("vendor").is_some().then(|| self.portwatch_facts().0.map(|v| v.key())).flatten()
    }

    /// The preset's settings in force on this machine (no overrides: presets are not changed per run).
    pub(crate) fn resolve(&self, p: &defs::Loaded) -> layers::Resolved {
        layers::resolve_for(p, &IndexMap::new(), self.vendor_key(p))
    }

    /// The PortWatch checks, before a run: Ok(the settings the run applies: the exact PortWatch
    /// row, or the closest settings this port supports with every difference listed) or Err(why
    /// the run must not start). Closest PortWatch (owner, 2026-12-04): a port that can't apply a
    /// value exactly runs the closest one with a warning; refused are only an unknown card, a port
    /// made for other cards and a port that can't apply even the closest settings.
    #[cfg(test)]
    pub(crate) fn portwatch_gate(&self, profile: &layers::Profile, resolved: &layers::Resolved) -> Result<portwatch::Plan, String> {
        self.portwatch_gate_for(profile, resolved, None)
    }

    /// [`Self::portwatch_gate`] for this port executable: a runtime the settings need that this
    /// build does not have (DLSS's files, looked for as the run looks for them: the port's switch
    /// in Bench's environment, then beside the exe) is planned around before the launch, never
    /// found missing only after it (mandy run 2026-12-04, DLSS_UNAVAILABLE on an "exact" run).
    pub(crate) fn portwatch_gate_for(&self, profile: &layers::Profile, resolved: &layers::Resolved, layer_exe: Option<&Path>) -> Result<portwatch::Plan, String> {
        let facts = self.vendor_facts();
        if let Some(e) = &facts.override_error {
            return Err(format!("The graphics card maker override is not valid: {e}."));
        }
        let (_, desktop) = self.machine_facts();
        let Some(vendor) = facts.used else { return Err(portwatch::vendor_unknown_message()) };
        let rt = layer_exe.and_then(|exe| layers::find_runtime(profile, &resolved.settings, &exe.to_string_lossy(),
            &|k| std::env::var(k).ok().filter(|v| !v.is_empty()), &|p| p.is_file()));
        portwatch::plan_with(profile, &resolved.settings, vendor, desktop, &portwatch::PlanFacts::from_lookup(rt.as_ref()))
    }

    pub(crate) fn load_preset(&self, id: &str) -> ServiceResult<defs::Loaded> {
        presets::load_any(id, &self.src, Some(&self.custom_store()))
            .map_err(|e| err("unknown-preset", format!("The preset \"{id}\" can't be used: {e}.")))
    }

    /// Presets are not changed per run: refuse per-setting changes, with the way to get them.
    pub(crate) fn refuse_overrides(&self, preset: &defs::Loaded, overrides: &Overrides) -> ServiceResult<()> {
        if overrides.is_empty() {
            return Ok(());
        }
        let keys = overrides.keys().cloned().collect::<Vec<_>>().join(", ");
        Err(err("preset-locked", if presets::is_base(preset) {
            format!("The base preset \"{}\" is locked: its settings ({keys}) can't be changed. Create a custom preset from it \
                     (Settings > Presets > Create custom preset, or `GTAVI-Bench preset create <name> --from {}`) and change that.",
                    preset.id, preset.id)
        } else {
            format!("Settings are not changed per run ({keys}). Change the custom preset itself \
                     (Settings > Presets, or `GTAVI-Bench preset edit {} --set KEY=VALUE`).", preset.id)
        }))
    }

    fn kind_of(&self, p: &defs::Loaded) -> &'static str {
        if presets::is_base(p) {
            "base"
        } else if p.data.get("based_on").is_some() && self.custom_store().find(&p.id).is_some() {
            "custom"
        } else {
            "local"
        }
    }

    fn based_on(p: &defs::Loaded) -> Option<BasedOn> {
        let b = p.data.get("based_on")?;
        Some(BasedOn { name: b.get("name").map(vstr).unwrap_or_default(), version: b.get("version").map(vstr).unwrap_or_default(),
                       settings_hash: b.get("settings_hash").map(vstr).unwrap_or_default() })
    }

    fn preset_info(&self, p: &defs::Loaded, default: &str) -> PresetInfo {
        let kind = self.kind_of(p);
        PresetInfo {
            id: p.id.clone(),
            version: p.version.clone(),
            title: p.data.get("title").map(vstr).unwrap_or_else(|| p.id.clone()),
            description: p.data.get("description").map(vstr).unwrap_or_default(),
            default: p.id == default,
            kind: kind.into(),
            locked: kind == "base",
            settings_hash: presets::settings_hash(&layers::from_preset_for(&p.data, self.vendor_key(p))),
            based_on: Self::based_on(p),
        }
    }

    /// The default preset (the launcher's first choice, the CLI's when none is given or
    /// remembered): [`DEFAULT_PRESET`]. Not the scenario's `preset` field: the scenario file's
    /// sha-256 is in every report, so editing it would make new runs look like another scenario;
    /// that field stays the preset `report-from-run` falls back to for an old run folder.
    fn default_preset(&self) -> String {
        DEFAULT_PRESET.into()
    }

    /// Before Run, for the launcher: the PortWatch checks of [`Self::portwatch_gate`] for this
    /// preset on this port. None: not the PortWatch preset. Some(Err): why the run would be refused
    /// (without "The run was not started."); Some(Ok(plan)): the settings it would apply (exact, or
    /// the closest with the warning).
    #[cfg(test)]
    pub(crate) fn portwatch_check(&self, preset: &defs::Loaded, profile: &layers::Profile, resolved: &layers::Resolved) -> Option<Result<portwatch::Plan, String>> {
        self.portwatch_check_for(preset, profile, resolved, None)
    }

    /// [`Self::portwatch_check`] for this port executable (see [`Self::portwatch_gate_for`]).
    pub(crate) fn portwatch_check_for(&self, preset: &defs::Loaded, profile: &layers::Profile, resolved: &layers::Resolved, layer_exe: Option<&Path>)
        -> Option<Result<portwatch::Plan, String>> {
        if !portwatch::is_portwatch(preset) {
            return None;
        }
        Some(self.portwatch_gate_for(profile, resolved, layer_exe).map_err(|why| why.replace(" The run was not started.", "")))
    }

    /// The settings a run of `preset` on this port effectively applies, after every substitution
    /// the run makes: the PortWatch row or the closest settings the port supports (ReVIctory: FSR
    /// Quality for DLSS Quality), then the settings the port cannot apply left out
    /// (`layers::drop_unsupported`). One computation for the run ([`crate::runner::plan_run`],
    /// whose settings the cache stamp records after the run) and for everything that judges or
    /// stamps the shader cache before it (the plan, the launcher's cache check, the play-cache
    /// copy): both sides of the cache verdict are then the same settings (1.0.21 run on ReVIctory:
    /// the plan compared the stamp's FSR with the preset's DLSS and called a warm cache stale).
    pub(crate) fn run_settings(&self, preset: &defs::Loaded, profile: &layers::Profile, layer_exe: Option<&Path>) -> RunSettings {
        let mut resolved = self.resolve(preset);
        let mut pw_unmatched = None;
        let pw_plan = if portwatch::is_portwatch(preset) {
            Some(match self.portwatch_gate_for(profile, &resolved, layer_exe) {
                Ok(plan) => plan,
                Err(why) => {
                    let plan = portwatch::unmatched_plan(&resolved.settings, &why);
                    pw_unmatched = Some(plan.mismatches[0].why.clone());
                    plan
                }
            })
        } else {
            None
        };
        if let Some(p) = &pw_plan {
            resolved.settings = p.settings.clone();
        }
        let (kept, mut skipped) = layers::drop_unsupported(profile, &resolved.settings);
        let mut skipped_keys = vec![];
        if !skipped.is_empty() {
            // dropped, or set to the value the port imposes (Series S: its 1920x1080)
            skipped_keys = resolved.settings.iter().filter(|(k, v)| kept.get(*k) != Some(*v)).map(|(k, _)| k.clone()).collect();
            resolved.settings = kept;
        }
        // 1.0.23: a setting that needs a runtime this port build does not have (DLSS without its
        // files: mandy, 2026-12-06, still got LEONIDA_DLSS_QUALITY=quality) is not passed; the
        // PortWatch plan already leaves it out (its closest settings), other presets here
        if pw_plan.is_none() {
            if let Some(exe) = layer_exe {
                let rt = layers::find_runtime(profile, &resolved.settings, &exe.to_string_lossy(),
                    &|k| std::env::var(k).ok().filter(|v| !v.is_empty()), &|p| p.is_file());
                let (drop, why) = runtime_less(profile, &resolved.settings, rt.as_ref());
                for k in drop {
                    resolved.settings.shift_remove(&k);
                    skipped_keys.push(k);
                }
                skipped.extend(why);
            }
        }
        RunSettings { resolved, pw_plan, pw_unmatched, skipped, skipped_keys }
    }

    /// Before Run: why a run with this preset on this port would be refused, or None (tests;
    /// effective_settings reads portwatch_check for the refusal and the closest plan together).
    #[cfg(test)]
    pub(crate) fn portwatch_blocker(&self, preset: &defs::Loaded, profile: &layers::Profile, resolved: &layers::Resolved) -> Option<String> {
        self.portwatch_check(preset, profile, resolved)?.err()
    }

    pub(crate) fn check_overrides(&self, overrides: &Overrides) -> ServiceResult<IndexMap<String, Value>> {
        let items: Vec<String> = overrides.iter().map(|(k, v)| format!("{k}={v}")).collect();
        layers::parse_overrides(&items).map_err(|e| err("bad-setting", e))
    }

    /// Detection of a port path: bench-core's verdict and support indicator.
    pub(crate) fn detection(&self, path: &Path) -> ServiceResult<(detect::Detection, detect::Support, detect::Clues)> {
        // remembered for a while (the port check, the preset's settings and the shader cache ask in a row)
        let (det, clues) = crate::clues::detect_cached(path, &self.src).map_err(|e| err("io", format!("detection failed: {e}")))?;
        let folder = if path.is_file() { path.parent().map(Path::to_path_buf).unwrap_or_default() } else { path.to_path_buf() };
        let sup = detect::support(&det, &host(), &folder.to_string_lossy().replace('\\', "/"), None);
        Ok((det, sup, clues))
    }

    /// The port executable: the picked file, or the detected one under the picked folder.
    pub(crate) fn layer_exe(path: &Path, det: &detect::Detection) -> Option<PathBuf> {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
        det.exe.as_ref().map(|e| path.join(e)).filter(|p| p.is_file())
    }

    pub(crate) fn find_game_exe(&self, game: &Path) -> Option<PathBuf> {
        let name = self.tool_config()["game"]["exe_name"].as_str().unwrap_or(GAME_EXE).to_string();
        if game.is_file() {
            return Some(game.to_path_buf());
        }
        let p = game.join(&name);
        p.is_file().then_some(p)
    }

    pub(crate) fn out_root(&self, output_dir: &str) -> (PathBuf, String) {
        if output_dir.trim().is_empty() {
            (self.default_output(), "benchmark-output".into())
        } else {
            let p = PathBuf::from(output_dir);
            let label = if p == self.default_output() { "benchmark-output" } else { "custom" };
            (p, label.into())
        }
    }

    pub(crate) fn cache_root(&self, out_root: &Path) -> PathBuf {
        match self.tool_config()["cache"]["root"].as_str().filter(|s| !s.is_empty()) {
            Some(r) => PathBuf::from(r),
            None => out_root.join("cache"),
        }
    }

    /// The shader-cache verdict for a port build, settings and cache folder (bench-core classify).
    /// Why the scenario's path cannot pin the camera with this profile and config (no camera_pin
    /// capability, no camera map, an unusable map), or None. The runner refuses such a run before
    /// the launch (runner::plan_run, CAMERA_NOT_PINNED); plan and detect say so first.
    /// `game_exe`: the game the run would use (picks the bundled map for its build); None when no
    /// game folder is known yet (any bundled map: the build is checked when the game is known).
    pub(crate) fn camera_problem(&self, prof: &layers::Profile, cfg: &Value, game_exe: Option<&Path>) -> ServiceResult<Option<String>> {
        let sc = defs::load_scenario(&self.scenario_id(), &self.src).map_err(|e| err("io", e.to_string()))?;
        let path = defs::load_path(sc.data["path"].as_str().unwrap_or("standard"), &self.src).map_err(|e| err("io", e.to_string()))?;
        if !path.data["requires"].as_array().map(|a| a.iter().any(|v| v == "camera_pin")).unwrap_or(false) {
            return Ok(None);
        }
        if !prof.has("camera_pin") {
            return Ok(Some(format!("the {} profile cannot pin the camera, and this path needs a pinned camera", prof.id)));
        }
        let map = match self.camera_map_for(cfg, game_exe) {
            Ok(m) => m,
            Err(why) => return Ok(Some(why)),
        };
        Ok(match bench_win::camera::CameraMap::load(&map) {
            Err(e) => Some(format!("camera map {} unusable: {e}", map.display())),
            Ok(m) => bench_win::camera::site_probes(&m).err().map(|e| format!("camera map cannot locate the title image: {e}")),
        })
    }

    /// The camera map a run uses: `[camera] map` in config.toml when set (it always wins), else
    /// the map shipped with the tool for the game exe's build (matched by the exe's SHA-256),
    /// written to `<home>\maps\`. Err: why there is none, in words. With no game exe known yet,
    /// the newest bundled map (the build is checked again when the game folder is known; the
    /// runner always passes the game). Detection, the launch plan and the runner all use this.
    pub(crate) fn camera_map_for(&self, cfg: &Value, game_exe: Option<&Path>) -> Result<PathBuf, String> {
        if let Some(p) = cfg["camera"]["map"].as_str().filter(|s| !s.trim().is_empty()) {
            return Ok(PathBuf::from(p.trim()));
        }
        let bundled = match game_exe {
            Some(exe) => {
                let sha = crate::maps::game_exe_sha256(exe).ok_or_else(|| format!("the game executable {} could not be read", exe.display()))?;
                crate::maps::for_game_sha256(&sha).ok_or_else(|| crate::maps::no_map_message(&sha))?
            }
            None => crate::maps::newest().ok_or_else(|| "no camera map is set ([camera] map in config.toml) and none is shipped with the tool".to_string())?,
        };
        crate::maps::materialize(bundled, &self.home.join("maps")).map_err(|e| format!("the bundled camera map could not be written: {e}"))
    }

    /// The game exe the launcher or config.toml points at, if any (the launcher's own choice first).
    pub(crate) fn known_game_exe(&self, cfg: &Value) -> Option<PathBuf> {
        let saved = self.load_config().ok().map(|c| c.game_path).filter(|g| !g.trim().is_empty());
        let from_cfg = cfg["game"]["path"].as_str().filter(|g| !g.trim().is_empty()).map(String::from);
        saved.or(from_cfg).and_then(|g| self.find_game_exe(Path::new(g.trim())))
    }

    /// `shot_set`: the run's shot set (the short run), None for every shot: a cache warmed by a short
    /// run's warm-up is warm for a short run only (bench_core::shadercache::for_shot_set).
    pub(crate) fn cache_state(&self, profile: &layers::Profile, layer_exe: Option<&Path>, settings: &Value, cache_dir: &Path, home: &Path,
                              game_exe: Option<&Path>, shot_set: Option<&str>) -> Value {
        cache_state_for(profile, layer_exe, settings, cache_dir, home, game_exe, &cache_label(cache_dir), shot_set)
    }

    /// The shader-cache and home folders of a port build under the cache root (docs/DESIGN.md,
    /// "Cache and home per port"): one pair per port build, never shared between two ports, so two
    /// forks never mix (or delete, as HITMAN-V7's own launcher does) one another's pipelines and
    /// marks. `out_root` holds the runs that tell whose the folders made before this are.
    /// A port build's cache and home, read only (plans, the launcher's checks): nothing is written.
    pub(crate) fn port_dirs(&self, croot: &Path, out_root: &Path, profile: &layers::Profile, layer_exe: Option<&Path>) -> crate::portdirs::PortDirs {
        crate::portdirs::resolve(croot, out_root, &self.scenario_id(), profile, layer_exe, false)
    }

    /// The same for a run's start, which records the decision in the folder map.
    pub(crate) fn port_dirs_for_run(&self, croot: &Path, out_root: &Path, profile: &layers::Profile, layer_exe: Option<&Path>) -> crate::portdirs::PortDirs {
        crate::portdirs::resolve(croot, out_root, &self.scenario_id(), profile, layer_exe, true)
    }
}

/// The cache folder as the evidence names it: `<cache>/<its folder name>` (never a full path).
pub(crate) fn cache_label(cache_dir: &Path) -> String {
    format!("<cache>/{}", cache_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
}

/// run.json's `layer.version`: the commit of the port executable, by its SHA-256 in the profile's
/// `[[known_build]]` table or a build-manifest folder (`[layer] build_manifests`, `<dir>/*/MANIFEST.md`,
/// read only when the profile table does not know the hash), else the source tree's HEAD when the
/// exe was built after HEAD last moved, else unknown with the reason.
pub(crate) fn layer_version(cfg: &Value, profile: &layers::Profile, detection: &Value, exe_sha256: &str) -> Value {
    use bench_core::builds;
    let mut known = builds::profile_builds(&profile.id, &profile.data);
    let sha = exe_sha256.to_lowercase();
    let dir = cfg.pointer("/layer/build_manifests").and_then(|v| v.as_str()).unwrap_or("");
    if !sha.is_empty() && !dir.is_empty() && !known.iter().any(|b| b.sha256 == sha) {
        known.extend(manifest_folder_builds(Path::new(dir)));
    }
    builds::layer_version(detection.get("version").unwrap_or(&Value::Null), &sha, &known)
}

/// The builds recorded by `<dir>/*/MANIFEST.md` (one level; files over 1 MiB skipped).
pub(crate) fn manifest_folder_builds(dir: &Path) -> Vec<bench_core::builds::KnownBuild> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    let mut subs: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
    subs.sort();
    for s in subs {
        let m = s.join("MANIFEST.md");
        if m.metadata().map(|md| md.is_file() && md.len() < (1 << 20)).unwrap_or(false) {
            if let Ok(t) = std::fs::read_to_string(&m) {
                out.extend(bench_core::builds::manifest_builds(&t, &m.to_string_lossy()));
            }
        }
    }
    out
}

/// bench-win's cache listing, stamp and warm-up mark into bench-core's `classify`, then the
/// translator rule (docs/DESIGN.md, "Shader pre-warm"): a VIctory-family cache made by another
/// layer executable with the same shader translator stays warm.
pub(crate) fn cache_state_for(profile: &layers::Profile, layer_exe: Option<&Path>, settings: &Value, cache_dir: &Path, home: &Path,
                              game_exe: Option<&Path>, label: &str, shot_set: Option<&str>) -> Value {
    let st = classify_cache(profile, layer_exe, settings, cache_dir, home, game_exe, label);
    let stamp = bench_win::shadercache::read_stamp(cache_dir);
    if profile.data.pointer("/shader_cache/kind").and_then(|v| v.as_str()) != Some("victory-pipelines") {
        return shadercache::for_shot_set(st, stamp.as_ref(), shot_set);
    }
    let tokens = layer_exe.and_then(bench_win::shadercache::exe_hex64_tokens);
    let tr = crate::prewarmrun::translator_of(profile, tokens.as_deref(), bench_win::shadercache::translator_txt(cache_dir).as_deref(), stamp.as_ref());
    shadercache::for_shot_set(bench_core::prewarm::apply_translator_rule(&st, tr), stamp.as_ref(), shot_set)
}

/// The settings to leave out because the runtime they need is missing for this port build
/// (`[launch.runtime]` not found and wanted by them): the keys its `wanted_when` names, the upscaler's
/// mode with the upscaler, and the reason in words (one line, ending with the runtime's flag).
pub(crate) fn runtime_less(profile: &layers::Profile, settings: &IndexMap<String, Value>, rt: Option<&layers::RuntimeLookup>) -> (Vec<String>, Option<String>) {
    let Some(rt) = rt.filter(|r| r.dir.is_none() && r.wanted) else { return (vec![], None) };
    let mut keys: Vec<String> = profile.data.pointer("/launch/runtime/wanted_when").and_then(Value::as_array).into_iter().flatten()
        .filter_map(Value::as_object).flat_map(|o| o.keys().cloned()).filter(|k| settings.contains_key(k)).collect();
    if keys.iter().any(|k| k == "upscaler") && settings.contains_key("upscaler_mode") {
        keys.push("upscaler_mode".into());
    }
    keys.sort();
    keys.dedup();
    if keys.is_empty() {
        return (vec![], None);
    }
    let why = format!("{} ({} is unavailable for this port build: {}; the port runs without it, {})", keys.join(" and "),
        portwatch::runtime_name(&rt.flag), rt.reason.clone().unwrap_or_else(|| "its files were not found".into()), rt.flag);
    (keys, Some(why))
}

/// [`RealService::run_settings`]: what a run applies on this port, and what was substituted.
#[derive(Clone, Debug)]
pub(crate) struct RunSettings {
    /// the preset's settings after the substitutions below (the run's `ctx.settings`)
    pub resolved: layers::Resolved,
    /// the PortWatch plan (exact, closest, or the preset's own settings when nothing matched);
    /// None: not the PortWatch preset
    pub pw_plan: Option<portwatch::Plan>,
    /// why no PortWatch setting matched (the plan above is then the preset's own settings)
    pub pw_unmatched: Option<String>,
    /// the settings this port cannot apply, in words (`layers::drop_unsupported`)
    pub skipped: Vec<String>,
    /// their keys (left out, or set to the value the port imposes)
    pub skipped_keys: Vec<String>,
}

/// The settings a cache is judged against: none for a build whose settings are compiled in
/// (`[upscaling] fixed_by_build`, Arbor-mix's locked releases). Its pipelines follow the build, not
/// the preset it never takes: a finished warm-up stays warm whatever preset the next run picks
/// (1.0.16; before, another preset called it stale and Run was refused). Every other port is judged
/// against the settings the run effectively applies ([`RealService::run_settings`]), never the
/// preset's when the port substitutes one.
pub(crate) fn cache_settings<'a>(profile: &layers::Profile, settings: &'a Value) -> Option<&'a Value> {
    (!portwatch::fixed_by_build(profile)).then_some(settings)
}

fn classify_cache(profile: &layers::Profile, layer_exe: Option<&Path>, settings: &Value, cache_dir: &Path, home: &Path, game_exe: Option<&Path>,
                  label: &str) -> Value {
    let (mut st, stamp, sha) = classify_cache_inner(profile, layer_exe, settings, cache_dir, home, game_exe, label);
    // what made it stale, by name (the launcher's notice says it instead of a generic sentence)
    let what = shadercache::mismatch_detail(&st, stamp.as_ref(), cache_settings(profile, settings), sha.as_deref());
    if !what.is_empty() {
        st["evidence"]["mismatch"] = json!(what);
    }
    st
}

fn classify_cache_inner(profile: &layers::Profile, layer_exe: Option<&Path>, settings: &Value, cache_dir: &Path, home: &Path,
                        game_exe: Option<&Path>, label: &str) -> (Value, Option<Value>, Option<String>) {
    let spec = profile.data.get("shader_cache").cloned().unwrap_or(json!({}));
    let step = crate::activity::doing(match layer_exe {
        Some(e) => format!("hashing {}", e.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        None => "reading the shader cache".to_string(),
    });
    let layer_sha = layer_exe.and_then(bench_win::clues::sha256_file_cached);
    let mut listing = shadercache::CacheListing { configured: true, exists: cache_dir.is_dir(), ..Default::default() };
    if listing.exists {
        step.now(format!("listing the shader cache in {}", cache_dir.display()));
        list_dir(cache_dir, cache_dir, &mut listing.entries);
        let stamp_file = cache_dir.join(shadercache::STAMP);
        if stamp_file.is_file() {
            match bench_win::shadercache::read_stamp(cache_dir) {
                Some(s) => listing.stamp = Some(s),
                None => listing.stamp_unreadable = true,
            }
        }
    }
    // a profile entry set to "" (a variant turning its family's marks off) names no folder
    let spec_str = |k: &str| spec.get(k).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty());
    let mut vals = IndexMap::new();
    vals.insert("home".to_string(), home.to_string_lossy().into_owned());
    let mut found_in_user_home = false;
    if let (Some(marks), Some(exe)) = (spec_str("warm_marks"), layer_exe) {
        let dir = PathBuf::from(layers::expand(marks, &vals));
        let n = std::fs::read_dir(&dir).map(|r| r.filter_map(|e| e.ok()).filter(|e| e.path().is_file()).count() as u64).unwrap_or(0);
        step.now("checking the warm-up marks");
        let mut mark = bench_win::shadercache::victory_mark(&dir, exe);
        // the harness home's earlier mark folder (`old_warm_marks`: before the port's home moved
        // into the private LOCALAPPDATA), read only: a preload finished there still counts
        if mark == "mismatch" {
            if let Some(old) = spec_str("old_warm_marks") {
                if bench_win::shadercache::victory_mark(&PathBuf::from(layers::expand(old, &vals)), exe) == "match" {
                    mark = "match";
                }
            }
        }
        // a fresh tool-owned home has no marks: a preload finished in the user's own layer home
        // counts too (read only)
        if mark == "mismatch" {
            if let Some(user) = spec_str("user_warm_marks") {
                let mut uvals = vals.clone();
                uvals.insert("localappdata".to_string(), std::env::var("LOCALAPPDATA").unwrap_or_default());
                if !user.contains("{localappdata}") || !uvals["localappdata"].is_empty() {
                    let udir = PathBuf::from(layers::expand(user, &uvals));
                    if bench_win::shadercache::victory_mark(&udir, exe) == "match" {
                        mark = "match";
                        found_in_user_home = true;
                    }
                }
            }
        }
        listing.warm_marks = Some((n, mark.to_string()));
    }
    // the port's own preload mark (Arbor-mix's locked builds, `preload_mark_key = "exe-title-book"`):
    // keyed by the exe, the title's folder and this cache's pipeline book, so it needs the title
    if let (Some(marks), Some(exe), Some("exe-title-book")) = (spec_str("preload_marks"), layer_exe, spec_str("preload_mark_key")) {
        step.now("checking the port's preload mark");
        listing.preload_mark = Some(match game_exe {
            Some(g) => bench_win::shadercache::arbor_preload_mark(&PathBuf::from(layers::expand(marks, &vals)), exe, g, cache_dir),
            None => shadercache::PreloadMark { state: "unknown".into(), ..Default::default() },
        });
    }
    let mut st = shadercache::classify(&listing, &spec, cache_settings(profile, settings), layer_sha.as_deref(), label);
    if found_in_user_home {
        if let Some(a) = st.pointer_mut("/evidence/notes").and_then(|v| v.as_array_mut()) {
            a.push(json!("warm mark found in the user's own layer home"));
        }
    }
    (st, listing.stamp, layer_sha)
}

fn list_dir(root: &Path, dir: &Path, out: &mut Vec<shadercache::CacheEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    items.sort_by_key(|e| e.path());
    for e in items {
        let p = e.path();
        let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let md = e.metadata().ok();
        let is_dir = md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        out.push(shadercache::CacheEntry { path: rel, dir: is_dir, bytes: if is_dir { 0 } else { md.map(|m| m.len()).unwrap_or(0) } });
        if is_dir {
            list_dir(root, &p, out);
        }
    }
}

/// Host facts for the support indicator (platform, GPU vendors), read once.
pub(crate) fn host() -> detect::Host {
    static H: OnceLock<detect::Host> = OnceLock::new();
    H.get_or_init(|| {
        let mut vendors: Vec<String> = bench_win::sysinfo::gpus().iter().filter_map(|g| {
            let n = g.model.to_lowercase();
            ["nvidia", "amd", "intel"].iter().find(|v| n.contains(*v) || (**v == "amd" && n.contains("radeon"))).map(|v| v.to_string())
        }).collect();
        vendors.sort();
        vendors.dedup();
        // whether the tool may capture present events (a token check only: nothing is started)
        detect::Host { platform: "windows".into(), gpu_vendors: vendors, present_capture: bench_win::etw::rights().is_ok() }
    }).clone()
}

/// How this Windows's present-event manifests differ from the layouts Bench decodes (empty: they
/// match). Read once per process through TDH (bench_win::etw::check_layouts): read only, no
/// trace session, no rights needed. Present capture refuses to start on a mismatch.
pub(crate) fn present_layout_problems() -> Vec<String> {
    static P: OnceLock<Vec<String>> = OnceLock::new();
    P.get_or_init(bench_win::etw::check_layouts).clone()
}

const LABELS: [(&str, &str); 9] = [
    ("console_profile", "Console profile"), ("output_resolution", "Output resolution"), ("upscaler", "Upscaler"),
    ("upscaler_mode", "Upscaler mode"), ("framegen", "Framegen"), ("framegen_type", "Framegen type"),
    ("ray_tracing", "Ray tracing"), ("frame_cap_fps", "Frame cap (fps)"), ("window_mode", "Window mode"),
];

fn label(key: &str) -> String {
    LABELS.iter().find(|l| l.0 == key).map(|l| l.1.to_string()).unwrap_or_else(|| key.to_string())
}

fn pretty(key: &str, v: &str) -> String {
    match (key, v) {
        ("console_profile", "series-x") => "Series X".into(),
        ("console_profile", "series-s") => "Series S".into(),
        ("upscaler", "dlss") => "DLSS".into(),
        ("upscaler", "fsr") => "FSR".into(),
        ("upscaler", "xess") => "XeSS".into(),
        ("upscaler", "title") => "the game's upscaler".into(),
        ("upscaler", "none") => "no upscaler".into(),
        ("framegen", "off") => "no framegen".into(),
        ("framegen", x) => format!("framegen {x}"),
        ("frame_cap_fps", "0") => "uncapped".into(),
        ("frame_cap_fps", x) => format!("capped at {x} fps"),
        ("ray_tracing", "off") => "no ray tracing".into(),
        ("ray_tracing", x) => format!("{x} ray tracing"),
        (_, x) => x.into(),
    }
}

pub(crate) fn vstr(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn cap_state(v: Option<&Value>) -> CapabilityState {
    match v {
        Some(Value::String(s)) if s.is_empty() => CapabilityState::Missing,
        Some(Value::Null) | None | Some(Value::Bool(false)) => CapabilityState::Missing,
        Some(Value::String(s)) if s.starts_with("external") => CapabilityState::Degraded,
        _ => CapabilityState::Works,
    }
}

/// The "Run with elevated privileges" button's line, when [`crate::elevate::offer`] says so.
fn elevate_offer(p: &layers::Profile, level: SupportLevel) -> Option<String> {
    let has_log = p.cap("frame_log").map(|v| !vstr(v).is_empty()).unwrap_or(false);
    crate::elevate::offer(host().present_capture, has_log, level != SupportLevel::Unsupported).map(str::to_string)
}

/// The "Frame log" row of a port without a per-frame log: Bench measures every frame from the
/// game's present events when this account may capture them; else the port's 5 s averages.
fn frame_log_row(mut fl: Capability, has_summary: bool, present_capture: bool) -> Capability {
    if fl.state != CapabilityState::Missing {
        return fl;
    }
    if present_capture {
        fl.state = CapabilityState::Works;
        fl.note = "the port logs no frames: Bench measures every frame from the game's present events".into();
    } else {
        fl.state = if has_summary { CapabilityState::Degraded } else { CapabilityState::Missing };
        fl.note = format!("{} (frame times will be the port's 5 s averages)", bench_core::presents::NO_CAPTURE_RIGHTS);
    }
    fl
}

fn capabilities(p: &layers::Profile) -> Vec<Capability> {
    let caps = p.capabilities();
    let row = |name: &str, key: &str, missing: &str| {
        let v = caps.get(key);
        let state = cap_state(v);
        let note = match state {
            CapabilityState::Missing => missing.to_string(),
            _ => v.map(vstr).unwrap_or_default(),
        };
        Capability { name: name.into(), state, note }
    };
    let applied = caps.get("settings").and_then(|s| s.as_array()).map(|a| a.len()).unwrap_or(0);
    let mut out = vec![if p.launchable() && applied == 0 && portwatch::fixed_by_build(p) {
        // 1.0.16: a build with its settings compiled in (Arbor-mix's locked releases) is launched,
        // but its settings are its own: never "Works, 0 of 9 applied"
        Capability {
            name: "Launch with settings".into(),
            state: CapabilityState::Degraded,
            note: "launched with the build's own settings: Bench sets none of the nine benchmark settings on this build (its resolution and upscaler are compiled in)".into(),
        }
    } else {
        Capability {
            name: "Launch with settings".into(),
            state: if p.launchable() { CapabilityState::Works } else { CapabilityState::Missing },
            note: format!("{applied} of the nine benchmark settings applied"),
        }
    }];
    // a port whose own automation presses A on the title screen (`[launch] self_title_press`) gets
    // no key-file row: nobody has to press anything, and the plan's "title press:" line says how
    // it passes the title (owner, 2026-12-06: the "presses A on the title screen itself" text removed)
    let self_press = p.data.pointer("/launch/self_title_press").map(vstr).is_some_and(|s| !s.is_empty());
    if !(self_press && !p.has("key_file_input")) {
        out.push(row("Key-file input (no focus)", "key_file_input", "no key file: press A on the title screen yourself"));
    }
    out.push(frame_log_row(row("Frame log", "frame_log", ""), caps.get("frame_log_summary").map(|v| !vstr(v).is_empty()).unwrap_or(false), host().present_capture));
    out.push(row("Shader-compile count", "shader_compile_log", "pipelines compiled during the run are not counted"));
    out.push(row("Camera pinning", "camera_pin", "no camera control: runs are refused (GTAVI-Bench measures only with a pinned camera)"));
    out.push(row("Clock pinning", "clock_pin", "the game clock is not pinned (flagged when it moves)"));
    out.push(row("Live settings", "live_settings", "settings are applied at launch only"));
    out
}

impl Service for RealService {
    fn app_info(&self) -> AppInfo {
        AppInfo {
            version: VERSION.into(),
            default_output_dir: self.default_output().to_string_lossy().into_owned(),
            config_path: self.config_path().to_string_lossy().into_owned(),
            service: "real".into(),
            elevated: false,
            elevated_start: None,
        }
    }

    fn detect_layer(&self, path: &Path) -> ServiceResult<LayerDetection> {
        let shown = path.to_string_lossy().into_owned();
        if shown.trim().is_empty() || !path.exists() {
            return Ok(LayerDetection {
                path: shown.clone(), kind: LayerKind::Missing, exe: None, profile_id: "unknown".into(),
                profile_title: "Not a known port".into(), family: "Unknown".into(), confidence: Confidence::Low, score: 0,
                profile_status: "unsupported".into(),
                support: Support { level: SupportLevel::Unsupported,
                    reasons: vec![if shown.trim().is_empty() { "No port picked.".into() } else { "The path does not exist.".into() }],
                    suggestion: None, elevate: None },
                capabilities: vec![], facts: vec![], evidence: vec![],
            });
        }
        let (det, sup, clues) = self.detection(path)?;
        let folder = if path.is_file() { path.parent().map(Path::to_path_buf).unwrap_or_default() } else { path.to_path_buf() };
        let kind = match det.kind.as_str() {
            "missing" => LayerKind::Missing,
            "source" | "helper" | "incomplete" => LayerKind::Source,
            "no-exe" => LayerKind::Missing,
            _ => LayerKind::Build,
        };
        let mut level = match sup.level.as_str() {
            "ok" => SupportLevel::Supported,
            "partial" => SupportLevel::Partial,
            _ => SupportLevel::Unsupported,
        };
        let mut reasons = sup.reasons.clone();
        // a run with this port is refused when the camera cannot be pinned (no camera map, an
        // unusable map; owner, 2026-12-05: "no, refuse such runs"): amber here, and the launcher's
        // plan (plan_warnings) disables Run with the reason as soon as the preset is known
        if level != SupportLevel::Unsupported && det.profile.launchable() {
            let cfg = self.tool_config();
            if let Some(p) = self.camera_problem(&det.profile, &cfg, self.known_game_exe(&cfg).as_deref())? {
                let line = format!("runs are refused: {p}");
                if !reasons.iter().any(|r| r.contains("cannot pin the camera")) {
                    reasons.insert(0, line);
                }
                if level == SupportLevel::Supported {
                    level = SupportLevel::Partial;
                }
            }
        }
        let exe = Self::layer_exe(path, &det).map(|p| p.to_string_lossy().into_owned());
        let mut facts = vec![];
        if let Some(e) = &exe {
            facts.push(format!("Executable: {}", Path::new(e).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        }
        for (k, v) in &det.version {
            if !v.is_null() {
                facts.push(format!("{k}: {}", vstr(v)));
            }
        }
        if let Some(pv) = &clues.package_version {
            facts.push(format!("Package version: {pv}"));
        }
        facts.extend(sup.details.iter().cloned());
        let family = det.profile.title.split([',', ' ', '(']).next().unwrap_or("").to_string();
        Ok(LayerDetection {
            path: shown,
            kind,
            exe,
            profile_id: det.profile.id.clone(),
            profile_title: det.profile.title.clone(),
            family,
            confidence: match det.confidence.as_str() {
                "high" => Confidence::High,
                "medium" => Confidence::Medium,
                _ => Confidence::Low,
            },
            score: det.score as i32,
            profile_status: det.profile.status.clone(),
            support: Support {
                level,
                reasons,
                suggestion: det.suggestion.as_ref().map(|s| folder.join(s).to_string_lossy().into_owned()),
                elevate: elevate_offer(&det.profile, level),
            },
            capabilities: capabilities(&det.profile),
            facts,
            evidence: det.evidence.clone(),
        })
    }

    fn validate_game_folder(&self, path: &Path) -> ServiceResult<GameFolderCheck> {
        let shown = path.to_string_lossy().into_owned();
        if shown.trim().is_empty() {
            return Ok(GameFolderCheck { path: shown, ok: false, exe: None, message: "No game folder picked.".into() });
        }
        let cfg = self.tool_config();
        let name = cfg["game"]["exe_name"].as_str().unwrap_or(GAME_EXE).to_string();
        match self.find_game_exe(path) {
            None => Ok(GameFolderCheck { path: shown, ok: false, exe: None, message: format!("No {name} in this folder.") }),
            Some(exe) => {
                let mut msg = format!("{} found.", exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                let want = cfg["game"]["exe_sha256"].as_str().unwrap_or("").to_lowercase();
                if !want.is_empty() {
                    let have = bench_win::clues::sha256_file(&exe).unwrap_or_default();
                    if have != want {
                        return Ok(GameFolderCheck { path: shown, ok: false, exe: Some(exe.to_string_lossy().into_owned()),
                            message: "This is not the game build set in config.toml ([game] exe_sha256).".into() });
                    }
                    msg = format!("{msg} Build matches config.toml.");
                }
                Ok(GameFolderCheck { path: shown, ok: true, exe: Some(exe.to_string_lossy().into_owned()), message: msg })
            }
        }
    }

    fn list_presets(&self) -> ServiceResult<Vec<PresetInfo>> {
        let default = self.default_preset();
        let mut out = vec![];
        let mut bases = presets::base_names();
        bases.sort_by_key(|i| (i != &default, i.clone()));
        for id in &bases {
            out.push(self.preset_info(&self.load_preset(id)?, &default));
        }
        let store = self.custom_store();
        for id in store.names() {
            if let Ok(p) = store.load(&id) {
                out.push(self.preset_info(&p, &default));
            }
        }
        // Definitions-folder presets; one shadowing a base preset is left out (check-definitions reports it).
        for id in self.src.list("presets", ".toml") {
            if out.iter().any(|p| p.id.eq_ignore_ascii_case(&id)) || presets::base_match(&id).is_some() {
                continue;
            }
            if let Ok(p) = defs::load_preset(&id, &self.src) {
                out.push(self.preset_info(&p, &default));
            }
        }
        Ok(out)
    }

    fn create_custom_preset(&self, name: &str, from: &str) -> ServiceResult<PresetInfo> {
        let p = self.custom_store().create(name.trim(), from, &self.src).map_err(|e| err("bad-preset-name", e))?;
        Ok(self.preset_info(&p, &self.default_preset()))
    }

    fn edit_custom_preset(&self, name: &str, changes: &Overrides) -> ServiceResult<PresetInfo> {
        if presets::base_match(name).is_some() {
            return Err(err("preset-locked", format!("The base preset \"{name}\" is locked; create a custom preset from it and change that.")));
        }
        let ch: IndexMap<String, Value> = changes.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        let p = self.custom_store().edit(name, &ch).map_err(|e| err("bad-setting", e))?;
        Ok(self.preset_info(&p, &self.default_preset()))
    }

    fn rename_custom_preset(&self, name: &str, new_name: &str) -> ServiceResult<PresetInfo> {
        if presets::base_match(name).is_some() {
            return Err(err("preset-locked", format!("The base preset \"{name}\" is locked and can't be renamed.")));
        }
        let p = self.custom_store().rename(name, new_name.trim(), &self.src).map_err(|e| err("bad-preset-name", e))?;
        Ok(self.preset_info(&p, &self.default_preset()))
    }

    fn delete_custom_preset(&self, name: &str) -> ServiceResult<()> {
        if presets::base_match(name).is_some() {
            return Err(err("preset-locked", format!("The base preset \"{name}\" is locked and can't be deleted.")));
        }
        self.custom_store().delete(name).map_err(|e| err("unknown-preset", e))
    }

    fn list_settings(&self) -> ServiceResult<Vec<SettingSpec>> {
        Ok(layers::SETTINGS.iter().map(|(k, choices, help)| SettingSpec {
            key: k.to_string(),
            label: label(k),
            help: help.to_string(),
            kind: if choices.is_some() { SettingKind::Choice } else { SettingKind::Integer },
            choices: choices.map(|c| c.iter().map(|s| s.to_string()).collect()).unwrap_or_default(),
        }).collect())
    }

    fn effective_settings(&self, preset_id: &str, overrides: &Overrides, layer: Option<&Path>) -> ServiceResult<EffectiveSettings> {
        let preset = self.load_preset(preset_id)?;
        self.refuse_overrides(&preset, overrides)?;
        let resolved = self.resolve(&preset);
        let kind = self.kind_of(&preset);
        let based_on = Self::based_on(&preset);
        // A custom preset is compared with the base preset it was made from.
        let base = based_on.as_ref().and_then(|b| presets::base_match(&b.name))
            .and_then(|b| defs::load_preset(&b, &Source::embedded()).ok())
            .map(|b| layers::from_preset_for(&b.data, self.vendor_key(&b)))
            .unwrap_or_else(|| layers::from_preset_for(&preset.data, self.vendor_key(&preset)));
        let det = layer.filter(|l| l.exists()).and_then(|l| self.detection(l).ok().map(|d| (l, d.0)));
        let layer_exe = det.as_ref().and_then(|(l, d)| Self::layer_exe(l, d));
        let profile = det.map(|(_, d)| d.profile);
        let settings: Vec<EffectiveSetting> = resolved.settings.iter().map(|(k, v)| {
            let pv = base.get(k).map(vstr).unwrap_or_default();
            let value = vstr(v);
            EffectiveSetting {
                key: k.clone(), label: label(k), overridden: value != pv, preset_value: pv, value,
                supported_by_layer: profile.as_ref().map(|p| p.supports_setting(k)).unwrap_or(true),
            }
        }).collect();
        let changed: Vec<String> = settings.iter().filter(|s| s.overridden)
            .map(|s| format!("{} {} (base {})", s.label, pretty(&s.key, &s.value), pretty(&s.key, &s.preset_value))).collect();
        let summary = if changed.is_empty() {
            let v = |k: &str| settings.iter().find(|s| s.key == k).map(|s| pretty(k, &s.value)).unwrap_or_default();
            format!("{}, {}, {} {}, {}", v("console_profile"), v("output_resolution"), v("upscaler"), v("upscaler_mode"), v("framegen"))
        } else {
            changed.join("; ")
        };
        // the PortWatch refusal or closest settings, known before Run (only with a port: the checks depend on it)
        // no PortWatch match at all: the run goes ahead with the preset's own settings, marked closest
        // (owner, 2026-12-04: "Yes, warnings"), so nothing blocks Run here
        let pw = profile.as_ref().and_then(|p| self.portwatch_check_for(&preset, p, &resolved, layer_exe.as_deref()))
            .map(|r| r.unwrap_or_else(|why| portwatch::unmatched_plan(&resolved.settings, &why)));
        let run_blocker = None;
        let not_exact = pw.as_ref().filter(|p| !p.exact()).map(NotExact::of);
        Ok(EffectiveSettings { preset_id: preset.id.clone(), preset_version: preset.version.clone(), custom: kind != "base", settings, summary,
            kind: kind.into(), settings_hash: presets::settings_hash(&resolved.settings), based_on, run_blocker, not_exact })
    }

    fn check_shader_cache(&self, layer: &Path, game: &Path, preset_id: &str, overrides: &Overrides) -> ServiceResult<ShaderCacheCheck> {
        self.check_shader_cache_for(layer, game, preset_id, overrides, false)
    }

    fn check_shader_cache_for(&self, layer: &Path, game: &Path, preset_id: &str, overrides: &Overrides, short_run: bool) -> ServiceResult<ShaderCacheCheck> {
        self.check_shader_cache_in(layer, game, preset_id, overrides, short_run, None)
    }

    fn check_shader_cache_in(&self, layer: &Path, game: &Path, preset_id: &str, overrides: &Overrides, short_run: bool, output: Option<&str>)
        -> ServiceResult<ShaderCacheCheck> {
        if !layer.exists() {
            return Ok(ShaderCacheCheck { state: CacheState::Unknown, message: "Pick the port first.".into(), notes: vec![], play: None, from_play: false, seed: None });
        }
        let (det, _, _) = self.detection(layer)?;
        let preset = self.load_preset(preset_id)?;
        self.refuse_overrides(&preset, overrides)?;
        let cfg_out = output.map(str::to_string).unwrap_or_else(|| self.load_config().ok().map(|c| c.output_dir).unwrap_or_default());
        let (out_root, _) = self.out_root(&cfg_out);
        let croot = self.cache_root(&out_root);
        let exe = Self::layer_exe(layer, &det);
        // judged against what the run will apply on this port (closest PortWatch, settings the port
        // cannot apply), as the run judges it and stamps it: never the preset's own when it differs
        let resolved = self.run_settings(&preset, &det.profile, exe.as_deref()).resolved;
        let dirs = self.port_dirs(&croot, &out_root, &det.profile, exe.as_deref());
        let cache_dir = dirs.cache.clone();
        let game_exe = self.find_game_exe(game);
        let state = self.cache_state(&det.profile, exe.as_deref(), &json!(resolved.settings), &cache_dir, &dirs.home, game_exe.as_deref(),
                                     short_run.then_some(defs::SHORT_SET));
        let mut check = cache_check(&state);
        // a cache that is not warm: the owner's play cache it can be copied from
        if let (Some(exe), false) = (exe.as_deref(), check.state == CacheState::Warm) {
            check.play = self.play_offer(&det.profile, exe, &cache_dir, &croot, state["state"].as_str().unwrap_or("unknown")).ok().map(|o| o.dto());
            // 1.0.17: the seed Warm shaders and run copies first, said before Run
            if check.play.is_none() {
                if let (Some(game_exe), Some(base)) = (game_exe.as_deref(), bench_core::prewarm::Spec::from_profile(&det.profile.data)) {
                    check.seed = self.seed_preview(&det.profile, exe, game_exe, &json!(resolved.settings), &croot, &cache_dir, &dirs.home)
                        .map(|sp| crate::prewarmrun::seed_offer(&sp, &base));
                }
            }
        }
        Ok(check)
    }

    fn plan_warnings(&self, layer: &Path, game: &Path, preset_id: &str, overrides: &Overrides) -> ServiceResult<Vec<PlanWarning>> {
        self.plan_warnings_for(layer, game, preset_id, overrides, false)
    }

    fn plan_warnings_for(&self, layer: &Path, game: &Path, preset_id: &str, overrides: &Overrides, short_run: bool)
        -> ServiceResult<Vec<PlanWarning>> {
        Ok(crate::runner::plan_warnings(self, layer, game, preset_id, overrides, short_run, None))
    }

    fn plan_warnings_in(&self, layer: &Path, game: &Path, preset_id: &str, overrides: &Overrides, short_run: bool, output: Option<&str>)
        -> ServiceResult<Vec<PlanWarning>> {
        Ok(crate::runner::plan_warnings(self, layer, game, preset_id, overrides, short_run, output))
    }

    fn old_caches(&self, layer: Option<&Path>) -> ServiceResult<Vec<bench_core::retention::CacheFolder>> {
        let cfg_out = self.load_config().ok().map(|c| c.output_dir).unwrap_or_default();
        let (out_root, _) = self.out_root(&cfg_out);
        let croot = self.cache_root(&out_root);
        // the current port's cache and home are never offered
        let mut in_use = vec![];
        if let Some((l, Ok((det, _, _)))) = layer.filter(|l| l.exists()).map(|l| (l, self.detection(l))) {
            let (c, h) = self.port_dirs(&croot, &out_root, &det.profile, Self::layer_exe(l, &det).as_deref()).names();
            in_use.push(c);
            in_use.push(h);
        }
        let all = crate::retention::cache_folders(&croot, &in_use, std::time::SystemTime::now());
        Ok(bench_core::retention::old_caches(&all, &bench_core::retention::policy(&self.tool_config())))
    }

    fn remove_cache(&self, name: &str) -> ServiceResult<u64> {
        if self.current.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Err(err("busy", "A run is going: caches are not removed now."));
        }
        let cfg_out = self.load_config().ok().map(|c| c.output_dir).unwrap_or_default();
        let (out_root, _) = self.out_root(&cfg_out);
        crate::retention::remove_cache_folder(&self.cache_root(&out_root), name).map_err(|e| err("io", e))
    }

    fn sweep_old_runs(&self) {
        if self.current.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return;
        }
        let cfg_out = self.load_config().ok().map(|c| c.output_dir).unwrap_or_default();
        let (out_root, _) = self.out_root(&cfg_out);
        let pol = bench_core::retention::policy(&self.tool_config());
        crate::retention::sweep(&out_root, &pol, chrono::Local::now().naive_local(), None);
    }

    fn seed_play_cache(&self, layer: &Path, game: &Path, preset_id: &str, overrides: &Overrides, progress: &mut dyn FnMut(u64, u64))
        -> ServiceResult<PlaySeedResult> {
        if self.current.lock().unwrap().is_some() {
            return Err(err("busy", "A run is going: the shader cache is in use."));
        }
        if !layer.exists() {
            return Err(err("unsupported-layer", "Pick the port first."));
        }
        let (det, _, _) = self.detection(layer)?;
        let preset = self.load_preset(preset_id)?;
        self.refuse_overrides(&preset, overrides)?;
        let cfg_out = self.load_config().ok().map(|c| c.output_dir).unwrap_or_default();
        let (out_root, _) = self.out_root(&cfg_out);
        let croot = self.cache_root(&out_root);
        let exe = Self::layer_exe(layer, &det).ok_or_else(|| err("unsupported-layer", "No port executable found: point the port field at the executable."))?;
        // the settings the run applies on this port: the copy's stamp is judged by the run against them
        let settings = json!(self.run_settings(&preset, &det.profile, Some(&exe)).resolved.settings);
        let dirs = self.port_dirs(&croot, &out_root, &det.profile, Some(&exe));
        let (cache_dir, home) = (dirs.cache, dirs.home);
        let game_exe = self.find_game_exe(game);
        let state = self.cache_state(&det.profile, Some(&exe), &settings, &cache_dir, &home, game_exe.as_deref(), None);
        let offer = self.play_offer(&det.profile, &exe, &cache_dir, &croot, state["state"].as_str().unwrap_or("unknown")).map_err(|why| err("no-play-cache", why))?;
        let registry = self.home.join("cache").join(crate::prewarmrun::REGISTRY);
        // one copy into a cache at a time; the run slot checked again once the cache is held (a
        // run that started meanwhile holds the slot and copies into the cache itself)
        let _seed_lock = crate::prewarmrun::seed_lock(&cache_dir).ok_or_else(|| err("busy", "The shader cache is being copied into already."))?;
        if self.current.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Err(err("busy", "A run is going: the shader cache is in use."));
        }
        // Stop in the launcher (cancel_seed) ends the copy at its next file; a Stop pressed before
        // this copy began does not carry over to it
        self.seed_cancel.store(false, Ordering::SeqCst);
        let cancel = self.seed_cancel.clone();
        let r = crate::prewarmrun::seed_from_play(&offer, &det.profile, &exe, &settings, &cache_dir, &croot, &registry, game_exe.as_deref(), progress,
                                                  &|| cancel.load(Ordering::SeqCst));
        let stopped = r["ok"] != true && cancel.swap(false, Ordering::SeqCst);
        let after = self.cache_state(&det.profile, Some(&exe), &settings, &cache_dir, &home, game_exe.as_deref(), None);
        let mut cache = cache_check(&after);
        if cache.state != CacheState::Warm {
            cache.play = self.play_offer(&det.profile, &exe, &cache_dir, &croot, after["state"].as_str().unwrap_or("unknown")).ok().map(|o| o.dto());
        }
        let n = |k: &str| r[k].as_u64().unwrap_or(0);
        let message = if r["ok"] == true {
            format!("Copied {} MB from your play cache in {:.0} s.", n("copied_bytes") / 1_000_000, r["seconds"].as_f64().unwrap_or(0.0).max(1.0))
        } else if stopped {
            "The copy was stopped; the shader cache is as it was before it.".to_string()
        } else {
            format!("The play cache could not be copied: {}", r["error"].as_str().unwrap_or("unknown error"))
        };
        Ok(PlaySeedResult { ok: r["ok"] == true, message, copied_files: n("copied_files"), copied_bytes: n("copied_bytes"), skipped: n("skipped"),
                            seconds: r["seconds"].as_f64().unwrap_or(0.0), cache, stopped })
    }

    fn cancel_seed(&self) -> ServiceResult<()> {
        self.seed_cancel.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn start_run(&self, req: RunRequest, sink: Arc<dyn RunSink>) -> ServiceResult<RunHandle> {
        crate::runner::start(self, req, sink)
    }

    fn launch_preview(&self, layer: &Path, game: &Path, preset_id: &str) -> ServiceResult<LaunchPreview> {
        self.launch_preview_in(layer, game, preset_id, None)
    }

    fn check_port_switches(&self, layer: &Path, asked: &Overrides) -> ServiceResult<Overrides> {
        if asked.is_empty() {
            return Ok(Overrides::new());
        }
        let (det, _, _) = self.detection(layer)?;
        crate::runner::port_switches(&det.profile, asked).map_err(|why| err("bad-port-env", why))
    }

    fn launch_preview_in(&self, layer: &Path, game: &Path, preset_id: &str, output: Option<&str>) -> ServiceResult<LaunchPreview> {
        let mut out = LaunchPreview::default();
        if !layer.exists() {
            return Ok(out);
        }
        let (det, _, _) = self.detection(layer)?;
        let prof = det.profile.clone();
        let Some(layer_exe) = Self::layer_exe(layer, &det) else { return Ok(out) };
        if !prof.launchable() {
            return Ok(out);
        }
        let game_exe = self.find_game_exe(game).unwrap_or_else(|| game.to_path_buf());
        let preset = self.load_preset(preset_id)?;
        let resolved = self.resolve(&preset);
        // what the run applies on this port (closest PortWatch, settings it cannot apply left out):
        // the launch, the runtime and the cache seed below are the run's, not the preset's
        let run_set = self.run_settings(&preset, &prof, Some(&layer_exe)).resolved.settings;
        let cfg = self.tool_config();
        let user_cfg = self.load_config().ok();
        let cfg_out = output.map(str::to_string).unwrap_or_else(|| user_cfg.as_ref().map(|c| c.output_dir.clone()).unwrap_or_default());
        let (out_root, _) = self.out_root(&cfg_out);
        let croot = self.cache_root(&out_root);
        let dirs = self.port_dirs(&croot, &out_root, &prof, Some(&layer_exe));
        let (cache_dir, home) = (dirs.cache, dirs.home);
        let run = out_root.join("<run folder>");
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let (le, ge, rd, cd, hd) = (s(&layer_exe), s(&game_exe), s(&run), s(&cache_dir), s(&home));
        let sd = s(&run.join("data"));
        let paths = layers::LaunchPaths { layer_exe: &le, game_exe: &ge, run_dir: &rd, cache_dir: &cd, save_dir: Some(&sd), home_dir: Some(&hd) };
        let mut lp = layers::launch_plan(&prof, &run_set, &paths, None);
        let extras = layers::launch_extras(&prof, &paths);
        // the port's own preload is capped (1.0.12): its jobs switch and below-normal priority
        let adv_jobs = self.load_config().map(|c| c.advanced.preload_jobs).unwrap_or(0);
        let cap = bench_core::preloadcap::plan(&prof, crate::runner::preload_jobs_setting(adv_jobs, &cfg),
            bench_core::preloadcap::logical_processors(), &|k| std::env::var(k).ok());
        cap.apply(&mut lp.env);
        let mut rt_line = None;
        if let Some(rt) = layers::find_runtime(&prof, &run_set, &le, &|k| std::env::var(k).ok().filter(|v| !v.is_empty()), &|p| p.is_file()) {
            match &rt.dir {
                Some(dir) => {
                    lp.env.entry(rt.env.clone()).or_insert_with(|| dir.clone());
                    rt_line = Some(format!("runtime: {} = {} (found by {})", rt.env, dir, rt.how.clone().unwrap_or_default()));
                }
                None => rt_line = Some(format!("runtime: {} not found{} ({})", rt.env, if rt.wanted { ", wanted by these settings: report flag" } else { "" },
                    rt.reason.clone().unwrap_or_default())),
            }
        }
        out.lines.push(format!("profile: {} ({})", prof.id, prof.data.get("status").map(vstr).unwrap_or_default()));
        // 1.0.16: the folders the run would use, under the --output folder when one is given
        out.lines.push(format!("results folder: {} ({})", s(&out_root), if output.is_some() { "--output" } else { "the saved results folder" }));
        out.lines.push(format!("run folder: {} (new for each run: <date>-<time>-<port>-{}[-short]-{})", rd,
            self.scenario_id(), preset.id));
        out.lines.push(format!("port home: {hd}"));
        out.lines.push(format!("shader cache: {cd}"));
        if let Some(dir) = crate::prewarmrun::port_mark_dir(&prof, &home) {
            out.lines.push(format!("preload mark: {}", s(&dir)));
        }
        // 1.0.16: whether the stills mosaic is made (CLI --no-mosaic turns it off for the run)
        let mosaic = user_cfg.as_ref().map(|c| c.advanced.mosaic).unwrap_or(true) && cfg["output"]["stills_mosaic"].as_bool().unwrap_or(true);
        out.lines.push(if mosaic {
            "stills mosaic: made after the run from the shots' stills (on: \"Stills mosaic\" on the main screen)".to_string()
        } else {
            "stills mosaic: not made (off: \"Stills mosaic\" on the main screen, or [output] stills_mosaic = false)".to_string()
        });
        if portwatch::fixed_by_build(&prof) {
            out.lines.push("settings: the build's own; Bench sets none of the nine benchmark settings on this build (the preset's \
                            settings are what the run is compared with, not what the port plays)".into());
        }
        out.lines.push(portwatch::upscaling_line(&prof));
        if let Some(l) = self.vendor_facts().override_line() {
            out.lines.push(l);
        }
        out.lines.push(format!("command: {}", lp.argv.iter().map(|a| bench_win::winproc::quote_arg(a)).collect::<Vec<_>>().join(" ")));
        out.lines.push(format!("starts in: {}", extras.cwd.clone().unwrap_or_else(|| layer_exe.parent().map(s).unwrap_or_default())));
        for (k, v) in &lp.env {
            out.lines.push(format!("env: {k}={v}"));
        }
        if !extras.scrub_env.is_empty() {
            out.lines.push(format!("inherited variables removed: {}*", extras.scrub_env.join("*, ")));
        }
        for d in &extras.make_dirs {
            out.lines.push(format!("folder made: {d}"));
        }
        for (p, _) in &extras.write_files {
            out.lines.push(format!("file written: {p}"));
        }
        for (k, v) in &lp.files {
            out.lines.push(format!("file: {k} = {v}"));
        }
        if let Some(sf) = lp.settings_file.get("path").map(vstr) {
            out.lines.push(format!("settings file (rewritten each run): {sf}"));
        }
        if let Some(l) = rt_line {
            out.lines.push(l);
        }
        out.lines.push(cap.line());
        out.lines.push(cap.cpu_line());
        out.lines.push(bench_core::preloadcap::PRIORITY_NOTE.to_string());
        // 1.0.13 (owner, 2026-12-05: "for all layers: never build all shaders"): no full preload
        // 1.0.17: no whole-game shader translation before launch either
        out.lines.push("shader warm-up: nothing translates the whole game's shaders or builds the whole pipeline book before the game; \
                        the in-game warm-up route translates the shaders and makes the pipelines it uses \
                        (a port with a list of the pipelines earlier runs drew with makes only those first)".into());
        if let Some(base) = bench_core::prewarm::Spec::from_profile(&prof.data) {
            let used = bench_core::prewarm::Spec::used_from_profile(&prof.data);
            let now = crate::prewarmrun::cache_facts(&cache_dir);
            // 1.0.17: the seed another GTAVI-Bench cache of this profile would give a cache that is
            // not warm, said before Run (it was found out only in the run: 25,774 files, 1.25 GB)
            match self.seed_preview(&prof, &layer_exe, &game_exe, &json!(run_set), &croot, &cache_dir, &home) {
                Some(sp) => {
                    out.lines.push(sp.line(&base));
                    out.lines.push(bench_core::prewarm::before_game_line_seeded(&base, used.as_ref(), &sp.facts_after(&now), sp.brings_book && !now.book));
                }
                None => out.lines.push(bench_core::prewarm::before_game_line(&base, used.as_ref(), &now)),
            }
        }
        if let Some(l) = crate::prewarmrun::full_preload_retired_line(&cfg, self.load_config().map(|c| c.advanced.full_preload).unwrap_or(false)) {
            out.lines.push(l);
        }
        // a port that preloads its whole book by itself (Arbor-mix's locked builds): its mark, read
        // here only (a plan never writes it)
        if let Some(dir) = crate::prewarmrun::port_mark_dir(&prof, &home) {
            let mark = bench_win::shadercache::arbor_preload_mark(&dir, &layer_exe, &game_exe, &cache_dir);
            out.lines.push(shadercache::preload_skip_line(Some(&mark), &dir.to_string_lossy()));
        }
        out.lines.push(format!("play log: {}", if extras.play_log_is_stdout { "<run folder>\\stdout.txt (the port's stderr)".to_string() }
            else if let Some(p) = prof.data["launch"]["play_log_stdout"].as_str() { format!("the path after {p:?} on its stdout") } else { "none".into() }));
        out.lines.push(format!("title press: {}", match lp.files.keys().find(|k| k.ends_with("_keys_file")) {
            // 1.0.15: a key file the build may not take (Arbor-mix's locked releases: a lower-case
            // variable in its environment), confirmed in the run by its play log
            Some(k) if prof.has("key_file_input") => match prof.data.pointer("/launch/keys_taken_log").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                Some(m) => format!("key file ({}, in the environment); Bench presses A once the play log says {m:?}, else press A yourself (KEY_FILE_NOT_TAKEN)",
                    lp.env.keys().find(|e| e.eq_ignore_ascii_case(k)).cloned().unwrap_or_else(|| k.clone())),
                None => format!("key file ({k})"),
            },
            _ if prof.data.pointer("/launch/self_title_press").map(|v| !vstr(v).is_empty()).unwrap_or(false) =>
                format!("the port's own automation: {}{}", vstr(&prof.data["launch"]["self_title_press"]),
                    if prof.data.pointer("/title_press/memory").and_then(|v| v.as_bool()) == Some(true) {
                        "; Bench's own press in the title's memory goes first when the camera map has a measured title_press entry"
                    } else { "" }),
            _ => "none".into(),
        }));
        if bench_win::pressprobe::enabled() {
            out.lines.push(if lp.files.keys().any(|k| k.ends_with("_keys_file")) && prof.has("key_file_input") {
                "title-press probe: ON (developer switch): on the title screen, before Bench's first press, A is held through the key file for a few seconds while the title's memory is read (reads only); record in title-press-probe.json; not a performance measurement".to_string()
            } else {
                "title-press probe: ON (developer switch), but this port takes no key file from Bench: it will not run (a warning in the run)".to_string()
            });
        }
        // a port that logs no frames is still timed frame by frame from the game's present events
        // when Bench may read them (elevated, and a present-event layout it decodes)
        let per_frame = match prof.capabilities()["frame_log"].as_str().filter(|s| !s.is_empty()) {
            Some(log) => log.to_string(),
            None if host().present_capture && present_layout_problems().is_empty() => "the game's present events (Bench times every frame)".to_string(),
            None if host().present_capture => "none per frame (the present events of this Windows have a layout Bench does not decode: PRESENT_EVENTS_LAYOUT)".to_string(),
            None => "none per frame (Bench times every frame from the game's present events only when it runs as administrator)".to_string(),
        };
        out.lines.push(format!("frame source: {per_frame}{}",
            prof.capabilities()["frame_log_summary"].as_str().map(|s| format!("; summary {s}")).unwrap_or_default()));
        // the user's own layer data must stay out of the run: the check runner::plan_run makes for
        // the launcher too (prewarmrun::owner_data_named; the runtime and read_only_env are exempt)
        let named = crate::prewarmrun::owner_data_named(&prof, &lp.env, extras.cwd.as_deref());
        let redirected = lp.env.contains_key("LOCALAPPDATA");
        out.lines.push(format!("isolation: home {}, cache {}, save copy in the run folder, LOCALAPPDATA {}{}", hd, cd,
            if redirected { "redirected" } else { "the user's (not redirected)" },
            if named.is_empty() { String::new() } else { format!("; WARNING: {} names the user's own layer data", named.join(", ")) }));
        if !named.is_empty() {
            out.blockers.push(format!("a launch variable names the user's own layer data (never allowed): {}", named.join(", ")));
        }
        // 1.0.24: one more start after a crash before the game world, as information
        out.lines.push(bench_core::relaunch::plan_line(&cfg));
        // PortWatch: the game's output must be able to reach 3840x2160
        if portwatch::is_portwatch(&preset) {
            let file = match self.portwatch_gate_for(&prof, &resolved, Some(&layer_exe)) {
                Ok(plan) => {
                    out.lines.push(plan.note.clone());
                    if let Some(w) = plan.warning() {
                        out.lines.push(format!("WARNING: {}", w.lines().next().unwrap_or_default()));
                    }
                    if plan.exact() { portwatch::EVIDENCE_FILE } else { portwatch::EVIDENCE_FILE_CLOSEST }
                }
                Err(why) => {
                    out.lines.push(format!("WARNING: PortWatch not matched: {} The run goes ahead with the preset's own settings, marked closest.",
                                           why.replace(" The run was not started.", "")));
                    portwatch::EVIDENCE_FILE_CLOSEST
                }
            };
            out.lines.push(format!("PortWatch evidence: {file} in the run folder, the game window at full resolution, stamped with the fps"));
        }
        // the camera: a run that cannot pin it is refused (owner, 2026-12-05: "no, refuse such runs")
        match self.camera_problem(&prof, &cfg, self.find_game_exe(game).as_deref())? {
            Some(p) => {
                out.lines.push(format!("camera: NOT PINNABLE: {p}"));
                out.blockers.push(crate::runner::camera_refusal(&p));
            }
            None => out.lines.push("camera: pinned through the camera map; the title image is found in the started process by the map's own bytes (any port), checked against the port's log line when it has one".into()),
        }
        Ok(out)
    }

    fn shots(&self) -> ServiceResult<Vec<ShotInfo>> {
        let sc = defs::load_scenario(&self.scenario_id(), &self.src).map_err(|e| err("io", e.to_string()))?;
        let path = defs::load_path(sc.data["path"].as_str().unwrap_or("standard"), &self.src).map_err(|e| err("io", e.to_string()))?;
        Ok(defs::path_shots(&path.data).iter().map(|s| ShotInfo {
            id: s.get("id").map(vstr).unwrap_or_default(),
            area: s.get("area").map(vstr).unwrap_or_default(),
            camera: s.get("camera").map(vstr).unwrap_or_default(),
        }).collect())
    }

    fn shot_sets(&self) -> ServiceResult<Vec<ShotSetInfo>> {
        let sc = defs::load_scenario(&self.scenario_id(), &self.src).map_err(|e| err("io", e.to_string()))?;
        let path = defs::load_path(sc.data["path"].as_str().unwrap_or("standard"), &self.src).map_err(|e| err("io", e.to_string()))?;
        let Some(sets) = defs::load_shot_sets(&path, &self.src).map_err(|e| err("io", e.to_string()))? else { return Ok(vec![]) };
        let names: Vec<String> = sets.data["sets"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
        names.iter().map(|n| {
            let p = defs::apply_shot_set(&path, &sets, n).map_err(|e| err("io", e.to_string()))?;
            Ok(ShotSetInfo::of(&p.data, &path.data))
        }).collect()
    }

    fn cancel_run(&self, run_id: &str) -> ServiceResult<()> {
        self.with_run(run_id, |c| c.cancel.store(true, Ordering::SeqCst))
    }

    fn open_folder(&self, path: &Path) -> ServiceResult<()> {
        if !path.is_dir() {
            return Err(err("io", format!("{} is not a folder.", path.display())));
        }
        std::process::Command::new("explorer.exe").arg(path).spawn().map_err(|e| err("io", format!("Explorer could not be started: {e}")))?;
        Ok(())
    }

    fn check_updates(&self, channel: UpdateChannel, repo: &str) -> ServiceResult<UpdateInfo> {
        use bench_win::updater::{check_for_update, http_fetch, Check, UpdateConfig};
        let cfg = UpdateConfig { repo: repo.trim().to_string(), channel: match channel {
            UpdateChannel::Stable => "stable".into(),
            UpdateChannel::Prerelease => "prerelease".into(),
        }, ..Default::default() };
        let fetch = |u: &str| http_fetch(u);
        Ok(match check_for_update(&cfg, VERSION, &fetch) {
            Check::Disabled { .. } => UpdateInfo { status: UpdateStatus::Disabled, current: VERSION.into(), latest: None,
                message: "Updates are off: set the update source in Settings, Advanced.".into(), url: None },
            Check::Current { .. } => UpdateInfo { status: UpdateStatus::Current, current: VERSION.into(), latest: Some(VERSION.into()),
                message: format!("GTAVI-Bench {VERSION} is up to date."), url: None },
            Check::Available { version, release, .. } => UpdateInfo { status: UpdateStatus::Available, current: VERSION.into(),
                latest: Some(version.clone()), message: format!("GTAVI-Bench {version} is available (you have {VERSION})."),
                url: Some(format!("https://github.com/{}/releases/tag/{}", cfg.repo, release.tag_name)) },
            Check::Error { message } => UpdateInfo { status: UpdateStatus::Error, current: VERSION.into(), latest: None,
                message: format!("The update check failed: {message}"), url: None },
        })
    }

    fn install_update(&self, channel: UpdateChannel, repo: &str) -> ServiceResult<UpdateInstall> {
        use bench_win::updater::{http_fetch, install_update, probe_version, UpdateConfig};
        let cfg = UpdateConfig { repo: repo.trim().to_string(), channel: match channel {
            UpdateChannel::Stable => "stable".into(),
            UpdateChannel::Prerelease => "prerelease".into(),
        }, ..Default::default() };
        let exe = std::env::current_exe().map_err(|e| err("io", format!("The running exe could not be found: {e}")))?;
        let fetch = |u: &str| http_fetch(u);
        // The window's Install button is the confirmation.
        let o = install_update(&cfg, VERSION, &exe, &|_| true, &fetch, &probe_version)
            .map_err(|e| err("update-failed", format!("The update was not installed: {e}")))?;
        Ok(UpdateInstall { message: o.message, restart_required: o.restart_required, version: o.version })
    }

    fn rollback_update(&self) -> ServiceResult<String> {
        let exe = std::env::current_exe().map_err(|e| err("io", format!("The running exe could not be found: {e}")))?;
        bench_win::updater::rollback_exe(&exe).map_err(|e| err("rollback-failed", e.to_string()))
    }

    fn load_config(&self) -> ServiceResult<UserConfig> {
        let p = self.config_path();
        match std::fs::read_to_string(&p) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| err("bad-config", format!("{} could not be read: {e}", p.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UserConfig::default()),
            Err(e) => Err(io_err(&p, e)),
        }
    }

    fn save_config(&self, cfg: &UserConfig) -> ServiceResult<()> {
        let io = |e: std::io::Error| err("io", format!("The settings could not be saved: {e}"));
        std::fs::create_dir_all(&self.home).map_err(io)?;
        let tmp = self.home.join("app-config.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(cfg).expect("config serializes") + "\n").map_err(io)?;
        std::fs::rename(&tmp, self.config_path()).map_err(io)
    }

    fn selftest(&self) -> ServiceResult<SelftestResult> {
        crate::selftest::run(self)
    }

    fn validate_reports(&self, paths: &[&Path]) -> ServiceResult<Vec<ValidationResult>> {
        Ok(paths.iter().map(|p| {
            let errors = match read_json(p) {
                Err(e) => vec![e.message],
                Ok(v) => report::validate(&v),
            };
            ValidationResult { path: p.to_string_lossy().into_owned(), errors }
        }).collect())
    }

    fn summarize(&self, report: &Path) -> ServiceResult<String> {
        Ok(summarize::summarize(&read_json(report)?))
    }

    fn compare(&self, a: &Path, b: &Path) -> ServiceResult<String> {
        Ok(summarize::compare(&read_json(a)?, &read_json(b)?))
    }

    fn sysinfo(&self) -> ServiceResult<String> {
        Ok(self.sysinfo_json())
    }

    fn layers_text(&self) -> ServiceResult<String> {
        let mut out = String::new();
        for p in layers::distinct_profiles(&self.src).map_err(|e| err("io", e.to_string()))? {
            out.push_str(&format!("{} [{}]: {}\n", p.id, p.status, p.title));
            for l in layers::capability_lines(&p) {
                out.push_str(&format!("    {l}\n"));
            }
            out.push_str(&format!("    {}\n", portwatch::upscaling_line(&p)));
        }
        Ok(out)
    }

    fn settings_text(&self, preset: &str, profile: Option<&str>, overrides: &Overrides) -> ServiceResult<String> {
        let p = self.load_preset(preset)?;
        self.refuse_overrides(&p, overrides)?;
        let r = self.resolve(&p);
        let mut out = format!("preset {} {} ({}), settings hash {}\n", p.id, p.version, self.kind_of(&p), presets::settings_hash(&r.settings));
        for (k, v) in &r.settings {
            out.push_str(&format!("  {k:24} {}\n", vstr(v)));
        }
        if let Some(id) = profile {
            let prof = layers::get_profile(id, &self.src).map_err(|e| err("bad-config", e.to_string()))?;
            let m = layers::map_settings(&prof, &r.settings);
            out.push_str(&format!("on {} ({}):\n", prof.id, prof.title));
            for (ch, entries) in &m.channels {
                for (k, v) in entries {
                    out.push_str(&format!("  {ch:5} {k}={}\n", vstr(v)));
                }
            }
            if !m.unsupported.is_empty() {
                out.push_str(&format!("  not supported: {}\n", m.unsupported.join(", ")));
            }
            if !m.uncontrolled.is_empty() {
                out.push_str(&format!("  left at the port's defaults: {}\n", m.uncontrolled.join(", ")));
            }
            out.push_str(&format!("  {}\n", portwatch::upscaling_line(&prof)));
            // a preset whose upscaler follows the graphics card maker (PortWatch): the run's own check
            if p.data.get("vendor").is_some() {
                let facts = self.vendor_facts();
                if let Some(l) = facts.override_line() {
                    out.push_str(&format!("  {l}\n"));
                }
                if let Some(v) = facts.used {
                    out.push_str(&format!("  {} card: {}\n", v.name(), match portwatch::upscaler_check(&prof, &m, &r.settings, v) {
                        Ok(n) => n,
                        Err(e) => match portwatch::plan(&prof, &r.settings, v, self.machine_facts().1) {
                            Ok(plan) if !plan.exact() => format!("CLOSEST (not exact PortWatch): {}", plan.short_line()),
                            _ => format!("REFUSED: {e}"),
                        },
                    }));
                }
            }
        }
        Ok(out)
    }

    fn check_definitions(&self) -> ServiceResult<(bool, String)> {
        let mut out = String::new();
        let mut ok = true;
        let mut line = |name: String, problems: Vec<String>| {
            if problems.is_empty() {
                out.push_str(&format!("ok    {name}\n"));
            } else {
                ok = false;
                out.push_str(&format!("FAIL  {name}: {}\n", problems.join("; ")));
            }
        };
        for id in self.src.list("presets", ".toml") {
            let r = defs::load_preset(&id, &self.src).map(|p| defs::check_preset(&p.data)).unwrap_or_else(|e| vec![e.to_string()]);
            line(format!("preset {id}"), r);
        }
        let store = self.custom_store();
        for id in store.names() {
            line(format!("custom preset {id}"), store.load(&id).map(|_| vec![]).unwrap_or_else(|e| vec![e]));
        }
        for id in self.src.list("scenarios", ".toml") {
            let r = defs::load_scenario(&id, &self.src).map(|_| vec![]).unwrap_or_else(|e| vec![e.to_string()]);
            line(format!("scenario {id}"), r);
        }
        for id in self.src.list("paths", ".json") {
            let r = defs::load_path(&id, &self.src).map(|p| {
                let mut v = defs::check_path_semantics(&p.data);
                v.extend(defs::check_shots(&p.data));
                v
            }).unwrap_or_else(|e| vec![e.to_string()]);
            line(format!("path {id}"), r);
        }
        match layers::distinct_profiles(&self.src) {
            Ok(ps) => line(format!("{} port profiles", ps.len()), vec![]),
            Err(e) => line("port profiles".into(), vec![e.to_string()]),
        }
        Ok((ok, out))
    }

    fn report_from_run(&self, req: &ReportFromRunRequest) -> ServiceResult<BuiltReport> {
        let src = match &req.definitions {
            Some(d) => Source::dir(d),
            None => self.src.clone(),
        };
        let overrides = match &req.overrides {
            Some(o) => Some(self.check_overrides(o)?),
            None => None,
        };
        let opt = report::BuildOptions { layer: req.layer.clone(), overrides, git_commit: Some(format!("gtavi-bench {VERSION}")), ..Default::default() };
        let _ = req.t0;
        let (rep, errors) = report::report_from_run(Path::new(&req.run_dir), &req.scenario, &src, req.preset.as_deref(), req.hash_video, &opt)
            .map_err(|e| err("bad-report", e))?;
        Ok(BuiltReport { json: serde_json::to_string_pretty(&rep).unwrap_or_default(), errors })
    }
}

impl RealService {
    pub fn sysinfo_json(&self) -> String {
        serde_json::to_string_pretty(&bench_win::sysinfo::collect(None, None, true)).unwrap_or_default()
    }
}

impl RealService {
    fn with_run(&self, run_id: &str, f: impl FnOnce(&RunCtl)) -> ServiceResult<()> {
        match &*self.current.lock().unwrap() {
            Some(c) if c.id == run_id => {
                f(c);
                Ok(())
            }
            _ => Err(err("no-such-run", format!("No run {run_id} is going."))),
        }
    }
}

pub(crate) fn cache_check(state: &Value) -> ShaderCacheCheck {
    let st = state["state"].as_str().unwrap_or("unknown");
    let notes: Vec<String> = state["evidence"]["notes"].as_array().into_iter().flatten().map(vstr).collect();
    let from_play = state["evidence"]["from_play"] == true;
    let (s, message) = match st {
        "warm" if from_play => (CacheState::Warm, bench_core::playseed::WARM_MESSAGE),
        "warm" => (CacheState::Warm, "The shader cache is warm for this port build and these settings."),
        "cold" => (CacheState::Cold, "The shader cache is cold: the first minutes will stutter while pipelines are made."),
        "stale" if notes.iter().any(|n| n.starts_with("warm mark missing")) => (CacheState::Stale,
            "The shader cache's warm mark is missing: no finished first-start preload is recorded for this port executable."),
        "stale" => {
            // the notice names what differs ("warmed with upscaler fsr, this run uses dlss")
            let what: Vec<String> = state["evidence"]["mismatch"].as_array().into_iter().flatten().map(vstr).collect();
            if !what.is_empty() {
                let mut m = what.join("; ");
                m[..1].make_ascii_uppercase();
                return ShaderCacheCheck { state: CacheState::Stale, notes, message: format!("{m}: the shaders must be rebuilt by this build."), play: None, from_play: false, seed: None };
            }
            (CacheState::Stale, "The shader cache was made by another port build or with other settings.")
        }
        "partial" => {
            let w = &state["evidence"]["partial"];
            return ShaderCacheCheck { state: CacheState::Partial, notes, message: shadercache::partial_message(w), play: None, from_play: false, seed: None };
        }
        _ => (CacheState::Unknown, "The shader cache state is unknown."),
    };
    ShaderCacheCheck { state: s, message: message.into(), notes, play: None, from_play, seed: None }
}

pub(crate) fn read_json(p: &Path) -> ServiceResult<Value> {
    let t = std::fs::read_to_string(p).map_err(|e| io_err(p, e))?;
    serde_json::from_str(&t).map_err(|e| err("bad-report", format!("{} is not JSON: {e}", p.display())))
}

/// Settings that no longer exist (the tool starts the game when asked and never closes any
/// program): removed from a user's config so they can never act. Returns the names found.
pub(crate) fn drop_retired_keys(user: &mut Value) -> Vec<&'static str> {
    let mut found = vec![];
    if let Some(run) = user.get_mut("run").and_then(|r| r.as_object_mut()) {
        for k in ["allow_launch", "close_apps"] {
            if run.remove(k).is_some() {
                found.push(k);
            }
        }
    }
    found
}

#[cfg(test)]
mod retired_key_tests {
    use serde_json::json;
    /// An old config that still has the retired keys has them dropped: nothing is closed, and a
    /// `false` launch switch is not honoured.
    #[test]
    fn old_config_with_close_apps_and_allow_launch_is_ignored() {
        let mut user = json!({"run": {"allow_launch": false, "close_apps": ["firefox.exe"], "other": 1}});
        assert_eq!(super::drop_retired_keys(&mut user), vec!["allow_launch", "close_apps"]);
        assert_eq!(user, json!({"run": {"other": 1}}));
        assert!(super::drop_retired_keys(&mut json!({})).is_empty());
    }
}

/// The text without a leading UTF-8 byte-order mark.
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

#[cfg(test)]
mod bom_tests {
    #[test]
    fn a_config_with_a_bom_parses() {
        let text = "\u{feff}[run]\nfoo = true\n";
        let v = bench_core::defs::parse_toml(super::strip_bom(text)).unwrap();
        assert_eq!(v["run"]["foo"], true);
    }
}

#[cfg(test)]
mod camera_map_tests {
    use super::*;

    #[test]
    fn an_empty_config_uses_the_bundled_map_a_configured_one_wins_and_an_unknown_build_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let svc = RealService::with(d.path().join("home"), TestOptions::default());
        // no [camera] map, no game known yet: the shipped map, written under <home>\maps
        let p = svc.camera_map_for(&json!({}), None).unwrap();
        assert_eq!(p, d.path().join("home").join("maps").join(crate::maps::newest().unwrap().file));
        assert!(bench_win::camera::CameraMap::load(&p).is_ok());
        // a configured map always wins (even an empty-looking config section with a path)
        let mine = d.path().join("my-map.json");
        assert_eq!(svc.camera_map_for(&json!({"camera": {"map": mine.to_string_lossy()}}), None).unwrap(), mine);
        // a game exe of an unknown build: refused, in plain words
        let game = d.path().join("game_scarlett_master.exe");
        std::fs::write(&game, b"not the 1.0.2.1 build").unwrap();
        let why = svc.camera_map_for(&json!({"camera": {"map": ""}}), Some(&game)).unwrap_err();
        assert!(why.starts_with("No camera map for this game build"), "{why}");
        // ... unless a map is configured
        assert_eq!(svc.camera_map_for(&json!({"camera": {"map": mine.to_string_lossy()}}), Some(&game)).unwrap(), mine);
    }
}

#[cfg(test)]
mod portwatch_tests {
    use super::*;

    fn host(models: &[(&str, u64)], w: u32, h: u32) -> RealService {
        RealService::with(std::env::temp_dir().join("gtavi-bench-portwatch-unit"), TestOptions {
            portwatch_host: Some(PortwatchHost { gpus: models.iter().map(|(m, v)| (m.to_string(), Some(*v))).collect(), desktop: (Some(w), Some(h)) }),
            ..Default::default()
        })
    }

    fn effective(svc: &RealService) -> Vec<(String, String)> {
        let e = svc.effective_settings("portwatch", &Overrides::new(), None).unwrap();
        e.settings.iter().map(|s| (s.key.clone(), s.value.clone())).collect()
    }

    fn get(v: &[(String, String)], k: &str) -> String {
        v.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone()).unwrap()
    }

    #[test]
    fn portwatch_is_listed_as_a_locked_base_preset_and_cannot_be_changed() {
        let svc = host(&[("NVIDIA GeForce RTX 4080", 16384)], 3840, 2160);
        let list = svc.list_presets().unwrap();
        let p = list.iter().find(|p| p.id == "portwatch").expect("listed");
        assert_eq!((p.kind.as_str(), p.locked, p.version.as_str()), ("base", true, "1.0.0"));
        let mut ch = Overrides::new();
        ch.insert("upscaler_mode".into(), "balanced".into());
        assert_eq!(svc.effective_settings("portwatch", &ch, None).unwrap_err().code, "preset-locked");
        assert_eq!(svc.edit_custom_preset("portwatch", &ch).unwrap_err().code, "preset-locked");
    }

    #[test]
    fn portwatch_is_the_default_preset_and_listed_first() {
        let svc = host(&[("NVIDIA GeForce RTX 4080", 16384)], 3840, 2160);
        let list = svc.list_presets().unwrap();
        assert_eq!(list[0].id, "portwatch");
        assert!(list[0].default);
        assert_eq!(list.iter().filter(|p| p.default).count(), 1);
    }

    #[test]
    fn the_portwatch_refusal_is_known_before_run() {
        // a 2560x1440 desktop and a port that cannot set the resolution: no refusal any more, the
        // closest PortWatch (the desktop's 2560x1440) with the warning and the exact steps
        let svc = host(&[("NVIDIA GeForce RTX 4080", 16384)], 2560, 1440);
        let p = svc.load_preset("portwatch").unwrap();
        let r = svc.resolve(&p);
        assert_eq!(svc.portwatch_blocker(&p, &generic(), &r), None);
        let plan = svc.portwatch_check(&p, &generic(), &r).expect("checked").expect("closest, not refused");
        assert!(!plan.exact());
        let w = plan.warning().unwrap();
        // one sentence of plain words, what is used first (owner, 2026-12-05)
        assert_eq!(w, "Not exact PortWatch: output 2560x1440 instead of 3840x2160 (your desktop is 2560x1440).");
        assert!(!w.contains("never ranked") && !w.contains("PORTWATCH_CLOSEST") && !w.contains("2026"), "plain words only: {w}");
        let hint = plan.desktop_hint.as_deref().unwrap();
        assert!(hint.contains("DSR") && hint.starts_with("set your desktop to 3840x2160"), "{hint}");
        let ne = crate::dto::NotExact::of(&plan);
        assert_eq!((ne.badge.as_str(), ne.label.as_str()), ("Not exact", "PortWatch (closest)"));
        assert_eq!(ne.line, "output 2560x1440 instead of 3840x2160 (your desktop is 2560x1440)");
        // a port that sets the resolution, or a 4K desktop: nothing to say
        assert_eq!(svc.portwatch_blocker(&p, &victory(), &r), None);
        let k4 = host(&[("NVIDIA GeForce RTX 4080", 16384)], 3840, 2160);
        assert_eq!(k4.portwatch_blocker(&p, &generic(), &k4.resolve(&p)), None);
        // other presets are never checked
        let sx = svc.load_preset("series-x-default").unwrap();
        assert_eq!(svc.portwatch_blocker(&sx, &generic(), &svc.resolve(&sx)), None);
        // an unknown card: refused before Run too, without "The run was not started."
        let none = host(&[("Microsoft Basic Render Driver", 0)], 3840, 2160);
        let why = none.portwatch_blocker(&p, &generic(), &none.resolve(&p)).expect("blocked");
        assert!(why.contains("could not tell") && !why.contains("was not started"), "{why}");
    }

    #[test]
    fn the_settings_in_force_follow_the_main_graphics_card() {
        let nv = effective(&host(&[("Intel(R) UHD Graphics", 128), ("NVIDIA GeForce RTX 4080", 16384)], 3840, 2160));
        assert_eq!((get(&nv, "upscaler").as_str(), get(&nv, "upscaler_mode").as_str(), get(&nv, "output_resolution").as_str()), ("dlss", "quality", "3840x2160"));
        let amd = effective(&host(&[("AMD Radeon RX 7900 XTX", 24576)], 3840, 2160));
        assert_eq!((get(&amd, "upscaler").as_str(), get(&amd, "upscaler_mode").as_str()), ("fsr", "quality"));
        let intel = effective(&host(&[("Intel(R) Arc(TM) A770 Graphics", 16384)], 3840, 2160));
        assert_eq!((get(&intel, "upscaler").as_str(), get(&intel, "upscaler_mode").as_str()), ("xess", "ultraquality"));
        // nothing is shown as a change from the preset on any row
        let e = host(&[("AMD Radeon RX 7900 XTX", 24576)], 3840, 2160).effective_settings("portwatch", &Overrides::new(), None).unwrap();
        assert!(!e.custom && e.settings.iter().all(|s| !s.overridden), "{e:?}");
        // a preset without vendor rows is not affected by the card
        let e = host(&[("AMD Radeon RX 7900 XTX", 24576)], 3840, 2160).effective_settings("series-x-default", &Overrides::new(), None).unwrap();
        assert_eq!(e.settings.iter().find(|s| s.key == "upscaler").unwrap().value, "dlss");
    }

    fn generic() -> layers::Profile {
        layers::get_profile("generic", &Source::embedded()).unwrap()
    }
    fn victory() -> layers::Profile {
        layers::get_profile("victory", &Source::embedded()).unwrap()
    }

    #[test]
    fn the_output_check_passes_on_a_4k_desktop() {
        let svc = host(&[("NVIDIA GeForce RTX 4080", 16384)], 3840, 2160);
        let p = svc.load_preset("portwatch").unwrap();
        let r = svc.resolve(&p);
        let plan = svc.portwatch_gate(&generic(), &r).unwrap();
        assert!(plan.exact() && plan.mismatches.is_empty() && plan.note.contains("3840x2160"), "{plan:?}");
    }

    #[test]
    fn a_smaller_desktop_runs_the_closest_portwatch_for_a_port_that_cannot_set_the_resolution() {
        let svc = host(&[("NVIDIA GeForce RTX 4080", 16384)], 2560, 1440);
        let p = svc.load_preset("portwatch").unwrap();
        let r = svc.resolve(&p);
        let plan = svc.portwatch_gate(&generic(), &r).unwrap();
        assert!(!plan.exact(), "{plan:?}");
        let w = plan.warning().unwrap();
        assert!(w.contains("output 2560x1440 instead of 3840x2160") && plan.desktop_hint.as_deref().unwrap().contains("DSR") && plan.desktop_steps.as_deref().unwrap().contains("DSR") && !w.contains("never changes Windows"), "{w}");
        // a port whose menu file sets the resolution: told 3840x2160, exact whatever the desktop's size;
        // its internal resolution is checked in its log after the run (owner, 2026-12-04: "look as long
        // as internal res is good then i'm good")
        let plan = svc.portwatch_gate(&victory(), &r).unwrap();
        assert!(plan.exact() && plan.settings["output_resolution"] == "3840x2160" && plan.note.contains("internal resolution is checked in its log"), "{plan:?}");
        // AMD gets the VSR steps
        let amd = host(&[("AMD Radeon RX 7900 XTX", 24576)], 1920, 1080);
        let r = amd.resolve(&amd.load_preset("portwatch").unwrap());
        let plan = amd.portwatch_gate(&generic(), &r).unwrap();
        let w = plan.warning().unwrap();
        assert!(w.contains("output 1920x1080 instead of 3840x2160") && plan.desktop_hint.as_deref().unwrap().contains("Virtual Super Resolution") && !w.contains("DSR"), "{w}");
        // an unknown card: refused, not guessed
        let none = host(&[("Microsoft Basic Render Driver", 0)], 3840, 2160);
        let r = none.resolve(&none.load_preset("portwatch").unwrap());
        assert!(none.portwatch_gate(&generic(), &r).unwrap_err().contains("could not tell"));
    }

    fn profile(id: &str) -> layers::Profile {
        layers::get_profile(id, &Source::embedded()).unwrap()
    }

    /// An NVIDIA box with a 4K desktop, the given home (config.toml) and test option.
    fn overridden(home: &Path, option: Option<&str>) -> RealService {
        RealService::with(home.to_path_buf(), TestOptions {
            portwatch_host: Some(PortwatchHost { gpus: vec![("NVIDIA GeForce RTX 4080".into(), Some(16384))], desktop: (Some(3840), Some(2160)) }),
            gpu_vendor: option.map(String::from),
            ..Default::default()
        })
    }

    #[test]
    fn the_card_maker_override_takes_the_amd_row_and_layers_are_accepted_or_refused_by_their_upscalers() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = overridden(tmp.path(), Some("amd"));
        let f = svc.vendor_facts();
        assert_eq!((f.detected, f.used, f.override_source.as_deref()), (Some(portwatch::Vendor::Nvidia), Some(portwatch::Vendor::Amd), Some("the test option gpu_vendor")));
        assert_eq!(f.record()["overridden"], true);
        // the AMD row's settings are in force
        let e = effective(&svc);
        assert_eq!((get(&e, "upscaler").as_str(), get(&e, "upscaler_mode").as_str()), ("fsr", "quality"));
        let r = svc.resolve(&svc.load_preset("portwatch").unwrap());
        // our layer: refused with the reason, before anything starts
        let why = svc.portwatch_gate(&victory(), &r).unwrap_err();
        assert!(why.starts_with("This port (victory profile): DLSS only, needs an NVIDIA GPU."), "{why}");
        // ReVIctory, the AMD FSR 4K forks: FSR Quality, exactly
        for id in ["revictory", "victory-fsr4k"] {
            let plan = svc.portwatch_gate(&profile(id), &r).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert!(plan.exact() && plan.note.contains("FSR Quality on the AMD card") && plan.note.contains("VICTORY_FSR_4K=quality"), "{id}: {plan:?}");
        }
        // longroad runs on AMD cards, but with the game's own upscaling: no FSR, so the closest
        let plan = svc.portwatch_gate(&profile("longroad"), &r).unwrap();
        assert!(!plan.exact(), "{plan:?}");
        assert!(plan.short_line().starts_with("FSR Quality \u{2192} "), "{}", plan.short_line());
        // the plan and the settings text say it is a test override
        let text = svc.settings_text("portwatch", Some("revictory"), &Overrides::new()).unwrap();
        assert!(text.contains("TEST OVERRIDE: the graphics card maker is taken as AMD") && text.contains("AMD card: upscaler: FSR Quality"), "{text}");
        let text = svc.settings_text("portwatch", Some("victory"), &Overrides::new()).unwrap();
        assert!(text.contains("AMD card: REFUSED: This port (victory profile): DLSS only, needs an NVIDIA GPU."), "{text}");
    }

    #[test]
    fn the_card_maker_override_from_config_takes_the_intel_row_and_a_bad_value_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "[dev]\ngpu_vendor = \"intel\"\n").unwrap();
        let svc = overridden(tmp.path(), None);
        let f = svc.vendor_facts();
        assert_eq!((f.used, f.override_source.as_deref()), (Some(portwatch::Vendor::Intel), Some("[dev] gpu_vendor in config.toml")));
        let r = svc.resolve(&svc.load_preset("portwatch").unwrap());
        assert_eq!((r.settings["upscaler"].as_str(), r.settings["upscaler_mode"].as_str()), (Some("xess"), Some("ultraquality")));
        // VIctory-Intel-Arc has XeSS Ultra Quality (the output comes from the 4K desktop)
        let note = svc.portwatch_gate(&profile("victory-xess"), &r).unwrap().note;
        assert!(note.contains("XeSS Ultra Quality on the Intel card") && note.contains("VICTORY_XESS_QUALITY=ultra_quality"), "{note}");
        // VIctory-INTEL has XeSS without Ultra Quality, on its Series S profile only: the closest
        // PortWatch keeps the Series X profile (decided first), so the upscaler falls back to what
        // the port can set there (never silently: the mismatch is listed)
        let plan = svc.portwatch_gate(&profile("victory-intel"), &r).unwrap();
        assert!(!plan.exact(), "{plan:?}");
        assert!(plan.short_line().starts_with("XeSS Ultra Quality \u{2192} "), "{}", plan.short_line());
        // the test option comes before the config
        assert_eq!(overridden(tmp.path(), Some("nvidia")).vendor_facts().used, Some(portwatch::Vendor::Nvidia));
        assert!(overridden(tmp.path(), Some("nvidia")).vendor_facts().overridden(), "naming the machine's own maker is still an override");
        // a bad value is refused, not guessed
        std::fs::write(tmp.path().join("config.toml"), "[dev]\ngpu_vendor = \"matrox\"\n").unwrap();
        let svc = overridden(tmp.path(), None);
        let why = svc.portwatch_gate(&generic(), &r).unwrap_err();
        assert!(why.contains("\"matrox\" is not nvidia, amd or intel"), "{why}");
        // no override: the machine's maker, nothing recorded as overridden
        let plain = tempfile::tempdir().unwrap();
        let f = overridden(plain.path(), None).vendor_facts();
        assert_eq!((f.used, f.overridden()), (Some(portwatch::Vendor::Nvidia), false));
    }
}

#[cfg(test)]
mod stale_notice_tests {
    use super::*;

    #[test]
    fn a_stale_notice_names_what_differs() {
        let st = json!({"state": "stale", "evidence": {"notes": ["warmed with other settings (pipelines for these settings may be missing)"],
                        "mismatch": ["warmed with upscaler fsr, this run uses dlss"]}});
        let c = cache_check(&st);
        assert_eq!(c.state, CacheState::Stale);
        assert_eq!(c.message, "Warmed with upscaler fsr, this run uses dlss: the shaders must be rebuilt by this build.");
        let plain = json!({"state": "stale", "evidence": {"notes": ["made by another port executable"]}});
        assert_eq!(cache_check(&plain).message, "The shader cache was made by another port build or with other settings.");
    }
}

/// Each port's warm check against a copy of its real cache layout (the owner's cache root,
/// 2026-12-04/05: file names as the ports wrote them, sizes shrunk), through the same listing,
/// marks and classifier a run uses.
#[cfg(test)]
mod port_cache_tests {
    use super::*;

    fn profile(id: &str) -> layers::Profile {
        layers::get_profile(id, &Source::embedded()).unwrap()
    }

    struct Fx {
        _d: tempfile::TempDir,
        cache: PathBuf,
        home: PathBuf,
        exe: PathBuf,
        game: PathBuf,
    }

    /// A cache folder with `files` (relative path, bytes), a port exe, a title exe and a stamp of
    /// that exe with `warmup` (None: an older stamp without the block).
    fn fixture(name: &str, files: &[(&str, usize)], warmup: Option<Value>) -> Fx {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("cache").join(name);
        let home = d.path().join("cache").join(format!("home-{name}"));
        for (rel, n) in files {
            let p = cache.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, vec![7u8; *n]).unwrap();
        }
        std::fs::create_dir_all(cache.join("shaders")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let exe = d.path().join("port").join("target").join("release").join("port.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, format!("port {name}")).unwrap();
        let game = d.path().join("GTAVI-Game").join("game_scarlett_master.exe");
        std::fs::create_dir_all(game.parent().unwrap()).unwrap();
        std::fs::write(&game, b"title").unwrap();
        let sha = bench_win::clues::sha256_file(&exe).unwrap();
        let mut st = shadercache::stamp(&sha, &json!({}), name, "2026-12-04T16:35:18.696Z");
        if let Some(w) = warmup {
            st["warmup"] = w;
        }
        bench_win::shadercache::write_stamp(&cache, &st).unwrap();
        Fx { _d: d, cache, home, exe, game }
    }

    fn state(id: &str, fx: &Fx) -> Value {
        cache_state_for(&profile(id), Some(&fx.exe), &json!({}), &fx.cache, &fx.home, Some(&fx.game), &cache_label(&fx.cache), None)
    }

    fn done() -> Option<Value> {
        Some(json!({"complete": true, "percent": 100.0, "why": null}))
    }

    const MB: usize = 1 << 20;

    #[test]
    fn kilo_nvidia_darner_longroad_revictory_and_mandy_read_warm_from_their_own_files() {
        // kilo-nvidia (victory), cache\standard: compiled pipelines in pipelines/ and adapters/<gpu>/
        let fx = fixture("standard", &[("pipelines/known-pipelines.bin", MB), ("pipelines/host-pipelines.bin", MB),
            ("pipelines/adapters/hardware-10de-2c05-144a196e-a1/host-pipelines.bin", MB),
            ("pipelines/adapters/hardware-10de-2c05-144a196e-a1/host-pipelines.lock", 0), ("pipelines/early-pipelines.txt", 100)], done());
        let v = state("victory", &fx);
        assert_eq!(v["state"], "warm", "{v}");
        assert_eq!(v["evidence"]["path"], "<cache>/standard");
        // Darner, cache\standard-darner: only adapters/<gpu>/host-pipelines.bin (an older stamp, no warm-up block)
        let fx = fixture("standard-darner", &[("pipelines/known-pipelines.bin", MB),
            ("pipelines/adapters/hardware-10de-2c05-144a196e-a1/host-pipelines.bin", MB),
            ("pipelines/adapters/hardware-10de-2c05-144a196e-a1/host-pipelines.lock", 0), ("pipelines/slow-pipelines.txt", 10)], None);
        assert_eq!(state("darner", &fx)["state"], "warm");
        // longroad, cache\standard-longroad
        let fx = fixture("standard-longroad", &[("pipelines/known-pipelines.bin", MB), ("pipelines/host-pipelines.bin", MB),
            ("pipelines/early-pipelines.txt", 100), ("pipelines/static-samplers.txt", 10)], done());
        assert_eq!(state("longroad", &fx)["state"], "warm");
        // ReVIctory, cache\standard-revictory: per-card library and its delta
        let fx = fixture("standard-revictory", &[("pipelines/known-pipelines.bin", MB), ("pipelines/host-pipelines-10de-2c05.bin", MB),
            ("pipelines/host-pipelines-10de-2c05-delta.bin", 10), ("pipelines/warm-done.txt", 10)], done());
        assert_eq!(state("revictory", &fx)["state"], "warm");
        // mandy (leonida), cache\standard-leonida: now checked by its files (it had no [shader_cache])
        let fx = fixture("standard-leonida", &[("pipelines/known-pipelines.bin", MB), ("pipelines/host-pipelines.bin", MB),
            ("pipelines/early-pipelines.txt", 100)], done());
        let v = state("leonida", &fx);
        assert_eq!(v["state"], "warm", "{v}");
        assert_eq!(v["evidence"]["layer_files"]["compiled_pipeline_files"], 1);
        // ... and a mandy cache whose library is gone is no longer called warm by its stamp alone
        let fx = fixture("standard-leonida", &[("pipelines/known-pipelines.bin", 2 * MB)], done());
        assert_eq!(state("leonida", &fx)["state"], "stale");
    }

    #[test]
    fn hitman_v7_warm_without_compiled_pipelines() {
        // cache\standard-hitman-v7: the tool starts it with VICTORY_LIBRARY_SAVE=0 (no library on disk)
        let fx = fixture("standard-hitman-v7", &[("pipelines/known-pipelines.bin", MB), ("pipelines/known-shaders.bin", MB),
            ("pipelines/slow-pipelines.txt", 10), ("pipelines/warm-bad.txt", 0), ("pipelines/warm-done.txt", 10)], done());
        let v = state("hitman-v7", &fx);
        assert_eq!(v["state"], "warm", "{v}");
        let fx = fixture("standard-hitman-v7", &[("pipelines/known-pipelines.bin", MB), ("pipelines/known-shaders.bin", MB)],
            Some(json!({"complete": false, "percent": 99.0, "why": "the world was not reached (the process exited)"})));
        assert_eq!(state("hitman-v7", &fx)["state"], "partial");
    }

    #[test]
    fn arbor_locked_is_warm_by_its_own_preload_mark() {
        // Arbor-mix's locked build after its preload: the stamp says the warm-up stopped at 1 %
        let fx = fixture("standard-victory-locked", &[("pipelines/known-pipelines.bin", 3 * MB), ("pipelines/host-pipelines.bin", MB),
            ("pipelines/adapters/hardware-10de-2c05-144a196e-a1/host-pipelines.bin", MB)],
            Some(json!({"complete": false, "percent": 1.0, "why": "no frame from the port before the world-entry timeout"})));
        // no mark yet: partial by its stamp (1.0.13: Bench writes the mark before the launch, so the
        // port no longer preloads first)
        let v = state("victory-locked", &fx);
        assert_eq!(v["state"], "partial", "{v}");
        assert_eq!(v["evidence"]["layer_files"]["preload_mark_for_this_exe"], "missing");
        assert!(!cache_check(&v).message.contains("The port preloads its shaders"), "{}", cache_check(&v).message);
        // the mark the port writes: <home>/localappdata/victory/preloaded/<key>, holding the book's size
        let marks = fx.home.join("localappdata").join("victory").join("preloaded");
        std::fs::create_dir_all(&marks).unwrap();
        let key = bench_win::shadercache::arbor_preload_key(&fx.exe, &fx.game, &fx.cache).unwrap();
        std::fs::write(marks.join(&key), format!("{}\r\n", 3 * MB)).unwrap();
        let v = state("victory-locked", &fx);
        assert_eq!(v["state"], "warm", "{v}");
        assert_eq!(cache_check(&v).state, CacheState::Warm);
        // the book grew by 5 %: the port would preload again, but Bench rewrites the mark first;
        // the stamp's unfinished warm-up decides
        std::fs::write(fx.cache.join("pipelines/known-pipelines.bin"), vec![7u8; 3 * MB + 3 * MB / 20]).unwrap();
        let v = state("victory-locked", &fx);
        assert_eq!((v["state"].as_str(), v["evidence"]["layer_files"]["preload_mark_for_this_exe"].as_str()), (Some("partial"), Some("outdated")));
        assert!(!cache_check(&v).message.contains("grew by 5 %"), "{}", cache_check(&v).message);
        // a mark Bench wrote (to skip the port's full preload) is no finished preload: not warm
        let w = bench_win::shadercache::write_arbor_preload_mark(&marks, &fx.exe, &fx.game, &fx.cache, &[], "t").unwrap();
        assert!(w.written);
        let v = state("victory-locked", &fx);
        assert_eq!((v["state"].as_str(), v["evidence"]["layer_files"]["preload_mark_for_this_exe"].as_str()), (Some("partial"), Some("match")));
        assert_eq!(v["evidence"]["layer_files"]["preload_mark_by_bench"], true);
        // the plan line reads it and writes nothing
        let line = shadercache::preload_skip_line(Some(&bench_win::shadercache::arbor_preload_mark(&marks, &fx.exe, &fx.game, &fx.cache)), "M");
        assert!(line.starts_with("the port's own full preload is skipped"), "{line}");
        // the reference profile (a locked exe detected as `victory` by an older tool) never looks for it
        assert_eq!(state("victory", &fx)["evidence"]["layer_files"].get("preload_mark_for_this_exe"), None);
    }

    /// An NVIDIA box with a 3840x2160 desktop (PortWatch asks DLSS Quality there).
    fn nvidia_4k(home: &Path) -> RealService {
        RealService::with(home.to_path_buf(), TestOptions {
            portwatch_host: Some(PortwatchHost { gpus: vec![("NVIDIA GeForce RTX 4080".into(), Some(16384))], desktop: (Some(3840), Some(2160)) }),
            ..Default::default()
        })
    }

    /// ReVIctory's cache warmed by a PortWatch run, stamped as the run stamps it (`ctx.settings`):
    /// the settings in `stamped`.
    fn revictory_warmed(stamped: &IndexMap<String, Value>) -> Fx {
        let fx = fixture("standard-revictory", &[("pipelines/known-pipelines.bin", MB), ("pipelines/host-pipelines-10de-2c05.bin", MB),
            ("pipelines/warm-done.txt", 10)], done());
        let sha = bench_win::clues::sha256_file(&fx.exe).unwrap();
        let mut st = shadercache::stamp(&sha, &json!(stamped), "revictory", "2026-12-06T04:15:11.018Z");
        st["warmup"] = done().unwrap();
        bench_win::shadercache::write_stamp(&fx.cache, &st).unwrap();
        fx
    }

    fn state_with(id: &str, fx: &Fx, settings: &IndexMap<String, Value>) -> Value {
        cache_state_for(&profile(id), Some(&fx.exe), &json!(settings), &fx.cache, &fx.home, Some(&fx.game), &cache_label(&fx.cache), None)
    }

    #[test]
    fn a_portwatch_run_on_an_fsr_only_port_leaves_its_cache_warm_for_the_next_plan() {
        // 1.0.21 on ReVIctory: PortWatch asks DLSS Quality, the port has FSR only, the run used FSR
        // Quality (closest) and stamped it; the plan then compared the stamp with the preset's DLSS
        // and called the cache stale, so every run asked for the warm-up again
        let tmp = tempfile::tempdir().unwrap();
        let svc = nvidia_4k(tmp.path());
        let preset = svc.load_preset("portwatch").unwrap();
        let asked = svc.resolve(&preset).settings;
        assert_eq!(asked["upscaler"], "dlss");
        let rs = svc.run_settings(&preset, &profile("revictory"), None);
        let run = rs.resolved.settings.clone();
        assert_eq!((run["upscaler"].as_str(), run["upscaler_mode"].as_str()), (Some("fsr"), Some("quality")), "{run:?}");
        assert!(rs.pw_plan.as_ref().is_some_and(|p| !p.exact()) && rs.pw_unmatched.is_none(), "{:?}", rs.pw_plan);
        let fx = revictory_warmed(&run);
        // judged against the run's effective settings: warm
        let v = state_with("revictory", &fx, &run);
        assert_eq!(v["state"], "warm", "{v}");
        assert_eq!(v["evidence"]["settings_match"], "match", "{v}");
        assert_eq!(cache_check(&v).state, CacheState::Warm);
        // the same settings again, computed a second time (the plan, then the run): identical
        assert_eq!(svc.run_settings(&preset, &profile("revictory"), None).resolved.settings, run);
        // the old judgement (the preset's own DLSS) is what called it stale
        let old = state_with("revictory", &fx, &asked);
        assert_eq!(old["state"], "stale", "{old}");
    }

    #[test]
    fn a_cache_warmed_with_other_effective_settings_stays_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = nvidia_4k(tmp.path());
        let preset = svc.load_preset("portwatch").unwrap();
        let run = svc.run_settings(&preset, &profile("revictory"), None).resolved.settings;
        // warmed with FSR Balanced (another preset): this run's FSR Quality needs other pipelines
        let mut other = run.clone();
        other.insert("upscaler_mode".into(), json!("balanced"));
        let fx = revictory_warmed(&other);
        let v = state_with("revictory", &fx, &run);
        assert_eq!(v["state"], "stale", "{v}");
        assert_eq!(v["evidence"]["settings_match"], "mismatch", "{v}");
        let c = cache_check(&v);
        assert_eq!(c.state, CacheState::Stale);
        assert!(c.message.contains("upscaler mode balanced, this run uses quality"), "{}", c.message);
        // and another output resolution, ray tracing or frame generation: stale too
        for (k, val) in [("output_resolution", json!("2560x1440")), ("ray_tracing", json!("on")), ("framegen", json!("on"))] {
            let mut other = run.clone();
            other.insert(k.into(), val);
            let fx = revictory_warmed(&other);
            assert_eq!(state_with("revictory", &fx, &run)["state"], "stale", "{k}");
        }
    }

    #[test]
    fn a_setting_whose_runtime_is_missing_is_not_passed() {
        // mandy (Leonida) without DLSS files: LEONIDA_DLSS_QUALITY=quality was still passed
        let p = profile("leonida");
        let set: IndexMap<String, Value> = [("upscaler", json!("dlss")), ("upscaler_mode", json!("quality")), ("output_resolution", json!("3840x2160"))]
            .into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        let exe = r"C:\Users\Alex\mandy\d3d12\target\diag\leonida.exe";
        let rt = layers::find_runtime(&p, &set, exe, &|_| None, &|_| false);
        let (keys, why) = runtime_less(&p, &set, rt.as_ref());
        assert_eq!(keys, vec!["upscaler".to_string(), "upscaler_mode".to_string()]);
        let why = why.expect("the reason");
        assert!(why.contains("DLSS is unavailable for this port build") && why.ends_with("DLSS_UNAVAILABLE)"), "{why}");
        let mut left = set.clone();
        for k in &keys {
            left.shift_remove(k);
        }
        let paths = layers::LaunchPaths { layer_exe: exe, game_exe: "g.exe", run_dir: "r", cache_dir: "c", save_dir: None, home_dir: None };
        let lp = layers::launch_plan(&p, &left, &paths, None);
        assert!(!lp.env.keys().any(|k| k.contains("DLSS_QUALITY")), "{:?}", lp.env);
        // DLSS files found: nothing is left out
        let found = layers::find_runtime(&p, &set, exe, &|_| None, &|_| true);
        assert_eq!(runtime_less(&p, &set, found.as_ref()), (vec![], None));
        // FSR or none asked: DLSS not wanted, nothing left out
        let mut fsr = set.clone();
        fsr.insert("upscaler".into(), json!("none"));
        let rt = layers::find_runtime(&p, &fsr, exe, &|_| None, &|_| false);
        assert_eq!(runtime_less(&p, &fsr, rt.as_ref()).0, Vec::<String>::new());
    }
}

/// 1.0.25: the memory floor of 1.0.22 to 1.0.24 is gone; a config.toml that still sets it loads
/// with no error and the key is ignored.
#[cfg(test)]
mod removed_key_tests {
    use super::*;

    #[test]
    fn a_config_with_the_removed_memory_floor_loads_without_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "[memory]\ncommit_floor_mib = 1024\n\n[collectors]\npretest_seconds = 3\n").unwrap();
        let svc = RealService::with(tmp.path().to_path_buf(), TestOptions::default());
        let cfg = svc.tool_config();
        assert!(cfg.get("config_error").is_none(), "{cfg}");
        assert_eq!(cfg["collectors"]["pretest_seconds"], 3, "the rest of the file is in effect");
    }
}
