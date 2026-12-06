# SPDX-License-Identifier: GPL-3.0-or-later
"""Compatibility-layer profiles (adapters/*.toml): detection, settings mapping, capabilities.

Detection only reads files in the folder the user points at (names, a few small text files, Git
metadata files). It never executes anything in that folder.
"""
from __future__ import annotations

import re
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

from .definitions import ROOT

PROFILE_SCHEMA = "gtavi-bench/layer-profile/1.0.0"
CAPABILITY_KEYS = ("key_file_input", "live_settings", "camera_pin", "clock_pin", "weather_pin", "time_of_day",
                   "teleport", "camera_path_player", "frame_log", "frame_log_summary", "graceful_close",
                   "effective_settings_readback", "shader_compile_log")
# reference: checked against the layer in use; unverified: taken from the layer's documented interface,
# never run by this project; partial: drivable with gaps; stub: recognised, cannot launch yet;
# unsupported: recognised, cannot reach gameplay; generic: chosen by hand; fallback: nothing matched.
# supported: the launch and settings interface was validated in game on its family's reference profile
# and the frame times are per frame (the layer's log, or Bench's present capture); this exact layer was
# not itself run by Bench (reference is)
STATUSES = ("reference", "supported", "unverified", "partial", "stub", "unsupported", "generic", "fallback")


@dataclass(frozen=True)
class Profile:
    id: str
    version: str
    status: str
    title: str
    data: dict
    file: Path

    @property
    def capabilities(self) -> dict:
        return self.data.get("capabilities", {})

    def has(self, cap: str) -> bool:
        return bool(self.capabilities.get(cap))

    def supports_setting(self, key: str) -> bool:
        return key in self.capabilities.get("settings", [])

    @property
    def launchable(self) -> bool:
        return bool(self.data.get("launch", {}).get("supported"))

    def capability_matrix(self) -> dict:
        caps = self.capabilities
        return {"settings": list(caps.get("settings", [])),
                **{k: (caps.get(k) or None) for k in CAPABILITY_KEYS},
                "launch": self.launchable}


APPENDED = ("map", "constraint", "evidence")   # a variant's lists add to the family's; other values replace


def _merge(base: dict, over: dict) -> dict:
    out = dict(base)
    for k, v in over.items():
        if isinstance(v, dict) and isinstance(out.get(k), dict):
            out[k] = _merge(out[k], v)
        elif k in APPENDED and isinstance(v, list):
            out[k] = [*out.get(k, []), *v]
        else:
            out[k] = v
    return out


def _subst(obj, prefix: str):
    """Replace {P} (upper-case prefix) and {p} (lower-case) in every string of a profile."""
    if isinstance(obj, str):
        return obj.replace("{P}", prefix.upper()).replace("{p}", prefix.lower())
    if isinstance(obj, list):
        return [_subst(x, prefix) for x in obj]
    if isinstance(obj, dict):
        return {_subst(k, prefix): _subst(v, prefix) for k, v in obj.items()}
    return obj


def _expand_variants(d: dict) -> list[dict]:
    """A family file may list [[variant]] tables (renamed forks): each becomes its own profile,
    the family's tables merged with the variant's, and {P}/{p} replaced by the variant's prefix."""
    variants = d.get("variant")
    base = {k: v for k, v in d.items() if k != "variant"}
    if not variants:
        return [_subst(base, d.get("prefix", ""))]
    return [_subst(_merge(base, v), v.get("prefix", d.get("prefix", ""))) for v in variants]


def load_profiles(root: Path = ROOT) -> dict[str, Profile]:
    out = {}
    for f in sorted((root / "adapters").glob("*.toml")):
        raw = tomllib.loads(f.read_text(encoding="utf-8"))
        if raw.get("status") == "template":
            continue
        if raw.get("schema") != PROFILE_SCHEMA:
            raise ValueError(f"{f}: schema must be {PROFILE_SCHEMA}")
        for d in _expand_variants(raw):
            if d.get("status") not in STATUSES:
                raise ValueError(f"{f}: {d.get('id')}: status must be one of {', '.join(STATUSES)}")
            p = Profile(d["id"], d["version"], d["status"], d.get("title", d["id"]), d, f)
            for name in [p.id, *d.get("aliases", [])]:
                if name in out:
                    raise ValueError(f"{f}: profile id {name!r} defined twice")
                out[name] = p
    return out


def get_profile(name: str, root: Path = ROOT) -> Profile:
    profiles = load_profiles(root)
    if name not in profiles:
        raise KeyError(f"no layer profile {name!r} (known: {', '.join(sorted(profiles))})")
    return profiles[name]


# ---------------------------------------------------------------- detection
#
# Evidence-based and static: the folder's files, the executable's own bytes (strings, version
# resource, debug-database name) and Git metadata files. Nothing is executed. Every profile lists
# weighted clues in [detect]; the executable's name alone only locates it (+1) and never makes a
# confident match. See docs/DESIGN.md, "Layer detection".

SOURCE_MARKERS = ("Cargo.toml", "Cargo.lock", "CMakeLists.txt", "crates", ".git")
HELPER_DIRS = {"deps", "build", "examples", "incremental", ".fingerprint"}
CONFIDENT = 5          # content points for a confident match (profiles may set [detect] confident)
MARGIN = 3             # ... and this far ahead of the next profile


@dataclass
class Detection:
    profile: Profile
    score: int
    exe: Path | None
    version: dict = field(default_factory=dict)
    evidence: list = field(default_factory=list)
    alternatives: list = field(default_factory=list)   # close runners-up (pick one by hand if wrong)
    content: int = 0                                   # points from content clues (strings, source files), not the name
    confidence: str = "none"                           # high | low | name-only | none
    missed: list = field(default_factory=list)         # expected clues that were not found
    kind: str = "build"                                # build | source | helper | incomplete | no-exe | unrelated | installer | archive | missing
    suggestion: Path | None = None                     # a built executable to use instead (source trees)
    exe_info: dict = field(default_factory=dict)       # version resource, debug-database name, size
    notes: list = field(default_factory=list)
    inferred_prefix: str | None = None                 # an unknown fork's switch prefix, read from its strings
    capability_evidence: dict = field(default_factory=dict)   # capability -> "found" | "missing" | "not checked"
    override: bool = False                             # forced with --force-profile (developer flag)
    detected: str | None = None                        # with override: the profile detection chose

    def record(self) -> dict:
        """What a run records about the detection (run.json and the report)."""
        return {"profile": self.profile.id, "status": self.profile.status, "score": self.score, "content": self.content,
                "confidence": self.confidence, "kind": self.kind, "evidence": self.evidence, "missed": self.missed,
                "alternatives": self.alternatives, "notes": self.notes, "inferred_prefix": self.inferred_prefix,
                "capability_evidence": self.capability_evidence, "override": self.override,
                "detected_profile": self.detected,
                "exe": {"name": self.exe.name if self.exe else None, **self.exe_info},
                "version": self.version}


def _is_helper(exe: Path) -> bool:
    """A build-helper or test binary (target/*/deps, build-script outputs, examples), not the layer."""
    parts = [p.lower() for p in exe.parts]
    if "target" in parts:
        after = parts[parts.index("target") + 1:-1]
        return any(p in HELPER_DIRS for p in after[1:]) or (after[:1] and after[0] in HELPER_DIRS)
    return False


def _is_source_tree(folder: Path) -> bool:
    return any((folder / m).exists() for m in SOURCE_MARKERS)


def _built_candidates(folder: Path, names: set[str]) -> list[Path]:
    """Built layer executables under a source tree: target/<profile>/, target/<triple>/<profile>/,
    CMake build folders. Helper and test binaries are skipped. Newest first."""
    dirs = [*folder.glob("target/*/"), *folder.glob("target/*/*/"), *folder.glob("build/"), *folder.glob("build/*/"),
            *folder.glob("*/target/*/")]
    out = []
    for d in dirs:
        try:
            for f in d.iterdir():
                if f.is_file() and f.name.lower() in names and not _is_helper(f):
                    out.append(f)
        except OSError:
            continue
    # the ordinary build folder (target/release) first, then the newest
    return sorted(set(out), key=lambda p: (p.parent.name.lower() == "release" and p.parent.parent.name.lower() == "target",
                                            p.stat().st_mtime), reverse=True)


def _src_child(p: Path) -> Path | None:
    """`<p>/src` when it is a source tree and `p` is not: the `<layer>/src` + `<layer>/target` layout."""
    s = p / "src"
    if not _is_tree(p) and (s / "Cargo.toml").is_file() and (s / "crates").is_dir():
        return s
    return None


def _is_tree(p: Path) -> bool:
    return (p / "Cargo.toml").is_file() or (p / "crates").is_dir()


def _beside_builds(tree: Path) -> list[Path]:
    """The programs directly in `<tree>/../target/<profile>/` (a CARGO_TARGET_DIR beside the source tree)."""
    up = tree.parent
    if _is_tree(up) or not (up / "target").is_dir():
        return []
    out = []
    for d in (up / "target").iterdir():
        if d.is_dir():
            try:
                out += [f for f in d.iterdir() if f.is_file() and f.suffix.lower() == ".exe"]
            except OSError:
                continue
    return out


def _beside_build(tree: Path, names: set[str]) -> Path | None:
    """A build beside a source tree: a known name first, then any non-launcher program; release, then newest."""
    exes = [f for f in _beside_builds(tree) if not is_launcher_name(f.name)]
    exes.sort(key=lambda f: (f.name.lower() in names, f.parent.name.lower() == "release", f.stat().st_mtime), reverse=True)
    return exes[0] if exes else None


def _find_exe(folder: Path, names: list[str], extra_dirs: list[str] = ()) -> Path | None:
    lower = {n.lower() for n in names}
    for d in [folder, *(folder / x for x in extra_dirs)]:
        try:
            for f in d.iterdir():
                if f.is_file() and f.name.lower() in lower:
                    return f
        except OSError:
            continue
    built = _built_candidates(folder, lower)
    return built[0] if built else None


# ---------------------------------------------------------------- release folders
# A release is an extracted archive or an installed folder, not a source tree: the layer's exe can
# sit in a wrapper folder (VIctory-Fire-1.1/victory.exe), in bin/, runner/ or target/<profile>/,
# beside a launcher of its own (Foxhound.exe, OceanDrive.exe, momsbisburi.exe, VesperLauncher.exe)
# and under another name (MiniVI.exe, LinkoArts-VI.exe). Static only: names and strings.

LAUNCHER_WORDS = ("launcher", "setup", "install", "updater", "uninst")
INSTALLER_WORDS = ("setup", "install")
ARCHIVE_SUFFIXES = (".zip", ".7z", ".rar")
LAYER_SUFFIXES = ("_KEYS_FILE", "_DATA_DIR", "_CACHE_DIR", "_HOME", "_KEYS")   # a layer's switch interface
RELEASE_DEPTH = 3       # path parts of a release's layer exe: wrapper/bin/x.exe at most


def is_launcher_name(name: str) -> bool:
    """A launcher, installer or updater by its file name: never taken for the layer itself."""
    stem = name.lower().rsplit(".", 1)[0]
    return any(w in stem for w in LAUNCHER_WORDS)


def is_installer_name(name: str) -> bool:
    stem = name.lower().rsplit(".", 1)[0]
    return any(w in stem for w in INSTALLER_WORDS)


def is_layer_like(found: set[str] | None, prefixes: list[str] | None = None) -> bool:
    """The executable carries a layer's switch interface (<P>_KEYS_FILE, <P>_DATA_DIR, ...)."""
    return bool(prefixes) or any(s.endswith(LAYER_SUFFIXES) for s in (found or ()))


def _release_exes(folder: Path, names: set[str], needles: set[str], skip: Path | None = None,
                  use_cache: bool = True) -> list[Path]:
    """The layer executables of a release folder, best first: names a profile knows, then exes
    carrying a layer's switch strings; launchers, installers and build helpers are skipped; each
    group shallower first, then a `release` folder before other ones, then by path."""
    from . import exeinfo
    cands = []
    for depth in range(1, RELEASE_DEPTH + 1):
        # a `release` folder before other ones (target/release before target/debug), then by path
        for f in sorted(folder.glob("/".join(["*"] * depth)),
                        key=lambda p: (p.parent.name.lower() != "release", str(p.relative_to(folder)).lower().replace("\\", "/"))):
            if f.suffix.lower() == ".exe" and f.is_file() and f != skip and not _is_helper(f) and not is_launcher_name(f.name):
                cands.append(f)
    named = [f for f in cands if f.name.lower() in names]
    like = []
    for f in cands:
        if f in named:
            continue
        data = exeinfo.read(f)
        if data is None:
            continue
        if is_layer_like(exeinfo.scan(f, needles, data=data, use_cache=use_cache), exeinfo.env_prefixes(data)):
            like.append(f)
    return named + like


def _git_version(folder: Path) -> dict:
    """Commit from .git files (HEAD -> ref file or packed-refs); no git process is started. `moved_s` is
    when HEAD last moved (the reflog's last entry), to tell whether an executable predates it."""
    git = folder / ".git"
    if git.is_file():  # worktree: "gitdir: <path>"
        m = re.match(r"gitdir:\s*(.+)", git.read_text(encoding="utf-8", errors="replace").strip())
        git = (folder / m.group(1)).resolve() if m else git
    head = git / "HEAD"
    if not head.is_file():
        return {}
    moved = None
    try:
        last = (git / "logs" / "HEAD").read_text(encoding="utf-8", errors="replace").strip().splitlines()[-1]
        mm = re.search(r"> (\d{9,11}) [+-]\d{4}\t", last)
        moved = int(mm.group(1)) if mm else None
    except (OSError, IndexError):
        pass
    text = head.read_text(encoding="utf-8", errors="replace").strip()
    if re.fullmatch(r"[0-9a-f]{40}", text):
        return {"commit": text, "ref": None, "moved_s": moved}
    m = re.match(r"ref:\s*(\S+)", text)
    if not m:
        return {}
    ref = m.group(1)
    common = git
    cd = git / "commondir"
    if cd.is_file():
        common = (git / cd.read_text(encoding="utf-8").strip()).resolve()
    for base in (git, common):
        f = base / ref
        if f.is_file():
            return {"commit": f.read_text(encoding="utf-8").strip(), "ref": ref.rsplit("/", 1)[-1], "moved_s": moved}
    packed = common / "packed-refs"
    if packed.is_file():
        for line in packed.read_text(encoding="utf-8", errors="replace").splitlines():
            if line.endswith(" " + ref):
                return {"commit": line.split()[0], "ref": ref.rsplit("/", 1)[-1], "moved_s": moved}
    return {"commit": None, "ref": ref.rsplit("/", 1)[-1], "moved_s": moved}


def _cargo_version(folder: Path) -> str | None:
    for f in (folder / "Cargo.toml", *sorted(folder.glob("apps/*/Cargo.toml"))):
        if f.is_file():
            try:
                d = tomllib.loads(f.read_text(encoding="utf-8"))
            except tomllib.TOMLDecodeError:
                continue
            v = d.get("package", {}).get("version") or d.get("workspace", {}).get("package", {}).get("version")
            if isinstance(v, str):
                return v
    return None


def _source_points(det: dict, folder: Path) -> tuple[int, list[str]]:
    pts, ev = 0, []
    for crate in det.get("cargo_crates", []):
        if (folder / "crates" / crate / "Cargo.toml").is_file():
            pts += 1
            ev.append(f"crate {crate}")
    for rel in det.get("files", []):
        if (folder / rel).exists():
            pts += 1
            ev.append(f"has {rel}")
    for rel in det.get("absent_files", []):
        if (folder / rel).exists():
            pts -= 2
            ev.append(f"has {rel} (another lineage)")
    source_tree = (folder / "Cargo.toml").is_file() or (folder / "crates").is_dir()
    for rel in det.get("lacks", []) if source_tree else []:
        if not (folder / rel).exists():
            pts += 1
            ev.append(f"source tree without {rel}")
    # the source counterpart of exe_strings_required: a variant defined by one feature file
    for rel in det.get("files_required", []) if source_tree else []:
        if not (folder / rel).exists():
            pts -= 3
            ev.append(f"source tree without {rel} (required by this profile)")
    for name, marker in det.get("text_markers", {}).items():
        f = folder / name
        try:
            if f.is_file() and f.stat().st_size < 4 << 20 and marker in f.read_text(encoding="utf-8", errors="replace"):
                pts += 1
                ev.append(f"{name} mentions {marker}")
        except OSError:
            continue
    return pts, ev


def score(profile: Profile, folder: Path, exe: Path | None = None, found: set[str] | None = None,
          src_folder: Path | None = None) -> tuple[int, int, Path | None, list[str], list[str]]:
    """(total, content, exe, evidence, missed). `found`: strings found in the executable (None: not scanned)."""
    det = profile.data.get("detect", {})
    names = det.get("exe_names", [])
    if exe is None and names:
        exe = _find_exe(folder, names, det.get("exe_dirs", []))
    ev, missed, total, content = [], [], 0, 0
    if exe is not None and exe.name.lower() in {n.lower() for n in names}:
        total += 1
        ev.append(f"executable named {exe.name}")
    if found is not None:
        for s, w in det.get("exe_strings", {}).items():
            if s in found:
                content += int(w)
                ev.append(f"exe {'contains' if w > 0 else 'contains (against)'} {s}")
            elif w > 0:
                missed.append(f"exe string {s}")
        for s in det.get("exe_strings_required", []):
            if s not in found:
                content -= 3
                ev.append(f"exe lacks {s} (required by this profile)")
    pts, sev = _source_points(det, src_folder or folder)
    content += pts
    ev += sev
    return total + content, content, exe, ev, missed


# support order when nothing tells profiles apart: the generic, best-supported profile first
STATUS_RANK = {"supported": 4, "partial": 3, "unverified": 2, "stub": 1}


def _positive_clues(ev: list[str]) -> set[str]:
    """The evidence lines that point towards a profile, other than the executable's name."""
    bad = ("(against)", "(another lineage)", "(required by this profile)")
    return {e for e in ev if not e.startswith("executable named ") and not e.startswith("exe lacks ")
            and not e.endswith(bad) and "(against)" not in e}


def _rank(scored: list) -> list:
    """Sort (total, content, priority, profile, exe, ev, missed) entries best first.

    A profile's detect priority counts only when it has a positive clue that the other profiles
    of the same total lack: with no distinguishing clue the generic, best-supported profile wins
    (support status, then profile order), never a fork profile by its priority alone."""
    groups: dict[int, list] = {}
    for x in scored:
        groups.setdefault(x[0], []).append(x)

    def key(x):
        group = groups[x[0]]
        prio = x[2]
        if prio and len(group) > 1:
            mine = _positive_clues(x[5])
            others = [_positive_clues(y[5]) for y in group if y is not x]
            if not any(c not in o for c in mine for o in others):
                prio = 0
        return (x[0], prio, STATUS_RANK.get(x[3].status, 0))
    return sorted(scored, key=key, reverse=True)


def _all_needles(profiles) -> set[str]:
    out = set()
    for p in profiles:
        d = p.data.get("detect", {})
        out |= set(d.get("exe_strings", {}))
        out |= set(p.data.get("capability_evidence", {}).values())
        out |= set(p.data.get("setting_evidence", {}).values())
        out |= {r["requires"] for r in p.data.get("map", []) if r.get("requires")}
    return out


def _with_capability_evidence(p: Profile, found: set[str] | None) -> tuple[Profile, dict, list[str]]:
    """Enable a capability only when its evidence string is in the executable (when the profile names one).
    `[setting_evidence]` does the same for a setting: a fork of the lineage whose executable lacks the
    setting's switch has neither the setting nor its map rules (SETTINGS_UNCONTROLLED, never faked).
    A `[[map]]` rule with `requires = "<string>"` counts only when the executable contains the
    string: a fork without that switch does not offer the rule's values (a run asking for them is
    refused), and a setting left with no rule at all is left to the layer. Status keys:
    `setting:<key>` and `requires:<string>`."""
    req = p.data.get("capability_evidence", {})
    sreq = p.data.get("setting_evidence", {})
    rules = p.data.get("map", [])
    rreq = [r["requires"] for r in rules if r.get("requires")]
    if not req and not sreq and not rreq:
        return p, {}, []
    status, notes = {}, []
    caps = dict(p.capabilities)
    for cap, s in req.items():
        if found is None:
            status[cap] = "not checked"
        elif s in found:
            status[cap] = "found"
        else:
            status[cap] = "missing"
            if caps.get(cap):
                caps[cap] = ""
                notes.append(f"{cap} disabled: the executable does not contain {s}")
    dropped = []
    for key, s in sreq.items():
        if found is None:
            status[f"setting:{key}"] = "not checked"
        elif s in found:
            status[f"setting:{key}"] = "found"
        else:
            status[f"setting:{key}"] = "missing"
            if key in caps.get("settings", []):
                dropped.append(key)
                notes.append(f"{key} left to the layer (SETTINGS_UNCONTROLLED): the executable does not contain {s}")
    kept = [r for r in rules if r.get("setting") not in dropped]
    missing_req = []
    for s in rreq:
        if found is None:
            status[f"requires:{s}"] = "not checked"
        elif s in found:
            status[f"requires:{s}"] = "found"
        else:
            status[f"requires:{s}"] = "missing"
            if s not in missing_req:
                missing_req.append(s)
    if missing_req:
        before = kept
        kept = [r for r in kept if r.get("requires") not in missing_req]
        for s in missing_req:
            keys = []
            for r in before:
                if r.get("requires") == s and r.get("setting") not in keys:
                    keys.append(r.get("setting"))
            notes.append(f"{', '.join(keys)}: the values that need {s} are not offered (the executable does not contain it)")
        for key in list(caps.get("settings", [])):
            if key not in dropped and any(r.get("setting") == key for r in before) and not any(r.get("setting") == key for r in kept):
                dropped.append(key)
                notes.append(f"{key} left to the layer (SETTINGS_UNCONTROLLED): no switch for it in the executable")
    if dropped:
        caps["settings"] = [k for k in caps.get("settings", []) if k not in dropped]
    # an upscaler of the [upscaling] table whose every rule is gone is not offered by this build
    ups = (p.data.get("upscaling") or {}).get("upscalers") or {}
    gone = [u for u, modes in ups.items() if modes and len(kept) != len(rules)
            and any(_sets_upscaler(r, u) for r in rules) and not any(_sets_upscaler(r, u) for r in kept)]
    if gone:
        notes.append(f"upscaling: {', '.join(gone)} not offered by this build (no switch for it in the executable)")
    if caps == p.capabilities and len(kept) == len(rules):
        return p, status, notes
    data = {**p.data, "capabilities": caps}
    if len(kept) != len(rules):
        data["map"] = kept
    if gone:
        data["upscaling"] = {**p.data["upscaling"], "upscalers": {k: ([] if k in gone else v) for k, v in ups.items()}}
    return Profile(p.id, p.version, p.status, p.title, data, p.file), status, notes


def _sets_upscaler(rule: dict, upscaler: str) -> bool:
    """A rule of the upscaler setting that applies when that upscaler is asked for."""
    w = (rule.get("when") or {}).get("upscaler")
    return rule.get("setting") == "upscaler" and (w == upscaler or (isinstance(w, list) and upscaler in w))


def infer_fork(prefix: str, exe_name: str, root: Path = ROOT) -> Profile | None:
    """A profile for an unknown VIctory-derived fork from its switch prefix: the renamed-fork family with
    that prefix, status unverified."""
    f = root / "adapters" / "victory-renamed.toml"
    if not f.is_file():
        return None
    raw = tomllib.loads(f.read_text(encoding="utf-8"))
    base = {k: v for k, v in raw.items() if k != "variant"}
    d = _subst(base, prefix)
    d.update(id=f"inferred-{prefix.lower()}", status="unverified", prefix=prefix.upper(),
             title=f"Unknown VIctory-derived fork ({prefix}_* switches), inferred from its executable's strings")
    d.setdefault("detect", {})["exe_names"] = [exe_name]
    return Profile(d["id"], d.get("version", "0.0.0"), "unverified", d["title"], d, f)


def detect(path: Path, root: Path = ROOT, use_cache: bool = True) -> Detection:
    """Identify the layer family of an executable or a folder. Static only."""
    from . import exeinfo
    path = Path(path)
    profiles = [p for p in {id(p): p for p in load_profiles(root).values()}.values()
                if p.status not in ("fallback", "generic")]
    profiles = list({p.id: p for p in profiles}.values())
    all_names = {n.lower() for p in profiles for n in p.data.get("detect", {}).get("exe_names", [])}

    if not path.exists():
        return Detection(get_profile("unknown", root), 0, None, kind="missing", evidence=["the path does not exist"])
    if path.is_file() and path.suffix.lower() in ARCHIVE_SUFFIXES:
        return Detection(get_profile("unknown", root), 0, None, kind="archive",
                         evidence=[f"{path.name} is an archive: nothing inside it is read"])
    folder = path.parent if path.is_file() else path
    kind, suggestion, exe, notes = "build", None, None, []
    src_folder = folder
    if path.is_file():
        exe = path
        if _is_helper(path):
            kind = "helper"
    if path.is_file() or not _is_source_tree(folder):
        # a build folder inside a source tree: read the tree's source clues too; the tree may also be
        # the `src/` beside a build (`<layer>/target/release/x.exe` with `<layer>/src`)
        here = _src_child(folder)
        if here is not None:
            src_folder = here
        else:
            for up in folder.parents[:3]:
                if _is_tree(up):
                    src_folder = up
                    break
                s = _src_child(up)
                if s is not None:
                    src_folder = s
                    break
    if not path.is_file():
        top = [f for f in folder.iterdir() if f.is_file() and f.suffix.lower() == ".exe"] if folder.is_dir() else []
        top_layer = [f for f in top if f.name.lower() in all_names and not is_launcher_name(f.name)]
        release = [] if top_layer or _is_source_tree(folder) else \
            _release_exes(folder, all_names, _all_needles(profiles), use_cache=use_cache)
        if top_layer:
            exe = top_layer[0]
        elif _is_source_tree(folder):
            kind = "source"
            built = _built_candidates(folder, all_names)
            beside = None if built else _beside_build(folder, all_names)
            if built:
                suggestion = exe = built[0]
            elif beside is not None:
                # `<layer>/src` built with its target folder beside it (the owner's layer builds)
                kind = "build"
                exe = beside
                notes.append(f"source folder: its build ../target/{beside.parent.name}/{beside.name} "
                             "(the target folder beside the source tree) is used")
        elif release:
            # a release folder: the layer in a wrapper folder, bin/, runner/ or target/<profile>/
            exe = release[0]
            rel = lambda f: f.relative_to(folder).as_posix()  # noqa: E731
            if exe.parent != folder:
                notes.append(f"release layout: the layer executable is {rel(exe)}")
            if len(release) > 1:
                notes.append(f"several layer executables: {', '.join(rel(f) for f in release)}; "
                             f"{rel(exe)} is used (choose the file itself for another)")
        elif top:
            exe = top[0]
        else:
            kind = "no-exe"
            built = _built_candidates(folder, all_names)
            if built:
                suggestion = built[0]

    data = exeinfo.read(exe) if exe is not None else None
    found = exeinfo.scan(exe, _all_needles(profiles), data=data, use_cache=use_cache) if exe is not None else None
    inferred = None
    if data is not None:
        known = {(p.data.get("prefix") or "").upper() for p in profiles}
        unknown = [x for x in exeinfo.env_prefixes(data) if x not in known and f"{x}_DATA_DIR".encode() in data]
        if unknown:
            inferred = infer_fork(unknown[0], exe.name, root)
            if inferred is not None:
                profiles.append(inferred)
                found = (found or set()) | set(_all_needles([inferred])) & {
                    s for s in _all_needles([inferred]) if s.encode() in data}

    # a renamed executable (MiniVI.exe, LinkoArts-VI.exe): no profile knows its name, but its strings
    # may be a known family's switch interface; then a profile needs content points of 3 or more
    renamed_ok = (exe is not None and kind != "helper" and data is not None and inferred is None
                  and exe.name.lower() not in all_names and not is_launcher_name(exe.name))
    scored = []
    for p in profiles:
        names = {n.lower() for n in p.data.get("detect", {}).get("exe_names", [])}
        renamed = False
        if exe is not None and names and exe.name.lower() not in names and p is not inferred:
            if not renamed_ok:
                continue                   # another executable name: not this family's build
            renamed = True
        total, content, pexe, ev, missed = score(p, folder, exe if exe is not None and (not names or renamed or exe.name.lower() in names) else None,
                                                 found, src_folder)
        if renamed and content < 3:
            continue
        if pexe is None and p.data.get("detect", {}).get("exe_names"):
            if content < 3:
                continue
        if total >= 1 and (pexe is not None or content >= 3):
            scored.append((total, content, p.data.get("detect", {}).get("priority", 0), p, pexe, ev, missed))
    scored = _rank(scored)

    if not scored:
        k = kind if kind in ("source", "no-exe", "helper") else ("unrelated" if exe is not None else "no-exe")
        if k == "unrelated" and is_installer_name(exe.name):
            k = "installer"
        if k == "unrelated" and path.is_file():
            # a launcher or another program picked by hand: point at the layer beside it
            beside = _release_exes(folder, all_names, _all_needles(profiles), skip=exe, use_cache=use_cache)
            suggestion = beside[0] if beside else suggestion
        d = Detection(get_profile("unknown", root), 0, exe, kind=k, suggestion=suggestion,
                      evidence=["no profile matched"], inferred_prefix=None, notes=notes)
    else:
        total, content, _, p, pexe, ev, missed = scored[0]
        top_names = [n.lower() for n in p.data.get("detect", {}).get("exe_names", [])]
        if pexe is not None and top_names and pexe.name.lower() not in top_names and p is not inferred:
            notes.append(f"renamed executable: {pexe.name} (this family's is {top_names[0]}), identified by its strings")
        p, cap_ev, cap_notes = _with_capability_evidence(p, found)
        d = Detection(p, total, pexe, evidence=ev, content=content, missed=missed, kind=kind, suggestion=suggestion,
                      capability_evidence=cap_ev, notes=notes + cap_notes,
                      inferred_prefix=p.data.get("prefix") if p.id.startswith("inferred-") else None)
        close = [s for s in scored[1:] if s[0] >= total - 2]
        d.alternatives = [s[3].id for s in close]
        need = int(p.data.get("detect", {}).get("confident", CONFIDENT))
        if found is None:
            d.confidence = "low" if content >= 3 else "name-only"
            if exe is not None and data is None:
                d.notes.append("the executable could not be read (empty or too large): name and folder clues only")
        elif content <= 0:
            d.confidence = "name-only"
        elif content >= need and not [s for s in scored[1:] if s[1] > content - MARGIN]:
            d.confidence = "high"
        else:
            d.confidence = "low"
        against = [e[len("exe contains (against) "):] for e in ev if e.startswith("exe contains (against) ")]
        if (close or against) and d.confidence == "high":
            d.confidence = "low"
        if close:
            d.notes.append("conflicting clues: also looks like " + ", ".join(s[3].id for s in close))
        if against:
            d.notes.append("conflicting clues: the executable also contains " + ", ".join(against))
        if kind == "build" and pexe is not None and p.data.get("detect", {}).get("runtime_files"):
            gone = [r for r in p.data["detect"]["runtime_files"] if not (pexe.parent / r).exists()]
            if gone:
                d.kind = "incomplete"
                d.notes.append("incomplete build: missing " + ", ".join(gone))

    if d.exe is not None and data is not None:
        d.exe_info = {k: v for k, v in {"bytes": len(data), "pdb": exeinfo.pdb_name(data),
                                        "version_resource": exeinfo.version_info(d.exe) or None}.items() if v}
        stamp_rx = d.profile.data.get("detect", {}).get("build_stamp_regex")
        if stamp_rx:
            m = re.search(stamp_rx.encode(), data)
            if m:
                d.version["build_stamp"] = m.group(m.lastindex or 0).decode("ascii", errors="replace")
    # the source tree's Git state, attributed to the tree, never to the executable
    for up in (folder, src_folder, *folder.parents[:3]):
        v = _git_version(up)
        if v:
            d.version["source_tree"] = {k: v[k] for k in ("commit", "ref") if k in v}
            if d.exe is not None and v.get("moved_s"):
                try:
                    if d.exe.stat().st_mtime < v["moved_s"]:
                        d.notes.append("the source tree's HEAD moved after this executable was built: "
                                       "the executable is probably not that commit")
                        d.version["source_tree"]["exe_older_than_head"] = True
                    else:
                        d.version["source_tree"]["exe_newer_than_head"] = True
                except OSError:
                    pass
            break
    cv = _cargo_version(src_folder) or next((cv for up in folder.parents[:3] if (cv := _cargo_version(up))), None)
    if cv:
        d.version["package_version"] = cv
    return d


# ---------------------------------------------------------------- support indicator

def host_gpu_vendors() -> list[str]:
    try:
        from .sysinfo import gpus
        names = " ".join(g.get("model", "") for g in gpus()).lower()
    except Exception:  # noqa: BLE001
        return []
    return [v for v, keys in (("nvidia", ("nvidia", "geforce", "rtx")), ("amd", ("amd", "radeon")), ("intel", ("intel", "arc")))
            if any(k in names for k in keys)]


def host_problems(p: Profile, vendors: list[str] | None = None, platform: str | None = None) -> list[str]:
    req = p.data.get("requires") or {}
    out = []
    import sys as _sys
    plat = platform or ("windows" if _sys.platform == "win32" else _sys.platform)
    if req.get("os") and plat not in req["os"]:
        out.append(req.get("message") or f"needs {' or '.join(req['os'])}")
    if req.get("gpu_vendor"):
        vs = host_gpu_vendors() if vendors is None else vendors
        if vs and not set(vs) & set(req["gpu_vendor"]):
            out.append(req.get("message") or f"needs an {' or '.join(req['gpu_vendor']).upper()} GPU")
    return list(dict.fromkeys(out))


NO_PRESENT_CAPTURE = ("Bench can't measure frame times for this layer: Windows only lets elevated programs or members of "
                      "Performance Log Users read present events (frame times will be 5 s averages)")


def support(d: Detection, vendors: list[str] | None = None, platform: str | None = None,
            present_capture: bool = False) -> dict:
    """The launcher's coloured indicator: green OK, amber PARTIAL, red UNSUPPORTED, each with reasons
    (colour is never the only cue: the word and the reasons come with it). `present_capture`: the
    tool may capture the game's present events on this host (elevated, or Performance Log Users), so
    a layer without a per-frame log still gets per-frame times, measured by the tool."""
    p = d.profile
    red, amber = [], []
    if d.kind == "missing":
        red.append("the path does not exist")
    elif d.kind == "source":
        red.append("This is source code, not a build" + (f": use {d.suggestion} instead" if d.suggestion
                                                          else ": build it first (see the layer's README)"))
    elif d.kind == "helper":
        red.append("this executable is a build helper or test binary, not the layer")
    elif d.kind == "incomplete":
        red.append(next((n for n in d.notes if n.startswith("incomplete build")), "incomplete build"))
    elif d.kind == "no-exe":
        red.append("no layer executable in this folder" + (f": use {d.suggestion} instead" if d.suggestion else ""))
    elif d.kind == "archive":
        red.append("this is an archive: extract it, then choose the extracted folder")
    elif d.kind == "installer":
        red.append("this is an installer, not the layer" + (f" ({d.exe.name})" if d.exe else "")
                   + ": install it, then choose the installed folder")
    elif d.kind == "unrelated" or p.status == "fallback":
        red.append("not a known compatibility layer" + (f" ({d.exe.name})" if d.exe else "")
                   + (f": use {d.suggestion} instead" if d.suggestion else ""))
    if p.status == "unsupported":
        red.append(p.data.get("reason", "this layer cannot reach gameplay"))
    elif p.status == "stub" or (p.status not in ("fallback",) and not p.launchable):
        red.append(f"recognised, but the tool cannot drive it yet{': ' + p.data['todo'] if p.data.get('todo') else ''}")
    red += host_problems(p, vendors, platform)
    # a verified camera pin is a precondition of every run (owner, 2026-12-05: "no, refuse such runs")
    if not red and not p.capabilities.get("camera_pin"):
        red.append("cannot pin the camera: GTAVI-Bench measures only with a pinned camera (CAMERA_NOT_PINNED)")
    if not red:
        if p.status in ("unverified", "generic"):
            amber.append(f"{p.status} profile: never validated by this tool")
        if p.status == "partial":
            amber.append("partial support")
        if d.override:
            amber.append("profile chosen by hand")
        if d.confidence == "name-only":
            amber.append("identified by its file name only")
        elif d.confidence == "low":
            amber.append("low-confidence detection")
        amber += [n for n in d.notes if n.startswith("conflicting clues")]
        if any(n.startswith("renamed executable") for n in d.notes):
            amber.append(f"renamed executable ({d.exe.name if d.exe else '?'}): identified by its strings, not its name")
        if d.inferred_prefix:
            amber.append(f"untested fork ({d.inferred_prefix}_* switches) inferred from its strings")
        ver = p.data.get("detect", {}).get("verified_sha256") or []
        if ver and d.exe is not None:
            from .exeinfo import sha256
            if sha256(d.exe) not in ver:
                amber.append("untested build of this layer")
        caps = p.capabilities
        # no per-frame log: the tool measures frame times from the game's present events when this
        # account may capture them; only without that are they the layer's approximate 5 s averages
        if caps.get("frame_log") in ("", None) and not present_capture and caps.get("frame_log_summary"):
            amber.append(NO_PRESENT_CAPTURE)
        # a layer whose own automation presses A (self_title_press) needs nobody to press: no reason
        # at all (owner, 2026-12-06: that warning removed)
        if not caps.get("key_file_input") and not (p.data.get("launch") or {}).get("self_title_press"):
            amber.append("no key file: press A on the title screen yourself (or use Start test now)")
        if not save_env(p) and p.status != "generic":
            amber.append("can't place the benchmark save: this layer's save folder switch is unknown")
    level = "unsupported" if red else "partial" if amber else "ok"
    return {"level": level, "color": {"ok": "green", "partial": "amber", "unsupported": "red"}[level],
            "word": {"ok": "OK", "partial": "PARTIAL", "unsupported": "UNSUPPORTED"}[level],
            "profile": p.id, "title": p.title, "reasons": list(dict.fromkeys(red or amber)),
            "suggestion": str(d.suggestion) if d.suggestion else None,
            "details": capability_lines(p) + [n for n in d.notes if " disabled: " in n]}


def save_env(p: Profile) -> str | None:
    """The switch through which the layer reads its save folder ([save] data_env, else the launch
    variable whose value is {save}); None when unknown."""
    s = (p.data.get("save") or {}).get("data_env")
    if s:
        return s
    for table in ("env", "set"):
        for k, v in p.data.get("launch", {}).get(table, {}).items():
            if "{save}" in str(v):
                return k
    return None


def capability_lines(p: Profile) -> list[str]:
    """The capability matrix in words: what works, what degrades, which report flags it sets."""
    caps = p.capabilities
    rows = [("settings", f"settings controlled: {', '.join(caps.get('settings', [])) or 'none'} "
                         f"(others: SETTINGS_UNCONTROLLED)"),
            ("frame_log", f"per-frame log: {caps.get('frame_log') or 'no (Bench measures frame times from present events; without them, 5 s averages: APPROXIMATE_FRAME_TIMES)'}"),
            ("camera_pin", f"camera pin: {caps.get('camera_pin') or 'no: runs are refused (CAMERA_NOT_PINNED)'}"),
            ("camera_path_player", f"moving shots: {caps.get('camera_path_player') or 'no path player (CAMERA_PATH_UNAVAILABLE)'}"),
            ("clock_pin", f"clock pin: {caps.get('clock_pin') or 'no (CLOCK_NOT_PINNED)'}"),
            ("key_file_input", f"title-screen press: {caps.get('key_file_input') or 'no key file'}"),
            ("shader_compile_log", f"compile count: {caps.get('shader_compile_log') or 'not measured'}"),
            ("effective_settings_readback", f"settings read back: {caps.get('effective_settings_readback') or 'no'}")]
    return [r for _, r in rows]


# ---------------------------------------------------------------- settings mapping

@dataclass
class Mapping:
    channels: dict = field(default_factory=lambda: {"menu": {}, "set": {}, "env": {}, "cli": {}})
    applied: dict = field(default_factory=dict)      # setting -> "channel:KEY=value" (or "none")
    unsupported: list = field(default_factory=list)  # "setting=value: why" (blocks the run)
    uncontrolled: list = field(default_factory=list) # settings the layer cannot set: left at its own default (flagged)


def _matches(when: dict, s: dict) -> bool:
    for k, v in (when or {}).items():
        if isinstance(v, list):
            if s.get(k) not in v:
                return False
        elif s.get(k) != v:
            return False
    return True


def map_settings(profile: Profile, settings: dict) -> Mapping:
    """Translate resolved abstract settings into the profile's channels; collect what it cannot do."""
    m = Mapping()
    for key, value in settings.items():
        if not profile.supports_setting(key):
            m.uncontrolled.append(key)
    for c in profile.data.get("constraint", []):
        if "forbid" in c:
            if _matches(c["forbid"], settings):
                m.unsupported.append(c.get("message", f"not offered: {c['forbid']}"))
        elif _matches(c.get("when"), settings) and not _matches(c.get("require"), settings):
            m.unsupported.append(c.get("message", f"constraint {c}"))
    covered = set()
    for rule in profile.data.get("map", []):
        if not _matches(rule.get("when"), settings):
            continue
        setting = rule["setting"]
        if not profile.supports_setting(setting):
            continue
        src = rule.get("from", setting)
        raw = settings.get(src)
        if "value" in rule:
            out = rule["value"]
        else:
            vals = rule.get("values", {})
            if str(raw) not in vals:
                m.unsupported.append(f"{src}={raw}: not offered by the {profile.id} layer")
                continue
            out = vals[str(raw)]
        covered.add(setting)
        ch = rule.get("channel", "none")
        # "uncontrolled": this value is left to the layer (no switch the tool can set), flagged
        # SETTINGS_UNCONTROLLED like a setting the profile does not list at all
        if ch == "uncontrolled":
            if setting not in m.uncontrolled:
                m.uncontrolled.append(setting)
            continue
        if ch == "none":
            m.applied.setdefault(setting, "none")
            continue
        m.channels[ch][rule["key"]] = out
        prev = m.applied.get(setting)
        entry = f"{ch}:{rule['key']}={out}"
        m.applied[setting] = entry if prev is None else f"{prev}; {entry}"
    for key in settings:
        if profile.supports_setting(key) and key not in covered and not any(u.startswith(f"{key}=") for u in m.unsupported):
            m.unsupported.append(f"{key}={settings[key]}: no mapping rule matched")
    return m


def expand(template: str, values: dict) -> str:
    return re.sub(r"\{(\w+)\}", lambda mm: str(values.get(mm.group(1), mm.group(0))), template)
