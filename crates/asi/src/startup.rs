// SPDX-License-Identifier: GPL-3.0-or-later
//! The title's start-up scripts (harness mode).
//!
//! After a fresh start, build 1.0.2.1 runs its story introduction: the
//! script `story000` and a companion script beside it. Left running, the
//! introduction takes the player over about two minutes after the world
//! appears. In a live series it moved the player back near its start, out
//! of reach of the player flight, in the middle of a run: that run and the
//! two after it were invalid (`docs/AUDIT.md` #93). The Legend reference
//! therefore allows player flights only with its start-up skip, which ends
//! exactly these two scripts once the loading screen has faded in.
//!
//! BenchFlight does the same, but only in harness mode with exit (a session
//! that ends with its series, so nobody plays on without the introduction).
//! Once the player exists and the screen is no longer faded out, every
//! running thread of the two scripts is ended through the title's own kill
//! entry (vtable slot `0x50`, the call the title's own "end every script"
//! loop makes for each thread). The script cameras are switched off right
//! after a kill and again [`CAMS_AGAIN_TICKS`] ticks later. After
//! [`CLEAN_TICKS`] ticks in a row without a start-up script, the world counts
//! as clean and the harness goes on. Interactive sessions are never touched:
//! a player flight that starts while the introduction runs gets a note in
//! its run document instead.
//!
//! The logic is behind [`ScriptThreads`] (implemented by `game::Title`, every
//! address proven in `title::startup`), so it is tested offline.

use crate::title::startup::{INTRO_COMPANION, STATE_ENDED, STORY000};

/// Ticks in a row without a start-up script before the world counts as
/// clean (as in the Legend reference).
pub const CLEAN_TICKS: u32 = 25;
/// Ticks after a kill before the script cameras are switched off a second
/// time (as in the Legend reference).
pub const CAMS_AGAIN_TICKS: u32 = 4;
/// Kill calls before BenchFlight gives up: a title that keeps restarting a
/// start-up script is not fought forever.
pub const MAX_KILLS: u32 = 16;

/// The start-up scripts by name hash, with the name the log uses.
pub const BOOT_SCRIPTS: [(u32, &str); 2] = [(STORY000, "story000"), (INTRO_COMPANION, "script 0x72E73A29")];

/// The title's script name hash: Jenkins one-at-a-time over the lower-case
/// name (`joaat`).
pub fn joaat(name: &str) -> u32 {
    let mut h: u32 = 0;
    for b in name.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// One script thread as read from the title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptThread {
    pub addr: usize,
    pub id: u32,
    pub state: u8,
    pub name_hash: u32,
}

/// Result of scanning the title's script thread list (`scrThread` array).
///
/// Distinguishes a complete scan (every slot read cleanly) from a partial scan
/// (one or more slots failed to read) and an unavailable list, so read errors
/// can never be mistaken for "no start-up script is running".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadScan {
    /// Every slot in `0..count` was read cleanly.
    Complete(Vec<ScriptThread>),
    /// The list header was readable, but at least one slot read failed.
    Partial(Vec<ScriptThread>),
    /// The script thread list header could not be read.
    Unavailable,
}

/// Title access for the start-up scripts (implemented by `game::Title`;
/// called on the script thread only).
pub trait ScriptThreads {
    /// The local player exists.
    fn player_present(&self) -> bool;
    /// The screen is faded out (loading screen or a fade): no script is
    /// ended then (the reference: the loading screen would stall).
    fn screen_faded_out(&self) -> bool;
    /// The title's script threads, preserving completeness vs. read failures.
    fn threads(&self) -> ThreadScan;
    /// Ends `t` through the title's kill entry; the state read right after
    /// the call (`None`: not called, the thread or its kill entry did not
    /// check out).
    fn kill(&self, t: &ScriptThread) -> Option<u8>;
    /// Switches the script cameras off, without easing.
    fn stop_script_cams(&self);
}

/// The log name of a start-up script.
pub fn boot_script(name_hash: u32) -> Option<&'static str> {
    BOOT_SCRIPTS.iter().find(|(h, _)| *h == name_hash).map(|(_, n)| *n)
}

/// A thread of a start-up script that has an id and has not ended.
pub fn is_running_boot_thread(t: &ScriptThread) -> bool {
    t.id != 0 && t.state < STATE_ENDED && boot_script(t.name_hash).is_some()
}

/// The start-up scripts running now, each once, in [`BOOT_SCRIPTS`] order.
///
/// Returns `Some(vec![])` ONLY when the entire thread list was read completely
/// (`ThreadScan::Complete`) and no boot script was running. On a partial scan,
/// any detected boot scripts are still reported (`Some(non_empty)`), while an
/// empty partial result returns `None` (unknown) because unreadable slots could
/// hide a boot script.
pub fn running_boot_scripts(w: &impl ScriptThreads) -> Option<Vec<&'static str>> {
    let (complete, list) = match w.threads() {
        ThreadScan::Complete(list) => (true, list),
        ThreadScan::Partial(list) => (false, list),
        ThreadScan::Unavailable => return None,
    };
    let running: Vec<ScriptThread> = list.into_iter().filter(is_running_boot_thread).collect();
    let names: Vec<&'static str> = BOOT_SCRIPTS
        .iter()
        .filter(|(h, _)| running.iter().any(|t| t.name_hash == *h))
        .map(|(_, n)| *n)
        .collect();
    if !complete && names.is_empty() {
        None
    } else {
        Some(names)
    }
}

/// What one tick did (the script side logs it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The screen faded in: start-up scripts are ended from now on.
    Visible,
    /// One kill call. `after` is the state read right after it (`None`:
    /// not called, see [`ScriptThreads::kill`]).
    Kill {
        script: &'static str,
        id: u32,
        before: u8,
        after: Option<u8>,
    },
    /// [`CLEAN_TICKS`] ticks without a start-up script: done.
    Clean { ended: Vec<&'static str> },
    /// [`MAX_KILLS`] kill calls and a start-up script still runs: done,
    /// without a clean world.
    GaveUp { running: Vec<&'static str> },
}

/// How the start-up skip ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// No start-up script ran for [`CLEAN_TICKS`] ticks in a row.
    pub clean: bool,
    /// Scripts a kill call ended (each once, in the order they ended).
    pub ended: Vec<&'static str>,
    /// Scripts still running when BenchFlight gave up.
    pub running: Vec<&'static str>,
}

impl Outcome {
    /// One line for the run documents of the series.
    pub fn note(&self) -> String {
        let list = |v: &[&str]| v.join(", ");
        if !self.clean {
            format!(
                "start-up: the title's start-up scripts could not be ended ({} still running after {MAX_KILLS} kill calls); its story introduction can take the player over",
                list(&self.running)
            )
        } else if self.ended.is_empty() {
            "start-up: no start-up script of the title was running".to_owned()
        } else {
            format!(
                "start-up: the title's story introduction was ended before the first run ({})",
                list(&self.ended)
            )
        }
    }
}

/// The harness start-up skip (one per session, on the script thread).
#[derive(Clone, Debug, Default)]
pub struct StartupSkip {
    visible: bool,
    kills: u32,
    cams_again: u32,
    clean: u32,
    ended: Vec<&'static str>,
    outcome: Option<Outcome>,
}

impl StartupSkip {
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    /// One script tick.
    pub fn tick(&mut self, w: &impl ScriptThreads) -> Vec<Event> {
        let mut events = Vec::new();
        if self.outcome.is_some() || !w.player_present() {
            return events;
        }
        if !self.visible {
            if w.screen_faded_out() {
                return events;
            }
            self.visible = true;
            events.push(Event::Visible);
        }
        let (complete, list) = match w.threads() {
            ThreadScan::Complete(list) => (true, list),
            ThreadScan::Partial(list) => (false, list),
            ThreadScan::Unavailable => {
                // Unreadable thread list never counts as a clean tick.
                self.clean = 0;
                return events;
            }
        };
        let running: Vec<ScriptThread> = list.into_iter().filter(is_running_boot_thread).collect();
        if running.is_empty() {
            if !complete {
                // Missing slots could still hold a running boot script.
                self.clean = 0;
                return events;
            }
            if self.cams_again > 0 {
                self.cams_again -= 1;
                if self.cams_again == 0 {
                    w.stop_script_cams();
                }
                return events;
            }
            self.clean += 1;
            if self.clean >= CLEAN_TICKS {
                self.outcome = Some(Outcome {
                    clean: true,
                    ended: self.ended.clone(),
                    running: Vec::new(),
                });
                events.push(Event::Clean {
                    ended: self.ended.clone(),
                });
            }
            return events;
        }
        if self.kills >= MAX_KILLS {
            let names: Vec<&'static str> = BOOT_SCRIPTS
                .iter()
                .filter(|(h, _)| running.iter().any(|t| t.name_hash == *h))
                .map(|(_, n)| *n)
                .collect();
            self.outcome = Some(Outcome {
                clean: false,
                ended: self.ended.clone(),
                running: names.clone(),
            });
            events.push(Event::GaveUp { running: names });
            return events;
        }
        for t in running.iter().take((MAX_KILLS - self.kills) as usize) {
            let script = boot_script(t.name_hash).unwrap_or("?");
            let after = w.kill(t);
            self.kills += 1;
            if after.is_some_and(|s| s >= STATE_ENDED) && !self.ended.contains(&script) {
                self.ended.push(script);
            }
            events.push(Event::Kill {
                script,
                id: t.id,
                before: t.state,
                after,
            });
        }
        // As the reference: cameras a script left on go off now and again
        // a few ticks later; the clean count starts over.
        w.stop_script_cams();
        self.cams_again = CAMS_AGAIN_TICKS;
        self.clean = 0;
        events
    }
}

/// The log line of an event, and whether it is a warning.
pub fn describe(e: &Event) -> (bool, String) {
    match e {
        Event::Visible => (
            false,
            "start-up: the world is visible; ending the title's start-up scripts (story introduction)".to_owned(),
        ),
        Event::Kill {
            script,
            id,
            before,
            after: Some(a),
        } if *a >= STATE_ENDED => (false, format!("start-up: ended {script} (thread {id}, state {before} -> {a})")),
        Event::Kill {
            script,
            id,
            before,
            after: Some(a),
        } => (
            true,
            format!("start-up: {script} (thread {id}) did not end: state {before} -> {a}"),
        ),
        Event::Kill {
            script, id, after: None, ..
        } => (
            true,
            format!("start-up: {script} (thread {id}) not ended: the thread or its kill entry did not check out"),
        ),
        Event::Clean { ended } if ended.is_empty() => (
            false,
            format!("start-up: no start-up script ran for {CLEAN_TICKS} script ticks; nothing was ended"),
        ),
        Event::Clean { ended } => (
            false,
            format!(
                "start-up: no start-up script ran for {CLEAN_TICKS} script ticks; ended: {}",
                ended.join(", ")
            ),
        ),
        Event::GaveUp { running } => (
            true,
            format!(
                "start-up: {} still running after {MAX_KILLS} kill calls: given up; the story introduction can take the player over during a player flight",
                running.join(", ")
            ),
        ),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A title with a script list; `kill` ends a thread (state 5) unless
    /// `refuse` is set.
    pub(crate) struct FakeScripts {
        pub player: Cell<bool>,
        pub faded: Cell<bool>,
        pub threads: RefCell<Vec<ScriptThread>>,
        /// The list cannot be read (start-up sites off).
        pub unreadable: Cell<bool>,
        /// One or more thread slots failed to read (partial list).
        pub partial: Cell<bool>,
        pub refuse: Cell<bool>,
        pub kills: RefCell<Vec<u32>>,
        pub cams_off: Cell<u32>,
    }

    impl FakeScripts {
        pub(crate) fn new(threads: Vec<ScriptThread>) -> Self {
            Self {
                player: Cell::new(true),
                faded: Cell::new(false),
                threads: RefCell::new(threads),
                unreadable: Cell::new(false),
                partial: Cell::new(false),
                refuse: Cell::new(false),
                kills: RefCell::new(Vec::new()),
                cams_off: Cell::new(0),
            }
        }

        /// The fresh-start picture of the reference's logs: `story000` as
        /// thread 6, its companion as thread 25, both in state 2, beside an
        /// unrelated script and a free slot.
        pub(crate) fn fresh_start() -> Self {
            Self::new(vec![
                thread(0x1000, 1, 2, joaat("main")),
                thread(0x2000, 6, 2, STORY000),
                thread(0x3000, 0, 0, 0),
                thread(0x4000, 25, 2, INTRO_COMPANION),
            ])
        }
    }

    pub(crate) fn thread(addr: usize, id: u32, state: u8, name_hash: u32) -> ScriptThread {
        ScriptThread {
            addr,
            id,
            state,
            name_hash,
        }
    }

    impl ScriptThreads for FakeScripts {
        fn player_present(&self) -> bool {
            self.player.get()
        }
        fn screen_faded_out(&self) -> bool {
            self.faded.get()
        }
        fn threads(&self) -> ThreadScan {
            if self.unreadable.get() {
                ThreadScan::Unavailable
            } else if self.partial.get() {
                ThreadScan::Partial(self.threads.borrow().clone())
            } else {
                ThreadScan::Complete(self.threads.borrow().clone())
            }
        }
        fn kill(&self, t: &ScriptThread) -> Option<u8> {
            self.kills.borrow_mut().push(t.id);
            let mut all = self.threads.borrow_mut();
            let x = all.iter_mut().find(|x| x.addr == t.addr)?;
            if !self.refuse.get() {
                x.state = STATE_ENDED;
            }
            Some(x.state)
        }
        fn stop_script_cams(&self) {
            self.cams_off.set(self.cams_off.get() + 1);
        }
    }

    fn run_until_done(s: &mut StartupSkip, w: &FakeScripts, max: u32) -> (u32, Vec<Event>) {
        let mut all = Vec::new();
        for n in 1..=max {
            all.extend(s.tick(w));
            if s.outcome().is_some() {
                return (n, all);
            }
        }
        panic!("not done after {max} ticks: {all:?}");
    }

    #[test]
    fn the_name_hash_is_the_titles_joaat() {
        assert_eq!(joaat("story000"), STORY000);
        assert_eq!(joaat("Story000"), STORY000, "case-insensitive");
        assert_eq!(joaat(""), 0);
        assert_ne!(joaat("story001"), STORY000);
    }

    #[test]
    fn a_fresh_start_ends_both_scripts_once_the_screen_is_visible() {
        let w = FakeScripts::fresh_start();
        let mut s = StartupSkip::default();
        // No player yet, then a faded-out screen: nothing is touched.
        w.player.set(false);
        assert!(s.tick(&w).is_empty());
        w.player.set(true);
        w.faded.set(true);
        for _ in 0..100 {
            assert!(s.tick(&w).is_empty());
        }
        assert!(w.kills.borrow().is_empty() && w.cams_off.get() == 0);
        assert!(s.outcome().is_none());
        // Faded in: both start-up threads end on this tick, nothing else.
        w.faded.set(false);
        let ev = s.tick(&w);
        assert_eq!(ev[0], Event::Visible);
        assert_eq!(*w.kills.borrow(), vec![6, 25]);
        assert_eq!(
            ev[1..],
            [
                Event::Kill {
                    script: "story000",
                    id: 6,
                    before: 2,
                    after: Some(5)
                },
                Event::Kill {
                    script: "script 0x72E73A29",
                    id: 25,
                    before: 2,
                    after: Some(5)
                },
            ]
        );
        assert_eq!(w.cams_off.get(), 1, "script cameras off right after the kill");
        // Cameras again after four ticks, then 25 clean ticks.
        let (n, ev) = run_until_done(&mut s, &w, 100);
        assert_eq!(n, CAMS_AGAIN_TICKS + CLEAN_TICKS);
        assert_eq!(w.cams_off.get(), 2);
        assert_eq!(ev, [Event::Clean { ended: vec!["story000", "script 0x72E73A29"] }]);
        let o = s.outcome().unwrap();
        assert!(o.clean && o.running.is_empty());
        assert_eq!(
            o.note(),
            "start-up: the title's story introduction was ended before the first run (story000, script 0x72E73A29)"
        );
        // Done is done: no more calls into the title.
        assert!(s.tick(&w).is_empty());
        assert_eq!(w.kills.borrow().len(), 2);
        let main = w.threads.borrow()[0];
        assert_eq!(main.state, 2, "an unrelated script is never touched");
    }

    #[test]
    fn a_world_without_start_up_scripts_is_clean_after_the_clean_ticks() {
        let w = FakeScripts::new(vec![thread(0x1000, 1, 2, joaat("main")), thread(0x2000, 7, 5, STORY000)]);
        let mut s = StartupSkip::default();
        let (n, ev) = run_until_done(&mut s, &w, 100);
        assert_eq!(n, CLEAN_TICKS);
        assert_eq!(ev, [Event::Visible, Event::Clean { ended: vec![] }]);
        assert!(w.kills.borrow().is_empty(), "an ended story000 thread is left to the scheduler");
        assert_eq!(w.cams_off.get(), 0);
        assert_eq!(s.outcome().unwrap().note(), "start-up: no start-up script of the title was running");
    }

    #[test]
    fn a_restarted_script_is_ended_again_and_the_clean_count_starts_over() {
        let w = FakeScripts::fresh_start();
        let mut s = StartupSkip::default();
        s.tick(&w);
        for _ in 0..10 {
            assert!(s.tick(&w).is_empty());
        }
        // The title starts story000 again in another slot.
        w.threads.borrow_mut().push(thread(0x5000, 31, 1, STORY000));
        let ev = s.tick(&w);
        assert_eq!(
            ev,
            [Event::Kill {
                script: "story000",
                id: 31,
                before: 1,
                after: Some(5)
            }]
        );
        let (n, _) = run_until_done(&mut s, &w, 100);
        assert_eq!(n, CAMS_AGAIN_TICKS + CLEAN_TICKS, "counted from the last kill");
        assert_eq!(s.outcome().unwrap().ended, ["story000", "script 0x72E73A29"]);
    }

    #[test]
    fn a_title_that_refuses_the_kill_is_given_up_after_the_kill_limit() {
        let w = FakeScripts::fresh_start();
        // Three refusing threads: 16 kill calls are not a multiple of 3.
        w.threads.borrow_mut().push(thread(0x5000, 26, 2, STORY000));
        w.refuse.set(true);
        let mut s = StartupSkip::default();
        let (_, ev) = run_until_done(&mut s, &w, 200);
        assert_eq!(w.kills.borrow().len(), MAX_KILLS as usize, "never more kill calls than the limit");
        assert!(ev.iter().any(|e| matches!(e, Event::Kill { after: Some(2), .. })));
        assert_eq!(
            ev.last(),
            Some(&Event::GaveUp {
                running: vec!["story000", "script 0x72E73A29"]
            })
        );
        let o = s.outcome().unwrap();
        assert!(!o.clean && o.ended.is_empty());
        assert!(o.note().contains("could not be ended (story000, script 0x72E73A29 still running after 16 kill calls)"));
        let (warn, line) = describe(ev.last().unwrap());
        assert!(warn && line.contains("given up"));
    }

    #[test]
    fn running_scripts_are_listed_once_each_and_ended_ones_are_not() {
        let w = FakeScripts::fresh_start();
        w.threads.borrow_mut().push(thread(0x6000, 40, 3, STORY000));
        assert_eq!(running_boot_scripts(&w).unwrap(), ["story000", "script 0x72E73A29"]);
        for t in w.threads.borrow_mut().iter_mut() {
            t.state = 6;
        }
        assert_eq!(running_boot_scripts(&w), Some(Vec::new()));
        w.unreadable.set(true);
        assert_eq!(running_boot_scripts(&w), None, "an unreadable list is not an empty one");
        assert!(!is_running_boot_thread(&thread(0x1, 0, 2, STORY000)), "a free slot");
        assert!(!is_running_boot_thread(&thread(0x1, 3, 2, joaat("main"))));
    }

    #[test]
    fn every_event_has_a_log_line_with_its_level() {
        let lines: Vec<(bool, String)> = [
            Event::Visible,
            Event::Kill {
                script: "story000",
                id: 6,
                before: 2,
                after: Some(5),
            },
            Event::Kill {
                script: "story000",
                id: 6,
                before: 2,
                after: Some(2),
            },
            Event::Kill {
                script: "story000",
                id: 6,
                before: 2,
                after: None,
            },
            Event::Clean { ended: vec![] },
            Event::Clean {
                ended: vec!["story000"],
            },
        ]
        .iter()
        .map(describe)
        .collect();
        let warns: Vec<bool> = lines.iter().map(|l| l.0).collect();
        assert_eq!(warns, [false, false, true, true, false, false]);
        assert_eq!(lines[1].1, "start-up: ended story000 (thread 6, state 2 -> 5)");
        assert!(lines.iter().all(|l| l.1.starts_with("start-up: ")));
    }

    #[test]
    fn partial_and_unavailable_thread_scans_never_count_as_clean_or_not_running() {
        // Empty partial list -> unknown (None), never NotRunning (Some([])).
        let w = FakeScripts::new(vec![thread(0x1000, 1, 2, joaat("main"))]);
        w.partial.set(true);
        assert_eq!(running_boot_scripts(&w), None);

        // Partial list that DOES contain story000 still reports it.
        let w_intro = FakeScripts::fresh_start();
        w_intro.partial.set(true);
        assert_eq!(
            running_boot_scripts(&w_intro),
            Some(vec!["story000", "script 0x72E73A29"])
        );

        // StartupSkip must not reach `clean = true` while scans are Partial or Unavailable.
        let mut s = StartupSkip::default();
        for _ in 0..(CLEAN_TICKS + 10) {
            s.tick(&w);
        }
        assert!(s.outcome().is_none(), "partial scan must not declare clean");

        w.partial.set(false);
        w.unreadable.set(true);
        for _ in 0..(CLEAN_TICKS + 10) {
            s.tick(&w);
        }
        assert!(s.outcome().is_none(), "unavailable scan must not declare clean");

        // Once scans become Complete, it finishes cleanly in CLEAN_TICKS.
        w.unreadable.set(false);
        let (ticks, _) = run_until_done(&mut s, &w, 100);
        assert_eq!(ticks, CLEAN_TICKS);
        assert!(s.outcome().unwrap().clean);
    }
}
