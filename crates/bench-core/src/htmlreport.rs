// SPDX-License-Identifier: GPL-3.0-or-later
//! The one file of a run (docs/DESIGN.md, "One file per run"): a self-contained HTML report with
//! the result image, the score and how it is computed, the shots with thumbnails, frame-time
//! graphs (inline SVG), loading, memory and validity, and the full report.json embedded as
//! `<script type="application/json" id="gtavi-bench-report">`, so the tool can read the run back
//! from this file alone ([`extract_report`], `report --from`). No external asset, no network.

use crate::score;
use serde_json::{json, Value};

pub const REPORT_ID: &str = "gtavi-bench-report";
pub const FRAMES_ID: &str = "gtavi-bench-frames";
/// The result image's backdrop still (JPEG, base64 in a JSON string), so `report --from` can draw
/// the image again after data/ was deleted.
pub const BACKDROP_ID: &str = "gtavi-bench-backdrop";
pub const HTML_SCHEMA: &str = "gtavi-bench/html/1";

// ---------------------------------------------------------------- base64

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut val = [255u8; 256];
    for (i, &c) in B64.iter().enumerate() {
        val[c as usize] = i as u8;
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.len() % 4 != 0 {
        return Err("base64: length not a multiple of 4".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for q in bytes.chunks(4) {
        let mut n = 0u32;
        let mut pad = 0;
        for &c in q {
            n <<= 6;
            if c == b'=' {
                pad += 1;
            } else {
                let v = val[c as usize];
                if v == 255 {
                    return Err(format!("base64: bad character {:?}", c as char));
                }
                n |= v as u32;
            }
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- assets

/// What the HTML embeds besides the report.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Assets {
    /// the result image (PNG)
    pub card_png: Option<Vec<u8>>,
    /// one small JPEG per shot still: (shot id, bytes)
    pub thumbs: Vec<(String, Vec<u8>)>,
    /// per-frame series of the measured shots ([`frame_series`]); None when the raw frames were not available
    pub frames: Option<Value>,
    /// what happened to the raw data (data/): kept or deleted, and why
    pub raw_note: String,
    /// the result image's backdrop still (JPEG), None when the run had no still
    pub backdrop_jpg: Option<Vec<u8>>,
}

/// The run's file name without extension (the HTML, the result PNG, `-mosaic.jpg`):
/// "GTAVI-Bench <layer>", no date (owner, 2026-12-04: the run folder's name carries it). The
/// layer is the identity's slug as in the run folder's name; without an identity, the exe's stem,
/// else the detected port name or profile id.
pub fn file_base(rep: &Value) -> String {
    format!("GTAVI-Bench {}", layer_slug(rep))
}

fn layer_slug(rep: &Value) -> String {
    let slug = |s: &str| Some(crate::layerid::slugify(s, 32)).filter(|s| !s.is_empty());
    let id = rep.pointer("/provenance/layer/identity");
    id.and_then(|id| crate::layerid::run_slug(id, None))
        .or_else(|| id.and_then(|id| id.get("exe")).and_then(Value::as_str).and_then(|e| slug(e.rsplit_once('.').map(|x| x.0).unwrap_or(e))))
        .or_else(|| rep.pointer("/provenance/layer/name").or(rep.pointer("/provenance/layer/profile/id")).and_then(Value::as_str).and_then(slug))
        .unwrap_or_else(|| "layer".into())
}

/// The HTML's title: "GTAVI-Bench <layer> <YYYY-MM-DD HH-MM-SS>" (the date stays for browser tabs).
pub fn title_base(rep: &Value) -> String {
    let id = rep.pointer("/run/run_id").and_then(Value::as_str).unwrap_or("");
    // run ids start with the local time: 20261204-044214
    let when = match (id.get(0..8), id.get(9..15)) {
        (Some(d), Some(t)) if d.chars().chain(t.chars()).all(|c| c.is_ascii_digit()) =>
            format!("{}-{}-{} {}-{}-{}", &d[0..4], &d[4..6], &d[6..8], &t[0..2], &t[2..4], &t[4..6]),
        _ => rep.pointer("/run/started_utc").and_then(Value::as_str).map(|s| s.get(..19).unwrap_or(s).replace(['T', ':'], "-")).unwrap_or_else(|| "run".into()),
    };
    format!("{} {when}", file_base(rep))
}

/// A per-frame series for the graphs: each measured segment's frames (seconds from its start,
/// frame ms), reduced to at most `max_points` per shot by keeping each bucket's longest frame
/// (hitches stay visible). `frames` are (harness epoch s, ms); `t0` the path's start (epoch s).
pub fn frame_series(rep: &Value, frames: &[(f64, f64)], t0: f64, max_points: usize) -> Value {
    let mut shots = vec![];
    for seg in rep.get("segments").and_then(Value::as_array).into_iter().flatten().filter(|s| s["measured"] == true) {
        let (Some(a), Some(b)) = (seg["start_s"].as_f64(), seg["end_s"].as_f64()) else { continue };
        let inside: Vec<(f64, f64)> = frames.iter().filter(|(t, _)| *t >= t0 + a && *t < t0 + b).map(|(t, ms)| (t - t0 - a, *ms)).collect();
        if inside.is_empty() {
            continue;
        }
        let per = inside.len().div_ceil(max_points.max(1));
        let (mut ts, mut ms) = (vec![], vec![]);
        for ch in inside.chunks(per) {
            let m = ch.iter().copied().fold((ch[0].0, f64::MIN), |acc, x| if x.1 > acc.1 { x } else { acc });
            ts.push((m.0 * 1000.0).round() / 1000.0);
            ms.push((m.1 * 100.0).round() / 100.0);
        }
        shots.push(json!({"id": seg["shot"].as_str().or(seg["id"].as_str()), "duration_s": ((b - a) * 1000.0).round() / 1000.0, "t": ts, "ms": ms}));
    }
    json!({"note": "the longest frame of each bucket (at most a few hundred points a shot), seconds from the shot's start", "shots": shots})
}

// ---------------------------------------------------------------- rendering

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// JSON for a `<script type="application/json">` block: no `</` can close it early.
fn script_json(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into()).replace("</", "<\\/").replace("<!--", "<\\u0021--")
}

fn f(v: &Value, p: &str) -> Option<f64> {
    v.pointer(p).and_then(Value::as_f64).filter(|x| x.is_finite())
}
fn n1(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.1}")).unwrap_or_else(|| "\u{2013}".into())
}
fn n2(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.2}")).unwrap_or_else(|| "\u{2013}".into())
}

const CSS: &str = r#"
:root{--bg:#0f1117;--card:#161b26;--line:rgba(255,255,255,.08);--grey:#8b93a7;--dim:#5d6578;--white:#f3f5f9;--teal:#14c8a8;--blue:#3b82f6;--track:#232a3a}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--white);font:14px/1.5 "Inter","Segoe UI",system-ui,sans-serif}
main{max-width:1120px;margin:0 auto;padding:28px 20px 60px}
.card{background:var(--card);border:1px solid var(--line);border-radius:24px;padding:24px 28px;margin:18px 0}
.eyebrow{font-size:11px;font-weight:700;letter-spacing:.18em;text-transform:uppercase;color:var(--grey);margin:0 0 10px}
h1{font-size:64px;line-height:1;margin:6px 0;font-weight:900;letter-spacing:-.03em;background:linear-gradient(90deg,var(--teal),var(--blue));-webkit-background-clip:text;background-clip:text;color:transparent;display:inline-block}
h1 sup{font-size:.42em}h2{font-size:18px;margin:0 0 12px}h3{font-size:14px;margin:16px 0 6px;color:var(--white)}
.muted{color:var(--grey)}.dim{color:var(--dim)}.pill{display:inline-block;border:1px solid var(--line);border-radius:999px;padding:1px 10px;font-size:11px;letter-spacing:.08em;text-transform:uppercase;color:var(--grey);margin-left:8px}
img.cardimg{width:100%;border-radius:18px;display:block}
table{border-collapse:collapse;width:100%;font-size:13px}th,td{text-align:left;padding:6px 8px;border-bottom:1px solid var(--line);vertical-align:middle}th{color:var(--grey);font-weight:600;font-size:12px}
td.n{text-align:right;font-variant-numeric:tabular-nums}img.thumb{width:128px;border-radius:6px;display:block}
.bar{height:8px;background:var(--track);border-radius:4px;position:relative;min-width:140px}.bar i{position:absolute;left:0;top:0;bottom:0;border-radius:4px;background:linear-gradient(90deg,var(--teal),var(--blue))}.bar b{position:absolute;left:50%;top:-3px;bottom:-3px;width:1px;background:rgba(255,255,255,.5)}
.amber{color:#f5a524}.chip-shotset{display:inline-block;background:var(--teal);color:#111318;border-radius:999px;padding:0 8px;font-size:11px;font-weight:700;letter-spacing:.04em;text-transform:none;margin-left:8px;vertical-align:1px;cursor:help}.chip-notexact{display:inline-block;background:rgba(245,165,36,.9);color:#111318;border-radius:999px;padding:0 8px;font-size:11px;font-weight:700;letter-spacing:.04em;margin-left:8px;vertical-align:1px;cursor:help}.chip-invalid{background:rgba(239,68,68,.55)!important;border-color:rgba(239,68,68,.95)!important}.chip-input{display:inline-block;background:rgba(245,165,36,.55);border:1px solid rgba(245,165,36,.95);color:#fff;text-shadow:0 1px 1px rgba(15,17,23,.8);border-radius:999px;padding:0 7px;font-size:10px;font-weight:700;letter-spacing:.06em;margin-left:6px;vertical-align:1px}ul{margin:6px 0;padding-left:20px}code{color:var(--teal)}svg text{fill:var(--grey);font:11px system-ui,sans-serif}
"#;

fn part_rows(sc: &Value) -> String {
    let mut h = String::new();
    for p in score::parts_in_order(sc) {
        let pts = p["points"].as_f64();
        let bar = match pts {
            Some(v) => format!("<div class=bar title=\"0 to 2000 points; the line is the 1000-point reference\"><i style=\"width:{:.1}%\"></i><b></b></div>", (v / 20.0).min(100.0)),
            None => "<div class=bar><b></b></div>".into(),
        };
        h += &format!("<tr><td>{}</td><td class=n>{:.0} %</td><td class=n>{}</td><td>{}</td></tr>",
            esc(p["label"].as_str().unwrap_or("")), p["weight"].as_f64().unwrap_or(0.0) * 100.0,
            pts.map(|v| { let (w, c) = score::judge(v); format!("{} points <b style=\"color:#{c:06x}\">{w}</b>", v.round() as i64) }).unwrap_or_else(|| format!("not measured: {}", esc(p["reason"].as_str().unwrap_or("")))), bar);
    }
    h
}

fn how_computed(sc: &Value) -> String {
    let mut h = String::from("<p class=muted>Every part is <b>1000 &times; the geometric mean of its components' ratios</b>; a ratio is 1.0 at the component's anchor (the reference experience: a console-like 30 fps). \
        Forms: <code>ratio</code> = x / ref (higher is better) or ref / x (lower is better, x at least ref / 20), unbounded; <code>harmonic</code> = 2 ref / (x + ref) for counts and excesses whose best value is 0 (2.0 at 0, 1.0 at the anchor). \
        The total is &Sigma;(weight &times; points) / &Sigma;(weight) over the parts that were scored; a part without input is <i>not measured</i> (never 0 points) and makes the total <i>partial</i>. \
        Each part's word judges its points against the 1000 reference: <b style=\"color:#14c8a8\">EXCELLENT</b> from 1400, <b style=\"color:#22c55e\">GOOD</b> 1000&ndash;1399, <b style=\"color:#eab308\">MEH</b> 700&ndash;999, <b style=\"color:#f59e0b\">POOR</b> 400&ndash;699, <b style=\"color:#ef4444\">BAD</b> under 400; a part not measured has no word. \
        Playable % = average fps / 30 &times; 100, the average being frames / measured seconds over the valid measured shots outside the streaming category. \
        Definition: <code>");
    h += &esc(sc["version"].as_str().unwrap_or(""));
    h += "</code>, docs/DESIGN.md, \"Score\".</p>";
    for p in score::parts_in_order(sc) {
        h += &format!("<h3>{} &middot; weight {:.0} % &middot; {}</h3><table><tr><th>Component</th><th>Input</th><th>Anchor (ref)</th><th>Form</th><th>Ratio</th></tr>",
            esc(p["label"].as_str().unwrap_or("")), p["weight"].as_f64().unwrap_or(0.0) * 100.0,
            p["points"].as_f64().map(|v| format!("{v:.1} points")).unwrap_or_else(|| "not measured".into()));
        for c in p["components"].as_array().into_iter().flatten() {
            let unit = c["unit"].as_str().unwrap_or("");
            let input = match c["input"].as_f64() {
                Some(x) => format!("{x:.4} {}", esc(unit)),
                None => format!("not measured: {}", esc(c["reason"].as_str().unwrap_or(""))),
            };
            let detail = c["detail"].as_str().map(|d| format!("<br><span class=dim>{}</span>", esc(d))).unwrap_or_default();
            h += &format!("<tr><td>{}{detail}</td><td class=n>{input}</td><td class=n>{} {}</td><td>{}</td><td class=n>{}</td></tr>",
                esc(c["label"].as_str().unwrap_or("")), c["ref"], esc(unit), esc(c["form"].as_str().unwrap_or("")),
                c["ratio"].as_f64().map(|r| format!("{r:.4}")).unwrap_or_else(|| "\u{2013}".into()));
        }
        h += "</table>";
        for n in p["notes"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            h += &format!("<p class=dim>{}</p>", esc(n));
        }
    }
    h
}

fn shots_table(rep: &Value, assets: &Assets) -> String {
    let mut h = String::from("<table><tr><th></th><th>Shot</th><th>Category</th><th>Measured</th><th class=n>Avg fps</th><th class=n>Median ms</th><th class=n>p95 ms</th><th class=n>p99 ms</th><th class=n>1 % low fps</th><th class=n>Stutters</th><th class=n>&ge;100 ms</th><th class=n>&ge;250 ms</th><th>Flags</th></tr>");
    for s in rep.get("shots").and_then(Value::as_array).into_iter().flatten() {
        let id = s["id"].as_str().unwrap_or("");
        let thumb = assets.thumbs.iter().find(|t| t.0 == id)
            .map(|t| format!("<img class=thumb data-shot=\"{}\" alt=\"{}\" src=\"data:image/jpeg;base64,{}\">", esc(id), esc(id), b64_encode(&t.1))).unwrap_or_default();
        let ft = &s["frame_time"];
        let flags: Vec<String> = score::flag_codes(s);
        // warnings with a small amber chip (owner 2026-12-04): INPUT, STREAMING, STALL ([`card::shot_chips`]);
        // HUD_VISIBLE has no chip ("no HUD badge") and stays in the flag list
        let input: String = crate::card::shot_chips(s).iter().map(|c| format!("<span class=chip-input title=\"{}\">{c}</span>",
            crate::card::chip_meaning(c))).collect();
        h += &format!("<tr><td>{thumb}</td><td><b>{}</b>{input}<br><span class=dim>{}</span></td><td>{}</td><td>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=dim>{}</td></tr>",
            esc(s["title"].as_str().unwrap_or(id)), esc(id), esc(s["category"].as_str().unwrap_or("")),
            // 1.0.19: no validity verdict; a shot without frames is "not measured" (a fact about missing data)
            if f(ft, "/frames").is_some_and(|n| n > 0.0) { "yes" } else { "<b>not measured</b>" }, n1(f(ft, "/mean_fps")), n1(f(ft, "/median_ms")), n1(f(ft, "/p95_ms")),
            n1(f(ft, "/p99_ms")), n1(f(ft, "/low_1pct_fps")), f(ft, "/stutter/count").map(|v| format!("{v:.0}")).unwrap_or_default(),
            f(ft, "/hitches/ge_100ms/count").map(|v| format!("{v:.0}")).unwrap_or_default(),
            f(ft, "/hitches/ge_250ms/count").map(|v| format!("{v:.0}")).unwrap_or_default(), esc(&flags.join(", ")));
    }
    h += "</table>";
    // the legend: only the badges shown above, each in plain words
    for (label, meaning) in crate::card::legend_of(rep) {
        // (no Invalid badge since 1.0.21: an older report's invalid tags are WARNING rows)
        let cls = "chip-input";
        h += &format!("<p class=dim><span class=\"{cls}\" style=\"margin:0 8px 0 0\">{label}</span>{}</p>", esc(&meaning));
    }
    h
}

/// What Bench's own present capture saw per shot (elevated runs: the segments carry `presents`):
/// presented / displayed / discarded frames, the presentation mode and the display latency
/// (median / peak ms). A run that was not elevated says the display data was not measured.
fn display_html(rep: &Value) -> String {
    let mut rows: Vec<(String, [u64; 3], std::collections::BTreeMap<String, u64>, Vec<f64>, Vec<f64>)> = vec![];
    for seg in rep.get("segments").and_then(Value::as_array).into_iter().flatten().filter(|s| s["measured"] == true) {
        let p = &seg["presents"];
        if !p.is_object() {
            continue;
        }
        let id = seg["shot"].as_str().or(seg["id"].as_str()).unwrap_or("").to_string();
        let i = rows.iter().position(|r| r.0 == id).unwrap_or_else(|| { rows.push((id, [0; 3], Default::default(), vec![], vec![])); rows.len() - 1 });
        let r = &mut rows[i];
        for (k, key) in ["presented", "displayed", "discarded"].iter().enumerate() {
            r.1[k] += p[*key].as_u64().unwrap_or(0);
        }
        for (m, n) in p["modes"].as_object().into_iter().flatten() {
            *r.2.entry(m.clone()).or_default() += n.as_u64().unwrap_or(0);
        }
        r.3.extend(f(p, "/display_latency_ms/median"));
        r.4.extend(f(p, "/display_latency_ms/peak"));
    }
    if rows.is_empty() {
        return if rep.pointer("/frame_time_source/bench_elevated") == Some(&json!(false)) {
            format!("<p class=muted>{}.</p>", esc(crate::report::DISPLAY_NOT_MEASURED_TEXT))
        } else { String::new() };
    }
    let mut h = String::from("<h2>Display data per shot</h2><table><tr><th>Shot</th><th class=n>Presented</th><th class=n>Displayed</th><th class=n>Discarded</th><th>Mode</th><th class=n>Latency median ms</th><th class=n>Latency peak ms</th></tr>");
    for (id, c, modes, med, peak) in &rows {
        let mode = modes.iter().max_by_key(|m| *m.1).map(|m| m.0.as_str()).unwrap_or("");
        let mut med = med.clone();
        med.sort_by(|a, b| a.total_cmp(b));
        h += &format!("<tr><td>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td>{}</td><td class=n>{}</td><td class=n>{}</td></tr>",
            esc(id), c[0], c[1], c[2], esc(mode), n1(med.get(med.len() / 2).copied()), n1(peak.iter().copied().reduce(f64::max)));
    }
    h + "</table>"
}

/// Per-shot frame times: median bar, p95 and p99 marks (from the report).
fn shots_svg(rep: &Value) -> String {
    let shots: Vec<&Value> = rep.get("shots").and_then(Value::as_array).into_iter().flatten().filter(|s| f(s, "/frame_time/median_ms").is_some()).collect();
    if shots.is_empty() {
        return "<p class=muted>No shot has frame times.</p>".into();
    }
    let top = shots.iter().filter_map(|s| f(s, "/frame_time/p99_ms")).fold(50.0f64, f64::max).min(1000.0) * 1.08;
    let (w, h, l, b) = (1060.0, 260.0, 40.0, 70.0);
    let bw = (w - l) / shots.len() as f64;
    let y = |ms: f64| (h - b) * (1.0 - (ms / top).min(1.0)) + 6.0;
    let mut s = format!("<svg viewBox=\"0 0 {w} {h}\" width=\"100%\" role=img aria-label=\"frame time per shot\">");
    for (ms, lbl) in [(33.333, "33 ms (30 fps)"), (16.667, "17 ms (60 fps)")] {
        if ms < top {
            s += &format!("<line x1={l} x2={w} y1={0:.1} y2={0:.1} stroke=\"rgba(255,255,255,.15)\" stroke-dasharray=\"4 4\"/><text x={1} y={2:.1}>{lbl}</text>", y(ms), l + 4.0, y(ms) - 3.0);
        }
    }
    for (i, sh) in shots.iter().enumerate() {
        let x = l + i as f64 * bw;
        let med = f(sh, "/frame_time/median_ms").unwrap_or(0.0);
        let id = esc(sh["id"].as_str().unwrap_or(""));
        s += &format!("<g><title>{id}: median {med:.1} ms, p95 {} ms, p99 {} ms</title><rect x={:.1} y={:.1} width={:.1} height={:.1} rx=3 fill=\"url(#g)\"/>",
            n1(f(sh, "/frame_time/p95_ms")), n1(f(sh, "/frame_time/p99_ms")), x + bw * 0.2, y(med), bw * 0.6, (h - b + 6.0 - y(med)).max(0.0));
        for (p, col) in [("/frame_time/p95_ms", "#f3f5f9"), ("/frame_time/p99_ms", "#f59e0b")] {
            if let Some(v) = f(sh, p) {
                s += &format!("<line x1={:.1} x2={:.1} y1={2:.1} y2={2:.1} stroke=\"{col}\" stroke-width=2/>", x + bw * 0.15, x + bw * 0.85, y(v));
            }
        }
        s += &format!("<text x={:.1} y={:.1} transform=\"rotate(40 {0:.1} {1:.1})\">{id}</text></g>", x + bw * 0.3, h - b + 20.0);
    }
    s += "<defs><linearGradient id=g x1=0 y1=1 x2=0 y2=0><stop offset=0 stop-color=\"#14c8a8\"/><stop offset=1 stop-color=\"#3b82f6\"/></linearGradient></defs>";
    s += &format!("<text x=2 y=14>ms</text><text x={} y=14>bar: median &middot; white: p95 &middot; amber: p99</text></svg>", l + 10.0);
    s
}

/// The per-frame line over every measured shot, one after another.
fn frames_svg(series: &Value) -> String {
    let shots: Vec<&Value> = series["shots"].as_array().into_iter().flatten().collect();
    if shots.is_empty() {
        return String::new();
    }
    let total: f64 = shots.iter().filter_map(|s| s["duration_s"].as_f64()).sum::<f64>().max(1e-6);
    let mut all: Vec<f64> = shots.iter().flat_map(|s| s["ms"].as_array().into_iter().flatten().filter_map(Value::as_f64)).collect();
    all.sort_by(|a, b| a.total_cmp(b));
    let p99 = all.get(((all.len() as f64) * 0.99) as usize).copied().unwrap_or(50.0);
    let top = (p99 * 1.3).max(50.0).min(1000.0);
    let (w, h, l) = (1060.0, 220.0, 40.0);
    let y = |ms: f64| (h - 20.0) * (1.0 - (ms / top).min(1.0)) + 4.0;
    let mut s = format!("<svg viewBox=\"0 0 {w} {h}\" width=\"100%\" role=img aria-label=\"frame time over the measured shots\">");
    for (ms, lbl) in [(33.333, "33 ms"), (16.667, "17 ms"), (100.0, "100 ms")] {
        if ms < top {
            s += &format!("<line x1={l} x2={w} y1={0:.1} y2={0:.1} stroke=\"rgba(255,255,255,.15)\" stroke-dasharray=\"4 4\"/><text x=2 y={1:.1}>{lbl}</text>", y(ms), y(ms) + 4.0);
        }
    }
    let mut off = 0.0;
    for sh in shots {
        let d = sh["duration_s"].as_f64().unwrap_or(0.0);
        let x0 = l + (w - l) * off / total;
        let sx = (w - l) / total;
        let pts: Vec<String> = sh["t"].as_array().into_iter().flatten().zip(sh["ms"].as_array().into_iter().flatten())
            .filter_map(|(t, m)| Some(format!("{:.1},{:.1}", x0 + t.as_f64()? * sx, y(m.as_f64()?)))).collect();
        s += &format!("<g><title>{}</title><line x1={x0:.1} x2={x0:.1} y1=0 y2={} stroke=\"rgba(255,255,255,.08)\"/><polyline fill=none stroke=\"#14c8a8\" stroke-width=1 points=\"{}\"/></g>",
            esc(sh["id"].as_str().unwrap_or("")), h - 16.0, pts.join(" "));
        off += d;
    }
    s + "</svg>"
}

fn loading_html(rep: &Value) -> String {
    let mut h = String::new();
    if let Some(ld) = rep.pointer("/run/loading").filter(|v| v.is_object()) {
        h += "<table><tr><th>Phase</th><th class=n>Seconds</th></tr>";
        for list in ["phases", "totals"] {
            for p in ld[list].as_array().into_iter().flatten() {
                let v = match p["s"].as_f64() {
                    Some(x) => format!("{x:.1} s"),
                    None => format!("not measured: {}", esc(p["reason"].as_str().unwrap_or(""))),
                };
                h += &format!("<tr><td>{}</td><td class=n>{v}</td></tr>", esc(p["label"].as_str().or(p["id"].as_str()).unwrap_or("")));
            }
        }
        h += "</table>";
        if let Some(c) = ld["shader_cache_at_launch"].as_str() {
            h += &format!("<p class=muted>Shader cache at launch: {}</p>", esc(c));
        }
    } else if let Some(t) = rep.pointer("/run/timeline_s").and_then(Value::as_object) {
        h += "<table><tr><th>Step</th><th class=n>Seconds</th></tr>";
        for (k, v) in t {
            h += &format!("<tr><td>{}</td><td class=n>{}</td></tr>", esc(&k.replace('_', " ").replace(" s", "")), v.as_f64().map(|x| format!("{x:.1} s")).unwrap_or_else(|| "not measured".into()));
        }
        h += "</table>";
    } else {
        h += "<p class=muted>No loading times in this report.</p>";
    }
    h
}

fn memory_html(rep: &Value) -> String {
    let mut h = memory_table(rep, &rep["run_summary"]["memory"], "");
    // an old (1.0.23/1.0.24) run Bench stopped on low memory: the stored memory up to the stop as well
    if let Some(m) = rep.pointer("/run/commit_guard/memory").filter(|m| m.is_object()) {
        h += &memory_table(rep, m, "from the launch to Bench's stop");
    } else if let Some(m) = rep.pointer("/run/ended_early/memory").filter(|m| m.is_object()) {
        // 1.0.25: any other early end
        h += &memory_table(rep, m, "from the launch to the end of the run");
    }
    h + &pc_ram_html(rep)
}

fn memory_table(rep: &Value, m: &Value, window: &str) -> String {
    let row = |label: &str, p: &str, unit: &str| -> String {
        let v = &m[p];
        if v["status"] == "measured" {
            let parts: Vec<String> = [("median", "median"), ("peak", "peak"), ("per_s", "per second"), ("count", "count")].iter()
                .filter_map(|(k, l)| v[*k].as_f64().map(|x| format!("{l} {} {unit}", if *k == "count" { format!("{x:.0}") } else { n2(Some(x)) }))).collect();
            format!("<tr><td>{label}</td><td>{}</td></tr>", parts.join(", "))
        } else {
            format!("<tr><td>{label}</td><td class=dim>not measured</td></tr>")
        }
    };
    format!("<table><tr><th>Game process{} (PID scope: {})</th><th></th></tr>{}{}{}{}{}{}</table>",
        if window.is_empty() { String::new() } else { format!(", {}", esc(window)) },
        esc(rep.pointer("/process_scope/label").and_then(Value::as_str).unwrap_or("not recorded")),
        row("RAM committed: private commit (backing guarantee, not resident)", "private_commit_gib", "GiB"), row("In RAM now: working set (resident)", "working_set_gib", "GiB"),
        row("Private working set (excludes shared and mapped pages)", "private_working_set_gib", "GiB"), row("Hard faults (pages read from disk)", "hard_faults", ""),
        row("Video memory, dedicated", "gpu_dedicated_gib", "GiB"), row("Video memory, shared", "gpu_shared_gib", "GiB"))
}

/// Every field of the port's identity, with where each came from.
fn layer_html(rep: &Value) -> String {
    let (head, detail) = crate::layerid::card_lines(rep);
    let id = &rep["provenance"]["layer"]["identity"];
    let mut h = format!("<p><b>{}</b></p><p class=muted>{}</p>", esc(&head), esc(&detail));
    if !id.is_object() {
        return h + "<p class=dim>This report has no port identity record (older GTAVI-Bench): the detected name and exe hash are shown.</p>";
    }
    let v = |x: &Value| match x {
        Value::Null => "<span class=dim>not found</span>".to_string(),
        Value::String(s) => esc(s),
        other => esc(&other.to_string()),
    };
    h += "<table><tr><th>Field</th><th>Value</th><th>Source</th></tr>";
    let rows: [(&str, &Value, String); 7] = [
        ("Name", &id["name"], v(&id["name_source"])),
        ("Family (detected profile)", &id["family"], "detection".into()),
        ("Product version", &id["product_version"], "exe version resource".into()),
        ("File version", &id["file_version"], "exe version resource".into()),
        ("Build date", &id["build_date_utc"], v(&id["build_date_source"])),
        ("Exe sha-256", &id["sha256"], esc(id["exe"].as_str().unwrap_or(""))),
        ("Release", &id["git"]["release"], v(&id["git"]["release_source"])),
    ];
    for (k, x, src) in rows {
        h += &format!("<tr><td>{k}</td><td>{}</td><td class=muted>{src}</td></tr>", v(x));
    }
    let g = &id["git"];
    if g.is_object() {
        for (k, f) in [("Git branch", "branch"), ("Git commit", "commit"), ("Git describe", "describe"), ("Git dirty", "dirty"), ("Exe older than HEAD", "exe_older_than_head")] {
            h += &format!("<tr><td>{k}</td><td>{}</td><td class=muted>git checkout holding the exe</td></tr>", v(&g[f]));
        }
        let tags: Vec<&str> = g["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        h += &format!("<tr><td>Git tags at HEAD</td><td>{}</td><td class=muted>git</td></tr>", if tags.is_empty() { "<span class=dim>none</span>".into() } else { esc(&tags.join(", ")) });
    } else {
        h += "<tr><td>Git</td><td class=dim>the exe is not in a git checkout</td><td></td></tr>";
    }
    h += "</table><h3>Name sources considered (first that exists wins)</h3><table>";
    for (k, label) in [("user_label", "User label (launcher / [layer_names])"), ("product_name", "ProductName"), ("file_description", "FileDescription"),
                       ("window_title", "Game window title"), ("readme", "README next to the exe"), ("folder_name", "Folder name"), ("exe_file_name", "Exe file name")] {
        h += &format!("<tr><td>{label}</td><td>{}</td></tr>", v(&id["sources"][k]));
    }
    h + "</table>"
}

/// The PC's available RAM: machine-wide context, never the game's usage (amber when it ran low).
fn pc_ram_html(rep: &Value) -> String {
    let Some(p) = score::pc_ram(rep) else {
        return "<p class=dim>The PC's available RAM was not measured.</p>".into();
    };
    let g = |v: Option<f64>| v.map(|x| format!("{x:.1} GiB")).unwrap_or_else(|| "not measured".into());
    let cls = if p.low { " class=amber" } else { "" };
    format!("<table><tr><th>The PC (machine-wide context, not the game's usage)</th><th></th></tr>\
        <tr><td>Installed RAM</td><td>{}</td></tr><tr><td>Available at start (before the test)</td><td>{}</td></tr>\
        <tr><td>Available while measuring, median</td><td{cls}>{}</td></tr><tr><td>Available while measuring, minimum</td><td{cls}>{}</td></tr></table>{}",
        p.total_gib.map(|t| format!("{t:.0} GB")).unwrap_or_else(|| "not recorded".into()), g(p.at_start_gib), g(p.median_gib), g(p.lowest_gib),
        if p.low { format!("<p class=amber>Available RAM went under {:.1} GiB while measuring: this explains hitches and paging.</p>", score::LOW_AVAILABLE_GIB) } else { String::new() })
}

/// The whole HTML document.
pub fn render(rep: &Value, assets: &Assets) -> String {
    let sc = score::of(rep);
    let d = score::display(rep);
    let mut rep = rep.clone();
    if rep.get("score").is_none() {
        rep["score"] = sc.clone();
    }
    let title = format!("{} \u{2014} {}", title_base(&rep), d.headline);
    let mut h = format!("<!DOCTYPE html>\n<html lang=en><head><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\">\
        <meta name=generator content=\"{HTML_SCHEMA}\"><title>{}</title><style>{CSS}</style></head><body><main>", esc(&title));
    if let Some(png) = &assets.card_png {
        h += &format!("<img class=cardimg id=result-image alt=\"result image\" src=\"data:image/png;base64,{}\">", b64_encode(png));
    }
    // score
    h += "<section class=card><p class=eyebrow>GTAVI-Bench &middot; playable score";
    // a short run says so by the score (owner, 2026-12-05): "Short run · 4 of 10 scenes"
    if let Some(w) = crate::report::shot_set_words(&rep) {
        h += &format!(" <span class=chip-shotset title=\"{}\">{}</span>", esc(crate::report::SHOT_SET_NOTE), esc(&w));
    }
    h += "</p>";
    match d.playable_pct {
        Some(p) => h += &format!("<h1>{p:.1}<sup>%</sup></h1>"),
        None => h += "<h1>&ndash;</h1>",
    }
    h += &format!("<p><b>{}</b></p><p><b>{}</b>{}</p>", esc(&d.playable), esc(&d.headline),
        if d.qualifier.is_empty() { String::new() } else { format!(" <span class=pill>{}</span>", esc(d.qualifier.trim_matches(|c| c == '(' || c == ')'))) });
    h += &format!("<table><tr><th>Part</th><th class=n>Weight</th><th class=n>Points</th><th></th></tr>{}</table>", part_rows(&sc));
    h += "<h3>Key numbers</h3><ul>";
    let low_pc = d.pc_ram.as_ref().filter(|p| p.low).map(|p| p.text.clone());
    for k in &d.key_numbers {
        let amber = low_pc.as_ref().is_some_and(|t| k.starts_with(t.as_str()));
        h += &format!("<li{}>{}</li>", if amber { " class=amber" } else { "" }, esc(k));
    }
    h += "</ul><h3>Run</h3><ul>";
    // closest PortWatch: the "Not exact" badge next to the preset (hover: the mismatches), then each one
    let closest = crate::portwatch::report_mismatches(&rep);
    for (k, v) in &d.about {
        let badge = match (&closest, k.as_str()) {
            (Some(ms), "Settings") => format!(" <span class=chip-notexact title=\"{}\">{}</span>", esc(&crate::portwatch::badge_title(ms)), crate::portwatch::NOT_EXACT),
            _ => String::new(),
        };
        h += &format!("<li>{}: <b>{}</b>{badge}</li>", esc(k), esc(v));
    }
    h += "</ul>";
    if let Some(ms) = &closest {
        h += &format!("<h3 class=amber>{} \u{2014} {}</h3><p>This port can't run PortWatch exactly: the run used the closest settings it supports \
            ({}). The score is shown, but it is not a PortWatch result and is never ranked as one.</p><ul>", crate::portwatch::CLOSEST_LABEL,
            crate::portwatch::NOT_EXACT.to_lowercase(), crate::portwatch::FLAG_CLOSEST);
        for m in ms {
            h += &format!("<li><b>{}</b>: {}</li>", esc(&m.short()), esc(&m.why));
        }
        h += "</ul>";
    }
    // 1.0.25: a run that ended early (a crash, the port closed, a timeout): its reason first (a
    // warning); an old (1.0.23/1.0.24) run Bench stopped on low memory: its stored reason the same way
    if let Some((b, heading)) = crate::report::early_block(&rep) {
        let code = if rep.pointer("/run/commit_guard").is_some_and(Value::is_object) { crate::report::FLAG_COMMIT_GUARD_STOP } else { crate::report::FLAG_RUN_ENDED_EARLY };
        h += &format!("<h3 class=amber>{}</h3><p class=amber>{} ({})</p>", esc(heading), esc(b["text"].as_str().unwrap_or("")), code);
    }
    // what the run started with despite it (owner, 2026-12-04: "Yes, warnings")
    let started: Vec<(String, String)> = rep.pointer("/run/warnings").and_then(|v| v.as_array()).into_iter().flatten()
        .map(|w| (w["code"].as_str().unwrap_or("").to_string(), w["text"].as_str().unwrap_or("").to_string())).collect();
    if !started.is_empty() {
        h += "<h3 class=amber>Warnings</h3><ul>";
        for ((code, text), words) in started.iter().zip(crate::report::start_warning_words(&rep)) {
            // 1.0.25: a warning with no short words of its own (PORT_CRASHED_RELAUNCHED) said its
            // text twice ("text: text"): once when they are the same
            if words.trim() == text.trim() || text.trim().is_empty() {
                h += &format!("<li class=amber><b>{}</b> ({})</li>", esc(&words), esc(code));
            } else {
                h += &format!("<li class=amber><b>{}</b>: {} ({})</li>", esc(&words), esc(text), esc(code));
            }
        }
        h += "</ul>";
    }
    if !d.notes.is_empty() {
        h += "<h3>Notes</h3><ul>";
        for n in &d.notes {
            h += &format!("<li class=muted>{}</li>", esc(n));
        }
        h += "</ul>";
    }
    h += "</section>";
    h += &format!("<section class=card><h2>How this score is computed</h2>{}</section>", how_computed(&sc));
    h += &format!("<section class=card><h2>Shots</h2>{}</section>", shots_table(&rep, assets));
    let disp = display_html(&rep);
    if !disp.is_empty() {
        h += &format!("<section class=card>{disp}</section>");
    }
    h += &format!("<section class=card><h2>Frame time per shot</h2>{}", shots_svg(&rep));
    if let Some(note) = crate::report::averages_note(&rep) {
        h += &format!("<p class=muted>{}</p>", esc(&note));
    }
    if let Some(fr) = &assets.frames {
        h += &format!("<h3>Every frame of the measured shots</h3>{}", frames_svg(fr));
    }
    h += "</section>";
    h += &format!("<section class=card><h2>Port</h2>{}</section>", layer_html(&rep));
    h += &format!("<section class=card><h2>Loading</h2>{}</section>", loading_html(&rep));
    h += &format!("<section class=card><h2>Memory</h2>{}</section>", memory_html(&rep));
    h += "<section class=card><h2>Warnings</h2>";
    h += &format!("<p>{}</p>", esc(&measured_statement(&rep)));
    let dropped: Vec<String> = rep.pointer("/validity/dropped_shots").and_then(Value::as_array).into_iter().flatten()
        .map(|d| format!("{} ({})", d["id"].as_str().unwrap_or("?"), d["codes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))).collect();
    if !dropped.is_empty() {
        h += &format!("<p>Shots an older Bench tagged (a tag only: their numbers still count): {}</p>", esc(&dropped.join("; ")));
    }
    h += "<ul>";
    for fl in rep.pointer("/validity/flags").and_then(Value::as_array).into_iter().flatten() {
        // an older report's "invalid" severity reads as a warning (Bench warns, it does not invalidate)
        let sev = match fl["severity"].as_str().unwrap_or("") { "info" => "information", "warn" | "invalid" => "warning", o => o };
        h += &format!("<li><b>{}</b> ({}) {}</li>", esc(fl["code"].as_str().unwrap_or("")), esc(sev), esc(fl["detail"].as_str().unwrap_or("")));
    }
    h += "</ul></section>";
    h += &format!("<section class=card><h2>Raw data</h2><p class=muted>{}</p>{}<p class=dim>The full report is embedded in this file \
        (<code>script#{REPORT_ID}</code>); <code>GTAVI-Bench report --from &lt;this file&gt;</code> reads the run back from it.</p></section>",
        esc(if assets.raw_note.is_empty() { "not recorded" } else { &assets.raw_note }), frame_log_html(&rep));
    h += &format!("</main><script type=\"application/json\" id=\"{REPORT_ID}\">{}</script>", script_json(&rep));
    if let Some(fr) = &assets.frames {
        h += &format!("<script type=\"application/json\" id=\"{FRAMES_ID}\">{}</script>", script_json(fr));
    }
    if let Some(bd) = &assets.backdrop_jpg {
        h += &format!("<script type=\"application/json\" id=\"{BACKDROP_ID}\">\"{}\"</script>", b64_encode(bd));
    }
    h += "</body></html>\n";
    h
}

/// 1.0.19: what was measured, in plain words, instead of a validity verdict: every shot measured,
/// or which shots have no frame times (and so are "not measured"), or a report without shots.
pub fn measured_statement(rep: &Value) -> String {
    let shots: Vec<&Value> = rep.get("shots").and_then(Value::as_array).into_iter().flatten().collect();
    if shots.is_empty() {
        return "No shot was recorded in this report.".into();
    }
    let missing: Vec<&str> = shots.iter().filter(|s| !f(&s["frame_time"], "/frames").is_some_and(|n| n > 0.0))
        .map(|s| s["id"].as_str().unwrap_or("?")).collect();
    match missing.len() {
        0 => format!("Every shot ({}) was measured. The warnings below are notes for comparing runs; none of them removes a number.", shots.len()),
        n if n == shots.len() => format!("No shot was measured: none of the {n} shots has frame times in its window, so their numbers are \u{201c}not measured\u{201d}."),
        n => format!("{} of {} shots were measured; {n} {} no frame times in {} window and {} \u{201c}not measured\u{201d}: {}.", shots.len() - n, shots.len(),
            if n == 1 { "has" } else { "have" }, if n == 1 { "its" } else { "their" }, if n == 1 { "is" } else { "are" }, missing.join(", ")),
    }
}

/// The frame-time log's line (`recording.frame_time_log`): a link to `frame-time-log.csv`
/// beside this file, or why there is none (docs/DESIGN.md, "Frame-time log"). Empty for runs from
/// before it.
fn frame_log_html(rep: &Value) -> String {
    let Some(l) = rep.pointer("/recording/frame_time_log").filter(|v| v.is_object()) else { return String::new() };
    match l.get("file").and_then(Value::as_str) {
        Some(f) => {
            let what = if l.get("source").and_then(Value::as_str) == Some("presentmon") {
                "your PresentMon's own log of this run, copied as it wrote it".to_string()
            } else {
                let n = l.get("presents").and_then(Value::as_u64).unwrap_or(0);
                let span = l.get("span_s").and_then(Value::as_f64).unwrap_or(0.0);
                format!("{n} presents of the game over {:.1} min of measured shots, from Bench's own present capture", span / 60.0)
            };
            // 1.0.19: a link only to a bare file name beside this file (a `javascript:` or other
            // URL, a path or `..` in a report from elsewhere is left out, with a note)
            if bare_file_name(f) {
                format!("<p>{}: <a href=\"{}\">{}</a> ({})</p>", crate::pmlog::LINK_WORDS, esc(f), esc(f), esc(&what))
            } else {
                format!("<p>{}: left out, the report names \u{201c}{}\u{201d}, which is not a file name beside this file</p>", crate::pmlog::LINK_WORDS, esc(f))
            }
        }
        None => format!("<p>{}</p>", esc(l.get("reason").and_then(Value::as_str).unwrap_or("No PresentMon-format log"))),
    }
}

/// A bare file name (1.0.19): no folder, drive, scheme or `..`; the only link target the HTML takes
/// from a report.
pub fn bare_file_name(f: &str) -> bool {
    !f.is_empty() && f.len() <= 255 && !f.starts_with('.') && f.trim() == f
        && !f.chars().any(|c| matches!(c, '/' | '\\' | ':' | '?' | '#' | '%' | '<' | '>' | '"' | '|' | '*') || c.is_control())
}

// ---------------------------------------------------------------- reading back

fn script_block<'a>(html: &'a str, id: &str) -> Option<&'a str> {
    let open = format!("<script type=\"application/json\" id=\"{id}\">");
    let a = html.find(&open)? + open.len();
    let b = html[a..].find("</script>")? + a;
    Some(&html[a..b])
}

/// The report embedded in a run's HTML.
pub fn extract_report(html: &str) -> Result<Value, String> {
    let block = script_block(html, REPORT_ID).ok_or_else(|| format!("no embedded report (script#{REPORT_ID}): not a GTAVI-Bench run file"))?;
    let v: Value = serde_json::from_str(block).map_err(|e| format!("the embedded report is not valid JSON: {e}"))?;
    if !v.is_object() {
        return Err("the embedded report is not an object".into());
    }
    Ok(v)
}

/// The assets embedded in a run's HTML (to write it again, e.g. after re-scoring).
pub fn extract_assets(html: &str) -> Assets {
    let mut a = Assets::default();
    let img = "id=result-image alt=\"result image\" src=\"data:image/png;base64,";
    if let Some(i) = html.find(img) {
        let s = &html[i + img.len()..];
        if let Some(e) = s.find('"') {
            a.card_png = b64_decode(&s[..e]).ok();
        }
    }
    let mut rest = html;
    let tag = "<img class=thumb data-shot=\"";
    while let Some(i) = rest.find(tag) {
        rest = &rest[i + tag.len()..];
        let Some(q) = rest.find('"') else { break };
        let id = rest[..q].replace("&quot;", "\"").replace("&gt;", ">").replace("&lt;", "<").replace("&amp;", "&");
        let src = "src=\"data:image/jpeg;base64,";
        if let Some(j) = rest.find(src) {
            let s = &rest[j + src.len()..];
            if let Some(e) = s.find('"') {
                if let Ok(b) = b64_decode(&s[..e]) {
                    a.thumbs.push((id, b));
                }
            }
        }
    }
    a.frames = script_block(html, FRAMES_ID).and_then(|b| serde_json::from_str(b).ok());
    a.backdrop_jpg = script_block(html, BACKDROP_ID).and_then(|b| serde_json::from_str::<String>(b).ok()).and_then(|t| b64_decode(&t).ok());
    let raw = "<h2>Raw data</h2><p class=muted>";
    if let Some(i) = html.find(raw) {
        let s = &html[i + raw.len()..];
        if let Some(e) = s.find("</p>") {
            a.raw_note = s[..e].replace("&quot;", "\"").replace("&gt;", ">").replace("&lt;", "<").replace("&amp;", "&");
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for n in 0..40 {
            let d: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(b64_decode(&b64_encode(&d)).unwrap(), d);
        }
        assert_eq!(b64_encode(b"Man"), "TWFu");
        assert_eq!(b64_encode(b"Ma"), "TWE=");
        assert!(b64_decode("TW@u").is_err());
    }

    #[test]
    fn the_report_survives_the_html() {
        let rep = json!({"run": {"run_id": "20261204-044214-standard", "notes": "a </script> inside <!-- here"}, "provenance": {"layer": {"name": "victory"}},
            "shots": [{"id": "a\"b", "title": "A & B", "valid": true, "frame_time": {"frames": 300, "duration_s": 10.0, "mean_fps": 30.0, "median_ms": 33.0, "p95_ms": 40.0, "p99_ms": 50.0}}],
            "segments": [{"id": "a\"b", "shot": "a\"b", "measured": true, "start_s": 0.0, "end_s": 10.0}],
            "validity": {"valid": true, "flags": []}});
        let frames: Vec<(f64, f64)> = (0..300).map(|i| (100.0 + i as f64 / 30.0, if i == 150 { 250.0 } else { 33.3 })).collect();
        let series = frame_series(&rep, &frames, 100.0, 50);
        assert_eq!(series["shots"][0]["ms"].as_array().unwrap().len(), 50);
        assert!(series["shots"][0]["ms"].as_array().unwrap().iter().any(|v| v == &json!(250.0)), "the hitch is kept");
        let assets = Assets { card_png: Some(vec![137, 80, 78, 71, 1, 2, 3]), thumbs: vec![("a\"b".into(), vec![0xff, 0xd8, 9])],
            frames: Some(series), raw_note: "kept in data/ because \"keep raw\" is on".into(), backdrop_jpg: Some(vec![0xff, 0xd8, 1, 2, 3]) };
        let html = render(&rep, &assets);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(!html.contains("http://") && !html.contains("https://"), "no external reference");
        let back = extract_report(&html).unwrap();
        let mut want = rep.clone();
        want["score"] = score::compute(&rep);
        assert_eq!(back, want);
        let a = extract_assets(&html);
        assert_eq!(a, assets);
        assert!(html.contains("How this score is computed"));
        assert!(extract_report("<html></html>").is_err());
    }

    #[test]
    fn file_base_is_the_layer_without_a_date() {
        let rep = json!({"run": {"run_id": "20261204-044214-standard-series-x-default"}, "provenance": {"layer": {"name": "kilo nvidia/x"}}});
        assert_eq!(file_base(&rep), "GTAVI-Bench kilo-nvidia-x");
        assert_eq!(title_base(&rep), "GTAVI-Bench kilo-nvidia-x 2026-12-04 04-42-14");
        // with the identity: its name and release; the title's date still parses from the run id
        let rep = json!({"run": {"run_id": "20261204-093709-kilo-nvidia-landing13-standard-series-x-default"},
            "provenance": {"layer": {"name": "victory", "identity": {"name": "kilo-nvidia", "git": {"release": "landing13"}}}}});
        assert_eq!(file_base(&rep), "GTAVI-Bench kilo-nvidia-landing13");
        assert_eq!(title_base(&rep), "GTAVI-Bench kilo-nvidia-landing13 2026-12-04 09-37-09");
        // an identity with no usable name: the exe's stem
        let rep = json!({"provenance": {"layer": {"name": "x", "identity": {"name": "###", "exe": "Victory.exe"}}}});
        assert_eq!(file_base(&rep), "GTAVI-Bench victory");
        assert_eq!(file_base(&json!({})), "GTAVI-Bench layer");
    }

    #[test]
    fn the_frame_time_log_is_linked_or_explained() {
        let log = json!({"file": "frame-time-log.csv", "source": "bench", "presents": 27000, "span_s": 270.0});
        let rep = json!({"recording": {"video": {"path": null, "present": false}, "frame_time_log": log}});
        let html = render(&rep, &Assets::default());
        assert!(html.contains("Frame-time log (PresentMon format): <a href=\"frame-time-log.csv\">frame-time-log.csv</a> (27000 presents of the game over 4.5 min"), "{html}");
        // the raw-data note still reads back first
        assert_eq!(extract_assets(&render(&rep, &Assets { raw_note: "kept".into(), ..Default::default() })).raw_note, "kept");
        let no = json!({"recording": {"frame_time_log": {"file": null, "reason": crate::pmlog::NOT_ADMIN_LINE}}});
        assert!(render(&no, &Assets::default()).contains("<p>No PresentMon-format log: run Bench as administrator to record one</p>"));
        let old = render(&json!({}), &Assets::default());
        assert!(!old.contains("Frame-time log (PresentMon format)") && !old.contains("No PresentMon-format log"), "runs from before it: nothing");
    }

    /// 1.0.19: the link takes only a bare file name; a `javascript:` URL, a path or `..` from a
    /// report made elsewhere is left out with a note.
    #[test]
    fn the_frame_time_log_link_is_only_a_bare_file_name() {
        for bad in ["javascript:alert(1)", "../../secret.csv", "C:\\Users\\Alex\\x.csv", "/etc/x", "sub/x.csv", "http://example.com/x", ".hidden", "x.csv?y", "a\"b"] {
            assert!(!bare_file_name(bad), "{bad}");
            let rep = json!({"recording": {"frame_time_log": {"file": bad, "source": "bench", "presents": 1, "span_s": 1.0}}});
            let html = render(&rep, &Assets::default());
            assert!(!html.contains(&format!("<a href=\"{}\"", esc(bad))), "{bad}");
            assert!(html.contains("left out, the report names"), "{bad}");
        }
        assert!(bare_file_name("frame-time-log.csv") && bare_file_name("GTAVI-Bench victory frame times.csv"));
    }

    /// 1.0.19: no validity verdict anywhere a user reads: the shot table says "Measured", the
    /// section says what was measured and what is missing.
    #[test]
    fn the_html_says_what_was_measured_never_valid_or_not() {
        let rep = json!({"shots": [
                {"id": "a", "valid": true, "frame_time": {"frames": 300, "mean_fps": 30.0}},
                {"id": "b", "valid": false, "frame_time": {"frames": 0}}],
            "validity": {"valid": false, "flags": [{"code": "PRESET_MISMATCH", "severity": "invalid", "detail": "an older report"}]}});
        let html = render(&rep, &Assets::default());
        let lower = html.to_lowercase();
        assert!(!lower.contains("not valid") && !lower.contains("is valid") && !lower.contains(">valid<"), "{html}");
        assert!(!lower.contains("(invalid)"), "an older invalid severity reads as a warning");
        assert!(html.contains("<b>not measured</b>"));
        assert!(html.contains("1 of 2 shots were measured; 1 has no frame times in its window and is &#8220;not measured&#8221;: b.")
            || html.contains("1 of 2 shots were measured; 1 has no frame times in its window and is \u{201c}not measured\u{201d}: b."), "{html}");
        assert_eq!(measured_statement(&json!({"shots": [{"id": "a", "frame_time": {"frames": 3}}]})),
            "Every shot (1) was measured. The warnings below are notes for comparing runs; none of them removes a number.");
        assert!(measured_statement(&json!({"shots": [{"id": "a", "frame_time": {"frames": 0}}]})).starts_with("No shot was measured"));
    }
}
