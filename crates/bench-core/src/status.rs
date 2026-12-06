// SPDX-License-Identifier: GPL-3.0-or-later
//! The run's status in plain words: one pure text builder, [`overlay_lines`], used by both the
//! in-game overlay and the launcher's progress view (owner: "MORE DETAILS, MORE CLEAR / TOTAL TIME
//! LEFT: N"). Every line is labelled; times are m:ss. The second line is always the time until the
//! game closes on its own, once it can be computed ("about" while it is an estimate).

use serde::{Deserialize, Serialize};

/// How a line is drawn: the header and the total time left are bigger and bold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Style {
    Header,
    Big,
    #[default]
    Normal,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub text: String,
    pub style: Style,
}

impl Line {
    pub fn new(style: Style, text: impl Into<String>) -> Line {
        Line { text: text.into(), style }
    }
}

/// Where the run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    #[default]
    Preparing,
    /// The process is starting; waiting for its window.
    Launching,
    /// Waiting for the title screen to appear.
    TitleWait,
    /// On the title screen, pressing A.
    Title,
    /// Loading into the world.
    WaitingWorld,
    /// In the world, waiting for the scene to settle (no pipelines made, steady frame time).
    Settling,
    /// Ready: pinning the camera, the clock and the time of day before the shots (the camera map's
    /// signature scans can take most of a minute).
    CameraSetup,
    /// The timed shot timeline.
    Measuring,
    /// The opt-in scouting survey after the shots.
    Scouting,
    /// A warm-up pass after its route: waiting for the shaders still being made to finish.
    WarmupDrain,
    Closing,
    Reporting,
    Done,
    Failed,
}

/// One segment of the timed part.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    /// 1-based shot number and the shot count (None: a settle or transition segment).
    pub shot: Option<(u32, u32)>,
    /// e.g. "Outdoor, static camera".
    pub shot_name: String,
    pub measured: bool,
    /// "settle", "transition", "measure", ...
    pub role: String,
    /// The segment's id (shown for unmeasured segments).
    pub id: String,
    pub left_s: f64,
    pub len_s: f64,
    /// The camera moves along the path in this segment.
    pub moving: bool,
    /// Unmeasured segments: the next shot (1-based number, count), its name, and when it starts.
    pub next_shot: Option<(u32, u32)>,
    pub next_name: String,
    pub next_in_s: f64,
}

/// The scouting survey.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Scout {
    /// 1-based spot number and the spot count.
    pub n: u32,
    pub of: u32,
    /// Where it looks, e.g. "15 m north, looking back".
    pub what: String,
    /// Seconds left in the whole survey.
    pub left_s: f64,
}

/// The game process's memory, latest sample (GiB): working set, private working set, private
/// commit, dedicated video memory. The exact game PID, never the PC's free RAM.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveRam {
    pub working_set_gib: Option<f64>,
    pub private_ws_gib: Option<f64>,
    pub commit_gib: Option<f64>,
    pub vram_gib: Option<f64>,
}

/// "Game RAM 16.4 GiB (private 6.6) · commit 25.0 GiB · VRAM 11.9 GiB"; None when nothing is measured.
pub fn ram_line(r: &LiveRam) -> Option<String> {
    let mut parts = vec![];
    match (r.working_set_gib, r.private_ws_gib) {
        (Some(w), Some(p)) => parts.push(format!("Game RAM {w:.1} GiB (private {p:.1})")),
        (Some(w), None) => parts.push(format!("Game RAM {w:.1} GiB")),
        (None, Some(p)) => parts.push(format!("Game RAM private {p:.1} GiB")),
        (None, None) => {}
    }
    if let Some(c) = r.commit_gib {
        parts.push(format!("commit {c:.1} GiB"));
    }
    if let Some(v) = r.vram_gib {
        parts.push(format!("VRAM {v:.1} GiB"));
    }
    (!parts.is_empty()).then(|| parts.join(" \u{00b7} "))
}

/// Everything the status lines are built from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub stage: Stage,
    /// The unmeasured warm-up pass (a second, measured launch follows), or the warm-up part of
    /// "Warm shaders and run" (the measured pass follows in the same game process).
    pub warmup_pass: bool,
    /// Seconds until the game closes on its own.
    pub total_left_s: Option<f64>,
    /// `total_left_s` is an estimate (it holds waits of unknown length): shown with "about".
    pub total_estimated: bool,
    /// No total can be told (a precompile whose port gives no total): the line says so.
    #[serde(default)]
    pub total_unknown: bool,
    /// The wait going on now (the settle, a streaming gate, ...): its reason is shown after TOTAL
    /// TIME LEFT, "TOTAL TIME LEFT: about 3:08 - Settling…" (the owner, 2026-12-04).
    #[serde(default)]
    pub wait: Option<crate::countdown::WaitKind>,
    /// What is being waited on, in plain words ("the world", "the computer to be quiet").
    pub waiting_for: Option<String>,
    pub wait_so_far_s: Option<f64>,
    /// When the wait gives up (seconds since it started).
    pub wait_limit_s: Option<f64>,
    /// The port precompiling the title's shaders before its window (docs/DESIGN.md, "Shader
    /// pre-warm"): shown instead of the window wait while it runs.
    #[serde(default)]
    pub preload: Option<PreloadProgress>,
    /// A warm-up with a precompile step: one overall percentage and bar for the whole warm-up
    /// (the precompile 0-50 %, the game route 50-100 %), from the precompile into the game.
    #[serde(default)]
    pub overall: Option<Overall>,
    pub title_presses: u32,
    pub title_max_presses: u32,
    pub segment: Option<Segment>,
    pub scout: Option<Scout>,
    /// The "Now" frame time: the median of the last second of frames (see [`NowFrames`]).
    pub frame_ms: Option<f64>,
    /// What `frame_ms` covers, in plain words ("last second"), shown after the value.
    pub frame_basis: Option<String>,
    /// No new frames for this long (seconds): the line says so instead of a stale number.
    pub frames_stale_s: Option<f64>,
    /// "pinned", "moving (path)", "free (not pinned)".
    pub camera: Option<String>,
    /// e.g. "12:00 held".
    pub time_of_day: Option<String>,
    /// The game process's memory now (the sampler's latest values): the "Game RAM" line.
    #[serde(default)]
    pub ram: Option<LiveRam>,
    pub warnings: Vec<String>,
    /// Done/Failed: the message after "DONE: " / "FAILED: ".
    pub result: Option<String>,
    /// A warm-up pass in the world: how far the shader warm-up is and the time it has left.
    #[serde(default)]
    pub warm: Option<WarmProgress>,
    /// The port's newest console line (stdout.txt, cleaned by [`crate::prewarm::console_line`])
    /// while the run waits before the game window: "The port says: ..." (owner, 2026-12-05:
    /// "bro i need fucking actual live progress"), for any port, known progress lines or not.
    #[serde(default)]
    pub port_says: Option<String>,
    /// Seconds since the port last printed a line (or since the launch, before its first).
    #[serde(default)]
    pub port_quiet_s: Option<f64>,
    /// 1.0.26: the camera-setup stage of the measured pass that follows the warm-up in the same
    /// process ("Warm shaders and run"): the camera, the clock and the time of day are kept from the
    /// warm-up and only the frame-time tools start, so the lines do not say "Setting up the camera".
    #[serde(default)]
    pub camera_kept: bool,
}

/// The shader warm-up's progress (owner, 2026-12-04: "when the tool warms shaders i want a progress
/// % (or progress bar) and a time estimate on how much it's remaining"), from
/// [`crate::warmprog::WarmEstimator`]: a stable time left (learned from earlier warm-ups, smoothed
/// and clamped), shown rounded and labelled on a port's first warm-up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WarmProgress {
    /// 0..1 of the warm-up done: elapsed / (elapsed + time left shown); never goes backwards.
    pub fraction: f64,
    /// Seconds left, smoothed and clamped ([`crate::warmprog`]): the learned (or default) length
    /// of the warm-up, the route still to play and the backlog at a robust compile rate. None
    /// before the first world frame.
    pub left_s: Option<f64>,
    /// The port logs no compile counts: the estimate is the learned length and the route's.
    pub route_only: bool,
    /// Pipelines being made (the newest stats line or frame row).
    pub queue: Option<f64>,
    /// Pipelines made per second: the median of the newest rates, each over up to 90 s.
    pub rate_per_s: Option<f64>,
    /// After the route: waiting for the queue to drain.
    pub draining: bool,
    /// What the estimate starts from: this port's earlier warm-ups, other ports', or the shipped
    /// default (then the time left is shown rounded, with a note that it improves as it goes).
    #[serde(default)]
    pub basis: crate::warmstats::Basis,
    /// Pipelines made since the first world frame, where the port counts them.
    #[serde(default)]
    pub made: Option<f64>,
    /// Pipelines made over earlier warm-ups (learned), where known.
    #[serde(default)]
    pub made_expected: Option<f64>,
    /// The percent is a guess (no learned pipeline total, or it was passed while the route still
    /// plays): shown as "about N %", by time.
    #[serde(default)]
    pub guess: bool,
    /// Route time still to play, not counting the wait for the last compiles (None: not known).
    #[serde(default)]
    pub route_left_s: Option<f64>,
}

/// The port's own shader preload before the game window, from its console lines
/// ([`crate::prewarm::PreloadWatch`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PreloadProgress {
    /// 0..1 of the preload done (translation, pipeline compiles and the library, weighted).
    pub fraction: f64,
    /// Seconds left from its pace so far; None while estimating.
    pub left_s: Option<f64>,
    /// What it does now ("Compiling 6000 pipelines").
    pub step: String,
    pub elapsed_s: f64,
    /// The port prints a count but no total: no percentage, bar or time left is shown.
    #[serde(default)]
    pub indeterminate: bool,
    /// Shaders counted so far (the port's own count), where it gives one.
    #[serde(default)]
    pub count: Option<u64>,
    /// `left_s` is a rough estimate (no earlier run of this port to go by).
    #[serde(default)]
    pub eta_rough: bool,
    /// Counting against a known total and nothing is in the cache yet (the port is still reading
    /// the game): "starting, 0:07" instead of a percentage.
    #[serde(default)]
    pub starting: bool,
    /// The sub-step (translating shaders, making pipelines, the library): its number from 1 and
    /// how many there are (0: not told), how long it has run and its own time left.
    #[serde(default)]
    pub part: u8,
    #[serde(default)]
    pub parts: u8,
    #[serde(default)]
    pub step_elapsed_s: f64,
    #[serde(default)]
    pub step_left_s: Option<f64>,
    /// No time left can be told (a later sub-step of unknown length, or no count to go by):
    /// "time left unknown", never a made-up number.
    #[serde(default)]
    pub left_unknown: bool,
}

/// The warm-up's one overall progress when it has a precompile step before the game route; and
/// the one overall progress of "Warm shaders and run" (owner, 2026-12-04): the warm-up and the
/// measured pass in the same game process, one bar from start to end ([`Overall::warm_then_measure`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Overall {
    /// 0..1 over all steps: for a warm-up alone the precompile is the first half, the game route
    /// the second; for "Warm shaders and run" see [`wtm_range`].
    pub fraction: f64,
    /// 1 (precompiling) or 2 (in game); "Warm shaders and run": the step of `of`
    pub step: u8,
    /// "precompiling, 23,000 of about 25,985 shaders" / "in game"
    pub what: String,
    /// How many steps in all (0: 2, records from before "Warm shaders and run").
    #[serde(default)]
    pub of: u8,
    /// "Warm shaders and run": the warm-up and the measured pass in one game process.
    #[serde(default)]
    pub wtm: bool,
    /// This step is the measured pass (of "Warm shaders and run").
    #[serde(default)]
    pub measured: bool,
}

/// The parts of "Warm shaders and run" (owner, 2026-12-04): the port's precompile before the game
/// starts (when there is one), the warm-up route (not measured) and the measured pass, all in one
/// game process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WtmPart {
    Precompile,
    Warmup,
    Measured,
}

/// The share of the one overall bar each part of "Warm shaders and run" takes (owner, 2026-12-04):
/// with a precompile step, precompile 0-33 %, warm-up route 33-66 %, measured 66-100 %; without
/// one, warm-up 0-50 %, measured 50-100 %. (lo, hi) of the overall fraction; a precompile that
/// does not happen takes nothing.
pub fn wtm_range(part: WtmPart, precompile: bool) -> (f64, f64) {
    match (part, precompile) {
        (WtmPart::Precompile, true) => (0.0, 1.0 / 3.0),
        (WtmPart::Warmup, true) => (1.0 / 3.0, 2.0 / 3.0),
        (WtmPart::Measured, true) => (2.0 / 3.0, 1.0),
        (WtmPart::Precompile, false) => (0.0, 0.0),
        (WtmPart::Warmup, false) => (0.0, 0.5),
        (WtmPart::Measured, false) => (0.5, 1.0),
    }
}

impl Overall {
    /// Overall fraction from the precompile's own (0..1): the first half.
    pub fn precompile(pre: f64, what: &str) -> Overall {
        Overall { fraction: (pre.clamp(0.0, 1.0) * 0.5).min(0.499_999), step: 1, what: what.to_string(), ..Default::default() }
    }

    /// Overall fraction from the game route's own (0..1): the second half.
    pub fn in_game(game: f64) -> Overall {
        Overall { fraction: 0.5 + game.clamp(0.0, 1.0) * 0.5, step: 2, what: "in game".into(), ..Default::default() }
    }

    /// "Warm shaders and run": the overall fraction from a part's own (0..1), by [`wtm_range`]. A
    /// part before the measured one never shows its end (the next part starts there).
    pub fn warm_then_measure(part: WtmPart, own: f64, precompile: bool, what: &str) -> Overall {
        let (lo, hi) = wtm_range(part, precompile);
        let mut fraction = lo + own.clamp(0.0, 1.0) * (hi - lo);
        if part != WtmPart::Measured {
            fraction = fraction.min(hi - 1e-6).max(lo);
        }
        let of = if precompile { 3 } else { 2 };
        let step = match (part, precompile) {
            (WtmPart::Precompile, _) => 1,
            (WtmPart::Warmup, true) => 2,
            (WtmPart::Warmup, false) => 1,
            (WtmPart::Measured, _) => of,
        };
        Overall { fraction, step, what: what.to_string(), of, wtm: true, measured: part == WtmPart::Measured }
    }

    fn pct(&self) -> f64 {
        if self.fraction >= 1.0 { 100.0 } else { (self.fraction.clamp(0.0, 1.0) * 100.0 + 1e-9).floor().min(99.0) }
    }

    fn of(&self) -> u8 {
        if self.of == 0 { 2 } else { self.of }
    }

    fn bar(&self) -> String {
        let filled = ((self.fraction.clamp(0.0, 1.0) * 20.0).round()) as usize;
        "\u{2588}".repeat(filled) + &"\u{2591}".repeat(20 - filled)
    }

    /// "Warm shaders and run": what the part is, in the words the owner asked for.
    fn wtm_note(&self) -> &'static str {
        if self.measured { "measured, don't touch the game" } else { "warm-up, not measured" }
    }

    /// "Warm shaders and run": the bar line on its own (the steps whose lines it does not replace:
    /// the loading waits and the measured pass).
    pub fn progress_line(&self) -> Line {
        let pct = self.pct();
        Line::new(Style::Normal, format!("Progress: {} {pct:.0} % (step {} of {}: {})", self.bar(), self.step, self.of(), self.wtm_note()))
    }

    /// The headline and the bar line replacing a step's own two; the step's own headline stays as a small line.
    fn apply(&self, lines: &mut Vec<Line>) {
        if lines.len() < 2 || lines[0].style != Style::Big {
            return;
        }
        let pct = self.pct();
        let detail = Line::new(Style::Normal, format!("Step {} of {}: {}", self.step, self.of(), lines[0].text));
        let head = if self.wtm {
            Line::new(Style::Big, format!("Warming up shaders ({}): {pct:.0} % of the test (step {} of {}: {})", self.wtm_note(), self.step, self.of(), self.what))
        } else {
            Line::new(Style::Big, format!("Warming up shaders: {pct:.0} % (step {} of 2: {})", self.step, self.what))
        };
        lines[0] = head;
        lines[1] = Line::new(Style::Normal, format!("Progress: {} {pct:.0} %", self.bar()));
        lines.insert(2, detail);
    }
}

/// 12000 -> "12,000".
pub fn thousands(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The preload's lines: "Precompiling shaders before the game starts: 42 % · about 3 min left",
/// a bar, and the step with the time so far.
pub fn preload_lines(p: &PreloadProgress) -> Vec<Line> {
    if p.indeterminate {
        // a count with no total (owner, 2026-12-04): never a percentage, a bar or a time left
        let head = match p.count {
            Some(n) => format!("Precompiling shaders: {} so far \u{b7} {} elapsed (this port doesn't say how many in total)", thousands(n), clock(p.elapsed_s)),
            None => format!("Precompiling shaders: started, waiting for the port's first count \u{b7} {} elapsed", clock(p.elapsed_s)),
        };
        return vec![Line::new(Style::Big, head), Line::new(Style::Normal, "The game window opens after it.".to_string())];
    }
    // never 100 % before the port's own final line
    let pct = (p.fraction.clamp(0.0, 1.0) * 100.0).floor();
    let pct = if p.fraction < 1.0 { pct.min(99.0) } else { pct };
    let left = match p.left_s {
        // never "0 s left" (owner, 2026-12-04: "it says '0s left' for a lot of time")
        Some(l) if l < 1.0 => "finishing".into(),
        Some(l) if p.eta_rough => format!("about {} left (rough estimate)", min_s(l)),
        Some(l) => format!("about {} left", min_s(l)),
        None if p.starting => "time left: not known yet".into(),
        None if p.left_unknown => "time left unknown".into(),
        None => "time left: estimating\u{2026}".into(),
    };
    let filled = ((p.fraction.clamp(0.0, 1.0) * 20.0).round()) as usize;
    let bar: String = "\u{2588}".repeat(filled) + &"\u{2591}".repeat(20 - filled);
    let step = if p.step.is_empty() { "Starting".to_string() } else { upper_first(&p.step) };
    // one set of numbers for the headline and the bar line: before the first shader there is no
    // percentage, only "starting" and the time since the command began
    let share = if p.starting { format!("starting, {}", clock(p.elapsed_s)) } else { format!("{pct:.0} %") };
    // the step's own line: what it does, its part, how long it has run and its own time left
    // (owner, 2026-12-04: "no mention of amount of time on current step")
    let step_line = if p.parts > 0 {
        let part = if p.parts > 1 { format!(" (part {} of {})", p.part.max(1), p.parts) } else { String::new() };
        let own_left = match p.step_left_s {
            Some(l) if l < 1.0 => "finishing".into(),
            Some(l) => format!("about {} left", min_s(l)),
            None => "time left unknown".into(),
        };
        format!("{step}{part} \u{b7} {} so far \u{b7} {own_left}", clock(p.step_elapsed_s))
    } else {
        format!("{step}: {} so far (the game window opens after it)", clock(p.elapsed_s))
    };
    vec![Line::new(Style::Big, format!("Precompiling shaders before the game starts: {share} \u{b7} {left}")),
         Line::new(Style::Normal, format!("Progress: {bar} {share}")),
         Line::new(Style::Normal, step_line)]
}

/// "making pipelines" -> "Making pipelines".
fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// The "Now" value of the status line, fed while the game runs: the median frame time of the last
/// second of per-frame rows (layer clock), or the port's own average line when it has no per-frame
/// log. It never reads or changes what the report reads: the runner feeds it from its own tail of
/// the logs. When nothing new has arrived for a while it reports the gap instead of a stale value.
#[derive(Debug, Clone, Default)]
pub struct NowFrames {
    /// (layer clock ms, frame ms) of the last [`NowFrames::WINDOW_MS`] of frames.
    recent: std::collections::VecDeque<(f64, f64)>,
    /// The port's average line (no per-frame log): its frame time.
    average: Option<f64>,
    /// Host time (s) new frames (or a new average line) last arrived.
    last_new_s: Option<f64>,
}

/// What the "Now" line shows.
#[derive(Debug, Clone, PartialEq)]
pub enum NowValue {
    /// Nothing seen yet: no line.
    Unknown,
    /// The frame time and what it covers ("last second").
    Frames { ms: f64, basis: &'static str },
    /// No new frames for this many seconds.
    Stale { for_s: f64 },
}

impl NowFrames {
    /// The rolling window of per-frame rows, layer clock.
    pub const WINDOW_MS: f64 = 1000.0;
    /// Per-frame rows: no new row for longer than this (host seconds) is "no new frames".
    pub const STALE_S: f64 = 2.0;
    /// The average line comes every few seconds: stale only after this.
    pub const STALE_AVERAGE_S: f64 = 12.0;

    /// New per-frame rows `(layer clock ms, frame ms)` seen at host time `host_s`.
    pub fn push_frames(&mut self, rows: &[(f64, f64)], host_s: f64) {
        let rows: Vec<(f64, f64)> = rows.iter().copied().filter(|r| r.0.is_finite() && r.1.is_finite() && r.1 > 0.0).collect();
        if rows.is_empty() {
            return;
        }
        self.recent.extend(rows);
        let newest = self.recent.iter().map(|r| r.0).fold(f64::MIN, f64::max);
        self.recent.retain(|r| r.0 > newest - Self::WINDOW_MS);
        self.last_new_s = Some(host_s);
    }

    /// A new average line (frame time `ms`) seen at host time `host_s`.
    pub fn push_average(&mut self, ms: f64, host_s: f64) {
        if ms.is_finite() && ms > 0.0 {
            self.average = Some(ms);
            self.last_new_s = Some(host_s);
        }
    }

    pub fn value(&self, host_s: f64) -> NowValue {
        let Some(last) = self.last_new_s else { return NowValue::Unknown };
        let per_frame = !self.recent.is_empty();
        let gap = (host_s - last).max(0.0);
        if gap > if per_frame { Self::STALE_S } else { Self::STALE_AVERAGE_S } {
            return NowValue::Stale { for_s: gap };
        }
        if per_frame {
            let mut v: Vec<f64> = self.recent.iter().map(|r| r.1).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            let n = v.len();
            let ms = if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 };
            NowValue::Frames { ms, basis: "last second" }
        } else {
            NowValue::Frames { ms: self.average.unwrap_or(0.0), basis: "port's recent average" }
        }
    }

    /// Fill a status's `frame_ms`, `frame_basis` and `frames_stale_s`.
    pub fn apply(&self, host_s: f64, s: &mut Status) {
        match self.value(host_s) {
            NowValue::Unknown => {}
            NowValue::Frames { ms, basis } => {
                s.frame_ms = Some(ms);
                s.frame_basis = Some(basis.into());
            }
            NowValue::Stale { for_s } => s.frames_stale_s = Some(for_s),
        }
    }
}

/// m:ss (h:mm:ss past an hour); never negative.
pub fn clock(s: f64) -> String {
    let t = if s.is_finite() { s.max(0.0).ceil() as u64 } else { 0 };
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

/// "3 min 10 s", "45 s" (rounded up to the second); never negative.
pub fn min_s(s: f64) -> String {
    let t = if s.is_finite() { s.max(0.0).ceil() as u64 } else { 0 };
    match (t / 60, t % 60) {
        (0, x) => format!("{x} s"),
        (m, 0) => format!("{m} min"),
        (m, x) => format!("{m} min {x} s"),
    }
}

/// A time left without false precision, for a first warm-up of a port: "about 15 min" in 5-minute
/// steps from 10 min, whole minutes from 2 min, then "about 1 to 2 min" and "under a minute".
pub fn about_coarse(s: f64) -> String {
    let s = if s.is_finite() { s.max(0.0) } else { 0.0 };
    if s >= 600.0 {
        format!("about {} min", ((s / 300.0).round() * 5.0) as u64)
    } else if s >= 120.0 {
        format!("about {} min", (s / 60.0).round() as u64)
    } else if s >= 60.0 {
        "about 1 to 2 min".into()
    } else {
        "under a minute".into()
    }
}

/// The warm-up's lines: "Warming shaders: 42 % · about 3 min 10 s left", a bar, what the compile
/// count says (or that the port has none), the pipelines made, and on a port's first warm-up a
/// note that the (rounded) estimate improves as it goes.
pub fn warm_lines(w: &WarmProgress) -> Vec<Line> {
    use crate::warmstats::Basis;
    // 100 % only when finished (fraction 1.0); a running warm-up reads 99 % at most
    let pct = if w.fraction >= 1.0 { 100.0 } else { (w.fraction.clamp(0.0, 1.0) * 100.0 + 1e-9).floor().min(99.0) };
    let learned = w.basis == Basis::ThisLayer;
    // route still to play: "under a minute" would be wrong then, so a plain time is shown
    let route_ahead = !w.draining && w.route_left_s.is_some_and(|r| r > 0.0);
    let left = match w.left_s {
        Some(l) if learned || (route_ahead && l < 120.0) => format!("about {} left", min_s(l)),
        Some(l) => format!("{} left", about_coarse(l)),
        None => "time left: estimating\u{2026}".into(),
    };
    let filled = ((w.fraction.clamp(0.0, 1.0) * 20.0).round()) as usize;
    let bar: String = "\u{2588}".repeat(filled) + &"\u{2591}".repeat(20 - filled);
    let about = if w.guess && w.fraction < 1.0 { "about " } else { "" };
    let compiles = if w.route_only {
        "Compiles: count not available for this port (the estimate is the route and earlier warm-ups)".to_string()
    } else {
        match (w.queue, w.rate_per_s) {
            (None, _) => "Compiles: no recent count from the port yet".into(),
            (Some(q), _) if q <= 0.0 => "Compiles: no shaders being made now".into(),
            (Some(q), Some(r)) => format!("Compiles: {q:.0} shaders being made, about {r:.1} made per second"),
            (Some(q), None) => format!("Compiles: {q:.0} shaders being made, compile rate not known yet"),
        }
    };
    let mut out = vec![Line::new(Style::Big, format!("Warming shaders: {about}{pct:.0} % \u{b7} {left}")), Line::new(Style::Normal, format!("Progress: {bar} {about}{pct:.0} %"))];
    out.push(Line::new(Style::Normal, compiles));
    if let Some(m) = w.made {
        out.push(Line::new(Style::Normal, match w.made_expected {
            Some(e) => format!("Shaders made so far: {m:.0} (about {e:.0} in earlier warm-ups)"),
            None => format!("Shaders made so far: {m:.0}"),
        }));
    }
    match w.basis {
        Basis::ThisLayer => {}
        Basis::OtherLayers => out.push(Line::new(Style::Normal, "First warm-up for this port: estimate from other ports, improves as it goes")),
        Basis::Default => out.push(Line::new(Style::Normal, "First warm-up for this port: estimate improves as it goes")),
    }
    out
}

/// The header's phase in capitals.
pub fn stage_title(s: &Status) -> String {
    let t = match s.stage {
        Stage::Preparing => "PREPARING",
        Stage::Launching if s.preload.is_some() => "PRECOMPILING SHADERS",
        Stage::Launching | Stage::TitleWait => "LOADING",
        Stage::Title => "TITLE SCREEN",
        Stage::WaitingWorld => "WAITING FOR THE WORLD",
        Stage::Settling => "SETTLING",
        Stage::CameraSetup if s.camera_kept => "STARTING THE MEASURED PASS",
        Stage::CameraSetup => "SETTING UP THE CAMERA",
        Stage::Measuring => match &s.segment {
            Some(g) if !g.measured => "SETTLING",
            _ => "MEASURING",
        },
        Stage::Scouting => "SCOUTING",
        Stage::WarmupDrain => "WARMING SHADERS",
        Stage::Closing => "CLOSING",
        Stage::Reporting => "WRITING REPORT",
        Stage::Done => "DONE",
        Stage::Failed => "FAILED",
    };
    let before_world = matches!(s.stage, Stage::Preparing | Stage::Launching | Stage::TitleWait | Stage::Title | Stage::WaitingWorld);
    if s.warmup_pass && !before_world && !matches!(s.stage, Stage::Closing | Stage::Reporting | Stage::Done | Stage::Failed) {
        "WARMING UP SHADERS".into()
    } else if s.warmup_pass {
        format!("{t} (warm-up pass)")
    } else {
        t.into()
    }
}

/// A wait line: "Waiting for the world: 1:12 so far (gives up at 10:00)". A warm-up pass has no
/// time limit (owner, 2026-12-04: "manual cancellation only"): its lines never carry one.
fn wait_line(what: &str, s: &Status) -> String {
    let mut l = what.to_string();
    if let Some(so_far) = s.wait_so_far_s {
        l.push_str(&format!(": {} so far", clock(so_far)));
    }
    if let (Some(lim), false) = (s.wait_limit_s, s.warmup_pass) {
        l.push_str(&format!(" (gives up at {})", clock(lim)));
    }
    l
}

/// A silence of the port this long (s) is said under the window wait.
pub const PORT_QUIET_SHOWN_S: f64 = 5.0;
/// ... and under a preload's own lines (they come every few seconds to a minute).
pub const PRELOAD_QUIET_SHOWN_S: f64 = 90.0;

/// "The port says: ..." and "The port has printed nothing new for 0:42" (from `quiet_from` s on).
fn port_lines(s: &Status, quiet_from: f64) -> Vec<Line> {
    let mut out = vec![];
    match &s.port_says {
        Some(l) if !l.is_empty() => out.push(Line::new(Style::Normal, format!("The port says: {l}"))),
        _ if s.port_quiet_s.is_some() => out.push(Line::new(Style::Normal, "The port has printed nothing yet")),
        _ => {}
    }
    if let Some(q) = s.port_quiet_s.filter(|q| q.is_finite() && *q >= quiet_from) {
        if s.port_says.as_deref().is_some_and(|l| !l.is_empty()) {
            out.push(Line::new(Style::Normal, format!("The port has printed nothing new for {}", clock(q))));
        }
    }
    out
}

/// The lines as they read `dt_s` seconds after they were made, for a display that redraws every
/// second by itself (owner, 2026-12-05: Elapsed and TOTAL TIME LEFT froze while the runner waited
/// for the game window): TOTAL TIME LEFT counts down (held at [`crate::countdown::HOLD_FLOOR_S`]
/// at the least, as the countdown itself holds), and every "M:SS so far", "M:SS elapsed" and
/// "nothing new for M:SS" counts up. Whole seconds only: under a second nothing changes. The next
/// status from the runner replaces the ticked lines (the countdown's own correction). The
/// launcher's `tickLines` (app/ui/logic.js) does the same.
pub fn tick_lines(lines: &[Line], dt_s: f64) -> Vec<Line> {
    let dt = if dt_s.is_finite() { dt_s.max(0.0).floor() } else { 0.0 };
    if dt < 1.0 {
        return lines.to_vec();
    }
    lines.iter().map(|l| Line { text: tick_text(&l.text, dt), style: l.style }).collect()
}

/// "1:02" or "1:02:03" in seconds.
fn parse_clock(c: &str) -> Option<f64> {
    let mut t = 0.0;
    for part in c.split(':') {
        t = t * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(t)
}

fn tick_text(text: &str, dt: f64) -> String {
    use regex::Regex;
    static RE: std::sync::OnceLock<(Regex, Regex)> = std::sync::OnceLock::new();
    let (down, up) = RE.get_or_init(|| {
        (Regex::new(r"^(TOTAL TIME LEFT: (?:about )?)(\d+(?::\d\d){1,2})").unwrap(),
         Regex::new(r"(\d+(?::\d\d){1,2})( so far| elapsed)|(nothing new for )(\d+(?::\d\d){1,2})").unwrap())
    });
    let t = down.replace(text, |c: &regex::Captures| {
        let v = parse_clock(&c[2]).unwrap_or(0.0);
        let floor = v.min(crate::countdown::HOLD_FLOOR_S);
        format!("{}{}", &c[1], clock((v - dt).max(floor)))
    });
    up.replace_all(&t, |c: &regex::Captures| match (c.get(1), c.get(3)) {
        (Some(v), _) => format!("{}{}", clock(parse_clock(v.as_str()).unwrap_or(0.0) + dt), &c[2]),
        (None, Some(pre)) => format!("{}{}", pre.as_str(), clock(parse_clock(&c[4]).unwrap_or(0.0) + dt)),
        _ => c[0].to_string(),
    })
    .into_owned()
}

fn first_upper(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The status as labelled lines, header first. At most two warnings are spelled out.
pub fn overlay_lines(s: &Status) -> Vec<Line> {
    let mut out = vec![Line::new(Style::Header, format!("GTAVI-Bench  {}", stage_title(s)))];
    // "Warm shaders and run": its one bar is on screen throughout (owner, 2026-12-04)
    let mut overall_shown = false;
    match (s.stage, &s.result) {
        (Stage::Done, r) => out.push(Line::new(Style::Big, format!("DONE: {}", r.as_deref().unwrap_or("the test is finished. The game will close now.")))),
        (Stage::Failed, r) => out.push(Line::new(Style::Big, format!("FAILED: {}", r.as_deref().unwrap_or("the test stopped.")))),
        _ => {
            if s.total_unknown {
                out.push(Line::new(Style::Big, "TOTAL TIME LEFT: unknown (the precompile has no known length)".to_string()));
            } else if let Some(t) = s.total_left_s {
                let about = if s.total_estimated { "about " } else { "" };
                // the wait going on: why the time may hold (countdown::WaitKind)
                let why = s.wait.map(|w| format!(" - {}", w.reason())).unwrap_or_default();
                out.push(Line::new(Style::Big, format!("TOTAL TIME LEFT: {about}{}{why}", clock(t))));
            }
        }
    }
    // what is happening now
    match s.stage {
        Stage::Preparing => out.push(Line::new(Style::Normal, format!("Preparing: {}", s.waiting_for.as_deref().unwrap_or("the run folder and the save")))),
        Stage::Launching => match &s.preload {
            Some(p) => {
                let mut l = preload_lines(p);
                if let Some(o) = s.overall.as_ref().filter(|_| !p.indeterminate) {
                    o.apply(&mut l);
                    overall_shown = true;
                }
                out.extend(l);
                // the preload's own lines say how far it is; a long silence is said too
                out.extend(port_lines(s, PRELOAD_QUIET_SHOWN_S).into_iter().filter(|l| !l.text.starts_with("The port says")));
            }
            None => {
                out.push(Line::new(Style::Normal, wait_line("Starting the game, waiting for its window", s)));
                out.extend(port_lines(s, PORT_QUIET_SHOWN_S));
            }
        },
        Stage::TitleWait => out.push(Line::new(Style::Normal, wait_line("Waiting for the title screen", s))),
        Stage::Title => {
            let what = if s.title_presses == 0 {
                "Title screen: found, pressing A soon".to_string()
            } else {
                format!("Title screen: pressed A ({} of {})", s.title_presses, s.title_max_presses.max(s.title_presses))
            };
            out.push(Line::new(Style::Normal, what));
        }
        Stage::WaitingWorld => out.push(Line::new(Style::Normal, wait_line("Waiting for the world", s))),
        Stage::Settling => {
            out.push(Line::new(Style::Normal, wait_line("Waiting for the scene to settle", s)));
            out.push(Line::new(Style::Normal, "Settled = no shaders being made and a steady frame time"));
        }
        Stage::CameraSetup if s.camera_kept => out.push(Line::new(Style::Normal,
            wait_line("Starting the frame-time tools (the camera, the clock and the time of day stay as the warm-up set them)", s))),
        Stage::CameraSetup => out.push(Line::new(Style::Normal, wait_line("Setting up the camera, the clock and the time of day", s))),
        Stage::Measuring => {
            if let Some(g) = &s.segment {
                match g.shot {
                    Some((n, of)) if g.measured => {
                        out.push(Line::new(Style::Normal, format!("Shot {n} of {of}: {}", g.shot_name)));
                        out.push(Line::new(Style::Normal, if s.warmup_pass {
                            format!("This shot: {} left of {} (warm-up, not measured)", clock(g.left_s), clock(g.len_s))
                        } else {
                            format!("This shot: {} left of {} (measured: don't touch the game)", clock(g.left_s), clock(g.len_s))
                        }));
                    }
                    _ => {
                        let what = match g.role.as_str() {
                            "settle" if g.id == "warmup" => "Warm-up before the shots".to_string(),
                            "settle" => "Camera settling before the shots".to_string(),
                            "transition" => "Camera moving to the next shot".to_string(),
                            r => format!("{} ({r})", first_upper(&g.id)),
                        };
                        out.push(Line::new(Style::Normal, format!("{what}: {} left of {}, not measured", clock(g.left_s), clock(g.len_s))));
                        if let Some((n, of)) = g.next_shot {
                            let name = if g.next_name.is_empty() { String::new() } else { format!(": {}", g.next_name) };
                            out.push(Line::new(Style::Normal, format!("Next: Shot {n} of {of}{name}, in {}", clock(g.next_in_s))));
                        }
                    }
                }
            }
        }
        Stage::Scouting => {
            if let Some(c) = &s.scout {
                out.push(Line::new(Style::Normal, format!("Spot {} of {}: {}", c.n, c.of, c.what)));
                out.push(Line::new(Style::Normal, format!("Scouting: {} left (not measured)", clock(c.left_s))));
            }
        }
        Stage::WarmupDrain => out.push(Line::new(Style::Normal, wait_line("Waiting for the shaders still being made to finish", s))),
        Stage::Closing => out.push(Line::new(Style::Normal, wait_line("Closing the game", s))),
        Stage::Reporting => out.push(Line::new(Style::Normal, wait_line("Writing the report from the recorded frames", s))),
        // the run's end, while the game and the tools close: the step and its time so far
        Stage::Done | Stage::Failed => {
            if let (Some(w), Some(_)) = (s.waiting_for.as_deref(), s.wait_so_far_s) {
                out.push(Line::new(Style::Normal, wait_line(&format!("Closing the game, {w}"), s)));
            }
        }
    }
    // a gate holds the timeline (the segment's time left holds with it): say what it waits for
    if matches!(s.stage, Stage::Measuring | Stage::Scouting) {
        match s.wait {
            Some(crate::countdown::WaitKind::Stream) => out.push(Line::new(Style::Normal, wait_line("Loading the area after the camera's jump", s))),
            Some(crate::countdown::WaitKind::CameraState) => out.push(Line::new(Style::Normal, wait_line("Waiting for the camera to be ready", s))),
            _ => {}
        }
    }
    // the shader warm-up (a warm-up pass in the world)
    if let Some(w) = s.warm.as_ref().filter(|_| matches!(s.stage, Stage::Settling | Stage::CameraSetup | Stage::Measuring | Stage::Scouting | Stage::WarmupDrain)) {
        let mut l = warm_lines(w);
        if let Some(o) = &s.overall {
            o.apply(&mut l);
            overall_shown = true;
        }
        out.extend(l);
    }
    if let Some(o) = s.overall.as_ref().filter(|o| o.wtm && !overall_shown && !matches!(s.stage, Stage::Done | Stage::Failed)) {
        out.push(o.progress_line());
    }
    // live status
    let live_stage = matches!(s.stage, Stage::WaitingWorld | Stage::Settling | Stage::CameraSetup | Stage::Measuring | Stage::Scouting | Stage::WarmupDrain);
    if live_stage {
        if let Some(gap) = s.frames_stale_s.filter(|g| g.is_finite()) {
            out.push(Line::new(Style::Normal, format!("Now: no new frames for {:.0} s", gap.floor())));
        } else if let Some(ms) = s.frame_ms.filter(|m| *m > 0.0 && m.is_finite()) {
            let basis = s.frame_basis.as_deref().map(|b| format!(" ({b})")).unwrap_or_default();
            out.push(Line::new(Style::Normal, format!("Now: {:.0} fps, {:.0} ms per frame{basis}", 1000.0 / ms, ms)));
        }
        if let Some(t) = s.ram.as_ref().and_then(ram_line) {
            out.push(Line::new(Style::Normal, t));
        }
    }
    if matches!(s.stage, Stage::Measuring | Stage::Scouting) {
        let mut parts = vec![];
        if let Some(c) = &s.camera {
            parts.push(format!("Camera: {c}"));
        }
        if let Some(t) = &s.time_of_day {
            parts.push(format!("Time of day: {t}"));
        }
        if !parts.is_empty() {
            out.push(Line::new(Style::Normal, parts.join("   ")));
        }
    }
    for w in s.warnings.iter().take(2) {
        out.push(Line::new(Style::Warn, format!("Warning: {}", one_line_warning(w))));
    }
    if s.warnings.len() > 2 {
        out.push(Line::new(Style::Warn, format!("(and {} more warnings in the launcher)", s.warnings.len() - 2)));
    }
    out
}

/// The lines as plain text, one per line (logs, tests).
pub fn plain(lines: &[Line]) -> String {
    lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
}

/// Typical durations of the waits before the timed part, for the "about" estimate. Overridable
/// in the config's `[overlay]` table (`typical_title_s`, `typical_world_s`, `typical_settle_s`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Typical {
    /// Launch to the title screen.
    pub title_s: f64,
    /// Title screen (first press) to the world.
    pub world_s: f64,
    /// World entry to settled.
    pub settle_s: f64,
}

impl Default for Typical {
    fn default() -> Self {
        Typical { title_s: 26.0, world_s: 42.0, settle_s: 26.0 }
    }
}

impl Typical {
    pub fn from_config(v: &serde_json::Value) -> Typical {
        let d = Typical::default();
        let g = |k: &str, def: f64| v.get(k).and_then(|x| x.as_f64()).filter(|x| x.is_finite() && *x >= 0.0).unwrap_or(def);
        Typical { title_s: g("typical_title_s", d.title_s), world_s: g("typical_world_s", d.world_s), settle_s: g("typical_settle_s", d.settle_s) }
    }
}

/// The estimated time until the game closes, before the timed part starts: what is typically left
/// of the current wait (at least a little: a wait past its typical length is not over), the later
/// waits, and `timed_s` (pin offset plus the timeline, scouting included). None once timed.
pub fn estimate_total_left(stage: Stage, wait_so_far_s: f64, t: Typical, timed_s: f64) -> Option<f64> {
    let rest = |typ: f64, floor: f64| (typ - wait_so_far_s).max(floor);
    let before = match stage {
        Stage::Preparing => t.title_s + t.world_s + t.settle_s,
        Stage::Launching | Stage::TitleWait => rest(t.title_s, 10.0) + t.world_s + t.settle_s,
        Stage::Title => t.world_s + t.settle_s,
        Stage::WaitingWorld => rest(t.world_s, 15.0) + t.settle_s,
        Stage::Settling => rest(t.settle_s, 5.0),
        _ => return None,
    };
    Some(before + timed_s.max(0.0))
}

/// "Outdoor, static camera" from a shot definition's `area` and `camera`.
pub fn shot_name(area: &str, camera: &str) -> String {
    let a = match area {
        "indoor" => "Indoor",
        "outdoor" => "Outdoor",
        "" => "Shot",
        o => return format!("{}, {} camera", first_upper(o), if camera == "moving" { "moving" } else { "static" }),
    };
    format!("{a}, {} camera", if camera == "moving" { "moving" } else { "static" })
}

/// A shot's human name from its definition (one entry of `defs::path_shots`): its own `name`,
/// `label` or `title` when the path gives one ("Kitchen, slow pan"), else area and camera.
/// The longest lines a run's overlay shows (every shot name while measuring, the waits, the
/// camera and Now lines with their widest values): the overlay sizes its stable width to them once.
pub fn sizing_lines(shot_names: &[String]) -> Vec<Line> {
    let n = shot_names.len().max(1) as u32;
    let mut out = vec![];
    let now = |s: Status| Status { frame_ms: Some(1000.0 / 144.0), frame_basis: Some("last second".into()), total_left_s: Some(3599.0), ..s };
    for (i, name) in shot_names.iter().enumerate() {
        let seg = Segment { shot: Some((i as u32 + 1, n)), shot_name: name.clone(), measured: true, role: "measure".into(), left_s: 59.0, len_s: 59.0,
            ..Default::default() };
        out.extend(overlay_lines(&now(Status { stage: Stage::Measuring, segment: Some(seg), camera: Some("not pinned (the game's own camera)".into()),
            time_of_day: Some("12:00 held".into()), ..Default::default() })));
        let next = Segment { shot: None, measured: false, role: "transition".into(), left_s: 59.0, len_s: 59.0, next_shot: Some((i as u32 + 1, n)),
            next_name: name.clone(), next_in_s: 59.0, ..Default::default() };
        out.extend(overlay_lines(&now(Status { stage: Stage::Measuring, segment: Some(next), ..Default::default() })));
    }
    for stage in [Stage::WaitingWorld, Stage::Settling, Stage::CameraSetup, Stage::TitleWait, Stage::Launching] {
        out.extend(overlay_lines(&now(Status { stage, wait_so_far_s: Some(599.0), wait_limit_s: Some(599.0), total_estimated: true, ..Default::default() })));
    }
    out.extend(overlay_lines(&Status { stage: Stage::Measuring, frames_stale_s: Some(99.0), ..Default::default() }));
    for w in [WarmProgress { fraction: 0.99, left_s: Some(3599.0), route_only: true, basis: crate::warmstats::Basis::OtherLayers, ..Default::default() },
              WarmProgress { fraction: 0.99, left_s: Some(3599.0), queue: Some(9999.0), rate_per_s: Some(99.9), made: Some(99999.0),
                             made_expected: Some(99999.0), basis: crate::warmstats::Basis::ThisLayer, ..Default::default() }] {
        out.extend(warm_lines(&w));
    }
    out.extend(overlay_lines(&Status { stage: Stage::WarmupDrain, warmup_pass: true, wait_so_far_s: Some(599.0), wait_limit_s: Some(599.0), ..Default::default() }));
    out.sort_by(|a, b| b.text.chars().count().cmp(&a.text.chars().count()).then_with(|| a.text.cmp(&b.text)));
    out.dedup();
    out.truncate(12);
    // the widest TOTAL TIME LEFT with its reason (Big type)
    let widest = crate::countdown::WaitKind::ALL.into_iter().max_by_key(|k| k.reason().chars().count());
    out.extend(overlay_lines(&Status { stage: Stage::Measuring, total_left_s: Some(3599.0), total_estimated: true, wait: widest, ..Default::default() })
        .into_iter().filter(|l| l.style == Style::Big));
    // the closing lines (Big type, wider than the same text in Normal): the final panel keeps the width
    for result in [format!("all {n} shot{} recorded. The game will close now.", if n == 1 { "" } else { "s" }),
                   "warm-up pass finished. The game closes now and starts again for the measured pass.".to_string()] {
        out.extend(overlay_lines(&Status { stage: Stage::Done, result: Some(result), ..Default::default() }));
    }
    out
}

pub fn shot_label(shot: &serde_json::Value) -> String {
    for k in ["name", "label", "title"] {
        if let Some(n) = shot.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|n| !n.is_empty()) {
            return n.to_string();
        }
    }
    let g = |k: &str| shot.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    shot_name(&g("area"), &g("camera"))
}

/// A scouting entry's id in plain words: "scout-d15-az090-back" is "15 m north, looking back at
/// the start"; "scout-move-outdoor-orbit-a" is "moving: outdoor orbit a". Azimuth 0 is world +X
/// (east in RAGE's world frame), counter-clockwise.
pub fn scout_what(id: &str) -> String {
    if let Some(m) = id.strip_prefix("scout-move-") {
        return format!("moving: {}", m.replace('-', " "));
    }
    let parts: Vec<&str> = id.strip_prefix("scout-").unwrap_or(id).split('-').collect();
    let d = parts.iter().find_map(|p| p.strip_prefix('d').and_then(|x| x.parse::<i64>().ok()));
    let az = parts.iter().find_map(|p| p.strip_prefix("az").and_then(|x| x.parse::<i64>().ok()));
    let look = parts.last().copied().unwrap_or("");
    match (d, az) {
        (Some(d), Some(az)) => {
            const DIRS: [&str; 8] = ["east", "north-east", "north", "north-west", "west", "south-west", "south", "south-east"];
            let dir = DIRS[(((az.rem_euclid(360) as f64) / 45.0).round() as usize) % 8];
            let looking = match look {
                "back" => "looking back at the start",
                "out" => "looking outward",
                o => o,
            };
            format!("{d} m {dir}, {looking}")
        }
        _ => id.to_string(),
    }
}

/// The average frame rate of each measured shot (the run screen's per-shot bars), from the best
/// source the run has (owner, 2026-12-04: every finished shot shows its avg fps):
/// 1. frame times of the shot's own frames: the port's per-frame log ([`ShotFps::push`], fed
///    while the shot is measured) or Bench's present capture ([`ShotFps::push_at`], placed by each
///    present's own time in the shot's measured window): frames over measured seconds, exact;
/// 2. else the layer's 5 s average lines ([`ShotFps::push_average`]) over the shot's measured
///    window, weighted by how much of each line's span falls in it: approximate ([`ShotRate::approx`],
///    shown with "≈").
#[derive(Debug, Clone, Default)]
pub struct ShotFps {
    /// Per shot: (sum of frame times in ms, frames).
    sums: Vec<(f64, u64)>,
    /// Per shot: its measured windows on the host clock (start, end; None while it runs).
    windows: Vec<Vec<(f64, Option<f64>)>>,
    /// The layer's average lines: (host time seen, average fps, seconds the average covers).
    averages: Vec<(f64, f64, f64)>,
}

/// One shot's average frame rate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShotRate {
    pub fps: f64,
    /// From the layer's 5 s averages only (no frame times of the shot's own frames): shown "≈".
    pub approx: bool,
}

impl ShotFps {
    /// Average lines kept (a 5 s line: hours of a run).
    const AVERAGES_KEPT: usize = 10_000;

    /// Add frame times (ms) seen while `shot` (0-based) was being measured.
    pub fn push(&mut self, shot: usize, frame_ms: &[f64]) {
        if self.sums.len() <= shot {
            self.sums.resize(shot + 1, (0.0, 0));
        }
        for m in frame_ms.iter().filter(|m| m.is_finite() && **m > 0.0) {
            self.sums[shot].0 += m;
            self.sums[shot].1 += 1;
        }
    }

    /// Add one frame time (ms) of a frame that started at host time `t`: counted for the shot whose
    /// measured window holds `t` (frames that arrive late, as a present capture's do, still land in
    /// their own shot), dropped outside every measured window.
    pub fn push_at(&mut self, t: f64, frame_ms: f64) {
        if let Some(i) = self.shot_at(t) {
            self.push(i, &[frame_ms]);
        }
    }

    /// The shot whose measured window holds host time `t`.
    pub fn shot_at(&self, t: f64) -> Option<usize> {
        self.windows.iter().position(|ws| ws.iter().any(|(s, e)| *s <= t && e.is_none_or(|e| t < e)))
    }

    /// `shot`'s measured window starts at host time `t` (a shot measured in several segments has
    /// several windows).
    pub fn start(&mut self, shot: usize, t: f64) {
        if self.windows.len() <= shot {
            self.windows.resize(shot + 1, vec![]);
        }
        if !self.windows[shot].last().is_some_and(|w| w.1.is_none()) {
            self.windows[shot].push((t, None));
        }
    }

    /// `shot`'s measured window that is open ends at host time `t`.
    pub fn end(&mut self, shot: usize, t: f64) {
        if let Some(w) = self.windows.get_mut(shot).and_then(|ws| ws.last_mut()).filter(|w| w.1.is_none()) {
            w.1 = Some(t.max(w.0));
        }
    }

    /// A layer's average line seen at host time `t`: `fps` over the `span_s` seconds before it.
    pub fn push_average(&mut self, t: f64, fps: f64, span_s: f64) {
        if !(fps.is_finite() && fps > 0.0 && span_s.is_finite() && span_s > 0.0 && t.is_finite()) {
            return;
        }
        self.averages.push((t, fps, span_s));
        if self.averages.len() > Self::AVERAGES_KEPT {
            let extra = self.averages.len() - Self::AVERAGES_KEPT;
            self.averages.drain(..extra);
        }
    }

    /// One entry per shot at host time `now`: its average frame rate so far, None for a shot with
    /// no frames and no average line over its window yet.
    pub fn rates(&self, shots: usize, now: f64) -> Vec<Option<ShotRate>> {
        (0..shots).map(|i| {
            if let Some(s) = self.sums.get(i).filter(|s| s.1 > 0 && s.0 > 0.0) {
                return Some(ShotRate { fps: s.1 as f64 * 1000.0 / s.0, approx: false });
            }
            // the average lines over the shot's measured windows, each weighted by its overlap
            let (mut frames, mut secs) = (0.0, 0.0);
            for (ws, we) in self.windows.get(i).into_iter().flatten() {
                let we = we.unwrap_or(now);
                for (t, fps, span) in &self.averages {
                    let over = t.min(we) - (t - span).max(*ws);
                    if over > 0.0 {
                        frames += fps * over;
                        secs += over;
                    }
                }
            }
            (secs > 0.0).then(|| ShotRate { fps: frames / secs, approx: true })
        }).collect()
    }

    /// One entry per shot: the average fps so far (exact or approximate), None for a shot with no
    /// frames yet.
    pub fn fps(&self, shots: usize) -> Vec<Option<f64>> {
        self.rates(shots, f64::INFINITY).into_iter().map(|r| r.map(|r| r.fps)).collect()
    }
}

/// A warning on one line, for the overlay: a heading ending in ":" followed by "- " items becomes
/// "heading item; item" (a closing sentence after the items is dropped); other lines are joined
/// with spaces. ("Not exact PortWatch:\n- DLSS Quality → FSR Quality (this port has no DLSS)\n..."
/// gives "Not exact PortWatch: DLSS Quality → FSR Quality (this port has no DLSS)".)
pub fn one_line_warning(w: &str) -> String {
    let lines: Vec<&str> = w.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some(first) = lines.first() else { return String::new() };
    let items: Vec<&str> = lines[1..].iter().filter_map(|l| l.strip_prefix("- ")).collect();
    if first.ends_with(':') && !items.is_empty() {
        format!("{first} {}", items.join("; "))
    } else {
        lines.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shot_fps_is_frames_over_measured_seconds_and_a_finished_shot_keeps_its_value() {
        let mut f = ShotFps::default();
        assert_eq!(f.fps(2), vec![None, None]);
        f.push(0, &[10.0, 10.0, 20.0]);   // 3 frames in 40 ms: 75 fps
        let a = f.fps(2);
        assert_eq!(a[0], Some(75.0));
        assert_eq!(a[1], None);
        f.push(1, &[16.0, 0.0, f64::NAN]);  // bad rows are ignored
        let b = f.fps(2);
        assert_eq!(b[0], Some(75.0));       // shot 0 is final once shot 1 runs
        assert_eq!(b[1], Some(62.5));
    }

    #[test]
    fn shot_fps_falls_back_to_the_layers_5s_averages_over_the_shots_window_marked_approximate() {
        // a layer without a per-frame log (longroad) and no present capture: only its 5 s lines
        let mut f = ShotFps::default();
        f.start(0, 100.0);
        assert_eq!(f.rates(2, 101.0), vec![None, None], "no line over the shot yet");
        f.push_average(103.0, 50.0, 5.0); // 98-103: 3 s in the shot
        let r = f.rates(2, 104.0)[0].unwrap();
        assert!((r.fps - 50.0).abs() < 1e-9 && r.approx, "{r:?}");
        f.push_average(108.0, 60.0, 5.0); // 103-108: 5 s
        f.end(0, 110.0);
        f.start(1, 120.0);
        f.push_average(113.0, 70.0, 5.0); // 108-113: 2 s of shot 0, none of shot 1
        f.push_average(123.0, 90.0, 5.0); // 118-123: none of shot 0
        let r = f.rates(2, 124.0);
        // (50*3 + 60*5 + 70*2) / 10 s
        assert!((r[0].unwrap().fps - 59.0).abs() < 1e-9 && r[0].unwrap().approx, "{r:?}");
        assert!((r[1].unwrap().fps - 90.0).abs() < 1e-9, "{r:?}");
        // a finished shot keeps its value for the rest of the run
        f.end(1, 136.0);
        f.push_average(140.0, 10.0, 5.0);
        assert!((f.rates(2, 200.0)[0].unwrap().fps - 59.0).abs() < 1e-9);
        // bad lines are ignored
        f.push_average(105.0, f64::NAN, 5.0);
        f.push_average(105.0, 0.0, 5.0);
        assert!((f.rates(2, 200.0)[0].unwrap().fps - 59.0).abs() < 1e-9);
    }

    #[test]
    fn shot_fps_from_present_times_lands_in_each_shots_own_window_and_is_exact() {
        let mut f = ShotFps::default();
        f.start(0, 10.0);
        f.push_average(12.0, 30.0, 5.0);
        f.end(0, 20.0);
        f.start(1, 30.0);
        // presents arrive late (an event trace delivers them about a second after): placed by their own time
        for k in 0..100 {
            f.push_at(10.0 + k as f64 * 0.1, 10.0); // shot 0: 100 fps
        }
        f.push_at(25.0, 5.0); // between the shots: no shot's
        f.push_at(9.9, 5.0); // before the first: no shot's
        f.push_at(31.0, 20.0);
        let r = f.rates(2, 32.0);
        assert_eq!(r[0], Some(ShotRate { fps: 100.0, approx: false }), "exact frames win over the averages");
        assert_eq!(r[1], Some(ShotRate { fps: 50.0, approx: false }));
        assert_eq!(f.shot_at(25.0), None);
        assert_eq!(f.shot_at(31.0), Some(1));
    }

    fn texts(s: &Status) -> Vec<String> {
        overlay_lines(s).into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn warm_up_lines_are_labelled_and_never_made_up() {
        use crate::warmstats::Basis;
        // this port warmed up before: the time left to the second, no note
        let w = WarmProgress { fraction: 0.42, left_s: Some(190.0), queue: Some(120.0), rate_per_s: Some(4.2), basis: Basis::ThisLayer, ..Default::default() };
        let s = Status { stage: Stage::Measuring, warmup_pass: true, warm: Some(w), ..Default::default() };
        let t = texts(&s);
        assert!(t.contains(&"Warming shaders: 42 % \u{b7} about 3 min 10 s left".to_string()), "{t:?}");
        assert!(t.iter().any(|l| l.starts_with("Progress: ") && l.ends_with(" 42 %")), "{t:?}");
        assert!(t.contains(&"Compiles: 120 shaders being made, about 4.2 made per second".to_string()), "{t:?}");
        assert!(!t.iter().any(|l| l.starts_with("First warm-up")), "{t:?}");
        // a port's first warm-up: rounded, and said so
        let first = WarmProgress { fraction: 0.1, left_s: Some(13.0 * 60.0), queue: Some(800.0), made: Some(2890.0), ..Default::default() };
        let t = texts(&Status { stage: Stage::Settling, warmup_pass: true, warm: Some(first), ..Default::default() });
        assert!(t.contains(&"Warming shaders: 10 % \u{b7} about 15 min left".to_string()), "{t:?}");
        assert!(t.contains(&"Compiles: 800 shaders being made, compile rate not known yet".to_string()), "{t:?}");
        assert!(t.contains(&"Shaders made so far: 2890".to_string()), "{t:?}");
        assert!(t.contains(&"First warm-up for this port: estimate improves as it goes".to_string()), "{t:?}");
        // before the first world frame: no number
        let est = WarmProgress { fraction: 0.0, left_s: None, ..Default::default() };
        let t = texts(&Status { stage: Stage::Settling, warmup_pass: true, warm: Some(est), ..Default::default() });
        assert!(t.contains(&"Warming shaders: 0 % \u{b7} time left: estimating\u{2026}".to_string()), "{t:?}");
        // no compile counts, other ports' warm-ups
        let ro = WarmProgress { fraction: 0.5, left_s: Some(45.0), route_only: true, basis: Basis::OtherLayers, ..Default::default() };
        let t = texts(&Status { stage: Stage::Measuring, warmup_pass: true, warm: Some(ro), ..Default::default() });
        assert!(t.contains(&"Warming shaders: 50 % \u{b7} under a minute left".to_string()), "{t:?}");
        assert!(t.iter().any(|l| l.starts_with("Compiles: count not available for this port")), "{t:?}");
        assert!(t.contains(&"First warm-up for this port: estimate from other ports, improves as it goes".to_string()), "{t:?}");
        // a guess is "about N %", never 100 % while running, and a route still ahead is a plain time
        let g = WarmProgress { fraction: 1.0 - 1e-12, left_s: Some(40.0), guess: true, route_left_s: Some(30.0), basis: Basis::Default, ..Default::default() };
        let t = texts(&Status { stage: Stage::Measuring, warmup_pass: true, warm: Some(g), ..Default::default() });
        assert!(t.contains(&"Warming shaders: about 99 % \u{b7} about 40 s left".to_string()), "{t:?}");
        let done = WarmProgress { fraction: 1.0, left_s: Some(0.0), draining: true, ..Default::default() };
        assert!(texts(&Status { stage: Stage::WarmupDrain, warmup_pass: true, warm: Some(done), ..Default::default() }).contains(&"Warming shaders: 100 % \u{b7} under a minute left".to_string()));
        // the measured pass shows none of it
        assert!(!texts(&Status { stage: Stage::Measuring, ..Default::default() }).iter().any(|l| l.starts_with("Warming")));
        assert_eq!(min_s(190.0), "3 min 10 s");
        assert_eq!(min_s(120.0), "2 min");
        assert_eq!(min_s(4.2), "5 s");
        assert_eq!(about_coarse(13.0 * 60.0), "about 15 min");
        assert_eq!(about_coarse(12.0 * 60.0), "about 10 min");
        assert_eq!(about_coarse(599.0), "about 10 min");
        assert_eq!(about_coarse(250.0), "about 4 min");
        assert_eq!(about_coarse(90.0), "about 1 to 2 min");
        assert_eq!(about_coarse(10.0), "under a minute");
    }

    #[test]
    fn the_headline_and_the_progress_line_agree() {
        let p = PreloadProgress { fraction: 0.5, left_s: Some(75.0), eta_rough: true, step: "12,900 of about 25,769 shaders".into(), elapsed_s: 80.0, count: Some(12900), ..Default::default() };
        let t = texts(&Status { stage: Stage::Launching, preload: Some(p), ..Default::default() });
        assert!(t.contains(&"Precompiling shaders before the game starts: 50 % \u{b7} about 1 min 15 s left (rough estimate)".to_string()), "{t:?}");
        assert!(t.iter().any(|l| l.starts_with("Progress: ") && l.ends_with(" 50 %")), "{t:?}");
        assert!(!t.iter().any(|l| l.contains("estimating")), "{t:?}");
        // before the first file: "starting, 0:SS" on both lines
        let p = PreloadProgress { starting: true, left_s: Some(170.0), elapsed_s: 7.0, ..Default::default() };
        let t = texts(&Status { stage: Stage::Launching, preload: Some(p), ..Default::default() });
        assert!(t.contains(&"Precompiling shaders before the game starts: starting, 0:07 \u{b7} about 2 min 50 s left".to_string()), "{t:?}");
        assert!(t.iter().any(|l| l.starts_with("Progress: ") && l.ends_with(" starting, 0:07")), "{t:?}");
        let p = PreloadProgress { starting: true, elapsed_s: 7.0, ..Default::default() };
        let t = texts(&Status { stage: Stage::Launching, preload: Some(p), total_unknown: true, ..Default::default() });
        assert!(t.iter().any(|l| l.ends_with("starting, 0:07 \u{b7} time left: not known yet")), "{t:?}");
        assert!(t.contains(&"TOTAL TIME LEFT: unknown (the precompile has no known length)".to_string()), "{t:?}");
        assert!(!t.iter().any(|l| l.contains("0 %") || l.contains("estimating")), "{t:?}");
    }

    #[test]
    fn the_preload_has_its_own_lines() {
        let p = PreloadProgress { fraction: 0.42, left_s: Some(190.0), step: "Compiling 6000 pipelines".into(), elapsed_s: 125.0, ..Default::default() };
        let s = Status { stage: Stage::Launching, preload: Some(p), total_left_s: Some(600.0), total_estimated: true,
                         wait: Some(crate::countdown::WaitKind::Precompile), ..Default::default() };
        assert_eq!(stage_title(&s), "PRECOMPILING SHADERS");
        let t = texts(&s);
        assert!(t.contains(&"TOTAL TIME LEFT: about 10:00 - Precompiling\u{2026}".to_string()), "{t:?}");
        assert!(t.contains(&"Precompiling shaders before the game starts: 42 % \u{b7} about 3 min 10 s left".to_string()), "{t:?}");
        assert!(t.contains(&"Compiling 6000 pipelines: 2:05 so far (the game window opens after it)".to_string()), "{t:?}");
        assert!(!t.iter().any(|l| l.contains("waiting for its window")), "{t:?}");
        let t = texts(&Status { stage: Stage::Launching, preload: Some(PreloadProgress::default()), ..Default::default() });
        assert!(t.iter().any(|l| l.ends_with("time left: estimating\u{2026}")), "{t:?}");
        assert_eq!(stage_title(&Status { stage: Stage::Launching, ..Default::default() }), "LOADING");
    }

    #[test]
    fn a_precompile_without_a_total_shows_a_count_and_no_percent() {
        let p = PreloadProgress { count: Some(12000), elapsed_s: 190.0, indeterminate: true, ..Default::default() };
        let s = Status { stage: Stage::Launching, preload: Some(p), total_unknown: true, wait: Some(crate::countdown::WaitKind::Precompile), ..Default::default() };
        let t = texts(&s);
        assert!(t.contains(&"Precompiling shaders: 12,000 so far \u{b7} 3:10 elapsed (this port doesn't say how many in total)".to_string()), "{t:?}");
        assert!(t.contains(&"TOTAL TIME LEFT: unknown (the precompile has no known length)".to_string()), "{t:?}");
        assert!(!t.iter().any(|l| l.contains('%') || l.contains("left:") || l.contains("estimating") || l.contains("about")), "{t:?}");
        let p = PreloadProgress { elapsed_s: 5.0, indeterminate: true, ..Default::default() };
        let t = texts(&Status { stage: Stage::Launching, preload: Some(p), total_unknown: true, ..Default::default() });
        assert!(t.contains(&"Precompiling shaders: started, waiting for the port's first count \u{b7} 0:05 elapsed".to_string()), "{t:?}");
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn a_known_total_shows_a_percent_capped_at_99_and_a_rough_eta() {
        let p = PreloadProgress { fraction: 0.9999, left_s: Some(90.0), eta_rough: true, step: "25,000 of about 25,985 shaders".into(), elapsed_s: 172.0, ..Default::default() };
        let t = texts(&Status { stage: Stage::Launching, preload: Some(p), ..Default::default() });
        assert!(t.contains(&"Precompiling shaders before the game starts: 99 % \u{b7} about 1 min 30 s left (rough estimate)".to_string()), "{t:?}");
        let p = PreloadProgress { fraction: 1.0, left_s: Some(0.0), step: "x".into(), ..Default::default() };
        let t = texts(&Status { stage: Stage::Launching, preload: Some(p), ..Default::default() });
        assert!(t[1..].iter().any(|l| l.contains("100 %")), "{t:?}");
    }

    #[test]
    fn clock_format() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(38.2), "0:39");
        assert_eq!(clock(370.0), "6:10");
        assert_eq!(clock(-5.0), "0:00");
        assert_eq!(clock(f64::NAN), "0:00");
        assert_eq!(clock(3725.0), "1:02:05");
    }

    #[test]
    fn preparing() {
        let s = Status { stage: Stage::Preparing, waiting_for: Some("checking the computer is quiet".into()), total_left_s: Some(370.0), total_estimated: true, ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  PREPARING", "TOTAL TIME LEFT: about 6:10", "Preparing: checking the computer is quiet"]);
        assert_eq!(overlay_lines(&s)[0].style, Style::Header);
        assert_eq!(overlay_lines(&s)[1].style, Style::Big);
    }

    #[test]
    fn launching_and_title_wait() {
        let s = Status { stage: Stage::Launching, wait_so_far_s: Some(4.0), wait_limit_s: Some(60.0), total_left_s: Some(400.0), total_estimated: true, ..Default::default() };
        assert_eq!(texts(&s)[2], "Starting the game, waiting for its window: 0:04 so far (gives up at 1:00)");
        let s = Status { stage: Stage::TitleWait, wait_so_far_s: Some(20.0), wait_limit_s: Some(120.0), ..s };
        assert_eq!(texts(&s)[0], "GTAVI-Bench  LOADING");
        assert_eq!(texts(&s)[2], "Waiting for the title screen: 0:20 so far (gives up at 2:00)");
    }

    #[test]
    fn a_warmup_pass_never_shows_a_wait_limit() {
        for st in [Stage::Launching, Stage::TitleWait, Stage::WaitingWorld, Stage::Settling, Stage::WarmupDrain] {
            let s = Status { stage: st, warmup_pass: true, wait_so_far_s: Some(20.0), wait_limit_s: Some(120.0), ..Default::default() };
            assert!(texts(&s).iter().all(|l| !l.contains("gives up")), "{:?}: {:?}", st, texts(&s));
            assert!(texts(&s).iter().any(|l| l.contains("0:20 so far")), "the time so far stays");
        }
        let s = Status { stage: Stage::WaitingWorld, wait_so_far_s: Some(20.0), wait_limit_s: Some(120.0), ..Default::default() };
        assert!(texts(&s).iter().any(|l| l.contains("gives up at 2:00")), "a measured pass keeps it");
    }

    #[test]
    fn title_screen() {
        let s = Status { stage: Stage::Title, title_presses: 1, title_max_presses: 3, total_left_s: Some(330.0), total_estimated: true, ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  TITLE SCREEN", "TOTAL TIME LEFT: about 5:30", "Title screen: pressed A (1 of 3)"]);
        let s = Status { title_presses: 0, ..s };
        assert_eq!(texts(&s)[2], "Title screen: found, pressing A soon");
    }

    #[test]
    fn waiting_for_the_world_has_the_estimate_and_the_limit() {
        let s = Status { stage: Stage::WaitingWorld, wait_so_far_s: Some(72.0), wait_limit_s: Some(600.0), total_left_s: Some(290.0), total_estimated: true,
            frame_ms: Some(16.0), ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  WAITING FOR THE WORLD", "TOTAL TIME LEFT: about 4:50", "Waiting for the world: 1:12 so far (gives up at 10:00)",
            "Now: 62 fps, 16 ms per frame"]);
    }

    #[test]
    fn now_line_labels_its_basis_and_says_when_frames_stop() {
        let base = Status { stage: Stage::Measuring, segment: Some(Segment { shot: Some((1, 4)), measured: true, shot_name: "a".into(), left_s: 5.0, len_s: 10.0,
            ..Default::default() }), ..Default::default() };
        let mut nf = NowFrames::default();
        let mut s = base.clone();
        nf.apply(100.0, &mut s);
        assert!(!texts(&s).iter().any(|t| t.starts_with("Now:")), "nothing seen yet: no line");
        // 2 s of 60 fps then 0.6 s of 25 fps: the median of the last second follows within the second
        let mut t = 0.0;
        let mut rows = vec![];
        while t < 2000.0 {
            t += 16.667;
            rows.push((t, 16.667));
        }
        nf.push_frames(&rows, 100.0);
        let mut s = base.clone();
        nf.apply(100.1, &mut s);
        assert!(texts(&s).contains(&"Now: 60 fps, 17 ms per frame (last second)".to_string()), "{:?}", texts(&s));
        let mut rows = vec![];
        for _ in 0..24 {
            t += 40.0;
            rows.push((t, 40.0));
        }
        nf.push_frames(&rows, 101.0);
        let mut s = base.clone();
        nf.apply(101.0, &mut s);
        assert!(texts(&s).contains(&"Now: 25 fps, 40 ms per frame (last second)".to_string()), "{:?}", texts(&s));
        // only the last second is kept
        assert!(nf.recent.iter().all(|r| r.0 > t - NowFrames::WINDOW_MS) && nf.recent.len() < 50, "{}", nf.recent.len());
        // nothing new: the value holds for 2 s, then the line says so
        let mut s = base.clone();
        nf.apply(102.9, &mut s);
        assert!(texts(&s).iter().any(|t| t.starts_with("Now: 25 fps")), "{:?}", texts(&s));
        let mut s = base.clone();
        nf.apply(105.4, &mut s);
        assert!(texts(&s).contains(&"Now: no new frames for 4 s".to_string()), "{:?}", texts(&s));
        // frames again: the number comes back
        nf.push_frames(&[(t + 16.0, 16.0)], 106.0);
        let mut s = base.clone();
        nf.apply(106.0, &mut s);
        assert!(texts(&s).iter().any(|t| t.starts_with("Now: ") && t.ends_with("(last second)")), "{:?}", texts(&s));
    }

    #[test]
    fn sizing_lines_hold_the_longest_shot_line() {
        let names = vec!["Short".to_string(), "Kitchen, slow dolly toward the fridge".to_string()];
        let l = sizing_lines(&names);
        assert!(l.iter().any(|l| l.text.contains("Kitchen, slow dolly toward the fridge")), "{l:?}");
        // 12 widest lines, the widest TOTAL TIME LEFT with its reason (eta), and the closing lines
        assert!(l.len() <= 18 && !l.is_empty(), "{} lines: {l:?}", l.len());
        // defect 22: the final DONE panel must not be wider than the run's panel
        assert!(l.iter().any(|l| l.text == "DONE: all 2 shots recorded. The game will close now."), "{l:?}");
    }

    #[test]
    fn now_from_the_layers_average_line() {
        let mut nf = NowFrames::default();
        nf.push_average(20.0, 50.0);
        assert_eq!(nf.value(55.0), NowValue::Frames { ms: 20.0, basis: "port's recent average" });
        assert_eq!(nf.value(63.0), NowValue::Stale { for_s: 13.0 });
    }

    #[test]
    fn settling() {
        let s = Status { stage: Stage::Settling, wait_so_far_s: Some(10.0), wait_limit_s: Some(360.0), total_left_s: Some(260.0), total_estimated: true, ..Default::default() };
        let t = texts(&s);
        assert_eq!(t[0], "GTAVI-Bench  SETTLING");
        assert_eq!(t[2], "Waiting for the scene to settle: 0:10 so far (gives up at 6:00)");
    }

    #[test]
    fn measuring_a_shot() {
        let s = Status { stage: Stage::Measuring, total_left_s: Some(125.0),
            segment: Some(Segment { shot: Some((3, 4)), shot_name: "Outdoor, static camera".into(), measured: true, role: "measure".into(), id: "out-static".into(),
                left_s: 37.4, len_s: 55.0, moving: false, ..Default::default() }),
            frame_ms: Some(43.0), camera: Some("pinned".into()), time_of_day: Some("12:00 held".into()),
            warnings: vec!["shaders not warm, results flagged".into()], ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  MEASURING", "TOTAL TIME LEFT: 2:05", "Shot 3 of 4: Outdoor, static camera", "This shot: 0:38 left of 0:55 (measured: don't touch the game)",
            "Now: 23 fps, 43 ms per frame", "Camera: pinned   Time of day: 12:00 held", "Warning: shaders not warm, results flagged"]);
        assert_eq!(overlay_lines(&s)[6].style, Style::Warn);
    }

    #[test]
    fn measuring_an_unmeasured_segment() {
        let s = Status { stage: Stage::Measuring, total_left_s: Some(200.0),
            segment: Some(Segment { shot: None, measured: false, role: "settle".into(), id: "settle".into(), left_s: 8.0, len_s: 10.0, ..Default::default() }),
            ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  SETTLING", "TOTAL TIME LEFT: 3:20", "Camera settling before the shots: 0:08 left of 0:10, not measured"]);
        let s = Status { segment: Some(Segment { role: "transition".into(), id: "to-garden".into(), left_s: 3.0, len_s: 5.0, ..Default::default() }), ..s };
        assert_eq!(texts(&s)[2], "Camera moving to the next shot: 0:03 left of 0:05, not measured");
    }

    #[test]
    fn warmup_pass_header() {
        let s = Status { stage: Stage::Measuring, warmup_pass: true, total_left_s: Some(60.0),
            segment: Some(Segment { shot: Some((1, 4)), measured: true, shot_name: "Indoor, static camera".into(), left_s: 5.0, len_s: 10.0, ..Default::default() }),
            ..Default::default() };
        assert_eq!(texts(&s)[0], "GTAVI-Bench  WARMING UP SHADERS");
        // a warm-up's shots are not measured: no "don't touch the game" bracket
        assert_eq!(texts(&s)[3], "This shot: 0:05 left of 0:10 (warm-up, not measured)");
        let s = Status { stage: Stage::WaitingWorld, ..s };
        assert_eq!(texts(&s)[0], "GTAVI-Bench  WAITING FOR THE WORLD (warm-up pass)");
    }

    #[test]
    fn scouting() {
        let s = Status { stage: Stage::Scouting, total_left_s: Some(100.0),
            scout: Some(Scout { n: 12, of: 36, what: scout_what("scout-d15-az090-back"), left_s: 100.0 }), camera: Some("moving (path)".into()), ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  SCOUTING", "TOTAL TIME LEFT: 1:40", "Spot 12 of 36: 15 m north, looking back at the start",
            "Scouting: 1:40 left (not measured)", "Camera: moving (path)"]);
        // scouting is never a shot
        assert!(texts(&s).iter().all(|l| !l.contains("Shot")));
    }

    #[test]
    fn an_18_shot_path_counts_its_real_shots_and_names_the_next() {
        let shots: Vec<serde_json::Value> = (1..=18).map(|i| if i == 8 { serde_json::json!({"id": "kitchen-pan", "name": "Kitchen, slow pan", "area": "indoor", "camera": "moving"}) }
            else { serde_json::json!({"id": format!("s{i}"), "area": "outdoor", "camera": "static"}) }).collect();
        let of = shots.len() as u32;
        let s = Status { stage: Stage::Measuring, total_left_s: Some(150.0),
            segment: Some(Segment { shot: Some((8, of)), shot_name: shot_label(&shots[7]), measured: true, role: "measure".into(), id: "kitchen-pan".into(),
                left_s: 9.2, len_s: 12.0, moving: true, ..Default::default() }), ..Default::default() };
        assert_eq!(texts(&s)[2..4], ["Shot 8 of 18: Kitchen, slow pan", "This shot: 0:10 left of 0:12 (measured: don't touch the game)"]);
        // between shots: what comes next and when
        let s = Status { segment: Some(Segment { shot: None, measured: false, role: "transition".into(), id: "to-kitchen".into(), left_s: 1.6, len_s: 2.0,
            next_shot: Some((8, of)), next_name: shot_label(&shots[7]), next_in_s: 1.6, ..Default::default() }), ..s };
        assert_eq!(texts(&s)[2..4], ["Camera moving to the next shot: 0:02 left of 0:02, not measured", "Next: Shot 8 of 18: Kitchen, slow pan, in 0:02"]);
        assert_eq!(shot_label(&shots[0]), "Outdoor, static camera");
    }

    #[test]
    fn closing_reporting_done_failed() {
        let s = Status { stage: Stage::Closing, wait_so_far_s: None, wait_limit_s: Some(30.0), ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  CLOSING", "Closing the game (gives up at 0:30)"]);
        let s = Status { stage: Stage::Reporting, ..Default::default() };
        assert_eq!(texts(&s)[0], "GTAVI-Bench  WRITING REPORT");
        let s = Status { stage: Stage::Done, result: Some("1 of 4 shots measured. The game will close now.".into()), ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  DONE", "DONE: 1 of 4 shots measured. The game will close now."]);
        let s = Status { stage: Stage::Failed, result: Some("the world was not reached within 10:00".into()), ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  FAILED", "FAILED: the world was not reached within 10:00"]);
        assert_eq!(overlay_lines(&s)[1].style, Style::Big);
    }

    #[test]
    fn a_multi_line_warning_is_one_line_on_the_overlay() {
        // the closest-PortWatch warning: its heading, then its items; the closing sentence dropped
        let w = "Not exact PortWatch:\n- DLSS Quality \u{2192} FSR Quality (this port has no DLSS)\n- output 3840x2160 \u{2192} 2560x1440 (desktop)\nThe run is allowed and marked \"not exact\".";
        assert_eq!(one_line_warning(w), "Not exact PortWatch: DLSS Quality \u{2192} FSR Quality (this port has no DLSS); output 3840x2160 \u{2192} 2560x1440 (desktop)");
        let s = Status { stage: Stage::Measuring, warnings: vec![w.into()], ..Default::default() };
        assert!(texts(&s).iter().any(|t| t.starts_with("Warning: Not exact PortWatch: DLSS Quality")), "{:?}", texts(&s));
        // lines without items are joined; a one-line warning is unchanged
        assert_eq!(one_line_warning("Camera not pinned: no map.\nThe run goes ahead."), "Camera not pinned: no map. The run goes ahead.");
        assert_eq!(one_line_warning("This port cannot apply: ray_tracing=hardware."), "This port cannot apply: ray_tracing=hardware.");
    }

    #[test]
    fn no_bare_number_and_warnings_capped() {
        let s = Status { stage: Stage::Measuring, total_left_s: Some(5.0), warnings: vec!["a".into(), "b".into(), "c".into(), "d".into()], ..Default::default() };
        let t = texts(&s);
        assert_eq!(&t[t.len() - 3..], ["Warning: a", "Warning: b", "(and 2 more warnings in the launcher)"]);
        // every line has a label: none is just a number or a time
        for st in [Stage::Preparing, Stage::Launching, Stage::TitleWait, Stage::Title, Stage::WaitingWorld, Stage::Settling, Stage::CameraSetup, Stage::Measuring,
                   Stage::Scouting, Stage::Closing] {
            let s = Status { stage: st, total_left_s: Some(61.0), wait_so_far_s: Some(3.0), wait_limit_s: Some(9.0),
                wait: crate::countdown::WaitKind::for_stage(st), ..Default::default() };
            for l in overlay_lines(&s) {
                assert!(l.text.chars().any(|c| c.is_alphabetic()), "{st:?}: {:?}", l.text);
            }
        }
    }

    #[test]
    fn the_reason_follows_the_time_on_the_same_line() {
        use crate::countdown::WaitKind;
        let s = Status { stage: Stage::Settling, wait_so_far_s: Some(40.0), wait_limit_s: Some(360.0), total_left_s: Some(188.0), total_estimated: true,
            wait: Some(WaitKind::Settle), ..Default::default() };
        let l = overlay_lines(&s);
        assert_eq!(l[1].text, "TOTAL TIME LEFT: about 3:08 - Settling\u{2026}");
        assert_eq!(l[1].style, Style::Big);
        assert_eq!(l[2].text, "Waiting for the scene to settle: 0:40 so far (gives up at 6:00)");
        // the camera setup between ready and the shots
        let s = Status { stage: Stage::CameraSetup, wait_so_far_s: Some(12.0), total_left_s: Some(400.0), total_estimated: true, wait: Some(WaitKind::Camera),
            ..Default::default() };
        assert_eq!(texts(&s), ["GTAVI-Bench  SETTING UP THE CAMERA", "TOTAL TIME LEFT: about 6:40 - Camera setup\u{2026}",
            "Setting up the camera, the clock and the time of day: 0:12 so far"]);
        // no wait: no reason
        let s = Status { stage: Stage::Measuring, total_left_s: Some(125.0), ..Default::default() };
        assert_eq!(texts(&s)[1], "TOTAL TIME LEFT: 2:05");
    }

    #[test]
    fn a_stream_gate_counts_down_and_says_why() {
        use crate::countdown::{At, Learned, TotalClock, WaitKind};
        let mut k = TotalClock::new(&serde_json::json!({"typical_stream_s": 30}), 0.0, 60.0, &Learned::default());
        // a gate before segment 2 (now) and one before segment 4 (ahead)
        k.gates = vec![false, false, true, false, true];
        k.gates_from = 3;
        let seg = Segment { shot: None, measured: false, role: "settle".into(), id: "house-yard-wide-settle".into(), left_s: 11.0, len_s: 11.0,
            next_shot: Some((4, 12)), next_name: "House yard, wide".into(), next_in_s: 11.0, ..Default::default() };
        let mut shown = vec![];
        for (i, so_far) in [0.0, 10.0, 20.0].into_iter().enumerate() {
            // the timeline is held at 200 s left while the gate waits
            let (raw, est) = k.raw(At { stage: Stage::Measuring, wait: Some(WaitKind::Stream), so_far_s: so_far, timeline_left_s: Some(200.0) }, 0.0).unwrap();
            let (v, est) = k.show(raw, est, 1000.0 + so_far);
            let s = Status { stage: Stage::Measuring, segment: Some(seg.clone()), total_left_s: Some(v), total_estimated: est, wait: Some(WaitKind::Stream),
                wait_so_far_s: Some(so_far), wait_limit_s: Some(60.0), ..Default::default() };
            let t = texts(&s);
            assert!(t[1].starts_with("TOTAL TIME LEFT: about ") && t[1].ends_with(" - Loading area\u{2026}"), "{i}: {t:?}");
            assert!(t.contains(&format!("Loading the area after the camera's jump: {} so far (gives up at 1:00)", clock(so_far))), "{t:?}");
            shown.push(t[1].clone());
        }
        // 30 s for this gate, 30 s for the next, 200 s of timeline: 4:20, then 4:10, then 4:00
        assert_eq!(shown, ["TOTAL TIME LEFT: about 4:20 - Loading area\u{2026}", "TOTAL TIME LEFT: about 4:10 - Loading area\u{2026}",
            "TOTAL TIME LEFT: about 4:00 - Loading area\u{2026}"]);
    }

    #[test]
    fn sizing_lines_hold_the_widest_reason() {
        let l = sizing_lines(&["Shot".to_string()]);
        assert!(l.iter().any(|l| l.style == Style::Big && l.text.starts_with("TOTAL TIME LEFT: about 59:59 - ")), "{l:?}");
    }

    #[test]
    fn estimate() {
        let t = Typical::default();
        assert_eq!(estimate_total_left(Stage::Preparing, 0.0, t, 200.0), Some(294.0));
        assert_eq!(estimate_total_left(Stage::Title, 0.0, t, 200.0), Some(268.0));
        assert_eq!(estimate_total_left(Stage::WaitingWorld, 20.0, t, 200.0), Some(22.0 + 26.0 + 200.0));
        // past the typical length: a floor, never zero
        assert_eq!(estimate_total_left(Stage::WaitingWorld, 300.0, t, 200.0), Some(15.0 + 26.0 + 200.0));
        assert_eq!(estimate_total_left(Stage::Settling, 40.0, t, 200.0), Some(205.0));
        assert_eq!(estimate_total_left(Stage::Measuring, 0.0, t, 200.0), None);
        let c = Typical::from_config(&serde_json::json!({"typical_world_s": 120.0, "typical_settle_s": -1}));
        assert_eq!((c.world_s, c.settle_s), (120.0, 26.0));
    }

    #[test]
    fn names() {
        assert_eq!(shot_name("outdoor", "static"), "Outdoor, static camera");
        assert_eq!(shot_name("indoor", "moving"), "Indoor, moving camera");
        assert_eq!(scout_what("scout-d35-az225-out"), "35 m south-west, looking outward");
        assert_eq!(scout_what("scout-d15-az000-back"), "15 m east, looking back at the start");
        assert_eq!(scout_what("scout-move-outdoor-orbit-a"), "moving: outdoor orbit a");
        assert_eq!(scout_what("odd"), "odd");
    }

    #[test]
    fn serde_shape() {
        let l = Line::new(Style::Big, "x");
        assert_eq!(serde_json::to_value(&l).unwrap(), serde_json::json!({"text": "x", "style": "big"}));
    }
}

#[cfg(test)]
mod overall_tests {
    use super::*;

    fn texts(s: &Status) -> Vec<String> {
        overlay_lines(s).into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn the_precompile_is_the_first_half_and_the_route_the_second() {
        assert!((Overall::precompile(0.88, "x").fraction - 0.44).abs() < 1e-9);
        assert!(Overall::precompile(1.0, "x").fraction < 0.5);
        assert_eq!(Overall::in_game(0.0).fraction, 0.5);
        assert!((Overall::in_game(0.5).fraction - 0.75).abs() < 1e-9);
        assert_eq!(Overall::in_game(1.0).fraction, 1.0);
    }

    #[test]
    fn one_headline_and_one_bar_over_both_steps() {
        let p = PreloadProgress { fraction: 0.88, left_s: Some(1.0), step: "23,000 of about 25,985 shaders".into(), elapsed_s: 170.0, count: Some(23000), ..Default::default() };
        let o = Overall::precompile(p.fraction, &format!("precompiling, {}", p.step));
        let t = texts(&Status { stage: Stage::Launching, preload: Some(p), overall: Some(o), ..Default::default() });
        assert!(t.contains(&"Warming up shaders: 44 % (step 1 of 2: precompiling, 23,000 of about 25,985 shaders)".to_string()), "{t:?}");
        assert!(t.iter().any(|l| l.starts_with("Progress: ") && l.ends_with(" 44 %")), "{t:?}");
        assert!(t.iter().any(|l| l.starts_with("Step 1 of 2: Precompiling shaders before the game starts: 88 %")), "{t:?}");
        // the game: the same headline form, the second half
        let o = Overall::in_game(0.28);
        let w = WarmProgress { fraction: 0.28, left_s: Some(120.0), ..Default::default() };
        let t = texts(&Status { stage: Stage::Measuring, warm: Some(w), overall: Some(o), ..Default::default() });
        assert!(t.contains(&"Warming up shaders: 64 % (step 2 of 2: in game)".to_string()), "{t:?}");
        assert!(t.iter().any(|l| l.starts_with("Progress: ") && l.ends_with(" 64 %")), "{t:?}");
        // no precompile step: the game route keeps its own 0-100 %
        let w = WarmProgress { fraction: 0.28, left_s: Some(120.0), ..Default::default() };
        let t = texts(&Status { stage: Stage::Measuring, warm: Some(w), ..Default::default() });
        assert!(t.iter().any(|l| l.starts_with("Warming shaders: 28 %")), "{t:?}");
    }

    #[test]
    fn warm_then_measure_splits_one_bar_by_part() {
        // with a precompile: thirds; without: halves (owner, 2026-12-04)
        assert_eq!(wtm_range(WtmPart::Precompile, true), (0.0, 1.0 / 3.0));
        assert_eq!(wtm_range(WtmPart::Warmup, true), (1.0 / 3.0, 2.0 / 3.0));
        assert_eq!(wtm_range(WtmPart::Measured, true), (2.0 / 3.0, 1.0));
        assert_eq!(wtm_range(WtmPart::Warmup, false), (0.0, 0.5));
        assert_eq!(wtm_range(WtmPart::Measured, false), (0.5, 1.0));
        let o = |p, f, pre| Overall::warm_then_measure(p, f, pre, "x");
        // a part before the measured one never reaches its end; the measured part reaches 100 %
        assert!(o(WtmPart::Precompile, 1.0, true).fraction < 1.0 / 3.0);
        assert!(o(WtmPart::Warmup, 1.0, false).fraction < 0.5);
        assert_eq!(o(WtmPart::Measured, 1.0, false).fraction, 1.0);
        assert_eq!(o(WtmPart::Warmup, 0.5, false).fraction, 0.25);
        assert!((o(WtmPart::Warmup, 0.5, true).fraction - 0.5).abs() < 1e-9);
        // never back: every part's fractions in order, across the parts
        for pre in [true, false] {
            let mut last = -1.0;
            let parts: &[WtmPart] = if pre { &[WtmPart::Precompile, WtmPart::Warmup, WtmPart::Measured] } else { &[WtmPart::Warmup, WtmPart::Measured] };
            for &p in parts {
                for i in 0..=10 {
                    let f = o(p, i as f64 / 10.0, pre).fraction;
                    assert!(f >= last, "{p:?} {i}: {f} < {last}");
                    last = f;
                }
            }
        }
        // steps: 1-2-3 with a precompile, 1-2 without
        assert_eq!((o(WtmPart::Precompile, 0.0, true).step, o(WtmPart::Warmup, 0.0, true).step, o(WtmPart::Measured, 0.0, true).step), (1, 2, 3));
        assert_eq!((o(WtmPart::Warmup, 0.0, false).step, o(WtmPart::Measured, 0.0, false).step, o(WtmPart::Measured, 0.0, false).of), (1, 2, 2));
        assert!(o(WtmPart::Measured, 0.0, true).measured && !o(WtmPart::Warmup, 0.0, true).measured);
        // the old two-step warm-up bar is unchanged
        assert_eq!(Overall::in_game(0.5).of(), 2);
    }

    #[test]
    fn warm_then_measure_says_not_measured_until_the_measured_pass() {
        // the warm-up route: its lines replaced by the overall headline, "(warm-up, not measured)"
        let w = WarmProgress { fraction: 0.5, left_s: Some(120.0), ..Default::default() };
        let warm = Overall::warm_then_measure(WtmPart::Warmup, 0.5, false, "warm-up route");
        let t = texts(&Status { stage: Stage::Measuring, warmup_pass: true, warm: Some(w), overall: Some(warm.clone()), ..Default::default() });
        assert!(t.iter().any(|l| l.starts_with("Warming up shaders (warm-up, not measured): 25 % of the test (step 1 of 2: warm-up route)")), "{t:?}");
        assert!(t.iter().any(|l| l.starts_with("Progress: ") && l.ends_with(" 25 %")), "{t:?}");
        assert!(!t.iter().any(|l| l.contains("measured, don't touch")), "{t:?}");
        // a loading wait in the warm-up: the bar stays on screen
        let t = texts(&Status { stage: Stage::WaitingWorld, warmup_pass: true, overall: Some(Overall::warm_then_measure(WtmPart::Warmup, 0.0, false, "loading the game")), ..Default::default() });
        assert!(t.iter().any(|l| l.starts_with("Progress: ") && l.contains("warm-up, not measured")), "{t:?}");
        // the measured pass: its own lines, plus the bar saying measured
        let m = Overall::warm_then_measure(WtmPart::Measured, 0.5, false, "measured pass");
        let t = texts(&Status { stage: Stage::Measuring, overall: Some(m), ..Default::default() });
        assert!(t.iter().any(|l| l.starts_with("Progress: ") && l.contains("75 %") && l.contains("(step 2 of 2: measured, don't touch the game)")), "{t:?}");
        assert!(!t.iter().any(|l| l.contains("not measured")), "{t:?}");
        // done: no bar line
        let t = texts(&Status { stage: Stage::Done, overall: Some(Overall::warm_then_measure(WtmPart::Measured, 1.0, false, "")), ..Default::default() });
        assert!(!t.iter().any(|l| l.starts_with("Progress: ")), "{t:?}");
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    fn texts(l: &[Line]) -> Vec<String> {
        l.iter().map(|l| l.text.clone()).collect()
    }

    #[test]
    fn ticked_lines_count_on_by_themselves() {
        let lines = vec![
            Line::new(Style::Header, "GTAVI-Bench  STARTING"),
            Line::new(Style::Big, "TOTAL TIME LEFT: about 13:42 - Precompiling\u{2026}"),
            Line::new(Style::Normal, "Starting the game, waiting for its window: 0:19 so far (gives up at 10:00)"),
            Line::new(Style::Normal, "Making pipelines (part 2 of 3) \u{b7} 59:58 so far \u{b7} about 40 min left"),
            Line::new(Style::Normal, "The port has printed nothing new for 0:42"),
            Line::new(Style::Normal, "Time of day: 12:00 held"),
        ];
        assert_eq!(tick_lines(&lines, 0.9), lines, "under a second nothing changes");
        assert_eq!(texts(&tick_lines(&lines, 5.4)), [
            "GTAVI-Bench  STARTING",
            "TOTAL TIME LEFT: about 13:37 - Precompiling\u{2026}",
            "Starting the game, waiting for its window: 0:24 so far (gives up at 10:00)",
            "Making pipelines (part 2 of 3) \u{b7} 1:00:03 so far \u{b7} about 40 min left",
            "The port has printed nothing new for 0:47",
            "Time of day: 12:00 held",
        ]);
        // the countdown holds at its floor, never 0:00 by itself
        let t = tick_lines(&[Line::new(Style::Big, "TOTAL TIME LEFT: 0:30")], 600.0);
        assert_eq!(t[0].text, "TOTAL TIME LEFT: 0:05");
        let t = tick_lines(&[Line::new(Style::Big, "TOTAL TIME LEFT: 0:03")], 10.0);
        assert_eq!(t[0].text, "TOTAL TIME LEFT: 0:03", "already under the floor: held where it is");
        assert_eq!(texts(&tick_lines(&[Line::new(Style::Normal, "x")], f64::NAN)), ["x"]);
    }

    #[test]
    fn the_window_wait_says_what_the_port_prints() {
        let s = Status { stage: Stage::Launching, total_left_s: Some(600.0), total_estimated: true, wait_so_far_s: Some(19.0), wait_limit_s: Some(600.0),
            port_says: Some("victory_gpu::host: host D3D12 device ready".into()), port_quiet_s: Some(42.0), ..Default::default() };
        assert_eq!(texts(&overlay_lines(&s))[2..], [
            "Starting the game, waiting for its window: 0:19 so far (gives up at 10:00)",
            "The port says: victory_gpu::host: host D3D12 device ready",
            "The port has printed nothing new for 0:42",
        ]);
        let quiet = Status { port_quiet_s: Some(2.0), ..s.clone() };
        assert_eq!(overlay_lines(&quiet).len(), 4, "a short silence is not said");
        let none = Status { port_says: None, port_quiet_s: Some(12.0), ..s.clone() };
        assert_eq!(overlay_lines(&none).last().unwrap().text, "The port has printed nothing yet");
        // a preload: its own lines, and only a long silence
        let p = PreloadProgress { fraction: 0.4, left_s: Some(600.0), step: "making pipelines: 1,000 of 83,562".into(), elapsed_s: 200.0, ..Default::default() };
        let pre = Status { preload: Some(p), port_quiet_s: Some(30.0), ..s.clone() };
        assert!(!texts(&overlay_lines(&pre)).iter().any(|t| t.starts_with("The port")), "{:?}", texts(&overlay_lines(&pre)));
        let pre = Status { port_quiet_s: Some(120.0), ..pre };
        assert_eq!(overlay_lines(&pre).last().unwrap().text, "The port has printed nothing new for 2:00");
        // the report: a time so far that ticks
        let r = Status { stage: Stage::Reporting, wait_so_far_s: Some(0.0), ..Default::default() };
        assert_eq!(overlay_lines(&r)[1].text, "Writing the report from the recorded frames: 0:00 so far");
    }

    #[test]
    fn closing_says_its_step_and_ticks() {
        let done = Status { stage: Stage::Done, result: Some("all 6 shots recorded. The game will close now.".into()), ..Default::default() };
        let before = texts(&overlay_lines(&done));
        let closing = Status { waiting_for: Some("stopping the video recorder".into()), wait_so_far_s: Some(7.0), ..done.clone() };
        let t = texts(&overlay_lines(&closing));
        assert_eq!(t[..before.len()], before[..], "the final message stays");
        assert_eq!(t.last().unwrap(), "Closing the game, stopping the video recorder: 0:07 so far");
        assert_eq!(texts(&tick_lines(&overlay_lines(&closing), 3.0)).last().unwrap(), "Closing the game, stopping the video recorder: 0:10 so far");
        let failed = Status { stage: Stage::Failed, result: Some("cancelled. The game will close now.".into()), ..closing };
        assert!(texts(&overlay_lines(&failed)).last().unwrap().starts_with("Closing the game, stopping"));
    }
}
