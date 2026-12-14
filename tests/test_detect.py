# SPDX-License-Identifier: GPL-3.0-or-later
"""Layer detection on synthetic executables (placeholder bytes holding the clue strings; never executed)."""
from __future__ import annotations

import struct
import tempfile
from pathlib import Path

from gtavi_bench import exeinfo
from gtavi_bench.layers import detect, support

NVIDIA = ["nvidia"]


def exe(path: Path, *strings: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"MZ\0\0" + b"".join(s.encode() for s in strings) + b"\0tail")   # back to back, as compilers store them
    return path


def det(p: Path):
    return detect(p, use_cache=False)


def level(d) -> str:
    return support(d, vendors=NVIDIA, platform="windows")["level"]


def test_each_family_by_its_strings_not_its_name():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        ref = det(exe(t / "ref/victory.exe", "VICTORY_KEYS_FILE", "VICTORY_MENU_FILE", "VICTORY_HOME", "victory-settings.txt",
                      "Log: ", "VICTORY_BENCH_CSV", "VICTORY_LIVE_FILE", "VICTORY_DATA_DIR"))
        assert (ref.profile.id, ref.confidence) == ("victory", "high")
        menu = det(exe(t / "menu/victory.exe", "VICTORY_KEYS_FILE", "VICTORY_MENU_FILE", "VICTORY_HOME", "victory-settings.txt", "Log: "))
        assert menu.profile.id == "victory-menu"
        hit = det(exe(t / "hit/victory.exe", "VICTORY_DATA_DIR", "VICTORY_CACHE_DIR", "VICTORY_STREAMLINE_DIR", "VICTORY_KEYSG",
                      "VICTORY_FRAMEGEN_SMOOTH_MOTION_CHECK"))
        assert (hit.profile.id, hit.confidence) == ("hitman-v7", "high")
        assert hit.capability_evidence["key_file_input"] == "missing" and not hit.profile.capabilities["key_file_input"]
        rev = det(exe(t / "rev/victory.exe", "VICTORY_DATA_DIR", "VICTORY_CACHE_DIR", "launcher.txt", "Warm Used", "bench_bookmarks"))
        assert (rev.profile.id, rev.confidence) == ("revictory", "high")
        xm = det(exe(t / "xm/victory.exe", "VICTORY_DATA_DIR", "VICTORY_MENU_FILE",
                     "unified memory is not there: this needs an AMD card"))
        assert xm.profile.id == "victory-xmem"
        s = support(xm, vendors=NVIDIA, platform="windows")
        assert s["color"] == "red" and "Linux" in s["reasons"][0]
        dar = det(exe(t / "d/darner.exe", "DARNER_KEYS_FILE", "DARNER_DATA_DIR", "darner-settings.txt", "DARNER_BENCH_CSV"))
        assert (dar.profile.id, dar.confidence) == ("darner", "high") and dar.capability_evidence["frame_log"] == "found"
        lr = det(exe(t / "l/longroad.exe", "LONGROAD_KEYS_FILE", "LONGROAD_DATA_DIR", "longroad-settings.txt"))
        assert lr.profile.id == "longroad"
        le = det(exe(t / "m/leonida.exe", "LEONIDA_KEYS_FILE", "LEONIDA_DATA_DIR", "LEONIDA_TELEPORT"))
        assert le.profile.id == "leonida" and le.capability_evidence["frame_log"] == "missing"
        assert not le.profile.capabilities["frame_log"]          # no per-frame file in this build: 5 s stats instead


def test_name_alone_is_never_green():
    with tempfile.TemporaryDirectory() as t:
        d = det(exe(Path(t) / "x/victory.exe", "nothing useful"))
        assert d.confidence == "name-only" and level(d) != "ok"


def test_unknown_renamed_fork_is_inferred_and_amber_with_the_external_camera_pin():
    with tempfile.TemporaryDirectory() as t:
        d = det(exe(Path(t) / "x/zephyr.exe", "VICTORY_STREAMLINE_LOG", "ZEPHYR_KEYS_FILE", "ZEPHYR_HOME", "ZEPHYR_CACHE_DIR",
                    "ZEPHYR_DATA_DIR", "zephyr-settings.txt"))
        assert d.inferred_prefix == "ZEPHYR" and d.profile.id == "inferred-zephyr"
        s = support(d, vendors=NVIDIA, platform="windows")
        # inferred and never validated, but a renamed VIctory fork takes the external camera pin (the
        # title's camera publish, found by the camera map's bytes; adapters/victory-renamed.toml):
        # PARTIAL, not refused, as the Rust tool says (`GTAVI-Bench detect`)
        assert (s["color"], s["word"]) == ("amber", "PARTIAL"), s
        assert not any("cannot pin the camera" in r for r in s["reasons"]) and d.profile.capabilities.get("camera_pin")
        assert d.profile.data["launch"]["env"]["ZEPHYR_DATA_DIR"] == "{save}"


def test_conflicting_clues_are_amber():
    with tempfile.TemporaryDirectory() as t:
        d = det(exe(Path(t) / "x/victory.exe", "VICTORY_KEYS_FILE", "VICTORY_HOME", "launcher.txt", "Warm Used",
                    "VICTORY_DATA_DIR", "VICTORY_CACHE_DIR", "VICTORY_STREAMLINE_DIR"))
        assert d.confidence != "high" and level(d) != "ok"


def test_not_a_layer_and_source_trees_and_helpers_are_red():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        d = det(exe(t / "other/notepad.exe", "hello"))
        assert d.kind == "unrelated" and level(d) == "unsupported"
        src = t / "src"
        (src / "crates/victory-gpu").mkdir(parents=True)
        (src / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
        d = det(src)
        assert d.kind == "source" and d.suggestion is None
        s = support(d, vendors=NVIDIA, platform="windows")
        assert s["color"] == "red" and "source code, not a build" in s["reasons"][0] and "build it first" in s["reasons"][0]
        built = exe(src / "target/release/victory.exe", "VICTORY_KEYS_FILE", "VICTORY_BENCH_CSV")
        exe(src / "target/release/deps/victory-0123.exe", "VICTORY_KEYS_FILE")
        d = det(src)
        assert d.kind == "source" and d.suggestion == built
        assert f"use {built} instead" in support(d, vendors=NVIDIA, platform="windows")["reasons"][0]
        h = det(src / "target/release/deps/victory-0123.exe")
        assert h.kind == "helper" and level(h) == "unsupported"
        assert det(t / "nowhere").kind == "missing"


def test_colour_per_level_and_version_is_not_git():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        ref = det(exe(t / "r/victory.exe", "VICTORY_KEYS_FILE", "VICTORY_MENU_FILE", "VICTORY_HOME", "victory-settings.txt",
                      "Log: ", "VICTORY_BENCH_CSV", "VICTORY_LIVE_FILE"))
        s = support(ref, vendors=NVIDIA, platform="windows")
        assert (s["level"], s["color"], s["word"]) == ("ok", "green", "OK") and s["details"]
        lr = det(exe(t / "l/longroad.exe", "LONGROAD_KEYS_FILE", "LONGROAD_DATA_DIR", "longroad-settings.txt"))
        s = support(lr, vendors=NVIDIA, platform="windows")
        # longroad pins the camera externally (adapters/victory-renamed.toml) and has no per-frame log:
        # PARTIAL, as the Rust tool says (`GTAVI-Bench detect`)
        assert (s["color"], s["word"]) == ("amber", "PARTIAL") and not any("CAMERA_NOT_PINNED" in r for r in s["reasons"]), s
        assert "commit" not in ref.version and "source_tree" not in ref.version
        rec = ref.record()
        assert rec["profile"] == "victory" and rec["confidence"] == "high" and rec["exe"]["name"] == "victory.exe"


def test_env_prefix_and_pdb_readers():
    data = b"..VICTORY_STREAMLINE_LOGFOO_KEYS_FILEFOO_DATA_DIR.."
    assert exeinfo.env_prefixes(data) == ["FOO"]
    # a minimal PE with a CodeView debug record, plus an embedded DLL's record earlier in the file
    sect_raw, sect_rva = 0x200, 0x1000
    pe = bytearray(0x400)
    pe[:2] = b"MZ"
    struct.pack_into("<I", pe, 0x3C, 0x80)
    pe[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<H", pe, 0x86, 1)                  # one section
    struct.pack_into("<H", pe, 0x94, 0xF0)               # optional header size (PE32+)
    struct.pack_into("<H", pe, 0x98, 0x20B)
    struct.pack_into("<II", pe, 0x98 + 112 + 6 * 8, sect_rva, 28)          # debug directory
    struct.pack_into("<IIII", pe, 0x98 + 0xF0 + 8, 0x200, sect_rva, 0x200, sect_raw)
    struct.pack_into("<IIII", pe, sect_raw + 12, 2, 40, sect_rva + 0x40, sect_raw + 0x40)
    pe[sect_raw + 0x40:sect_raw + 0x40 + 24] = b"RSDS" + bytes(20)
    pe[sect_raw + 0x58:sect_raw + 0x58 + 14] = b"C:/x/mine.pdb\0"
    pe[0x100:0x118] = b"RSDS" + bytes(20)
    pe[0x118:0x128] = b"C:/y/other.pdb\0\0"
    assert exeinfo.pdb_name(bytes(pe)) == "mine.pdb"


# ---------------------------------------------------------------- release folders (layouts of published releases, 2026-12-04)

PLAY = ("VICTORY_KEYS_FILE", "VICTORY_HOME", "victory-settings.txt", "Log: ", "VICTORY_DATA_DIR", "VICTORY_CACHE_DIR")


def test_release_layer_in_a_wrapper_or_bin_folder():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        exe(t / "fire/VIctory-Fire-1.1/victory.exe", *PLAY)           # one wrapper folder (VIctory-Fire-1.1.zip)
        (t / "fire/VIctory-Fire-1.1/fire").mkdir()
        d = det(t / "fire")
        assert (d.kind, d.exe.name, d.profile.id) == ("build", "victory.exe", "victory-menu")
        assert any(n.startswith("release layout: the layer executable is VIctory-Fire-1.1/victory.exe") for n in d.notes)
        exe(t / "pw/Project-Wanted/bin/victory.exe", "VICTORY_KEYS", "VICTORY_OUTPUT", "VICTORY_DATA_DIR")
        d = det(t / "pw")
        assert d.exe.relative_to(t / "pw").as_posix() == "Project-Wanted/bin/victory.exe" and d.profile.id == "victory-env"
        exe(t / "cf/target/release/victory.exe", "VICTORY_KEYS", "VICTORY_OUTPUT", "VICTORY_DATA_DIR")   # a release zip, not a tree
        d = det(t / "cf")
        assert d.kind == "build" and d.exe.relative_to(t / "cf").as_posix() == "target/release/victory.exe"


def test_release_launcher_beside_the_layer_is_skipped():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        exe(t / "m/momsbisburi/momsbisburi.exe", "a launcher window")
        exe(t / "m/momsbisburi/victory.exe", "VICTORY_KEYS", "VICTORY_DATA_DIR", "VICTORY_OUTPUT")
        assert det(t / "m").exe.name == "victory.exe"
        exe(t / "v/VesperLauncher.exe", "a launcher window")
        exe(t / "v/vesper/vesper.exe", "VESPER_CACHE_DIR")
        assert det(t / "v").exe.name == "vesper.exe"
        exe(t / "x/XSEmuLauncher/bin/XSEmuLauncher.exe", "VICTORY_DATA_DIR", "DARNER_DATA_DIR")   # a launcher for other layers
        assert det(t / "x").kind == "no-exe"
        # the launcher picked by hand: red, and the layer beside it is named
        f = exe(t / "f/Foxhound.exe", "a launcher window")
        exe(t / "f/victory.exe", "VICTORY_KEYS", "VICTORY_DATA_DIR", "VICTORY_OUTPUT")
        d = det(f)
        s = support(d, vendors=NVIDIA, platform="windows")
        assert d.kind == "unrelated" and d.suggestion.name == "victory.exe" and "use " in s["reasons"][0]


def test_renamed_release_exe_is_identified_by_its_strings():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        d = det(exe(t / "a/CustomVI.exe", *PLAY))
        s = support(d, vendors=NVIDIA, platform="windows")
        assert d.profile.id == "victory-menu" and d.exe.name == "CustomVI.exe"
        assert any(r.startswith("renamed executable (CustomVI.exe)") for r in s["reasons"]) and s["level"] == "partial"
        d = det(exe(t / "m/MiniVI.exe", *PLAY, "minivi-play-", "VICTORY_NAN_SCRUB"))
        s = support(d, vendors=NVIDIA, platform="windows", present_capture=True)
        assert d.profile.id == "minivi" and d.exe.name == "MiniVI.exe"
        assert s["level"] == "ok" and not s["reasons"]
        d = det(exe(t / "b/runner/LinkoArts-VI.exe", "DARNER_KEYS_FILE", "DARNER_DATA_DIR", "darner-settings.txt", "DARNER_BENCH_CSV", "Log: "))
        assert d.profile.id == "darner"
        d = det(t / "b")                                                     # the release folder itself
        assert d.profile.id == "darner" and d.exe.name == "LinkoArts-VI.exe"
        # strings that are nobody's interface: still unrelated
        assert det(exe(t / "c/notes.exe", "hello")).kind == "unrelated"


def test_installers_and_archives_say_what_to_do():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        d = det(exe(t / "Mandy-Setup-v1.0.1.exe", "an installer"))
        assert d.kind == "installer" and "install it" in support(d, vendors=NVIDIA, platform="windows")["reasons"][0]
        z = t / "layer.zip"
        z.write_bytes(b"PK\3\4")
        d = det(z)
        assert d.kind == "archive" and "extract it" in support(d, vendors=NVIDIA, platform="windows")["reasons"][0]


def test_bogdy_release_is_the_env_lineage():
    with tempfile.TemporaryDirectory() as t:
        d = det(exe(Path(t) / "victory-amd.exe", "VICTORY_KEYS_FILE", "VICTORY_HOME", "victory-settings.txt", "VICTORY_DATA_DIR",
                    "VICTORY_CACHE_DIR"))
        assert d.profile.id == "victory-bogdy" and d.profile.launchable and d.profile.data["launch"]["argv"][1] == "run"


def test_jaxe_amd_release_is_told_from_the_nvidia_build():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        # the AMD release's layout: jaxe.exe with fidelityfx/, D3D12/ and its launcher beside it
        amd = exe(t / "amd/jaxe.exe", "JAXE_DATA_DIR", "JAXE_CACHE_DIR", "JAXE_FSR_4K", "JAXE_FSR_PC", "JAXE_FIDELITYFX_DIR",
                  "JAXE_KEYS", "JAXE_FRAME_TIMES_FILE", "JAXE_OUTPUT")
        for rel in ("fidelityfx/amd_fidelityfx_upscaler_dx12.dll", "D3D12/D3D12Core.dll", "jaxe Launcher.cmd"):
            (t / "amd" / rel).parent.mkdir(parents=True, exist_ok=True)
            (t / "amd" / rel).write_bytes(b"placeholder")
        a = det(amd)
        assert (a.profile.id, a.confidence) == ("jaxe-amd", "high"), (a.profile.id, a.confidence, a.alternatives)
        assert a.profile.capabilities["frame_log"] == "csv-header" and not a.profile.capabilities["key_file_input"]
        assert a.profile.data["frame_log"]["columns"]["elapsed_ms"] == "elapsed_s"   # seconds: read as such
        env = a.profile.data["launch"]["env"]
        assert env["JAXE_FRAME_TIMES_FILE"] == "{run}/frames.csv" and env["JAXE_KEYS_FILE"] == "" and "15:Enter" in env["JAXE_KEYS"]
        # no key file: the layer's timed Enter list passes the title, so partial (amber), not unsupported
        s = support(a, vendors=["amd"], platform="windows")
        assert s["level"] == "partial", s
        assert not any("presses A on the title screen" in r or "press A on the title screen yourself" in r for r in s["reasons"]), s["reasons"]
        assert a.profile.data["upscaling"]["vendors"] == ["amd"]
        # the NVIDIA build: key file and DLSS, no JAXE_FSR_4K
        nv = det(exe(t / "nv/jaxe.exe", "JAXE_DATA_DIR", "JAXE_KEYS_FILE", "JAXE_DLSS_DIR", "JAXE_FIDELITYFX_DIR", "JAXE_FRAME_TIMES"))
        assert nv.profile.id == "jaxe", (nv.profile.id, nv.alternatives)
        assert "jaxe-amd" not in [x[0] if isinstance(x, (tuple, list)) else getattr(x, "id", x) for x in (nv.alternatives or [])]


def test_larp_release_is_its_own_profile_with_its_pad_script():
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        # the release's layout: bin/larp.exe beside launch.ps1, dlss/ and fsr/ (adapters/larp.toml evidence)
        larp = exe(t / "larp/bin/larp.exe", "LARP_CACHE_DIR", "LARP_DATA_DIR", "LARP_INPUT_SCRIPT", "larp-image-",
                   "LARP_UPSCALER_SCALE", "LARP_RESOLUTION", "LARP_FRAME_RATE")
        for rel in ("bin/launch.ps1", "bin/dlss/nvngx_dlss.dll", "bin/fsr/amd_fidelityfx_upscaler_dx12.dll"):
            (t / "larp" / rel).parent.mkdir(parents=True, exist_ok=True)
            (t / "larp" / rel).write_bytes(b"placeholder")
        for target in (larp, t / "larp"):          # the exe, or the release folder it sits under
            d = det(target)
            assert (d.profile.id, d.confidence) == ("larp", "high"), (d.profile.id, d.confidence, d.alternatives)
            assert d.inferred_prefix is None
        assert d.profile.status == "unverified" and d.profile.launchable and not d.profile.capabilities["key_file_input"]
        s = support(d, vendors=NVIDIA, platform="windows")
        assert s["level"] == "partial", s                     # never green before a run in game
        assert not any("presses A on the title screen" in r or "press A on the title screen yourself" in r for r in s["reasons"]), s["reasons"]
        launch = d.profile.data["launch"]
        assert launch["env"]["LARP_INPUT_SCRIPT"] == "{run}/input-script.txt"
        script = launch["write_file"][0]
        assert script["path"] == launch["env"]["LARP_INPUT_SCRIPT"]
        steps = [ln for ln in script["text"].splitlines() if ln and not ln.startswith("#")]
        assert steps[0] == "10s press A" and steps[-1] == "14400s press A"   # 1.0.25: Bench waits past its limit while larp makes pipelines
        assert all(ln.endswith("s press A") and ln.split("s ")[0].isdigit() for ln in steps)   # its script.rs line form
        # MiniVI v2.0: larp-based MiniVI.exe disambiguated from MiniVI v1 (victory.toml) via LARP_CACHE_DIR + LARP_HW_RT
        mv2 = exe(t / "minivi-v2/MiniVI.exe", "minivi-play-", "LARP_CACHE_DIR", "LARP_DATA_DIR",
                  "LARP_INPUT_SCRIPT", "LARP_HW_RT", "larp-image-", "LARP_UPSCALER_SCALE")
        dmv2 = det(mv2)
        assert (dmv2.profile.id, dmv2.confidence) == ("minivi-v2", "high"), (dmv2.profile.id, dmv2.confidence, dmv2.alternatives)
        assert dmv2.profile.status == "unverified" and dmv2.profile.launchable
        assert "ray_tracing" in dmv2.profile.capabilities["settings"]
        # MiniXS (renamed from MiniVI at v2.1.0): MiniXS.exe + minixs-play- + LARP_CACHE_DIR + LARP_HW_RT
        mxs = exe(t / "minixs/MiniXS.exe", "minixs-play-", "LARP_CACHE_DIR", "LARP_DATA_DIR",
                  "LARP_INPUT_SCRIPT", "LARP_HW_RT", "larp-image-", "LARP_UPSCALER_SCALE")
        dmxs = det(mxs)
        assert (dmxs.profile.id, dmxs.confidence) == ("minixs", "high"), (dmxs.profile.id, dmxs.confidence, dmxs.alternatives)
        assert dmxs.profile.status == "unverified" and dmxs.profile.launchable
        assert {"ray_tracing", "window_mode"} <= set(dmxs.profile.capabilities["settings"])


def _tree(root: Path, prefix: str) -> Path:
    """A renamed-fork source tree (layercompat): crates, play front-end, example config."""
    p = prefix.lower()
    for c in ("gpu", "hle", "loader"):
        (root / f"crates/{p}-{c}").mkdir(parents=True, exist_ok=True)
        (root / f"crates/{p}-{c}/Cargo.toml").write_text("[package]\n", encoding="utf-8")
    (root / f"apps/{p}/src").mkdir(parents=True, exist_ok=True)
    (root / f"apps/{p}/src/play.rs").write_text("", encoding="utf-8")
    (root / f"{p}.example.toml").write_text("", encoding="utf-8")
    (root / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
    return root


def test_source_tree_with_its_build_beside_it():
    """<layer>/src with the build in <layer>/target/<profile>/ (the owner's layer builds, layercompat)."""
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        src = _tree(t / "darner/src", "DARNER")
        assert det(src).kind == "source"
        built = exe(t / "darner/target/release/darner.exe", "DARNER_KEYS_FILE", "DARNER_DATA_DIR", "DARNER_HOME",
                    "darner-settings.txt", "DARNER_BENCH_CSV", "Log: ")
        d = det(src)
        assert (d.kind, d.profile.id) == ("build", "darner")
        assert d.exe == built
        assert any("beside the source tree" in n for n in d.notes)
        # the exe and the <layer> folder read <layer>/src's source clues
        for pick in (built, t / "darner"):
            d = det(pick)
            assert d.profile.id == "darner" and any(e.startswith("crate darner-") for e in d.evidence), d.evidence


def test_setting_evidence_drops_a_setting_the_exe_lacks():
    from gtavi_bench.layers import Profile, _with_capability_evidence, _all_needles, map_settings
    p = Profile("t", "1", "partial", "t", {
        "capabilities": {"settings": ["console_profile", "upscaler", "upscaler_mode"]},
        "setting_evidence": {"upscaler": "VICTORY_DLSS", "upscaler_mode": "VICTORY_DLSS_MODE"},
        "map": [{"setting": "upscaler", "channel": "env", "key": "VICTORY_DLSS", "value": "1"},
                {"setting": "upscaler_mode", "channel": "env", "key": "VICTORY_DLSS_MODE", "value": "quality"}]}, Path("t.toml"))
    q, status, notes = _with_capability_evidence(p, {"VICTORY_DLSS"})
    assert q.supports_setting("upscaler") and not q.supports_setting("upscaler_mode")
    assert status == {"setting:upscaler": "found", "setting:upscaler_mode": "missing"}
    assert [r["setting"] for r in q.data["map"]] == ["upscaler"]
    assert map_settings(q, {"upscaler_mode": "quality"}).uncontrolled == ["upscaler_mode"]
    assert notes and notes[0].startswith("upscaler_mode left to the layer")
    q, status, _ = _with_capability_evidence(p, None)
    assert q is p and status["setting:upscaler"] == "not checked"
    assert "VICTORY_DLSS_MODE" in _all_needles([p])


def test_a_rule_counts_only_when_the_exe_has_its_switch():
    from gtavi_bench.layers import Profile, _with_capability_evidence, _all_needles, map_settings, load_profiles
    p = Profile("t", "1", "partial", "t", {
        "capabilities": {"settings": ["upscaler", "upscaler_mode", "window_mode"]},
        "upscaling": {"vendors": [], "upscalers": {"dlss": ["quality"], "fsr": [], "xess": []}},
        "map": [{"setting": "upscaler", "when": {"upscaler": "dlss"}, "channel": "env", "key": "VICTORY_DLSS", "value": "1", "requires": "VICTORY_DLSS_MODE"},
                {"setting": "upscaler", "when": {"upscaler": "title"}, "channel": "none", "value": ""},
                {"setting": "upscaler_mode", "when": {"upscaler": "dlss"}, "channel": "env", "key": "VICTORY_DLSS_MODE", "values": {"quality": "quality"}, "requires": "VICTORY_DLSS_MODE"},
                {"setting": "upscaler_mode", "when": {"upscaler": "title"}, "channel": "none", "value": ""},
                {"setting": "window_mode", "channel": "env", "key": "VICTORY_FULLSCREEN", "values": {"windowed": "0"}, "requires": "VICTORY_FULLSCREEN"}]}, Path("t.toml"))
    dlss = {"upscaler": "dlss", "upscaler_mode": "quality", "window_mode": "windowed"}
    # a build with DLSS: every rule counts
    q, status, notes = _with_capability_evidence(p, {"VICTORY_DLSS_MODE", "VICTORY_FULLSCREEN"})
    assert q is p and status == {"requires:VICTORY_DLSS_MODE": "found", "requires:VICTORY_FULLSCREEN": "found"} and not notes
    assert map_settings(q, dlss).channels["env"] == {"VICTORY_DLSS": "1", "VICTORY_DLSS_MODE": "quality", "VICTORY_FULLSCREEN": "0"}
    # a build without: DLSS is refused (not faked), the game's own upscaling stays, a setting with no rule left is uncontrolled
    q, status, notes = _with_capability_evidence(p, set())
    assert status["requires:VICTORY_DLSS_MODE"] == "missing"
    assert q.supports_setting("upscaler") and q.supports_setting("upscaler_mode") and not q.supports_setting("window_mode")
    m = map_settings(q, dlss)
    assert "upscaler=dlss: no mapping rule matched" in m.unsupported and m.uncontrolled == ["window_mode"]
    assert not map_settings(q, {"upscaler": "title", "upscaler_mode": "quality"}).unsupported
    assert q.data["upscaling"]["upscalers"]["dlss"] == [] and p.data["upscaling"]["upscalers"]["dlss"] == ["quality"]
    assert notes == ["upscaler, upscaler_mode: the values that need VICTORY_DLSS_MODE are not offered (the executable does not contain it)",
                     "window_mode: the values that need VICTORY_FULLSCREEN are not offered (the executable does not contain it)",
                     "window_mode left to the layer (SETTINGS_UNCONTROLLED): no switch for it in the executable",
                     "upscaling: dlss not offered by this build (no switch for it in the executable)"]
    # source only: unchanged, not checked
    q, status, _ = _with_capability_evidence(p, None)
    assert q is p and status["requires:VICTORY_FULLSCREEN"] == "not checked"
    assert {"VICTORY_DLSS_MODE", "VICTORY_FULLSCREEN"} <= _all_needles([p])
    # the env lineage: the root project (no DLSS, no BVH builder) against an IVlime-like build
    base = load_profiles()["victory-base"]
    root, _, _ = _with_capability_evidence(base, {"VICTORY_DATA_DIR"})
    assert "upscaler=dlss: no mapping rule matched" in map_settings(root, dlss | {"console_profile": "series-x", "framegen": "off", "ray_tracing": "off"}).unsupported
    assert "ray_tracing=software: no mapping rule matched" in map_settings(root, {"ray_tracing": "software"}).unsupported
    ivlime, _, _ = _with_capability_evidence(base, {"VICTORY_DLSS", "VICTORY_DLSS_MODE", "VICTORY_FRAMEGEN", "VICTORY_BVH_BUILDER"})
    m = map_settings(ivlime, dlss | {"console_profile": "series-x", "framegen": "off", "ray_tracing": "off"})
    assert not m.unsupported, m.unsupported
    assert m.channels["env"] == {"VICTORY_DLSS": "1", "VICTORY_DLSS_MODE": "quality", "VICTORY_FRAMEGEN": "0"}


def test_no_distinguishing_clue_picks_the_generic_profile_not_a_fork_by_priority():
    """A bare victory.exe: revictory and victory-xmem have detect priority 4, but nothing in the
    folder or the executable is theirs, so the generic, best-supported victory-env wins."""
    with tempfile.TemporaryDirectory() as t:
        exe = Path(t) / "x" / "victory.exe"
        exe.parent.mkdir(parents=True)
        exe.write_bytes(b"MZ\0\0\0tail")
        d = detect(exe, use_cache=False)
        assert d.profile.id == "victory-env"
        assert d.profile.status == "partial"
        # with a clue of its own (a ReVIctory source tree also has fsr_4k.rs and resolution.rs) the fork wins
        rt = Path(t) / "rev"
        for f in ("apps/victory/src/launcher/window.rs", "apps/victory/src/launcher.rs", "apps/victory/src/rpf_scan.rs",
                  "apps/victory/src/fsr_4k.rs", "crates/victory-loader/src/resolution.rs"):
            (rt / f).parent.mkdir(parents=True, exist_ok=True)
            (rt / f).write_text("//", encoding="utf-8")
        (rt / "Cargo.toml").write_text("[workspace]", encoding="utf-8")
        assert detect(rt, use_cache=False).profile.id == "revictory"


def test_a_layer_without_a_frame_log_is_supported_where_bench_can_capture_presents():
    """victory-menu: the reference's front-end without a per-frame log. Green where the tool may read
    present events (it measures every frame itself); amber, with the reason, where it may not."""
    from gtavi_bench.layers import NO_PRESENT_CAPTURE
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        menu = det(exe(t / "menu/victory.exe", "VICTORY_KEYS_FILE", "VICTORY_MENU_FILE", "VICTORY_HOME", "victory-settings.txt", "Log: "))
        assert (menu.profile.id, menu.profile.status) == ("victory-menu", "supported")
        s = support(menu, vendors=NVIDIA, platform="windows", present_capture=True)
        assert (s["level"], s["reasons"]) == ("ok", [])
        s = support(menu, vendors=NVIDIA, platform="windows", present_capture=False)
        assert (s["level"], s["reasons"]) == ("partial", [NO_PRESENT_CAPTURE])
        # a layer with its own per-frame log needs no capture
        ref = det(exe(t / "ref/victory.exe", "VICTORY_KEYS_FILE", "VICTORY_MENU_FILE", "VICTORY_HOME", "victory-settings.txt",
                      "Log: ", "VICTORY_BENCH_CSV", "VICTORY_LIVE_FILE", "VICTORY_DATA_DIR"))
        assert support(ref, vendors=NVIDIA, platform="windows", present_capture=False)["level"] == "ok"
