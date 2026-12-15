// SPDX-License-Identifier: GPL-3.0-or-later
//! The only place that touches title memory or calls title code.
//!
//! * `.data` globals of the verified image are read and written with
//!   volatile accesses (the image lives as long as the process; every
//!   global was checked to be committed and writable before use).
//! * Heap objects (player, components, DoF manager) are only read through
//!   `ReadProcessMemory` and written through `WriteProcessMemory`: a stale
//!   pointer fails instead of faulting.
//! * Title functions are called with every integer argument widened to 32
//!   bits (the upper register bits are then defined whatever the callee
//!   reads); they are called on the script thread only.

use benchflight_model::math::{Vec3, build_basis_roll, pack_world_pos, unpack_world_pos};

use crate::engine::CameraWrite;
use crate::envlock::{EnvAccess, WeatherState};
use crate::mem;
use crate::player::{PedState, PedWorld};
use crate::startup::{ScriptThread, ScriptThreads, ThreadScan};

/// Result of an ECS ped-component lookup: distinguishes a cleanly verified
/// absent slot (`0xFFFF`) from an unreadable/corrupt table so vehicle checks
/// fail closed instead of assuming on-foot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComponentLookup {
    Present(usize, u64),
    Absent,
    Unreadable,
}

/// Tri-state vehicle occupancy of the local player ped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehicleState {
    OnFoot,
    Seated,
    Unknown,
}

/// Evaluates vehicle occupancy from a ped-component lookup result and raw
/// vehicle-component flags read (testable offline without a game image).
fn classify_vehicle_state(lookup: ComponentLookup, read_flags: impl FnOnce(usize) -> Option<u32>) -> VehicleState {
    match lookup {
        ComponentLookup::Absent => VehicleState::OnFoot,
        ComponentLookup::Unreadable => VehicleState::Unknown,
        ComponentLookup::Present(veh, size) => {
            if size < (title::PED_VEHICLE_FLAGS + 4) as u64 {
                return VehicleState::Unknown;
            }
            let Some(flags) = read_flags(veh) else {
                return VehicleState::Unknown;
            };
            if flags & title::PED_IN_VEHICLE_BIT != 0 {
                VehicleState::Seated
            } else {
                VehicleState::OnFoot
            }
        }
    }
}
use crate::title::{self, cam_frame};

type SetCollisionFn = unsafe extern "C" fn(usize, u32, u32, u32);
type TeleportFn = unsafe extern "C" fn(usize, f32, f32, f32, u32, u32, u32, f32);
type SetTimeFn = unsafe extern "C" fn(i32, i32, i32);
type FindWeatherFn = unsafe extern "C" fn(u32) -> u32;
type SetWeatherFn = unsafe extern "C" fn(u32, u32, u32, u32, f32, u32, u32);
type ClearWeatherFn = unsafe extern "C" fn();
type FadedOutFn = unsafe extern "C" fn() -> u8;
type RenderScriptCamsFn = unsafe extern "C" fn(u32, u32, u32, u32, u32, u32);
type KillThreadFn = unsafe extern "C" fn(usize);

/// The entries of the start-up skip (`title::startup`).
struct StartupEntries {
    faded_out: FadedOutFn,
    render_script_cams: RenderScriptCamsFn,
}

/// Pause and presence flags read once per frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveFlags {
    pub sys_pause: u8,
    pub user_pause: u8,
    pub menu_pause: u8,
    pub frontend: u8,
    pub player: u64,
}

impl LiveFlags {
    /// The world is stopped by the user, a menu, the front end or a
    /// (non-streaming) system pause.
    pub fn paused(&self) -> bool {
        self.user_pause != 0 || self.menu_pause != 0 || self.frontend != 0 || self.sys_pause & title::SYS_PAUSE_HARD != 0
    }

    /// Ready to start a run: nothing paused, nothing streaming, a player.
    pub fn world_live(&self) -> bool {
        !self.paused() && self.sys_pause == 0 && mem::ptr_ok(self.player)
    }
}

pub struct Title {
    pub base: usize,
    set_collision: SetCollisionFn,
    teleport: TeleportFn,
    set_time: SetTimeFn,
    find_weather: FindWeatherFn,
    set_weather: SetWeatherFn,
    clear_weather: ClearWeatherFn,
    /// Only when every `title::startup` site and global checked out.
    startup: Option<StartupEntries>,
}

impl Title {
    /// # Safety
    /// `base` must be the image of build 1.0.2.1 with every site of
    /// [`crate::image::verify_build`] verified; `startup` only if
    /// [`crate::image::BuildCheck::startup_ready`] said so.
    pub unsafe fn new(base: usize, startup: bool) -> Self {
        // SAFETY: for every transmute below, the entry bytes of the function
        // were verified at `base` and the signature is its verified 1.0.2.1 ABI.
        unsafe {
            Self {
                base,
                set_collision: std::mem::transmute::<usize, SetCollisionFn>(base + title::SET_ENTITY_COLLISION.rva),
                teleport: std::mem::transmute::<usize, TeleportFn>(base + title::PED_TELEPORT.rva),
                set_time: std::mem::transmute::<usize, SetTimeFn>(base + title::CLOCK_SET_TIME.rva),
                find_weather: std::mem::transmute::<usize, FindWeatherFn>(base + title::WEATHER_FIND_TYPE.rva),
                set_weather: std::mem::transmute::<usize, SetWeatherFn>(base + title::WEATHER_SET_TYPE.rva),
                clear_weather: std::mem::transmute::<usize, ClearWeatherFn>(base + title::WEATHER_CLEAR_OVERRIDE.rva),
                startup: startup.then(|| StartupEntries {
                    faded_out: std::mem::transmute::<usize, FadedOutFn>(base + title::startup::FADED_OUT.rva),
                    render_script_cams: std::mem::transmute::<usize, RenderScriptCamsFn>(
                        base + title::startup::RENDER_SCRIPT_CAMS.rva,
                    ),
                }),
            }
        }
    }

    fn get<T: Copy>(&self, rva: usize) -> T {
        // SAFETY: verified `.data` global of the live image (see `new`).
        unsafe { ((self.base + rva) as *const T).read_volatile() }
    }

    fn put<T: Copy>(&self, rva: usize, v: T) {
        // SAFETY: verified writable `.data` global of the live image.
        unsafe { ((self.base + rva) as *mut T).write_volatile(v) }
    }

    /// The start-up sites checked out: the start-up scripts can be listed
    /// and ended.
    pub fn startup_available(&self) -> bool {
        self.startup.is_some()
    }

    pub fn live(&self) -> LiveFlags {
        LiveFlags {
            sys_pause: self.get(title::SYS_PAUSE),
            user_pause: self.get(title::USER_PAUSE),
            menu_pause: self.get(title::MENU_PAUSE),
            frontend: self.get(title::UI_FRONTEND),
            player: self.get(title::LOCAL_PLAYER),
        }
    }

    /// QPC stamp of the current engine frame (one writer, once per frame).
    pub fn engine_qpc(&self) -> u64 {
        self.get(title::ENGINE_FRAME_QPC)
    }

    /// Position of the local player entity (any state, also in a vehicle).
    pub fn player_position(&self) -> Option<Vec3> {
        let p = self.get::<u64>(title::LOCAL_PLAYER);
        if !mem::ptr_ok(p) {
            return None;
        }
        let pos = unpack_world_pos(mem::read_vec4(p as usize + title::ENTITY_POSITION)?);
        pos.is_finite().then_some(pos)
    }

    /// Looks up one ped component in the ECS tables, distinguishing an
    /// explicit absent slot (`0xFFFF`) from any read/bounds error.
    fn ped_component_lookup(&self, index: usize, comp: usize) -> ComponentLookup {
        let stride = self.get::<u32>(title::PED_COMP_STRIDE) as usize;
        let map = self.get::<u64>(title::PED_COMP_MAP);
        let pools = self.get::<u64>(title::PED_COMP_POOLS);
        if index == title::HANDLE_INDEX_MASK as usize
            || !(1..=512).contains(&stride)
            || comp >= stride
            || !mem::ptr_ok_align(map, 2)
            || !mem::ptr_ok(pools)
        {
            return ComponentLookup::Unreadable;
        }
        let Some(slot) = mem::read_u16(map as usize + (index * stride + comp) * 2) else {
            return ComponentLookup::Unreadable;
        };
        if slot == 0xFFFF {
            return ComponentLookup::Absent;
        }
        let pool = pools as usize + comp * 16;
        let Some(pool_base) = mem::read_u64(pool) else {
            return ComponentLookup::Unreadable;
        };
        let Some(elem) = mem::read_u64(pool + 8) else {
            return ComponentLookup::Unreadable;
        };
        if !mem::ptr_ok_align(pool_base, 4) || !(1..=0x4_0000).contains(&elem) {
            return ComponentLookup::Unreadable;
        }
        let Some(offset) = u64::from(slot).checked_mul(elem) else {
            return ComponentLookup::Unreadable;
        };
        let Some(c) = pool_base.checked_add(offset) else {
            return ComponentLookup::Unreadable;
        };
        if mem::ptr_ok_align(c, 4) {
            ComponentLookup::Present(c as usize, elem)
        } else {
            ComponentLookup::Unreadable
        }
    }

    /// `(component, element size)` of a ped component (ECS tables).
    fn ped_component(&self, index: usize, comp: usize) -> Option<(usize, u64)> {
        match self.ped_component_lookup(index, comp) {
            ComponentLookup::Present(c, elem) => Some((c, elem)),
            ComponentLookup::Absent | ComponentLookup::Unreadable => None,
        }
    }

    /// Writes the flight camera into the `camFrame` the title is about to
    /// commit (`rcx` of `CommitRenderedFrame`).
    ///
    /// # Safety
    /// `frame` must be the live `camFrame` passed to the hooked function.
    pub unsafe fn write_camera(&self, frame: *mut u8, cam: &CameraWrite) {
        use cam_frame as cf;
        // SAFETY: `frame` points to a 0xB0-byte camFrame owned by the caller
        // for the duration of the hooked call; every offset is < 0xB0.
        unsafe {
            let flags_ptr = frame.add(cf::FLAGS).cast::<u16>();
            let mut flags = flags_ptr.read_unaligned();
            if let Some(pose) = cam.pose {
                let (r, f, u) = build_basis_roll(pose.forward, cam.roll_rad);
                frame.add(cf::RIGHT).cast::<[f32; 4]>().write_unaligned([r.x, r.y, r.z, 0.0]);
                frame.add(cf::FORWARD).cast::<[f32; 4]>().write_unaligned([f.x, f.y, f.z, 0.0]);
                frame.add(cf::UP).cast::<[f32; 4]>().write_unaligned([u.x, u.y, u.z, 0.0]);
                frame.add(cf::POSITION).cast::<[f32; 4]>().write_unaligned(pack_world_pos(pose.pos));
                if let Some(fov) = cam.fov_deg {
                    frame.add(cf::FOV).cast::<f32>().write_unaligned(fov.clamp(1.0, 130.0));
                }
                flags |= cf::FLAG_FOCUS;
                if !cam.cut {
                    flags &= !cf::FLAG_CUT;
                }
            }
            if cam.cut {
                flags |= cf::FLAG_CUT;
            }
            if cam.disable_dof {
                frame.add(cf::DOF_BLOCK).cast::<[f32; 16]>().write_unaligned(cf::DOF_DEFAULTS);
                flags &= !cf::FLAG_SHALLOW_DOF;
            }
            flags_ptr.write_unaligned(flags);
        }
    }
}

impl PedWorld for Title {
    fn snapshot(&self) -> Option<PedState> {
        let p = self.get::<u64>(title::LOCAL_PLAYER);
        if !mem::ptr_ok(p) {
            return None;
        }
        let p = p as usize;
        if mem::read_u8(p + title::ENTITY_TYPE)? != title::ENTITY_TYPE_PED {
            return None;
        }
        let handle = mem::read_u32(p + title::ENTITY_HANDLE)?;
        let index = (handle & title::HANDLE_INDEX_MASK) as usize;
        if handle & title::HANDLE_TYPE_MASK != title::HANDLE_TYPE_PED {
            return None;
        }
        let veh_state = classify_vehicle_state(
            self.ped_component_lookup(index, title::PED_COMP_VEHICLE),
            |veh| mem::read_u32(veh + title::PED_VEHICLE_FLAGS),
        );
        if veh_state != VehicleState::OnFoot {
            return None;
        }
        let (phys, size) = self.ped_component(index, title::PED_COMP_PHYSICS)?;
        if size < title::PED_PHYSICS_MIN_SIZE {
            return None;
        }
        let flags = mem::read_u32(phys + title::PED_PHYSICS_FLAGS)?;
        let pos = unpack_world_pos(mem::read_vec4(p + title::ENTITY_POSITION)?);
        // The player pointer must not have changed while we read.
        (pos.is_finite() && self.get::<u64>(title::LOCAL_PLAYER) == p as u64).then_some(PedState {
            ped: p,
            handle,
            pos,
            collision_bits: (flags >> 21) & 3,
        })
    }

    fn position(&self) -> Option<Vec3> {
        self.player_position()
    }

    fn set_collision(&self, ped: &PedState, enabled: bool) {
        // SAFETY: script thread, on-foot player checked by `snapshot` in the
        // same tick; verified 1.0.2.1 entry and ABI.
        unsafe { (self.set_collision)(ped.ped, u32::from(enabled), 1, 1) };
    }

    fn place(&self, ped: &PedState, pos: Vec3) {
        // SAFETY: as above. Ped arm of the teleport dispatcher: xyz in
        // xmm1..3, no area clear, keep vehicle state, heading FLT_MAX = keep.
        unsafe { (self.teleport)(ped.ped, pos.x, pos.y, pos.z, 0, 0, 1, f32::MAX) };
    }
}

impl ScriptThreads for Title {
    fn player_present(&self) -> bool {
        mem::ptr_ok(self.get::<u64>(title::LOCAL_PLAYER))
    }

    fn screen_faded_out(&self) -> bool {
        // Without the verified fade check the screen counts as faded out:
        // nothing is ended.
        let Some(s) = &self.startup else { return true };
        // SAFETY: script thread; verified thunk and body of the fade check
        // (no argument, the answer in al).
        unsafe { (s.faded_out)() != 0 }
    }

    fn threads(&self) -> ThreadScan {
        use title::startup as st;
        if self.startup.is_none() {
            return ThreadScan::Unavailable;
        }
        let count = self.get::<u16>(st::THREAD_COUNT);
        let array = self.get::<u64>(st::THREADS);
        if count == 0 || count > st::MAX_THREADS || !mem::ptr_ok(array) {
            return ThreadScan::Unavailable;
        }
        let mut list = Vec::with_capacity(usize::from(count));
        let mut incomplete = false;
        for i in 0..usize::from(count) {
            let Some(t) = mem::read_u64(array as usize + i * 8) else {
                incomplete = true;
                continue;
            };
            if !mem::ptr_ok(t) {
                incomplete = true;
                continue;
            }
            let t = t as usize;
            let (Some(id), Some(state), Some(name_hash)) = (
                mem::read_u32(t + st::THREAD_ID),
                mem::read_u8(t + st::THREAD_STATE),
                mem::read_u32(t + st::THREAD_NAME_HASH),
            ) else {
                incomplete = true;
                continue;
            };
            list.push(ScriptThread {
                addr: t,
                id,
                state,
                name_hash,
            });
        }
        if incomplete {
            ThreadScan::Partial(list)
        } else {
            ThreadScan::Complete(list)
        }
    }

    fn kill(&self, t: &ScriptThread) -> Option<u8> {
        use title::startup as st;
        self.startup.as_ref()?;
        // Still the thread read this tick: same id and script, not ended.
        let same = mem::read_u32(t.addr + st::THREAD_ID)? == t.id
            && mem::read_u32(t.addr + st::THREAD_NAME_HASH)? == t.name_hash
            && mem::read_u8(t.addr + st::THREAD_STATE)? < st::STATE_ENDED;
        let vtable = mem::read_u64(t.addr)? as usize;
        let slot = vtable.checked_add(st::KILL_SLOT)?;
        let slot_end = slot.checked_add(size_of::<usize>())?;
        let rdata_start = self.base.checked_add(title::RDATA.0)?;
        let rdata_end = self.base.checked_add(title::RDATA.1)?;
        let text_start = self.base.checked_add(title::TEXT.0)?;
        let text_end = self.base.checked_add(title::TEXT.1)?;
        if !same || !vtable.is_multiple_of(8) || vtable < rdata_start || slot_end > rdata_end {
            return None;
        }
        let entry = mem::read_u64(slot)? as usize;
        if !(text_start..text_end).contains(&entry) {
            return None;
        }
        // SAFETY: script thread, between two scheduler ticks. `entry` is the
        // kill entry of this thread's own vtable (the vtable in the image's
        // .rdata, the entry in its .text), the call the title makes for every
        // thread in `title::startup::KILL_ALL`, with rcx = the thread.
        unsafe { std::mem::transmute::<usize, KillThreadFn>(entry)(t.addr) };
        mem::read_u8(t.addr + st::THREAD_STATE)
    }

    fn stop_script_cams(&self) {
        let Some(s) = &self.startup else { return };
        // RENDER_SCRIPT_CAMS writes into the director without a null check.
        if !mem::ptr_ok(self.get::<u64>(title::startup::CAM_DIRECTOR)) {
            return;
        }
        // SAFETY: script thread; verified entry and six-argument ABI (see
        // `title::startup::RENDER_SCRIPT_CAMS`), the director exists:
        // render off, no ease, the reference's arguments.
        unsafe { (s.render_script_cams)(0, 0, 0, 1, 0, 0) };
    }
}
impl EnvAccess for Title {
    fn clock(&self) -> (i32, i32, i32) {
        (
            self.get(title::CLOCK_HMS),
            self.get(title::CLOCK_HMS + 4),
            self.get(title::CLOCK_HMS + 8),
        )
    }
    fn set_time(&self, h: i32, m: i32, s: i32) {
        // SAFETY: script thread; verified CClock::SetTime entry and ABI.
        unsafe { (self.set_time)(h, m, s) };
    }
    fn script_paused(&self) -> u8 {
        self.get(title::CLOCK_SCRIPT_PAUSED)
    }
    fn set_script_paused(&self, v: u8) {
        self.put(title::CLOCK_SCRIPT_PAUSED, v);
    }
    fn mark_time_changed(&self) {
        self.put(title::CLOCK_TIME_CHANGED, 1u8);
    }
    fn weather_count(&self) -> u32 {
        self.get(title::WEATHER_NUM_TYPES)
    }
    fn find_weather(&self, hash: u32) -> Option<u32> {
        // SAFETY: script thread; verified CWeather::FindTypeIndex.
        let idx = unsafe { (self.find_weather)(hash) };
        (idx < self.weather_count()).then_some(idx)
    }
    fn weather(&self) -> WeatherState {
        WeatherState {
            prev: self.get(title::WEATHER_PREV),
            next: self.get(title::WEATHER_NEXT),
            interp: self.get(title::WEATHER_INTERP),
            override_flag: self.get(title::WEATHER_OVERRIDE_FLAG),
            transition_target: self.get(title::WEATHER_TRANSITION_TARGET),
            transition_duration: self.get(title::WEATHER_TRANSITION_DURATION),
            transition_remaining: self.get(title::WEATHER_TRANSITION_REMAINING),
            transition_progress: self.get(title::WEATHER_TRANSITION_PROGRESS),
            cycle_duration: self.get(title::WEATHER_CYCLE_DURATION),
            transition_flag: self.get(title::WEATHER_TRANSITION_FLAG),
            transition_persist: self.get(title::WEATHER_TRANSITION_PERSIST),
            cycle_pending: self.get(title::WEATHER_CYCLE_PENDING),
            cycle_next_time: self.get(title::WEATHER_CYCLE_NEXT_TIME),
            forced: self.get(title::WEATHER_FORCED),
            frozen: self.get(title::WEATHER_FROZEN),
            blend_pair: self.get(title::WEATHER_BLEND_PAIR),
            blend_timing: self.get(title::WEATHER_BLEND_TIMING),
            blend_elapsed: self.get(title::WEATHER_BLEND_ELAPSED),
        }
    }
    fn set_weather(&self, hash: u32, dry: bool) {
        // SAFETY: script thread; verified SET_WEATHER_TYPE implementation:
        // (hash, persist 1, now 1, blend 0, 0.0 s, 0, dry).
        unsafe { (self.set_weather)(hash, 1, 1, 0, 0.0, 0, u32::from(dry)) };
    }
    fn set_weather_frozen(&self, v: u8) {
        self.put(title::WEATHER_FROZEN, v);
    }
    fn clear_weather_override(&self) {
        // SAFETY: script thread; verified CWeather::ClearOverride.
        unsafe { (self.clear_weather)() };
    }
    fn write_weather(&self, w: WeatherState) {
        // Write durations/timings before transition_target/blend_pair, and
        // unfreeze last so no intermediate state ever exposes a zero divisor
        // with an active target/pair.
        self.put(title::WEATHER_PREV, w.prev);
        self.put(title::WEATHER_NEXT, w.next);
        self.put(title::WEATHER_INTERP, w.interp);
        self.put(title::WEATHER_OVERRIDE_FLAG, w.override_flag);
        self.put(title::WEATHER_TRANSITION_DURATION, w.transition_duration);
        self.put(title::WEATHER_TRANSITION_REMAINING, w.transition_remaining);
        self.put(title::WEATHER_TRANSITION_PROGRESS, w.transition_progress);
        self.put(title::WEATHER_CYCLE_DURATION, w.cycle_duration);
        self.put(title::WEATHER_TRANSITION_FLAG, w.transition_flag);
        self.put(title::WEATHER_TRANSITION_PERSIST, w.transition_persist);
        self.put(title::WEATHER_CYCLE_PENDING, w.cycle_pending);
        self.put(title::WEATHER_CYCLE_NEXT_TIME, w.cycle_next_time);
        self.put(title::WEATHER_BLEND_TIMING, w.blend_timing);
        self.put(title::WEATHER_BLEND_ELAPSED, w.blend_elapsed);
        self.put(title::WEATHER_TRANSITION_TARGET, w.transition_target);
        self.put(title::WEATHER_BLEND_PAIR, w.blend_pair);
        self.put(title::WEATHER_FORCED, w.forced);
        self.put(title::WEATHER_FROZEN, w.frozen);
    }
    fn wetness(&self) -> [u32; 2] {
        [self.get(title::WEATHER_WET_A), self.get(title::WEATHER_WET_B)]
    }
    fn set_wetness(&self, w: [u32; 2]) {
        self.put(title::WEATHER_WET_A, w[0]);
        self.put(title::WEATHER_WET_B, w[1]);
    }
    fn dof_mode(&self) -> Option<(usize, i32)> {
        let mgr = self.get::<u64>(title::DOF_MANAGER);
        if !mem::ptr_ok(mgr) {
            return None;
        }
        let mode = mem::read_u32(mgr as usize + title::DOF_MODE_OFFSET)? as i32;
        Some((mgr as usize, mode))
    }
    fn set_dof_mode(&self, manager: usize, mode: i32) -> bool {
        mem::write_bytes(manager + title::DOF_MODE_OFFSET, &mode.to_le_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Pose;

    #[test]
    fn camera_frame_gets_pose_fov_flags_and_dof_defaults() {
        // `write_camera` neither reads globals nor calls title functions, so
        // any base works here (the function pointers are never called).
        // SAFETY: see above; no function pointer of `t` is invoked.
        let t = unsafe { Title::new(0x1_4000_0000, false) };
        let mut frame = [0xAAu8; cam_frame::SIZE];
        // Title flags: shallow DoF on, a pending cut, unrelated bit 0x100.
        frame[cam_frame::FLAGS..cam_frame::FLAGS + 2].copy_from_slice(&(0x0020u16 | 0x000C | 0x0100).to_le_bytes());
        let pos = Vec3::new(-432.0, 737.0, 5.5);
        let cam = CameraWrite {
            pose: Some(Pose {
                pos,
                forward: Vec3::new(0.0, -1.0, 0.0),
            }),
            roll_rad: 0.0,
            fov_deg: Some(58.0),
            cut: false,
            disable_dof: true,
        };
        // SAFETY: a full-size local camFrame.
        unsafe { t.write_camera(frame.as_mut_ptr(), &cam) };
        let f32_at = |o: usize| f32::from_le_bytes(frame[o..o + 4].try_into().unwrap());
        assert_eq!(f32_at(cam_frame::FOV), 58.0);
        assert_eq!([f32_at(0x10), f32_at(0x14), f32_at(0x18), f32_at(0x1C)], [0.0, -1.0, 0.0, 0.0]);
        let packed: [f32; 4] = std::array::from_fn(|i| f32_at(cam_frame::POSITION + i * 4));
        assert_eq!(unpack_world_pos(packed), pos);
        assert_eq!(f32_at(0x60), 1.5);
        assert_eq!(f32_at(0x68), 1.0e8);
        assert_eq!(f32_at(0x70), 1.0);
        assert!((0x74..0xA0).step_by(4).all(|o| f32_at(o) == 0.0));
        let flags = u16::from_le_bytes([frame[0xA4], frame[0xA5]]);
        assert_eq!(flags, 0x0100 | cam_frame::FLAG_FOCUS, "cut and shallow DoF cleared, focus set");
        assert_eq!(&frame[0xA6..], &[0xAA; 10], "nothing written past the flags");

        // Release frame: pose untouched, only the cut flag.
        let mut frame2 = frame;
        let release = CameraWrite {
            pose: None,
            roll_rad: 0.0,
            fov_deg: None,
            cut: true,
            disable_dof: false,
        };
        // SAFETY: as above.
        unsafe { t.write_camera(frame2.as_mut_ptr(), &release) };
        assert_eq!(frame2[..0xA4], frame[..0xA4]);
        assert_eq!(u16::from_le_bytes([frame2[0xA4], frame2[0xA5]]), 0x0100 | 0x0001 | 0x000C);

        // Non-zero roll rotates Right and Up around Forward (`+pi/2` looking +Y: Right -> -Z, Up -> +X).
        let mut rolled = [0u8; cam_frame::SIZE];
        let banked = CameraWrite {
            pose: Some(Pose {
                pos: Vec3::new(0.0, 0.0, 10.0),
                forward: Vec3::new(0.0, 1.0, 0.0),
            }),
            roll_rad: std::f32::consts::FRAC_PI_2,
            fov_deg: None,
            cut: false,
            disable_dof: false,
        };
        // SAFETY: a full-size local camFrame.
        unsafe { t.write_camera(rolled.as_mut_ptr(), &banked) };
        let rf32 = |o: usize| f32::from_le_bytes(rolled[o..o + 4].try_into().unwrap());
        let right = Vec3::new(rf32(cam_frame::RIGHT), rf32(cam_frame::RIGHT + 4), rf32(cam_frame::RIGHT + 8));
        let fwd = Vec3::new(rf32(cam_frame::FORWARD), rf32(cam_frame::FORWARD + 4), rf32(cam_frame::FORWARD + 8));
        let up = Vec3::new(rf32(cam_frame::UP), rf32(cam_frame::UP + 4), rf32(cam_frame::UP + 8));
        assert!(right.dist(Vec3::new(0.0, 0.0, -1.0)) < 1e-5, "{right:?}");
        assert!(fwd.dist(Vec3::new(0.0, 1.0, 0.0)) < 1e-5, "{fwd:?}");
        assert!(up.dist(Vec3::new(1.0, 0.0, 0.0)) < 1e-5, "{up:?}");
    }

    #[test]
    fn live_flags_distinguish_streaming_from_hard_pauses() {
        let mut l = LiveFlags {
            player: 0x2_0000_0000,
            ..LiveFlags::default()
        };
        assert!(l.world_live() && !l.paused());
        l.sys_pause = 0x02;
        assert!(!l.paused() && !l.world_live(), "streaming: not paused, but not ready to start");
        l.sys_pause = 0x01;
        assert!(l.paused());
        l = LiveFlags {
            player: 0x2_0000_0000,
            menu_pause: 1,
            ..LiveFlags::default()
        };
        assert!(l.paused());
        l = LiveFlags::default();
        assert!(!l.world_live(), "no player");
    }

    /// The start-up access of the real `Title` over a synthetic image in this
    /// process: the thread list globals, thread objects on the heap, a kill
    /// entry in `.text` reached through a vtable in `.rdata`, and the fade
    /// check and the script camera switch as tiny functions at their RVAs,
    /// all called through the very function pointer types of `Title`.
    #[test]
    fn start_up_scripts_are_read_and_ended_through_the_titles_own_entries() {
        use crate::startup::{self, CAMS_AGAIN_TICKS, CLEAN_TICKS, ScriptThreads, StartupSkip};
        use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
        use title::startup as st;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
        };
        const PAGE: usize = 0x1000;
        static FADED: AtomicU8 = AtomicU8::new(1);
        // Calls of the camera switch: count, its fourth and its first argument.
        static CAMS: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(7)];
        let size = title::PE_SIZE_OF_IMAGE as usize;
        // SAFETY: a plain reservation of free address space (kept for the
        // rest of the test process).
        let base = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let commit = |addr: usize, len: usize| {
            let start = addr & !(PAGE - 1);
            let end = (addr + len + PAGE - 1) & !(PAGE - 1);
            // SAFETY: inside our own reservation.
            assert!(!unsafe { VirtualAlloc(start as _, end - start, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        };
        for (rva, width) in st::GLOBALS.into_iter().chain([(title::LOCAL_PLAYER, 8)]) {
            commit(base + rva, width);
        }
        let mov_rax = |p: usize| [&[0x48u8, 0xB8][..], &(p as u64).to_le_bytes()].concat();
        // mov rax,&FADED; mov al,[rax]; ret
        let fade = [mov_rax(FADED.as_ptr() as usize), vec![0x8A, 0x00, 0xC3]].concat();
        // mov rax,&CAMS; inc dword [rax]; mov [rax+8],ecx; mov [rax+4],r9d; ret
        let cams = [
            mov_rax(CAMS.as_ptr() as usize),
            vec![0xFF, 0x00, 0x89, 0x48, 0x08, 0x44, 0x89, 0x48, 0x04, 0xC3],
        ]
        .concat();
        // mov byte [rcx+0x344],5; ret
        let kill_rva = title::TEXT.0 + 0x100;
        let kill = vec![0xC6, 0x81, 0x44, 0x03, 0x00, 0x00, st::STATE_ENDED, 0xC3];
        let code = [(st::FADED_OUT.rva, fade), (st::RENDER_SCRIPT_CAMS.rva, cams), (kill_rva, kill)];
        for (rva, bytes) in &code {
            commit(base + rva, bytes.len());
            // SAFETY: committed read-write just above.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + rva) as *mut u8, bytes.len()) };
            let mut old = 0;
            // SAFETY: committed pages of our reservation.
            let ok = unsafe { VirtualProtect(((base + rva) & !(PAGE - 1)) as _, PAGE, PAGE_EXECUTE_READ, &mut old) };
            assert_ne!(ok, 0);
        }
        // A vtable in .rdata whose kill slot holds the kill entry, and one on
        // the heap (not the title's).
        let vtable = base + title::RDATA.0 + 0x200;
        commit(vtable, 0x60);
        // SAFETY: committed read-write, 8-aligned.
        unsafe { ((vtable + st::KILL_SLOT) as *mut u64).write((base + kill_rva) as u64) };
        let foreign = Box::new([(base + kill_rva) as u64; 16]);
        let object = |vt: usize, id: u32, state: u8, hash: u32| {
            let mut b = Box::new([0u64; 0x80]);
            let p = b.as_mut_ptr().cast::<u8>();
            // SAFETY: every offset lies inside the 0x400-byte object.
            unsafe {
                p.cast::<u64>().write(vt as u64);
                p.add(st::THREAD_NAME_HASH).cast::<u32>().write_unaligned(hash);
                p.add(st::THREAD_STATE).write(state);
                p.add(st::THREAD_ID).cast::<u32>().write_unaligned(id);
            }
            b
        };
        let objects = [
            object(vtable, 1, 2, startup::joaat("main")),
            object(vtable, 6, 2, st::STORY000),
            object(vtable, 0, 0, 0),
            object(vtable, 25, 2, st::INTRO_COMPANION),
            object(foreign.as_ptr() as usize, 30, 2, st::STORY000),
        ];
        let array: Vec<u64> = objects.iter().map(|o| o.as_ptr() as u64).collect();
        let put = |rva: usize, v: u64, width: usize| {
            // SAFETY: committed read-write globals of the synthetic image.
            unsafe {
                match width {
                    2 => ((base + rva) as *mut u16).write(v as u16),
                    _ => ((base + rva) as *mut u64).write(v),
                }
            }
        };
        put(st::THREADS, array.as_ptr() as u64, 8);
        put(st::THREAD_COUNT, array.len() as u64, 2);
        // SAFETY: the code and globals this test placed at their RVAs.
        let t = unsafe { Title::new(base, true) };
        let state = |i: usize| {
            // SAFETY: inside the object.
            unsafe { objects[i].as_ptr().cast::<u8>().add(st::THREAD_STATE).read() }
        };

        // Player and fade check.
        assert!(!t.player_present());
        put(title::LOCAL_PLAYER, 0x7FF6_1234_0000, 8);
        assert!(t.player_present());
        assert!(t.screen_faded_out());
        FADED.store(0, Ordering::SeqCst);
        assert!(!t.screen_faded_out());
        // The list, as the title holds it.
        let ThreadScan::Complete(list) = t.threads() else {
            panic!("expected complete thread list");
        };
        assert_eq!(list.len(), 5);
        assert_eq!((list[1].id, list[1].state, list[1].name_hash), (6, 2, st::STORY000));
        assert_eq!(list[1].addr, objects[1].as_ptr() as usize);
        assert_eq!((list[2].id, list[3].id), (0, 25));
        // Never through a vtable outside .rdata, never on a stale read.
        assert_eq!(t.kill(&list[4]), None);
        assert_eq!(state(4), 2);
        let stale = crate::startup::ScriptThread { id: 99, ..list[1] };
        assert_eq!(t.kill(&stale), None);
        assert_eq!(state(1), 2);
        // No director: the camera switch is not called.
        t.stop_script_cams();
        assert_eq!(CAMS[0].load(Ordering::SeqCst), 0);
        // A run of the skip over the real access (without the foreign one).
        put(st::THREAD_COUNT, 4, 2);
        put(st::CAM_DIRECTOR, 0x7FF6_5678_0000, 8);
        FADED.store(1, Ordering::SeqCst);
        let mut skip = StartupSkip::default();
        assert!(skip.tick(&t).is_empty(), "faded out: nothing happens");
        FADED.store(0, Ordering::SeqCst);
        let mut ticks = 0;
        while skip.outcome().is_none() {
            skip.tick(&t);
            ticks += 1;
            assert!(ticks <= 100);
        }
        assert_eq!(ticks, 1 + CAMS_AGAIN_TICKS + CLEAN_TICKS);
        assert_eq!([state(0), state(1), state(2), state(3)], [2, st::STATE_ENDED, 0, st::STATE_ENDED]);
        assert_eq!(skip.outcome().unwrap().ended, ["story000", "script 0x72E73A29"]);
        // An ended thread is never called again.
        let ThreadScan::Complete(after_list) = t.threads() else {
            panic!("expected complete thread list");
        };
        assert_eq!(t.kill(&after_list[1]), None);
        // Twice, with the reference's arguments (render 0, fourth 1).
        let cams: Vec<u32> = CAMS.iter().map(|c| c.load(Ordering::SeqCst)).collect();
        assert_eq!(cams, [2, 1, 0]);
        // Corrupting one slot turns the scan into Partial rather than silently dropping it.
        let mut bad_array = array.clone();
        bad_array[2] = 0;
        put(st::THREADS, bad_array.as_ptr() as u64, 8);
        assert!(matches!(t.threads(), ThreadScan::Partial(ref v) if v.len() == 3));
        drop(foreign);
    }

    #[test]
    fn vehicle_state_is_tri_state_and_fails_closed() {
        assert_eq!(classify_vehicle_state(ComponentLookup::Absent, |_| panic!()), VehicleState::OnFoot);
        assert_eq!(
            classify_vehicle_state(ComponentLookup::Unreadable, |_| panic!()),
            VehicleState::Unknown
        );
        assert_eq!(
            classify_vehicle_state(ComponentLookup::Present(0x1000, 8), |_| Some(0)),
            VehicleState::Unknown
        );
        assert_eq!(
            classify_vehicle_state(ComponentLookup::Present(0x1000, 0x900), |_| None),
            VehicleState::Unknown
        );
        assert_eq!(
            classify_vehicle_state(ComponentLookup::Present(0x1000, 0x900), |_| Some(title::PED_IN_VEHICLE_BIT)),
            VehicleState::Seated
        );
        assert_eq!(
            classify_vehicle_state(ComponentLookup::Present(0x1000, 0x900), |_| Some(0)),
            VehicleState::OnFoot
        );
    }
}
