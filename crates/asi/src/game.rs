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

use benchflight_model::math::{Vec3, build_basis, pack_world_pos, unpack_world_pos};

use crate::engine::CameraWrite;
use crate::envlock::{EnvAccess, WeatherState};
use crate::mem;
use crate::player::{PedState, PedWorld};
use crate::title::{self, cam_frame};

type SetCollisionFn = unsafe extern "C" fn(usize, u32, u32, u32);
type TeleportFn = unsafe extern "C" fn(usize, f32, f32, f32, u32, u32, u32, f32);
type SetTimeFn = unsafe extern "C" fn(i32, i32, i32);
type FindWeatherFn = unsafe extern "C" fn(u32) -> u32;
type SetWeatherFn = unsafe extern "C" fn(u32, u32, u32, u32, f32, u32, u32);
type ClearWeatherFn = unsafe extern "C" fn();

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
}

impl Title {
    /// # Safety
    /// `base` must be the image of build 1.0.2.1 with every site of
    /// [`crate::image::verify_build`] verified.
    pub unsafe fn new(base: usize) -> Self {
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

    /// `(component, element size)` of a ped component (ECS tables).
    fn ped_component(&self, index: usize, comp: usize) -> Option<(usize, u64)> {
        let stride = self.get::<u32>(title::PED_COMP_STRIDE) as usize;
        let map = self.get::<u64>(title::PED_COMP_MAP);
        let pools = self.get::<u64>(title::PED_COMP_POOLS);
        if index == title::HANDLE_INDEX_MASK as usize
            || !(1..=512).contains(&stride)
            || comp >= stride
            || !mem::ptr_ok_align(map, 2)
            || !mem::ptr_ok(pools)
        {
            return None;
        }
        let slot = mem::read_u16(map as usize + (index * stride + comp) * 2)?;
        if slot == 0xFFFF {
            return None;
        }
        let pool = pools as usize + comp * 16;
        let pool_base = mem::read_u64(pool)?;
        let elem = mem::read_u64(pool + 8)?;
        if !mem::ptr_ok_align(pool_base, 4) || !(1..=0x4_0000).contains(&elem) {
            return None;
        }
        let c = pool_base.checked_add(u64::from(slot).checked_mul(elem)?)?;
        mem::ptr_ok_align(c, 4).then_some((c as usize, elem))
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
                let (r, f, u) = build_basis(pose.forward);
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
        if let Some((veh, _)) = self.ped_component(index, title::PED_COMP_VEHICLE) {
            let seated = mem::read_u32(veh + title::PED_VEHICLE_FLAGS)? & title::PED_IN_VEHICLE_BIT != 0;
            if seated && mem::read_u64(veh + title::PED_VEHICLE_PTR).is_some_and(mem::ptr_ok) {
                return None;
            }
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
            forced: self.get(title::WEATHER_FORCED),
            frozen: self.get(title::WEATHER_FROZEN),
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
        self.put(title::WEATHER_PREV, w.prev);
        self.put(title::WEATHER_NEXT, w.next);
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
        let t = unsafe { Title::new(0x1_4000_0000) };
        let mut frame = [0xAAu8; cam_frame::SIZE];
        // Title flags: shallow DoF on, a pending cut, unrelated bit 0x100.
        frame[cam_frame::FLAGS..cam_frame::FLAGS + 2].copy_from_slice(&(0x0020u16 | 0x000C | 0x0100).to_le_bytes());
        let pos = Vec3::new(-432.0, 737.0, 5.5);
        let cam = CameraWrite {
            pose: Some(Pose {
                pos,
                forward: Vec3::new(0.0, -1.0, 0.0),
            }),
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
            fov_deg: None,
            cut: true,
            disable_dof: false,
        };
        // SAFETY: as above.
        unsafe { t.write_camera(frame2.as_mut_ptr(), &release) };
        assert_eq!(frame2[..0xA4], frame[..0xA4]);
        assert_eq!(u16::from_le_bytes([frame2[0xA4], frame2[0xA5]]), 0x0100 | 0x0001 | 0x000C);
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
}
