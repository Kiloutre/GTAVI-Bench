# SPDX-License-Identifier: GPL-3.0-or-later
"""Shader-cache state classifier on fake cache folders; compile counting from stats lines."""
import tempfile
from pathlib import Path

from gtavi_bench.layers import get_profile
from gtavi_bench.shadercache import banner, classify, compiles_in, settings_key, write_stamp

SPEC = dict(get_profile("victory").data["shader_cache"])
SETTINGS = {"console_profile": "series-x", "output_resolution": "2560x1440"}
MIB = 1 << 20


def put(root: Path, rel: str, size: int) -> None:
    p = root / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_bytes(b"\0" * size)


def test_missing_empty_and_small_caches_are_cold():
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        assert classify(d / "nope", SPEC)["state"] == "cold"
        (d / "empty").mkdir()
        assert classify(d / "empty", SPEC)["state"] == "cold"
        put(d / "small", "pipelines/host-pipelines.bin", 100)
        assert classify(d / "small", SPEC)["state"] == "cold"
    assert classify(None, SPEC)["state"] == "unknown"           # no cache folder configured: unknown, never warm


def test_victory_layout_warm_and_stale():
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        put(d / "warm", "shaders/00/a.bin", 2 * MIB)
        put(d / "warm", "pipelines/known-pipelines.bin", MIB)
        put(d / "warm", "pipelines/adapters/gpu0/host-pipelines.bin", 3 * MIB)
        s = classify(d / "warm", SPEC, label="<cache>/indoor")
        assert s["state"] == "warm" and s["evidence"]["path"] == "<cache>/indoor"
        assert s["evidence"]["files"] == 3 and s["evidence"]["bytes"] == 6 * MIB
        assert s["evidence"]["layer_files"]["compiled_pipeline_files"] == 1
        assert s["evidence"]["build_match"] == "unknown" and any("not checked" in n for n in s["evidence"]["notes"])
        put(d / "book-only", "shaders/00/a.bin", 2 * MIB)
        put(d / "book-only", "pipelines/known-pipelines.bin", MIB)
        assert classify(d / "book-only", SPEC)["state"] == "stale"    # the layer's own "made for another version" sign


def test_larp_layout_counts_its_blob_files():
    spec = dict(get_profile("larp").data["shader_cache"])
    assert spec["compiled_dir"] == "blobs*" and spec["book"] == "created-pipelines.bin"
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        put(d / "list-only", "pipelines/created-pipelines.bin", 2 * MIB)
        put(d / "list-only", "pipelines/host-pipelines.bin", MIB)      # not larp's: never counted
        s = classify(d / "list-only", spec)
        # a first start cut short, not another version's cache (1.0.19 review)
        assert s["state"] == "cold" and s["evidence"]["layer_files"]["compiled_pipeline_files"] == 0
        assert any("no compiled pipelines yet" in n for n in s["evidence"]["notes"]), s
        put(d / "warm", "pipelines/created-pipelines.bin", 2 * MIB)
        put(d / "warm", "pipelines/blobs/ab/cdef0123", 9000)
        put(d / "warm", "pipelines/blobs/01/23456789", 7000)
        s = classify(d / "warm", spec)
        assert s["state"] == "warm" and s["evidence"]["layer_files"]["compiled_pipeline_files"] == 2, s
        # larp after 2026-12-06: pipelines/blobs-windows-v1-<adapter>-<driver>-<mode>/<2 hex>/<rest> (both layouts counted)
        nd = "pipelines/blobs-windows-v1-af13-0000026a00000000-plain"
        put(d / "new", "pipelines/created-pipelines.bin", 2 * MIB)
        put(d / "new", nd + "/ab/cdef0123", 9000)
        put(d / "new", nd + "/01/23456789", 7000)
        put(d / "new", "pipelines/blobs/02/3456789a", 7000)
        s = classify(d / "new", spec)
        assert s["state"] == "warm" and s["evidence"]["layer_files"]["compiled_pipeline_files"] == 3, s


def test_harness_stamp_checks_build_and_settings():
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        c = d / "c"
        put(c, "shaders/00/a.bin", 2 * MIB)
        put(c, "pipelines/host-pipelines.bin", 2 * MIB)
        exe = d / "victory.exe"
        exe.write_bytes(b"build one")
        import hashlib
        h1 = hashlib.sha256(b"build one").hexdigest()
        write_stamp(c, h1, SETTINGS, "victory", "2026-12-03T00:00:00Z")
        s = classify(c, SPEC, exe, SETTINGS)
        assert s["state"] == "warm" and s["evidence"]["build_match"] == "match" and s["evidence"]["settings_match"] == "match"
        exe.write_bytes(b"build two")
        s = classify(c, SPEC, exe, SETTINGS)
        assert s["state"] == "stale" and s["evidence"]["build_match"] == "mismatch"
        exe.write_bytes(b"build one")
        s = classify(c, SPEC, exe, {**SETTINGS, "output_resolution": "3840x2160"})
        assert s["state"] == "stale" and s["evidence"]["settings_match"] == "mismatch"
        assert settings_key(SETTINGS) == settings_key(dict(reversed(list(SETTINGS.items()))))


def test_undescribed_cache_is_unknown():
    with tempfile.TemporaryDirectory() as d:
        put(Path(d), "whatever.bin", 4 * MIB)
        s = classify(Path(d), {})
        assert s["state"] == "unknown" and s["evidence"]["bytes"] == 4 * MIB


def test_banner_and_compile_counting():
    warm = {"state": "warm", "evidence": {"notes": []}}
    cold = {"state": "cold", "evidence": {"notes": ["the cache folder does not exist yet"]}}
    assert banner({"indoor": warm}) is None
    text = banner({"indoor": warm, "outdoor": cold})
    assert text.startswith("WARNING: shaders may not be preloaded") and "outdoor: COLD" in text and "indoor" not in text
    lines = [{"t": 10.0, "making": 0}, {"t": 15.0, "making": 3}, {"t": 20.0, "making": 0}, {"t": 25.0, "making": None}]
    assert compiles_in(lines, 10, 21) == {"status": "measured", "lines": 3, "lines_with_compiles": 1, "max_being_made": 3}
    assert compiles_in(lines, 22, 30)["status"] == "not_measured"
