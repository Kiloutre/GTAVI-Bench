// SPDX-License-Identifier: GPL-3.0-or-later
//! One more start after a crash before the world (1.0.24).
//!
//! HITMAN-V7 through Bench 1.0.23 crashed right after its window opened (an access violation), after
//! a start that stalled about 30 s while the port read its files from disk; the next start, fast,
//! passed. The cause is not proven (it followed run order, not the cache or the Bench version), so
//! no text here names one. Bench now does that second start itself: when
//! the port's process ends by a crash before the game world, in the first start of a run, Bench
//! starts it once more and the run carries on (same plan, same settings, the cache and port home as
//! the first start left them). Once per run, no timing or threshold: "one more try".
//!
//! Never a relaunch after the user's Stop or Cancel, the commit guard's stop, a process closed from
//! outside (a terminate exit code with no crash evidence), a clean exit, Bench's own close, the
//! watchdog, or a crash once the world was reached. A run that passes on its second start is a
//! normal measured run with the warning [`FLAG`] (owner's rule: Bench warns, it never invalidates).
//!
//! `[launch] relaunch_after_early_crash = false` in the tool's config.toml turns it off.

use serde_json::Value;

/// The warning's code (report flag, `warning` event).
pub const FLAG: &str = "PORT_CRASHED_RELAUNCHED";

/// The first start's files, inside the run folder (then inside data/ once the run is finished).
pub const ATTEMPT_DIR: &str = "attempt-1";

/// The tool config key, in `[launch]`.
pub const CONFIG_KEY: &str = "relaunch_after_early_crash";

/// `[launch] relaunch_after_early_crash` (default true; a value that is not a boolean keeps the default).
pub fn enabled(cfg: &Value) -> bool {
    cfg.pointer("/launch/relaunch_after_early_crash").and_then(Value::as_bool).unwrap_or(true)
}

/// How a start of the port ended, as far as the relaunch is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// The process ended by a crash of its own (an exception exit code, the log's exception line,
    /// or a crash dump written after the launch: [`crate::crash::detect_with_dump`]).
    Crashed,
    /// The user's Stop or Cancel.
    Cancelled,
    /// The commit guard ended the port's Job.
    GuardStopped,
    /// Ended from outside or by the user (a terminate exit code, no crash evidence).
    ClosedFromOutside,
    /// The port closed by itself with exit code 0.
    CleanExit,
    /// Bench closed the port (the end of the run, the watchdog, the fatal-error handler).
    BenchClosed,
    /// Any other exit with no crash evidence (exit code 1, 3, ... or none read).
    OtherExit,
}

/// How the port's process ended: the user's stop and the guard's stop come first (a crash exit code
/// they leave behind is theirs, not the port's), then the crash evidence, then the exit code.
pub fn classify(cancelled: bool, guard_stopped: bool, bench_closed: bool, crashed: bool, exit_code: Option<u32>) -> Ending {
    if cancelled {
        Ending::Cancelled
    } else if guard_stopped {
        Ending::GuardStopped
    } else if bench_closed {
        Ending::BenchClosed
    } else if crashed {
        Ending::Crashed
    } else {
        match exit_code {
            Some(c) if crate::crash::is_terminate_code(c) => Ending::ClosedFromOutside,
            Some(0) => Ending::CleanExit,
            _ => Ending::OtherExit,
        }
    }
}

/// What is known when a start of the port has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    pub ending: Ending,
    /// the world was reached in this start (the first world frame was seen)
    pub world_reached: bool,
    /// 1 for the run's first start
    pub attempt: u32,
    /// [`enabled`]
    pub enabled: bool,
    /// the whole-run watchdog ended the run (it has answered for it already)
    pub watchdog_fired: bool,
}

/// Start the port once more? Ok(()) when yes, else why not (for the run's events).
pub fn decide(f: &Facts) -> Result<(), &'static str> {
    if f.ending != Ending::Crashed {
        return Err(match f.ending {
            Ending::Cancelled => "the run was stopped",
            Ending::GuardStopped => "the commit guard ended the port",
            Ending::ClosedFromOutside => "the port was closed from outside, not a crash",
            Ending::CleanExit => "the port closed by itself (exit code 0), not a crash",
            Ending::BenchClosed => "Bench closed the port",
            _ => "the port ended with no sign of a crash",
        });
    }
    if f.world_reached {
        return Err("the crash came after the game world was reached");
    }
    if f.watchdog_fired {
        return Err("the watchdog had already ended the run");
    }
    if f.attempt >= 2 {
        return Err("the port was already started once more in this run");
    }
    if !f.enabled {
        return Err("[launch] relaunch_after_early_crash = false");
    }
    Ok(())
}

/// The first start's crash, in the words of the warning (facts only).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FirstCrash {
    /// "0xC0000005"
    pub exception: String,
    /// "victory-image-....dll+0x2215eca", when the port's log names it
    pub at: Option<String>,
    /// seconds from the game window's appearance to the crash (None: no window yet): to the fault
    /// line in the port's log when it has one (`fault_from_log`, 1.0.25), else to the process's end
    pub after_window_s: Option<f64>,
    /// `after_window_s` is the time of the fault line in the port's log (its first-chance
    /// exception), not of the process's end (1.0.25)
    pub fault_from_log: bool,
    /// the port's shader cache held no file when the first start began: a plain fact for the
    /// `relaunch` event only; no text draws a conclusion from it (the HITMAN-V7 crash followed run
    /// order, not the cache)
    pub cache_was_empty: bool,
    /// the first start's log, relative to the run folder as the user finds it at the end
    /// ("data\attempt-1\stdout.txt")
    pub log: String,
}

impl FirstCrash {
    fn what(&self) -> String {
        let place = self.at.as_ref().map(|a| format!(" at {a}")).unwrap_or_default();
        let when = match self.after_window_s {
            Some(s) if self.fault_from_log => format!("about {} s after its window opened by its log's own time", s.round().max(0.0) as i64),
            Some(s) => format!("{} s after its window opened", s.round().max(0.0) as i64),
            None => "before its window opened".to_string(),
        };
        format!("{when} (exception {}{place})", self.exception)
    }

    /// The warning's text (card, app, HTML, summary.md, CLI).
    pub fn warning(&self) -> String {
        // 1.0.25: "ended in a crash N s after its window opened": a time from the window to the crash
        // as recorded, never a claim about why it came then
        format!("The port ended in a crash {}, before the game world. Bench started it once more and this result is from the second start. \
                 The first start's log is in {} in the run folder.", self.what(), self.log)
    }

    /// Added to the run's failure when the second start crashed as well: the result names both.
    pub fn also_first(&self) -> String {
        format!("The first start had crashed too, {}, before the game world; Bench had started the port once more. \
                 The first start's log is in {} in the run folder.", self.what(), self.log)
    }
}

/// The line before Run (plan text and launcher).
pub fn plan_line(cfg: &Value) -> String {
    if enabled(cfg) {
        "after a crash: if the port crashes before the game world on its first start, Bench starts it once more and the run goes on \
         (once per run; the result then carries the warning PORT_CRASHED_RELAUNCHED; [launch] relaunch_after_early_crash = false turns it off)".into()
    } else {
        "after a crash: no second start ([launch] relaunch_after_early_crash = false): a crash before the game world ends the run".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn facts(ending: Ending) -> Facts {
        Facts { ending, world_reached: false, attempt: 1, enabled: true, watchdog_fired: false }
    }

    #[test]
    fn a_crash_before_the_world_on_the_first_start_gets_one_more_start() {
        assert_eq!(decide(&facts(Ending::Crashed)), Ok(()));
    }

    #[test]
    fn a_second_crash_ends_the_run() {
        let f = Facts { attempt: 2, ..facts(Ending::Crashed) };
        assert!(decide(&f).is_err());
    }

    #[test]
    fn stop_guard_outside_clean_exit_and_benchs_close_never_relaunch() {
        for e in [Ending::Cancelled, Ending::GuardStopped, Ending::ClosedFromOutside, Ending::CleanExit, Ending::BenchClosed, Ending::OtherExit] {
            assert!(decide(&facts(e)).is_err(), "{e:?}");
        }
    }

    #[test]
    fn a_crash_after_the_world_or_after_the_watchdog_or_turned_off_never_relaunches() {
        assert!(decide(&Facts { world_reached: true, ..facts(Ending::Crashed) }).is_err());
        assert!(decide(&Facts { watchdog_fired: true, ..facts(Ending::Crashed) }).is_err());
        assert_eq!(decide(&Facts { enabled: false, ..facts(Ending::Crashed) }), Err("[launch] relaunch_after_early_crash = false"));
    }

    #[test]
    fn the_users_stop_and_the_guard_win_over_a_crash_exit_code() {
        assert_eq!(classify(true, false, false, true, Some(0xC000_0005)), Ending::Cancelled);
        assert_eq!(classify(false, true, false, true, Some(0xC000_0005)), Ending::GuardStopped);
        assert_eq!(classify(false, false, true, true, Some(0xC000_0005)), Ending::BenchClosed);
        assert_eq!(classify(false, false, false, true, Some(0xC000_0005)), Ending::Crashed);
        assert_eq!(classify(false, false, false, false, Some(0xFFFF_FFFF)), Ending::ClosedFromOutside);
        assert_eq!(classify(false, false, false, false, Some(0)), Ending::CleanExit);
        assert_eq!(classify(false, false, false, false, Some(1)), Ending::OtherExit);
        assert_eq!(classify(false, false, false, false, None), Ending::OtherExit);
    }

    #[test]
    fn on_by_default_and_the_config_can_turn_it_off() {
        assert!(enabled(&json!({})));
        assert!(enabled(&json!({"launch": {"relaunch_after_early_crash": true}})));
        assert!(!enabled(&json!({"launch": {"relaunch_after_early_crash": false}})));
        assert!(enabled(&json!({"launch": {"relaunch_after_early_crash": "no"}})), "a wrong value keeps the default");
        assert!(plan_line(&json!({})).contains("starts it once more"));
        assert!(plan_line(&json!({"launch": {"relaunch_after_early_crash": false}})).contains("no second start"));
    }

    #[test]
    fn the_warning_says_what_happened_in_plain_words() {
        let c = FirstCrash { exception: "0xC0000005".into(), at: Some("victory-image-0123.dll+0x2215eca".into()), after_window_s: Some(0.4),
                             cache_was_empty: true, log: "data\\attempt-1\\stdout.txt".into(), fault_from_log: false };
        assert_eq!(c.warning(), "The port ended in a crash 0 s after its window opened (exception 0xC0000005 at victory-image-0123.dll+0x2215eca), before the game world. \
            Bench started it once more and this result is from the second start. The first start's log is in data\\attempt-1\\stdout.txt in the run folder.");
        assert!(!c.warning().contains("cache"), "no conclusion drawn from the cache");
        let d = FirstCrash { at: None, after_window_s: None, cache_was_empty: false, ..c.clone() };
        assert_eq!(d.warning(), "The port ended in a crash before its window opened (exception 0xC0000005), before the game world. \
            Bench started it once more and this result is from the second start. The first start's log is in data\\attempt-1\\stdout.txt in the run folder.");
        assert!(c.also_first().starts_with("The first start had crashed too, 0 s after its window opened (exception 0xC0000005 at "));
        // the fault's own time from the port's log (1.0.25)
        let l = FirstCrash { after_window_s: Some(1.2), fault_from_log: true, ..c.clone() };
        assert!(l.warning().starts_with("The port ended in a crash about 1 s after its window opened by its log's own time (exception 0xC0000005 at "), "{}", l.warning());
        for w in ["invalid", "Invalid", "not valid"] {
            assert!(!c.warning().contains(w));
        }
    }
}
