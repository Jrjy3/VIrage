//! Calling the game's script natives directly.
//!
//! Each native is a handler in the title's image taking the script VM's call context
//! (`args`, `ret`, `argc`, `retc`), as the VM's native-call opcode builds it. Handler
//! addresses and argument layouts come from ScriptHook VI's native table for this build
//! (natives/1794606036.json), credited to ScriptHook VI. In that layout an entity takes two
//! 8-byte cells and a vector takes two (x and y in the first, z in the second), as
//! arguments and as results; a float, int or bool takes one.
//!
//! Only call these on the game's script thread, during a tick (`script::wait` keeps the
//! flight there).

use std::sync::atomic::{AtomicUsize, Ordering};

#[repr(C)]
struct Context {
    args: *mut u64,
    ret: *mut u64,
    argc: u32,
    retc: u32,
}

type Handler = unsafe extern "C" fn(*mut Context);

static BASE: AtomicUsize = AtomicUsize::new(0);

pub fn set_base(base: usize) {
    BASE.store(base, Ordering::Release);
}

fn call(rva: usize, args: &mut [u64]) -> [u64; 4] {
    let mut ret = [0u64; 4];
    let mut context = Context {
        args: args.as_mut_ptr(),
        ret: ret.as_mut_ptr(),
        argc: args.len() as u32,
        retc: 3,
    };
    // SAFETY: the handler at `rva` takes this context (ScriptHook VI's table); callers run
    // on the script thread during a tick.
    unsafe {
        let handler: Handler = core::mem::transmute(BASE.load(Ordering::Acquire) + rva);
        handler(&mut context);
    }
    ret
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    pub const fn new(x: f32, y: f32, z: f32) -> Vec3 {
        Vec3 { x, y, z }
    }
    fn cells(self) -> [u64; 2] {
        [f(self.x) | (f(self.y) << 32), f(self.z)]
    }
    fn from_cells(cells: &[u64]) -> Vec3 {
        Vec3 {
            x: float(cells[0]),
            y: float(cells[0] >> 32),
            z: float(cells[1]),
        }
    }
}

/// A script entity reference: two cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entity(pub [u64; 2]);

impl Entity {
    pub fn exists(self) -> bool {
        self.0 != [0, 0]
    }
}

fn f(value: f32) -> u64 {
    value.to_bits() as u64
}
fn float(cell: u64) -> f32 {
    f32::from_bits(cell as u32)
}
fn b(value: bool) -> u64 {
    value as u64
}
fn i(value: i32) -> u64 {
    value as u32 as u64
}

macro_rules! args {
    ($($part:expr),* $(,)?) => {{
        let mut cells: Vec<u64> = Vec::new();
        $( cells.extend_from_slice(&$part); )*
        cells
    }};
}

pub mod player {
    use super::*;
    /// PLAYER_PED_ID.
    pub fn ped_id() -> Entity {
        let r = call(0x4504480, &mut []);
        Entity([r[0], r[1]])
    }
    /// IS_PLAYER_PLAYING(player).
    pub fn is_playing(player: i32) -> bool {
        call(0x4503310, &mut [i(player)])[0] as u8 != 0
    }
    /// GET_PLAYER_INDEX.
    pub fn index() -> i32 {
        call(0x4501320, &mut [])[0] as i32
    }
    /// START_PLAYER_TELEPORT(player, position, heading, keep vehicle, keep velocity, fade...).
    pub fn start_teleport(player: i32, position: Vec3, heading: f32) {
        call(
            0x4509330,
            &mut args![
                [i(player)],
                position.cells(),
                [f(heading), 0, 0, 0, 0, 0, 0]
            ],
        );
    }
}

pub mod entity {
    use super::*;
    /// GET_ENTITY_COORDS(entity, alive).
    pub fn coords(entity: Entity, alive: bool) -> Vec3 {
        Vec3::from_cells(&call(0x3C09D00, &mut args![entity.0, [b(alive)]]))
    }
    /// GET_ENTITY_HEADING, radians as the flight uses them (the C++ plugin passed it through).
    pub fn heading(entity: Entity) -> f32 {
        float(call(0x3C09ED0, &mut args![entity.0])[0])
    }
    pub fn freeze_position(entity: Entity, frozen: bool) {
        call(0x3C08A00, &mut args![entity.0, [b(frozen)]]);
    }
    pub fn set_visible(entity: Entity, visible: bool) {
        call(0x3C14F80, &mut args![entity.0, [b(visible)]]);
    }
    /// SET_ENTITY_COORDS(entity, position, xAxis, yAxis, zAxis, clearArea, heading).
    pub fn set_coords(entity: Entity, position: Vec3) {
        call(
            0x3C13760,
            &mut args![entity.0, position.cells(), [0, 0, 0, 0, f(-1.0)]],
        );
    }
    /// SET_ENTITY_COORDS_NO_OFFSET(entity, position, xAxis, yAxis, zAxis, heading).
    pub fn set_coords_no_offset(entity: Entity, position: Vec3) {
        call(
            0x3C136D0,
            &mut args![entity.0, position.cells(), [0, 0, 0, f(-1.0)]],
        );
    }
}

pub mod cam {
    use super::*;
    pub fn is_screen_faded_in() -> bool {
        call(0x3CD48C0, &mut [])[0] as u8 != 0
    }
    pub fn final_rendered_coord() -> Vec3 {
        Vec3::from_cells(&call(0x3CD2F10, &mut []))
    }
    /// GET_FINAL_RENDERED_CAM_ROT(order): radians.
    pub fn final_rendered_rot(order: i32) -> Vec3 {
        Vec3::from_cells(&call(0x3CD3090, &mut [i(order)]))
    }
    /// CREATE_CAMERA_WITH_PARAMS(name hash, position, rotation, fov, active, order).
    pub fn create_with_params(
        name: u32,
        position: Vec3,
        rotation: Vec3,
        fov: f32,
        active: bool,
        order: i32,
    ) -> i32 {
        call(
            0x3CCFEE0,
            &mut args![
                [name as u64],
                position.cells(),
                rotation.cells(),
                [f(fov), b(active), i(order)]
            ],
        )[0] as i32
    }
    pub fn set_coord(cam: i32, position: Vec3) {
        call(0x3CD6540, &mut args![[i(cam)], position.cells(), [0]]);
    }
    pub fn set_rot(cam: i32, rotation: Vec3, order: i32) {
        call(
            0x3CD67E0,
            &mut args![[i(cam)], rotation.cells(), [i(order), 0]],
        );
    }
    pub fn set_active(cam: i32, active: bool) {
        call(0x3CD64A0, &mut [i(cam), b(active)]);
    }
    /// RENDER_SCRIPT_CAMS(render, ease, ease time, ...), as the C++ plugin called it.
    pub fn render_script_cams(render: bool) {
        call(0x3CD5EE0, &mut [b(render), 0, 0, 1, 0, 0]);
    }
    pub fn destroy(cam: i32) {
        call(0x3CD00E0, &mut [i(cam), 0]);
    }
}

pub mod streaming {
    use super::*;
    pub fn set_focus_pos_and_vel(position: Vec3, velocity: Vec3) {
        call(0x446A220, &mut args![position.cells(), velocity.cells()]);
    }
    pub fn clear_focus() {
        call(0x445C750, &mut []);
    }
}

pub mod clock {
    use super::*;
    pub fn hours() -> i32 {
        call(0x3CD0E10, &mut [])[0] as i32
    }
    pub fn set_time(hour: i32, minute: i32, second: i32) {
        call(0x3CD69A0, &mut [i(hour), i(minute), i(second), 0]);
    }
}

pub mod misc {
    use super::*;
    /// SET_WEATHER_TYPE as the C++ plugin called it.
    pub fn set_weather_type(weather: u32) {
        call(0x3E920D0, &mut [weather as u64, 1, 1, 0, f(0.0), 0, 1]);
    }
    pub fn next_weather_type_hash_name() -> u32 {
        call(0x3E86810, &mut [])[0] as u32
    }
}

pub mod population {
    use super::*;
    pub fn set_ped_density_this_frame(multiplier: f32) {
        call(0x4BD8960, &mut [f(multiplier)]);
    }
    pub fn set_vehicle_density_this_frame(multiplier: f32) {
        call(0x4A92990, &mut [f(multiplier)]);
    }
}

/// For the route scout (`scout`).
pub mod scout {
    use super::*;
    pub fn height_above_ground(entity: Entity) -> f32 {
        float(call(0x3C09FB0, &mut args![entity.0, [0]])[0])
    }
    pub fn set_heading(entity: Entity, heading: f32) {
        call(0x3C13B80, &mut args![entity.0, [f(heading)]]);
    }
    pub fn set_collision(entity: Entity, collision: bool, physics: bool) {
        call(
            0x3C134D0,
            &mut args![entity.0, [b(collision), b(physics), 1]],
        );
    }
    pub fn set_velocity(entity: Entity, velocity: Vec3) {
        call(0x3C14F10, &mut args![entity.0, velocity.cells()]);
    }
    pub fn set_entity_gravity(entity: Entity, gravity: bool) {
        call(0x3C13B20, &mut args![entity.0, [b(gravity)]]);
    }
    pub fn set_ped_gravity(ped: Entity, gravity: bool) {
        call(0x4BD8F40, &mut args![ped.0, [b(gravity)]]);
    }
    pub fn is_in_any_vehicle(ped: Entity) -> bool {
        call(0x4BF5E90, &mut args![ped.0, [0, 0, 0]])[0] as u8 != 0
    }
    /// SET_CONTROL_VALUE_NEXT_FRAME(control, input, value).
    pub fn set_control_value(control: i32, input: u32, value: f32) {
        call(0x4BD5E70, &mut [i(control), input as u64, f(value)]);
    }
    pub fn vehicle_ped_is_using(ped: Entity) -> Entity {
        let r = call(0x4BF5050, &mut args![ped.0, [0]]);
        Entity([r[0], r[1]])
    }
    pub fn drive_wander(ped: Entity, vehicle: Entity, speed: f32, style: u32) {
        call(
            0x44C9430,
            &mut args![ped.0, vehicle.0, [f(speed), style as u64, 0]],
        );
    }
    pub fn drive_to_coord(ped: Entity, vehicle: Entity, to: Vec3, speed: f32, style: u32) {
        call(
            0x44C9120,
            &mut args![
                ped.0,
                vehicle.0,
                to.cells(),
                [f(speed), 1, 0, style as u64, f(20.0), f(-1.0)]
            ],
        );
    }
    pub fn set_cruise_speed(ped: Entity, speed: f32) {
        call(0x44C2D50, &mut args![ped.0, [f(speed)]]);
    }
    pub fn clear_tasks(ped: Entity) {
        call(0x44BD630, &mut args![ped.0, [0, 0]]);
    }
    pub fn is_waypoint_active() -> bool {
        call(0x44C0DE0, &mut [])[0] as u8 != 0
    }
    pub fn waypoint_coords() -> Vec3 {
        Vec3::from_cells(&call(0x44BE440, &mut []))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vector_round_trips_through_its_two_cells() {
        let v = Vec3::new(-1782.7, -1913.0, 5.5);
        assert_eq!(Vec3::from_cells(&v.cells()), v);
    }
}
