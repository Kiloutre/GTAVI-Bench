// SPDX-License-Identifier: GPL-3.0-or-later
//! Says when the game (the port or the title) crashed, instead of "the process exited": an exit
//! code that is an NTSTATUS error or exception (0x80000000 and up), an "unhandled exception" line
//! in the port's log (owner, 2026-12-04, run 20261204-141750-hitman-v7 ...: exception 0x80000003 at
//! victory-image-....dll+0x2219650), or a crash dump written after the launch.
//!
//! 1.0.16: a process ended from outside is no crash. `TerminateProcess(-1)` (PowerShell's
//! Stop-Process, a parent that ends its tree) leaves exit code 0xFFFFFFFF, Ctrl+C or a closed
//! console 0xC000013A, a debugger's terminate 0x40010004: with no exception line in the log and no
//! crash dump, those are said as what they are, the port's process ended from outside or by the
//! user (runs of 2026-12-05 11:37 and 11:46, called "crashed (exception 0xFFFFFFFF)" by 1.0.13).

use serde_json::{json, Value};

/// Exit codes left by a process ended from outside, never by a crash of its own:
/// 0xFFFFFFFF (TerminateProcess with -1: Stop-Process, a parent ending its tree), 0xC000013A
/// (STATUS_CONTROL_C_EXIT: Ctrl+C, its console closed) and 0x40010004 (DBG_TERMINATE_PROCESS).
pub const TERMINATE_CODES: &[u32] = &[0xFFFF_FFFF, 0xC000_013A, 0x4001_0004];

/// A crash found in a finished process.
#[derive(Debug, Clone, PartialEq)]
pub struct Crash {
    /// "0x80000003"
    pub exception: String,
    /// "victory-image-b99f876b74d4a77f.dll+0x2219650" (None: the log has no such line)
    pub at: Option<String>,
    pub exit_code: Option<u32>,
    /// the log line it was read from
    pub line: Option<String>,
    /// a crash dump written after the launch (its file name), when one was found
    pub dump: Option<String>,
}

/// The first "unhandled exception 0x... at module+0x..." line of a log, with its exception code and place.
pub fn find_in_log(text: &str) -> Option<(String, Option<String>, String)> {
    for l in text.lines() {
        let Some(i) = l.find("unhandled exception") else { continue };
        let rest = l[i + "unhandled exception".len()..].trim_start();
        let code: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if !code.to_ascii_lowercase().starts_with("0x") || code.len() < 3 {
            continue;
        }
        let at = rest[code.len()..].trim_start().strip_prefix("at ").map(|s| s.split_whitespace().next().unwrap_or("").trim_end_matches(['.', ',']).to_string()).filter(|s| !s.is_empty());
        return Some((code, at, l.trim().to_string()));
    }
    None
}

/// The fault as the port's log first shows it (1.0.25): its first "first-chance exception" line,
/// else its "unhandled exception" line, with the time of the last stamped line before it (the
/// fault lines carry no stamp of their own), as UTC epoch seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Fault {
    pub line: String,
    /// the stamp of the last line before it ("2026-12-06T06:07:11.878340Z ..."), epoch seconds
    pub after_t: Option<f64>,
    /// that stamp as written (HH:MM:SS UTC)
    pub after_stamp: Option<String>,
}

fn line_stamp(l: &str) -> Option<(f64, String)> {
    let s = l.split_whitespace().next()?;
    let t = chrono::NaiveDateTime::parse_from_str(s.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S%.f").ok()?;
    Some((t.and_utc().timestamp_micros() as f64 / 1e6, t.format("%H:%M:%S").to_string()))
}

/// [`Fault`] of a log, when it has a fault line.
pub fn first_fault(text: &str) -> Option<Fault> {
    let mut last: Option<(f64, String)> = None;
    let mut unhandled: Option<Fault> = None;
    for l in text.lines() {
        if let Some(st) = line_stamp(l) {
            last = Some(st);
            continue;
        }
        let f = || Fault { line: l.trim().to_string(), after_t: last.as_ref().map(|x| x.0), after_stamp: last.as_ref().map(|x| x.1.clone()) };
        if l.contains("first-chance exception") {
            return Some(f());
        }
        if unhandled.is_none() && l.contains("unhandled exception") {
            unhandled = Some(f());
        }
    }
    unhandled
}

/// The sentence on the fault's time: from the port's log when it has a fault line (the process
/// may end long after, its own crash handler running: HITMAN-V7 on 1.0.23 faulted about 1 s after
/// its window opened and ended 33 s after), against the process's exit.
pub fn fault_sentence(f: &Fault, window_t: Option<f64>, exit_after_window_s: Option<f64>) -> String {
    let when = match (f.after_t, window_t) {
        (Some(t), Some(w)) => format!(" about {} s after its window opened (right after its line stamped {} UTC)", ((t - w).max(0.0)).round() as i64, f.after_stamp.as_deref().unwrap_or("?")),
        (Some(_), None) => format!(" right after its line stamped {} UTC", f.after_stamp.as_deref().unwrap_or("?")),
        _ => String::new(),
    };
    let exit = exit_after_window_s.map(|s| format!("; the process ended {} s after its window opened (the game's own crash handling ran in between)", s.round() as i64)).unwrap_or_default();
    format!(" The port's log shows the fault{when}: \"{}\"{exit}.", f.line)
}

/// 1.0.26: a few well-known exception codes in plain words ("0x887A0005" -> "the graphics device was
/// removed (device lost)"); None for the others.
pub fn exception_words(code: &str) -> Option<&'static str> {
    let c = u32::from_str_radix(code.trim().trim_start_matches("0x").trim_start_matches("0X"), 16).ok()?;
    Some(match c {
        0x887A_0005 => "the graphics device was removed (device lost)",
        0x887A_0006 => "the graphics device hung",
        0x887A_0007 => "the graphics device was reset",
        0x887A_0020 => "the graphics driver hit an internal error",
        0xC000_0005 => "an access violation",
        0xC000_0409 => "a fail-fast stop (stack buffer check)",
        0xC000_00FD => "a stack overflow",
        0x8000_0003 => "a breakpoint",
        _ => return None,
    })
}

/// An exit code that ended the process from outside ([`TERMINATE_CODES`]).
pub fn is_terminate_code(code: u32) -> bool {
    TERMINATE_CODES.contains(&code)
}

/// An exit code that is an NTSTATUS error or exception (severity bits set), not a terminate code.
pub fn is_crash_code(code: u32) -> bool {
    code >= 0x8000_0000 && !is_terminate_code(code)
}

/// The crash, from the exit code and the log text (either may say so).
pub fn detect(exit_code: Option<u32>, log_text: &str) -> Option<Crash> {
    detect_with_dump(exit_code, log_text, None)
}

/// [`detect`], with a crash dump written after the launch (`dump`: its file name) as evidence too.
pub fn detect_with_dump(exit_code: Option<u32>, log_text: &str, dump: Option<&str>) -> Option<Crash> {
    let from_log = find_in_log(log_text);
    let code_crash = exit_code.filter(|c| is_crash_code(*c));
    if from_log.is_none() && code_crash.is_none() && dump.is_none() {
        return None;
    }
    let (exception, at, line) = match from_log {
        Some((c, a, l)) => (c, a, Some(l)),
        None => (format!("0x{:08X}", code_crash.or(exit_code).unwrap_or(0)), None, None),
    };
    Some(Crash { exception, at, exit_code, line, dump: dump.map(String::from) })
}

fn when(after_window_s: Option<f64>) -> String {
    after_window_s.map(|s| format!(", {} s after its window opened", s.round() as i64)).unwrap_or_default()
}

/// The sentence for a port process that ended with no crash evidence (no exception line, no crash
/// dump, no exception exit code): what ended, with its exit code and phase, in plain words.
pub fn ended_message(exit_code: Option<u32>, after_window_s: Option<f64>, stage: &str) -> String {
    let w = when(after_window_s);
    match exit_code {
        Some(c) if is_terminate_code(c) => format!(
            "The port's process ended while {stage} (exit code 0x{c:08X}{w}). It was closed from outside or by the user: \
             that exit code is a forced stop, and there is no sign of a crash (no exception in its log, no crash dump)."),
        Some(0) => format!("The port's process closed by itself while {stage} (exit code 0{w}), with no sign of a crash."),
        Some(1) => format!(
            "The port's process ended while {stage} (exit code 1{w}): the port's own error exit, or a forced stop \
             (taskkill and Task Manager leave 1). There is no sign of a crash (no exception in its log, no crash dump)."),
        Some(c) => format!("The port's process ended while {stage} (exit code {c} (0x{c:08X}){w}), with no sign of a crash \
                            (no exception in its log, no crash dump)."),
        None => format!("The port's process ended while {stage}{w} (its exit code could not be read), with no sign of a crash."),
    }
}

impl Crash {
    /// The sentence shown instead of "the process exited": `after_window_s` is the time from the
    /// game window's appearance to the exit, when the window had opened.
    pub fn message(&self, after_window_s: Option<f64>, stage: &str) -> String {
        let place = self.at.as_ref().map(|a| format!(" at {a}")).unwrap_or_default();
        let w = when(after_window_s);
        let dump = self.dump.as_ref().map(|d| format!(" Crash dump: {d}.")).unwrap_or_default();
        format!("The game crashed while {stage} (exception {}{place}{w}). This is a crash in the port or game, not in Bench.{dump}", self.exception)
    }

    pub fn record(&self, log_path: Option<&str>) -> Value {
        json!({"event": "crash", "exception": self.exception, "at": self.at, "exit_code": self.exit_code, "line": self.line, "log": log_path,
               "dump": self.dump})
    }
}

/// The event for a port process that ended with no crash evidence ([`ended_message`]).
pub fn ended_record(exit_code: Option<u32>, stage: &str) -> Value {
    json!({"event": "port-ended", "exit_code": exit_code, "exit_code_hex": exit_code.map(|c| format!("0x{c:08X}")), "stage": stage,
           "closed_from_outside": exit_code.is_some_and(is_terminate_code), "crash": false})
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "VIctory: unhandled exception 0x80000003 at victory-image-b99f876b74d4a77f.dll+0x2219650";

    #[test]
    fn the_log_line_names_the_exception_and_place() {
        let c = detect(Some(2147483651), &format!("a\n{LINE}\nb")).unwrap();
        assert_eq!(c.exception, "0x80000003");
        assert_eq!(c.at.as_deref(), Some("victory-image-b99f876b74d4a77f.dll+0x2219650"));
        let m = c.message(Some(9.0), "loading");
        assert_eq!(m, "The game crashed while loading (exception 0x80000003 at victory-image-b99f876b74d4a77f.dll+0x2219650, 9 s after its window opened). This is a crash in the port or game, not in Bench.");
    }

    #[test]
    fn an_ntstatus_exit_code_alone_is_a_crash() {
        let c = detect(Some(2147483651), "nothing here").unwrap();
        assert_eq!((c.exception.as_str(), c.at.is_none()), ("0x80000003", true));
        assert!(c.message(None, "loading").starts_with("The game crashed while loading (exception 0x80000003)."));
        assert!(detect(Some(0xC000_0005), "").is_some());
        assert!(detect(Some(0), "fine").is_none());
        assert!(detect(Some(1), "exit").is_none());
        assert!(detect(None, "fine").is_none());
        // a log line with a normal exit code is still a crash
        assert!(detect(Some(0), LINE).is_some());
    }

    /// Runs of 2026-12-05 11:37 and 11:46 (Bench 1.0.13): the port's process tree was stopped from
    /// outside, exit code 0xFFFFFFFF, no exception line, no dump: never "crashed".
    #[test]
    fn a_process_ended_from_outside_is_no_crash() {
        for code in [0xFFFF_FFFFu32, 0xC000_013A, 0x4001_0004] {
            assert!(detect(Some(code), "INFO victory_gpu::host: host D3D12 device ready\n").is_none(), "{code:#x}");
            assert!(!is_crash_code(code) && is_terminate_code(code));
        }
        let m = ended_message(Some(0xFFFF_FFFF), Some(391.4), "loading");
        assert_eq!(m, "The port's process ended while loading (exit code 0xFFFFFFFF, 391 s after its window opened). It was closed from outside or by the user: \
                       that exit code is a forced stop, and there is no sign of a crash (no exception in its log, no crash dump).");
        assert!(!m.contains("crashed"));
        assert!(ended_message(Some(1), None, "loading").contains("exit code 1"));
        assert!(ended_message(Some(0), None, "running").contains("closed by itself"));
        assert!(ended_message(Some(3), None, "loading").contains("exit code 3 (0x00000003)"));
        let r = ended_record(Some(0xFFFF_FFFF), "loading");
        assert_eq!((r["closed_from_outside"].as_bool(), r["exit_code_hex"].as_str()), (Some(true), Some("0xFFFFFFFF")));
        // a terminate code with crash evidence (its log's exception line, or a dump) is a crash
        assert!(detect(Some(0xFFFF_FFFF), LINE).is_some());
        let d = detect_with_dump(Some(0xFFFF_FFFF), "", Some("victory.exe.1234.dmp")).unwrap();
        assert!(d.message(None, "loading").ends_with("Crash dump: victory.exe.1234.dmp."), "{}", d.message(None, "loading"));
    }

    /// HITMAN-V7 on 1.0.23 (2026-12-06 07:06): the fault about 1 s after the window, the process
    /// ended 33 s after it; the fault lines carry no stamp, the line before them does.
    #[test]
    fn the_fault_time_comes_from_the_log_not_the_exit() {
        let log = "2026-12-06T06:07:11.632649Z  INFO victory_loader::windows: imports bound\n\
                   2026-12-06T06:07:11.878340Z  INFO victory_hle::modules::lifecycle: title window fitted\n\
                   VIctory: first-chance exception 0xc0000005 at victory-image-b99f876b74d4a77f.dll+0x2215c35 (write 0x0: nothing mapped there)\n\
                   VIctory: unhandled exception 0xc0000005 at victory-image-b99f876b74d4a77f.dll+0x2215c35 (write 0x0: nothing mapped there)\n\
                   2026-12-06T06:07:44.349739Z  INFO title: BacktraceBreakpad\n";
        let f = first_fault(log).unwrap();
        assert!(f.line.starts_with("VIctory: first-chance exception 0xc0000005"), "{f:?}");
        assert_eq!(f.after_stamp.as_deref(), Some("06:07:11"));
        let stamp = f.after_t.unwrap();
        let s = fault_sentence(&f, Some(stamp - 0.9), Some(33.0));
        assert!(s.contains("about 1 s after its window opened (right after its line stamped 06:07:11 UTC)") && s.contains("ended 33 s after its window opened"), "{s}");
        assert!(first_fault("2026-12-06T06:07:11.878340Z  INFO fine\n").is_none());
        // only an unhandled line: that one
        assert!(first_fault(LINE).unwrap().line.contains("unhandled exception"));
    }
}
