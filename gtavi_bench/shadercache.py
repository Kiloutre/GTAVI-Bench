# SPDX-License-Identifier: GPL-3.0-or-later
"""Is the layer's shader/pipeline cache warm for this layer build and these settings?

States (never guessed upward: no evidence means "unknown", not "warm"):

- ``warm``: the cache holds the layer's compiled pipelines, and nothing says they were made by
  another build or for other settings;
- ``cold``: no cache folder, an empty one, or less than the profile's minimum size;
- ``stale``: a cache exists but was made by another layer build (the harness's own stamp names a
  different executable hash, or the layer's own markers say so), or for other settings;
- ``unknown``: the profile does not describe its cache, or no cache folder is configured.

Two kinds of evidence, both read-only:
1. the profile's [shader_cache] description of the layer's own files (for the VIctory family: a
   `pipelines/` folder with the title's pipeline book `known-pipelines.bin` and the host's compiled
   `host-pipelines.bin*` files; a book with no compiled pipelines is what the layer itself treats
   as "made for an earlier version");
2. the harness's stamp `.gtavi-bench-cache.json` in the cache folder, written after each run with
   the layer executable's SHA-256 and the settings it ran with.

During a run, compiles are counted from the layer's log where the profile names a source (the
VIctory family's 5 s line reports how many pipelines are being made at that moment).
"""
from __future__ import annotations

import hashlib
import json
from pathlib import Path

STAMP = ".gtavi-bench-cache.json"
STAMP_SCHEMA = "gtavi-bench/cache-stamp/1"


def _sha256(path: Path) -> str | None:
    try:
        h = hashlib.sha256()
        with open(path, "rb") as f:
            for block in iter(lambda: f.read(1 << 20), b""):
                h.update(block)
        return h.hexdigest()
    except OSError:
        return None


def _census(folder: Path) -> tuple[int, int]:
    files = size = 0
    for p in folder.rglob("*"):
        try:
            if p.is_file():
                files += 1
                size += p.stat().st_size
        except OSError:
            continue
    return files, size


def settings_key(settings: dict) -> str:
    return hashlib.sha256(json.dumps(settings, sort_keys=True).encode()).hexdigest()[:16]


def write_stamp(cache_dir: Path, layer_exe_sha256: str, settings: dict, profile_id: str, when_utc: str) -> Path:
    """Called by the harness after a run that used this cache (not before: an aborted run warms nothing)."""
    f = Path(cache_dir) / STAMP
    f.write_text(json.dumps({"schema": STAMP_SCHEMA, "layer_exe_sha256": layer_exe_sha256, "profile": profile_id,
                             "settings_key": settings_key(settings), "settings": settings, "written_utc": when_utc},
                            indent=1), encoding="utf-8")
    return f


def _victory_mark(marks_dir: Path, layer_exe: Path | None) -> str:
    """The VIctory family's warm-up mark: <home>/warmed/<first 16 hex of BLAKE3(exe bytes)>.
    BLAKE3 is not in Python's standard library: checked only when the `blake3` package is installed."""
    if layer_exe is None or not Path(layer_exe).is_file():
        return "unknown"
    try:
        import blake3  # type: ignore[import-not-found]
    except ImportError:
        return "unknown"
    digest = blake3.blake3(Path(layer_exe).read_bytes()).hexdigest()[:16]
    return "match" if (marks_dir / digest).is_file() else "mismatch"


def is_compiled_pipeline(name: str, prefix: str) -> bool:
    """A compiled pipeline file: the prefix itself, its numbered parts, or a per-card name
    ("host-pipelines-10de-2c05.bin", as ReVIctory writes). Same rule as bench_core::shadercache."""
    if name.startswith(prefix):
        return True
    if not prefix.endswith(".bin"):
        return False
    stem = prefix[:-4] + "-"
    if not name.startswith(stem):
        return False
    rest = name[len(stem):]
    return rest.endswith(".bin") or ".bin." in rest


def compiled_dirs(spec):
    """[shader_cache] compiled_dir: a folder name, a pattern ending in "*", or a list of them."""
    v = spec.get("compiled_dir")
    vals = v if isinstance(v, list) else [v]
    return [str(x).strip() for x in vals if isinstance(x, str) and str(x).strip()]


def _dir_matches(name, patterns):
    return any(name.startswith(p[:-1]) if p.endswith("*") else name == p for p in patterns)

def classify(cache_dir: Path | None, spec: dict | None, layer_exe: Path | None = None, settings: dict | None = None,
             label: str = "<cache>", layer_exe_sha256: str | None = None, marks_dir: Path | None = None) -> dict:
    """The cache's state before a run, with its evidence. `label` replaces the cache root in paths."""
    spec = spec or {}
    ev = {"path": label, "exists": None, "files": None, "bytes": None, "layer_files": None,
          "build_match": "unknown", "settings_match": "unknown", "notes": []}
    out = {"state": "unknown", "evidence": ev}
    if cache_dir is None:
        ev["notes"].append("no cache folder configured")
        return out
    cache_dir = Path(cache_dir)
    ev["exists"] = cache_dir.is_dir()
    if not ev["exists"]:
        if not spec.get("kind"):
            ev["notes"].append("the profile does not say where this layer keeps its shader cache")
            return out   # the layer may cache elsewhere: unknown, not cold
        out["state"] = "cold"
        ev["notes"].append("the cache folder does not exist yet")
        return out
    ev["files"], ev["bytes"] = _census(cache_dir)
    stamp = None
    if (cache_dir / STAMP).is_file():
        try:
            stamp = json.loads((cache_dir / STAMP).read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            ev["notes"].append("unreadable harness stamp")
    if stamp:
        exe_hash = layer_exe_sha256 or (_sha256(layer_exe) if layer_exe else None)
        if exe_hash:
            ev["build_match"] = "match" if stamp.get("layer_exe_sha256") == exe_hash else "mismatch"
        if settings is not None:
            ev["settings_match"] = "match" if stamp.get("settings_key") == settings_key(settings) else "mismatch"
    kind = spec.get("kind", "")
    min_bytes = int(spec.get("min_bytes", 1 << 20))
    real_files = ev["files"] - (1 if stamp else 0)
    if real_files <= 0 or ev["bytes"] < min_bytes:
        out["state"] = "cold"
        ev["notes"].append(f"empty or under {min_bytes} bytes")
        return out
    if kind == "victory-pipelines":
        pipes = cache_dir / spec.get("pipelines_dir", "pipelines")
        book = pipes / spec.get("book", "known-pipelines.bin")
        prefix = spec.get("compiled_prefix", "host-pipelines.bin")
        compiled_dir = compiled_dirs(spec)
        if compiled_dir:   # one file per compiled pipeline in a folder (larp: pipelines/blobs/<2 hex>/<rest>,
            # after 2026-12-06 pipelines/blobs-windows-v1-<adapter>-<driver>-<mode>/...: "blobs*" takes both)
            cdirs = [d for d in pipes.iterdir() if d.is_dir() and _dir_matches(d.name, compiled_dir)] if pipes.is_dir() else []
            compiled = [p for cdir in cdirs for p in cdir.rglob("*") if p.is_file() and p.stat().st_size > 0]
        else:
            compiled = [p for p in pipes.rglob("*") if is_compiled_pipeline(p.name, prefix) and p.is_file() and p.stat().st_size > 0] if pipes.is_dir() else []
        ev["layer_files"] = {"pipeline_book": book.is_file(), "compiled_pipeline_files": len(compiled),
                             "compiled_pipeline_bytes": sum(p.stat().st_size for p in compiled)}
        if marks_dir is not None:
            marks = [p for p in Path(marks_dir).glob("*") if p.is_file()] if Path(marks_dir).is_dir() else []
            ev["layer_files"]["warm_marks"] = len(marks)
            mark = _victory_mark(Path(marks_dir), layer_exe)
            ev["layer_files"]["warm_mark_for_this_exe"] = mark
            if mark == "mismatch" and ev["build_match"] == "unknown":
                ev["build_match"] = "mismatch"
                ev["notes"].append("the layer has not finished a first-start preload for this executable")
        if not compiled:
            # a folder of compiled pipelines (larp): a list with none compiled yet is a first start cut short
            stale = book.is_file() and not compiled_dir
            out["state"] = "stale" if stale else "cold"
            if stale:
                ev["notes"].append("pipeline book present but no compiled pipelines (the layer's own sign of a cache "
                                   "made for another version)")
            elif book.is_file():
                ev["notes"].append("pipeline list present, but no compiled pipelines yet (the port makes them from the list "
                                   "at its next start)")
            else:
                ev["notes"].append("no compiled pipelines")
            return out
    elif not kind:
        ev["notes"].append("the profile does not describe this layer's cache files: contents not checked")
        if not stamp:
            return out   # files exist, but nothing says what they are: unknown
    if ev["build_match"] == "mismatch":
        out["state"] = "stale"
        ev["notes"].append("made by another layer executable")
    elif ev["settings_match"] == "mismatch":
        out["state"] = "stale"
        ev["notes"].append("warmed with other settings (pipelines for these settings may be missing)")
    else:
        out["state"] = "warm"
        if ev["build_match"] == "unknown":
            ev["notes"].append("build match not checked (no harness stamp yet)")
    return out


def needs_attention(state: dict) -> bool:
    return state["state"] != "warm"


def banner(states: dict[str, dict]) -> str | None:
    """One warning text for the launcher and the console, or None when every cache is warm."""
    bad = {k: v for k, v in states.items() if needs_attention(v)}
    if not bad:
        return None
    lines = ["WARNING: shaders may not be preloaded / warmed for this run."]
    for k, v in bad.items():
        why = "; ".join(v["evidence"]["notes"]) or v["state"]
        lines.append(f"  {k}: {v['state'].upper()} ({why})")
    lines.append("Compiles during a measured segment cause hitches and invalidate the comparison.")
    lines.append("Options: run a warm-up pass first (results discarded), proceed anyway (flagged), or cancel.")
    return "\n".join(lines)


def compiles_in(host_lines: list[dict], start: float, end: float) -> dict:
    """Compile activity from 5 s stats lines whose interval ends inside [start, end)."""
    inside = [h for h in host_lines if start <= h["t"] < end]
    known = [h for h in inside if h.get("making") is not None]
    if not known:
        return {"status": "not_measured", "lines": len(inside), "lines_with_compiles": None, "max_being_made": None}
    busy = [h for h in known if h["making"] > 0]
    return {"status": "measured", "lines": len(known), "lines_with_compiles": len(busy),
            "max_being_made": max(h["making"] for h in known)}
