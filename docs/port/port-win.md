# port-win: the Windows platform layer (`crates/bench-win`)

Rust port of the Python tool's Windows modules (`winproc`, `exeinfo` + the static parts of
`layers.detect`, `sysinfo`, `collectors`, `gates`, `audio`, `camera`, `keyfile`, `framewatch`,
`shadercache`, `update`), plus an overlay, an end-of-test notification and a CLI console helper.
Standalone crate (own `Cargo.toml`, `Cargo.lock`, `target/`); uses the `windows` crate 0.62.

```
cd crates/bench-win
cargo test            # 27 unit tests + 3 end-to-end tests against the fake game
```

Rules kept by every module: no mouse/keyboard input to the desktop, no focus changes, no desktop
capture; process control acts only on a process this crate started; detection never runs a file.
Tests start only `fake_game` (this crate's own test binary), whose window is never shown.

## Public API (module by module)

All fallible functions return `bench_win::Result<T>` (`Error(String)`). Data types derive
`serde::{Serialize, Deserialize}` unless noted.

### `clues`: static detection clues for bench-core's scoring
- `extract(path, &ClueRequest, exe_names: &[String]) -> Clues`: the input file or folder.
  `ClueRequest { needles, regexes, files, text_markers: Vec<(file, marker)> }` comes from the
  adapter profiles (`exe_strings` keys with `{P}` expanded, `build_stamp_regex`, `files`,
  `text_markers`).
- `Clues { input_kind, exe: Option<ExeClues>, sibling_files, sibling_dirs, folder_is_source_tree,
  source_tree_levels_up, cargo_crates, package_version, files_present, text_markers_found,
  git: Option<GitClues>, built_candidates }`.
- `ExeClues { name, bytes, scanned, sha256, modified_s, version_resource, pdb_name, needles_found,
  marker_strings, env_prefixes, regex_matches }`. Needles are searched as UTF-8 and UTF-16LE.
  `marker_strings` are matches of `DEFAULT_PATTERNS` (`*_KEYS_FILE`, `*_PRESENT_TRACE`,
  `*_BENCH_CSV`, `*_DATA_DIR`, `LEONIDA_*`, "unified memory is not there"). `env_prefixes` is the
  Python `exeinfo.env_prefixes` (unknown fork prefix). Only the file name is recorded, never a path.
- `GitClues { commit, branch, head_moved_s, remote_origin }` read from `.git` files (worktree
  `gitdir:` and `commondir` followed, packed-refs); the origin URL has its user-info removed.
- Helpers: `exe_clues`, `version_info`, `pdb_name`, `scan_needles`, `marker_strings`,
  `env_prefixes`, `git_info`, `cargo_version`, `sha256_file`, `sha256_hex`, `memfind`, `scrub_url`.
- Not ported here (bench-core's job): profile scoring, confidence, inferred-fork profiles, the
  per-path scan cache.

### `sysinfo`: report `system` section (no user/host names, no serials)
- `collect(game_dir, cache_dir, use_cim: bool) -> SystemSpecs { os, cpu, ram, gpus, display,
  toggles, storage{game,cache}, unavailable, sources }`. `use_cim=false` skips the windowless
  PowerShell CIM queries (cores, max clock, RAM modules/speed, disk model/media/bus, VBS/HVCI).
- `memory_status() -> Option<MemoryStatus { total_phys, avail_phys, commit_limit, commit_avail, load_pct }>`,
  `cpu`, `gpus`, `ram`, `storage_for`, `display`, `toggles`, `os_info`, `reg_value`, `powershell_json`.

### `pdh`
- `Pdh::new(&[english counter paths]) -> Pdh`; `read() -> BTreeMap<path, Reading>`;
  `Reading::{Single(Option<f64>), Instances(BTreeMap<String,f64>)}`. Unknown paths are skipped (`paths()`).

### `collectors`
- `disk_letters()` (physical disk number -> letters of the fixed volumes on it, from
  `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS` with no access rights) and `disk_name_with_letters` ("2" ->
  "2 F:") for the pretest's disk names.
- `registry() -> Vec<CollectorInfo>` (status per collector; `presentmon` is a runner only).
- Pre-test host state: `host_pdh()`, `host_sample(&Pdh) -> HostSample`,
  `pretest_samples(seconds, interval) -> Vec<HostSample>`. The summary (median/peak, lowest for
  headroom, top processes) is pure and belongs in bench-core (`summarize_pretest`).
- Per process (exact PID scope): `ProcessProbe::open(pid)?.sample() -> ProcessSample { working_set,
  private_working_set, private_bytes, shared_commit, peak_working_set, page_faults, hard_faults,
  io_read_bytes, io_write_bytes, cpu_time_s, host_available_mib }`; `csv_row()` matches
  `PROCMEM_HEADER` (the Python `procmem.csv`). `hard_faults(pid)` from SYSTEM_PROCESS_INFORMATION.
- GPU per process: `GpuProcessMemory::new(pid)?.sample() -> GpuProcessSample { dedicated_bytes, shared_bytes, instances }`.
- `nvidia_smi_once(exe) -> Vec<NvSmiRow>`, `parse_nvidia_smi(text)`.
- `PresentMon::start(exe, pid, csv, args: Option<&[String]>)` / `.stop()`; default args for
  PresentMon 2.x in `PRESENTMON_ARGS` (`{pid}`, `{csv}` substituted). Parsing the CSV is bench-core's.
- GPU engines per process: `GpuEngineProcess::new(pid)?.sample() -> GpuEngineSample { epoch,
  engine_3d_pct, compute_pct, copy_pct, video_decode_pct, video_encode_pct, busiest_pct, engines }`
  (PDH "GPU Engine(pid_<pid>_*)", grouped by `engtype_` by the pure `engine_summary`); `csv_row()`
  matches `GPUENGINE_HEADER` (`gpuengine.csv`).

### `etw`: the tool's own present capture
- `rights() -> Result<how, why>` (elevated, or a member of Performance Log Users, from the token;
  never prompts), `probe()` (starts and stops an empty session, "GTAVI-Bench rights probe").
- `check_layouts() -> Vec<String>`: bench-core's event layouts against this system's manifests
  (TDH, no rights needed); a mismatch refuses the capture.
- `PresentCapture::start(pid) -> Result<PresentCapture, StartError>` (`NoRights` / `Failed`, with
  `status()` and `reason()`): a real-time session "GTAVI-Bench presents <PID>" (one per process, 1.0.23) with the DXGI, DxgKrnl
  and Win32k providers (event-id filter, unfiltered as fallback), QPC timestamps, ProcessTrace on
  its own thread feeding bench-core's `Tracker`. A stale session of that name (ours) is stopped
  first. `PresentCapture::synthetic(pid, fps, drop_every)` feeds made-up events on the real clock
  (tests). `stop() -> CaptureOutcome`; dropping it also stops the session.
- `CaptureOutcome::write(run_dir) -> (run.json present_etw record, present_trace)`: writes
  `presents.csv` and, when measured, `present-trace.csv`.

### `winproc`: launch and close
- `launch(&LaunchSpec { exe, args, cwd, env (overlay), env_clear, stdout_path }) -> Launched`:
  CreateProcessW with no console, stdin closed, `SW_SHOWNOACTIVATE`, stdout+stderr to a file, in a
  kill-on-close Job object. `Launched { pid }` with `running()`, `exit_code()`, `wait(dur)`, `kill()`
  (terminates the Job: our process and its children only), `handle()`.
- `close_gracefully(&Launched, timeout) -> CloseResult { close_via, graceful, graceful_s,
  graceful_skipped, stopped, exit_code }`: WM_CLOSE to its own window, wait, then kill.
- `windows_of(pid)`, `game_window(pid, require_visible)`, `close_target(pid)`, `send_to_back(hwnd)`,
  `alive(pid)`, `processes()`,
  `quote_arg`, `command_line`.

### `audio`
- `set_process_mute(pid, mute) -> MuteResult { sessions, devices, error }` (Core Audio; only
  sessions of that PID change). Unmute before asking the game to close.

### `keyfile`
- `KeyFile::new(path)`, `press_a()` (one A = `Enter 0.2`), `press(&names, hold, gap)`, `hold(name, s)`,
  `KeyFile::press_line`, `key_name` (pad names to layer keys).

### `camera`
- `Signature::parse("48 8B ?? 05")`, `Signature::exact`, `find_signature(buf, &sig) -> Vec<usize>`.
- `ProcessMemory::open(pid)`: `read`, `write(addr, bytes, code)`, `suspend()` (guard resumes on
  drop), `regions(executable_only)`, `modules()`, `scan_range`, `find(sig, module, max_hits)`.
- `CameraMap` (schema `gtavi-bench/camera-map/1`; sites by `va` + `preferred_base` or by
  `signature` + `signature_offset`; frame by `va` or `site_relative`), `CameraMap::load`.
- `CameraPin::resolve(&map, pid, base: Option<u64>)` (a signature must match exactly once),
  `site_states()`, `pin(pose: Option<&[u8]>)` (refuses on any unexpected site bytes; suspended only
  for the writes), `read_back() -> (bytes, max_abs_dev)`, `restore()`.
  `play_path(&pin, &plan, t0, clock, stop, csv, PlayerOptions)`: the path player (holds written
  once, moves at `write_hz` 500 without suspension, first 60 bytes only; readback rows of
  `PATH_HOLD_HEADER`; returns a summary). See DESIGN.md, "Path player".
  `play_path_on(&pin, &plan, &TimelineClock, clock, stop, csv, PlayerOptions)` does the same on a
  shared `TimelineClock` (`hold(tl)`, `release(wall)`, `at(wall)`, `wall(tl)`, `offset()`); the
  streaming and camera-state gates hold it. With `PlayerOptions::focus`, the player also moves the
  streaming focus (each segment's first pose, 60 Hz along a move with its velocity).
- Streaming focus: the map's `focus` section (`signature` of the title's SET_FOCUS_POS_AND_VEL body;
  `type_rip`, `pos_rip`, `vel_rip` as [disp32 offset, instruction end]; `position_type` 2;
  `sector_m` [32, 32]). `CameraPin::focus` / `focus_error` after `resolve` (never fails the pin);
  `set_focus(world)` (restored with the pin, type first), `move_focus(world, vel)`,
  `focus_state()`, `focus_world(frame)` = `frame_world(frame, position_floats, sector_m)`.
- Camera state: the map's `state` list (`MapState`: `at` = `MapLocator` with `va` | `signature` +
  `signature_offset` + `rips` | `frame_offset`, then `deref` hops and `add`; `mode` hold | watch;
  `value`, `mask`, `flag_when` equals | differs | f32_above, `threshold`, `flag`, `severity`,
  `wait`, `restore`, `fov`). `CameraPin::state` / `state_errors`; `apply_state()` (holds, restored with the
  pin), `check_state() -> Vec<StateHit>` (rewrites drifted holds; `onset` when newly raised),
  `set_fov(Option<f32>) -> Result<usize, String>` (a shot's FOV for the `fov` entries, written at
  once; None returns to the map's value).
  The plain 4 Hz `camera-hold.csv` loop (no plan) is left to the caller on top of `read_back`;
  `hold_row(raw, reference)` formats one row of `HOLD_HEADER`
  (`t,elapsed,x,y,z,fx,fy,fz,fov,clock_flag,clock_hms,max_abs_dev,identical,ux,uy,uz`). The frame
  is rows right/forward/up plus position: `frame.position_floats` (default 12..14),
  `forward_floats` (4..6) and `up_floats` (8..10) pick the columns, `compare_skip` (default `[15]`,
  the position's w with the sector words) is left out of `max_abs_dev`, and the FOV, which is not in
  the frame, comes from the map's optional `fov_va` (f32; blank without it). The up columns are
  appended at the end so older readers keep their columns.
- Clock pin (the Python `CameraPin.pin(..., freeze_clock)`): the map's optional `clock`
  `{paused_flag_va, hms_va, paused_value = 1}` (preferred-base addresses). `pause_clock()` keeps the
  flag's byte and writes the paused value (suspended), `clock() -> (flag, "h:m:s")` for the hold CSV,
  `restore_clock()`; `restore()` puts the clock back too, and `Drop` restores sites and clock on any
  exit path that skipped it. `clock_unavailable_reason(map, profile_has_clock_pin, camera_pinned)`
  gives the `CLOCK_NOT_PINNED` reason. No driver or external tool is involved: it is one byte in the
  started process. The run writes `clock-pin` (pinned or the reason) and `clock-restored` events; the
  report adds a run-level `CLOCK_NOT_PINNED` (warn) with the reason, and a segment's
  `clock_pinned` is null when the hold CSV has no clock columns (no "clock moved" for a map without a clock).
- Time of day (schema 1.4.0): `clock.set_fields` is a list of `{name, va, encoding, value?,
  optional?}`; encodings `i32_hours`, `i32_minutes`, `i32_seconds`, `i32_seconds_of_day`,
  `u32_ms_of_day`, `f32_hours` and `bytes` (hex `value`, for constants such as a zeroed millisecond
  or a one-frame "clock was set" pulse). `set_time_of_day(h, m, s)` writes them in order, then
  s, m, h at `hms_va`/+4/+8, all in one suspension, saving the original bytes; after
  `READBACK_SETTLE_MS` (0.4 s since 1.0.26, 1 s before) it reads back every field not marked `optional` (a pulse the title
  clears itself) and fails with "readback mismatch" otherwise. The optional `weather` section maps
  field names to addresses (`fields`) and weather names to per-field hex values (`values`);
  `set_weather(name)` writes them the same way. `restore_clock()` puts every saved byte back in
  reverse order, then the pause flag; `restore()` and `Drop` call it. The map's addresses are data
  from the project's own static analysis, not part of this repository.

### `overlay`
- `Overlay::start()` (hidden, own UI thread, per-monitor-v2 DPI), `set_lines(Vec<bench_core::status::Line>)`
  (the lines of `bench_core::status::overlay_lines`; styles header, big, normal, warn; unchanged lines
  cost nothing), `follow(target_hwnd)` (anchors the panel in the top-right corner of the target's
  client area, `MARGIN` = 12 px in; `top_right` is the pure placement; the runner calls `follow` again
  every second). The panel is drawn with per-pixel alpha (`UpdateLayeredWindow`, premultiplied BGRA):
  a near-black rounded rectangle at `PANEL_ALPHA` (220/255), a lighter header band, a 2 px amber
  `ACCENT_RGB` border, text opaque and grayscale antialiased (owner: "AND A FUCKING BACKDROP").
  `render(lines, dpi, client_w, client_h)` is the pure renderer (memory DC): each line is measured
  with `DrawTextW(DT_CALCRECT)` in its own font (Segoe UI; 21/25/18 px at 96 for header/big/details),
  stacked with gaps, padded (`pad_px`, 14 px at 96), wrapped at `MAX_WIDTH_PERCENT` = 45 % of the
  client width; when the panel would be taller than the client the cap widens (60/75/95 %) and then
  the type shrinks, so no line is ever cut. The scale is `effective_dpi`: the window DPI or the
  client height relative to 1080 px, whichever is larger. `capture()` returns the last `Rendered`
  panel (pixels, line boxes, lines) for the private-desktop tests; `Rendered::over` and `png_rgb`
  make preview images. Also `set_dpi_override`, `place`, `show(bool)` (SW_SHOWNOACTIVATE), `close()`,
  `failure()`, `paints()` (panels presented). Every window operation is posted to the overlay's own
  thread; empty text is never handed to `DrawTextW`; the window procedure catches panics and a
  failure turns the overlay off. Styles: layered, transparent (click-through), top-most,
  no-activate, tool window. One overlay per process.

### `desktop`
- `current_thread_desktop()`, `attach_thread(desk)` (move a fresh thread before it owns a window),
  `name_of(desk)`, `current_name()`, `on_test_desktop()`, and a private, never-switched-to test
  desktop: windows on it are real (created, shown, painted) but never reach the user's screen.
  `tests/overlay_desktop.rs` shows a visible fake game and the overlay there and checks the
  overlay's top-right placement; `fake_game --visible` is honoured only on such a desktop.

### `emergency`
- `install()` (once: unhandled-exception filter, console control handler, panic hook), `arm(cleanup)`
  while the runner owns a game process, `disarm()`, `is_armed()`, `run(reason)`. The armed cleanup
  runs once: camera and clock bytes put back, unmute, `WM_CLOSE` and the graceful wait, then
  `run.json` with status `tool-fatal`. The kill-on-close Job stays the last resort.

### `updater`
- `UpdateConfig { repo, channel }` (empty repo = disabled), `check_for_update(&cfg, current, fetch) -> Check`
  (`Disabled | Current | Available { version, release } | Error`), `update_exe(&cfg, current, exe,
  confirm, fetch) -> Outcome { message, restart_required, version }`, `verify(data, sums, name)`,
  `swap_exe`, `cleanup_old_exe` (call at start), `Version` (semver ordering), `is_newer`.
  `fetch: &dyn Fn(&str) -> Result<Vec<u8>>`; `http_fetch` (feature `net`, default, `ureq`) is the real one.
- Safe install: `install_update(&cfg, current, exe, confirm, fetch, probe) -> Outcome`: verify against
  `SHA256SUMS`, stage as `<exe>.new.exe`, re-verify the bytes on disk, start it once headless
  (`probe_version`: `--version`, `CREATE_NO_WINDOW`, 30 s) and require the release's version, then
  rename the running exe to `<exe>.old` and the staged one into place (old put back if that fails),
  and write `<exe>.update.json`. `finish_update(exe, version)` at every start deletes `.old` and the
  marker once the new version runs; `rollback_exe` puts `.old` back before that; `restart(exe)`
  starts it detached. `UpdateConfig.api_base` and `allow_loopback_http` exist for the mock-server
  tests (`http_fetch_with(url, true)`). App: Service `install_update` / `rollback_update`, commands
  `install_update` and `restart_app`, CLI `update [--yes] [--rollback]`, buttons Install and
  Restart now. A GUI-subsystem exe writes CLI output to a redirected stdout (pipe or file).
  The source-copy zip install/rollback of the Python tool is not ported (the Rust tool ships as one exe).

### `framewatch`
- `Tail::new(path).lines()` (complete new lines; shares the file with the writer),
  `FrameTail::new(path, FrameColumns)`: `poll() -> Vec<FrameRow { elapsed_ms, frame_ms, draws, seen_at }>`,
  `feed(lines, seen_at)`, `alignment() -> Alignment`. The ready detector and the 5 s stats-line
  parser are pure and belong in bench-core (feed them from `Tail`/`FrameTail`).

### `shadercache`
- `census(folder) -> Census { exists, files, bytes }`, `read_stamp`, `write_stamp`,
  `victory_pipelines(cache, dir, book, compiled_prefix)`, `victory_mark(marks_dir, exe)`
  (BLAKE3 prefix; `"match" | "mismatch" | "unknown"`). The warm/cold/stale decision is bench-core's.

### `gates`
- `Gates` (`no_other_layer_process`; old keys ignored), `host_memory()` (free memory for
  `gate.json`, never a refusal), `process_gate(&g, image_names)` -> `Check`. The memory floors and
  the quiet window were removed in 1.0.7.
  Merging scenario/config values and the `game_build` SHA check stay in bench-core.

### `toast`, `console`
- `toast::notify(title, text, linger_s)`: a notification-area balloon (Windows shows it as a
  toast) from a message-only window; `toast::build` is the testable payload.
- `console::attach_parent_console() -> bool` for CLI mode of a GUI-subsystem exe.

### `fake_game` (test binary)
`fake_game --frame-log <csv> --ready-file <path> --exit-after <s> [--camera]`: hidden window,
VIctory-format `frame_ms,elapsed_ms,draws` rows about 60 per second, exit code 0 on WM_CLOSE;
`--camera` adds an executable region with a marker (`camera::FAKE_MARKER_*`), 8 site bytes and a
64-byte frame the "game" rewrites until the site is patched; `--camera-log <csv>` adds a renderer
thread that reads the frame (four 16-byte row loads) every 100 us while patched and logs each read
(`tests/e2e_fake_game.rs` checks the path player for torn reads, smoothness and sector words). Play mode (`fake_game play <game exe>
--set ...`) reads optional boot modes from `fake-game.txt` next to the game exe: `title_after_s`
(boot screen at 1 draw, Enter lost there), `ignore_presses` (the title ignores that many Enters),
`world_low_every` (every Nth world frame draws 95). `app/src-tauri/tests/e2e_title.rs` uses them:
late title, ignored first press, no title (`TITLE_NOT_REACHED`, graceful close), interleaved
low-draw world frames.

## Not implemented / limits
- Video capture: `video.rs` (Rust only; the Python tool keeps its stub). Windows Graphics Capture of
  the game HWND, D3D11 video processor (crop, scale, NV12), Media Foundation H.264 sink writer, WIC
  JPEG stills and contact sheet; see DESIGN.md "Video". The capture call itself cannot be tested:
  WGC refuses windows on a desktop that is not shown, so `tests/video_desktop.rs` uses the
  test-only window-DC source on a private desktop (fake_game `--visible --paint`).
- Shader-compile log counting: pure parsing, bench-core.
- `toast` and `overlay.show(true)` were never exercised visibly (desktop rule); only their
  construction, styles and off-screen placement are tested.
