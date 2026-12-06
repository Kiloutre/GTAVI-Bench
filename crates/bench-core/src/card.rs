// SPDX-License-Identifier: GPL-3.0-or-later
//! The result image: a 1920x1080 PNG card of a run (960x540 laid out at 2x density), drawn from
//! the report alone (docs/DESIGN.md, "Result image"). Dark backdrop (the run's own outdoor still,
//! darkened and blurred, when given), one rounded slate card, the playable % as the headline,
//! stat tiles, a playable bar with fps milestones, the five score parts and a footer.

use crate::canvas::{Canvas, Fonts, Paint, Rgb, Rgba};
use crate::score;
use serde_json::Value;

pub const W: u32 = 960;
pub const H: u32 = 540;
pub const SCALE: f32 = 2.0;
/// The game still shows above the card in this band (units).
const TOP_BAND: f32 = 54.0;

const BG: u32 = 0x0f1117;
const CARD: u32 = 0x13151d;
const TILE: u32 = 0x1b1f2a;
const TEAL: u32 = 0x14c8a8;
const BLUE: u32 = 0x3b82f6;
const GREY: u32 = 0xa4abbd;
const DIM: u32 = 0x7c8499;
const WHITE: u32 = 0xf3f5f9;
const TRACK: u32 = 0x1c2130;
const AMBER: u32 = 0xf5a524;
const VIOLET: u32 = 0x8b5cf6;
// the card's slate, tinted violet at its top-left
const CARD_TL: u32 = 0x1b1530;
const CARD_BR: u32 = 0x10131c;

fn f(v: &Value, p: &str) -> Option<f64> {
    v.pointer(p).and_then(Value::as_f64).filter(|x| x.is_finite())
}
fn s<'a>(v: &'a Value, p: &str) -> Option<&'a str> {
    v.pointer(p).and_then(Value::as_str)
}

/// Seconds from the launch to the first world frame: `run.loading` totals, else the timeline.
pub fn load_to_world_s(rep: &Value) -> Option<f64> {
    rep.pointer("/run/loading/totals").and_then(Value::as_array).into_iter().flatten()
        .find(|t| t["id"] == "launch_to_first_world_frame" && t["status"] == "measured").and_then(|t| t["s"].as_f64())
        .or_else(|| f(rep, "/run/timeline_s/launch_to_first_3d_frame_s"))
}

/// The settings words of the footer and caption: "2560x1440", "DLSS quality", "frame generation off".
fn settings_bits(rep: &Value) -> (Vec<String>, Option<String>) {
    let rs = &rep["run"]["settings"]["resolved"];
    let mut bits = vec![];
    if let Some(r) = rs.get("output_resolution").and_then(Value::as_str) {
        bits.push(r.to_string());
    }
    if let Some(u) = rs.get("upscaler").and_then(Value::as_str).filter(|u| *u != "off" && *u != "none") {
        let m = rs.get("upscaler_mode").and_then(Value::as_str).map(|m| format!(" {}", cap(m))).unwrap_or_default();
        bits.push(format!("{}{m}", u.to_uppercase()));
    }
    let fg = rs.get("framegen").and_then(Value::as_str).map(|v| format!("Frame gen {v}"));
    let rt = rs.get("ray_tracing").and_then(Value::as_str).map(|v| format!("RT {v}"));
    (bits, rt.or(fg))
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn short_cpu(m: &str) -> String {
    m.replace("AMD ", "").replace("Intel(R) Core(TM) ", "Core ").replace(" Processor", "").replace("-Core", "-core").trim().to_string()
}

/// Not measured: shown instead of a number, never a made-up value.
pub const NOT_MEASURED: &str = "not measured";

/// Seconds the game process ran, launch to exit: the report's timeline (launch to the first 3D
/// frame, to the measuring start, to the close; the close is the process's exit). None when a
/// part is missing (a crash before the world, an old report).
pub fn time_played_s(rep: &Value) -> Option<f64> {
    let tl = |a: &str, b: &str| f(rep, &format!("/run/timeline_s/{a}")).or_else(|| f(rep, &format!("/run/timeline_s/{b}")));
    let s = tl("launch_to_first_3d_frame_s", "launch_to_world_s")? + tl("first_3d_frame_to_t0_s", "world_to_t0_s")? + f(rep, "/run/timeline_s/t0_to_close_s")?;
    (s > 0.0).then_some(s)
}

/// "6 min 44 s", "48 s", "1 h 02 min".
pub fn duration_words(s: f64) -> String {
    let t = s.round() as i64;
    match t {
        t if t < 60 => format!("{t} s"),
        t if t < 3600 => format!("{} min {:02} s", t / 60, t % 60),
        t => format!("{} h {:02} min", t / 3600, (t % 3600) / 60),
    }
}

/// The best shot's average fps and its name: the highest `frame_time.mean_fps` among the measured
/// shots (all counted in the score since 1.0.10: Invalid is only a tag).
pub fn best_shot_fps(rep: &Value) -> Option<(f64, String)> {
    rep.get("shots").and_then(Value::as_array).into_iter().flatten()
        .filter_map(|s| f(s, "/frame_time/mean_fps").map(|v| (v, s["title"].as_str().filter(|t| !t.is_empty()).or(s["id"].as_str()).unwrap_or("shot").to_string())))
        .max_by(|a, b| a.0.total_cmp(&b.0))
}

/// One of the card's four run facts: a big value, a label and a detail line, all plain words.
#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub value: String,
    pub label: String,
    pub detail: String,
    pub measured: bool,
}

/// Whose memory the figures are: "victory.exe: game + port in one process" (the game's own
/// process, never the whole PC).
pub fn process_words(rep: &Value) -> String {
    let name = s(rep, "/process_scope/process_name");
    let combined = s(rep, "/process_scope/label").is_some_and(|l| l.contains("combined"));
    match (name, combined) {
        (Some(n), true) => format!("{n}: game + port in one process"),
        (Some(n), false) => format!("{n}: the game's own process"),
        (None, _) => "the game's own process".into(),
    }
}

/// The card's run facts, in order: time played, highest average fps, VRAM used by the game
/// (dedicated, peak; shared GPU memory said separately, never added). Each says "not measured"
/// when its source is missing. The game's RAM is the RAM card's ([`task_manager_line`]).
pub fn facts(rep: &Value) -> Vec<Fact> {
    let mem = |k: &str, w: &str| (s(rep, &format!("/run_summary/memory/{k}/status")).is_none_or(|st| st == "measured"))
        .then(|| f(rep, &format!("/run_summary/memory/{k}/{w}"))).flatten();
    let nm = |label: &str, detail: &str| Fact { value: NOT_MEASURED.into(), label: label.into(), detail: detail.into(), measured: false };
    let mut out = vec![];
    out.push(match time_played_s(rep) {
        Some(t) => Fact { value: duration_words(t), label: "Time played".into(), detail: "game running, launch to exit".into(), measured: true },
        None => nm("Time played", "game running, launch to exit"),
    });
    out.push(match best_shot_fps(rep) {
        Some((v, name)) => Fact { value: format!("{v:.1} fps"), label: "Highest average fps".into(), detail: format!("best shot: {name}"), measured: true },
        None => nm("Highest average fps", "the best shot's average"),
    });
    let shared = match (mem("gpu_shared_gib", "peak"), mem("gpu_shared_gib", "median")) {
        (Some(p), _) => format!("shared GPU memory {p:.1} GiB peak, not added"),
        (None, Some(m)) => format!("shared GPU memory {m:.1} GiB median, not added"),
        _ => "shared GPU memory not measured".into(),
    };
    out.push(match (mem("gpu_dedicated_gib", "peak"), mem("gpu_dedicated_gib", "median")) {
        (Some(p), m) => Fact { value: format!("{p:.1} GiB"), label: "VRAM used by the game (dedicated, peak)".into(),
            detail: match m { Some(m) => format!("median {m:.1} GiB  \u{00b7}  {shared}"), None => shared }, measured: true },
        (None, Some(m)) => Fact { value: format!("{m:.1} GiB"), label: "VRAM used by the game (dedicated, median)".into(), detail: shared, measured: true },
        _ => nm("VRAM used by the game (dedicated)", &shared),
    });
    out
}

/// The RAM card's Task Manager line (owner, 2026-12-05): the game process's private working set,
/// which is Task Manager's Details > Memory column for the game's exe, peak (median when only that).
pub fn task_manager_line(rep: &Value) -> String {
    let st = s(rep, "/run_summary/memory/private_working_set_gib/status");
    let get = |w: &str| st.is_none_or(|x| x == "measured").then(|| f(rep, &format!("/run_summary/memory/private_working_set_gib/{w}"))).flatten();
    match (get("peak"), get("median")) {
        (Some(p), _) => format!("Task Manager's Memory column: {p:.1} GiB peak"),
        (None, Some(m)) => format!("Task Manager's Memory column: {m:.1} GiB median"),
        _ => format!("Task Manager's Memory column: {NOT_MEASURED}"),
    }
}

/// The evidence screenshot's discreet card note: "Evidence screenshot (House, yard and drive):
/// 3840x2160, upscaled from 2458x1353"; None without one.
pub fn evidence_note(rep: &Value) -> Option<String> {
    let e = rep.pointer("/recording/evidence_screenshot").filter(|e| e.is_object())?;
    let (w, h) = (e["width"].as_u64()?, e["height"].as_u64()?);
    let shot = e["shot_title"].as_str().or(e["shot"].as_str());
    let mut t = format!("Evidence screenshot{}: {w}x{h}", shot.map(|s| format!(" ({s})")).unwrap_or_default());
    match e["upscaled_from"].as_str() {
        Some(src) => t.push_str(&format!(", upscaled from {src}")),
        None if e["source"] == "port" => t.push_str(", the port's own frame"),
        None => {}
    }
    Some(t)
}

/// The info block's two halves (units): the facts' width on the right, the gap between the halves.
const FACTS_W: f32 = 330.0;
const INFO_GAP: f32 = 18.0;
/// The three fact cards: the first card's top (from the card's top), each card's height and gap.
const FACTS_Y: f32 = 170.0;
const FACT_H: f32 = 34.0;
const FACT_GAP: f32 = 5.0;
/// The info lines (left half): the first line's baseline, the line step and the font size.
const INFO_Y: f32 = 219.0;
const INFO_STEP: f32 = 15.0;
const INFO_SIZE: f32 = 10.0;
const SEP: &str = "  \u{00b7}  ";

/// Pack labelled pieces (text, colour) into lines at most `max_w` wide, a " · " between pieces on
/// one line; a piece wider than a line is broken between words. Each group starts a new line.
fn wrap_pieces(c: &Canvas, font: &ab_glyph::FontArc, size: f32, groups: &[Vec<(String, u32)>], max_w: f32) -> Vec<Vec<(String, u32)>> {
    let w = |t: &str| c.measure(font, size, t, 0.0);
    let mut out: Vec<Vec<(String, u32)>> = vec![];
    for g in groups.iter().filter(|g| !g.is_empty()) {
        let mut line: Vec<(String, u32)> = vec![];
        let mut used = 0.0;
        for (text, col) in g {
            // the piece's words, so an over-long piece breaks between them
            let mut words: Vec<String> = vec![];
            if w(text) <= max_w {
                words.push(text.clone());
            } else {
                let mut cur = String::new();
                for word in text.split(' ') {
                    let next = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
                    if !cur.is_empty() && w(&next) > max_w {
                        words.push(cur);
                        cur = word.to_string();
                    } else {
                        cur = next;
                    }
                }
                if !cur.is_empty() {
                    words.push(cur);
                }
            }
            for (i, part) in words.into_iter().enumerate() {
                let sep = if line.is_empty() { "" } else if i == 0 { SEP } else { " " };
                let pw = w(sep) + w(&part);
                if !line.is_empty() && used + pw > max_w {
                    out.push(std::mem::take(&mut line));
                    used = 0.0;
                    line.push((part.clone(), *col));
                    used += w(&part);
                } else {
                    line.push((format!("{sep}{part}"), *col));
                    used += pw;
                }
            }
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

/// The left half's info lines, wrapped to `max_w`: (text, colour) pieces per line.
fn info_lines(c: &Canvas, fonts: &Fonts, rep: &Value, d: &score::Display, max_w: f32) -> Vec<Vec<(String, u32)>> {
    let grey = |t: String| (t, GREY);
    let mut groups: Vec<Vec<(String, u32)>> = vec![];
    // the machine (GPU with its VRAM, CPU) and the bottleneck
    let mut mach = vec![];
    if let Some(g) = &d.gpu {
        mach.push(grey(g.clone()));
    }
    if let Some(cpu) = s(rep, "/system/cpu/model") {
        mach.push(grey(short_cpu(cpu)));
    }
    if let Some(bn) = &d.bottleneck {
        mach.push(grey(bn.text.clone()));
    }
    groups.push(mach);
    // the frame-time numbers (the run's row leaves the streaming shots out: said), then paging
    let ft = &rep["run_summary"]["frame_time"];
    let mut timing = vec![];
    if let (Some(m), Some(p)) = (f(ft, "/median_ms"), f(ft, "/p95_ms")) {
        timing.push(grey(format!("frame time {m:.1} ms median, {p:.1} ms p95")));
    }
    if let Some(l) = f(ft, "/low_1pct_fps") {
        timing.push(grey(format!("1 % low {l:.1} fps")));
    }
    if !timing.is_empty() && crate::report::excludes_streaming(rep) {
        timing.push(grey(crate::report::EXCLUDING_STREAMING.to_string()));
    }
    groups.push(timing);
    if let Some(p) = &d.paging {
        groups.push(vec![(p.text.clone(), if p.high { AMBER } else { GREY })]);
    }
    // the PC's available RAM: host context, never the game's usage; amber when it ran low
    if let Some(pc) = &d.pc_ram {
        let col = if pc.low { AMBER } else { GREY };
        let mut g = vec![];
        if let Some(t) = pc.total_gib {
            g.push((format!("PC: {t:.0} GB RAM"), col));
        }
        if let Some(a) = pc.at_start_gib {
            g.push((format!("{a:.1} GiB available at start"), col));
        }
        match (pc.median_gib, pc.lowest_gib) {
            (Some(m), Some(l)) => g.push((format!("{m:.1} GiB median, {l:.1} GiB lowest available while measuring"), col)),
            (Some(m), None) => g.push((format!("{m:.1} GiB median available while measuring"), col)),
            _ => {}
        }
        if pc.low {
            g.push(("low: explains hitches and paging".into(), AMBER));
        }
        groups.push(g);
    }
    // what the run started with despite it (amber), then where the frame times came from
    let mut last: Vec<(String, u32)> = crate::report::start_warning_words(rep).into_iter().map(|w| (w, AMBER)).collect();
    if let Some(line) = crate::report::frame_time_card_line(rep).filter(|l| !l.is_empty()) {
        last.push(grey(line));
    }
    groups.push(last);
    wrap_pieces(c, &fonts.regular, INFO_SIZE, &groups, max_w)
}

/// The fps the playable bar runs to: 60 (200 %), or more for faster runs (never full at once).
fn bar_max_fps(fps: f64) -> f64 {
    if fps <= 57.0 { 60.0 } else { ((fps * 1.1) / 30.0).ceil() * 30.0 }
}

/// The fonts the image was drawn with (for the report's notes).
pub fn fonts_used() -> Vec<String> {
    Fonts::load().used
}

/// Render the card for `rep`. `backdrop` is the run's own still (darkened and blurred here);
/// `tool` the tool's version line for the footer.
/// `shots`: each shot's still (shot id, image; any size, shown as a small thumbnail in the
/// per-shot strip). The image grows taller with the strip (1920x1080 without shots).
pub fn render(rep: &Value, backdrop: Option<&Rgb>, shots: &[(String, Rgb)], tool: &str) -> Result<Vec<u8>, String> {
    let fonts = Fonts::load();
    let (k, dp, b, md, r) = (&fonts.black, &fonts.display, &fonts.bold, &fonts.medium, &fonts.regular);
    let d = score::display(rep);
    let sc = score::of(rep);
    let solid = |h: u32| Paint::Solid(Rgba::hex(h));
    let grad = |x0: f32, x1: f32| Paint::Linear { x0, y0: 0.0, x1, y1: 0.0, c0: Rgba::hex(TEAL), c1: Rgba::hex(BLUE) };
    let strip = Strip::of(rep);
    // vertical layout (units from the card's top); the strip's height is added to the image
    let strip_h = strip.as_ref().map(|t| t.height()).unwrap_or(0.0);
    // the info block is split in two (owner, 2026-12-05): the info lines on the left, wrapped to
    // its width; the three run facts stacked on the right. The bar goes under the taller half.
    let (lx, rx) = (32.0 + 34.0, 32.0 + 896.0 - 34.0);
    let facts_x = rx - FACTS_W;
    let info = {
        let m = Canvas::new(8, 8, SCALE, Rgba::hex(BG));
        info_lines(&m, &fonts, rep, &d, facts_x - INFO_GAP - lx)
    };
    let facts_list = facts(rep);
    let ev_note = evidence_note(rep);
    let info_last = INFO_Y + (info.len().max(1) as f32 - 1.0) * INFO_STEP;
    let facts_end = FACTS_Y + facts_list.len() as f32 * (FACT_H + FACT_GAP) - FACT_GAP + if ev_note.is_some() { 12.0 } else { 0.0 };
    let (bar_y, bh) = ((info_last + 54.0).max(facts_end + 48.0).max(322.0), 18.0);
    let strip_y = bar_y + bh + 44.0;
    let parts_y = if strip.is_some() { strip_y + strip_h + 14.0 } else { strip_y };
    // the badge legend (only the badges visible on this card) sits between the score parts and the footer
    let legend = strip.as_ref().map(|t| t.legend()).unwrap_or_default();
    // 1.0.19: every legend row wraps to the card's width and the legend grows with it (rows were
    // shrunk, then cut with "…", so reasons were lost)
    let (legend_col, legend_rows) = {
        let m = Canvas::new(8, 8, SCALE, Rgba::hex(BG));
        legend_layout(&m, &fonts, &legend, rx - lx)
    };
    let legend_h = if legend.is_empty() { 0.0 } else { LEGEND_HEAD + legend_rows.iter().map(|(_, l)| legend_row_h(l.len())).sum::<f32>() + 6.0 };
    let foot_y = parts_y + 62.0 + 30.0 + legend_h;
    let (cx, cy, cw) = (32.0, TOP_BAND, 896.0);
    let ch = foot_y + 20.0;
    let hh = (cy + ch + 30.0).max(H as f32);
    let mut c = Canvas::new(W, hh.round() as u32, SCALE, Rgba::hex(BG));
    if let Some(img) = backdrop {
        // the run's own game still at full size: clearly visible in the band above the card and in
        // the margins (a light shade, more for bright daylight stills); inside the card only a
        // faint, strongly blurred hint under a nearly opaque slate
        let lum = crate::canvas::mean_luma(img).clamp(0.0, 1.0);
        c.image_cover(img, 0.0, 0.0, W as f32, hh, 0.0, 0.0);
        c.rounded_rect(0.0, 0.0, W as f32, hh, 0.0, Paint::Linear { x0: 0.0, y0: 0.0, x1: 0.0, y1: hh,
            c0: Rgba::hex(BG).a(0.05 + 0.2 * lum), c1: Rgba::hex(BG).a(0.35 + 0.25 * lum) });
        c.image_cover_clip(img, 0.0, 0.0, W as f32, hh, 14.0, 0.0, (cx, cy, cw, ch, 22.0));
        c.rounded_rect(cx, cy, cw, ch, 22.0, card_paint(cx, cy, cw, ch, 0.9));
    } else {
        // no still: the dark design
        c.rounded_rect(cx, cy, cw, ch, 22.0, card_paint(cx, cy, cw, ch, 0.93));
    }
    let tile = Rgba::hex(TILE).a(0.96);
    // the card: thin border, a faint glow along its top
    c.rounded_rect(cx, cy, cw, 90.0, 22.0, Paint::Linear { x0: 0.0, y0: cy, x1: 0.0, y1: cy + 90.0, c0: Rgba::hex(0xffffff).a(0.035), c1: Rgba::hex(0xffffff).a(0.0) });
    // a soft violet glow in the top-right corner, and a violet-to-teal hairline border
    c.rounded_rect(cx, cy, cw, ch, 22.0, Paint::Radial { cx: cx + cw, cy, r: 460.0, c0: Rgba::hex(VIOLET).a(0.10), c1: Rgba::hex(VIOLET).a(0.0) });
    c.rounded_border_paint(cx, cy, cw, ch, 22.0, 1.0, Paint::Linear { x0: cx, y0: cy, x1: cx + cw, y1: cy + ch,
        c0: Rgba::hex(VIOLET).a(0.38), c1: Rgba::hex(TEAL).a(0.22) });
    let (lx, rx) = (cx + 34.0, cx + cw - 34.0);

    // eyebrow
    let ew = c.text(md, 9.5, lx, cy + 40.0, "GTAVI-BENCH \u{00b7} PLAYABLE SCORE", solid(GREY), 0.8);
    // a short run says so by the score (owner, 2026-12-05): a teal chip "Short run · 4 of 10 scenes"
    if let Some(w) = crate::report::shot_set_words(rep) {
        shot_set_chip(&mut c, &fonts, lx + ew + 10.0, cy + 40.0, &w);
    }

    // the huge playable %
    let base_y = cy + 134.0;
    match d.playable_pct {
        Some(p) => {
            let num = format!("{p:.1}");
            let sp = -0.04 * 104.0;
            let wn = c.measure(k, 104.0, &num, sp);
            c.text(k, 104.0, lx - 4.0, base_y, &num, grad(lx, lx + wn), sp);
            c.text(dp, 36.0, lx + wn + 1.0, base_y - 48.0, "%", grad(lx + wn, lx + wn + 28.0), 0.0);
        }
        None => {
            c.text(dp, 48.0, lx, base_y - 20.0, "Not measured", solid(GREY), -1.5);
        }
    }
    // the port: its name (and release) as the most prominent text after the %, then its identity
    let (layer_head, layer_detail) = crate::layerid::card_lines(rep);
    let (hs, ht) = c.fit(dp, 18.0, 12.0, &layer_head, -0.3, facts_x - INFO_GAP - lx);
    let hw = c.measure(dp, hs, &ht, -0.3);
    c.text(dp, hs, lx, cy + 164.0, &ht, Paint::Linear { x0: lx, y0: 0.0, x1: lx + hw.max(1.0), y1: 0.0, c0: Rgba::hex(TEAL), c1: Rgba::hex(VIOLET) }, -0.3);
    if !layer_detail.is_empty() {
        let (ds, dt) = c.fit(r, 10.5, 8.5, &layer_detail, 0.0, facts_x - INFO_GAP - lx);
        c.text(r, ds, lx, cy + 181.0, &dt, solid(GREY), 0.0);
    }
    // preset and settings: names bold white, the rest grey, and a chip. A closest-PortWatch run
    // (owner, 2026-12-04): "PortWatch (closest)", an amber "Not exact" badge and the mismatches in
    // one short amber line instead of the settings words
    let closest = crate::portwatch::report_mismatches(rep);
    let preset = match &closest {
        Some(_) => crate::portwatch::CLOSEST_LABEL.to_string(),
        None => s(rep, "/run/preset/name").or(s(rep, "/run/preset/id")).unwrap_or("unknown").to_string(),
    };
    let (bits, chip) = settings_bits(rep);
    let chip = if closest.is_some() { None } else { chip };
    let y1 = cy + 201.0;
    let mut x = lx;
    let segs: Vec<(String, u8)> = vec![
        ("Preset: ".into(), 0), (preset, 1),
        (if bits.len() > 1 && closest.is_none() { format!("  \u{00b7}  {}", bits[1]) } else { String::new() }, 0),
    ];
    for (t, bold) in &segs {
        if t.is_empty() {
            continue;
        }
        let (font, col) = if *bold == 1 { (b, WHITE) } else { (r, GREY) };
        let w = c.text(font, 11.5, x, y1, t, solid(col), 0.0);
        if *bold == 1 {
            c.rounded_rect(x, y1 + 3.0, w, 1.0, 0.5, Paint::Solid(Rgba::hex(WHITE).a(0.35)));
        }
        x += w;
    }
    if let Some(chip) = chip {
        let tw = c.measure(b, 8.5, &chip, 0.2);
        let px = x + 10.0;
        c.rounded_rect(px, y1 - 11.5, tw + 12.0, 16.0, 5.0, Paint::Solid(Rgba::hex(0xffffff).a(0.09)));
        c.text(b, 8.5, px + 6.0, y1 - 0.5, &chip, solid(WHITE), 0.2);
    }
    if let Some(ms) = &closest {
        let bx = x + 10.0;
        let bw = not_exact_badge(&mut c, &fonts, bx, y1);
        let line = crate::portwatch::short_line(ms);
        let (ls, lt) = c.fit(md, 10.5, 7.5, &line, 0.0, facts_x - INFO_GAP - bx - bw - 10.0);
        c.text(md, ls, bx + bw + 10.0, y1 - 0.5, &lt, solid(AMBER), 0.0);
    }
    // the info lines (left half): the machine and bottleneck, the frame-time numbers and the game
    // process's paging (amber when high), the PC's available RAM (host context, never the game's
    // usage; amber when it ran low), the start warnings (amber) and where the frame times came from
    for (i, line) in info.iter().enumerate() {
        let y = cy + INFO_Y + i as f32 * INFO_STEP;
        let mut x = lx;
        for (t, col) in line {
            x += c.text(r, INFO_SIZE, x, y, t, solid(*col), 0.0);
        }
    }

    // the run facts (right half, owner 2026-12-05): time played, highest average fps, VRAM used by
    // the game; a tiny caption over them names the process the memory figure belongs to
    {
        let caption = format!("THIS RUN  \u{00b7}  {}", process_words(rep).to_uppercase());
        let (cs, ct) = c.fit(md, 7.0, 6.0, &caption, 0.6, FACTS_W);
        c.text(md, cs, facts_x, cy + FACTS_Y - 6.0, &ct, solid(DIM), 0.6);
        for (i, fa) in facts_list.iter().enumerate() {
            let y = cy + FACTS_Y + i as f32 * (FACT_H + FACT_GAP);
            c.rounded_rect(facts_x, y, FACTS_W, FACT_H, 9.0, Paint::Solid(Rgba::hex(TILE).a(0.96)));
            let iw = FACTS_W - 20.0;
            let vw = if fa.measured {
                let (vs, vt) = c.fit(dp, 14.0, 10.0, &fa.value, -0.4, iw * 0.45);
                c.text(dp, vs, facts_x + 10.0, y + 16.0, &vt, solid(WHITE), -0.4)
            } else {
                c.text(dp, 11.0, facts_x + 10.0, y + 15.5, &fa.value, solid(DIM), 0.0)
            };
            let (ls, lt) = c.fit(b, 8.5, 7.0, &fa.label, 0.0, iw - vw - 8.0);
            c.text(b, ls, facts_x + 18.0 + vw, y + 15.5, &lt, solid(0xd2d6e0), 0.0);
            let (ds, dt) = c.fit(r, 7.5, 6.5, &fa.detail, 0.0, iw);
            c.text(r, ds, facts_x + 10.0, y + 28.0, &dt, solid(GREY), 0.0);
        }
        // the evidence screenshot, discreetly, under the facts
        if let Some(note) = &ev_note {
            let y = cy + FACTS_Y + facts_list.len() as f32 * (FACT_H + FACT_GAP) - FACT_GAP + 10.0;
            let (ns, nt) = c.fit(r, 7.5, 6.0, note, 0.0, FACTS_W);
            c.text(r, ns, facts_x, y, &nt, solid(DIM), 0.0);
        }
    }

    // stat tiles (right of the number): score, average fps, load to world, and the game's RAM
    let tiles: Vec<(String, String)> = vec![
        (d.total.map(|t| t.to_string()).unwrap_or_else(|| "\u{2013}".into()), "Score".into()),
        (sc["mean_fps"].as_f64().map(|v| format!("{v:.1}")).unwrap_or_else(|| "\u{2013}".into()), "Average fps".into()),
        (load_to_world_s(rep).map(|v| format!("{v:.0} s")).unwrap_or_else(|| "\u{2013}".into()), "Load to world".into()),
    ];
    let (tw, rw, th, gap) = (92.0, 250.0, 78.0, 7.0);
    let tx0 = rx - 3.0 * tw - rw - 3.0 * gap;
    let ty = cy + 56.0;
    for (i, (v, l)) in tiles.iter().enumerate() {
        let x = tx0 + i as f32 * (tw + gap);
        c.rounded_rect(x, ty, tw, th, 12.0, Paint::Solid(tile));
        let (vs, vt) = c.fit(dp, 21.0, 12.0, v, -0.6, tw - 20.0);
        c.text(dp, vs, x + 12.0, ty + 38.0, &vt, solid(WHITE), -0.6);
        let (ls, lt) = c.fit(r, 9.5, 7.5, l, 0.0, tw - 20.0);
        c.text(r, ls, x + 12.0, ty + 58.0, &lt, solid(GREY), 0.0);
        // the score tile when the frame rate was not measured: "\u{2013}", "not enough measured"
        if i == 0 && d.withheld {
            let (ns, nt) = c.fit(r, 8.0, 6.5, crate::score::NOT_ENOUGH, 0.0, tw - 20.0);
            c.text(r, ns, x + 12.0, ty + 70.0, &nt, solid(DIM), 0.0);
        }
    }
    // Game RAM: the exact game process (its private commit median, big: the backing it holds, a
    // guarantee and not residency), with its working set, private working set and dedicated VRAM
    // (median / peak) underneath; never the PC's free RAM.
    {
        let x = tx0 + 3.0 * (tw + gap);
        c.rounded_rect(x, ty, rw, th, 12.0, Paint::Solid(tile));
        let iw = rw - 24.0;
        match &d.game_ram {
            Some(g) => {
                let (vs, vt) = c.fit(dp, 21.0, 12.0, &g.value, -0.6, iw);
                c.text(dp, vs, x + 12.0, ty + 28.0, &vt, solid(if g.commit_median.is_some() || g.ws_median.is_some() || g.private_ws_median.is_some() { WHITE } else { DIM }), -0.6);
                let lab = match (g.commit_median, g.commit_peak) {
                    (Some(_), Some(p)) => format!("RAM committed \u{00b7} game process \u{00b7} peak {p:.1}"),
                    (Some(_), None) => "RAM committed \u{00b7} game process".to_string(),
                    _ => "RAM in use \u{00b7} game process".to_string(),
                };
                let (ls, lt) = c.fit(r, 9.5, 7.5, &lab, 0.0, iw);
                c.text(r, ls, x + 12.0, ty + 43.0, &lt, solid(GREY), 0.0);
                let pair = |a: Option<f64>, b: Option<f64>| match (a, b) {
                    (Some(a), Some(b)) => format!("{a:.1} / {b:.1}"),
                    (Some(a), None) | (None, Some(a)) => format!("{a:.1}"),
                    _ => "not measured".into(),
                };
                // the one RAM card (owner, 2026-12-05): the working set, then Task Manager's figure
                // (the private working set); VRAM is in the run facts
                let l1 = format!("Working set {} GiB (median / peak)", pair(g.ws_median, g.ws_peak));
                let l2 = task_manager_line(rep);
                let (s1, t1) = c.fit(r, 8.5, 7.0, &l1, 0.0, iw);
                c.text(r, s1, x + 12.0, ty + 57.0, &t1, solid(GREY), 0.0);
                let (s2, t2) = c.fit(r, 8.5, 7.0, &l2, 0.0, iw);
                c.text(r, s2, x + 12.0, ty + 69.0, &t2, solid(GREY), 0.0);
            }
            None => {
                c.text(dp, 15.0, x + 12.0, ty + 34.0, "not measured", solid(DIM), 0.0);
                c.text(r, 9.5, x + 12.0, ty + 54.0, "RAM committed \u{00b7} game process", solid(GREY), 0.0);
                let (s2, t2) = c.fit(r, 8.5, 7.0, &task_manager_line(rep), 0.0, iw);
                c.text(r, s2, x + 12.0, ty + 69.0, &t2, solid(GREY), 0.0);
            }
        }
    }
    // partial / provisional: muted pills under the tiles
    let mut pills = vec![];
    if d.provisional {
        pills.push("PROVISIONAL".to_string());
    }
    if d.dropped > 0 {
        // a shot an older Bench (before 1.0.11) tagged invalid: a warning with its reason on the
        // tile and in the legend (Bench warns, it never invalidates); it stays in the score
        pills.push(format!("{} SHOT{} WITH WARNINGS", d.dropped, if d.dropped == 1 { "" } else { "S" }));
    }
    if d.partial {
        let ns: Vec<String> = sc["not_scored_parts"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).map(|v| v.replace('_', " ").to_uppercase()).collect();
        pills.push(format!("PARTIAL \u{00b7} {} NOT MEASURED", ns.join(", ")));
    }
    let mut px = rx;
    for p in pills.iter().rev() {
        let (ps, pt) = c.fit(md, 8.0, 6.5, p, 0.6, 300.0);
        let pw = c.measure(md, ps, &pt, 0.6) + 16.0;
        px -= pw;
        let y = ty + th + 8.0;
        c.rounded_rect(px, y, pw, 16.0, 8.0, Paint::Solid(Rgba::hex(0xffffff).a(0.06)));
        c.rounded_border(px, y, pw, 16.0, 8.0, 1.0, Rgba::hex(0xffffff).a(0.12));
        c.text(md, ps, px + 8.0, y + 11.3, &pt, solid(GREY), 0.6);
        px -= 6.0;
    }

    // the playable bar: fps milestones as segments, the run's fill, a callout with a connector
    let fps = sc["mean_fps"].as_f64();
    let maxf = bar_max_fps(fps.unwrap_or(0.0));
    let (bx, by, bw) = (lx, cy + bar_y, rx - lx);
    c.rounded_rect(bx, by, bw, bh, bh / 2.0, Paint::Solid(Rgba::hex(TRACK)));
    let mut miles: Vec<f64> = vec![10.0, 20.0, 30.0, 45.0, 60.0];
    let mut m = 90.0;
    while m <= maxf + 0.1 {
        miles.push(m);
        m += 30.0;
    }
    // every milestone up to the bar's end (the end itself included)
    let miles: Vec<f64> = miles.into_iter().filter(|m| *m <= maxf + 0.1).collect();
    let fill_end = fps.map(|v| bx + (bw * (v / maxf) as f32).clamp(bh, bw));
    if let Some(fe) = fill_end {
        // teal at the start, blue at the fill's end (as the reference)
        c.rounded_rect(bx, by, fe - bx, bh, bh / 2.0, grad(bx, fe.max(bx + bw * 0.3)));
    }
    // a tick at each milestone: a gap through the bar and a short mark under it
    for mf in miles.iter().filter(|m| **m < maxf - 0.1) {
        let mx = bx + bw * (*mf / maxf) as f32;
        let inside = fill_end.is_some_and(|fe| mx < fe - 2.0);
        c.rounded_rect(mx - 0.75, by, 1.5, bh, 0.0, Paint::Solid(if inside { Rgba::hex(CARD) } else { Rgba::hex(0xffffff).a(0.16) }));
        c.rounded_rect(mx - 0.6, by + bh + 2.0, 1.2, 4.0, 0.6, Paint::Solid(Rgba::hex(GREY)));
    }
    if let Some(fe) = fill_end {
        let label = format!("{} \u{00b7} {:.1} %", layer_head, d.playable_pct.unwrap_or(0.0));
        let (ls, lt) = c.fit(md, 9.0, 7.5, &label, 0.2, 300.0);
        let lw = c.measure(md, ls, &lt, 0.2) + 16.0;
        let (pyy, ph) = (by - 40.0, 17.0);
        let lx0 = (fe - lw / 2.0 + 20.0).clamp(bx, bx + bw - lw);
        c.rounded_rect(lx0, pyy, lw, ph, 8.5, Paint::Solid(Rgba::hex(TILE)));
        c.rounded_border(lx0, pyy, lw, ph, 8.5, 1.0, Rgba::hex(0xffffff).a(0.12));
        c.text(md, ls, lx0 + 8.0, pyy + 12.0, &lt, solid(WHITE), 0.2);
        // the connector: from under the pill down to the fill's end
        let (sx, sy) = (lx0 + lw / 2.0, pyy + ph);
        let (ex, ey) = (fe - 2.0, by + 2.0);
        c.curve([(sx, sy), (sx, sy + 10.0), (ex, ey - 12.0), (ex, ey)], 1.2, Rgba::hex(BLUE));
        c.circle(sx, sy + 0.5, 2.0, solid(BLUE));
        c.circle(ex, ey, 2.2, solid(BLUE));
    }
    // milestone labels on one row: the % (teal) over the fps (white, with a blue dot), centred on
    // the tick; the font shrinks rather than staggering when two would touch
    let label_w = |c: &Canvas, size: f32, mf: f64| {
        let pct = format!("{:.0} %", mf / score::PLAYABLE_FPS * 100.0);
        c.measure(b, size, &format!("{mf:.0} fps"), 0.0).max(c.measure(b, size, &pct, 0.0)) + 9.0
    };
    let centre = |mf: f64| bx + bw * (mf / maxf) as f32;
    let mut size = 9.5;
    while size > 7.0 && miles.windows(2).any(|w| centre(w[1]) - centre(w[0]) < (label_w(&c, size, w[0]) + label_w(&c, size, w[1])) / 2.0 + 6.0) {
        size -= 0.5;
    }
    for mf in &miles {
        let pct = format!("{:.0} %", mf / score::PLAYABLE_FPS * 100.0);
        let fl = format!("{mf:.0} fps");
        let (pw, fw) = (c.measure(b, size - 0.5, &pct, 0.0), c.measure(b, size, &fl, 0.0) + 9.0);
        let mx = centre(*mf);
        let gw = pw.max(fw);
        let left = (mx - gw / 2.0).clamp(bx, bx + bw - gw);
        let mid = left + gw / 2.0;
        let end = *mf >= maxf - 0.1;
        c.text(b, size - 0.5, mid - pw / 2.0, by + bh + 17.0, &pct, solid(if end { GREY } else { TEAL }), 0.0);
        let fx = mid - fw / 2.0;
        if end {
            c.rounded_border(fx, by + bh + 26.0, 4.8, 4.8, 2.4, 1.0, Rgba::hex(BLUE));
        } else {
            c.circle(fx + 2.4, by + bh + 28.4, 2.4, solid(BLUE));
        }
        c.text(b, size, fx + 9.0, by + bh + 32.0, &fl, solid(WHITE), 0.0);
    }

    // the per-shot strip: a thumbnail, the name and the average fps of every shot, in run order
    if let Some(t) = &strip {
        t.draw(&mut c, &fonts, shots, lx, cy + strip_y, tile);
    }
    // a layout preview (not a result): a chip in the header and a band across the strip
    if let Some(lp) = rep.get("layout_preview") {
        let label = lp["label"].as_str().unwrap_or("LAYOUT PREVIEW \u{00b7} NOT A RESULT");
        let note = lp["note"].as_str().unwrap_or("");
        let lw = c.measure(b, 9.5, label, 0.8) + 20.0;
        c.rounded_rect(rx - lw, cy + 24.0, lw, 20.0, 10.0, Paint::Solid(Rgba::hex(AMBER)));
        c.text(b, 9.5, rx - lw + 10.0, cy + 38.0, label, solid(0x111318), 0.8);
        if !note.is_empty() {
            let nw = c.measure(md, 9.0, note, 0.2);
            c.text(md, 9.0, rx - lw - nw - 10.0, cy + 38.0, note, solid(AMBER), 0.2);
        }
        if let Some(t) = &strip {
            let (sy, sh) = (cy + strip_y, t.height());
            let bandh = 30.0;
            let by0 = sy + sh / 2.0 - bandh / 2.0;
            c.rounded_rect(lx, by0, rx - lx, bandh, 8.0, Paint::Solid(Rgba::hex(BG).a(0.78)));
            c.rounded_border(lx, by0, rx - lx, bandh, 8.0, 1.0, Rgba::hex(AMBER).a(0.9));
            let tw = c.measure(dp, 15.0, label, 1.5);
            c.text(dp, 15.0, lx + (rx - lx - tw) / 2.0, by0 + 21.0, label, solid(AMBER), 1.5);
        }
    }
    // the score parts, a row of small tiles
    let parts = &d.parts;
    let n = parts.len().max(1) as f32;
    let (py, ph, pg) = (cy + parts_y, 62.0, 7.0);
    let pw = (rx - lx - (n - 1.0) * pg) / n;
    for (i, p) in parts.iter().enumerate() {
        let x = lx + i as f32 * (pw + pg);
        c.rounded_rect(x, py, pw, ph, 12.0, Paint::Solid(tile));
        // the part's name, and its judge word (coloured, top right) instead of the weight
        let label = p.label.split(" (").next().unwrap_or(&p.label).to_uppercase();
        let judged = p.points.map(score::judge);
        let jw = judged.map(|(w, _)| c.measure(b, 8.0, w, 0.6) + 8.0).unwrap_or(0.0);
        let (ls, lt) = c.fit(md, 8.0, 6.5, &label, 0.6, pw - 24.0 - jw);
        c.text(md, ls, x + 12.0, py + 17.0, &lt, solid(GREY), 0.6);
        if let Some((w, col)) = judged {
            let ww = c.measure(b, 8.0, w, 0.6);
            c.text(b, 8.0, x + pw - 12.0 - ww, py + 17.0, w, solid(col), 0.6);
        }
        match p.points {
            Some(v) => {
                let vt = format!("{}", v.round() as i64);
                let vw = c.text(dp, 18.0, x + 12.0, py + 40.0, &vt, solid(WHITE), -0.5);
                c.text(r, 9.0, x + 16.0 + vw, py + 40.0, "points", solid(GREY), 0.0);
                // 0..2000 points, the 1000 reference marked; the bar in the judge's colour
                let (mx, my, mw) = (x + 12.0, py + 49.0, pw - 24.0);
                c.rounded_rect(mx, my, mw, 4.0, 2.0, Paint::Solid(Rgba::hex(TRACK)));
                let fw = (mw * (v / 2000.0).min(1.0) as f32).max(4.0);
                c.rounded_rect(mx, my, fw, 4.0, 2.0, Paint::Solid(Rgba::hex(score::judge(v).1)));
                c.rounded_rect(mx + mw / 2.0 - 0.5, my - 2.0, 1.0, 8.0, 0.5, Paint::Solid(Rgba::hex(0xffffff).a(0.5)));
            }
            None => {
                c.text(dp, 13.0, x + 12.0, py + 40.0, "not measured", solid(DIM), 0.0);
            }
        }
    }

    // the badge legend: each visible badge as drawn on the shots, with a plain-words meaning
    if !legend.is_empty() {
        let ly = cy + parts_y + 62.0 + 16.0;
        c.text(md, 7.5, lx, ly + 6.0, "WHAT THE BADGES ON THE SHOTS MEAN", solid(DIM), 0.7);
        let mut ry = ly + LEGEND_HEAD - 4.0;
        for (label, lines) in &legend_rows {
            chip_draw(&mut c, &fonts, lx, ry, label, chip_colour(label));
            for (j, line) in lines.iter().enumerate() {
                c.text(r, LEGEND_SIZE, lx + legend_col + 10.0, ry + 8.6 + j as f32 * LEGEND_LINE, line, solid(GREY), 0.0);
            }
            ry += legend_row_h(lines.len());
        }
    }
    // footer: settings bold-ish, the rest grey
    let mut first = bits.clone();
    match rep.pointer("/run/settings/resolved/framegen").and_then(Value::as_str) {
        Some("off") => first.push("no frame generation".into()),
        Some(v) => first.push(format!("frame generation {v}")),
        None => {}
    }
    let first = first.join(" \u{00b7} ");
    let mut rest = vec![];
    if let Some(dt) = s(rep, "/run/started_utc") {
        rest.push(format!("{} UTC", dt.get(..16).unwrap_or(dt).replace('T', " ")));
    }
    rest.push(tool.to_string());
    if let Some(id) = s(rep, "/run/run_id") {
        rest.push(format!("run {id}"));
    }
    rest.push(format!("{}: 1000 points = 30 fps reference", score::VERSION));
    let fy = cy + foot_y;
    let w0 = if first.is_empty() { 0.0 } else { c.text(b, 9.5, lx, fy, &first, solid(0xd2d6e0), 0.0) + 14.0 };
    let (fs, ftxt) = c.fit(r, 9.5, 7.0, &rest.join("  \u{00b7}  "), 0.0, rx - lx - w0);
    c.text(r, fs, lx + w0, fy, &ftxt, solid(DIM), 0.0);
    c.to_png()
}

/// The amber "Not exact" badge after the preset's name (baseline `y`); returns its width.
fn not_exact_badge(c: &mut Canvas, fonts: &Fonts, x: f32, y: f32) -> f32 {
    let label = crate::portwatch::NOT_EXACT;
    let w = c.measure(&fonts.bold, 9.0, label, 0.3) + 16.0;
    c.rounded_rect(x, y - 12.5, w, 17.0, 8.5, Paint::Solid(Rgba::hex(AMBER)));
    c.text(&fonts.bold, 9.0, x + 8.0, y - 0.6, label, Paint::Solid(Rgba::hex(0x111318)), 0.3);
    w
}

/// The teal chip of a shot-set run after the eyebrow (baseline `y`): "Short run · 4 of 10 scenes";
/// returns its width.
fn shot_set_chip(c: &mut Canvas, fonts: &Fonts, x: f32, y: f32, words: &str) -> f32 {
    let w = c.measure(&fonts.bold, 9.5, words, 0.3) + 16.0;
    c.rounded_rect(x, y - 12.5, w, 17.0, 8.5, Paint::Solid(Rgba::hex(TEAL)));
    c.text(&fonts.bold, 9.5, x + 8.0, y - 0.6, words, Paint::Solid(Rgba::hex(0x111318)), 0.3);
    w
}

/// The card's fill: the dark slate with a faint diagonal violet tint (top-left to bottom-right).
fn card_paint(x: f32, y: f32, w: f32, h: f32, alpha: f32) -> Paint {
    Paint::Linear { x0: x, y0: y, x1: x + w, y1: y + h, c0: Rgba::hex(CARD_TL).a(alpha), c1: Rgba::hex(CARD_BR).a(alpha) }
}

/// Badge opacity over the shot's picture (owner, 2026-12-04: half transparent): the fill lets the
/// picture show through; the text stays opaque with a thin outline and a soft shadow for legibility.
pub const CHIP_ALPHA: f32 = 0.55;
const LEGEND_HEAD: f32 = 16.0;
const LEGEND_ROW: f32 = 15.0;
/// 1.0.19: a legend row's text size and the step of its wrapped lines
const LEGEND_SIZE: f32 = 9.0;
const LEGEND_LINE: f32 = 11.5;

/// The height of a legend row of `lines` wrapped lines.
fn legend_row_h(lines: usize) -> f32 {
    LEGEND_ROW + lines.saturating_sub(1) as f32 * LEGEND_LINE
}

/// The legend laid out in `width` units (1.0.19): the badge column's width, and each row's meaning
/// wrapped between words into lines; nothing is shrunk or cut.
fn legend_layout(c: &Canvas, fonts: &Fonts, legend: &[(&'static str, String)], width: f32) -> (f32, Vec<(&'static str, Vec<String>)>) {
    let col_w = legend.iter().map(|(l, _)| c.measure(&fonts.bold, 7.0, l, if *l == INVALID { 0.3 } else { 0.6 }) + 10.0).fold(0.0f32, f32::max);
    let max_w = width - col_w - 10.0;
    let rows = legend.iter().map(|(label, meaning)| {
        let lines: Vec<String> = wrap_pieces(c, &fonts.regular, LEGEND_SIZE, &[vec![(meaning.clone(), GREY)]], max_w).into_iter()
            .map(|line| line.into_iter().map(|p| p.0).collect::<String>()).collect();
        (*label, if lines.is_empty() { vec![String::new()] } else { lines })
    }).collect();
    (col_w, rows)
}

/// Draws one badge (12 units high) at (x, y); returns its width.
fn chip_draw(c: &mut Canvas, fonts: &Fonts, x: f32, y: f32, label: &str, colour: u32) -> f32 {
    let sp = if label == INVALID { 0.3 } else { 0.6 };
    let cw = c.measure(&fonts.bold, 7.0, label, sp) + 10.0;
    c.rounded_rect(x, y, cw, 12.0, 6.0, Paint::Solid(Rgba::hex(BG).a(0.3)));
    c.rounded_rect(x, y, cw, 12.0, 6.0, Paint::Solid(Rgba::hex(colour).a(CHIP_ALPHA)));
    c.rounded_border(x, y, cw, 12.0, 6.0, 0.8, Rgba::hex(colour).a(0.95));
    c.text(&fonts.bold, 7.0, x + 5.0 + 0.5, y + 8.9, label, Paint::Solid(Rgba::hex(BG).a(0.8)), sp);
    c.text(&fonts.bold, 7.0, x + 5.0, y + 8.4, label, Paint::Solid(Rgba::hex(WHITE)), sp);
    cw
}

fn chip_colour(label: &str) -> u32 {
    if label == INVALID { RED } else { AMBER }
}

/// The amber badge of a shot with other warnings (1.0.11: every former invalid flag is a warning).
pub const WARNING: &str = "WARNING";

/// The red badge of an invalid shot (owner, 2026-12-04: "Invalid", one word); a tag only, the
/// shot still counts in the score (owner, 2026-12-05).
pub const INVALID: &str = "Invalid";

/// Why a shot is tagged Invalid, in plain words, for one invalidating flag.
pub fn invalid_reason(code: &str) -> String {
    match code {
        "SHOT_NOT_READY" => "scene not ready".into(),
        "CAMERA_PATH_UNAVAILABLE" => "camera path missing".into(),
        "CAMERA_OVERRIDDEN" => "camera moved".into(),
        "FOCUS_UNAVAILABLE" => "window lost focus".into(),
        "IMAGE_SOFTENED" => "image softened".into(),
        "NOT_MEASURED" => "not measured".into(),
        other => other.to_lowercase().replace('_', " "),
    }
}

/// The reasons an older report (before 1.0.11) gave for tagging a measured shot invalid, as
/// warnings: its own invalid-severity flags (the report's `validity.dropped_shots`, else its own
/// flags whose run-level severity is invalid), at most two, then "+N"; empty when only the run's
/// own flags tagged it (those are the legend's "whole run" warning rows).
fn old_invalid_reasons(rep: &Value, shot: &Value) -> String {
    let id = shot["id"].as_str().unwrap_or("");
    // the shot's own (segment) invalid flags; the run-wide ones are the legend's "whole run" rows
    let invalid_codes: Vec<&str> = rep.pointer("/validity/flags").and_then(Value::as_array).into_iter().flatten()
        .filter(|f| f["severity"] == "invalid")
        .filter(|f| f.get("segments").and_then(Value::as_array).is_some_and(|a| !a.is_empty()))
        .filter_map(|f| f["code"].as_str()).collect();
    let mut codes: Vec<String> = rep.pointer("/validity/dropped_shots").and_then(Value::as_array).into_iter().flatten()
        .filter(|d| d["id"] == id).flat_map(|d| d["codes"].as_array().cloned().unwrap_or_default())
        .filter_map(|c| c.as_str().map(String::from)).collect();
    if codes.is_empty() {
        codes = shot["flags"].as_array().into_iter().flatten()
            .filter_map(|f| f.as_str().or(f["code"].as_str()))
            .filter(|c| invalid_codes.contains(c)).map(String::from).collect();
    }
    codes.dedup();
    let mut words: Vec<String> = codes.iter().take(2).map(|c| invalid_reason(c)).collect();
    if codes.len() > 2 {
        words.push(format!("+{}", codes.len() - 2));
    }
    words.join(", ")
}

/// The run-wide warnings (no segment): (code, detail), for the legend's WARNING rows. An older
/// report's "invalid" severity (before 1.0.11) is shown as a warning too: Bench warns, it never
/// invalidates (owner, 2026-12-05).
pub fn run_wide_warnings(rep: &Value) -> Vec<(String, String)> {
    rep.pointer("/validity/flags").and_then(Value::as_array).into_iter().flatten()
        .filter(|f| f["severity"] == "warn" || f["severity"] == "invalid")
        .filter(|f| f.get("segments").and_then(Value::as_array).is_none_or(|a| a.is_empty()))
        .filter_map(|f| Some((f["code"].as_str()?.to_string(), f["detail"].as_str().unwrap_or("").to_string()))).collect()
}

/// A shot's warnings that get the WARNING badge: its warn-severity flags, except those with their own
/// badge (INPUT, STREAMING, STALL), the HUD and the idle camera (never a badge, owner 2026-12-04).
pub fn shot_warnings(rep: &Value, shot: &Value) -> Vec<String> {
    let warn: Vec<&str> = rep.pointer("/validity/flags").and_then(Value::as_array).into_iter().flatten()
        .filter(|f| f["severity"] == "warn").filter_map(|f| f["code"].as_str()).collect();
    let own = ["USER_INPUT_DURING_SHOT", "STREAM_NOT_SETTLED", "LONG_STALL", "HUD_VISIBLE"];
    let mut out: Vec<String> = shot["flags"].as_array().into_iter().flatten()
        .filter_map(|f| f.as_str().or(f["code"].as_str()))
        .filter(|c| warn.contains(c) && !own.contains(c) && !c.starts_with(crate::report::IDLE_CAMERA_PREFIX))
        .map(String::from).collect();
    out.dedup();
    out
}

/// A shot's warnings in plain words for its WARNING badge and legend row: its warn-severity flags
/// ([`shot_warnings`]), then, on a measured shot an older report (before 1.0.11) tagged invalid,
/// that report's own reasons for it, as warnings.
fn shot_warn_words(rep: &Value, shot: &Value) -> String {
    let mut words: Vec<String> = shot_warnings(rep, shot).iter().map(|c| invalid_reason(c)).collect();
    if shot["valid"] == false && f(shot, "/frame_time/mean_fps").is_some() {
        let old = old_invalid_reasons(rep, shot);
        let run_wide_old = rep.pointer("/validity/flags").and_then(Value::as_array).into_iter().flatten()
            .any(|f| f["severity"] == "invalid" && f.get("segments").and_then(Value::as_array).is_none_or(|a| a.is_empty()));
        if !old.is_empty() && !words.contains(&old) {
            words.push(old);
        } else if old.is_empty() && !run_wide_old {
            // tagged with no reason the report kept: said, never silently (owner, 2026-12-05: no stealth)
            words.push("flagged by an older Bench, no reason recorded".into());
        }
    }
    words.join(", ")
}

/// The plain-words meaning of a badge (from the flag table in DESIGN.md).
pub fn chip_meaning(label: &str) -> &'static str {
    match label {
        "STALL" => "a frame of 2 s or more inside the measured window; counted in the shot's numbers",
        "STREAMING" => "the world was still loading when the shot started",
        "INPUT" => "keyboard, mouse or controller input reached the game during the shot",
        INVALID => "a tag only: the shot's numbers are shown and still count in the score",
        WARNING => "a warning: the numbers are shown and count in the score",
        _ => "",
    }
}

/// The badge legend of a report: the badges visible on its shots (see `Strip::legend`).
pub fn legend_of(rep: &Value) -> Vec<(&'static str, String)> {
    Strip::of(rep).map(|t| t.legend()).unwrap_or_default()
}

/// The per-shot strip's layout: one tile per shot, in run order, in one to three rows.
struct Strip {
    shots: Vec<StripShot>,
    rows: usize,
    cols: usize,
    /// a layout preview (`layout_preview` in the report): no fps, a hero chip
    preview: bool,
    /// the run's own warnings (no shot) in plain words, each a legend row (owner, 2026-12-05: "i
    /// don't want any stealth invalidation"): "settings uncontrolled (SETTINGS_UNCONTROLLED): ..."
    run_warn: Vec<String>,
}

struct StripShot {
    id: String,
    name: String,
    fps: Option<f64>,
    hero: bool,
    /// small amber warning chips on the thumbnail (INPUT, STREAMING, STALL; [`shot_chips`]; WARNING
    /// for the shot's other warnings)
    chips: Vec<&'static str>,
    /// the shot's other warnings in plain words (the legend's WARNING row)
    warns: String,
}

const STRIP_W: f32 = 828.0; // the card's inner width
const STRIP_GAP: f32 = 6.0;
const STRIP_TEXT_H: f32 = 42.0;
const RED: u32 = 0xef4444;

/// The colour of an fps on the playable scale: red under 20, amber 20 to 30, teal 30 and up.
fn fps_colour(fps: f64) -> u32 {
    if fps < 20.0 { RED } else if fps < 30.0 { AMBER } else { TEAL }
}

impl Strip {
    fn of(rep: &Value) -> Option<Strip> {
        // a layout preview may bring its own shot list (the header keeps the report's numbers)
        let list = rep.pointer("/layout_preview/shots").or_else(|| rep.get("shots"));
        let shots: Vec<StripShot> = list.and_then(Value::as_array).into_iter().flatten().map(|s| StripShot {
            id: s["id"].as_str().unwrap_or("").to_string(),
            name: s["title"].as_str().filter(|t| !t.is_empty()).or(s["id"].as_str()).unwrap_or("shot").to_string(),
            fps: f(s, "/frame_time/mean_fps"),
            hero: is_hero(s),
            chips: {
                let mut c = shot_chips(s);
                if !shot_warn_words(rep, s).is_empty() {
                    c.push(WARNING);
                }
                c
            },
            warns: shot_warn_words(rep, s),
        }).collect();
        let words = |(c, d): (String, String)| if d.is_empty() { format!("{} ({c})", invalid_reason(&c)) } else { format!("{} ({c}): {d}", invalid_reason(&c)) };
        let run_warn = run_wide_warnings(rep).into_iter().map(words).collect();
        if shots.is_empty() {
            return None;
        }
        // 10-12 shots: two rows of 5-6; 16: two rows of 8
        let rows = shots.len().div_ceil(8).clamp(1, 3);
        let cols = shots.len().div_ceil(rows);
        Some(Strip { shots, rows, cols, preview: rep.get("layout_preview").is_some(), run_warn })
    }

    /// The legend: only the badges that appear on this card (deduplicated, in a fixed order:
    /// INPUT, STREAMING, STALL, WARNING), each with its meaning; one WARNING row per run-wide
    /// warning and per warned shot, with its reason. An older report's invalid tags are among the
    /// warnings (no Invalid row since 1.0.21: Bench warns, it never invalidates). Empty when none
    /// is shown.
    fn legend(&self) -> Vec<(&'static str, String)> {
        if self.preview {
            return vec![];
        }
        let mut out: Vec<(&'static str, String)> = ["INPUT", "STREAMING", "STALL"].into_iter()
            .filter(|k| self.shots.iter().any(|s| s.chips.contains(k)))
            .map(|k| (k, chip_meaning(k).to_string())).collect();
        // every warning with its reason (owner, 2026-12-05: no stealth): one row per run-wide
        // warning, then the shots' own; the first row carries the badge's meaning
        let mut warn_rows: Vec<String> = self.run_warn.iter().map(|r| format!("whole run: {r}")).collect();
        // 1.0.19: one row per warned shot (they shared one row, cut off from the third shot on)
        warn_rows.extend(self.shots.iter().filter(|s| !s.warns.is_empty()).map(|s| format!("{}: {}", s.name, s.warns)));
        for (i, r) in warn_rows.into_iter().enumerate() {
            out.push((WARNING, if i == 0 { format!("{} \u{2014} {r}", chip_meaning(WARNING)) } else { r }));
        }
        out
    }

    fn tile_w(&self) -> f32 {
        (STRIP_W - (self.cols as f32 - 1.0) * STRIP_GAP) / self.cols as f32
    }

    fn thumb_h(&self) -> f32 {
        (self.tile_w() * 9.0 / 16.0).min(76.0)
    }

    fn tile_h(&self) -> f32 {
        self.thumb_h() + STRIP_TEXT_H
    }

    fn height(&self) -> f32 {
        self.rows as f32 * self.tile_h() + (self.rows as f32 - 1.0) * STRIP_GAP
    }

    fn draw(&self, c: &mut Canvas, fonts: &Fonts, stills: &[(String, Rgb)], x0: f32, y0: f32, tile: Rgba) {
        let (tw, th, ih) = (self.tile_w(), self.tile_h(), self.thumb_h());
        for (i, sh) in self.shots.iter().enumerate() {
            let (row, col) = (i / self.cols, i % self.cols);
            let (x, y) = (x0 + col as f32 * (tw + STRIP_GAP), y0 + row as f32 * (th + STRIP_GAP));
            c.rounded_rect(x, y, tw, th, 8.0, Paint::Solid(tile));
            // the still, rounded; a dark placeholder without one
            match stills.iter().find(|(id, _)| *id == sh.id) {
                Some((_, img)) => c.image_cover_clip(img, x, y, tw, ih, 0.0, 0.0, (x, y, tw, ih, 8.0)),
                None => {
                    c.rounded_rect(x, y, tw, ih, 8.0, Paint::Solid(Rgba::hex(TRACK)));
                    let (ns, nt) = c.fit(&fonts.regular, 7.0, 6.0, "no still", 0.0, tw - 12.0);
                    let nw = c.measure(&fonts.regular, ns, &nt, 0.0);
                    c.text(&fonts.regular, ns, x + (tw - nw) / 2.0, y + ih / 2.0 + 2.5, &nt, Paint::Solid(Rgba::hex(DIM)), 0.0);
                }
            }
            // name (grey) and the average fps (big, white)
            let (ns, nt) = c.fit(&fonts.medium, 8.5, 6.5, &sh.name, 0.0, tw - 14.0);
            c.text(&fonts.medium, ns, x + 7.0, y + ih + 12.0, &nt, Paint::Solid(Rgba::hex(GREY)), 0.0);
            match sh.fps {
                _ if self.preview => {
                    c.text(&fonts.display, 16.0, x + 7.0, y + ih + 30.0, "\u{2014}", Paint::Solid(Rgba::hex(DIM)), 0.0);
                }
                Some(v) => {
                    let vt = format!("{v:.1}");
                    // an invalid shot's fps is shown as is: Invalid is only a tag (owner, 2026-12-05)
                    let vcol = WHITE;
                    let vw = c.text(&fonts.display, 16.0, x + 7.0, y + ih + 30.0, &vt, Paint::Solid(Rgba::hex(vcol)), -0.4);
                    c.text(&fonts.regular, 8.0, x + 10.0 + vw, y + ih + 30.0, "fps", Paint::Solid(Rgba::hex(GREY)), 0.0);
                    // the playable-scale bar along the bottom
                    c.rounded_rect(x + 7.0, y + th - 5.0, tw - 14.0, 2.5, 1.25, Paint::Solid(Rgba::hex(fps_colour(v))));
                }
                None => {
                    c.text(&fonts.regular, 9.0, x + 7.0, y + ih + 29.0, "not measured", Paint::Solid(Rgba::hex(DIM)), 0.0);
                }
            }
            if self.preview && sh.hero {
                let cw = c.measure(&fonts.bold, 7.0, "HERO", 0.6) + 10.0;
                c.rounded_rect(x + 5.0, y + ih - 17.0, cw, 12.0, 6.0, Paint::Solid(Rgba::hex(BLUE).a(0.92)));
                c.text(&fonts.bold, 7.0, x + 10.0, y + ih - 8.4, "HERO", Paint::Solid(Rgba::hex(WHITE)), 0.6);
            }
            if !self.preview {
                // warnings only (the shot stays in the score): small amber chips, left to right
                let mut cx = x + 5.0;
                for chip in &sh.chips {
                    let cw = chip_draw(c, fonts, cx, y + ih - 17.0, chip, AMBER);
                    cx += cw + 4.0;
                }
            }
        }
    }
}

/// The small amber warning chips of a shot (the card's thumbnails, the HTML report, the results
/// screen): INPUT for USER_INPUT_DURING_SHOT, STREAMING for STREAM_NOT_SETTLED, STALL for LONG_STALL
/// (a frame of 2 s or more in the shot). HUD_VISIBLE and the idle camera's flags never get one
/// (owner, 2026-12-04: "no HUD badge"); they stay in the report's flag list.
pub fn shot_chips(shot: &Value) -> Vec<&'static str> {
    let has = |code: &str| shot["flags"].as_array().into_iter().flatten().any(|f| f == code || f["code"] == code);
    [("USER_INPUT_DURING_SHOT", "INPUT"), ("STREAM_NOT_SETTLED", "STREAMING"), ("LONG_STALL", "STALL")].into_iter().filter(|(c, _)| has(c)).map(|(_, l)| l).collect()
}

/// The user's input reached the game during this shot (its USER_INPUT_DURING_SHOT flag).
pub fn had_input(shot: &Value) -> bool {
    shot["flags"].as_array().into_iter().flatten().any(|f| f == "USER_INPUT_DURING_SHOT")
}

/// The world had not finished streaming in when this shot began (its STREAM_NOT_SETTLED flag).
pub fn not_streamed(shot: &Value) -> bool {
    shot["flags"].as_array().into_iter().flatten().any(|f| f == "STREAM_NOT_SETTLED")
}

/// A shot marked as the result image's backdrop: `"hero"` in its `tags` (or `hero: true`).
pub fn is_hero(shot: &Value) -> bool {
    shot["hero"] == true || shot["tags"].as_array().into_iter().flatten().any(|t| t == "hero")
}

/// The stills that may be the result image's backdrop, best first, as (path relative to the
/// folder holding `stills/`, hero): hero shots first, then valid outdoor shots (none flagged as
/// left out of the score), then any valid shot's still. [`pick_backdrop`] chooses among them.
pub fn backdrop_candidates(rep: &Value) -> Vec<(String, bool)> {
    let stills: Vec<&str> = rep.pointer("/recording/video/stills").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    let still_of = |id: &str| stills.iter().find(|p| crate::runfolder::still_shot_id(p).as_deref() == Some(id)).map(|p| p.to_string());
    let shots: Vec<&Value> = rep.get("shots").and_then(Value::as_array).into_iter().flatten().collect();
    // the HUD (a warning since 2026-12-04, still in the score) keeps a still off the backdrop
    let clean = |s: &Value| s["valid"] == true && !score::flag_codes(s).iter().any(|c| score::EXCLUDE_FLAGS.contains(&c.as_str()) || c == "HUD_VISIBLE");
    let mut out: Vec<(String, bool)> = vec![];
    let add = |p: Option<String>, hero: bool, out: &mut Vec<(String, bool)>| {
        if let Some(p) = p {
            if !out.iter().any(|(q, _)| *q == p) {
                out.push((p, hero));
            }
        }
    };
    // the run's hero still (stills.json "hero", as recording.video.hero_still), unless it is only
    // the stills worker's fallback (no hero shot in the path)
    let v = &rep["recording"]["video"];
    if v["hero_fallback"] != true {
        add(v["hero_still"].as_str().map(String::from), true, &mut out);
    }
    for s in shots.iter().filter(|s| is_hero(s) && s["valid"] == true) {
        add(s["id"].as_str().and_then(still_of), true, &mut out);
    }
    for s in shots.iter().filter(|s| s["area"] == "outdoor" && clean(s)) {
        add(s["id"].as_str().and_then(still_of), false, &mut out);
    }
    if out.is_empty() {
        for s in shots.iter().filter(|s| clean(s)) {
            add(s["id"].as_str().and_then(still_of), false, &mut out);
        }
    }
    out
}

/// The backdrop among decoded candidates (hero flag, image): the first hero, else the sharpest.
pub fn pick_backdrop(cands: Vec<(bool, Rgb)>) -> Option<Rgb> {
    if let Some(i) = cands.iter().position(|(h, _)| *h) {
        return cands.into_iter().nth(i).map(|c| c.1);
    }
    cands.into_iter().map(|(_, img)| (crate::canvas::sharpness(&img), img)).max_by(|a, b| a.0.total_cmp(&b.0)).map(|c| c.1)
}

/// The first backdrop candidate (no decoding): see [`backdrop_candidates`].
pub fn backdrop_still(rep: &Value) -> Option<String> {
    backdrop_candidates(rep).into_iter().next().map(|c| c.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_a_1920x1080_png_from_a_bare_report() {
        let png = render(&json!({}), None, &[], "GTAVI-Bench test").unwrap();
        let (w, h, px) = crate::canvas::decode_png_rgba(&png).unwrap();
        assert_eq!(w, W * 2);
        assert!(h >= H * 2);
        // not one flat colour: the card and its text were drawn
        let first = &px[..4];
        assert!(px.chunks_exact(4).any(|p| p != first));
    }

    /// The 2026-12-04 23:14 landing13 run's numbers (its report.json), trimmed to what the facts read.
    fn facts_report() -> Value {
        json!({
            "run": {"timeline_s": {"launch_to_window_s": 19.804, "launch_to_first_3d_frame_s": 69.758, "first_3d_frame_to_ready_s": 21.016,
                                   "first_3d_frame_to_t0_s": 30.944, "t0_to_close_s": 302.831}},
            "process_scope": {"pid": 32196, "process_name": "victory.exe", "label": "combined game+port (the title runs inside the port's process)"},
            "run_summary": {"memory": {
                "private_working_set_gib": {"status": "measured", "median": 7.524, "peak": 8.149},
                "working_set_gib": {"status": "measured", "median": 16.594, "peak": 17.423},
                "private_commit_gib": {"status": "measured", "median": 26.079, "peak": 27.388},
                "gpu_dedicated_gib": {"status": "measured", "median": 12.491, "peak": 12.973},
                "gpu_shared_gib": {"status": "measured", "median": 3.671, "peak": 4.347}}},
            "shots": [
                {"id": "kitchen-dolly", "title": "Kitchen, slow dolly toward the fridge", "valid": true, "frame_time": {"mean_fps": 22.652}},
                {"id": "house-yard-wide", "title": "House, yard and drive from across the lot", "valid": true, "frame_time": {"mean_fps": 15.989}},
                {"id": "dropped", "title": "A dropped shot", "valid": false, "frame_time": {"mean_fps": 90.0}}
            ]})
    }

    #[test]
    fn time_played_is_launch_to_exit() {
        let r = facts_report();
        // 69.758 + 30.944 + 302.831: the launch event to the kill event of that run (403.53 s)
        assert!((time_played_s(&r).unwrap() - 403.533).abs() < 1e-6);
        let f = &facts(&r)[0];
        assert_eq!((f.value.as_str(), f.label.as_str(), f.detail.as_str()), ("6 min 44 s", "Time played", "game running, launch to exit"));
        assert_eq!(duration_words(48.4), "48 s");
        assert_eq!(duration_words(3725.0), "1 h 02 min");
        // an older report's names
        let old = json!({"run": {"timeline_s": {"launch_to_world_s": 60.0, "world_to_t0_s": 30.0, "t0_to_close_s": 300.0}}});
        assert_eq!(time_played_s(&old), Some(390.0));
        // a part missing (no exit): not measured, never a guess
        let mut r2 = r.clone();
        r2["run"]["timeline_s"]["t0_to_close_s"] = Value::Null;
        assert_eq!(time_played_s(&r2), None);
        let f = &facts(&r2)[0];
        assert_eq!((f.value.as_str(), f.measured), (NOT_MEASURED, false));
    }

    #[test]
    fn highest_average_is_the_best_counted_shot() {
        let r = facts_report();
        // an invalid shot counts like any other (1.0.10: Invalid is only a tag)
        assert_eq!(best_shot_fps(&r), Some((90.0, "A dropped shot".to_string())));
        let f = &facts(&r)[1];
        assert_eq!((f.value.as_str(), f.label.as_str()), ("90.0 fps", "Highest average fps"));
        assert_eq!(f.detail, "best shot: A dropped shot");
        // no valid shot: the best measured one; no fps at all: not measured
        let only_dropped = json!({"shots": [{"id": "x", "valid": false, "frame_time": {"mean_fps": 12.0}}]});
        assert_eq!(best_shot_fps(&only_dropped), Some((12.0, "x".to_string())));
        let none = json!({"shots": [{"id": "x", "valid": true, "frame_time": {}}]});
        assert_eq!(facts(&none)[1].value, NOT_MEASURED);
    }

    #[test]
    fn vram_is_dedicated_peak_with_shared_said_apart() {
        let r = facts_report();
        let f = &facts(&r)[2];
        assert_eq!((f.value.as_str(), f.label.as_str()), ("13.0 GiB", "VRAM used by the game (dedicated, peak)"));
        assert_eq!(f.detail, "median 12.5 GiB  \u{00b7}  shared GPU memory 4.3 GiB peak, not added");
        // never the sum of the two
        assert!(!f.value.contains("17.3"));
        let mut r2 = r.clone();
        r2["run_summary"]["memory"]["gpu_dedicated_gib"] = json!({"status": "not_measured", "median": null, "peak": null});
        r2["run_summary"]["memory"]["gpu_shared_gib"] = json!({"status": "not_measured"});
        let f = &facts(&r2)[2];
        assert_eq!((f.value.as_str(), f.measured), (NOT_MEASURED, false));
        assert_eq!(f.detail, "shared GPU memory not measured");
    }

    #[test]
    fn ram_is_the_private_working_set_task_managers_column() {
        let r = facts_report();
        // the one RAM card's line: the private working set, Task Manager's Details > Memory column
        assert_eq!(task_manager_line(&r), "Task Manager's Memory column: 8.1 GiB peak");
        let mut med = r.clone();
        med["run_summary"]["memory"]["private_working_set_gib"] = json!({"status": "measured", "median": 7.524});
        assert_eq!(task_manager_line(&med), "Task Manager's Memory column: 7.5 GiB median");
        let mut nm = r.clone();
        nm["run_summary"]["memory"]["private_working_set_gib"] = json!({"status": "not_measured", "median": 1.0, "peak": 2.0});
        assert_eq!(task_manager_line(&nm), "Task Manager's Memory column: not measured");
        // no RAM fact: three facts, each "not measured" on a bare report
        assert_eq!(facts(&r).len(), 3);
        // the game's own process, said once over the facts: one process for game and port here
        assert_eq!(process_words(&r), "victory.exe: game + port in one process");
        assert_eq!(process_words(&json!({})), "the game's own process");
        let bare = json!({});
        let fs = facts(&bare);
        assert!(fs.iter().all(|f| f.value == NOT_MEASURED && !f.measured), "{fs:?}");
        assert_eq!(fs.iter().map(|f| f.label.as_str()).collect::<Vec<_>>(),
                   ["Time played", "Highest average fps", "VRAM used by the game (dedicated)"]);
    }

    #[test]
    fn info_lines_wrap_within_the_left_half_and_keep_their_colours() {
        let fonts = Fonts::load();
        let m = Canvas::new(8, 8, SCALE, Rgba::hex(BG));
        let mut r = facts_report();
        r["host_context"] = json!({"before_test": {"available_physical_mib": {"median": 17000.0}},
            "available_physical_mib": {"median": 614.0}, "available_physical_lowest_mib": 205.0});
        r["system"] = json!({"ram": {"total_gib": 31.9}, "cpu": {"model": "AMD Ryzen 9 5900X 12-Core Processor"}});
        let d = score::display(&r);
        let w = 480.0;
        let lines = info_lines(&m, &fonts, &r, &d, w);
        assert!(!lines.is_empty());
        for l in &lines {
            let t: String = l.iter().map(|p| p.0.as_str()).collect();
            assert!(m.measure(&fonts.regular, INFO_SIZE, &t, 0.0) <= w + 0.5, "too wide: {t}");
        }
        // the low PC RAM reads amber, wrapped or not, and every word is kept
        let all: String = lines.iter().flatten().map(|p| p.0.as_str()).collect();
        assert!(all.contains("low: explains hitches and paging") && all.contains("0.2 GiB lowest available while measuring"), "{all}");
        assert!(lines.iter().flatten().filter(|p| p.0.contains("available")).all(|p| p.1 == AMBER));
    }

    #[test]
    fn evidence_note_is_discreet_and_honest() {
        assert_eq!(evidence_note(&json!({})), None);
        let up = json!({"recording": {"evidence_screenshot": {"file": "evidence-screenshot.jpg", "width": 3840, "height": 2160,
            "shot_title": "House, yard and drive from across the lot", "upscaled_from": "2458x1353", "source": "window"}}});
        assert_eq!(evidence_note(&up).unwrap(), "Evidence screenshot (House, yard and drive from across the lot): 3840x2160, upscaled from 2458x1353");
        let port = json!({"recording": {"evidence_screenshot": {"width": 3840, "height": 2160, "source": "port", "shot": "s"}}});
        assert_eq!(evidence_note(&port).unwrap(), "Evidence screenshot (s): 3840x2160, the port's own frame");
        // not saved: no note
        assert_eq!(evidence_note(&json!({"recording": {"evidence_screenshot": {"file": null, "error": "x"}}})), None);
        let png = render(&up, None, &[], "t").unwrap();
        assert_eq!(crate::canvas::decode_png_rgba(&png).unwrap().0, W * 2);
    }

    #[test]
    fn backdrop_prefers_hero_then_clean_outdoor() {
        let rep = json!({
            "recording": {"video": {"stills": ["stills/in.jpg", "stills/out-hud.jpg", "stills/out.jpg", "stills/night.jpg"]}},
            "shots": [
                {"id": "in", "area": "indoor", "valid": true, "flags": []},
                {"id": "out-hud", "area": "outdoor", "valid": true, "flags": ["HUD_VISIBLE"]},
                {"id": "out", "area": "outdoor", "valid": true, "flags": []},
                {"id": "night", "area": "outdoor", "valid": true, "tags": ["hero"]}
            ]});
        let c = backdrop_candidates(&rep);
        assert_eq!(c, vec![("stills/night.jpg".to_string(), true), ("stills/out.jpg".to_string(), false)]);
        // no hero: the sharpest wins
        let flat = Rgb { w: 8, h: 8, px: vec![100; 192] };
        let mut px = vec![0u8; 192];
        for (i, p) in px.chunks_exact_mut(3).enumerate() {
            p.fill(if i % 2 == 0 { 255 } else { 0 });
        }
        let sharp = Rgb { w: 8, h: 8, px };
        assert_eq!(pick_backdrop(vec![(false, flat.clone()), (false, sharp.clone())]).unwrap().px, sharp.px);
        assert_eq!(pick_backdrop(vec![(false, sharp), (true, flat.clone())]).unwrap().px, flat.px);
        assert!(backdrop_candidates(&json!({})).is_empty());
    }

    #[test]
    fn renders_with_a_backdrop_and_ram() {
        let mut px = vec![0u8; 64 * 36 * 3];
        for (i, p) in px.iter_mut().enumerate() {
            *p = (i % 251) as u8;
        }
        let img = Rgb { w: 64, h: 36, px };
        let rep = json!({"run_summary": {"memory": {"private_working_set_gib": {"median": 6.6, "peak": 6.8},
            "private_commit_gib": {"median": 24.5, "peak": 25.0},
            "working_set_gib": {"median": 16.1, "peak": 16.4}}},
            "host_context": {"available_physical_mib": {"median": 524.0}, "available_physical_lowest_mib": 400.0},
            "system": {"ram": {"total_gib": 31.9}}});
        let d = score::display(&rep);
        assert_eq!(d.game_ram.as_ref().unwrap().value, "24.5 GiB");
        assert!(d.game_ram.as_ref().unwrap().detail.contains("private working set 6.6 / 6.8 GiB") && d.game_ram.as_ref().unwrap().detail.starts_with("Private commit 24.5 / 25.0 GiB"));
        assert!(d.pc_ram.as_ref().unwrap().low);
        let png = render(&rep, Some(&img), &[], "GTAVI-Bench test").unwrap();
        assert_eq!(crate::canvas::decode_png_rgba(&png).unwrap().0, W * 2);
    }

    #[test]
    fn strip_grows_the_image() {
        let shots: Vec<Value> = (0..16).map(|i| json!({"id": format!("s{i}"), "title": format!("Shot {i}"), "valid": i != 3,
            "frame_time": {"mean_fps": 10.0 + i as f64 * 2.0}, "time_of_day": {"observed_at_end": "21:0:0"}})).collect();
        let rep = json!({"shots": shots});
        let t = Strip::of(&rep).unwrap();
        assert_eq!((t.rows, t.cols), (2, 8));
        let img = Rgb { w: 32, h: 18, px: vec![90; 32 * 18 * 3] };
        let png = render(&rep, None, &[("s0".into(), img)], "GTAVI-Bench test").unwrap();
        let (w, h, _) = crate::canvas::decode_png_rgba(&png).unwrap();
        assert_eq!(w, W * 2);
        assert!(h > H * 2, "the strip makes the image taller");
        assert_eq!(fps_colour(19.9), RED);
        assert_eq!(fps_colour(25.0), AMBER);
        assert_eq!(fps_colour(30.0), TEAL);
    }

    fn shot(id: &str, valid: bool, flags: &[&str]) -> Value {
        json!({"id": id, "valid": valid, "flags": flags, "frame_time": {"mean_fps": 60.0}})
    }

    #[test]
    fn legend_lists_exactly_the_visible_badges_once_in_stable_order() {
        let rep = json!({"shots": [
            shot("a", true, &["LONG_STALL", "HUD_VISIBLE"]),
            shot("b", false, &["HUD_VISIBLE", "USER_INPUT_DURING_SHOT"]),
            shot("c", true, &["STREAM_NOT_SETTLED", "IDLE_CAMERA_ACTIVE"]),
        ]});
        let kinds: Vec<&str> = legend_of(&rep).into_iter().map(|(k, _)| k).collect();
        // shot b, tagged invalid by an older report with no reason kept: a WARNING row that says so
        assert_eq!(kinds, ["INPUT", "STREAMING", "STALL", "WARNING"]);
        assert!(legend_of(&rep)[3].1.contains("b: flagged by an older Bench, no reason recorded"), "{:?}", legend_of(&rep));
        assert!(legend_of(&rep).iter().all(|(_, m)| !m.is_empty()));
        let only_hud = json!({"shots": [shot("a", true, &["HUD_VISIBLE"]), shot("b", true, &["HUD_VISIBLE"])]});
        // no HUD badge (owner, 2026-12-04): HUD_VISIBLE alone gives no legend
        assert!(legend_of(&only_hud).is_empty());
    }

    #[test]
    fn legend_is_absent_without_badges_and_the_card_grows_with_it() {
        let clean = json!({"shots": [shot("a", true, &[]), shot("b", true, &["IDLE_CAMERA_ACTIVE"])]});
        assert!(legend_of(&clean).is_empty());
        let busy = json!({"shots": [shot("a", true, &["HUD_VISIBLE", "LONG_STALL"]), shot("b", true, &[])]});
        let (_, h0, _) = crate::canvas::decode_png_rgba(&render(&clean, None, &[], "t").unwrap()).unwrap();
        let (_, h1, _) = crate::canvas::decode_png_rgba(&render(&busy, None, &[], "t").unwrap()).unwrap();
        assert!(h1 >= h0);
    }

    /// 1.0.19: with three or more warned shots, or a long run-wide reason, the legend lost reasons
    /// (one shrunk row, cut with "…"). One row per shot, wrapped; the card grows; nothing is cut.
    #[test]
    fn every_warning_reason_is_on_the_legend_in_full() {
        let long = "the settings ask for DLSS Quality at 3840x2160 but this build of the port reads none of them, so the game ran with its own defaults, which the report lists one by one under Settings, with where each came from";
        let mk = |n: usize| {
            let shots: Vec<Value> = (0..n).map(|i| json!({"id": format!("s{i}"), "title": format!("Shot number {i} with a long name"), "valid": true,
                "flags": ["DISK_ACTIVITY", "HOST_LOAD", "SHOT_FOV_NOT_SET", "MEMORY_NOT_SAMPLED"], "frame_time": {"mean_fps": 40.0}})).collect();
            json!({"validity": {"valid": true, "flags": [
                {"code": "SETTINGS_UNCONTROLLED", "severity": "warn", "detail": long},
                {"code": "DISK_ACTIVITY", "severity": "warn", "detail": "x", "segments": ["a"]},
                {"code": "HOST_LOAD", "severity": "warn", "detail": "x", "segments": ["a"]},
                {"code": "SHOT_FOV_NOT_SET", "severity": "warn", "detail": "x", "segments": ["a"]},
                {"code": "MEMORY_NOT_SAMPLED", "severity": "warn", "detail": "x", "segments": ["a"]}]},
                "shots": shots})
        };
        let rep = mk(4);
        let leg = legend_of(&rep);
        let warn_rows: Vec<&String> = leg.iter().filter(|(k, _)| *k == WARNING).map(|(_, m)| m).collect();
        // the run-wide row, then one row per shot
        assert_eq!(warn_rows.len(), 1 + 4, "{leg:?}");
        assert!(warn_rows[0].contains(long), "{}", warn_rows[0]);
        for i in 0..4 {
            assert!(warn_rows[1 + i].starts_with(&format!("Shot number {i} with a long name: ")), "{}", warn_rows[1 + i]);
        }
        // laid out on the card: wrapped between words, every word kept, no ellipsis
        let fonts = Fonts::load();
        let m = Canvas::new(8, 8, SCALE, Rgba::hex(BG));
        let (col, rows) = legend_layout(&m, &fonts, &leg, 896.0 - 68.0);
        assert!(col > 0.0);
        for ((_, meaning), (_, lines)) in leg.iter().zip(&rows) {
            assert!(lines.iter().all(|l| !l.contains('\u{2026}')));
            assert_eq!(lines.join(" ").split_whitespace().collect::<Vec<_>>(), meaning.split_whitespace().collect::<Vec<_>>());
            assert!(lines.iter().all(|l| m.measure(&fonts.regular, LEGEND_SIZE, l, 0.0) <= 896.0 - 68.0 - col - 10.0 + 0.01), "{lines:?}");
        }
        assert!(rows[0].1.len() >= 2, "the long run-wide reason wraps: {:?}", rows[0].1);
        // the legend (and so the card) grows with the rows
        let height = |r: &Value| legend_layout(&m, &fonts, &legend_of(r), 896.0 - 68.0).1.iter().map(|(_, l)| legend_row_h(l.len())).sum::<f32>();
        assert!(height(&rep) > height(&mk(2)) + LEGEND_ROW);
        let (_, h2, _) = crate::canvas::decode_png_rgba(&render(&mk(2), None, &[], "t").unwrap()).unwrap();
        let (_, h4, _) = crate::canvas::decode_png_rgba(&render(&rep, None, &[], "t").unwrap()).unwrap();
        assert!(h4 >= h2, "{h4} >= {h2}");
    }

    /// Pixels close to `colour` (within `tol` per channel) in a region (units, 2x density).
    fn count_colour(png: &[u8], colour: u32, region: (f32, f32, f32, f32), tol: i32) -> usize {
        let (w, _h, px) = crate::canvas::decode_png_rgba(png).unwrap();
        let (r, g, b) = (((colour >> 16) & 255) as i32, ((colour >> 8) & 255) as i32, (colour & 255) as i32);
        let (x0, y0, x1, y1) = ((region.0 * SCALE) as u32, (region.1 * SCALE) as u32, (region.2 * SCALE) as u32, (region.3 * SCALE) as u32);
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                if i + 2 < px.len() && (px[i] as i32 - r).abs() <= tol && (px[i + 1] as i32 - g).abs() <= tol && (px[i + 2] as i32 - b).abs() <= tol {
                    n += 1;
                }
            }
        }
        n
    }

    fn closest_report() -> Value {
        json!({"run": {"preset": {"id": "portwatch", "name": "portwatch", "kind": "base", "match": "closest",
            "mismatches": [{"setting": "upscaler", "asked": "DLSS Quality", "used": "FSR Quality", "why": "this port has no DLSS the tool can set"},
                           {"setting": "output_resolution", "asked": "3840x2160", "used": "2560x1440 (desktop)", "why": "the desktop is 2560x1440"}]},
            "settings": {"resolved": {"output_resolution": "2560x1440", "upscaler": "fsr", "upscaler_mode": "quality", "framegen": "off"}}}})
    }

    #[test]
    fn a_closest_portwatch_run_shows_the_not_exact_badge_next_to_the_preset() {
        // the preset line: "Preset: PortWatch (closest)" at y = TOP_BAND + 201, the amber badge after it
        let line = (66.0, TOP_BAND + 186.0, 894.0, TOP_BAND + 206.0);
        let png = render(&closest_report(), None, &[], "t").unwrap();
        let amber = count_colour(&png, AMBER, line, 6);
        assert!(amber > 400, "an amber badge and line on the preset row: {amber} amber pixels");
        // the exact PortWatch: no badge, no amber on that row
        let mut exact = closest_report();
        exact["run"]["preset"].as_object_mut().unwrap().remove("match");
        let png = render(&exact, None, &[], "t").unwrap();
        assert_eq!(count_colour(&png, AMBER, line, 6), 0);
        // the label and the line the badge stands with
        let ms = crate::portwatch::report_mismatches(&closest_report()).unwrap();
        assert_eq!(crate::portwatch::short_line(&ms), "DLSS Quality \u{2192} FSR Quality; output 3840x2160 \u{2192} 2560x1440 (desktop)");
        assert!(crate::portwatch::report_mismatches(&exact).is_none());
    }

    /// 1.0.19 review: a report made before 1.0.11 (when flags could still invalidate) showed a red
    /// "Invalid" chip on its shots. Bench warns, it never invalidates: those shots get the amber
    /// WARNING badge with the old report's reasons, and no Invalid chip or legend row anywhere.
    #[test]
    fn an_older_reports_invalid_shot_is_a_warning_with_its_reason() {
        let rep = json!({
            "validity": {"valid": true, "flags": [
                {"code": "SHOT_NOT_READY", "severity": "invalid", "detail": "x", "segments": ["seg-a"]},
                {"code": "CAMERA_OVERRIDDEN", "severity": "invalid", "detail": "x", "segments": ["seg-b"]},
                {"code": "IMAGE_SOFTENED", "severity": "invalid", "detail": "x", "segments": ["seg-b"]},
                {"code": "FOCUS_UNAVAILABLE", "severity": "invalid", "detail": "x", "segments": ["seg-b"]},
                {"code": "LONG_STALL", "severity": "warn", "detail": "x", "segments": ["seg-a"]}],
                "dropped_shots": [{"id": "city", "codes": ["SHOT_NOT_READY"]}]},
            "shots": [
                {"id": "city", "title": "City centre intersection", "valid": false, "flags": ["SHOT_NOT_READY", "LONG_STALL"], "frame_time": {"mean_fps": 41.0}},
                {"id": "swamp", "title": "Swamp", "valid": false, "flags": ["CAMERA_OVERRIDDEN", "IMAGE_SOFTENED", "FOCUS_UNAVAILABLE"], "frame_time": {"mean_fps": 38.0}},
                {"id": "beach", "title": "Beach", "valid": true, "flags": [], "frame_time": {"mean_fps": 50.0}}]});
        let leg = legend_of(&rep);
        assert!(!leg.iter().any(|(k, _)| *k == INVALID), "no Invalid row: {leg:?}");
        let warn: Vec<&String> = leg.iter().filter(|(k, _)| *k == WARNING).map(|(_, m)| m).collect();
        assert_eq!(warn, [&format!("{} \u{2014} City centre intersection: scene not ready", chip_meaning(WARNING)),
                          &"Swamp: camera moved, image softened, +1".to_string()]);
        // the stall keeps its own STALL badge and is not repeated as a warning reason
        assert!(!warn.iter().any(|m| m.contains("stall")), "{warn:?}");
        assert_eq!(invalid_reason("STREAMING_NOT_READY"), "streaming not ready");
        let t = Strip::of(&rep).unwrap();
        assert!(t.shots[0].chips.contains(&WARNING) && t.shots[0].chips.contains(&"STALL"));
        assert!(t.shots[1].chips.contains(&WARNING));
        assert!(t.shots[2].chips.is_empty(), "nothing on the shot without warnings");
        // the tiles: no red chip anywhere; the numbers stay
        let png = render(&rep, None, &[], "t").unwrap();
        let (tw, sy) = (t.tile_w(), TOP_BAND + 322.0 + 18.0 + 44.0);
        let red = |col: f32| count_colour(&png, RED, (34.0 + 32.0 + col * (tw + STRIP_GAP), sy, 34.0 + 32.0 + col * (tw + STRIP_GAP) + 60.0, sy + 20.0), 40);
        assert_eq!((red(0.0), red(1.0), red(2.0)), (0, 0, 0), "no red Invalid chip");
        assert_eq!(t.shots.iter().map(|s| s.fps).collect::<Vec<_>>(), vec![Some(41.0), Some(38.0), Some(50.0)]);
        // the pill under the tiles says warnings, not invalid
        assert_eq!(score::display(&rep).dropped, 1);
    }

    /// 1.0.8: a run invalid for a run-wide flag (PRESET_MISMATCH, no segment) showed every shot
    /// Invalid, "Not measured" and no reason. Now the reason is a whole-run warning on the legend
    /// and every number stays.
    #[test]
    fn a_run_wide_invalid_flag_of_an_older_report_is_a_named_warning_and_the_numbers_stay() {
        let rep = json!({
            "validity": {"valid": false, "flags": [
                {"code": "PRESET_MISMATCH", "severity": "invalid", "detail": "upscaler: run 'dlss', wanted 'fsr'"}]},
            "score": {"version": score::VERSION, "total": 812, "status": "complete", "provisional": false,
                      "playable_pct": 140.2, "mean_fps": 42.06, "parts": []},
            "shots": [
                {"id": "city", "title": "City centre intersection", "valid": false, "flags": [], "frame_time": {"mean_fps": 41.0}},
                {"id": "beach", "title": "Beach", "valid": false, "flags": [], "frame_time": {"mean_fps": 50.0}}]});
        let leg = legend_of(&rep);
        assert!(!leg.iter().any(|(k, _)| *k == INVALID), "{leg:?}");
        assert_eq!(leg.len(), 1, "{leg:?}");
        assert_eq!(leg[0].0, WARNING);
        assert!(leg[0].1.contains("whole run: preset mismatch (PRESET_MISMATCH): upscaler: run 'dlss', wanted 'fsr'"), "{}", leg[0].1);
        assert!(!leg[0].1.contains("City centre"), "the run's reason is not repeated per shot: {}", leg[0].1);
        let t = Strip::of(&rep).unwrap();
        assert_eq!(t.shots[0].warns, "", "the run's own reason is on the whole-run row only");
        assert_eq!(t.shots.iter().map(|s| s.fps).collect::<Vec<_>>(), vec![Some(41.0), Some(50.0)]);
        assert_eq!(best_shot_fps(&rep), Some((50.0, "Beach".to_string())));
        assert!(render(&rep, None, &[], "t").is_ok());
    }
    #[test]
    fn badges_are_half_transparent() {
        assert!(CHIP_ALPHA > 0.4 && CHIP_ALPHA < 0.7 && CHIP_ALPHA < 1.0);
    }

    #[test]
    fn bar_scale_never_saturates() {
        assert_eq!(bar_max_fps(17.9), 60.0);
        assert_eq!(bar_max_fps(60.0), 90.0);
        assert!(bar_max_fps(144.0) > 144.0);
    }
}
