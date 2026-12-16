// SPDX-License-Identifier: GPL-3.0-or-later
//! Script-thread side of a run: executes the engine's [`Order`] once per
//! `scrThread::UpdateAll` tick (main thread, between script ticks) and
//! reports back with an [`Ack`]. Owns the per-run player and environment
//! state; holds no engine lock while it calls into the title.

use benchflight_model::config::RunKind;
use benchflight_model::math::Vec3;
use benchflight_model::report::StoryIntro;

use crate::engine::{Ack, Order, RestoreAck};
use crate::envlock::{EnvAccess, EnvLock};
use crate::player::{PedState, PedWorld, PlayerRun, REPAIR_ATTEMPTS, repair_collision};
use crate::startup::{self, Outcome, ScriptThreads, StartupSkip, running_boot_scripts};

/// A player a failed restore left without collision (see
/// [`crate::player::Return::collision_debt`]).
#[derive(Clone, Copy, Debug)]
struct CollisionDebt {
    ped: PedState,
    /// The run whose restore failed.
    run: Option<RunKind>,
    attempts: u32,
    /// Stopped actively calling `set_collision` after `REPAIR_ATTEMPTS`, while
    /// still blocking new player-flight binds until collision is restored or
    /// the local player ped changes.
    gave_up: bool,
}

/// A run as the log names it (`run_01`, `prewarm`).
fn run_name(kind: Option<RunKind>) -> String {
    kind.map_or_else(|| "an earlier run".to_owned(), RunKind::stem)
}

/// The note of a run that starts while the title's story introduction runs
/// (see [`crate::startup`]): it changes what the title renders, for every
/// kind of flight, and it can take a carried player over.
fn intro_note(running: &[&str], player_flight: bool) -> String {
    format!(
        "the title's story introduction is running ({}): the title renders a much lighter scene while it runs, so this run is not comparable with runs without it{} (BenchFlight ends it only in harness mode with exit)",
        running.join(", "),
        if player_flight { ", and it can take the player over during this player flight" } else { "" }
    )
}

#[derive(Default)]
pub struct ScriptSide {
    run_id: u64,
    kind: Option<RunKind>,
    env: Option<EnvLock>,
    player: PlayerRun,
    /// Camera flights: the player's position at the start (drift check).
    observed_start: Option<Vec3>,
    failure: Option<String>,
    restored: Option<RestoreAck>,
    notes_sent: usize,
    env_applied: bool,
    /// Notes of this side (sent once with the next ack).
    notes: Vec<String>,
    /// Survives the per-run reset: settled on every tick, runs or not.
    debt: Option<CollisionDebt>,
    /// This run looked for the title's start-up scripts.
    intro_checked: bool,
    /// What it found (the run document's `story_intro`).
    story_intro: Option<StoryIntro>,
    /// Harness start-up skip; survives the per-run reset.
    startup: StartupSkip,
}

impl ScriptSide {
    /// Work left outside any run: the script hook must keep ticking this
    /// side even while the engine has no order.
    pub fn idle_work(&self) -> bool {
        self.debt.is_some()
    }

    /// One tick of the harness start-up skip (see [`crate::startup`]);
    /// logs what it did. `true` once it is done.
    pub fn startup_tick(&mut self, scripts: &impl ScriptThreads) -> bool {
        for e in self.startup.tick(scripts) {
            match startup::describe(&e) {
                (true, line) => crate::warn!("{line}"),
                (false, line) => crate::info!("{line}"),
            }
        }
        self.startup.outcome().is_some()
    }

    /// How the start-up skip ended (`None` while it runs or if it never ran).
    pub fn startup_outcome(&self) -> Option<Outcome> {
        self.startup.outcome().cloned()
    }

    /// Runs one tick of `order`; `None` when there is nothing to report.
    pub fn tick(
        &mut self,
        order: &Order,
        ped: &impl PedWorld,
        env: &impl EnvAccess,
        scripts: &impl ScriptThreads,
    ) -> Option<Ack> {
        self.settle_debt(ped);
        match order {
            Order::None => None,
            Order::Run {
                run_id,
                kind,
                env: target,
                follow,
            } => {
                if *run_id != self.run_id {
                    *self = Self {
                        run_id: *run_id,
                        kind: *kind,
                        env: Some(EnvLock::new(target.clone())),
                        debt: self.debt.take(),
                        startup: std::mem::take(&mut self.startup),
                        ..Self::default()
                    };
                } else if let Some(lock) = self.env.as_mut()
                    && lock.target() != target
                {
                    crate::info!(
                        "environment change during the pass: time {}, weather {}",
                        target.time.map_or_else(|| "kept".to_owned(), |(h, m)| format!("{h:02}:{m:02}")),
                        target.weather.as_deref().unwrap_or("kept")
                    );
                    lock.set_target(target.clone());
                }
                if self.failure.is_none() && self.restored.is_none() {
                    if !self.intro_checked {
                        // Once per run, before the bind of a player flight.
                        self.intro_checked = true;
                        let running = running_boot_scripts(scripts);
                        self.story_intro = Some(match running.as_deref() {
                            None => StoryIntro::Unknown,
                            Some([]) => StoryIntro::NotRunning,
                            Some(_) => StoryIntro::Running,
                        });
                        if let Some(running) = running.filter(|r| !r.is_empty()) {
                            self.notes.push(intro_note(&running, follow.is_some()));
                        }
                    }
                    if let Some(lock) = self.env.as_mut() {
                        self.env_applied = lock.apply(env);
                    }
                    match follow {
                        // Binding now would save "collision off" as the
                        // player's original state.
                        Some(_) if self.debt.is_some() => {
                            self.failure = Some(
                                "the player is still without collision after an earlier failed restore (switched back on as soon as it is on foot)"
                                    .to_owned(),
                            );
                        }
                        Some(t) => {
                            if let Err(e) = self.player.follow(ped, *t) {
                                self.failure = Some(e.to_owned());
                            }
                        }
                        None => {
                            if self.observed_start.is_none() {
                                self.observed_start = ped.position();
                            }
                        }
                    }
                }
                Some(self.ack(ped))
            }
            Order::Restore { run_id } => {
                if *run_id != self.run_id {
                    // This side never acted for that run: nothing to undo.
                    return Some(Ack {
                        run_id: *run_id,
                        restore: Some(RestoreAck::default()),
                        ..Ack::default()
                    });
                }
                if self.restored.is_none() {
                    // Idempotent: the environment is put back on the first
                    // tick, later ticks only return the same result.
                    let environment = self.env.as_mut().map(|l| l.restore(env));
                    let player = if self.player.bound() {
                        match self.player.restore(ped) {
                            // Not reachable yet: the ack carries no restore
                            // result, the engine keeps ordering the restore.
                            None => return Some(self.ack(ped)),
                            Some(r) => {
                                if let Some(owed) = r.collision_debt {
                                    self.notes.push(
                                        "player restore failed: its collision stays off until it is on foot again, then BenchFlight switches it back on"
                                            .to_owned(),
                                    );
                                    self.debt = Some(CollisionDebt {
                                        ped: owed,
                                        run: self.kind,
                                        attempts: 0,
                                        gave_up: false,
                                    });
                                }
                                Some((r.ok, r.error_m))
                            }
                        }
                    } else {
                        None
                    };
                    let (player, error_m) = match player {
                        Some((ok, error_m)) => (Some(ok), error_m),
                        None => (
                            None,
                            self.observed_start
                                .zip(ped.position())
                                .map(|(a, b)| f64::from(a.dist(b))),
                        ),
                    };
                    self.restored = Some(RestoreAck {
                        player,
                        error_m,
                        environment,
                    });
                }
                Some(self.ack(ped))
            }
        }
    }

    /// One attempt to switch a collision owed by an earlier run back on.
    ///
    /// After [`REPAIR_ATTEMPTS`] on-foot refusals by the title, stops calling
    /// `set_collision` every tick but **keeps the debt** so a future player
    /// flight can never record `collision_bits == 3` as the player's original
    /// state until collision is actually back on (`collision_bits == 0`) or
    /// the local ped changes.
    fn settle_debt(&mut self, ped: &impl PedWorld) {
        let Some(mut d) = self.debt else { return };
        if d.gave_up {
            // Passive check: clear only once the title itself restores
            // collision or the local player changes to a different ped.
            if let Some(now) = ped.snapshot()
                && (!now.same_ped(&d.ped) || now.collision_bits == 0)
            {
                self.debt = None;
            }
            return;
        }
        if repair_collision(ped, &d.ped) {
            crate::info!(
                "player collision switched back on (left off by the failed restore of {})",
                run_name(d.run)
            );
            self.debt = None;
            return;
        }
        // Only on-foot ticks count: a seated player is simply waited for.
        if ped.snapshot().is_some() {
            d.attempts += 1;
        }
        if d.attempts >= REPAIR_ATTEMPTS {
            crate::warn!(
                "the title refused to switch the player's collision back on {REPAIR_ATTEMPTS} times ({}): stopping repair retries; player flights stay blocked until collision is restored or the ped changes",
                run_name(d.run)
            );
            d.gave_up = true;
        }
        self.debt = Some(d);
    }

    fn ack(&mut self, ped: &impl PedWorld) -> Ack {
        let (mut notes, weather_applied, weather_failed) = match &self.env {
            Some(l) => (
                l.notes[self.notes_sent.min(l.notes.len())..].to_vec(),
                l.weather_applied(),
                l.weather_failed(),
            ),
            None => (Vec::new(), false, false),
        };
        self.notes_sent += notes.len();
        notes.append(&mut self.notes);
        Ack {
            run_id: self.run_id,
            env_applied: self.env_applied,
            weather_applied,
            weather_failed,
            notes,
            player_bound: self.player.bound(),
            placed: self.player.updates,
            player_pos: ped.position(),
            failure: self.failure.clone(),
            restore: self.restored,
            story_intro: self.story_intro,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envlock::EnvTarget;
    use crate::envlock::tests::FakeEnv;
    use crate::player::tests::FakeWorld;
    use crate::startup::tests::FakeScripts;

    /// A title without start-up scripts.
    fn none() -> FakeScripts {
        FakeScripts::new(Vec::new())
    }

    fn run(id: u64, follow: Option<Vec3>, weather: &str) -> Order {
        Order::Run {
            run_id: id,
            kind: Some(RunKind::Measured(id as u32)),
            env: EnvTarget {
                time: Some((15, 0)),
                weather: Some(weather.into()),
                disable_dof: true,
                ..EnvTarget::default()
            },
            follow,
        }
    }

    #[test]
    fn notes_are_sent_once_and_a_new_run_starts_clean() {
        let (w, e) = (FakeWorld::new(Vec3::new(0.0, 0.0, 0.0)), FakeEnv::new());
        let mut s = ScriptSide::default();
        assert_eq!(s.tick(&Order::None, &w, &e, &none()), None);
        let a = s.tick(&run(1, None, "bogus"), &w, &e, &none()).unwrap();
        assert_eq!(a.notes.len(), 1);
        assert!(a.env_applied && !a.weather_applied);
        let a = s.tick(&run(1, None, "bogus"), &w, &e, &none()).unwrap();
        assert!(a.notes.is_empty(), "reported once");
        let a = s.tick(&Order::Restore { run_id: 1 }, &w, &e, &none()).unwrap();
        assert_eq!(a.restore.unwrap().environment, Some(true));
        // Run 2 gets a fresh lock (it saves the restored values again).
        let a = s.tick(&run(2, Some(Vec3::new(5.0, 5.0, 5.0)), "am_clear"), &w, &e, &none()).unwrap();
        assert!(a.player_bound && a.weather_applied && a.restore.is_none());
        assert_eq!(a.player_pos, Some(Vec3::new(5.0, 5.0, 5.0)));
    }

    #[test]
    fn restore_for_an_unknown_run_reports_nothing_changed() {
        let (w, e) = (FakeWorld::new(Vec3::new(0.0, 0.0, 0.0)), FakeEnv::new());
        let mut s = ScriptSide::default();
        let a = s.tick(&Order::Restore { run_id: 7 }, &w, &e, &none()).unwrap();
        assert_eq!(a.run_id, 7);
        assert_eq!(a.restore, Some(RestoreAck::default()));
        assert_eq!(e.clock.get(), (21, 47, 13));
    }

    #[test]
    fn a_failed_follow_stops_acting_but_still_restores() {
        let (w, e) = (FakeWorld::new(Vec3::new(1.0, 1.0, 1.0)), FakeEnv::new());
        let mut s = ScriptSide::default();
        s.tick(&run(1, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        let mut st = w.state.get().unwrap();
        st.handle ^= 1;
        w.state.set(Some(st));
        let a = s.tick(&run(1, Some(Vec3::new(9.5, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        assert!(a.failure.unwrap().contains("changed"));
        let placements = w.placements.get();
        s.tick(&run(1, Some(Vec3::new(10.0, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        assert_eq!(w.placements.get(), placements, "no more teleports after a failure");
        let a = s.tick(&Order::Restore { run_id: 1 }, &w, &e, &none()).unwrap();
        let r = a.restore.unwrap();
        assert_eq!(r.player, Some(false), "a different ped is not returned");
        assert_eq!(r.environment, Some(true));
        assert_eq!(e.clock.get(), (21, 47, 13));
    }

    #[test]
    fn a_player_seated_at_the_restore_gets_its_collision_back_later_and_blocks_new_binds() {
        use crate::player::RESTORE_ATTEMPTS;
        let start = Vec3::new(1.0, 1.0, 1.0);
        let (w, e) = (FakeWorld::new(start), FakeEnv::new());
        let mut s = ScriptSide::default();
        s.tick(&run(1, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        let bound = w.state.get().unwrap();
        assert_eq!(bound.collision_bits, 3);
        // Into a vehicle: the follow fails, the engine orders the restore.
        w.state.set(None);
        let a = s.tick(&run(1, Some(Vec3::new(9.5, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        assert!(a.failure.unwrap().contains("outside any vehicle"));
        // The environment is back at once; the player result waits.
        let a = s.tick(&Order::Restore { run_id: 1 }, &w, &e, &none()).unwrap();
        assert_eq!(a.restore, None, "retrying");
        assert_eq!(e.clock.get(), (21, 47, 13));
        let a = (0..RESTORE_ATTEMPTS)
            .map(|_| s.tick(&Order::Restore { run_id: 1 }, &w, &e, &none()).unwrap())
            .find(|a| a.restore.is_some())
            .expect("restore reported within the retry window");
        let r = a.restore.unwrap();
        assert_eq!((r.player, r.environment), (Some(false), Some(true)));
        assert!(a.notes.iter().any(|n| n.contains("collision stays off")), "{:?}", a.notes);
        assert!(s.idle_work(), "collision owed");
        // A new player flight must not bind while the collision is owed.
        w.state.set(Some(bound));
        w.ignore_collision.set(true);
        let a = s.tick(&run(2, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        assert!(a.failure.unwrap().contains("earlier failed restore"));
        assert!(!a.player_bound);
        assert_eq!(w.state.get().unwrap().pos, bound.pos, "not moved");
        // The title accepts the change again: settled on the next idle tick.
        w.ignore_collision.set(false);
        assert_eq!(s.tick(&Order::None, &w, &e, &none()), None);
        assert_eq!(w.state.get().unwrap().collision_bits, 0);
        assert!(!s.idle_work());
        // The note went out once, with run 1.
        let a = s.tick(&run(3, None, "am_clear"), &w, &e, &none()).unwrap();
        assert!(a.notes.iter().all(|n| !n.contains("collision stays off")));
    }

    #[test]
    fn every_run_during_the_story_introduction_gets_one_note() {
        let (w, e, sc) = (FakeWorld::new(Vec3::new(1.0, 1.0, 1.0)), FakeEnv::new(), FakeScripts::fresh_start());
        let intro = |a: &Ack| -> Vec<String> { a.notes.iter().filter(|n| n.contains("story introduction")).cloned().collect() };
        let mut s = ScriptSide::default();
        let a = s.tick(&run(1, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e, &sc).unwrap();
        let notes = intro(&a);
        assert_eq!(notes.len(), 1, "{:?}", a.notes);
        assert!(notes[0].contains("is running (story000, script 0x72E73A29)"), "{notes:?}");
        assert!(notes[0].contains("not comparable with runs without it"), "{notes:?}");
        assert!(notes[0].contains("take the player over"), "{notes:?}");
        assert!(a.player_bound, "a note, not a refusal");
        assert_eq!(a.story_intro, Some(StoryIntro::Running), "the run document's member");
        let a = s.tick(&run(1, Some(Vec3::new(9.5, 9.0, 9.0)), "am_clear"), &w, &e, &sc).unwrap();
        assert!(intro(&a).is_empty(), "once per run");
        // A camera flight renders the same lighter scene: one note, without
        // the player clause (the player is not carried).
        let a = s.tick(&run(2, None, "am_clear"), &w, &e, &sc).unwrap();
        let notes = intro(&a);
        assert_eq!(notes.len(), 1, "{:?}", a.notes);
        assert!(notes[0].contains("not comparable with runs without it") && !notes[0].contains("player"), "{notes:?}");
        let a = s.tick(&run(2, None, "am_clear"), &w, &e, &sc).unwrap();
        assert!(intro(&a).is_empty(), "once per run");
        assert_eq!(a.story_intro, Some(StoryIntro::Running), "every ack of the run carries it");
        // Without the introduction: no note at all.
        let a = s.tick(&run(3, None, "am_clear"), &w, &e, &none()).unwrap();
        assert!(intro(&a).is_empty(), "{:?}", a.notes);
        assert_eq!(a.story_intro, Some(StoryIntro::NotRunning));
        // A script list that cannot be read is not an empty one.
        let blind = none();
        blind.unreadable.set(true);
        let a = s.tick(&run(4, None, "am_clear"), &w, &e, &blind).unwrap();
        assert!(intro(&a).is_empty(), "{:?}", a.notes);
        assert_eq!(a.story_intro, Some(StoryIntro::Unknown));
        // Nothing of the introduction was touched.
        assert!(sc.kills.borrow().is_empty() && sc.cams_off.get() == 0);
    }

    #[test]
    fn the_start_up_skip_survives_a_run_and_reports_its_outcome() {
        let (w, e, sc) = (FakeWorld::new(Vec3::new(1.0, 1.0, 1.0)), FakeEnv::new(), FakeScripts::fresh_start());
        let mut s = ScriptSide::default();
        assert!(!s.startup_tick(&sc));
        assert_eq!(*sc.kills.borrow(), vec![6, 25]);
        // A run starting in between resets the run state, not the skip.
        s.tick(&run(1, None, "am_clear"), &w, &e, &sc).unwrap();
        let ticks = (1..=100).find(|_| s.startup_tick(&sc)).expect("done");
        assert_eq!(ticks, crate::startup::CAMS_AGAIN_TICKS + crate::startup::CLEAN_TICKS);
        let o = s.startup_outcome().unwrap();
        assert!(o.clean && o.ended == ["story000", "script 0x72E73A29"]);
        assert_eq!(sc.kills.borrow().len(), 2, "never ended twice");
    }

    #[test]
    fn log_lines_name_a_run_as_its_files_do() {
        assert_eq!(run_name(Some(RunKind::Measured(1))), "run_01");
        assert_eq!(run_name(Some(RunKind::Prewarm)), "prewarm");
        assert_eq!(run_name(None), "an earlier run");
        // The debt remembers the run's kind, not the engine's run counter
        // (the counter counts the prewarm: run_01 is run 2 there).
        let start = Vec3::new(1.0, 1.0, 1.0);
        let (w, e) = (FakeWorld::new(start), FakeEnv::new());
        let mut s = ScriptSide::default();
        let mut order = run(2, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear");
        if let Order::Run { kind, .. } = &mut order {
            *kind = Some(RunKind::Measured(1));
        }
        s.tick(&order, &w, &e, &none()).unwrap();
        w.state.set(None);
        s.tick(&order, &w, &e, &none()).unwrap();
        let done = (0..=crate::player::RESTORE_ATTEMPTS)
            .map(|_| s.tick(&Order::Restore { run_id: 2 }, &w, &e, &none()).unwrap())
            .find(|a| a.restore.is_some());
        assert!(done.is_some());
        assert_eq!(s.debt.map(|d| run_name(d.run)).as_deref(), Some("run_01"));
    }

    #[test]
    fn mid_flight_env_change_applies_and_restore_returns_original() {
        let (w, e) = (FakeWorld::new(Vec3::new(0.0, 0.0, 0.0)), FakeEnv::new());
        let mut s = ScriptSide::default();
        // Start of run 1: 15:00 am_clear (index 1, dry -> zeroes wetness).
        let a = s.tick(&run(1, None, "am_clear"), &w, &e, &none()).unwrap();
        assert!(a.env_applied && a.weather_applied && !a.weather_failed);
        assert_eq!(e.clock.get(), (15, 0, 0));
        assert_eq!(e.weather.get().forced, 1);

        // Mid-flight schedule transition on the SAME run_id: 22:00 rain (index 3).
        let night = Order::Run {
            run_id: 1,
            kind: Some(RunKind::Measured(1)),
            env: EnvTarget {
                time: Some((22, 0)),
                weather: Some("rain".into()),
                disable_dof: true,
                ..EnvTarget::default()
            },
            follow: None,
        };
        let a = s.tick(&night, &w, &e, &none()).unwrap();
        assert!(a.env_applied && a.weather_applied && !a.weather_failed);
        assert_eq!(e.clock.get(), (22, 0, 0));
        assert_eq!(e.weather.get().forced, 3);

        // Restore puts back the ORIGINAL pre-run state (21:47:13, weather 2/3, wetness, DoF 2).
        let a = s.tick(&Order::Restore { run_id: 1 }, &w, &e, &none()).unwrap();
        assert_eq!(a.restore.unwrap().environment, Some(true));
        assert_eq!(e.clock.get(), (21, 47, 13));
        assert_eq!(e.weather.get().forced, -1);
        assert_eq!(e.weather.get().prev, 2);
        assert_eq!(e.wet.get(), [0.7f32.to_bits(), 0.55f32.to_bits()]);
        assert_eq!(e.dof.get(), Some((0x7FF0_0000_1000, 2)));
    }

    #[test]
    fn collision_debt_never_silently_expires_after_repair_attempts() {
        let start = Vec3::new(1.0, 1.0, 1.0);
        let (w, e) = (FakeWorld::new(start), FakeEnv::new());
        let mut s = ScriptSide::default();
        s.tick(&run(1, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        let bound = w.state.get().unwrap();
        assert_eq!(bound.collision_bits, 3);
        // Fail restore so collision debt is recorded.
        w.state.set(None);
        s.tick(&run(1, Some(Vec3::new(9.5, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        for _ in 0..=crate::player::RESTORE_ATTEMPTS {
            let a = s.tick(&Order::Restore { run_id: 1 }, &w, &e, &none()).unwrap();
            if a.restore.is_some() {
                break;
            }
        }
        assert!(s.debt.is_some());

        // Title refuses collision repair beyond REPAIR_ATTEMPTS on-foot ticks.
        w.state.set(Some(bound));
        w.ignore_collision.set(true);
        for _ in 0..(REPAIR_ATTEMPTS + 10) {
            s.tick(&Order::None, &w, &e, &none());
        }
        // Debt MUST still be held (`gave_up = true`) so a new player flight cannot
        // mistakenly record `collision_bits == 3` as the original state.
        assert!(s.debt.is_some_and(|d| d.gave_up));
        let a = s.tick(&run(2, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e, &none()).unwrap();
        assert!(a.failure.unwrap().contains("earlier failed restore"));
        assert!(!a.player_bound);

        // Once the ped changes (e.g. respawn), debt clears cleanly.
        let new_ped = PedState { ped: bound.ped + 0x1000, collision_bits: 0, ..bound };
        w.state.set(Some(new_ped));
        s.tick(&Order::None, &w, &e, &none());
        assert!(s.debt.is_none());
    }
}
