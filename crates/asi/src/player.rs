// SPDX-License-Identifier: GPL-3.0-or-later
//! Player flight (route `mode player_flight`): the local on-foot player is
//! kept `BEHIND_M` metres behind the flying camera with collision disabled,
//! so streaming, simulation and rendering all follow the same part of the
//! city. Afterwards the player returns to the exact start position and its
//! original collision state. Port of the Legend `player_flight` logic
//! (GPL-3.0), behind the [`PedWorld`] trait so it is testable offline.

use benchflight_model::math::Vec3;

pub const BEHIND_M: f32 = 3.0;
/// Largest accepted return error (same as the verifier's default).
pub const RESTORE_TOLERANCE_M: f32 = 0.1;
/// Script ticks a restore is retried while the player cannot be reached
/// (seated in a vehicle, player pointer changing): about 1.5 s at 60 ticks
/// per second, well inside the engine's restore timeout.
pub const RESTORE_ATTEMPTS: u32 = 90;
/// On-foot ticks a collision repair is retried before it is given up (a
/// title that keeps refusing the change is not called forever).
pub const REPAIR_ATTEMPTS: u32 = 600;

/// The local player as read from the title.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PedState {
    pub ped: usize,
    pub handle: u32,
    pub pos: Vec3,
    /// Bits 21/22 of the physics component flags: 0 = collision on,
    /// 3 = collision off, anything else = mixed.
    pub collision_bits: u32,
}

impl PedState {
    pub(crate) fn same_ped(&self, o: &Self) -> bool {
        self.ped == o.ped && self.handle == o.handle
    }
}

/// Title access for the player (implemented by `game::Title`).
pub trait PedWorld {
    /// The local player if it exists and is on foot.
    fn snapshot(&self) -> Option<PedState>;
    /// Position of the local player in any state (on foot or seated).
    fn position(&self) -> Option<Vec3>;
    fn set_collision(&self, ped: &PedState, enabled: bool);
    fn place(&self, ped: &PedState, pos: Vec3);
}

/// Where the player should be for a camera pose.
pub fn follow_target(camera: Vec3, forward: Vec3) -> Option<Vec3> {
    let dir = forward.normalize()?;
    let t = camera - dir.scale(BEHIND_M);
    t.is_finite().then_some(t)
}

/// Result of returning the player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Return {
    pub ok: bool,
    pub error_m: Option<f64>,
    /// The player whose collision this run switched off and could not switch
    /// back on (seated in a vehicle until the restore gave up, or the title
    /// refused): [`repair_collision`] settles it on a later tick.
    pub collision_debt: Option<PedState>,
}

impl Return {
    const NOTHING_BOUND: Self = Self {
        ok: true,
        error_m: None,
        collision_debt: None,
    };
}

#[derive(Clone, Debug, Default)]
pub struct PlayerRun {
    saved: Option<PedState>,
    moved: bool,
    pub updates: u64,
    restore_attempts: u32,
}

impl PlayerRun {
    pub fn bound(&self) -> bool {
        self.saved.is_some()
    }

    /// Moves the player to `target`; binds it (saves position and collision,
    /// disables collision) on the first call.
    pub fn follow(&mut self, w: &impl PedWorld, target: Vec3) -> Result<(), &'static str> {
        if !target.is_finite() {
            return Err("invalid follow target");
        }
        let current = w
            .snapshot()
            .ok_or("no local player on foot (player_flight needs the player outside any vehicle)")?;
        if let Some(saved) = self.saved {
            if !current.same_ped(&saved) {
                return Err("the local player changed during the run");
            }
            if current.collision_bits != 3 {
                return Err("player collision was re-enabled by the title during the run");
            }
        } else {
            // Only the two clean states can be restored exactly.
            if !matches!(current.collision_bits, 0 | 3) {
                return Err("player collision state is mixed; refusing to change it");
            }
            self.saved = Some(current);
            if current.collision_bits == 0 {
                w.set_collision(&current, false);
                let check = w.snapshot().ok_or("player lost while disabling collision")?;
                if !check.same_ped(&current) || check.collision_bits != 3 {
                    return Err("collision change not acknowledged by the title");
                }
            }
        }
        // Avoid re-teleporting a player that is already in place (warm-up).
        if self.moved && current.pos.dist(target) < 0.02 {
            return Ok(());
        }
        self.moved = true;
        w.place(&current, target);
        self.updates += 1;
        Ok(())
    }

    /// One attempt (per script tick) to return the player to the saved
    /// position and collision state. `None`: the player cannot be reached
    /// right now (seated in a vehicle, pointer changing): call again on the
    /// next tick. The saved state is kept until the attempt succeeds or the
    /// restore gives up after [`RESTORE_ATTEMPTS`] ticks; a collision this
    /// run switched off and could not switch back on is handed out as
    /// [`Return::collision_debt`], never silently dropped.
    pub fn restore(&mut self, w: &impl PedWorld) -> Option<Return> {
        let Some(saved) = self.saved else {
            return Some(Return::NOTHING_BOUND);
        };
        // We disabled the collision only if it was on before the bind.
        let owed = (saved.collision_bits == 0).then_some(saved);
        match w.snapshot() {
            // A different ped is the local player now (death, respawn): the
            // saved one is not ours to move any more, and waiting cannot help.
            Some(now) if !now.same_ped(&saved) => {
                self.saved = None;
                return Some(Return {
                    ok: false,
                    error_m: None,
                    collision_debt: None,
                });
            }
            Some(now) => {
                let same = || w.snapshot().filter(|s| s.same_ped(&saved));
                if self.moved {
                    w.place(&now, saved.pos);
                }
                if saved.collision_bits == 0
                    && let Some(after) = same()
                    && after.collision_bits != 0
                {
                    w.set_collision(&after, true);
                }
                if let Some(end) = same() {
                    self.saved = None;
                    let error = end.pos.dist(saved.pos);
                    let collision_ok = end.collision_bits == saved.collision_bits;
                    return Some(Return {
                        ok: collision_ok && error <= RESTORE_TOLERANCE_M,
                        error_m: Some(f64::from(error)),
                        collision_debt: if collision_ok { None } else { owed },
                    });
                }
            }
            None => {}
        }
        self.restore_attempts += 1;
        if self.restore_attempts < RESTORE_ATTEMPTS {
            return None;
        }
        self.saved = None;
        Some(Return {
            ok: false,
            error_m: w.position().map(|p| f64::from(p.dist(saved.pos))),
            collision_debt: owed,
        })
    }
}

/// One attempt to switch the collision of `debt` (a player a failed restore
/// left without collision) back on. `true` when nothing is owed any more:
/// the collision is on again, or a different ped is the local player (the
/// old one is gone or not ours to touch). `false`: try again on a later
/// tick (the player is seated, loading, or the title did not take it yet).
pub fn repair_collision(w: &impl PedWorld, debt: &PedState) -> bool {
    let Some(now) = w.snapshot() else {
        return false;
    };
    if !now.same_ped(debt) {
        return true;
    }
    if now.collision_bits != 0 {
        w.set_collision(&now, true);
    }
    w.snapshot().is_some_and(|s| s.same_ped(debt) && s.collision_bits == 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;

    pub(crate) struct FakeWorld {
        pub state: Cell<Option<PedState>>,
        pub ignore_collision: Cell<bool>,
        pub placements: Cell<u32>,
        /// Where `place` really ends up (models a title that snaps to ground).
        pub place_offset: Cell<Vec3>,
    }

    impl FakeWorld {
        pub(crate) fn new(pos: Vec3) -> Self {
            Self {
                state: Cell::new(Some(PedState {
                    ped: 0x2_0000_1230,
                    handle: 0x0006_0042,
                    pos,
                    collision_bits: 0,
                })),
                ignore_collision: Cell::new(false),
                placements: Cell::new(0),
                place_offset: Cell::new(Vec3::new(0.0, 0.0, 0.0)),
            }
        }
    }

    impl PedWorld for FakeWorld {
        fn snapshot(&self) -> Option<PedState> {
            self.state.get()
        }
        fn position(&self) -> Option<Vec3> {
            self.state.get().map(|s| s.pos)
        }
        fn set_collision(&self, _ped: &PedState, enabled: bool) {
            if let (Some(mut s), false) = (self.state.get(), self.ignore_collision.get()) {
                s.collision_bits = if enabled { 0 } else { 3 };
                self.state.set(Some(s));
            }
        }
        fn place(&self, _ped: &PedState, pos: Vec3) {
            if let Some(mut s) = self.state.get() {
                s.pos = pos + self.place_offset.get();
                self.state.set(Some(s));
                self.placements.set(self.placements.get() + 1);
            }
        }
    }

    #[test]
    fn follow_binds_once_then_returns_the_player_exactly() {
        let start = Vec3::new(-432.0, 900.0, 5.0);
        let w = FakeWorld::new(start);
        let mut run = PlayerRun::default();
        let t1 = Vec3::new(-432.0, 734.0, 5.5);
        run.follow(&w, t1).unwrap();
        assert!(run.bound());
        assert_eq!(w.state.get().unwrap().collision_bits, 3);
        assert_eq!(w.state.get().unwrap().pos, t1);
        // Same target again (warm-up hover): no second teleport.
        run.follow(&w, t1).unwrap();
        assert_eq!(w.placements.get(), 1);
        run.follow(&w, Vec3::new(-432.0, 700.0, 5.5)).unwrap();
        assert_eq!(run.updates, 2);
        let r = run.restore(&w).unwrap();
        assert!(r.ok);
        assert_eq!(r.error_m, Some(0.0));
        assert_eq!(r.collision_debt, None);
        let end = w.state.get().unwrap();
        assert_eq!((end.pos, end.collision_bits), (start, 0));
        // Nothing bound any more: a second restore is a no-op.
        assert_eq!(run.restore(&w), Some(Return::NOTHING_BOUND));
    }

    #[test]
    fn refusals_leave_the_player_untouched() {
        let w = FakeWorld::new(Vec3::new(1.0, 2.0, 3.0));
        let mut run = PlayerRun::default();
        assert!(run.follow(&w, Vec3::new(f32::NAN, 0.0, 0.0)).is_err());
        // In a vehicle (snapshot None): clear error.
        let in_car = FakeWorld::new(Vec3::new(1.0, 2.0, 3.0));
        in_car.state.set(None);
        let e = PlayerRun::default().follow(&in_car, Vec3::new(0.0, 0.0, 0.0)).unwrap_err();
        assert!(e.contains("outside any vehicle"));
        // Mixed collision bits are never touched.
        let mut s = w.state.get().unwrap();
        s.collision_bits = 1;
        w.state.set(Some(s));
        assert!(run.follow(&w, Vec3::new(5.0, 5.0, 5.0)).is_err());
        assert_eq!(w.placements.get(), 0);
        // A title that ignores the collision change aborts the bind.
        let stubborn = FakeWorld::new(Vec3::new(1.0, 2.0, 3.0));
        stubborn.ignore_collision.set(true);
        let e = PlayerRun::default().follow(&stubborn, Vec3::new(4.0, 4.0, 4.0)).unwrap_err();
        assert!(e.contains("not acknowledged"));
        assert_eq!(stubborn.placements.get(), 0);
    }

    #[test]
    fn identity_change_and_bad_return_are_detected() {
        let w = FakeWorld::new(Vec3::new(0.0, 0.0, 0.0));
        let mut run = PlayerRun::default();
        run.follow(&w, Vec3::new(10.0, 0.0, 0.0)).unwrap();
        let mut other = w.state.get().unwrap();
        other.handle = 0x0006_0099;
        w.state.set(Some(other));
        assert!(run.follow(&w, Vec3::new(11.0, 0.0, 0.0)).unwrap_err().contains("changed"));
        // A different ped: given up at once (no retries), never "restored",
        // and the new ped is not touched.
        let placements = w.placements.get();
        let r = run.restore(&w).expect("no retry for a different ped");
        assert!(!r.ok && r.collision_debt.is_none(), "{r:?}");
        assert_eq!(w.placements.get(), placements);

        // The title snaps the player 0.5 m: reported, not accepted.
        let w = FakeWorld::new(Vec3::new(0.0, 0.0, 0.0));
        let mut run = PlayerRun::default();
        run.follow(&w, Vec3::new(10.0, 0.0, 0.0)).unwrap();
        w.place_offset.set(Vec3::new(0.0, 0.0, 0.5));
        let r = run.restore(&w).unwrap();
        assert!(!r.ok);
        assert!((r.error_m.unwrap() - 0.5).abs() < 1e-6);
        assert_eq!(r.collision_debt, None, "collision is back on: nothing owed");
    }

    #[test]
    fn a_seated_player_is_retried_then_its_collision_is_owed_until_it_is_on_foot() {
        let start = Vec3::new(3.0, 4.0, 5.0);
        let w = FakeWorld::new(start);
        let mut run = PlayerRun::default();
        run.follow(&w, Vec3::new(30.0, 4.0, 5.0)).unwrap();
        let bound = w.state.get().unwrap();
        assert_eq!(bound.collision_bits, 3);
        // The player got into a vehicle: `snapshot` cannot see it.
        w.state.set(None);
        for _ in 1..RESTORE_ATTEMPTS {
            assert_eq!(run.restore(&w), None, "retried, saved state kept");
        }
        // Back on foot within the retry window: a normal, exact restore.
        w.state.set(Some(bound));
        let r = run.restore(&w).unwrap();
        assert!(r.ok && r.collision_debt.is_none(), "{r:?}");
        assert_eq!(w.state.get().unwrap().pos, start);
        assert_eq!(w.state.get().unwrap().collision_bits, 0);

        // Seated for the whole window: given up with the collision owed.
        let w = FakeWorld::new(start);
        let mut run = PlayerRun::default();
        run.follow(&w, Vec3::new(30.0, 4.0, 5.0)).unwrap();
        let bound = w.state.get().unwrap();
        w.state.set(None);
        let r = (0..RESTORE_ATTEMPTS).find_map(|_| run.restore(&w)).expect("gives up within the window");
        assert!(!r.ok);
        let debt = r.collision_debt.expect("collision was switched off by this run");
        assert_eq!(debt.collision_bits, 0);
        assert_eq!(run.restore(&w), Some(Return::NOTHING_BOUND), "the restore itself is over");
        // Still seated: nothing can be done yet.
        assert!(!repair_collision(&w, &debt));
        // On foot again (somewhere else): collision switched back on, no teleport.
        let elsewhere = Vec3::new(-50.0, 7.0, 2.0);
        w.state.set(Some(PedState { pos: elsewhere, ..bound }));
        let placements = w.placements.get();
        assert!(repair_collision(&w, &debt));
        assert_eq!(w.state.get().unwrap().collision_bits, 0);
        assert_eq!(w.state.get().unwrap().pos, elsewhere);
        assert_eq!(w.placements.get(), placements);
        // A different ped is the player now: the debt is void, nothing touched.
        let other = PedState {
            handle: 0x0006_0777,
            collision_bits: 3,
            ..bound
        };
        w.state.set(Some(other));
        assert!(repair_collision(&w, &debt));
        assert_eq!(w.state.get().unwrap().collision_bits, 3);
        // A title that refuses the change keeps the debt open.
        w.state.set(Some(bound));
        w.ignore_collision.set(true);
        assert!(!repair_collision(&w, &debt));

        // Collision was already off before the run: nothing is owed.
        let w = FakeWorld::new(start);
        let mut s = w.state.get().unwrap();
        s.collision_bits = 3;
        w.state.set(Some(s));
        let mut run = PlayerRun::default();
        run.follow(&w, Vec3::new(30.0, 4.0, 5.0)).unwrap();
        w.state.set(None);
        let r = (0..RESTORE_ATTEMPTS).find_map(|_| run.restore(&w)).unwrap();
        assert!(!r.ok && r.collision_debt.is_none());
    }

    #[test]
    fn follow_target_sits_behind_the_camera_on_every_route_curve() {
        use benchflight_model::route::{ArcSpline, FlightRoute, SHIPPED_ROUTES};
        for (name, text) in SHIPPED_ROUTES {
            let route = FlightRoute::parse(text).unwrap();
            if route.static_camera {
                let cam = route.waypoints[0];
                let fwd = route.static_forward().unwrap();
                let t = follow_target(cam, fwd).unwrap();
                let dir = fwd.normalize().unwrap();
                assert!(((cam - t).dot(dir) - BEHIND_M).abs() < 1e-3, "{name}");
                continue;
            }
            let sp = ArcSpline::build(&route.waypoints).unwrap();
            let mut s = 0.0;
            while s < sp.total_len() {
                let cam = sp.sample_pos(s);
                let fwd = sp.sample_forward(s, route.look_ahead_m, route.pitch_deg);
                let t = follow_target(cam, fwd).unwrap();
                let dir = fwd.normalize().unwrap();
                assert!(((cam - t).dot(dir) - BEHIND_M).abs() < 1e-3, "{name} at {s}");
                s += 25.0;
            }
        }
        assert_eq!(follow_target(Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 0.0)), None);
    }
}
