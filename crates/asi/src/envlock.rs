// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic environment for a run: pinned time of day, locked weather,
//! depth of field off. Applied on the script thread every tick from the
//! start of the warm-up (scripts cannot drift it), and restored exactly to
//! the values found before the first change.

use benchflight_model::scenario::{DensityTarget, EnvState, WeatherTarget};

/// What the run wants; empty = leave the title alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnvTarget {
    pub time: Option<(u8, u8)>,
    pub weather: Option<String>,
    /// Pre-resolved RAGE weather `(hash, dry)` when specified by hash rather
    /// than name (used when `weather` is `None`).
    pub weather_override: Option<(u32, bool)>,
    pub disable_dof: bool,
    pub density: DensityTarget,
}

impl EnvTarget {
    /// Builds an [`EnvTarget`] from a model [`EnvState`].
    pub fn from_state(state: &EnvState) -> Self {
        let (weather, weather_override) = match &state.weather {
            Some(WeatherTarget::Name(name)) => (Some(name.clone()), None),
            Some(WeatherTarget::Hash { hash, dry }) => (None, Some((*hash, *dry))),
            None => (None, None),
        };
        Self {
            time: state.time,
            weather,
            weather_override,
            disable_dof: state.disable_dof,
            density: state.density,
        }
    }

    /// Resolved `(hash, dry)` if either a weather name or a raw hash override
    /// is set.
    pub fn resolved_weather(&self) -> Option<(u32, bool)> {
        if let Some(name) = self.weather.as_deref() {
            Some((joaat_lower(name), is_dry_weather(name)))
        } else {
            self.weather_override
        }
    }

    pub fn has_weather(&self) -> bool {
        self.weather.is_some() || self.weather_override.is_some()
    }

    pub fn any(&self) -> bool {
        self.time.is_some() || self.has_weather() || self.disable_dof || self.density.any()
    }
}

/// `CWeather` indices: previous / next type, forced type (`-1` = none) and
/// the frozen flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WeatherState {
    pub prev: u32,
    pub next: u32,
    pub forced: i32,
    pub frozen: u8,
}

/// Title access needed for the lock (implemented by `game::Title`).
pub trait EnvAccess {
    fn clock(&self) -> (i32, i32, i32);
    fn set_time(&self, h: i32, m: i32, s: i32);
    fn script_paused(&self) -> u8;
    fn set_script_paused(&self, v: u8);
    fn mark_time_changed(&self);
    fn weather_count(&self) -> u32;
    /// Index of a weather type (`None` if unknown).
    fn find_weather(&self, hash: u32) -> Option<u32>;
    fn weather(&self) -> WeatherState;
    /// `MISC::SET_WEATHER_TYPE(hash, persist, now, no blend, dry)`.
    fn set_weather(&self, hash: u32, dry: bool);
    fn set_weather_frozen(&self, v: u8);
    fn clear_weather_override(&self);
    fn write_weather(&self, w: WeatherState);
    /// The two wetness accumulators `SET_WEATHER_TYPE(.., dry = 1)` zeroes,
    /// as raw 32-bit patterns (they are `f32`; raw keeps the restore exact).
    fn wetness(&self) -> [u32; 2];
    fn set_wetness(&self, w: [u32; 2]);
    /// `(manager, mode)` of the depth-of-field manager, if it exists.
    fn dof_mode(&self) -> Option<(usize, i32)>;
    fn set_dof_mode(&self, manager: usize, mode: i32) -> bool;
    /// Sets optional per-frame pedestrian / vehicle density multipliers.
    fn set_density_this_frame(&self, _ped: Option<f32>, _veh: Option<f32>) -> bool {
        false
    }
}

/// RAGE lowercase Jenkins one-at-a-time hash (`joaat`), as used for
/// weather type names.
pub fn joaat_lower(s: &str) -> u32 {
    benchflight_model::scenario::joaat_lower(s)
}

/// Rain, storm and snow types keep their wetness; every other type is set
/// "dry" (wetness accumulators zeroed), so a clear run never shows puddles
/// left over from earlier weather.
pub fn is_dry_weather(name: &str) -> bool {
    benchflight_model::scenario::is_dry_weather(name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Saved {
    clock: (i32, i32, i32),
    script_paused: u8,
    weather: WeatherState,
    wetness: [u32; 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Applied {
    time: bool,
    weather: bool,
    /// `SET_WEATHER_TYPE` ran with `dry = 1` (wetness zeroed).
    dried: bool,
    dof: bool,
}

/// One run's lock.
#[derive(Clone, Debug)]
pub struct EnvLock {
    target: EnvTarget,
    hash: Option<u32>,
    dry: bool,
    saved: Option<Saved>,
    applied: Applied,
    current_weather_applied: bool,
    weather_failed: bool,
    dof_missing: bool,
    /// Every depth-of-field manager object this lock switched off, with its
    /// own original mode (the title may create or replace the manager
    /// while a run is active).
    dof_changed: Vec<(usize, i32)>,
    restored: Option<bool>,
    /// Problems worth a note in the run document (each reported once).
    pub notes: Vec<String>,
}

impl EnvLock {
    pub fn new(target: EnvTarget) -> Self {
        let resolved = target.resolved_weather();
        Self {
            target,
            hash: resolved.map(|(h, _)| h),
            dry: resolved.is_some_and(|(_, d)| d),
            saved: None,
            applied: Applied::default(),
            current_weather_applied: false,
            weather_failed: false,
            dof_missing: false,
            dof_changed: Vec::new(),
            restored: None,
            notes: Vec::new(),
        }
    }

    /// Current target of this lock.
    pub fn target(&self) -> &EnvTarget {
        &self.target
    }

    /// Updates the target mid-flight while preserving the saved pre-run state,
    /// applied restore flags, and tracked DoF managers.
    pub fn set_target(&mut self, target: EnvTarget) {
        let resolved = target.resolved_weather();
        let new_hash = resolved.map(|(h, _)| h);
        let new_dry = resolved.is_some_and(|(_, d)| d);
        if new_hash != self.hash {
            self.weather_failed = false;
            self.current_weather_applied = false;
        }
        self.target = target;
        self.hash = new_hash;
        self.dry = new_dry;
    }

    /// Weather actually locked (`false` if the name/hash is unknown to the title).
    pub fn weather_applied(&self) -> bool {
        self.current_weather_applied
    }

    /// Whether the current weather target permanently failed lookup.
    pub fn weather_failed(&self) -> bool {
        self.weather_failed
    }

    #[cfg(test)]
    pub fn time_applied(&self) -> bool {
        self.applied.time
    }

    /// Applies (or re-asserts) the lock. Returns `true` once every requested
    /// part is in place or has failed for good (with a note).
    pub fn apply(&mut self, env: &impl EnvAccess) -> bool {
        if self.restored.is_some() {
            return false;
        }
        if self.saved.is_none() {
            self.saved = Some(Saved {
                clock: env.clock(),
                script_paused: env.script_paused(),
                weather: env.weather(),
                wetness: env.wetness(),
            });
        }
        let mut done = true;
        if let Some((h, m)) = self.target.time {
            let (h, m) = (i32::from(h), i32::from(m));
            if env.clock() != (h, m, 0) {
                env.set_time(h, m, 0);
                env.mark_time_changed();
            }
            env.set_script_paused(1);
            self.applied.time = true;
            done &= env.clock() == (h, m, 0);
        }
        if let (Some(hash), false) = (self.hash, self.weather_failed) {
            let count = env.weather_count();
            if count == 0 {
                // Weather system not initialized yet: try again next tick.
                done = false;
            } else {
                match env.find_weather(hash).filter(|&i| i < count) {
                    Some(idx) => {
                        let w = env.weather();
                        if w.prev != idx || w.next != idx || w.forced != idx as i32 {
                            env.set_weather(hash, self.dry);
                            self.applied.dried |= self.dry;
                        }
                        env.set_weather_frozen(1);
                        self.applied.weather = true;
                        self.current_weather_applied = true;
                        let w = env.weather();
                        done &= w.prev == idx && w.next == idx && w.forced == idx as i32 && w.frozen == 1;
                    }
                    None => {
                        self.weather_failed = true;
                        self.current_weather_applied = false;
                        self.notes.push(format!(
                            "weather '{}' (hash {hash:#010x}) is not one of the title's {count} weather types: weather NOT locked",
                            self.target.weather.as_deref().unwrap_or("<hash>")
                        ));
                    }
                }
            }
        }
        if self.target.disable_dof {
            match env.dof_mode() {
                Some((mgr, mode)) => {
                    if mode != 0 {
                        if !self.dof_changed.iter().any(|&(m, _)| m == mgr) {
                            self.dof_changed.push((mgr, mode));
                        }
                        env.set_dof_mode(mgr, 0);
                    }
                    self.applied.dof = true;
                    done &= env.dof_mode() == Some((mgr, 0));
                }
                None if !self.dof_missing => {
                    self.dof_missing = true;
                    self.notes
                        .push("depth-of-field manager not found: only the camera frame's DoF was cleared".into());
                }
                None => {}
            }
        }
        if self.target.density.any() {
            let _ = env.set_density_this_frame(
                self.target.density.pedestrian,
                self.target.density.vehicle,
            );
        }
        done
    }

    /// Puts back everything `apply` changed; `true` if the title reads back
    /// the saved values. Idempotent.
    pub fn restore(&mut self, env: &impl EnvAccess) -> bool {
        if let Some(r) = self.restored {
            return r;
        }
        let Some(s) = self.saved else {
            self.restored = Some(true);
            return true;
        };
        let mut ok = true;
        if self.applied.time {
            env.set_time(s.clock.0, s.clock.1, s.clock.2);
            env.mark_time_changed();
            env.set_script_paused(s.script_paused);
            ok &= env.clock() == s.clock && env.script_paused() == s.script_paused;
        }
        if self.applied.weather {
            env.clear_weather_override();
            env.write_weather(s.weather);
            ok &= env.weather() == s.weather;
        }
        if self.applied.dried {
            env.set_wetness(s.wetness);
            ok &= env.wetness() == s.wetness;
        }
        // The manager that exists now gets its own original mode back if this
        // lock changed it; a manager the title discarded is gone, one it
        // created after the last change was never touched.
        if let Some((mgr, _)) = env.dof_mode()
            && let Some(&(_, mode)) = self.dof_changed.iter().find(|&&(m, _)| m == mgr)
        {
            env.set_dof_mode(mgr, mode);
            ok &= env.dof_mode() == Some((mgr, mode));
        }
        self.restored = Some(ok);
        ok
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Simulated title state with the same semantics as the verified code.
    pub(crate) struct FakeEnv {
        pub clock: Cell<(i32, i32, i32)>,
        pub script_paused: Cell<u8>,
        pub time_changed: Cell<u32>,
        pub types: Vec<u32>,
        pub weather: Cell<WeatherState>,
        pub wet: Cell<[u32; 2]>,
        pub dof: Cell<Option<(usize, i32)>>,
        pub calls: RefCell<Vec<&'static str>>,
        pub density_calls: RefCell<Vec<(Option<f32>, Option<f32>)>>,
    }

    impl FakeEnv {
        pub(crate) fn new() -> Self {
            Self {
                clock: Cell::new((21, 47, 13)),
                script_paused: Cell::new(0),
                time_changed: Cell::new(0),
                types: ["extrasunny", "am_clear", "clouds", "rain"].iter().map(|n| joaat_lower(n)).collect(),
                weather: Cell::new(WeatherState { prev: 2, next: 3, forced: -1, frozen: 0 }),
                wet: Cell::new([0.7f32.to_bits(), 0.55f32.to_bits()]),
                dof: Cell::new(Some((0x7FF0_0000_1000, 2))),
                calls: RefCell::new(Vec::new()),
                density_calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl EnvAccess for FakeEnv {
        fn clock(&self) -> (i32, i32, i32) {
            self.clock.get()
        }
        fn set_time(&self, h: i32, m: i32, s: i32) {
            self.calls.borrow_mut().push("set_time");
            self.clock.set((h, m, s));
        }
        fn script_paused(&self) -> u8 {
            self.script_paused.get()
        }
        fn set_script_paused(&self, v: u8) {
            self.script_paused.set(v);
        }
        fn mark_time_changed(&self) {
            self.time_changed.set(self.time_changed.get() + 1);
        }
        fn weather_count(&self) -> u32 {
            self.types.len() as u32
        }
        fn find_weather(&self, hash: u32) -> Option<u32> {
            self.types.iter().position(|&t| t == hash).map(|i| i as u32)
        }
        fn weather(&self) -> WeatherState {
            self.weather.get()
        }
        fn set_weather(&self, hash: u32, dry: bool) {
            self.calls.borrow_mut().push("set_weather");
            let i = self.find_weather(hash).unwrap();
            let mut w = self.weather.get();
            (w.prev, w.next, w.forced) = (i, i, i as i32);
            self.weather.set(w);
            if dry {
                self.wet.set([0, 0]);
            }
        }
        fn set_weather_frozen(&self, v: u8) {
            let mut w = self.weather.get();
            w.frozen = v;
            self.weather.set(w);
        }
        fn clear_weather_override(&self) {
            self.calls.borrow_mut().push("clear_override");
            let mut w = self.weather.get();
            (w.forced, w.frozen) = (-1, 0);
            self.weather.set(w);
        }
        fn write_weather(&self, w: WeatherState) {
            self.weather.set(w);
        }
        fn wetness(&self) -> [u32; 2] {
            self.wet.get()
        }
        fn set_wetness(&self, w: [u32; 2]) {
            self.calls.borrow_mut().push("set_wetness");
            self.wet.set(w);
        }
        fn dof_mode(&self) -> Option<(usize, i32)> {
            self.dof.get()
        }
        fn set_dof_mode(&self, manager: usize, mode: i32) -> bool {
            match self.dof.get() {
                Some((m, _)) if m == manager => {
                    self.dof.set(Some((m, mode)));
                    true
                }
                _ => false,
            }
        }
        fn set_density_this_frame(&self, ped: Option<f32>, veh: Option<f32>) -> bool {
            self.density_calls.borrow_mut().push((ped, veh));
            true
        }
    }

    fn target() -> EnvTarget {
        EnvTarget {
            time: Some((15, 0)),
            weather: Some("am_clear".into()),
            disable_dof: true,
            ..EnvTarget::default()
        }
    }

    #[test]
    fn joaat_matches_known_rage_hashes() {
        assert_eq!(joaat_lower(""), 0);
        // GET_HASH_KEY("adder") and the "CLEAR" weather of the RAGE family.
        assert_eq!(joaat_lower("adder"), 0xB779_A091);
        assert_eq!(joaat_lower("ADDER"), 0xB779_A091, "case-insensitive");
        assert_eq!(joaat_lower("clear"), 0x36A8_3D84);
        assert!(is_dry_weather("am_clear") && !is_dry_weather("Thunder") && !is_dry_weather("light_rain"));
    }

    #[test]
    fn lock_pins_time_weather_and_dof_then_restores_exactly() {
        let env = FakeEnv::new();
        let mut lock = EnvLock::new(target());
        assert!(lock.apply(&env));
        assert_eq!(env.clock.get(), (15, 0, 0));
        assert_eq!(env.script_paused.get(), 1);
        assert_eq!(env.weather.get(), WeatherState { prev: 1, next: 1, forced: 1, frozen: 1 });
        assert_eq!(env.wet.get(), [0, 0], "dry weather zeroes wetness");
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_1000, 0)));
        assert!(lock.weather_applied() && lock.time_applied());

        // A script moves the clock and the weather on: the next tick re-pins it.
        env.clock.set((15, 3, 30));
        env.weather.set(WeatherState { prev: 1, next: 3, forced: 1, frozen: 1 });
        assert!(lock.apply(&env));
        assert_eq!(env.clock.get(), (15, 0, 0));
        assert_eq!(env.weather.get().next, 1);
        // Steady state: no further title calls.
        let calls = env.calls.borrow().len();
        assert!(lock.apply(&env));
        assert_eq!(env.calls.borrow().len(), calls);

        assert!(lock.restore(&env));
        assert_eq!(env.clock.get(), (21, 47, 13));
        assert_eq!(env.script_paused.get(), 0);
        assert_eq!(env.weather.get(), WeatherState { prev: 2, next: 3, forced: -1, frozen: 0 });
        assert_eq!(env.wet.get(), [0.7f32.to_bits(), 0.55f32.to_bits()], "wetness back, bit-exact");
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_1000, 2)));
        assert!(env.calls.borrow().contains(&"clear_override"));
        // Idempotent, and a restored lock never re-applies.
        assert!(lock.restore(&env));
        assert!(!lock.apply(&env));
        assert_eq!(env.clock.get(), (21, 47, 13));
    }

    #[test]
    fn unknown_weather_is_reported_once_and_left_alone() {
        let env = FakeEnv::new();
        let mut lock = EnvLock::new(EnvTarget {
            time: None,
            weather: Some("no_such_weather".into()),
            disable_dof: false,
            ..EnvTarget::default()
        });
        assert!(lock.apply(&env), "a permanent failure does not block the run");
        assert!(lock.apply(&env));
        assert_eq!(lock.notes.len(), 1);
        assert!(lock.notes[0].contains("NOT locked"), "{}", lock.notes[0]);
        assert_eq!(env.weather.get(), WeatherState { prev: 2, next: 3, forced: -1, frozen: 0 });
        assert!(!lock.weather_applied());
        assert!(lock.restore(&env));
        assert!(env.calls.borrow().is_empty(), "nothing was called: {:?}", env.calls.borrow());
    }

    #[test]
    fn weather_waits_for_the_title_and_dof_survives_a_new_manager() {
        let mut env = FakeEnv::new();
        let types = std::mem::take(&mut env.types);
        let mut lock = EnvLock::new(target());
        assert!(!lock.apply(&env), "no weather types yet: keep trying");
        env.types = types;
        assert!(lock.apply(&env));
        // The title recreated the DoF manager: the old mode is not written
        // into the new object.
        env.dof.set(Some((0x7FF0_0000_2000, 1)));
        assert!(lock.restore(&env));
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_2000, 1)));
        // Nothing requested: nothing touched.
        let env = FakeEnv::new();
        let mut none = EnvLock::new(EnvTarget::default());
        assert!(none.apply(&env) && none.restore(&env));
        assert_eq!(env.clock.get(), (21, 47, 13));
        assert!(env.calls.borrow().is_empty());
    }

    #[test]
    fn dof_managers_created_or_replaced_during_the_run_get_their_own_mode_back() {
        // No manager on the first tick; one appears later and is switched off.
        let env = FakeEnv::new();
        env.dof.set(None);
        let mut lock = EnvLock::new(target());
        lock.apply(&env);
        assert_eq!(lock.notes.len(), 1, "missing manager noted");
        env.dof.set(Some((0x7FF0_0000_3000, 3)));
        assert!(lock.apply(&env));
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_3000, 0)));
        assert!(lock.restore(&env));
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_3000, 3)), "the late manager is restored too");

        // The title replaces the manager mid-run; the new one is switched off
        // as well and gets its own original mode back (not the first one's).
        let env = FakeEnv::new();
        let mut lock = EnvLock::new(target());
        assert!(lock.apply(&env));
        env.dof.set(Some((0x7FF0_0000_4000, 1)));
        assert!(lock.apply(&env));
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_4000, 0)));
        assert!(lock.restore(&env));
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_4000, 1)));
    }

    #[test]
    fn wetness_is_only_touched_when_the_run_dried_the_world() {
        // The requested weather is already active: no SET_WEATHER_TYPE call,
        // so the wetness is the title's own and is left alone at the end.
        let env = FakeEnv::new();
        env.weather.set(WeatherState { prev: 1, next: 1, forced: 1, frozen: 0 });
        let mut lock = EnvLock::new(target());
        assert!(lock.apply(&env));
        env.wet.set([0.25f32.to_bits(), 0.2f32.to_bits()]); // the title dries on
        assert!(lock.restore(&env));
        assert_eq!(env.wet.get(), [0.25f32.to_bits(), 0.2f32.to_bits()]);
        assert!(!env.calls.borrow().contains(&"set_wetness"));
        // A wet weather target never zeroes it, so nothing is written back.
        let env = FakeEnv::new();
        let mut lock = EnvLock::new(EnvTarget {
            time: None,
            weather: Some("rain".into()),
            disable_dof: false,
            ..EnvTarget::default()
        });
        assert!(lock.apply(&env));
        assert_eq!(env.wet.get(), [0.7f32.to_bits(), 0.55f32.to_bits()]);
        assert!(lock.restore(&env));
        assert!(!env.calls.borrow().contains(&"set_wetness"));
    }

    #[test]
    fn set_target_updates_mid_flight_and_restores_original_state() {
        let env = FakeEnv::new();
        let mut lock = EnvLock::new(target());
        assert!(lock.apply(&env));
        assert_eq!(env.clock.get(), (15, 0, 0));
        assert_eq!(env.weather.get().forced, 1);

        // Mid-flight transition via EnvState (hash weather + density + night clock).
        let night = EnvState {
            time: Some((22, 30)),
            weather: Some(WeatherTarget::Hash {
                hash: joaat_lower("rain"),
                dry: false,
            }),
            disable_dof: true,
            density: DensityTarget {
                pedestrian: Some(0.4),
                vehicle: Some(0.8),
            },
        };
        let next = EnvTarget::from_state(&night);
        assert!(next.any() && next.has_weather());
        lock.set_target(next.clone());
        assert_eq!(lock.target(), &next);
        assert!(lock.apply(&env));
        assert_eq!(env.clock.get(), (22, 30, 0));
        assert_eq!(env.weather.get().forced, 3);
        assert!(lock.weather_applied() && !lock.weather_failed());
        assert_eq!(*env.density_calls.borrow(), vec![(Some(0.4), Some(0.8))]);

        // Restore still puts back the pre-run original state (including wetness & DoF).
        assert!(lock.restore(&env));
        assert_eq!(env.clock.get(), (21, 47, 13));
        assert_eq!(env.weather.get(), WeatherState { prev: 2, next: 3, forced: -1, frozen: 0 });
        assert_eq!(env.wet.get(), [0.7f32.to_bits(), 0.55f32.to_bits()]);
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_1000, 2)));
    }
}
