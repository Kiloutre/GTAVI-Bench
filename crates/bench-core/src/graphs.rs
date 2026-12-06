// SPDX-License-Identifier: GPL-3.0-or-later
//! The HTML report's graphs (owner, 2026-12-06: "i want the html to have a frametimes graph or any
//! kind of useful important graph"; "the ram over time graph should also have a line for vram").
//! Inline SVG drawn by Bench itself: no script, font or image from outside, readable offline.
//!
//! 1. Frame times per shot: every frame over the shot's seconds, min/max decimated so a stall is
//!    never averaged away; the shot's median and 95th percentile (the table's numbers) as guides;
//!    frames of 250 ms and 1 s or more marked; spikes above a capped axis labelled with their time;
//!    ticks for shaders set up and pipelines being made during the shot.
//! 2. The measured pass on one timeline: every shot in order, the loads between them shaded.
//! 3. Frame-time percentiles per shot (50th to 99.9th), ms and fps.
//! 4. The game process's memory over the run: private commit, working set and video memory.
//!
//! The data ([`build`]) comes from the run's raw files at the end of the run and is embedded in the
//! HTML (`script#gtavi-bench-graphs`): without "keep raw data" the raw files are deleted once the
//! HTML is written, so `report --from` draws the graphs again from the embedded copy. Nothing here
//! changes a number of the report: the graphs use the report's own shot windows and frame-time
//! source, a shot from 5 s averages is drawn as steps and says so, and a shot without frames is
//! "not measured", never a line.

use crate::runfolder::RunData;
use serde_json::{json, Value};

pub const GRAPHS_ID: &str = "gtavi-bench-graphs";
pub const SCHEMA: &str = "gtavi-bench/graphs/1";
/// Columns kept per shot (each keeps its smallest and largest frame).
pub const COLS_PER_SHOT: usize = 480;
const MEM_POINTS: usize = 720;
pub const SLOW_MS: f64 = 250.0;
pub const STALL_MS: f64 = 1000.0;
const MAX_SLOW_PER_SHOT: usize = 300;
/// The percentiles of graph 3: (quantile, label).
pub const PERCENTILES: [(f64, &str); 5] = [(0.5, "50th (median)"), (0.9, "90th"), (0.95, "95th"), (0.99, "99th"), (0.999, "99.9th")];
/// Series colours: Okabe-Ito, distinguishable for colour-blind readers, readable on the dark page.
const PALETTE: [&str; 8] = ["#56B4E9", "#E69F00", "#009E73", "#F0E442", "#CC79A7", "#D55E00", "#F3F5F9", "#9AA3B5"];
const LINE: &str = "#14c8a8";
const SLOW_COL: &str = "#E69F00";
const STALL_COL: &str = "#D55E00";
const SHADER_COL: &str = "#F0E442";
const PIPE_COL: &str = "#CC79A7";
const P95_COL: &str = "#56B4E9";
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn r(x: f64, nd: i32) -> f64 {
    let p = 10f64.powi(nd);
    (x * p).round() / p
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

// ---------------------------------------------------------------- data

/// Min/max decimation that keeps every stall: `pts` (t, v) in time order over [0, span) go into
/// `cols` equal columns; each non-empty column keeps its smallest and its largest value in the
/// order they came ([t, v] when they are one value, else [t, v1, v2]; t the column's middle), so
/// a line through the kept points reaches every spike at its full height.
pub fn decimate(pts: &[(f64, f64)], span: f64, cols: usize) -> Vec<Vec<f64>> {
    let cols = cols.max(1);
    let w = (span / cols as f64).max(1e-9);
    let mut out: Vec<Vec<f64>> = vec![];
    // (column, (index, min), (index, max))
    let mut cur: Option<(usize, (usize, f64), (usize, f64))> = None;
    let push = |c: (usize, (usize, f64), (usize, f64)), out: &mut Vec<Vec<f64>>| {
        let t = r((c.0 as f64 + 0.5) * w, 3);
        let (mn, mx) = (c.1, c.2);
        if mn.1 == mx.1 {
            out.push(vec![t, r(mn.1, 2)]);
        } else if mn.0 <= mx.0 {
            out.push(vec![t, r(mn.1, 2), r(mx.1, 2)]);
        } else {
            out.push(vec![t, r(mx.1, 2), r(mn.1, 2)]);
        }
    };
    for (i, &(t, v)) in pts.iter().enumerate() {
        if !v.is_finite() {
            continue;
        }
        let c = ((t / w).floor().max(0.0) as usize).min(cols - 1);
        let same = matches!(cur, Some((cc, _, _)) if cc == c);
        if same {
            if let Some((_, mn, mx)) = cur.as_mut() {
                if v < mn.1 {
                    *mn = (i, v);
                }
                if v > mx.1 {
                    *mx = (i, v);
                }
            }
        } else {
            if let Some(x) = cur.take() {
                push(x, &mut out);
            }
            cur = Some((c, (i, v), (i, v)));
        }
    }
    if let Some(x) = cur {
        push(x, &mut out);
    }
    out
}

/// The percentiles of [`PERCENTILES`] of a set of frame times (the report's own percentile rule).
pub fn percentiles(ms: &[f64]) -> Option<Vec<f64>> {
    if ms.is_empty() {
        return None;
    }
    let mut s = ms.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    Some(PERCENTILES.iter().map(|(q, _)| r(crate::stats::percentile(&s, *q), 2)).collect())
}

fn planned(run: &RunData, ev: &str, id: &str) -> Option<f64> {
    run.markers.iter().find(|m| m.get("event").and_then(Value::as_str) == Some(ev) && m.get("id").and_then(Value::as_str) == Some(id))
        .and_then(|m| m["planned"].as_f64())
}

/// The graphs' data of a run, from its report and its raw files (call before the raw files go).
pub fn build(rep: &Value, run: &RunData) -> Value {
    let t0 = crate::report::find_t0(run, &json!({}), None).0;
    let segs: Vec<&Value> = rep.get("segments").and_then(Value::as_array).into_iter().flatten().filter(|s| s["measured"] == true).collect();
    // each measured segment's window on the run's clock, as the report cuts it
    let win = |seg: &Value| -> Option<(f64, f64)> {
        let id = seg["id"].as_str()?;
        let a = planned(run, "segment-start", id).or_else(|| Some(t0? + seg["start_s"].as_f64()?))?;
        let b = planned(run, "segment-end", id).filter(|b| *b > a).or_else(|| Some(t0? + seg["end_s"].as_f64()?))?;
        Some((a, b))
    };
    let mw: Vec<(f64, f64)> = segs.iter().filter_map(|s| win(s)).collect();
    // the same frame times as the report: its present events when they replaced the port's log
    let by_bench = rep.pointer("/frame_time_source/by").and_then(Value::as_str) == Some("bench");
    let frames: Option<&Vec<(f64, f64)>> = if by_bench { run.present_frames.as_ref().or(run.frames.as_ref()) } else { run.frames.as_ref() };
    let shaders_known = !run.shader_first_uses.is_empty();
    let pipelines_known = run.host_lines.iter().any(|h| h.making.is_some());
    let mut shots = vec![];
    for sh in rep.get("shots").and_then(Value::as_array).into_iter().flatten() {
        let id = sh["id"].as_str().unwrap_or("");
        let seg = segs.iter().find(|s| sh["measured_segment"].as_str().is_some_and(|m| s["id"] == m))
            .or_else(|| segs.iter().find(|s| s["shot"].as_str() == Some(id)));
        let mut o = json!({"id": id, "title": sh["title"].as_str().unwrap_or(id), "kind": "none"});
        if let Some(seg) = seg {
            o["start_s"] = seg["start_s"].clone();
            o["end_s"] = seg["end_s"].clone();
        }
        let n = sh.pointer("/frame_time/frames").and_then(Value::as_f64).unwrap_or(0.0);
        let method = sh.pointer("/frame_time/method").and_then(Value::as_str).unwrap_or("");
        let Some((a, b)) = seg.and_then(|s| win(s)) else {
            o["why"] = json!(if seg.is_none() { "the shot was never measured (no measured window)" } else { "the shot's window is not on the run's clock" });
            shots.push(o);
            continue;
        };
        let dur = b - a;
        o["duration_s"] = json!(r(dur, 3));
        if n <= 0.0 {
            o["why"] = json!("no frame times in this shot's window");
        } else if method.starts_with("exact") {
            match frames {
                Some(fr) => {
                    let mut sel: Vec<(f64, f64)> = fr.iter().filter(|f| crate::report::frame_in_once(f, a, b, &mw))
                        .map(|f| ((f.0 - a).clamp(0.0, dur), f.1)).collect();
                    sel.sort_by(|x, y| x.0.total_cmp(&y.0));
                    if sel.is_empty() {
                        o["why"] = json!("the run's frame times have no frame in this shot's window");
                    } else {
                        let ms: Vec<f64> = sel.iter().map(|f| f.1).collect();
                        let mut slow: Vec<(f64, f64)> = sel.iter().copied().filter(|f| f.1 >= SLOW_MS).collect();
                        let slow_total = slow.len();
                        if slow.len() > MAX_SLOW_PER_SHOT {
                            slow.sort_by(|x, y| y.1.total_cmp(&x.1));
                            slow.truncate(MAX_SLOW_PER_SHOT);
                            slow.sort_by(|x, y| x.0.total_cmp(&y.0));
                        }
                        o["kind"] = json!("per_frame");
                        o["frames"] = json!(sel.len());
                        o["cols"] = json!(decimate(&sel, dur, COLS_PER_SHOT));
                        o["slow"] = json!(slow.iter().map(|f| [r(f.0, 3), r(f.1, 2)]).collect::<Vec<_>>());
                        o["slow_total"] = json!(slow_total);
                        o["pct"] = json!(percentiles(&ms));
                    }
                }
                None => o["why"] = json!("the run's per-frame times were not available when the graphs were made"),
            }
        } else {
            // 5 s averages: one step per average overlapping the window, at its average frame time
            let steps: Vec<[f64; 3]> = run.summary_lines.as_deref().unwrap_or(&[]).iter().filter(|l| l.frames > 0 && l.span_s > 0.0)
                .filter_map(|l| {
                    let s = (l.t_end - l.span_s).max(a);
                    let e = l.t_end.min(b);
                    (e > s).then(|| [r(s - a, 3), r(e - a, 3), r(l.span_s * 1000.0 / l.frames as f64, 2)])
                }).collect();
            if steps.is_empty() {
                o["why"] = json!("the port's averages for this shot were not available when the graphs were made");
            } else {
                o["kind"] = json!("averages");
                o["steps"] = json!(steps);
            }
        }
        // what explains hitches: shaders set up for the first time, pipelines being made
        let mut bins: std::collections::BTreeMap<i64, u64> = Default::default();
        for t in run.shader_first_uses.iter().filter(|t| a <= **t && **t < b) {
            *bins.entry(((t - a) / 0.25).floor() as i64).or_default() += 1;
        }
        o["shaders"] = json!(bins.iter().map(|(k, n)| [r((*k as f64 + 0.5) * 0.25, 3), *n as f64]).collect::<Vec<_>>());
        o["pipelines"] = json!(run.host_lines.iter().filter(|h| a <= h.t && h.t < b)
            .filter_map(|h| h.making.filter(|m| *m > 0).map(|m| [r(h.t - a, 3), m as f64])).collect::<Vec<_>>());
        shots.push(o);
    }
    json!({"schema": SCHEMA,
        "note": "data of the HTML's graphs: per shot, each column's smallest and largest frame (ms) at seconds from the shot's start; frames of 250 ms or more; the game process's memory over the run",
        "shaders_known": shaders_known, "pipelines_known": pipelines_known,
        "shots": shots, "memory": memory(run, t0)})
}

/// The game process's memory over the run (GiB, seconds since launch); Null without samples.
fn memory(run: &RunData, t0: Option<f64>) -> Value {
    let first = run.procmem.first().map(|m| m.t).into_iter().chain(run.gpumem.first().map(|g| g.0)).fold(f64::MAX, f64::min);
    let Some(launch) = run.t_launch().or((first < f64::MAX).then_some(first)) else { return Value::Null };
    let g = |v: Option<f64>| v.filter(|x| x.is_finite() && *x > 0.0).map(|x| x / GIB);
    let rows: Vec<(f64, [Option<f64>; 2])> = run.procmem.iter().map(|m| (m.t - launch, [g(m.private_bytes), g(m.working_set)])).collect();
    let vram: Vec<(f64, [Option<f64>; 2])> = run.gpumem.iter().map(|m| (m.0 - launch, [g(m.1), g(m.2)])).collect();
    let thin = |rows: &[(f64, [Option<f64>; 2])]| -> Vec<Value> {
        // at most MEM_POINTS rows: each bucket keeps its peak of every series (peaks stay visible)
        let per = rows.len().div_ceil(MEM_POINTS).max(1);
        rows.chunks(per).map(|ch| {
            let t = ch.iter().map(|x| x.0).sum::<f64>() / ch.len() as f64;
            let pk = |i: usize| ch.iter().filter_map(|x| x.1[i]).reduce(f64::max).map(|v| r(v, 3));
            json!([r(t, 1), pk(0), pk(1)])
        }).collect()
    };
    let has = |rows: &[(f64, [Option<f64>; 2])]| rows.iter().any(|x| x.1.iter().any(Option::is_some));
    if !has(&rows) && !has(&vram) {
        return Value::Null;
    }
    let total = run.system.as_ref().and_then(|s| s.pointer("/gpu/vram_mib").or_else(|| find_key(s, "vram_mib"))).and_then(Value::as_f64);
    // 1.0.24: after a second start the run folder's samplers are the second start's (the first
    // start's files were moved into attempt-1): the graph shows that start and says so
    let attempt = run.event("relaunch", &[]).and_then(|e| e["attempt"].as_u64());
    json!({"t0_from_launch_s": t0.map(|t| r(t - launch, 3)), "attempt": attempt,
        "process": if has(&rows) { json!(thin(&rows)) } else { Value::Null },
        "gpu": if has(&vram) { json!(thin(&vram)) } else { Value::Null },
        "gpu_total_gib": total.map(|m| r(m / 1024.0, 2))})
}

fn find_key<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(k).or_else(|| m.values().find_map(|x| find_key(x, k))),
        Value::Array(a) => a.iter().find_map(|x| find_key(x, k)),
        _ => None,
    }
}

/// Graph data from an older HTML's embedded frame series (each bucket's longest frame only).
pub fn from_frame_series(rep: &Value, series: &Value) -> Value {
    let segs: Vec<&Value> = rep.get("segments").and_then(Value::as_array).into_iter().flatten().filter(|s| s["measured"] == true).collect();
    let mut shots = vec![];
    for s in series["shots"].as_array().into_iter().flatten() {
        let id = s["id"].as_str().unwrap_or("");
        let seg = segs.iter().find(|g| g["shot"].as_str() == Some(id) || g["id"].as_str() == Some(id));
        let pts: Vec<(f64, f64)> = s["t"].as_array().into_iter().flatten().zip(s["ms"].as_array().into_iter().flatten())
            .filter_map(|(t, m)| Some((t.as_f64()?, m.as_f64()?))).collect();
        let title = rep.get("shots").and_then(Value::as_array).into_iter().flatten().find(|x| x["id"] == id)
            .and_then(|x| x["title"].as_str()).unwrap_or(id);
        shots.push(json!({"id": id, "title": title, "kind": "per_frame", "older": true,
            "start_s": seg.map(|g| g["start_s"].clone()).unwrap_or(Value::Null), "end_s": seg.map(|g| g["end_s"].clone()).unwrap_or(Value::Null),
            "duration_s": s["duration_s"], "cols": pts.iter().map(|p| [p.0, p.1]).collect::<Vec<_>>(),
            "slow": pts.iter().filter(|p| p.1 >= SLOW_MS).map(|p| [p.0, p.1]).collect::<Vec<_>>()}));
    }
    json!({"schema": SCHEMA, "from_older_series": true, "shaders_known": false, "pipelines_known": false, "shots": shots, "memory": Value::Null})
}

// ---------------------------------------------------------------- drawing helpers

fn nice_step(range: f64, max_ticks: f64) -> f64 {
    let raw = (range / max_ticks).max(1e-9);
    let mag = 10f64.powf(raw.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if m * mag >= raw - 1e-12 {
            return m * mag;
        }
    }
    10.0 * mag
}

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 { format!("{:.0}", v) } else if v >= 10.0 { format!("{v:.1}") } else { format!("{v:.2}").trim_end_matches('0').trim_end_matches('.').to_string() }
}

fn ms_label(v: f64) -> String {
    if v >= 1000.0 { format!("{:.2} s", v / 1000.0) } else { format!("{v:.0} ms") }
}

/// The y axis's top for frame times: the data's peak, but capped (spikes above it are labelled)
/// when a few stalls would flatten everything else. Returns (top, step).
pub fn frame_top(maxv: f64, p99: f64, median: f64) -> (f64, f64) {
    let cap = (p99 * 2.5).max(median * 4.0).max(100.0);
    let want = if maxv <= cap { maxv * 1.1 } else { cap }.max(40.0);
    let step = nice_step(want, 5.0);
    ((want / step).ceil() * step, step)
}

struct Plot {
    l: f64,
    r: f64,
    t: f64,
    b: f64,
    x0: f64,
    x1: f64,
    top: f64,
}

impl Plot {
    fn x(&self, v: f64) -> f64 {
        self.l + (self.r - self.l) * ((v - self.x0) / (self.x1 - self.x0).max(1e-9)).clamp(0.0, 1.0)
    }
    fn y(&self, v: f64) -> f64 {
        self.b - (self.b - self.t) * (v / self.top).clamp(0.0, 1.0)
    }
    /// y grid with labels, x ticks with labels.
    fn axes(&self, ystep: f64, yunit: &str, xstep: f64, xunit: &str, xoff: f64) -> String {
        let mut s = String::new();
        let mut v = 0.0;
        while v <= self.top + 1e-9 {
            let y = self.y(v);
            s += &format!("<line x1={:.1} x2={:.1} y1={y:.1} y2={y:.1} stroke=\"rgba(255,255,255,.09)\"/><text x={:.1} y={:.1} text-anchor=end>{} {yunit}</text>",
                self.l, self.r, self.l - 5.0, y + 4.0, fmt_num(v));
            v += ystep;
        }
        let mut v = (self.x0 / xstep).ceil() * xstep;
        while v <= self.x1 + 1e-9 {
            let x = self.x(v);
            s += &format!("<line x1={x:.1} x2={x:.1} y1={:.1} y2={:.1} stroke=\"rgba(255,255,255,.3)\"/><text x={x:.1} y={:.1} text-anchor=middle>{} {xunit}</text>",
                self.b, self.b + 4.0, self.b + 30.0, fmt_num(v - xoff));
            v += xstep;
        }
        s += &format!("<line x1={:.1} x2={:.1} y1={:.1} y2={:.1} stroke=\"rgba(255,255,255,.35)\"/>", self.l, self.r, self.b, self.b);
        s
    }
}

fn svg_open(w: f64, h: f64, label: &str) -> String {
    format!("<svg viewBox=\"0 0 {w} {h}\" width=\"100%\" role=img aria-label=\"{}\" style=\"display:block\">", esc(label))
}

fn y_title(text: &str, plot: &Plot) -> String {
    let cy = (plot.t + plot.b) / 2.0;
    format!("<text x=14 y={cy:.1} text-anchor=middle transform=\"rotate(-90 14 {cy:.1})\">{}</text>", esc(text))
}

fn x_title(text: &str, plot: &Plot) -> String {
    format!("<text x={:.1} y={:.1} text-anchor=middle>{}</text>", (plot.l + plot.r) / 2.0, plot.b + 46.0, esc(text))
}

fn marker(x: f64, y: f64, ms: f64, at: &str) -> String {
    let title = format!("<title>a frame of {} {at}</title>", ms_label(ms));
    if ms >= STALL_MS {
        format!("<g>{title}<path d=\"M{x:.1} {:.1}L{:.1} {y:.1}L{x:.1} {:.1}L{:.1} {y:.1}Z\" fill=\"{STALL_COL}\" stroke=\"#fff\" stroke-width=1/></g>",
            y - 6.0, x + 6.0, y + 6.0, x - 6.0)
    } else {
        format!("<g>{title}<path d=\"M{x:.1} {:.1}L{:.1} {:.1}L{:.1} {:.1}Z\" fill=\"{SLOW_COL}\"/></g>", y - 5.0, x + 4.5, y + 3.5, x - 4.5, y + 3.5)
    }
}

/// Labels for the spikes above the axis's top: one per group of nearby columns (its largest).
fn clipped_labels(spikes: &[(f64, f64)], plot: &Plot, gap: f64) -> String {
    let mut groups: Vec<(f64, f64)> = vec![];
    for &(x, v) in spikes {
        match groups.last_mut() {
            Some(g) if x - g.0 < gap => {
                if v > g.1 {
                    *g = (x, v);
                }
            }
            _ => groups.push((x, v)),
        }
    }
    groups.iter().map(|(x, v)| format!("<g><title>above the top of the chart: a frame of {}</title><path d=\"M{x:.1} {:.1}l-4 6h8z\" fill=\"#f3f5f9\"/><text x={x:.1} y={:.1} text-anchor=middle style=\"fill:#f3f5f9;font-weight:700\">{}</text></g>",
        ms_label(*v), plot.t - 1.0, plot.t - 8.0, ms_label(*v))).collect()
}

fn swatch_line(col: &str, dash: &str, w: f64) -> String {
    format!("<svg width=26 height=12 style=\"vertical-align:middle\"><line x1=1 x2=25 y1=6 y2=6 stroke=\"{col}\" stroke-width={w}{}/></svg>",
        if dash.is_empty() { String::new() } else { format!(" stroke-dasharray=\"{dash}\"") })
}

const STYLE: &str = "<style>.gcap{color:var(--grey);font-size:12.5px;margin:6px 0 10px}.glg{display:flex;flex-wrap:wrap;gap:4px 18px;font-size:12px;color:var(--grey);margin:6px 0}.glg span{white-space:nowrap}.gshot{margin:14px 0 2px;font-size:13.5px}</style>";

fn shots_of(g: &Value) -> Vec<&Value> {
    g["shots"].as_array().into_iter().flatten().collect()
}

fn report_shot<'a>(rep: &'a Value, id: &str) -> Option<&'a Value> {
    rep.get("shots").and_then(Value::as_array).into_iter().flatten().find(|s| s["id"].as_str() == Some(id))
}

fn fv(v: &Value, p: &str) -> Option<f64> {
    v.pointer(p).and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// Every point a shot's columns hold, (t, v) in order.
fn col_points(sh: &Value) -> Vec<(f64, f64)> {
    let mut v = vec![];
    for c in sh["cols"].as_array().into_iter().flatten().filter_map(Value::as_array) {
        let t = c.first().and_then(Value::as_f64).unwrap_or(0.0);
        for x in c.iter().skip(1).filter_map(Value::as_f64) {
            v.push((t, x));
        }
    }
    v
}

fn pairs(sh: &Value, key: &str) -> Vec<(f64, f64)> {
    sh[key].as_array().into_iter().flatten().filter_map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?))).collect()
}

// ---------------------------------------------------------------- graph 1

fn shot_chart(rep: &Value, sh: &Value, g: &Value) -> String {
    let id = sh["id"].as_str().unwrap_or("");
    let rs = report_shot(rep, id);
    let kind = sh["kind"].as_str().unwrap_or("none");
    let dur = sh["duration_s"].as_f64().or_else(|| Some(sh["end_s"].as_f64()? - sh["start_s"].as_f64()?)).unwrap_or(0.0);
    let frames = rs.and_then(|s| fv(s, "/frame_time/frames")).unwrap_or(0.0);
    let how = match kind {
        "per_frame" if sh["older"] == true => "every frame (an earlier Bench kept each bucket's longest frame only)".to_string(),
        "per_frame" => format!("{frames:.0} frames, per frame"),
        "averages" => format!("{frames:.0} frames, from 5 s averages, not per frame"),
        _ => "not measured".to_string(),
    };
    let mut h = format!("<p class=gshot><b>{}</b> <span class=dim>{} &middot; {}</span></p>", esc(sh["title"].as_str().unwrap_or(id)), esc(id), esc(&how));
    if kind == "none" || dur <= 0.0 {
        return h + &format!("<p class=muted>Not measured: {}.</p>", esc(sh["why"].as_str().unwrap_or("no frame times in this shot's window")));
    }
    let med = rs.and_then(|s| fv(s, "/frame_time/median_ms"));
    let p95 = rs.and_then(|s| fv(s, "/frame_time/p95_ms"));
    let p99 = rs.and_then(|s| fv(s, "/frame_time/p99_ms")).or(p95).unwrap_or(33.3);
    let pts = col_points(sh);
    let steps: Vec<Vec<f64>> = sh["steps"].as_array().into_iter().flatten().filter_map(|s| s.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect())).collect();
    let maxv = pts.iter().map(|p| p.1).chain(steps.iter().filter_map(|s| s.get(2).copied())).fold(0.0, f64::max);
    let (top, ystep) = frame_top(maxv, p99, med.unwrap_or(16.7));
    let (w, hgt) = (1060.0, 246.0);
    let plot = Plot { l: 64.0, r: 900.0, t: 26.0, b: 192.0, x0: 0.0, x1: dur, top };
    let mut s = svg_open(w, hgt, &format!("frame times of shot {id}"));
    s += &plot.axes(ystep, "ms", nice_step(dur, 8.0), "s", 0.0);
    s += &y_title("frame time (ms)", &plot);
    s += &x_title("seconds into the shot", &plot);
    let mut spikes: Vec<(f64, f64)> = vec![];
    if kind == "per_frame" {
        let line: Vec<String> = pts.iter().map(|(t, v)| format!("{:.1},{:.1}", plot.x(*t), plot.y(*v))).collect();
        s += &format!("<polyline fill=none stroke=\"{LINE}\" stroke-width=1.2 stroke-linejoin=round points=\"{}\"/>", line.join(" "));
        spikes = pts.iter().filter(|p| p.1 > top).map(|p| (plot.x(p.0), p.1)).collect();
    } else {
        let mut d = String::new();
        for st in &steps {
            if let &[a, b, v] = st.as_slice() {
                d += &format!("M{:.1} {:.1}H{:.1}", plot.x(a), plot.y(v), plot.x(b));
                if v > top {
                    spikes.push((plot.x((a + b) / 2.0), v));
                }
            }
        }
        s += &format!("<path d=\"{d}\" fill=none stroke=\"{LINE}\" stroke-width=2.4/>");
    }
    // guides: the shot's median and 95th percentile, the table's numbers
    let mut lab: Vec<(f64, String, &str)> = vec![];
    if let Some(m) = med {
        let y = plot.y(m);
        s += &format!("<line x1={:.1} x2={:.1} y1={y:.1} y2={y:.1} stroke=\"#f3f5f9\" stroke-width=1.2 stroke-dasharray=\"6 4\"/>", plot.l, plot.r);
        lab.push((y, format!("median {m:.1} ms"), "#f3f5f9"));
    }
    if let Some(p) = p95.filter(|p| *p <= top) {
        let y = plot.y(p);
        s += &format!("<line x1={:.1} x2={:.1} y1={y:.1} y2={y:.1} stroke=\"{P95_COL}\" stroke-width=1.2 stroke-dasharray=\"10 3 2 3\"/>", plot.l, plot.r);
        lab.push((y, format!("95th percentile {p:.1} ms"), P95_COL));
    }
    if lab.len() == 2 && (lab[0].0 - lab[1].0).abs() < 13.0 {
        lab[1].0 = lab[0].0 - 13.0;
    }
    for (y, t, c) in &lab {
        s += &format!("<text x={:.1} y={:.1} style=\"fill:{c}\">{}</text>", plot.r + 6.0, y + 4.0, esc(t));
    }
    for (t, ms) in pairs(sh, "slow") {
        s += &marker(plot.x(t), plot.y(ms.min(top)), ms, &format!("at {t:.2} s"));
    }
    s += &clipped_labels(&spikes, &plot, 46.0);
    // what explains hitches, under the time axis
    for (t, n) in pairs(sh, "shaders") {
        let x = plot.x(t);
        s += &format!("<g><title>{n:.0} shader{} set up for the first time near {t:.2} s</title><line x1={x:.1} x2={x:.1} y1={:.1} y2={:.1} stroke=\"{SHADER_COL}\" stroke-width=2/></g>",
            if n == 1.0 { "" } else { "s" }, plot.b + 5.0, plot.b + 12.0);
    }
    for (t, n) in pairs(sh, "pipelines") {
        let x = plot.x(t);
        s += &format!("<g><title>{n:.0} pipelines being made (the port's 5 s stats line ending at {t:.1} s)</title><rect x={:.1} y={:.1} width=4 height=6 fill=\"{PIPE_COL}\"/></g>",
            x - 2.0, plot.b + 13.0);
    }
    let _ = g;
    h += &s;
    h + "</svg>"
}

fn legend_frames(g: &Value, any_avg: bool) -> String {
    let shots = shots_of(g);
    let any = |k: &str| shots.iter().any(|s| s[k].as_array().is_some_and(|a| !a.is_empty()));
    let mut l = vec![
        format!("<span>{} frame time of each frame (each pixel column keeps its shortest and longest frame, so no stall is smoothed away)</span>", swatch_line(LINE, "", 1.5)),
    ];
    if any_avg {
        l.push(format!("<span>{} a 5 s average of the port (shots without per-frame times)</span>", swatch_line(LINE, "", 3.0)));
    }
    l.push(format!("<span>{} the shot's median frame time</span>", swatch_line("#f3f5f9", "6 4", 1.5)));
    l.push(format!("<span>{} the shot's 95th percentile</span>", swatch_line(P95_COL, "10 3 2 3", 1.5)));
    l.push(format!("<span><svg width=12 height=12 style=\"vertical-align:middle\"><path d=\"M6 1L11 10H1Z\" fill=\"{SLOW_COL}\"/></svg> a frame of 250 ms or more</span>"));
    l.push(format!("<span><svg width=14 height=14 style=\"vertical-align:middle\"><path d=\"M7 1L13 7L7 13L1 7Z\" fill=\"{STALL_COL}\" stroke=\"#fff\"/></svg> a frame of 1 s or more</span>"));
    l.push("<span><b style=\"color:#f3f5f9\">&#9650; <i>time</i></b> a frame above the top of the chart, labelled with its real time</span>".into());
    if any("shaders") {
        l.push(format!("<span><svg width=10 height=12 style=\"vertical-align:middle\"><line x1=5 x2=5 y1=2 y2=11 stroke=\"{SHADER_COL}\" stroke-width=2/></svg> shaders set up for the first time (the port's \u{201c}shader translated\u{201d} lines)</span>"));
    }
    if any("pipelines") {
        l.push(format!("<span><svg width=10 height=12 style=\"vertical-align:middle\"><rect x=3 y=3 width=4 height=6 fill=\"{PIPE_COL}\"/></svg> pipelines being made (the port's 5 s stats line)</span>"));
    }
    let mut h = format!("<div class=glg>{}</div>", l.join(""));
    if g["shaders_known"] == false && g["from_older_series"] != true {
        h += "<p class=dim>This port prints no \u{201c}shader translated\u{201d} lines, so no shader ticks can be drawn.</p>";
    }
    h
}

// ---------------------------------------------------------------- graph 2

fn pass_chart(rep: &Value, g: &Value) -> String {
    let shots: Vec<&Value> = shots_of(g).into_iter().filter(|s| s["start_s"].as_f64().is_some() && s["end_s"].as_f64().is_some()).collect();
    if shots.is_empty() {
        return "<p class=muted>No shot has a measured window on the run's clock, so there is no measured pass to draw.</p>".into();
    }
    let span = |s: &Value| (s["start_s"].as_f64().unwrap_or(0.0), s["end_s"].as_f64().unwrap_or(0.0));
    let x0 = shots.iter().map(|s| span(s).0).fold(f64::MAX, f64::min);
    let x1 = shots.iter().map(|s| span(s).1).fold(f64::MIN, f64::max);
    let mut all: Vec<(f64, f64)> = vec![];
    for s in &shots {
        let a = span(s).0;
        all.extend(col_points(s).into_iter().map(|(t, v)| (a + t, v)));
    }
    let stepmax = shots.iter().flat_map(|s| s["steps"].as_array().into_iter().flatten()).filter_map(|x| x.get(2).and_then(Value::as_f64)).fold(0.0, f64::max);
    let maxv = all.iter().map(|p| p.1).fold(stepmax, f64::max);
    let p99 = shots.iter().filter_map(|s| report_shot(rep, s["id"].as_str().unwrap_or("")).and_then(|r| fv(r, "/frame_time/p99_ms"))).fold(0.0, f64::max);
    let mut meds: Vec<f64> = shots.iter().filter_map(|s| report_shot(rep, s["id"].as_str().unwrap_or("")).and_then(|r| fv(r, "/frame_time/median_ms"))).collect();
    meds.sort_by(|a, b| a.total_cmp(b));
    let med = meds.get(meds.len() / 2).copied().unwrap_or(16.7);
    let (top, ystep) = frame_top(maxv, if p99 > 0.0 { p99 } else { med * 2.0 }, med);
    let plot = Plot { l: 64.0, r: 1040.0, t: 44.0, b: 214.0, x0, x1, top };
    let mut s = svg_open(1060.0, 268.0, "frame time over the whole measured pass");
    // shots' spans and the loads between them
    let mut sorted = shots.clone();
    sorted.sort_by(|a, b| span(a).0.total_cmp(&span(b).0));
    for (i, sh) in sorted.iter().enumerate() {
        let (a, b) = span(sh);
        let (xa, xb) = (plot.x(a), plot.x(b));
        let id = sh["id"].as_str().unwrap_or("");
        s += &format!("<g><title>shot {}: {} ({:.1} s to {:.1} s of the pass)</title><rect x={xa:.1} y={:.1} width={:.1} height={:.1} fill=\"rgba(255,255,255,{})\"/>",
            i + 1, esc(id), a - x0, b - x0, plot.t, (xb - xa).max(0.5), plot.b - plot.t, if i % 2 == 0 { ".035" } else { ".06" });
        let name = if (xb - xa) > id.len() as f64 * 6.2 + 16.0 { format!("{} {}", i + 1, id) } else { format!("{}", i + 1) };
        s += &format!("<text x={:.1} y={:.1} text-anchor=middle style=\"fill:#f3f5f9\">{}</text></g>", (xa + xb) / 2.0, plot.t - 8.0, esc(&name));
        if let Some(next) = sorted.get(i + 1) {
            let na = span(next).0;
            if na - b > 0.05 {
                let (la, lb) = (plot.x(b), plot.x(na));
                let w = lb - la;
                s += &format!("<g><title>loading between shots, not measured: {:.1} s</title><rect x={la:.1} y={:.1} width={w:.1} height={:.1} fill=\"url(#gload)\"/>",
                    na - b, plot.t, plot.b - plot.t);
                let txt = if w > 130.0 { "loading (not measured)" } else if w > 52.0 { "loading" } else { "" };
                if !txt.is_empty() {
                    s += &format!("<text x={:.1} y={:.1} text-anchor=middle>{txt}</text>", (la + lb) / 2.0, (plot.t + plot.b) / 2.0);
                }
                s += "</g>";
            }
        }
    }
    s += "<defs><pattern id=gload width=8 height=8 patternUnits=userSpaceOnUse patternTransform=\"rotate(45)\"><rect width=8 height=8 fill=\"rgba(139,147,167,.10)\"/><line x1=0 y1=0 x2=0 y2=8 stroke=\"rgba(139,147,167,.35)\" stroke-width=2/></pattern></defs>";
    s += &plot.axes(ystep, "ms", nice_step(x1 - x0, 10.0), "s", x0);
    // reference: 33.3 ms is 30 fps (the score's anchor)
    if 33.333 < top {
        let y = plot.y(33.333);
        s += &format!("<line x1={:.1} x2={:.1} y1={y:.1} y2={y:.1} stroke=\"rgba(255,255,255,.35)\" stroke-dasharray=\"2 3\"/><text x={:.1} y={:.1}>33.3 ms = 30 fps</text>",
            plot.l, plot.r, plot.l + 4.0, y - 3.0);
    }
    s += &y_title("frame time (ms)", &plot);
    s += &x_title("seconds into the measured pass (the loads between shots included)", &plot);
    let mut spikes = vec![];
    for sh in &sorted {
        let (a, b) = span(sh);
        let cols = ((plot.x(b) - plot.x(a)).round() as usize).max(2);
        match sh["kind"].as_str() {
            Some("per_frame") => {
                let pts = col_points(sh);
                let dec = decimate(&pts, b - a, cols);
                let line: Vec<String> = dec.iter().flat_map(|c| c.iter().skip(1).map(|v| format!("{:.1},{:.1}", plot.x(a + c[0]), plot.y(*v))).collect::<Vec<_>>()).collect();
                s += &format!("<polyline fill=none stroke=\"{LINE}\" stroke-width=1 stroke-linejoin=round points=\"{}\"/>", line.join(" "));
                spikes.extend(pts.iter().filter(|p| p.1 > top).map(|p| (plot.x(a + p.0), p.1)));
            }
            Some("averages") => {
                let mut d = String::new();
                for st in sh["steps"].as_array().into_iter().flatten().filter_map(Value::as_array) {
                    let v: Vec<f64> = st.iter().filter_map(Value::as_f64).collect();
                    if let &[sa, sb, ms] = v.as_slice() {
                        d += &format!("M{:.1} {:.1}H{:.1}", plot.x(a + sa), plot.y(ms), plot.x(a + sb));
                        if ms > top {
                            spikes.push((plot.x(a + (sa + sb) / 2.0), ms));
                        }
                    }
                }
                s += &format!("<path d=\"{d}\" fill=none stroke=\"{LINE}\" stroke-width=2.4/>");
            }
            _ => {
                s += &format!("<text x={:.1} y={:.1} text-anchor=middle>not measured</text>", (plot.x(a) + plot.x(b)) / 2.0, plot.b - 12.0);
            }
        }
        for (t, ms) in pairs(sh, "slow") {
            s += &marker(plot.x(a + t), plot.y(ms.min(top)), ms, &format!("in {} at {t:.2} s", sh["id"].as_str().unwrap_or("")));
        }
    }
    spikes.sort_by(|a, b| a.0.total_cmp(&b.0));
    s += &clipped_labels(&spikes, &plot, 60.0);
    s + "</svg>"
}

// ---------------------------------------------------------------- graph 3

/// One shot's percentiles: computed from its frames when the graph data has them, else the
/// report's own (the 90th is not in a report). (values, from averages)
fn shot_pcts(rep: &Value, sh: Option<&Value>, rs: &Value) -> (Vec<Option<f64>>, bool) {
    if let Some(p) = sh.and_then(|s| s["pct"].as_array()) {
        return (p.iter().map(Value::as_f64).collect(), false);
    }
    let _ = rep;
    let ft = &rs["frame_time"];
    if !fv(ft, "/frames").is_some_and(|n| n > 0.0) {
        return (vec![None; 5], false);
    }
    let avg = !ft["method"].as_str().unwrap_or("").starts_with("exact");
    (vec![fv(ft, "/median_ms"), None, fv(ft, "/p95_ms"), fv(ft, "/p99_ms"), fv(ft, "/p99_9_ms")], avg)
}

fn pct_chart(rep: &Value, g: Option<&Value>) -> String {
    let rshots: Vec<&Value> = rep.get("shots").and_then(Value::as_array).into_iter().flatten().collect();
    let gsh = |id: &str| g.and_then(|g| shots_of(g).into_iter().find(|s| s["id"].as_str() == Some(id)));
    let rows: Vec<(String, Vec<Option<f64>>, bool)> = rshots.iter().map(|rs| {
        let id = rs["id"].as_str().unwrap_or("").to_string();
        let (p, avg) = shot_pcts(rep, gsh(&id), rs);
        (id, p, avg)
    }).collect();
    let vals: Vec<f64> = rows.iter().flat_map(|r| r.1.iter().flatten().copied()).filter(|v| *v > 0.0).collect();
    if vals.is_empty() {
        return "<p class=muted>Not measured: no shot has frame times.</p>".into();
    }
    let lo_v = vals.iter().copied().fold(f64::MAX, f64::min) * 0.8;
    let hi_v = vals.iter().copied().fold(0.0, f64::max) * 1.2;
    let ticks: Vec<f64> = (-1..6).flat_map(|k| [1.0, 2.0, 5.0].map(|m| m * 10f64.powi(k))).collect();
    let lo = ticks.iter().copied().filter(|t| *t <= lo_v).fold(0.1, f64::max);
    let hi = ticks.iter().copied().find(|t| *t >= hi_v).unwrap_or(hi_v);
    let (l, rr, t, b) = (70.0, 960.0, 20.0, 246.0);
    let y = |v: f64| b - (b - t) * ((v.max(lo).ln() - lo.ln()) / (hi.ln() - lo.ln())).clamp(0.0, 1.0);
    let x = |i: usize| l + (i as f64 + 0.5) * (rr - l) / 5.0;
    let mut s = svg_open(1060.0, 300.0, "frame-time percentiles per shot");
    for tk in ticks.iter().copied().filter(|v| *v >= lo && *v <= hi) {
        let yy = y(tk);
        let fps = 1000.0 / tk;
        s += &format!("<line x1={l} x2={rr} y1={yy:.1} y2={yy:.1} stroke=\"rgba(255,255,255,.09)\"/><text x={:.1} y={:.1} text-anchor=end>{} ms</text><text x={:.1} y={:.1}>{} fps</text>",
            l - 5.0, yy + 4.0, fmt_num(tk), rr + 6.0, yy + 4.0, if fps >= 10.0 { format!("{fps:.0}") } else { format!("{fps:.1}") });
    }
    for (i, (_, lbl)) in PERCENTILES.iter().enumerate() {
        s += &format!("<text x={:.1} y={:.1} text-anchor=middle>{lbl}</text>", x(i), b + 18.0);
    }
    s += &format!("<text x={:.1} y={:.1} text-anchor=middle>percentile of the shot's frames: the frame time that this share of its frames stays at or under</text>", (l + rr) / 2.0, b + 40.0);
    let cy = (t + b) / 2.0;
    s += &format!("<text x=14 y={cy:.1} text-anchor=middle transform=\"rotate(-90 14 {cy:.1})\">frame time (ms, log scale)</text>");
    s += &format!("<text x=1052 y={cy:.1} text-anchor=middle transform=\"rotate(90 1052 {cy:.1})\">the same as frames per second</text>");
    let mut legend = vec![];
    for (k, (id, p, avg)) in rows.iter().enumerate() {
        let col = PALETTE[k % PALETTE.len()];
        let dash = if *avg { " stroke-dasharray=\"2 3\"" } else if k >= PALETTE.len() { " stroke-dasharray=\"7 3\"" } else { "" };
        let pts: Vec<(usize, f64)> = p.iter().enumerate().filter_map(|(i, v)| v.map(|v| (i, v))).collect();
        if pts.is_empty() {
            legend.push(format!("<span>{}: not measured (no frame times)</span>", esc(id)));
            continue;
        }
        let line: Vec<String> = pts.iter().map(|(i, v)| format!("{:.1},{:.1}", x(*i), y(*v))).collect();
        s += &format!("<polyline fill=none stroke=\"{col}\" stroke-width=1.6{dash} points=\"{}\"/>", line.join(" "));
        for (i, v) in &pts {
            let (xx, yy) = (x(*i), y(*v));
            let shape = match k % 4 {
                0 => format!("<circle cx={xx:.1} cy={yy:.1} r=3.5 fill=\"{col}\"/>"),
                1 => format!("<rect x={:.1} y={:.1} width=7 height=7 fill=\"{col}\"/>", xx - 3.5, yy - 3.5),
                2 => format!("<path d=\"M{xx:.1} {:.1}L{:.1} {:.1}H{:.1}Z\" fill=\"{col}\"/>", yy - 4.5, xx + 4.5, yy + 3.5, xx - 4.5),
                _ => format!("<path d=\"M{xx:.1} {:.1}L{:.1} {yy:.1}L{xx:.1} {:.1}L{:.1} {yy:.1}Z\" fill=\"{col}\"/>", yy - 4.5, xx + 4.5, yy + 4.5, xx - 4.5),
            };
            s += &format!("<g><title>{}: {} percentile {v:.1} ms ({:.1} fps){}</title>{shape}</g>", esc(id), PERCENTILES[*i].1, 1000.0 / v,
                if *avg { ", from 5 s averages" } else { "" });
        }
        legend.push(format!("<span>{} {}{}</span>", swatch_line(col, if *avg { "2 3" } else if k >= PALETTE.len() { "7 3" } else { "" }, 2.0), esc(id),
            if *avg { " (from 5 s averages, not per frame; approximate)" } else { "" }));
    }
    s += "</svg>";
    s + &format!("<div class=glg>{}</div>", legend.join(""))
}

// ---------------------------------------------------------------- graph 4

fn memory_chart(rep: &Value, g: Option<&Value>) -> String {
    let Some(m) = g.map(|g| &g["memory"]).filter(|m| m.is_object()) else {
        return "<p class=muted>This run has no game-process memory samples over time in this file (an HTML from an earlier Bench, \
            or a report without its run folder), so the memory graph is left out.</p>".into();
    };
    let rows = |k: &str| -> Vec<(f64, Option<f64>, Option<f64>)> {
        m[k].as_array().into_iter().flatten().filter_map(|r| Some((r.get(0)?.as_f64()?, r.get(1).and_then(Value::as_f64), r.get(2).and_then(Value::as_f64)))).collect()
    };
    let (pm, gm) = (rows("process"), rows("gpu"));
    let gtotal = m["gpu_total_gib"].as_f64();
    let tmax = pm.iter().chain(gm.iter()).map(|r| r.0).fold(1.0, f64::max);
    let vmax = pm.iter().chain(gm.iter()).flat_map(|r| [r.1, r.2]).flatten().fold(0.5, f64::max);
    // the GPU's total only as a guide when it is near the data (it would flatten the lines)
    let show_total = gtotal.filter(|t| *t <= vmax * 1.6);
    let want = show_total.unwrap_or(0.0).max(vmax) * 1.1;
    let ystep = nice_step(want, 5.0);
    let plot = Plot { l: 64.0, r: 860.0, t: 30.0, b: 214.0, x0: 0.0, x1: tmax, top: (want / ystep).ceil() * ystep };
    let mut s = svg_open(1060.0, 268.0, "game process memory over the run");
    // the shots' spans
    if let Some(off) = m["t0_from_launch_s"].as_f64() {
        for (i, sh) in g.map(shots_of).unwrap_or_default().iter().enumerate() {
            let (Some(a), Some(b)) = (sh["start_s"].as_f64(), sh["end_s"].as_f64()) else { continue };
            let (xa, xb) = (plot.x(off + a), plot.x(off + b));
            s += &format!("<g><title>shot {}: {}</title><rect x={xa:.1} y={:.1} width={:.1} height={:.1} fill=\"rgba(255,255,255,.06)\"/><text x={:.1} y={:.1} text-anchor=middle style=\"fill:#f3f5f9\">{}</text></g>",
                i + 1, esc(sh["id"].as_str().unwrap_or("")), plot.t, (xb - xa).max(0.5), plot.b - plot.t, (xa + xb) / 2.0, plot.t - 6.0, i + 1);
        }
    }
    s += &plot.axes(ystep, "GiB", nice_step(tmax, 10.0), "s", 0.0);
    s += &y_title("memory (GiB)", &plot);
    s += &x_title("seconds since the game was launched (numbered bands: the measured shots)", &plot);
    let mut series: Vec<(String, &str, &str, f64)> = vec![];
    let mut draw = |pts: Vec<(f64, f64)>, name: &str, col: &'static str, dash: &'static str, w: f64, s: &mut String| {
        if pts.is_empty() {
            return;
        }
        let line: Vec<String> = pts.iter().map(|(t, v)| format!("{:.1},{:.1}", plot.x(*t), plot.y(*v))).collect();
        s.push_str(&format!("<polyline fill=none stroke=\"{col}\" stroke-width={w}{} points=\"{}\"/>",
            if dash.is_empty() { String::new() } else { format!(" stroke-dasharray=\"{dash}\"") }, line.join(" ")));
        let peak = pts.iter().map(|p| p.1).fold(0.0, f64::max);
        series.push((format!("{name} (peak {peak:.2} GiB)"), col, dash, w));
    };
    draw(pm.iter().filter_map(|r| Some((r.0, r.1?))).collect(), "Game process: private commit", "#56B4E9", "", 2.0, &mut s);
    draw(pm.iter().filter_map(|r| Some((r.0, r.2?))).collect(), "Game process: working set", "#E69F00", "7 4", 2.0, &mut s);
    draw(gm.iter().filter_map(|r| Some((r.0, r.1?))).collect(), "Game process: video memory (dedicated)", "#009E73", "", 2.0, &mut s);
    draw(gm.iter().filter_map(|r| Some((r.0, r.2?))).collect(), "Game process: video memory (shared)", "#CC79A7", "2 3", 1.2, &mut s);
    if let Some(tg) = show_total {
        let yy = plot.y(tg);
        s += &format!("<line x1={:.1} x2={:.1} y1={yy:.1} y2={yy:.1} stroke=\"#009E73\" stroke-opacity=.6 stroke-dasharray=\"1 4\"/><text x={:.1} y={:.1} style=\"fill:#009E73\">this GPU has {tg:.1} GiB</text>",
            plot.l, plot.r, plot.r + 6.0, yy + 4.0);
    }
    // end labels
    let mut ly: Vec<f64> = vec![];
    // labels at each line's peak height (the last sample is taken while the game closes)
    let peak = |it: Vec<Option<f64>>| it.into_iter().flatten().reduce(f64::max);
    let ends: Vec<(f64, String, &str)> = [(peak(pm.iter().map(|r| r.1).collect()), "private commit", "#56B4E9"), (peak(pm.iter().map(|r| r.2).collect()), "working set", "#E69F00"),
        (peak(gm.iter().map(|r| r.1).collect()), "video memory (dedicated)", "#009E73"), (peak(gm.iter().map(|r| r.2).collect()), "video memory (shared)", "#CC79A7")]
        .into_iter().filter_map(|(v, n, c)| v.map(|v| (plot.y(v), format!("{n}, peak {v:.2} GiB"), c))).collect();
    let mut ends = ends;
    ends.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (y0, t, c) in &ends {
        let mut yy = *y0;
        if let Some(p) = ly.last() {
            if yy - p < 13.0 {
                yy = p + 13.0;
            }
        }
        ly.push(yy);
        s += &format!("<text x={:.1} y={:.1} style=\"fill:{c}\">{}</text>", plot.r + 6.0, yy + 4.0, esc(t));
    }
    s += "</svg>";
    let mut lg: Vec<String> = series.iter().map(|(l, c, d, w)| format!("<span>{} {}</span>", swatch_line(c, d, *w), esc(l))).collect();
    if gm.is_empty() || !gm.iter().any(|r| r.1.is_some()) {
        lg.push("<span>video memory was not sampled in this run</span>".into());
    }
    if pm.is_empty() {
        lg.push("<span>private commit and working set were not sampled in this run</span>".into());
    }
    let scope = rep.pointer("/process_scope/label").and_then(Value::as_str).unwrap_or("the game process");
    let attempt = match m["attempt"].as_u64() {
        Some(n) if n > 1 => format!(" This is the port's start {n} in this run (it was started once more after a crash before the game world): \
                                     seconds count from that start; the first start's samples are in data/{}.", crate::relaunch::ATTEMPT_DIR),
        _ => String::new(),
    };
    s + &format!("<div class=glg>{}</div><p class=dim>Process scope: {}; not the whole PC. About one sample a second, each point the peak of its interval.{}</p>",
                 lg.join(""), esc(scope), esc(&attempt))
}

// ---------------------------------------------------------------- the sections

/// The graph sections of the HTML (after the shot table's chart). `g`: the graph data, None when
/// this HTML has none (a report written without its run's raw files).
pub fn sections(rep: &Value, g: Option<&Value>) -> String {
    let mut h = String::from(STYLE);
    let no_shots = rep.get("shots").and_then(Value::as_array).is_none_or(|a| a.is_empty());
    // 1. frame times per shot
    h += "<section class=card id=graph-frames><h2>Frame times, shot by shot</h2>";
    match g {
        _ if no_shots => h += "<p class=muted>No shot was recorded in this run, so there are no frame times to draw.</p>",
        None => h += "<p class=muted>This file carries no per-frame data for the graphs: the run's frame times were not available when it was written \
            (an HTML from an earlier Bench, or <code>report --html</code> on a report without its run folder).</p>",
        Some(g) => {
            h += "<p class=gcap>Each chart is one shot: the time of every frame over the shot's seconds (higher is slower); \
                look for spikes above the dashed lines, which are the shot's median and 95th percentile from the table above.</p>";
            let mut any_avg = false;
            for sh in shots_of(g) {
                any_avg |= sh["kind"] == "averages";
                h += &shot_chart(rep, sh, g);
            }
            h += &legend_frames(g, any_avg);
            if any_avg {
                h += "<p class=dim>Shots drawn as flat steps are from the port's 5 s averages, not per frame: a stall inside an average is spread over it and can't be seen.</p>";
            }
        }
    }
    h += "</section>";
    // 2. the whole measured pass
    h += "<section class=card id=graph-pass><h2>The measured pass on one timeline</h2>";
    match g {
        _ if no_shots => h += "<p class=muted>No shot was recorded in this run.</p>",
        None => h += "<p class=muted>Left out: this file carries no per-frame data (see above).</p>",
        Some(g) => {
            h += &pass_chart(rep, g);
            h += "<p class=gcap>Every measured shot in the order it ran, with the loads between shots hatched (not measured): one look shows which shot hitched and where.</p>";
        }
    }
    h += "</section>";
    // 3. percentiles
    h += "<section class=card id=graph-percentiles><h2>Frame-time percentiles</h2>";
    if no_shots {
        h += "<p class=muted>No shot was recorded in this run.</p>";
    } else {
        h += &pct_chart(rep, g);
        h += "<p class=gcap>How slow each shot's slowest frames are: a flat line is smooth, a line that rises steeply to the right has rare long frames; \
            compare two reports by laying these curves side by side.</p>";
        if g.is_none() {
            h += "<p class=dim>From the report's own numbers (median, 95th, 99th, 99.9th): this file has no per-frame data for the 90th.</p>";
        }
    }
    h += "</section>";
    // 4. memory
    h += "<section class=card id=graph-memory><h2>Game process memory over the run</h2>";
    h += &memory_chart(rep, g);
    h += "<p class=gcap>The game process's private commit, working set and video memory from its launch to its close, the measured shots numbered: \
        a line that keeps climbing from shot to shot points to a leak, a falling working set to paging.</p></section>";
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A single 1 s stall among thousands of 16 ms frames survives the decimation at full height.
    #[test]
    fn a_stall_survives_decimation() {
        let mut pts: Vec<(f64, f64)> = (0..6000).map(|i| (i as f64 * 0.016, 16.0 + (i % 3) as f64 * 0.3)).collect();
        pts[3333].1 = 1000.0;
        let span = 6000.0 * 0.016;
        let d = decimate(&pts, span, 480);
        assert!(d.len() <= 480);
        let max = d.iter().flat_map(|c| c[1..].to_vec()).fold(0.0, f64::max);
        assert_eq!(max, 1000.0, "the stall is kept");
        // the stall's column sits where the stall was
        let col = d.iter().find(|c| c[1..].contains(&1000.0)).unwrap();
        assert!((col[0] - 3333.0 * 0.016).abs() <= span / 480.0);
        // a short dip is kept too, and order within a column follows time
        let d2 = decimate(&[(0.0, 10.0), (0.1, 50.0), (0.2, 5.0)], 1.0, 1);
        assert_eq!(d2, vec![vec![0.5, 50.0, 5.0]]);
        assert_eq!(decimate(&[(0.0, 7.0)], 1.0, 4), vec![vec![0.125, 7.0]]);
        assert!(decimate(&[], 1.0, 4).is_empty());
    }

    #[test]
    fn percentiles_follow_the_report_rule() {
        let ms: Vec<f64> = (1..=1000).map(|i| i as f64).collect();
        let p = percentiles(&ms).unwrap();
        let mut s = ms.clone();
        s.sort_by(|a, b| a.total_cmp(b));
        for (i, (q, _)) in PERCENTILES.iter().enumerate() {
            assert_eq!(p[i], r(crate::stats::percentile(&s, *q), 2));
        }
        assert_eq!(p[0], 500.5);
        assert!(percentiles(&[]).is_none());
    }

    #[test]
    fn the_axis_is_capped_for_rare_stalls() {
        let (top, _) = frame_top(3000.0, 40.0, 16.0);
        assert!(top < 3000.0 && top >= 100.0);
        let (top, _) = frame_top(45.0, 40.0, 16.0);
        assert!(top >= 45.0);
    }

    fn rep() -> Value {
        json!({"shots": [
            {"id": "a", "title": "Shot A", "frame_time": {"frames": 6000, "method": "exact_per_frame", "median_ms": 16.0, "p95_ms": 17.0, "p99_ms": 18.0, "p99_9_ms": 40.0}},
            {"id": "b", "title": "Shot B", "frame_time": {"frames": 300, "method": "approx_stats_line_average", "median_ms": 50.0, "p95_ms": 55.0, "p99_ms": 60.0, "p99_9_ms": 60.0}},
            {"id": "c", "title": "Shot C", "frame_time": {"frames": 0}}],
            "segments": [{"id": "a", "shot": "a", "measured": true, "start_s": 0.0, "end_s": 96.0},
                {"id": "b", "shot": "b", "measured": true, "start_s": 110.0, "end_s": 125.0},
                {"id": "c", "shot": "c", "measured": true, "start_s": 130.0, "end_s": 140.0}],
            "process_scope": {"label": "game.exe (PID 42)"}})
    }

    fn run() -> RunData {
        let mut run = RunData::default();
        run.markers = vec![json!({"event": "t0", "t": 1000.0})];
        let mut f: Vec<(f64, f64)> = (0..6000).map(|i| (1000.0 + i as f64 * 0.016, 16.0)).collect();
        f[2000].1 = 1200.0;
        f[4000].1 = 300.0;
        run.frames = Some(f);
        run.summary_lines = Some(vec![crate::stats::SummaryLine { t_end: 1115.0, span_s: 5.0, frames: 100, median_ms: 50.0, p95_ms: 55.0, p99_ms: 60.0,
            longest_ms: 60.0, over_50: 0, over_100: 0, marks_elsewhere: false }]);
        run.shader_first_uses = vec![1010.0, 1010.1, 1050.0];
        run.events = vec![json!({"event": "launch", "t": 900.0})];
        run.procmem = (0..300).map(|i| crate::runfolder::ProcMem { t: 900.0 + i as f64, private_bytes: Some(4.0 * GIB), working_set: Some(3.0 * GIB), ..Default::default() }).collect();
        run.gpumem = (0..300).map(|i| (900.0 + i as f64, Some(6.0 * GIB), Some(0.5 * GIB))).collect();
        run.system = Some(json!({"gpu": {"vram_mib": 8192}}));
        run
    }

    /// Per frame, from 5 s averages, not measured; the stall's real time is labelled above the cap.
    #[test]
    fn every_shot_kind_is_drawn_honestly() {
        let rep = rep();
        let g = build(&rep, &run());
        let s = &g["shots"];
        assert_eq!(s[0]["kind"], "per_frame");
        assert_eq!(s[0]["slow_total"], 2);
        assert_eq!(s[1]["kind"], "averages");
        assert_eq!(s[1]["steps"][0], json!([0.0, 5.0, 50.0]));
        assert_eq!(s[2]["kind"], "none");
        assert_eq!(s[0]["shaders"].as_array().unwrap().len(), 2, "two bins of first-used shaders");
        let h = sections(&rep, Some(&g));
        assert!(h.contains("1.20 s"), "the clipped stall carries its real time");
        assert!(h.contains("from 5 s averages, not per frame"));
        assert!(h.contains("Not measured: no frame times in this shot&#39;s window") || h.contains("Not measured: no frame times in this shot's window"));
        assert!(h.contains("loading between shots, not measured: 14.0 s"));
        assert!(h.contains("median 16.0 ms") && h.contains("95th percentile 17.0 ms"));
        assert!(!h.contains("http://") && !h.contains("https://") && !h.contains("<script"));
        // memory with video memory and the GPU's total
        assert!(h.contains("Game process: private commit") && h.contains("Game process: working set") && h.contains("Game process: video memory (dedicated)"));
        assert!(h.contains("this GPU has 8.0 GiB"));
        assert!(!h.contains("video memory was not sampled"));
    }

    #[test]
    fn missing_data_says_so_and_never_draws_a_line() {
        let rep = rep();
        let mut r = run();
        r.gpumem.clear();
        let h = sections(&rep, Some(&build(&rep, &r)));
        assert!(h.contains("video memory was not sampled in this run"));
        assert!(!h.contains("Game process: video memory (dedicated)"));
        let none = sections(&rep, None);
        assert!(none.contains("carries no per-frame data") && none.contains("no game-process memory samples"));
        assert!(none.contains("<polyline"), "the percentiles still come from the report's numbers");
        let stub = sections(&json!({"run": {}}), None);
        assert!(stub.contains("No shot was recorded"));
        // an older HTML's series: drawn, no percentiles from it
        let series = json!({"shots": [{"id": "a", "duration_s": 96.0, "t": [1.0, 2.0], "ms": [16.0, 900.0]}]});
        let g = from_frame_series(&rep, &series);
        assert_eq!(g["shots"][0]["slow"], json!([[2.0, 900.0]]));
        assert!(sections(&rep, Some(&g)).contains("an earlier Bench kept each bucket"));
    }

    /// 1.0.24's second start: the run folder's samplers are that start's (attempt 1's files are in
    /// attempt-1); the memory graph draws them from that start's launch and says so.
    #[test]
    fn after_a_second_start_the_memory_graph_shows_that_start_and_says_so() {
        let rep = rep();
        let mut r = run();
        assert_eq!(build(&rep, &r)["memory"]["attempt"], Value::Null);
        assert!(!sections(&rep, Some(&build(&rep, &r))).contains("start 2"));
        r.events.push(json!({"event": "relaunch", "t": 899.0, "attempt": 2, "first_start_files": "attempt-1"}));
        let g = build(&rep, &r);
        assert_eq!(g["memory"]["attempt"], 2);
        assert!(g["memory"]["process"][0][0].as_f64().is_some_and(|t| t < 5.0), "seconds from the second start's launch");
        let h = sections(&rep, Some(&g));
        assert!(h.contains("the port&#39;s start 2 in this run") || h.contains("the port's start 2 in this run"), "{h}");
        assert!(h.contains("data/attempt-1"));
    }
}
