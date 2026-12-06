# gtavi-bench design

gtavi-bench measures a console game running on Windows under a compatibility layer,
without a person at the keyboard: it starts the game with a named settings preset, loads a frozen
save, holds or moves the camera along a fixed path for exact durations, records frame times,
process memory, CPU and a video, closes the game, and writes a report that follows a versioned
JSON schema.

Status: the definitions, the report schema, the report builder, validation, summaries,
comparisons, the sanitiser, the launcher, layer detection, run planning, the collectors, the
updater and the **launch sequence** are implemented. The launch sequence is tested end to end
against a fake game (`tests/fakegame.py`, a test-only process that imitates the reference layer's
logs, window, camera and clock); it has not run against the real game yet (see
`docs/GAME-RUN-PLAN.md`). Run and `launch --run` start the game directly: pressing them is the consent. The tool never closes a program it did not start.

## Pieces

```
config.toml ──────┐ (machine-specific; never committed)   ~/.../gtavi-bench/launcher.json (last choices)
presets/*.toml ───┤                                                  │
paths/*.json ─────┼──► launcher (window / `launch`) ──► plan_run ──► launch (refused in this milestone)
scenarios/*.toml ─┤          │  layer folder ──► detect ──► adapters/<family>.toml
adapters/*.toml ──┘          │  preset + per-setting changes ──► resolved settings ──► layer channels
                             ▼
       <output>/<stamp>[-<layer>]-<scenario>-<preset>[-custom]/ : run.json, system.json, pretest.json, frames.csv,
       markers.jsonl, procmem.csv, gpumem.csv, host.csv, gpu.csv, events.jsonl, video.mp4, video-markers.json,
       stills/<shot-id>.jpg, stills/contact.jpg, report.json, summary.md
                             ▼
               report-from-run ──► report.json (schema/report.schema.json) ──► validate / summarize / compare
```

**Which shot or loading phase a raw row belongs to.** After the game has closed and the collectors have stopped, and before the report is built, the runner appends four columns, `segment`, `shot`, `role` and `phase`, to the per-frame CSV (`frames.csv`, or the file run.json's `frame_log` names when its kind is `csv-header`) and to every sampler CSV (`procmem.csv`, `gpumem.csv`, `host.csv`, `gpu.csv`, `gpuengine.csv`, `presents.csv`; `camera-hold.csv` already has a `segment` column and is left as it is). They come from the same segment windows the report cuts (bench-core `report::segment_windows`: the path's planned timeline placed at t0; a row belongs to the segment whose `[start, end)` holds its time: `epoch`/`epoch_s`/`t`, or for frames the frame log's origin plus `elapsed_ms`). `segment` is the segment id, `shot` the shot id (empty for settle and transition segments), `role` the segment's role (`settle`, `measure`, ...), `phase` the loading phase (`launch_to_window`, `window_to_title`, `press_to_first_world_frame`, `first_world_frame_to_ready`, from the same marks as the report's `run.loading`); each is empty outside its windows and on rows without a time. Each row keeps its bytes (the cells are appended), every reader finds its columns by name, a file that already has a `segment` column is not touched again, and the per-frame file is left alone while the game process is still running (the layer may still write it). Other frame logs keep their format (`frame-epoch-us` text, the present trace): their readers expect fixed fields. Event `segment-columns` lists each file with its rows inside segments, or why it was skipped. The planned windows are used as they are: rows after a lost camera pin keep their segment, while the report stops counting there. The report's `source_files` hashes are those of the annotated files.

**Shader warm-up progress.** The owner, 2026-12-04: "when the tool warms shaders i want a progress % (or progress bar) and a time estimate on how much it's remaining". A warm-up pass starts at its first world frame and has two parts: the route (from ready, the pin offset and the timeline: a known length) and the compile queue. After the route the pass waits for the pipelines still being made, at most `[timeouts] warmup_drain_s` (300 s; a layer without compile counts, or an empty queue, closes at once). `bench_core::warmprog::WarmEstimator` reads the queue from the play log's stats line ("(N being made)", its own tail: Watch is not polled while the route plays) or, when a per-frame log has `pipe_queued`/`pipe_made` columns (Darner writes them: `pipe_queued` the pipelines waiting, `pipe_made` per frame; kilo-nvidia's frames.csv is `frame,elapsed_ms,frame_ms,draws`), see the steady estimate below. The compile rate is how fast the queue fell (or `made` rose) over the newest 20 s, at least 8 s of samples, smoothed; while the queue grows the last rate is kept. Time left = route left + queue / rate; progress = elapsed / (elapsed + time left), at most 99 % until done. No made-up number: until a rate is known (and the queue is not empty) the time left reads "estimating…", a queue count older than 20 s is not current, and a layer without counts shows the route's progress labelled "compile count not available for this layer". The overlay and the run screen (the same `status::overlay_lines`) show "Warming shaders: 42 % · about 3 min 10 s left", a bar, and the compile line; the run screen's bar follows `RunProgress.warmup_fraction`; TOTAL TIME LEFT takes the warm-up's time left. The pass writes `warmup-drain` and `warmup-summary` events and run.json `warmup_summary` (duration from the first world frame, route, drain wait and whether it drained, compile totals: samples, samples with compiles, most being made, made total where logged, peak rate, being made at the end); the measured run's run.json carries the pass's record, and both reports have it as `run.loading.warmup` (with `pass`), in summary.md's Loading section and on the results screen. Test: `crates/bench-core/tests/warmup.rs` replays Run 12's recorded warm-up stats lines (longroad, 1211 being made at the first world frame, drained in about 150 s).

**A steady warm-up estimate** (owner, 2026-12-04: "the "warming shaders: N%" estimation went from 9min to 15 to 30 to 1h to 17min to 25min to 5min / this is bad and will likely get people to close the software, you need to work on a good estimation bro"; "even clamping the numbers might be a good idea honestly"). Why it swung (the owner's Darner run `20261204-102359-darner-standard-portwatch-warmup`): a cold cache's compile queue is not a steady backlog (about 1900 waiting at the first world frame, still 1158 at 300 s, then 0 within 15 s), and Darner's `pipe_made` is a per-frame count (its `bench.rs`: `pipe_queued` a gauge, `pipe_made` a delta), which was read as a running total; the raw value was shown unsmoothed. Now (`bench_core::warmstats`, `bench_core::warmprog`): every finished warm-up pass records its settle (first world frame to ready), its time after ready on top of the route, its duration, drain and pipelines made in `<tool home>\cache\warmup-stats.json`, per game build and path with the layer's profile id (event `warmup-learned`; the last 24 per build and path). The next warm-up starts from this layer's median of its last 5 (`basis: this-layer`), else other layers' median (`other-layers`), else the shipped default (200 s settle, the median of the 2026-12-04 warm-ups of longroad, HITMAN-V7, ReVIctory and Darner, plus 60 s on top of the route; `default`) (event `warmup-expected`). Before ready the time left is the learned settle left blended with the backlog at a robust compile rate (the median of the last 6 rates, each over up to 90 s of samples; the learned part weighs 0.75 for this layer, 0.5 for other layers, 0.3 for the default), plus the time after ready; after ready the learned time after ready, never less than the route left, longer only when the backlog outlasts it; after the route the backlog, at most the drain limit. It is clamped to at least the route still to play and at most 1.5 times the expected total less the time so far, and shown through `WarmClock`: it counts down with the clock, rises at most 1 min per 30 s (and 12 % per 10 s) and falls at most 3 s per second faster than the clock. Progress is elapsed / (elapsed + time left shown) and never goes backwards. A layer's first warm-up shows the time left rounded (`status::about_coarse`: 5-minute steps from 10 min, whole minutes from 2 min) with "First warm-up for this layer: estimate improves as it goes"; with this layer's own history it is to the second. Where the layer counts pipelines made (Darner) the overlay adds "Shaders made so far: N". TOTAL TIME LEFT takes the same estimate from the first world frame. The per-frame `pipe_made` column is read as a running total until a value goes down, then as per-frame counts that are summed (every row now reaches the estimator, not only the newest of each poll). Tests: `crates/bench-core/tests/warmup.rs` replays the owner's Darner warm-up (`tests/warmup/darner-20261204-warmup.csv`, per second) and Run 12's longroad stats lines: after the first minute the shown value stays within 15 % of the clock's countdown per 10 s, never rises more than 1 min per 30 s, is within 45 s of the actual from ready on a first warm-up and within 15 % of the warm-up's length all along once learned; `warmstats` tests the stats file's round trip.

**Loading (`run.loading`).** The owner, 2026-12-04: "do we measure & save load time? time to get into world?", "perf during the loading of the game is actually pretty important". The collectors (process memory, GPU memory and engines, host and process CPU, process I/O) start right after the launch, before the window wait (until 2026-12-04 they started after the window and the video recorder: val9's started 18 s after launch). The report cuts four loading phases between the run's events: launch to game window (`launch`, `window`), game window to title screen shown (`title_detected`), title press to first world frame (the last tool `key` before `title-passed`, then `first_3d_frame`: the world load) and first world frame to ready (`ready`: the scene settling). Each has its wall-clock seconds and the shots' measurements over its window: frame times from the layer's per-frame log (frames, mean, p95, p99, frames of 100/250/1000 ms or more, the longest), the game PID's private commit, working set and private working set (median and peak), hard faults, process CPU and the busiest core, GPU utilisation (nvidia-smi, else the game PID's busiest engine), dedicated and shared GPU memory, process disk reads (MiB/s median and peak, MiB in all) and pipeline compiles from the stats lines (lines, lines with compiles, most being made at once; a running total is not logged, so `total_made` is not_measured). `totals` gives launch to title, to first world frame, to ready and to t0. Anything missing is `not_measured` with the reason (`s` null), never 0. The block also records the shader cache state at launch, whether a warm-up pass ran first and the title presses; load times compare only between runs with the same cache state, and a cache that was not warm adds the info flag `LOAD_CACHE_NOT_WARM`. summary.md shows a Loading table before the frame times and the results screen a Loading block after the shots. The reference values from the existing events: val9 (our layer, stale cache) window 13.3 s, title 31.3 s, first world frame 64.0 s, ready 83.4 s from launch; Darner (warm) 4.8, 19.4, 54.9, 73.3 s.

| Module | Role |
|---|---|
| `gtavi_bench/definitions.py` | load and check presets, camera paths (JSON Schema + semantic checks) and scenarios; build a path's timeline |
| `gtavi_bench/settings.py` | the abstract settings, their allowed values, preset + per-setting changes resolved into one set |
| `gtavi_bench/layers.py` | layer profiles (`adapters/*.toml`), detection of a layer folder, settings mapping, capability matrix |
| `gtavi_bench/adapter.py` | a profile as an adapter: launch command, environment and settings file; effective settings read back |
| `gtavi_bench/run.py` | run planner (blockers, degradations, output folders); `launch` hands over to the engine |
| `gtavi_bench/engine.py` | the launch sequence (below): gates, background start, navigation, pin, fixed timeline, close, report |
| `gtavi_bench/winproc.py` | background start without focus, window lookup, graceful close of the started PID only, user-listed app closing |
| `gtavi_bench/audio.py` | per-process mute through Windows Core Audio (no external tool) |
| `gtavi_bench/gates.py` | preflight gates: other layer processes (free memory recorded, never a refusal) |
| `gtavi_bench/keyfile.py` | menu presses through the layer's key file (never the desktop) |
| `gtavi_bench/camera.py` | camera and clock pin in the started process's memory, 4 Hz readback, restore |
| `gtavi_bench/framewatch.py` | follows the frame log and stats line while the game runs; frame-log clock alignment |
| `gtavi_bench/ready.py` | the ready detector: in the world, then quiet (no compiles, stable frame time) |
| `gtavi_bench/sampler.py` | 1 Hz process memory, process/host CPU, disk, GPU process memory, optional nvidia-smi |
| `gtavi_bench/launcher.py` | the launcher window (tkinter) and the `launch` command; remembers the last choices |
| `gtavi_bench/config.py` | `config.toml` with defaults |
| `gtavi_bench/sysinfo.py` | system specs (no names, hostnames or serials) |
| `gtavi_bench/collectors.py` | collector registry, pre-test host sampling, per-process sampling, nvidia-smi parsing |
| `gtavi_bench/runfolder.py` | read a recorded run folder (this harness's layout, or the earlier in-house layout) into one structure |
| `gtavi_bench/stats.py` | frame-time metrics with fixed definitions |
| `gtavi_bench/report.py` | segment the run along the path, compute statistics, raise validity flags, assemble the report |
| `gtavi_bench/validate.py` | schema plus semantic validation |
| `gtavi_bench/summarize.py`, `compare.py` | Markdown summary of one report; per-segment comparison of two |
| `gtavi_bench/sanitize.py` | copy a recorded run without paths, machine names or other processes' names |
| `gtavi_bench/update.py` | self-update from GitHub Releases (off by default) |
| `gtavi_bench/framelogs.py` | readers for the layers' per-frame files and the 5 s stats line |
| `gtavi_bench/shadercache.py` | shader-cache state (warm, cold, stale, unknown), harness stamp, compile counting |

## The launcher

`python -m gtavi_bench launcher` opens a small window; `python -m gtavi_bench launch` takes the
same choices as flags. Fields:

- **Compatibility layer:** a folder (or its executable). Detection runs as soon as it is chosen
  and shows the recognised family, its status (reference, stub, fallback), the version (Git
  commit read from `.git` files, package version from `Cargo.toml`) and the evidence.
- **Layer profile:** `auto` (detected) or a profile chosen by hand, for example `generic` for a
  layer no profile describes.
- **Game folder** (or executable; the executable name comes from `[game] exe_name`).
- **Preset** (dropdown): base presets (locked) first, then custom presets. Settings are never
  changed per run: `--set` is refused with a hint to create a custom preset (see "Presets").
- **Scenario:** one, `standard` (below); its unscouted shots are labelled.
- **Output folder:** default `benchmark-output/` next to the tool (git-ignored).
- **Record a video of the game window** (off by default, tick it to record; see "Video").
- **Short run: 4 of the 10 scenes** (off by default, saved; CLI `--short`): measures only Kitchen,
  House yard, Busy road (streaming) and Swamp village. See "Short run" below.
- **Check** shows blockers and the validity flags the run would carry; a red banner shows when a
  scenario's shader cache is not warm (see "Shader cache"). The launcher has two run actions,
  **Run** and **Warm shaders and run** (see "Warm shaders and run" under "Shader cache"); Run never
  warms shaders by itself. The warm-up alone (CLI `run --warmup-only`: launch, title, world, route,
  shader drain, then the game closes, nothing measured, no report) is not offered in the launcher
  (owner, 2026-12-04). **Check for updates** queries the configured release repository.

The last choices are saved in `launcher.json` in the user's config folder (`%APPDATA%/gtavi-bench`
on Windows, `$XDG_CONFIG_HOME/gtavi-bench` elsewhere, or `$GTAVI_BENCH_CONFIG_DIR`), never in the
repository. Empty fields fall back to `config.toml` (`[layer] path`, `[game] path`, `[output] root`).

### Presets

Owner rule: "presets should be locked in not changeable, maybe creating a custom preset should be
possible but dont allow changing base presets".

- **Base presets** are the files in `presets/`, built into the exe, each with a `version`. They are
  read-only: the app shows them with a lock, the service, the run pipeline and the CLI refuse
  per-setting changes on them (`code: "preset-locked"`; the message says how to make a custom
  preset). A preset in a definitions folder whose name matches a base preset, ignoring case, is
  rejected (`check-definitions` reports it with the reason) and never used: the base name always
  loads the built-in file.
- **Custom presets** are made by duplicating a base preset ("Create custom preset from ..." in the
  settings view, or `GTAVI-Bench preset create <name> --from <base> [--set KEY=VALUE ...]`). The
  name is 1 to 40 letters, digits, `-` or `_`, starting with a letter or digit, unique ignoring
  case and never a base preset's name. They live apart from the base presets in
  `%LOCALAPPDATA%\GTAVI-Bench\app\presets\<name>.toml` (the preset TOML format, plus
  `[based_on] name, version, settings_hash` recorded at creation), and can be edited (each change
  bumps the integer `version`, the revision), renamed and deleted (`preset edit|rename|delete`,
  `preset list`, `preset show`). A run names a custom preset like a base one (`--preset <name>`).
- **Settings hash:** SHA-256 (lower-case hex) of the canonical form of the effective abstract
  settings the run applies: a JSON object of every setting (`output_resolution` as `WIDTHxHEIGHT`,
  `framegen`, ...), keys sorted, no whitespace, integers in decimal, strings as JSON strings,
  ASCII only (Python `json.dumps(s, sort_keys=True, separators=(",", ":"), ensure_ascii=True)`;
  Rust `bench_core::presets::canonical_settings`). Equal hashes mean equal settings, whatever the
  preset's name or file bytes.
- **The report** records `run.preset`: `id`, `version`, `sha256` (file bytes), `kind`
  (`base`|`custom`), `name`, `settings_hash`, and for a custom preset `based_on {name, version,
  settings_hash}` (null for a definitions-folder preset). `run.settings` keeps the base reference,
  the resolved settings and `overrides`, which only older run folders made with per-setting
  changes fill; such a run is reported as `custom`, based on that base preset, with the
  `CUSTOM_SETTINGS` flag.
- **Summaries and compare** show the kind and hash. Two base-preset runs with equal hashes are
  directly comparable; different presets or hashes are warned about ("different preset settings
  ... not like for like"); a report before 1.5.0 has no kind or hash and is compared by preset id,
  version and file as before.

### The PortWatch preset

`presets/portwatch.toml` (version 1.0.0, a locked base preset like the others, listed in "Base
presets"), `crates/bench-core/src/portwatch.rs`. It encodes the PortWatch test criteria (owner,
2026-12-04): a **3840x2160 output**, the **upscaler on Quality** (DLSS Quality, FSR Quality, or on
Intel XeSS **Ultra** Quality), Series X profile, framegen and ray tracing off, no frame cap,
windowed, and as evidence a 3840x2160 screenshot in the world with the fps shown.

- **Per-vendor upscaler (the settings-model extension).** A preset may have `[vendor.nvidia]`,
  `[vendor.amd]` and `[vendor.intel]` tables that replace `upscaler` and `upscaler_mode` (nothing
  else may differ per vendor; `check_preset` refuses other keys and values). The effective
  settings (`layers::resolve_for`, `from_preset_for`) take the row of the machine's main graphics
  card: the adapter with the most video memory whose description names NVIDIA, AMD or Intel (the
  registry's display class, as in `system.gpus`). `[settings]` is the NVIDIA row, used when no
  vendor is asked for. A preset without vendor tables is unchanged. The settings hash is that of
  the row in force, so reports of different rows never look equal. New values: `upscaler` `fsr`
  and `xess`, `upscaler_mode` `ultraquality`. Custom presets made from PortWatch carry the NVIDIA
  row only and have neither the output check nor the evidence (they are not PortWatch).
- **Upscalers by graphics card maker** (`[upscaling]` in a profile, `portwatch::upscaler_check`).
  Each profile records `vendors` (the makers its source or README names; empty: not stated) and
  `upscalers = { dlss = [...], fsr = [...], xess = [...] }`, the quality modes the tool can set
  (empty: not offered), with a `note` (versions, paths in the source the tool does not drive). The
  tables come from the static survey of 2026-12-04 (`D:\GTAVI\analysis\gtavi-bench-layers-20261204.md`,
  "Upscalers by GPU maker"). Before the output check, the gate refuses, in this order: an upscaler
  the profile does not offer ("DLSS only, needs an NVIDIA GPU" for a DLSS-only NVIDIA layer, else
  "has no FSR upscaler (it has DLSS)"), a mode it does not offer (the modes it has are named; the
  tool never substitutes another mode), a maker outside a non-empty `vendors`, DLSS on a card that
  is not NVIDIA, a mapping refusal for the upscaler, and a profile that lists the upscaler but whose
  rules leave it unset or `uncontrolled`. It runs before the `This layer cannot apply` refusal so
  the reason is the precise one. Profiles without the table (`generic`, `unknown`) are not checked.
  A map rule may use `channel = "uncontrolled"`: that value is left to the layer and flagged
  `SETTINGS_UNCONTROLLED` (ReVIctory's DLSS, which shares its FSR 4K profile and falls back to FSR
  3.1 silently). New and changed profiles: `revictory` (FSR via `VICTORY_FSR_4K` plus
  `VICTORY_DLSS=0`, Series X and 3840x2160 only), `victory-xmem` (FSR, AMD on Linux),
  `victory-fsr4k` (the AMD FSR 4K forks, required string `VICTORY_FSR_4K`), `victory-xess`
  (VIctory-Intel-Arc, `VICTORY_XESS_QUALITY=ultra_quality`, required string
  `VICTORY_XESS_QUALITY`), `victory-intel` (VIctory-INTEL, XeSS Quality/Balanced/Performance on the
  Series S profile, required string `VICTORY_XESS_DIR`). Detection adds `files_required` (the
  source counterpart of `exe_strings_required`: -3 when a source tree lacks the file).
  `[launch.runtime]` also names AMD's FidelityFX folder (`VICTORY_FIDELITYFX_DIR`,
  `amd_fidelityfx_upscaler_dx12.dll`, flag `FSR_UNAVAILABLE`) and Intel's XeSS folder
  (`VICTORY_XESS_DIR`, `libxess.dll`, flag `XESS_UNAVAILABLE`); like the NVIDIA runtime, the
  folder is only loaded, so it may be one of the owner's layer folders.
- **Test override of the graphics card maker** (hidden). `--gpu-vendor nvidia|amd|intel` on any
  command (it sets `GTAVI_BENCH_GPU_VENDOR` for the process) or `[dev] gpu_vendor` in config.toml;
  tests use `TestOptions::gpu_vendor`. The first one set wins (test option, command line, config).
  The plan, the settings text and the run's warnings say "TEST OVERRIDE: ..."; run.json and
  `portwatch.json` record `gpu_vendor` (detected, used, overridden, source); the evidence stamp
  ends with `TEST: AMD assumed on NVIDIA (GPU_VENDOR_OVERRIDDEN)`; the report flags
  `GPU_VENDOR_OVERRIDDEN` (invalid). A value other than nvidia, amd or intel refuses the run.
- **Port switches for one run** (`launch --port-env KEY=VALUE`, repeatable; `RunRequest::port_env`).
  For a port's developer comparing the port's own switches on Bench's fixed shots. Checked in the
  plan, before Run, and again when the run starts (`runner::port_switches`; refused with
  `bad-port-env` and the reason). A switch is refused when:
  - it doesn't carry the profile's prefix (`LONGROAD_`, `DARNER_`, ...), or the profile has none;
  - the port is a locked build (`capabilities.settings = []` or `upscaling.fixed_by_build`:
    `victory-locked`). Nothing a locked build drops is passed;
  - Bench sets it itself: `[launch.env]`, `[launch.set]`, `preload_jobs_env`, `[launch.runtime] env`;
  - the preset sets it: any `[[map]]` key, the ray-tracing and window switches included. Presets
    are not changed per run, as `--set` is not;
  - the shader pre-warm sets it (`[prewarm]` set, cold_env, a command's env, omit_set);
  - it's a preload or a shader build before the game (a name with `PRELOAD`, `PRECOMPILE` or
    `PREWARM`). Bench never builds all shaders;
  - it names a folder or a file (a name ending `_DIR`, `_HOME`, `_FILE`, `_PATH`, `_LOG`,
    `_CONFIG`, `_CSV`, `_CWD`, `_TIMES` or `_BOOK`), or its value looks like a path (`\`, `/`,
    `%`, `X:`). The user's own folders and Bench's log readers stay out of reach.

  They go through the profile's `set_flag` where it has one, after the profile's own (`--set
  NAME=VALUE` last: VIctory's `play` clears inherited switches). Otherwise they go into the launch's
  environment after the profile's (`runner::apply_port_switches`). They are never saved.

  The run is labelled (warnings, never an invalidation):
  - a `PORT_SWITCHES_SET` start warning (launcher, overlay, `run.warnings`);
  - a `port-switches` event and run.json `port_switches`;
  - the report flag `PORT_SWITCHES_SET` (warn): the port did not run as it ships;
  - on PortWatch, `preset.match = closest` with a `port_switches` mismatch and `PORTWATCH_CLOSEST`:
    never an exact PortWatch result.

  The shader cache check doesn't know the switches, and some change the port's translation. So a
  cache that reads warm is taken as unknown (the plan says so, and `warmup-decision.cache_read`
  records it): the run asks for `--warm-then-run` or `--no-warmup`.
- **Output check before the run** (`RealService::portwatch_gate`, also a blocker in the launch
  preview; error code `portwatch-output`). It reads the primary display mode
  (`system.display`, `EnumDisplaySettings`). Desktop 3840x2160: pass. A smaller or unknown
  desktop with a port told 3840x2160 (it applies `output_resolution`, or its profile has
  `[upscaling] fixed_output`): exact too (owner, 2026-12-04: "look as long as internal res is good
  then i'm good"). Every port family keeps its swap chain at the title's 3840x2160 and lets Windows
  scale it into the smaller window (2026-12-04 runs on a 2560x1440 desktop, Darner, kilo-nvidia,
  longroad, HITMAN-V7, ReVIctory, mandy: "presenting to a window width=3840 height=2160" after
  "title window fitted to the screen ... to=(2474, 1392)"; lifecycle.rs `fit`: "the swap chain
  stretches"), and DLSS rendered 2560x1440 to 3840x2160; the internal resolution is checked in the
  port's log after the run (below). (0.5.24 planned the closest output at the desktop's size from
  the captured window, 2560x1369 and 2458x1353: wrong, the window is not the port's output.) Only a
  port that can't be told the resolution draws at the desktop's size (the closest below). (Before the closest PortWatch, the run was refused with the steps for
  the detected vendor: turn on driver supersampling (NVIDIA DSR 2.25x
  DL on a 2560x1440 screen or 4.00x on 1920x1080; AMD Virtual Super Resolution; Intel: a 3840x2160
  display, the driver has no switch the tool can name), set Windows' display resolution to
  3840x2160, run again, set it back; these steps now come with the closest run's warning.) When
  the checks find no PortWatch settings at all (an unreadable or unknown graphics card, a port made
  for other cards, no usable closest setting), the run goes ahead with the preset's own settings,
  warned (`PORTWATCH_NOT_MATCHED`) and marked closest, never exact (owner, 2026-12-04: "Yes,
  warnings"; it was a refusal, error code `portwatch-output`).
  **The tool never changes Windows' display settings.**
- **Evidence picture.** In the middle of the first measured segment the run grabs one frame of the
  game window's client area at its own size (`video::grab_full_frame`: Windows Graphics Capture
  of the HWND on a second session beside the recorder's, copied into a staging texture, no scaling;
  never the desktop). After the report it stamps the picture (`video::stamp_bgra`: dark box, white
  text, top-left, the font about 1/54 of the height) with `GTAVI-Bench · <fps> fps average ·
  <upscaler> <mode> · <w>×<h>`, where the fps is the report's average of the shot the picture was
  taken in (else the mean of the valid shots), and saves `portwatch-evidence.png` (WIC, lossless).
  The size is read back from the saved file's own PNG header, not assumed. `portwatch.json` in the
  run folder records the stamp, fps, captured and saved sizes and any problem.
- **Warnings before the run** (owner, 2026-12-05: "camera not pinned? ... why didn't it tell me
  before the run"). Everything Bench can know before the launch is worked out once, by
  `runner::plan_run`, which both the run (`start`) and the launcher (`plan_warnings`, a dry run that
  starts nothing) use, so the words are the same: the PortWatch match (closest, not matched, or
  decided after the run for a built-in output), settings skipped, "Press A on the title screen
  yourself" (no key file and no press of the port's own; a port whose own automation presses A,
  `[launch] self_title_press`, gets no title-press warning at all, before Run or in the run, and no
  detection reason: owner, 2026-12-06; its plan line "title press: the port's own automation: ..." is
  information only), the frame times without administrator rights, a runtime the settings need
  (DLSS), the card maker override, and (`cache_warning`) shaders that aren't warm. The plan also
  holds the one refusal known before the launch (owner, 2026-12-05: "no, refuse such runs"): a
  camera that can't be pinned (the port cannot pin, no camera map for the game build, an unusable
  map), worded by `camera_refusal`: "Can't pin the camera for this port (no camera map for this game
  build), so the run can't be compared. Not started." `plan_warnings` returns it alone with
  `blocks: true` and the launcher disables Run with those words; `start` returns the same words as
  its error (`camera-not-pinned`). The launcher asks for the plan whenever the port, game folder or
  preset changes and lists the warnings not already shown elsewhere under "Before you run"; Run
  waits for them and shows them all again on its question (the shader one) or on a "Run with these
  warnings?" confirm. The run screen starts with the same list (the press-A note when the title
  screen is waited for); only `SETTINGS_SKIPPED`, `PORTWATCH_NOT_MATCHED` and
  `NV_SHADER_HEAP_DEFAULT` are written as `warning` events for the report. `launch` without `--run`
  prints the same list under "warnings before Run" (1.0.19; the shader cache's is its own line).
  `PRESENT_EVENTS_LAYOUT` (after 1.0.20): this Windows's present-event manifests differ from the
  layouts Bench decodes (read once through TDH: read only, no trace session, no rights needed), so
  present capture will not start, even elevated; the warning says what the run measures instead.
- **NVIDIA shader heap** (1.0.19, `[launch] nv_shader_heap_min_mb`; larp: 1024). Before Run the
  tool reads, from NVIDIA's driver profiles and never changing them, driver setting `0x001ABC0F`
  (the address space the driver reserves for compiled shaders; 512 MB for Direct3D 12 when unset)
  for the port's executable, looked up by its full path and then by its file name: the value the
  driver resolves for its profile and where it comes from (its own profile, the global profile,
  the base profile or the driver's predefined value), else the default (`bench_win::nvdrs`, NVAPI
  read functions only; `nvapi64.dll` loaded once per process; both layouts of NVAPI's setting
  structure tried). A file name in several driver profiles is "not checked" with that reason.
  For ports that render through Direct3D 12 (larp). Below the profile's minimum: the
  warning `NV_SHADER_HEAP_DEFAULT` with the value, where it comes from and how to set it; a warn
  flag, never a refusal. Every run of such a profile records an `nv-shader-heap` event, and "not
  checked" with the reason when there is no NVIDIA card or the driver can't be read.
- **A port build known to stall with this NVIDIA driver** (1.0.25, `[launch.nv_driver_stall]`:
  `lacks_exe_string`, `driver_from`, `driver_to`, `text`): when the port's executable lacks the
  fixed builds' string and an NVIDIA card's driver (Windows' DriverVersion, last five digits as
  NVIDIA's number) lies in the range, the launcher shows the profile's text as warning
  `NV_DRIVER_STALL` before Run, with the driver found. Never a refusal; nothing is changed. larp:
  builds before 2026-12-06 (no `LARP_NVIDIA_SHADOW_REPLACE`) on 616.00 to 620.99.
- **Closest PortWatch** (owner, 2026-12-04: "allow those builds to run the closest possible setting
  to portwatch when the exact portwatch isn't available ... serve a warning and mention which
  setting doesn't match"; `portwatch::plan`). When the checks above would refuse a port, the run
  goes on with the closest settings the port supports, decided setting by setting in this fixed
  order, and every mismatch is listed as `{setting, asked, used, why}`:
  - *Output* first: a port that can't set the resolution runs at the desktop's size ("2560x1440
    (desktop)") unless its profile has `[upscaling] fixed_output = "3840x2160"` (with
    `fixed_output_when`, victory-xmem's FSR 4K profile), which counts as exact; a port that can set
    it but not 3840x2160 takes the desktop's size, then 2560x1440, then 1920x1080. The warning keeps
    the steps to the exact output (DSR / VSR, never done by the tool). A port with its output and
    upscaler built in (`[upscaling] fixed_by_build`, Arbor-mix's locked releases) has neither
    planned nor judged by the desktop: it is exact or not by the internal resolution its log shows
    after the run (owner, 2026-12-04: "look as long as internal res is good then i'm good"), and the
    launcher says so before Run.
  - *The warning's words* (owner, 2026-12-05): one sentence, what is used first, "instead of" and the
    plain reason in brackets, never arrows or dashes: "Not exact PortWatch: output 2560x1440 instead
    of 3840x2160 (your desktop is 2560x1440); the port's own upscaling instead of DLSS Quality (this
    port can't set it)." (`Mismatch::words`).
  - *A runtime the build lacks* (mandy 2026-12-04): before the launch the gate looks for the
    profile's `[launch.runtime]` for the port's exe exactly as the run does (`layers::find_runtime`,
    `PlanFacts`); when it is missing, settings that ask for it (`wanted_when`, DLSS) are not
    planned, and the upscaler step below skips them, the mismatch saying "DLSS is unavailable for
    this port build: <why> (DLSS_UNAVAILABLE)" (Leonida: the port's own upscaling).
  - *Upscaler and mode*: the same upscaler at the nearest mode by render scale (Quality 0.667,
    Ultra Quality 1/1.3, Balanced 0.58, Performance 0.5, Ultra Performance 1/3; a tie goes to the
    sharper mode), then the other upscalers at their nearest mode in the card maker's order (NVIDIA:
    DLSS, FSR, XeSS; AMD: FSR, XeSS, DLSS; Intel: XeSS, FSR, DLSS; DLSS only on NVIDIA), then DLAA or
    native, then the game's own upscaling, none, and last the port's own default (left unset).
  - *Frame generation, its type, ray tracing, the frame cap, the window mode, the console profile*:
    the preset's value if the port accepts it, else (console profile) the other profile, else the
    port's own default (left unset: a map rule for a setting left out of the settings is skipped),
    "the port's default (frame generation may be on)".
  Hard refusals stay for what can't be mapped at all: an unreadable or bad card maker, a port whose
  `[upscaling].vendors` excludes the card ("DLSS only, needs an NVIDIA GPU", "is made for ..."),
  and anything still unsupported after the closest choices ("This port can't run PortWatch even
  with the closest settings: ..."). The launcher shows an amber **Not exact** badge next to the
  preset (its hover lists the mismatches) and the warning under it ("This port can't run PortWatch
  exactly. Closest settings: DLSS Quality → FSR Quality; output 3840x2160 → 2560x1440 (desktop).");
  Run and "Warm shaders and run" stay allowed (`EffectiveSettings.notExact`; `runBlocker` only for
  the hard refusals). run.json `portwatch` records `match` ("exact" or "closest"), `mismatches` and
  `settings_used`; the report's `run.preset` carries `match: "closest"` and `mismatches`, its
  `settings.resolved` are the settings used (null for those left to the port), and it flags
  `PORTWATCH_CLOSEST` (warn: the score is shown, marked "not exact PortWatch"). The result image
  names the preset "PortWatch (closest)" with the amber badge and the mismatches in one line; the
  HTML report and summary.md list them in full; comparisons of a closest run with an exact one say
  "not like for like" (the settings hash differs too), so a closest run is never ranked or labelled
  as an exact PortWatch result. The evidence picture is saved as
  `portwatch-closest-evidence.png` and its stamp ends with `· PortWatch (closest) · NOT EXACT`.
  **Found after the run** (`portwatch::found_after_run`): a run planned exact whose own records
  show a runtime the settings asked for was missing (`layer-runtime` found false, wanted:
  DLSS_UNAVAILABLE), or whose port log shows another internal resolution or mode than asked, is
  reported as closest too: `run.preset.match` "closest" with those mismatches ("DLSS Quality →
  the port's own upscaling", "internal 2560x1440 → 1920x1080 (the port's log)"),
  PORTWATCH_CLOSEST, the upscaler null in the settings used when its runtime was missing, the
  closest evidence name and stamp, and the result's Not exact badge. A captured window smaller
  than 3840x2160 never does it alone.
- **Internal resolution from the port's log** (`[portwatch] render_log` in the profile,
  `portwatch::render_seen_in`): regexes with the named groups `rw`, `rh` (render size) and
  optionally `ow`, `oh` (output) and `mode`, read in the run folder's play-log.log, then
  stdout.txt; the last matching line counts. Right: the asked mode's size at 3840x2160 (Quality
  2560x1440, XeSS Ultra Quality 2954x1662, within 2 pixels) and the same mode. Lines: the VIctory
  family's Streamline "DLSS: upscaling recorded in place of the title's FidelityFX render=[w, h]
  output=[w, h] mode=..." (victory, victory-renamed: Darner, longroad; HITMAN-V7; seen in the
  2026-12-04 runs) and kilo-nvidia's "FSR 4: recorded upscale inputs"; ReVIctory's "FidelityFX
  recorded the title's temporal dispatch" and Leonida's "DLSS: feature made" / "upscale dispatch"
  (from source, not seen in a run yet). No line: "internal resolution not confirmed (no log line)",
  and the run stays as planned. `portwatch.json` records `internal`, `output`,
  `resolution_source` and `resolution` ("internal 2560x1440 → output 3840x2160 (from the port's
  log), shown in a 2458x1353 window"), and the evidence stamp adds "internal 2560×1440 →
  3840×2160". HITMAN-V7 can't be told a resolution but draws the Series X 3840x2160 itself (its
  dxgi.rs display mode; `fixed_output`).
- **Flags**: `PORTWATCH_OUTPUT_NOT_4K` (info: the evidence picture, the game window, is not
  3840x2160; its detail gives the internal and output resolution from the port's log, or "not
  confirmed"; the report builds it from run.json `portwatch.frame`), `PORTWATCH_NO_EVIDENCE` (warn: no frame could be
  captured, no fps reading, or the file could not be saved or verified), `PORTWATCH_CLOSEST` (the
  closest PortWatch, above).
- **Not verified in game.** The tests cover the preset, the vendor rows, the output check, the
  stamp and the PNG size on synthetic 3840x2160 data and a fake game window; whether a real layer's
  window is 3840x2160 on a given desktop is what the first PortWatch run shows. Profiles whose
  adapter maps `output_resolution` (and so pass the check on a smaller desktop, with the frame
  check after the run): `victory` and `victory-renamed` (menu `{P}_MENU_RES`, 1440 or 4k, Series X
  only), `leonida`, and the `victory-env` variants that map `VICTORY_OUTPUT` (with FSR on, ReVIctory and
  the FSR 4K forks draw 3840x2160 themselves); the others cannot set it.

### Output folder

`--output` / the launcher field; default `<tool>/benchmark-output/`. Each run gets
`<output>/<YYYYMMDD-HHMMSS>[-<layer>]-<scenario>-<preset>[-custom]/`, for example
`20261204-093709-kilo-nvidia-landing13-standard-series-x-default`. The timestamp stays first, so
folders sort by time and `[:15]` still reads it. `<layer>` is the layer identity's name
("Layer identity": user label, VERSIONINFO, window title, README or config, folder walk, exe
name) plus its release tag when the name does not already hold it; never a commit. It is
slugified (lowercase `a-z0-9-`, dashes collapsed, at most 32 characters, cut at a dash), and any
word equal to the Windows user name found in the exe's path is dropped, so no user name or
profile path reaches a folder name. Without an identity the exe's file name is used; when that
leaves nothing the layer part is left out (the older names, which all readers still accept).
When the run ends, the folder holds
`<run>.html` (the self-contained report), `<run>.png` (the result image) and, optionally, the
stills mosaic. The raw files (report JSON, Markdown summary, logs, samples) go to `data/`, which
is deleted unless they are kept; the video stays in `data/`. See "One file per run". The report records `run.output` with
`root_label` (`benchmark-output` or `custom`) and `run_folder` (the folder name relative to the
root): never an absolute path. Planning creates no folders.

## The benchmark: one scenario, 10 shots, the far swamp last, 253 s

There is one scenario, `standard` (`scenarios/standard.toml`, `paths/standard.json`), loaded from
one frozen save, `benchmark-save-v1.0`: the original save (`first`, still bundled as the fallback)
with its menu title renamed to "GTAVI-Bench save v1.0" in both slot files (`SARC0015/v9/0` at 0x28,
`v9/1` at 0x24, UTF-16LE, same field width). Every value derived from the title was recomputed: the
ASAV header checksum (signed-byte joaat, seed 0x4bf672ed, field zeroed), the 32-byte integrity
trailer (which needs tables from the game executable; regenerated and authenticated with
the project's save codec, never by running the game) and the menu header's data and menu checksums
(signed-byte joaat, seed 0, and six chained calls). The body is byte-identical; `tests/test_definitions.py`
recomputes the joaat checksums. The renamed save has not been loaded in the game yet. The report's
`provenance.save` records the name and the hashes. The player is never moved or controlled: the save spawns the player in a
house, and every shot is a camera placed by the harness (a pinned pose, or a keyframed move),
independently of the player.

| # | Shot (id) | Category | Lighting | Starts at | Measured | Settle before | What it tests | Notes |
|---|---|---|---|---|---|---|---|---|
| 1 | Kitchen, slow dolly toward the fridge (`kitchen-dolly`) | indoor moving | day 12:00 | 2 s | 16 s | 2 s | indoor rendering: interior lighting, shadows and parallax in a small room (the one indoor shot). |  |
| 2 | House, yard and drive from across the lot (`house-yard-wide`) | outdoor static | day 12:00 | 26 s | 16 s | 8 s (the indoor-to-outdoor cut) | a suburban view at midday at mid distance: the house on stilts, yard, car and canal (the one house exterior). |  |
| 3 | Busy road from 22 m up, looking down (traffic) (`busy-road-overhead`) | outdoor static | day 12:00 (run clock) | 48 s | 16 s | 6 s | a busy road from above by day: traffic, road surface detail. | traffic |
| 4 | Fast run down the busy road (streaming test) (`busy-road-streaming`) | streaming | day 12:00 (run clock) | 66 s | 10 s | 2 s | texture and world streaming by day: a fast 427 m run along the busy road. | traffic |
| 5 | Night flight from the house area to the city centre (streaming test) (`flyover-m1-m10`) | streaming | night 23:00 | 90 s | 41 s | 14 s | streaming at flight speed at night: 5.3 km from the suburbs to the city centre. | needs focus, traffic |
| 6 | Fast run down the long city road (streaming test) (`city-road-streaming`) | streaming | night 23:00 | 146 s | 11 s | 15 s | streaming between tall buildings at night: a fast 527 m run down a long city road. | needs focus, traffic |
| 7 | City-centre intersection (traffic and pedestrians) (`city-centre-intersection`) | outdoor static | night 23:00 | 167 s | 16 s | 10 s | the CPU- and draw-call-heavy city centre at night: traffic, pedestrians and lit buildings at street level. | needs focus, traffic |
| 8 | City centre at night from 150 m, towards the towers (`city-night-aerial`) | outdoor static | night 23:00 | 187 s | 16 s | 4 s | night lighting at distance: lit towers and a freeway interchange to the horizon from 150 m. | needs focus, hero still, traffic |
| 9 | Swamp, 10 m up looking down (`swamp-aerial`) | outdoor static | day 12:00 | 217 s | 16 s | 14 s | dense vegetation and water from above in a midday sun: foliage overdraw, alpha-tested leaves. | needs focus |
| 10 | Swamp shacks from a rooftop, wide (`swamp-village-wide`) | outdoor static | day 12:00 | 237 s | 16 s | 4 s | a wide field of view (67 deg) at midday: more geometry in frame, shacks, jetties and water reflections. | fov 67, needs focus |

Path 3.0.0 (2026-12-04, owner: "busy road 22m up & fast run down busy road should be daytime", "both swamp should be daytime"; `busy-road-overhead` and `busy-road-streaming` no longer set 19:45 and use the run clock, midday 12:00, and the two swamp shots set 12:00 instead of dawn 06:15; the same 10 shots and 253 s, but four shots' lighting changed, so the major version moved and reports of 3.0.0 and 2.x are not comparable). Path 2.0.0 (2026-12-04, owner: "the swamp tests should come last, after all the other scenes, because of how theyre far away from the rest"; the two swamp shots moved from 2nd and 3rd to the end, the same 10 shots and 253 s, but each shot's streaming state and the clock sequence changed, so the major version moved and reports of 2.0.0 and 1.x are not comparable). Path 1.0.0 (2026-12-04; 0.6.0 was the 12-shot, 300 s version; the owner removed the junction drift and the bridge aerial: "we do 10 shots now"; the shot set changed, so the major version moved and reports of 1.0.0 and 0.x are not comparable). Path 0.6.0 (2026-12-04, owner: "the benchmark should last 5 minutes", "having some shots be at day some at
night some at dawn some at dusk", "the city shots should be at night", "just move the camera far away we care about
core rendering", and on a 16-shot draft: "you got too many redundant shots in there"). Ten shots, each testing
something the others do not (the first sentence of each shot's description says what). Every steady-state shot
measures **16 s** after a fixed unmeasured settle: 2 s after a short move, longer where the clock changes or the
camera jumps far (the swamp is 1.5 km from the house, the city 5.6 km, and the swamp 5 km from the city centre); the indoor-to-outdoor cut
is an 8 s transition from the kitchen to the yard, and the swamp's first settle (14 s) covers the 5 km jump from the city and the clock back to dawn. Three streaming runs (the busy road, 427 m in
8 s; the night flight, 5.3 km in 38 s; the city road, 527 m in 9 s; each then a short hold) are measured apart from
the steady state. Lighting: midday (the indoor shot, the yard and the busy road, on the run clock), the night block, then midday again for the two swamp shots last (the clock is set back from 23:00 to 12:00). The tool sets and holds a shot's `time_of_day` from the start of its settle; shots
without one use the run clock (12:00). Shots far from the spawn need the streaming focus to follow the camera
(`requires: ["focus"]`). Total **253 s** from the first settle to the end of the last measured window (the path
schema refuses more than 300 s). Generator: `analysis/gtavi-bench-shots-20261204/make_path.py` in the research
library. Loading into the world and an optional shader warm-up pass come before this timeline and are reported
separately (`run.timeline_s`, `shader_cache`).

**Why these shots (path 0.5.0, owner 2026-12-03: "a shot is actually a shot", "make sure they're unique",
"we've gotta pick the most unique shots", "there's a road nearby next to the house you can film cars
then").** Every entry is a real shot of at least 10 s, and no two frame the same view. They were picked
from the val5 scouting survey (32 holds and 4 moves around the spawn, see "Scouting survey") for variety
first: two rooms of the interior plus the kitchen in motion; the house from four sides and two
distances (close views at 15 m only where they show something the others do not); two streets and the
road next to the house, where traffic passes; the water close (dock) and open (islands, bridge); and
three outdoor moves (orbit, pan, crane). Views were rejected when they were inside or behind foliage,
roof close-ups, dominated by an interaction prompt (some 35 m views look back at the house with a
prompt over it), or near-duplicates of a chosen view; the contact sheet made for the owner lists the
runner-ups. The indoor views all come from the kitchen position (the only scouted interior spot):
turning the camera, not moving it through walls. The crane's rise was not scouted as a move (its
start frame was); the next launch's video confirms it.

**Categories and dynamic content.** Every shot names its `category` (area x camera: `indoor-static`
2 shots, `indoor-moving` 1, `outdoor-static` 10, `outdoor-moving` 3); the report summarises the
shots per category (`run_summary.categories`: ids, counts, measured time and frames pooled over their
windows). Shots whose view changes from run to run carry `dynamic_content` (`traffic`: the road
junction and the crane): they count in every total, and their report rows carry the note so a
comparison knows their run-to-run variance is higher.

**Order.** Indoor first, while the spawn interior around the player is fully streamed; one cut only
(indoor to outdoor), with its own unmeasured 4 s so the streaming and exposure change caused by the
jump are not measured; static before moving outside, so each move starts from views already resident;
the crane last, so whatever it streams cannot disturb a later shot.

**Fixed durations.** The harness never extends a shot. Every settle, measured window and
transition starts at its planned time from path t0, shifted only by the gates below (streaming
and camera state), which hold the timeline before a segment and never lengthen one. A shot whose
scene is not ready is flagged `SHOT_NOT_READY` and invalid, not waited for or retried: the layer's
stats line inside the measured window shows under 1,000 draws a frame; or the
check as the measured window starts (`shot-check` event: the newest stats line's draws and
pipelines being made, and the video recorder's picture, which must be neither uniform (black,
faded) nor one of the pictures seen before the world, such as loading art) failed (defect 30). An
unscouted shot runs its slot and is flagged `SHOT_UNSCOUTED`
(invalid); a moving shot without a path player holds its first keyframe and is flagged
`CAMERA_PATH_UNAVAILABLE` (invalid). The other shots stay valid. A frame of 2 s or more inside a shot that was ready at its start is a stall of the layer under test, not unreadiness: the shot stays valid, the frame counts in its statistics and `LONG_STALL` (warn) names it (int1, 2026-12-04).

**Streaming focus.** In RAGE titles the world is streamed, given its detail (LOD) and populated
around a focus, by default the player. A detached camera far from the player shows low-detail
boxes. The title keeps that focus in a small manager (GTA V: `CFocusEntityMgr`): a type (0 player,
1 entity, 2 a position), a position and a velocity. Its script native `SET_FOCUS_POS_AND_VEL` stores
type 2 and the two vectors, and `CLEAR_FOCUS` stores type 0. With a camera map that has a `focus`
section, the tool does the same with plain data writes and patches no code:

- It finds the setter by its bytes (exactly one match, scanned in 1 MiB chunks and cached per
  process).
- It points the focus at the first pose's world position. That is the frame's position plus its
  sector words (the frame's last 4 bytes, two int16) times 32 m. It restores the original bytes
  with the pin, type first.
- The path player moves the focus with every segment, and at 60 Hz along a move, with the move's
  velocity, because streaming looks ahead along it.

`[camera] stream_focus = false` turns this off. A map without a focus section, or a focus that
cannot be found or written, raises `STREAM_FOCUS_NOT_SET` (warn): the run goes on, streaming around
the player.

**The streaming gate.** When a segment's first pose is at least `[stream] min_move_m` (50 m) from
the focus, the timeline is held at that pose until the world has streamed in. The hold shifts every
later segment by the time held. The world counts as settled once all of these hold (rule 2,
2026-12-04):

- at least `min_s` (3 s) have passed;
- the draws per frame, averaged over `bin_s` (1 s) bins, stayed within `draws_tol` (±15 %) of the
  bins' median over the last `window_s` (3 s), and the first and last bins differ by at most
  `trend_tol` (7.5 %: not still rising or falling). Averages, because a layer's per-frame counts
  alternate between short frames with few draws and long ones with many (run int1: 10-15 % of
  world frames under 1000 draws in every scene), so no band on raw counts ever holds;
- at most `hitches_allowed` (1) frame in the window took `hitch_ms` (100 ms) or `hitch_ratio` (2x)
  the window's median frame time, whichever is longer; no frame took `stall_ms` (300 ms) or more;
- the game is drawing: with a per-frame log, at least 4 frames in the window;
- the layer reports no pipelines being made.

Per-frame draws from the layer's frame log are used when it has them; otherwise its 5 s stats lines
(those in the window, else the last two; a line older than 12 s waits). The seconds from the move
to settled are a loading metric: each shot's `stream_settle_s`; the `stream-gate` end event records
the `criterion` that settled it. After `timeout_s` (20 s) the shot runs anyway and is flagged
`STREAM_NOT_SETTLED` (a warning: the shot counts, its card shows a STREAMING badge). A shot's own
time of day is set inside the hold, so its 0.4 s readback overlaps the wait.

Owner-play evidence (2026-12-04, a 4 km jump to the city):

- map detail appeared after 3-13 s;
- full traffic after about 23 s;
- the scene was stable after 25 s.

Derived poses keep their base pose's sector words, so they are meant for short distances (tens of
metres) from their base. A partly streamed view that passes the gate is not otherwise detected; the
recorded video is the check.

**Signature scans.** A map entry found by its bytes is searched in the title image first (the
image whose base the pin found), and in every committed executable region only when the image
does not hold it: a layer that commits the guest's memory executable made the old process-wide
scans take 58 s for the pin. The places found are kept as offsets from the image base in
`<tool home>\cache\camera-scan\camera-scan-<key>.json`, one file per game build and layer build
(both SHA-256). The next run checks each cached place's bytes against the signature in the running
process and uses it only when they match; otherwise it scans again and replaces the entry. The
`camera-pin` event's `scan` says what happened: `cache` (`used`, `partly`, `missed`, or `off`
when a build's hash is unknown), `pin_s` (seconds for the whole pin), `from_cache`, `stale`,
`scanned`, `whole_process` and `scan_s`.

**Camera state.** The frame block holds more than the 64 bytes the path player writes. At +0x40 to
+0xA8 it holds the FOV, the near and far clips, depth-of-field values and the motion-blur strength.
The title's other cameras (its idle cinematic camera, for one) also set the letterbox and
depth of field. The camera map's `state` list locks or watches these. Each entry is found by a fixed
address, by its bytes (followed through RIP-relative operands and pointer hops), or by an offset
into the frame. There are two modes:

- **`hold`** writes a value when the camera is pinned and restores the original with the pin. A
  check that finds other bytes rewrites them and raises the entry's flag (by default
  `CAMERA_STATE_DRIFT`, invalid, naming the field).
- **`watch`** is read-only and raises its flag while its condition holds (`equals` or `differs`
  under a mask, or `f32_above`). Examples are `LETTERBOX_VISIBLE` and an idle-camera state.

Every entry is checked with the pin, every 250 ms. A watch marked `wait` holds the timeline before
each measured segment until it clears, up to `[camera] state_wait_s` (120 s). The seconds are the
shot's `state_wait_s`; a flag still raised then counts against the shot. Entries are data, so they
are found and verified per game build in the local map, like the sites.

**FOV per shot.** One state entry may be marked `fov: true`: it carries the FOV, an f32 in degrees.
A shot with its own `fov_deg` (a wider view, say) replaces that entry's value for the shot's
segments, before the gates, so the world streams in for the view actually shown. Every other
segment uses the map's value. The pin restores the original either way. If a shot asks for an FOV
and the map has no such entry, or the write fails, the shot is flagged `SHOT_FOV_NOT_SET`
(invalid).

**Profile settings.** The title keeps its menu options (Display, HUD, radar, camera) in the save
container `SettingsProfileSettings`. That is JSON text whose keys are joaat hashes, behind three
checksums. Before launch, the tool edits the run's own save copy (`<run>\data`, never the owner's
data; any folder outside the run folder is refused). It writes the newest container version,
keeps its length and recomputes the checksums (`bench_core::profset`, ported from
`analysis/world-focus-20261204/profset.py`). The set comes from the camera map's
`profile_settings` (dotted key path -> boolean or number; `0x<hash>` for unnamed keys), so a
corrected key needs no code change. Without that entry the tool uses its default set:

- `camera.cinematic.CinematicIdleMode = false`: the idle cinematic camera never starts, so it adds
  no letterbox, depth of field or zoom;
- `display.0x814396ba = 0`: the candidate master HUD key. It is 2 in the saves, with the HUD shown,
  and 0 is a guess for off.
- every named on/off Display toggle of the bundled save (money and the rest of the player status, HUD notifications, help, tips, GPS route, interaction markers) = `false`: int1 kept the money display with the master key alone (`profset::DEFAULT_SET` lists them).

The `profile-settings` event lists each key with its old and new value, and the checksums before
and after. Whether the HUD is really off is judged per shot by `HUD_VISIBLE`. If the edit cannot be
made, the run goes on and is flagged `PROFILE_SETTINGS_NOT_SET` (warn). `[camera] profile_settings
= false` turns this off. The letterbox hold and the frame-tail lock stay on as a second line of
defence.

**Camera motion while pinned (known limit).** Each frame, the title stores the difference between
its own camera and the pinned frame as a rotation, a delta and a velocity. That velocity feeds the
renderer's camera velocity and the streaming look-ahead. A map that patches out those stores and
holds the values at zero ("velfix") removes the bogus motion while a shot holds still. During a
move, though, the title then sees zero velocity, not the path's. The streaming focus still gets the
move's velocity (above). Motion blur and any velocity-based look-ahead during moves therefore
differ from free play.

**Moving shots** are played by the tool's path player (below). A layer with its own frame-synchronous
player (`camera_path_player`, see `docs/LAYER-WISHLIST.md`) would remove the remaining jitter; when
neither is available (no camera map, a keyframe without bytes) the moving shot holds still and is
flagged as above.

### Short run (shot sets)

Owner, 2026-12-05: "build a fast mode with only those 4 shots". A shot set measures some of the
path's shots and skips every other shot's segments. Sets are data, in `paths/<path>.shot-sets.toml`
next to the path, so `standard.json` and a full run's path sha256 do not change. One set exists,
`short`: kitchen-dolly, house-yard-wide, busy-road-streaming, swamp-village-wide.

- **Checked when loaded** (`defs::check_shot_sets`): schema, the path id and major version, a title,
  at least one shot, every shot id known and unique and in the path's order. `settle_s` overrides
  are allowed only for the set's own shots that have a hold settle, between 0 and 60 s. The set name
  `full` is reserved. An unknown id or set refuses the run.
- **Applied once at run start** (`defs::apply_shot_set`): the path keeps the set's shots' segments;
  an unmeasured transition goes with the shot after it. Two settles are lengthened where a shot is
  now reached from farther away: the busy road 6 s (200 m from the house yard) and the swamp village
  14 s (1.5 km from the busy road), the settles the full run gives the same arrivals. The result
  carries `shot_set` (id, shots, of, file, version, sha256, the set's and the full run's fixed
  length). Everything after that reads the filtered path: the shots, the stream gates, the timeline,
  the time left, progress, the warm-up route, the report's plan.
- **Time estimates**: the short timeline is 88 s (91 s with the 3 s pin) against 253 s (256 s) for
  the full run. The launcher's hint says so before Run; TOTAL TIME LEFT, each shot's time left and
  progress count only the 4 shots, so progress reaches 100 % at the end of the swamp village.
- **Warm-up**: the warm-up route is the same filtered path, so a short warm-up visits only the 4
  places. Its learned timings are kept apart (`<build>|standard#short`). The cache stamp's warm-up
  block records `shot_set: "short"`: the short run then reads warm, a full run reads partial
  ("Shaders warmed for the short run only"). A full warm-up clears the mark; a measured run keeps it.
- **Results**: `run.json` and the report record `run.shot_set`. The score is computed from the 4
  shots. The result picture and the HTML show "Short run · 4 of 10 scenes" next to the title.
  Comparing a short and a full run carries the caveat "different shot sets … not comparable" and
  leaves out the run totals; only the shots both runs measured are compared. Short against short
  compares normally.

### Path player

With the camera pinned (the title's two per-frame publish calls patched out), the title renders
whatever the 64-byte camera frame holds, every frame. The tool's path player owns that frame for
the whole timeline, on its own thread and process handle (`bench_win::camera::play_path`, plan in
`bench_core::campath`):

- **Poses.** A pose's bytes come from the local camera map (captured, one game build), or from the
  path's `derive` (camera-path 1.2.0): a generic shape relative to another pose, so the repository
  holds no build-specific bytes. `offset_m` (world, or `offset_frame: "camera"`), then the
  orientation: `look_at_offset_m`, `heading_deg`/`pitch_deg`, or `yaw_deg`/`pitch_deg` turning the
  base's own axes (as the 2026-12-01 yaw survey did). Axes follow the title's convention
  (right = forward x Z, up = right x forward, no roll for look-at and heading). The rows' w floats
  and the position's w (the title's sector words) are copied from the base, never computed.
- **Holds** write their pose's 64 bytes once at the segment's start; a pose without bytes writes
  nothing (the frame keeps what it holds, as before).
- **Moves** interpolate keyframes: position linear or uniform Catmull-Rom (through every
  keyframe), orientation spherical-linear between keyframes (constant turn rate). All keyframes
  must share the sector words, or the move is refused (`camera-path` event with `played: false`
  and the reason; the shot is flagged `CAMERA_PATH_UNAVAILABLE`). The first frame of a move is
  written whole; then, every 2 ms (`[camera] path_write_hz`, default 500), the planned frame's
  first 60 bytes, never the sector words.
- **Why a writer thread and not a code patch.** The alternative was a small code cave at the
  publish site copying from a tool-owned double buffer: it removes torn reads, but needs executable
  memory allocated in the game, a 5-byte call redirected into it (within 2 GiB), and a cave that
  must outlive any tool crash. The writer thread needs none of that: no new code in the game, no
  suspension (suspending 500 times a second would cost the game frames), nothing extra to restore
  (putting the two call sites back makes the title publish its own camera on the next frame).
  Its one cost is that a renderer read racing a write can mix two frames written 2 ms apart. The
  fake game's renderer thread (four 16-byte row loads every 100 us) measured this: 2 of 7,465
  reads in a 3 s pan were a mix, off the path by at most 3.6 mm, under one write step (4 mm), and
  the sector words never changed. At the standard pan's turn rate (60 degrees in 45 s) a mix is
  under 0.003 degrees. The writes are not frame-synchronous: each presented frame shows the pose
  planned for the moment the renderer read it (within 2 ms), so motion follows the harness clock,
  not the frame count. That is the same for every layer and build, which is what a comparison needs.
- **Readback.** `camera-hold.csv` gains `segment,kind,px,py,pz,plan_dev,writes`: sampled at 4 Hz
  in holds and 10 Hz in moves, `max_abs_dev`/`identical` compare with the bytes the player wrote
  last (a hold: its pose; so a pinned move is `identical` too), `plan_dev` with the planned frame
  at the moment of the read (floats the plan sets), `px..pz` the planned position. The run's
  `camera-readback` event carries the player's summary: writes, move writes, the longest gap
  between move writes, the largest `plan_dev`, per segment.
- **Stopping.** The player stops before the sites are restored on every exit path: the normal close
  joins it first; the fatal-error handler sets its stop flag, waits 20 ms, then applies the undo
  plan. A write after a restore would anyway only last until the title's next publish.

### Scouting survey (opt-in)

`[scout] enabled = true` in `config.toml` (never in a warm-up pass; normal users never set it)
appends a survey after the fixed timeline: candidate poses derived from `[scout] base_pose`
(default `kitchen`, the spawn view), held `hold_s` (4.5 s) each, every one with its own
`segment-start`/`segment-end` markers (role `scout`). Defaults: 8 directions x 2 distances (15 m
and 35 m) at 3 m above the base position, each looking back at the house (`-back`) and outward
along its direction, 5 degrees down (`-out`): 32 holds; then 4 moves of 8 s (a 120 degree indoor
pan, a 2 m indoor dolly, two quarter orbits at the near ring looking at the house). 176 s in all.
The run folder's `scout.json` lists every candidate with its planned start and end, its `derive`
(copy it into the path's pose when chosen) and its frame (position, forward). The stills come
from the run's game-window video at each candidate's planned start plus 2 s. Keys: `directions`,
`distances_m`, `height_m`, `looks`, `out_pitch_deg`, `hold_s`, `moves`, `move_s`, `base_pose`.

**Report.** Each shot has its own section (`shots[]`: planned start, settle, measured window and
end; category and `dynamic_content`; validity and flags; frame-time, memory, CPU, GPU and camera-hold
statistics of its measured window), and `run_summary` adds `shots_total` and `shots_valid` (the path's
shots only: scouting candidates are never shots), `fixed_length_s`, `timeline_s` and `categories`
(indoor static, indoor moving, outdoor static, outdoor moving: shot ids, counts, measured time and
pooled frame times).
Run (the button or `launch --run`) succeeds when the run completed with a schema-valid report and
at least one valid shot.

## Run sequence

Implemented in `gtavi_bench/engine.py`. Every step writes an event with a wall-clock stamp to
`events.jsonl` (markers to `markers.jsonl`).

1. **Plan.** `plan_run` checks the definitions, the profile's capabilities and the inputs (frozen save, camera map); blockers refuse the run, degradations become flags.
2. **Prepare.** The run folder `<output>/<stamp>[-<layer>]-<scenario>-<preset>[-custom]/` ("Output folder"); the shader-cache state; the layer's own files cleared where the profile says so; the preset's settings file in the harness-owned layer home (the port's own home, "Cache and home per port"); empty key and live files; a copy of the frozen save into `data/`, with the title's profile settings written into the copy ("Profile settings").
3. **No programs are closed.** The tool never closes a process it did not start; other heavy programs are only detected and recorded as host-load context. Old `[run] allow_launch` / `close_apps` keys in a config are ignored with one log line.
4. **Preflight gates** (scenario `[gates]`, overridable in config `[gates]`; the same keys under `[run]` are still read, `[gates]` wins), written to `gate.json`; a failure refuses the run:
   - no other process of the layer is running (the harness never attaches to or stops a process it did not start);
   - the game executable is the configured build (`[game] exe_sha256`, when set);
   - free memory is never a refusal (owner, 2026-12-04: "remove the gate", after a run was refused with "preflight gate failed: memory"): the PC's available physical memory and commit headroom are recorded in `gate.json` `host_memory` as information. The old keys `min_available_physical_gib` and `min_commit_headroom_gib` are ignored when an old file still sets them;
   - no wait for a quiet PC (owner, 2026-12-04: "never ever, not for cache warming and not for runs"): nothing waits on CPU or disk load before or between passes, for a Run and for "Warm up shaders" alike. The host CPU and the volumes' busy time are still sampled during the test (and `pretest.json` records the PC before it), so `HOST_LOAD` and `DISK_ACTIVITY` still flag a loaded machine. The `[gates]` keys `disk_quiet_s`, `disk_busy_max_pct`, `max_host_cpu_pct` and `quiet_timeout_s` are removed (old configs and scenarios that still set them load; the keys are ignored); `HOST_NOT_QUIET` is no longer raised (old reports keep it);
   - the layer and game executables hashed (SHA-256, memoised by size and time) into `run.json`.
5. **Host context.** `system.json` and `pretest.json` (the host before the test).
6. **Start** through the profile's argv and environment: no console window, stdin closed, first window shown without activation (`SW_SHOWNOACTIVATE`), sent to the bottom of the Z-order without activation once it appears. The game's audio sessions are muted per PID (Core Audio) every 2 s until the end, then unmuted. The PID is the memory scope.
7. **Collect.** The sampler (1 Hz), the frame-log watcher, the play-log watcher, and the video recorder (see "Video" below).
8. **Into the world: the title gate.** The game waits on its title screen for one A (Enter), sent through the layer's key file (no desktop input; the layer reads the file without focus). A press during the boot screens is lost (run 2, 2026-12-03: the press went 3.7 s after the first frame, the title first drew 10.2 s after it under load), so the press waits for the title: the draws (per-frame log, else the stats line; judged by their median and maximum over `title_draws_window_s`, 1 s) must look like the title, a median of `title_draws_min` (9) or more, or a maximum of `title_peak_min` (20) or more with a median of `title_peak_median_min` (6) or more, for `title_settle_s` (3 s). Recorded on landing11 (runs val2 and val3, 2026-12-03): boot screens 0-2 a frame; the title's frames cycle 11, 22, 0 (1 s median 11, max 22; stats line 11.0); the loading screen after the press 4 or 8 (median 4); run 3's gate (median >= 20) never fired. Then one press; when the title has not been left (the same test failing, or the median moving off the title's level by more than `title_change_frac` 25 %, at least `title_change_min_draws` 3, for `title_change_s` 0.5 s) `title_retry_s` (10 s) later, another, at most `title_max_presses` (3); after that the tool waits without pressing. No title within `title_timeout_s` (240 s) of the first frame ends the run with `TITLE_NOT_REACHED` and the game closed on request. A world-level draw count before any title passes the gate without a press. Events `title_detected`, `key` (with seconds from the first frame and from detection), `title-passed`, `title-presses-exhausted`; `run.json` `navigation.title` and the report's `run.title_gate` (first drawn, detected, title draws, presses and their times, when the draws changed, `passed_by`: `tool press`, `not after a tool press` or `world first`). A layer with no draw counts gets one press `boot_press_after_s` after its first frame. **Never a silent title wait** (report of 2026-12-05: a user ran Arbor-mix's `arbor-mix-fps.exe` and Bench sat 15 minutes on the title without a press). (a) A `play` front-end writes every switch it runs with on its play log's first line (`# console=... switches: ...`, `--set` ones included); a key file or per-frame log Bench passed that is not on that line was dropped by the port (`bench_core::runfolder::switches_dropped`, event `switches-dropped`, a warning): it is neither pressed into nor waited on. Arbor-mix's release exes are locked builds (`apps/victory/src/locked.rs`): `play` drops `--set` and clears every `VICTORY_*` switch but the folders, so its key file and `VICTORY_BENCH_CSV` never reach the title, and Bench waited for a `frames.csv` that never came; such an exe is also detected as `victory-locked` (no settings). Since 1.0.15 its key file goes through the environment instead: the lock clears only names that start with the upper-case `VICTORY_` (Arbor-mix fddcfab `play.rs:1070-1073`, a case-sensitive match), and its input module reads `std::env::var_os("VICTORY_KEYS_FILE")`, which on Windows finds the variable in any case (`gameinput.rs:1511`), so Bench passes `victory_KEYS_FILE` (lower case) and drops the ignored `--set`. This **relies on the build reading the variable case-insensitively while clearing case-sensitively**; it is the only lower-case variable Bench passes (a test fails on any other: the lock keeps the build's settings as measured, and the key file changes none). The run confirms it from the play log: presses wait for the line `[launch] keys_taken_log` names ("keys are read from a file as it grows", written when the build opens the file), at most 10 s from the first press Bench would send (event `key-file-taken`); without it, no press is sent, the user is told to press A (event `key-file-not-taken`, a warning with its reason, report flag `KEY_FILE_NOT_TAKEN`, never invalid), and the world wait goes on as for a port with no key file. Before Run the launcher says so (`KEY_FILE_UNCONFIRMED`). (b) A per-frame log with no row `frame_log_grace_s` (60 s) after the window is not waited on further (event `frame-log-missing`). (c) No title seen in the draw counts `title_fallback_after_s` (90 s) after the first frame: one A every `title_fallback_every_s` (5 s), at most `title_fallback_max_presses` (24), until the gate sees the title (its own presses take over), the title is left or a world-level draw count appears (`bench_core::title::TimedPressCriteria`; events `title-timed-presses` and `key` with `why` "timed press n", a warning, `run.json` `navigation.timed_presses`). With timed presses sent, `title_timeout_s` hands over to the world wait instead of ending the run; without draw counts anywhere (not even the window title) only the boot press is sent, since a timed one could land in the world. (d) When nothing can press A (the profile has no key file, the port dropped it or never showed it took it, or every press was spent), the launcher and the overlay show "Press A on the title screen yourself: ..." as the first warning until the world is reached (event `title-press-unavailable`). All thresholds are the scenario's `[navigation]` data. The detectors live in bench-core's `nav` module, shared by the runner and `crates/bench-core/tests/replay.rs`, which replays the recorded val2 and val3 frame logs and stats lines (trimmed fixtures in `tests/replay/`) on a 100 ms poll clock and checks every detector against the phases seen in the stills. The player is not driven anywhere.
9. **In the world, then ready** (`gtavi_bench/ready.py`; "When the test starts" below).
10. **Pin.** `world_entry_to_pin_s` after the ready time (since 1.0.26 only when the ready time was not detected, i.e. a fixed fallback wait; a detected ready time, `automatic` or `warmup-quiet`, already waited for a quiet world, so the pin starts at once), the camera is pinned at the first pose and the clock paused: **path t0** (marker `t0`). The path player (see "Path player") then owns the frame and writes `camera-hold.csv` (position, forward row, FOV from the map's `fov_va` when mapped, clock, deviation, the up row, then segment, kind, planned position, `plan_dev`, writes).
10b. **Measured pass after a warm-up in the same process** (`--warm-then-run`). The camera pin, the title image's base, the camera state entries, the streaming focus, the clock pin and the time of day set for the warm-up stay; only the frame-time tools (PresentMon or the ETW present capture, nvidia-smi), the input guard and normal priority are started. The overlay says "STARTING THE MEASURED PASS" (not camera setup); event `measured-pass-setup` lists what was reused and the seconds the step took (`frame_tools_s`). Each shot's own settle and stream gate are unchanged. Since 1.0.26 the frame-time tools start faster: the PATH search for `nvidia-smi.exe` (and, in 1.0.26 only, `PresentMon*.exe`) matches names before touching files and runs once per Bench process since 1.0.27 (it used to open every file of every PATH folder, 13 to 26 s under memory pressure on heavy ports), and the ETW event-layout check runs once per Bench process (during the warm-up for this case). Event `frame-tools-start` (first setup) and `measured-pass-setup` carry the per-tool seconds.
11. **Timeline.** Each segment starts at its planned time from t0 (markers `segment-start`/`segment-end`); the player sets a hold's pose at its start and plays a move through its keyframes (events `camera-pose`, `camera-path`). Nothing waits for the game. With `[scout] enabled`, the scouting survey follows the last segment.
12. **Close.** Restore the camera code and the clock; post `WM_CLOSE` to the started process's own window (no input, no focus), wait `close_graceful_s`, then stop that PID (and its children) forcibly and record `graceful: false`. Unmute.
13. **Report.** Copy the play log; write `run.json`; stamp the cache after a graceful run; build, validate and write `report.json` and `summary.md`.

**When the tool itself fails** (Rust port, `crates/bench-win/src/emergency.rs`): while it owns a
game process the runner arms one cleanup that an unhandled exception, a console close or a panic
runs once: the camera and clock bytes are put back, the game is unmuted and asked to close (the
graceful wait), and `run.json` is written with status `tool-fatal` (a provisional `run.json` exists
from launch). The kill-on-close Job stays the last resort. **Progress overlay**
(`crates/bench-win/src/overlay.rs`): a click-through, no-activate box in the top-right corner of
the game window's client area (12 px in), re-placed every second to follow moves and resizes; any
failure turns it off (`OVERLAY_FAILED`). It is one dark, rounded, 86 %-opaque panel with an amber
border and a header band (per-pixel alpha, grayscale-antialiased text), and it shows the lines of
`bench_core::status::overlay_lines`, the same lines the launcher's run view shows: a header with the
phase in capitals (PREPARING, LOADING, TITLE SCREEN, WAITING FOR THE WORLD, SETTLING, MEASURING,
SCOUTING, WARMING UP SHADERS, CLOSING, WRITING REPORT), then **TOTAL TIME LEFT: m:ss**, the
time until the game closes on its own (before the timed part an estimate shown as "about", from the
typical waits in `[overlay] typical_title_s / typical_world_s / typical_settle_s`, defaults 26/42/26 s (the medians of the 2026-12-04/05 runs; the title and world waits are replaced by what earlier runs recorded in `<tool home>\cache\load-stats.json`: this port's newest five, else the median of the other ports' on this machine, `bench_core::loadstats`; the `eta-plan` event's `load_basis` says which: `this-layer`, `other-layers`, `default`),
plus the pin offset, the timeline and the scouting survey). Since 2026-12-04 (the owner: "total time left
doesnt try to estimate settling so it just pauses ... make it estimate & count down ... when it is paused
i want the reason mentioned after") `bench_core::countdown` keeps it counting through every wait: the
PC measurement, the camera setup (`typical_camera_s`, 10 s) and
every streaming gate still ahead in the timeline (planned by the path loop's own rule from the camera
plan; each at the median of `typical_stream_s`, 10 s, and the gate lengths seen in this run and earlier
passes of the session, never past `[stream] timeout_s`). A wait past its estimate holds at 5 s left
(never past its timeout); the shown value counts with the clock, jumps to an estimate more than 30 s
away, closes a smaller gap within a few seconds (96 % in 5 s) and follows a rise of at most 5 s at
0.5 s/s. A warm-up's progress follows its route's position and its time left is the route still to
play at the quiet pace (`warmskip::quiet_len_s`), plus the shader backlog only while compiles run
(`warmprog::RoutePlan`). The wait going on is named after the time: "TOTAL TIME LEFT:
about 3:08 - Settling…" ("Loading area…" at a streaming gate, "Camera setup…" between ready and the
shots, a new stage SETTING UP THE CAMERA whose pin runs on its own thread so the panel keeps moving).
Since 2026-12-04 (the owner, on longroad's "Warm shaders and run": "it said TOTAL TIME LEFT 8:50 at the
very start, which is way off. Now it's at 9:30 after 2:04 of running, and it keeps increasing") the total
from the very start holds every step: the precompile at its expected length
(`shadertotals::Store::prior`: this layer's own last cold translation, else the median pace of other
layers' cold ones, scaled by the shaders the cache lacks, else 150 s per 25,776 shaders; a run that read
a full cache, recorded `cold: false` or, for older records, counting faster than 1,000 shaders/s, is never
used, nor is its curve), the PC measurement, the window to the world (learned `load_s` in
`warmup-stats.json`, else the typical title and world waits), and for "Warm shaders and run" the
warm-up's settle and route as learned (`warmstats`), one streaming gate back to the route's start, the
measured route's gates and the route. While the precompile runs, its time left by its own pace is never
below what is left of its expected length (the translation is not linear: longroad translated 22,000
shaders in 55 s and the last 3,776 in 90 s), so the total counts down instead of climbing at 0.5 s/s.
Every estimate's parts are in the events: `eta-plan` with `phase: start` (the total, its parts, the
precompile prior and the warm-up expectation) and one with `phase: step` at each change of step or wait
(the raw and shown totals, the warm-up's own time left, the parts).
Then what is happening ("Waiting for the
world: 1:12 so far (gives up at 10:00)", "Title screen: pressed A (1 of 3)", "Shot 3 of 18: Kitchen,
slow pan" from the path's real shots, "This shot: 0:09 left of 0:12 (measured)", "Next: Shot 8 of 18 ...
in 0:02" during unmeasured segments, "Spot 12 of 36: 15 m north, looking back at the start" while
scouting, which is never counted as a shot), the live frame rate, the camera and time-of-day state,
and up to two warnings; at the end "DONE: ..." or "FAILED: ..." until the game has closed. It
updates every 250 ms while timed. Its visible behaviour is tested only on a private,
never-switched-to desktop (`crates/bench-win/src/desktop.rs`), never on the user's screen.

### When the test starts

The fixed timeline starts only when the game is in the world **and** the scene has settled:

1. **In the world:** at least `world_draws_min` (1,000) draws a frame without a break for
   `world_stable_s` (15 s). Menus, movies and loading screens draw far less. A drop below the
   threshold before the scene is ready starts the search again. The per-frame log is judged by the
   median draws of the last `world_draws_window_s` (1 s): landing11 interleaves single low-draw
   frames in the world (run 2: 459 of 3,921 world frames under 1,000), which reset a per-frame
   rule; the 5 s stats line is judged sample by sample. Both sources are watched when present; the
   first to fire wins (first ready, else first in the world), and `run.readiness.source` names it
   (`frame log`, `stats line`, or `manual start.now`; `world_source` the one that found the world).
2. **Ready (quiet):** then, over the last `ready_quiet_s` (5 s): still in the world; the latest
   compile reading is 0 ("`(<n> being made)`" in the stats line, in every wording: "draws or
   dispatches", "without a host pipeline"; ReVIctory's "pipe=<n> making"), and no pipeline was
   made in the last `ready_compile_quiet_s` (10 s; longroad drew thousands a frame behind its
   loading screen while it made pipelines in bursts, defect 30); the median frame time within
   `ready_frame_time_tolerance` (15 %) of the median of the 5 s before; and no frame time (per
   frame, or a stats line's average) over `ready_max_frame_ms` (1000) in the last `ready_settle_s`
   (30 s; HITMAN-V7's cold cache gave 7-14 s frames, two ~200 ms lines, ready, then a 10 s frame
   in the first shot).

| Profile family | Source of the signal |
|---|---|
| VIctory-derived with a per-frame CSV (`draws` column) | draws and frame time per frame; compiles from the stats line |
| VIctory-derived, stats line only | the 5 s stats line (draws, ms/frame, compiles) |
| others (no frame log with draws, no stats line) | none: see the fallbacks |

Checks without data are recorded as `not available` and do not hold the run back. Timeouts:
`world_entry_s` (600 s, from the title gate's end to world; the gate has its own `title_timeout_s`)
and `ready_s` (360 s, world to ready); either aborts the
run with the reason (for example "the scene did not settle within 360 s after world entry (2
pipelines being made)"). Since 1.0.25 `world_entry_s` is a limit on no progress: past it, the wait
goes on while files keep appearing or changing in the run's shader cache (listed every 20 s, four
folders deep), with no limit of its own, and the run fails only after the limit and 180 s without
a change ("no progress for N s", with when the cache last changed). The status then reads "Waiting
for the world: the port is still building shaders" with no countdown; events `world-wait-extended`
and `world-wait-ended`; a warning on the result says how long the port took. Stop ends it at once.

**A warm-up pass has no time limit** (owner, 2026-12-04: "should never give up at this step at all really, manual cancellation only"). In a warm-up pass (a "Warm up shaders" job, or a Run's own warm-up pass) the window wait, the layer's preload and pre-launch commands, the title gate (`title_timeout_s`), `world_entry_s`, `ready_s`, the drain after the route (`warmup_drain_s`) and the whole-run watchdog's phase cap are all unlimited: the runner replaces them with a 30-day stand-in that no pass reaches, and the overlay, the launcher and `status` never show "gives up at/in" for a warm-up pass. It ends when the warm-up is done, when the game exits by itself (a failure with its reason: "the process exited ..."), or when the user presses Cancel (polled in every wait loop, 100 to 250 ms). The time-left estimate (`warmprog`) works without the drain cap (it keeps its own bound of a multiple of the expected length). Left as they were: the measured pass's own limits (`window_s`, `world_entry_s`, `ready_s`, title timeout, stream gate `timeout_s` and camera state wait, which move on and flag the shot), the graceful-close wait, the post-run watchdog step, and `no_detection_wait_s` (a fixed wait, not a limit). The retired config keys `[prewarm] preload_max_s` and a scenario's `warmup_drain_s` are read and ignored.

**A warm-up pass waits less** (owner, 2026-12-04: "for still shots if we know no more shaders are being built can we just move on to the next shot?"; then "just reduce the settling time"). `bench_core::warmskip`, warm-up pass only; a measured pass keeps every settle and the path's fixed length. The world-entry settle ends after `[warmup] world_settle_cap_s` (10 s) at most, earlier when the existing gate says the scene settled (event `warmup-settle-capped` when the cap ended it); each unmeasured hold of the path (role `settle` or `transition`) keeps `settle_factor` (0.5) of its length, at least `settle_min_s` (2 s), by moving the path clock (`TimelineClock::skip_to`) to the segment's end (event `warmup-settle-shortened`); a still shot (a `measure` hold, the camera not moving; the moving shots keep their length) ends once the layer has made no pipeline and none was being made for `still_quiet_s` (2 s) since the shot began, read from the same stats-line or per-frame (`pipe_queued`, `pipe_made`) signal as the warm-up progress (`WarmEstimator::activity`), the overlay saying "no new shaders, next shot" (event `warmup-shot-skipped`, with the seconds saved). A layer with no compile signal, or a stale one, keeps every shot's full length. In path 2.0.0 the still shots are house-yard-wide, busy-road-overhead, city-centre-intersection, city-night-aerial, swamp-aerial and swamp-village-wide; the moving ones kitchen-dolly, busy-road-streaming, flyover-m1-m10 and city-road-streaming. The estimate: the route still to play is the planned length less the larger of what the pass has skipped and what shortened passes learned (`warmup-stats.json`: `shortened`, `route_saved_s`; the first shortened pass guesses the halved settles' saving), the expected settle is capped at the cap, and a layer with shortened records is expected from those alone (event `warmup-waits-shortened` at the end).

**Harder warm-up skips** (owner, 2026-12-04: "can u make improvements on the cache warming run speed if nothing is getting compiled for a few s"). Also warm-up only, from the same compile signal:

- *World entry*: the world counts as reached after `[warmup] world_stable_s` (3 s) of drawn world (the navigation's `world_stable_s`, 15 s, stays for a measured pass), and the settle ends once the world is drawn and nothing has been made for `world_quiet_s` (1 s) after that (`ready` method `warmup-quiet`, event `warmup-settle-quiet`). In the recorded warm-ups of 2026-12-04 the world was detected 15-19 s after its first frame.
- *Stream gates before a still shot* end once `gate_min_s` (5 s) have passed since the jump and nothing has been made for `gate_quiet_s` (2 s) (event `warmup-gate-shortened`; `stream-gate` end with `warmup_cut`, its seconds kept out of the learned gate length). A gate before a moving shot keeps its own rule. Why not shorter: Darner's per-frame log shows a view's compiles arriving in bursts 3-20 s after the jump, with quiet gaps of up to 11.5 s between them; a 1 s window or a 3 s minimum pushed pipelines past the visit in its replay, 5 s and 2 s did not (beyond what the still-shot rule already does).
- *Moving shots* play `move_fast_rate` (2x) faster while nothing has been made for `move_quiet_s` (1 s), at 1x again as soon as something is made or being made: the path player's clock runs faster (`TimelineClock::set_rate`), so every view of the path is drawn, and the streaming focus is moved with the faster velocity (event `warmup-move-faster`). 2x, not more: after a warm-up the measured pass still compiled in its moving shots (ReVIctory, flyover-m1-m10 and city-road-streaming) even with the warm-up at 1x.
- The summary (`warmup-summary`'s `time_saved`, `warmup-waits-shortened`) gives the seconds saved: the route's (shortened holds and stills, faster moves) as measured, the gates' as at most their time limits less their lengths.

A faster signal than the 5 s stats line does not exist in the VIctory family's cache files: the pipeline book grows only for pipelines never seen (every 2 s), the compiled library is saved every 180 s and at exit. The per-frame log's pipe columns (Darner) are the fast signal where a port has them. `bench_core::warmskip::replay` predicts the savings from a recorded warm-up (tests/warmskip_replay.rs).

**A warm-up that did not finish leaves the cache partial.** The cache stamp carries a `warmup` block: `complete`, `percent`, `made`/`expected` pipelines and `why` it stopped. A warm-up pass writes a "partial" stamp when it starts (unless a complete stamp of this build and these settings is there), so a killed game or tool still leaves the cache marked; its end replaces the stamp: complete only when the route played, the queue drained and the game closed (or the cache grew), otherwise partial with how far it got and the failure or cancel reason. A measured run never clears a partial block. `classify` returns `partial` for a stamp with an incomplete block, and also for a cache that has content but no stamp at all (and no finished preload of the layer's own): content alone is never "warm". `partial` counts as not warm everywhere `cold` and `stale` do (Run asks first, "Warm shaders and run" finishes them; the launcher shows "Shaders partly warmed (about 40 %, the last warm-up was stopped: ...)"), and the shaders and pipeline lists are kept: the next warm-up continues from them. A partial cache is not registered as a seed for other caches.

**Fallbacks.** The launcher has no "Start test now" button (owner, 2026-12-04: removed; world entry is
detected automatically). A file named `start.now` created in the run folder (no keypress, no focus
needed; dev automation) still starts the timeline at once: flag `MANUAL_START` (warn).
A layer with no ready signal starts after `no_detection_wait_s` unless started by hand: flag
`READY_NOT_DETECTED` (warn).

**A watched log that stays silent is not waited on to the timeout.** When the world wait has run
`world_signal_fallback_s` (navigation; default 90 s) without a single draw count from the port's
per-frame log or stats line (a changed log format: ReVIctory 7933009 added ` | focused=` to its 5 s
line, and its run sat at "waiting for the world"), the game window's title takes over where it
carries VIctory's `<fps> fps <ms> ms/frame <n> draws/frame` (read once a second with
`InternalGetWindowText`, no message to the game): its readings from the start of the wait are
judged by the same world and ready criteria (`world-source-fallback` event, run warning, flag
`READY_FROM_WINDOW_TITLE`). Without draw counts in the title either, a `world-signal-missing` event
says so, and the timeline starts at `no_detection_wait_s` into the wait as for a port with no ready
signal (`READY_NOT_DETECTED`). A port whose log gives draw counts is never affected; present (ETW)
activity is not used, since loading screens present as steadily as the world.

The report records `run.readiness` (method `automatic`, `manual` or `fixed-wait`, or for a shader
warm-up's world settle, also the one before a measured pass in the same process, `warmup-quiet` or
`warmup-capped`; source, criteria, which checks applied) and `run.timeline_s` (`launch_to_menu_s`, `launch_to_first_3d_frame_s`,
`first_3d_frame_to_ready_s`, `first_3d_frame_to_t0_s`). A report that does not pass its schema
check never turns a completed run into a failed one (mandy 2026-12-04, `warmup-capped` before the
schema knew it): the problems go to `report-problems.txt` and the result's message, and the raw
data is kept.

The first 3D frame is not the start of play. The `first_3d_frame` event (run.json `clock.first_3d_frame_s`;
it was called `world`) fires when the draw-count detector first sees a sustained 3D scene. In the bundled
save that is the scripted intro, about 21 s before the player has control. `ready` (the stats line, or the
fixed wait) is the measurement gate: nothing is timed from the first 3D frame except the timeline above.
No threshold changed. Run folders from before the rename have a `world` event and `clock.world_s`; the readers
accept both, and 1.1.0 to 1.4.0 reports keep `launch_to_world_s`, `world_to_ready_s`, `world_to_t0_s`.

A warm-up pass (when chosen) is the same sequence with its report flagged `WARMUP_PASS`; a failed warm-up skips the measured run.
A warm-up that ran to its end but did not close gracefully skips it only when its shader cache did
not grow; when it grew, the cache is stamped and the measured run goes on (`warmup-cache` event,
defect 29).

**Closing.** The profile's `graceful_close` names the close request posted to the game window:
`sc-close` (WM_SYSCOMMAND SC_CLOSE, every VIctory-family profile: each fork's title ends on it,
and longroad, blackbebec, ReVIctory and mandy only on it) or `wm-close` (WM_CLOSE). When the
process has not exited after a third of `close_graceful_s`, the other request is posted (`kill`
event `method`, `fallback`); after the timeout the process is stopped.

**Fake game.** `tests/test_engine.py` runs the whole sequence against `tests/fakegame.py` at 1/20
of the real durations (the full 226 s timeline is opt-in with `GTAVI_BENCH_SLOW=1`): reference
profile with a warm-up pass, and the generic profile. The fake game writes the reference layer's
per-frame CSV and play log, keeps a hidden window that answers `WM_CLOSE` by saving its pipeline
cache, reads the key file, and holds a camera frame, two patchable call sites and a clock flag at
fixed offsets that the harness patches through a test camera map. No real game or layer is
involved.

### Bench's own title press (in the title's memory; unverified in game)

A port with no live input channel (larp has no key file: Bench writes a timed pad script before the launch, pressed blind, and larp drops all pad input while it makes the title's pipelines) can be pressed by Bench itself, through the memory of the process it started (`bench_win::mempress`), never through desktop input, a driver or code injected into the port.

- **Where.** The title's own pad field in its image (guest side): the same game build on every VIctory-family port, so one entry in the camera map serves them all, as the camera sites do. The port's host-side pad state is not used: in larp it is a new heap reading per change (`gameinput.rs`, a Rust enum with no fixed layout) behind a mutex, different for every port and build, and its pad source is XInput or SDL. The map's `title_press` entry: `field` (a `va` at the preferred base, or a `signature` with exactly one hit in the title image, then `rips`, `deref`, `add`, the camera-state locator), `size`, `value` (the bits that are A) under `mask`, optional `sites` (the title's own store into the field, camera-site form: original bytes verified exactly, stopped for the press), `hold_ms` (150), `release_ms` (150), `rewrite_ms` (2), and `measured` (where it was measured; an entry without it is refused: no guessed place is ever written).
- **A press.** The sites are patched with the process suspended; the field gets the A bits for `hold_ms`, rewritten and read back every `rewrite_ms`; then its earlier bits for `release_ms`; then the sites are put back with the process suspended. Without sites the writes race the title's per-frame store, and a press counts only when a read-back showed it held. Every exit path (an error, Stop, the process ending, a panic) releases the field and puts every patched site back.
- **When.** For a port without a key file whose profile has `[title_press] memory = true` and whose camera map has a measured entry: in the world wait, whenever the title gate asks for a press (the key-file rules: title detected, `title_retry_s`, `title_max_presses`), and only once the port takes input (`[title_press] after_log`; larp: "pipelines: every queued one is made, the title gets its input", larp-gpu `pipeline/make.rs`). larp's hold is on the host side, before the title's pad state, so a write into the title's memory would get past it: Bench waits for the line. The port's own channel stays: larp's pad script is written as before and is the fallback. The order is: the port's live channel (key file), else Bench's memory press, else the port's own automation, else the user.
- **Reported.** Events `title-press-memory-planned`, `title-input-open`, `key` with `channel` "memory" (address, writes, read-backs held), `title-passed` with `channel` (Bench's memory press, or the port's own presses); any failure is `title-press-memory-failed` with its reason, a warning and report flag `MEMORY_PRESS_FAILED`, then no more memory presses.
- **Not yet measured.** No shipped map has a `title_press` entry, so nothing changes for users. One run on a port Bench can already press (a VIctory key file) measures it, with the title-press probe below.

#### The title-press probe (developer switch)

`launch --probe-title-press` (or `GTAVI_BENCH_PROBE_TITLE_PRESS=1` in Bench's environment; off by default, hidden, the plan says when it is on) runs `bench_win::pressprobe` in a normal run on a key-file port, on the title screen before Bench's first press. It only reads the process Bench started.

1. **At rest.** The title image's writable sections (from its PE header; without one, the committed region at its base) are read 4 times, in 1 MiB chunks: one copy of them and one bit per byte (still steady) are kept in memory, at most 768 MiB, never written to disk.
2. **Held.** `Enter` is held through the key file (`Enter <s>`: the port's own channel) for at least 2.5 s, longer when the passes need it (at most 8 s); after 0.4 s the sections are read again (up to 4 times; after the first, only the chunks holding changed bytes). A candidate: a byte steady at rest that differs in every held pass; adjacent ones form one field (at most 16 bytes).
3. **Released.** The candidates are read every 20 ms for 2 s: whether, and how soon, each went back to rest by itself (a pad field does; a screen state does not).
4. **The edge.** The title gate meanwhile: left during the hold means the title takes A on the way down; left within 1.5 s after the release, on the way up.
5. **The code.** For the top 8 candidates, the image's code sections are scanned (bytes read, nothing run) for RIP-relative stores, read-modify-writes, loads and leas within 0x40 bytes of them; each with its bytes, whether it covers the field, and a signature (disp32 wildcarded) with how often it matches in the code. A store through a pointer is not found this way: that needs a write watch (a debugger attach), not built.

The record is `title-press-probe.json` in the run folder: the image's base and sections, the timeline, the candidates ranked (back to rest first, steady while held, fewest bits changed), each with its rva, bytes at rest / held / after, the bytes around it at rest, its code references; the edge and its reason; and the answers the map entry needs (field, value and mask, edge, store site, and what needs a second run: always the shortest hold, which a run pressing through the draft entry with a shorter `hold_ms` settles). It costs about 5 s on the title screen (more when one pass is slow), plus the code scan (at most 6 s). The probe's hold counts as Bench's first press (event `key`, its `why` says so). The report carries `TITLE_PRESS_PROBE` (it ran) or `TITLE_PRESS_PROBE_FAILED` (with its reason), both warnings; the run goes on either way.

`GTAVI-Bench.exe probe-draft <run folder or record> [--candidate N] [--no-sites] [--out file]` (hidden) prints a draft `title_press` entry for the camera map from it: the field by `va` at the preferred base, `value` and `mask` from the bits that changed, the covering stores with a unique signature as `sites` (patched to NOPs for each press), and `measured` naming the port, its exe, the game build, the date and the run. It prints notes for anything doubtful (not back to rest, not steady, several bits, unknown edge, no site). The entry is a draft until a run presses with it.

## Layer profiles, detection and capabilities

Each layer family is described by **data**: `adapters/<family>.toml` (schema
`gtavi-bench/layer-profile/1.0.0`). Profiles describe interfaces only (executable names, switch
names, file formats) and never contain code from other projects; most of these layers are
GPL-3.0, and a profile copies nothing from them. Every profile names its evidence (repository and
commit) and a status:

| Status | Meaning |
|---|---|
| `reference` | checked against the layer the earlier in-house runs used |
| `supported` | the launch and settings interface of a Bench-validated `reference` profile (same front-end), with per-frame times from the layer's log or measured by the tool from the game's present events; this exact layer not yet run by Bench. Green only where the tool may read present events (elevated, or Performance Log Users), else amber with the reason |
| `unverified` | taken from the layer's documented interface (an interface survey of 68 public layer repositories); never run by this project |
| `partial` | drivable, with gaps (typically: only 5 s average frame times, or settings left uncontrolled) |
| `stub` | recognised; cannot launch yet (a TODO names what is missing) |
| `unsupported` | recognised; cannot reach gameplay for this title |
| `generic` | chosen by hand for any other layer; never picked by detection |
| `fallback` | `unknown`: nothing matched |

A family file can hold several forks as `[[variant]]` tables with a switch **prefix parameter**:
`{P}` (for example `VICTORY`, `DARNER`) and `{p}` (lower case) are replaced in every string, and a
variant's tables are merged over the family's (`map`, `constraint` and `evidence` lists add up).

- `[detect]`: `exe_names` (+3 when found in the folder, `exe_dirs` or a `target/*/` build folder),
  `cargo_crates` (+1 each, `crates/<name>/Cargo.toml`), `files` (+1 each when present),
  `absent_files` (-2 each when present: the mark of another lineage), `lacks` (+1 each when a
  source tree does not have it), `text_markers` (+1 when a named file contains the text). The
  highest score of at least 3 wins, ties by `priority`; equally scored profiles are listed as
  alternatives so the user can pick by hand. Detection only reads files; it never runs anything.
- `[launch]`: argv template, how settings are passed (`set_flag`), the settings file, the
  environment, files to clear before a run, with `{layer_exe}`, `{game_exe}`, `{run}`, `{cache}`,
  `{save}`, `{home}` placeholders. `{home}` is the layer's home owned by the harness
  (the port's own `<cache root>/home-...`, "Cache and home per port"): kept between runs, so the layer's own warm-up marks survive,
  and never the user's own home, so the user's saved menu choices never reach a run.
- **Isolation.** Every launchable VIctory-derived profile (and `generic`) keeps the port out of
  the user's own folders with four `[launch]` keys: `LOCALAPPDATA` in `[launch.env]` points into
  `{home}/localappdata` (the port's `%LOCALAPPDATA%\<name>` defaults: logs, menus, marks, caches),
  `make_dirs` creates it, `scrub_env` removes the user's own `<P>_*` variables from the inherited
  environment before the profile's variables are set again, and `cwd = "{run}"` starts the port in
  the run folder (a `victory.toml` or `leonida.toml` in the port's folder is never read). The
  `play` front-end profiles (`victory`, `victory-menu`, `victory-intel`) put `VICTORY_HOME` inside
  that folder, `{home}/localappdata/victory`, with the menu file and the warm marks, so
  `VICTORY_HOME` and `%LOCALAPPDATA%\victory` are the same folder: forks that ignore
  `VICTORY_HOME` (fxceless-victory, victory-tapin) and the first-start mark of kilo-nvidia and its
  forks (`advisor-shown\<build>`) stay in the tool's home, and `--set VICTORY_ADVISOR_FIRST=0`
  keeps that 60 s explainer panel out of every run (the renamed forks set `<P>_ADVISOR_FIRST=0`
  too). The lookups that must find the user's own files, read only (the DLSS runtime,
  `user_warm_marks`, the play-cache candidates), expand `{localappdata}` from the tool's own
  environment, never the port's. The launch plan lists the starting folder, the scrubbed prefixes
  and whether `LOCALAPPDATA` is redirected; a variable naming the user's own layer data blocks the
  run.
- `[capabilities]`: the capability matrix. A non-empty string describes how the layer offers the
  capability; empty means absent.
- `[frame_log]`: which reader turns the layer's per-frame file into frame times (below).
- `[shader_cache]`: where the layer keeps compiled shaders and pipelines (see "Shader cache").
- `[[map]]`: rules from abstract settings to channels (`menu` settings file, `set` switch, `env`,
  `cli`, or `none`), with `when` conditions; `[[constraint]]` (`when`/`require`, or `forbid`):
  combinations the layer refuses.
- `[setting_evidence]`: setting -> switch string the layer's executable must contain (for
  example `output_resolution = "VICTORY_OUTPUT"`). On a build without it the setting and its
  `[[map]]` rules are dropped and the run reports it `SETTINGS_UNCONTROLLED` ("the executable
  does not contain ..."), so one profile can cover forks that each added their own switches. With
  no executable (a source tree) the profile is kept as is. Coverage per family: [LAYERS.md](LAYERS.md).
- `[[map]] requires = "<string>"`: the same check for one rule. The rule counts only when the
  executable contains the string; a setting left with no rule is uncontrolled, a requested value
  with no rule is refused ("no mapping rule matched"), and an `[upscaling]` upscaler whose every
  rule is gone is not offered. With no executable every rule is kept (the first matching one in
  file order applies).
- `[detect] priority`: breaks a tie between profiles of the same score only when the profile has a
  positive clue (file, exe string, README marker) that another tied profile lacks; otherwise the
  best-supported profile (status), then the profile order, wins. A bare `victory.exe` is the
  generic `victory-env`, never a fork profile by its priority alone.

**Source tree with its build beside it.** The owner's builds keep the clone as `<layer>/src` and
the build as `<layer>/target/<profile>/<exe>`. Picking `<layer>/src` (or a folder whose `src/`
child is the tree) uses that build: the known exe name of the matched profile first, then the
`release` profile, then the newest. Only the chosen exe is read (two directory listings, no walk
of `target/`); the source commit comes from the tree's `.git` HEAD and refs. A source tree's clue
walk never enters `target/`, `.git` or `node_modules`.

| Profile | Family | Status | Launch | Settings | Frame times | Evidence |
|---|---|---|---|---|---|---|
| `victory` | VIctory with `play`, F1 menu and per-frame log | reference | `victory.exe play <game>` + menu file + `--set` | all | `VICTORY_BENCH_CSV` (per frame; `VICTORY_PRESENT_TRACE` as an alternative) | VIctory-NVIDIA |
| `victory-menu` | VIctory with `play`, no per-frame log | partial | as above | all | 5 s line | Victory-Nvidia-optimized |
| `victory-env` | VIctory env-only forks | partial | `victory.exe run <game> --console .. --execute` | console, output, ray tracing; the rest uncontrolled | 5 s line | ReVIctory |
| `victory-base` | VIctory base-like forks | partial | as above | console, ray tracing | 5 s line | VIctory (root project) |
| `darner` | renamed fork | unverified | `darner.exe play` + `--res/--dlss/--framegen/--fg-type/--fps` | all (Series X) | `DARNER_BENCH_CSV` with `unix_us` (exact host clock) | Darner |
| `sixmoon` | renamed fork | unverified | `sixmoon.exe play` + flags | all (Series X) | 5 s line | sixmoon |
| `longroad`, `blackbebe` | renamed forks | partial | `<name>.exe play` + flags | all but DLSS ultra performance (Series X) | 5 s line | longroad, blackbebec |
| `leonida`, `jaxe` | Leonida/jaxe lineage | unverified | `<name>.exe run <game> --execute` + `LEONIDA_*`/`JAXE_*` env | all but framegen type, DLAA, DLSS off | `LEONIDA_FRAME_TIMES`: `<frame> <epoch us>` (exact) | mandy, kuma, jaxe |
| `jaxe-amd` | jaxe's AMD release | unverified | `jaxe.exe run --console .. <game> --execute` + `JAXE_*` env (the release's own `fidelityfx/` and `D3D12/` beside the exe) | console, output, FSR (`JAXE_FSR_4K`), framegen off, ray tracing, window; frame cap uncontrolled | per-frame `JAXE_FRAME_TIMES_FILE` CSV (`elapsed_s` read as seconds); no key file: its timed `JAXE_KEYS` Enter list passes the title (partial) | jaxe-amd v2026.12.03.1 |
| `generic` | any | generic | `[layer] generic_args` (default `run <game> --execute`) | none (all uncontrolled) | 5 s line if present | - |
| `victory-bogdy` | VIctory env lineage, AMD build `victory-amd.exe` | unverified | `victory-amd.exe run <game> --execute` + its launcher's defaults | as `victory-env` (no software ray tracing) | 5 s line | victory-bogdy v0.2.0-beta.19 |
| `vesper`, `leila`, `nova` | own bench runner / launcher-and-engine in one GUI exe / renderer plugin | stub | - | - | - | each repo |
| `openscarlett`, `fitgirl` | independent layers | unsupported | - | - | - | each repo |
| `unknown` | none matched | fallback | - | - | - | - |

### Release folders (published builds, 2026-12-04)

Detection takes a published release as well as a source tree or a build folder. The layer's exe may sit:
- at the top;
- in a wrapper folder;
- in `bin/`, `runner/` or `target/<profile>/` (path depth 3 at most).

Exe names the profiles know come first, then exes carrying a layer's switch strings (`<P>_KEYS_FILE`, `<P>_DATA_DIR`, ...). Names containing launcher, setup, install, updater or uninst are never taken for the layer.

Other cases:
- **Renamed exe** (`MiniVI.exe`): identified by its strings, needing 3 or more content points, and shown amber as "renamed executable".
- **Archive** (`.zip`, `.7z`, `.rar`) or **installer**: red, with what to do.
- **Launcher chosen by hand:** red, naming the layer beside it.

The tool runs the layer exe itself with the profile's argv. It never runs a release's launcher or wrapper script (`*.ps1`, launcher exes, `linkoarts.json` runners), for three reasons:
- their effects are per-user settings, which the tool sets per run in its own home;
- or they are downloads and installs, which are out of scope;
- running them would touch the owner's data.

Every launchable VIctory-derived profile gets its own `LOCALAPPDATA` (see "Isolation" above). The layout survey is in the research library: `analysis/gtavi-bench-layers-20261204.md`, section "Published releases".

Extra capabilities named by the survey and recorded in the matrix: `teleport` (Leonida:
`LEONIDA_TELEPORT=<delay s>,<x>,<y>,<z>[,<hold ms>]`, a one-shot player move, not a camera pin) and
`time_of_day` (jaxe: `JAXE_TIME_OF_DAY=<0-23>`, an hour at start, not a clock pause). Neither is
used by the planner yet. **TODO:** vesper's bench runner and frame CSV, the wrappers' engine
executables, Nova's host switches, and the Series S scene-size switch of the renamed forks.

Missing capabilities degrade instead of failing:

| Missing | Effect |
|---|---|
| launch | the run is blocked (`unknown`, stub and unsupported profiles) |
| a setting the layer cannot set at all | the run proceeds at the layer's own default for it, flagged `SETTINGS_UNCONTROLLED` (warn) |
| a value of a setting the layer does set | skipped (owner, 2026-12-04: "Yes, warnings"): the run goes ahead without that setting (the layer's own default), warned in the launcher and flagged `SETTINGS_SKIPPED` (warn); the plan lists it as unsupported (for example DLSS ultra performance on longroad). A constraint drops the last of its `forbid` (or `when`) settings |
| `camera_pin` | the run is refused before the launch (owner, 2026-12-05: "no, refuse such runs"; it was a warning for a day): the launcher disables Run as soon as the port and preset are picked, with "Can't pin the camera for this port (...), so the run can't be compared. Not started." (see "Warnings before the run"). The same for no camera map or an unusable one. A pin that fails or is lost during the run stops it |
| `camera_path_player` | none while the camera is pinned (the tool's path player moves it, and no `CAPABILITY_MISSING` is raised for it then); without a pin, moving shots hold their first keyframe and are flagged `CAMERA_PATH_UNAVAILABLE` (invalid); static shots stay valid |
| `clock_pin`, `weather_pin` | flagged (`CLOCK_NOT_PINNED`; weather not pinned) |
| `frame_log` | the tool measures the frame times itself from the game's present events (its ETW capture, run.json `external_tools.present_etw` status `measured`): frame source `present_events`, `by` = `bench`, exact per frame. Without that capture, the 5 s average line only: the plan says so; frame statistics come from the stats lines' interval averages (frame source `stats_line_average`, method `approx_stats_line_average`, hitch bounds `estimate`; defect 31) and the per-second summary of the reference layer from its summaries; both give `APPROXIMATE_FRAME_TIMES` |
| `key_file_input` | used only for the menu confirm press that loads the save; without it, a layer that does not reach the world by itself stops at its menu (world entry times out) |
| `shader_compile_log` | compiles during the run are `not_measured` |
| `effective_settings_readback` | settings cannot be checked (`CAPABILITY_MISSING`) |

### Per-frame log readers (`gtavi_bench/framelogs.py`)

| Kind | Format | Clock |
|---|---|---|
| `csv-header` | CSV with a header; `frame_ms` column; time from an epoch-microseconds column (`unix_us`) or `elapsed_ms` | exact with an epoch column; otherwise `elapsed_ms` plus `clock.frames_epoch_origin_s` (estimated) |
| `frame-epoch-us` | lines `<frame> <microseconds since 1970>`; frame time = difference of consecutive stamps | exact |
| `present-trace` | integer columns per present, microseconds since the first; the Present-call column is differenced | origin estimated |
| `stats-line-5s` | the play log's `<fps> fps, <ms> ms/frame (...), <n> draws/frame` line, about every 5 s | averages only |

### The reference layer's interfaces

| Capability | What the harness needs | VIctory family |
|---|---|---|
| Launch | command line, environment, settings file for a preset | `victory.exe play <game> --set NAME=VALUE ...`; the preset becomes a settings-menu file in the harness's `VICTORY_HOME` (the layer applies that file over its command line, so a private home keeps the user's own menu choices out of the run); that home is `%LOCALAPPDATA%\victory` of a private `LOCALAPPDATA` (`{home}/localappdata`), the user's `VICTORY_*` are scrubbed and the run folder is the working folder (see "Isolation" above); `VICTORY_CACHE_DIR` and `VICTORY_DATA_DIR` point at the run's cache and save copy |
| Input without focus | a file the layer polls | `VICTORY_KEYS_FILE`: lines `<key> [<hold s> [<after s>]]`, read every 50 ms, delivered as keyboard keys and as the first pad's buttons; Leonida's `LEONIDA_KEYS_FILE` (diagnostics builds) is a held state instead: the keys named in the file are held while named, so with the profile's `[launch] keys_file_format = "held"` a press writes the key alone, waits its hold (at least 0.2 s) and empties the file (defect 33: Run 15's appended `Enter 0.2` held Enter down for good) |
| Live settings and markers | change a switch while running | `VICTORY_LIVE_FILE`, read every 100 ms; the layer logs a stretch line at each change |
| Camera pin | hold the rendered camera at a pose | external: the title's per-frame camera publish is patched out in memory (process suspended for each write) and the pose written into the camera frame; build-specific addresses come from a local map file, not from this repository |
| Clock pin | pause time of day | external: the title's clock-pause flag, set while pinned |
| Weather pin | fixed weather | not available |
| Camera path player | frame-synchronous keyframed moves | not in the layer: the tool's own path player writes the pinned frame at 500 Hz (not frame-synchronous; see "Path player"); a player inside the layer remains on the wishlist |
| Per-frame log | one line per present | `VICTORY_BENCH_CSV=<file>`: `frame,elapsed_ms,frame_ms,draws` |
| Effective settings | what actually ran | the play log's first line lists every switch; the menu file; the presented window size |

Memory, CPU and recording do not depend on the layer: they read Windows counters for the PID and capture the game window.

### Clocks

- **Harness clock.** `time.perf_counter_ns()` (QueryPerformanceCounter on Windows) for every segment boundary; wall clock alongside it for cross-referencing logs.
- **Frame clock.** Frame times are intervals between consecutive presents, measured by the layer at present time. A frame belongs to the segment that contains its present timestamp (`a <= t < b`; a frame exactly on a boundary opens the later segment).
- **Alignment.** `frames.csv` counts `elapsed_ms` from the layer's own first present; `run.json` carries `clock.frames_epoch_origin_s`, the epoch of `elapsed_ms = 0`. Today the layer does not write a host-clock stamp, so the origin must be estimated (for example by matching per-second frame counts against the layer's UTC-stamped per-second log lines, about one frame of error). **Needed from the layer:** a QPC column in the per-frame CSV, which makes alignment exact. Until then, segment boundaries are good to about one frame.
- **Legacy runs** (earlier in-house layout) have only per-second summary lines stamped in UTC; boundaries are then whole lines (about 1 s) and the report says so (`frame_time_source.exact = false`).

### Frame-time source

Which frame times the report uses, decided once per run before the segments are measured (`report::present_choice`; coordinator, 2026-12-04: results comparable across ports):

1. **Windows present events**, Bench's own ETW capture of the game PID (`presents.csv`): the time between consecutive Present calls on the game's main swap chain, displayed or not, like PresentMon's `MsBetweenPresents`. Used for **every port**, its own per-frame log or not, when the capture was `measured` (Bench elevated, or its user in Performance Log Users) and the presents cover each measured segment like the port's log does: at least 0.5 and at most 1.5 times its frames, over at least 90 % of the time its frames span (`PRESENT_MIN_COUNT_RATIO`, `PRESENT_MAX_COUNT_RATIO`, `PRESENT_MIN_SPAN_RATIO`; a segment where the port logged fewer than two frames is not checked). Source `present_events`, `by` = `bench`, exact per frame, the same boundary rule (a frame belongs to the segment containing its present's call time, the tail rule for a frame straddling the end).
2. Else **the port's per-frame log** (`per_frame_csv`), then its per-second summaries or stats-line averages (approximate). A per-second summary counts when its second lies wholly inside the segment (when none does, the overlapping parts count); every stats-line average that overlaps a segment counts, its frames weighted by the part of its interval inside it (1.0.17), so a shot the game rendered is never "not measured" for being shorter than two averages. Since 1.0.20 an average straddling a segment's start or end counts only when more than half of it lies inside the segment (the segment holds its middle): one mostly outside covers the teleport or load next to the shot, and its mean is mostly that stall's. An average cannot be split, so it belongs to one segment or none; a segment that holds no average's middle takes the one overlapping it most. The edge averages left out are counted in `context.boundary_units_excluded` and named in the per-shot note; the segment's `start_s`/`end_s` still span every average that overlaps it. `frame_time_source.fallback_reason` says why the present events were not used: not elevated, the capture off or failed, too sparse in a segment, or more presents than the port's frames (frame generation adds presents).

**Clock.** The ETW session stamps events with QPC (`ClientContext = 1`); the capture reads one QPC/epoch pair at the moment it starts (the epoch read between two QPC reads, retried when they are over 100 us apart: `etw::clock_pair`) and places every present at `epoch0 + (qpc - qpc0) / freq` on the harness clock. In Bench 1.0.0 and earlier the epoch was read after the session had started, which put every present late by the start's duration.

**Cross-check.** When the present events replace a port's log, the log is kept (`RunData.layer_frames`) and compared per measured segment: median and p95 of each and their difference (present events minus the log) in `frame_time_source.cross_check`. They agree when the medians differ by at most max(1 ms, 5 %) and the p95s by at most max(2 ms, 10 %) of the log's value; otherwise `FRAME_SOURCES_DISAGREE` (warn) names the segments. The port's log also still gives the framegen counts' rendered frames, the loading phases' frame times (the coverage check is over the measured segments only) and the `FRAMES_MISSING` gaps; the HTML graph follows the report's source.

**Words.** The result image says "Frame times: Windows present events (run as administrator)" when Bench ran elevated and they are the source; otherwise only the source ("Frame times: from the port's log", "5 s averages only"), never anything about elevation (owner, 2026-12-04). The HTML report and summary add, for a run that was not elevated, "(not run as administrator: run Bench as administrator for present-event timing and display data)", or the fallback reason, and a Cross-check line.

### Determinism

- Frozen save copied into each run; the user's own saves are never read or written.
- Camera pinned at a recorded pose; camera readback at 4 Hz checks that it did not move (`max_abs_dev`).
- Game clock paused for the whole path; the paused time is reported. Weather is not pinned yet (paths that need it are not runnable).
- Settings come only from the preset's settings file and the adapter's switches; the effective settings are read back and compared (`PRESET_MISMATCH`).
- Caches: one cache folder per scenario on an SSD, either warm (reused) or restored from a snapshot; the report records which (planned field in `run.json`).
- A fixed settle before every measured window; fixed durations, never extended.

## Shader cache: warm, cold, stale or unknown

Compiling shaders and pipelines during a measured segment produces hitches that measure the
compiler, not the steady state. The harness therefore checks the cache **before** a run, warns
on screen, offers a warm-up pass, and counts compiles **during** the run.

**Before the run** (`gtavi_bench/shadercache.py`, read-only), per scenario cache folder:

| State | When |
|---|---|
| `warm` | the layer's compiled pipelines are there, above the profile's minimum size, and nothing says they belong to another build or other settings |
| `cold` | no cache folder, an empty one, or one under the minimum size |
| `stale` | the cache was made by another layer executable (the harness stamp names a different SHA-256, or the layer's own warm-up mark for this executable is missing), for other settings (the stamp's settings key differs), or the pipeline book is there with no compiled pipelines (the reference layer's own sign of a cache made for an earlier version) |
| `unknown` | the profile does not describe the layer's cache, or no cache folder is configured. **Unknown is never shown as warm.** |

Evidence recorded with the state: the path relative to the configured cache root (`<cache>/<folder>`, the port's own folder),
file count, bytes, the layer-specific files (reference family: `pipelines/known-pipelines.bin`, the
title's pipeline book; `pipelines/**/host-pipelines.bin*`, compiled host pipelines; the count of
warm-up marks in `<home>/warmed/`), `build_match` and `settings_match` (`match`, `mismatch`,
`unknown`) and notes. The reference layer keys its warm-up marks by BLAKE3 of its executable, which
Python's standard library lacks: the mark is checked only when the `blake3` package is installed,
otherwise `build_match` stays `unknown` until the harness's own stamp exists.

The **harness stamp** `.gtavi-bench-cache.json` is written into the cache folder after a run that
used it (not before: an aborted run warms nothing): layer executable SHA-256, profile, settings
and a settings key. It makes the build check work for every layer family.

**On screen.** The launcher shows a red banner whenever any selected scenario's cache is not warm,
and **Run** asks: *Yes* runs a warm-up pass first (the same scenario, its folder suffixed
`-warmup`, its report flagged `WARMUP_PASS` (invalid) so it can never be compared), *No* proceeds
anyway (the report is flagged `SHADER_CACHE_NOT_WARM`), *Cancel* stops. The command line prints
the same warning to the console and refuses `--run` until `--warmup` or `--no-warmup` is given.

**Run never warms shaders by itself** (owner, 2026-12-04; this replaces the coordinator's earlier
"a cold or stale cache always gets the warm-up pass first"). Warming happens only through an
explicit action: **Warm shaders and run** (CLI `--warm-then-run`; the old `--warmup` is the same) or
`--warmup-only`. When the cache is `cold`, `stale`, `partial` or `unknown`, **Run** opens the
warning "Shaders aren't warmed for this layer. The run will stutter while shaders compile, and the
frame times and score will be wrong." with *Warm shaders and run* (the default), *Run anyway* and
*Cancel*; with a warm cache Run starts at once. *Run anyway* (CLI `--no-warmup`) measures the cache
as it is, with no warm-up, no seed and no precompile, and the report flags the cache
(`SHADER_CACHE_NOT_WARM`, `LOAD_CACHE_NOT_WARM`). The start request refuses a cache that is not
warm with nothing chosen (`cache-not-warm`); the advanced `warmup` setting is kept in saved configs
but can no longer warm (its old `warm` value asks like `ask`; the launcher no longer shows it). The
decision is the event `warmup-decision` (`shader_cache`, `asked`, `warmup_pass`, `forced` (always
false now), `warm_then_measure`, `reason`). Test: `runner::tests::run_never_schedules_a_warm_up_pass`.

**Warm shaders and run** (owner, 2026-12-04: "a button 'warm shader and run' which will warm the
shaders and then without closing the game, will run the benchmark"). One launch, one game process:
the layer's precompile when it has one, then the warm-up route through every shot with the
warm-up's shortened settles and no time limits (not measured: no `t0`, no markers, its events
renamed `warmup-*`, and the drain wait after the route), then the path clock is held at 0 (the
camera goes back to the route's first pose, with its streaming focus) and the measured pass runs
with its normal timings, limits, stream gates and input guard; the `t0` marker, external tools and
the "measured, don't touch the game" overlay start only there. Events `warm-then-measure` (phases
`warm-up route start`, `warm-up done` with `warmup_s` and `shaders_compiled`, `measured pass
start`); run.json `warm_then_measure: true` and `warm_then_measure_warmup` (`same_process`,
`warmup_s`, `route_s`, `drained`, `shaders_compiled`, `shaders_expected`). The report has the info
flag `WARM_THEN_MEASURE`, `shader_cache.warm_then_measure` and summary.md's line "Measured after a
warm-up in the same process": the measured pass's commit and working set include the warm-up's
residue, so its memory is not comparable with a run from a fresh launch. One bar from start to end
(`status::wtm_range`, `RunProgress.overall_fraction`): with a precompile 0-33 % precompile, 33-66 %
warm-up route, 66-100 % measured; without one 0-50 % and 50-100 %. The bar stays on screen in the
loading waits; the overlay says "(warm-up, not measured)" during the warm-up and "measured, don't
touch the game" only in the measured part. The stamp is written complete when the warm-up's route
played and drained and the game closed (or the cache grew), else partial.
"On screen" means the launcher window, the console and the summary; the progress overlay on the
game window shows the phase only.

**Warm marks.** The reference family records a finished first-start preload as a file named by the
executable's BLAKE3 prefix in `<layer home>/warmed` (`warm_marks`; for the `play` profiles
`{home}/localappdata/victory/warmed`, the port's `VICTORY_HOME`). Marks in the harness home's
earlier folder, `{home}/warmed` (`old_warm_marks`, before the home moved on 2026-12-04), still count, read only. The tool
runs the layer with its own home, so a
fresh tool home has no mark: the user's own layer home (`user_warm_marks`, read only) counts too
(note "warm mark found in the user's own layer home"). With no mark in any, the cache is stale
with the note and message "warm mark missing", not "made by another layer build".

**Preload marks (Arbor-mix locked builds).** A locked Arbor-mix build (`victory-locked`) preloads every
pipeline before its window, 10 to 30 minutes, unless `<VICTORY_HOME>/preloaded/<key>` says it already
did (Arbor-mix 350fbe0, `apps/victory/src/play.rs` `forced_preload`). `<key>` is the first 16 hex digits
of BLAKE3 over the exe's bytes, the title's folder (the game exe canonicalized, `\\?\` removed, its
parent) and the pipeline book's path (`<VICTORY_CACHE_DIR>/pipelines/known-pipelines.bin`), each as
raw path bytes; the file holds the book's size in bytes. The preload is skipped while the book's size
stays within 10 % below and 2 % above that number. The profile's `preload_marks` and
`preload_mark_key = "exe-title-book"` make Bench compute the same key: a mark that matches is a finished
preload of this exe into this cache (`warm`, even when the harness stamp says an earlier warm-up was cut
short), no mark or an outdated one is `partial` with "The port preloads its shaders when it starts (10 to
30 minutes)" and the book's growth. The evidence has `preload_mark_for_this_exe` (`match`, `missing`,
`outdated`, `unknown` without a game exe), `preload_mark_book_bytes` and `pipeline_book_bytes`. Checked
on the owner's mark from a 19.8 minute preload: same key, same size. Its `warmed` marks are not checked:
Arbor writes them only for the warm-up restart, which needs frame generation, which no locked build
has. A plain Arbor-mix build (`victory`) has no forced preload and uses the reference's `warmed` marks.

**Ports that keep no compiled pipelines.** HITMAN-V7 is launched with `VICTORY_LIBRARY_SAVE=0` (as its
`Play-V7.cmd`), so it never writes `host-pipelines.bin`; its profile says `compiled_kept = false`, and a
cache with the book and no library is judged by the stamp and the listing, not called `stale`. The
other ports' checks match what they write (2026-12-05, source and the owner's cache folders): Darner,
longroad and ReVIctory write no first-start mark with Bench's cache, and the listing and the stamp
decide; mandy/leonida now has the reference layout's `[shader_cache]` (book and `host-pipelines.bin`,
always saved).

**Cache and home per port.** The shader cache and the layer home belong to one port build, not to a
profile: two ports detected as the same profile (kilo-nvidia and a plain Arbor-mix build are both
`victory`) used to share `<cache root>/standard` and `home-victory`, and each one's pipelines and marks
were read as the other's. A port's identity is its folder: the nearest folder above the exe that names
something (build output folders `target\release`, `bin`, `src`, `d3d12`, the user's own folder and
version-only folders are skipped; a bare `v7` stays in the name, a dotted version does not), slugged,
plus the first 8 hex digits of the SHA-256 of that folder's full path in lower case. Every exe built in
one checkout (`victory.exe`, `victory-fps.exe`, `victory-plain.exe`) is the same port; two checkouts
never are. New folders are `<scenario>-<profile>-<port>-<hash8>` and `home-<profile>-<port>-<hash8>`
(`<port>` left out when it is the profile's id).

Existing folders are kept, never moved or renamed. The first time a port is resolved, Bench decides
once and records it in `<cache root>/port-folders.json` (`gtavi-bench/port-folders/1`: per
`<profile>/<port>-<hash8>` the cache and home folder names, `how` (`legacy` or `new`), `why` and the
time; no path). The profile's old pair (`<scenario>` and `home-victory` for `victory`,
`<scenario>-<profile>` and `home-<profile>` for the others) goes to the port that made it: the port of
the earliest run of that profile in the output folder (same exe SHA-256, or the run folder named after
the port), or, with no such run, the first port that comes. Every other port of that profile gets new
folders, and starts cold. Each run's events have `cache-folders` (`port`, `cache`, `home`, `how`,
`why`), and the launcher's warm/cold state, **Warm shaders and run**, the play-cache seed and the
old-caches list use the same folders. On the owner's PC this keeps kilo-nvidia in `standard` and
`home-victory`, Arbor's locked build in `standard-victory-locked` and `home-victory-locked`, and every
other port in its own pair, and gives the plain Arbor-mix build new folders. The Arbor pipelines and
stamp already written into `standard` stay there: kilo-nvidia's next run sees another build's stamp,
calls the cache `stale`, and **Warm shaders and run** warms it again. Nothing is deleted.

A build whose settings are compiled in (`[upscaling] fixed_by_build`: Arbor-mix's locked releases,
whose fps and pw exes sit side by side in one folder) is a port per exe since 1.0.16: its id is the
exe's name, slugged, plus the first 8 hex digits of the SHA-256 of the exe's full path in lower case
(`standard-victory-locked-arbor-mix-pw-v1-0-1-<hash8>`). The pair its folder's builds shared before goes
to the build whose stamp is in that cache (`how` = `claimed`; the old entry gets `claimed_by`); the
others get new folders. Such a build's cache is judged by its build alone, never by the preset's
settings, which it never takes: a finished warm-up stays warm whatever preset the next run picks
(before 1.0.16 another preset read it `stale`, and Run was refused until it was warmed again).

**During the run.** Where the profile names a compile source (reference family: the 5 s stats
line's `(<n> being made)`, the number of pipelines compiling at that moment; assumed but
unverified for the other VIctory-derived families), the report counts, per segment, the stats lines
ending inside it, how many showed compiles, and the largest number at once. Any compile in a
measured segment raises `SHADERS_COMPILED_DURING_MEASUREMENT` (warn) for that segment and a
prominent warning at the top of the summary. Without a source the count is `not_measured`.

**Shaders first used in the measured pass (1.0.17).** Every VIctory-family port logs an INFO line
"shader translated stage=... hash=..." the first time a shader is used in the process, whether it
was translated then or read from the cache (Arbor-mix, Darner, HITMAN-V7, longroad, mandy, MiniVI
and ReVIctory print it, read in their source; seen in Arbor-mix's play log). The report counts
those lines inside each measured segment (`shader_cache.measured_pass_shaders`: total, the whole
run, per segment) and the run's events carry the same count (`measured-pass-shaders`). A count
above 0 in a segment is the warning `SHADERS_TRANSLATED_DURING_MEASUREMENT` on that segment, with
its reason; never a verdict. A port that prints no such line gives `not_measured`.

The report's `shader_cache` section holds `before_run` (state and evidence, recorded by the
harness at launch), `warmup_pass_before`, `this_run_is_warmup`, and `compiles.per_segment`.

## Shader pre-warm

The owner approved the recommendations of the GTAVI research note `analysis/gtavi-bench-prewarm-20261204.md` on 2026-12-04 ("alright go ahead"). A cold cache no longer has to compile the route's pipelines in the world. The layer precompiles them before its window, from a pipeline list that an earlier Bench run of the same layer recorded. The decisions are in `bench_core::prewarm`. The runner's side is in `app/src-tauri/src/prewarmrun.rs`. A profile opts in with a `[prewarm]` table. `[prewarm] enabled = false` in config.toml turns everything below off.

**Seed (A).** Before the first pass, a cache that is not warm and has no pipeline book of its own is seeded.

- **What is copied.** The translator-independent list files are copied from the same profile's most recent previous Bench cache: `pipelines/known-pipelines.bin`, `known-shaders.bin`, `early-pipelines.txt`, `slow-pipelines.txt` and `static-samplers.txt`. `shaders/` is copied too when its translator matches this executable (rule F below). Compiled pipelines (`host-pipelines.*`) are never copied.
- **Where it may come from.** A candidate needs a GTAVI-Bench stamp of the same profile and a book. Candidates are looked for in:
  - the cache root's folders;
  - the tool's registry `<tool home>/cache/cache-registry.json` (every cache a run stamped);
  - `[prewarm] seed_from`.
- **Never a source.** This Bench-to-Bench seed never reads the owner's own caches: `%LOCALAPPDATA%\victory`, `\revictory`, `\leonida`, `\<prefix>` and anything under `GTAVI-owner-layers`. Copying the owner's play cache is a separate step with its own rules ("Seed from the play cache" below), which runs first.
- **Choice.** The newest stamp wins; ties go to the longer used list.
- **Off.** `[prewarm] seed = false` in config.toml (1.0.25; default true) turns this Bench-to-Bench seed off: no candidate is looked for, `prewarm-plan` says why (`seed.why`), and nothing is copied. The plan line that offers such a seed names the key. `[prewarm] play_seed` (the owner's play cache) is a separate key and keeps its meaning.
- **Records.** The copy goes to temporary names first and never overwrites or deletes anything. It writes `.gtavi-bench-seed.json` (source, files, the source stamp's provenance) at the cache root. The run's events record `prewarm-plan` (every candidate and why it was taken or not) and `prewarm-seed` (files, bytes, seconds, or the error). The same records go into run.json `prewarm` and the report's `shader_cache.prewarm`.

**Preload limits (1.0.12).** A port's own preload must never take the whole PC (2026-12-05: Arbor-mix's preload, 23 pipeline processes on a 24-thread PC at normal priority, froze the desktop). Every launch (bench-core `preloadcap`):

- **Jobs.** The profile's `[launch] preload_jobs_env` (`{P}_PRELOAD_JOBS` for the `play` family and the renamed forks; empty for MiniVI, whose preload has no switch) is set to half the logical processors, at least 2, after the scrub. Advanced settings "Preload jobs" (`[prewarm] preload_jobs`, `--preload-jobs`) wins; else the user's own value of that variable in Bench's environment is kept; else the automatic value. The ports' switches that also act in game (`{P}_PIPELINE_WORKERS`, `{P}_TRANSLATE_JOBS`) are never touched: they would change the measurement.
- **Priority.** The port starts below normal (its children inherit it: the preload and its worker processes), and the pre-launch commands run below normal. The port goes back to normal at the measured pass's t0 (the measured part of "Warm shaders and run", or a plain measured run), so measured shots run at normal priority as before; a "Warm up shaders" pass stays below normal. Bench's sampler threads run above normal.
- **Time left.** The pipeline step's expected length is scaled by the earlier preload's processes over the capped ones (`shadertotals::Expect::scale_pipelines_to`; a record without them counts as the logical processors less one, the ports' default).
- **Processor limit (1.0.13).** A hard cap on the Windows Job object (`JOBOBJECT_CPU_RATE_CONTROL_INFORMATION`, `JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP`), rate = preload jobs / logical processors (half by default; the same setting as the jobs), so it holds every child process too (the driver's compile processes, a port's `preload`/`warm` children), with or without a jobs switch. It is set before the process runs (`winproc::launch_capped`) on each pre-launch command and on the port, and lifted when the port's game window opens (`Launched::set_cpu_rate(None)`, event `cpu-limit-lifted`); `to_normal_priority` checks again at the measured pass's t0. Nothing of it is left in the warm-up route or the measured pass (no affinity is ever changed). When Windows refuses it (a nested Job, an old Windows) the run goes on below normal priority only, with a warning `CPU_LIMIT_NOT_SET` (never a refusal). Plan line: "processor limit: ...".

**No full preload (1.0.13).** Owner, 2026-12-05: "for all layers: never build all shaders ... prefer doing a warmup run ingame ... prefer building the shaders we want first if possible". No port builds its whole pipeline book through Bench:

- The opt-in full preload is retired: `[prewarm.full]` tables are gone from the profiles and never read (`Spec::from_profile_with` ignores its flag); the launcher's "Precompile every shader of the game first" is gone; `--full-preload` is accepted, hidden and ignored with a line; `[prewarm] full_preload` in config.toml (or an old saved setting) is read and ignored, with a plan line saying it is retired.
- Ports that preload by themselves are stopped by their own switch or mark. Arbor-mix's locked builds (`victory-locked`): `play.rs forced_preload` runs `preload` (every shader, then **every** pipeline of the book: `warm::run(used = false)`, no used list; 85,882 pipelines, about 38 min on 2026-12-05) unless `{P}_HOME/preloaded/<key>` holds `m` with `m - m/10 <= book bytes <= m + m/50`, checked at every start. With `[shader_cache] write_preload_mark = true`, Bench writes that mark before every launch (`bench_win::shadercache::write_arbor_preload_mark`) in its own home for the port, holding the book's size now ("<n>\r\n", as the port writes it), so a book that grew during the last warm-up never makes the next start preload. It refuses any folder under the user's own data (`%LOCALAPPDATA%\victory`, `\<prefix>`, `GTAVI-owner-layers`). A record `<key>.gtavi-bench.json` beside it says Bench wrote it: such a mark is never taken as a finished preload (`PreloadMark::by_bench`), and with `write_preload_mark` a missing or outdated mark no longer makes the cache "partial: the port preloads first". The plan only reads the mark (line "the port's own full preload is skipped: ..."); a mark that can't be written is a warning `PORT_PRELOAD_NOT_SKIPPED`, and the processor limit still holds the preload. NVIctory's `play` opens a precompile dialog before its window unless `{P}_SKIP_WARM_DIALOG=1` (read from the environment before `prepare`): set in `victory.toml` `[launch.env]`.
- Wanted shaders first: the used-list preloads stay (`[prewarm.used]` for `victory`, guarded by `used_min` 1000; `warm --used` for HITMAN-V7, ReVIctory, mandy and jaxe, which take only the used list and never fall back to the book). Arbor-mix's own `preload` has no used-list mode; its locked builds' route pipelines are made by the in-game warm-up route.

**No whole-game translation (1.0.17).** The same order covers translating every shader of the game before the launch (about 25,770 shaders, 2 to 2.5 min of every processor, under the processor limit): no profile runs it any more.

- **Why it is safe.** Every VIctory-family port translates a shader on its first use: its pipeline code asks `shader_cache` for the host shader, whose `cached()` translates on a miss and stores the result (kilo-nvidia, Arbor-mix, Darner, longroad, MiniVI, HITMAN-V7, ReVIctory, mandy/jaxe, read in each one's source). A missing translation only delays that pipeline; while it is made, its draws are dropped (the stats line's "being made"). The in-game warm-up route therefore translates the shaders it uses and makes the pipelines it uses.
- **What was removed.** The `shaders <game folder>` pre-launch command of `victory`, Darner, longroad, MiniVI, HITMAN-V7, ReVIctory, mandy and jaxe. `victory`'s `[prewarm.used]` path no longer lets `play` preload (its `preload` translates the whole game first, kilo-nvidia `main.rs`): it runs `warm --used`, which translates only the shaders of the used pipelines (`warm.rs` `use_translations`). A profile that still names a `shaders` command (an old or user profile) has it dropped when read (`prewarm::translates_whole_game`, the plan's `retired` list); no profile may run it, and there is no opt-in.
- **What stays.** `warm --used` (HITMAN-V7, ReVIctory, mandy, jaxe, and `victory` with a used list of 1000): only the pipelines earlier runs drew with, and their shaders. Without a book nothing runs before the game (event `prewarm-commands` `skipped`, plan path `in-game`).
- **Cache verdicts.** `classify` reads the stamp, the compiled pipelines and the warm-up block, never the count of translated shaders, so a cache is still `warm` after an in-game warm-up and a cold cache still asks for one (or `--no-warmup`).
- **Time left.** A launch with nothing to run before the game plans no precompile step (the bar has two parts). The learned warm-up length prefers warm-ups recorded since 1.0.17 (`translated_in_game`); older ones (made after a pre-launch translation) get 20 s more settle (`warmstats::IN_GAME_TRANSLATION_ALLOWANCE_S`).
- **The measured-pass count.** See "During the run": shaders first used in the measured pass are counted and warned about.

**Letting the layer preload (A, D).** These launch changes apply only to a cache that is not warm; a warm cache keeps the old launch.

| Profile | Mode | Launch change | Why |
| --- | --- | --- | --- |
| `victory` | `commands` | Nothing before the launch on a cold cache (1.0.17: its `shaders <game folder>` command is gone); the restart key stays, so `play` preloads nothing, and the warm-up route translates the shaders and makes the pipelines it uses. `[prewarm.used]`: when the cache holds the book, a used list (`early-pipelines.txt`) of at least 1000 pipelines and no compiled pipelines, `warm --used` runs before the launch with the launch's `--set` pairs in its environment (`launch_set_env`; `warm` takes `play`'s other defaults itself): only the used pipelines and their shaders. The `prewarm-plan` event's `path` says which (`in-game`, `warm-used`, `none`) and why | kilo-nvidia and VIctory-NVIDIA. Before 1.0.17 the used path let `play`'s own preload run, which translates the whole game first (`main.rs` `preload`). With a used list under 1000 nothing runs before the game. Gated by `requires_exe_string` "has no pipelines made for this version": Broadside-RT, also detected as `victory`, lacks it and keeps the old launch. |
| `darner` | `commands` | Nothing before the launch (1.0.17: its `shaders <game folder>` command is gone); the restart key stays | Darner's `play` translates a shader on its first use (`darner-gpu` `pipeline.rs` asks `shader_cache`), so the warm-up route translates what it uses. Not `play`'s first-start preload: with `DARNER_FIRST_START_PRELOAD=1` and a book without made pipelines `play` runs `darner preload <game> --all` (`preload_ui.rs`), every pipeline of the book: Bench 0.5.23 run 20261204-174101 had 76,631 to make from a play-seeded book of 88,825, about 50 min at 25/s. That preload is never asked (1.0.13: `DARNER_FIRST_START_PRELOAD` is never set; without it `preload_needed` preloads nothing). |
| `longroad` | `commands` | Nothing before the launch (1.0.17: its `shaders <game folder>` command, with `LONGROAD_EARLY_DEPTH=1`, is gone); the restart key stays | The warm-up route translates the shaders and makes the about 2,400 pipelines it uses. Its full preload (`LONGROAD_PRELOAD=1`: every shader, then all 83,553 pipelines ever recorded, about 35 min, then the library) is never asked (1.0.13). |
| `minivi` | `commands` | Nothing before the launch (1.0.17: its `shaders <game folder>` command and the four `play` defaults it needed are gone); the restart key stays | The warm-up route translates the shaders and makes the pipelines it uses (MiniVI's `pipeline.rs` asks `shader_cache` on a miss). Its full preload (`VICTORY_PRELOAD=1`: shaders, every known pipeline, then the library) is never asked (1.0.13). No `warmed` mark under Bench (written only by its warm-up restart, which needs frame generation): the listing and the stamp decide. |
| `victory-locked` | none | its preload mark written in Bench's home before every launch (`write_preload_mark`), so `forced_preload` (the whole book) is skipped; no pre-launch command (a locked build takes only `play`, `preload`, `warm`, `get-dlss`, `get-d3d12`) | Arbor-mix's release exes (1.0.13, "No full preload" above). The in-game warm-up route makes the pipelines it uses. | `{P}_PIPELINE_BOOK=1` on every launch; `warm --used` before the quiet gate (1.0.17: the `shaders <game folder>` before it is gone) | The commands use exactly the launch's environment and folder. `warm --used` is skipped without a book. |

Other forks keep the old behaviour, because an absent key turns on their own first-start behaviour or was not verified: orig, VIctory-INTEL, sixmoon, miranda, Whiplash, blackbebec and jaxe-amd. For the commands, each one's output goes to `prewarm-<n>-<name>.txt` in the run folder, with events `prewarm-command-start` and `prewarm-command`. They have no time limit (`[prewarm] preload_max_s` is retired: read and ignored); the tool ends a command it started on Cancel.

**The wait and its status.** While the layer's own preload runs, the window wait goes on with no limit. The whole-run watchdog allows it 6 hours (it only catches a call that never returns).

- **Progress.** The runner reads the layer's console lines (stdout.txt) into `PreloadWatch`. A preload has sub-steps (`[prewarm] steps`; the play and explicit preloads of the VIctory family: translating the shaders, making the pipelines, filling the pipeline library; a `shaders` command translates only, `warm` makes pipelines). Each sub-step's share of the bar is its expected length from this layer's previous preload (`shader-totals.json`: translation seconds, pipeline seconds scaled by the pipelines to make this time, library seconds), else a fixed split favouring the pipelines (0.25/0.65/0.10). The steps done are frozen, so the bar never goes back; the translation's final line starts the next sub-step at once. Pipelines made are counted from the layer's "N of M, S s" lines (every 1000) and, between them, from the lines added to the cache's `pipelines/warm-done.txt` (one per pipeline, read about once a second); the step's time left is from the rate over the last 2 min. A sub-step is never at 100 % and the time left never "0 s" while a later one is to come; with a later sub-step of unknown length the time left reads "time left unknown". The step line always shows its own time: "Making pipelines: 41,200 of 83,553 (part 2 of 3) · 2:35 so far · about 2:50 left". The shader total shown is this layer's own (translated, from its last final line) where known, and a count above the expected total reads "N so far, the last ones", never N of a smaller total.
- **Preload windows.** A port's preload may show a progress window of its own before the game window: Darner's (`preload_ui.rs`, class `DarnerPreload`, 600x262). The profile names those classes (`[launch] preload_window_classes`); they are never taken as the game window (`winproc::game_window_with`). A preload that prints only on stdout, with no plan or window to foresee it, is known by its lines, read from the launch on for every port (`prewarm.rs`; no profile key), and the window wait has no limit while they show a preload running (Arbor-mix's locked builds: "FIRST START: this build preloads its shaders", "NEW VERSION: ...", "PRELOADING AGAIN: ...", "step 1 of 3: translating shaders"). While one is up the window wait stays in the precompile step with no limit (event `preload-window`), its lines are read even when no plan expected a preload, and the title wait starts only when the real game window appears. Bench 0.5.23 (run 20261204-174101) took Darner's preload window for the game window 4.8 s after the launch: `preload-end` "window", the overlay on the small window in the middle of the desktop and "Waiting for the title screen" for the whole preload.
- **The overlay only on the game's picture.** The overlay attaches only to a window that is the game's picture (`winproc::not_the_game_picture`): not a helper or preload class, shown, not minimised and at least 480x270 inside. Otherwise it is not shown (event `overlay` `not shown` with the reason) and the progress is in the launcher only.
- **Display.** The launcher and status show "PRECOMPILING SHADERS", "Precompiling shaders before the game starts: N % · about X left", a bar and the step. TOTAL TIME LEFT ends with "- Precompiling…" (`WaitKind::Precompile`). It counts the preload's own estimate, or `[overlay] typical_preload_s` (300 s) until the pace is known. The overlay itself is not shown, because there is no window yet.
- **Events.** `preload-start`, `preload-phase` and `preload-end` (outcome `ok`, `stopped`, `did_not_start`, or `window` when the window came first, with seconds). run.json `prewarm.preload` holds seconds, translation seconds, shaders, pipelines to warm and made, and warm and library seconds.
- **Loading.** The report's loading phase "launch to window" includes the preload. Subtract `prewarm.preload.seconds` to compare with a launch without one.

**No separate warm-up pass (B).** By default (`[prewarm] skip_warmup = "route"`), the warm-up pass is skipped for a cold cache when the seeded list's provenance covers the route. The provenance is the source stamp's `book` block, and it covers the route when:

- `route_complete` is true;
- the list was written for the same game executable (SHA-256);
- the used list has at least 1000 lines.

Two other settings exist. `"always"` skips the warm-up whenever a list was seeded; it is meant for a cold-launch test. `"never"` keeps the warm-up pass. An explicit Warm up first always runs it. If the seed copy fails, the warm-up pass runs after all.

Every stamp now carries a `book` block: `route_complete` (the pass ended without failure after t0), the game executable's SHA-256, `early_lines`, `warmup_pass`, `run_folder` and `seeded_from`. Older stamps have none, so they never count as covering the route.

A run that skipped the warm-up because the layer precompiled gets the info flag `SHADER_CACHE_PRELOADED` instead of `SHADER_CACHE_NOT_WARM`. This needs the preload's outcome `ok`, or every pre-launch command `ok`. Pipelines outside the list may still compile in the world; the per-segment compiles show them.

**Translator rule (F).** The rule applies to VIctory-family caches only (`[shader_cache] kind = "victory-pipelines"`).

- **Why it is safe.** The translated shaders and compiled pipelines are keyed by the translator id, a BLAKE3 of the translator's sources that is embedded in the executable as 64 hex characters. A cache made by another executable with the same translator stays valid. The layer itself never clears a named cache, so this rule only changes the classification.
- **The rule.** `classify` still says `stale` for another executable; the rule then turns it `warm` when:
  - the only cause is the build;
  - the settings match;
  - compiled pipelines exist;
  - the translator matches.
- **How the translator is matched.** By the cache's `translator.txt` id when present (it is not written in Bench caches). Otherwise, the stamp's `translator_tokens` (the 64-hex tokens of the executable that wrote it) must equal the new executable's.
- **Evidence.** It is recorded in `evidence.translator_match`.
- **Limit.** A token set that misses the id, because it sits next to other hex characters in the binary, gives `unknown` or `mismatch`, never a false warm, unless the only 64-hex literals left are constant across builds. A wrong `warm` would show as compiles in the world.

## Seed from the play cache

The owner, 2026-12-04, on "Shaders are not warmed up for this layer yet" for a layer played daily: "Yes, build it". A Bench cache that is cold, stale or partial is first seeded by copying the owner's own play cache for the same layer. Pure decisions are in `bench_core::playseed`, the read-only listing and the copy in `bench_win::shadercache` (`play_files`, `copy_play_seed`), the offer and the seed in `app/src-tauri/src/prewarmrun.rs` (`play_offer`, `seed_from_play`).

- **Where.** The profile names the places as data, `[shader_cache.play_cache] candidates`, in order; the first holding a pipeline book or compiled pipelines is taken. `{env:NAME}` is the tool's own environment (skipped when unset), plus `{localappdata}` and `{layer}`. VIctory family (`adapters/victory.toml`; kilo-nvidia `crates/victory-core/src/config.rs`): `{P}_CACHE_DIR`, `{P}_HOME/cache`, `%LOCALAPPDATA%\{p}\cache`. Renamed forks (`adapters/victory-renamed.toml`): the same plus the owner-built copy's `GTAVI-owner-layers\{p}\home\cache` (owner-layers/README.md: Darner, longroad) before the default. Never a source: the Bench cache itself, anything under the tool's cache root, a folder holding the Bench cache. Other profiles have no table and are not seeded.
- **What.** With the same shader translator (`translator.txt` against the executable's 64-hex tokens, rule F), `copy` (default `pipelines`, `shaders`, `translator.txt`): the book, used lists, compiled pipelines (`host-pipelines.*`, `adapters/<gpu>/`), translated shaders. Never CPU mirrors, physical pages, logs or crash files, nor `*.lock`. Otherwise, or when the translator is unknown, only the translator-independent list (`book_only`, the five files of the Bench seed); this build recompiles from it, and the notice says another layer build made them.
- **Read only.** Every source file is opened read-only with read, write and delete sharing, so a running layer is never blocked; nothing in the play cache is written, renamed, locked or deleted. A file that cannot be read, or whose size or time changed while it was read, is left out and named in the record.
- **Into place.** The copy goes to `<cache>.play-seed-part` beside the Bench cache, gets its stamp, and is renamed into place; a Bench cache already there (not warm) is moved to `<cache>.play-seed-old` first and removed after. A cancelled or failed copy removes its own folder and leaves the Bench cache as it was, so a half copy never looks warm.
- **When.** Only a cold, stale or partial cache; never a warm one (runs start from a known state), and never again from a play cache whose signature (files, bytes, newest time) has not changed since it was copied. The launcher offers it (`check_shader_cache` returns `play`: source, files, bytes, same build) and copies on **Copy from play cache**, on Run and on Warm up shaders, with `play-seed-progress` events. `runner::start` seeds too before the warm-up decision (the CLI), recorded in the `warmup-decision` event's `play_seed`. `[prewarm] play_seed = false` turns it off. Tests never read the user's play caches (`TestOptions::real_play_caches` is off; `play_env` gives them a fake environment).
- **Stamp.** The Bench stamp for this layer build and these settings, with `seeded_only: true` and `seeded_from`: `kind: "play"`, source, template, `what` (`all` or `book`), translator match, layer exe SHA-256, files, bytes, seconds, skipped files, the source signature and the route coverage. The first run that writes its own stamp drops `seeded_only` and keeps `seeded_from`, so every later report still says where the cache came from (`shader_cache.before_run.evidence.seeded_from`).
- **Route coverage.** The route's used list is the `early-pipelines.txt` of a Bench cache whose stamp says a run finished the route for this game executable (same profile first, then newest; read before the copy, since the target may be the one replaced). Coverage is the share of its lines in the play cache's `early-pipelines.txt`. Without such a list the coverage is unknown.
- **Classification.** A `seeded_only` cache reads `warm` ("Shaders copied from your play cache") when everything was copied and the coverage is at least 98 % (`ROUTE_COVERED_MIN`), and `partial` otherwise ("about N % of the route", or another layer build), so the existing forced warm-up tops it up. The translator rule never lifts such a partial cache to warm. A list-only seed whose list covers the route skips the warm-up pass (rule B): the layer precompiles from it before the game.
- **Limits.** Pipelines depend on the settings the owner played with, which the tool cannot read; the coverage check uses the title's pipeline keys, not the settings. A file the layer rewrites in place at the moment it is read could be torn if its size and time do not change; the layer validates its own library when it loads it.

## Video

`crates/bench-win/src/video.rs`. The run records the game's own window, found by its HWND at
launch, with Windows Graphics Capture (never the desktop; no focus change, no input; the cursor is
left out and the yellow capture border is turned off where Windows allows it). It is off by default:
the launcher's "Record a video of the game window" checkbox (CLI `--video`) records one run, and
`[video] enabled = true` in the tool config records every run (how an unattended harness asks for it).
The per-shot stills and the contact sheet come from the stills worker (`bench-win` `stills`), independent of the video: full-resolution grabs of the game window in the middle of each measured segment and 1.5 s before its end. A grab waits up to 4 s for a fresh compositor frame; when the game stalls it keeps asking until the shot's end plus 2 s (`LATE_GRACE_S`) and takes the first fresh frame (`method` `late`, with `delay_s`), else the window's held picture, the last frame the game presented (`held`); `stills.json` records each still's method, delay and attempts. A picture taken after the shot's end is saved but not judged by the picture check. A shot still without any picture from the window is taken from the run's video once the recorder has finished it (the frame at the scheduled time, Media Foundation's decoder; `method` `video`); a shot left without a picture gets a `still-missing` event with both reasons. A hidden window is not recorded (`VIDEO_MISSING` says why); a minimized one is put back by the window guard (below), and a capture that finds it minimized waits up to 1 s for that before it gives up.

- **Capture thread:** at each tick of a fixed clock (`[video] fps`, default 10) it takes the newest
  compositor frame, copies the client area, and the D3D11 video processor scales it (aspect kept,
  at most `[video] max_width` wide, default 1280) and converts it to NV12 on the GPU; about 1.4 MB a
  frame is read back. A window that did not change sends no frame: the last one is repeated, so the
  video has one frame per tick and video time = harness time - `start_epoch`.
- **Encoder thread:** Windows' own Media Foundation H.264 encoder (software, so no GPU encoder session
  is taken from the game) into `video.mp4` through the sink writer; no bundled ffmpeg or other binary.
  Frames wait in a queue of 4; when it is full the frame is dropped and counted, never waited for.
- **Cost:** run.json `video.recorder` records the capture and encoder threads' CPU, the encoder's
  worker threads and the graphics driver's threads started for it (by thread start module; shared
  thread-pool threads are not counted), their share of one core over the recording, the frames
  written, dropped and captured. Above `[video] cost_high_core_share` (default 0.25) or over 5 %
  dropped frames: `VIDEO_COST_HIGH`. Measured on the private-desktop test (window-DC source, which
  costs more than Windows Graphics Capture's GPU copy; encoder at its fastest setting): 624x320
  at 10 fps about 8 % of one core, 1280x728 at 10 fps about 19 % (of which the encoder's workers
  14 %), no dropped frames.
- **Markers and stills:** `video-markers.json` lists every marker of `markers.jsonl` with its video
  time, and per shot the start, middle and end of its measured segment. One still per shot is kept
  at the middle of its measured segment (`stills/<shot-id>.jpg`, WIC JPEG) and `stills/contact.jpg`
  shows them all with the shot names; both are written after the game has closed.
- **Not in the video:** the progress overlay is a separate window, so it is not captured; its
  lines are not burned into the frames either (not implemented, to keep the per-frame cost at a
  copy).
- **Tests:** Windows Graphics Capture refuses a window on a desktop that is not shown, and no test
  window may appear on the user's desktop, so the test (`crates/bench-win/tests/video_desktop.rs`)
  records a painting fake game on a private desktop through the recorder's test-only window-DC
  source (GDI BitBlt of the client area) and checks everything after the capture: the GPU scale and
  conversion, the encoder, the frame count (+-10 %), decoding with Media Foundation's source reader,
  the stills, the contact sheet and the cost accounting. The capture call itself is checked on the
  first real run (its `recorder` event and run.json `video`).

### Window guard: pictures even if the game window gets minimized

`crates/bench-win/src/winguard.rs` (owner, 2026-12-04: "i want pictures even if minimized, it's
crucial"). Windows stops composing a minimized window, so Windows Graphics Capture gets no new frame
from it: the stills, the PortWatch evidence picture, the hero and backdrop stills and the video all
need it drawn. A covered window is still composed and captures fine, so the window only has to stay
restored, never in front. Once the real game window is identified (never a preload or helper
window) and sent to the back, the run starts a guard on its own thread:

- **Minimizing is blocked.** `WS_MINIMIZEBOX` is taken out of the window's style (no minimize
  button, no Minimize in its system menu, the taskbar does not minimize it). It is given back before
  the game is asked to close, on cancel and error too; a panic gives it back as the guard is dropped,
  and the fatal-error handler calls `winguard::put_all_back` (bounded to 1 s). Only the box is given
  back: other style changes the port made meanwhile (its own borderless switch) stay. A port that
  sets its style again loses the box again at the next check.
- **A minimized window is put back.** Win+D, Win+M and "minimize all" still minimize it. Every
  250 ms the guard checks `IsIconic`; a minimized window gets `ShowWindowAsync(SW_SHOWNOACTIVATE)`
  then `SetWindowPos(HWND_BOTTOM, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_ASYNCWINDOWPOS)`:
  it comes back behind every other window (as at launch), never on top of the owner's work and never
  with focus. No `SetForegroundWindow`, no input, no move. When every other window is minimized too,
  the restored game is the one visible window on the desktop: that is the price of the pictures.
- **Events and flags.** `window-guard` (minimize blocked or not), `window-minimized` (with
  `will_restore`), `window-restored` (with `minimized_t`, `minimized_s` and `by`: bench, or not
  bench when the user or the port restored it) and `window-guard-end`. A measured shot that overlaps
  a minimized span is flagged `WINDOW_MINIMIZED_RESTORED` (warn: its stills and video frames from
  that time may be stale) or, when the window was never put back, `WINDOW_MINIMIZED` (invalid, on
  the shot).
- **Captures wait.** The recorder's start and the full-resolution grabs (PortWatch evidence, the
  shot stills) wait up to 1 s (`winguard::RESTORE_WAIT`) for a minimized window to be put back,
  then capture; the error stays only if it is still minimized after that.
- **No blocking calls on the run thread.** Restoring is asynchronous (posted to the game's window
  thread). A style change waits for the game's window thread, so it runs on the guard's thread; the
  run waits at most 2 s for the box to be given back and leaves a guard that does not answer.
- **Exclusive fullscreen.** Restoring a minimized exclusive-fullscreen window without activating it
  brings back neither the mode nor the picture and may switch display modes, so such a window would
  be left minimized and only recorded (`will_restore: false`). No supported port runs exclusive
  fullscreen: a read-only source survey on 2026-12-04 found no `SetFullscreenState(TRUE)`, no
  `DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH` and no `VK_EXT_full_screen_exclusive` in any port; their
  "fullscreen" switches (`VICTORY_FULLSCREEN`, `DARNER_FULLSCREEN`, `LEONIDA_FULLSCREEN`, ...) make a
  borderless popup window over a windowed flip-model swap chain. Presets allow only `windowed` and
  `borderless`; a preset or override asking for exclusive fullscreen is refused before the run with
  "pictures and alt-tab are unreliable in exclusive fullscreen" (`defs::exclusive_fullscreen_asked`).
- **Tests:** a fake window covers the style arithmetic, the restore decision, restore without
  activation, a restore that does not take, exclusive fullscreen, the capture's wait, the fatal-error
  path and the drop path; a real never-shown window on its own message-pumping thread checks the
  style change and its return. Nothing is shown on the desktop.

## System specs, host state before the test, collectors

**System specs** (`gtavi_bench/sysinfo.py`, `python -m gtavi_bench sysinfo`), recorded once per run
as `system.json` and copied into the report's `system` section: OS name, version and build; CPU
model, cores, threads, base and maximum clock; RAM total, module count and speeds (rated and
configured; no part or serial numbers); GPUs (model, video memory, driver version); the primary display (resolution, refresh); storage
of the game and cache folders (volume free space, disk model, SSD/HDD, bus type); power plan;
hardware-accelerated GPU scheduling, Game Mode, virtualisation-based security and memory
integrity, page file. Resizable BAR is recorded as unknown (no stdlib source found). No user
names, host names, serial numbers or absolute paths are recorded. Sources are Windows registry
reads, `GlobalMemoryStatusEx`, `EnumDisplaySettings`, `powercfg` and read-only CIM queries; each
missing item is listed under `unavailable`.

**Host state before the test** (`python -m gtavi_bench pretest`), sampled for `pretest_seconds`
(default 12 s) at 1 s right before launch: available physical memory and commit headroom
(median and lowest), whole-machine CPU and busiest core, GPU 3D use and dedicated video memory in
use, each physical disk's read/write rate and queue length (named like PDH, "0 C:", with the
volume letters added when PDH gives only the number: "2" becomes "2 F:", from each fixed volume's
disk extents), and the top other processes by name only
(CPU and private working set). It goes into `host_context.before_test`, labelled secondary and
"before test", separate from the game process's metrics.

A shader warm-up pass skips both the host-state measurement and the system specs (the memory,
process and game-build gates still run): it writes no `pretest.json` or `system.json`, the report
shows them as not measured, and the total-time estimate counts no pretest seconds. Only measured
passes record them.

**Collectors** are optional plugins with a source and an interval; each one's status is in the
report's `collectors` list, and an enabled collector that delivered nothing raises
`COLLECTOR_DROPPED` (warn). Standard library and Windows APIs first; external tools are pointed
at by the user in `config.toml` and never bundled.

| Collector | Status | Measures |
|---|---|---|
| `host_state` | implemented | available memory, commit headroom, CPU (total, per core), GPU engine use, disk rates and queues (PDH counters); in `host.csv` the first collection only primes the rates (it read 100 %) and is not written |
| `process_memory` | implemented | game PID: working set, private working set, private commit, shared commit, page faults, hard faults (system process list), I/O bytes |
| `gpu_process_memory` | implemented | game PID: dedicated and shared GPU memory (PDH "GPU Process Memory") |
| `layer_frame_log` | implemented | the profile's per-frame file (readers above) or its summary lines |
| `nvidia_smi` | implemented, optional, used when installed | clocks, temperature, power (extras; GPU memory and engine use come from PDH); the user's own nvidia-smi |
| `presentmon` | implemented, optional, used only when `presentmon_path` is set (then preferred over `present_etw`; PATH is not searched since 1.0.27) | displayed presents for framegen (the user's own PresentMon; admin or Performance Log Users) |
| `present_etw` | implemented, automatic (`"auto"` default; `true`/`false` override) | the tool's own present capture when PresentMon does not run (see "Present capture"): every present of the game PID in `presents.csv`, the displayed ones as `present-trace.csv` |
| `gpu_engine` | implemented | game PID: GPU engine utilisation (PDH "GPU Engine", `Utilization Percentage`) by kind: 3D, compute, copy, video decode, video encode, busiest; `gpuengine.csv`, the first collection only primes the rates |
| `shader_compiles` | partial | from the layer's log where the profile names a source (above); no standalone collector |
| `video` | implemented | Windows Graphics Capture of the game window only, Media Foundation H.264 MP4 (see "Video") |

Loading times (`run.timeline_s`: launch to window, menu, world, t0) and per-segment process disk
I/O are reported where the run recorded them.

**Present capture.** Displayed frames (and so generated frames) need a record of every present
and its fate. The user's own PresentMon is used only when its path is set (`[collectors] presentmon_path`, the launcher's
Advanced setting); since 1.0.27 Bench does not search PATH for it (run.json `presentmon.status` `not_used`, and
the summary's one line "Displayed frames: ... (Bench's own present capture)"), since both need the same rights
(administrator or Performance Log Users) and record the same presents. When it is not used, turned off or not
started, the tool runs its own (`[collectors] present_etw`, default `"auto"`: tried on every run; `true` and `false` override): an ETW real-time session
("GTAVI-Bench presents <PID> <image>", one per Bench process since 1.0.23 so a second Bench or the test suite never stops a running run's session; at start and stop the run stops the sessions of Bench processes that no longer run (PID and image checked) and the old fixed name "GTAVI-Bench presents" only when no other GTAVI-Bench runs, never failing the run over it (run.json `present_etw.sweep`); the test suite's runs leave the capture off unless a test asks for it; started and stopped by the run, and a session that ends before the run stops it is recorded as `ended_early_at` with a warning) on the providers PresentMon uses
(Microsoft-Windows-DXGI, Microsoft-Windows-DxgKrnl and Microsoft-Windows-Win32k), filtered by event
id and then by the game PID, decoded with our own code (`bench_core::presents`, PresentMon's public
documentation as reference, none of its code).
- Model: a DXGI Present_Start/Stop pair on a thread is one present call. The kernel's
  PresentHistory, Flip, Blit, MMIOFlip and VSync events of that thread give its mode and
  scan-out time. Win32k's composition tokens (Confirmed, Retired, Discarded) follow a composed
  present to the screen. The call's present packet (DxgKrnl QueuePacket Start with `bPresent`) is
  matched with its QueuePacket Stop (same submit sequence and GPU context, any process's context)
  for the time the GPU finished the frame: `presents.csv` `ready_ms`, PresentMon's ready time.
- Fates: a present is displayed (at scan-out, or at token Confirmed for composed presents),
  discarded (failed call, occluded, replaced before scan-out, token Discarded) or unknown (no
  outcome within 2 s). `DXGI_PRESENT_TEST` calls are not presents. Modes use PresentMon's names.
- Guard: the capture checks each event layout against the system's manifests (TDH) before it
  starts. It counts as `failed` when it saw no present or no displayed present, when more than 5 %
  of presents stay unknown, or when the session lost events.
- Rights: Windows lets only administrators and members of Performance Log Users start such a
  session. The tool never asks for elevation. Without the rights the capture is skipped cleanly
  (`no_rights`, with the reason and how to enable it; in auto mode the run goes on and only the
  info flag `FG_DISPLAYED_NOT_MEASURED` says so), and an administrator can add the account to Performance Log
  Users (effective at the next sign-in).
- In run.json: `external_tools.present_etw` holds the status (`measured`, `failed`, `no_rights`,
  `disabled`, `not_needed` when PresentMon ran), the reason, the source, the counts, lost
  events, the tracker's counters and the rights check. `present_trace.source` names where the
  displayed series came from.
- In the report: `present_capture` and `presents` (see "Versioning", 1.6.0).
- The self-test reports, as information only, whether this account could start the session.

## Frame-time metrics (definitions `gtavi-bench/stats/1`)

Frame time is the interval between consecutive presents, in milliseconds.

| Field | Definition |
|---|---|
| `mean_ms` | sum of frame times / frames |
| `mean_fps` | 1000 * frames / sum of frame times |
| `median_ms`, `p1_ms` ... `p99_9_ms` | percentiles by linear interpolation between closest ranks (Hyndman and Fan type 7, numpy's default) |
| `low_1pct_fps`, `low_0_1pct_fps` | average frame rate over the slowest 1 % (0.1 %) of frames: k = ceil(n * share), at least 1; 1000 * k / (sum of the k longest frame times) |
| `hitches.ge_Xms` | frames with frame time >= X ms (X = 50, 100, 250, 1000), count and total time |
| `jitter_ms` | mean absolute difference between consecutive frame times |
| `stutter` (`stutter/1`) | a frame is a stutter when it is >= 2.0 times the median of the up to 30 frames before it **and** >= 8 ms above that median. Reported: count, per minute of measured time, and the stutters' summed excess as a share of the window |

From per-second summary lines (legacy runs), percentiles are reconstructed: each line's frames are spread along a piecewise-linear quantile function through its median, p95, p99 and longest frame. `median_ms`, `p95_ms`, `p99_ms`, `p99_9_ms`, `low_*` and `mean_*` are then approximate (`approximate_fields`); `min_ms`, `p1_ms`, `p5_ms`, `jitter_ms` and `stutter` are unavailable; `>= 50` and `>= 100` counts are exact but count frames strictly over the threshold; `>= 250` and `>= 1000` are lower bounds.

## Memory, CPU and host context

Reported per measured segment and for the run, for the exact game process (the game runs inside the layer's process, so it is labelled "combined game+layer"):

- private commit (Private Bytes), working set and private working set: median and peak, GiB;
- shared commit when measured;
- hard faults (count and rate) from the process's own counter, or `not_measured`; all page faults (soft and hard) separately as a churn signal only;
- paged-out bytes: always `not_measured`, never inferred from commit minus working set;
- GPU dedicated and shared usage for the process, separately (shared GPU memory is system RAM and may overlap the working set; never added);
- the process's GPU engine utilisation (`gpu.process_engines`, PDH "GPU Engine" of the game PID): per kind, the busiest engine of that kind; separate from the whole-card `gpu` fields that come from nvidia-smi;
- process CPU as % of all logical processors.

Machine-wide numbers (available memory, host CPU, disk busy, the layer's own memory-pressure messages) go in `host_context`, marked `secondary`: they are context, not the game's usage and never evidence of a saving.

### The PC's memory never ends a port

Bench measures memory; it does not act on it (owner, 2026-12-06). 1.0.22 to 1.0.24 ended the port
when the PC's free system commit fell under a floor; 1.0.25 removed that. A config.toml that still
sets `[memory] commit_floor_mib` loads as before and the key is ignored. Run folders from those
versions may hold a `commit-guard-stop` event, a `COMMIT_GUARD_STOP` flag and a `run.commit_guard`
block: reports made from them show the stored text and memory as they are; no new run makes them.

### Second start after an early crash

1.0.24 (`bench_core::relaunch`, `runner::run_with_relaunch`). When the port's first start of a run
ends in a crash (an exception exit code or a recorded exception) before the game world, Bench starts
it once more with the same plan and settings, in the same run folder. Never after: a close from
outside, Stop or Cancel, Bench's own close, a clean exit, a crash after the
world, or the watchdog. Once per run. The shader cache and the port's home stay as the first start
left them; the save copy and the per-run data folder are made fresh. The first start's files move to
`data\attempt-1` (never deleted, also when raw data is not kept), its events are copied into
`events.jsonl` as `attempt-event` lines with `"attempt": 1`, and every event of the second start
carries `"attempt": 2`. The second start is a full launch of its own: a new process and Job, commit
guard, CPU cap, window guard, recorder, overlay, title press (key file or pad script, written anew)
and present capture. The result carries the warning `PORT_CRASHED_RELAUNCHED` (plain words: when it
crashed, the exception, where the first log is); no number is dropped or withheld. The `relaunch`
event records whether the shader cache held any file at the first start, as a plain fact; no text
draws a conclusion from it. A second crash ends the run as before; its failure text names both
crashes. `[launch] relaunch_after_early_crash = false` turns it off. Why: on 2026-12-06 a HITMAN-V7
start stalled about 30 s while the port read about 5 GB from disk, then crashed right after its window
opened, before the title; the next start, fast, passed. It followed run order (a start after a full
completed run), not the shader cache or the Bench version; the cause is unproven.

## Validity flags

**Bench warns; it does not invalidate. Only missing data is "not measured"** (owner, 2026-12-05;
1.0.11). No flag has the `invalid` severity: every former invalid flag is a warning, shown with its
reason on the result image (a WARNING badge and legend rows, run-wide ones included), in the app
and in the HTML. No flag drops a shot or a run from the score or the averages; a shot is `valid`
when it has frame times, and the run is always `valid`. Reports made before 1.0.11 may still carry
`invalid` flags: they are read as warnings (notes), never as a reason to withhold a number.

| Code | Severity | Raised when |
|---|---|---|
| `PATH_UNSCOUTED` | warn | the whole path is unscouted (a `partial` path flags its shots instead) |
| `SHOT_UNSCOUTED` | warn (shot) | the shot's poses are placeholders |
| `CAMERA_PATH_UNAVAILABLE` | warn (shot) | a moving shot was not played (no pin and no layer player, or the tool's player refused it: a keyframe without bytes, keyframes in different sectors) |
| `SHOT_NOT_READY` | warn (shot) | a stats line inside the measured window shows under 1,000 draws a frame, or the `shot-check` as it started failed (draws, pipelines being made, a uniform picture or the loading screen's) |
| `LONG_STALL` | warn (shot) | a frame of 2 s or more falls in the measured window of a shot that was ready at its start (not a streaming shot): a real stall of the layer or game, counted in the shot's frame-time, smoothness and stutter statistics (a frame straddling the window end counts too); the shot stays valid and its card shows a STALL chip |
| `MANUAL_START` | warn | the timeline was started by hand (`start.now`) |
| `TITLE_PRESS_RETRIED` | info | the title screen needed more than one press (the first was not taken); a press sent after the title was already left is no retry, and since 1.0.16 a retry waits until the draw counts read reach `retry_s` past the press (the play log is read late) |
| `LOAD_CACHE_NOT_WARM` | info | the shader cache was not warm at launch: the run's load times and loading performance compare only with runs that started with the same cache state |
| `TITLE_GATE_MANUAL` | warn | the title screen was left, but not within `title_retry_s` of one of the tool's presses (a press by hand, or the game moved on by itself); never for a port that presses A itself (`[launch] self_title_press`), which leaves it by its own press |
| `TITLE_NOT_REACHED` | run failure | no title screen within `title_timeout_s` of the layer's first frame: no report, the run result carries the flag |
| `READY_NOT_DETECTED` | warn | the layer gives no ready signal: the timeline started after a fixed wait |
| `READY_FROM_WINDOW_TITLE` | warn | the port's log gave no draw count within `world_signal_fallback_s` of the world wait: world entry and readiness were judged by the draw counts in the game window's title |
| `PROFILE_FORCED` | warn | the layer profile was forced with the developer flag `--force-profile` instead of detected |
| `OVERLAY_VISIBLE_DURING_MEASUREMENT` | info | the progress overlay was shown on the game while measuring (effect on frame pacing not yet validated) |
| `PRESET_MISMATCH` | warn | effective settings differ from the preset |
| `SETTINGS_SKIPPED` | warn | settings the port cannot apply were left to its own default and the run went ahead (`run.warnings[].skipped` names them) |
| `PORTWATCH_NOT_MATCHED` | warn | the PortWatch checks found no settings for this port and card (an unknown card, a port made for other cards, no usable closest setting): the run used the preset's own settings and is marked closest, never exact |
| `CAMERA_NOT_PINNED`, `CAMERA_DRIFT` | warn | no verified pin: it failed before t0 (nothing is measured, the run stops; run-wide) or was lost during the path (the run stops there: that shot and every later one), or the camera moved. The pin is read back before t0 and its sites checked every 250 ms; there is no setting to measure without it |
| `SETTING_CHANGED_IN_SEGMENT` | warn | a live switch changed inside a measured segment |
| `USER_INPUT_DURING_SHOT` | warn (shot) | the input guard saw the PC's own input reach the game inside a measured segment: a key, mouse or touch input while the game window was in front, or an XInput controller that moved (layers read controllers even in the background). See [Input guard](#input-guard) |
| `WINDOW_FOCUSED_DURING_SHOT` | warn (shot) | the game window was in front at some point inside a measured segment (keys and mouse could reach the game) |
| `SEGMENT_INCOMPLETE` | warn | no frames in a measured segment / under 90 % covered |
| `WINDOW_MINIMIZED` | warn | the game window was minimized at launch (run), or minimized during a measured shot and never put back (shot): presents may be throttled |
| `WINDOW_MINIMIZED_RESTORED` | warn (shot) | the game window was minimized during a measured shot and the window guard put it back behind the other windows without activation (see [Window guard](#window-guard-pictures-even-if-the-game-window-gets-minimized)); its stills and video frames from that time may be stale |
| `CLOCK_NOT_PINNED` | warn | the game clock moved during a measured segment |
| `STREAM_NOT_SETTLED` | warn (shot) | after a far jump, the world had not finished streaming in within `[stream] timeout_s` (20 s); the shot counts and its card shows a STREAMING badge |
| `STREAM_FOCUS_NOT_SET` | warn | the streaming focus could not be pointed at the camera (no focus in the map, not found, or turned off): the world streamed around the player |
| `HUD_VISIBLE` (warn, no badge: owner 2026-12-04, listed with the flags only), `IDLE_CAMERA_ACTIVE` and `IDLE_CAMERA_NOT_ACTIVE` (info, never on the card; the map expects the idle camera off because the profile settings turn it off) | shot | picture check on the shot's stills (`image-check` event): the HUD (minimap, money) or letterbox bars (the title's idle camera). Only the game's minimap and money text count as the HUD: on-screen prompts (phone, TV, button hints) and the port's own FPS counter are not looked for, and the event's detail says so (1.0.16) |
| `IMAGE_SOFTENED` | warn | picture check, held shots only: the later stills' sharpness is below 0.7 of the first one's (the idle camera's depth of field keeps about 0.56) |
| `PROFILE_SETTINGS_NOT_SET` | warn | the title's profile settings (no idle camera, HUD off) could not be written into the run's save copy (`profile-settings` event) |
| `KEY_FILE_NOT_TAKEN` | warn | the port's play log never showed it took Bench's key file (`[launch] keys_taken_log`, Arbor-mix's locked releases: a lower-case `victory_KEYS_FILE`) within 10 s of the first press Bench would send: no press was sent and the title screen was left to the user (`key-file-not-taken` event) |
| `TITLE_PRESS_PROBE` | warn | The title-press probe ran (a developer switch, `launch --probe-title-press`): A was held a few seconds on the title screen through the key file before Bench's press, while the title's memory was read; its record is `title-press-probe.json` (`title-press-probe` event). Not a performance measurement |
| `TITLE_PRESS_PROBE_FAILED` | warn | The title-press probe measured nothing (its reason: no key file, no draw counts, the image not found, Stop, the process ended); the run went on with Bench's normal press (`title-press-probe-failed` event) |
| `MEMORY_PRESS_FAILED` | warn | Bench's own title press (a measured camera-map `title_press` entry, below) could not be made or was never seen held: nothing stays written in the port, and the port's own presses (larp: its timed pad script) passed the title screen (`title-press-memory-failed` event, with the reason) |
| `SHOT_FOV_NOT_SET` | warn (shot) | the shot asks for its own FOV (`fov_deg`) but the camera map has no `fov` entry, or the write failed (`shot-fov` event) |
| `CAMERA_STATE_DRIFT` and the map's own state flags | warn (a map entry's "invalid" is read as a warning since 1.0.11; "info" stays info) | a held camera-state value changed (rewritten), or a watch's condition held, inside a measured segment |
| `CLOCK_NOT_HELD` | warn | a shot's time of day was set but the clock read at the start or end of its window is more than 5 game minutes off the request (or start and end differ by that much); a time that could not be set is recorded in the shot's `time_of_day`, not flagged |
| `FOCUS_UNAVAILABLE` | warn | a shot with `requires: ["focus"]` (a far view whose world must stream around the camera) ran without the streaming focus (no `stream-focus` event that set it), so it measured the player's surroundings; its window is left out of the run's, the categories' and the lighting's pooled frames |
| `SEGMENT_TIMING_DEVIATION` | warn | a segment marker is more than 50 ms off its planned time |
| `FRAMES_MISSING` | warn | the layer's records stop for over 2 s inside a segment |
| `FRAME_SOURCES_DISAGREE` | warn | the Windows present events (the frame-time source) and the port's own per-frame log disagree in a measured segment: medians over max(1 ms, 5 %) or p95s over max(2 ms, 10 %) apart (`frame_time_source.cross_check`) |
| `SAMPLES_DROPPED`, `MEMORY_NOT_SAMPLED` | warn | memory sample gaps over 3 intervals / no samples |
| `HOST_NOT_QUIET` | warn | (no longer raised: nothing waits for a quiet PC; old reports keep it) no quiet window (`[gates]` disk_quiet_s, disk_busy_max_pct, max_host_cpu_pct) came within `quiet_timeout_s` (600 s by default): the test started anyway; the flag gives the CPU and disk averages over the wait (`host-not-quiet` event) |
| `HOST_LOAD`, `DISK_ACTIVITY` | warn | host CPU median over 90 %, or a volume's busy median over 50 % in a segment (the busiest disk of each sample; the host context's figure is the median over the whole measured run, so a shot's can be far higher) |
| `LAYER_MEMORY_PRESSURE` | warn | the layer reported host memory pressure (it then limits streaming) |
| `UNGRACEFUL_EXIT` | warn | the game did not exit on the close request |
| `VIDEO_MISSING` | warn | no recording, with the recorder's reason (turned off, window hidden, capture or encoder refused) |
| `VIDEO_COST_HIGH` | warn | the recorder's own CPU was above `[video] cost_high_core_share` of one core (default 0.25), or it dropped over 5 % of its frames |
| `PORTWATCH_OUTPUT_NOT_4K` | info | PortWatch: the evidence picture (the game window) is not 3840x2160; never makes a run closest by itself |
| `PORTWATCH_NO_EVIDENCE` | warn | PortWatch: no evidence picture (capture, fps reading or file missing) |
| `PORTWATCH_CLOSEST` | warn | PortWatch: the port can't run it exactly; the closest settings were used (not exact PortWatch, never ranked as one) |
| `GPU_VENDOR_OVERRIDDEN` | warn | the graphics card maker came from the hidden test override (`--gpu-vendor`, `[dev] gpu_vendor`), not the machine |
| `PORT_SWITCHES_SET` | warn | the run set some of the port's own switches (`launch --port-env`), named in the detail: the port did not run as it ships |
| `NV_SHADER_HEAP_DEFAULT` | warn | NVIDIA's shader heap for the port's executable (driver setting `0x001ABC0F`, read before Run, never changed) was below what its profile asks for (`[launch] nv_shader_heap_min_mb`; larp: 1024 MB) |
| `FRAMES_FROM_SUMMARY` | warn (shot) | 1.0.19: the port's per-frame log has no frame in a shot (the log is empty or stopped before it), so that shot's frame times come from the port's summary lines (its stats-line averages or per-second summaries): approximate; the shot keeps its numbers and its place in the score; the run's pooled frame times count only the shots with per-frame data |
| `FRAME_ROWS_SKIPPED` | warn | 1.0.19: rows of the port's per-frame log that could not be read (a frame time that is not a finite number above 0, such as NaN or inf, or a time that is not a number) were skipped and counted; before, one such row stopped the whole report |
| `PRESENT_EVENTS_GAP` | warn | 1.0.19: Bench's own present capture (Windows present events) lost events or could not trace some presents (run.json `external_tools.present_etw.warning`); its frames are kept and the gap is named |
| `CAMERA_NOT_RESTORED` | warn | 1.0.19: after the run the camera (or the clock) pin could not be fully undone in the game (event `camera-restore`, with the sites not put back); the measurement is not affected |
| `COMMIT_GUARD_STOP` | warn | only in run folders from 1.0.22 to 1.0.24 (event `commit-guard-stop`; "The PC's memory never ends a port"): read back with its stored text; no run makes it since 1.0.25 |
| `RUN_ENDED_EARLY` | warn | 1.0.25: the run ended before its path for another reason (event `run-ended-early`: the game crashed, the port's process ended or was closed from outside, a step timed out); the report is still written (`run.ended_early`: the reason first, the game's memory from the launch to the end), every shot is "not measured", and the follow-on warnings name the end as their cause; when the port crashed before the world on both starts (`PORT_CRASHED_RELAUNCHED`), this is the second start's end and its reason names both crashes; a first start followed by a second writes no report of its own |
| `PORT_CRASHED_AT_END` | warn | 1.0.26: the port crashed by itself at the end of the run (during the last shot, after it, or while Bench was closing it; from the `crash` event, else the close's `kill` record) and every shot has frame times. The run is **completed** (launcher, CLI, run.json `status: completed` with `port_ended`, report `run.port_ended`, summary.md and HTML heading "the test is complete"); the text says when ("about 1 s before the end of the last shot"), the exception in words, how much of the last shot was recorded (it is scored on what it holds) and the crash log; the raw files are kept in data/. With a shot missing, the run's failure stands as in 1.0.25. The follow-on `SEGMENT_INCOMPLETE` and `UNGRACEFUL_EXIT` texts name the crash as their cause |
| `PORT_ENDED_AT_END` | warn | 1.0.26: as `PORT_CRASHED_AT_END` for a port whose process ended at the end with no sign of a crash (exit code 0 or any other, or closed from outside) |
| `PORT_CRASHED_RELAUNCHED` | warn | 1.0.24: the port crashed before the game world on its first start and Bench started it once more; the result is from the second start (events `relaunch`, `attempt-event`; first start's files in `data\attempt-1`; "Second start after an early crash"); every number kept |
| `FSR_UNAVAILABLE`, `XESS_UNAVAILABLE` | warn / info | as `DLSS_UNAVAILABLE`, for AMD's FidelityFX upscaler and Intel's XeSS files |
| `T0_FALLBACK` | warn | no pin event; t0 = world entry + the path's pin offset |
| `WARMUP_PASS` | warn | the run was a shader warm-up pass: discarded by design |
| `SHADERS_COMPILED_DURING_MEASUREMENT` | warn | the layer reported pipelines being compiled inside a measured segment |
| `SHADERS_TRANSLATED_DURING_MEASUREMENT` | warn | the port's play log shows shaders used for the first time in the game process inside a measured segment (translated then, or read from the cache), 1.0.17 |
| `SHADER_CACHE_NOT_WARM` | warn | the cache was cold, stale or unknown before the run and no warm-up pass ran |
| `WARM_THEN_MEASURE` | info | "Warm shaders and run": the measured pass followed a shader warm-up in the same game process; its commit and working set include the warm-up's residue (`shader_cache.warm_then_measure`) |
| `SHADER_CACHE_PRELOADED` | info | the cache was not warm and no warm-up pass ran, but the layer precompiled its shaders and listed pipelines before the game started (`shader_cache.prewarm`); pipelines outside its list may still compile in the world |
| `SETTINGS_UNCONTROLLED` | warn | the layer cannot set some settings; they ran at its own defaults |
| `CAMERA_UNCONTROLLED` | warn | the profile cannot pin the camera; segments ran with the game's own camera (older run folders only: such runs are refused before the launch) |
| `LAYER_UNKNOWN`, `CAPABILITY_MISSING`, `COLLECTOR_DROPPED` | warn | no profile matched / the path needs a capability the profile lacks / an enabled collector delivered nothing |
| `CUSTOM_SETTINGS` | info | settings changed from the preset |
| `APPROXIMATE_FRAME_TIMES`, `LAYER_COMMIT_UNKNOWN`, `WINDOW_FOREGROUND` | info | as named |

Since 1.0.11 a report is always `valid`, and a shot is valid when it has frame times; `NO_VALID_SHOTS`
(a warning) says no shot was measured. (Before: a run-wide invalid flag made the run invalid and an
invalid shot flag dropped that shot, `validity.dropped_shots`.)

### Input guard

The tool never blocks input and never takes the PC over: blocking input system-wide (`BlockInput`)
needs elevation and would lock the user's whole PC. Instead:

- **The layer leaves real input out where it can.** The VIctory reference profile sets
  `VICTORY_SCRIPTED_INPUT_ONLY=1` (kilo-nvidia since 2026-12-02): physical pads, the mouse and
  physical keys are left out, the key file still works. Window-message keys (the F1 menu, the
  F2/F3/F7/F8 panels, the mouse wheel in the map and menus) are not gated. The capability
  `real_input_ignored` is on only when the layer's executable contains the switch's name; builds
  without it ignore the variable. No other surveyed layer (Darner, longroad, ReVIctory, HITMAN-V7,
  mandy) has such a switch; every layer reads real keys only while its window is in front, and
  controllers in the background too.
- **The input guard watches, read only,** during the timed part (bench-win `inputguard`, 10 polls a
  second): the foreground window's process, the session's last-input tick (`GetLastInputInfo`) and
  the XInput controllers (`XInputGetState`). No hook, nothing blocked, nothing sent. The layer's
  key file is not Windows input, so the tool's own presses never count. Events go to
  `events.jsonl` (`{"event": "input-guard", "kind": "start" | "focus" | "input" | "stop"}`). Input
  with the game window in front, or a controller that moved (unless the layer leaves controllers
  out), inside a measured segment is flagged on the shot (`USER_INPUT_DURING_SHOT`, warn since
  2026-12-04 at the owner's request: the shot stays counted and its card shows an INPUT badge); the window in
  front flags it (`WINDOW_FOCUSED_DURING_SHOT`). The report's `input_guard` block lists the shots.
  A controller resting off-centre is its own baseline; only presses and larger stick or trigger
  movements count. PlayStation and other HID pads are not watched.
- **The user is told:** the measured-shot line of the overlay reads "(measured: don't touch the
  game)", the launcher's run view says so, and input or focus inside a shot becomes a live warning
  naming the shot.
- An invalidated shot is not measured again: the timeline is fixed and the path player owns the
  camera. Run again instead.

## Mechanisms carried over from the earlier in-house automation

Described, not copied; the earlier tooling stays where it is.

- **Launch:** a hash gate on the game exe, a run folder per launch, `play` started without a console and with stdin closed, window shown without activation and pushed to the back, audio muted per process and unmuted at the end, a refusal when another layer process runs.
- **Frozen saves:** a read-only snapshot of a save copied into each run and passed as the layer's data folder.
- **Input:** the layer's key file; key names limited to what the layer accepts.
- **Navigation:** phase from the layer's 5-second stats lines (draws per frame), one menu confirm press after the title first renders. No player movement.
- **Camera and clock pin:** the in-memory patch of the camera publish with readback at 4 Hz into a CSV, restored at the end; presets yawed from a captured pose (now the path's `derive`).
- **Live switches:** a settings file the layer re-reads; one-switch A/B screens in one launch (used here only between runs, never inside a measured segment).
- **Memory sampling:** a 1 Hz sampler with `GetProcessMemoryInfo` (working set, private working set, private commit, shared commit), the process's hard-fault count from the system process list, and host counters; GPU process memory from the "GPU Process Memory" performance counters.
- **Closing:** a window close request to the process's own top-level window, up to 90 s, then a forced stop.
- **Recording:** Windows Graphics Capture of the game window only, with time, phase and key presses burned in.

## Score (`score/1`)

The report's `score` section gives anyone a single comparable result without re-running anything.
It is computed only from the report (`crates/bench-core/src/score.rs`), stored in the report, and
reused as stored when a report already has one.

**Playable %** = average fps / 30 × 100. The average is frames / measured seconds over the valid
measured shots outside the `streaming` category: 30 fps is 100 % (a console-like experience),
60 fps is 200 %.

**Parts.** The parts are shown in this order (the card, the results screen and the HTML):

| Part | Weight | Components (anchor = the 1000-point reference) |
| --- | --- | --- |
| Frame rate | 40 % | average fps (30, ratio x / ref) |
| Smoothness | 25 % | p95 / median − 1 per shot (0.25), mean fps / 1 % low − 1 (0.5), stutters per minute (6), frames ≥ 100 ms per minute (2), frames ≥ 250 ms per minute (0.5) |
| Memory | 10 % | game-process private commit peak (16 GiB), game-process hard faults per second (20), game-process dedicated VRAM peak (10 GiB), game-process shared GPU memory peak (2 GiB, only when that counter is measured) |
| Loading | 10 % | launch to title (20 s) and title press to ready (45 s); older reports: launch to ready (65 s) |
| Streaming | 15 % | settle time per camera jump (5 s), frames ≥ 100 ms (6) and ≥ 250 ms (1) per minute in streaming shots, share of streaming shots not streamed in (0.1) |

Ratio forms: `x / ref` (higher is better); `ref / x` (lower is better, x at least ref / 20); and
the harmonic `2 ref / (x + ref)` for counts whose best value is 0 (2.0 at 0, 1.0 at the anchor).
A part is 1000 × the geometric mean of its scored components' ratios. The total is
Σ(weight × points) / Σ(weight) over the scored parts, rounded to an integer.

**VRAM.** The dedicated-VRAM reference of 10 GiB fits a 12 GB card with headroom: 5 GiB scores
2000 on that component, 12 GiB about 833. VRAM use partly depends on the card's size: a bigger
card may let a layer keep more resident, so compare VRAM across cards with care. Hard faults
depend on the machine's RAM in the same way.

**Missing and invalid input.** A component without input is *not measured*, never 0. A part
with no measured component is not scored and makes the total *partial*. No flag makes the total
*provisional* (1.0.11): only a report without a validity block is. Every measured shot counts in every
part whatever its flags; only a shot without frame times stays out. The labels are plain words:
"partial: streaming not measured".
Without the frame-rate part, the total of the other parts (loading and memory alone, say) would
read like a real result, so the results screen, the HTML and the card withhold it: the headline
is "Score – (not enough measured: no frame rate)" and the card's score tile shows "–" with "not
enough measured" under it. The part tiles keep their points, and the report's `score.total`
keeps the weighted mean of the scored parts.

**Judge words.** Each part's points get one word against the 1000 reference, in its colour on
the part tile and its bar:

| Points | Word |
| --- | --- |
| 1400 and up | EXCELLENT (#14c8a8) |
| 1000–1399 | GOOD (#22c55e) |
| 700–999 | MEH (#eab308) |
| 400–699 | POOR (#f59e0b) |
| under 400 | BAD (#ef4444) |

A part that is not measured has no word. The weights are listed in the HTML's "How this score is
computed", not on the tiles.

**Example (val9, 2026-12-04, kilo-nvidia landing13, Series X preset, 16 shots):** 17.9 fps
average, so playable 59.8 %. Frame rate 598 (POOR), smoothness 201 (BAD), loading 779 (MEH).
Memory is about 910 (MEH): private commit 25.0 GiB peak (16 / 25.0 = 0.64), 7.1 hard faults/s
(1.48), dedicated VRAM 12.2 GiB peak (0.82) and shared GPU memory 2.25 GiB peak (0.89). Streaming
is not measured, as the run had no streaming shot. Total = (0.40 × 598 + 0.25 × 201 + 0.10 × 910
+ 0.10 × 779) / 0.85 ≈ 539, marked partial.

**Details lines.** The card and the results screen also show:

- **The GPU with its dedicated VRAM**, for example "RTX 5070 Ti 16 GB" (`system.gpus[].vram_mib`).
- **The bottleneck**, from the run's medians over the measured windows:
  - GPU utilisation ≥ 90 % is GPU-bound;
  - otherwise, a busiest logical core ≥ 90 % with the GPU under 85 % is CPU-bound;
  - anything else is mixed.
  - Example: "CPU-bound: busiest core 94 %, GPU 68 %".
- **The game process's paging**, as hard faults per second plus the total.
  - It turns amber at 50/s or more. That is 2.5 times the memory part's 20/s reference (a POOR ratio of 0.57 on its own), about one read from disk or the page file per frame at 50 fps.
- **The PC's available RAM**: at start, the median and the minimum while measuring.
  - It turns amber under 1.5 GiB.
  - It is host context and never the game's usage.

## One file per run

A finished run folder holds `<run>.html`. That file is self-contained: the report JSON, the frame
times, the shots' thumbnails, the result image and its backdrop are embedded as `<script
type="application/json">` blocks and data URLs. Next to it are the result image `<run>.png` and,
unless it is turned off (the main screen's "Save one picture with a screenshot of every shot",
`--no-mosaic`, `[output] stills_mosaic = false`; on by default since 1.0.14, saved under the launcher
key `advanced.mosaic`, so an older saved Advanced choice, which was only the old default, is not
read), `<run>-mosaic.jpg`. The mosaic is about 3840 px wide. It is made after the run from the stills
the run already took (they are taken whether or not it is on), never inside the measured pass.
It is skipped for a run that recorded no shot in full (like the result image); with no still at all
the report gets a note saying so, a shot without a still is left out with a note, and a mosaic that
cannot be written is a note with its reason: never a failed or invalid run.
`<run>` is `GTAVI-Bench <layer>`, with the same `<layer>` slug as the folder name and no date
(owner, 2026-12-04: the run folder's name carries it); without an identity, the exe's stem, else
the report's layer name or profile id. The HTML title adds the date (`GTAVI-Bench <layer>
<YYYY-MM-DD HH-MM-SS>`) for browser tabs. Older runs' `GTAVI-Bench <layer> <date>.html` files
still load.

How the folder is finalized:

1. The tool moves the raw files it wrote into `data/`, all or nothing. A failed move puts them
   back.
2. It writes the PNG, the mosaic and the HTML.
3. It reads the HTML back and checks the embedded report.
4. Only then does it delete the files it moved, and only those. It does this once per folder.

`data/` stays when "Keep raw data" is on (`[output] keep_raw`, `--keep-raw`), when the run failed,
or when the run is invalid; the results screen says why. A recorded video stays in
`data/video.mp4` either way. Our own test runs set `keep_raw = true`.

### Frame-time log

Owner, 2026-12-04: "i want the bench to always write a presentmon format file from its own
capture, even if presentmon isnt installed" (results sites take a PresentMon, CapFrameX or OCAT
log of a minute or more and check every frame). While the folder is finalized, after the raw files
moved into `data/` (`bench_core::pmlog::write_logs`, called by `resultfile::finalize`):

- **Bench's capture measured** (run.json `external_tools.present_etw.status = measured`: Bench
  elevated, or its user in Performance Log Users): `frame-time-log.csv` at the top of the run
  folder, beside the HTML, from `data/presents.csv`. Only the main swap chain
  (`presents::main_swap_chain`, the report's) and only the presents whose call starts between the
  first measured segment's start and the last one's end (the report's `segments[].start_s/end_s`
  plus t0 from `markers.jsonl`), the settles between shots included so the log is continuous
  (about 4 to 5 minutes on the standard path). `data/frame-time-log-full.csv` holds the whole
  capture (from the camera setup to the close) and goes with `data/`.
- **Else the user's PresentMon measured**: its `presentmon.csv` is copied unchanged as
  `frame-time-log.csv` (a genuine PresentMon log in the columns it chose, PresentMon's whole capture).
  Bench's capture is not started beside PresentMon for this (see Frame-time source).
- **Else** no file. `recording.frame_time_log` holds `{"file": null, "reason": ...}`, and the
  HTML's Raw data section shows the reason, for a run that was not elevated "No PresentMon-format
  log: run Bench as administrator to record one". The result image never mentions it.

With a file, `recording.frame_time_log` records the file, format, source (`bench` or
`presentmon`), scope, counts of presents, displayed and dropped, the span and the swap chain, and
the HTML links to it ("Frame-time log (PresentMon format)"). `frame-time-log.csv` is one of
"ours" for the move into `data/` and is kept by the retention.

The file is what PresentMon 2.6.0 writes with `--v1_metrics` and its default tracking (display,
GPU and input: its "1.x metrics", the PresentMon 1.7+ layout CapFrameX and most uploaders read).
The header, the row formats and the mode words were first read from that exe's own strings (the
owner's copy, 2026-12-04), then checked against a genuine file it wrote of the same run (owner,
2026-12-04: `PresentMon --process_name victory.exe --v1_metrics --qpc_time
--terminate_on_proc_exit --no_console_stats`, elevated, beside Bench 1.0.4): the 19-column header
`Application,ProcessID,SwapChainAddress,Runtime,SyncInterval,PresentFlags,Dropped,TimeInSeconds,`
`msInPresentAPI,msBetweenPresents,AllowsTearing,PresentMode,msUntilRenderComplete,msUntilDisplayed,`
`msBetweenDisplayChange,msFlipDelay,msUntilRenderStart,msGPUActive,msSinceInput`, rows
`%s,%d,0x%016llX,%hs,%d,%d,%hs` then the times, every time with 14 decimals (`DBL_DIG - 1`), a UTF-8
byte-order mark and CRLF line ends. Bench rounds each time to what it measured (`presents.csv`
holds microseconds) and writes it with 14 decimals, so the digits past the microsecond are zeros.
`tests/fixtures/presentmon/` holds 40 rows of that genuine file and Bench's capture of the same
presents; `pmlog`'s test checks the header byte for byte, the decimals of every cell, the
categorical columns and the call times against them.

| Column | From |
| --- | --- |
| Application, ProcessID | run.json `process.name` (the port's exe) and `process.pid` |
| SwapChainAddress, Runtime, SyncInterval, PresentFlags | the DXGI Present call (`Other` runtime: kernel presents without DXGI); unknown sync interval -1 |
| Dropped | 0 for a displayed present, else 1 (discarded and unknown ones; PresentMon may write `Error` for an unknown outcome, Bench keeps the column numeric) |
| TimeInSeconds | the call's start, from the file's first row |
| msInPresentAPI | the Present call's start to its stop |
| msBetweenPresents | from the swap chain's previous present (before the window for the first row; the capture's very first present gets no row, as in PresentMon) |
| AllowsTearing | 1 for a hardware legacy or independent flip shown at once (`display_basis = immediate`), else 0 |
| PresentMode | the tracker's mode in PresentMon 2.6.0's words: `Hardware: Legacy Flip`, `Hardware: Legacy Copy to front buffer`, `Hardware: Independent Flip`, `Composed: Flip`, `Composed: Copy with GPU GDI` (the GDI kind is not told apart); a composition-atlas present and an unknown mode `Other` (2.6.0 has no other word) |
| msUntilRenderComplete | the call's start to the GPU finishing the present's packet (`presents.csv` `ready_ms`: DxgKrnl `QueuePacket::Stop` of the packet the call queued, PresentMon's ready time); 0 when not seen (and in runs before it was captured) |
| msUntilDisplayed | displayed: the call's start to Bench's display time (`display_latency_ms`); else 0 |
| msBetweenDisplayChange | displayed: from the previous displayed present's display time; else 0 |
| msFlipDelay, msUntilRenderStart, msGPUActive, msSinceInput | not measured: 0, PresentMon's value without the data (Bench does not follow the GPU's work packets or input) |

**The display columns follow Bench, not PresentMon, by design** (owner, 2026-12-04: Bench's
display start and end times are the better ones). `Dropped`, `msUntilDisplayed` and
`msBetweenDisplayChange` come from Bench's own display time: for a composed present the
compositor's confirmation of its token (`token-confirmed`), for a hardware flip its scan-out.
PresentMon's screen time for a composed present is the scan-out of the compositor's frame that
holds it, so it falls on the display's refresh grid and comes later: on the reference run (60 Hz,
composed flip) a median 9.4 ms (p95 19.7 ms), so `msUntilDisplayed` differs by that and
`msBetweenDisplayChange` by a median 6.3 ms; 4 of 4319 presents PresentMon called dropped were
confirmed by the compositor. Bench's capture also had 5 presents in 240 s that PresentMon's file
lacks; they stay. Everything else matched: the presents one to one, `msBetweenPresents` and
`msInPresentAPI` within a median 0.4 us, the mode, flags, sync interval, tearing and swap chain on
every row, and the fps, median, p95 and 1 % low within 0.3 %.

A displayed present without a display time (retired without a confirmed time) has `Dropped` 0,
`msUntilDisplayed` 0 and `msBetweenDisplayChange` 0, and is not the reference for the next one.
`framelogs::read_presentmon` reads a 1.x-metrics file's `Dropped` column before `msUntilDisplayed`
(it holds 0 there for a dropped present), so the log reads back with the same displayed presents.

`gtavi-bench report --from <run.html | run folder> [--image [path]]` reads a run back and
regenerates the image. It uses the stills in `data/` when they are there, otherwise the HTML's
embedded backdrop and thumbnails. Tools that load a run folder (`runfolder::load`) read `data/`
when `run.json` is not at the top, and scripts read `data/report.json` or the HTML's
`gtavi-bench-report` block.

### Disk use

Kept raw data, videos and shader caches add up to tens of GB (owner, 2026-12-04: "ensure it
doesnt happen anymore"). Thresholds are in `[retention]` of `config.toml`; 0 turns a rule off.
Raw files and videos are never removed unless `raw_days` or `video_days` is set: a run's files are
the user's records, and a default that deleted them without asking was dropped on 2026-12-05.

- **Raw files** (`raw_days`, default 0: off): a run folder older than this (from the time in its name)
  loses its raw files: frame logs, samplers, logs, the port's own data folder. Its reports and
  pictures stay: the HTML, the result image, the mosaic, the frame-time log
  (`frame-time-log.csv`), `report.json`, `summary.md`, `run.json`, `events.jsonl` and every
  still. Only folders under the output folder whose name starts with the
  run time and that hold `run.json` (or `data/.gtavi-bench-raw`) are touched; links and junctions are
  never followed.
- **Videos** (`video_days`, default 0: off): the same, for `video.mp4` and its markers, unless the run
  is pinned: a file named `pinned` (or `pinned.txt`) in the run folder keeps its video.
- **Shader caches** (`cache_days`, default 14): a folder of the cache root not used for this long
  is listed in Settings, Advanced, "Old shader caches", with its size and a Remove button. Caches
  are never removed without that click, and the current port's cache and home are never listed.
  Every run start records its cache in `<cache root>/gtavi-bench-cache-use.json`, so a cache that is
  only read still counts as used.

The removals run when the launcher starts and after every run (never on the run going now), and
`enabled = false` turns them off. Each cleaned run gets a line in `<output>/retention-log.txt`.

## Result image

`<run>.png` (`crates/bench-core/src/card.rs`, pure Rust: ab_glyph + png) is 1920 px wide and grows
taller with the per-shot strip. It renders at a 2× scale so it stays readable at 50 % in a chat.

**Backdrop.** The run's own game still:

1. the shot tagged hero (`recording.video.hero_still`, or `"hero": true`/`tags: ["hero"]` on a
   shot);
2. otherwise the sharpest valid outdoor still without camera or HUD flags.

The still shows sharp at the top and in the margins. Behind the card it is blurred under a nearly
opaque slate (0.9) with a faint violet tint (#1b1530 to #10131c), a 10 % violet glow in one corner
and a violet-to-teal hairline border. Without stills the card uses the dark design.

**Badges and legend.** The badges on the shot thumbnails (INPUT, HUD, STREAMING, STALL in amber; invalid in red) are half transparent (fill at 55 % opacity over a faint dark underlay, a thin outline in the badge colour, opaque white text with a soft shadow), so the picture shows through; the HTML report and the app's result list use the same style. A legend under the score parts lists only the badges that actually appear on the card, once each, in the order INPUT, HUD, STREAMING, STALL, invalid, each drawn like on the shots with a one-line meaning from the flag table (STALL: a frame of 2 s or more inside the measured window, counted in the shot's numbers; HUD: the game's HUD was visible in the shot's picture; STREAMING: the world was still loading when the shot started; INPUT: keyboard, mouse or controller input reached the game during the shot; Invalid: a tag only, the shot's numbers are shown and still count in the score, followed by the run's own invalid reasons ("whole run: preset mismatch (PRESET_MISMATCH): ...") and each invalid shot's name and reasons, e.g. "— City centre intersection: scene not ready; Swamp: camera moved"). No badge, no legend; the card grows to fit. The HTML report repeats the legend under the shot table.

**Header.**

- The playable % in large type (teal-to-blue gradient).
- The layer name and release (teal-to-violet gradient), then its build line ("Layer identity").
- The preset, the machine line, the timing/paging line and the PC RAM line.

**Tiles.**

- Score, average fps, load to world.
- RAM used (the "Game RAM" tile): the game process's private commit median in large type, with its
  working set median/peak and Task Manager's figure (the private working set, peak) under it ("not
  measured" when missing). Dedicated VRAM is in the run facts.

**Info block and run facts** (owner, 2026-12-05). Under the port's name the card is split in two
halves. The left half holds the info lines (the machine and bottleneck, the frame-time numbers, the
game process's paging, the PC's available RAM, the start warnings and where the frame times came
from), wrapped at their " · " parts to the half's width, each in its own colour. The right half
holds three compact run-fact cards under a tiny caption naming the process ("THIS RUN · VICTORY.EXE:
GAME + PORT IN ONE PROCESS"; the game's own process, never the whole PC). Each card shows a value, a
label and one small line, or "not measured" when its source is missing:

- Time played: the game process's time from launch to exit (`run.timeline_s`: launch to the first
  3D frame, to the measuring start, to the close), e.g. "6 min 44 s".
- Highest average fps: the best counted shot's average fps, with the shot's name.
- VRAM used by the game: dedicated GPU memory, peak (`run_summary.memory.gpu_dedicated_gib`), with
  its median; shared GPU memory is said beside it, never added to it.

The game's RAM stays in the one RAM card at the top right: private commit (large), the working set
(median / peak) and "Task Manager's Memory column: 8.1 GiB peak", the private working set, which is
Task Manager's Details > Memory column for the game's exe. Under the facts, discreetly, the evidence
screenshot's size when one was saved ("Evidence screenshot (House, yard and drive from across the
lot): 3840x2160, upscaled from 2458x1353").

**Evidence screenshot.** "Produce evidence screenshot" in the launcher's main menu (on by default, saved in the config;
`--no-evidence-screenshot` on the CLI) saves one screenshot of one shot: the path's optional `evidence_screenshot_shot`, else `house-yard-wide`
(the house yard and drive, a code default: the standard path names none, so its file and hash are unchanged) when the path has it, else its first shot, as `evidence-screenshot.jpg` beside
the HTML (a JPEG since 1.0.27, through the same Windows Imaging Component encoder as the stills and the
mosaic, at its quality 0.9, never downscaled; runs made before it have `evidence-screenshot.png`, which
still opens, regenerates and is kept beside the HTML: the JPEG is looked for first, then the PNG, and an
old PNG is never converted or deleted). It is the full-size grab of that shot's still, at the middle of its measured window, kept
in memory and saved after the measured pass (never encoded while measuring).

The grab is the game window's picture (Windows Graphics Capture), so its size is the window's client
area. When that is smaller than the run's output resolution it is resized to it with a Lanczos-3
filter: to the output size itself when the window is within 3 % of its shape (a port that stretches
its output to the window, as DXGI's default scaling does), otherwise fitted inside it keeping its own
shape. A capture already as large stays as is. The record (stills.json `evidence`, the report's
`recording.evidence_screenshot`) gives the saved size, the captured size, `upscaled_from` and the
filter. No release port lets a tool outside it read its own full-size frame today (kilo-nvidia only
in diagnostics builds, Darner only with its `bench-remote` feature); `source: "port"` is kept for
when one does.

**The playable bar** runs to 60 fps (200 %), with ticks and one row of milestone labels.

**The per-shot strip**, one tile per shot in run order:

- Layout: one row up to 8 shots, two rows up to 16 (10 shots: 2 × 5), three beyond.
- Each tile: the thumbnail, the shot name and its average fps.
- A bar coloured on the playable scale: red under 20, amber 20–30, teal 30 and up.
- A red "Invalid" chip on invalid shots, the tile and its fps dimmed. The reasons are not on the
  tile: the legend's Invalid line names each dropped shot and why, from its invalid-severity flags
  (SHOT_NOT_READY "scene not ready", CAMERA_PATH_UNAVAILABLE "camera path missing",
  CAMERA_OVERRIDDEN "camera moved", FOCUS_UNAVAILABLE "window lost focus", IMAGE_SOFTENED "image
  softened", else the code in lowercase words; two at most, then "+N"), fitted to the width.
- A "no still" placeholder when there is no still.
- No lighting dot and no best-shot outline (owner, 2026-12-04).

**The five part tiles** carry the judge words, then a footer with the settings, date, tool, run
and score version.

The fonts are Inter 4.1 (SIL Open Font License 1.1, `crates/bench-core/assets/fonts/`), with
DejaVu Sans as the fallback.

The results screen shows the same look: the score, the parts with their judge words, the facts
lines and the image itself. Its buttons:

- "Copy image" puts the PNG on the clipboard as "PNG" and as a bitmap (CF_DIB).
- "Save image…" opens a save dialog.
- "Open the HTML report" opens the HTML.

## Layer identity

The report's `provenance.layer.identity` names the layer build (`crates/bench-core/src/layerid.rs`
from the inputs gathered by `crates/bench-win/src/layerid.rs`). The name is the first of these
that exists, and `name_source` records which one won:

1. the user's own label (the launcher's "Layer name" field, remembered per exe sha-256 in
   `advanced.layer_names` / `[layer_names]`);
2. the exe's version resource ProductName;
3. its FileDescription;
4. its window title, when not generic;
5. a release file's name: a JSON build file (`project`, `productName`, `name`), `SOURCE.txt`'s
   first line ("VIctory-SandBar 0.3.1"), `BUILD.txt`'s "Name by Author";
6. the README heading next to the exe;
7. its folder name without the version, walking up past generic build folders (`release`,
   `target`, `bin`, `runner`, `target\<profile>`), the extraction folder `x` and user-profile
   parts: "jaxe-amd-v2026.12.03.1" gives "jaxe-amd";
8. the exe's file name.

Details recorded:

- the family and the file/product versions;
- the PE link date;
- the sha-256 (and sha8);
- the git branch, commit, tags and `describe`, and whether the tree is dirty.

The release (`release`, `release_source`) is the first of:

1. a git tag at HEAD, else a "landingNN:" commit subject;
2. a release file beside the exe (read only, never run): a plain version file's first line
   (`version.txt`, `fire\fire-version.txt`, `source\BUILD-VERSION.txt`), a JSON build file's
   `version`/`build` (`linkoarts.json`, `build-info.json`, `recomplauncher.json`, also in the
   parent folder), `SOURCE.txt`'s version. Files come from the exe's folder, version files in its
   subfolders, and the parent folder unless it is `x` or a download folder with `MANIFEST.json`;
3. the folder or archive name, split into name and version: "Broadside-RT-test-14" gives
   "test-14", "OceanDrive-0.1.23-by-SpaYco-windows-x64" gives "0.1.23" (platform words, a
   trailing commit hash and "by <author>" dropped). A name-only folder takes the version from
   the tag folder up to two folders above ("...\v2026.12.02.01\x\cool_fox-windows-x64");
4. the exe's ProductVersion, then its FileVersion.

`kind` is `git` (a checkout: the commit is shown), `release` (no git; the release came from a
release file or a folder name) or `exe`. A release reads "Name · v1.2 (release)" on the card,
with no commit. The run folder's slug and the result file names follow from the name and
release ("jaxe-amd-v2026-12-03-1").

The card shows "name · release" as the most prominent text after the %, then a detail line. It
never shows a user path. The HTML has a full "Layer" section listing every field and its source.

## Versioning

- Report schema: `gtavi-bench/report/<major.minor.patch>`; a field removal or meaning change is a major bump.
  **1.1.0** (minor, additive): `shots[]`, segment `shot` and `role`, `run_summary.shots_total`,
  `shots_valid`, `fixed_length_s`, `timeline_s`, the shot flags, more profile statuses. Camera paths
  `1.1.0` add `fixed_length_s`, `shots[]` and segment `shot`/`role`; 1.0.0 paths still load (one
  implicit shot per measured segment).
  **1.2.0** (minor, additive): `frame_generation` (`framegen` since 1.5.0) in every segment, shot and `run_summary`:
  `rendered_frames` (layer per-frame log), `displayed_frames` (present trace), `generated_frames`,
  `ratio`, `source`, and `reason` when a count is null; 1.1.0 reports still validate.
  **1.3.0** (minor, additive): the user's own PresentMon and nvidia-smi run in the measured window
  when installed (config path, else PATH; nvidia-smi also from the driver's folders; never bundled
  or downloaded; `[collectors] presentmon/nvidia_smi = false` turns them off). PresentMon's CSV
  (`--qpc_time`, exact alignment) becomes `present-trace.csv`, the displayed series of
  `framegen`; nvidia-smi writes `gpu.csv` (new optional `gpu.memory_used_mib`). run.json
  `external_tools` records found/ran/why not; info flags `FG_DISPLAYED_NOT_MEASURED` and
  `GPU_TELEMETRY_NOT_MEASURED` carry the reason; the `presentmon` collector is implemented.
  **1.4.0** (minor, additive): the time of day is set, not only held. A path names
  `clock.time_of_day = "HH:MM"` and optionally `clock.weather`; the run pauses the title's clock,
  writes the map's `clock.set_fields` (in listed order) and then second, minute, hour with the
  process suspended, waits 1 s and reads back every non-`optional` field, then applies the weather
  from the map's `weather` section. `run.time_of_day` records requested, set, observed and the
  reason; each shot records `time_of_day.observed_at_end`. These are plain data: no flag and no
  effect on validity, and no `CLOCK_NOT_PINNED` when the path names a time (the earlier
  `TIME_OF_DAY_NOT_SET` warning was removed on the owner's request, 2026-12-04). Everything written is restored on every exit. The Python engine reports these fields but
  does not set the time; the Rust runner does. `paths/standard.json` 0.2.0 asks for 12:00.
  **0.6.0 paths** (additive): a shot may name its own `time_of_day`; the runner sets it with
  the clock still paused at the start of the first segment that needs it (the transition or settle
  before the shot), records `shot-time-of-day` (requested, set, observed or reason) and reads the
  clock at the start (`time-of-day-start`) and end (`time-of-day-check`) of each measured window.
  Each shot's `time_of_day` gives requested, lighting (dawn 05:00-07:59, day 08:00-17:59, dusk
  18:00-20:59, night otherwise), set, reason, observed_at_start, observed_at_end and
  weather_at_end; `run_summary.lighting` pools the steady-state shots per lighting (frames,
  `mean_fps`, valid counts). `CLOCK_NOT_HELD` (warn) marks a set time that moved. Every sample's
  clock stays in `camera-hold.csv` (`clock_hms`).
  Also in 1.4.0: `DLSS_UNAVAILABLE` (warn when the settings ask for DLSS or DLSS framegen,
  else info). The harness gives the layer its own home, which has no NVIDIA runtime; a profile's
  `[launch.runtime]` names the switch (`VICTORY_STREAMLINE_DIR`), the file (`sl.interposer.dll`) and
  where to look: a folder already named in the harness's environment, the user's usual layer home
  (`%LOCALAPPDATA%\victory\nvidia-sdk\Streamline\bin\x64`), beside the layer exe. The run records
  a `layer-runtime` event; nothing is copied.
  **1.5.0** (minor; field names changed, nothing was published): the `framegen` fields replace
  `frame_generation` (segments, shots, `run_summary`) and the settings `framegen`/`framegen_type`
  replace `frame_generation`/`frame_generation_type` (owner: "frame generation should be shortened
  to framegen"); `run.preset` gains `kind`, `name`, `settings_hash` and `based_on` (see "Presets").
  Also in 1.5.0 (still unpublished): `run.timeline_s` names `launch_to_first_3d_frame_s`,
  `first_3d_frame_to_ready_s` and `first_3d_frame_to_t0_s` replace the `world` names (the event fires at the first
  3D frame, not when the player has control), and the run-level path `status` may be `partial`.
  Also in 1.5.0 (additive, optional): shot `category` and `dynamic_content`, `run_summary.categories`;
  `recording.video.recorder` (the tool's own recorder: size, fps, frames written/dropped/captured,
  thread CPU, `cost_high`), `markers`, `stills` and `contact_sheet`, and the flag `VIDEO_COST_HIGH`.
  summary.md gains a category table (indoor/outdoor x static/moving and the run) and one row per shot
  with its name, category and the traffic note.
  Camera paths `1.3.0` add a shot's `category` (must match area and camera) and `dynamic_content`
  (`traffic`); the standard path 0.5.0 is the first to use them.
  **1.6.0** (minor, additive, optional fields only): `present_capture` (where displayed frames came
  from: `presentmon`, `etw-native` or null, with PresentMon's and the own capture's status and
  reason); `presents` in measured segments and `run_summary` (the game PID's presents from the own
  capture: presented, displayed, discarded, unknown, by mode, present-to-screen ms);
  `gpu.process_engines` (the game PID's GPU engine utilisation); the collectors `gpu_engine` and
  `present_etw`. `FG_DISPLAYED_NOT_MEASURED` is not raised when the own capture measured the
  displayed frames, and its detail gives both sources' reasons otherwise. `schema/report.schema.json`
  validates 1.5.0 and 1.6.0; summary.md gains a displayed-frames source line, a presents line and a
  process GPU engines line when they exist. These fields have no Python counterpart.
  1.1.0 to 1.4.0 reports still validate against `schema/report-1.4.schema.json` (the validators
  pick the file by `schema`), and summarize/compare read both names.
- Presets, paths and scenarios carry their own semantic versions; results are comparable only within the same major version and the report records each file's SHA-256.
- Metric definitions: `gtavi-bench/stats/<n>`.

## The packaged exe

`GTAVI-Bench.exe` is one file (PyInstaller one-file, windowed), built by `scripts/build_exe.ps1`
(a project-local `.venv-build` with `requirements-build.txt`; `scripts/build_exe.py` does the
build). Inside it: the code, presets, paths, scenarios, adapter profiles, schemas, the benchmark
save, the self-test and the licence; `build-info.json` records the version and source commit, which
reports carry as `generator.git_commit`. Nothing is shipped or written beside the exe.

- **GUI and command line in one file.** No arguments: the launcher window, no console. With
  arguments: the same commands as `python -m gtavi_bench`. A windowed program has no console of
  its own, so it attaches to the console of the shell it was started from (or keeps writing to a
  file or pipe it was given; with neither, to `%LOCALAPPDATA%\GTAVI-Bench\app\last-command.txt`).
  The shell does not wait for a windowed program: use `start /wait` (cmd) or
  `Start-Process -Wait -NoNewWindow` (PowerShell) for the exit code.
- **User data** (`gtavi_bench/appdirs.py`): config, remembered choices, caches and logs in
  `%LOCALAPPDATA%\GTAVI-Bench\app\`, created on first use (its own subfolder: Windows folder names ignore case, and the project's tools use `%LOCALAPPDATA%\GTAVI-bench`; files from older versions move there on first start); results in `Documents\GTAVI-Bench\` by
  default (shown and changeable in the launcher). `GTAVI_BENCH_HOME` relocates the user folder
  (tests, portable use). From a source checkout nothing moves (config.toml and benchmark-output/
  beside the code).
- **Checks.** `GTAVI-Bench.exe selftest` runs the self-test from inside the exe;
  `GTAVI-Bench.exe gui-selftest` builds the launcher window withdrawn (never shown) and destroys it.
- **Unsigned.** The release workflow has a commented signing step only. README explains
  SmartScreen ("More info", "Run anyway") and checking the download with `Get-FileHash` against
  `SHA256SUMS`.

## Updates (GitHub Releases)

`python -m gtavi_bench update` (and the launcher's **Check for updates**) query
`https://api.github.com/repos/<owner>/<name>/releases/latest` (or the release list for the
`prerelease` channel) for the repository named in `[update] repo`. It is **off** until that key
is set, and `check_on_startup` is off by default. Unauthenticated, standard library only, no
telemetry: the only requests are the release query and two asset downloads.

Release format:

- tag `v<semver>` (for example `v0.2.0`, `v0.3.0-rc.1`); versions compare by semantic-versioning
  rules (a release sorts after its prereleases);
- asset `GTAVI-Bench.exe`: the packaged tool, used by the exe's own update;
- asset `gtavi-bench-<semver>.zip` containing one top folder `gtavi-bench-<semver>/` with the tool
  (it must contain `gtavi_bench/__init__.py`), used by source copies;
- asset `SHA256SUMS`, lines `<sha256 hex>  <asset name>` (the `sha256sum` format).

Nothing is installed silently: the version and release notes are shown and the user must answer
yes (`--yes` on the command line). The archive is downloaded to a temporary folder and must match
its `SHA256SUMS` line; a missing asset, a missing line or a mismatch refuses the update. Entries
with absolute paths, `..`, or outside the top folder are refused. Files are replaced in place:
`gtavi_bench/` and `schema/` as a whole (modules the release no longer ships are removed); other
folders are merged, so user-added presets, paths, scenarios and adapter profiles stay;
`config.toml`, `benchmark-output/`, `.git` and `.venv` are never written. Every replaced or
removed file is first copied to `.update-backup/<stamp>-<old version>/` with an `update.json`
record; `update --rollback` restores the newest backup. A Git checkout refuses to self-update
(use Git) unless `--force`. Every report records the tool version (`generator.version`).

**The exe updates itself** the same way (asked, downloaded, checked against `SHA256SUMS`): the
new exe is written beside it as `GTAVI-Bench.exe.new`, the running exe is renamed to
`GTAVI-Bench.exe.old` (Windows allows renaming a running program), the new one takes its name,
and the user is told to restart; the `.old` file is removed at the next start. A failed rename
puts the old exe back. `.github/workflows/release.yml` builds, self-tests and publishes the exe,
the source zip and `SHA256SUMS` on a `v*` tag.

Fetching compatibility-layer releases (to benchmark a layer's published builds) is a possible
future option and out of scope here.
