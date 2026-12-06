# SPDX-License-Identifier: GPL-3.0-or-later
"""Human-readable Markdown summary of one report."""
from __future__ import annotations


def _f(x, nd=1, unit=""):
    if x is None:
        return "n/a"
    return f"{x:.{nd}f}{unit}"


def _hitch(h: dict) -> str:
    if h["count"] is None:
        return "n/a"
    prefix = {"lower_bound": ">=", "exact_strictly_greater": ""}.get(h["bound"], "")
    return f"{prefix}{h['count']}"


def _stat(s: dict, nd=2) -> str:
    if s["status"] != "measured":
        return "not measured"
    return f"{s['median']:.{nd}f} / {s['peak']:.{nd}f}"


def preset_note(run: dict) -> str:
    """" (base, settings abcdef123456)" or " (custom from <base> <version>, settings ...)"; empty before 1.5.0."""
    p = run["preset"]
    if "kind" not in p:
        return ""
    h = p["settings_hash"][:12]
    if p["kind"] == "base":
        return f" (base, settings {h})"
    b = p.get("based_on")
    return f" (custom from {b['name']} {b['version']}, settings {h})" if b else f" (custom, settings {h})"


def summarize(r: dict) -> str:
    run, prov = r["run"], r["provenance"]
    eff = prov["effective_settings"]
    v = r["validity"]
    out = [f"# {run['scenario']['id']} - {run['run_id']}", ""]
    sc = r.get("shader_cache", {})
    if sc.get("this_run_is_warmup"):
        out += ["> **WARM-UP PASS: these results are discarded by design; do not compare them.**", ""]
    hot = [x for x in sc.get("compiles", {}).get("per_segment", []) if x["measured"] and x.get("lines_with_compiles")]
    if hot:
        out += ["> **WARNING: SHADERS COMPILED DURING MEASUREMENT** in "
                + ", ".join(f"{x['id']} (up to {x['max_being_made']} pipelines at once)" for x in hot)
                + ". Hitches in these segments may be compile stalls, not steady-state performance.", ""]
    before = sc.get("before_run", {})
    if before and before.get("state") != "warm":
        notes = "; ".join(before.get("evidence", {}).get("notes", []))
        out += [f"> **Shader cache before the run: {before.get('state')}**"
                + (f" ({notes})" if notes else "")
                + {True: "; a warm-up pass ran first.", False: "; no warm-up pass ran first."}.get(
                    sc.get("warmup_pass_before"), "; warm-up pass: not recorded."), ""]
    out.append(f"- Report `{r['report_id']}` ({r['schema']}), generated {r['generated_utc']} by gtavi-bench "
               f"{r['generator']['version']}")
    out.append(f"- Scenario {run['scenario']['id']} v{run['scenario']['version']}, path {run['path']['id']} "
               f"v{run['path']['version']} ({run['path']['status']}), preset {run['preset']['id']} v{run['preset']['version']}{preset_note(run)}")
    st = run["settings"]
    custom = (" CUSTOM: " + ", ".join(f"{o['key']} {o['preset_value']} -> {o['value']}" for o in st["overrides"])) if st["custom"] else ""
    out.append(f"- Settings used: {eff['console_profile']}, {eff['output_resolution']}, "
               f"{eff['upscaler']} {eff['upscaler_mode']}, framegen {eff.get('framegen', eff.get('frame_generation'))}, "
               f"cap {'none' if eff['frame_cap_fps'] == 0 else eff['frame_cap_fps']}, {eff['window_mode']}"
               f" ({'as requested' if eff['matches_requested'] else 'DIFFERS: ' + '; '.join(eff['mismatches'])}){custom}")
    out.append(f"- Layer profile {prov['layer']['profile']['id']} ({prov['layer']['profile']['status']}), exe {(prov['layer']['exe_sha256'] or 'n/a')[:12]}, commit "
               f"{prov['layer']['commit'] or 'unknown'}; game build {prov['game']['build']} exe "
               f"{(prov['game']['exe_sha256'] or 'n/a')[:12]}; GPU {prov['machine'].get('gpu') or 'n/a'}")
    sysd = r.get("system", {})
    if sysd.get("status") == "measured":
        g = ", ".join(f"{x['model']} {x.get('vram_mib')} MiB" for x in sysd.get("gpus", []))
        out.append(f"- System: {sysd['cpu'].get('model')} ({sysd['cpu'].get('threads')} threads), "
                   f"{sysd['ram'].get('total_gib')} GiB RAM, {g}; {sysd['os'].get('name')} {sysd['os'].get('build')}")
    else:
        out.append("- System specs: not recorded for this run")
    tl = run["timeline_s"]
    out.append(f"- Launch to first 3D frame {_f(tl.get('launch_to_first_3d_frame_s', tl.get('launch_to_world_s')))} s; exit "
               f"{'graceful' if run['exit']['graceful'] else 'NOT graceful' if run['exit']['graceful'] is False else 'unknown'}"
               f" ({_f(run['exit']['graceful_s'])} s)")
    src = r["frame_time_source"]
    # 1.0.23 (as bench-core's summarize.rs): say what the shots really used; shots flagged
    # FRAMES_FROM_SUMMARY took the port's averages because the per-frame source had no frame there
    words = f"{src['kind']} ({'exact' if src['exact'] else 'approximate'})"
    avg = [s["id"] for s in r.get("shots", []) if "FRAMES_FROM_SUMMARY" in (s.get("flags") or [])]
    if not avg:
        out.append(f"- Frame times: {words}")
    elif len(avg) >= len(r.get("shots", [])):
        out.append("- Frame times: the port's own averages for every shot (approximate); the per-frame source, "
                   f"{words}, had no frame in the measured shots (FRAMES_FROM_SUMMARY)")
    else:
        out.append(f"- Frame times: {words}, except {len(avg)} of {len(r['shots'])} shots, which use the port's own "
                   f"averages (approximate, FRAMES_FROM_SUMMARY): {', '.join(avg)}")
    fg = r["run_summary"].get("framegen", r["run_summary"].get("frame_generation"))
    if fg and fg["rendered_frames"] is not None and fg["displayed_frames"] is not None:
        out.append(f"- Framegen (measured windows): {fg['rendered_frames']} rendered, {fg['displayed_frames']} displayed, "
                   f"{'n/a' if fg['generated_frames'] is None else fg['generated_frames']} generated, "
                   f"ratio {_f(fg['ratio'], 3)}")
    # 1.0.19: what was measured and the warnings, never a validity verdict
    missing = [s["id"] for s in r.get("shots", []) if (s.get("frame_time") or {}).get("median_ms") is None]
    n_shots = len(r.get("shots", []))
    tail = f"; not measured (no frame times): {', '.join(missing)}" if missing else ""
    have = n_shots - len(missing)
    n_avg = min(len(avg), have)
    how = f" ({have - n_avg} per frame, {n_avg} from the port's averages, approximate)" if n_avg else ""
    out.append(f"- Measured: {have} of {n_shots} shots have frame times{how}{tail}")
    out.append(f"- Warnings and notes ({len(v['flags'])}):" if v["flags"] else "- Warnings: none")
    for f in v["flags"]:
        seg = f" [{', '.join(f['segments'])}]" if f.get("segments") else ""
        out.append(f"  - {f['severity']} {f['code']}{seg}: {f['detail']}")
    out += ["", "## Frame times (measured segments)", "",
            "| segment | frames | mean ms | median | p95 | p99 | p99.9 | max | fps | 1% low | 0.1% low | >=50 | >=100 | >=250 | >=1000 | stutter/min |",
            "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    rows = [(s["id"], s["frame_time"]) for s in r["segments"] if s["measured"]]
    rows.append(("**run**", r["run_summary"]["frame_time"]))
    for sid, ft in rows:
        h = ft["hitches"]
        out.append(f"| {sid} | {ft['frames']} | {_f(ft['mean_ms'], 2)} | {_f(ft['median_ms'], 2)} | {_f(ft['p95_ms'], 2)} | "
                   f"{_f(ft['p99_ms'], 2)} | {_f(ft['p99_9_ms'], 2)} | {_f(ft['max_ms'], 1)} | {_f(ft['mean_fps'], 2)} | "
                   f"{_f(ft['low_1pct_fps'], 2)} | {_f(ft['low_0_1pct_fps'], 2)} | {_hitch(h['ge_50ms'])} | "
                   f"{_hitch(h['ge_100ms'])} | {_hitch(h['ge_250ms'])} | {_hitch(h['ge_1000ms'])} | "
                   f"{_f(ft['stutter']['per_minute'], 2)} |")
    if not src["exact"]:
        out.append("")
        out.append("Approximate: percentiles and lows are reconstructed from per-second summaries; '>=50' and '>=100' "
                   "count frames strictly over the threshold; '>=' marks a lower bound.")
    sc = r["process_scope"]
    out += ["", f"## Process memory: pid {sc['pid']} {sc['process_name']}, {sc['label']}", "",
            "median / peak over each window, GiB",
            "",
            "| window | private commit | working set | private WS | hard faults (count, /s) | GPU dedicated | GPU shared |",
            "|---|---|---|---|---|---|---|"]
    mrows = [(s["id"], s["memory"]) for s in r["segments"] if s["measured"]]
    mrows.append(("**run**", r["run_summary"]["memory"]))
    for sid, m in mrows:
        hf = m["hard_faults"]
        hft = "not measured" if hf["status"] != "measured" else f"{hf['count']}, {_f(hf['per_s'], 2)}"
        out.append(f"| {sid} | {_stat(m['private_commit_gib'])} | {_stat(m['working_set_gib'])} | "
                   f"{_stat(m['private_working_set_gib'])} | {hft} | {_stat(m['gpu_dedicated_gib'])} | {_stat(m['gpu_shared_gib'])} |")
    out.append("")
    out.append("Paged-out bytes: not measured. Shared GPU memory is system RAM and is not added to the working set.")
    cpu = r["run_summary"]["cpu"]["process_pct_of_all_logical"]
    out.append(f"Process CPU (% of all logical processors, median / peak): {_stat(cpu, 1)}")
    hc = r["host_context"]
    out += ["", "## Host context (secondary: not the game's usage)", ""]
    if "available_physical_mib" in hc:
        out.append(f"- Available physical memory, MiB (median / highest): {_stat(hc['available_physical_mib'], 0)}")
    if "host_cpu_pct" in hc:
        out.append(f"- Whole-machine CPU %: {_stat(hc['host_cpu_pct'], 1)}")
    for k, s in hc.get("disk_busy_pct", {}).items():
        out.append(f"- {k}: {_stat(s, 1)}")
    out.append(f"- Layer memory-pressure events: {hc.get('layer_memory_pressure_events')}")
    bt = hc.get("before_test", {})
    if bt.get("samples"):
        out.append(f"- Before the test ({bt['window_s']} s): available RAM MiB median {bt['available_physical_mib']['median']}, "
                   f"lowest {bt['available_physical_mib']['lowest']}; CPU {_stat(bt['cpu_total_pct'], 1)} %; "
                   f"GPU memory in use MiB {_stat(bt['gpu_dedicated_in_use_mib'], 0)}")
    else:
        out.append("- Before the test: not measured")
    out += ["", "## Collectors", ""]
    for c in r.get("collectors", []):
        out.append(f"- {c['name']}: {c['status']} ({c['implementation']}; {c['source']})")
    vid = r["recording"]["video"]
    out += ["", f"Recording: {vid.get('path') or 'none'}"
                + (f" (sha256 {vid['sha256'][:12]}, {vid['bytes']} bytes)" if vid.get("sha256") else "")
                + ("" if vid.get("present") else f" - {vid.get('note', 'not present')}")]
    return "\n".join(out) + "\n"
