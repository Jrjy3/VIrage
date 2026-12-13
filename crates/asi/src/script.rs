// SPDX-License-Identifier: GPL-3.0-or-later
//! Script-thread side of a run: executes the engine's [`Order`] once per
//! `scrThread::UpdateAll` tick (main thread, between script ticks) and
//! reports back with an [`Ack`]. Owns the per-run player and environment
//! state; holds no engine lock while it calls into the title.

use benchflight_model::math::Vec3;

use crate::engine::{Ack, Order, RestoreAck};
use crate::envlock::{EnvAccess, EnvLock};
use crate::player::{PedState, PedWorld, PlayerRun, REPAIR_ATTEMPTS, repair_collision};

/// A player a failed restore left without collision (see
/// [`crate::player::Return::collision_debt`]).
#[derive(Clone, Copy, Debug)]
struct CollisionDebt {
    ped: PedState,
    run_id: u64,
    attempts: u32,
}

#[derive(Default)]
pub struct ScriptSide {
    run_id: u64,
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
}

impl ScriptSide {
    /// Work left outside any run: the script hook must keep ticking this
    /// side even while the engine has no order.
    pub fn idle_work(&self) -> bool {
        self.debt.is_some()
    }

    /// Runs one tick of `order`; `None` when there is nothing to report.
    pub fn tick(&mut self, order: &Order, ped: &impl PedWorld, env: &impl EnvAccess) -> Option<Ack> {
        self.settle_debt(ped);
        match order {
            Order::None => None,
            Order::Run {
                run_id,
                env: target,
                follow,
            } => {
                if *run_id != self.run_id {
                    *self = Self {
                        run_id: *run_id,
                        env: Some(EnvLock::new(target.clone())),
                        debt: self.debt.take(),
                        ..Self::default()
                    };
                }
                if self.failure.is_none() && self.restored.is_none() {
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
                                        run_id: self.run_id,
                                        attempts: 0,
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
    fn settle_debt(&mut self, ped: &impl PedWorld) {
        let Some(mut d) = self.debt else { return };
        if repair_collision(ped, &d.ped) {
            crate::info!("player collision switched back on (left off by the failed restore of run {})", d.run_id);
            self.debt = None;
            return;
        }
        // Only on-foot ticks count: a seated player is simply waited for.
        if ped.snapshot().is_some() {
            d.attempts += 1;
        }
        if d.attempts >= REPAIR_ATTEMPTS {
            crate::warn!(
                "the title refused to switch the player's collision back on {REPAIR_ATTEMPTS} times (run {}): given up",
                d.run_id
            );
            self.debt = None;
        } else {
            self.debt = Some(d);
        }
    }

    fn ack(&mut self, ped: &impl PedWorld) -> Ack {
        let (mut notes, weather_applied) = match &self.env {
            Some(l) => (l.notes[self.notes_sent.min(l.notes.len())..].to_vec(), l.weather_applied()),
            None => (Vec::new(), false),
        };
        self.notes_sent += notes.len();
        notes.append(&mut self.notes);
        Ack {
            run_id: self.run_id,
            env_applied: self.env_applied,
            weather_applied,
            notes,
            player_bound: self.player.bound(),
            placed: self.player.updates,
            player_pos: ped.position(),
            failure: self.failure.clone(),
            restore: self.restored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envlock::EnvTarget;
    use crate::envlock::tests::FakeEnv;
    use crate::player::tests::FakeWorld;

    fn run(id: u64, follow: Option<Vec3>, weather: &str) -> Order {
        Order::Run {
            run_id: id,
            env: EnvTarget {
                time: Some((15, 0)),
                weather: Some(weather.into()),
                disable_dof: true,
            },
            follow,
        }
    }

    #[test]
    fn notes_are_sent_once_and_a_new_run_starts_clean() {
        let (w, e) = (FakeWorld::new(Vec3::new(0.0, 0.0, 0.0)), FakeEnv::new());
        let mut s = ScriptSide::default();
        assert_eq!(s.tick(&Order::None, &w, &e), None);
        let a = s.tick(&run(1, None, "bogus"), &w, &e).unwrap();
        assert_eq!(a.notes.len(), 1);
        assert!(a.env_applied && !a.weather_applied);
        let a = s.tick(&run(1, None, "bogus"), &w, &e).unwrap();
        assert!(a.notes.is_empty(), "reported once");
        let a = s.tick(&Order::Restore { run_id: 1 }, &w, &e).unwrap();
        assert_eq!(a.restore.unwrap().environment, Some(true));
        // Run 2 gets a fresh lock (it saves the restored values again).
        let a = s.tick(&run(2, Some(Vec3::new(5.0, 5.0, 5.0)), "am_clear"), &w, &e).unwrap();
        assert!(a.player_bound && a.weather_applied && a.restore.is_none());
        assert_eq!(a.player_pos, Some(Vec3::new(5.0, 5.0, 5.0)));
    }

    #[test]
    fn restore_for_an_unknown_run_reports_nothing_changed() {
        let (w, e) = (FakeWorld::new(Vec3::new(0.0, 0.0, 0.0)), FakeEnv::new());
        let mut s = ScriptSide::default();
        let a = s.tick(&Order::Restore { run_id: 7 }, &w, &e).unwrap();
        assert_eq!(a.run_id, 7);
        assert_eq!(a.restore, Some(RestoreAck::default()));
        assert_eq!(e.clock.get(), (21, 47, 13));
    }

    #[test]
    fn a_failed_follow_stops_acting_but_still_restores() {
        let (w, e) = (FakeWorld::new(Vec3::new(1.0, 1.0, 1.0)), FakeEnv::new());
        let mut s = ScriptSide::default();
        s.tick(&run(1, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e).unwrap();
        let mut st = w.state.get().unwrap();
        st.handle ^= 1;
        w.state.set(Some(st));
        let a = s.tick(&run(1, Some(Vec3::new(9.5, 9.0, 9.0)), "am_clear"), &w, &e).unwrap();
        assert!(a.failure.unwrap().contains("changed"));
        let placements = w.placements.get();
        s.tick(&run(1, Some(Vec3::new(10.0, 9.0, 9.0)), "am_clear"), &w, &e).unwrap();
        assert_eq!(w.placements.get(), placements, "no more teleports after a failure");
        let a = s.tick(&Order::Restore { run_id: 1 }, &w, &e).unwrap();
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
        s.tick(&run(1, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e).unwrap();
        let bound = w.state.get().unwrap();
        assert_eq!(bound.collision_bits, 3);
        // Into a vehicle: the follow fails, the engine orders the restore.
        w.state.set(None);
        let a = s.tick(&run(1, Some(Vec3::new(9.5, 9.0, 9.0)), "am_clear"), &w, &e).unwrap();
        assert!(a.failure.unwrap().contains("outside any vehicle"));
        // The environment is back at once; the player result waits.
        let a = s.tick(&Order::Restore { run_id: 1 }, &w, &e).unwrap();
        assert_eq!(a.restore, None, "retrying");
        assert_eq!(e.clock.get(), (21, 47, 13));
        let a = (0..RESTORE_ATTEMPTS)
            .map(|_| s.tick(&Order::Restore { run_id: 1 }, &w, &e).unwrap())
            .find(|a| a.restore.is_some())
            .expect("restore reported within the retry window");
        let r = a.restore.unwrap();
        assert_eq!((r.player, r.environment), (Some(false), Some(true)));
        assert!(a.notes.iter().any(|n| n.contains("collision stays off")), "{:?}", a.notes);
        assert!(s.idle_work(), "collision owed");
        // A new player flight must not bind while the collision is owed.
        w.state.set(Some(bound));
        w.ignore_collision.set(true);
        let a = s.tick(&run(2, Some(Vec3::new(9.0, 9.0, 9.0)), "am_clear"), &w, &e).unwrap();
        assert!(a.failure.unwrap().contains("earlier failed restore"));
        assert!(!a.player_bound);
        assert_eq!(w.state.get().unwrap().pos, bound.pos, "not moved");
        // The title accepts the change again: settled on the next idle tick.
        w.ignore_collision.set(false);
        assert_eq!(s.tick(&Order::None, &w, &e), None);
        assert_eq!(w.state.get().unwrap().collision_bits, 0);
        assert!(!s.idle_work());
        // The note went out once, with run 1.
        let a = s.tick(&run(3, None, "am_clear"), &w, &e).unwrap();
        assert!(a.notes.iter().all(|n| !n.contains("collision stays off")));
    }
}
