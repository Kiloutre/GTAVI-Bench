// SPDX-License-Identifier: GPL-3.0-or-later
//! Data passed between the UI, the CLI and the [`crate::service::Service`].
//!
//! Every type serializes to camelCase JSON; the UI (`app/ui/*.js`) reads exactly these field names.
//! Enumerations serialize as lower-case strings (`"supported"`, `"cold"`, ...).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// An error the UI can show as is: `code` is stable (for logic), `message` is one sentence for people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceError {
    pub code: String,
    pub message: String,
}

impl ServiceError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for ServiceError {}

pub type ServiceResult<T> = Result<T, ServiceError>;

// ---------------------------------------------------------------- port detection

/// What the picked path is: a built layer, a source tree, or nothing usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayerKind {
    Build,
    Source,
    Missing,
}

/// The status pill: green Supported, amber Partial, red Unsupported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SupportLevel {
    Supported,
    Partial,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityState {
    Works,
    Degraded,
    Missing,
}

/// One row of the port's capability list (the Details disclosure).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub name: String,
    pub state: CapabilityState,
    /// What it means for a run, e.g. "the report is flagged NO_FRAME_LOG".
    pub note: String,
}

/// The indicator under the port field. `reasons` holds one-line reasons (first one shown inline).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Support {
    pub level: SupportLevel,
    pub reasons: Vec<String>,
    /// A built executable to use instead (source trees): shown as "Use <path> instead".
    pub suggestion: Option<String>,
    /// Shown with a "Run with elevated privileges" button beside the reasons (the one-line why):
    /// this account may not read present events and the port logs no frames. None: no button.
    #[serde(default)]
    pub elevate: Option<String>,
}

/// The detected port profile. Read-only: the user never picks a profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerDetection {
    pub path: String,
    pub kind: LayerKind,
    pub exe: Option<String>,
    pub profile_id: String,
    pub profile_title: String,
    /// Family name shown to people, e.g. "VIctory".
    pub family: String,
    pub confidence: Confidence,
    pub score: i32,
    /// The profile's own status word (ready, partial, unverified, stub, ...).
    pub profile_status: String,
    pub support: Support,
    pub capabilities: Vec<Capability>,
    /// Build facts for Details ("Executable: victory.exe", "Build id: ...").
    pub facts: Vec<String>,
    /// Detection clues found (Details, "Clues found").
    pub evidence: Vec<String>,
}

// ---------------------------------------------------------------- game folder

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameFolderCheck {
    pub path: String,
    pub ok: bool,
    pub exe: Option<String>,
    /// One line, shown inline under the field (problem when `ok` is false, else e.g. the build).
    pub message: String,
}

// ---------------------------------------------------------------- presets and settings

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetInfo {
    pub id: String,
    pub version: String,
    pub title: String,
    pub description: String,
    /// The preset every check run uses.
    pub default: bool,
    /// "base" (built in, locked), "custom" (made from a base preset, editable) or "local" (a
    /// definitions-folder file; edit the file itself).
    #[serde(default = "kind_base")]
    pub kind: String,
    /// Base presets are locked: their settings never change.
    #[serde(default)]
    pub locked: bool,
    /// SHA-256 of the canonical settings (docs/DESIGN.md, "Presets").
    #[serde(default)]
    pub settings_hash: String,
    /// A custom preset's origin.
    #[serde(default)]
    pub based_on: Option<BasedOn>,
}

fn kind_base() -> String {
    "base".into()
}

/// The base preset a custom preset was made from, as it was then.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BasedOn {
    pub name: String,
    pub version: String,
    pub settings_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingKind {
    Choice,
    Integer,
}

/// One abstract benchmark setting (the Python `settings.SETTINGS` table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingSpec {
    pub key: String,
    pub label: String,
    pub help: String,
    pub kind: SettingKind,
    /// Allowed values for `Choice`; empty for `Integer` (integer >= 0).
    pub choices: Vec<String>,
}

/// Per-setting overrides on top of the preset: key -> value, as text (integers as decimal).
pub type Overrides = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveSetting {
    pub key: String,
    pub label: String,
    pub preset_value: String,
    pub value: String,
    pub overridden: bool,
    /// False when the detected port cannot apply this setting (the run flags it).
    pub supported_by_layer: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveSettings {
    pub preset_id: String,
    pub preset_version: String,
    pub settings: Vec<EffectiveSetting>,
    /// True for a custom preset (the "custom" badge); `presetValue`/`overridden` then compare with
    /// the base preset it was made from.
    pub custom: bool,
    /// "base", "custom" or "local" (see [`PresetInfo::kind`]).
    #[serde(default = "kind_base")]
    pub kind: String,
    #[serde(default)]
    pub settings_hash: String,
    #[serde(default)]
    pub based_on: Option<BasedOn>,
    /// One line: "Series X profile, 2560x1440, DLSS quality" plus overridden values.
    pub summary: String,
    /// Why a run with this preset on the given layer can't start, known before Run (the PortWatch
    /// checks: the desktop must be 3840x2160 unless the port sets the resolution, the port must
    /// set the upscaler asked for). The launcher shows it under the preset and greys Run out.
    /// None: nothing found, or no port given.
    #[serde(default)]
    pub run_blocker: Option<String>,
    /// The port can't apply the PortWatch row exactly: the run uses the closest settings. The
    /// launcher shows the "Not exact" badge next to the preset and the warning under it; Run stays
    /// enabled. None: the exact PortWatch, another preset, or no port given.
    #[serde(default)]
    pub not_exact: Option<NotExact>,
}

/// Closest PortWatch (owner, 2026-12-04): the badge, the warning and the settings that differ.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotExact {
    /// The preset's name for such a run: "PortWatch (closest)".
    pub label: String,
    /// The badge's words: "Not exact".
    pub badge: String,
    /// The badge's hover text: every mismatch on its own line.
    pub title: String,
    /// The mismatches in one line of plain words: "FSR Quality instead of DLSS Quality (this port has no DLSS); output 2560x1440 instead of 3840x2160 (your desktop is 2560x1440)".
    pub line: String,
    /// The warning shown under the preset, one sentence of plain words: "Not exact PortWatch: " and the mismatches.
    pub warning: String,
    /// One line on how to run it exactly ("set your desktop to 3840x2160 (...), then run."), when there is a way.
    #[serde(default)]
    pub exact_hint: Option<String>,
    /// The numbered steps behind the hint, shown only after the user asks ("How?").
    #[serde(default)]
    pub steps: Option<String>,
    pub mismatches: Vec<bench_core::portwatch::Mismatch>,
}

impl NotExact {
    pub fn from_mismatches(ms: &[bench_core::portwatch::Mismatch], warning: String) -> NotExact {
        use bench_core::portwatch as pw;
        NotExact { label: pw::CLOSEST_LABEL.into(), badge: pw::NOT_EXACT.into(), title: pw::badge_title(ms), line: pw::words_line(ms),
                   warning, exact_hint: None, steps: None, mismatches: ms.to_vec() }
    }
    pub fn of(plan: &bench_core::portwatch::Plan) -> NotExact {
        let mut ne = NotExact::from_mismatches(&plan.mismatches, plan.warning().unwrap_or_default());
        ne.exact_hint = plan.desktop_hint.clone();
        ne.steps = plan.desktop_steps.clone();
        ne
    }
}

// ---------------------------------------------------------------- shader cache

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheState {
    Warm,
    Cold,
    Stale,
    /// Content from a warm-up that did not reach its end (or that no stamp vouches for).
    Partial,
    Unknown,
}

/// What a run would start (`GTAVI-Bench launch` without `--run` prints it).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchPreview {
    /// Readable lines: command, folder, variables, files, isolation, camera.
    pub lines: Vec<String>,
    /// Reasons the run would be refused (shown as "cannot run yet").
    pub blockers: Vec<String>,
}

/// A warning Bench knows before the launch (the launcher shows them before Run and on its
/// confirm; the run screen shows the same words from the start): `code` names it
/// (PORTWATCH_CLOSEST, SETTINGS_SKIPPED, PRESS_A_YOURSELF, NO_FRAME_TIMES, CACHE_NOT_WARM, ...),
/// `text` is the sentence shown. `blocks`: a refusal, not a warning (CAMERA_NOT_PINNED: the camera
/// can't be pinned, owner 2026-12-05): Run is disabled with `text` as its reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PlanWarning {
    pub code: String,
    pub text: String,
    #[serde(default)]
    pub blocks: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShaderCacheCheck {
    pub state: CacheState,
    pub message: String,
    pub notes: Vec<String>,
    /// The owner's play cache this Bench cache (not warm) can be seeded from (docs/DESIGN.md,
    /// "Seed from the play cache"); None: none found, or seeding does not apply.
    #[serde(default)]
    pub play: Option<PlayCacheOffer>,
    /// The cache reads warm because it was copied from the play cache (no run has used it yet).
    #[serde(default)]
    pub from_play: bool,
}

/// A play cache a cold, stale or partial Bench cache can be seeded from (read only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PlayCacheOffer {
    pub source: String,
    pub files: u64,
    pub bytes: u64,
    /// true: same shader translator, everything is copied; false: another port build, only the
    /// pipeline list is copied (the port recompiles from it); None: not known (the list only)
    pub same_build: Option<bool>,
    /// "all" or "book"
    pub what: String,
}

/// The copy's progress (event `play-seed-progress`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PlaySeedProgress {
    pub done_bytes: u64,
    pub total_bytes: u64,
}

/// What `seed_play_cache` did, and the cache check after it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaySeedResult {
    pub ok: bool,
    pub message: String,
    pub copied_files: u64,
    pub copied_bytes: u64,
    /// files left out (unreadable, or changed while copied)
    pub skipped: u64,
    pub seconds: f64,
    pub cache: ShaderCacheCheck,
}

// ---------------------------------------------------------------- runs

/// What to do about a cache that is not warm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WarmupMode {
    /// Ask when Run is clicked (UI) / refuse without --warmup or --no-warmup (CLI), only when the
    /// cache's state is unknown: a cold or stale cache always gets the warm-up pass first.
    #[default]
    Ask,
    /// Formerly "warm up first" (a separate warm-up pass). Run never warms by itself any more
    /// (owner, 2026-12-04): this now asks, like `Ask`.
    Warm,
    /// Run anyway (CLI --no-warmup): measure with no warm-up whatever the cache state; the report
    /// flags a cache that is not warm (`runner::warmup_decision`).
    Proceed,
    /// Only the warm-up pass, whatever the cache state, then stop: no measured pass, no measured
    /// report ("Warm up shaders" in the launcher, `--warmup-only` in the CLI). A run request
    /// choice, not a saved setting.
    Only,
    /// "Warm shaders and run" (owner, 2026-12-04; the launcher's button, the not-warm warning's
    /// first answer, `--warm-and-run` in the CLI): the warm-up (the port's precompile when it has
    /// one, then the route through every shot, not measured), then, in the same game process
    /// without closing or relaunching it, back to the route's start and the measured pass. Whatever
    /// the cache state. The report says the measured pass followed a warm-up in the same process.
    #[serde(rename = "warm-then-measure")]
    WarmThenMeasure,
    /// "Run anyway" in the not-warm warning (owner, 2026-12-04), confirmed by the user: no warm-up
    /// even when the cache is not warm; shaders compile during the measured route and the report
    /// flags SHADER_CACHE_NOT_WARM. A run request choice, not a saved setting.
    Anyway,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRequest {
    pub layer_path: String,
    pub game_path: String,
    pub preset_id: String,
    #[serde(default)]
    pub overrides: Overrides,
    pub output_dir: String,
    #[serde(default = "yes")]
    pub overlay: bool,
    /// Record the game window's video (Windows Graphics Capture; `[video] enabled`).
    #[serde(default = "yes")]
    pub video: bool,
    /// "Produce evidence screenshot" (owner, 2026-12-05; on by default): one screenshot of the
    /// path's evidence shot, at the run's output resolution, beside the HTML.
    #[serde(default = "yes")]
    pub evidence_screenshot: bool,
    /// The decision for this run: `Warm` = warm up first, `Proceed` = run anyway.
    #[serde(default)]
    pub warmup: WarmupMode,
    /// "Short run" (owner, 2026-12-05; off by default, CLI `--short`): only the short set's 4 of the
    /// path's 10 shots, measured and warmed; compared only with other short runs.
    #[serde(default)]
    pub short_run: bool,
    #[serde(default)]
    pub advanced: AdvancedSettings,
    /// The port's own switches for this run (`launch --port-env KEY=VALUE`): environment variables
    /// with the profile's prefix (`LONGROAD_...`), set after the inherited ones are scrubbed, for a
    /// developer comparing a port's switches. Never saved; a run with any is flagged
    /// PORT_SWITCHES_SET (the port did not run as it ships).
    #[serde(default)]
    pub port_env: Overrides,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunPhase {
    Preflight,
    Launching,
    Loading,
    Warmup,
    Settling,
    Measuring,
    Closing,
    Reporting,
}

/// One progress event (Tauri event `run-progress`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunProgress {
    pub run_id: String,
    pub phase: RunPhase,
    pub phase_label: String,
    /// A second line under the phase, e.g. "checking the computer".
    pub detail: Option<String>,
    /// 0-based index into [`crate::service::Service::shots`] while measuring.
    pub shot_index: Option<u32>,
    pub shot_count: u32,
    /// Fraction of the measured timeline, 0..1 (None outside measuring: the bar is indeterminate).
    pub progress: Option<f64>,
    /// Seconds until the test ends (measuring only).
    pub ends_in_s: Option<f64>,
    /// Seconds before a wait (world entry, readiness) gives up.
    pub wait_left_s: Option<f64>,
    pub elapsed_s: f64,
    pub frame_time_ms: Option<f64>,
    pub private_commit_gib: Option<f64>,
    pub working_set_gib: Option<f64>,
    pub warnings: Vec<String>,
    /// The status in labelled lines (header, TOTAL TIME LEFT, details, live status, warnings):
    /// the very lines the in-game overlay draws ([`bench_core::status::overlay_lines`]).
    #[serde(default)]
    pub lines: Vec<bench_core::status::Line>,
    /// A warm-up pass in the world: the shader warm-up's share done, 0..1 (the run screen's bar;
    /// the percentage and time left are in `lines`).
    #[serde(default)]
    pub warmup_fraction: Option<f64>,
    /// "Warm shaders and run": the one overall bar, 0..1, from the start to the end of the run
    /// (precompile 0-33 %, warm-up route 33-66 %, measured 66-100 %; without a precompile, warm-up
    /// 0-50 %, measured 50-100 %). None for other runs.
    #[serde(default)]
    pub overall_fraction: Option<f64>,
    /// The average fps of each shot so far (measured pass only; empty otherwise): live for the
    /// shot being measured, final for the finished ones (every event repeats them), None for shots
    /// not reached. The run screen's bars show them under each shot.
    #[serde(default)]
    pub shot_fps: Vec<Option<f64>>,
    /// Per shot, with `shot_fps`: true when its value comes from the port's 5 s averages only
    /// (no frame times of the shot's own frames): the run screen shows it with "≈".
    #[serde(default)]
    pub shot_fps_approx: Vec<bool>,
    /// Each shot's planned measured length in seconds (the bars' widths); empty when unknown.
    #[serde(default)]
    pub shot_len_s: Vec<f64>,
    /// How far the shot being measured is, 0..1 (None outside a measured shot).
    #[serde(default)]
    pub shot_progress: Option<f64>,
}

/// One shot of the scenario (for the run view's shot list).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShotInfo {
    pub id: String,
    /// indoor | outdoor
    pub area: String,
    /// static | moving
    pub camera: String,
}

/// A named set of the path's shots (the short run): what the launcher's checkbox says and how long
/// its timed part is against the full run's (from the path's own segments).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShotSetInfo {
    /// "short"
    pub id: String,
    /// "Short run"
    pub title: String,
    /// The checkbox: "Short run: 4 of the 10 scenes".
    pub label: String,
    /// The line under it: the scenes it measures, and that it compares only with other short runs.
    pub hint: String,
    /// The shot ids it measures, in the path's order.
    pub shots: Vec<String>,
    /// How many shots the full run measures.
    pub of: u32,
    /// The set's timed part (pin offset and its segments: settles, transitions, measured shots), s.
    pub timeline_s: f64,
    /// The full run's.
    pub full_timeline_s: f64,
}

impl ShotSetInfo {
    /// From the path with the set applied (`set_path`) and the full path.
    pub fn of(set_path: &serde_json::Value, full_path: &serde_json::Value) -> ShotSetInfo {
        let set = &set_path["shot_set"];
        let s = |k: &str| set[k].as_str().unwrap_or("").to_string();
        let timed = |p: &serde_json::Value| p["timing"]["world_entry_to_pin_s"].as_f64().unwrap_or(0.0)
            + bench_core::defs::plan(p).last().map(|e| e.end).unwrap_or(0.0);
        let shots: Vec<String> = set["shots"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
        let of = set["of"].as_u64().unwrap_or(0) as u32;
        let title = s("title");
        ShotSetInfo {
            label: Some(s("label")).filter(|l| !l.is_empty()).unwrap_or_else(|| format!("{title}: {} of the {of} scenes", shots.len())),
            hint: s("hint"),
            id: s("id"), title, shots, of,
            timeline_s: (timed(set_path) * 10.0).round() / 10.0,
            full_timeline_s: (timed(full_path) * 10.0).round() / 10.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShotResult {
    pub name: String,
    /// False when a shot is not valid (scene not ready, hitches beyond the limit, ...).
    pub valid: bool,
    pub frame_time_median_ms: f64,
    pub frame_time_p95_ms: f64,
    pub frame_time_p99_ms: f64,
    pub fps_mean: f64,
    pub flags: Vec<String>,
}

/// The end of a run (Tauri event `run-finished`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub run_id: String,
    pub status: RunStatus,
    pub message: String,
    pub run_folder: Option<String>,
    pub report_path: Option<String>,
    pub shots: Vec<ShotResult>,
    pub private_commit_peak_gib: Option<f64>,
    pub working_set_peak_gib: Option<f64>,
    pub flags: Vec<String>,
    /// Every warning with its reason, "CODE: detail" (owner, 2026-12-05: no stealth invalidation),
    /// for the results screen; `flags` keeps the bare codes.
    #[serde(default)]
    pub flag_details: Vec<String>,
    /// Loading, apart from the shots: each phase's time and its main figures (report `run.loading`).
    #[serde(default)]
    pub loading: Vec<LoadingPhase>,
    /// The shader cache state at launch ("warm", "stale", "cold"): load times compare only between equal states.
    #[serde(default)]
    pub loading_cache: Option<String>,
    /// The run's one file, result image and score (docs/DESIGN.md, "One file per run").
    #[serde(default)]
    pub result: Option<RunFiles>,
    /// A closest-PortWatch run: the "Not exact" badge next to the result's title, with the mismatches.
    #[serde(default)]
    pub not_exact: Option<NotExact>,
}

/// One loading phase on the results screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadingPhase {
    pub label: String,
    /// None: not measured (`detail` says why).
    pub seconds: Option<f64>,
    pub detail: String,
}

/// The files at the top of a run folder, and the score shown on the results screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RunFiles {
    /// `<base>.html`: the self-contained report (the report embedded)
    pub html_path: Option<String>,
    /// `<base>.png`: the result image
    pub image_path: Option<String>,
    /// `<base>-mosaic.jpg` when the stills mosaic was on
    pub mosaic_path: Option<String>,
    /// data/ is still there (raw data kept, or only the video)
    pub raw_kept: bool,
    /// what happened to data/ and why
    pub raw_note: String,
    /// the score and key numbers in plain words
    pub display: Option<bench_core::score::Display>,
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunHandle {
    pub run_id: String,
    pub run_folder: String,
}

// ---------------------------------------------------------------- updates

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateStatus {
    Disabled,
    Current,
    Available,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Prerelease,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub status: UpdateStatus,
    pub current: String,
    pub latest: Option<String>,
    pub message: String,
    pub url: Option<String>,
}

/// The result of installing an update (the exe is replaced; a restart uses it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstall {
    pub message: String,
    /// The new exe is in place: offer "Restart now".
    pub restart_required: bool,
    pub version: Option<String>,
}

// ---------------------------------------------------------------- user config

/// The Settings view's advanced block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AdvancedSettings {
    /// Kept for saved configs only. It never warms shaders (owner, 2026-12-04: Run never warms by
    /// itself): the launcher no longer shows it and always asks about a cache that is not warm; the
    /// CLI honours a saved `proceed` (run anyway) and treats anything else as asking.
    pub warmup: WarmupMode,
    /// Empty: PresentMon not used.
    pub presentmon_path: String,
    /// Hide the overlay while a shot is measured (off by default).
    pub overlay_hide_during_measurement: bool,
    /// Play a sound when a test ends.
    pub sound_at_end: bool,
    /// "owner/name" of the GitHub repository whose Releases carry the tool; empty: updates off.
    pub update_repo: String,
    /// World entry to ready, seconds.
    pub readiness_timeout_s: u32,
    pub update_channel: UpdateChannel,
    /// Keep the raw files (data/) after the run's HTML is written (`[output] keep_raw`, `--keep-raw`).
    pub keep_raw: bool,
    /// "Save a mosaic of the shots' pictures" (owner, 2026-12-05: on by default, in the launcher's
    /// main view): write `<base>-mosaic.jpg` of the shots' stills after the run (`[output]
    /// stills_mosaic`, `--no-mosaic`). A new key: the Advanced checkbox it replaces was saved as
    /// `stillsMosaic` while it was off by default, so that old value is a default, not a choice,
    /// and is ignored (the key is not read any more).
    pub mosaic: bool,
    /// Retired in 1.0.13 (owner, 2026-12-05: "for all layers: never build all shaders"): an old
    /// saved "Precompile every shader of the game first" is read and ignored; no port builds its
    /// whole pipeline book through Bench (the plan says so when it is still set).
    #[serde(default)]
    pub full_preload: bool,
    /// "Preload jobs" (`[prewarm] preload_jobs`, `--preload-jobs`): threads and processes for the
    /// port's own shader preload (its switch, e.g. VICTORY_PRELOAD_JOBS). 0: automatic (your own
    /// variable if set, else half the logical processors, at least 2; bench_core::preloadcap).
    #[serde(default)]
    pub preload_jobs: u32,
    /// "Don't show again" on the soft administrator banner (a port with its own frame log):
    /// the launcher stops offering it. The strong banner (no frame log) can't be hidden.
    #[serde(default)]
    pub hide_elevate_offer: bool,
    /// The user's own layer names, by exe sha-256 (the launcher's "Port name" field; also
    /// `[layer_names]` in config.toml). The result image and the report show it first.
    #[serde(default)]
    pub layer_names: std::collections::BTreeMap<String, String>,
}

impl Default for AdvancedSettings {
    fn default() -> Self {
        Self {
            warmup: WarmupMode::Ask,
            presentmon_path: String::new(),
            overlay_hide_during_measurement: false,
            sound_at_end: false,
            update_repo: String::new(),
            readiness_timeout_s: 360,
            update_channel: UpdateChannel::Stable,
            keep_raw: false,
            mosaic: true,
            full_preload: false,
            preload_jobs: 0,
            hide_elevate_offer: false,
            layer_names: Default::default(),
        }
    }
}

/// The remembered choices (`%LOCALAPPDATA%\GTAVI-Bench\app\app-config.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserConfig {
    pub layer_path: String,
    pub game_path: String,
    pub preset_id: String,
    pub overrides: Overrides,
    /// Empty: the default (Documents\GTAVI-Bench).
    pub output_dir: String,
    pub overlay: bool,
    pub video: bool,
    /// "Produce evidence screenshot" in the main menu (on by default).
    pub evidence_screenshot: bool,
    /// "Short run: 4 of the 10 scenes" in the main menu (off by default).
    pub short_run: bool,
    pub advanced: AdvancedSettings,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            layer_path: String::new(),
            game_path: String::new(),
            preset_id: String::new(),
            overrides: Overrides::new(),
            output_dir: String::new(),
            overlay: true,
            video: false,
            evidence_screenshot: true,
            short_run: false,
            advanced: AdvancedSettings::default(),
        }
    }
}

/// Paths and defaults the UI shows before anything is chosen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
    pub default_output_dir: String,
    pub config_path: String,
    /// "mock" until the integrator swaps in the real implementation.
    pub service: String,
    /// This instance runs elevated (the window title says "(elevated)").
    #[serde(default)]
    pub elevated: bool,
    /// An elevated instance's start values from the launcher (layer, preset, game), filled in by
    /// the page; None otherwise.
    #[serde(default)]
    pub elevated_start: Option<ElevatedStart>,
}

/// What the launcher passed on the elevated relaunch's command line (empty = not passed).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElevatedStart {
    pub layer: String,
    pub preset: String,
    pub game: String,
}

// ---------------------------------------------------------------- CLI-only operations

/// Result of `validate` for one report file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationResult {
    pub path: String,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelftestResult {
    pub ok: bool,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportFromRunRequest {
    pub run_dir: String,
    pub scenario: String,
    pub preset: Option<String>,
    pub definitions: Option<String>,
    pub overrides: Option<Overrides>,
    pub layer: Option<String>,
    pub t0: Option<f64>,
    pub hash_video: bool,
}

/// A built report: its JSON text and any schema errors (non-empty = exit 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltReport {
    pub json: String,
    pub errors: Vec<String>,
}

#[cfg(test)]
mod evidence_tests {
    use super::*;

    #[test]
    fn produce_evidence_screenshot_is_on_by_default() {
        // a fresh config, and an older saved config without the key
        assert!(UserConfig::default().evidence_screenshot);
        let old: UserConfig = serde_json::from_str(r#"{"overlay": true, "video": false}"#).unwrap();
        assert!(old.evidence_screenshot);
        let off: UserConfig = serde_json::from_str(r#"{"evidenceScreenshot": false}"#).unwrap();
        assert!(!off.evidence_screenshot);
        // a run request without it (an older launcher or script) asks for it
        let req: RunRequest = serde_json::from_str(r#"{"layerPath": "l", "gamePath": "g", "presetId": "p", "outputDir": "o"}"#).unwrap();
        assert!(req.evidence_screenshot);
        assert_eq!(serde_json::to_value(UserConfig::default()).unwrap()["evidenceScreenshot"], true);
    }

    #[test]
    fn mosaic_is_on_by_default_and_an_old_saved_value_is_not_a_choice() {
        assert!(AdvancedSettings::default().mosaic);
        assert!(UserConfig::default().advanced.mosaic);
        assert_eq!(serde_json::to_value(UserConfig::default()).unwrap()["advanced"]["mosaic"], true);
        // a config saved before 1.0.14 (the Advanced checkbox, off by default) turns nothing off
        let old: UserConfig = serde_json::from_str(r#"{"advanced": {"keepRaw": true, "stillsMosaic": false}}"#).unwrap();
        assert!(old.advanced.mosaic && old.advanced.keep_raw);
        let old: UserConfig = serde_json::from_str(r#"{"advanced": {"stillsMosaic": true}}"#).unwrap();
        assert!(old.advanced.mosaic);
        // the user's own choice under the new key is kept
        let off: UserConfig = serde_json::from_str(r#"{"advanced": {"mosaic": false}}"#).unwrap();
        assert!(!off.advanced.mosaic);
        // a run request without it (an older launcher or script) asks for the mosaic
        let req: RunRequest = serde_json::from_str(r#"{"layerPath": "l", "gamePath": "g", "presetId": "p", "outputDir": "o"}"#).unwrap();
        assert!(req.advanced.mosaic);
    }
}
