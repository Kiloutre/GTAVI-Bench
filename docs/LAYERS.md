# Layer coverage map

Which compatibility layers GTAVI-Bench recognises, how it drives each family, and what is missing.
Static: built from reading the layers' files (read only, never built or run by this project) and
from the tool's own detection run over them (`python -I scripts/layer_survey.py <folders>`). Nothing
here is verified in game unless the row says so. Profiles live in `adapters/*.toml`; the schema and
the detection rules are in [DESIGN.md](DESIGN.md#layer-profiles-detection-and-capabilities).

Survey of 2026-12-04 (`layercompat`), 79 public repositories (the reference clones of the GTAVI
research library) and the six layers the owner builds from source (`GTAVI-owner-layers`).

## Status words

| Status | Meaning for a run |
|---|---|
| **supported** | detected with high confidence, every PortWatch/Series X setting mapped, per-frame frame times, camera pin; validated by a Bench run (`reference`), or the launch and settings interface of a Bench-validated reference with frame times Bench measures itself (`supported`, see below) |
| **partial** | detected and launchable; something is missing and the launcher says what (typical: a setting left to the layer, no key file, or no per-frame log on an account that may not read present events) |
| **unsupported** | recognised, but a run is refused (no launch interface, wrong OS/GPU, not playable) |
| **unknown** | no profile matches: the launcher shows "Not a known compat layer" |

"Partial" is never shown as supported: the launcher lists the missing pieces
(`SETTINGS_UNCONTROLLED`, `APPROXIMATE_FRAME_TIMES`, `CAPABILITY_MISSING`, ...).

## Frame times measured by Bench (etwframes, 2026-12-04)

A layer that writes no per-frame log no longer needs one. Bench reads the game's own present events
(an in-process ETW session on the DXGI, DxgKrnl and Win32k providers, nothing downloaded) and takes
the time between consecutive Present calls on the game's main swap chain as its frame times, dropped
presents included (PresentMon's `MsBetweenPresents`). They feed the same statistics, hitch counts and
score as a layer's own log; the report says who measured them (`frame_time_source.by` = `bench`,
label "measured by Bench from present events"; a layer's own log is `by` = `layer`, "from the
layer's log"). A layer's own per-frame log always wins; a capture that did not count as measured
(no present seen, more than 5 % unknown, lost events) is never used, and the report's
`APPROXIMATE_FRAME_TIMES` flag then says why.

**Rights.** Windows lets only elevated programs and members of the Performance Log Users group read
present events. Without either, the launcher shows the amber reason "Bench can't measure frame times
for this layer: Windows only lets elevated programs or members of Performance Log Users read present
events (frame times will be 5 s averages)" and a **Run with elevated privileges** button (only for a
layer without a per-frame log, only when the account cannot capture). The button saves the layer,
preset and settings, starts GTAVI-Bench again through Windows' UAC prompt (the person answers it)
with the same `%LOCALAPPDATA%`, `GTAVI_BENCH_HOME` and working folder, and closes the unelevated
window once the elevated one runs; its title ends in "(elevated)". Declining the prompt changes
nothing. The one-time alternative without elevation: an administrator adds the account to
**Performance Log Users** (Computer Management, Local Users and Groups, or
`net localgroup "Performance Log Users" <user> /add`), then the user signs out and back in.

So "supported" for these layers depends on the host: the profile's status is static, and on an
account that may not capture the launcher shows the host-dependent amber instead of green.

## Families

All but four of the repositories descend from the same root project (Marvisak/VIctory; see the
research library's `compat-layer/REPO-ANCESTRY.md`). What matters to the tool is not the history but
the **interface**: the front-end (`play` with a settings menu file, or `run` with environment
variables only), the switch prefix, the frame-time source and the title-screen input.

| Family (profiles) | Launch | Settings channel | Cache redirect | Shader preload | Frame times | Title press | Status |
|---|---|---|---|---|---|---|---|
| **VIctory play + frame log** (`victory`) | `victory.exe play <game>` | menu file in `VICTORY_HOME` + `--set` | `VICTORY_CACHE_DIR` | none before the game (the warm-up route translates and makes what it uses); `warm --used` when the cache has a used list of 1000 or more (gated on the exe text "has no pipelines made for this version"); no whole-game translation or full preload (1.0.13, 1.0.17) | `VICTORY_BENCH_CSV` per frame | key file `VICTORY_KEYS_FILE` | supported (reference) |
| **Arbor-mix locked releases** (`victory-locked`) | `<exe> play <game>` | none: the profile is compiled in (`--set`, upper-case `VICTORY_*` and the menu file ignored; since 1.0.16 Bench passes none of them: no `--set`, no menu file, no `VICTORY_PRELOAD_JOBS`) | `VICTORY_CACHE_DIR` (one cache and home per exe since 1.0.16, judged by the build, not the preset) | none (its preload mark written in Bench's home) | 5 s stats line | key file through the lower-case `victory_KEYS_FILE` (the lock clears only upper-case names; the build reads the name in any case), confirmed by its play log, else press A yourself | partial (unverified in game) |
| **VIctory play, no frame log** (`victory-menu`, `victory-intel`) | as above | as above | `VICTORY_CACHE_DIR` | none (unverified per fork: see open items) | 5 s stats line | key file | partial |
| **Renamed play forks** (`darner`, `sixmoon`, `longroad`, `blackbebe`, inferred `<P>`) | `<p>.exe play <game>` | `--res/--dlss/--framegen/--fg-type/--fps` + `--set` | `<P>_CACHE_DIR` | none (1.0.17: Darner's and longroad's `shaders <game>` is gone; their full preloads are never asked) | Darner `DARNER_BENCH_CSV` (host clock); others 5 s line | key file `<P>_KEYS_FILE` | Darner supported (reference); others partial |
| **VIctory env lineage** (`victory-env`, `victory-base`, `hitman-v7`, `revictory`, `victory-fsr4k`, `victory-xess`, `victory-bogdy`, `victory-xmem`) | `victory.exe run <game> --console <x> --execute` | environment only (`VICTORY_*`), per fork | `VICTORY_CACHE_DIR` | HITMAN-V7 and ReVIctory: `warm --used` (1.0.17: no `shaders`); others none | 5 s stats line (stdout/stderr) | key file where the exe has `VICTORY_KEYS_FILE`; HITMAN timed `VICTORY_KEYS`; ReVIctory its own `VICTORY_BENCH` script | partial; xmem unsupported on Windows |
| **Leonida lineage** (`leonida`, `jaxe`, `jaxe-amd`) | `<p>.exe run <game> --execute` | `LEONIDA_*`/`JAXE_*` environment | `<P>_CACHE_DIR` | `warm --used` (1.0.17: no `shaders`) | `LEONIDA_FRAME_TIMES` per frame (epoch µs); jaxe-amd CSV | key file (held-state format); jaxe-amd timed `JAXE_KEYS` | partial (unverified) |
| **larp** (`larp`, CNF's "Community Enhanced Fork" of VIctory) | `larp.exe run <game> --execute` | `LARP_*` environment (`LARP_RESOLUTION`, `LARP_UPSCALER`, `LARP_UPSCALER_SCALE`, `LARP_FRAME_GENERATION`, `LARP_FRAME_GENERATOR`, `LARP_FRAME_RATE`; "no cap" is `LARP_FRAME_RATE=1000`, unverified in game) + `--console` | `LARP_CACHE_DIR` | none before the game (its `translate` is whole-game: never used); at start it remakes every pipeline of `created-pipelines.bin` and holds input until they are made | 5 s stats line | timed pad script `LARP_INPUT_SCRIPT` (A on a schedule; no key file); `-- -skipToIIS` skips the intro as its release does (unverified in game); before Run, a warning when NVIDIA's shader heap for `larp.exe` (driver setting `0x001ABC0F`) is under 1024 MB (`[launch] nv_shader_heap_min_mb`, read only) | partial (unverified in game: one partial run reached the window) |
| **Own front-ends** (`vesper`, `leila`, `nova`) | not described | – | – | – | – | – | unsupported (stub) |
| **Independent layers** (`openscarlett`, `fitgirl`) | – | – | – | – | – | – | unsupported (not playable) |

Every launchable family gets the same isolation: the layer's home, cache and save copy in the
tool's folders, `LOCALAPPDATA` redirected for the env lineage, the user's own `<P>_*` variables
removed, the run folder as working folder. The camera and clock pin are the tool's own (the title
image is found in the process by the camera map's bytes) and work the same on every family.

### Settings for PortWatch (3840x2160, upscaler Quality, FG off, RT off, Series X)

| Profile | Output 3840x2160 | DLSS Quality (NVIDIA) | FSR Quality (AMD) | XeSS Ultra Quality (Intel) | FG off | RT off | Series X |
|---|---|---|---|---|---|---|---|
| `victory`, `victory-menu` | menu `{P}_MENU_RES=4k` | menu | refused (no FSR upscaler) | refused | yes | yes | yes |
| `darner`, `sixmoon`, `longroad`, `blackbebe` | `--res 4k` | `--dlss quality` | refused | refused | yes | yes | yes |
| `victory-intel` | menu | menu | refused | refused (XeSS stops at Quality) | yes | yes | yes |
| `hitman-v7` | refused at the output check unless the desktop is 3840x2160 | `VICTORY_DLSS=1`, `VICTORY_DLSS_MODE` | refused | refused | left to the layer | `VICTORY_BVH_BUILDER` unset | `--console` |
| `revictory` | `VICTORY_OUTPUT` (FSR draws 3840x2160) | not driven (uncontrolled) | `VICTORY_FSR_4K=quality` + `VICTORY_DLSS=0` | refused | left to the layer | yes | `--console` |
| `victory-fsr4k` | 3840x2160 under FSR | refused | `VICTORY_FSR_4K=quality` | refused | left to the layer | yes | `--console` |
| `victory-xess` | not found | refused | refused | `VICTORY_XESS_QUALITY=ultra_quality` | left to the layer | yes | `--console` |
| `victory-env` | `VICTORY_OUTPUT` | where the exe has the switch: `VICTORY_DLSS=1` + `VICTORY_DLSS_MODE=quality` (hotscarlett: `VICTORY_DLSS=quality`); refused elsewhere | refused | refused | `VICTORY_FRAMEGEN=0` / `VICTORY_FSR_FRAMEGEN=0` where present, else nothing set | yes | `--console` |
| `victory-base` | refused at the output check unless the desktop is 3840x2160 | as `victory-env` (IVlime-1.0, OceanDrive, VIctory-RTX3050-4gb, foxhound, momsbisburi, victory-rhi, hotscarlett); refused on the others | refused | refused | as `victory-env` | yes | `--console` |
| `razda4a-xen` | refused at the output check unless the desktop is 3840x2160 | refused | not driven (`VICTORY_FSR_PC` meaning unread) | refused | `VICTORY_FIDELITYFX_FRAMEGEN=0` | yes | `--console` |
| `leonida`, `jaxe` | `<P>_OUTPUT` | `<P>_DLSS_QUALITY=quality` (value names unverified) | refused | refused | yes (no switch set) | yes (no switch set) | `--console series-x` |
| `jaxe-amd` | `JAXE_OUTPUT` | refused | `JAXE_FSR_4K` | refused | yes | yes | yes |
| `larp` | `LARP_RESOLUTION=3840x2160` | `LARP_UPSCALER=dlss` + `LARP_UPSCALER_SCALE=0.6667` | refused (its README asks for an NVIDIA card) | refused | `LARP_FRAME_GENERATION=off` | left to the layer (no switch) | `--console series-x` |
| `minivi-v2` | `LARP_RESOLUTION=3840x2160` | `LARP_UPSCALER=dlss` + `LARP_UPSCALER_SCALE=0.6667` | `LARP_UPSCALER=fsr` + `LARP_UPSCALER_SCALE=0.6667` | refused | `LARP_FRAME_GENERATION=off` | `LARP_HW_RT=0` (the layer's default is 1, hardware DXR) | `--console series-x` |
| `minixs` | `LARP_RESOLUTION=3840x2160` | `LARP_UPSCALER=dlss` + `LARP_UPSCALER_SCALE=0.6667` | `LARP_UPSCALER=fsr` + `LARP_UPSCALER_SCALE=0.6667` | refused (XeSS is frame generation only via `LARP_XESS_FG`) | `LARP_FRAME_GENERATION=off` | `LARP_HW_RT=0` (the layer's default is 1, hardware DXR) | `--console series-x` |

"Refused" means the PortWatch gate stops the run with the reason before it starts; it never
substitutes another upscaler or mode.

## Repositories

Detection on the source tree alone (no build inside: the clones' binaries were removed). A
published release or a build is detected from the executable's strings instead, which is more
precise (see DESIGN.md "Release folders").

"After" (layercompat2, 2026-12-04) was re-surveyed one clone at a time for every repository whose
profile changed; the others keep their profile.

"Before" is the survey on integration `63fd50f` (`python -I scripts/layer_survey.py --json`, one
`detect()` per folder, no cache). "After" for the rows marked *expected* follows from the new
source-tree marks in `adapters/victory-env.toml` and was not re-surveyed: reads of the clone disk
were paused during the owner's game tests. Every clone reports "This is source code, not a build",
so the status below is the profile's status once a build of that clone is picked.

Coverage of the 79 repositories, by the profile's status:

| | Before | After (re-surveyed) |
|---|---|---|
| supported (reference profile: `victory`, `darner`) | 11 | 11 |
| supported, frame times measured by Bench (`victory-menu`, `longroad`, `blackbebe`; etwframes) | | 12 |
| partial (`victory-base`, `victory-env`; `victory-menu`, `blackbebe`, `longroad` before etwframes) | 37 | 24 |
| partial, unverified (`victory-fsr4k`, `leonida`, `victory-intel`, `victory-xess`, `jaxe-amd`, `sixmoon`, `victory-bogdy`, `hitman-v7`, `revictory`, `razda4a-xen`) | 20 | 19 |
| unsupported (stubs `nova`, `vesper`, `leila`, `percyscarlett`; `openscarlett`, `fitgirl`, `midrange-lab`, `arc-b580-notes`; `victory-xmem` on Windows) | 4 | 11 |
| unknown | 7 | 2 (Project-Wanted, kelvaroq: README-only checkouts) |

Within "partial", the env-lineage forks whose executable has the switches now get DLSS, its mode,
frame generation off and the window mode driven (`requires`, below): IVlime-1.0, OceanDrive,
VIctory-RTX3050-4gb, foxhound, momsbisburi, victory-rhi, hotscarlett (DLSS); momsbisburi,
victory-3080, Vertex, Vice-Tay-v2 (`VICTORY_FULLSCREEN`). None moves to "supported": with frame
times now measured by Bench, what keeps them partial is the settings (output resolution and frame
cap left to the layer, DLSS missing in most forks, open item 1).

With etwframes, the three profiles whose only gap was the per-frame log (`victory-menu`: 10
repositories; `longroad`; `blackbebe`) are `supported`: they use the launch and settings interface
of a Bench-validated reference (`victory`, `darner`) and Bench measures their frame times. None of
them has been run by Bench yet: their first run is the in-game check (frame times from present
events agree with the layer's 5 s lines, every setting applied).

All 79 were recognised as *some* profile or as unknown before; what changes is that three to six
repositories stop being scored as a wrong sibling. Detection confidence on a source tree alone is
"low" for every clone except `kilo-nvidia` (its own exe strings are known); a build raises it to
"high" from the exe strings.

| Profile (before) | Repositories | After | Missing for "supported" |
|---|---|---|---|
| `victory` (reference) | 0Arbor0-Arbor-mix (a build from source; its release exes are `victory-locked`), Broadside-RT, DuskHound-4070, LinkoArts-build, VIbecoded-NVIDIA, VIctory-Hydra, VIctory-MA, VIctory-NVIDIA, VIctory-SandBar, kilo-nvidia | same | nothing on a build that has `VICTORY_BENCH_CSV`; a fork without it falls to `victory-menu` |
| `victory-menu` | NVIctory, VIctory-Nvidia-Fire, VIctory-cycle-vi, Victory-Nvidia-optimized-orig, Whiplash-NVIDIA, fxceless-victory, miranda, victory-stas, victory-tapin | `supported` (etwframes) | a first Bench run; shader preload not declared (unverified per fork) |
| `minivi` | MiniVI | `supported` (etwframes) | a first Bench run (`MiniVI.exe`; nothing before the game since 1.0.17 (its `shaders` with play's four key switches is gone), no `VICTORY_PRELOAD=1` full preload; no DLSS ultraperformance, no live file, no scripted-input-only switch; its `# version=... console=` switch line, `MiniVI <v> \| Log: ` banner and `(<n> being made, <k> repeat-waits skipped)` stats are read) |
| `victory-intel` | VIctory-INTEL | same | per-frame frame log; XeSS Ultra Quality |
| `victory-base` | IVlime-1.0, LINUX-NVIDIA-VI, Marvisak-VIctory, OceanDrive, VIctory-LITE, VIctory-RTX3050-4gb, VIctory-StrixHalo, VKtory, VictoryArch, codec-d-cool_fox, foxhound, hotscarlett, klbf-lab, momsbisburi, rtx-vi, tinygusie2-victory-amd, victory-3080, victory-rhi, ztrx | same | DLSS, its mode, frame generation off and window mode driven where the exe has the switches (IVlime-1.0, OceanDrive, RTX3050-4gb, foxhound, hotscarlett, momsbisburi, victory-rhi; window: momsbisburi, victory-3080); output resolution and frame cap left to the layer (open item 1); per-frame frame log |
| `victory-base` | HITMAN-V7 | `hitman-v7` (verified: `Play-V7.cmd`, `Launcher-V7.cmd`, `early-keys.txt`) | output resolution switch; per-frame frame log |
| `victory-env` | DoubleGhosty-cool_fox, GanduTheftAutoVi, VIctory-Drumroll, Vertex, Vice-Tay-v2 | same | DLSS not in these forks (FidelityFX through `VICTORY_UPSCALER=7`, not driven: open item 1); window mode on Vertex and Vice-Tay-v2; per-frame frame log |
| `victory-fsr4k` | Northstar, Project-507, SlaktarnVI, VIctory-7900XTX, VIctory-AMD-UM, VIctory-Belobug-AMD, erry-coasting, victory-amd-xen | same | DLSS (AMD layers: FSR only); per-frame frame log |
| `victory-fsr4k` | ReVIctory, ReVictory-RDNA3 | `revictory` (verified on both: `apps/victory/src/launcher`, `launcher.rs`, `rpf_scan.rs`) | DLSS not driven; per-frame frame log |
| `victory-fsr4k` | VIctory-xmem, Valhalla-xmem, Xayia-VIctory-xmem-cadyx | `victory-xmem` (verified on all three: `setup.sh`, `env.sh`, plus `run.conf.default` in VIctory-xmem) | Linux + AMD only: refused on Windows |
| `victory-xess` | VIctory-Intel-Arc | same | DLSS/FSR; per-frame frame log |
| `victory-bogdy` | victory-bogdy | same | unverified interface |
| `darner` (reference) | Darner | same | nothing (Bench-validated) |
| `longroad`, `sixmoon`, `blackbebe` | longroad, sixmoon, blackbebec | longroad and blackbebe `supported` (etwframes); sixmoon same | longroad, blackbebe: a first Bench run; sixmoon: its interface (unverified) |
| `leonida` | kuma, mandy | same | in-game confirmation of `LEONIDA_DLSS_QUALITY` value names and the held-state key file |
| `jaxe-amd` | eikkapine-victory-amd | same | DLSS (AMD build); in-game confirmation |
| stubs | Nova-ImperialSpy (`nova`), vesper | same | no launch interface described |
| unsupported | OpenScarlett, fitgirlrecomp-FitGirl | same | not a playable layer |
| unknown | Leila | `leila` stub (`engine/build.ps1` added: 3 marks) | its unpacked `<install>/engine/victory.exe` is a VIctory play build and detects as `victory`; the one-file `leila.exe` is not driven |
| unknown | PercyScarlett | `percyscarlett` stub; its `runtime/victory` folder detects as `victory-base` (verified) | pick `runtime/victory` or its `target/release/victory.exe` |
| unknown | RAZDA4A-XEN | `razda4a-xen` (release folder: `RAZDA4A_XEN.exe`, `RAZDA4A XEN.bat`, `WAVE.json`, `warm_shaders.bat`) | exe not in the clone (removed); FSR switch meaning; per-frame frame log. Upstream is under a DMCA notice (2026-12-01) |
| unknown | VIctory-midrange-lab, victory-arc-b580 | `midrange-lab`, `arc-b580-notes` (unsupported: patches and notes, not layers) | build VI-BR-PORT or fxceless/victory-fork with them and pick that build |
| unknown | Project-Wanted, kelvaroq | same | README only in the checkout (Project-Wanted's package `bin/victory.exe` detects as `victory-env`; kelvaroq's source is not published) |

## Owner-built layers (`%LOCALAPPDATA%\GTAVI-owner-layers`)

The owner builds six layers from source, each as `<layer>\src` (the clone) with the build in
`<layer>\target\<profile>\` beside it. All three ways of picking one now detect the build:

| Layer | Exe | Profile | Pick the exe | Pick `<layer>` | Pick `<layer>\src` (before → after) | Commit known from |
|---|---|---|---|---|---|---|
| darner | `target\release\darner.exe` | `darner` (reference) | build, high | build, high | source (red) → build, high | `[[known_build]]` sha256; now also `src\.git` |
| longroad | `target\release\longroad.exe` | `longroad` (partial) | build, high | build, high | source (red) → build, high | as above |
| hitman-v7 | `target\release\victory.exe` | `hitman-v7` | build, high | build, high | (its `src\target` build was used already) | as above |
| revictory | `target\release\victory.exe` | `revictory` | build, high | build, high | source, scored `victory-fsr4k` → build `revictory`, high | as above |
| victory-xmem | `target\release\victory.exe` | `victory-xmem` (unsupported on Windows: Linux + AMD) | build, high | build, high | source, scored `victory-fsr4k` → build `victory-xmem`, high | as above |
| mandy | `target\diag\leonida.exe` | `leonida` | build, high | build, high | (its own `d3d12\target` build) | as above |

Before this branch, picking `<layer>\src` found the source tree and reported "build it first"
(darner, longroad) or scored a sibling profile (revictory and victory-xmem as `victory-fsr4k`).
Now a source tree with a `target\<profile>\` folder beside it (`<layer>\target`) or inside it uses
that build: the exe with a known name for the matched profile first, then `release`, then the newest.
Only that one exe is read; the Git commit comes from `src\.git` (HEAD and refs, no git process).

## Detectors replayed from real runs (2026-12-05)

One real run per port, its log lines replayed through the detectors the runner uses
(`crates/bench-core/tests/port_replay.rs`, one table row per port; fixtures in
`crates/bench-core/tests/fixtures/ports/`, owner names and folders replaced, each with that run's
own events as the ground truth). Times are seconds from the game window. "= run" means the replay
finds the run's own time to the millisecond. Arbor-mix's preload has its own replay
(`bench_core::prewarm::arbor_replay_tests`).

| Port (run, commit) | Before the window (from the real log) | Title / world / ready (from the real log) | Stats line | Render line (PortWatch) | Source only / unverified |
|---|---|---|---|---|---|
| kilo-nvidia landing13 (`133137`, b52df86, `victory`) | no preload in that run | title from its per-frame log (the stats line alone: 23 s later); world 60.9, ready 273.9 = run | 80 of 80 read | 2560x1440 to 3840x2160 (DLSS line) | its own preload lines: source only (the VIctory family's `shaders`/`warm` lines, read in the hitman-v7 and ReVIctory rows) |
| Darner (`125711` and `174101`, 8a7ff4c) | play preload (`DARNER_FIRST_START_PRELOAD=1`, its stdout): a real percentage and the step's time left. **Fixed:** the translation sat at 79 % (Darner prints the file it reads, which stalls at the biggest); now the count against the build's total | title and world from its per-frame log (the stats line is not earlier); ready 95.5 = run | 80 of 80 | 2560x1440 to 3840x2160 | the DarnerPreload window: class only (never the game window; the window wait holds while it is up); its progress comes from stdout |
| HITMAN-V7 (`164456`, b8012ac) | `shaders`: live; `warm` (0 to make): plan and result | no title gate in that run; world 79.9 = run; ready: the run's warm-up cap fired first (the replay is not earlier) | 80 of 80 | 2560x1440 to 3840x2160 | |
| ReVIctory 631b2ed (`143531`) | `shaders` and `warm` (2,385 to make): live | no title gate (its own runner presses A); world 49.6, ready 72.5 = run (local stamps) | 64 of 64 | none in that log | the render line: unverified for 631b2ed |
| ReVIctory 7933009 (`002020`) | `shaders`: live; `warm` (20 to make): plan and result | that run never saw the world (" \| focused=" in its stats line); **fixed since**: world 47.9, ready 64.9 from the same lines | 80 of 80 | 2560x1440 to 3840x2160 (FidelityFX dispatch line) | |
| longroad (`154908` and `151841`, 87feabe) | `shaders`: live; in-launch preload (`LONGROAD_PRELOAD=1`): a real percentage, the step's time left | title 21.8, passed 26.8, world 67.8 = run; ready: warm-up cap first | 80 of 80 | 2560x1440 to 3840x2160 | the library step's length on a first preload (time left "unknown" until it starts) |
| mandy (`172010`, d9b618f, `leonida`) | `shaders`: live | title 17.8, passed 32.5, world 90.7 = run; ready: warm-up cap first | 80 of 80 | none (no DLSS in that run) | the render line: source only (leonida-gpu `DLSS: feature made`) |
| Arbor-mix (`005518`, 350fbe0, `victory`) | `play` preload, "step N of 3": a real percentage and the time left (rough until its first run) | no real log yet (the run was still preloading) | no real log | no real log | title, world, ready, stats and render: unverified |
| every other profile | the generic fallback: "The port says: <its last line>" and "nothing new for 0:42" | no real log: source only | | | |

## Settings switch evidence (`[setting_evidence]`)

A profile may name, per setting, the switch string the executable must contain
(`[setting_evidence] output_resolution = "VICTORY_OUTPUT"`). On a build without that string the
setting and its map rules are dropped and the launcher reports `SETTINGS_UNCONTROLLED` with "the
executable does not contain ...", instead of setting a variable the layer never reads. With no exe
(source only) the profile is kept unchanged and the setting is "not checked". This is how the many
env-lineage forks, which each added their own `VICTORY_*` switches, can share one profile.

A single mapping rule can do the same (`[[map]] requires = "VICTORY_DLSS_MODE"`): the rule counts
only when the executable contains the string. A setting left with no rule is uncontrolled; a
requested value with no rule left is refused ("no mapping rule matched"), so DLSS is refused on a
fork without the switch instead of being set and ignored; an `[upscaling]` upscaler whose every rule
is gone is not offered. With no exe the profile is unchanged ("not checked"; the first matching rule
in file order wins, which is why hotscarlett's `VICTORY_DLSS=<mode>` rule comes before the
`VICTORY_DLSS=1` one).

When several profiles reach the same score, a profile's detect `priority` counts only if it has a
positive clue (a file, an exe string, a README marker) that another tied profile lacks; otherwise
the best-supported profile wins, then the profile order. A bare `victory.exe` is `victory-env`,
never a fork profile by its priority alone.

## Open items

1. **Env lineage, not driven yet**: group B's FidelityFX (`VICTORY_UPSCALER=7` + `VICTORY_FFX_SCALE`,
   marked unsafe by those forks), Vertex's DLSS plug-in (`VICTORY_DLSS_PLUGIN`), the output
   resolution of the DLSS forks (stock 3840x2160 has no switch; IVlime has 1280x720/1600x900 only)
   and the frame cap (`VICTORY_TITLE_FPS` is the title's rate, not a cap).
2. **Project-Wanted and kelvaroq** stay unknown: their checkouts hold a README only.
3. **Shader preload for the play forks** (`victory-menu`, `victory-intel`, `sixmoon`,
   `blackbebe`): DESIGN.md does not declare `play-preload` for them; needs a source check per fork
   for the "has no pipelines made for this version" path before enabling it.
4. **Walk depth parity**: the app's source-tree clue walk stops at depth 4, the Python spec checks
   paths directly. ReVIctory's and PercyScarlett's marks are now at depth 4 or less; two remain at
   depth 5 and are seen by the Python spec only: `crates/victory-gpu/src/xess/mod.rs`
   (`victory-xess`, a `files_required`: a VIctory-Intel-Arc source tree scores 3 lower in the app)
   and `crates/victory-gpu/src/host/frame_log.rs` (`victory`, `victory-menu` files/absent/lacks).
   Fix: a depth-4 mark of the same meaning, or the walk probing the profiles' marked paths.
5. **Per-frame frame times**: the layer's own log exists only for `victory`, `darner`,
   `leonida`/`jaxe` and `jaxe-amd`; every other family now gets them from Bench's present capture
   (etwframes), on an account that may read present events (elevated, or Performance Log Users).
   Elsewhere they stay 5 s averages (`APPROXIMATE_FRAME_TIMES`). Not yet checked in game.
