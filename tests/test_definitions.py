# SPDX-License-Identifier: GPL-3.0-or-later
"""Presets, camera paths, scenarios and layer profiles load; the reference profile maps presets correctly."""
import os
from pathlib import Path

import pytest

from gtavi_bench.adapter import ProfileAdapter, get
from gtavi_bench.definitions import (MAX_FIXED_LENGTH_S, ROOT, check_shots, load_path, load_preset, load_scenario, path_shots,
                                     plan, validate_against)

FIX = Path(__file__).resolve().parent / "fixtures" / "definitions"
from gtavi_bench.layers import CAPABILITY_KEYS, get_profile, load_profiles, map_settings
from gtavi_bench.settings import parse_overrides, resolve

# The settings-menu file of the earlier automation's check runs ("B1 F1"), verbatim.
B1_F1 = {"VICTORY_MENU_RES": "1440", "VICTORY_MENU_FG_TYPE": "auto", "VICTORY_MENU_S_RES": "720",
         "VICTORY_MENU_DLSS": "quality", "VICTORY_MENU_FRAMEGEN": "0", "VICTORY_MENU_CONSOLE": "series-x"}


def all_ids(folder, suffix):
    return sorted(p.stem for p in (ROOT / folder).glob(f"*{suffix}"))


def victory_map(preset_id, **overrides):
    return map_settings(get_profile("victory"), resolve(load_preset(preset_id), overrides).settings)


def test_everything_loads():
    for i in all_ids("presets", ".toml"):
        load_preset(i)
    for i in all_ids("paths", ".json"):
        load_path(i)
    for i in all_ids("scenarios", ".toml"):
        s = load_scenario(i)
        load_path(s.data["path"])
        load_preset(s.data["preset"])
    assert all_ids("scenarios", ".toml") == ["standard"] and all_ids("paths", ".json") == ["standard"]   # one scenario
    profiles = load_profiles()
    assert set(profiles) == {"victory", "victory-menu", "victory-env", "victory-base", "darner", "sixmoon", "longroad",
                             "blackbebe", "leonida", "jaxe", "generic", "unknown", "vesper", "leila", "victory-bogdy",
                             "nova", "openscarlett", "fitgirl", "hitman-v7", "revictory", "victory-xmem",
                             "victory-fsr4k", "victory-xess", "victory-intel", "victory-locked", "minivi", "jaxe-amd", "razda4a-xen",
                             "percyscarlett", "midrange-lab", "arc-b580-notes", "larp", "minivi-v2", "minixs"}
    assert "_template" not in profiles and "template" not in profiles


def test_default_preset_is_the_check_setting():
    p = load_preset("series-x-default")
    assert p.data["check_settings"] is True
    m = victory_map("series-x-default")
    menu = m.channels["menu"]
    assert {k: menu[k] for k in B1_F1} == B1_F1
    assert menu["VICTORY_MENU_FPS"] == "1000"
    assert m.channels["set"] == {"VICTORY_FULLSCREEN": "0"}
    assert m.unsupported == []
    for i in all_ids("scenarios", ".toml"):
        assert load_scenario(i).data["preset"] == "series-x-default"


def test_every_preset_maps_on_the_reference_layer():
    for i in all_ids("presets", ".toml"):
        m = victory_map(i)
        assert m.unsupported == [], (i, m.unsupported)
        assert set(m.applied) == set(resolve(load_preset(i)).settings), i
    assert victory_map("series-x-4k-dlaa").channels["menu"]["VICTORY_MENU_RES"] == "4k"
    assert victory_map("series-x-fg2x").channels["menu"]["VICTORY_MENU_FRAMEGEN"] == "2"


def test_unsupported_settings_are_reported_not_dropped():
    m = victory_map("series-x-default", frame_cap_fps=45)
    assert any(u.startswith("frame_cap_fps=45") for u in m.unsupported)
    m = victory_map("series-s", output_resolution="2560x1440")
    assert m.unsupported, "Series S at 1440p violates the profile's constraint"
    settings = resolve(load_preset("series-x-default")).settings
    m = map_settings(get_profile("unknown"), settings)
    assert m.unsupported == [] and set(m.uncontrolled) == set(settings)      # degraded, not blocked


def test_capability_matrices_are_complete():
    for p in {p.id: p for p in load_profiles().values()}.values():
        mat = p.capability_matrix()
        assert set(CAPABILITY_KEYS) <= set(mat) and "launch" in mat and "settings" in mat
    v, u = get_profile("victory").capability_matrix(), get_profile("unknown").capability_matrix()
    assert v["camera_pin"] and v["key_file_input"] and v["launch"] is True and not v["camera_path_player"]
    assert not u["camera_pin"] and u["launch"] is False


def test_standard_is_many_unique_shots():
    p = load_path("standard").data
    assert p["fixed_length_s"] <= MAX_FIXED_LENGTH_S == 300
    shots = path_shots(p)
    # 0.6.0 (owner 2026-12-04): redundant shots cut, a busy road with traffic in, 10 shots (owner "we do 10 shots now"), 253 s
    assert len(shots) == 10 and len({s["id"] for s in shots}) == len(shots)   # owner: no redundant shots
    assert all(s["status"] == "scouted" for s in shots)
    assert all(s["category"] == (f"{s['area']}-{s['camera']}" if s["category"] != "streaming" else "streaming") for s in shots)
    assert {s["category"] for s in shots} == {"indoor-moving", "outdoor-static", "streaming"}   # the only outdoor-moving shot (the junction drift) was removed
    assert 3 <= sum(s["camera"] == "moving" for s in shots) <= 6
    assert [s["id"] for s in shots if s.get("dynamic_content") == "traffic"] == [
        "busy-road-overhead", "busy-road-streaming", "flyover-m1-m10", "city-road-streaming",
        "city-centre-intersection", "city-night-aerial"]
    assert [s["id"] for s in shots if s["area"] == "indoor"] == ["kitchen-dolly"]
    assert all(s["description"].startswith("Tests ") for s in shots)   # what each shot tests, first
    # lighting (owner 2026-12-04; path 3.0.0: busy road and swamp by day): midday (run clock), the night block, midday again for the swamp
    rank = {None: 0, "12:00": 0, "23:00": 2}
    order = [rank[s.get("time_of_day")] for s in shots]
    assert order == [0, 0, 0, 0, 2, 2, 2, 2, 0, 0]
    assert p["version"] == "3.0.0"
    assert [s["id"] for s in shots] == ["kitchen-dolly", "house-yard-wide", "busy-road-overhead", "busy-road-streaming",
        "flyover-m1-m10", "city-road-streaming", "city-centre-intersection", "city-night-aerial", "swamp-aerial", "swamp-village-wide"]
    assert [s["id"] for s in shots if s.get("hero")] == ["city-night-aerial"]
    assert next(s for s in shots if s["id"] == "swamp-village-wide")["fov_deg"] == 67
    t = plan(p)
    assert t[-1]["end"] == p["fixed_length_s"] == 253.0
    assert all(x["end"] - x["start"] >= 8.0 for x in t if x["measured"])
    streaming = {s["id"] for s in shots if s["category"] == "streaming"}
    assert len({x["end"] - x["start"] for x in t if x["measured"] and x["shot"] not in streaming}) == 1   # one steady length
    assert [x["role"] for x in t].count("transition") == 1
    cut = next(x for x in t if x["role"] == "transition")
    assert cut["end"] - cut["start"] == 8.0   # the indoor-to-outdoor cut, kitchen to the yard
    settles = [x["end"] - x["start"] for x in t if x["role"] == "settle"]
    assert min(settles) == 2.0 and max(settles) <= 20.0   # longer where the clock changes or the camera jumps far
    assert min(x["end"] - x["start"] for x in t if x["measured"]) >= 10.0
    assert all(x["shot"] for x in t if x["role"] != "transition")
    areas = [s["area"] for s in shots]
    assert areas[0] == "indoor" and sum(a != b for a, b in zip(areas, areas[1:])) == 1   # one cut only
    assert all(v.get("derive") for k, v in p["poses"].items() if k != "kitchen")      # bytes only for the kitchen
    assert load_scenario("standard").data["path"] == "standard"


def test_shot_rules():
    p = load_path("standard").data
    assert check_shots(p) == []
    longer = dict(p, segments=[dict(p["segments"][0], duration_s=15.0), *p["segments"][1:]])
    assert any("adds up" in x for x in check_shots(longer))
    over = dict(p, fixed_length_s=360.0)
    assert any("over 300" in x for x in check_shots(over)) and validate_against(over, "camera-path.schema.json")
    two = dict(p, segments=[*p["segments"], dict(p["segments"][1], id="indoor-static-2")], fixed_length_s=280.0)
    assert any("exactly one measure" in x for x in check_shots(two))
    measured_transition = dict(p, segments=[dict(s, measured=True) if s["role"] == "transition" else s for s in p["segments"]])
    assert any("transition" in x for x in check_shots(measured_transition))


def test_legacy_plan_timeline():
    t = plan(load_path("indoor-kitchen", FIX).data)
    assert [(s["id"], s["start"], s["end"], s["measured"]) for s in t] == [
        ("settle", 0.0, 10.0, False), ("warmup", 10.0, 30.0, False),
        ("kitchen-hold-a", 30.0, 75.0, True), ("kitchen-hold-b", 75.0, 120.0, True)]


def test_path_schema_rejects_bad_paths():
    d = load_path("indoor-kitchen", FIX).data
    bad = dict(d, segments=[{"id": "x", "kind": "move", "measured": True, "duration_s": 5}])
    assert validate_against(bad, "camera-path.schema.json")
    assert validate_against(dict(d, status="maybe"), "camera-path.schema.json")


def test_launch_plan_is_isolated():
    ad = get("victory")
    assert isinstance(ad, ProfileAdapter)
    settings = resolve(load_preset("series-x-default")).settings
    lp = ad.launch_plan(settings, Path("L/victory.exe"), Path("G/game.exe"), Path("R"), Path("C"), Path("R/data"))
    assert lp.supported and lp.argv[1] == "play" and lp.argv[2].endswith("game.exe")
    # the port's home inside a private LOCALAPPDATA (forks that ignore VICTORY_HOME land there too)
    home, lad = (lp.env[k].replace("\\", "/") for k in ("VICTORY_HOME", "LOCALAPPDATA"))
    assert lad.endswith("home/localappdata") and home == lad + "/victory"
    assert "VICTORY_CACHE_DIR" in lp.env and "VICTORY_DATA_DIR" in lp.env
    assert "VICTORY_ADVISOR_FIRST=0" in lp.argv
    assert "VICTORY_BENCH_CSV=R/frames.csv" in [a.replace("\\", "/") for a in lp.argv]
    assert "VICTORY_FULLSCREEN=0" in lp.argv
    assert lp.settings_file["entries"]["VICTORY_MENU_RES"] == "1440"
    assert not get("unknown").launch_plan(settings, Path("x.exe"), Path("g.exe"), Path("R"), Path("C"), None).supported


def test_overrides_resolve_and_mark_custom():
    p = load_preset("series-x-default")
    r = resolve(p, parse_overrides(["framegen=2x", "output_resolution=3840x2160", "frame_cap_fps=60"]))
    assert r.custom and r.settings["framegen"] == "2x" and r.settings["frame_cap_fps"] == 60
    assert {o["key"]: (o["preset_value"], o["value"]) for o in r.overrides} == {
        "framegen": ("off", "2x"), "output_resolution": ("2560x1440", "3840x2160"), "frame_cap_fps": (0, 60)}
    assert not resolve(p, parse_overrides(["framegen=off"])).custom   # same as the preset: not a change
    for bad in (["nope=1"], ["framegen=9x"], ["frame_cap_fps=fast"], ["no-equals"]):
        try:
            resolve(p, parse_overrides(bad))
        except ValueError:
            continue
        raise AssertionError(f"{bad} was accepted")


def test_profiles_are_data_with_sources():
    import json
    for p in {p.id: p for p in load_profiles().values()}.values():
        text = json.dumps(p.data)
        assert "{P}" not in text and "{p}" not in text, p.id            # every prefix substituted
        if p.status not in ("fallback", "generic"):
            ev = p.data.get("evidence", [])
            assert ev and all(len(e["commit"]) == 40 and "/" in e["repo"] for e in ev), p.id
        assert not any(k in p.data for k in ("code", "script")), p.id


def test_family_profiles_map_the_default_preset():
    s = resolve(load_preset("series-x-default")).settings
    d = map_settings(get_profile("darner"), s)
    assert d.unsupported == [] and d.channels["cli"] == {"--res": "1440", "--dlss": "quality", "--fps": "1000", "--fg-type": "auto"}
    assert d.channels["set"] == {"DARNER_FULLSCREEN": "0"}
    lp = get("darner").launch_plan(s, Path("L/darner.exe"), Path("G/g.exe"), Path("R"), Path("C"), None, Path("H"))
    assert lp.argv[0].endswith("darner.exe") and lp.argv[1] == "play" and lp.argv[2].endswith("g.exe")
    assert "DARNER_BENCH_CSV=" in " ".join(lp.argv) and lp.env["DARNER_HOME"] == "H"
    lr = map_settings(get_profile("leonida"), s)
    assert lr.unsupported == [] and lr.uncontrolled == ["framegen_type"]
    assert lr.channels["env"] == {"LEONIDA_OUTPUT": "2560x1440", "LEONIDA_DLSS_QUALITY": "quality", "LEONIDA_FPS_CAP": "0"}
    assert lr.channels["cli"] == {"--console": "series-x"}
    e = map_settings(get_profile("victory-env"), s)
    # the profile as written (no executable read): every fork's switch is set; with an executable,
    # the rules whose `requires` string it lacks are left out (test_detect)
    assert e.unsupported == [] and e.channels["env"] == {
        "VICTORY_OUTPUT": "2560x1440", "VICTORY_DLSS": "1", "VICTORY_DLSS_MODE": "quality",
        "VICTORY_FRAMEGEN": "0", "VICTORY_FSR_FRAMEGEN": "0", "VICTORY_FULLSCREEN": "0"}
    assert set(e.uncontrolled) == {"framegen_type", "frame_cap_fps"}
    up = resolve(load_preset("series-x-default"), {"upscaler_mode": "ultraperformance"}).settings
    assert map_settings(get_profile("longroad"), up).unsupported and not map_settings(get_profile("darner"), up).unsupported
    hw = resolve(load_preset("series-x-default"), {"ray_tracing": "hardware"}).settings
    assert map_settings(get_profile("victory"), hw).channels["set"]["VICTORY_HW_RT"] == "1"
    assert map_settings(get_profile("victory-env"), hw).unsupported


def test_fsr_layers_map_portwatch_on_amd_and_uncontrolled_rules_flag_the_value():
    amd = resolve(load_preset("portwatch"), {"upscaler": "fsr", "upscaler_mode": "quality"}).settings
    j = map_settings(get_profile("jaxe-amd"), amd)
    assert j.unsupported == [], j.unsupported
    want = {"JAXE_FSR_4K": "quality", "JAXE_FSR_PC": "1", "JAXE_FIDELITYFX_FRAMEGEN": "0", "JAXE_WINDOW_MODE": "windowed"}
    assert {k: j.channels["env"][k] for k in want} == want
    assert j.channels["cli"] == {"--console": "series-x"} and "frame_cap_fps" in j.uncontrolled
    assert "JAXE_DLSS_QUALITY" not in j.channels["env"]
    nv = resolve(load_preset("portwatch")).settings
    assert any("no DLSS" in u for u in map_settings(get_profile("jaxe-amd"), nv).unsupported)
    # an "uncontrolled" rule leaves the value to the layer and flags it, never a channel of that name
    r = map_settings(get_profile("revictory"), nv)
    assert "upscaler" in r.uncontrolled and "uncontrolled" not in r.channels
    assert map_settings(get_profile("revictory"), amd).channels["env"]["VICTORY_FSR_4K"] == "quality"
    rt = get_profile("victory-fsr4k").data["launch"]["runtime"]["search"]
    assert "{layer}/ffx" in rt and "{layer}/ffx" in get_profile("revictory").data["launch"]["runtime"]["search"]



def test_larp_maps_every_preset_and_flags_what_it_cannot_set():
    p = get_profile("larp")
    for i in all_ids("presets", ".toml"):
        s = resolve(load_preset(i)).settings
        m = map_settings(p, s)
        if s["upscaler"] == "dlss":
            assert m.unsupported == [], (i, m.unsupported)
            # no ray-tracing switch; 'no cap' is LARP_FRAME_RATE=1000, the highest larp takes (1.0.19 review)
            assert set(m.uncontrolled) == {"ray_tracing"}, (i, m.uncontrolled)
            want = "1000" if s["frame_cap_fps"] == 0 else str(s["frame_cap_fps"])
            assert m.channels["env"]["LARP_FRAME_RATE"] == want and m.channels["env"]["LARP_UPSCALER"] == "dlss", i
        else:
            assert m.unsupported, i                     # XeSS: not offered, refused by name
    pw = map_settings(p, resolve(load_preset("portwatch")).settings)
    assert pw.channels["cli"] == {"--console": "series-x"}
    assert {k: pw.channels["env"][k] for k in ("LARP_RESOLUTION", "LARP_UPSCALER_SCALE", "LARP_FRAME_GENERATION")} == {
        "LARP_RESOLUTION": "3840x2160", "LARP_UPSCALER_SCALE": "0.6667", "LARP_FRAME_GENERATION": "off"}
    amd = map_settings(p, resolve(load_preset("portwatch"), {"upscaler": "fsr", "upscaler_mode": "quality"}).settings)
    assert amd.unsupported == [] and amd.channels["env"]["LARP_UPSCALER"] == "fsr"
    capped = map_settings(p, resolve(load_preset("portwatch"), {"frame_cap_fps": 30}).settings)
    assert capped.channels["env"]["LARP_FRAME_RATE"] == "30" and "frame_cap_fps" not in capped.uncontrolled
    assert map_settings(p, resolve(load_preset("portwatch"), {"frame_cap_fps": 120}).settings).unsupported   # above its release's 60
    fg = resolve(load_preset("series-x-fg2x"), {"upscaler": "title"}).settings
    assert any("needs DLSS or FSR" in u for u in map_settings(p, fg).unsupported)
    lp = get("larp").launch_plan(resolve(load_preset("portwatch")).settings, "L/larp.exe", "G/game.exe", "R", "C", "S", "H")
    # the title's own arguments after the mapped switches, as its release launcher passes them (1.0.19)
    assert lp.argv == ["L/larp.exe", "run", "G/game.exe", "--execute", "--console", "series-x", "--", "-skipToIIS"]
    over = get("larp").launch_plan({}, "L/larp.exe", "G/game.exe", "R", "C", "S", "H", argv_override=["{layer_exe}", "go"])
    assert over.argv == ["L/larp.exe", "go"]   # an argv override gets no tail
    if os.name == "nt":   # {layer} with backslashes only (larp joins it into a LoadLibraryExW path)
        sub = get("larp").launch_plan({}, "C:\\Users\\Alex\\larp/bin/larp.exe", "G/game.exe", "R", "C", "S", "H")
        assert sub.env["LARP_FSR_PATH"] == "C:\\Users\\Alex\\larp\\bin\\fsr"
    # 1.0.19: the shader heap larp's authors advise, read from the driver before Run (never set)
    assert p.data["launch"]["nv_shader_heap_min_mb"] == 1024
    assert lp.env["LARP_FSR_PATH"] == "L\\fsr" and lp.env["LARP_CACHE_DIR"] == "C" and lp.env["LARP_DATA_DIR"] == "S"
    # only the program-files folder is exempt from the plan's "user's own layer data" check: never a data folder
    assert p.data["launch"]["read_only_env"] == ["LARP_FSR_PATH"]
    assert p.data["launch"]["env"]["LARP_FSR_PATH"].startswith("{layer}")


def test_minivi_v2_maps_ray_tracing_and_multi_vendor():
    p = get_profile("minivi-v2")
    pw = map_settings(p, resolve(load_preset("portwatch")).settings)
    assert pw.unsupported == [] and pw.uncontrolled == []
    assert pw.channels["env"]["LARP_HW_RT"] == "0"
    rt = map_settings(p, resolve(load_preset("portwatch"), {"ray_tracing": "hardware"}).settings)
    assert rt.unsupported == [] and rt.channels["env"]["LARP_HW_RT"] == "1"
    sw = map_settings(p, resolve(load_preset("portwatch"), {"ray_tracing": "software"}).settings)
    assert any("hardware DXR only" in u for u in sw.unsupported)
    assert set(p.data["upscaling"]["vendors"]) == {"nvidia", "amd", "intel"}


def test_minixs_maps_ray_tracing_borderless_and_multi_vendor():
    p = get_profile("minixs")
    pw = map_settings(p, resolve(load_preset("portwatch")).settings)
    assert pw.unsupported == [] and pw.uncontrolled == []
    assert pw.channels["env"]["LARP_HW_RT"] == "0"
    rt = map_settings(p, resolve(load_preset("portwatch"), {"ray_tracing": "hardware", "window_mode": "borderless"}).settings)
    assert rt.unsupported == [] and rt.uncontrolled == []
    assert rt.channels["env"]["LARP_HW_RT"] == "1"
    assert rt.channels["env"]["LARP_DISPLAY_MODE"] == "borderless-windowed"
    sw = map_settings(p, resolve(load_preset("portwatch"), {"ray_tracing": "software"}).settings)
    assert any("hardware DXR only" in u for u in sw.unsupported)
    assert set(p.data["upscaling"]["vendors"]) == {"nvidia", "amd", "intel"}

@pytest.mark.parametrize("name", ["benchmark-save-v1.0", "first"])
def test_bundled_save_matches_its_hash_list(name):
    """The benchmark saves shipped with the tool (saves/<name>) are byte-identical to saves/<name>.sha256."""
    import hashlib
    from gtavi_bench.appdirs import bundled_saves
    root = bundled_saves()
    listed = {}
    for line in (root / f"{name}.sha256").read_text(encoding="utf-8").splitlines():
        h, rel = line.split(" ", 1)
        listed[rel.lstrip("*")] = h
    found = {p.relative_to(root / name).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
             for p in (root / name).rglob("*") if p.is_file()}
    assert found == listed
    assert "7952987A/storage/settings/settings.xml" in found


def _joaat(b: bytes, seed: int = 0, skip: tuple[int, int] | None = None) -> int:
    h = seed
    for i, v in enumerate(b):
        if skip and skip[0] <= i < skip[1]:
            v = 0
        h = (h + (v - 256 if v > 127 else v)) & 0xFFFFFFFF
        h = (h + (h << 10)) & 0xFFFFFFFF
        h ^= h >> 6
    h = (h + (h << 3)) & 0xFFFFFFFF
    h ^= h >> 11
    return (h + (h << 15)) & 0xFFFFFFFF


def test_renamed_save_title_and_checksums():
    """benchmark-save-v1.0 is the original with only the title ("GTAVI-Bench save v1.0") and the fields
    derived from it changed: the ASAV header checksum, the 32-byte trailer and the menu header's two
    checksums. The joaat checksums are recomputed here; the trailer needs the game's tables (it was
    regenerated and authenticated with the project's save codec)."""
    import struct
    from gtavi_bench.appdirs import bundled_saves
    slot = "7952987A/saves/0009000000000001/00000000-0000-0000-0000-00007952987a/SARC0015~f3ad35e1a05a7da0/v9"
    root = bundled_saves()
    old0, old1 = ((root / "first" / slot / f).read_bytes() for f in "01")
    new0, new1 = ((root / "benchmark-save-v1.0" / slot / f).read_bytes() for f in "01")
    title = lambda b, at: b[at:at + 0x100].decode("utf-16le").split("\0")[0]
    assert title(old0, 0x28) == title(old1, 0x24) == "(Auto) Partie de pêche"
    assert title(new0, 0x28) == title(new1, 0x24) == "GTAVI-Bench save v1.0"
    end = struct.unpack_from("<Q", new0, 0x168)[0]
    changed0 = [i for i in range(len(old0)) if old0[i] != new0[i]]
    assert len(old0) == len(new0) and all(0x28 <= i < 0x128 or 0x160 <= i < 0x164 or end - 32 <= i < end for i in changed0)
    changed1 = [i for i in range(len(old1)) if old1[i] != new1[i]]
    assert len(old1) == len(new1) and all(0x24 <= i < 0x124 or 8 <= i < 16 for i in changed1)
    for b in (old0, new0):  # the ASAV header checksum: signed-byte joaat over 0x170 bytes, field zeroed
        assert _joaat(b[:0x170], 0x4BF672ED, (0x160, 0x164)) == struct.unpack_from("<I", b, 0x160)[0]
    for d, m in ((old0, old1), (new0, new1)):  # the menu header: data checksum, then the chained menu checksum
        assert _joaat(d) == struct.unpack_from("<I", m, 8)[0]
        h = 0
        for at, n in ((0x10, 8), (0x24, 0x100), (0x18, 4), (0x1C, 4), (0x20, 4), (8, 4)):
            h = _joaat(m[at:at + n], h)
        assert h == struct.unpack_from("<I", m, 0xC)[0]
