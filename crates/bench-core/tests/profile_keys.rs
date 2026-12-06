// SPDX-License-Identifier: GPL-3.0-or-later
//! Every key in every `adapters/*.toml` is one the definitions read (1.0.19 review): a misspelt key
//! (`scrub_envs`, `write_preload_marks`) fails here instead of being ignored. A `[[variant]]` carries
//! the same keys as a profile. When a new key is read, add it here.

use std::path::Path;

/// Keys read by the Rust definitions (bench-core layers, detect, prewarm, playseed, shadercache,
/// portwatch, builds, framelogs; the app's runner, real and prewarmrun), by their table path.
const READ: &[&str] = &[
    // the profile itself
    "schema", "id", "version", "status", "title", "prefix", "aliases", "reason", "todo", "variant",
    // [detect]
    "detect", "detect.exe_names", "detect.exe_dirs", "detect.cargo_crates", "detect.files", "detect.text_markers", "detect.priority",
    "detect.exe_strings", "detect.lacks", "detect.absent_files", "detect.exe_strings_required", "detect.files_required",
    // [save]
    "save", "save.data_env",
    // [launch]
    "launch", "launch.supported", "launch.argv", "launch.argv_tail", "launch.set_flag", "launch.set", "launch.env", "launch.cwd",
    "launch.play_log", "launch.play_log_stdout", "launch.scrub_env", "launch.make_dirs", "launch.read_only_env",
    "launch.nv_shader_heap_min_mb", "launch.pipelines_up_front", "launch.self_title_press", "launch.settings_file", "launch.settings_file_format",
    "launch.clear_files", "launch.preload_jobs_env", "launch.keys_file_format", "launch.keys_taken_log", "launch.preload_window_classes",
    "launch.write_file", "launch.write_file.path", "launch.write_file.text",
    "launch.nv_driver_stall", "launch.nv_driver_stall.lacks_exe_string", "launch.nv_driver_stall.driver_from",
    "launch.nv_driver_stall.driver_to", "launch.nv_driver_stall.text",
    "launch.runtime", "launch.runtime.env", "launch.runtime.file", "launch.runtime.search", "launch.runtime.flag", "launch.runtime.wanted_when",
    // [capabilities] (layers::CAPABILITY_KEYS and the rest)
    "capabilities", "capabilities.key_file_input", "capabilities.live_settings", "capabilities.camera_pin", "capabilities.clock_pin",
    "capabilities.weather_pin", "capabilities.time_of_day", "capabilities.teleport", "capabilities.camera_path_player",
    "capabilities.frame_log", "capabilities.frame_log_summary", "capabilities.graceful_close", "capabilities.effective_settings_readback",
    "capabilities.shader_compile_log", "capabilities.settings", "capabilities.real_input_ignored",
    "capability_evidence",
    // [shader_cache]
    "shader_cache", "shader_cache.kind", "shader_cache.pipelines_dir", "shader_cache.book", "shader_cache.compiled_prefix",
    "shader_cache.compiled_dir", "shader_cache.compiled_kept", "shader_cache.min_bytes", "shader_cache.warm_marks",
    "shader_cache.old_warm_marks", "shader_cache.user_warm_marks", "shader_cache.preload_marks", "shader_cache.preload_mark_key",
    "shader_cache.write_preload_mark", "shader_cache.play_cache", "shader_cache.play_cache.candidates", "shader_cache.play_cache.copy",
    // [prewarm] (prewarm::Spec::from_table; [prewarm.used] takes the same keys)
    "prewarm", "prewarm.mode", "prewarm.commands", "prewarm.commands.name", "prewarm.commands.args", "prewarm.commands.needs_book",
    "prewarm.commands.env", "prewarm.commands.launch_set_env", "prewarm.omit_set", "prewarm.set", "prewarm.cold_env", "prewarm.seed",
    "prewarm.seed_shaders", "prewarm.requires_exe_string", "prewarm.used_min", "prewarm.steps", "prewarm.used",
    "prewarm.used.mode", "prewarm.used.commands", "prewarm.used.commands.name", "prewarm.used.commands.args",
    "prewarm.used.commands.needs_book", "prewarm.used.commands.env", "prewarm.used.commands.launch_set_env", "prewarm.used.omit_set",
    "prewarm.used.set", "prewarm.used.cold_env", "prewarm.used.seed", "prewarm.used.seed_shaders", "prewarm.used.requires_exe_string",
    "prewarm.used.used_min", "prewarm.used.steps",
    // the rest
    "camera", "camera.base_log_regex",
    "title_press", "title_press.memory", "title_press.after_log",
    "frame_log", "frame_log.kind", "frame_log.switch", "frame_log.columns", "frame_log.note",
    "upscaling", "upscaling.note", "upscaling.upscalers", "upscaling.vendors", "upscaling.fixed_by_build", "upscaling.fixed_output",
    "upscaling.fixed_output_when",
    "portwatch", "portwatch.render_log",
    "map", "map.setting", "map.channel", "map.key", "map.value", "map.values", "map.when", "map.from", "map.requires",
    "constraint", "constraint.forbid", "constraint.require", "constraint.when", "constraint.message",
    "requires", "requires.gpu_vendor", "requires.os", "requires.message",
    "known_build", "known_build.sha256", "known_build.commit", "known_build.repo",
    "evidence", "evidence.repo", "evidence.commit", "evidence.note",
    "notes",
];

/// Text for people, carried in the definitions and read by no code: allowed as they are.
const TEXT_ONLY: &[&str] = &["licence_of_layer", "save.layout", "capabilities.title_press", "frame_log.alternative"];

/// Tables whose keys are names or values, not definition keys (switch names, setting names,
/// column names, free notes): their contents are not checked.
const FREE: &[&str] = &["detect.exe_strings", "detect.text_markers", "launch.env", "launch.set", "launch.runtime.wanted_when",
    "capability_evidence", "notes", "map.values", "map.when", "map.requires", "constraint.forbid", "constraint.require",
    "constraint.when", "upscaling.upscalers", "upscaling.fixed_output_when", "frame_log.columns", "prewarm.set", "prewarm.cold_env",
    "prewarm.commands.env", "prewarm.used.set", "prewarm.used.cold_env", "prewarm.used.commands.env", "prewarm.steps",
    "prewarm.used.steps"];

fn walk(path: &str, v: &toml::Value, bad: &mut Vec<String>) {
    match v {
        toml::Value::Table(t) => {
            for (k, x) in t {
                let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                // a variant carries the same keys as a profile
                let key = if path == "variant" { k.clone() } else { p.strip_prefix("variant.").map(str::to_string).unwrap_or_else(|| p.clone()) };
                if path == "variant" && k == "variant" {
                    bad.push(p);
                    continue;
                }
                if !READ.contains(&key.as_str()) && !TEXT_ONLY.contains(&key.as_str()) {
                    bad.push(p);
                    continue;
                }
                if FREE.contains(&key.as_str()) {
                    continue;
                }
                let next = if path.is_empty() && k == "variant" { "variant".to_string() } else if path == "variant" { format!("variant.{k}") } else { p };
                walk(&next, x, bad);
            }
        }
        toml::Value::Array(a) => {
            for x in a.iter().filter(|x| x.is_table()) {
                walk(path, x, bad);
            }
        }
        _ => {}
    }
}

#[test]
fn every_profile_key_is_one_the_definitions_read() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../adapters");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml")).collect();
    files.sort();
    assert!(files.len() > 5, "{files:?}");
    let mut bad = vec![];
    for f in &files {
        let doc: toml::Value = toml::from_str(&std::fs::read_to_string(f).unwrap()).unwrap_or_else(|e| panic!("{f:?}: {e}"));
        let mut here = vec![];
        walk("", &doc, &mut here);
        bad.extend(here.into_iter().map(|k| format!("{}: {k}", f.file_name().unwrap().to_string_lossy())));
    }
    assert!(bad.is_empty(), "keys no definition reads (misspelt, or read nowhere: add them to READ once code reads them):\n{}", bad.join("\n"));
}

#[test]
fn a_misspelt_key_is_found() {
    let doc: toml::Value = toml::from_str("id = \"x\"\n[launch]\nscrub_envs = [\"X_\"]\n[[variant]]\nid = \"y\"\n[variant.shader_cache]\nwrite_preload_marks = true\n").unwrap();
    let mut bad = vec![];
    walk("", &doc, &mut bad);
    assert_eq!(bad, vec!["launch.scrub_envs".to_string(), "variant.shader_cache.write_preload_marks".to_string()]);
}
