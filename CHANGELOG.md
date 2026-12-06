# Changelog

All notable changes to GTAVI-Bench. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and versions follow [Semantic Versioning](https://semver.org/). The version is set in one place:
`[workspace.package] version` in `Cargo.toml`.

## [1.0.27] - 2026-12-06

**Not run in game.** Tests run on this source: bench-core 513, bench-win 153 (4 ignored), app 119 + 8, Python 104, JavaScript 58, and the end-to-end tests with the test game (crash at end 3, title 6, run 1, crash relaunch 3, result file 3, warnings 2, presents 1, now-fps 1, camera pin 3; watchdog, short run, relaunch and press probe passed on 1.0.26 with the same runner; bench-core, bench-win, app and result file rerun after the JPEG change); 0 failed. New: an end-to-end test that makes the test game crash during the last shot, after it, and before it (1.0.26's crash-at-end change, released without a test pass, works as described).

- **The evidence screenshot is a JPEG** (owner: "evidence screenshots should be jpg from now on"): `evidence-screenshot.jpg` beside the HTML, at full size as before (the window capture, upscaled to the run's output resolution when smaller, never downscaled), through the same Windows encoder as the stills and the mosaic at its quality 0.9; no new dependency. The `evidence-screenshot` event, stills.json and the report (`recording.evidence_screenshot.file`) name the new file. Run folders made before 1.0.27 keep their `evidence-screenshot.png`: it still opens, regenerates and is linked (the JPEG is looked for first, then the PNG), stays beside the HTML when data/ goes, and is never converted or deleted.
- **Fixed: a run that never got past the title screen lost its `TITLE_NOT_REACHED` code** in the result's warning list (since 1.0.25, whose early-end report replaced the run's own codes). The run still failed with its reason; the code is back beside `RUN_ENDED_EARLY`.
- **PresentMon is no longer looked for.** Bench measures the presents itself (as administrator or in Performance Log Users, the same rights PresentMon needs), so it no longer searches PATH for PresentMon at every start; a PresentMon is used only when its path is set (Advanced, or `[collectors] presentmon_path`), as before. A run without one no longer says "PresentMon is not installed": run.json says `not_used`, and summary.md has one line, "Displayed frames: etw-native (Bench's own present capture)". `nvidia-smi` stays (it alone gives the whole card's load for the bottleneck line, clocks, temperature and power); it is looked for once per Bench process instead of at every start. summary.md names the PC's GPU when the port prints no adapter line (larp's said "GPU n/a").

## [1.0.26] - 2026-12-06

**Not run in game; released without a test pass, on the owner's order.**

- **A port that crashes at the end of a run no longer turns a finished test into "The test did not complete".** When every shot has frame times and the port then ends by itself (during the last shot, after it, or while Bench is closing it), the run is completed: the launcher's normal result, the CLI, `run.json` (`status: completed`, `port_ended`), the report (`run.port_ended`), summary.md and the HTML ("The game crashed at the end of the run: the test is complete"). New warning `PORT_CRASHED_AT_END` (or `PORT_ENDED_AT_END` with no sign of a crash) says when, in words, e.g. "The game crashed (exception 0x887A0005: the graphics device was removed (device lost)) about 2 s before the end of the last shot (swamp-village-wide) ... the last shot holds 14.2 s of its 16 s and is scored on what it holds", with the crash log; the raw files are kept in data/. The last shot's `SEGMENT_INCOMPLETE` and the `UNGRACEFUL_EXIT` text now name the crash (1.0.25 said "the game did not close on request and was stopped"). Found on a larp run whose game lost its graphics device about 2 s before the end of shot 10 of 10. A run with a shot missing keeps its 1.0.25 failure; the one relaunch (before the world only) is unchanged. Old run folders open and regenerate as before.
- **The measured pass after a warm-up no longer says it sets up the camera.** With `--warm-then-run` the camera pin, camera state, streaming focus, clock and time of day set during the warm-up were already kept; the status now says "STARTING THE MEASURED PASS" and a new event `measured-pass-setup` lists what was reused and how long the start took. What a shot measures is unchanged (each shot's settle and stream gate stay).
- **Camera setup and the measured pass start faster** (estimated, unverified in game). The slow part was starting the frame-time tools: the search for `PresentMon*.exe` and `nvidia-smi.exe` opened every file of every folder on PATH (about 7,000 here; 13 to 26 s on heavy ports under memory pressure, 26.5 s on larp between the warm-up and the measured pass); it now matches names first. The ETW event-layout check runs once per Bench process (during the warm-up in a warm-then-run). The fixed 3 s wait before the camera pin is skipped when the world's ready time was detected (it already waited for a quiet world), and the time-of-day readback waits 0.4 s instead of 1 s (`CLOCK_NOT_HELD` still catches a time that did not hold). Event `frame-tools-start` records the seconds per tool. Applies to every port.

## [1.0.25] - 2026-12-06

**Not run in game.** Covered by unit tests and end-to-end tests with the test game. The graphs were checked on reports regenerated from real runs' data, not in a game run.

- **Graphs in the HTML report** (inline SVG drawn by Bench, nothing loaded from outside): frame times per shot (each pixel column keeps its shortest and longest frame, so no stall is smoothed away; the shot's median and 95th percentile as guide lines; frames of 250 ms and of 1 s or more marked; spikes above a capped axis labelled with their real time; ticks for shaders set up and pipelines being made during the shot), the whole measured pass on one timeline with the loads between shots hatched as "loading (not measured)", frame-time percentiles per shot (50th to 99.9th, ms and fps), and the game process's memory over the run (private commit, working set, video memory dedicated and shared, the GPU's total as a guide). A shot from 5 s averages is drawn as steps and says so; a shot without frames says "not measured". The graphs' data is embedded in the HTML at the end of the run, so the graphs survive when the raw data is deleted; `report <run> --html` draws them from the run's raw data or its own HTML, and an older HTML keeps its frame graph. After a second start (1.0.24) the memory graph shows that start and says so (the first start's samples stay in `data\attempt-1`). No score, number or warning changes.
- **Removed: the commit guard.** From 1.0.22 to 1.0.24 Bench ended the port when the PC's free memory fell under 1 GiB (`[memory] commit_floor_mib`). Bench no longer ends a port for that; the key is ignored, and a config.toml that still sets it loads as before. The memory measurements and the memory figures in the reports are unchanged. Run folders made by 1.0.22 to 1.0.24 that hold such a stop still open and regenerate; their stored warning (`COMMIT_GUARD_STOP`) is shown as it was written.
- **Bench no longer closes a port that is still building shaders before its world.** The wait for the world (and the title-screen wait of a port with a key file) used to end the run at its limit (600 s, 1200 s on a warm-up pass); larp sat 20 minutes on its title making 71,464 pipelines and was closed at 1200 s while still making them. Past the limit Bench now waits on while files keep appearing or changing in the run's shader cache (looked at every 20 s), with no limit of its own; the run fails only after the limit and 180 s with no change ("no progress for N s", with when the cache last changed). Stop ends it at once. The status says "Waiting for the world: the port is still building shaders" with the new files and the minutes so far, and no countdown; events `world-wait-extended` and `world-wait-ended`; the result carries a warning with how long the port took. larp's timed pad script now presses A every 30 s up to 4 hours (it ended at 30 minutes), since larp takes input only once its queue is empty.
- **Every run that ends early gets its report** (1.0.23 wrote one only for the commit guard's stop): a crash, the port's process ending or closed from outside, a timeout. With the second start after an early crash (1.0.24), the report is the run's final end: a first start that is started once more writes none of its own (its files stay in `data\attempt-1`), and when both starts crashed the report names both. The HTML and the card name the port (HITMAN-V7's crash on 1.0.23 gave "GTAVI-Bench layer.html", "Port: unknown port", "RAM committed: not measured" with 41 memory samples, and no summary.md), the reason comes first (new warning `RUN_ENDED_EARLY`, report field `run.ended_early`, `run.t0_source` `run_ended_early`), the game's memory from the launch to the end is shown, and every shot is "not measured". A cancel by the user still writes no report. Even a run with no report at all now names its port.
- **A crash's time comes from the port's log when it shows the fault.** HITMAN-V7 faulted about 1 s after its window opened, yet Bench said "33 s after" (the process exit, after the game's own crash handler ran). The message now gives the log's first-chance exception line and its time, and the exit time after it.
- **The memory part of the score agrees with the report.** A run stopped before its shots said "Memory: not measured: no game-process memory measurement" next to the memory figures; it is now scored from the launch to the stop (or the end), with that window in its note.
- **A score part with no data is "not measured", never a full mark.** The streaming part gave "2000 points EXCELLENT" on a run with no measured shot (an unmeasured streaming shot counted as streamed in). Checked for every part.
- **A run that ended early says what its shots kept:** "No shot had been measured before the end of the run (0 of 4)" when none was, "The 2 of 4 shots measured before the end of the run keep their numbers" otherwise, in the report and on the card.
- **A warm-up cut short says so once.** A run stopped during "Warm shaders and run" showed both "no warm-up pass ran" and "measured after a warm-up"; now one line: the warm-up in this game process was started and cut short. `shader_cache.warm_then_measure.finished` is false then.
- **The follow-on warnings of a run that ended early name the end as their cause** (CAMERA_NOT_PINNED, SEGMENT_INCOMPLETE, MEMORY_NOT_SAMPLED, FOCUS_UNAVAILABLE, NO_VALID_SHOTS, UNGRACEFUL_EXIT), e.g. "no camera pin: the game crashed before the camera was pinned". Each is still shown with its reason.
- **The command line ends with where to look:** the result image, the stills mosaic, the HTML report, and summary.md (in `data\` with `--keep-raw`). No file moved.
- **run.json records the present capture's ETW session name** (`external_tools.present_etw.session`).
- **The HTML report says a warning's text once.** PORT_CRASHED_RELAUNCHED showed "text: text" in the Warnings list (a warning with no short words of its own repeated its text); any such warning now shows it once.
- **After a second start, the shader cache "before the run" is the one the run started with.** The report said "partial" on HITMAN-V7, which is what the crashed first start left; it said nothing about the empty cache the run began with. summary.md, the HTML and run.json now give the first start's state, with a note on what the second start found.
- **The second-start warning says "ended in a crash N s after its window opened"**, a time from the window to the crash as recorded; when the port's log has the fault line, the time is that line's own ("about N s after its window opened by its log's own time"), not the process exit (32 s on HITMAN-V7).
- **A build folder with a tag is not taken for the port's name either** (`build-85b5b41-no191` named a larp run's report "GTAVI-Bench build-85b5b41-no191.html"): the folder above it names the port.
- Removed: the before-Run warning that a port presses A on the title screen itself (`PORT_PRESSES_A`), and its amber reason in `detect`.
- **`[prewarm] seed = false`** in config.toml turns off seeding a cache that is not warm from another GTAVI-Bench cache (the cache root's other folders, the cache registry, `seed_from`); default true. The plan line that offers such a seed names the key. `play_seed` (your own play cache) is unchanged.
- **larp: the profile follows larp after 2026-12-06 (upstream `459db13`) and keeps the older builds** (85b5b41, the 2026-12-05 release). Status stays unverified; not run in game on a new larp build.
  - The shader cache is counted in both layouts: `pipelines\blobs\` (old) and `pipelines\blobs-windows-v1-<card>-<driver>-<plain|pix>\` (new), every matching folder, files at any depth. `[shader_cache] compiled_dir` now takes a name, a `*` pattern or a list.
  - Bench sets `LARP_NO_MODS=1`, `LARP_NO_ADVISOR=1`, `LARP_LANGUAGE=en` and `LARP_SKIP_INTRO=1` (older builds ignore them).
  - The processor share for larp's start-up pipeline workers: `LARP_PRELOAD_THREADS` = half the logical processors, like the other ports' preload switches (larp's own default is 3/4). `LARP_PRELOAD` (a whole-list pass before the game) is never set.
  - **New before-Run warning `NV_DRIVER_STALL`** (a warning, never a refusal): a larp build without the fix for NVIDIA 616 to 620 (one shader that never finishes compiling, so larp holds input on its title) on a PC with such a driver. Found by the build's executable lacking the fixed builds' `LARP_NVIDIA_SHADOW_REPLACE`; the driver is read from Windows, nothing is changed. Profile table `[launch.nv_driver_stall]`.
  - The profile's notes no longer name a ray-tracing switch (`LARP_HW_RT` does not exist upstream).
- **MiniVI v2.0 (larp-based `MiniVI.exe`) is detected as its own variant `minivi-v2`** of the larp profile (PR #4 by an outside contributor): ray tracing through `LARP_HW_RT` (off or hardware), DLSS and FSR on NVIDIA, AMD and Intel cards; MiniVI v1 (`adapters/victory.toml`) is no longer picked for it. It takes larp's launch settings above. Status unverified; not run in game.

## [1.0.24] - 2026-12-06

**Unverified in game: nothing in this version has been run in game.** Covered by unit tests and by end-to-end tests with a test game that crashes on its first start.

- **A port that crashes before the game world on its first start is started once more.** On HITMAN-V7 a start can stall about 30 s while the port reads its files from disk, and then end in a crash right after its window opened, before the title; the next start passes. The cause is not proven. Bench now starts the port again, once per run, when its first start ends in a crash before the game world, with the same plan and settings, in the same run folder. The shader cache and the port's home stay as the first start left them; the save copy and the run's data folder are made fresh. The first start's files are kept in `data\attempt-1` (never deleted, also when raw data is not kept) and its events are copied into `events.jsonl` with `"attempt": 1`. The result carries the warning `PORT_CRASHED_RELAUNCHED`, saying when the port crashed, the exception, and where the first start's log is. No shot is dropped and no number is withheld. Bench never starts the port again after a close from outside, Stop or Cancel, the commit guard's stop, Bench's own close, a clean exit, or a crash after the world. A second crash ends the run as before, and the message names both crashes. `[launch] relaunch_after_early_crash = false` in config.toml turns it off; the plan and the launcher say it is on.
- **Moving the game window behind other windows no longer waits on the port.** Bench used to wait up to about 30 s there while the port's window thread was busy; the move is now asynchronous.

## [1.0.23] - 2026-12-06

Verified in game on 1.0.22 (and unchanged here): the commit guard fired on larp at 7.33 GiB free with the floor at 8192 MiB, ended larp in under a second and the PC got its memory back; MiniVI's shader cache read Warm after a run (the cache verdict fix). **Nothing new in this version has been run in game.**

- **Fixed: a second GTAVI-Bench, or Bench's test suite, could stop a running run's present capture** (one session name for the whole PC). Each Bench now uses its own session, sessions left by a crashed run are cleaned up, and a capture that ends early is recorded with a warning. Unverified in game.
- **`PRESENT_EVENTS_GAP` says plainly** when the measured shots got (almost) no present events and that they use the port's averages. summary.md's frame-time line says what the shots really used. Unverified in game.
- **A run the commit guard stopped still gets its report**, also when the stop came before the world: summary.md and the HTML name the port, say first why Bench stopped it (the same words the command line printed), and show the game process's memory from the launch to the stop (it said "RAM committed: not measured"). Every shot without frames is "not measured"; shots measured before a later stop keep their numbers; the stop stays a warning (`COMMIT_GUARD_STOP`). New report field `run.commit_guard`, `run.t0_source` `commit_guard_stop`. Unverified in game.
- **"free after" in the guard's text is read once the port's memory is given back** (half of what it held or more, within 5 s); otherwise the text gives the free commit at the stop only. On 1.0.22 it was sampled at once and read 7.3 GiB, seconds before 60.9 GB were free. Unverified in game.
- **A port in a folder named for a build is named by its own folder.** larp built into `larp\build-85b5b41\bin\` was called "build" (run folder, card, HTML file); the build folder's name is skipped now, its version still counts.
- **The plan says the commit guard is on and its floor** (one line of information; it refuses nothing).
- **A setting whose runtime is missing for the port build is not passed.** mandy without DLSS files still got `LEONIDA_DLSS_QUALITY=quality` on 1.0.21; 1.0.22 already left it out under PortWatch, and now other presets leave it out too, with the reason in `SETTINGS_SKIPPED`.
- **The report no longer says A was pressed by hand on a port that presses it itself.** ReVIctory (its own wait-for-world script) and larp (the pad script Bench writes) leave the title screen by their own press, yet the report added `TITLE_GATE_MANUAL` ("pressed by hand") although the plan said the port presses A and nobody touched the game. Unverified in game.

## [1.0.22] - 2026-12-06

**Nothing in this version has been run in game.**

- **Bench stops a port before the PC runs out of memory (the commit guard).** On a larp run, larp's private commit grew from 26 GB to 61 GB in about three minutes, until Windows' commit limit was reached: larp ended on a failed allocation, and every other program on the PC was refused memory for those seconds. While a port runs, Bench now reads the PC's free system commit (memory plus page file that Windows can still promise) every second, every half second once it is low. When it stays under 1 GiB on two samples in a row (at most 1.5 s apart) and the commit limit is not growing (a page file Windows is still enlarging makes room by itself), Bench ends the port's processes at once (only the processes the run started) and says why: which process held how much private commit, and how much was free at the stop. The reason is shown in the app, the command line and the HTML, and the report carries it as the warning `COMMIT_GUARD_STOP`. Shots measured before the stop keep their numbers. The floor is `[memory] commit_floor_mib` in config.toml (default 1024; 0 turns the guard off). Nothing before Run refuses a run because of it, and a normal run never gets near it. The stop path allocates no memory until the port is ended. Unverified in game: covered by unit tests, including one that lets the guard end a real process in its own Job.
- **larp: the NVIDIA shader-heap warning says what happened on our run.** With the heap at the driver's default (512 MB), `NV_SHADER_HEAP_DEFAULT` now adds that on a Bench run larp's private commit grew from 26 GB to 61 GB in about three minutes while it made the title's start-up pipelines, until Windows ran out of memory. The cause is unproven. Bench still never changes a driver setting. New profile key `[launch] pipelines_up_front`.
- **A crash message named the play log where it no longer is.** It said `<run>\stdout.txt`; the file is moved to `<run>\data\stdout.txt` when the run ends, and the message now names that path.
- **A video that stopped early now says why.** When the video encoder failed, the run said only "the encoder stopped"; it now adds the encoder's own error. On the larp run the encoder failed when Windows ran out of memory, which left the MP4 unfinished and unplayable. The commit guard now stops the port before that point. A video cut short by a crash is still unfinished: making it playable needs a different MP4 layout, which has not been tested and is not in this version.
- **A cache the run had just warmed no longer reads stale on a port that substitutes a setting.** The plan, the launcher's cache check and the launcher's copy of the play cache judged the shader cache with the preset's own settings, while the run warms and stamps it with the settings it applies. On ReVIctory under PortWatch on an NVIDIA card (FSR Quality instead of DLSS Quality) a cache warmed by the last run read "Stale: warmed with upscaler fsr, this run uses dlss", and the warm-up was asked for again on every run. All of them now use the run's own settings; a cache warmed with other settings still reads stale, and locked builds keep their rule (judged by the build only). Unverified in game: unit tests only.
- **The plan names the frame source a run will use.** For a port that logs no frames (ReVIctory) it said "none per frame" although the run, with Bench elevated, times every frame from the game's present events; it now says so, or says why it can't. Unverified in game.

## [1.0.21] - 2026-12-06

**Nothing in this version has been run in game.**

- **A developer switch for measuring the title screen's input: the title-press probe.** Off by default and hidden from the help; a normal run never uses it. When a developer turns it on (`launch --probe-title-press`) on a port with a key file, Bench reads the title screen's memory twice, at rest and while A is held through the key file, before its own first press, and saves what changed (`title-press-probe.json`); `probe-draft` turns that file into a draft entry for Bench's own title press (docs/DESIGN.md "The title-press probe"). It only reads the game's memory; the report carries a warning that it ran (`TITLE_PRESS_PROBE`, or `TITLE_PRESS_PROBE_FAILED` with the reason), and it never stops a run. Not run in game.
- **The hidden graphics-card-maker test override** (`--gpu-vendor`, developer only) says its runs are flagged as a warning, not "(invalid)".
- **A warning before Run when Windows describes its present events differently** (`PRESENT_EVENTS_LAYOUT`). On a Windows build whose present-event layouts differ from the ones Bench decodes, Bench cannot time frames from them (even as administrator), and the run said so only after it had ended. The plan (launcher "Before you run", the Run question, `launch` without `--run`) now says it before Run, with what the run measures instead: the port's own log, its 5-second averages, or nothing. The check reads the event manifests once per process (read only, no trace session, no administrator rights). A warning only; the run is never refused for it. Unverified on a Windows build with a mismatch (none at hand); the warning text has a unit test.
- **Stop while the launcher copies shaders from your play cache.** The copy before a run (Run on a cache that is not warm, when the port's play cache can be copied) showed only its progress and could not be stopped; it now has a Stop button beside the progress. Stop ends the copy at its next file, removes what it had copied and leaves Bench's cache as it was; the run does not go on to start the game, and no error is shown. The play cache itself is only ever read, as before. A run started from the command line already stopped its copy on cancel (1.0.19). Unverified in the launcher by hand; the copy's own cancel path has a unit test.
- **`detect` no longer says "Works" for a profile that is unverified in game.** It printed, for example, "Launch with settings [Works]" for larp. A capability Bench can drive is labelled "Works" only on a profile validated in game (status supported, reference or partial); on any other it shows the profile's own status ("Unverified", "Generic"). Labels for what Bench cannot do (Degraded, Missing) are unchanged, as is everything Bench does with the port. Text only; covered by a unit test.
- **No "Invalid" chip on the cards of older reports.** A report made before 1.0.11 (when flags could still invalidate a shot) still showed a red "Invalid" chip on its shots, an "Invalid" legend row, an "N SHOTS INVALID" pill and "(N shots flagged invalid)" beside the score, when its card or HTML was shown or made again. Those shots now get the amber WARNING badge with the old report's reasons on their legend row, the run's own old flags are "whole run" warning rows, the pill reads "N SHOTS WITH WARNINGS" and the score line "(N shots with warnings)". The stills mosaic no longer adds "(invalid)" to a tile: a shot without frames says "fps not measured", a measured shot an older report tagged says "(with warnings)". No number changes; reports made by 1.0.11 and later look the same as before, except the mosaic text. Covered by unit tests.
- **Python prototype (`gtavi_bench/`, not part of GTAVI-Bench.exe):** its run lines say "Completed" / "Did not complete" and "N/M shots measured" instead of "Valid" / "Not valid" and "shots valid". Its report module is marked out of step with the tool: it still uses the pre-1.0.17 rule for 5 s averages and can still mark shots invalid; its tests are written to those rules, so they were not changed.
- **A run the watchdog has ended gets no late files beside its report.** When the run's own close path finished after the watchdog had already written the report, it still wrote `stills.json`, `video-markers.json` and a copy of `play-log.log` at the top of the run folder, which the report did not reflect. It now writes none of them once the watchdog has fired (the events it logs were already limited in 1.0.19). Unverified in game; no test covers the late path end to end.

## [1.0.20] - 2026-12-06

**Nothing in this version has been run in game.**

### Fixed

- **Lower scores on runs without per-frame times.** When Bench has no per-frame times for a shot (it was not run as administrator, and the port logs only its 5 s averages, as HITMAN-V7 does), each shot's numbers come from the averages that overlap it (since 1.0.17). An average that straddled a shot's end or start also covered the teleport or load next to the shot, and its stall was counted inside the shot by the part that overlapped it. A shot then showed a longest frame of up to 838 ms that was never in it, and lower frame rates; on one HITMAN-V7 run the score fell from 879 to 501, mostly from these stalls. Now an average that straddles a shot's edge counts only when more than half of it lies inside the shot; one mostly outside is left out, and the per-shot note says how many were. A shot that no average lies mostly inside still takes the one that overlaps it most, so every rendered shot still gets numbers. Runs with per-frame times or per-second summaries are unchanged. Unverified in game; checked by rebuilding the reports of earlier runs.
- **larp's plan said "Press A yourself".** It no longer says "Press A yourself" beside "the port presses A itself": it says larp's pad script presses (unverified in game), and to press A only if the game stays on the title screen (`PORT_PRESSES_A`). The run says the same while it waits for the world.

### Added

- **Bench's own title press, in the title's memory (inactive until its map is measured)** (`bench_win::mempress`, docs/DESIGN.md "Bench's own title press"). For a port with no key file, Bench can press A by writing the title's pad field in the process it started, after the port takes input (larp: once its pipeline hold is over), with the port's own presses kept as the fallback. It needs a measured `title_press` entry in the camera map; **none is shipped yet, so nothing changes for users**. Unverified in game. Any failure leaves nothing written and is a warning with its reason (`MEMORY_PRESS_FAILED`). New profile keys `[title_press] memory` and `after_log` (larp has both).

## [1.0.19] - 2026-12-05

**Nothing in this version has been run in game.** It is checked by unit, report and end-to-end tests with a fake game, and by a plan-only `launch` (no `--run`) for larp.

### larp

- Bench passes `-- -skipToIIS` after larp's switches, as larp's release launcher does, so the intro video is skipped (new profile key `[launch] argv_tail`). It always comes last, after any `--port-env` or pre-warm `--set` pairs, and is not added when a command line is given in full.
- `LARP_FSR_PATH` (the port's own program folder) uses backslashes on Windows.
- The pad script that presses A on the title screen lasts 30 minutes (a press every 30 s), as long as Bench waits for the world on a warm-up pass; it ended at 20 minutes before. A test keeps it as long as Bench's waits.
- "No frame-rate cap" is `LARP_FRAME_RATE=1000`, the highest larp takes: it refuses 0, and leaving it unset keeps the cap of the title's own settings. It was run at 60 and flagged before. How the game runs above 60 fps is not known.
- A pipeline list with no compiled pipelines yet reads "cold" ("no compiled pipelines yet"), not "stale".
- larp as a whole is still unverified in game (one partial run reached the game window, 1.0.18).

### NVIDIA shader-heap warning

- **A warning before Run when NVIDIA's shader heap is too small for larp** (`NV_SHADER_HEAP_DEFAULT`).
  - Driver setting `0x001ABC0F` is the address space NVIDIA's driver reserves for compiled shaders: 512 MB for DirectX 12 when nothing sets it. larp's authors advise 1024 MB (2048 MB on cards with 12 GB or more) against "device lost" crashes after some minutes of play.
  - Before Run, Bench reads the value for the port's own program (`larp.exe`, not the game's exe), looked up by its full path, then by its name: its driver profile's value, else the global profile's, else the driver's base or default value, each worded as what it is.
  - When two driver profiles name the program (for different folders), the warning says the value could not be told, and why. Both NVAPI setting layouts are read (older and newer drivers); the driver library is loaded once per Bench process.
  - Below 1024 MB, the launcher and `launch` (plan) show the warning: the value now, what larp's authors advise and how to set it (NVIDIA Profile Inspector, or `larp nv-profile` on larp versions that have it).
  - Read only: Bench never changes a driver setting. A warning only: the run goes ahead, and the report and the result card list it with its reason.
  - No NVIDIA card, or a driver that can't be read: no warning; the run's events say it was not checked and why.
  - New profile key `[launch] nv_shader_heap_min_mb` (only profiles with it are checked; larp: 1024).
- `launch` without `--run` prints the warnings the launcher shows before Run, each with its reason, and honours `--output` for them.

### Results and reports

- **A slow 5 s average counts once.** An average over 50 / 100 ms that straddled two shots was counted in each of them, so the run's totals and the score's hitch rates counted it two or more times. Its marks now go to the shot with the larger part of it (ties to the earlier one); the 250 ms / 1000 ms lower bounds count its certain frame once too.
- **A shot the per-frame log misses keeps its frame times.** When the port's per-frame log is empty or stops before a shot, that shot takes the port's 5 s averages or per-second summaries that cover it, with the new warning `FRAMES_FROM_SUMMARY` naming the source. An empty per-frame log no longer counts as a per-frame source.
- **One unreadable row no longer stops the report.** Rows of the per-frame log whose frame time is not a finite number above 0 (NaN, inf, 0, text) or whose time cannot be read are skipped and counted, with the warning `FRAME_ROWS_SKIPPED`. A per-second summary line with a value that can't be read ("1.2.3") is left out instead of stopping the report.
- **No validity verdict in anything you read.** A shot without frame times is "not measured" (not 0.0 or "NOT VALID") in the app and in `launch --run`, which also prints every warning with its reason. The HTML's "Valid" column is "Measured" and its "Validity" section is "Warnings". `summary.md` says how many shots were measured and lists the warnings (it said "Validity: valid / INVALID"). The run's last line is "Done: 9 of 10 shots measured."
- **Two new warnings, with their reasons in the report, card and HTML:** `PRESENT_EVENTS_GAP` (Bench's own present capture lost events or could not follow some presents to the screen; its frames are kept, they were all thrown away before) and `CAMERA_NOT_RESTORED` (the camera or clock could not be fully put back in the game after the run).
- **Nothing on the result card's legend is cut off.** Each warned shot gets its own legend row, every row wraps, and the card grows with it.
- **The app keeps every warning's reason next to the result image** (they disappeared once the image was shown).
- **A shot's still is never a black picture taken as fresh** after the game window was resized: the copy is trimmed to the captured image, and a window wholly outside it is an error with its reason.

### Run control

- **A short run on a cold cache marks only the shots it played as warm**, so the next full run is still warned about the others.
- **A run thread that comes back late can't touch the next run**: the crash guard, the fatal-error handler and helper threads belong to the run that started them, and late events are only added to that run's existing events file.
- **Stop works during the camera setup and the wait before the path**: the setup stops between scans and before the pin, and writes nothing into the game when cancelled; Stop during the wait is "cancelled", not "the process exited".
- **One copy into a shader cache at a time**: a run's start and the launcher's play-cache copy no longer write into the same cache together, and a refused start gives the run slot back.
- `--port-env` treats a port as a locked build only when its profile says the build fixes its settings (`upscaling.fixed_by_build`), not when Bench has no preset setting for it.

### Windows layer

- **Closing the game waits its full time**: when the game had already closed its window and the second close request could not be sent, Bench force-stopped it after a third of the timeout, while it could still be writing its caches.
- **A pin that fails half way can be undone**, and putting the camera back tries every patched place, names the ones it could not, and tries again on exit.
- **The signature scan reads memory that is only partly readable**, so a match there is no longer missed (and a signature found twice can't look unique).
- **Bench's own present capture keeps its frames when some events are lost** (they were all dropped before); the loss is the warning `PRESENT_EVENTS_GAP`.

### Safety

- **A launch whose switches or start folder would name your own layer data** (the VIctory family's, Leonida's, the owner-layer homes or the port's own prefix folders) is refused before Run, in the launcher, `launch` (plan) and the run alike. The port's program folders and read-only switches are allowed.
- **Showing a plan writes nothing**: the launcher before Run and `launch` without `--run` no longer write Bench's folder map; only a run does.
- **The game inherits only its output handle** from Bench, not every handle Bench has open.
- **`report --from` never damages the run's HTML**: the new file is written beside it, read back, and only then renamed over it.
- **A report from elsewhere can't make the HTML link to or embed anything else**: the frame-time log link takes only a bare file name, and stills are read only from inside the run folder.
- The unused profile key `[launch] preload_in_stdout` is removed (a preload printed only on the console is known by its lines on every port). A test now fails on any profile key no part of Bench reads, so a misspelt key is caught.

## [1.0.18] - 2026-12-05

### Added

- **A profile for larp**, CNF's "Community Enhanced Fork" of VIctory (`adapters/larp.toml`, status unverified). It was read from its public source (commit `85b5b41`) and its 2026-12-05 release. **Everything below is unverified in game.** One partial run, on a build of larp's public source at `85b5b41` (not the release exe), reached the game window, made its DLSS context for a 2560x1440 internal size and rendered frames; the window was then closed before the title press. The title press, world entry, camera and clock pin, the PortWatch verdict and the cache verdict are not proven.
  - **Detection:** `larp.exe` and its strings (`LARP_CACHE_DIR`, `LARP_DATA_DIR`, `LARP_INPUT_SCRIPT`, `larp-image-`). This also works when the release folder is picked: its `bin\larp.exe` is found. The launcher shows it as Partial (amber) until a run in game.
  - **Launch:** `larp.exe run <game> --execute --console <series-x|series-s>`. The port gets its own cache, data and `LOCALAPPDATA` folders under Bench's home and the run, and the user's own `LARP_*` variables are left out.
  - **Settings, through its variables:**
    - Output resolution: `LARP_RESOLUTION`.
    - Upscaler: `LARP_UPSCALER` (DLSS or FSR; the game's own upscaling for "title").
    - Upscaler mode: `LARP_UPSCALER_SCALE` (Quality 0.6667, Balanced 0.58, Performance 0.5, Ultra Performance 0.3333; DLAA as 1 with DLSS).
    - Frame generation: `LARP_FRAME_GENERATION` and `LARP_FRAME_GENERATOR`, up to 4x.
    - Frame-rate cap: `LARP_FRAME_RATE`, 30, 40 or 60 (what larp's release allows). "No cap" runs at 60 and is shown as a `SETTINGS_UNCONTROLLED` warning.
    - Ray tracing has no switch: it is left to the game, with the same warning.
    - XeSS, a picture without an upscaler, borderless, and 5x/6x frame generation are refused by name.
  - **Title screen:** larp has no key file. Bench writes a timed pad script (`LARP_INPUT_SCRIPT`) that presses A every 5 to 30 s for up to 20 minutes. larp gives the game no input while it remakes the pipelines of earlier runs, so the presses that land after that pass the title.
  - **Runtimes:**
    - NVIDIA's DLSS files: `LARP_DLSS_PATH`, found in the release's `bin\dlss`. If they are not found, the run is flagged `DLSS_UNAVAILABLE`.
    - AMD's FSR files: `LARP_FSR_PATH` = `bin\fsr`.
  - **Frame times:** from Windows' present events when Bench can read them, else larp's 5 s stats line. Its "(<n> being made)" pipeline count is read too.
  - **Camera and clock:** pinned from outside, as for the other VIctory-family ports. The game image (`larp-image-*.dll`) is found by the camera map's bytes.
  - **PortWatch:** read from its "DLSS: feature made render=… output=…" line.
  - **Shader cache:** larp's list (`pipelines/created-pipelines.bin`) and its one-file-per-pipeline folder (`pipelines/blobs/`) are read; new profile key `[shader_cache] compiled_dir`. Nothing is built before the game: larp's only such step translates every shader of the game, and is never used. A cold cache is warmed in game.
  - **Closing:** larp is closed with the window's close message, as larp ends the game on it.
- Profiles may name the port executable's folder as `{layer}` in their launch variables.
- Profiles may list `[launch] read_only_env`: variables that name a folder of the port's own program files, which the port only loads from, such as larp's `LARP_FSR_PATH`. The plan's check that no variable names the user's own layer data skips them, as it already skips the profile's runtime folder.

### Fixed

- The warning `SHADERS_TRANSLATED_DURING_MEASUREMENT` gave the first shot's count as if it covered all the shots it listed (a run with 16, 1 and 76 shaders in three shots said "16 shaders"). Its text now gives the total and each shot's count. A report made before this keeps the old text until it is regenerated with `report`.
- `summary.md` printed "Settings used: None, None, None None, … (DIFFERS: )" for a port whose settings can't be read back from the run (Darner, longroad and others without that read-back). It now says they were not read back and not checked, and gives what was asked for; a single value that wasn't read is named as such.

## [1.0.17] - 2026-12-05

### Changed

- **No port translates all the game's shaders before launch any more.** HITMAN-V7, ReVIctory, Darner, longroad, mandy (Leonida), jaxe, MiniVI and kilo-nvidia/VIctory-NVIDIA used to run a `shaders` step on a cold cache: about 25,770 shaders, 73 to 174 s on every processor Bench allowed before the game started. Every one of these ports translates a shader the first time the game uses it (read in each port's source), so the in-game warm-up route now translates the shaders it uses and makes the pipelines it uses. **Proven in game for HITMAN-V7 and longroad** (truly cold cache, build 313998b: 2,295 and 2,322 shaders translated in game, the cache reads warm afterwards); **unverified in game for the other ports** (not run yet).
  - Kept: `warm --used`, which makes only the pipelines earlier runs drew with, and translates only their shaders (HITMAN-V7, ReVIctory, mandy, jaxe; and VIctory with a used list of 1000 or more, which used to let the port's own preload run, and that preload translated the whole game first). Without such a list nothing runs before the game. **Unverified in game.**
  - A profile that still names a `shaders` step (an old or edited profile) has it dropped when read; the plan lists it as retired. There is no opt-in. **Unverified in game.**
  - Cache verdicts are unchanged: a cache is warm after an in-game warm-up, and a cold cache still asks for one (or `--no-warmup`). **Unverified in game.**
- **Time left:** a launch with nothing to run before the game no longer plans a precompile step. The warm-up's learned length prefers warm-ups recorded since 1.0.17; older ones get 20 s more settle, as their shaders had been translated before the launch. **Unverified in game.**

### Added

- **Shaders first used during the measured shots are counted.** The ports' "shader translated" log lines inside each measured shot go into the report (`shader_cache.measured_pass_shaders`) and the run's events (`measured-pass-shaders`). A count above 0 is the warning `SHADERS_TRANSLATED_DURING_MEASUREMENT` on that shot, with its reason; the shot still counts. A port whose log has no such line shows "not measured". Unit tests. **Unverified in game.**
- `launch --port-env KEY=VALUE` (repeatable; pull request #2 by Lesloo): a port's own switches for one run, so a port's developer can compare them on Bench's fixed shots. They go through the port's `--set` where it has one (VIctory's `play` clears inherited switches), else its environment. Never saved. The run starts with a warning and the report flags `PORT_SWITCHES_SET` (warn), naming them: the port did not run as it ships.
  - Checked in the plan, before Run (`bad-port-env` with the reason), as the run checks them. Refused: a name without the profile's prefix; any switch for a locked build (`victory-locked`: nothing a locked build drops is passed); a switch Bench, the preset or the shader pre-warm sets (presets are not changed per run, as with `--set`); a preload or shader build before the game (never all shaders); a switch that names a folder or a file, or a value that looks like a path.
  - On PortWatch a run with port switches is "closest" (`PORTWATCH_CLOSEST`, a warning), never an exact PortWatch result.
  - The shader cache check doesn't know the switches, so a cache that reads warm is taken as unknown: pass `--warm-then-run` (or `--no-warmup`).
  - **Unverified in game** (not run in game with these checks).

### Fixed

- **A shot the game rendered always gets frame-time numbers.** Without administrator rights Bench has no per-frame source for a port that logs only its 5 s stats-line averages (HITMAN-V7, ReVIctory, Leonida), and a shot used to take only the averages whose whole interval lay inside it: a 10 s shot got one average (HITMAN-V7 `busy-road-streaming`: median = p95 = 104.1 ms) or none, and then showed "not measured" and dropped out of the shot count. Every average that overlaps a shot now counts, its frames weighted by the part of its interval inside the shot; adjacent shots split an average without counting a frame twice, and the run's pooled numbers take the same parts. "Not measured" stays only for a shot no frame data overlaps. Per-second summaries (longroad, Arbor-mix) keep their rule (whole seconds inside) and fall back to the overlapping parts only when no second lies wholly inside, so their existing numbers do not change. Unit tests; existing runs regenerated with `report`. **Unverified in game.**
  - What changes in existing numbers: for a stats-line-average run, every shot's numbers (and so the score, percentages and averages) now include the parts of the averages at its edges; runs on per-frame logs, present events or per-second summaries are unchanged.
  - The reason stays visible: `APPROXIMATE_FRAME_TIMES` says the numbers come from the port's N-second averages overlapping each shot (and now also appears in the launcher's result warnings), the result image's line reads "Frame times: the port's 5 s averages overlapping each shot (approximate)", and the HTML report lists, under the per-shot chart, how many averages lie behind each shot and how many of them in part. Report: `frame_time_source.average_s`, segment `context.summary_lines` and `context.boundary_units_weighted` (schema, additive).
- **The plan says when a run will copy a seed cache.** A `launch` without `--run` said "shader cache: Cold" and "`warm --used` (... there is none yet: skipped)", but the run then copied a seed from another GTAVI-Bench cache of the same profile (found through the tool's cache registry; 25,774 files, 1.25 GB, 119 s) and `warm --used` did run. The launch plan now has a `seed` line (Warm shaders and run only: from where, about how many files and bytes, when that cache was written, and that the seed's pipeline book makes `warm --used` run), and the before-the-game line reads "the seed brings one: it runs". The launcher's shader notice says the same before Run. Read only: the plan copies nothing. Unit tests. **Unverified in game.**
- longroad with ray tracing on (pull request #2 by Lesloo): the family's `{P}_BVH_BUILDER=1` is, in longroad, an early software builder its menu calls "slow, broken" that also reserves 3.2 GB up front, while longroad's real ray tracing is the card's own (`LONGROAD_HW_RT=1`, already set). The longroad variant now sets `BVH_BUILDER=0` and turns the stand-in ambient light off (`AMBIENT=0`), as longroad's own launcher does, so its RT runs measure what longroad actually runs (checked against longroad's source at 87feabe; unverified in game through Bench). longroad ray-tracing results from earlier versions are not comparable with later ones. `ray_tracing=software` is skipped for longroad, with a warning. No shipped preset turns ray tracing on.
- `victory-locked`'s second source gave Arbor-mix's commit as `fddcfab`: it is now the full id (`fddcfab951ca1280f3ed3af478efd98597b70192`), as `test_profiles_are_data_with_sources` asks of every source (the short id came with 1.0.15; master's Python tests have failed on it alone since 1.0.16's push). Pull request #3 by Lesloo.

## [1.0.16] - 2026-12-05

### Fixed

- **Arbor-mix's locked release builds (fps, pw) no longer ask for a new warm-up when only the preset changed, and the two builds no longer share one cache.** Before, a cache warmed with one preset was "stale" for any other preset, though these builds play their own built-in settings, and Run was refused until it was warmed again. The fps and pw exes, side by side in one folder, also shared one shader cache and one home, so each one's warm-up made the other's cache "stale" (another build's stamp).
  - These builds' cache is now judged by the build alone. Each locked exe gets its own cache and home. The folders the two shared go to the build that warmed them; the other build starts with new folders (nothing is moved or deleted).
  - Unit tests only. **Unverified in game.**
- **A port that is closed from outside is no longer called a crash.** Exit code `0xFFFFFFFF` (Task Manager, `taskkill`, a closed window) used to be reported as "The port crashed", and a port that ended before its first frame as a world-entry timeout. Now the run says in plain words that the port's process ended, with the exit code and the phase ("while loading", "during the run"), and says "crashed" only with crash evidence: an exception code, a crash dump, or the port's own crash line. Fake-game end-to-end test. **Unverified in game.**
- **Moving the port's data folder aside at the end of a run no longer fails on a file the port still holds.** Bench now waits up to 10 s for every process of the port to end, and retries the move for 5 s while a file is still held (`os error 32` in a 2026-12-05 run; `os error 5` was not reproduced, it would have the same cause). If it still fails, the folder is put back as it was, and it stays a note, never a failed run. Unit tests. **Unverified in game.**
- **No `TITLE_PRESS_RETRIED` after the first press worked.** The draw counts come from the play log, read seconds late: Bench sent a second press, and reported a retry, though the title had already been left. A retry now waits until the counts read reach 10 s past the press, and a press sent after the title was left no longer counts as a retry. Unit tests. **Unverified in game.**
- **Locked builds get nothing they drop.** No `--set` switch (1.0.15 still passed five, `VICTORY_LIVE_FILE` among them), no menu settings file and no `VICTORY_PRELOAD_JOBS` (the build clears it; the priority and processor limits still apply). The lower-case key file is unchanged. The plan says "the build's own; Bench sets none" instead of "upscalers the tool can set: DLSS…", and `detect` says "launched with the build's own settings" instead of "Works: 0 of 9 applied". Unit tests. **Unverified in game.**
- **`launch` without `--run` names the folders under `--output`.** The plan used the saved results folder for its cache check and folders even when `--output` named another. It now uses `--output`, and lists the results folder, the run folder, the port's home, the shader cache and the preload mark.
- **The plan says whether the stills mosaic will be made** (on by default; off with `--no-mosaic` or the main screen's checkbox).
- **Clearer `DISK_ACTIVITY`:** the warning says the busiest disk's median over the shot, and the host context says its figure is the median over the whole measured run, so a shot at 86 % and a run at 7.6 % no longer look like a contradiction.
- **Clearer HUD check:** it looks for the game's minimap and money text only. Its detail and `HUD_VISIBLE` now say so: on-screen prompts (phone, TV) and the port's own FPS counter are not looked for.
- CHANGELOG: the 1.0.1, 1.0.2 and 1.0.3 headers carry their dates (never released separately; included in 1.0.4).
- Not run in game: **unverified in game**.

## [1.0.15] - 2026-12-05

### Fixed

- **Bench presses A on the title screen of Arbor-mix's locked release builds (fps, pw) too.** These builds clear Bench's switches and its upper-case `VICTORY_*` variables at start, so until now the tool said to press A yourself on every run.
  - **How:** the build clears only names that start with upper-case `VICTORY_`, but reads its key file through Windows' environment lookup, which ignores case. Bench now names the key file in the lower-case `victory_KEYS_FILE` for these builds only, and presses A through it as on other ports. It relies on that case-insensitive read (Arbor-mix v1.0.1, `fddcfab`, read from source); a later Arbor release could close it.
  - **Nothing else goes through:** the key file is the only lower-case variable Bench sets for them; it changes no game setting. The ignored `--set VICTORY_KEYS_FILE=` switch and the ignored `VICTORY_SKIP_WARM_DIALOG` are no longer passed to these builds.
  - **Confirmed at run time:** Bench presses only once the build's play log says "keys are read from a file as it grows". If the log has not said it 10 s after the title screen could take a press, the run goes on and you press A yourself: the overlay and app say so, with the reason, and the report gets a warning (`KEY_FILE_NOT_TAKEN`), never an invalid run.
  - Before the run, the plan, the warnings and `detect` say Bench presses A through the key file when the build takes it, else press A yourself (`KEY_FILE_UNCONFIRMED`, shown before Run, not reported).
- Not run in game (code and tests written; tests not yet run when written): **unverified in game**.

## [1.0.14] - 2026-12-05

### Changed

- **The stills mosaic is on by default, and its checkbox is on the main screen.** Every run now also saves `<run>-mosaic.jpg`: one picture, about 3840 px wide, with a screenshot of every shot labelled with its name and average fps.
  - The checkbox is under "Produce evidence screenshot": **Save one picture with a screenshot of every shot** (ticked). It is gone from Settings > Advanced.
  - `launch` makes it without a flag. `--no-mosaic` skips it. `--mosaic` (and the older `--stills-mosaic`) are still accepted and change nothing. `[output] stills_mosaic = false` in a config still turns it off.
  - **Saved launcher settings:** the choice is saved under a new key (`advanced.mosaic`). The old Advanced checkbox (`stillsMosaic`) was off by default, so a saved value of it was a default, not a choice; it is ignored, and the mosaic is on after the update. Your choice from now on is kept.
  - **It adds nothing to the run.** The mosaic is made after the run, from the shot stills the run takes anyway (they are taken whether or not the mosaic is on); no extra capture, video or shot, and nothing inside the measured pass. Estimated cost: a few seconds after the last shot and a few MB of disk per run (not measured).
  - **It never fails or invalidates a run.** A shot without a still is left out and the report notes how many shots are in it; a run with no stills, or a mosaic that can't be written, gets a note with the reason. A run that recorded no shot in full gets no mosaic, as it gets no result image.
- Not run in game (unit and end-to-end tests only): **unverified in game**.

## [1.0.13] - 2026-12-05

### Fixed

- **A port's warm-up could still freeze the PC by building its whole pipeline book** (twice on 2026-12-05, Arbor-mix). No port builds every pipeline through Bench any more:
  - **The full preload is retired.** The launcher's "Shader warm-up" checkbox and the profiles' full-preload tables (victory, MiniVI, Darner, longroad) are gone. `[prewarm] full_preload` in a config is read and ignored, and the launch plan says it is retired; the CLI's `--full-preload` is accepted, ignored and says so. The warm-up is the in-game route pass: the port builds the pipelines the route uses, and where a port can build its list of pipelines used earlier (`warm --used`), that list goes first.
  - **Arbor-mix locked builds (fps, pw) no longer preload everything before their window.** They run a full preload at every start unless their "preloaded" mark matches the pipeline book. Bench now writes that mark before each launch, in Bench's private home for the port (never your `%LOCALAPPDATA%\victory`), with the book's current size, and records the write beside it so a mark Bench wrote is never taken as a finished preload. The launch plan shows it. If the mark can't be written, the run goes on with a warning (`PORT_PRELOAD_NOT_SKIPPED`).
  - **NVIctory's warm-up dialog is skipped** (`VICTORY_SKIP_WARM_DIALOG=1` for the `play` family): it offered a precompile before the window and could stall an unattended run.
- **A hard processor limit for every port.** The pre-launch shader commands and the port, until its game window opens, run in a Windows job with a CPU rate hard cap: preload jobs over logical processors (half by default), set by Advanced settings → **Preload jobs** or `--preload-jobs N`. It is lifted when the window opens, so the in-game warm-up and the measured pass run without it (and it is checked again at the measured pass's start). If Windows refuses the limit, the run goes on with a warning (`CPU_LIMIT_NOT_SET`). The launch plan shows the limit; run events record it (`cpu-limit`, `cpu-limit-lifted`).
- Verified by unit and end-to-end tests (fake game: limit set at launch, read back, lifted). **Verified in game** on 2026-12-05 with the 1.0.13 exe: an Arbor-mix locked build (pw, v1.0.1) starts to its title with its forced preload skipped (window 2.5 s after launch, processor limit set then lifted at the window); a complete warm-up + short run on the plain Arbor-mix build (4 of 4 shots, no pre-launch build, limit lifted at the window, priority back to normal for the measured pass). **Not verified:** a full run on a locked build (it still needs A pressed by hand), and the other ports.

## [1.0.12] - 2026-12-05

### Fixed

- **A shader warm-up started from Bench could freeze the PC.** On a 24-thread PC, Arbor-mix's own preload (started by "Warm shaders and run") translated on every thread, then made 88,825 pipelines in 23 processes, each running the graphics driver's compiler threads, all at normal priority: the desktop drew one frame every 30 s and nothing could be closed. Bench set no limit. Now:
  - **Preload jobs are capped.** Bench sets the port's own preload jobs switch (`VICTORY_PRELOAD_JOBS` for kilo-nvidia, NVIctory, Arbor-mix and the rest of the `play` family; `DARNER_PRELOAD_JOBS`; `LONGROAD_PRELOAD_JOBS`; profile key `[launch] preload_jobs_env`) to half the logical processors, at least 2. Your own value of that variable is kept (the profile's scrub used to drop it). Advanced settings → **Preload jobs** (`[prewarm] preload_jobs`, CLI `--preload-jobs N`) sets it; 0 is automatic. MiniVI's preload has no such switch: only the priority limits it.
  - **The port starts below normal priority**, and so do its children (the preload and its pipeline processes) and the pre-launch precompile commands. The port goes back to normal priority when the measured pass begins, so the measured shots run as before; a "Warm up shaders" pass stays below normal.
  - **Bench's 1 s samplers run above normal**, so their samples keep their pace while a preload fills the cores (they had slowed to one per 7-9 s).
  - The preload's time left follows the cap: the pipeline step is expected to take longer by the earlier preload's processes over the capped ones (a preload before 1.0.12 counts as the logical processors less one). The processes a preload used are now recorded.
  - The launch plan (`launch` without `--run`, and the launcher's plan) shows the cap and the priority rule; run events record them (`preload-cap`, `priority`).
- Verified by unit and end-to-end tests (fake game: started below normal, back to normal); **not run in game**.

## [1.0.11] - 2026-12-05

### Changed

- **Bench warns; it does not invalidate. Only missing data is "not measured"** (owner, 2026-12-05: "not cause for invalidation, just cause for a warning", "i don't want any stealth invalidation"). No flag can make a run or a shot invalid any more, drop a shot from the score or the averages, or make the score provisional. A shot is valid when it has frame times; a shot without any is "not measured". Every flag that was invalid is now a warning (old → new severity):
  - `PRESET_MISMATCH` (effective settings differ from the preset, on any port): invalid → warn
  - `CAMERA_NOT_PINNED`, `CAMERA_DRIFT`, `CAMERA_UNCONTROLLED`, `CAMERA_PATH_UNAVAILABLE`, `CAMERA_STATE_DRIFT` and a camera map's other "invalid" watches: invalid → warn
  - `SHOT_NOT_READY`, `SHOT_UNSCOUTED`, `SHOT_FOV_NOT_SET`, `PATH_UNSCOUTED`: invalid → warn
  - `FOCUS_UNAVAILABLE`: invalid → warn; the shot is no longer left out of the run's, the categories' and the lighting's pooled frames
  - `WINDOW_MINIMIZED` (run and shot), `SETTING_CHANGED_IN_SEGMENT`, `SEGMENT_INCOMPLETE`: invalid → warn
  - `WARMUP_PASS`, `GPU_VENDOR_OVERRIDDEN`: invalid → warn
  - `NO_VALID_SHOTS`: invalid → warn, now raised only when no shot has frame times
- Every warning shows its reason, run-wide ones included. The result image gives a shot with warnings an amber WARNING badge, and its legend lists each run-wide warning with its code and detail ("whole run: preset mismatch (PRESET_MISMATCH): upscaler: run 'dlss', wanted 'fsr'") and each shot's warnings. The app's result lines list each warning with its reason ("Warning: PRESET_MISMATCH: ...") instead of bare codes, and count "N/M shots measured".
- Reports made before 1.0.11 keep their recorded verdicts, but an "invalid" flag in them is read as a note: the score is no longer marked provisional for it.

## [1.0.10] - 2026-12-05

### Fixed

- **Invalid is only a tag** (owner, 2026-12-05). A run measured in full showed every shot "Invalid", the score "Not measured" and no reason when one run-wide invalid flag was raised (a third-party 1.0.8 run on an Arbor-mix locked build). Now every measured shot counts in the playable %, the average fps and every score part, valid or not, whatever its flags (camera moved, focus, softened image included); only a shot without frame times stays out. Invalid shots keep their red Invalid tag and their numbers, undimmed. The label says "1 shot flagged invalid" instead of "1 shot dropped"; an invalid run's total is still marked provisional with its reason. The highest average fps counts every measured shot.
- The result image never said why a run was invalid when the reason was run-wide (a flag with no shot, such as `PRESET_MISMATCH`). The legend's Invalid line now starts with the run's own reasons, code and detail ("whole run: preset mismatch (PRESET_MISMATCH): upscaler: run 'dlss', wanted 'fsr'"), then each invalid shot's.
- Arbor-mix locked builds (`victory-locked`) were judged against preset settings they cannot apply: their built-in output and upscaler, read back from the play log, made `PRESET_MISMATCH` (invalid) on any preset that asked for something else. A setting the port's profile cannot set is now `SETTINGS_UNCONTROLLED` (a warning: "ran at its own defaults"), never a mismatch, on every port. Unverified in game.

### Changed

- A port's first run estimates its load times from other ports' recorded loading on this machine (`load-stats.json`: launch to title, title to world), else from realistic defaults (title 26, world 42, settle 26, camera 10 s), instead of fixed 60/90/60 s: a MiniVI short run's estimate goes from 363 s to about 233 s (241 s actual).
- MiniVI no longer gets three switches it does not have (`VICTORY_LIVE_FILE`, `VICTORY_SCRIPTED_INPUT_ONLY`, `VICTORY_ADVISOR_FIRST`).

## [1.0.9] - 2026-12-05

### Changed

- Running GTAVI-Bench without administrator rights is now a clear warning in the launcher (owner, 2026-12-05): "Not running as administrator: no frame-time CSV" for a port with its own frame log, and "Not running as administrator: no frame-time CSV, no per-frame times" for a port without one. Both say that no `frame-time-log.csv` (the PresentMon-format log) will be written, both use the warning colours (the blue "More data with administrator rights" note is gone), and both keep the **Restart GTAVI-Bench as administrator** button. The pre-run warning says the same: "No frame-time CSV (frame-time-log.csv, PresentMon format): Bench writes it only when it runs as administrator."

## [1.0.8] - 2026-12-05

### Added

- MiniVI (`MiniVI.exe`, github.com/Androtim/MiniVI) has its own profile, `minivi` (PR #1 by Androtim), instead of the generic `victory-menu` with a "renamed executable" warning. "Warm shaders and run" translates the game's shaders with the four `play` defaults that are part of MiniVI's translation key (`VICTORY_EARLY_DEPTH`, `VICTORY_NAN_SCRUB`, `VICTORY_BVH_MISS`, `VICTORY_EXACT64`), since its `shaders` command does not apply them; the full preload is `VICTORY_PRELOAD=1`. DLSS ultra performance is not offered (MiniVI has no such mode), its cache is judged without `warmed` marks (it writes none under Bench), it is never seeded from `%LOCALAPPDATA%\victory` (the reference's home), and it never asks a download question on its console (`VICTORY_NO_CONSOLE=1`).
- The result image shows three run facts (owner), in a right half beside the info lines, which now wrap to the left half: time played (the game process's time from launch to exit), the highest average fps (the best counted shot, named) and VRAM used by the game (dedicated, peak, with its median; shared GPU memory said apart, never added). A caption names the process the figures are for; each says "not measured" when its source is missing. The RAM card adds Task Manager's figure for the game ("Task Manager's Memory column: 8.1 GiB peak", the private working set).
- "Produce evidence screenshot" in the launcher's main menu, on by default (`--no-evidence-screenshot` on the CLI): one screenshot of the house yard and drive at the middle of its measured window, saved as `evidence-screenshot.png` beside the HTML at the run's output resolution. A window capture smaller than that is resized to it (Lanczos-3), and the report and the result image say "upscaled from WxH". The shot is `house-yard-wide` by default (in code, so the standard path is unchanged); a path may name another (`evidence_screenshot_shot`).
- Short run (owner: "build a fast mode with only those 4 shots"). A launcher checkbox, **Short run: 4 of the 10 scenes** (off by default, saved), and the CLI flag `--short` measure only Kitchen, House yard, Busy road (streaming) and Swamp village: 88 s of timeline instead of 253 s. The set is data (`paths/standard.shot-sets.toml`, checked when loaded: unknown or repeated shot ids are refused), so `standard.json` and a full run's path sha256 are unchanged. The warm-up visits only those 4 places. Every estimate follows the short path: the launcher's expected length, TOTAL TIME LEFT, each shot's time left, progress (100 % at the last of the 4 shots) and the warm-up estimate. The report records `run.shot_set`; the score comes from the 4 shots; the result picture and the HTML say "Short run · 4 of 10 scenes". Comparing a short with a full run says the shot sets differ and leaves out the run totals; short runs compare normally with each other. A short warm-up marks the shader cache as warmed for the short run only, so a full run reads it as partial.

### Changed

- A run that cannot pin the camera is refused again before the launch (owner, 2026-12-05: "no, refuse such runs"): the port cannot pin, there is no camera map for the game build, or the map is unusable. The launcher disables Run as soon as the port and preset are picked and says why in plain words: "Can't pin the camera for this port (no camera map for this game build), so the run can't be compared. Not started." The warn-and-continue path, the "camera not pinned: not comparable to pinned runs" words on the result picture and in the HTML, and `validity.camera_pinned` / `validity.comparable_to_pinned_runs` are gone; old runs that went ahead unpinned have their shots marked invalid for the missing pin when their report is made again. A pin that fails or is lost during a run still stops it.
- Every warning Bench can know before the launch is shown in the launcher before Run is pressed, as soon as the port and preset are picked, under "Before you run", and again on Run's question (owner, 2026-12-05: "why didn't it tell me before the run"): PortWatch not exact or not matched, settings skipped, "Press A on the title screen yourself", no per-frame times or no PresentMon-format log without administrator rights, DLSS files missing, the graphics card maker override, and shaders that aren't warm. The launcher and the run work them out with the same code (a dry run, `plan_warnings`, that starts nothing), so the words are the same. With a warm cache, Run asks "Run with these warnings?" first; with a cache that is not warm, the shader question lists them.
- The "not exact PortWatch" warning is one plain sentence, what is used first: "Not exact PortWatch: output 2560x1440 instead of 3840x2160 (your desktop is 2560x1440); the port's own upscaling instead of DLSS Quality (this port can't set it)." The badge's hover text and the result screen's line use the same words.

### Fixed

- Old runs' raw files and videos are no longer removed by default: `raw_days` and `video_days` in `[retention]` are now off (0) unless set in `config.toml` (they were 7 days, which deleted run records without asking). The list of unused shader caches, with its Remove button, stays at 14 days.
- A `play` switch line that starts with a version (MiniVI: `# version=<v> console=... switches: ...`) was not read: no effective settings, no console profile and no check of dropped switches. Both forms are read now.
- The play log's path was found only on a stdout line that starts with `Log: `; MiniVI prints `MiniVI <version> | Log: <path>`, so its log, its 5 s stats line and world detection were missed. The prefix may now follow a banner.
- The 5 s stats line's compile count was missed when the count is followed by more text (MiniVI: `(<n> being made, <k> repeat-waits skipped)`).
- Arbor-mix's shader cache read "partial" after its 19.8 minute preload. A locked Arbor-mix build records a finished preload as `<home>/preloaded/<key>` (BLAKE3 of the exe, the title's folder and the pipeline book's path; it holds the book's size), and Bench only looked for the reference's `warmed` marks. Bench now computes the same key and reads the mark: a matching mark is `warm`, even when an earlier warm-up stamp was cut short; no mark or a book that grew past 2 % (or shrank by a tenth) is `partial`, with "The port preloads its shaders when it starts (10 to 30 minutes)". Checked against the owner's real mark. The `warmed` marks are no longer asked of locked builds, which never write them.
- HITMAN-V7's cache was `stale` forever: Bench launches it with `VICTORY_LIBRARY_SAVE=0`, as its own `Play-V7.cmd` does, so it never writes compiled pipelines. Its profile now says so (`compiled_kept = false`), and the stamp and listing decide. mandy/leonida had no cache description at all (always `unknown`); it now has the reference layout (book and `host-pipelines.bin`). Darner, longroad, ReVIctory and kilo-nvidia already matched what they write.
- Two ports detected as the same profile shared one shader cache and one home: a plain Arbor-mix build and kilo-nvidia both used `standard` and `home-victory`, so each read the other's pipelines and marks. Each port build (its folder: every exe built in one checkout is one port) now has its own cache and home, `<scenario>-<profile>-<port>-<hash>` and `home-<profile>-<port>-<hash>`. Existing folders stay where they are, nothing is moved, renamed or deleted: `<cache root>/port-folders.json` records once which port keeps a profile's old pair (the port of that profile's earliest run, else the first port to come), and the others start new folders. The launcher's warm/cold state, Warm shaders and run, the play-cache seed and the old-caches list use the same folders; each run's events say which (`cache-folders`). The Arbor pipelines already written into `standard` stay there; kilo-nvidia's next run sees them as another build's (`stale`) and Warm shaders and run warms it again for kilo-nvidia.
- Arbor-mix locked builds (`victory-locked`, e.g. `arbor-mix-fps.exe`) said "cannot pin the camera". Bench's camera and clock pins are its own (an in-memory patch of the title, found by the camera map's bytes) and work on these builds as on `victory`; the profile now has them, with the same play-log cross-check. Their runs are pinned and are no longer refused.
- PortWatch on an Arbor-mix locked build judged its output by the desktop's size ("2560x1440 (desktop)"), though these builds draw their own built-in resolution. Whether such a run is exact is now decided after the run by the internal resolution in the port's log (2560x1440 for DLSS Quality at 3840x2160), never by the desktop (`[upscaling] fixed_by_build`); the launcher says so before Run.

## [1.0.7] - 2026-12-05

### Changed

- Free memory no longer refuses a run (owner: "remove the gate", after a run was refused with "preflight gate failed: memory"). The PC's available physical memory and commit headroom are still written to `gate.json` (`host_memory`), as information only. `min_available_physical_gib` and `min_commit_headroom_gib` are gone from the standard scenario and the example config, and are ignored when an old file still sets them. The launcher's progress line says "checking other ports".
- The unused quiet-PC settings (`disk_quiet_s`, `disk_busy_max_pct`, `max_host_cpu_pct`, `quiet_timeout_s`) are removed from the scenario and the example config; old files that set them still load.
- Three refusals are warnings now (owner: "Yes, warnings"). Each run goes ahead, and the warning shows in the launcher from the start, in `events.jsonl` (a `warning` event), in the report (a warn flag and `run.warnings`), on the result picture and in the HTML:
  - No camera pin (the port cannot pin, there is no camera map, or the map is unusable): the run goes ahead with the game's own camera. The report says "camera not pinned: not comparable to pinned runs" (`CAMERA_NOT_PINNED`, warn; `validity.comparable_to_pinned_runs` false). The launcher shows such a port in amber, not red. A pin that fails or is lost during a run still stops it.
  - PortWatch with no match (an unknown graphics card, a port made for other cards, no usable closest setting): the run uses the preset's own settings and is marked closest, not exact (`PORTWATCH_NOT_MATCHED`). Run is no longer greyed out for it.
  - Settings the port cannot apply: they are skipped (left at the port's own default) and the run goes ahead with the rest (`SETTINGS_SKIPPED`, naming them).
- The PresentMon-format frame-time log now matches a genuine PresentMon 2.6.0 file of the same run: PresentMon's default 19 columns (`msUntilRenderStart`, `msGPUActive` and `msSinceInput` added, 0 like PresentMon without the data) and 14 decimals on every time. `msUntilRenderComplete` is measured: the present capture now follows each present's GPU packet to its end (DxgKrnl QueuePacket Stop), recorded as `ready_ms` in `presents.csv`. Checked on that run: the same presents one to one, frame times within 1.2 microseconds for 95 % of them, the same fps, median, p95 and 1 % low. The display columns keep Bench's own display time (the compositor's confirmation for a composed game), a few milliseconds before PresentMon's scan-out, by design.

### Fixed

- Arbor-mix (`arbor-mix-fps.exe`, `arbor-mix-pw.exe`): Bench sat on the title screen for 15 minutes without pressing A. These release exes are locked builds: their `play` ignores `--set` and clears Bench's `VICTORY_*` switches, so the key file and the per-frame log never reach the game, and Bench waited for a per-frame log that never came. Bench now reads the switch line at the top of the port's play log: a key file or per-frame log the port dropped is neither pressed into nor waited on, with a warning. Such an exe, renamed or not, is detected as the new `victory-locked` profile (no key file, no settings; the launcher says to press A on the title screen yourself). No input channel reaches a locked build without desktop input (its pads are real XInput or HID pads, its keyboard is read only while it has focus, and its scripted keys come only from the cleared `VICTORY_KEYS`/`VICTORY_KEYS_FILE`), so the user is told to press A. A plain Arbor-mix build still takes the key file through `--set` and stays `victory`. Its forced shader preload before the window (10 to 30 minutes on a first start or a new version) is read from stdout (`[launch] preload_in_stdout`), so the window wait no longer times out during it.
- The title wait is never silent. A per-frame log with no row 60 s after the window is not waited on further. No title seen in the draw counts 90 s after the first frame: Bench presses A every 5 s (at most 24 presses) until the title or the world is seen, with a warning (`title_fallback_after_s`, `title_fallback_every_s`, `title_fallback_max_presses`). When nothing can press A, the launcher and the overlay say "Press A on the title screen yourself" until the world is reached.
- ReVIctory 7933009 world detection: its 5-second stats line is read again, so the run sees the world and readiness from the port's log. If a port's log gives no draw count after 90 s, Bench judges world entry and readiness from the draw counts in the game window's title (a warning in the launcher and overlay, the event `world-source-fallback`, and the warn flag `READY_FROM_WINDOW_TITLE`). Without that either, the timeline starts after the fixed wait (`READY_NOT_DETECTED`), instead of waiting silently until the timeout.
- A setting skipped because the port cannot apply it no longer also marks the run invalid as a preset mismatch.
- A port that preloads before its window (Arbor's mandatory shader and pipeline preload) showed only "waiting for its window" for up to an hour. The run now shows the port's progress live: Arbor's "step N of 3" lines become a percentage, the step and a time left in TOTAL TIME LEFT, and any other port's newest console line is shown. A `port-progress` event is written every 15 s. While a preload runs, the window wait is suspended and starts again when the preload ends, so a preload is never timed out. The other silent waits (play log, first frame, fixed wait) send a status every second.
- Darner's play preload sat at 79 % for its whole translation, because the percentage was the file being read. With the build's shader total known, the percentage now counts shaders against that total.
- Closing a run lists each step under the final message, with a time so far that ticks: tools, camera player, unmute, close, collectors and video.
- The run screen and the overlay sat at one elapsed time while the runner was quiet. Elapsed, TOTAL TIME LEFT and every "so far" now tick every second by themselves.
- A warm-up pass could wait for the world forever: its waits before the world had no limit, so a run whose world was never detected sat at "waiting for the world" until the game was closed. The window, title-screen and world-entry waits of a warm-up pass now have a limit shown in the launcher and overlay, twice the measured pass's (20 minutes for the world by default). Its settle and drain still end when done.
- The overlay showed "Warning: Not exact PortWatch:" with nothing after it. Warnings that span several lines are now one line, with their items: "Not exact PortWatch: DLSS Quality → FSR Quality (this port has no DLSS)".

## [1.0.5] - not released separately; included in 1.0.7

### Added

- A frame-time log in PresentMon's format, without PresentMon installed: every run measured by Bench's own present capture (Bench run as administrator, or the account in Performance Log Users) gets `frame-time-log.csv` beside its HTML, the presents of the game's main swap chain from the first measured shot's start to the last one's end, in PresentMon's 1.x-metrics CSV layout as PresentMon 2.6.0 writes it with `--v1_metrics` (for sites that take a PresentMon, CapFrameX or OCAT log). It is never deleted with the raw data; with raw data kept, `data\frame-time-log-full.csv` holds the whole capture. When only the user's own PresentMon measured, its CSV is copied there unchanged. The HTML links to it; without a measured capture it says "No PresentMon-format log: run Bench as administrator to record one" (never on the result image). The report records it in `recording.frame_time_log`.

### Changed

- Text: dropped needless 'offline' mentions.
- The launcher's administrator banners say that without administrator rights no PresentMon-format frame-time log is written.

### Fixed

- Reading a PresentMon 1.x CSV with display tracking counted its dropped presents as displayed (1.x writes `MsUntilDisplayed` 0 for them): the `Dropped` column now decides.

## [1.0.4] - 2026-12-04

### Fixed

- The VIctory ports started through their `play` front-end (profiles `victory`, `victory-menu`, `victory-intel`; kilo-nvidia among them) could write into the user's own `%LOCALAPPDATA%\victory`: Bench set their home, cache and save folders but left `LOCALAPPDATA` and the user's own `VICTORY_*` variables as they were and started them in the port's folder. Two forks that ignore `VICTORY_HOME` (fxceless-victory, victory-tapin) read the user's `victory-settings.txt` over Bench's preset, wrote their play logs there and pruned the user's older ones; kilo-nvidia and seven forks wrote a first-start mark (`advisor-shown\<build>`) there. These profiles now run like the others: `LOCALAPPDATA` points into Bench's home for the port (`{home}/localappdata`), `VICTORY_HOME` is `%LOCALAPPDATA%\victory` inside it (the menu file and the warm marks moved with it), inherited `VICTORY_*` variables are removed before Bench's own are set, and the port starts in the run folder. `VICTORY_CACHE_DIR` and `VICTORY_DATA_DIR` are unchanged. The DLSS runtime, the play-cache seed and the user's warm marks are still looked up, read only, in the user's own `%LOCALAPPDATA%`; warm marks in the old home folder (`{home}/warmed`) still count.
- No first-start explainer panel in a run of those ports: with a private home every Bench home's first run of a build would have shown kilo-nvidia's 60 s "first start of a new build" performance panel over the picture. `--set VICTORY_ADVISOR_FIRST=0` turns it off (checked by the port before it writes its mark).
- The `generic` profile (refused before launch today: no camera pin) gets the same isolation as the env-only VIctory profiles: a private `LOCALAPPDATA`, `VICTORY_HOME`, cache and save folders, inherited `VICTORY_*` removed, the run folder as the working folder.

## [1.0.3] - 2026-12-04 (not released separately; included in 1.0.4)

### Changed

- Standard path 3.0.0 (owner 2026-12-04: "busy road 22m up & fast run down busy road should be daytime", "both swamp should be daytime"): `busy-road-overhead` and `busy-road-streaming` no longer set dusk 19:45 and run at midday on the run clock (12:00); `swamp-aerial` and `swamp-village-wide` set 12:00 instead of dawn 06:15. Same 10 shots and 253 s. Results from path 2.x and 3.0.0 are not comparable (the major version moved, so the report's comparison says so); the other six shots keep their lighting.

### Fixed

- "Warm shaders and run": step 2 (the warm-up route) sat at 0 % (the test at 33 %) with about 16 min left while the route was at shot 5 of 10 and moving fast (owner, 2026-12-04: "why have it stuck at 33% when we're going through shots rapidly because theres no shaders to build or barely any"). Its bar was the shaders made over the earlier warm-ups' count (7 of about 2827) and its time left the earlier cold warm-ups' length. Now the bar follows the route's position (the shot and the share of it played, by planned time) and the shaders made against the earlier count push it further only while shaders are being made. The time left is the route still to play at the warm-up's quiet pace (moves at 2x, holds and still shots shortened: `warmskip::quiet_len_s`), plus the shader backlog at the compile rate only while compiles run, recomputed every tick; a drop of more than 15 s (shots skipped) shows at once. "Shaders made so far: N (about M in earlier warm-ups)" stays as information. The warm-up pass alone ("Warm up shaders") gets the same.
- TOTAL TIME LEFT no longer drains at about 4 s per second for minutes (owner: "it's currently going down 4s per second while doing the measurement because the original was 23min"). A gap of more than 30 s to the estimate (a replan, a step that ended far from its estimate) is a jump to it; a smaller one closes within a few seconds (96 % in 5 s); a rise of at most 5 s is followed at 0.5 s per second. The measured pass counts at 1 s per second. The first estimate of "Warm shaders and run" with a warm cache counts the warm-up route at its quiet pace instead of the learned length of earlier cold warm-ups (the 23 min); a cold cache keeps the learned length. `eta-plan` records `cache_warm` and `warmup_quiet_route_s`.
- A shot with no still from the game window now gets one from the run's video: once the recorder has finished video.mp4, the frame at the shot's scheduled still time is decoded with Windows' own Media Foundation decoder and saved as `stills/<shot>-0.jpg` (`stills.json` `method` `video`, `video_s`; event `still-from-video`, warn). A measured shot that still has no picture gets a `still-missing` event (warn) with why (the game window's error and the video's), and the run's warnings name it; a run where the stills worker never ran (a hidden window) says so (`stills` event, `status` "not taken"). Late and held stills each have a `still-not-normal` event (warn) with their delay.
- The stills worker follows a game that closes its window and opens another (it looks up the process's game window again when the window it had is gone); before, every later still failed with "the game window is gone".
- A frame spanning a segment boundary counts in one measured segment at most: the one holding its present time. The tail rule (a frame still in progress at a segment's end counts there) applies only when the frame presents in no measured segment, so a stall presented in a shot is no longer also the tail frame of the segment before it.

## [1.0.2] - 2026-12-04 (not released separately; included in 1.0.4)

### Fixed

- The PortWatch evidence grab's thread joins the run thread's desktop, as the video recorder's capture thread does. A window on another desktop (the tests' private desktop) could not be read from the default one ("BitBlt from the window failed"); on the same desktop (a normal run) nothing changes.
- CI: the recorder tests (`video_desktop`, `video_relaunch`, `video_stop`) skip, with a printed reason, only on CI and only when Media Foundation's video processor is unavailable (GitHub's GPU-less runners: E_NOINTERFACE); elsewhere they still fail. `e2e_now_fps` gets 3 s on CI, `e2e_run` accepts the warm-up's world-quiet readiness, `e2e_portwatch` uses a 1280x720 fake window so a closest run's stamp fits; ci.yml runs the Rust tests with `--no-fail-fast`.

- A shot whose game stalled at the scheduled still time had no still ("no still" on the result image; owner, 2026-12-04: "why no still for the stalled shot"). A grab waited 4 s for a fresh compositor frame and gave up: during a 9 s stall over the shot's middle and end (`city-centre-intersection`) neither still could be taken. The stills worker now keeps asking until the shot's end plus 2 s and takes the first fresh frame (`late`, with its delay); without one it keeps the window's held picture, the last frame the game presented (`held`). Each still in `stills.json` records `method` (`normal`, `late`, `held`), `delay_s` and `attempts`; a picture taken after the shot's end is saved but not used by the picture check. A gone game window is not retried.
- Present events were called "too sparse" in a shot whose start a stall covered (run 20261204-202724: "257 presents over 12.6 s against the port's 260 frames over 16.0 s"). The game was stalled when Bench's present capture started, so the capture's first present was the stall's end, 3.3 s into the shot, and the 10 s frame before it was unknown to the presents. The time before the capture's first present (back to 1 s before it) now comes from the port's own log (`presents::fill_capture_start`), so the presents cover the shot like the port's log does and keep the stall in its statistics.
- A long frame (at least 0.1 s) under way at a segment's start counts from the segment's start, and a frame in progress at a segment's end that presents after it starts the segment no later than its start: the same 10 s stall gave its shot `SEGMENT_INCOMPLETE` (the shot's frames seemed to start 3.3 s in) and the settle before it a `start_s` of 5.279 after its `end_s` of 2.0.

## [1.0.1] - 2026-12-04 (not released separately; included in 1.0.4)

### Changed

- Frame times come from the Windows present events for every port when Bench's own present capture measured them (Bench run as administrator, or its user in Performance Log Users) and they cover every measured segment, so results compare across ports (owner, 2026-12-04: "last run ran as elevated but the picture still says 'frame times: from the port's log'"). Before, a port with its own per-frame log always kept it. The port's log is now the cross-check: `frame_time_source.cross_check` holds each measured segment's median and p95 from both and their difference, and `FRAME_SOURCES_DISAGREE` (warn) names the segments where the medians differ by more than max(1 ms, 5 %) or the p95s by more than max(2 ms, 10 %). The port's log stays the source, with `frame_time_source.fallback_reason`, when Bench was not elevated, the capture was off or failed, the presents were too sparse in a segment (under half the port's frames, or spanning under 90 % of its time) or outnumbered its frames by over 1.5 (frame generation). The port's log still gives the framegen counts' rendered frames, the loading phases' frame times and the `FRAMES_MISSING` gaps; the HTML graph follows the report's source.
- The result image says "Frame times: Windows present events (run as administrator)" when Bench ran elevated and measured them, and only the source otherwise ("Frame times: from the port's log"), never anything about elevation (owner, 2026-12-04). The HTML report and summary.md say "(not run as administrator: run Bench as administrator for present-event timing and display data)" for a run that was not elevated, or why the present events were not used, and add a Cross-check line. The launcher's "More data with administrator rights" banner mentions the present-event timing.

### Fixed

- The present capture's clock: the epoch that places its QPC timestamps on the harness clock was read after the event session had started, so every present was late by the start's duration. The QPC and epoch are now read together (`etw::clock_pair`).
- `scripts\build-release.ps1` takes the exe from the target directory cargo builds into (asked of `cargo metadata`, so `CARGO_TARGET_DIR` and `.cargo` config count), not from `<repo>\target\release`, which could hold a stale exe when `CARGO_TARGET_DIR` points elsewhere. It deletes the old exe before building and fails ("STALE EXE") if the exe it would copy is older than the build start.

## [1.0.0] - 2026-12-04

First public release: version 1.0.0 of everything in 0.5.25 and the 0.5.x builds below. No other change.

## [0.5.25] - Unreleased

### Added

- Disk caps: dev builds keep line tables only and test builds no incremental data; `scripts\prune-target.ps1` keeps a cargo target folder under a cap (30 GB for target-test) and runs at the end of `build-release.ps1`, never while cargo or rustc runs.
- Run retention (`[retention]` in config.toml): runs older than 7 days lose their raw files (reports, HTML, pictures, run.json and events stay); videos go after 7 days unless the run folder has a `pinned` file. Applied at launcher start and after every run, never to the run going now; logged in retention-log.txt.
- Settings > Advanced lists shader caches unused for 14 days, each with a Remove button; nothing is removed silently.

### Changed

- PortWatch is exact when the port's internal resolution is right (2560x1440 for 4K Quality), whatever the window or desktop size (owner, 2026-12-04). A port told 3840x2160 is exact before the run on any desktop, and after the run its internal resolution is read from its own log (each family's `[portwatch] render_log`). The run is closest only when that resolution or the mode differs; with no log line it is "not confirmed". HITMAN-V7 counts as a fixed 3840x2160 output. `PORTWATCH_OUTPUT_NOT_4K` is now info, and its detail says "internal WxH -> output WxH (from the port's log), shown in a WxH window".
- Closest PortWatch in plain words: each mismatch gets a short reason in the launcher next to the technical one (report, HTML); the warning is one line per mismatch plus one on running it exactly, with the DSR steps behind a How? toggle.
- The VIctory family's Warm shaders and run (profile `victory`: kilo-nvidia, VIctory-NVIDIA) translates the game's shaders only (`victory shaders <game>`, with the launch's switches in its environment) and lets the warm-up route make the pipelines it uses, as for Darner and longroad. On a cold cache whose pipeline list had fewer than 1000 used pipelines, `play`'s own preload made every pipeline of the book; that is opt-in only now ("Precompile every shader of the game first", `--full-preload`). A cache that holds a used list of 1000 or more keeps `play`'s preload of those pipelines only. The `prewarm-plan` event records the path taken (`path.taken`: `translate-only`, `used-preload`, `full-preload` or `none`) and why. Every profile is checked: none makes every pipeline before the game without the opt-in.

### Fixed

- Pictures even if the game window gets minimized (owner, 2026-12-04: "i want pictures even if minimized, it's crucial"). Windows stops drawing a minimized window, so the stills, the PortWatch evidence picture and the video got nothing, and a capture failed with "the game window is minimized". During a run the game window has no minimize button now (its `WS_MINIMIZEBOX` is given back when the run ends, on cancel, error and the fatal-error path too), and if Win+D, Win+M or "minimize all" minimizes it anyway, Bench puts it back within a quarter second behind every other window, without taking focus, sending input or moving it. Captures wait up to 1 s for that instead of failing. The shots it touched are flagged `WINDOW_MINIMIZED_RESTORED` (warn); events `window-guard`, `window-minimized`, `window-restored`, `window-guard-end`. The launcher's "Hands off the game" card says minimizing is blocked during the test.
- A preset or override asking for exclusive fullscreen is refused before the run with the reason: pictures and alt-tab are unreliable in exclusive fullscreen. No supported port runs exclusive fullscreen (their fullscreen switches are borderless windows); the window guard would leave such a window minimized rather than restore it.

## [0.5.24] - Unreleased

### Fixed

- Darner's preload window is no longer taken for the game window (Bench 0.5.23 run of 2026-12-04 17:41: the run went to "Waiting for the title screen" 4.8 s after the launch while Darner made pipelines for 50 min, and the overlay sat on the small preload window in the middle of the desktop). Profiles name such windows (`[launch] preload_window_classes`, Darner's `DarnerPreload`); while one is up the run stays in its precompile step and shows the port's "N of M" progress and time left in the launcher. The overlay attaches only to the game's own picture: never a helper or preload window, a hidden, minimised or tiny one.
- Darner's Warm shaders and run translates the game's shaders only (`darner shaders <game>`, about 2 min, with the launch's switches in its environment) and lets the warm-up route make the pipelines it uses, as for longroad. Its preload of every pipeline in the book (`DARNER_FIRST_START_PRELOAD=1`: 76,631 to make in that run) is opt-in only ("Precompile every shader of the game first", `--full-preload`).
- A run whose launcher had just seeded the cache from the play cache now records that seed in its `play-seed` event (`seeded_before`) instead of only "already copied from this play cache".
- A finished Warm shaders and run was marked Failed because the report schema lacked the warm-up readiness methods `warmup-capped` and `warmup-quiet`. Both are accepted now, and a report that fails its schema check no longer fails a completed run: the problems go to `report-problems.txt` and the result's message, and the raw data is kept.
- PortWatch no longer says "exact" when it was not. Before the launch, missing DLSS files mean the closest upscaler, and a port told 3840x2160 on a smaller desktop runs closest at the desktop's size. After the run, a missing wanted runtime or a captured frame that is not 3840x2160 turns the result into PortWatch (closest), with the Not exact badge.
- The run's frame-time row is labelled "(excluding streaming shots)" in summary.md, the HTML key numbers (with the count of frames of 1 s or more) and the result image's timing line.

## [0.5.23] - Unreleased

### Changed

- The footer's Warm shaders and run button is hidden while the shader cache is warm (owner 2026-12-04: "why show warm shaders and run if theyre already warm"). It shows again when the cache is cold, stale or partial, or when the check failed; while the check runs the last known state stands (no flashing), and the button stays hidden until the first result. Run stays the primary button; the cold-cache Run dialog is unchanged.

## [0.5.22] - Unreleased

### Changed

- A shader warm-up pass skips ahead harder when nothing is being compiled (owner 2026-12-04: "can u make improvements on the cache warming run speed if nothing is getting compiled for a few s"; the measured pass is unchanged). The world counts as reached after 3 s of drawn world instead of 15 s, and the settle ends once nothing has been made for 1 s; a stream gate before a still shot ends 5 s or more after the camera's jump once nothing has been made for 2 s; a moving shot plays its camera path 2x faster while nothing is being made and at 1x again as soon as something is (every view is still visited). Replayed on three recorded warm-ups of 2026-12-04, about 39-85 s saved per warm-up (55 s on average). The values are `[warmup] world_stable_s`, `world_quiet_s`, `gate_min_s`, `gate_quiet_s`, `move_fast_rate`, `move_quiet_s` (config.example.toml); `events.jsonl` records `warmup-settle-quiet`, `warmup-gate-shortened` and `warmup-move-faster` with the seconds saved, and the warm-up summary its `time_saved`.

## [0.5.21] - Unreleased

### Fixed

- Warm shaders and run on a stale cache showed "25,771 of about 25,776 ... about 1 s left" for over a minute with the bar at 0 %. The precompile's estimate now includes the port's own time to read the game's shaders (from its last full-cache run). The count starts from the cache files the port can reuse: a cache it can't reuse counts only the files written since the command began. The step reads "reading the game's shaders (N already in the cache)".
- The step's time left is never stuck at "1 s left": once every estimate is used up it says "finishing" near the total, else "time left unknown" with the time so far.
- The overall bar and "N % of the test" move while the port reads the shaders.
- TOTAL TIME LEFT no longer climbs from its first value once the plan is known (it showed 8:49 against a real 13:42).
- The run screen no longer shows a warning twice (the PortWatch warning appeared both in the amber list and in the details).

## [0.5.20] - Unreleased

### Removed

- The "Start test now" button in the run screen is gone, with its `start_now` command. World entry is detected automatically. The runner's invisible `start.now` file fallback stays for dev automation.

## [0.5.19] - Unreleased

### Added

- Closest PortWatch: a port that can't run PortWatch exactly (no DLSS, DLAA only, a 2560x1440 desktop it can't change, frame generation it can't turn off...) now runs the closest settings it supports instead of being refused. The launcher shows an amber "Not exact" badge by the preset and lists each setting that differs; the result is labelled "PortWatch (closest)", flagged `PORTWATCH_CLOSEST` and never ranked as a PortWatch result. Ports made for another graphics card maker are still refused.
- A port that logs its own frames gets a soft banner, "More data with administrator rights", with "Don't show again" (`advanced.hideElevateOffer`); a port without a frame log keeps the strong warning. The HTML report shows displayed and discarded frames, the presentation mode and display latency per shot.

### Changed

- The frame-time line says display data was not measured when Bench is not elevated.
- The result image: invalid shots carry a red "Invalid" chip and dimmed fps, and the legend says why each was dropped ("City centre intersection: scene not ready"). The lighting dot and the best-shot outline are gone.
- Everything the tool shows now says "port" instead of "layer" or "compat layer" (launcher, overlay, result image, report, summary, CLI messages). `--layer` still works and `--port` is an alias; `GTAVI-Bench ports` is an alias of `layers`. Saved configs, run folders and file names are unchanged.

### Fixed

- TOTAL TIME LEFT for Warm shaders and run starts from a realistic total: the precompile (this port's own cold translation, else other ports' cold ones scaled by the shaders to translate, else about 150 s), the loading, the warm-up and the measured route. It counts down while the precompile runs instead of climbing (it showed 8:50 at the start, then 9:30 after 2 minutes). Runs that read a full cache no longer count as a translation's length. Each estimate's parts are in the events (`eta-plan`).
- A play-cache seed no longer replaces a GTAVI-Bench cache that has shaders or pipelines of its own. It only adds the files that are missing: a seed had deleted longroad's 25,776 translated shaders, and the next run translated them all again.
- The run screen's per-shot bars showed "–" for every finished shot on a port without a per-frame log (longroad): each finished shot now shows its average fps, from Bench's own present capture when it runs (elevated), else from the port's 5 s averages over the shot, marked "≈".
- The input warning named the wrong shot in "Warm shaders and run" (shot 9 while shot 7 ran): it used the planned timeline from the measured pass's start, which the streaming waits push back. It now uses the measured shots as they actually ran; input during the warm-up or between shots is no shot's.

## [0.5.18] - Unreleased

### Fixed

- The elevated restart stayed on "checking": a layer prefilled at start (the elevated relaunch) now goes through the normal layer check.

## [0.5.17] - Unreleased

### Added

- The precompile's sub-steps (translate, pipelines, library) each get their own progress, elapsed time and time left. The steps are weighted by this layer's previous durations, so the bar never goes back. It never shows 100 % or "0 s left" while a later step runs, and says "time left unknown" when a later step's length is not known.
- Full preload as an opt-in: the launcher setting "Precompile every shader of the game first (slow, minutes; only needed for free play)", `--full-preload`, or `[prewarm] full_preload = true`.
- When Bench is not elevated, an orange banner under the shader notice says "Frame times won't be precise", with a "Restart GTAVI-Bench as administrator" button.

### Changed

- Warm shaders and run translates only by default for longroad: its `shaders <game folder>` command (25,776 shaders, about 2.5 min, skipped when the cache holds them all) with `LONGROAD_EARLY_DEPTH=1` for that command. The warm-up route makes the pipelines it uses. The full preload (`LONGROAD_PRELOAD=1`, 83,553 pipelines, about 35 min) moved to `[prewarm.full]`, opt-in only.
- The shader total is the layer's own (longroad 209, hitman-v7 216); a count above it reads "N so far, the last ones".
- Launcher footer: the update link on the left; Settings, Warm shaders and run, and Run on the right. It wraps with no horizontal overflow. The duplicate layer bullet is gone.

## [0.5.16] - Unreleased

### Added

- One frame-time line on the result image, the HTML report and summary.md: measured by Bench (elevated), from the layer's log, or 5 s averages only (Bench not elevated). run.json records `bench_elevated` and `present_capture`, and the report's `frame_time_source` carries them.

### Changed

- The shader notice is information only, with no buttons. The only run actions are the footer's Warm shaders and run, and Run. Run copies from the play cache first.
- "Run with elevated privileges" is an orange button in the bottom bar.
- The default window is 760x880 (the minimum size is unchanged).
- No result image when no shot was recorded in full. Copy results image shows only when the image file was read back.

### Fixed

- The elevated relaunch came up with an empty layer field: it now passes `--layer`, `--preset` and `--game`, and the page fills them in.

## [0.5.15] - Unreleased

### Added

- "Warm shaders and run" (launcher button; CLI `--warm-then-run`, `--warmup` kept as its alias): the layer's precompile when it has one, then the warm-up route through every shot (not measured), then the measured pass with normal timings, all in the same game process. Markers, external tools and the input guard start with the measured pass. run.json and the report record it (`warm_then_measure`, info flag `WARM_THEN_MEASURE`, a summary line; memory includes the warm-up's residue).
- One overall progress bar for Warm shaders and run; the overlay says "(warm-up, not measured)" during the warm-up and "measured, don't touch the game" only in the measured part.

### Changed

- Run never warms shaders by itself (owner, 2026-12-04). A cache that is not warm with nothing chosen is asked about: "Shaders aren't warmed for this layer..." with Warm shaders and run / Run anyway / Cancel (the CLI refuses with `cache-not-warm`). Run anyway measures with no warm-up, copy or precompile and the report flags the cache. The advanced warm-up setting is gone from the launcher, and a stale cache is no longer warmed automatically (its notice still names what differs).
- Launcher: exactly two run actions, Run and Warm shaders and run; no standalone Warm up shaders.
- Run screen: shot bars as a grid of 5 per row with equal cells; full shot names wrap.

## [0.5.14] - Unreleased

### Added

- Frame times measured by Bench for layers that log none per frame: the tool's own present capture (ETW, no download) gives every frame's time (between Present calls on the game's main swap chain, dropped presents included), fed to the same statistics and score as a layer's log. The report's `frame_time_source` says who measured them (`by`: `layer` or `bench`, and a `label`), and so does summary.md. The capture now also runs beside PresentMon for such a layer.
- "Run with elevated privileges" beside the layer's amber reason, for a layer without a per-frame log on an account that may not read present events: GTAVI-Bench starts again through Windows' UAC prompt with the same layer, preset, settings and folders, and the unelevated window closes. The elevated window's title ends in "(elevated)".
- The warm-up's precompile percent is live, counted from the cache files as they are written; one warm-up bar (0-50 % loading and precompile, 50-100 % the route) (liveprog `e0de2e1`).

### Changed

- Profile status `supported`: the launch and settings interface of a Bench-validated reference, with frame times from the layer's log or Bench's capture. `victory-menu` (10 repositories), `longroad` and `blackbebe` move from partial to supported (12 repositories; not yet run by Bench).
- A layer without a per-frame log is amber only where Bench may not read present events: "Bench can't measure frame times for this layer: Windows only lets elevated programs or members of Performance Log Users read present events (frame times will be 5 s averages)". `APPROXIMATE_FRAME_TIMES` says why the capture gave no frame times.
- A warm-up has no results-folder button; crash messages name what crashed (liveprog `e0de2e1`).

### Fixed

- A fully warmed cache is no longer called stale right after a warm-up: per-card compiled pipeline files (`host-pipelines-<vendor>-<device>.bin`) count as compiled pipelines (Rust and Python), and a stale notice names what differs (stalefix `0dd9304`).
- "Run now" after a warm-up stays on the run screen instead of dropping back to the launcher (stalefix `0dd9304`).

## [0.5.13] - Unreleased

### Added

- A profile's mapping rule can name the switch it needs in the layer's executable (`requires`): VIctory env-lineage forks now get DLSS and its mode (`VICTORY_DLSS`/`VICTORY_DLSS_MODE`, hotscarlett's `VICTORY_DLSS=<mode>`), frame generation off and the window mode where their executable has the switches, and refuse DLSS and software ray tracing where it has none.
- Recognised repositories: RAZDA4A XEN releases (`razda4a-xen`, frame generation off through its own switch), PercyScarlett (points at its `runtime/victory` tree, a `victory-base` layer), the mid-range lab and Arc B580 repositories (patches and notes, not layers); Leila's source checkout is now recognised.
- The shader warm-up shows a real precompile percent and time left, from the layer's shader totals (countprog `65004c3`).

### Fixed

- A `victory.exe` with nothing else to go by is detected as the generic `victory-env` profile again, not as ReVIctory: a fork profile's detect priority now counts only when it has a clue of its own.
- The start gate waits for our own child process to exit, ignores our own processes and names the process that blocks the start (countprog `65004c3`).

## [0.5.12] - Unreleased

### Changed

- The run screen's shot markers are now per-shot progress bars (owner, 2026-12-04: "show the avg fps of each scene under their individual progress bar"). Each shot has its own bar of the same thin line as before, as wide as the shot's planned length: full when done, filling while it plays, empty ahead. Under each bar is that shot's average frame rate (frames over measured seconds, the same per-frame log the run reads; live for the current shot, "–" ahead). A finished shot keeps its full bar and final average for the rest of the run and on the closing screen (every progress event repeats them, so a missed event cannot blank them). Measured pass only; a warm-up pass shows none.
- The RAM tile and headline lead with the game process's private commit; the working set is on the second line (ramcommit `ada188d`).

### Fixed

- Layer detection prefers `target/release` to `target/debug` at the same depth (a `<layer>` folder with both builds picked the debug one), in Rust and the Python engine.
- Layer detection no longer lists the contents of a nested repository or Git worktree inside the picked folder (its paths are not clues of the layer).

## [0.5.11] - Unreleased

### Added

- Seed from the play cache (owner, 2026-12-04: "Yes, build it"). A Bench shader cache that is cold, stale or partly warmed is first filled by copying your own play cache for the same layer (kilo-nvidia and the VIctory family: `%LOCALAPPDATA%\victory\cache`, or `VICTORY_CACHE_DIR` / `VICTORY_HOME` when you set them; Darner, longroad and the other renamed forks: their own folder, including the owner-built `GTAVI-owner-layers\<layer>\home\cache`). A copy of a few seconds replaces the long warm-up. The notice reads "Shaders not warmed for GTAVI-Bench yet — copy them from your play cache (N MB, a few seconds)?" with a **Copy from play cache** button and progress while it copies; Run (and Warm up shaders) copy first, then decide on a warm-up with what is there. The play cache is only read (opened with full sharing, never written, renamed, locked or deleted; a file that changes while it is read is left out). The copy goes to a folder beside the Bench cache and is renamed into place, so a cut-short copy never looks warm. A warm Bench cache is never seeded over, and the same play cache is not copied twice. With the same shader translator everything that makes shaders warm is copied (`pipelines/`, `shaders/`, `translator.txt`; never CPU mirrors, logs or physical pages); with another layer build only the pipeline list, which this build recompiles from (the notice says so). The cache reads warm ("Shaders copied from your play cache") when the play cache's used-pipeline list holds at least 98 % of the route's (from an earlier Bench run that finished the route), otherwise partly warmed with the warm-up topping it up. The stamp records `seeded_from: play` (source, files, bytes, seconds, layer exe SHA-256, route coverage); run.json, the report's `shader_cache.before_run.evidence.seeded_from` and the `warmup-decision` event carry it. `[prewarm] play_seed = false` turns it off. Profiles name the places as data (`[shader_cache.play_cache] candidates`, additive).

### Changed

- A shader warm-up pass waits less (owner 2026-12-04: "for still shots if we know no more shaders are being built can we just move on to the next shot?", "just reduce the settling time"; the measured pass is unchanged and keeps every settle and the fixed 253 s). The world-entry settle ends after 10 s at most (earlier when the scene has settled); each unmeasured hold of the path (settle, transition) keeps half its length, 2 s at least (the 14 s swamp settle 7 s, a 4 s one 2 s); a still shot (the camera not moving) ends as soon as no shader has been made or is being made for 2 s, the overlay saying "no new shaders, next shot". A layer with no compile signal keeps every shot's full length, and a moving shot keeps its length. The values are `[warmup] world_settle_cap_s`, `settle_factor`, `settle_min_s`, `still_quiet_s` (config.example.toml). `events.jsonl` records `warmup-settle-capped`, `warmup-settle-shortened`, `warmup-shot-skipped` (seconds saved) and `warmup-waits-shortened`; the warm-up estimate learns the shorter passes (`warmup-stats.json` records `shortened` and `route_saved_s`, and once a layer has shortened passes its older full-length ones no longer count).
- The "Test complete" screen shows only the full result image, fitted to the window width (the duplicate score card is gone); a failed run keeps one short reason line above it. "Copy results image" now sits next to "Open results folder", and "Check for updates" is hidden on the run and result screens (launcher only).

### Fixed

- A good end of a pass no longer looks like an error: PresentMon / nvidia-smi that are not installed, switched off or not allowed are no longer repeated as a warning while the game closes (the report flags them); only a tool that started and failed warns. The warm-up pass ends with "Shaders warmed · N shaders · M min S s" (app and overlay), and the "Warm up shaders" button now stays on the run screen with that line, "Run now" and "Back" (a failure or cancel shows its reason) instead of jumping back to the launcher.
- The report schema accepts `partial` as the shader cache's state before the run.

## [0.5.10] - Unreleased

### Added

- Layer coverage map `docs/LAYERS.md`: every public layer family and the six owner-built layers, with status, how each is detected and driven (settings, cache, preload, frame times, title press) and what is missing.
- Profiles can gate a setting on a switch string in the layer's executable (`[setting_evidence]`): a build without the switch reports the setting as left to the layer (`SETTINGS_UNCONTROLLED`) instead of setting a variable it never reads.

### Changed

- Picking a layer's source folder (`<layer>\src`, or the folder above it) now uses the build kept beside it in `<layer>\target\<profile>\` (Darner, longroad, ReVIctory, VIctory-xmem as the owner builds them): build, high confidence, with the source commit. Only that one executable is read.
- HITMAN-V7, ReVIctory and VIctory-xmem source trees are recognised by their own files and no longer scored as `victory-base` or `victory-fsr4k`.

## [0.5.9] - Unreleased

### Fixed

- Checking a compat layer and loading a preset no longer take minutes on a source folder with many builds (kilo-nvidia: 81 s per check, three checks per layer pick, two per preset change). Detection lists the folder without opening each file, does not enter cargo's helper folders (`deps`, `build`, `.fingerprint`, `incremental`, `examples`), `.git`, `node_modules`, nested repositories or worktrees, or the other `target/<name>/` builds while `target/release` holds one, and reads only the executable it chooses (other candidates only when that is not a known layer build). The answer is reused for the preset's settings and the shader cache (2 minutes, while the folder, `target/release` and the chosen exe are unchanged); exe strings, its SHA-256 and the warm-up mark's BLAKE3 hash are remembered by path, size and time.
- "Loading the preset…" and "Checking the compat layer…" always end: on an answer, an error, a drawing error or after 90 s, with a message saying what it was reading; after 2 s the line says "Still loading the preset… N s (reading <file>)". A failed preset check shows its error under the preset instead of an empty line; a failed or timed-out shader-cache check shows the cache as unknown with the reason.

## [0.5.8] - Unreleased

### Changed

- Standard path 2.0.0 (owner 2026-12-04: "the swamp tests should come last, after all the other scenes, because of how theyre far away from the rest"): the two swamp shots (`swamp-aerial`, `swamp-village-wide`) now run last, after the city shots, instead of 2nd and 3rd. The order is the kitchen, the house yard, the busy road (overhead, streaming run), the night flight, the city road, the city-centre intersection, the city from 150 m, then the swamp. The same 10 shots and 253 s; the indoor-to-outdoor cut is 8 s (was 12 s), the swamp's first settle is 14 s (the 5 km jump from the city, the clock set forward from 23:00 to dawn 06:15). A major version: each shot's streaming state and the clock sequence changed, so reports of path 2.0.0 and 1.x are "not comparable". Scenario 0.5.0.

### Fixed

- The warm-up percent no longer reads 100 % while the warm-up runs: it is at most 99 % until the route is done and the shaders have drained, and the overlay and the app read the same number. With a pipeline total learned from earlier warm-ups it is pipelines made over that total; on a first warm-up (or once the total is passed with the route still playing) it is "about N %" by time, and the time left is a plain time (not "under a minute") while the route is still ahead. The learned total also carries over to another path of the same game build (a reordered route), so the next warm-up starts from it and the cache stamp's `expected` is filled.
- A warm-up pass no longer says "(measured: don't touch the game)" on its shots (it says "warm-up, not measured"), and the shot card shows "Warm-up ends in ..." (or nothing) instead of "Test ends in 0:00".

## [0.5.7] - Unreleased

### Fixed

- The shader-cache notice (cold, stale, partly warmed) now shows as soon as a usable layer is chosen, even with the game folder empty or invalid; the cache state never depended on the game folder. Run and Warm up shaders still need the game folder.
- A stopped warm-up no longer reads "about 0 %" for a cache that has content: the percent keeps what earlier passes reached, is at least 1 % when the cache has content (never 100 % while stopped), and is left out when it is not known. The notice is shorter ("Shaders partly warmed (about N %). The last warm-up was cancelled.") and the grey line is said once ("Run warms them first (not measured, can take 10+ minutes).").

## [0.5.6] - Unreleased

### Changed

- A shader warm-up pass no longer measures the PC (the 12 s "measuring the PC before the test") or reads the system specs; it writes no `pretest.json` or `system.json` (the report says "not measured" for it) and its total-time estimate leaves the 12 s out. The memory, process and game-build gates still run. The measured pass that follows measures the PC and reads the specs as before.

## [0.5.5] - Unreleased

### Changed

- A shader warm-up pass has no time limit: no "gives up" text, no window/preload/title/world/settle/drain/watchdog cap. It ends when done, when the game exits, or on Cancel. `[prewarm] preload_max_s` and `warmup_drain_s` are retired (read and ignored).
- A warm-up that did not finish leaves the shader cache "partly warmed" (how far, why it stopped), shown in the launcher and treated as not warm (Run warms first). A cache with content but no completed-warm-up stamp is never shown as warm.

## [0.5.4] - Unreleased

### Changed

- The hands-off card only appears for a Run (owner).
- The warm-up screen header reads "WARMING UP SHADERS", without "(not measured)" (owner).
- The quiet-PC gate is removed (owner): runs never wait for a quiet PC. The [gates] quiet keys are
  parsed and ignored; host load and disk activity are still recorded (HOST_LOAD, DISK_ACTIVITY).

## [0.5.3] - Unreleased

### Changed

- The result card has a legend under the shots for the badges it shows (only those), and the
  badges are half transparent.
- No HUD badge (owner): HUD_VISIBLE stays a warning in the report's flag list, with no chip on the
  card, in the HTML report or on the results screen.

## [0.5.2] - Unreleased

### Added

- Shader pre-warm: a cold cache is seeded from the same layer's previous Bench cache and the layer
  precompiles before its window (Precompiling… status); no separate warm-up pass when the seeded
  list covers the route; run --execute layers record a pipeline book and run shaders/warm --used;
  the translator rule keeps a cache warm across builds.

### Changed

- The result card's RAM tile shows the game's working set median as "RAM used" with its peak, and a
  sub-line for the private working set and commit.

## [0.5.1] - Unreleased

### Added

- Frame-time CSVs whose elapsed column is named `*_s` (jaxe-amd's `elapsed_s`) are read as seconds, so `jaxe-amd` gets per-frame times; without a key file its timed `JAXE_KEYS` Enter list passes the title (support: partial).
- The launcher has a "Warm up shaders" button (CLI `--warmup-only`): the warm-up pass alone, then the
  game closes; no measured pass, no report. Cancel is red; a "Hands off the game" card shows during a run.
- The Layer name field shows the detected name and release; an edit is saved as that build's label.
- The window's main thread stays free during a run: progress events are merged (at most one per
  250 ms) and sent from their own thread; the result card is decoded before it is shown.

### Changed

- Standard path 1.0.0: 10 shots in 253 s (the junction drift and the bridge aerial removed, owner 2026-12-04). A
  different shot set: reports of path 1.0.0 and 0.x are "not comparable" (major versions differ). Scenario 0.4.0.
- A frame of 2 s or more inside a shot that was ready at its start is a stall of the layer, not an
  unready scene: the shot stays valid, the frame counts in its statistics, and `LONG_STALL` (warn, a
  STALL chip) names it. The camera map expects the idle camera off (the profile settings turn it off);
  `IDLE_CAMERA_NOT_ACTIVE` is information only.
- The "Warming shaders" time left is steady: it starts from the warm-ups recorded before (this
  layer's, else other layers', for the same game build and path, in `cache\warmup-stats.json`;
  else a default), counts down with the clock, rises at most 1 min per 30 s, and stays between the
  route still to play and 1.5 times the expected length. A layer's first warm-up shows it rounded
  ("about 15 min") with "First warm-up for this layer: estimate improves as it goes". Darner's
  per-frame `pipe_made` counts are summed (they were read as a running total).

### Fixed

- The app closed without a word during a run when Windows' commit limit was reached (defect 33,
  2026-12-04: a Darner pass holding 28 GB of commit next to compiles; Rust aborts on a failed
  allocation). A failed allocation now gives back a 64 MiB reserve and is retried for 20 s; if memory
  does not come back during a run, the run's game is asked to close (which frees its commit), the run
  fails with "Windows ran out of memory", and a note is written to `crash-<time>.log`.
- A panic leaves `crash-<time>.log` (message, thread, backtrace) in the tool's home and the run folder.
  A panic of the run thread ends the run as FAILED with the message in the window, after putting the
  game's memory back and asking it to close; a panic of a run helper (samplers, camera path player,
  mute keeper, nvidia-smi) stops the run as FAILED instead of vanishing.

## [0.5.0] - Unreleased

### Changed

- PortWatch is the default preset. Its refusal shows under the preset before Run, and Run is greyed
  out while it stands. Runs started by scripts should name `--preset`.
- An invalid shot drops only that shot; the run stays valid with the shots left. HUD in a shot's
  picture and a stream gate that timed out are warnings with HUD and STREAMING chips on the shot
  (with INPUT, the user's input reaching the game). The idle camera's flags are information only.
- A stream gate that timed out during a move between shots (a transition) warns on the next
  measured shot: "streaming had not settled during the move before this shot".
- TOTAL TIME LEFT counts down through the waits and names the wait. A gated segment's time of day
  is set inside the streaming hold.
- Release folders are detected (the layer's own exe, never the release's launchers); victory-bogdy
  runs as an env-only VIctory fork. Layer names for releases without git come from the release
  files, folder and archive names. Result file names carry the layer, not the date.
- A source folder with a built layer under target\release or target\debug uses that build. "This is
  source code, not a build" shows only when nothing is built there, and says where to look.
- The launcher checks the layer and preset off the UI thread, starts with no layer filled in, and
  greys out Run while checking or for an unsupported layer.
- Stills keep `<shot>-0.jpg` and `<shot>-1.jpg` only (no `<shot>.jpg` copy).
- Camera pin: signature scans search the title image first and cache their places per game and
  layer build.

## [0.4.0] - Unreleased

### Added

- `jaxe-amd` profile for jaxe's AMD release (FSR through `JAXE_FSR_4K`, AMD's files in its `fidelityfx` folder);
  the FidelityFX lookups of `revictory` and `victory-fsr4k` also look in `ffx` beside the layer (victory-amd-xen).

### Changed

- The streaming gate settles in seconds, not a minute: draws are averaged over 1 s bins (a layer's
  per-frame counts alternate between light and heavy frames), within 15 % over 3 s and no longer
  rising, one isolated hitch allowed, a stalled game never counts as settled; timeout 20 s (was
  60 s). `STREAM_NOT_SETTLED` is a warning with a STREAMING badge on the shot, no longer invalid.
  On run int1's data 10 of 11 gates settle in 4.75-10.5 s (all 11 had waited 60 s).
- The tool's own present capture (`[collectors] present_etw`) is now automatic: tried on every run,
  skipped with the reason and how to enable it (run as administrator, or join "Performance Log
  Users") when Windows refuses. `true` and `false` still override. Nothing extra (PresentMon,
  `nvidia-smi`) is needed to run; they only add data.

### Removed

- `[run] allow_launch`: Run and `launch --run` start the game directly; pressing them is the
  consent. An old config that still has the key is ignored (one log line, never honoured, even `false`).
- `[run] close_apps` and the code behind it: the tool never closes a program it did not start.
  Old config keys are ignored (one log line). Other heavy programs are only detected, as information.

## [0.3.0] - Unreleased

First public release. Set the date when the release is published.

### Added

- A Rust and Tauri program: one `GTAVI-Bench.exe` with a launcher window and a command line
  (replaces the Python prototype as the released program).
- Layer detection from the layer's own files: family, version, confidence and what it can do
  (settings, camera, frame log, ready signal). The launcher shows the result as a coloured label.
- Locked base presets and custom presets made from them. A report names the base preset and holds
  a hash of the settings, so results stay comparable.
- Frame generation settings and counts (rendered, displayed and generated frames). The tool captures
  them itself when the account is an administrator or in "Performance Log Users"; your own PresentMon
  is used instead when installed. Neither is required to run.
- Time of day: the path sets the time (noon) and holds the game clock for the whole run.
- The standard benchmark: 16 unique camera shots, indoor and outdoor, still and moving, 226 seconds
  in all, with per-category summaries. A path player moves the camera for the moving shots.
- A status overlay on the game: shot name, time left, and live numbers.
- Process memory (private commit, working set), CPU, GPU and disk collectors, which need nothing
  extra; `nvidia-smi` (clocks, temperature, power) and PresentMon are used only when installed.
- Reports with a versioned JSON schema (1.6.0), a Markdown summary, validation and a two-report
  comparison with noise caveats.
- The tool's own present capture, for displayed and generated frames without PresentMon
  (`[collectors] present_etw`, automatic by default: tried on every run, skipped with the reason when
  the rights are missing; `true` and `false` override): an ETW session on the game's DXGI, DxgKrnl
  and Win32k present events. Windows allows it only for administrators and members of Performance
  Log Users; the tool never asks for elevation and records why the capture did not run. Report
  schema 1.6.0 adds `present_capture` and per-window `presents` counts (displayed, discarded,
  unknown, by present mode).
- The game process's GPU engine use (3D, compute, copy, video) from Windows performance counters,
  in `gpuengine.csv` and the report's `gpu.process_engines`.
- Shader cache state checks before a run.
- The **PortWatch** preset: 3840x2160 output with the upscaler on Quality (DLSS Quality, FSR Quality,
  XeSS Ultra Quality by the main graphics card). The run is refused with plain steps when the game
  cannot draw at 3840x2160, and saves `portwatch-evidence.png`, a full-resolution picture of the game
  window with the fps stamped on it; `PORTWATCH_OUTPUT_NOT_4K` when it is not 3840x2160. Presets may
  have per-vendor upscaler rows; new values `fsr`, `xess` and `ultraquality`. The tool never changes
  Windows' display settings.
- PortWatch on AMD and Intel cards for the layers that have the exact upscaler and mode: FSR Quality
  on ReVIctory, the AMD FSR 4K forks and VIctory-xmem; XeSS Ultra Quality on VIctory-Intel-Arc.
  Every profile records its upscalers, modes and graphics card makers; a run a layer cannot apply
  is refused with the reason ("DLSS only, needs an NVIDIA GPU"), never run at another mode. New
  profiles `victory-fsr4k`, `victory-xess`, `victory-intel`. A hidden test override of the card
  maker (`--gpu-vendor`, `[dev] gpu_vendor`) marks its runs `GPU_VENDOR_OVERRIDDEN` (invalid).
  Not tested on AMD or Intel hardware.
- Video recording of the game window (checkbox "Record a video of the game window"): `video.mp4`,
  `video-markers.json`, a still per shot in `stills\` and a contact sheet, `stills\contact.jpg`.
- `summary.md` has a category table (indoor/outdoor, static/moving) before the per-shot rows.
- Self-update from GitHub Releases: the new exe must match the release's `SHA256SUMS`, runs once as
  a check, and replaces the old one only then. The old exe can be put back.
- A release build script that removes build-machine paths from the exe and checks for them, and a
  GitHub Actions workflow that tests, builds and drafts a release on a version tag.
- Protection from the person at the PC, without taking the PC over (input is never blocked): the
  VIctory reference profile tells the layer to leave real pads, mouse and keys out
  (`VICTORY_SCRIPTED_INPUT_ONLY=1`; the key file still works), and an input guard watches, read
  only, whether the game window comes to the front, whether keys or the mouse reach it, and whether
  a controller moves. A shot with such input is flagged (`USER_INPUT_DURING_SHOT`, warn, an INPUT badge on its card); the window in
  front is flagged (`WINDOW_FOCUSED_DURING_SHOT`). The report gets an `input_guard` block; the
  overlay and launcher say not to touch the game, and a live warning names a shot that got input.

### Fixed

- The status line "Now: N fps, M ms per frame" froze at its value from before the measurement and
  showed a single frame. It now updates during the shots (four times a second) and shows the median
  of the last second of frames, labelled "(last second)". When no new frames arrive for more than
  2 seconds it says "Now: no new frames for N s" instead of an old number. Reports are unchanged:
  the live value reads the frame log on its own.
- `stills\contact.jpg` was grey and striped and lost its fourth column: the JPEG encoder takes
  24-bit pixels only and misread the sheet's 32-bit rows. The sheet is converted before encoding.
- The overlay panel kept changing width with its text, so its left edge jumped. It now keeps one
  width for the whole run, sized to the run's longest lines (at most 640 logical pixels; longer
  lines wrap).
- Reports and `summary.md` named the generator as version 0.1.0. They now carry the program's
  version from `[workspace.package]`.
- After the game closed, a run could wait forever in the video recorder's stop (the game window
  had gone), with no report and the collectors still writing. Every step after the run is now
  bounded: the MP4 is finished before the capture is closed (and without the capture if it stops
  answering), the recorder's stop gives up after 20 s and marks the video failed, the collectors
  stop when the game exits, and a whole-run watchdog writes `run.json`, `report.json` and
  `summary.md` and ends the run if anything else never returns.

- A run could measure without a pinned camera (a layer without camera pinning ran with the game's
  own camera, flagged only as a warning). A verified camera pin is now a precondition of every
  run: a layer that cannot pin the camera shows red and is refused, as is a run without a camera
  map; the pin is read back before the first measured segment, and if it fails nothing is measured,
  the game is closed and the report says why (`CAMERA_NOT_PINNED`). The pin is checked every
  250 ms during the path; when it is lost the run stops and that shot and every later one are
  invalid. There is no setting to measure without it.
- A run with a warm-up pass (`--warmup`) crashed with an access violation in its measured launch,
  when the second video recorder started: Windows had unloaded its screen-capture library after
  the first launch's recorder ended, while the program still held a pointer into it. The program
  now keeps that library loaded for its whole life, so any number of launches in one process
  record.

### Removed

- The `TIME_OF_DAY_NOT_SET` warning (launcher, overlay, report and summary). The requested and
  observed time of day stay in the report as plain data, with no effect on validity.

### Notes

- The exe is not signed. Windows SmartScreen may warn: choose **More info**, then **Run anyway**.
- Starting the game is off until `allow_launch = true` is set under `[run]` in the config file.
- Profiles for layer families other than VIctory and its forks are taken from each layer's
  documented interface and are marked unverified or partial.
