// SPDX-License-Identifier: GPL-3.0-or-later
//! The port's identity for the result image and the run's HTML (docs/DESIGN.md, "Layer
//! identity"): a name people recognise, chosen from the first source that has one (the user's
//! label, the exe's version resource, the game window's title, a README next to the exe, the
//! folder, the exe name), plus the detected family, versions, the PE link date, the exe hash and
//! the git checkout it sits in. Pure: bench-win gathers the [`Inputs`]. Never a user-profile path
//! or user name: only a folder name (generic and user-profile folders skipped) is kept.

use serde_json::{json, Value};

/// Folder names that say nothing about the port (compared case-insensitively).
pub const GENERIC_FOLDERS: &[&str] = &[
    "release", "debug", "target", "bin", "build", "builds", "x64", "x86", "win64", "win32", "dist", "out", "output",
    "publish", "binaries", "release-lto", "profiling", "x86_64-pc-windows-msvc", "deps", "app", "apps",
    // user-profile and system folders
    "users", "desktop", "downloads", "documents", "appdata", "local", "roaming", "programs", "program files",
    "program files (x86)", "temp", "tmp", "onedrive", "games", "jeux", "steamlibrary", "steamapps", "common",
];

/// Window titles that are the game's own, not a port's name.
const GENERIC_TITLES: &[&str] = &["gta vi", "gta 6", "gtavi", "grand theft auto vi", "grand theft auto 6", "game"];

/// What bench-win found about a port executable.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Inputs {
    /// The user's own name for this exe (launcher field / `[layer_names]`, by exe sha-256).
    pub user_label: Option<String>,
    pub product_name: Option<String>,
    pub file_description: Option<String>,
    pub file_version: Option<String>,
    pub product_version: Option<String>,
    /// The game window's title as the port set it.
    pub window_title: Option<String>,
    /// A name from a README next to the exe (its first heading).
    pub readme_name: Option<String>,
    /// The exe's full path (only its folder names are used; never stored).
    pub exe_path: String,
    /// The detected profile family ("VIctory", "Leonida", ...).
    pub family: Option<String>,
    /// The PE header's link time, UTC ("2026-12-03 21:14 UTC"); None when 0 or not a PE.
    pub link_time_utc: Option<String>,
    pub sha256: Option<String>,
    pub git: Option<Git>,
    /// Small text files that may name a release without git ([`sidecar`]): (path relative to the
    /// exe's folder with `/`, e.g. "version.txt", "fire/fire-version.txt", "../linkoarts.json";
    /// the first few KiB of text). Never a full path.
    pub release_files: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Git {
    pub branch: Option<String>,
    pub commit: Option<String>,
    /// tags at HEAD
    pub tags: Vec<String>,
    /// `git describe --tags --always`
    pub describe: Option<String>,
    /// HEAD's subject line (a release label like "landing13:" is read from it)
    pub subject: Option<String>,
    pub dirty: Option<bool>,
    /// HEAD moved after the exe was written: the exe is probably not that commit
    pub exe_older_than_head: bool,
}

/// `path` with the user-profile part (`C:\Users\<name>`, `/home/<name>`) replaced by `%USERPROFILE%`.
pub fn scrub_user(path: &str) -> String {
    let p = path.replace('/', "\\");
    let lower = p.to_ascii_lowercase();
    for root in ["\\users\\", "\\home\\"] {
        if let Some(i) = lower.find(root) {
            let after = i + root.len();
            let end = p[after..].find('\\').map(|j| after + j).unwrap_or(p.len());
            return format!("%USERPROFILE%{}", &p[end..]);
        }
    }
    p
}

fn user_name_of(path: &str) -> Option<String> {
    let p = path.replace('/', "\\");
    let lower = p.to_ascii_lowercase();
    for root in ["\\users\\", "\\home\\"] {
        if let Some(i) = lower.find(root) {
            let after = i + root.len();
            let end = p[after..].find('\\').map(|j| after + j).unwrap_or(p.len());
            return Some(p[after..end].to_string());
        }
    }
    None
}

/// The nearest folder above the exe whose name says something: generic build/output folders and
/// the user-profile folders (and the user's name) are skipped; None at the drive root.
pub fn folder_name(exe_path: &str) -> Option<String> {
    let p = exe_path.replace('/', "\\");
    let user = user_name_of(&p).map(|u| u.to_ascii_lowercase());
    let parts: Vec<&str> = p.split('\\').filter(|s| !s.is_empty()).collect();
    // drop the file name; walk up
    for name in parts.iter().rev().skip(1) {
        let l = name.to_ascii_lowercase();
        if l.ends_with(':') || GENERIC_FOLDERS.contains(&l.as_str()) || Some(&l) == user.as_ref() || l.starts_with('.') {
            continue;
        }
        return Some(name.to_string());
    }
    None
}

fn clean(s: &Option<String>) -> Option<String> {
    s.as_ref().map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && v.chars().count() <= 80)
}

fn exe_name(exe_path: &str) -> String {
    exe_path.replace('/', "\\").rsplit('\\').next().unwrap_or("").to_string()
}

fn exe_stem(exe_path: &str) -> String {
    let n = exe_name(exe_path);
    n.rsplit_once('.').map(|(a, _)| a.to_string()).unwrap_or(n)
}

/// A release label in a commit subject: "landing13: ..." gives "landing13" (a word with a digit).
pub fn release_of_subject(subject: &str) -> Option<String> {
    let (head, _) = subject.split_once(':')?;
    let head = head.trim();
    let ok = !head.is_empty() && head.len() <= 32 && head.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && head.chars().any(|c| c.is_ascii_digit()) && head.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
    ok.then(|| head.to_string())
}

// ---------------------------------------------------------------- releases without git

/// A version string: "v1.0.2", "0.1.23", "2026.12.03.1", "1.1-beta.2" (a digit first, after an
/// optional "v"; no spaces; at most 40 characters).
pub fn version_like(s: &str) -> bool {
    let t = s.trim();
    let body = t.strip_prefix(['v', 'V']).unwrap_or(t);
    !t.is_empty() && t.len() <= 40 && body.starts_with(|c: char| c.is_ascii_digit())
        && t.chars().all(|c| c.is_ascii_alphanumeric() || ".-_+".contains(c))
}

/// A plain version file's name (lowercase): "version", "version.txt", "build-version.txt",
/// "fire-version.txt", "x_version.txt".
pub fn is_version_file(lower_name: &str) -> bool {
    matches!(lower_name, "version" | "version.txt") || lower_name.ends_with("-version.txt") || lower_name.ends_with("_version.txt")
}

/// What a release's own files say ([`Inputs::release_files`]): a name and a version, each with
/// the file it came from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sidecar {
    pub name: Option<(String, String)>,
    pub version: Option<(String, String)>,
}

fn short_name(s: &str) -> Option<String> {
    let t = s.trim().trim_start_matches('#').trim();
    (!t.is_empty() && t.chars().count() <= 60 && !t.contains("://")).then(|| t.to_string())
}

/// The release's name and version from its files, most reliable first: a plain version file's
/// first line (version.txt, fire-version.txt, BUILD-VERSION.txt), a JSON build file
/// ("version"/"build"; "project"/"productName"/"name"), SOURCE.txt's first line ("Name 1.2"),
/// BUILD.txt's first line ("Name by Author", name only).
pub fn sidecar(files: &[(String, String)]) -> Sidecar {
    let mut out = Sidecar::default();
    let base = |rel: &str| rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
    let first = |t: &str| t.trim_start_matches('\u{feff}').lines().map(str::trim).find(|l| !l.is_empty()).map(String::from);
    for (rel, text) in files.iter().filter(|(r, _)| is_version_file(&base(r))) {
        if let Some(l) = first(text).filter(|l| version_like(l)) {
            out.version = Some((l, rel.clone()));
            break;
        }
    }
    for (rel, text) in files.iter().filter(|(r, _)| base(r).ends_with(".json")) {
        let Ok(v) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else { continue };
        if out.version.is_none() {
            let ver = ["version", "build", "buildVersion", "build_version"].iter().find_map(|k| match &v[*k] {
                Value::String(s) => Some(s.trim().to_string()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            }).filter(|s| version_like(s));
            if let Some(x) = ver {
                out.version = Some((x, rel.clone()));
            }
        }
        if out.name.is_none() {
            if let Some(x) = ["project", "productName", "product_name", "name"].iter().find_map(|k| v[*k].as_str()).and_then(short_name) {
                out.name = Some((x, rel.clone()));
            }
        }
    }
    for (rel, text) in files.iter().filter(|(r, _)| base(r) == "source.txt") {
        // "VIctory-SandBar 0.3.1": a name only with a version after it
        if let Some((n, v)) = first(text).and_then(|l| l.rsplit_once(' ').map(|(n, v)| (n.to_string(), v.to_string()))).filter(|(_, v)| version_like(v)) {
            if out.name.is_none() {
                out.name = short_name(&n).map(|n| (n, rel.clone()));
            }
            if out.version.is_none() {
                out.version = Some((v, rel.clone()));
            }
        }
    }
    for (rel, text) in files.iter().filter(|(r, _)| base(r) == "build.txt") {
        // "Ocean Drive by SpaYco"
        if out.name.is_none() {
            out.name = first(text).and_then(|l| l.split_once(" by ").and_then(|(n, _)| short_name(n))).map(|n| (n, rel.clone()));
        }
    }
    out
}

/// Words in a release folder or archive name that are not the port's name or version.
const PLATFORM_WORDS: &[&str] = &["windows", "win64", "win32", "win", "x64", "x86", "amd64", "generic", "znver2", "znver3", "znver4",
    "portable", "runtime", "setup"];
/// Words that start a version when a number follows: "test-14", "beta-3".
const QUALIFIERS: &[&str] = &["test", "beta", "alpha", "rc", "preview", "stage", "build", "dev", "pre", "nightly", "hotfix", "patch"];

/// A release folder or archive name split into the port's name and its version:
/// "jaxe-amd-v2026.12.03.1" gives ("jaxe-amd", "v2026.12.03.1"), "Broadside-RT-test-14" gives
/// ("Broadside-RT", "test-14"), "OceanDrive-0.1.23-by-SpaYco-windows-x64" gives ("OceanDrive",
/// "0.1.23"), "v1.1" gives (None, "v1.1"), "cool_fox-windows-x64" gives ("cool_fox", None).
/// Platform words, a trailing commit hash and "by <author>" are dropped.
pub fn split_release_name(name: &str) -> (Option<String>, Option<String>) {
    let mut s = name.trim();
    for ext in [".zip", ".7z", ".rar", ".tar.gz"] {
        if s.len() > ext.len() && s.to_ascii_lowercase().ends_with(ext) {
            s = &s[..s.len() - ext.len()];
        }
    }
    let mut toks: Vec<(usize, usize)> = vec![];
    let mut start = None;
    for (i, c) in s.char_indices() {
        if "-_ ".contains(c) {
            if let Some(st) = start.take() {
                toks.push((st, i));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(st) = start {
        toks.push((st, s.len()));
    }
    let w = |t: &(usize, usize)| s[t.0..t.1].to_ascii_lowercase();
    if let Some(i) = toks.iter().position(|t| w(t) == "by").filter(|i| *i > 0) {
        toks.truncate(i);
    }
    // platform words anywhere but first ("x86_64" is "x86" then "64"); a trailing commit hash
    let mut keep = vec![];
    for (k, t) in toks.iter().enumerate() {
        let l = w(t);
        let after_x86 = k > 0 && w(&toks[k - 1]) == "x86" && l == "64";
        if k > 0 && (PLATFORM_WORDS.contains(&l.as_str()) || after_x86) {
            continue;
        }
        keep.push(*t);
    }
    let hexy = |l: &str| (7..=12).contains(&l.len()) && l.chars().all(|c| c.is_ascii_hexdigit())
        && l.chars().any(|c| c.is_ascii_digit()) && l.chars().any(|c| c.is_ascii_alphabetic());
    if keep.len() > 1 && keep.last().is_some_and(|t| hexy(&w(t))) {
        keep.pop();
    }
    let strong = |t: &str| {
        let b = t.strip_prefix(['v', 'V']).unwrap_or(t);
        (b.len() < t.len() && b.starts_with(|c: char| c.is_ascii_digit())) || (t.starts_with(|c: char| c.is_ascii_digit()) && t.contains('.'))
    };
    let digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
    let mut vstart = None;
    for i in 0..keep.len() {
        let t = &s[keep[i].0..keep[i].1];
        if strong(t) {
            vstart = Some(i);
            break;
        }
        if digits(t) {
            if i > 0 && QUALIFIERS.contains(&w(&keep[i - 1]).as_str()) {
                vstart = Some(i - 1);
                break;
            }
            if t.len() >= 4 || keep[i..].iter().all(|k| digits(&s[k.0..k.1])) {
                vstart = Some(i);
                break;
            }
        }
    }
    // the name ends where the version starts; a date before a real version
    // ("XEN-portable-2026-12-03-v1.0.2") is left out of both
    let name_end = vstart.unwrap_or(keep.len());
    if let Some(v) = vstart {
        if let Some(j) = (v + 1..keep.len()).find(|j| strong(&s[keep[*j].0..keep[*j].1])) {
            if keep[v..j].iter().all(|k| digits(&s[k.0..k.1])) {
                vstart = Some(j);
            }
        }
    }
    let mut nm = String::new();
    for (k, t) in keep[..name_end].iter().enumerate() {
        if k > 0 {
            let sep = s[..t.0].chars().last().filter(|c| "-_ ".contains(*c)).unwrap_or('-');
            nm.push(sep);
        }
        nm.push_str(&s[t.0..t.1]);
    }
    let ver = vstart.map(|v| s[keep[v].0..keep[keep.len() - 1].1].to_string());
    ((!nm.is_empty()).then_some(nm), ver)
}

/// The name and version the folders above the exe give: walking up past build-output folders
/// (bin, runner, target\<profile>), the extraction folder "x" and user folders, the nearest
/// folder's name and the nearest version (looked for up to two folders above the name).
/// "...\Broadside-RT\rt-test-14\x\Broadside-RT-test-14\victory.exe" gives ("Broadside-RT",
/// "test-14"); "...\Darner\v2026.12.03.02\darner.exe" gives ("Darner", "v2026.12.03.02").
pub fn folder_release(exe_path: &str) -> (Option<String>, Option<String>) {
    let p = exe_path.replace('/', "\\");
    let user = user_name_of(&p).map(|u| u.to_ascii_lowercase());
    let parts: Vec<&str> = p.split('\\').filter(|s| !s.is_empty()).collect();
    let (mut name, mut ver): (Option<String>, Option<String>) = (None, None);
    let mut after_name = 0;
    for idx in (0..parts.len().saturating_sub(1)).rev() {
        let n = parts[idx];
        let l = n.to_ascii_lowercase();
        if l.ends_with(':') {
            break;
        }
        let under_target = idx > 0 && parts[idx - 1].eq_ignore_ascii_case("target");
        if GENERIC_FOLDERS.contains(&l.as_str()) || Some(&l) == user.as_ref() || l.starts_with('.') || n.chars().count() <= 1
            || l == "runner" || under_target {
            continue;
        }
        if name.is_some() {
            after_name += 1;
            if after_name > 2 {
                break;
            }
        }
        let (fname, fver) = split_release_name(n);
        // a folder named for a build, not a port ("build-85b5b41", "release-2"): its version may
        // count, its name does not (the larp run of 2026-12-06 was named "build"); the folders
        // above it go on
        // 1.0.25: also when a tag follows ("build-85b5b41-no191" left "build-no191")
        let fname = fname.filter(|f| {
            let l = f.to_ascii_lowercase();
            let first = l.split(['-', '_', ' ', '.']).next().unwrap_or("");
            !GENERIC_FOLDERS.contains(&l.as_str()) && !QUALIFIERS.contains(&l.as_str()) && !GENERIC_FOLDERS.contains(&first)
        });
        if ver.is_none() && fver.is_some() {
            ver = fver;
        }
        if name.is_none() {
            name = fname;
        }
        if name.is_some() && ver.is_some() {
            break;
        }
    }
    (name, ver)
}

/// The name and which source won, in the order the owner asked for.
pub fn name_of(i: &Inputs) -> (String, &'static str) {
    let stem = exe_stem(&i.exe_path).to_ascii_lowercase();
    let title = clean(&i.window_title).filter(|t| {
        let l = t.to_ascii_lowercase();
        !GENERIC_TITLES.contains(&l.as_str()) && l != stem
    });
    let cands: [(Option<String>, &'static str); 7] = [
        (clean(&i.user_label), "user label"),
        (clean(&i.product_name), "exe version resource (ProductName)"),
        (clean(&i.file_description), "exe version resource (FileDescription)"),
        (title, "game window title"),
        (sidecar(&i.release_files).name.map(|n| n.0), "release file next to the exe"),
        (clean(&i.readme_name), "README next to the exe"),
        (folder_release(&i.exe_path).0.or_else(|| folder_name(&i.exe_path)), "folder name"),
    ];
    for (v, src) in cands {
        if let Some(v) = v {
            return (v, src);
        }
    }
    (exe_name(&i.exe_path), "exe file name")
}

/// The identity record (report `provenance.layer.identity`).
pub fn identify(i: &Inputs) -> Value {
    let (name, source) = name_of(i);
    let mut sources = serde_json::Map::new();
    let mut put = |k: &str, v: Option<String>| {
        sources.insert(k.into(), json!(v));
    };
    put("user_label", clean(&i.user_label));
    put("product_name", clean(&i.product_name));
    put("file_description", clean(&i.file_description));
    put("window_title", clean(&i.window_title));
    put("readme", clean(&i.readme_name));
    put("folder_name", folder_name(&i.exe_path));
    put("exe_file_name", Some(exe_name(&i.exe_path)));
    let side = sidecar(&i.release_files);
    let (_, folder_ver) = folder_release(&i.exe_path);
    put("release_file_name", side.name.as_ref().map(|n| n.0.clone()));
    put("release_file_version", side.version.as_ref().map(|v| v.0.clone()));
    put("folder_version", folder_ver.clone());
    let git = i.git.as_ref().map(|g| {
        let release = g.tags.first().cloned().or_else(|| g.subject.as_deref().and_then(release_of_subject));
        json!({
            "branch": g.branch, "commit": g.commit, "commit8": g.commit.as_ref().map(|c| c.chars().take(8).collect::<String>()),
            "tags": g.tags, "describe": g.describe, "release": release,
            "release_source": if !g.tags.is_empty() { Some("tag") } else if release.is_some() { Some("commit subject") } else { None },
            "dirty": g.dirty, "exe_older_than_head": g.exe_older_than_head,
        })
    });
    // the release: git first (a tag, a "landingNN:" subject), then the release's own files, the
    // folder or archive name, the exe's version resource
    let git_rel = git.as_ref().and_then(|g| g["release"].as_str().map(|r| (r.to_string(), format!("git {}", g["release_source"].as_str().unwrap_or("tag")))));
    let release_files = side.version.map(|(v, f)| (v, format!("release file ({f})")));
    let folder = folder_ver.map(|v| (v, "folder name".to_string()));
    let from_release = git_rel.is_none() && (release_files.is_some() || folder.is_some());
    let (release, release_source) = git_rel.or(release_files).or(folder)
        .or_else(|| clean(&i.product_version).map(|v| (v, "exe version resource (ProductVersion)".into())))
        .or_else(|| clean(&i.file_version).map(|v| (v, "exe version resource (FileVersion)".into())))
        .map(|(a, b)| (Some(a), Some(b))).unwrap_or((None, None));
    // "git": a checkout (commit shown); "release": a downloaded release named by its files or
    // folders (no commit); "exe": neither
    let kind = if i.git.is_some() { "git" } else if from_release { "release" } else { "exe" };
    json!({
        "name": name,
        "name_source": source,
        "release": release,
        "release_source": release_source,
        "kind": kind,
        "family": i.family,
        "file_version": clean(&i.file_version),
        "product_version": clean(&i.product_version),
        "build_date_utc": i.link_time_utc,
        "build_date_source": i.link_time_utc.as_ref().map(|_| "PE header link time"),
        "sha256": i.sha256,
        "sha8": i.sha256.as_ref().map(|s| s.chars().take(8).collect::<String>()),
        "exe": exe_name(&i.exe_path),
        "git": git,
        "sources": sources,
    })
}

fn st<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The release or version shown beside the name: a tag, a release from the commit subject, the
/// product/file version.
pub fn release(id: &Value) -> Option<String> {
    st(id, "release").or(st(&id["git"], "release")).or(st(id, "product_version")).or(st(id, "file_version")).map(String::from)
}

/// `s` as a file-name slug: lowercase ASCII letters, digits and single dashes, at most `max`
/// characters (cut at a dash when one is near the end).
pub fn slugify(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let full = out.trim_matches('-').to_string();
    if full.len() <= max {
        return full;
    }
    // ASCII only, so byte indices are character indices
    let mut cut = full[..max].to_string();
    if full.as_bytes()[max] != b'-' {
        // a word cut in two is dropped when a dash leaves at least half the length
        if let Some(i) = cut.rfind('-').filter(|i| *i >= max / 2) {
            cut.truncate(i);
        }
    }
    cut.trim_matches('-').to_string()
}

/// The port part of a run's folder and file names: the identity's name and release (a tag or a
/// "landingNN:" subject, never a commit), slugified, at most 32 characters: "kilo-nvidia-landing13".
/// Any word equal to the user's name in `exe_path` (its `Users\<name>` part) is dropped; a user
/// path never reaches the identity's name. None when nothing is left.
pub fn run_slug(identity: &Value, exe_path: Option<&str>) -> Option<String> {
    let name = st(identity, "name")?;
    let release = st(identity, "release").or(st(&identity["git"], "release")).map(str::trim).filter(|r| !r.is_empty());
    let text = match release {
        Some(r) if !name.to_ascii_lowercase().contains(&r.to_ascii_lowercase()) => format!("{name} {r}"),
        _ => name.to_string(),
    };
    let user = exe_path.and_then(user_name_of).map(|u| slugify(&u, 64)).filter(|u| !u.is_empty());
    let words: Vec<String> = slugify(&text, 200).split('-').filter(|w| Some(*w) != user.as_deref()).map(String::from).collect();
    let slug = slugify(&words.join("-"), 32);
    (!slug.is_empty()).then_some(slug)
}

/// The card's two lines: "kilo-nvidia · landing13" and "VIctory · commit b52df860 · built
/// 2026-12-03 · exe 2899fece". From `provenance.layer.identity`, else the older fields.
pub fn card_lines(rep: &Value) -> (String, String) {
    let id = &rep["provenance"]["layer"]["identity"];
    let layer = &rep["provenance"]["layer"];
    let name = st(id, "name").or(st(layer, "name")).or(layer["profile"]["id"].as_str()).unwrap_or("unknown port").to_string();
    // a downloaded release (no git): "jaxe-amd · v2026.12.03.1 (release)", never a commit
    let tag = if id["kind"] == "release" { " (release)" } else { "" };
    let head = match release(id) {
        Some(r) if !name.to_ascii_lowercase().contains(&r.to_ascii_lowercase()) => format!("{name} \u{00b7} {r}{tag}"),
        _ => format!("{name}{tag}"),
    };
    let mut d = vec![];
    if let Some(f) = st(id, "family").or(layer["profile"]["id"].as_str()) {
        d.push(f.to_string());
    }
    if let Some(v) = st(id, "product_version").or(st(id, "file_version")) {
        if release(id).as_deref() != Some(v) {
            d.push(format!("version {v}"));
        }
    }
    let g = &id["git"];
    if let Some(c) = st(g, "commit8").or(layer["commit"].as_str()) {
        let br = st(g, "branch").map(|b| format!(" on {b}")).unwrap_or_default();
        let dirty = if g["dirty"] == true { ", dirty" } else { "" };
        d.push(format!("commit {}{br}{dirty}", c.chars().take(8).collect::<String>()));
    }
    if let Some(b) = st(id, "build_date_utc") {
        d.push(format!("built {}", b.get(..10).unwrap_or(b)));
    }
    if let Some(s) = st(id, "sha8").or(layer["exe_sha256"].as_str()) {
        d.push(format!("exe {}", s.chars().take(8).collect::<String>()));
    }
    (head, d.join(" \u{00b7} "))
}

/// Seconds since 1970 as "YYYY-MM-DD HH:MM UTC".
pub fn utc_of_epoch(s: i64) -> String {
    let days = s.div_euclid(86_400);
    let rem = s.rem_euclid(86_400);
    // civil from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

/// The PE header's link time (TimeDateStamp) from the first bytes of an executable.
pub fn pe_link_time(head: &[u8]) -> Option<i64> {
    if head.len() < 0x40 || &head[..2] != b"MZ" {
        return None;
    }
    let off = u32::from_le_bytes(head[0x3c..0x40].try_into().ok()?) as usize;
    if head.len() < off + 12 || &head[off..off + 4] != b"PE\0\0" {
        return None;
    }
    let t = u32::from_le_bytes(head[off + 8..off + 12].try_into().ok()?) as i64;
    // 0 or a reproducible-build hash is not a date: keep 2000..2100
    (946_684_800..4_102_444_800).contains(&t).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inp(path: &str) -> Inputs {
        Inputs { exe_path: path.into(), ..Default::default() }
    }

    #[test]
    fn resolution_order() {
        let mut i = inp(r"C:\Users\Someone\Games\kilo-nvidia\target\release\victory.exe");
        assert_eq!(name_of(&i), ("kilo-nvidia".into(), "folder name"));
        i.readme_name = Some("Readme Layer".into());
        assert_eq!(name_of(&i).1, "README next to the exe");
        i.window_title = Some("GTA VI".into());
        assert_eq!(name_of(&i).1, "README next to the exe", "the game's own title is not a port name");
        i.window_title = Some("Mandy 0.3".into());
        assert_eq!(name_of(&i), ("Mandy 0.3".into(), "game window title"));
        i.file_description = Some("Leonida runtime".into());
        assert_eq!(name_of(&i).1, "exe version resource (FileDescription)");
        i.product_name = Some("ReVIctory".into());
        assert_eq!(name_of(&i).1, "exe version resource (ProductName)");
        i.user_label = Some("  my build  ".into());
        assert_eq!(name_of(&i), ("my build".into(), "user label"));
        // nothing but generic folders: the exe name
        assert_eq!(name_of(&inp(r"D:\release\bin\x64\victory.exe")), ("victory.exe".into(), "exe file name"));
    }

    #[test]
    fn generic_and_user_folders_are_skipped() {
        assert_eq!(folder_name(r"C:\Users\Someone\Downloads\Darner\bin\Release\darner.exe").as_deref(), Some("Darner"));
        assert_eq!(folder_name(r"C:\Users\Someone\Desktop\victory.exe"), None, "the user's name is never a port name");
        assert_eq!(folder_name(r"C:\Users\Someone\AppData\Local\GTAVI-owner-layers\VIctory-xmem\target\release\victory.exe").as_deref(), Some("VIctory-xmem"));
        assert_eq!(folder_name("D:/GTAVI/port/kilo-nvidia/target/release/victory.exe").as_deref(), Some("kilo-nvidia"));
    }

    #[test]
    fn user_paths_are_scrubbed() {
        assert_eq!(scrub_user(r"C:\Users\Someone\Games\x\victory.exe"), r"%USERPROFILE%\Games\x\victory.exe");
        assert_eq!(scrub_user("/home/someone/x"), r"%USERPROFILE%\x");
        assert_eq!(scrub_user(r"D:\GTAVI\x.exe"), r"D:\GTAVI\x.exe");
        let id = identify(&Inputs { exe_path: r"C:\Users\Someone\kilo\victory.exe".into(), ..Default::default() });
        assert!(!id.to_string().contains("Someone"), "{id}");
    }

    #[test]
    fn card_lines_and_release() {
        let i = Inputs {
            exe_path: r"D:\GTAVI\port\kilo-nvidia\target\release\victory.exe".into(),
            family: Some("VIctory".into()),
            sha256: Some("2899fece2b797dfb".into()),
            link_time_utc: Some(utc_of_epoch(1_764_800_000)),
            git: Some(Git { branch: Some("master".into()), commit: Some("b52df860ce6feaca".into()), subject: Some("landing13: take late".into()),
                dirty: Some(false), ..Default::default() }),
            ..Default::default()
        };
        let rep = json!({"provenance": {"layer": {"identity": identify(&i)}}});
        let (h, d) = card_lines(&rep);
        assert_eq!(h, "kilo-nvidia \u{00b7} landing13");
        assert!(d.starts_with("VIctory \u{00b7} commit b52df860 on master \u{00b7} built 2025-12-03"), "{d}");
        assert!(d.ends_with("exe 2899fece"));
        assert_eq!(release_of_subject("mem: bound the mirrors"), None);
        assert_eq!(release_of_subject("landing13: x").as_deref(), Some("landing13"));
        // older reports: the detected name
        assert_eq!(card_lines(&json!({"provenance": {"layer": {"name": "victory", "exe_sha256": "2899fece00"}}})).0, "victory");
    }

    #[test]
    fn release_names_split_into_name_and_version() {
        let sp = |s: &str| split_release_name(s);
        let nv = |n: &str, v: &str| (Some(n.to_string()), Some(v.to_string()));
        assert_eq!(sp("jaxe-amd-v2026.12.03.1"), nv("jaxe-amd", "v2026.12.03.1"));
        assert_eq!(sp("Broadside-RT-test-14"), nv("Broadside-RT", "test-14"));
        assert_eq!(sp("VIctory-Hydra-v2.1-Stage18"), nv("VIctory-Hydra", "v2.1-Stage18"));
        assert_eq!(sp("victory-v2026.12.01.01-test"), nv("victory", "v2026.12.01.01-test"));
        assert_eq!(sp("VIctory-Fire-1.1"), nv("VIctory-Fire", "1.1"));
        assert_eq!(sp("VIctory-SandBar-0.3.1-d16230da"), nv("VIctory-SandBar", "0.3.1"));
        assert_eq!(sp("OceanDrive-0.1.23-by-SpaYco-windows-x64"), nv("OceanDrive", "0.1.23"));
        assert_eq!(sp("PercyScarlett_v1.0.1_runtime_Win64"), nv("PercyScarlett", "v1.0.1"));
        assert_eq!(sp("Project-Wanted-2026-12-02"), nv("Project-Wanted", "2026-12-02"));
        assert_eq!(sp("ReVictory-RDNA3-rx7000-v1"), nv("ReVictory-RDNA3-rx7000", "v1"));
        assert_eq!(sp("victory-bogdy-v0.2.0-beta.19-windows-x64-generic"), nv("victory-bogdy", "v0.2.0-beta.19"));
        assert_eq!(sp("VIctory-AMD-XEN-portable-2026-12-03-v1.0.2"), nv("VIctory-AMD-XEN", "v1.0.2"));
        assert_eq!(sp("momsbisburi-gov14-20261203"), nv("momsbisburi-gov14", "20261203"));
        assert_eq!(sp("Vesper-v0.9.2-win64"), nv("Vesper", "v0.9.2"));
        assert_eq!(sp("Broadside-RT-test-14.zip"), nv("Broadside-RT", "test-14"));
        assert_eq!(sp("cool_fox-windows-x64"), (Some("cool_fox".into()), None));
        assert_eq!(sp("foxhound-x86_64"), (Some("foxhound".into()), None));
        assert_eq!(sp("kilo-nvidia"), (Some("kilo-nvidia".into()), None));
        assert_eq!(sp("VIctory-xmem"), (Some("VIctory-xmem".into()), None));
        assert_eq!(sp("v2026.12.03.02"), (None, Some("v2026.12.03.02".into())));
        assert_eq!(sp("1.1"), (None, Some("1.1".into())));
    }

    #[test]
    fn folders_give_the_release() {
        let r = r"C:\Users\Someone\AppData\Local\GTAVI-bench\releases";
        let fr = |p: &str| folder_release(&format!("{r}{p}"));
        let nv = |n: &str, v: &str| (Some(n.to_string()), Some(v.to_string()));
        assert_eq!(fr(r"\Broadside-RT\rt-test-14\x\Broadside-RT-test-14\victory.exe"), nv("Broadside-RT", "test-14"));
        assert_eq!(fr(r"\Darner\v2026.12.03.02\darner.exe"), nv("Darner", "v2026.12.03.02"));
        // a name-only folder: the version from the tag folder above the extraction folder
        assert_eq!(fr(r"\cool_fox\v2026.12.02.01\x\cool_fox-windows-x64\target\release\cool_fox.exe"), nv("cool_fox", "v2026.12.02.01"));
        assert_eq!(fr(r"\eikkapine\v2026.12.03.1\x\jaxe-nvidia-v2026.12.03.1\target\diag\jaxe.exe"), nv("jaxe-nvidia", "v2026.12.03.1"));
        assert_eq!(fr(r"\LinkoArts-build\v0.20\x\LinkoArts-build\LinkoArts-build\runner\LinkoArts-VI.exe"), nv("LinkoArts-build", "v0.20"));
        // a checkout: no version from unrelated folders far above
        assert_eq!(folder_release(r"D:\GTAVI\port\kilo-nvidia\target\release\victory.exe"), (Some("kilo-nvidia".into()), None));
        assert_eq!(folder_release(r"C:\Users\Someone\Desktop\victory.exe"), (None, None), "the user's name is never a port name");
    }

    #[test]
    fn release_files_give_name_and_version() {
        let f = |v: &[(&str, &str)]| sidecar(&v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>());
        let s = f(&[("version.txt", "\u{feff}v2026.12.03.1\r\n")]);
        assert_eq!(s.version, Some(("v2026.12.03.1".into(), "version.txt".into())));
        assert_eq!(f(&[("fire/fire-version.txt", "1.1\n")]).version.unwrap().0, "1.1");
        assert_eq!(f(&[("source/BUILD-VERSION.txt", "0.1.23")]).version.unwrap().0, "0.1.23");
        let s = f(&[("BUILD.txt", "Ocean Drive by SpaYco\nSource revision: 3af12c1\n"), ("source/BUILD-VERSION.txt", "0.1.23")]);
        assert_eq!((s.name.unwrap().0, s.version.unwrap().0), ("Ocean Drive".into(), "0.1.23".into()));
        let s = f(&[("../linkoarts.json", r#"{"build": "0.20", "runner": "runner/LinkoArts-VI.exe"}"#)]);
        assert_eq!((s.name, s.version.unwrap().0), (None, "0.20".to_string()));
        let s = f(&[("build-info.json", r#"{"project": "VIctory Bogdy", "sourceCommit": "abc", "cpuTarget": "generic"}"#)]);
        assert_eq!((s.name.unwrap().0, s.version), ("VIctory Bogdy".to_string(), None));
        let s = f(&[("SOURCE.txt", "VIctory-SandBar 0.3.1\nBuilt from commit d16230da of https://example.invalid/x\n")]);
        assert_eq!((s.name.unwrap().0, s.version.unwrap().0), ("VIctory-SandBar".into(), "0.3.1".into()));
        // not a version, not a name
        assert_eq!(f(&[("version.txt", "see the README"), ("BUILD.txt", "Building on Windows"), ("SOURCE.txt", "https://example.invalid")]), Sidecar::default());
    }

    #[test]
    fn a_release_without_git_reads_name_and_version() {
        let i = Inputs {
            exe_path: r"C:\Users\Someone\AppData\Local\GTAVI-bench\releases\eikkapine\v2026.12.03.1\x\jaxe-amd-v2026.12.03.1\jaxe.exe".into(),
            family: Some("VIctory".into()),
            sha256: Some("2899fece2b797dfb".into()),
            release_files: vec![("version.txt".into(), "v2026.12.03.1\n".into())],
            ..Default::default()
        };
        let id = identify(&i);
        assert_eq!(id["name"], "jaxe-amd");
        assert_eq!(id["release"], "v2026.12.03.1");
        assert_eq!(id["release_source"], "release file (version.txt)");
        assert_eq!(id["kind"], "release");
        assert!(!id.to_string().contains("Someone"), "{id}");
        let rep = json!({"provenance": {"layer": {"identity": id}}});
        let (h, d) = card_lines(&rep);
        assert_eq!(h, "jaxe-amd \u{00b7} v2026.12.03.1 (release)");
        assert!(!d.contains("commit"), "{d}");
        assert_eq!(run_slug(&rep["provenance"]["layer"]["identity"], Some(&i.exe_path)).as_deref(), Some("jaxe-amd-v2026-12-03-1"));
        // a SOURCE.txt name wins over the folder; the folder's version when no file has one
        let i = Inputs { exe_path: r"D:\Layers\VIctory-SandBar-0.3.1-d16230da\victory.exe".into(),
            release_files: vec![("SOURCE.txt".into(), "VIctory SandBar 0.3.1\n".into())], ..Default::default() };
        let id = identify(&i);
        assert_eq!((id["name"].as_str(), id["release"].as_str(), id["name_source"].as_str()), (Some("VIctory SandBar"), Some("0.3.1"), Some("release file next to the exe")));
        let id = identify(&Inputs { exe_path: r"D:\Layers\Vesper-v0.9.2-win64\vesper.exe".into(), ..Default::default() });
        assert_eq!((id["name"].as_str(), id["release"].as_str(), id["release_source"].as_str()), (Some("Vesper"), Some("v0.9.2"), Some("folder name")));
        // the exe's version resource only: a version, not "(release)"
        let id = identify(&Inputs { exe_path: r"D:\Layers\leila\leila.exe".into(), product_name: Some("Leila".into()), product_version: Some("1.0.0".into()), ..Default::default() });
        assert_eq!((id["release"].as_str(), id["kind"].as_str()), (Some("1.0.0"), Some("exe")));
        assert_eq!(card_lines(&json!({"provenance": {"layer": {"identity": id}}})).0, "Leila \u{00b7} 1.0.0");
        // a folder named for a build ("build-<commit>") names no port: the folder above it does
        // (larp, 2026-12-06: the run was named "build")
        let p = r"C:\Users\Alex\AppData\Local\owner-layers\larp\build-85b5b41\bin\larp.exe";
        assert_eq!(folder_release(p).0.as_deref(), Some("larp"));
        let id = identify(&Inputs { exe_path: p.into(), ..Default::default() });
        assert_eq!(id["name"], "larp");
        assert_eq!(run_slug(&id, Some(p)).as_deref(), Some("larp"));
        assert_eq!(folder_release(r"D:\release-2\port.exe"), (None, Some("2".into())), "the build folder's version still counts");
        // 1.0.25: with a tag after the commit (launch 26's report was "GTAVI-Bench build-85b5b41-no191.html")
        let p = r"C:\Users\Alex\AppData\Local\owner-layers\larp\build-85b5b41-no191\bin\larp.exe";
        assert_eq!(folder_release(p).0.as_deref(), Some("larp"));
        assert_eq!(identify(&Inputs { exe_path: p.into(), ..Default::default() })["name"], "larp");
    }

    #[test]
    fn run_slugs() {
        assert_eq!(slugify("Kilo NVIDIA / x__y", 32), "kilo-nvidia-x-y");
        assert_eq!(slugify("  --é--  ", 32), "");
        assert_eq!(slugify("a-very-long-layer-name-that-goes-on-and-on", 32), "a-very-long-layer-name-that-goes");
        assert_eq!(slugify("a-very-long-layer-name-that-gone-wrong", 30), "a-very-long-layer-name-that");
        assert!(slugify("abcdefghijklmnopqrstuvwxyz0123456789", 32).len() <= 32);
        let id = json!({"name": "kilo-nvidia", "git": {"release": "landing13", "commit": "b52df860aaaa"}});
        assert_eq!(run_slug(&id, None).as_deref(), Some("kilo-nvidia-landing13"));
        // a release already in the name is not repeated; never the commit
        let id = json!({"name": "VIctory landing13", "git": {"release": "landing13", "commit": "b52df860"}});
        assert_eq!(run_slug(&id, None).as_deref(), Some("victory-landing13"));
        let id = json!({"name": "victory", "git": {"commit": "b52df860"}});
        assert_eq!(run_slug(&id, None).as_deref(), Some("victory"));
        // the user's name never appears
        let id = json!({"name": "Alex build"});
        assert_eq!(run_slug(&id, Some(r"C:\Users\Alex\layers\victory.exe")).as_deref(), Some("build"));
        assert_eq!(run_slug(&json!({"name": "###"}), None), None);
        assert_eq!(run_slug(&json!({}), None), None);
    }

    #[test]
    fn pe_time() {
        let mut h = vec![0u8; 0x100];
        h[..2].copy_from_slice(b"MZ");
        h[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        h[0x80..0x84].copy_from_slice(b"PE\0\0");
        h[0x88..0x8c].copy_from_slice(&1_764_800_000u32.to_le_bytes());
        assert_eq!(pe_link_time(&h), Some(1_764_800_000));
        assert_eq!(utc_of_epoch(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc_of_epoch(1_709_210_096), "2024-02-29 12:34 UTC");
        h[0x88..0x8c].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(pe_link_time(&h), None);
    }
}
