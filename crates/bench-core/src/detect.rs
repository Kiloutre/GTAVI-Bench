// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer detection scoring and the support indicator (port of ports.detect / layers.support).
//!
//! Clue *extraction* (walking the folder, reading the executable's bytes, Git files) is the
//! platform crate's job: it fills a [`Clues`] (see `tests/golden/gen_golden.py`, `clues_for`, for
//! the reference extraction). Everything here is pure: the profiles, the scoring, the confidence,
//! the source-tree / helper / no-exe classification and the green/amber/red indicator.

use crate::defs::{Result, Source};
use crate::layers::{capability_lines, distinct_profiles, get_profile, infer_fork, save_env, Profile};
use crate::pyfmt::{py_str, truthy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const SOURCE_MARKERS: [&str; 5] = ["Cargo.toml", "Cargo.lock", "CMakeLists.txt", "crates", ".git"];
pub const HELPER_DIRS: [&str; 5] = ["deps", "build", "examples", "incremental", ".fingerprint"];
pub const CONFIDENT: i64 = 5;
pub const MARGIN: i64 = 3;

/// One path under the folder (relative, '/' separators).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub rel: String,
    pub dir: bool,
    /// modification time, epoch seconds
    pub mtime: f64,
}

/// What was read from one executable (never executed).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct ExeClues {
    /// the needles (see [`needles`]) found in its bytes; None when it could not be read
    pub found: Option<Vec<String>>,
    /// [`env_prefixes`] of its bytes
    pub env_prefixes: Vec<String>,
    pub bytes: u64,
    pub pdb: Option<String>,
    pub version_resource: Option<Value>,
}

/// Git state of the source tree (from .git files; no git process).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct GitClues {
    pub commit: Option<String>,
    #[serde(rename = "ref")]
    pub ref_: Option<String>,
    pub moved_s: Option<f64>,
}

/// Everything detection needs, extracted by the platform crate.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Clues {
    /// the chosen path exists
    pub exists: bool,
    /// the chosen path is a file (an executable); else a folder
    pub is_file: bool,
    /// file name of the chosen path
    pub name: String,
    /// display form of the folder (the file's folder, or the folder itself)
    pub folder: String,
    /// paths under the folder, depth <= 4 (contents of .git may be skipped)
    pub entries: Vec<Entry>,
    /// 1..=3 when a parent folder is the source tree (has Cargo.toml or crates/): how many levels up;
    /// the source tree may also be the `src/` folder of the folder (0) or of a parent (the
    /// `<layer>/src` + `<layer>/target` layout); only `is_some()` matters to the scoring
    pub source_up: Option<usize>,
    /// that parent's paths, depth <= 4
    pub source_entries: Vec<Entry>,
    /// small text files of the source tree by relative path (README.md), for text markers
    pub texts: BTreeMap<String, String>,
    /// every executable under the folder (rel path -> clues)
    pub exes: BTreeMap<String, ExeClues>,
    /// Git state of the folder or its nearest parent (up to 3)
    pub git: Option<GitClues>,
    /// [package] version from Cargo.toml / apps/*/Cargo.toml of the source tree
    pub package_version: Option<String>,
    /// a source tree's builds kept beside it (CARGO_TARGET_DIR = <tree>/../target, as in
    /// `<layer>/src` + `<layer>/target`): the programs directly in `<tree>/../target/<profile>/`,
    /// rel paths `../target/<profile>/<name>.exe` (their clues are in `exes` under the same key)
    #[serde(default)]
    pub beside: Vec<Entry>,
}

/// Detection result.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Detection {
    pub profile: Profile,
    pub score: i64,
    /// the executable used, relative to the folder
    pub exe: Option<String>,
    pub version: Map<String, Value>,
    pub evidence: Vec<String>,
    pub alternatives: Vec<String>,
    pub content: i64,
    /// high | low | name-only | none
    pub confidence: String,
    pub missed: Vec<String>,
    /// build | source | helper | incomplete | no-exe | unrelated | installer | archive | missing
    pub kind: String,
    /// a built executable to use instead (relative to the folder)
    pub suggestion: Option<String>,
    pub exe_info: Map<String, Value>,
    pub notes: Vec<String>,
    pub inferred_prefix: Option<String>,
    pub capability_evidence: Map<String, Value>,
    pub overridden: bool,
}

impl Detection {
    fn new(profile: Profile, kind: &str) -> Self {
        Detection { profile, score: 0, exe: None, version: Map::new(), evidence: vec![], alternatives: vec![], content: 0, confidence: "none".into(),
            missed: vec![], kind: kind.into(), suggestion: None, exe_info: Map::new(), notes: vec![], inferred_prefix: None,
            capability_evidence: Map::new(), overridden: false }
    }

    /// What a run records about the detection (run.json and the report).
    pub fn record(&self) -> Value {
        let mut exe = Map::new();
        exe.insert("name".into(), self.exe.as_ref().map(|e| json!(base(e))).unwrap_or(Value::Null));
        exe.extend(self.exe_info.clone());
        json!({"profile": self.profile.id, "status": self.profile.status, "score": self.score, "content": self.content,
               "confidence": self.confidence, "kind": self.kind, "evidence": self.evidence, "missed": self.missed,
               "alternatives": self.alternatives, "notes": self.notes, "inferred_prefix": self.inferred_prefix,
               "capability_evidence": self.capability_evidence, "override": self.overridden, "exe": exe, "version": self.version})
    }
}

fn base(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn parent(rel: &str) -> &str {
    rel.rsplit_once('/').map(|x| x.0).unwrap_or("")
}

/// Upper-case prefixes P for which both `P_KEYS_FILE` and `P_DATA_DIR` occur in the bytes.
pub fn env_prefixes(data: &[u8]) -> Vec<String> {
    let re = regex::bytes::Regex::new(r"([A-Z0-9]{3,24})_KEYS_FILE").unwrap();
    let mut out = std::collections::BTreeSet::new();
    let contains = |needle: &[u8]| data.windows(needle.len()).any(|w| w == needle);
    let mut pos = 0;
    while let Some(m) = re.captures_at(data, pos) {
        let whole = m.get(0).unwrap();
        let run = m.get(1).unwrap().as_bytes();
        for i in 0..run.len().saturating_sub(2) {
            let cand = &run[i..];
            if cand.len() > 12 || !cand[0].is_ascii_alphabetic() {
                continue;
            }
            let mut c = cand.to_vec();
            c.extend_from_slice(b"_DATA_DIR");
            if contains(&c) {
                out.insert(String::from_utf8_lossy(cand).into_owned());
                break;
            }
        }
        pos = whole.end();
    }
    out.into_iter().collect()
}

fn all_needles(profiles: &[Profile]) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    for p in profiles {
        for k in p.detect().get("exe_strings").and_then(|v| v.as_object()).into_iter().flatten().map(|(k, _)| k) {
            out.insert(k.clone());
        }
        for v in p.data.get("capability_evidence").and_then(|v| v.as_object()).into_iter().flatten().map(|(_, v)| v) {
            out.insert(py_str(v));
        }
        for v in p.data.get("setting_evidence").and_then(|v| v.as_object()).into_iter().flatten().map(|(_, v)| v) {
            out.insert(py_str(v));
        }
        for r in p.data.get("map").and_then(|v| v.as_array()).into_iter().flatten() {
            if let Some(s) = rule_requires(r) {
                out.insert(s);
            }
        }
    }
    out.into_iter().collect()
}

fn detectable(src: &Source) -> Result<Vec<Profile>> {
    Ok(distinct_profiles(src)?.into_iter().filter(|p| p.status != "fallback" && p.status != "generic").collect())
}

/// The strings to look for in an executable whose env prefixes are `prefixes` (from [`env_prefixes`]).
pub fn needles(prefixes: &[String], src: &Source) -> Result<Vec<String>> {
    let profiles = detectable(src)?;
    let mut n = all_needles(&profiles);
    for p in prefixes {
        if let Some(inf) = infer_fork(p, "x.exe", src) {
            n.extend(all_needles(&[inf]));
        }
    }
    n.sort();
    n.dedup();
    Ok(n)
}

/// The subset of `needles` present in `data` (plain byte search).
pub fn scan(data: &[u8], needles: &[String]) -> Vec<String> {
    needles.iter().filter(|n| !n.is_empty() && data.windows(n.len()).any(|w| w == n.as_bytes())).cloned().collect()
}

struct Tree<'a> {
    entries: &'a [Entry],
}

impl Tree<'_> {
    fn get(&self, rel: &str) -> Option<&Entry> {
        let rel = rel.trim_end_matches('/');
        self.entries.iter().find(|e| e.rel == rel)
    }
    fn exists(&self, rel: &str) -> bool {
        self.get(rel).is_some()
    }
    fn is_file(&self, rel: &str) -> bool {
        self.get(rel).map(|e| !e.dir).unwrap_or(false)
    }
    fn is_dir(&self, rel: &str) -> bool {
        self.get(rel).map(|e| e.dir).unwrap_or(false)
    }
    fn children(&self, dir: &str) -> Vec<&Entry> {
        self.entries.iter().filter(|e| parent(&e.rel) == dir).collect()
    }
}

/// A build-helper or test binary (target/*/deps, build-script outputs, examples), not the port.
pub fn is_helper(path_parts: &[String]) -> bool {
    let parts: Vec<String> = path_parts.iter().map(|p| p.to_lowercase()).collect();
    if let Some(i) = parts.iter().position(|p| p == "target") {
        let after = &parts[i + 1..parts.len().saturating_sub(1).max(i + 1)];
        return after.iter().skip(1).any(|p| HELPER_DIRS.contains(&p.as_str())) || after.first().map(|p| HELPER_DIRS.contains(&p.as_str())).unwrap_or(false);
    }
    false
}

fn helper_rel(folder_parts: &[String], rel: &str) -> bool {
    let mut p = folder_parts.to_vec();
    p.extend(rel.split('/').map(String::from));
    is_helper(&p)
}

fn is_source_tree(t: &Tree) -> bool {
    SOURCE_MARKERS.iter().any(|m| t.exists(m))
}

/// Any program in target/release (then target/debug) that is not a build helper or a launcher: a
/// renamed layer built from source (its strings decide the family). Newest first.
fn built_any(t: &Tree, folder_parts: &[String]) -> Option<String> {
    for d in ["target/release", "target/debug"] {
        let mut exes: Vec<&Entry> = t.children(d).into_iter()
            .filter(|f| !f.dir && f.rel.to_lowercase().ends_with(".exe") && !helper_rel(folder_parts, &f.rel) && !is_launcher_name(&f.rel)).collect();
        exes.sort_by(|a, b| b.mtime.partial_cmp(&a.mtime).unwrap());
        if let Some(e) = exes.first() {
            return Some(e.rel.clone());
        }
    }
    None
}

/// The executable names the detectable profiles know (lower case).
pub fn known_exe_names(src: &Source) -> Vec<String> {
    detectable(src).map(|ps| ps.iter().flat_map(|p| strs(p.detect().get("exe_names"))).map(|n| n.to_lowercase()).collect()).unwrap_or_default()
}

/// A build beside a source tree (`../target/<profile>/x.exe`) among `entries`: a name a profile
/// knows first, then any program that is not a launcher; target/release before other profiles,
/// then the newest. The clue extractor reads only this one program.
pub fn pick_beside(entries: &[Entry], names: &[String]) -> Option<String> {
    let mut exes: Vec<&Entry> = entries.iter()
        .filter(|e| !e.dir && e.rel.to_lowercase().ends_with(".exe") && !is_launcher_name(&e.rel)).collect();
    let key = |e: &Entry| {
        let known = names.contains(&base(&e.rel).to_lowercase());
        let release = parent(&e.rel).to_lowercase().ends_with("/release");
        (known, release, e.mtime)
    };
    exes.sort_by(|a, b| key(b).partial_cmp(&key(a)).unwrap());
    exes.first().map(|e| e.rel.clone())
}

fn beside_build(c: &Clues, names: &[String]) -> Option<String> {
    pick_beside(&c.beside, names)
}

fn built_candidates(t: &Tree, names: &[String], folder_parts: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = vec![];
    for e in t.entries.iter().filter(|e| e.dir) {
        let parts: Vec<&str> = e.rel.split('/').collect();
        let ok = match parts.as_slice() {
            ["target", _] | ["target", _, _] | ["build"] | ["build", _] => true,
            [_, "target", _] => true,
            _ => false,
        };
        if ok {
            dirs.push(e.rel.clone());
        }
    }
    let mut out: Vec<&Entry> = vec![];
    for d in &dirs {
        for f in t.children(d) {
            if !f.dir && names.contains(&base(&f.rel).to_lowercase()) && !helper_rel(folder_parts, &f.rel) && !out.iter().any(|x| x.rel == f.rel) {
                out.push(f);
            }
        }
    }
    let key = |e: &Entry| {
        let parts: Vec<&str> = e.rel.split('/').collect();
        let n = parts.len();
        let rel_is = n >= 3 && parts[n - 2].eq_ignore_ascii_case("release") && parts[n - 3].eq_ignore_ascii_case("target");
        (rel_is, e.mtime)
    };
    out.sort_by(|a, b| key(b).partial_cmp(&key(a)).unwrap());
    out.into_iter().map(|e| e.rel.clone()).collect()
}

fn find_exe(t: &Tree, names: &[String], extra: &[String], folder_parts: &[String]) -> Option<String> {
    let lower: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let mut dirs = vec![String::new()];
    dirs.extend(extra.iter().cloned());
    for d in dirs {
        if let Some(f) = t.children(&d).into_iter().find(|f| !f.dir && lower.contains(&base(&f.rel).to_lowercase())) {
            return Some(f.rel.clone());
        }
    }
    built_candidates(t, &lower, folder_parts).into_iter().next()
}

// ---------------------------------------------------------------- release folders
// A release is an extracted archive or an installed folder, not a source tree: the port's exe can
// sit in a wrapper folder (VIctory-Fire-1.1/victory.exe), in bin/, runner/ or target/<profile>/,
// beside a launcher of its own (Foxhound.exe, VesperLauncher.exe) and under another name
// (MiniVI.exe, LinkoArts-VI.exe). Static only: names and strings (port of ports._release_exes).

pub const LAUNCHER_WORDS: [&str; 5] = ["launcher", "setup", "install", "updater", "uninst"];
pub const INSTALLER_WORDS: [&str; 2] = ["setup", "install"];
pub const ARCHIVE_SUFFIXES: [&str; 3] = [".zip", ".7z", ".rar"];
/// a port's switch interface: <P>_KEYS_FILE, <P>_DATA_DIR, ...
pub const LAYER_SUFFIXES: [&str; 5] = ["_KEYS_FILE", "_DATA_DIR", "_CACHE_DIR", "_HOME", "_KEYS"];
/// path parts of a release's layer exe: wrapper/bin/x.exe at most
pub const RELEASE_DEPTH: usize = 3;

fn stem_lower(name: &str) -> String {
    let n = base(name).to_lowercase();
    match n.rsplit_once('.') {
        Some((s, _)) => s.to_string(),
        None => n,
    }
}

/// A launcher, installer or updater by its file name: never taken for the port itself.
pub fn is_launcher_name(name: &str) -> bool {
    let s = stem_lower(name);
    LAUNCHER_WORDS.iter().any(|w| s.contains(w))
}

pub fn is_installer_name(name: &str) -> bool {
    let s = stem_lower(name);
    INSTALLER_WORDS.iter().any(|w| s.contains(w))
}

/// The executable carries a port's switch interface (<P>_KEYS_FILE, <P>_DATA_DIR, ...).
pub fn is_layer_like(x: &ExeClues) -> bool {
    !x.env_prefixes.is_empty() || x.found.iter().flatten().any(|s| LAYER_SUFFIXES.iter().any(|suf| s.ends_with(suf)))
}

/// The port executables of a release folder, best first: names a profile knows, then exes carrying
/// a port's switch strings; launchers, installers and build helpers are skipped; each group
/// shallower first, then a `release` folder before other ones (`target/release` before
/// `target/debug`), then by path (case-insensitive).
fn release_exes(c: &Clues, names: &[String], folder_parts: &[String], skip: Option<&str>) -> Vec<String> {
    let mut cands: Vec<&Entry> = c.entries.iter()
        .filter(|e| !e.dir && e.rel.to_lowercase().ends_with(".exe") && e.rel.split('/').count() <= RELEASE_DEPTH)
        .filter(|e| Some(e.rel.as_str()) != skip && !helper_rel(folder_parts, &e.rel) && !is_launcher_name(&e.rel))
        .collect();
    cands.sort_by_key(|e| (e.rel.split('/').count(), !base(parent(&e.rel)).eq_ignore_ascii_case("release"), e.rel.to_lowercase()));
    let named: Vec<String> = cands.iter().filter(|e| names.contains(&base(&e.rel).to_lowercase())).map(|e| e.rel.clone()).collect();
    let like = cands.iter()
        .filter(|e| !named.contains(&e.rel))
        .filter(|e| c.exes.get(&e.rel).map(|x| x.found.is_some() && is_layer_like(x)).unwrap_or(false))
        .map(|e| e.rel.clone());
    named.iter().cloned().chain(like).collect()
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(|a| a.as_array()).into_iter().flatten().map(py_str).collect()
}

fn source_points(det: &Value, src: &Tree, texts: &BTreeMap<String, String>) -> (i64, Vec<String>) {
    let (mut pts, mut ev) = (0i64, vec![]);
    for c in strs(det.get("cargo_crates")) {
        if src.is_file(&format!("crates/{c}/Cargo.toml")) {
            pts += 1;
            ev.push(format!("crate {c}"));
        }
    }
    for rel in strs(det.get("files")) {
        if src.exists(&rel) {
            pts += 1;
            ev.push(format!("has {rel}"));
        }
    }
    for rel in strs(det.get("absent_files")) {
        if src.exists(&rel) {
            pts -= 2;
            ev.push(format!("has {rel} (another lineage)"));
        }
    }
    let tree = src.is_file("Cargo.toml") || src.is_dir("crates");
    if tree {
        for rel in strs(det.get("lacks")) {
            if !src.exists(&rel) {
                pts += 1;
                ev.push(format!("source tree without {rel}"));
            }
        }
        // the source counterpart of exe_strings_required: a variant defined by one feature file
        for rel in strs(det.get("files_required")) {
            if !src.exists(&rel) {
                pts -= 3;
                ev.push(format!("source tree without {rel} (required by this profile)"));
            }
        }
    }
    for (name, marker) in det.get("text_markers").and_then(|v| v.as_object()).into_iter().flatten() {
        let m = py_str(marker);
        if src.is_file(name) && texts.get(name).map(|t| t.len() < 4 << 20 && t.contains(&m)).unwrap_or(false) {
            pts += 1;
            ev.push(format!("{name} mentions {m}"));
        }
    }
    (pts, ev)
}

struct Scored {
    total: i64,
    content: i64,
    priority: i64,
    profile: Profile,
    exe: Option<String>,
    ev: Vec<String>,
    missed: Vec<String>,
}

/// Support order when nothing tells profiles apart: the generic, best-supported profile first.
fn status_rank(status: &str) -> i64 {
    match status {
        "supported" => 4,
        "partial" => 3,
        "unverified" => 2,
        "stub" => 1,
        _ => 0,
    }
}

/// The evidence lines that point towards a profile, other than the executable's name.
fn positive_clues(ev: &[String]) -> BTreeSet<&str> {
    ev.iter()
        .map(|e| e.as_str())
        .filter(|e| {
            !e.starts_with("executable named ") && !e.starts_with("exe lacks ") && !e.contains("(against)")
                && !e.ends_with("(another lineage)") && !e.ends_with("(required by this profile)")
        })
        .collect()
}

/// Sorts the scored profiles best first (as layers._rank). A profile's detect priority counts only
/// when it has a positive clue that another profile of the same total lacks: with no
/// distinguishing clue the generic, best-supported profile wins (support status, then profile
/// order), never a fork profile by its priority alone.
fn rank(scored: &mut Vec<Scored>) {
    let keys: Vec<(i64, i64, i64)> = scored
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let mut prio = x.priority;
            let group: Vec<&Scored> = scored.iter().enumerate().filter(|(j, y)| *j != i && y.total == x.total).map(|(_, y)| y).collect();
            if prio != 0 && !group.is_empty() {
                let mine = positive_clues(&x.ev);
                let others: Vec<BTreeSet<&str>> = group.iter().map(|y| positive_clues(&y.ev)).collect();
                if !mine.iter().any(|c| others.iter().any(|o| !o.contains(c))) {
                    prio = 0;
                }
            }
            (x.total, prio, status_rank(&x.profile.status))
        })
        .collect();
    // Python's sorted(reverse=True) is stable: equal keys keep their order
    let mut idx: Vec<usize> = (0..scored.len()).collect();
    idx.sort_by(|&a, &b| keys[b].cmp(&keys[a]));
    let mut taken: Vec<Option<Scored>> = std::mem::take(scored).into_iter().map(Some).collect();
    *scored = idx.into_iter().map(|i| taken[i].take().unwrap()).collect();
}

fn score(p: &Profile, t: &Tree, exe: Option<String>, found: Option<&[String]>, src: &Tree, texts: &BTreeMap<String, String>, folder_parts: &[String]) -> Scored {
    let det = p.detect();
    let names = strs(det.get("exe_names"));
    let lower: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let exe = if exe.is_none() && !names.is_empty() { find_exe(t, &names, &strs(det.get("exe_dirs")), folder_parts) } else { exe };
    let (mut ev, mut missed, mut total, mut content) = (vec![], vec![], 0i64, 0i64);
    if let Some(e) = &exe {
        if lower.contains(&base(e).to_lowercase()) {
            total += 1;
            ev.push(format!("executable named {}", base(e)));
        }
    }
    if let Some(found) = found {
        for (s, w) in det.get("exe_strings").and_then(|v| v.as_object()).into_iter().flatten() {
            let w = w.as_i64().unwrap_or(0);
            if found.contains(s) {
                content += w;
                ev.push(format!("exe {} {s}", if w > 0 { "contains" } else { "contains (against)" }));
            } else if w > 0 {
                missed.push(format!("exe string {s}"));
            }
        }
        for s in strs(det.get("exe_strings_required")) {
            if !found.contains(&s) {
                content -= 3;
                ev.push(format!("exe lacks {s} (required by this profile)"));
            }
        }
    }
    let (pts, sev) = source_points(det, src, texts);
    content += pts;
    ev.extend(sev);
    Scored { total: total + content, content, priority: det.get("priority").and_then(|v| v.as_i64()).unwrap_or(0), profile: p.clone(), exe, ev, missed }
}

/// Enable a capability only when its evidence string is in the executable (when the profile names
/// one). `[setting_evidence]` does the same for a setting: a fork of the lineage whose executable
/// lacks the setting's switch has neither the setting nor its map rules (SETTINGS_UNCONTROLLED,
/// never faked). A `[[map]]` rule with `requires = "<string>"` counts only when the executable
/// contains the string: a fork without that switch does not offer the rule's values (a run asking
/// for them is refused), and a setting left with no rule at all is left to the port. Status keys:
/// `setting:<key>` and `requires:<string>`.
pub(crate) fn with_capability_evidence(p: &Profile, found: Option<&[String]>) -> (Profile, Map<String, Value>, Vec<String>) {
    let empty = Map::new();
    let req = p.data.get("capability_evidence").and_then(|v| v.as_object()).unwrap_or(&empty);
    let sreq = p.data.get("setting_evidence").and_then(|v| v.as_object()).unwrap_or(&empty);
    let rules: Vec<Value> = p.data.get("map").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let rreq: Vec<String> = rules.iter().filter_map(rule_requires).collect();
    if req.is_empty() && sreq.is_empty() && rreq.is_empty() {
        return (p.clone(), Map::new(), vec![]);
    }
    let (mut status, mut notes) = (Map::new(), vec![]);
    let mut caps = p.capabilities().as_object().cloned().unwrap_or_default();
    let orig = caps.clone();
    for (cap, s) in req {
        let s = py_str(s);
        match found {
            None => { status.insert(cap.clone(), json!("not checked")); }
            Some(f) if f.contains(&s) => { status.insert(cap.clone(), json!("found")); }
            Some(_) => {
                status.insert(cap.clone(), json!("missing"));
                if caps.get(cap).map(truthy).unwrap_or(false) {
                    caps.insert(cap.clone(), json!(""));
                    notes.push(format!("{cap} disabled: the executable does not contain {s}"));
                }
            }
        }
    }
    let listed: Vec<String> = strs(caps.get("settings"));
    let mut dropped: Vec<String> = vec![];
    for (key, s) in sreq {
        let s = py_str(s);
        let skey = format!("setting:{key}");
        match found {
            None => { status.insert(skey, json!("not checked")); }
            Some(f) if f.contains(&s) => { status.insert(skey, json!("found")); }
            Some(_) => {
                status.insert(skey, json!("missing"));
                if listed.contains(key) {
                    dropped.push(key.clone());
                    notes.push(format!("{key} left to the port (SETTINGS_UNCONTROLLED): the executable does not contain {s}"));
                }
            }
        }
    }
    let setting_of = |r: &Value| r.get("setting").map(py_str).unwrap_or_default();
    let mut kept: Vec<Value> = rules.iter().filter(|r| !dropped.contains(&setting_of(r))).cloned().collect();
    let mut missing_req: Vec<String> = vec![];
    for s in &rreq {
        let skey = format!("requires:{s}");
        match found {
            None => { status.insert(skey, json!("not checked")); }
            Some(f) if f.contains(s) => { status.insert(skey, json!("found")); }
            Some(_) => {
                status.insert(skey, json!("missing"));
                if !missing_req.contains(s) {
                    missing_req.push(s.clone());
                }
            }
        }
    }
    if !missing_req.is_empty() {
        let before = kept.clone();
        kept.retain(|r| !rule_requires(r).is_some_and(|s| missing_req.contains(&s)));
        for s in &missing_req {
            let mut keys: Vec<String> = vec![];
            for r in &before {
                if rule_requires(r).as_ref() == Some(s) && !keys.contains(&setting_of(r)) {
                    keys.push(setting_of(r));
                }
            }
            notes.push(format!("{}: the values that need {s} are not offered (the executable does not contain it)", keys.join(", ")));
        }
        for key in strs(caps.get("settings")) {
            if !dropped.contains(&key) && before.iter().any(|r| setting_of(r) == key) && !kept.iter().any(|r| setting_of(r) == key) {
                notes.push(format!("{key} left to the port (SETTINGS_UNCONTROLLED): no switch for it in the executable"));
                dropped.push(key);
            }
        }
    }
    if !dropped.is_empty() {
        caps.insert("settings".into(), json!(listed.iter().filter(|k| !dropped.contains(k)).collect::<Vec<_>>()));
    }
    // an upscaler of the [upscaling] table whose every rule is gone is not offered by this build
    let ups = p.data.get("upscaling").and_then(|u| u.get("upscalers")).and_then(|v| v.as_object()).cloned().unwrap_or_default();
    let gone: Vec<String> = ups.iter()
        .filter(|(u, modes)| modes.as_array().is_some_and(|m| !m.is_empty()) && kept.len() != rules.len()
            && rules.iter().any(|r| sets_upscaler(r, u)) && !kept.iter().any(|r| sets_upscaler(r, u)))
        .map(|(u, _)| u.clone()).collect();
    if !gone.is_empty() {
        notes.push(format!("upscaling: {} not offered by this build (no switch for it in the executable)", gone.join(", ")));
    }
    if caps == orig && kept.len() == rules.len() {
        return (p.clone(), status, notes);
    }
    let mut q = p.clone();
    q.data["capabilities"] = Value::Object(caps);
    if kept.len() != rules.len() {
        q.data["map"] = Value::Array(kept);
    }
    for u in &gone {
        q.data["upscaling"]["upscalers"][u.as_str()] = json!([]);
    }
    (q, status, notes)
}

/// A rule of the upscaler setting that applies when `upscaler` is asked for.
fn sets_upscaler(r: &Value, upscaler: &str) -> bool {
    let w = r.get("when").and_then(|w| w.get("upscaler"));
    r.get("setting").and_then(|v| v.as_str()) == Some("upscaler")
        && match w {
            Some(Value::String(s)) => s == upscaler,
            Some(Value::Array(a)) => a.iter().any(|x| x.as_str() == Some(upscaler)),
            _ => false,
        }
}

/// A `[[map]]` rule's `requires` string (empty counts as none).
fn rule_requires(r: &Value) -> Option<String> {
    r.get("requires").map(py_str).filter(|s| !s.is_empty())
}

/// Identify the port family from extracted clues. Static only.
pub fn detect(c: &Clues, src: &Source) -> Result<Detection> {
    let mut profiles = detectable(src)?;
    let all_names: Vec<String> = profiles.iter().flat_map(|p| strs(p.detect().get("exe_names"))).map(|n| n.to_lowercase()).collect();
    let unknown = get_profile("unknown", src)?;
    if !c.exists {
        let mut d = Detection::new(unknown, "missing");
        d.evidence = vec!["the path does not exist".into()];
        return Ok(d);
    }
    if c.is_file && ARCHIVE_SUFFIXES.iter().any(|s| c.name.to_lowercase().ends_with(s)) {
        let mut d = Detection::new(unknown, "archive");
        d.evidence = vec![format!("{} is an archive: nothing inside it is read", c.name)];
        return Ok(d);
    }
    let folder_parts: Vec<String> = c.folder.split(['/', '\\']).filter(|s| !s.is_empty()).map(String::from).collect();
    let t = Tree { entries: &c.entries };
    let (mut kind, mut suggestion, mut exe) = ("build".to_string(), None::<String>, None::<String>);
    let mut notes: Vec<String> = vec![];
    if c.is_file {
        exe = Some(c.name.clone());
        if helper_rel(&folder_parts, &c.name) {
            kind = "helper".into();
        }
    }
    let use_parent = (c.is_file || !is_source_tree(&t)) && c.source_up.is_some();
    let src_tree = if use_parent { Tree { entries: &c.source_entries } } else { Tree { entries: &c.entries } };
    if !c.is_file {
        let top: Vec<&Entry> = t.children("").into_iter().filter(|e| !e.dir && e.rel.to_lowercase().ends_with(".exe")).collect();
        let top_layer: Vec<&&Entry> = top.iter().filter(|e| all_names.contains(&e.rel.to_lowercase()) && !is_launcher_name(&e.rel)).collect();
        let release = if !top_layer.is_empty() || is_source_tree(&t) { vec![] } else { release_exes(c, &all_names, &folder_parts, None) };
        if let Some(e) = top_layer.first() {
            exe = Some(e.rel.clone());
        } else if is_source_tree(&t) {
            // a source tree with a built layer under target/release or target/debug (or build/): that build
            // is the port; "source code, not a build" only when nothing is built (coordinator, 2026-12-04)
            let built = built_candidates(&t, &all_names, &folder_parts).into_iter().next().or_else(|| built_any(&t, &folder_parts));
            let beside = if built.is_none() { beside_build(c, &all_names) } else { None };
            if let Some(b) = built {
                notes.push(format!("source folder: its build {b} is used"));
                exe = Some(b);
            } else if let Some(b) = beside {
                // `<layer>/src` built with its target folder beside it (the owner's port builds)
                notes.push(format!("source folder: its build {b} (the target folder beside the source tree) is used"));
                exe = Some(b);
            } else {
                kind = "source".into();
            }
        } else if let Some(first) = release.first() {
            // a release folder: the port in a wrapper folder, bin/, runner/ or target/<profile>/
            exe = Some(first.clone());
            if first.contains('/') {
                notes.push(format!("release layout: the port executable is {first}"));
            }
            if release.len() > 1 {
                notes.push(format!("several port executables: {}; {first} is used (choose the file itself for another)", release.join(", ")));
            }
        } else if let Some(e) = top.first() {
            exe = Some(e.rel.clone());
        } else {
            kind = "no-exe".into();
            suggestion = built_candidates(&t, &all_names, &folder_parts).into_iter().next();
        }
    }
    let xc = exe.as_ref().and_then(|e| c.exes.get(e));
    let readable = xc.map(|x| x.found.is_some()).unwrap_or(false);
    let mut found: Option<Vec<String>> = xc.and_then(|x| x.found.clone());
    let mut inferred: Option<Profile> = None;
    if let (Some(x), Some(e)) = (xc.filter(|_| readable), &exe) {
        let known: Vec<String> = profiles.iter().map(|p| p.data.get("prefix").map(py_str).unwrap_or_default().to_uppercase()).collect();
        // env_prefixes already requires <P>_DATA_DIR in the bytes
        if let Some(pf) = x.env_prefixes.iter().find(|p| !known.contains(p)) {
            if let Some(inf) = infer_fork(pf, base(e), src) {
                profiles.push(inf.clone());
                inferred = Some(inf);
            }
        }
        if found.is_none() {
            found = Some(vec![]);
        }
    }
    let found_ref = found.as_deref();
    // a renamed executable (MiniVI.exe, LinkoArts-VI.exe): no profile knows its name, but its strings
    // may be a known family's switch interface; then a profile needs content points of 3 or more
    let renamed_ok = exe.as_ref().is_some_and(|e| kind != "helper" && readable && inferred.is_none()
        && !all_names.contains(&base(e).to_lowercase()) && !is_launcher_name(e));
    let mut scored: Vec<Scored> = vec![];
    for p in &profiles {
        let names: Vec<String> = strs(p.detect().get("exe_names")).iter().map(|n| n.to_lowercase()).collect();
        let is_inf = inferred.as_ref().map(|i| i.id == p.id).unwrap_or(false);
        let mut renamed = false;
        if let Some(e) = &exe {
            if !names.is_empty() && !names.contains(&base(e).to_lowercase()) && !is_inf {
                if !renamed_ok {
                    continue; // another executable name: not this family's build
                }
                renamed = true;
            }
        }
        let pass_exe = exe.clone().filter(|e| names.is_empty() || renamed || names.contains(&base(e).to_lowercase()));
        let s = score(p, &t, pass_exe, found_ref, &src_tree, &c.texts, &folder_parts);
        if renamed && s.content < 3 {
            continue;
        }
        if s.exe.is_none() && !names.is_empty() && s.content < 3 {
            continue;
        }
        if s.total >= 1 && (s.exe.is_some() || s.content >= 3) {
            scored.push(s);
        }
    }
    rank(&mut scored);
    let mut d;
    if scored.is_empty() {
        let mut k = if ["source", "no-exe", "helper"].contains(&kind.as_str()) { kind.clone() } else if exe.is_some() { "unrelated".into() } else { "no-exe".into() };
        if k == "unrelated" && exe.as_deref().is_some_and(is_installer_name) {
            k = "installer".into();
        }
        if k == "unrelated" && c.is_file {
            // a launcher or another program picked by hand: point at the port beside it
            if let Some(b) = release_exes(c, &all_names, &folder_parts, exe.as_deref()).into_iter().next() {
                suggestion = Some(b);
            }
        }
        d = Detection::new(unknown, &k);
        d.exe = exe.clone();
        d.suggestion = suggestion.clone();
        d.evidence = vec!["no profile matched".into()];
        d.notes = notes.clone();
    } else {
        let top = &scored[0];
        let top_names: Vec<String> = strs(top.profile.detect().get("exe_names")).iter().map(|n| n.to_lowercase()).collect();
        let top_inf = inferred.as_ref().is_some_and(|i| i.id == top.profile.id);
        if let Some(pe) = top.exe.as_ref().filter(|pe| !top_names.is_empty() && !top_names.contains(&base(pe).to_lowercase()) && !top_inf) {
            notes.push(format!("renamed executable: {} (this family's is {}), identified by its strings", base(pe), top_names[0]));
        }
        let (p, cap_ev, cap_notes) = with_capability_evidence(&top.profile, found_ref);
        d = Detection::new(p.clone(), &kind);
        d.score = top.total;
        d.exe = top.exe.clone();
        d.evidence = top.ev.clone();
        d.content = top.content;
        d.missed = top.missed.clone();
        d.suggestion = suggestion.clone();
        d.capability_evidence = cap_ev;
        d.notes = notes.iter().cloned().chain(cap_notes).collect();
        d.inferred_prefix = if p.id.starts_with("inferred-") { p.data.get("prefix").map(py_str) } else { None };
        let close: Vec<&Scored> = scored[1..].iter().filter(|s| s.total >= top.total - 2).collect();
        d.alternatives = close.iter().map(|s| s.profile.id.clone()).collect();
        let need = p.detect().get("confident").and_then(|v| v.as_i64()).unwrap_or(CONFIDENT);
        if found_ref.is_none() {
            d.confidence = if top.content >= 3 { "low".into() } else { "name-only".into() };
            if exe.is_some() && !readable {
                d.notes.push("the executable could not be read (empty or too large): name and folder clues only".into());
            }
        } else if top.content <= 0 {
            d.confidence = "name-only".into();
        } else if top.content >= need && !scored[1..].iter().any(|s| s.content > top.content - MARGIN) {
            d.confidence = "high".into();
        } else {
            d.confidence = "low".into();
        }
        let against: Vec<String> = top.ev.iter().filter_map(|e| e.strip_prefix("exe contains (against) ").map(String::from)).collect();
        if (!close.is_empty() || !against.is_empty()) && d.confidence == "high" {
            d.confidence = "low".into();
        }
        if !close.is_empty() {
            d.notes.push(format!("conflicting clues: also looks like {}", close.iter().map(|s| s.profile.id.clone()).collect::<Vec<_>>().join(", ")));
        }
        if !against.is_empty() {
            d.notes.push(format!("conflicting clues: the executable also contains {}", against.join(", ")));
        }
        if kind == "build" {
            if let Some(pe) = &top.exe {
                let rt = strs(p.detect().get("runtime_files"));
                let dir = parent(pe);
                let here = |r: &String| {
                    let rel = if dir.is_empty() { r.clone() } else { format!("{dir}/{r}") };
                    t.exists(&rel) || c.beside.iter().any(|e| e.rel == rel)
                };
                let gone: Vec<String> = rt.into_iter().filter(|r| !here(r)).collect();
                if !gone.is_empty() {
                    d.kind = "incomplete".into();
                    d.notes.push(format!("incomplete build: missing {}", gone.join(", ")));
                }
            }
        }
    }
    if let Some(x) = d.exe.as_ref().and_then(|e| c.exes.get(e)).filter(|x| x.found.is_some()) {
        if x.bytes > 0 {
            d.exe_info.insert("bytes".into(), json!(x.bytes));
        }
        if let Some(p) = x.pdb.as_ref().filter(|s| !s.is_empty()) {
            d.exe_info.insert("pdb".into(), json!(p));
        }
        if let Some(v) = x.version_resource.as_ref().filter(|v| truthy(v)) {
            d.exe_info.insert("version_resource".into(), v.clone());
        }
    }
    if let Some(g) = &c.git {
        let mut st = Map::new();
        st.insert("commit".into(), json!(g.commit));
        st.insert("ref".into(), json!(g.ref_));
        let exe_entry = d.exe.as_ref().and_then(|e| t.get(e).or_else(|| c.beside.iter().find(|b| &b.rel == e)));
        if let (Some(e), Some(moved)) = (exe_entry, g.moved_s) {
            if e.mtime < moved {
                d.notes.push("the source tree's HEAD moved after this executable was built: the executable is probably not that commit".into());
                st.insert("exe_older_than_head".into(), json!(true));
            } else {
                // built after HEAD last moved: the executable can be attributed to that commit
                st.insert("exe_newer_than_head".into(), json!(true));
            }
        }
        d.version.insert("source_tree".into(), Value::Object(st));
    }
    if let Some(v) = &c.package_version {
        d.version.insert("package_version".into(), json!(v));
    }
    Ok(d)
}

/// Host facts the indicator checks against a profile's [requires].
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Host {
    /// "windows", "linux", ...
    pub platform: String,
    /// "nvidia" | "amd" | "intel"; empty when unknown
    pub gpu_vendors: Vec<String>,
    /// The tool can capture the game's present events here (an elevated session or a member of
    /// Performance Log Users): a port without a per-frame log still gets per-frame times, measured
    /// by the tool. false: unknown or refused.
    #[serde(default)]
    pub present_capture: bool,
}

pub fn host_problems(p: &Profile, host: &Host) -> Vec<String> {
    let req = p.data.get("requires").filter(|v| v.is_object()).cloned().unwrap_or(json!({}));
    let msg = req.get("message").filter(|m| truthy(m)).map(py_str);
    let mut out: Vec<String> = vec![];
    let os = strs(req.get("os"));
    if !os.is_empty() && !os.contains(&host.platform) {
        out.push(msg.clone().unwrap_or_else(|| format!("needs {}", os.join(" or "))));
    }
    let gv = strs(req.get("gpu_vendor"));
    if !gv.is_empty() && !host.gpu_vendors.is_empty() && !host.gpu_vendors.iter().any(|v| gv.contains(v)) {
        out.push(msg.unwrap_or_else(|| format!("needs an {} GPU", gv.join(" or ").to_uppercase())));
    }
    let mut seen = vec![];
    out.retain(|x| if seen.contains(x) { false } else { seen.push(x.clone()); true });
    out
}

/// The launcher's coloured indicator: green OK, amber PARTIAL, red UNSUPPORTED, with reasons.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Support {
    pub level: String,
    pub color: String,
    pub word: String,
    pub profile: String,
    pub title: String,
    pub reasons: Vec<String>,
    pub suggestion: Option<String>,
    pub details: Vec<String>,
}

/// The amber reason of a port without a per-frame log on a host where the tool may not capture
/// present events.
pub const NO_PRESENT_CAPTURE: &str = "Bench can't measure frame times for this port: Windows only lets elevated programs or members of Performance Log Users read present events (frame times will be 5 s averages)";

/// The amber reason of a port that takes the key file only through a lower-case variable
/// (`[launch] keys_taken_log`: Arbor-mix's locked releases, 1.0.15).
pub const KEY_FILE_LOWER_CASE: &str = "key file through a lower-case variable: Bench presses A on the title screen when the build's log shows it took the file, else press A yourself";

/// `exe_sha256`: the executable's hash when the profile lists verified builds (None: not hashed).
pub fn support(d: &Detection, host: &Host, folder_display: &str, exe_sha256: Option<&str>) -> Support {
    let p = &d.profile;
    let (mut red, mut amber): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let sugg = d.suggestion.as_ref().map(|s| if folder_display.is_empty() { s.clone() } else { format!("{folder_display}/{s}") });
    match d.kind.as_str() {
        "missing" => red.push("the path does not exist".into()),
        // only when nothing is built under the folder (a built layer there is picked instead)
        "source" => red.push(format!("This is source code, not a build: pick the built exe (usually target\\release\\{}) or a release folder. To build it, see the port's README.",
            strs(p.detect().get("exe_names")).first().cloned().unwrap_or_else(|| "<name>.exe".into()))),
        "helper" => red.push("this executable is a build helper or test binary, not the port".into()),
        "incomplete" => red.push(d.notes.iter().find(|n| n.starts_with("incomplete build")).cloned().unwrap_or_else(|| "incomplete build".into())),
        "no-exe" => red.push(format!("no port executable in this folder{}", sugg.as_ref().map(|s| format!(": use {s} instead")).unwrap_or_default())),
        "archive" => red.push("this is an archive: extract it, then choose the extracted folder".into()),
        "installer" => red.push(format!("this is an installer, not the port{}: install it, then choose the installed folder",
            d.exe.as_ref().map(|e| format!(" ({})", base(e))).unwrap_or_default())),
        k if k == "unrelated" || p.status == "fallback" => red.push(format!("not a known port{}{}",
            d.exe.as_ref().map(|e| format!(" ({})", base(e))).unwrap_or_default(),
            sugg.as_ref().map(|s| format!(": use {s} instead")).unwrap_or_default())),
        _ => {}
    }
    if p.status == "unsupported" {
        red.push(p.data.get("reason").map(py_str).unwrap_or_else(|| "this port cannot reach gameplay".into()));
    } else if p.status == "stub" || (p.status != "fallback" && !p.launchable()) {
        let todo = p.data.get("todo").filter(|t| truthy(t)).map(|t| format!(": {}", py_str(t))).unwrap_or_default();
        red.push(format!("recognised, but the tool cannot drive it yet{todo}"));
    }
    red.extend(host_problems(p, host));
    // a verified camera pin is a precondition of every run (owner, 2026-12-05: "no, refuse such runs")
    if red.is_empty() && !p.has("camera_pin") {
        red.push("cannot pin the camera: GTAVI-Bench measures only with a pinned camera (CAMERA_NOT_PINNED)".into());
    }
    if red.is_empty() {
        if p.status == "unverified" || p.status == "generic" {
            amber.push(format!("{} profile: never validated by this tool", p.status));
        }
        if p.status == "partial" {
            amber.push("partial support".into());
        }
        if d.overridden {
            amber.push("profile chosen by hand".into());
        }
        if d.confidence == "name-only" {
            amber.push("identified by its file name only".into());
        } else if d.confidence == "low" {
            amber.push("low-confidence detection".into());
        }
        amber.extend(d.notes.iter().filter(|n| n.starts_with("conflicting clues")).cloned());
        if d.notes.iter().any(|n| n.starts_with("renamed executable")) {
            amber.push(format!("renamed executable ({}): identified by its strings, not its name", d.exe.as_deref().map(base).unwrap_or("?")));
        }
        if let Some(pf) = &d.inferred_prefix {
            amber.push(format!("untested fork ({pf}_* switches) inferred from its strings"));
        }
        let ver = strs(p.detect().get("verified_sha256"));
        if !ver.is_empty() && d.exe.is_some() && !exe_sha256.map(|h| ver.iter().any(|v| v == h)).unwrap_or(false) {
            amber.push("untested build of this port".into());
        }
        // no per-frame log: the tool measures frame times from the game's present events when this
        // account may capture them; only without that are they the port's approximate 5 s averages
        let fl = p.cap("frame_log").map(truthy).unwrap_or(false);
        if !fl && !host.present_capture && p.cap("frame_log_summary").map(truthy).unwrap_or(false) {
            amber.push(NO_PRESENT_CAPTURE.into());
        }
        if !p.has("key_file_input") {
            // a port whose own automation presses A (`[launch] self_title_press`) needs nobody to
            // press: no reason at all (owner, 2026-12-06: that warning removed)
            if !p.data.pointer("/launch/self_title_press").map(truthy).unwrap_or(false) {
                amber.push("no key file: press A on the title screen yourself".into());
            }
        } else if p.data.pointer("/launch/keys_taken_log").map(truthy).unwrap_or(false) {
            // 1.0.15: Arbor-mix's locked releases take it through a lower-case variable only
            amber.push(KEY_FILE_LOWER_CASE.into());
        }
        if save_env(p).is_none() && p.status != "generic" {
            amber.push("can't place the benchmark save: this port's save folder switch is unknown".into());
        }
    }
    let level = if !red.is_empty() { "unsupported" } else if !amber.is_empty() { "partial" } else { "ok" };
    let mut reasons: Vec<String> = vec![];
    for r in if red.is_empty() { amber } else { red } {
        if !reasons.contains(&r) {
            reasons.push(r);
        }
    }
    let mut details = capability_lines(p);
    details.extend(d.notes.iter().filter(|n| n.contains(" disabled: ")).cloned());
    Support {
        level: level.into(),
        color: match level { "ok" => "green", "partial" => "amber", _ => "red" }.into(),
        word: match level { "ok" => "OK", "partial" => "PARTIAL", _ => "UNSUPPORTED" }.into(),
        profile: p.id.clone(),
        title: p.title.clone(),
        reasons,
        suggestion: sugg,
        details,
    }
}

#[cfg(test)]
mod release_tests {
    //! Layouts of published releases (2026-12-04), as synthetic clues: no real binaries.
    use super::*;

    const PLAY: &[&str] = &["VICTORY_KEYS_FILE", "VICTORY_HOME", "victory-settings.txt", "Log: ", "VICTORY_DATA_DIR", "VICTORY_CACHE_DIR"];
    const ENV: &[&str] = &["VICTORY_KEYS", "VICTORY_OUTPUT", "VICTORY_DATA_DIR"];
    const NONE: &[&str] = &[];

    /// `files`: (rel path, strings found, env prefixes); `pick`: a file chosen by hand, else the folder.
    fn clues(folder: &str, files: &[(&str, &[&str], &[&str])], pick: Option<&str>) -> Clues {
        let mut c = Clues { exists: true, folder: folder.into(), ..Default::default() };
        let mut dirs: Vec<String> = vec![];
        for (rel, found, pf) in files {
            let mut acc = String::new();
            for part in rel.split('/').collect::<Vec<_>>().split_last().unwrap().1 {
                acc = if acc.is_empty() { part.to_string() } else { format!("{acc}/{part}") };
                if !dirs.contains(&acc) {
                    dirs.push(acc.clone());
                }
            }
            c.entries.push(Entry { rel: rel.to_string(), dir: false, mtime: 0.0 });
            if rel.to_lowercase().ends_with(".exe") {
                c.exes.insert(rel.to_string(), ExeClues {
                    found: Some(found.iter().map(|s| s.to_string()).collect()),
                    env_prefixes: pf.iter().map(|s| s.to_string()).collect(),
                    bytes: 1000,
                    ..Default::default()
                });
            }
        }
        c.entries.extend(dirs.into_iter().map(|d| Entry { rel: d, dir: true, mtime: 0.0 }));
        if let Some(p) = pick {
            c.is_file = true;
            c.name = p.into();
        }
        c
    }

    fn host() -> Host {
        Host { platform: "windows".into(), gpu_vendors: vec!["nvidia".into()], present_capture: true }
    }

    fn det(c: &Clues) -> Detection {
        detect(c, &Source::embedded()).unwrap()
    }

    #[test]
    fn layer_in_a_wrapper_bin_or_target_folder() {
        let d = det(&clues("C:/r/fire", &[("VIctory-Fire-1.1/victory.exe", PLAY, &["VICTORY"]), ("VIctory-Fire-1.1/fire/fire-version.txt", NONE, NONE)], None));
        assert_eq!((d.kind.as_str(), d.exe.as_deref(), d.profile.id.as_str()), ("build", Some("VIctory-Fire-1.1/victory.exe"), "victory-menu"));
        assert!(d.notes.iter().any(|n| n.starts_with("release layout: the port executable is VIctory-Fire-1.1/victory.exe")), "{:?}", d.notes);
        let d = det(&clues("C:/r/pw", &[("Project-Wanted/bin/victory.exe", ENV, NONE)], None));
        assert_eq!((d.exe.as_deref(), d.profile.id.as_str()), (Some("Project-Wanted/bin/victory.exe"), "victory-env"));
        // a release zip with target/release/, not a source tree
        let d = det(&clues("C:/r/cf", &[("target/release/victory.exe", ENV, NONE)], None));
        assert_eq!((d.kind.as_str(), d.exe.as_deref()), ("build", Some("target/release/victory.exe")));
    }

    #[test]
    fn launcher_beside_the_layer_is_skipped() {
        let d = det(&clues("C:/r/m", &[("momsbisburi/momsbisburi.exe", NONE, NONE), ("momsbisburi/victory.exe", ENV, NONE)], None));
        assert_eq!(d.exe.as_deref(), Some("momsbisburi/victory.exe"));
        let d = det(&clues("C:/r/v", &[("VesperLauncher.exe", NONE, NONE), ("vesper/vesper.exe", &["VESPER_CACHE_DIR"], NONE)], None));
        assert_eq!(d.exe.as_deref(), Some("vesper/vesper.exe"));
        // a launcher for other ports: no port here
        let d = det(&clues("C:/r/x", &[("XSEmuLauncher/bin/XSEmuLauncher.exe", &["VICTORY_DATA_DIR", "DARNER_DATA_DIR"], NONE)], None));
        assert_eq!(d.kind, "no-exe");
        // the launcher picked by hand: red, and the port beside it is named
        let d = det(&clues("C:/r/f", &[("Foxhound.exe", NONE, NONE), ("victory.exe", ENV, NONE)], Some("Foxhound.exe")));
        assert_eq!((d.kind.as_str(), d.suggestion.as_deref()), ("unrelated", Some("victory.exe")));
        let s = support(&d, &host(), "C:/r/f", None);
        assert_eq!(s.level, "unsupported");
        assert!(s.reasons[0].contains("use C:/r/f/victory.exe instead"), "{:?}", s.reasons);
    }

    #[test]
    fn a_layer_without_a_frame_log_is_supported_where_bench_can_capture_presents() {
        let d = det(&clues("C:/r/fire", &[("victory.exe", PLAY, &["VICTORY"])], None));
        assert_eq!((d.profile.id.as_str(), d.profile.status.as_str()), ("victory-menu", "supported"));
        let s = support(&d, &host(), "C:/r/fire", None);
        assert_eq!((s.level.as_str(), s.reasons.len()), ("ok", 0), "{:?}", s.reasons);
        let no = Host { present_capture: false, ..host() };
        let s = support(&d, &no, "C:/r/fire", None);
        assert_eq!((s.level.as_str(), s.reasons.clone()), ("partial", vec![NO_PRESENT_CAPTURE.to_string()]));
    }

    #[test]
    fn renamed_exe_is_identified_by_its_strings() {
        let d = det(&clues("C:/r/a", &[("CustomVI.exe", PLAY, &["VICTORY"])], Some("CustomVI.exe")));
        assert_eq!((d.profile.id.as_str(), d.exe.as_deref()), ("victory-menu", Some("CustomVI.exe")));
        let s = support(&d, &host(), "C:/r/a", None);
        assert_eq!(s.level, "partial");
        assert!(s.reasons.iter().any(|r| r.starts_with("renamed executable (CustomVI.exe)")), "{:?}", s.reasons);
        // MiniVI has its own profile (MiniVI.exe + minivi-play- log prefix)
        let minivi: &[&str] = &["VICTORY_KEYS_FILE", "VICTORY_MENU_FILE", "VICTORY_HOME", "victory-settings.txt", "Log: ", "minivi-play-", "VICTORY_NAN_SCRUB"];
        let d = det(&clues("C:/r/m", &[("MiniVI.exe", minivi, &["VICTORY"])], Some("MiniVI.exe")));
        assert_eq!((d.profile.id.as_str(), d.exe.as_deref()), ("minivi", Some("MiniVI.exe")));
        let s = support(&d, &host(), "C:/r/m", None);
        assert_eq!((s.level.as_str(), s.reasons.len()), ("ok", 0), "{:?}", s.reasons);
        let darner: &[&str] = &["DARNER_KEYS_FILE", "DARNER_DATA_DIR", "darner-settings.txt", "DARNER_BENCH_CSV", "Log: "];
        let d = det(&clues("C:/r/b/runner", &[("LinkoArts-VI.exe", darner, &["DARNER"])], Some("LinkoArts-VI.exe")));
        assert_eq!(d.profile.id, "darner");
        let d = det(&clues("C:/r/b", &[("runner/LinkoArts-VI.exe", darner, &["DARNER"])], None));
        assert_eq!((d.profile.id.as_str(), d.exe.as_deref()), ("darner", Some("runner/LinkoArts-VI.exe")));
        // strings that are nobody's interface: still unrelated
        assert_eq!(det(&clues("C:/r/c", &[("notes.exe", NONE, NONE)], Some("notes.exe"))).kind, "unrelated");
    }

    /// CNF's larp release (2026-12-05, read statically): bin/larp.exe beside launch.ps1, dlss/ and fsr/;
    /// LARP_* switches, the timed pad script LARP_INPUT_SCRIPT and no key file (adapters/larp.toml).
    #[test]
    fn larp_release_is_its_own_profile_and_presses_a_through_its_pad_script() {
        let s: &[&str] = &["LARP_CACHE_DIR", "LARP_DATA_DIR", "LARP_INPUT_SCRIPT", "larp-image-", "LARP_UPSCALER_SCALE"];
        let files: &[(&str, &[&str], &[&str])] = &[("larp/bin/larp.exe", s, &["LARP"]), ("larp/bin/launch.ps1", NONE, NONE),
            ("larp/bin/dlss/nvngx_dlss.dll", NONE, NONE), ("larp/bin/fsr/amd_fidelityfx_upscaler_dx12.dll", NONE, NONE)];
        let d = det(&clues("C:/Users/Alex/Downloads", files, None));
        assert_eq!((d.profile.id.as_str(), d.exe.as_deref(), d.confidence.as_str()), ("larp", Some("larp/bin/larp.exe"), "high"), "{:?}", d.evidence);
        assert!(d.inferred_prefix.is_none());
        let d = det(&clues("C:/Users/Alex/larp/bin", &[("larp.exe", s, &["LARP"]), ("launch.ps1", NONE, NONE)], Some("larp.exe")));
        assert_eq!((d.profile.id.as_str(), d.profile.status.as_str()), ("larp", "unverified"));
        assert!(d.profile.launchable() && !d.profile.has("key_file_input") && d.profile.has("camera_pin"));
        let sup = support(&d, &host(), "C:/Users/Alex/larp/bin", None);
        // partial for its unverified profile only: its own pad script presses A, which is no reason
        // (owner, 2026-12-06: the "presses A itself" warning removed), and nobody is told to press A
        assert_eq!(sup.level, "partial", "{:?}", sup.reasons);
        assert_eq!(sup.reasons, vec!["unverified profile: never validated by this tool".to_string()], "{:?}", sup.reasons);
        let ex = crate::layers::launch_extras(&d.profile, &crate::layers::LaunchPaths { layer_exe: "C:/Users/Alex/larp/bin/larp.exe",
            game_exe: "G/game.exe", run_dir: "R", cache_dir: "C", save_dir: Some("S"), home_dir: Some("H") });
        let (path, text) = &ex.write_files[0];
        assert_eq!(path, "R/input-script.txt");
        assert!(text.lines().any(|l| l == "10s press A") && text.lines().any(|l| l == "1800s press A"), "{text}");
        assert!(ex.play_log_is_stdout && ex.scrub_env == vec!["LARP_".to_string()]);
        let plan = crate::layers::launch_plan(&d.profile, &indexmap::IndexMap::new(), &crate::layers::LaunchPaths { layer_exe: "C:/Users/Alex/larp/bin/larp.exe",
            game_exe: "G/game.exe", run_dir: "R", cache_dir: "C", save_dir: Some("S"), home_dir: Some("H") }, None);
        // 1.0.19: `-- -skipToIIS` after the mapped switches (none here), as larp's release launcher passes it
        assert_eq!(plan.argv, vec!["C:/Users/Alex/larp/bin/larp.exe", "run", "G/game.exe", "--execute", "--", "-skipToIIS"]);
        // MiniVI v2.0 (larp-based MiniVI.exe): matches minivi-v2 rather than v1 minivi (victory.toml)
        let mv2: &[&str] = &["minivi-play-", "LARP_CACHE_DIR", "LARP_DATA_DIR", "LARP_INPUT_SCRIPT", "LARP_HW_RT", "larp-image-", "LARP_UPSCALER_SCALE"];
        let dmv2 = det(&clues("C:/r/mv2", &[("MiniVI.exe", mv2, &["LARP"])], Some("MiniVI.exe")));
        assert_eq!((dmv2.profile.id.as_str(), dmv2.profile.status.as_str()), ("minivi-v2", "unverified"));
        assert!(dmv2.profile.launchable() && dmv2.profile.cap("settings").and_then(|v| v.as_array()).is_some_and(|a| a.iter().any(|k| k.as_str() == Some("ray_tracing"))));
        // MiniXS (renamed from MiniVI at v2.1.0): MiniXS.exe + minixs-play- + LARP_CACHE_DIR + LARP_HW_RT
        let mxs: &[&str] = &["minixs-play-", "LARP_CACHE_DIR", "LARP_DATA_DIR", "LARP_INPUT_SCRIPT", "LARP_HW_RT", "larp-image-", "LARP_UPSCALER_SCALE"];
        let dmxs = det(&clues("C:/r/mxs", &[("MiniXS.exe", mxs, &["LARP"])], Some("MiniXS.exe")));
        assert_eq!((dmxs.profile.id.as_str(), dmxs.profile.status.as_str()), ("minixs", "unverified"));
        assert!(dmxs.profile.launchable() && dmxs.profile.cap("settings").and_then(|v| v.as_array()).is_some_and(|a| a.iter().any(|k| k.as_str() == Some("ray_tracing"))));
        // `{layer}` with backslashes only on Windows: LoadLibraryExW joins it (LOAD_WITH_ALTERED_SEARCH_PATH)
        let fsr = if cfg!(windows) { r"C:\Users\Alex\larp\bin\fsr" } else { "C:/Users/Alex/larp/bin\\fsr" };
        assert_eq!(plan.env["LARP_FSR_PATH"], fsr);
        assert_eq!(plan.env["LARP_INPUT_SCRIPT"], "R/input-script.txt");
        // switches added after the plan (--port-env through a set flag, the pre-warm's) go before the tail
        let mut argv = plan.argv.clone();
        let tail = crate::layers::take_argv_tail(&d.profile, &mut argv);
        assert_eq!(tail, vec!["--", "-skipToIIS"]);
        argv.extend(["--set".to_string(), "LARP_X=1".to_string()]);
        argv.extend(tail);
        assert_eq!(&argv[4..], ["--set", "LARP_X=1", "--", "-skipToIIS"]);
        // an argv override (the generic profile's list) gets no tail, and nothing is taken off it
        let over = vec!["{layer_exe}".to_string(), "go".to_string()];
        let plan = crate::layers::launch_plan(&d.profile, &indexmap::IndexMap::new(), &crate::layers::LaunchPaths { layer_exe: "L/larp.exe",
            game_exe: "G/game.exe", run_dir: "R", cache_dir: "C", save_dir: Some("S"), home_dir: Some("H") }, Some(&over));
        assert_eq!(plan.argv, vec!["L/larp.exe", "go"]);
        let mut argv = plan.argv.clone();
        assert!(crate::layers::take_argv_tail(&d.profile, &mut argv).is_empty() && argv == plan.argv);
    }

    /// What Arbor-mix's exe carries of the needles (0Arbor0/Arbor-mix 350fbe0, read from source):
    /// the `play` front-end with a per-frame log, and VICTORY_LOCKED (read by every build).
    const ARBOR: &[&str] = &["Log: ", "VICTORY_BENCH_CSV", "VICTORY_BVH_BUILDER", "VICTORY_CACHE_DIR", "VICTORY_DATA_DIR", "VICTORY_DLSS",
        "VICTORY_DLSS_MODE", "VICTORY_FIDELITYFX_DIR", "VICTORY_FRAMEGEN", "VICTORY_FSR_FRAMEGEN", "VICTORY_FULLSCREEN", "VICTORY_HOME",
        "VICTORY_KEYS", "VICTORY_KEYS_FILE", "VICTORY_MENU_FILE", "VICTORY_STREAMLINE_DIR", "victory-settings.txt", "VICTORY_LOCKED"];
    /// ... and what only its locked release builds (`--features arbor-fps` / `arbor-pw`) print.
    const LOCKED: &[&str] = &["a locked build; it plays the profile", "is a locked build: it only plays"];

    /// The report of 2026-12-05: a user ran `arbor-mix-fps.exe` and Bench never pressed A. The
    /// release is a locked build: its `play` drops `--set` and the upper-case VICTORY_* switches.
    /// Renamed or not, it is that profile. 1.0.15: its key file goes through the lower-case
    /// `victory_KEYS_FILE` (the lock clears only upper-case names); the launcher says Bench presses
    /// A when the build's log shows it took the file, else the user does.
    #[test]
    fn arbor_mix_locked_release_gets_the_key_file_in_lower_case_renamed_or_not() {
        let s: Vec<&str> = ARBOR.iter().chain(LOCKED).copied().collect();
        for name in ["arbor-mix-fps.exe", "Arbor-mix-pw.exe", "my-port.exe", "victory.exe"] {
            let d = det(&clues("C:/Users/Alex/game", &[(name, &s, &["VICTORY"]), ("game_scarlett_master.exe", NONE, NONE)], Some(name)));
            assert_eq!((d.profile.id.as_str(), d.exe.as_deref()), ("victory-locked", Some(name)), "{name}: {:?}", d.evidence);
            assert!(d.profile.has("key_file_input") && !d.profile.has("frame_log") && !d.profile.supports_setting("upscaler"), "{name}");
            assert_eq!(d.capability_evidence["key_file_input"], "found", "{name}");
            assert!(d.profile.cap("key_file_input").map(crate::pyfmt::py_str).unwrap_or_default().starts_with("victory_KEYS_FILE"), "{name}");
            assert_eq!(d.confidence, "high", "{name}: {:?}", d.notes);
            let sup = support(&d, &host(), "C:/Users/Alex/game", None);
            assert_eq!(sup.level, "partial");
            assert!(sup.reasons.iter().any(|r| r == KEY_FILE_LOWER_CASE), "{:?}", sup.reasons);
            assert!(!sup.reasons.iter().any(|r| r == "no key file: press A on the title screen yourself"), "{:?}", sup.reasons);
            // Bench's own camera pin needs none of the port's switches (owner, 2026-12-05)
            assert!(d.profile.has("camera_pin") && d.profile.has("clock_pin"), "{name}");
            assert!(!sup.reasons.iter().any(|r| r.contains("cannot pin the camera")), "{:?}", sup.reasons);
        }
        // the folder chosen, not the file: the port beside the game is found by its strings
        let d = det(&clues("C:/Users/Alex/game", &[("game_scarlett_master.exe", NONE, NONE), ("Arbor-mix-fps.exe", &s, &["VICTORY"])], None));
        assert_eq!((d.profile.id.as_str(), d.exe.as_deref()), ("victory-locked", Some("Arbor-mix-fps.exe")));
    }

    /// Any VIctory-family `play` build that has the key file, renamed or not, gets the key-file
    /// title press: an Arbor-mix build from source (not locked) is the reference profile.
    #[test]
    fn a_renamed_victory_family_exe_with_a_key_file_gets_the_key_file_press() {
        for name in ["victory.exe", "arbor-mix.exe", "Some Port 2.exe"] {
            let d = det(&clues("C:/Users/Alex/p", &[(name, ARBOR, &["VICTORY"])], Some(name)));
            assert_eq!(d.profile.id, "victory", "{name}: {:?}", d.evidence);
            assert!(d.profile.has("key_file_input"), "{name}");
            assert_eq!(d.capability_evidence["key_file_input"], "found");
            let sup = support(&d, &host(), "C:/Users/Alex/p", None);
            assert!(!sup.reasons.iter().any(|r| r.contains("press A")), "{:?}", sup.reasons);
        }
        let d = det(&clues("C:/Users/Alex/m", &[("Renamed.exe", PLAY, &["VICTORY"])], Some("Renamed.exe")));
        assert_eq!(d.profile.id, "victory-menu");
        assert!(d.profile.has("key_file_input"));
    }

    #[test]
    fn installers_and_archives_say_what_to_do() {
        let d = det(&clues("C:/r", &[("Mandy-Setup-v1.0.1.exe", NONE, NONE)], Some("Mandy-Setup-v1.0.1.exe")));
        assert_eq!(d.kind, "installer");
        assert!(support(&d, &host(), "C:/r", None).reasons[0].contains("install it"));
        let d = det(&clues("C:/r", &[("layer.zip", NONE, NONE)], Some("layer.zip")));
        assert_eq!((d.kind.as_str(), d.exe.as_deref()), ("archive", None));
        assert!(support(&d, &host(), "C:/r", None).reasons[0].contains("extract it"));
        assert!(is_launcher_name("VesperLauncher.exe") && is_launcher_name("x-UNINSTALL.EXE") && !is_launcher_name("victory.exe"));
    }

    #[test]
    fn bogdy_release_is_the_env_lineage() {
        let s: &[&str] = &["VICTORY_KEYS_FILE", "VICTORY_HOME", "victory-settings.txt", "VICTORY_DATA_DIR", "VICTORY_CACHE_DIR"];
        let d = det(&clues("C:/r/bogdy", &[("victory-amd.exe", s, &["VICTORY"])], Some("victory-amd.exe")));
        assert_eq!(d.profile.id, "victory-bogdy");
        assert!(d.profile.launchable());
        assert_eq!(d.profile.data["launch"]["argv"][1], "run");
    }
}

#[cfg(test)]
mod layercompat_tests {
    //! Source builds beside their tree and settings gated on the executable's strings (layercompat,
    //! 2026-12-04), as synthetic clues: no real binaries.
    use super::*;

    fn exe(found: &[&str]) -> ExeClues {
        ExeClues { found: Some(found.iter().map(|s| s.to_string()).collect()), bytes: 1000, ..Default::default() }
    }

    fn entry(rel: &str, dir: bool, mtime: f64) -> Entry {
        Entry { rel: rel.into(), dir, mtime }
    }

    /// A Darner source tree with nothing built inside and its build in ../target/release.
    fn darner_src(beside: &[(&str, f64)]) -> Clues {
        let mut c = Clues { exists: true, folder: "C:/owner/darner/src".into(), ..Default::default() };
        for (rel, dir) in [("Cargo.toml", false), ("crates", true), ("crates/darner-gpu", true), ("crates/darner-gpu/Cargo.toml", false),
                           ("crates/darner-hle", true), ("crates/darner-hle/Cargo.toml", false), ("crates/darner-loader", true),
                           ("crates/darner-loader/Cargo.toml", false), ("apps", true), ("apps/darner", true), ("apps/darner/src", true),
                           ("apps/darner/src/play.rs", false), ("darner.example.toml", false)] {
            c.entries.push(entry(rel, dir, 0.0));
        }
        let strings = ["DARNER_KEYS_FILE", "DARNER_DATA_DIR", "DARNER_HOME", "darner-settings.txt", "DARNER_BENCH_CSV", "Log: "];
        for (rel, mt) in beside {
            c.beside.push(entry(rel, false, *mt));
            c.exes.insert(rel.to_string(), exe(&strings));
        }
        c
    }

    #[test]
    fn source_folder_uses_the_build_beside_it() {
        let d = detect(&darner_src(&[("../target/release/darner.exe", 10.0), ("../target/release/xtask.exe", 20.0)]), &Source::embedded()).unwrap();
        assert_eq!((d.kind.as_str(), d.exe.as_deref(), d.profile.id.as_str()), ("build", Some("../target/release/darner.exe"), "darner"));
        assert!(d.notes.iter().any(|n| n.contains("the target folder beside the source tree")), "{:?}", d.notes);
        assert_eq!(d.confidence, "high");
        // nothing beside: still source code, not a build
        let d = detect(&darner_src(&[]), &Source::embedded()).unwrap();
        assert_eq!((d.kind.as_str(), d.exe.as_deref()), ("source", None));
    }

    #[test]
    fn beside_pick_prefers_known_names_then_release_then_newest() {
        let names = vec!["darner.exe".to_string()];
        let e = |r: &str, t: f64| entry(r, false, t);
        assert_eq!(pick_beside(&[e("../target/release/xtask.exe", 9.0), e("../target/debug/darner.exe", 1.0)], &names).as_deref(),
                   Some("../target/debug/darner.exe"));
        assert_eq!(pick_beside(&[e("../target/debug/darner.exe", 9.0), e("../target/release/darner.exe", 1.0)], &names).as_deref(),
                   Some("../target/release/darner.exe"));
        assert_eq!(pick_beside(&[e("../target/release/Launcher.exe", 9.0)], &names), None);
    }

    fn gated() -> Profile {
        Profile { id: "t".into(), version: "1".into(), status: "partial".into(), title: "t".into(), file: "t.toml".into(),
            data: json!({
                "capabilities": {"settings": ["console_profile", "upscaler", "upscaler_mode"]},
                "setting_evidence": {"upscaler": "VICTORY_DLSS", "upscaler_mode": "VICTORY_DLSS_MODE"},
                "map": [{"setting": "console_profile", "channel": "cli", "key": "--console", "value": "series-x"},
                        {"setting": "upscaler", "channel": "env", "key": "VICTORY_DLSS", "value": "1"},
                        {"setting": "upscaler_mode", "channel": "env", "key": "VICTORY_DLSS_MODE", "value": "quality"}]}) }
    }

    #[test]
    fn a_setting_counts_only_when_the_exe_has_its_switch() {
        let p = gated();
        let found = vec!["VICTORY_DLSS".to_string()];
        let (q, status, notes) = with_capability_evidence(&p, Some(&found));
        assert!(q.supports_setting("upscaler") && !q.supports_setting("upscaler_mode"));
        assert_eq!(status["setting:upscaler"], "found");
        assert_eq!(status["setting:upscaler_mode"], "missing");
        assert!(notes.iter().any(|n| n.starts_with("upscaler_mode left to the port")), "{notes:?}");
        let rules = q.data["map"].as_array().unwrap();
        assert!(rules.iter().all(|r| r["setting"] != "upscaler_mode") && rules.len() == 2);
        // the mapping then reports it uncontrolled, never applied
        let mut s = indexmap::IndexMap::new();
        s.insert("upscaler_mode".to_string(), json!("quality"));
        let m = crate::layers::map_settings(&q, &s);
        assert_eq!(m.uncontrolled, vec!["upscaler_mode".to_string()]);
        // not checked (no readable exe): the profile is kept as written
        let (q, status, _) = with_capability_evidence(&p, None);
        assert!(q.supports_setting("upscaler_mode"));
        assert_eq!(status["setting:upscaler"], "not checked");
        // the switch strings are looked for in executables
        assert!(all_needles(&[p]).contains(&"VICTORY_DLSS_MODE".to_string()));
    }

    fn settings(pairs: &[(&str, &str)]) -> indexmap::IndexMap<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), json!(v))).collect()
    }

    #[test]
    fn a_rule_counts_only_when_the_exe_has_its_switch() {
        // the env lineage: the root project (no DLSS, no BVH builder) against an IVlime-like build
        let base = crate::layers::load_profiles(&Source::embedded()).unwrap()["victory-base"].clone();
        let dlss = settings(&[("console_profile", "series-x"), ("upscaler", "dlss"), ("upscaler_mode", "quality"),
                              ("framegen", "off"), ("ray_tracing", "off"), ("window_mode", "windowed")]);
        let root_found = vec!["VICTORY_DATA_DIR".to_string()];
        let (root, status, notes) = with_capability_evidence(&base, Some(&root_found));
        assert_eq!(status["requires:VICTORY_DLSS_MODE"], "missing");
        let m = crate::layers::map_settings(&root, &dlss);
        assert!(m.unsupported.iter().any(|u| u == "upscaler=dlss: no mapping rule matched"), "{:?}", m.unsupported);
        assert!(m.channels.get("env").is_none_or(|e| e.is_empty()), "nothing is set the root project does not read: {:?}", m.channels);
        assert_eq!(root.data["upscaling"]["upscalers"]["dlss"], json!([]));
        assert!(notes.iter().any(|n| n.starts_with("upscaling: dlss not offered by this build")), "{notes:?}");
        let rt = crate::layers::map_settings(&root, &settings(&[("ray_tracing", "software")]));
        assert!(rt.unsupported.iter().any(|u| u == "ray_tracing=software: no mapping rule matched"));
        let found: Vec<String> = ["VICTORY_DLSS", "VICTORY_DLSS_MODE", "VICTORY_FRAMEGEN", "VICTORY_BVH_BUILDER"].iter().map(|s| s.to_string()).collect();
        let (iv, _, _) = with_capability_evidence(&base, Some(&found));
        let m = crate::layers::map_settings(&iv, &dlss);
        assert!(m.unsupported.is_empty(), "{:?}", m.unsupported);
        let env: Vec<(String, Value)> = m.channels["env"].iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(env, vec![("VICTORY_DLSS".into(), json!("1")), ("VICTORY_DLSS_MODE".into(), json!("quality")), ("VICTORY_FRAMEGEN".into(), json!("0"))]);
        // source only: kept as written
        let (q, status, _) = with_capability_evidence(&base, None);
        assert_eq!(q.data, base.data);
        assert_eq!(status["requires:VICTORY_FULLSCREEN"], "not checked");
    }
}
