// SPDX-License-Identifier: GPL-3.0-or-later
//! Shot stills, independent of the video recorder (2026-12-04): a few full-resolution grabs of the
//! game window per measured segment ([`crate::video::grab_full_frame`], by the window's HWND, no
//! focus or desktop involved). Each still is reduced to a picture-check sample
//! ([`bench_core::imagecheck::measure`]: letterbox bars, sharpness, HUD) and saved as
//! `stills/<shot>-<n>.jpg`; the first of a shot (its middle) is also `stills/<shot>.jpg`, the
//! shot's still for the contact sheet, the stills mosaic and the score card.
//!
//! A game that stalls at the scheduled time sends no new frame (stillstall, 2026-12-04: a 9 s
//! stall over a shot's middle and end left it with no still). The worker then keeps asking until
//! the shot's end plus [`LATE_GRACE_S`] and takes the first fresh frame (`late`, with its delay);
//! without one it keeps the window's held picture, the last frame the game presented (`held`).
//! Each still records how it was obtained (`method`, `delay_s`, `attempts`).
//!
//! The runner only queues a grab and returns: one worker thread at below-normal priority grabs,
//! measures and encodes, so the run's own timing loop never waits on a capture or an encoder. One
//! copy is made (the client-area readback); the JPEG is at most [`MAX_JPEG_WIDTH`] wide.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bench_core::imagecheck::{self, Sample, Verdict};
use serde::Serialize;

use crate::video::{contact_sheet, grab_frame, write_jpeg, ComGuard, FullFrame, Grabbed, Source, WINDOW_GONE};

/// Widest saved still: larger grabs are box-averaged down by a whole factor.
pub const MAX_JPEG_WIDTH: u32 = 1920;
/// How long one grab may wait for a compositor frame.
pub const GRAB_TIMEOUT: Duration = Duration::from_secs(4);
/// A still taken this long after it was asked for is `late`.
pub const LATE_AFTER_S: f64 = 1.0;
/// How long after its shot's end a still may still be taken from the first fresh frame (a stall
/// that runs past the shot's end: the frame right after it is still the shot's picture).
pub const LATE_GRACE_S: f64 = 2.0;

/// One still as taken.
#[derive(Debug, Clone, Serialize)]
pub struct Still {
    pub shot: String,
    pub segment: String,
    /// 0 for the shot's still (the segment's middle), then 1, 2 ...
    pub n: usize,
    /// Harness time (epoch s) the grab was asked for and the time it returned.
    pub asked: f64,
    pub taken: Option<f64>,
    /// The grab alone (capture start to readback), and the whole job with the JPEG.
    pub grab_ms: f64,
    pub job_ms: f64,
    pub width: u32,
    pub height: u32,
    /// `stills/<shot>-<n>.jpg`, relative to the run folder.
    pub file: Option<String>,
    #[serde(skip)]
    pub sample: Option<Sample>,
    pub error: Option<String>,
    /// How the picture was obtained: `normal` (a fresh frame at the scheduled time), `late` (the
    /// first fresh frame after a stall), `held` (no fresh frame: the window's held picture, the
    /// last frame the game presented) or `video` (from the run's video.mp4); None: no picture.
    pub method: Option<String>,
    /// Seconds from the scheduled time to the picture (`taken - asked`).
    pub delay_s: Option<f64>,
    /// Grab attempts made.
    pub attempts: u32,
    /// Harness time (epoch s) of the shot's end; a picture taken after it is not judged by the
    /// picture check (the next segment's view may already show).
    pub shot_end: f64,
}

struct Job {
    shot: String,
    title: String,
    segment: String,
    n: usize,
    asked: f64,
    shot_end: f64,
}

/// The evidence screenshot's picture (owner, 2026-12-05): the full-size grab of one shot's still
/// (its middle), kept in memory until the run has ended; resized and saved then, never during the
/// measured pass.
pub struct EvidenceFrame {
    pub shot: String,
    pub frame: FullFrame,
    /// as [`Still::method`]
    pub method: String,
    pub taken: f64,
}

#[derive(Default)]
struct State {
    queued: usize,
    /// the shot whose first still is also kept at full size ([`Stills::keep_evidence`])
    evidence_shot: Option<String>,
    evidence: Option<EvidenceFrame>,
    done: Vec<Still>,
    /// The shot's still, downscaled BGR, for the contact sheet: (title, w, h, bgr).
    thumbs: Vec<(String, u32, u32, Vec<u8>)>,
}

/// The stills worker of one run.
pub struct Stills {
    tx: Option<Sender<Job>>,
    state: Arc<(Mutex<State>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
    dir: PathBuf,
}

fn epoch() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn safe_name(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' }).collect()
}

/// Box-average a BGRA picture down by a whole factor so it is at most `max_w` wide: BGR out.
pub fn shrink_bgr(bgra: &[u8], w: u32, h: u32, max_w: u32) -> (u32, u32, Vec<u8>) {
    let f = w.div_ceil(max_w.max(1)).max(1) as usize;
    let (w, h) = (w as usize, h as usize);
    let (ow, oh) = ((w / f).max(1), (h / f).max(1));
    let mut out = vec![0u8; ow * oh * 3];
    for oy in 0..oh {
        for ox in 0..ow {
            let mut acc = [0u32; 3];
            for y in oy * f..(oy * f + f).min(h) {
                for x in ox * f..(ox * f + f).min(w) {
                    let p = (y * w + x) * 4;
                    acc[0] += bgra[p] as u32;
                    acc[1] += bgra[p + 1] as u32;
                    acc[2] += bgra[p + 2] as u32;
                }
            }
            let n = (f * f) as u32;
            let o = (oy * ow + ox) * 3;
            out[o] = (acc[0] / n) as u8;
            out[o + 1] = (acc[1] / n) as u8;
            out[o + 2] = (acc[2] / n) as u8;
        }
    }
    (ow as u32, oh as u32, out)
}

fn below_normal() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Grab until a fresh frame comes or `until` (epoch s) passes: (picture, method, time taken) or the
/// last error, and the attempts made. A fresh frame within [`LATE_AFTER_S`] of `asked` is
/// `normal`, a later one `late`; without any, the window's first held picture is `held`.
fn grab_until<G>(grab: &G, asked: f64, until: f64) -> (std::result::Result<(FullFrame, &'static str, f64), String>, u32)
where
    G: Fn(Duration) -> std::result::Result<Grabbed, String>,
{
    let mut held: Option<(FullFrame, f64)> = None;
    let mut err: Option<String>;
    let mut attempts = 0;
    loop {
        attempts += 1;
        match grab(GRAB_TIMEOUT) {
            Ok(g) if g.fresh => {
                let t = epoch();
                return (Ok((g.frame, if t - asked <= LATE_AFTER_S { "normal" } else { "late" }, t)), attempts);
            }
            Ok(g) => {
                if held.is_none() {
                    held = Some((g.frame, epoch()));
                }
                err = Some(format!("no new frame from the game window within {} s (the game stalled)", GRAB_TIMEOUT.as_secs()));
            }
            Err(e) => {
                let gone = e.contains(WINDOW_GONE);
                err = Some(e);
                if gone {
                    break;
                }
                // an error that comes back at once: no busy loop
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        if epoch() >= until {
            break;
        }
    }
    match held {
        Some((f, t)) => (Ok((f, "held", t)), attempts),
        None => (Err(err.unwrap_or_else(|| "no picture".into())), attempts),
    }
}

impl Stills {
    /// Start the worker for the window `hwnd` of process `pid`; stills go to `run_dir/stills`. A
    /// game that closes its window and opens another is followed: when the window is gone, the
    /// process's game window is looked up again (`pid` 0: never).
    pub fn start(hwnd: isize, pid: u32, source: Source, run_dir: &Path) -> Stills {
        let cur = Mutex::new(hwnd);
        Stills::start_with(run_dir, move |timeout| {
            let mut h = cur.lock().unwrap_or_else(|e| e.into_inner());
            let r = grab_frame(*h, source, timeout).map_err(|e| e.to_string());
            match r {
                Err(e) if e.contains(WINDOW_GONE) && pid != 0 => match crate::winproc::game_window(pid, true).filter(|w| w.hwnd != *h) {
                    Some(w) => {
                        *h = w.hwnd;
                        grab_frame(*h, source, timeout).map_err(|e| e.to_string())
                    }
                    None => Err(e),
                },
                r => r,
            }
        })
    }

    /// The same with any picture source (tests).
    pub fn start_with<G>(run_dir: &Path, grab: G) -> Stills
    where
        G: Fn(Duration) -> std::result::Result<Grabbed, String> + Send + 'static,
    {
        let dir = run_dir.join("stills");
        let state: Arc<(Mutex<State>, Condvar)> = Arc::default();
        let (tx, rx) = channel::<Job>();
        let (st, d2) = (state.clone(), dir.clone());
        // the worker joins the caller's desktop (a private test desktop in tests), as the recorder does
        let desk = crate::desktop::current_thread_desktop();
        let thread = std::thread::Builder::new()
            .name("shot-stills".into())
            .spawn(move || {
                if let Some(d) = desk {
                    if crate::desktop::current_thread_desktop() != Some(d) {
                        let _ = crate::desktop::attach_thread(d);
                    }
                }
                below_normal();
                let _com = ComGuard::init();
                let _ = std::fs::create_dir_all(&d2);
                for job in rx {
                    let t0 = Instant::now();
                    let mut s = Still { shot: job.shot.clone(), segment: job.segment.clone(), n: job.n, asked: job.asked, taken: None,
                                        grab_ms: 0.0, job_ms: 0.0, width: 0, height: 0, file: None, sample: None, error: None,
                                        method: None, delay_s: None, attempts: 0, shot_end: job.shot_end };
                    let mut thumb = None;
                    let (got, attempts) = grab_until(&grab, job.asked, job.shot_end + LATE_GRACE_S);
                    s.attempts = attempts;
                    match got {
                        Ok((f, method, taken)) => {
                            s.grab_ms = t0.elapsed().as_secs_f64() * 1000.0;
                            s.taken = Some(taken);
                            s.delay_s = Some(((taken - job.asked) * 1000.0).round() / 1000.0);
                            s.method = Some(method.into());
                            s.width = f.width;
                            s.height = f.height;
                            let (w, h) = (f.width as usize, f.height as usize);
                            let luma = imagecheck::bgra_luma(&f.bgra, w, h);
                            // a picture from after the shot's end is kept, not judged
                            if taken <= job.shot_end {
                                s.sample = Some(imagecheck::measure(job.asked, &luma, w, h, w));
                            }
                            drop(luma);
                            let (tw, th, bgr) = shrink_bgr(&f.bgra, f.width, f.height, MAX_JPEG_WIDTH);
                            // the evidence screenshot's shot: its first still is kept at full size
                            let keep = job.n == 0 && {
                                let g = st.0.lock().unwrap_or_else(|e| e.into_inner());
                                g.evidence_shot.as_deref() == Some(job.shot.as_str()) && g.evidence.is_none()
                            };
                            if keep {
                                st.0.lock().unwrap_or_else(|e| e.into_inner()).evidence =
                                    Some(EvidenceFrame { shot: job.shot.clone(), frame: f, method: method.into(), taken });
                            } else {
                                drop(f);
                            }
                            let name = format!("{}-{}.jpg", safe_name(&job.shot), job.n);
                            match write_jpeg(&d2.join(&name), &bgr, tw, th, 3) {
                                Ok(()) => s.file = Some(format!("stills/{name}")),
                                Err(e) => s.error = Some(format!("JPEG: {e}")),
                            }
                            if job.n == 0 {
                                // `<shot>-0.jpg` is the shot's still (no `<shot>.jpg` copy: it was byte-identical)
                                thumb = Some((job.title.clone(), tw, th, bgr));
                            }
                        }
                        Err(e) => s.error = Some(e),
                    }
                    s.job_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    let (m, cv) = &*st;
                    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                    g.done.push(s);
                    if let Some(t) = thumb {
                        g.thumbs.push(t);
                    }
                    g.queued = g.queued.saturating_sub(1);
                    cv.notify_all();
                }
            })
            .ok();
        Stills { tx: thread.as_ref().map(|_| tx), state, thread, dir }
    }

    /// Queue still `n` of `shot` (never waits). `title` labels the contact sheet; `shot_end`
    /// (epoch s) bounds a late picture (plus [`LATE_GRACE_S`]).
    pub fn grab(&self, shot: &str, title: &str, segment: &str, n: usize, shot_end: f64) {
        if let Some(tx) = &self.tx {
            self.state.0.lock().unwrap_or_else(|e| e.into_inner()).queued += 1;
            if tx.send(Job { shot: shot.into(), title: title.into(), segment: segment.into(), n, asked: epoch(), shot_end }).is_err() {
                self.state.0.lock().unwrap_or_else(|e| e.into_inner()).queued -= 1;
            }
        }
    }

    /// Keep the first still of `shot` at full size too, for the evidence screenshot (None: none).
    pub fn keep_evidence(&self, shot: Option<&str>) {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner()).evidence_shot = shot.map(String::from);
    }

    /// The evidence screenshot's full-size picture, once the queued stills are done (waits at most
    /// `limit`); None when its shot gave no picture or none was asked for.
    pub fn take_evidence(&self, limit: Duration) -> Option<EvidenceFrame> {
        let (m, cv) = &*self.state;
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + limit;
        while g.queued > 0 {
            let now = Instant::now();
            if now >= until {
                break;
            }
            g = cv.wait_timeout(g, until - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
        }
        g.evidence.take()
    }

    /// Wait (at most `limit`) for the queued stills, then judge `segment`'s.
    pub fn verdict(&self, segment: &str, limit: Duration) -> Verdict {
        let (m, cv) = &*self.state;
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + limit;
        while g.queued > 0 {
            let now = Instant::now();
            if now >= until {
                break;
            }
            g = cv.wait_timeout(g, until - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
        }
        let mut mine: Vec<&Still> = g.done.iter().filter(|s| s.segment == segment && s.sample.is_some()).collect();
        mine.sort_by_key(|s| s.n);
        let samples: Vec<Sample> = mine.iter().filter_map(|s| s.sample).collect();
        imagecheck::judge_stills(&samples)
    }

    /// Stop the worker (waiting at most `limit` for queued stills), write `stills/contact.jpg`
    /// and return every still.
    pub fn finish(mut self, limit: Duration) -> (Vec<Still>, Option<String>) {
        drop(self.tx.take());
        if let Some(t) = self.thread.take() {
            let t0 = Instant::now();
            while !t.is_finished() && t0.elapsed() < limit {
                std::thread::sleep(Duration::from_millis(20));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
        let g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut contact = None;
        if let Some((_, w, h, _)) = g.thumbs.first() {
            let (w, h) = (*w, *h);
            let same: Vec<(String, Vec<u8>)> = g.thumbs.iter().filter(|t| t.1 == w && t.2 == h).map(|t| (t.0.clone(), t.3.clone())).collect();
            let _com = ComGuard::init();
            if contact_sheet(&self.dir.join("contact.jpg"), &same, w, h).is_ok() {
                contact = Some("stills/contact.jpg".to_string());
            }
        }
        (g.done.clone(), contact)
    }
}

/// The evidence screenshot's file, beside the run's HTML (kept when data/ goes): a JPEG since
/// 1.0.27 (owner, 2026-12-06). Runs made before it have [`EVIDENCE_FILE_PNG`], which still opens.
pub const EVIDENCE_FILE: &str = bench_core::runfolder::EVIDENCE_JPG;
/// The evidence screenshot's file in runs made before 1.0.27 (read, never converted or deleted).
pub const EVIDENCE_FILE_PNG: &str = bench_core::runfolder::EVIDENCE_PNG;

/// Save the evidence screenshot as `run_dir/<EVIDENCE_FILE>` (JPEG through WIC, the encoder of
/// the stills and the mosaic, at its default quality 0.9; never downscaled): the window capture
/// resized to the run's output resolution `target` with Lanczos-3 when it is smaller
/// ([`bench_core::resample::evidence_size`]), as is otherwise. Returns its record (the file, the
/// saved size, the capture's own size, "upscaled from WxH" when resized), or why it was not saved.
pub fn write_evidence(run_dir: &Path, ev: &EvidenceFrame, target: Option<(u32, u32)>, shot_title: Option<&str>) -> std::result::Result<serde_json::Value, String> {
    use bench_core::resample;
    let f = &ev.frame;
    let (w, h) = (f.width, f.height);
    if w == 0 || h == 0 || f.bgra.len() < (w * h * 4) as usize {
        return Err(format!("the picture is empty ({w}x{h})"));
    }
    let bgr: Vec<u8> = f.bgra.chunks_exact(4).flat_map(|c| [c[0], c[1], c[2]]).collect();
    let (dw, dh) = resample::evidence_size(w, h, target);
    let resized = (dw, dh) != (w, h);
    // Lanczos-3 works per channel: BGR in, BGR out (the JPEG writer takes 24 bpp BGR)
    let out = if resized { resample::lanczos3_resize(&bgr, w, h, 3, dw, dh) } else { bgr };
    let _com = ComGuard::init();
    write_jpeg(&run_dir.join(EVIDENCE_FILE), &out, dw, dh, 3).map_err(|e| format!("{EVIDENCE_FILE}: {e}"))?;
    Ok(serde_json::json!({
        "file": EVIDENCE_FILE, "shot": ev.shot, "shot_title": shot_title, "source": "window",
        "width": dw, "height": dh, "captured_width": w, "captured_height": h,
        "upscaled_from": resized.then(|| format!("{w}x{h}")), "filter": resized.then_some("Lanczos-3"),
        "target": target.map(|(a, b)| format!("{a}x{b}")), "method": ev.method, "taken": ev.taken,
        "note": if resized { "the game window's picture (Windows Graphics Capture), resized to the run's output resolution" } else { "the game window's picture (Windows Graphics Capture) at its own size" },
    }))
}

/// A shot's still from the run's video (the last resort, after the recorder has finished the
/// MP4): the frame at `video_s`, saved as `stills/<shot>-0.jpg`; (file relative to the run folder,
/// width, height). `want`: the recorder's output size.
pub fn still_from_video(run_dir: &Path, mp4: &Path, shot: &str, video_s: f64, want: Option<(u32, u32)>) -> std::result::Result<(String, u32, u32), String> {
    let (w, h, bgr) = crate::video::frame_from_mp4(mp4, video_s, want).map_err(|e| e.to_string())?;
    let dir = run_dir.join("stills");
    std::fs::create_dir_all(&dir).map_err(|e| format!("stills folder: {e}"))?;
    let name = format!("{}-0.jpg", safe_name(shot));
    let _com = ComGuard::init();
    write_jpeg(&dir.join(&name), &bgr, w, h, 3).map_err(|e| format!("JPEG: {e}"))?;
    Ok((format!("stills/{name}"), w, h))
}

impl Drop for Stills {
    fn drop(&mut self) {
        // never waits: the worker ends when its queue closes
        drop(self.tx.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, bars: u32) -> FullFrame {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let p = ((y * w + x) * 4) as usize;
                let v = if y < bars || y >= h - bars { 0 } else if (x / 8 + y / 8) % 2 == 0 { 60 } else { 200 };
                bgra[p..p + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        FullFrame { width: w, height: h, bgra }
    }

    #[test]
    fn the_evidence_shot_is_kept_full_size_and_upscaled_to_the_output() {
        let dir = std::env::temp_dir().join(format!("bench-win-evidence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = Stills::start_with(&dir, move |_| Ok(Grabbed { frame: frame(320, 176, 0), fresh: true }));
        st.keep_evidence(Some("house-yard-wide"));
        st.grab("kitchen", "Kitchen", "kitchen", 0, epoch() + 60.0);
        st.grab("house-yard-wide", "House", "house-yard-wide", 1, epoch() + 60.0);
        st.grab("house-yard-wide", "House", "house-yard-wide", 0, epoch() + 60.0);
        let ev = st.take_evidence(Duration::from_secs(20)).expect("the evidence shot's first still is kept");
        assert_eq!((ev.shot.as_str(), ev.frame.width, ev.frame.height), ("house-yard-wide", 320, 176));
        // 320x176 is 1.82: a little off 16:9, so resized to the output size exactly
        let rec = write_evidence(&dir, &ev, Some((640, 360)), Some("House")).unwrap();
        assert_eq!((rec["width"].as_u64(), rec["height"].as_u64()), (Some(640), Some(360)));
        assert_eq!(rec["upscaled_from"], "320x176");
        assert_eq!(rec["captured_width"], 320);
        // 1.0.27: a JPEG (owner: "evidence screenshots should be jpg from now on"), full size
        assert_eq!((EVIDENCE_FILE, rec["file"].as_str()), ("evidence-screenshot.jpg", Some("evidence-screenshot.jpg")));
        let jpg = std::fs::read(dir.join(EVIDENCE_FILE)).unwrap();
        assert_eq!(&jpg[..3], &[0xFF, 0xD8, 0xFF], "JPEG start of image");
        let img = crate::imageio::decode(&dir.join(EVIDENCE_FILE)).unwrap();
        assert_eq!((img.w, img.h), (640, 360));
        // the checkerboard survives the resize and the JPEG (light and dark squares)
        let px = |x: u32, y: u32| { let i = ((y * img.w + x) * 3) as usize; [img.px[i], img.px[i + 1], img.px[i + 2]] };
        let (a, b) = (px(8, 8), px(24, 8));
        assert!(a.iter().all(|&c| (c as i32 - 60).abs() < 30) && b.iter().all(|&c| (c as i32 - 200).abs() < 30), "{a:?} {b:?}");
        assert!(!dir.join(EVIDENCE_FILE_PNG).exists(), "no PNG is written any more");
        // as large as the output already: saved as is (the source's size), nothing said about upscaling
        let rec = write_evidence(&dir, &ev, Some((320, 176)), None).unwrap();
        assert!(rec["upscaled_from"].is_null());
        assert_eq!(rec["width"], 320);
        let img = crate::imageio::decode(&dir.join(EVIDENCE_FILE)).unwrap();
        assert_eq!((img.w, img.h), (320, 176), "the source's own size, rewritten over the earlier file");
        // colours keep their channels (the capture is BGRA; red stays red), upscaled or not
        let mut bgra = vec![0u8; 64 * 36 * 4];
        bgra.chunks_exact_mut(4).for_each(|c| c.copy_from_slice(&[30, 60, 220, 255]));
        let red = EvidenceFrame { shot: "s".into(), frame: FullFrame { width: 64, height: 36, bgra }, method: "test".into(), taken: 0.0 };
        for target in [Some((128, 72)), None] {
            write_evidence(&dir, &red, target, None).unwrap();
            let img = crate::imageio::decode(&dir.join(EVIDENCE_FILE)).unwrap();
            let i = ((img.h / 2 * img.w + img.w / 2) * 3) as usize;
            let [r, g, b] = [img.px[i] as i32, img.px[i + 1] as i32, img.px[i + 2] as i32];
            assert!((r - 220).abs() < 16 && (g - 60).abs() < 16 && (b - 30).abs() < 16, "{target:?}: rgb {r} {g} {b}");
        }
        // no evidence shot asked for: nothing kept
        let st2 = Stills::start_with(&dir, move |_| Ok(Grabbed { frame: frame(64, 36, 0), fresh: true }));
        st2.grab("house-yard-wide", "House", "house-yard-wide", 0, epoch() + 60.0);
        assert!(st2.take_evidence(Duration::from_secs(20)).is_none());
        drop(st.finish(Duration::from_secs(20)));
        drop(st2.finish(Duration::from_secs(20)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stills_are_judged_saved_and_sheeted() {
        let dir = std::env::temp_dir().join(format!("bench-win-stills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let calls = Arc::new(Mutex::new(0usize));
        let c2 = calls.clone();
        let st = Stills::start_with(&dir, move |_| {
            let mut c = c2.lock().unwrap();
            *c += 1;
            // the fourth grab: the idle camera's bars (5.6% of 720)
            Ok(Grabbed { frame: frame(1280, 720, if *c == 4 { 40 } else { 0 }), fresh: true })
        });
        st.grab("a-shot", "A shot", "a-shot", 0, epoch() + 60.0);
        st.grab("a-shot", "A shot", "a-shot", 1, epoch() + 60.0);
        let v = st.verdict("a-shot", Duration::from_secs(20));
        assert_eq!(v.samples, 2);
        assert!(!v.idle_camera() && !v.softened(), "{v:?}");
        st.grab("b-shot", "B shot", "b-shot", 0, epoch() + 60.0);
        st.grab("b-shot", "B shot", "b-shot", 1, epoch() + 60.0);
        let v = st.verdict("b-shot", Duration::from_secs(20));
        assert!(v.idle_camera(), "{v:?}");
        let (all, contact) = st.finish(Duration::from_secs(20));
        assert_eq!(all.len(), 4);
        assert!(all.iter().all(|s| s.error.is_none() && s.file.is_some() && s.method.as_deref() == Some("normal")), "{all:?}");
        for f in ["stills/a-shot-0.jpg", "stills/a-shot-1.jpg", "stills/b-shot-0.jpg", "stills/contact.jpg"] {
            assert!(dir.join(f).is_file(), "{f}");
        }
        assert!(!dir.join("stills/a-shot.jpg").exists(), "no copy of the first still");
        assert_eq!(contact.as_deref(), Some("stills/contact.jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A game stalled at the scheduled time: the window only gives its held picture for a while.
    fn stalled(held_calls: usize, wait: Duration) -> impl Fn(Duration) -> std::result::Result<Grabbed, String> {
        let calls = Arc::new(Mutex::new(0usize));
        move |_| {
            let mut c = calls.lock().unwrap();
            *c += 1;
            std::thread::sleep(wait);
            Ok(Grabbed { frame: frame(64, 36, 0), fresh: *c > held_calls })
        }
    }

    #[test]
    fn a_stalled_shot_gets_the_first_fresh_frame_late() {
        let asked = epoch();
        let (got, attempts) = grab_until(&stalled(3, Duration::from_millis(400)), asked, asked + 30.0);
        let (_, method, taken) = got.unwrap();
        assert_eq!((method, attempts), ("late", 4));
        assert!(taken - asked >= 1.2);
    }

    #[test]
    fn a_stall_past_the_shot_keeps_the_held_picture() {
        let asked = epoch();
        let (got, attempts) = grab_until(&stalled(usize::MAX, Duration::from_millis(100)), asked, asked + 0.5);
        assert_eq!(got.unwrap().1, "held");
        assert!(attempts >= 2);
    }

    #[test]
    fn a_gone_window_is_not_retried_and_says_why() {
        let asked = epoch();
        let (got, attempts) = grab_until(&|_: Duration| -> std::result::Result<Grabbed, String> { Err(WINDOW_GONE.to_string()) }, asked, asked + 30.0);
        assert_eq!((got.err().as_deref(), attempts), (Some(WINDOW_GONE), 1));
    }

    #[test]
    fn a_still_after_the_shot_end_is_saved_but_not_judged() {
        let dir = std::env::temp_dir().join(format!("bench-win-stills-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = Stills::start_with(&dir, stalled(usize::MAX, Duration::from_millis(300)));
        // the shot ended already: the late frame is its picture, not a picture check sample
        st.grab("s", "S", "s", 0, epoch() - 1.0);
        assert_eq!(st.verdict("s", Duration::from_secs(20)).samples, 0);
        let (all, _) = st.finish(Duration::from_secs(20));
        assert_eq!(all[0].method.as_deref(), Some("held"), "{all:?}");
        assert!(all[0].file.is_some() && all[0].sample.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shrink_keeps_small_pictures_and_halves_4k() {
        let f = frame(64, 36, 0);
        assert_eq!(shrink_bgr(&f.bgra, 64, 36, 1920).0, 64);
        let (w, h, px) = shrink_bgr(&vec![255u8; 3840 * 2160 * 4], 3840, 2160, 1920);
        assert_eq!((w, h, px.len()), (1920, 1080, 1920 * 1080 * 3));
    }
}
