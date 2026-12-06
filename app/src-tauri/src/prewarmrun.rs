// SPDX-License-Identifier: GPL-3.0-or-later
//! The runner's side of the shader pre-warm (docs/DESIGN.md, "Shader pre-warm"): the plan made at
//! the start of a run (seed source, warm-up decision), the seed copy, the preload watch on the
//! layer's console output, the pre-launch commands of `run --execute` layers and the cache
//! registry. The decisions themselves are bench-core's (`bench_core::prewarm`).

use bench_core::{layers, prewarm};
use bench_win::winproc;
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The tool's list of the cache folders its runs used (`<tool home>/cache/cache-registry.json`):
/// where a cold cache looks for a seed, besides its sibling folders and `[prewarm] seed_from`.
pub(crate) const REGISTRY: &str = "cache-registry.json";

struct SeedPlan {
    from: PathBuf,
    files: Vec<String>,
    shaders: bool,
    record: Value,
}

/// What the pre-warm does for one run (both passes).
pub(crate) struct Plan {
    /// the profile's `[prewarm]` (or, opted in, `[prewarm.full]`) spec; the launch's own is
    /// [`Plan::spec`], chosen by [`Plan::settle`]
    base: prewarm::Spec,
    /// `requires_exe_string` found in the port executable (or none asked)
    base_gate_ok: bool,
    /// the profile's `[prewarm.used]` spec (none with the opt-in) and its gate
    used: Option<(prewarm::Spec, bool)>,
    /// the launch's choice ([`Plan::settle`]): (take `used`, the `path` record)
    chosen: Mutex<Option<(bool, Value)>>,
    /// B: why the warm-up pass can be skipped (None: it cannot). Recorded in the plan record only:
    /// Run never schedules a warm-up pass by itself any more (owner, 2026-12-04)
    #[allow(dead_code)]
    pub skip_warmup_why: Option<String>,
    /// the plan record (event `prewarm-plan`, run.json `prewarm.plan`)
    pub record: Value,
    pub registry: PathBuf,
    /// the port executable's 64-hex tokens (the translator id), for the stamp
    pub translator_tokens: Option<Vec<String>>,
    seed: Mutex<Option<SeedPlan>>,
    seed_result: Mutex<Option<Value>>,
}

fn cfg_dirs(v: &Value) -> Vec<PathBuf> {
    let one = |s: &str| {
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        PathBuf::from(s.replace("%LOCALAPPDATA%", &local).replace("{localappdata}", &local))
    };
    match v {
        Value::String(s) if !s.trim().is_empty() => vec![one(s.trim())],
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).filter(|s| !s.trim().is_empty()).map(|s| one(s.trim())).collect(),
        _ => vec![],
    }
}

/// A folder and the folders right inside it that carry a GTAVI-Bench stamp.
fn stamped_under(dir: &Path, out: &mut Vec<PathBuf>) {
    if dir.join(bench_win::shadercache::STAMP).is_file() {
        out.push(dir.to_path_buf());
    }
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() && p.join(bench_win::shadercache::STAMP).is_file() {
            out.push(p);
        }
    }
}

fn registry_dirs(registry: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(registry).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["caches"].as_array().cloned()).into_iter().flatten()
        .filter_map(|c| c["dir"].as_str().map(PathBuf::from)).collect()
}

/// Records `cache_dir` in the registry (newest first, at most 64 entries).
pub(crate) fn register(registry: &Path, cache_dir: &Path, profile: &str, when_utc: &str) {
    let mut list: Vec<Value> = std::fs::read_to_string(registry).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["caches"].as_array().cloned()).unwrap_or_default();
    let me = cache_dir.to_string_lossy().into_owned();
    list.retain(|c| !c["dir"].as_str().is_some_and(|d| d.eq_ignore_ascii_case(&me)));
    list.insert(0, json!({"dir": me, "profile": profile, "used_utc": when_utc}));
    list.truncate(64);
    if let Some(d) = registry.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(registry, serde_json::to_string_pretty(&json!({"schema": "gtavi-bench/cache-registry/1", "caches": list})).unwrap_or_default());
}

/// The user's own layer data folders (%LOCALAPPDATA%\victory, revictory, leonida,
/// GTAVI-owner-layers and the profile's own prefix folder): never a seed source, never named by a
/// launch ([`owner_data_named`]).
pub(crate) fn owner_roots(profile: &layers::Profile) -> Vec<String> {
    let Ok(local) = std::env::var("LOCALAPPDATA") else { return vec![] };
    let mut names = vec!["victory".to_string(), "revictory".into(), "leonida".into(), "GTAVI-owner-layers".into()];
    if let Some(p) = profile.data.get("prefix").and_then(|v| v.as_str()).filter(|p| !p.is_empty()) {
        names.push(p.to_lowercase());
    }
    names.into_iter().map(|n| Path::new(&local).join(n).to_string_lossy().into_owned()).collect()
}

/// The launch variables (and "the start folder") that name the user's own layer data: a value
/// under one of [`owner_roots`] or in a `gtavi-owner-layers` folder. Exempt: the upscaler runtime
/// the profile names (`[launch.runtime] env`; NVIDIA's DLSS files, AMD's, Intel's: only loaded),
/// `[launch] read_only_env` (a folder of the port's own program files, only loaded from: larp's
/// LARP_FSR_PATH), and NVIDIA SDK/Streamline folders. Empty: nothing of the user's is named.
/// The plan refuses the run otherwise (runner::plan_run, the CLI plan's isolation line).
pub(crate) fn owner_data_named(profile: &layers::Profile, env: &indexmap::IndexMap<String, String>, cwd: Option<&str>) -> Vec<String> {
    owner_data_named_in(profile, env, cwd, &owner_roots(profile))
}

fn owner_data_named_in(profile: &layers::Profile, env: &indexmap::IndexMap<String, String>, cwd: Option<&str>, roots: &[String]) -> Vec<String> {
    let norm = |v: &str| format!("{}\\", v.replace('/', "\\").trim_end_matches('\\').to_lowercase());
    let roots: Vec<String> = roots.iter().map(|r| norm(r)).collect();
    let names = |v: &str| {
        let v = norm(v);
        let runtime = v.contains("\\nvidia-sdk\\") || v.contains("\\streamline\\");
        !runtime && (roots.iter().any(|r| v.starts_with(r)) || v.contains("\\gtavi-owner-layers\\"))
    };
    let runtime_env = profile.data.pointer("/launch/runtime/env").and_then(|v| v.as_str()).unwrap_or("");
    let read_only: Vec<&str> = profile.data.pointer("/launch/read_only_env").and_then(|v| v.as_array()).into_iter().flatten()
        .filter_map(|v| v.as_str()).collect();
    env.iter()
        .filter(|(k, _)| (runtime_env.is_empty() || !k.eq_ignore_ascii_case(runtime_env)) && !read_only.iter().any(|r| r.eq_ignore_ascii_case(k)))
        .filter(|(_, v)| names(v)).map(|(k, _)| k.clone())
        .chain(cwd.filter(|c| names(c)).map(|_| "the start folder".to_string()))
        .collect()
}

/// The translator of a cache folder against this executable (F), "unknown" for a port whose
/// cache is not the VIctory family's.
pub(crate) fn translator_of(profile: &layers::Profile, exe_tokens: Option<&[String]>, cache_translator: Option<&str>, stamp: Option<&Value>) -> &'static str {
    if profile.data.pointer("/shader_cache/kind").and_then(|v| v.as_str()) != Some("victory-pipelines") {
        return "unknown";
    }
    let stamp_tokens: Option<Vec<String>> = stamp.and_then(|s| s.get("translator_tokens")).and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect());
    prewarm::translator_match(cache_translator, stamp_tokens.as_deref(), exe_tokens)
}

/// The retired full preload (1.0.13, owner 2026-12-05: "for all layers: never build all shaders"):
/// a config's `[prewarm] full_preload = true` (or an old saved launcher setting) is read and ignored;
/// the plan line saying so, None when nothing asks for it.
pub(crate) fn full_preload_retired_line(cfg: &Value, setting: bool) -> Option<String> {
    (setting || cfg["prewarm"]["full_preload"].as_bool() == Some(true)).then(|| {
        "[prewarm] full_preload is retired (1.0.13): read and ignored; no port builds its whole pipeline book through Bench, \
         the in-game warm-up route makes the pipelines it uses".to_string()
    })
}

/// The marks folder of a port whose own full preload Bench skips by writing its preload mark
/// before each launch (`[shader_cache] write_preload_mark`, Arbor-mix's locked builds: 1.0.13), in
/// Bench's home for this port (`home`). None for every other profile.
pub(crate) fn port_mark_dir(profile: &layers::Profile, home: &Path) -> Option<PathBuf> {
    let sc = profile.data.get("shader_cache")?;
    if sc.get("write_preload_mark").and_then(|v| v.as_bool()) != Some(true) || sc.get("preload_mark_key").and_then(|v| v.as_str()) != Some("exe-title-book") {
        return None;
    }
    let marks = sc.get("preload_marks").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty())?;
    let mut vals = IndexMap::new();
    vals.insert("home".to_string(), home.to_string_lossy().into_owned());
    Some(PathBuf::from(layers::expand(marks, &vals)))
}

/// Before a real launch (never a plan): writes the port's preload mark in Bench's home so its full
/// preload is skipped ([`port_mark_dir`]); the user's own caches and homes are never written
/// ([`owner_roots`]). The event to record (None: the profile has no such mark).
pub(crate) fn skip_port_preload(profile: &layers::Profile, home: &Path, layer_exe: &Path, game_exe: &Path, cache_dir: &Path, when_utc: &str) -> Option<Value> {
    let dir = port_mark_dir(profile, home)?;
    let forbidden: Vec<PathBuf> = owner_roots(profile).into_iter().map(PathBuf::from).collect();
    Some(match bench_win::shadercache::write_arbor_preload_mark(&dir, layer_exe, game_exe, cache_dir, &forbidden, when_utc) {
        Ok(w) => json!({"event": "port-preload-skipped", "ok": true, "mark": w.mark.to_string_lossy(), "before": w.before, "written": w.written,
                        "book_bytes": w.book_bytes,
                        "note": "the port's own preload of its whole pipeline book is skipped (its mark in Bench's home); the warm-up route makes the pipelines it uses"}),
        Err(e) => json!({"event": "port-preload-skipped", "ok": false, "error": e,
                         "warning": "the port's preload mark could not be written: it may preload its whole pipeline book before its window (processor limit on)"}),
    })
}

/// Why no other GTAVI-Bench cache is copied when `[prewarm] seed = false`.
pub(crate) const SEED_OFF: &str = "[prewarm] seed = false in config.toml: no copy from another GTAVI-Bench cache";

/// `[prewarm] seed` (1.0.25; default true; a value that is not a boolean keeps the default): may a
/// cache that is not warm be seeded from another GTAVI-Bench cache of the same profile (its sibling
/// caches, the home's cache registry, `[prewarm] seed_from`). Not the user's own play cache
/// (`[prewarm] play_seed`).
pub(crate) fn seed_enabled(cfg: &Value) -> bool {
    cfg.pointer("/prewarm/seed").and_then(Value::as_bool).unwrap_or(true)
}

/// The plan, or None when the profile has no `[prewarm]` table or `[prewarm] enabled = false`.
/// `full_preload`: the retired opt-in, ignored ([`full_preload_retired_line`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan(cfg: &Value, tool_home: &Path, profile: &layers::Profile, layer_exe: &Path, game_exe: &Path, croot: &Path, cache_dir: &Path,
                   cache_state: &str, full_preload: bool) -> Option<Plan> {
    let spec = prewarm::Spec::from_profile_with(&profile.data, full_preload)?;
    let pc = &cfg["prewarm"];
    if pc["enabled"].as_bool() == Some(false) {
        return None;
    }
    let gate_of = |s: &prewarm::Spec| match &s.requires_exe_string {
        Some(t) => {
            let found = bench_win::shadercache::exe_contains(layer_exe, t).unwrap_or(false);
            (found, json!({"text": t, "found": found}))
        }
        None => (true, Value::Null),
    };
    let (gate_ok, gate) = gate_of(&spec);
    // the port's own preload of the used list only, for a cache whose list is long enough
    let used = prewarm::Spec::used_from_profile(&profile.data).map(|u| {
        let g = if u.requires_exe_string == spec.requires_exe_string { gate_ok } else { gate_of(&u).0 };
        (u, g)
    });
    // `preload_max_s` is retired (owner, 2026-12-04: shader warm-up never gives up): a config that
    // still sets it is read and ignored
    let registry = tool_home.join("cache").join(REGISTRY);
    let exe_tokens = bench_win::shadercache::exe_hex64_tokens(layer_exe);
    let kind_victory = profile.data.pointer("/shader_cache/kind").and_then(|v| v.as_str()) == Some("victory-pipelines");
    let cold = cache_state != "warm";
    // something precompiles before the game: the port's own preload (with its text), the
    // explicit switch, or the commands
    let preloads = gate_ok && (!spec.commands.is_empty() || spec.mode != prewarm::Mode::Commands);
    let mut rec = json!({"mode": spec.mode, "full_preload": {"asked": full_preload, "available": false, "used": false, "retired": "1.0.13: never"},
                         "used_preload": {"available": spec.used_available, "min": used.as_ref().map(|u| u.0.used_min), "gate_ok": used.as_ref().map(|u| u.1)},
                         "gate": gate, "gate_ok": gate_ok, "cache_state": cache_state, "preload_max_s": Value::Null,
                         "seed": Value::Null, "skip_warmup": Value::Null, "path": Value::Null});
    let mut seed = None;
    let mut skip_warmup_why = None;
    if cold && spec.seed && preloads {
        // `[prewarm] seed = false` (1.0.25; default true): no copy from another GTAVI-Bench cache
        // (sibling caches, the home's cache registry, `seed_from`); the user's own play cache
        // (`play_seed`) is another key and keeps its meaning
        let bench_seed = seed_enabled(cfg);
        let mut dirs: Vec<PathBuf> = vec![];
        if bench_seed {
            stamped_under(croot, &mut dirs);
            for d in registry_dirs(&registry) {
                stamped_under(&d, &mut dirs);
            }
            for d in cfg_dirs(&pc["seed_from"]) {
                stamped_under(&d, &mut dirs);
            }
        }
        let mut seen = std::collections::HashSet::new();
        dirs.retain(|d| seen.insert(d.to_string_lossy().to_lowercase()));
        let cands: Vec<prewarm::Candidate> = dirs.iter().map(|d| bench_win::shadercache::seed_candidate(d)).collect();
        let target = prewarm::Target {
            dir: cache_dir.to_string_lossy().into_owned(),
            profile: profile.id.clone(),
            has_book: cache_dir.join(prewarm::PIPELINES).join(prewarm::BOOK).is_file(),
            owner_roots: owner_roots(profile),
        };
        let (chosen, mut choice) = if bench_seed {
            prewarm::choose_seed(&target, &cands)
        } else {
            (None, json!({"chosen": null, "why": SEED_OFF}))
        };
        if let Some(i) = chosen {
            let c = &cands[i];
            let tr = if kind_victory { translator_of(profile, exe_tokens.as_deref(), c.translator.as_deref(), c.stamp.as_ref()) } else { "unknown" };
            let (files, shaders) = prewarm::seed_files(c, &spec, tr);
            choice["translator_match"] = json!(tr);
            choice["files"] = json!(files);
            choice["shaders"] = json!(shaders);
            // B: a list written by a run that finished the route covers it (`[prewarm] skip_warmup`:
            // "route" by default, "always", "never")
            let mode = pc["skip_warmup"].as_str().unwrap_or("route");
            let game_sha = crate::maps::game_exe_sha256(game_exe);
            let book = c.stamp.as_ref().and_then(|s| s.get("book")).cloned().unwrap_or(Value::Null);
            let (covers, why) = prewarm::covers_route(&book, game_sha.as_deref());
            choice["covers_route"] = json!({"covers": covers, "why": why});
            skip_warmup_why = match mode {
                "never" => None,
                "always" => Some(format!("seeded from {} ([prewarm] skip_warmup = \"always\"; {why})", c.dir)),
                _ => covers.then(|| format!("seeded from {}, {why}", c.dir)),
            };
            let record = prewarm::seed_record(c, &files, shaders, "");
            seed = Some(SeedPlan { from: PathBuf::from(&c.dir), files, shaders, record });
        }
        // a play seed of the list only (another port build) whose used list covers the route: the
        // layer precompiles from it before the game, as from a Bench seed (B)
        if skip_warmup_why.is_none() && pc["skip_warmup"].as_str() != Some("never") {
            let st = bench_win::shadercache::read_stamp(cache_dir);
            if let Some(ps) = bench_core::playseed::only_seeded(st.as_ref()).filter(|p| p["what"] == "book" && p["route"]["covered"] == true) {
                skip_warmup_why = Some(format!("copied from your play cache ({}), {}", ps["source"].as_str().unwrap_or("?"),
                                               ps["route"]["why"].as_str().unwrap_or("its used list covers the route")));
            }
        }
        rec["seed"] = choice;
    } else {
        let why = if !cold {
            "the shader cache is warm"
        } else if !preloads {
            "nothing precompiles for this port build: no seed"
        } else {
            "seeding is off for this profile"
        };
        rec["seed"] = json!({"chosen": null, "why": why});
    }
    rec["skip_warmup"] = json!(skip_warmup_why);
    Some(Plan { base: spec, base_gate_ok: gate_ok, used, chosen: Mutex::new(None), skip_warmup_why, record: rec, registry,
                translator_tokens: exe_tokens.filter(|_| kind_victory), seed: Mutex::new(seed), seed_result: Mutex::new(None) })
}

/// What a run's seed would copy (1.0.17: said in the plan before Run, not found out in the run).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SeedPreview {
    pub from: String,
    /// files and bytes not in the cache yet (what the copy would write now)
    pub files: u64,
    pub bytes: u64,
    /// the seed brings the pipeline book (`pipelines/known-pipelines.bin`)
    pub brings_book: bool,
    /// lines of the used list it brings (0: none)
    pub used_lines: u64,
    /// when the seed's cache was written (its stamp), when known
    pub written_utc: Option<String>,
}

impl SeedPreview {
    /// The cache facts after the seed: what the launch's choice then reads.
    pub(crate) fn facts_after(&self, now: &prewarm::CacheFacts) -> prewarm::CacheFacts {
        prewarm::CacheFacts { book: now.book || self.brings_book, used_lines: now.used_lines.max(self.used_lines), made_pipelines: now.made_pipelines }
    }

    /// The plan's line: "seed (Warm shaders and run only; Run anyway copies nothing): before the game,
    /// copies about 25,774 files (1.25 GB) from <dir> (another GTAVI-Bench cache of this profile,
    /// written 2026-12-04T16:39:48Z) into this cache; it brings a pipeline book, so `warm --used`
    /// then runs before the game".
    pub(crate) fn line(&self, base: &prewarm::Spec) -> String {
        let book_cmds: Vec<String> = base.commands.iter().filter(|c| c.needs_book).map(|c| format!("`{}`", c.args.join(" "))).collect();
        let then = if self.brings_book && !book_cmds.is_empty() {
            format!("; it brings a pipeline book, so {} then runs before the game", book_cmds.join(", "))
        } else if self.brings_book {
            "; it brings a pipeline book".into()
        } else {
            String::new()
        };
        format!("seed (Warm shaders and run only; Run anyway copies nothing): before the game, copies about {} files ({}) from {} (another GTAVI-Bench cache of this profile{}) into this cache{then} \
                 ([prewarm] seed = false in config.toml turns this copy off)",
                thousands(self.files), size_words(self.bytes), self.from,
                self.written_utc.as_deref().map(|w| format!(", written {w}")).unwrap_or_default())
    }
}

/// The launcher's form of a seed preview (`ShaderCacheCheck.seed`).
pub(crate) fn seed_offer(sp: &SeedPreview, base: &prewarm::Spec) -> crate::dto::SeedOffer {
    let then: Vec<String> = base.commands.iter().filter(|c| c.needs_book).map(|c| format!("`{}`", c.args.join(" "))).collect();
    crate::dto::SeedOffer { from: sp.from.clone(), files: sp.files, bytes: sp.bytes,
                            then: (sp.brings_book && !then.is_empty()).then(|| then.join(", ")), line: sp.line(base) }
}

/// 25774 -> "25,774".
pub(crate) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Bytes in words: "1.25 GB", "37 MB" (decimal units, at least 1 MB).
pub(crate) fn size_words(b: u64) -> String {
    if b >= 1_000_000_000 { format!("{:.2} GB", b as f64 / 1e9) } else { format!("{} MB", (b as f64 / 1e6).round().max(1.0)) }
}

/// What the cache holds for the launch's choice (bench_core::prewarm::choose_path): its book, its
/// used list and whether compiled pipelines are there (the VIctory family's `needs_pipelines`).
pub(crate) fn cache_facts(cache_dir: &Path) -> prewarm::CacheFacts {
    let v = bench_win::shadercache::victory_pipelines(cache_dir, prewarm::PIPELINES, prewarm::BOOK, "host-pipelines.bin");
    prewarm::CacheFacts { book: v.book_bytes.is_some(), used_lines: bench_win::shadercache::early_lines(cache_dir), made_pipelines: v.compiled_bytes > 0 }
}

impl Plan {
    /// Copies the seed (once per run, before the first pass). The record says what was copied, from
    /// where and how long it took; `ok: false` when the copy failed.
    pub(crate) fn do_seed(&self, cache_dir: &Path, when_utc: &str) -> Option<Value> {
        let s = self.seed.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        let mut record = s.record.clone();
        record["seeded_utc"] = json!(when_utc);
        let r = match bench_win::shadercache::copy_seed(&s.from, cache_dir, &s.files, s.shaders, &record) {
            Ok(c) => json!({"event": "prewarm-seed", "ok": true, "from": s.from.to_string_lossy(), "files": s.files, "shaders": s.shaders,
                            "copied_files": c.files, "copied_bytes": c.bytes, "seconds": (c.seconds * 10.0).round() / 10.0}),
            Err(e) => json!({"event": "prewarm-seed", "ok": false, "from": s.from.to_string_lossy(), "error": e.to_string()}),
        };
        *self.seed_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(r.clone());
        Some(r)
    }

    pub(crate) fn seed_result(&self) -> Option<Value> {
        self.seed_result.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// What the seed would copy into `cache_dir` now (read only), or None without a seed.
    pub(crate) fn seed_preview(&self, cache_dir: &Path) -> Option<SeedPreview> {
        let g = self.seed.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.as_ref()?;
        let size = bench_win::shadercache::seed_size(&s.from, cache_dir, &s.files, s.shaders);
        let rel = |f: &str| format!("{}/{f}", prewarm::PIPELINES);
        let has = |f: &str| s.files.iter().any(|x| x.replace('\\', "/") == rel(f));
        let used_lines = if has(prewarm::EARLY) {
            std::fs::read_to_string(s.from.join(prewarm::PIPELINES).join(prewarm::EARLY)).map(|t| t.lines().filter(|l| !l.trim().is_empty()).count() as u64).unwrap_or(0)
        } else {
            0
        };
        Some(SeedPreview { from: s.from.to_string_lossy().into_owned(), files: size.files, bytes: size.bytes, brings_book: has(prewarm::BOOK), used_lines,
                           written_utc: self.record["seed"]["written_utc"].as_str().map(String::from) })
    }

    /// Where the cache's list came from (`seeded_from` of the stamp's `book` block).
    pub(crate) fn seeded_from(&self) -> Option<String> {
        self.seed_result().filter(|r| r["ok"] == true).and_then(|r| r["from"].as_str().map(String::from))
    }

    /// Chooses this launch's spec from what the cache holds now (after the seed): the
    /// `[prewarm.used]` one when its used list is long enough, else the base
    /// (bench_core::prewarm::choose_path). Returns the `path` record (also in [`Plan::record_now`]).
    pub(crate) fn settle(&self, facts: &prewarm::CacheFacts, cache_warm: bool) -> Value {
        let used = self.used.as_ref().filter(|u| u.1).map(|u| &u.0);
        let (take, mut rec) = prewarm::choose_path(&self.base, used, facts, cache_warm);
        if self.used.as_ref().is_some_and(|u| !u.1) {
            rec["used_gate"] = json!("the port executable lacks the text the used preload needs");
        }
        *self.chosen.lock().unwrap_or_else(|e| e.into_inner()) = Some((take, rec.clone()));
        rec
    }

    fn take_used(&self) -> bool {
        self.chosen.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|c| c.0) && self.used.is_some()
    }

    /// The spec of this launch: the base until [`Plan::settle`] chose the used one.
    pub(crate) fn spec(&self) -> &prewarm::Spec {
        match (&self.used, self.take_used()) {
            (Some(u), true) => &u.0,
            _ => &self.base,
        }
    }

    /// `requires_exe_string` of [`Plan::spec`] found in the port executable (or none asked).
    pub(crate) fn gate_ok(&self) -> bool {
        match (&self.used, self.take_used()) {
            (Some(u), true) => u.1,
            _ => self.base_gate_ok,
        }
    }

    /// The plan record with the launch's `path` (event `prewarm-plan`).
    pub(crate) fn record_now(&self) -> Value {
        let mut r = self.record.clone();
        if let Some((_, p)) = self.chosen.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            r["path"] = p.clone();
        }
        r
    }

    /// How many of this launch's pre-launch commands will run: those that need no pipeline book,
    /// or whose book is in the cache (1.0.17: with no `shaders` command, a cold cache without a
    /// book runs none, and the plan and the time left count no precompile step).
    pub(crate) fn commands_to_run(&self, cache_dir: &Path) -> usize {
        let book = cache_dir.join(prewarm::PIPELINES).join(prewarm::BOOK).is_file();
        self.spec().commands.iter().filter(|c| !c.needs_book || book).count()
    }

    /// The port preloads during this launch's start (its own preload or the explicit switch).
    pub(crate) fn preload_expected(&self, cache_warm: bool) -> bool {
        !cache_warm && self.gate_ok() && self.spec().mode != prewarm::Mode::Commands
    }
}

/// Follows a growing console file (the run folder's stdout.txt) line by line into a
/// [`prewarm::PreloadWatch`].
pub(crate) struct Tail {
    path: PathBuf,
    pos: u64,
    part: String,
    pub watch: prewarm::PreloadWatch,
    /// The cache's `pipelines/warm-done.txt` (one line per pipeline made, appended by the port's
    /// pipeline processes): read from where it was when the watch began, newlines counted.
    done_file: Option<PathBuf>,
    done_pos: u64,
    done_lines: u64,
    /// The port's newest non-blank line, cleaned ([`bench_core::prewarm::console_line`]), and
    /// when it came (caller's clock): "The port says: ..." while the run waits for the window.
    pub latest: String,
    pub latest_s: Option<f64>,
}

/// The pipelines made so far are appended here by the VIctory family's `warm` (one line each).
pub(crate) const WARM_DONE: &str = "warm-done.txt";

impl Tail {
    pub(crate) fn new(path: PathBuf) -> Tail {
        Tail { path, pos: 0, part: String::new(), watch: prewarm::PreloadWatch::default(), done_file: None, done_pos: 0, done_lines: 0,
               latest: String::new(), latest_s: None }
    }

    /// Also counts the pipelines the port writes into `<cache>/pipelines/warm-done.txt` (the
    /// cheapest live count between its lines, which come every 1000 pipelines).
    pub(crate) fn with_pipelines(mut self, cache_dir: &Path) -> Tail {
        let f = cache_dir.join(prewarm::PIPELINES).join(WARM_DONE);
        self.done_pos = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
        self.done_file = Some(f);
        self
    }

    /// Reads what was added to warm-done.txt since the last call (about once a second).
    pub(crate) fn poll_pipelines(&mut self, now_s: f64) {
        let Some(path) = self.done_file.as_ref() else { return };
        let Ok(mut f) = std::fs::File::open(path) else { return };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.done_pos {
            // rewritten (another fingerprint's lines dropped): count on from its new end
            self.done_pos = len;
        }
        if len > self.done_pos && f.seek(SeekFrom::Start(self.done_pos)).is_ok() {
            let mut buf = vec![];
            if f.take(4 << 20).read_to_end(&mut buf).is_ok() {
                self.done_pos += buf.len() as u64;
                self.done_lines += buf.iter().filter(|b| **b == b'\n').count() as u64;
            }
        }
        self.watch.observe_pipeline_file(self.done_lines, now_s);
    }

    /// New complete lines since the last call; returns the watch's events.
    pub(crate) fn poll(&mut self, now_s: f64) -> Vec<Value> {
        let mut out = vec![];
        let Ok(mut f) = std::fs::File::open(&self.path) else { return out };
        if f.seek(SeekFrom::Start(self.pos)).is_err() {
            return out;
        }
        let mut buf = vec![];
        // at most 4 MiB a call: the preload prints a line per 1000 shaders
        if f.take(4 << 20).read_to_end(&mut buf).is_err() {
            return out;
        }
        self.pos += buf.len() as u64;
        self.part.push_str(&String::from_utf8_lossy(&buf));
        while let Some(i) = self.part.find('\n') {
            let line: String = self.part.drain(..=i).collect();
            // a progress line may be rewritten with '\r'
            for l in line.split('\r') {
                if let Some(e) = self.watch.feed(l, now_s) {
                    out.push(e);
                }
                let c = prewarm::console_line(l);
                if !c.is_empty() {
                    self.latest = c;
                    self.latest_s = Some(now_s);
                }
            }
        }
        out
    }

    pub(crate) fn progress(&self, now_s: f64) -> bench_core::status::PreloadProgress {
        self.watch.progress(now_s)
    }
}

/// The window classes of the port's preload or progress windows (`[launch] preload_window_classes`):
/// never the game window, and while one is up the run stays in its precompile step.
pub(crate) fn preload_window_classes(launch: &Value) -> Vec<String> {
    launch["preload_window_classes"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).map(str::trim)
        .filter(|s| !s.is_empty()).map(String::from).collect()
}

/// How one pre-launch command is started: the launch's own environment and folder.
pub(crate) struct CmdEnv {
    pub exe: PathBuf,
    pub cwd: Option<PathBuf>,
    pub env: std::collections::BTreeMap<String, String>,
    pub env_clear: bool,
    pub desktop: Option<String>,
    /// `{game_dir}`, `{game_exe}`, `{cache}`, `{run}`, `{home}`
    pub vals: IndexMap<String, String>,
    /// the game build's shader total and this port's earlier curve, where known
    pub expect: Option<bench_core::shadertotals::Expect>,
    /// The shader files already in the cache can be reused (bench_core::prewarm::shader_files_reusable):
    /// they are the count's base. Otherwise only the files written since a command began count.
    pub reusable: bool,
    /// the launch's `--set` pairs (bench_core::prewarm::set_pairs), for a command with `launch_set_env`
    pub set_pairs: Vec<(String, String)>,
    /// the Job's processor hard cap for each command (1.0.13, bench_core::preloadcap::Cap::cpu_rate):
    /// covers the command's children (the driver's compile processes) too; None: no limit
    pub cpu_rate: Option<u32>,
}

/// A command's environment: the launch's, then its `--set` pairs (`launch_set_env`), then the
/// command's own pairs.
pub(crate) fn command_env(ce: &CmdEnv, c: &prewarm::Command) -> std::collections::BTreeMap<String, String> {
    let mut env = ce.env.clone();
    if c.launch_set_env {
        for (k, v) in &ce.set_pairs {
            env.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in &c.env {
        env.insert(k.clone(), v.clone());
    }
    env
}

/// The sub-steps a pre-launch command goes through, by its name: `shaders` translates only;
/// `warm` makes pipelines (a library step it prints is added when seen); others: as seen.
pub(crate) fn command_steps(name: &str) -> Vec<prewarm::Phase> {
    match name {
        "shaders" => vec![prewarm::Phase::Translate],
        "warm" => vec![prewarm::Phase::Warm],
        _ => vec![],
    }
}

/// Files in the cache's shader folders (`<cache>/shaders/<2 hex>/<file>`): directory entries only,
/// no stat per file (one `read_dir` per shard).
pub(crate) fn count_shader_files(cache_dir: &Path) -> u64 {
    let mut n = 0u64;
    for shard in std::fs::read_dir(cache_dir.join("shaders")).into_iter().flatten().flatten() {
        if shard.file_type().is_ok_and(|t| t.is_dir()) {
            n += std::fs::read_dir(shard.path()).map(|d| d.count() as u64).unwrap_or(0);
        } else {
            n += 1;
        }
    }
    n
}

/// Files in the cache's shader folders written (created or modified) at or after `since`: the
/// progress of a translation over a cache whose files cannot be reused (one directory read per
/// shard; on Windows the entry's times come with the listing, no open per file).
pub(crate) fn count_shader_files_since(cache_dir: &Path, since: std::time::SystemTime) -> u64 {
    let fresh = |e: &std::fs::DirEntry| e.metadata().ok().and_then(|m| m.modified().ok()).is_some_and(|t| t >= since);
    let mut n = 0u64;
    for shard in std::fs::read_dir(cache_dir.join("shaders")).into_iter().flatten().flatten() {
        if shard.file_type().is_ok_and(|t| t.is_dir()) {
            n += std::fs::read_dir(shard.path()).map(|d| d.flatten().filter(|e| fresh(e)).count() as u64).unwrap_or(0);
        } else if fresh(&shard) {
            n += 1;
        }
    }
    n
}

/// The shader files in the cache this run's translation can reuse: all of them, or none for a
/// cache another translator made (`state`: the cache's classification, its evidence read by
/// bench_core::prewarm::shader_files_reusable).
pub(crate) fn reusable_shader_files(cache_dir: &Path, state: &Value) -> u64 {
    if prewarm::shader_files_reusable(state).0 { count_shader_files(cache_dir) } else { 0 }
}

fn totals_path() -> PathBuf {
    crate::platform::user_dir().join("cache").join("shader-totals.json")
}

/// The shader total of this game build (and the port's earlier curve): the app cache, then the
/// seed; with the whole translation's expected length for a cache holding `cached` shader files
/// ([`precompile_prior`]).
/// `jobs`: the preload jobs Bench caps this launch to (1.0.12, bench_core::preloadcap): the
/// pipeline sub-step's expected length scales from the jobs of the earlier preload to these.
pub(crate) fn load_expect(game_sha: Option<&str>, layer: &str, cached: u64, jobs: Option<u32>) -> Option<bench_core::shadertotals::Expect> {
    let sha = game_sha?;
    let text = std::fs::read_to_string(totals_path()).unwrap_or_default();
    let store = bench_core::shadertotals::Store::parse(&text);
    let mut e = store.expect(sha, layer)?;
    e.prior_s = Some(store.prior(sha, layer, e.translatable().saturating_sub(cached)).seconds);
    if let Some(j) = jobs {
        e.scale_pipelines_to(j, bench_core::preloadcap::logical_processors());
    }
    Some(e)
}

/// What translating the shaders this cache lacks is expected to take (event `eta-plan`): this
/// port's own cold translation, else other ports' cold ones scaled, else the shipped pace, plus
/// the time this port reads the game first. `cached`: the reusable shader files
/// ([`reusable_shader_files`]: none for another translator's cache, so the whole translation).
/// None: the game build's total is not known.
pub(crate) fn precompile_prior(game_sha: Option<&str>, layer: &str, cached: u64) -> Option<bench_core::shadertotals::Prior> {
    let sha = game_sha?;
    let store = bench_core::shadertotals::Store::parse(&std::fs::read_to_string(totals_path()).unwrap_or_default());
    let e = store.expect(sha, layer)?;
    Some(store.prior(sha, layer, e.translatable().saturating_sub(cached)))
}

/// Keeps what finished precompiles found (their `watch` records) for the next one.
pub(crate) fn remember_totals(game_sha: Option<&str>, layer: &str, watches: &[&Value]) {
    let Some(sha) = game_sha else { return };
    let path = totals_path();
    let mut store = bench_core::shadertotals::Store::parse(&std::fs::read_to_string(&path).unwrap_or_default());
    let mut changed = false;
    for w in watches {
        // the sub-steps' own lengths (the pipelines only from the port's own "N made in S s")
        let untranslated = w["shaders_untranslated"].as_u64().filter(|_| w["translate_s"].as_f64().is_some());
        let (pipes_s, pipes) = (w["warm_s"].as_f64(), w["pipelines_made"].as_u64());
        if untranslated.is_some() || pipes_s.is_some() || w["library_s"].as_f64().is_some() {
            store.record_steps_jobs(sha, layer, untranslated, pipes_s, pipes.filter(|_| pipes_s.is_some()),
                                    w["pipeline_jobs"].as_u64().map(|j| j as u32).filter(|_| pipes_s.is_some()), w["library_s"].as_f64());
            changed = true;
        }
        let (Some(total), Some(secs)) = (w["translate_total"].as_u64(), w["translate_s"].as_f64()) else { continue };
        let curve: Vec<(f64, u64)> = serde_json::from_value(w["curve"].clone()).unwrap_or_default();
        store.record(sha, layer, total, secs, curve);
        // cold: the cache held under 5 % of the shaders when the translation began (a run over a
        // full cache reads, it does not translate: never a prior for the next estimate)
        let before = w["files_before"].as_u64();
        let translated = before.map(|b| w["shaders"].as_u64().unwrap_or(0).saturating_sub(b));
        if let Some(b) = before {
            store.record_cold(sha, layer, (b as f64) < 0.05 * total as f64, translated);
        }
        if let Some(u) = untranslated {
            store.set_untranslated(sha, u);
        }
        changed = true;
    }
    if changed {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, store.to_json()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Runs the plan's commands (`run --execute` layers: `shaders <game folder>`, `warm --used`) one
/// after another, with no time limit (it ends when the command does, or on Cancel). `tick` is called about once a
/// second with the command's name and progress; `cancelled` stops (the command is ended: the tool
/// started it). Returns the record (run.json `prewarm.commands`).
pub(crate) fn run_commands(plan: &Plan, ce: &CmdEnv, run_dir: &Path, cache_dir: &Path, now: &dyn Fn() -> f64, cancelled: &dyn Fn() -> bool,
                           ev: &dyn Fn(Value), tick: &mut dyn FnMut(&str, &bench_core::status::PreloadProgress)) -> Vec<Value> {
    let mut recs = vec![];
    for (n, c) in plan.spec().commands.iter().enumerate() {
        let args: Vec<String> = c.args.iter().map(|a| layers::expand(a, &ce.vals)).collect();
        if c.needs_book && !cache_dir.join(prewarm::PIPELINES).join(prewarm::BOOK).is_file() {
            let r = json!({"name": c.name, "args": args, "outcome": "skipped", "why": "no pipeline book in the cache yet"});
            ev(json!({"event": "prewarm-command", "record": r}));
            recs.push(r);
            continue;
        }
        if cancelled() {
            let r = json!({"name": c.name, "args": args, "outcome": "skipped", "why": "cancelled"});
            ev(json!({"event": "prewarm-command", "record": r}));
            recs.push(r);
            continue;
        }
        let out_file = run_dir.join(format!("prewarm-{}-{}.txt", n + 1, if c.name.is_empty() { "command" } else { &c.name }));
        let env = command_env(ce, c);
        let spec = winproc::LaunchSpec { exe: ce.exe.clone(), args: args.clone(), cwd: ce.cwd.clone(), env, env_clear: ce.env_clear,
                                         stdout_path: Some(out_file.clone()), desktop: ce.desktop.clone() };
        // a cache that already holds every shader the game translates, from this translator: the
        // `shaders` command would only read the whole game again
        if c.name == "shaders" {
            let files = count_shader_files(cache_dir);
            let stamp = bench_win::shadercache::read_stamp(cache_dir);
            let stamp_tokens: Option<Vec<String>> = stamp.as_ref().and_then(|s| s.get("translator_tokens")).and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect());
            let tr = prewarm::translator_match(bench_win::shadercache::translator_txt(cache_dir).as_deref(), stamp_tokens.as_deref(), plan.translator_tokens.as_deref());
            if let Some(why) = ce.expect.as_ref().and_then(|e| prewarm::skip_shaders_command(files, e.translatable(), tr)) {
                let r = json!({"name": c.name, "args": args, "outcome": "skipped", "why": why, "files": files});
                ev(json!({"event": "prewarm-command", "record": r}));
                recs.push(r);
                continue;
            }
        }
        // the count's base: the reusable files; for a cache another translator made, only the files
        // written from now on count (the 2026-12-04 16:45 run showed 25,771 at once)
        let since = std::time::SystemTime::now() - Duration::from_secs(2);
        let at_start = count_shader_files(cache_dir);
        let count_now = || if ce.reusable { count_shader_files(cache_dir) } else { count_shader_files_since(cache_dir, since) };
        let t0 = now();
        ev(json!({"event": "prewarm-command-start", "name": c.name, "args": args, "t": t0, "files": at_start, "files_reusable": ce.reusable}));
        // below normal, children included (1.0.12), and the Job's processor hard cap for the whole
        // command (1.0.13): a precompile can't starve the PC, with or without a jobs switch
        let p = match winproc::launch_capped(&spec, winproc::Priority::BelowNormal, ce.cpu_rate) {
            Ok((p, cap_err)) => {
                ev(json!({"event": "cpu-limit", "for": c.name, "cpu_rate": ce.cpu_rate, "ok": cap_err.is_none(), "error": cap_err,
                          "applied": p.cpu_rate()}));
                if let Some(e) = cap_err {
                    ev(json!({"event": "warning", "code": "CPU_LIMIT_NOT_SET",
                              "text": format!("The processor limit could not be set for the port's {} command ({e}); it runs below normal priority only.", c.name)}));
                }
                p
            }
            Err(e) => {
                let r = json!({"name": c.name, "args": args, "outcome": "not_started", "error": e.to_string()});
                ev(json!({"event": "prewarm-command", "record": r}));
                recs.push(r);
                continue;
            }
        };
        let mut tail = Tail::new(out_file.clone()).with_pipelines(cache_dir);
        tail.watch.expect = ce.expect.clone();
        tail.watch.origin_s = Some(t0);
        tail.watch.steps = command_steps(&c.name);
        tail.watch.files_at_start = Some(at_start);
        tail.watch.files_base = Some(if ce.reusable { at_start } else { 0 });
        let mut last_tick = Instant::now() - Duration::from_secs(2);
        let mut last_count = Instant::now() - Duration::from_secs(2);
        let outcome = loop {
            // the port prints nothing while it reads the game: count what it has written, about once a second
            if last_count.elapsed() >= Duration::from_secs(1) {
                last_count = Instant::now();
                tail.watch.observe_files(count_now(), now());
                tail.poll_pipelines(now());
            }
            for e in tail.poll(now()) {
                ev(e);
            }
            if !p.running() {
                break match p.exit_code() {
                    Some(0) => "ok".to_string(),
                    Some(x) => format!("exit code {x}"),
                    None => "exited".to_string(),
                };
            }
            if cancelled() {
                p.kill();
                break "cancelled".into();
            }
            if last_tick.elapsed() >= Duration::from_secs(1) {
                last_tick = Instant::now();
                let mut pr = tail.progress(now());
                if tail.watch.started_s.is_none() {
                    pr.elapsed_s = now() - t0;
                }
                tick(&c.name, &pr);
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        for e in tail.poll(now()) {
            ev(e);
        }
        // the command's own process and its workers must be gone before the gate looks for other
        // layer processes (bounded: a stuck child is then named by the gate)
        if !p.wait_all_exited(Duration::from_secs(10)) {
            ev(json!({"event": "prewarm-command-slow-exit", "name": c.name, "waited_s": 10}));
        }
        let t1 = now();
        if tail.watch.active() {
            tail.watch.end(if outcome == "ok" { "exited" } else { outcome.as_str() }, t1, "");
        }
        let r = json!({"name": c.name, "args": args, "outcome": outcome, "seconds": ((t1 - t0) * 10.0).round() / 10.0,
                       "output": out_file.file_name().map(|f| f.to_string_lossy().into_owned()), "watch": tail.watch.record()});
        ev(json!({"event": "prewarm-command", "record": r}));
        recs.push(r);
        if outcome == "cancelled" {
            break;
        }
    }
    recs
}

/// The stamp's pre-warm fields: the executable's translator tokens and the book's provenance.
pub(crate) fn stamp_extras(stamp: &mut Value, plan: Option<&Plan>, route_complete: bool, game_exe: &Path, cache_dir: &Path, warmup_pass: bool,
                           run_folder: &str) {
    if let Some(t) = plan.and_then(|p| p.translator_tokens.as_ref()) {
        stamp["translator_tokens"] = json!(t);
    }
    // where the cache first came from (a play seed) stays recorded; the run's own stamp is no
    // longer `seeded_only`
    if let Some(sf) = bench_win::shadercache::read_stamp(cache_dir).and_then(|o| o.get("seeded_from").cloned()).filter(|v| !v.is_null()) {
        stamp["seeded_from"] = sf;
    }
    let early = bench_win::shadercache::early_lines(cache_dir);
    if plan.is_some() || early > 0 {
        let game_sha = crate::maps::game_exe_sha256(game_exe);
        stamp["book"] = prewarm::book_provenance(route_complete, game_sha.as_deref(), Some(early), warmup_pass, run_folder,
                                                 plan.and_then(|p| p.seeded_from()).as_deref());
    }
}

// ---- seed from the owner's play cache (docs/DESIGN.md, "Seed from the play cache") -------------

/// What a play seed would copy for a Bench cache that is not warm.
#[derive(Clone, Debug)]
pub(crate) struct PlayOffer {
    pub source: bench_core::playseed::Source,
    /// "all" (same translator) or "book" (the pipeline list only)
    pub what: &'static str,
    pub translator_match: &'static str,
    pub files: Vec<(String, u64, u64)>,
    pub bytes: u64,
    pub signature: Value,
    /// every candidate and why it was taken or not
    pub record: Value,
}

impl PlayOffer {
    pub(crate) fn dto(&self) -> crate::dto::PlayCacheOffer {
        crate::dto::PlayCacheOffer { source: self.source.dir.clone(), files: self.files.len() as u64, bytes: self.bytes,
                                     same_build: match self.translator_match { "match" => Some(true), "mismatch" => Some(false), _ => None },
                                     what: self.what.to_string() }
    }
}

/// The play cache to seed `cache_dir` from, or the reason there is none. `state` is the Bench
/// cache's classification; `getenv` the environment the profile's candidates are read with (the
/// tool's own; tests pass a fake one so the user's caches are never read). Read only.
#[allow(clippy::too_many_arguments)]
pub(crate) fn play_offer(cfg: &Value, profile: &layers::Profile, layer_exe: &Path, cache_dir: &Path, croot: &Path, state: &str,
                         getenv: &dyn Fn(&str) -> Option<String>) -> Result<PlayOffer, String> {
    use bench_core::playseed as ps;
    if cfg["prewarm"]["play_seed"].as_bool() == Some(false) || cfg["prewarm"]["enabled"].as_bool() == Some(false) {
        return Err("seeding from the play cache is off ([prewarm] play_seed = false)".into());
    }
    let spec = ps::Spec::from_profile(&profile.data).ok_or("the profile does not say where this port keeps its play cache")?;
    if state == "warm" {
        return Err("the GTAVI-Bench cache is warm: never seeded over".into());
    }
    let layer_dir = layer_exe.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let (bench_cache, bench_root) = (cache_dir.to_string_lossy().into_owned(), croot.to_string_lossy().into_owned());
    let pipes = profile.data.pointer("/shader_cache/pipelines_dir").and_then(|v| v.as_str()).unwrap_or(prewarm::PIPELINES).to_string();
    let book = profile.data.pointer("/shader_cache/book").and_then(|v| v.as_str()).unwrap_or(prewarm::BOOK).to_string();
    let prefix = profile.data.pointer("/shader_cache/compiled_prefix").and_then(|v| v.as_str()).unwrap_or("host-pipelines.bin").to_string();
    let mut refused = vec![];
    let sources: Vec<ps::Source> = ps::candidates(&spec, getenv, &layer_dir).into_iter().filter_map(|(how, dir)| {
        if let Some(why) = ps::refused(&dir, &bench_cache, &bench_root) {
            refused.push(json!({"dir": dir, "how": how, "why": why}));
            return None;
        }
        let p = Path::new(&dir);
        let exists = p.join(&pipes).is_dir();
        let vp = if exists { bench_win::shadercache::victory_pipelines(p, &pipes, &book, &prefix) } else { Default::default() };
        Some(ps::Source { dir: dir.clone(), how, exists, book: vp.book_bytes.is_some_and(|b| b > 0), compiled_files: vp.compiled_files,
                          translator: if exists { bench_win::shadercache::read_shared(&p.join("translator.txt")).and_then(|t| prewarm::translator_id(&t)) } else { None } })
    }).collect();
    let (chosen, mut seen) = ps::choose(&sources);
    if let Some(a) = seen.as_array_mut() {
        a.extend(refused);
    }
    let Some(i) = chosen else {
        return Err(if sources.is_empty() { "no play cache folder for this port (none of the profile's places is set)".into() }
                   else { "no play cache with shaders for this port was found".into() });
    };
    let src = sources[i].clone();
    let tokens = bench_win::shadercache::exe_hex64_tokens(layer_exe);
    let tr = translator_of(profile, tokens.as_deref(), src.translator.as_deref(), None);
    let (what, entries) = ps::what_to_copy(&spec, tr);
    let files = bench_win::shadercache::play_files(Path::new(&src.dir), entries);
    if files.is_empty() {
        return Err(format!("the play cache {} has nothing to copy", src.dir));
    }
    let signature = ps::signature(&files);
    let stamp = bench_win::shadercache::read_stamp(cache_dir);
    ps::should_seed(state, stamp.as_ref(), &signature)?;
    // never over shaders or pipelines a run put there (the 2026-12-04 15:48:57 wipe)
    ps::own_content(stamp.as_ref(), count_shader_files(cache_dir), bench_win::shadercache::census(&cache_dir.join(&pipes)).files)?;
    let bytes = files.iter().map(|f| f.1).sum();
    Ok(PlayOffer { source: src, what, translator_match: tr, files, bytes, signature, record: json!({"candidates": seen}) })
}

/// Caches a play-cache copy is going into now (lower-case paths): one copy per cache at a time.
static SEEDING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Holds a cache for one play-cache copy (or a run's start, which may copy into it); released
/// when dropped.
pub(crate) struct SeedLock(String);

impl Drop for SeedLock {
    fn drop(&mut self) {
        SEEDING.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.0);
    }
}

/// The cache `cache_dir` for this caller alone, or None while another copy (or run start) holds
/// it (1.0.19: two quick Run requests, or Run beside the launcher's own copy, copied into the same
/// cache folder at once).
pub(crate) fn seed_lock(cache_dir: &Path) -> Option<SeedLock> {
    let key = cache_dir.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let mut g = SEEDING.lock().unwrap_or_else(|e| e.into_inner());
    if g.contains(&key) {
        return None;
    }
    g.push(key.clone());
    Some(SeedLock(key))
}

/// Copies the offer into `cache_dir` (beside it first, then into place), stamps it
/// (`seeded_from: play`, `seeded_only`) and returns the record (event `play-seed`, `ok` false
/// with the error when it failed). The route's used list is read from the Bench caches (the
/// target itself first: it may be replaced) before anything is copied.
#[allow(clippy::too_many_arguments)]
pub(crate) fn seed_from_play(offer: &PlayOffer, profile: &layers::Profile, layer_exe: &Path, settings: &Value, cache_dir: &Path, croot: &Path,
                             registry: &Path, game_exe: Option<&Path>, progress: &mut dyn FnMut(u64, u64), cancelled: &dyn Fn() -> bool) -> Value {
    use bench_core::playseed as ps;
    let when = || bench_core::report::utc(Some(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)))
        .as_str().unwrap_or_default().to_string();
    // the route's list: a Bench cache whose list a finished route wrote, for this game build
    let mut dirs: Vec<PathBuf> = vec![cache_dir.to_path_buf()];
    stamped_under(croot, &mut dirs);
    for d in registry_dirs(registry) {
        stamped_under(&d, &mut dirs);
    }
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.to_string_lossy().to_lowercase()));
    let cands: Vec<prewarm::Candidate> = dirs.iter().map(|d| bench_win::shadercache::seed_candidate(d)).collect();
    let game_sha = game_exe.and_then(crate::maps::game_exe_sha256);
    let reference = ps::route_reference(&cands, &profile.id, game_sha.as_deref());
    let route_text = reference.and_then(|i| std::fs::read_to_string(Path::new(&cands[i].dir).join(prewarm::PIPELINES).join(prewarm::EARLY)).ok());
    let play_text = bench_win::shadercache::read_shared(&Path::new(&offer.source.dir).join(prewarm::PIPELINES).join(prewarm::EARLY)).unwrap_or_default();
    let route = ps::route_coverage(route_text.as_deref(), &play_text, reference.map(|i| cands[i].dir.as_str()));
    let layer_sha = bench_win::clues::sha256_file(layer_exe).unwrap_or_default();
    let kind_victory = profile.data.pointer("/shader_cache/kind").and_then(|v| v.as_str()) == Some("victory-pipelines");
    let tokens = bench_win::shadercache::exe_hex64_tokens(layer_exe).filter(|_| kind_victory);
    let stamp_for = |c: &bench_win::shadercache::PlayCopy| {
        let rec = ps::record(&offer.source, offer.what, offer.translator_match, &layer_sha, c.files, c.bytes, c.seconds, &c.skipped,
                             &offer.signature, &route, &when());
        let mut st = ps::stamp(&layer_sha, settings, &profile.id, &when(), &rec);
        if let Some(t) = &tokens {
            st["translator_tokens"] = json!(t);
        }
        st
    };
    match bench_win::shadercache::copy_play_seed(Path::new(&offer.source.dir), &offer.files, cache_dir, &stamp_for, progress, cancelled) {
        Ok(c) => {
            let mut r = bench_win::shadercache::read_stamp(cache_dir).map(|s| s["seeded_from"].clone()).unwrap_or(Value::Null);
            r["event"] = json!("play-seed");
            r["ok"] = json!(true);
            r["candidates"] = offer.record["candidates"].clone();
            r["copied_files"] = json!(c.files);
            r["copied_bytes"] = json!(c.bytes);
            r
        }
        Err(e) => json!({"event": "play-seed", "ok": false, "source": offer.source.dir, "what": offer.what, "error": e.to_string(),
                         "candidates": offer.record["candidates"]}),
    }
}

#[cfg(test)]
mod nofull_tests {
    use super::*;

    fn profile(id: &str) -> layers::Profile {
        let src = bench_core::defs::Source::embedded();
        layers::load_profiles(&src).unwrap().get(id).unwrap_or_else(|| panic!("no profile {id}")).clone()
    }

    /// 1.0.19 review: one check for the CLI plan and the launcher's runs, over the seed guard's
    /// folders (victory, revictory, leonida, GTAVI-owner-layers, the profile's prefix folder).
    #[test]
    fn a_launch_that_names_the_users_layer_data_is_found_and_program_folders_are_exempt() {
        let larp = profile("larp");
        let roots: Vec<String> = ["victory", "revictory", "leonida", "GTAVI-owner-layers", "larp"].iter()
            .map(|n| format!(r"C:\Users\Alex\AppData\Local\{n}")).collect();
        let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<indexmap::IndexMap<_, _>>();
        let ours = env(&[("LARP_CACHE_DIR", r"C:\Users\Alex\Documents\GTAVI-Bench\cache\standard-larp"), ("LOCALAPPDATA", r"C:\B\home/localappdata")]);
        assert!(owner_data_named_in(&larp, &ours, Some(r"C:\B\run"), &roots).is_empty());
        for dir in [r"C:\Users\Alex\AppData\Local\revictory\cache", r"C:\Users\Alex\AppData\Local\leonida", "C:/Users/Alex/AppData/Local/larp/data",
                    r"C:\Users\Alex\AppData\Local\victory\cache", r"D:\x\GTAVI-owner-layers\darner\home"] {
            assert_eq!(owner_data_named_in(&larp, &env(&[("LARP_DATA_DIR", dir)]), None, &roots), vec!["LARP_DATA_DIR".to_string()], "{dir}");
        }
        // the start folder too
        assert_eq!(owner_data_named_in(&larp, &ours, Some(r"C:\Users\Alex\AppData\Local\larp"), &roots), vec!["the start folder".to_string()]);
        // a folder that only starts with a root's name is not under it
        assert!(owner_data_named_in(&larp, &env(&[("LARP_X", r"C:\Users\Alex\AppData\Local\victory-other")]), None, &roots).is_empty());
        // exempt: read_only_env (larp's FSR DLLs beside its exe), the runtime switch, NVIDIA SDK folders
        let exempt = env(&[("LARP_FSR_PATH", r"C:\Users\Alex\AppData\Local\larp\bin\fsr"), ("LARP_DLSS_PATH", r"C:\Users\Alex\AppData\Local\larp\bin\dlss"),
                           ("LARP_SL", r"C:\Users\Alex\AppData\Local\victory\nvidia-sdk\x")]);
        assert!(owner_data_named_in(&larp, &exempt, None, &roots).is_empty());
    }

    /// 1.0.13: only the locked build's own full preload is skipped by its mark, written in Bench's
    /// home for the port (never anywhere for the other profiles, which have no such preload).
    #[test]
    fn the_locked_builds_mark_goes_in_benchs_home_only() {
        let d = std::env::temp_dir().join(format!("gtavi-bench-nofull-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let home = d.join("cache").join("home-victory-locked");
        let dir = port_mark_dir(&profile("victory-locked"), &home).expect("the locked build's marks");
        assert_eq!(dir, PathBuf::from(format!("{}/localappdata/victory/preloaded", home.to_string_lossy())));
        for id in ["victory", "victory-menu", "minivi", "darner", "longroad", "hitman-v7", "revictory", "leonida"] {
            assert_eq!(port_mark_dir(&profile(id), &home), None, "{id}");
        }
        let (game, cache, exe) = (d.join("G").join("game_scarlett_master.exe"), d.join("cache").join("standard-victory-locked"), d.join("Arbor-mix-pw.exe"));
        std::fs::create_dir_all(game.parent().unwrap()).unwrap();
        std::fs::create_dir_all(cache.join("pipelines")).unwrap();
        std::fs::write(&game, b"t").unwrap();
        std::fs::write(&exe, b"locked").unwrap();
        std::fs::write(cache.join("pipelines").join("known-pipelines.bin"), vec![1u8; 4096]).unwrap();
        let e = skip_port_preload(&profile("victory-locked"), &home, &exe, &game, &cache, "t").unwrap();
        assert_eq!((e["ok"].as_bool(), e["written"].as_bool(), e["book_bytes"].as_u64()), (Some(true), Some(true), Some(4096)), "{e}");
        assert!(e["mark"].as_str().unwrap().starts_with(&dir.to_string_lossy().into_owned()), "{e}");
        assert!(skip_port_preload(&profile("victory"), &home, &exe, &game, &cache, "t").is_none());
        // the retired opt-in: a line when something still asks for it, nothing otherwise
        assert!(full_preload_retired_line(&json!({"prewarm": {"full_preload": true}}), false).is_some_and(|l| l.contains("retired")));
        assert!(full_preload_retired_line(&json!({}), true).is_some());
        assert!(full_preload_retired_line(&json!({}), false).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod precount_tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// Darner's `shaders` command gets the launch's `--set` pairs (the ray-tracing switches are part
    /// of the translation's key), then its own; a command without `launch_set_env` does not.
    #[test]
    fn a_command_gets_the_launch_set_pairs_when_asked() {
        let mut base = std::collections::BTreeMap::new();
        base.insert("DARNER_CACHE_DIR".to_string(), r"C:\Users\Alex\Documents\GTAVI-Bench\cache\standard-darner".to_string());
        let ce = CmdEnv { exe: PathBuf::from("darner.exe"), cwd: None, env: base, env_clear: true, desktop: None, vals: IndexMap::new(),
                          expect: None, reusable: true, cpu_rate: None,
                          set_pairs: vec![("DARNER_BVH_BUILDER".into(), "1".into()), ("DARNER_KEYS_FILE".into(), "R/keys.txt".into())] };
        let mut c = prewarm::Command { name: "shaders".into(), args: vec!["shaders".into(), "{game_dir}".into()], needs_book: false,
                                       env: vec![("DARNER_BVH_BUILDER".into(), "0".into())], launch_set_env: true };
        let e = command_env(&ce, &c);
        assert_eq!(e["DARNER_BVH_BUILDER"], "0", "the command's own pairs come last");
        assert_eq!(e["DARNER_KEYS_FILE"], "R/keys.txt");
        assert!(e.contains_key("DARNER_CACHE_DIR"));
        c.env.clear();
        assert_eq!(command_env(&ce, &c)["DARNER_BVH_BUILDER"], "1");
        c.launch_set_env = false;
        assert!(!command_env(&ce, &c).contains_key("DARNER_BVH_BUILDER"));
    }

    /// The VIctory family's launch (1.0.17): nothing before the game for a cold cache without a
    /// used list of 1000 (the restart key stays; the warm-up route translates what it uses),
    /// `warm --used` alone when the cache holds one, and the `path` taken in the `prewarm-plan` record.
    #[test]
    fn victory_launch_path_from_the_cache() {
        let prof = json!({"prewarm": {"mode": "commands", "requires_exe_string": "has no pipelines made for this version",
            "used": {"mode": "commands", "used_min": 1000,
                     "commands": [{"name": "warm", "args": ["warm", "--used"], "needs_book": true, "launch_set_env": true}]},
            "full": {"mode": "play-preload", "omit_set": ["VICTORY_WARMUP_RESTART"]}}});
        let base = prewarm::Spec::from_profile(&prof).unwrap();
        let used = prewarm::Spec::used_from_profile(&prof).map(|u| (u, true));
        let plan = Plan { base, base_gate_ok: true, used, chosen: Mutex::new(None), skip_warmup_why: None, record: json!({"mode": "commands"}),
                          registry: PathBuf::new(), translator_tokens: None, seed: Mutex::new(None), seed_result: Mutex::new(None) };
        let d = tempfile::tempdir().unwrap();
        let pipes = d.path().join(prewarm::PIPELINES);
        std::fs::create_dir_all(&pipes).unwrap();
        // a cold cache with nothing: nothing before the game, no preload in the launch
        let f = cache_facts(d.path());
        assert_eq!(f, prewarm::CacheFacts::default());
        plan.settle(&f, false);
        assert_eq!(plan.spec().mode, prewarm::Mode::Commands);
        assert!(!plan.preload_expected(false));
        assert_eq!(plan.commands_to_run(d.path()), 0);
        assert_eq!(plan.record_now()["path"]["taken"], "in-game");
        // a seeded book with a short used list: still nothing
        std::fs::write(pipes.join(prewarm::BOOK), b"book").unwrap();
        std::fs::write(pipes.join(prewarm::EARLY), "k
".repeat(999)).unwrap();
        let f = cache_facts(d.path());
        assert_eq!((f.book, f.used_lines, f.made_pipelines), (true, 999, false));
        plan.settle(&f, false);
        assert_eq!(plan.record_now()["path"]["taken"], "in-game");
        assert!(plan.spec().commands.is_empty());
        // a used list of 1000: `warm --used` only, the launch unchanged
        std::fs::write(pipes.join(prewarm::EARLY), "k
".repeat(1000)).unwrap();
        plan.settle(&cache_facts(d.path()), false);
        assert_eq!(plan.spec().mode, prewarm::Mode::Commands);
        assert!(plan.gate_ok() && !plan.preload_expected(false));
        assert_eq!(plan.spec().commands.iter().map(|c| c.args.join(" ")).collect::<Vec<_>>(), vec!["warm --used"]);
        assert_eq!(plan.commands_to_run(d.path()), 1);
        let r = plan.record_now();
        assert_eq!((r["path"]["taken"].as_str(), r["path"]["used_lines"].as_u64()), (Some("warm-used"), Some(1000)));
        assert_eq!(r["mode"], "commands", "the plan's own record is kept");
        // compiled pipelines already there: nothing before the game
        std::fs::write(pipes.join("host-pipelines.bin"), b"x").unwrap();
        let f = cache_facts(d.path());
        assert!(f.made_pipelines);
        plan.settle(&f, false);
        assert_eq!(plan.record_now()["path"]["taken"], "in-game");
        // a warm cache: nothing
        plan.settle(&f, true);
        assert_eq!(plan.record_now()["path"]["taken"], "none");
        assert!(!plan.preload_expected(true));
    }

    #[test]
    fn preload_window_classes_from_the_profile() {
        assert_eq!(preload_window_classes(&json!({"preload_window_classes": ["DarnerPreload", " ", 3]})), vec!["DarnerPreload".to_string()]);
        assert!(preload_window_classes(&json!({})).is_empty());
    }

    /// A stale cache of another translator: the files there before the command are no progress;
    /// only those written (or written again) since it began count (the 2026-12-04 16:45 run showed
    /// 25,771 at once).
    #[test]
    fn only_files_written_since_the_command_began_count_for_another_translators_cache() {
        let d = tempfile::tempdir().unwrap();
        let shard = d.path().join("shaders").join("0a");
        std::fs::create_dir_all(&shard).unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        for i in 0..5 {
            let f = std::fs::File::create(shard.join(format!("old{i}"))).unwrap();
            f.set_modified(old).unwrap();
        }
        let since = SystemTime::now() - Duration::from_secs(2);
        assert_eq!((count_shader_files(d.path()), count_shader_files_since(d.path(), since)), (5, 0));
        // two new files and one translated again
        std::fs::write(shard.join("new0"), b"x").unwrap();
        std::fs::write(shard.join("new1"), b"x").unwrap();
        std::fs::write(shard.join("old0"), b"again").unwrap();
        assert_eq!((count_shader_files(d.path()), count_shader_files_since(d.path(), since)), (7, 3));
        // the base: all of them when reusable, none for another translator's
        let other = json!({"state": "stale", "evidence": {"translator_match": "mismatch", "build_match": "mismatch"}});
        let settings = json!({"state": "stale", "evidence": {"translator_match": "unknown", "build_match": "match", "settings_match": "mismatch"}});
        assert_eq!((reusable_shader_files(d.path(), &other), reusable_shader_files(d.path(), &settings)), (0, 7));
    }
}

#[cfg(test)]
mod seed_preview_tests {
    use super::*;

    #[test]
    fn the_plan_names_the_seed_its_size_and_what_then_runs() {
        let base = prewarm::Spec::from_profile(&json!({"prewarm": {"mode": "commands", "commands": [
            {"name": "warm", "args": ["warm", "--used"], "needs_book": true}]}})).unwrap();
        let sp = SeedPreview { from: r"C:\Users\Alex\Documents\GTAVI-Bench\cache\standard-hitman-v7".into(), files: 25774, bytes: 1_245_349_162,
                               brings_book: true, used_lines: 0, written_utc: Some("2026-12-04T16:39:48.586Z".into()) };
        assert_eq!(sp.line(&base), "seed (Warm shaders and run only; Run anyway copies nothing): before the game, copies about 25,774 files (1.25 GB) \
            from C:\\Users\\Alex\\Documents\\GTAVI-Bench\\cache\\standard-hitman-v7 (another GTAVI-Bench cache of this profile, written 2026-12-04T16:39:48.586Z) \
            into this cache; it brings a pipeline book, so `warm --used` then runs before the game \
            ([prewarm] seed = false in config.toml turns this copy off)");
        let now = prewarm::CacheFacts::default();
        let after = sp.facts_after(&now);
        assert!(after.book);
        assert_eq!(prewarm::before_game_line_seeded(&base, None, &after, true),
                   "before the game (cache not warm): `warm --used` (only with a pipeline book in the cache; the seed brings one: it runs)");
        let offer = seed_offer(&sp, &base);
        assert_eq!((offer.files, offer.then.as_deref()), (25774, Some("`warm --used`")));
        assert_eq!((thousands(7), thousands(1234), thousands(1_234_567)), ("7".into(), "1,234".into(), "1,234,567".into()));
        assert_eq!((size_words(3_000_000), size_words(10)), ("3 MB".to_string(), "1 MB".to_string()));
    }

    /// `[prewarm] seed = false` (1.0.25): a cold cache is not seeded from another GTAVI-Bench cache of
    /// its profile (here a sibling with a pipeline book, which the default takes); a value that is not
    /// a boolean keeps the default
    #[test]
    fn seed_false_turns_off_the_copy_from_another_bench_cache() {
        assert!(seed_enabled(&json!({})) && seed_enabled(&json!({"prewarm": {"seed": "no"}})) && seed_enabled(&json!({"prewarm": {"seed": true}})));
        assert!(!seed_enabled(&json!({"prewarm": {"seed": false}})));
        let src = bench_core::defs::Source::embedded();
        let prof = layers::load_profiles(&src).unwrap().get("hitman-v7").cloned().expect("hitman-v7");
        let spec = prewarm::Spec::from_profile(&prof.data).expect("hitman-v7 has a [prewarm] table");
        let d = tempfile::tempdir().unwrap();
        let croot = d.path().join("cache");
        let (cache, other) = (croot.join("standard-hitman-v7"), croot.join("short-hitman-v7"));
        std::fs::create_dir_all(other.join(prewarm::PIPELINES)).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(other.join(prewarm::PIPELINES).join(prewarm::BOOK), [1u8; 64]).unwrap();
        bench_win::shadercache::write_stamp(&other, &bench_core::shadercache::stamp("", &json!({}), "hitman-v7", "2026-12-06T00:00:00Z")).unwrap();
        let (exe, game, home) = (d.path().join("victory.exe"), d.path().join("game.exe"), d.path().join("home"));
        std::fs::write(&exe, spec.requires_exe_string.clone().unwrap_or_else(|| "x".into())).unwrap();
        std::fs::write(&game, b"g").unwrap();
        let on = plan(&json!({}), &home, &prof, &exe, &game, &croot, &cache, "cold", false).expect("a plan");
        assert_eq!(on.record["seed"]["chosen"].as_str().map(PathBuf::from), Some(other.clone()), "{}", on.record["seed"]);
        assert!(on.seed.lock().unwrap().is_some());
        let off = plan(&json!({"prewarm": {"seed": false}}), &home, &prof, &exe, &game, &croot, &cache, "cold", false).expect("a plan");
        assert!(off.record["seed"]["chosen"].is_null(), "{}", off.record["seed"]);
        assert_eq!(off.record["seed"]["why"], SEED_OFF);
        assert!(off.seed.lock().unwrap().is_none());
    }

    #[test]
    fn a_seed_folder_is_measured_without_copying() {
        let d = tempfile::tempdir().unwrap();
        let (from, to) = (d.path().join("from"), d.path().join("to"));
        std::fs::create_dir_all(from.join("pipelines")).unwrap();
        std::fs::create_dir_all(from.join("shaders").join("a")).unwrap();
        std::fs::write(from.join("pipelines").join(prewarm::BOOK), [0u8; 100]).unwrap();
        std::fs::write(from.join("shaders").join("a").join("x.bin"), [0u8; 50]).unwrap();
        std::fs::write(from.join("shaders").join("y.bin"), [0u8; 7]).unwrap();
        let files = vec![format!("{}/{}", prewarm::PIPELINES, prewarm::BOOK)];
        let s = bench_win::shadercache::seed_size(&from, &to, &files, true);
        assert_eq!((s.files, s.bytes), (3, 157));
        assert!(!to.exists(), "read only");
        // what is already in the cache is not copied again
        std::fs::create_dir_all(to.join("shaders")).unwrap();
        std::fs::write(to.join("shaders").join("y.bin"), [1u8; 7]).unwrap();
        assert_eq!(bench_win::shadercache::seed_size(&from, &to, &files, true).files, 2);
    }
}
