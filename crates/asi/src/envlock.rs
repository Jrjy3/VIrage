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

    /// Converts this target back into a model [`EnvState`].
    pub fn to_env_state(&self) -> EnvState {
        let weather = if let Some(name) = &self.weather {
            Some(WeatherTarget::Name(name.clone()))
        } else {
            self.weather_override
                .map(|(hash, dry)| WeatherTarget::Hash { hash, dry })
        };
        EnvState {
            time: self.time,
            weather,
            disable_dof: self.disable_dof,
            density: self.density,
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

/// Full `CWeather` state mutated by `SET_WEATHER_TYPE` (`0x143E950F0`) and
/// `ClearOverride` (`0x142370E70`), verified in Ghidra against build 1.0.2.1.
/// Float fields are kept as raw 32-bit patterns so restore and readback are
/// bit-exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WeatherState {
    pub prev: u32,
    pub next: u32,
    /// `0x0AB4_6198`: `m_interp` (`f32` raw bits).
    pub interp: u32,
    /// `0x0AB4_61AC`: override flag written by `FUN_142371E60`.
    pub override_flag: u8,
    /// `0x0AB4_61B0`: transition target index (`-1` = idle; `FUN_142370EB0`).
    pub transition_target: i32,
    /// `0x0AB4_61B4`: transition duration (`f32` raw bits).
    pub transition_duration: u32,
    /// `0x0AB4_61B8`: transition remaining time (`f32` raw bits).
    pub transition_remaining: u32,
    /// `0x0AB4_61BC`: transition progress (`f32` raw bits).
    pub transition_progress: u32,
    /// `0x0AB4_61C0`: scheduled cycle duration (`f32` raw bits; `FUN_142370E20`).
    pub cycle_duration: u32,
    /// `0x0AB4_61C4`: transition flag (`FUN_142370EB0`).
    pub transition_flag: u8,
    /// `0x0AB4_61C5`: transition persist flag (`FUN_142370EB0`).
    pub transition_persist: u8,
    /// `0x0AB4_61C6`: scheduled cycle pending flag (`FUN_142370E20`).
    pub cycle_pending: u8,
    /// `0x0AB4_61C8`: next cycle timestamp (`FUN_142370E20`, `FUN_142371E60`).
    pub cycle_next_time: u32,
    pub forced: i32,
    pub frozen: u8,
    /// `0x0AB4_61E8`: `[blend_prev: u32, blend_next: u32]` (`u64::MAX` = idle; `FUN_142370940`).
    pub blend_pair: u64,
    /// `0x0AB4_61F0`: `[blend_interp: f32, blend_duration: f32]` (`FUN_142370940`).
    pub blend_timing: u64,
    /// `0x0AB4_61F8`: `blend_elapsed` (`f32` raw bits; `FUN_142370940`).
    pub blend_elapsed: u32,
}

impl WeatherState {
    /// Settled `CWeather` state with no active transition or blend (the exact
    /// transition/blend values left by `FUN_142370EB0(-1, 0, 1)` and
    /// `FUN_142370940()`).
    pub const fn idle(prev: u32, next: u32, forced: i32, frozen: u8) -> Self {
        Self {
            prev,
            next,
            interp: 0,
            override_flag: 0,
            transition_target: -1,
            transition_duration: 0,
            transition_remaining: 0,
            transition_progress: 0,
            cycle_duration: 0,
            transition_flag: 0,
            transition_persist: 1,
            cycle_pending: 0,
            cycle_next_time: 0,
            forced,
            frozen,
            blend_pair: u64::MAX,
            blend_timing: 0,
            blend_elapsed: 0,
        }
    }

    /// Whether no weather transition, pending cycle, or over-blend is currently active.
    pub const fn transition_idle(self) -> bool {
        self.transition_target == -1 && self.blend_pair == u64::MAX && self.cycle_pending == 0
    }
}

impl Default for WeatherState {
    fn default() -> Self {
        Self::idle(0, 0, -1, 0)
    }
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Saved {
    clock: Option<((i32, i32, i32), u8)>,
    weather: Option<WeatherState>,
    wetness: Option<[u32; 2]>,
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
    saved: Saved,
    applied: Applied,
    current_weather_applied: bool,
    weather_failed: bool,
    dof_missing: bool,
    density_unsupported: bool,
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
            saved: Saved::default(),
            applied: Applied::default(),
            current_weather_applied: false,
            weather_failed: false,
            dof_missing: false,
            density_unsupported: false,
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
        let mut done = true;
        if let Some((h, m)) = self.target.time {
            self.saved.clock.get_or_insert_with(|| (env.clock(), env.script_paused()));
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
                // Weather system not initialized yet: try again next tick
                // (never snapshot pre-init zero bytes from `.data`).
                done = false;
            } else {
                match env.find_weather(hash).filter(|&i| i < count) {
                    Some(idx) => {
                        // Snapshot weather lazily right before the first weather
                        // mutation (after CWeather::Init has populated live state).
                        let w = *self.saved.weather.get_or_insert_with(|| env.weather());
                        let cur = if self.applied.weather { env.weather() } else { w };
                        if cur.prev != idx
                            || cur.next != idx
                            || cur.forced != idx as i32
                            || !cur.transition_idle()
                        {
                            if self.dry {
                                self.saved.wetness.get_or_insert_with(|| env.wetness());
                            }
                            env.set_weather(hash, self.dry);
                            self.applied.dried |= self.dry;
                        }
                        env.set_weather_frozen(1);
                        self.applied.weather = true;
                        self.current_weather_applied = true;
                        let w = env.weather();
                        done &= w.prev == idx
                            && w.next == idx
                            && w.forced == idx as i32
                            && w.frozen == 1
                            && w.transition_idle();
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
        if self.target.density.any()
            && !env.set_density_this_frame(
                self.target.density.pedestrian,
                self.target.density.vehicle,
            )
            && !self.density_unsupported
        {
            self.density_unsupported = true;
            self.notes.push(
                "population density override is not supported by this backend and was not applied"
                    .into(),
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
        let mut ok = true;
        if self.applied.time
            && let Some((clock, script_paused)) = self.saved.clock
        {
            env.set_time(clock.0, clock.1, clock.2);
            env.mark_time_changed();
            env.set_script_paused(script_paused);
            ok &= env.clock() == clock && env.script_paused() == script_paused;
        }
        if self.applied.weather
            && let Some(weather) = self.saved.weather
        {
            env.clear_weather_override();
            env.write_weather(weather);
            ok &= env.weather() == weather;
        }
        if self.applied.dried
            && let Some(wetness) = self.saved.wetness
        {
            env.set_wetness(wetness);
            ok &= env.wetness() == wetness;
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
                types: ["extrasunny", "am_clear", "clouds", "rain", "am_fog"]
                    .iter()
                    .map(|n| joaat_lower(n))
                    .collect(),
                weather: Cell::new(WeatherState::idle(2, 3, -1, 0)),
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
            // Models the Ghidra-verified side effects of `FUN_143E950F0(hash, 1, 1, 0, 0.0, 0, dry)`:
            // `FUN_142370E20(1)` -> `FUN_142371E60(idx, 0)` -> `FUN_142370940()` + `FUN_142370EB0(-1, 0, 1)`.
            let mut w = self.weather.get();
            w.cycle_duration = 0;
            w.cycle_pending = 0;
            w.cycle_next_time = 0;
            w.blend_pair = u64::MAX;
            w.blend_timing = 0;
            w.blend_elapsed = 0;
            w.prev = i;
            w.next = i;
            w.forced = i as i32;
            w.transition_target = -1;
            w.transition_duration = 0;
            w.transition_remaining = 0;
            w.transition_progress = 0;
            w.transition_flag = 0;
            w.transition_persist = 1;
            w.override_flag = 0;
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
            // Models `FUN_142370E70`: clears forced, calls `FUN_142370EB0(-1, 0, 1)`,
            // clears frozen, calls `FUN_142370E20(0)` (keeping `cycle_next_time`).
            let mut w = self.weather.get();
            w.forced = -1;
            w.transition_target = -1;
            w.transition_duration = 0;
            w.transition_remaining = 0;
            w.transition_progress = 0;
            w.transition_flag = 0;
            w.transition_persist = 1;
            w.frozen = 0;
            w.cycle_duration = 0;
            w.cycle_pending = 0;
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
        assert_eq!(env.weather.get(), WeatherState::idle(1, 1, 1, 1));
        assert_eq!(env.wet.get(), [0, 0], "dry weather zeroes wetness");
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_1000, 0)));
        assert!(lock.weather_applied() && lock.time_applied());

        // A script moves the clock and the weather on: the next tick re-pins it.
        env.clock.set((15, 3, 30));
        env.weather.set(WeatherState::idle(1, 3, 1, 1));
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
        assert_eq!(env.weather.get(), WeatherState::idle(2, 3, -1, 0));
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
        assert_eq!(env.weather.get(), WeatherState::idle(2, 3, -1, 0));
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
        env.weather.set(WeatherState::idle(1, 1, 1, 0));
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
        assert_eq!(env.weather.get(), WeatherState::idle(2, 3, -1, 0));
        assert_eq!(env.wet.get(), [0.7f32.to_bits(), 0.55f32.to_bits()]);
        assert_eq!(env.dof.get(), Some((0x7FF0_0000_1000, 2)));
    }

    #[test]
    fn active_weather_transition_and_blend_are_cleared_during_run_and_restored_bit_exact() {
        let env = FakeEnv::new();
        // Simulate an in-flight transition + active over-blend + scheduled cycle + override flag.
        let active = WeatherState {
            prev: 2,
            next: 3,
            interp: 0.42f32.to_bits(),
            override_flag: 1,
            transition_target: 3,
            transition_duration: 120.0f32.to_bits(),
            transition_remaining: 48.5f32.to_bits(),
            transition_progress: 0.6f32.to_bits(),
            cycle_duration: 60.0f32.to_bits(),
            transition_flag: 1,
            transition_persist: 0,
            cycle_pending: 1,
            cycle_next_time: 0x0012_3456,
            forced: -1,
            frozen: 0,
            blend_pair: (3u64 << 32) | 2u64,
            blend_timing: (u64::from(60.0f32.to_bits()) << 32) | u64::from(0.42f32.to_bits()),
            blend_elapsed: 25.2f32.to_bits(),
        };
        env.weather.set(active);
        let mut lock = EnvLock::new(EnvTarget {
            time: Some((23, 30)),
            weather: Some("am_fog".into()),
            disable_dof: true,
            ..EnvTarget::default()
        });
        assert!(lock.apply(&env));
        let locked = env.weather.get();
        assert_eq!((locked.prev, locked.next, locked.forced, locked.frozen), (4, 4, 4, 1));
        assert!(locked.transition_idle());
        assert_eq!(locked.override_flag, 0);
        assert_eq!(locked.cycle_pending, 0);
        assert_eq!(locked.cycle_next_time, 0);

        // Restore puts back EVERY transition, cycle and blend field verbatim.
        assert!(lock.restore(&env));
        assert_eq!(env.weather.get(), active);
    }

    #[test]
    fn active_transition_is_re_cleared_even_if_prev_next_forced_already_match_target() {
        let env = FakeEnv::new();
        // Target index 1 ("am_clear") matches prev/next/forced, yet a transition is still active.
        let transitioning = WeatherState {
            transition_target: 3,
            transition_duration: 30.0f32.to_bits(),
            transition_remaining: 15.0f32.to_bits(),
            ..WeatherState::idle(1, 1, 1, 0)
        };
        env.weather.set(transitioning);
        let mut lock = EnvLock::new(target());
        assert!(lock.apply(&env));
        assert!(env.weather.get().transition_idle());
        assert!(env.calls.borrow().contains(&"set_weather"));
        assert!(lock.restore(&env));
        assert_eq!(env.weather.get(), transitioning);
    }

    #[test]
    fn unsupported_density_override_records_note_once() {
        struct NoDensityEnv(FakeEnv);
        impl EnvAccess for NoDensityEnv {
            fn clock(&self) -> (i32, i32, i32) { self.0.clock() }
            fn set_time(&self, h: i32, m: i32, s: i32) { self.0.set_time(h, m, s); }
            fn script_paused(&self) -> u8 { self.0.script_paused() }
            fn set_script_paused(&self, v: u8) { self.0.set_script_paused(v); }
            fn mark_time_changed(&self) { self.0.mark_time_changed(); }
            fn weather_count(&self) -> u32 { self.0.weather_count() }
            fn find_weather(&self, hash: u32) -> Option<u32> { self.0.find_weather(hash) }
            fn weather(&self) -> WeatherState { self.0.weather() }
            fn set_weather(&self, hash: u32, dry: bool) { self.0.set_weather(hash, dry); }
            fn set_weather_frozen(&self, v: u8) { self.0.set_weather_frozen(v); }
            fn clear_weather_override(&self) { self.0.clear_weather_override(); }
            fn write_weather(&self, w: WeatherState) { self.0.write_weather(w); }
            fn wetness(&self) -> [u32; 2] { self.0.wetness() }
            fn set_wetness(&self, w: [u32; 2]) { self.0.set_wetness(w); }
            fn dof_mode(&self) -> Option<(usize, i32)> { self.0.dof_mode() }
            fn set_dof_mode(&self, m: usize, mode: i32) -> bool { self.0.set_dof_mode(m, mode) }
        }
        let env = NoDensityEnv(FakeEnv::new());
        let mut lock = EnvLock::new(EnvTarget {
            density: DensityTarget { pedestrian: Some(0.2), vehicle: None },
            ..EnvTarget::default()
        });
        assert!(lock.apply(&env));
        assert!(lock.apply(&env));
        assert_eq!(lock.notes.len(), 1);
        assert!(lock.notes[0].contains("density"), "{}", lock.notes[0]);
    }

    #[test]
    fn weather_snapshot_waits_for_weather_init_and_first_weather_target() {
        // Case A: cold start before CWeather::Init (weather_count == 0, `.data` all zeroes).
        let mut env = FakeEnv::new();
        let real_types = std::mem::take(&mut env.types);
        env.weather.set(WeatherState {
            prev: 0,
            next: 0,
            interp: 0,
            override_flag: 0,
            transition_target: 0,
            transition_duration: 0,
            transition_remaining: 0,
            transition_progress: 0,
            cycle_duration: 0,
            transition_flag: 0,
            transition_persist: 0,
            cycle_pending: 0,
            cycle_next_time: 0,
            forced: 0,
            frozen: 0,
            blend_pair: 0,
            blend_timing: 0,
            blend_elapsed: 0,
        });
        let mut lock = EnvLock::new(target());
        assert!(!lock.apply(&env));

        // CWeather::Init populates types and sets unforced/idle sentinel fields (-1).
        let post_init = WeatherState::idle(2, 2, -1, 0);
        env.types = real_types;
        env.weather.set(post_init);
        assert!(lock.apply(&env));
        assert!(lock.restore(&env));
        assert_eq!(env.weather.get(), post_init);

        // Case B: mid-flight set_target snapshots weather right before the first weather change.
        let env2 = FakeEnv::new();
        env2.weather.set(WeatherState::idle(0, 0, -1, 0));
        let mut lock2 = EnvLock::new(EnvTarget {
            time: Some((12, 0)),
            weather: None,
            disable_dof: false,
            ..EnvTarget::default()
        });
        assert!(lock2.apply(&env2));
        // Weather drifts while unlocked before the mid-flight keyframe.
        let drifted = WeatherState::idle(3, 3, -1, 0);
        env2.weather.set(drifted);
        lock2.set_target(EnvTarget {
            time: Some((12, 0)),
            weather: Some("am_clear".into()),
            disable_dof: false,
            ..EnvTarget::default()
        });
        assert!(lock2.apply(&env2));
        assert!(lock2.restore(&env2));
        assert_eq!(env2.weather.get(), drifted);
    }
}
