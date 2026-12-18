// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything BenchFlight knows about title build 1.0.2.1
//! (`game_scarlett_master.exe`, SHA-256 `e95020b2...a08993`, preferred image
//! base `0x140000000`). Single source of truth: every RVA, prologue and
//! struct offset below was checked byte for byte in Ghidra (see
//! `docs/ARCHITECTURE.md`, section "Binary verification").
//!
//! RVAs are relative to the image base, which differs between ports.

pub(crate) mod direct;

/// One verified code location: RVA plus the exact bytes expected there.
#[derive(Clone, Copy, Debug)]
pub struct CodeSite {
    pub name: &'static str,
    pub rva: usize,
    pub bytes: &'static [u8],
}

pub const PREFERRED_BASE: usize = 0x1_4000_0000;

// ---- PE identity (headers at 0x140000000, e_lfanew = 0x78) ----
pub const PE_MACHINE_AMD64: u16 = 0x8664;
pub const PE_TIMESTAMP: u32 = 0x6AF7_83D4;
pub const PE_SIZE_OF_IMAGE: u32 = 0x0B06_D000;
/// `AddressOfEntryPoint` of build 1.0.2.1 (`mainCRTStartup`).
pub const ENTRY_POINT_RVA: usize = PE_ENTRY_RVA as usize;
/// First bytes at the entry point: `sub rsp, 0x28; call rel32`. Only these 5
/// bytes are ever replaced by the one-shot entry gate (#68).
pub const ENTRY_POINT_BYTES: [u8; 5] = [0x48, 0x83, 0xEC, 0x28, 0xE8];
pub const PE_CHECKSUM: u32 = 0x072A_A97F;
pub const PE_ENTRY_RVA: u32 = 0x056A_1EC8;
pub const BUILD_NAME: &str = "1.0.2.1";
/// SHA-256 of the analysed `game_scarlett_master.exe` (the file of the
/// Ghidra database). Not checked at run time: a port maps the image itself,
/// and the build check verifies the PE identity and every code site byte
/// for byte instead. It names the binary every RVA here was taken from.
pub const TITLE_SHA256: &str = "e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993";
/// `.text` `[start, end)` (VirtualAddress, VirtualSize 0x05F3F966).
pub const TEXT: (usize, usize) = (0x0000_1000, 0x05F4_0966);
/// `.rdata` `[start, end)` (VirtualAddress `0x05F4_1000`, VirtualSize
/// `0x008A_0C0C`, read only; the vtables the settings reader and script
/// thread kill guard compare against).
pub const RDATA: (usize, usize) = (0x05F4_1000, 0x067E_1C0C);
/// `.data` `[start, end)` (VirtualAddress 0x067E2000, VirtualSize 0x043EC398, RW).
pub const DATA: (usize, usize) = (0x067E_2000, 0x0ABC_E398);

// ---- Hooked functions (entry detours) ----

/// `camManager::CommitRenderedFrame(camFrame*)` (`FUN_140F51CB0`):
/// `push rsi; push rdi; sub rsp, 0xF8`.
pub const COMMIT_RENDERED_FRAME: CodeSite = CodeSite {
    name: "camManager::CommitRenderedFrame",
    rva: 0x00F5_1CB0,
    bytes: &[0x56, 0x57, 0x48, 0x81, 0xEC, 0xF8, 0x00, 0x00, 0x00],
};

/// `scrThread::UpdateAll` (`FUN_143DEC110`, called by `CTheScripts::Update`
/// at `0x1429ED097`): `push r15; push r14; push rsi; push rdi; push rbx;
/// sub rsp, 0xA0`. Main thread, between script scheduler ticks.
pub const SCR_THREAD_UPDATE_ALL: CodeSite = CodeSite {
    name: "scrThread::UpdateAll",
    rva: 0x03DE_C110,
    bytes: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xA0, 0x00, 0x00, 0x00],
};

// ---- Called title functions (never hooked; entry bytes verified) ----

/// `FUN_1420833E0(CEntity*, u8 enable, u8, u32)`: entity collision on/off;
/// for a ped it updates bits 21/22 of physics component `+0x234`.
pub const SET_ENTITY_COLLISION: CodeSite = CodeSite {
    name: "CEntity::SetCollision",
    rva: 0x0208_33E0,
    bytes: &[
        0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x85, 0xC9, 0x0F, 0x84, 0xE6, 0x00, 0x00, 0x00,
    ],
};

/// `FUN_1459BF440`: the ped arm of `CDynamicEntity_TeleportByType`
/// (`0x141B74440`, call at `0x141B745BD`): RCX ped, XMM1..3 x/y/z,
/// stack: u32 flags, u8, u8, f32 heading (`FLT_MAX` = keep).
pub const PED_TELEPORT: CodeSite = CodeSite {
    name: "CPed::Teleport",
    rva: 0x059B_F440,
    bytes: &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xE8, 0x00,
        0x00, 0x00,
    ],
};

/// `CClock::SetTime(h, m, s)` (`FUN_141AB9B20` -> `FUN_144EBB720(&clock, h, m, s, 0)`).
pub const CLOCK_SET_TIME: CodeSite = CodeSite {
    name: "CClock::SetTime",
    rva: 0x01AB_9B20,
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x50, 0xC5, 0xFC, 0x10, 0x05, 0x91, 0x32, 0x0A, 0x09,
    ],
};

/// `CWeather::FindTypeIndex(hash) -> u32` (`FUN_141CD5210`, `0xFFFFFFFF` = none).
pub const WEATHER_FIND_TYPE: CodeSite = CodeSite {
    name: "CWeather::FindTypeIndex",
    rva: 0x01CD_5210,
    bytes: &[0x8B, 0x05, 0xBE, 0x0C, 0xE7, 0x08, 0x48, 0x85, 0xC0, 0x74, 0x1D],
};

/// `MISC::SET_WEATHER_TYPE` implementation (`FUN_143E950F0`):
/// `(hash, persist, set_next, blend, f32 blend_s, u8, dry)`. With
/// `(h, 1, 1, 0, 0.0, 0, dry)` it calls `FUN_142371E60(idx)`, which sets
/// prev = next = forced = idx; `dry != 0` zeroes the wetness accumulators.
pub const WEATHER_SET_TYPE: CodeSite = CodeSite {
    name: "MISC::SET_WEATHER_TYPE",
    rva: 0x03E9_50F0,
    bytes: &[
        0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x89, 0xCD, 0xB1, 0x01, 0x44, 0x89, 0xCF,
    ],
};

/// `CWeather::ClearOverride()` (`FUN_142370E70`): forced = -1, override
/// blend reset, frozen = 0. The title's own "clear persistent weather".
pub const WEATHER_CLEAR_OVERRIDE: CodeSite = CodeSite {
    name: "CWeather::ClearOverride",
    rva: 0x0237_0E70,
    bytes: &[
        0x48, 0x83, 0xEC, 0x28, 0xC5, 0xF0, 0x57, 0xC9, 0xB9, 0xFF, 0xFF, 0xFF, 0xFF, 0x41, 0xB0, 0x01,
    ],
};

// ---- Identity anchors (RIP-relative code: unique per build and layout) ----

/// Body of `scrThread::UpdateAll` after its prologue (two `call rel32`, two
/// RIP-relative byte accesses). Survives a foreign hook on the prologue.
pub const ANCHOR_SCR_BODY: CodeSite = CodeSite {
    name: "anchor:scrThread::UpdateAll+0xE",
    rva: 0x03DE_C11E,
    bytes: &[
        0x89, 0xCB, 0xE8, 0xCB, 0x0F, 0xEF, 0xFC, 0xE8, 0x86, 0x47, 0xF7, 0xFD, 0x80, 0x3D, 0x20, 0x57, 0xAD,
        0x05, 0x01, 0xC6, 0x05, 0x18, 0x57, 0xAD, 0x05, 0x00, 0x75, 0x1F, 0x48, 0x8B, 0x0D, 0x17, 0xB7, 0x00,
    ],
};

/// Whole body head of `CWeather::FindTypeIndex` (RIP-relative loads).
pub const ANCHOR_WEATHER: CodeSite = CodeSite {
    name: "anchor:CWeather::FindTypeIndex",
    rva: 0x01CD_5210,
    bytes: &[
        0x8B, 0x05, 0xBE, 0x0C, 0xE7, 0x08, 0x48, 0x85, 0xC0, 0x74, 0x1D, 0x48, 0x8B, 0x15, 0xB6, 0x0C, 0xE7,
        0x08, 0x45, 0x31, 0xC0, 0x42, 0x39, 0x0C, 0xC2, 0x75, 0x05, 0x42, 0x8B, 0x4C, 0xC2, 0x04,
    ],
};

pub const ANCHORS: [CodeSite; 2] = [ANCHOR_SCR_BODY, ANCHOR_WEATHER];

// ---- .data globals ----

/// `u8` system pause bitmask (`DAT_147446278`), recomputed every frame by
/// the timer update `FUN_1422264D0` from reference-counted pause tokens
/// (`FUN_1422269B0(reason)`): bit `0x01` = reason 1 (menus, scripted /
/// system pauses), bit `0x02` = reason 2, only registered by
/// `FUN_1423D5150`: the streaming wait until a requested volume is loaded.
pub const SYS_PAUSE: usize = 0x0744_6278;
pub const SYS_PAUSE_STREAMING: u8 = 0x02;
/// Reason 1 of the system pause (menus, scripted/system pauses): the world is
/// stopped, a measurement cannot continue.
pub const SYS_PAUSE_HARD: u8 = 0x01;
/// `u64` QPC stamp of the current engine frame (`DAT_147446270`): only
/// written by the timer update `FUN_1422264D0`, once per engine frame.
pub const ENGINE_FRAME_QPC: usize = 0x0744_6270;
/// `u8` front end / UI active (`DAT_149848C01`, sole writer `FUN_1401AF4B0`).
pub const UI_FRONTEND: usize = 0x0984_8C01;
/// `u8` user pause (`DAT_14ABBE2E0`) and menu pause (`DAT_14ABBE2E1`),
/// both maintained by `FUN_1422264D0`; the game timer only advances when
/// user, menu and system pause are all zero.
pub const USER_PAUSE: usize = 0x0ABB_E2E0;
pub const MENU_PAUSE: usize = 0x0ABB_E2E1;
/// `CPed*` of the local player (`DAT_14AB56E38`).
pub const LOCAL_PLAYER: usize = 0x0AB5_6E38;

/// `CClock` `{h, m, s, ms}` as `i32` (`DAT_14AB5CDD0`).
pub const CLOCK_HMS: usize = 0x0AB5_CDD0;
/// `u8` "time changed this frame" next to `ms_bScriptPaused` (`0x1492E0031`,
/// read by `FUN_143CE13C0`).
pub const CLOCK_TIME_CHANGED: usize = 0x092E_0030;
pub const CLOCK_SCRIPT_PAUSED: usize = 0x092E_0031;

/// `CWeather`: type count (`u32`), types array (`ptr`, stride 0x38, hash at +0),
/// current/next weather indices, interpolation weight, forced/frozen flags, and
/// transition/cycle/blend globals mutated by `SET_WEATHER_TYPE` (`0x143E950F0` ->
/// `0x142370E20`, `0x142371E60`, `0x142370EB0`, `0x142370940`) and
/// `ClearOverride` (`0x142370E70`), all verified in Ghidra against build 1.0.2.1.
pub const WEATHER_NUM_TYPES: usize = 0x0AB4_5E80;
pub const WEATHER_TYPES: usize = 0x0AB4_5EB8;
pub const WEATHER_PREV: usize = 0x0AB4_6190;
pub const WEATHER_NEXT: usize = 0x0AB4_6194;
/// `f32` blend weight `m_interp` between `WEATHER_PREV` and `WEATHER_NEXT`
/// (raw 32-bit pattern; written by `FUN_142370970`, `FUN_142370DB0`).
pub const WEATHER_INTERP: usize = 0x0AB4_6198;
/// `u8` override flag (`142371EB6`: `mov [0x14ab461ac], sil`).
pub const WEATHER_OVERRIDE_FLAG: usize = 0x0AB4_61AC;
/// `i32` active transition target weather index (`-1` = none; `142370ECF`).
pub const WEATHER_TRANSITION_TARGET: usize = 0x0AB4_61B0;
/// `f32` transition duration (`142370ED5`), remaining time (`142370EDD`) and
/// normalized progress (`142370EC5`), stored as raw 32-bit patterns.
pub const WEATHER_TRANSITION_DURATION: usize = 0x0AB4_61B4;
pub const WEATHER_TRANSITION_REMAINING: usize = 0x0AB4_61B8;
pub const WEATHER_TRANSITION_PROGRESS: usize = 0x0AB4_61BC;
/// `f32` scheduled cycle transition duration (`142370E22`).
pub const WEATHER_CYCLE_DURATION: usize = 0x0AB4_61C0;
/// `u8` transition state flags (`142370EE5`, `142370EEC`) and scheduled cycle
/// pending flag (`142370E28`).
pub const WEATHER_TRANSITION_FLAG: usize = 0x0AB4_61C4;
pub const WEATHER_TRANSITION_PERSIST: usize = 0x0AB4_61C5;
pub const WEATHER_CYCLE_PENDING: usize = 0x0AB4_61C6;
/// `u32` next scheduled cycle timestamp (`142370E39`, `142371E7B`).
pub const WEATHER_CYCLE_NEXT_TIME: usize = 0x0AB4_61C8;
pub const WEATHER_FORCED: usize = 0x0AB4_61CC;
pub const WEATHER_FROZEN: usize = 0x0AB4_61D0;
/// Active weather-blend state reset by `FUN_142370940` inside `FUN_142371E60`:
/// `61E8` (`u64`: `[blend_prev: u32, blend_next: u32]`, `-1` when idle),
/// `61F0` (`u64`: `[blend_interp: f32, blend_duration: f32]`),
/// `61F8` (`u32`: `blend_elapsed: f32`).
pub const WEATHER_BLEND_PAIR: usize = 0x0AB4_61E8;
pub const WEATHER_BLEND_TIMING: usize = 0x0AB4_61F0;
pub const WEATHER_BLEND_ELAPSED: usize = 0x0AB4_61F8;
/// Wetness accumulators (`f32`) zeroed by `SET_WEATHER_TYPE(.., dry = 1)`
/// (`143E9514E`: two `mov dword` stores of 0). The title moves them a step
/// per update (`FUN_140D74BF0` for A, `FUN_140D74D60` for B, which follows
/// A) and derives `+0x224/+0x228/+0x230` from them anew each time, so saving
/// and writing back A and B restores the wetness completely.
pub const WEATHER_WET_A: usize = 0x0AB4_6220;
pub const WEATHER_WET_B: usize = 0x0AB4_622C;

/// `CDepthOfField*` (`DAT_149E24E70`); `i32` mode at `+0x1B8`, enabled iff
/// non-zero (`FUN_140006170`: `test ecx, ecx; setnz al`).
pub const DOF_MANAGER: usize = 0x09E2_4E70;
pub const DOF_MODE_OFFSET: usize = 0x1B8;

/// Ped component tables (`FUN_144E63D10` / `FUN_144DD7540`): stride `u32`,
/// map `*u16[idx * stride + comp]`, pools `{base, size}[comp]`.
pub const PED_COMP_STRIDE: usize = 0x0ABB_EECC;
pub const PED_COMP_MAP: usize = 0x0ABB_EED8;
pub const PED_COMP_POOLS: usize = 0x0ABB_EEE8;
/// Physics component; collision bits 21 and 22 of `u32 +0x234`.
pub const PED_COMP_PHYSICS: usize = 0x32;
pub const PED_PHYSICS_FLAGS: usize = 0x234;
/// Vehicle component; `u32 +0x10 & 0x20` = seated, vehicle at `+0x898`.
pub const PED_COMP_VEHICLE: usize = 0x47;
pub const PED_VEHICLE_FLAGS: usize = 0x10;
pub const PED_IN_VEHICLE_BIT: u32 = 0x20;
pub const PED_VEHICLE_PTR: usize = 0x898;
/// Minimum physics component size that contains the collision flags.
pub const PED_PHYSICS_MIN_SIZE: u64 = 0x238;

// ---- Object layouts ----
pub const ENTITY_TYPE: usize = 0x30;
pub const ENTITY_TYPE_PED: u8 = 3;
pub const ENTITY_POSITION: usize = 0x70;
pub const ENTITY_HANDLE: usize = 0x9C;
pub const HANDLE_INDEX_MASK: u32 = 0x0001_FFFF;
pub const HANDLE_TYPE_MASK: u32 = 0x003E_0000;
pub const HANDLE_TYPE_PED: u32 = 0x0006_0000;

/// `camFrame` (constructor `FUN_140809010`): basis rows at 0x00/0x10/0x20,
/// packed position 0x30, vertical FOV 0x50 (default 45), DoF block
/// 0x60..0xA0, `u16` flags 0xA4 (0x0001 camera is streaming focus,
/// 0x000C cut, 0x0020 shallow DoF).
pub mod cam_frame {
    pub const RIGHT: usize = 0x00;
    pub const FORWARD: usize = 0x10;
    pub const UP: usize = 0x20;
    pub const POSITION: usize = 0x30;
    pub const FOV: usize = 0x50;
    pub const DOF_BLOCK: usize = 0x60;
    pub const FLAGS: usize = 0xA4;
    pub const FLAG_FOCUS: u16 = 0x0001;
    pub const FLAG_CUT: u16 = 0x000C;
    pub const FLAG_SHALLOW_DOF: u16 = 0x0020;
    pub const SIZE: usize = 0xB0;
    /// The DoF block `0x60..0xA0` exactly as the constructor initializes it:
    /// `0x60` 1.5 and `0x68` 1e8 from the constant at `0x146183770`
    /// (`00 00 C0 3F 00 00 00 00 20 BC BE 4C 00 00 00 00`), `0x70` 1.0
    /// (`0x3F800000` immediate), `0x74..0xA5` zeroed.
    pub const DOF_DEFAULTS: [f32; 16] = [
        1.5, 0.0, 1.0e8, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    ];
    /// Default vertical field of view (`0x42340000`, constant at `0x146183760`).
    pub const DEFAULT_FOV: f32 = 45.0;
}

/// Sites whose bytes must match before a feature is used.
pub const CALLED_SITES: [CodeSite; 6] = [
    SET_ENTITY_COLLISION,
    PED_TELEPORT,
    CLOCK_SET_TIME,
    WEATHER_FIND_TYPE,
    WEATHER_SET_TYPE,
    WEATHER_CLEAR_OVERRIDE,
];

/// All `.data` RVAs the benchmark touches (with access width); the settings
/// reader's own, only read, are in [`settings::GLOBALS`].
pub const DATA_GLOBALS: [(usize, usize); 35] = [
    (SYS_PAUSE, 1),
    (ENGINE_FRAME_QPC, 8),
    (UI_FRONTEND, 1),
    (USER_PAUSE, 1),
    (MENU_PAUSE, 1),
    (LOCAL_PLAYER, 8),
    (CLOCK_HMS, 16),
    (CLOCK_TIME_CHANGED, 1),
    (CLOCK_SCRIPT_PAUSED, 1),
    (WEATHER_NUM_TYPES, 4),
    (WEATHER_TYPES, 8),
    (WEATHER_PREV, 4),
    (WEATHER_NEXT, 4),
    (WEATHER_INTERP, 4),
    (WEATHER_OVERRIDE_FLAG, 1),
    (WEATHER_TRANSITION_TARGET, 4),
    (WEATHER_TRANSITION_DURATION, 4),
    (WEATHER_TRANSITION_REMAINING, 4),
    (WEATHER_TRANSITION_PROGRESS, 4),
    (WEATHER_CYCLE_DURATION, 4),
    (WEATHER_TRANSITION_FLAG, 1),
    (WEATHER_TRANSITION_PERSIST, 1),
    (WEATHER_CYCLE_PENDING, 1),
    (WEATHER_CYCLE_NEXT_TIME, 4),
    (WEATHER_FORCED, 4),
    (WEATHER_FROZEN, 1),
    (WEATHER_BLEND_PAIR, 8),
    (WEATHER_BLEND_TIMING, 8),
    (WEATHER_BLEND_ELAPSED, 4),
    (WEATHER_WET_A, 4),
    (WEATHER_WET_B, 4),
    (DOF_MANAGER, 8),
    (PED_COMP_STRIDE, 4),
    (PED_COMP_MAP, 8),
    (PED_COMP_POOLS, 8),
];

/// The title's settings manager (F6), read only: every address and offset
/// the settings reader uses. Each one is proven by the code sites below,
/// which are checked byte for byte at start-up; a mismatch switches the
/// settings reader off, never the benchmark. The unit tests decode every
/// RIP-relative operand, displacement and immediate of these sites and
/// compare them with the constants here and with
/// `benchflight_model::settings` (block size, base profile, field offsets).
pub mod settings {
    use super::CodeSite;

    /// `.data` pointer to the settings holder ([`HOLDER_THUNK`]).
    pub const HOLDER: usize = 0x0AAD_3CE0;
    /// Offset of the manager pointer in the holder.
    pub const HOLDER_MANAGER: usize = 0x08;
    /// Manager vtable in `.rdata`, stored at manager `+0` ([`MANAGER_CTOR`]).
    pub const MANAGER_VTABLE: usize = 0x0619_4CC0;
    /// Manager vtable slot of the update (`FUN_140CAB420`) ...
    pub const UPDATE_SLOT: usize = 0x18;
    pub const UPDATE_FN: usize = 0x00CA_B420;
    /// ... and of the current-block getter ([`CURRENT_GETTER`]).
    pub const CURRENT_SLOT: usize = 0x48;
    /// Block vtable in `.rdata`, at `+0` of every settings block.
    pub const BLOCK_VTABLE: usize = 0x0655_B9A0;
    /// The block in effect, the block waiting for the next update and the
    /// block waiting for a restart, back to back, each
    /// `benchflight_model::settings::BLOCK_SIZE` bytes.
    pub const CURRENT_BLOCK: usize = 0x848;
    pub const PENDING_BLOCK: usize = 0xF40;
    pub const RESTART_BLOCK: usize = 0x1638;
    /// `u8`: a change waits for the next update, which applies it and
    /// clears the flag ([`SET`], [`UPDATE`]).
    pub const PENDING_APPLY: usize = 0x2488;
    /// `u8`: a change waits for a restart of the game; until then the
    /// current block stays in effect ([`APPLY_PENDING`]).
    pub const RESTART_PENDING: usize = 0x248B;
    /// Applied output size, `u32` each ([`OUTPUT_WRITER`]).
    pub const OUTPUT_W: usize = 0x0A94_38CC;
    pub const OUTPUT_H: usize = 0x0A94_38D0;
    /// Render size, `u32` each ([`RENDER_SIZE`]).
    pub const RENDER_W: usize = 0x099F_ECF8;
    pub const RENDER_H: usize = 0x099F_ECFC;
    /// Applied scaling mode, `u32` index of the scaling enum
    /// ([`SCALING_WRITER`]).
    pub const SCALING_APPLIED: usize = 0x0856_42B4;

    /// `FUN_140CAB240`: `mov rax,[rip+HOLDER]; mov rcx,[rax+0x08]; mov rax,[rcx];
    /// jmp [rax+0x18]`: the manager is the pointer at holder `+0x08`, its
    /// vtable slot `+0x18` is [`UPDATE_FN`].
    pub const HOLDER_THUNK: CodeSite = CodeSite {
        name: "settings:holder-thunk",
        rva: 0x00CA_B240,
        bytes: &[
            0x48, 0x8B, 0x05, 0x99, 0x8A, 0xE2, 0x09, 0x48, 0x8B, 0x48, 0x08, 0x48, 0x8B, 0x01, 0x48, 0xFF, 0x60,
            0x18,
        ],
    };

    /// Manager constructor `FUN_145812900`: stores [`MANAGER_VTABLE`] at `+0`,
    /// zeroes `0x6F0` bytes at `+0x850` and stores [`BLOCK_VTABLE`] at
    /// `+0x848`: the current block is `8 + 0x6F0` bytes, its vtable included.
    pub const MANAGER_CTOR: CodeSite = CodeSite {
        name: "settings:manager-ctor",
        rva: 0x0581_2900,
        bytes: &[
            0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x8D, 0x05, 0xB2, 0x23, 0x98, 0x00, 0x48, 0x89, 0xCE,
            0x48, 0x89, 0x01, 0x48, 0x83, 0xC1, 0x08, 0xE8, 0xF3, 0x04, 0x00, 0x00, 0x48, 0x8D, 0x8E, 0x50, 0x08,
            0x00, 0x00, 0x41, 0xB8, 0xF0, 0x06, 0x00, 0x00, 0x31, 0xD2, 0x31, 0xFF, 0xE8, 0x4D, 0xDC, 0x72, 0x00,
            0x48, 0x8D, 0x1D, 0x66, 0x90, 0xD4, 0x00, 0x48, 0x8D, 0x8E, 0x58, 0x08, 0x00, 0x00, 0x48, 0x89, 0x9E,
            0x48, 0x08, 0x00, 0x00,
        ],
    };

    /// Manager vtable slot `+0x48` (`FUN_145073A10`): `lea rax,[rcx+0x848]; ret`,
    /// the block the title reads its settings from.
    pub const CURRENT_GETTER: CodeSite = CodeSite {
        name: "settings:current-getter",
        rva: 0x0507_3A10,
        bytes: &[
            0x48, 0x8D, 0x81, 0x48, 0x08, 0x00, 0x00, 0xC3,
        ],
    };

    /// Inside the update `FUN_140CAB420` (vtable slot `+0x18`): when `+0x2488`
    /// is 1 it calls [`APPLY_PENDING`], then clears `+0x2488`.
    pub const UPDATE: CodeSite = CodeSite {
        name: "settings:update",
        rva: 0x00CA_B44D,
        bytes: &[
            0x80, 0xBE, 0x88, 0x24, 0x00, 0x00, 0x01, 0x74, 0x0F, 0x80, 0xBE, 0x89, 0x24, 0x00, 0x00, 0x01, 0x74,
            0x17, 0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3, 0x48, 0x89, 0xF1, 0xE8, 0xB3, 0xB2, 0x59, 0x01, 0xC6, 0x86,
            0x88, 0x24, 0x00, 0x00, 0x00,
        ],
    };

    /// `FUN_142246720`: returns while `+0x248B` (restart pending) is set,
    /// otherwise applies the pending block `+0xF40` (`jmp FUN_141D70C40`).
    pub const APPLY_PENDING: CodeSite = CodeSite {
        name: "settings:apply-pending",
        rva: 0x0224_6720,
        bytes: &[
            0x80, 0xB9, 0x8B, 0x24, 0x00, 0x00, 0x00, 0x74, 0x01, 0xC3, 0x48, 0x8D, 0x91, 0x40, 0x0F, 0x00, 0x00,
            0x45, 0x31, 0xC0, 0xE9, 0x07, 0xA5, 0xB2, 0xFF,
        ],
    };

    /// Inside `FUN_142244BF0`: a change without restart is copied to the
    /// pending block `+0xF40` (`FUN_141D70750`) and `+0x2488 = 1`; a change
    /// that needs a restart sets `+0x248B = 1` and goes to the restart block
    /// `+0x1638`.
    pub const SET: CodeSite = CodeSite {
        name: "settings:set",
        rva: 0x0224_4C28,
        bytes: &[
            0x48, 0x8D, 0x8E, 0x40, 0x0F, 0x00, 0x00, 0x48, 0x89, 0xFA, 0xE8, 0x19, 0xBB, 0xB2, 0xFF, 0xC6, 0x86,
            0x88, 0x24, 0x00, 0x00, 0x01, 0xEB, 0x2D, 0xC6, 0x86, 0x8B, 0x24, 0x00, 0x00, 0x01, 0x48, 0x81, 0xC6,
            0x38, 0x16, 0x00, 0x00,
        ],
    };

    /// `FUN_145B56BC0`: block `+0x6F0` = `0xBEEFBABE` when the device query
    /// `FUN_14501AD20` returns 2, else `0xDEADBEEF`. The query returns 1 only
    /// on device type 6 (`FUN_1455DEB88`: `HKLM\Software\Microsoft\Windows NT\
    /// CurrentVersion\OEM` `ConsoleMode` `0x60`, Series S), so `0xDEADBEEF` is
    /// the Series S profile and `0xBEEFBABE` the Series X one.
    pub const BASE_PROFILE: CodeSite = CodeSite {
        name: "settings:base-profile",
        rva: 0x05B5_6BC0,
        bytes: &[
            0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xD6, 0x48, 0x89, 0xCF, 0xE8, 0x4F, 0x41, 0x4C, 0xFF,
            0x83, 0xF8, 0x02, 0xB8, 0xBE, 0xBA, 0xEF, 0xBE, 0xBA, 0xEF, 0xBE, 0xAD, 0xDE, 0x48, 0x89, 0xF9, 0x49,
            0x89, 0xF0, 0x0F, 0x44, 0xD0, 0x89, 0x96, 0xF0, 0x06, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E,
            0xE9, 0xF8, 0x98, 0x21, 0xFC,
        ],
    };

    /// `FUN_142478130`: the only direct writer of the applied output size
    /// [`OUTPUT_W`] / [`OUTPUT_H`].
    pub const OUTPUT_WRITER: CodeSite = CodeSite {
        name: "settings:output-writer",
        rva: 0x0247_8130,
        bytes: &[
            0x89, 0x0D, 0x96, 0xB7, 0x4C, 0x08, 0x89, 0x15, 0x94, 0xB7, 0x4C, 0x08, 0xC3,
        ],
    };

    /// `FUN_145EB77A0`: the only writer of the applied scaling mode
    /// [`SCALING_APPLIED`].
    pub const SCALING_WRITER: CodeSite = CodeSite {
        name: "settings:scaling-writer",
        rva: 0x05EB_77A0,
        bytes: &[
            0x89, 0x0D, 0x0E, 0xCB, 0x6A, 0x02, 0xC3,
        ],
    };

    /// Inside `FUN_141DE4030`, the only writer of the render size: `w, h =
    /// output * num / den` (signed) stored to [`RENDER_W`] / [`RENDER_H`],
    /// whose addresses then go to the upscaler callback.
    pub const RENDER_SIZE: CodeSite = CodeSite {
        name: "settings:render-size",
        rva: 0x01DE_40C1,
        bytes: &[
            0x4C, 0x8D, 0x0D, 0x94, 0x84, 0x1F, 0x07, 0x89, 0xC8, 0x41, 0x0F, 0xAF, 0xCC, 0x0F, 0xAF, 0xC5, 0x99,
            0x41, 0xF7, 0xF8, 0x89, 0x05, 0x1D, 0xAC, 0xC1, 0x07, 0x89, 0xC8, 0x48, 0x8D, 0x0D, 0x14, 0xAC, 0xC1,
            0x07, 0x99, 0x41, 0xF7, 0xF8, 0x48, 0x8D, 0x15, 0x0D, 0xAC, 0xC1, 0x07, 0x4C, 0x8D, 0x05, 0x62, 0x84,
            0x1F, 0x07, 0x44, 0x89, 0x64, 0x24, 0x28, 0x89, 0x6C, 0x24, 0x20, 0x89, 0x05, 0xF7, 0xAB, 0xC1, 0x07,
        ],
    };

    /// Tail of the apply `FUN_141D70C40` (called by [`APPLY_PENDING`]):
    /// `lea r12,[rsi+0x848]`, then `FUN_141D70750(r12, new)` copies the new
    /// settings into the current block, the listeners `FUN_145BF9DA0(+0x2450,
    /// old, current)` run and `FUN_1422434A0(rsi + 0xC98)` applies its system
    /// part (block `+0x450`).
    pub const APPLY_CURRENT: CodeSite = CodeSite {
        name: "settings:apply-current",
        rva: 0x01D7_12A2,
        bytes: &[
            0x4C, 0x8D, 0x7C, 0x24, 0x20, 0x48, 0x8D, 0x0D, 0x3A, 0x3D, 0x7E, 0x04, 0x4C, 0x8D, 0xA6, 0x48, 0x08,
            0x00, 0x00, 0x4C, 0x89, 0xF2, 0x41, 0x89, 0x87, 0x80, 0x06, 0x00, 0x00, 0x48, 0x8D, 0x05, 0x12, 0x3D,
            0x7E, 0x04, 0x49, 0x89, 0x87, 0x78, 0x06, 0x00, 0x00, 0xC5, 0xF8, 0x10, 0x86, 0xD0, 0x0E, 0x00, 0x00,
            0xC4, 0xC1, 0x78, 0x11, 0x87, 0x88, 0x06, 0x00, 0x00, 0x8B, 0x86, 0xE8, 0x0E, 0x00, 0x00, 0x41, 0x89,
            0x87, 0xA0, 0x06, 0x00, 0x00, 0x48, 0x8D, 0x05, 0x86, 0x3F, 0x7E, 0x04, 0x49, 0x89, 0x87, 0x98, 0x06,
            0x00, 0x00, 0x8A, 0x86, 0x00, 0x0F, 0x00, 0x00, 0x41, 0x88, 0x87, 0xB8, 0x06, 0x00, 0x00, 0xC5, 0xF8,
            0x10, 0x86, 0xF0, 0x0E, 0x00, 0x00, 0xC4, 0xC1, 0x78, 0x11, 0x87, 0xA8, 0x06, 0x00, 0x00, 0x8B, 0x86,
            0x10, 0x0F, 0x00, 0x00, 0x41, 0x89, 0x87, 0xC8, 0x06, 0x00, 0x00, 0x49, 0x89, 0x8F, 0xC0, 0x06, 0x00,
            0x00, 0x4C, 0x89, 0xE1, 0x48, 0x8B, 0x86, 0x18, 0x0F, 0x00, 0x00, 0x49, 0x89, 0x87, 0xD0, 0x06, 0x00,
            0x00, 0x8B, 0x86, 0x28, 0x0F, 0x00, 0x00, 0x41, 0x89, 0x87, 0xE0, 0x06, 0x00, 0x00, 0x48, 0x8D, 0x05,
            0xB8, 0x72, 0x7E, 0x04, 0x49, 0x89, 0x87, 0xD8, 0x06, 0x00, 0x00, 0x8B, 0x86, 0x30, 0x0F, 0x00, 0x00,
            0x41, 0x89, 0x87, 0xE8, 0x06, 0x00, 0x00, 0x8B, 0x86, 0x38, 0x0F, 0x00, 0x00, 0x41, 0x89, 0x87, 0xF0,
            0x06, 0x00, 0x00, 0xC5, 0xF8, 0x77, 0xE8, 0xD7, 0xF3, 0xFF, 0xFF, 0x48, 0x8D, 0x8E, 0x50, 0x24, 0x00,
            0x00, 0x4C, 0x89, 0xFA, 0x4D, 0x89, 0xE0, 0xE8, 0x15, 0x8A, 0xE8, 0x03, 0x48, 0x81, 0xC6, 0x98, 0x0C,
            0x00, 0x00, 0x89, 0xDA, 0x48, 0x89, 0xF1, 0xE8, 0x04, 0x21, 0x4D, 0x00,
        ],
    };

    /// `FUN_1422434A0(system part)` from its entry (`mov rsi,rcx`): the output
    /// setting (part `+0x204/+0x208`, block `+0x654/+0x658`) goes to
    /// [`OUTPUT_WRITER`] when it differs from [`OUTPUT_W`] / [`OUTPUT_H`], the
    /// scaling mode (part `+0x144`, block `+0x594`) to [`SCALING_WRITER`].
    pub const APPLY_SYSTEM: CodeSite = CodeSite {
        name: "settings:apply-system",
        rva: 0x0224_34A0,
        bytes: &[
            0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x38, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20, 0x89, 0xD3, 0x48,
            0x89, 0xCE, 0x84, 0xD2, 0x74, 0x2A, 0x8B, 0xBE, 0xF4, 0x01, 0x00, 0x00, 0xE8, 0x0E, 0xA3, 0x30, 0x03,
            0x0F, 0xB6, 0x0D, 0x27, 0xA7, 0x39, 0x05, 0x48, 0x8D, 0x05, 0x18, 0xA7, 0x39, 0x05, 0x3B, 0x7C, 0x88,
            0x20, 0x73, 0x0B, 0x8B, 0x8E, 0xF4, 0x01, 0x00, 0x00, 0xE8, 0x6F, 0x3F, 0xC6, 0x03, 0x8B, 0x3D, 0x41,
            0x04, 0x70, 0x08, 0xE8, 0xE4, 0xA2, 0x30, 0x03, 0x0F, 0xB6, 0x0D, 0xFD, 0xA6, 0x39, 0x05, 0x48, 0x8D,
            0x05, 0xEE, 0xA6, 0x39, 0x05, 0x39, 0x7C, 0x88, 0x20, 0x76, 0x0B, 0x48, 0x8D, 0x04, 0xC8, 0x48, 0x8B,
            0x44, 0xF8, 0x10, 0xEB, 0x02, 0x31, 0xC0, 0x8B, 0x8E, 0xF8, 0x01, 0x00, 0x00, 0x48, 0x8D, 0x50, 0x08,
            0x48, 0x85, 0xC0, 0x48, 0x0F, 0x44, 0xD0, 0x39, 0x8A, 0x4C, 0x01, 0x00, 0x00, 0x76, 0x05, 0xE8, 0xA5,
            0x8E, 0x83, 0x03, 0x8B, 0x0D, 0x9B, 0x03, 0x70, 0x08, 0x8B, 0x86, 0x04, 0x02, 0x00, 0x00, 0x39, 0xC1,
            0x75, 0x0D, 0x8B, 0x96, 0x08, 0x02, 0x00, 0x00, 0xE8, 0xEA, 0x4B, 0x23, 0x00, 0xEB, 0x20, 0x8B, 0xBE,
            0x08, 0x02, 0x00, 0x00, 0x8B, 0x2D, 0x7C, 0x03, 0x70, 0x08, 0x89, 0xC1, 0x89, 0xFA, 0xE8, 0xD3, 0x4B,
            0x23, 0x00, 0x39, 0xFD, 0x74, 0x07, 0xB1, 0x01, 0xE8, 0x38, 0x8E, 0xB4, 0xFE, 0xE8, 0x23, 0x51, 0x7F,
            0x03, 0xC5, 0xF8, 0x28, 0xF0, 0xE8, 0xFA, 0xF8, 0xA4, 0x03, 0xC5, 0xCA, 0x5E, 0xC0, 0xC5, 0xFA, 0x11,
            0x05, 0xDE, 0x03, 0x70, 0x08, 0xE8, 0x29, 0x77, 0x66, 0x03, 0x48, 0x89, 0xF1, 0xE8, 0x41, 0xA4, 0x69,
            0x03, 0x8B, 0x8E, 0x44, 0x01, 0x00, 0x00, 0xE8, 0x06, 0x42, 0xC7, 0x03,
        ],
    };

    /// Every site the settings reader depends on.
    pub const SITES: [CodeSite; 12] = [
        HOLDER_THUNK,
        MANAGER_CTOR,
        CURRENT_GETTER,
        UPDATE,
        APPLY_PENDING,
        SET,
        BASE_PROFILE,
        OUTPUT_WRITER,
        SCALING_WRITER,
        RENDER_SIZE,
        APPLY_CURRENT,
        APPLY_SYSTEM,
    ];

    /// `(vtable slot, function)` RVAs: in a mapped image the slot holds
    /// `base + function` (the loader relocates `.rdata`).
    pub const VTABLE_SLOTS: [(usize, usize); 2] = [
        (MANAGER_VTABLE + UPDATE_SLOT, UPDATE_FN),
        (MANAGER_VTABLE + CURRENT_SLOT, CURRENT_GETTER.rva),
    ];

    /// The `.data` globals the settings reader reads (with width).
    pub const GLOBALS: [(usize, usize); 6] = [
        (HOLDER, 8),
        (OUTPUT_W, 4),
        (OUTPUT_H, 4),
        (RENDER_W, 4),
        (RENDER_H, 4),
        (SCALING_APPLIED, 4),
    ];
}

/// The title's start-up scripts (harness mode, see `crate::startup`): the
/// list of running script threads, the fields BenchFlight reads from a
/// thread, the title's own kill entry, the fade check and the switch for the
/// script cameras. Every address and offset is proven by the code sites
/// below, which are checked byte for byte at start-up; a mismatch switches
/// the start-up skip off, never the benchmark. The values come from the
/// Legend reference (`benchflight.rs`, GPL-3.0) and were checked against the
/// analysed file (SHA-256 [`super::TITLE_SHA256`]) with GNU objdump while
/// the Ghidra backend was offline; the unit tests decode every operand.
pub mod startup {
    use super::CodeSite;

    /// `.data`: pointer to the array of active script thread pointers.
    pub const THREADS: usize = 0x09DF_7858;
    /// `.data` `u16`: number of entries in [`THREADS`].
    pub const THREAD_COUNT: usize = 0x09DF_7860;
    /// Thread `u32` id; `0` marks a free slot.
    pub const THREAD_ID: usize = 0x348;
    /// Thread `u8` state; the scheduler finalises threads in state 5 or 6.
    pub const THREAD_STATE: usize = 0x344;
    /// Thread `u32` script name hash (`joaat` of the script name).
    pub const THREAD_NAME_HASH: usize = 0x2B8;
    /// Byte offset of the kill entry in a thread's vtable.
    pub const KILL_SLOT: usize = 0x50;
    /// First state of an ended thread.
    pub const STATE_ENDED: u8 = 5;
    /// Sanity bound for [`THREAD_COUNT`] (as in the Legend reference).
    pub const MAX_THREADS: u16 = 1024;
    /// `joaat("story000")`: the script that runs the story introduction.
    pub const STORY000: u32 = 0x5B5E_EFFE;
    /// The script that runs beside `story000` after a fresh start. Its name
    /// is not known; the Legend reference ends both.
    pub const INTRO_COMPANION: u32 = 0x72E7_3A29;
    /// `.data` pointer to the script camera director: read by
    /// [`DIRECTOR_GETTER`], used without a null check by [`RENDER_SCRIPT_CAMS`].
    pub const CAM_DIRECTOR: usize = 0x099F_ECF0;

    /// `scrThread::UpdateAll` `+0x31` (one byte after [`super::ANCHOR_SCR_BODY`]):
    /// the scheduler loop. It reads the count and the array, skips a slot
    /// whose id is 0 and calls the kill entry of every thread in state 5 or
    /// 6 (`mov rax,[rdi]; mov rcx,rdi; call [rax+0x50]`).
    pub const UPDATE_LOOP: CodeSite = CodeSite {
        name: "startup:scrThread::UpdateAll+0x31",
        rva: 0x03DE_C141,
        bytes: &[
            0x44, 0x0F, 0xB7, 0x05, 0x17, 0xB7, 0x00, 0x06, 0x4A, 0x8D, 0x14, 0xC1, 0xE8, 0x6E, 0x37, 0x31, 0xFD,
            0xC6, 0x05, 0xF8, 0x56, 0xAD, 0x05, 0x00, 0x66, 0x83, 0x3D, 0xFF, 0xB6, 0x00, 0x06, 0x00, 0x0F, 0x84,
            0xF7, 0x00, 0x00, 0x00, 0x4C, 0x8D, 0x74, 0x24, 0x58, 0x45, 0x31, 0xFF, 0x48, 0x8D, 0x74, 0x24, 0x30,
            0x48, 0x8B, 0x05, 0xDD, 0xB6, 0x00, 0x06, 0x4A, 0x8B, 0x3C, 0xF8, 0x83, 0xBF, 0x48, 0x03, 0x00, 0x00,
            0x00, 0x74, 0x3A, 0x8A, 0x87, 0x44, 0x03, 0x00, 0x00, 0x3C, 0x05, 0x74, 0x0A, 0x8A, 0x87, 0x44, 0x03,
            0x00, 0x00, 0x3C, 0x06, 0x75, 0x44, 0x48, 0x8B, 0x07, 0x48, 0x89, 0xF9, 0xFF, 0x50, 0x50,
        ],
    };

    /// `FUN_141C14330` `+0x2D`: looks a script up among the running threads
    /// by comparing each thread's `u32` at `+0x2B8` with a script hash.
    pub const HASH_LOOKUP: CodeSite = CodeSite {
        name: "startup:FUN_141C14330+0x2D",
        rva: 0x01C1_435D,
        bytes: &[
            0x0F, 0xB7, 0x0D, 0xFC, 0x34, 0x1E, 0x08, 0x48, 0x85, 0xC9, 0x0F, 0x84, 0xBD, 0x00, 0x00, 0x00, 0x8B,
            0x00, 0x4C, 0x8B, 0x05, 0xE2, 0x34, 0x1E, 0x08, 0x45, 0x31, 0xC9, 0x4B, 0x8B, 0x14, 0xC8, 0x39, 0x82,
            0xB8, 0x02, 0x00, 0x00, 0x0F, 0x85, 0xBE, 0x00, 0x00, 0x00,
        ],
    };

    /// `FUN_143DE0E20` `+0x1F`: the title's own "end every script" loop. It
    /// calls the kill entry of every thread whose id is not 0, whatever its
    /// state, and repeats until every id is 0.
    pub const KILL_ALL: CodeSite = CodeSite {
        name: "startup:FUN_143DE0E20+0x1F",
        rva: 0x03DE_0E3F,
        bytes: &[
            0x48, 0x8B, 0x15, 0x12, 0x6A, 0x01, 0x06, 0x44, 0x0F, 0xB7, 0xC1, 0x48, 0x8B, 0x0C, 0xF2, 0x83, 0xB9,
            0x48, 0x03, 0x00, 0x00, 0x00, 0x75, 0x0A, 0x48, 0xFF, 0xC6, 0x4C, 0x39, 0xC6, 0x72, 0xEB, 0xEB, 0x19,
            0x48, 0x8B, 0x01, 0xFF, 0x50, 0x50,
        ],
    };

    /// `CAM::IS_SCREEN_FADED_OUT` (`0x14208DB70`): `jmp` to [`FADED_OUT_BODY`].
    pub const FADED_OUT: CodeSite = CodeSite {
        name: "startup:CAM::IS_SCREEN_FADED_OUT",
        rva: 0x0208_DB70,
        bytes: &[0xE9, 0x7B, 0x87, 0xEF, 0x02],
    };

    /// Body of the fade check (`FUN_144F862F0`): no argument, the answer in
    /// `al` (`xor eax,eax` on the "not faded out" paths).
    pub const FADED_OUT_BODY: CodeSite = CodeSite {
        name: "startup:IS_SCREEN_FADED_OUT body",
        rva: 0x04F8_62F0,
        bytes: &[
            0x48, 0x83, 0xEC, 0x28, 0xE8, 0x27, 0x00, 0x00, 0x00, 0x84, 0xC0, 0x74, 0x12, 0xE8, 0x5E, 0x00, 0x00,
            0x00, 0x84, 0xC0, 0x75, 0x09, 0x48, 0x83, 0xC4, 0x28, 0xE9, 0x01, 0x04, 0x00, 0x00, 0x31, 0xC0, 0x48,
            0x83, 0xC4, 0x28, 0xC3,
        ],
    };

    /// `CAM::RENDER_SCRIPT_CAMS(render, ease, ease_ms, u8, u8, u32)`
    /// (`FUN_145B7EB50`): six arguments, the fifth a byte at `[rsp+0x28]`
    /// and the sixth a `u32` at `[rsp+0x30]` on entry; it fetches the
    /// director through [`DIRECTOR_GETTER`] and writes it without a check.
    pub const RENDER_SCRIPT_CAMS: CodeSite = CodeSite {
        name: "startup:CAM::RENDER_SCRIPT_CAMS",
        rva: 0x05B7_EB50,
        bytes: &[
            0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x40, 0x44, 0x89, 0xC0, 0x40, 0x8A, 0xAC, 0x24,
            0x90, 0x00, 0x00, 0x00, 0x44, 0x8B, 0xB4, 0x24, 0x98, 0x00, 0x00, 0x00, 0x31, 0xF6, 0x44, 0x89, 0xCB,
            0x89, 0xCF, 0xC1, 0xF8, 0x1F, 0xC4, 0xC2, 0x78, 0xF2, 0xC0, 0x84, 0xD2, 0x0F, 0x45, 0xF0, 0xE8, 0xAA,
            0x8A, 0x36, 0xFF, 0x44, 0x89, 0xB0, 0xC4, 0x02, 0x00, 0x00,
        ],
    };

    /// `FUN_144EE7630`: `mov rax,[rip+d32]; ret`, the director pointer.
    pub const DIRECTOR_GETTER: CodeSite = CodeSite {
        name: "startup:camScriptDirector getter",
        rva: 0x04EE_7630,
        bytes: &[0x48, 0x8B, 0x05, 0xB9, 0x76, 0xB1, 0x04, 0xC3],
    };

    /// Every site the start-up skip depends on.
    pub const SITES: [CodeSite; 7] = [
        UPDATE_LOOP,
        HASH_LOOKUP,
        KILL_ALL,
        FADED_OUT,
        FADED_OUT_BODY,
        RENDER_SCRIPT_CAMS,
        DIRECTOR_GETTER,
    ];

    /// The `.data` globals the start-up skip reads (with width).
    pub const GLOBALS: [(usize, usize); 3] = [(THREADS, 8), (THREAD_COUNT, 2), (CAM_DIRECTOR, 8)];
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The legal notice states exactly what game bytes the source holds:
    /// every code site of this file, their number and their total length.
    #[test]
    fn the_legal_notice_names_every_embedded_game_byte() {
        let all: Vec<CodeSite> = [COMMIT_RENDERED_FRAME, SCR_THREAD_UPDATE_ALL]
            .into_iter()
            .chain(CALLED_SITES)
            .chain(ANCHORS)
            .chain(settings::SITES)
            .chain(startup::SITES)
            .collect();
        let bytes: usize = all.iter().map(|s| s.bytes.len()).sum();
        // Every byte literal of this file belongs to one of these sites.
        let source = include_str!("title.rs");
        assert_eq!(source.matches(concat!("bytes: ", "&[")).count(), all.len());
        assert_eq!((all.len(), bytes), (29, 1322));
        let readme = include_str!("../../../README.md").replace("\r\n", "\n").replace('\n', " ");
        let claim = format!("{} byte sequences copied from the game executable ({bytes} bytes in total)", all.len());
        assert!(readme.contains(&claim), "README legal notice must say: {claim}");
        let boot_bytes: usize = direct::SITES.iter().map(|s| s.bytes.len()).sum();
        let claim = format!("{} expected byte sequences ({boot_bytes} bytes in total)", direct::SITES.len());
        assert!(readme.contains(&claim), "README legal notice must say: {claim}");
    }

    #[test]
    fn every_code_site_lies_in_text_and_every_global_in_data() {
        let all = [COMMIT_RENDERED_FRAME, SCR_THREAD_UPDATE_ALL]
            .into_iter()
            .chain(CALLED_SITES)
            .chain(ANCHORS);
        for s in all {
            assert!(s.rva >= TEXT.0 && s.rva + s.bytes.len() <= TEXT.1, "{}", s.name);
            assert!(!s.bytes.is_empty());
        }
        for (rva, width) in DATA_GLOBALS {
            assert!(rva >= DATA.0 && rva + width <= DATA.1, "{rva:#x}");
        }
        assert!(DATA.1 <= PE_SIZE_OF_IMAGE as usize && TEXT.1 < DATA.0);
        let mut rvas: Vec<usize> = DATA_GLOBALS.iter().map(|g| g.0).collect();
        rvas.sort_unstable();
        rvas.dedup();
        assert_eq!(rvas.len(), DATA_GLOBALS.len(), "no global listed twice");
        // 8-byte globals are naturally aligned, so a plain load is atomic.
        for (rva, width) in DATA_GLOBALS {
            if width == 8 {
                assert_eq!(rva % 8, 0, "{rva:#x}");
            }
        }
        assert_eq!(cam_frame::DOF_DEFAULTS[0].to_bits(), 0x3FC0_0000);
        assert_eq!(cam_frame::DOF_DEFAULTS[2].to_bits(), 0x4CBE_BC20);
        assert_eq!(cam_frame::DOF_DEFAULTS[4].to_bits(), 0x3F80_0000);
        assert_eq!(cam_frame::DEFAULT_FOV.to_bits(), 0x4234_0000);
        assert_eq!(cam_frame::DOF_BLOCK + 16 * 4, 0xA0);
        assert_eq!(PREFERRED_BASE + PE_ENTRY_RVA as usize, 0x1_456A_1EC8);
    }

    /// RVA addressed by a RIP-relative operand: `disp32` at `at`, the next
    /// instruction at `next` (offsets within the site).
    fn rip(s: &CodeSite, at: usize, next: usize) -> usize {
        let d = i32::from_le_bytes(s.bytes[at..at + 4].try_into().unwrap());
        usize::try_from(s.rva as i64 + next as i64 + i64::from(d)).unwrap()
    }

    fn imm(s: &CodeSite, at: usize) -> usize {
        u32::from_le_bytes(s.bytes[at..at + 4].try_into().unwrap()) as usize
    }

    fn has(s: &CodeSite, at: usize, op: &[u8]) -> bool {
        s.bytes[at..].starts_with(op)
    }

    #[test]
    fn settings_sites_prove_every_settings_address() {
        use benchflight_model::settings as model;
        use settings::*;
        // holder -> manager -> update slot.
        assert!(has(&HOLDER_THUNK, 0, &[0x48, 0x8B, 0x05])); // mov rax,[rip+d32]
        assert_eq!(rip(&HOLDER_THUNK, 3, 7), HOLDER);
        assert!(has(&HOLDER_THUNK, 7, &[0x48, 0x8B, 0x48, HOLDER_MANAGER as u8])); // mov rcx,[rax+8]
        assert!(has(&HOLDER_THUNK, 11, &[0x48, 0x8B, 0x01, 0x48, 0xFF, 0x60, UPDATE_SLOT as u8])); // jmp [rax+0x18]
        // Constructor: both vtables and the block size.
        assert!(has(&MANAGER_CTOR, 7, &[0x48, 0x8D, 0x05])); // lea rax,[rip+d32]
        assert_eq!(rip(&MANAGER_CTOR, 10, 14), MANAGER_VTABLE);
        assert!(has(&MANAGER_CTOR, 14, &[0x48, 0x89, 0xCE, 0x48, 0x89, 0x01])); // mov rsi,rcx; mov [rcx],rax
        assert!(has(&MANAGER_CTOR, 29, &[0x48, 0x8D, 0x8E])); // lea rcx,[rsi+d32] (memset target)
        assert_eq!(imm(&MANAGER_CTOR, 32), CURRENT_BLOCK + 8);
        assert!(has(&MANAGER_CTOR, 36, &[0x41, 0xB8])); // mov r8d,imm32 (memset size)
        assert_eq!(imm(&MANAGER_CTOR, 38) + 8, model::BLOCK_SIZE);
        assert!(has(&MANAGER_CTOR, 51, &[0x48, 0x8D, 0x1D])); // lea rbx,[rip+d32]
        assert_eq!(rip(&MANAGER_CTOR, 54, 58), BLOCK_VTABLE);
        assert!(has(&MANAGER_CTOR, 65, &[0x48, 0x89, 0x9E])); // mov [rsi+d32],rbx
        assert_eq!(imm(&MANAGER_CTOR, 68), CURRENT_BLOCK);
        // The getter the title reads its settings through.
        assert!(has(&CURRENT_GETTER, 0, &[0x48, 0x8D, 0x81])); // lea rax,[rcx+d32]
        assert_eq!((imm(&CURRENT_GETTER, 3), CURRENT_GETTER.bytes[7]), (CURRENT_BLOCK, 0xC3));
        // Update: pending flag -> apply -> flag cleared.
        assert!(has(&UPDATE, 0, &[0x80, 0xBE])); // cmp byte [rsi+d32],1
        assert_eq!((imm(&UPDATE, 2), UPDATE.bytes[6]), (PENDING_APPLY, 1));
        assert_eq!((UPDATE.bytes[27], rip(&UPDATE, 28, 32)), (0xE8, APPLY_PENDING.rva));
        assert!(has(&UPDATE, 32, &[0xC6, 0x86])); // mov byte [rsi+d32],0
        assert_eq!((imm(&UPDATE, 34), UPDATE.bytes[38]), (PENDING_APPLY, 0));
        const { assert!(UPDATE.rva > UPDATE_FN && UPDATE.rva - UPDATE_FN < 0x40, "inside the update") };
        // Apply pending: blocked by a pending restart, applies the pending block.
        assert!(has(&APPLY_PENDING, 0, &[0x80, 0xB9])); // cmp byte [rcx+d32],0
        assert_eq!((imm(&APPLY_PENDING, 2), APPLY_PENDING.bytes[6]), (RESTART_PENDING, 0));
        assert!(has(&APPLY_PENDING, 10, &[0x48, 0x8D, 0x91])); // lea rdx,[rcx+d32]
        assert_eq!(imm(&APPLY_PENDING, 13), PENDING_BLOCK);
        assert_eq!(APPLY_PENDING.bytes[20], 0xE9); // jmp rel32
        let apply = rip(&APPLY_PENDING, 21, 25);
        // Set: pending block + flag, or restart flag + restart block.
        assert!(has(&SET, 0, &[0x48, 0x8D, 0x8E])); // lea rcx,[rsi+d32]
        assert_eq!(imm(&SET, 3), PENDING_BLOCK);
        assert_eq!(SET.bytes[10], 0xE8);
        let copy = rip(&SET, 11, 15);
        assert!(has(&SET, 15, &[0xC6, 0x86]) && has(&SET, 24, &[0xC6, 0x86])); // mov byte [rsi+d32],imm8
        assert_eq!((imm(&SET, 17), SET.bytes[21]), (PENDING_APPLY, 1));
        assert_eq!((imm(&SET, 26), SET.bytes[30]), (RESTART_PENDING, 1));
        assert!(has(&SET, 31, &[0x48, 0x81, 0xC6])); // add rsi,imm32
        assert_eq!(imm(&SET, 34), RESTART_BLOCK);
        assert_eq!(PENDING_BLOCK - CURRENT_BLOCK, model::BLOCK_SIZE);
        assert_eq!(RESTART_BLOCK - PENDING_BLOCK, model::BLOCK_SIZE);
        const { assert!(RESTART_BLOCK + model::BLOCK_SIZE <= PENDING_APPLY && PENDING_APPLY < RESTART_PENDING) };
        // Apply: the same copy into the current block, then its system part.
        assert!(apply < APPLY_CURRENT.rva && APPLY_CURRENT.rva - apply < 0x800, "inside the apply");
        assert!(has(&APPLY_CURRENT, 12, &[0x4C, 0x8D, 0xA6])); // lea r12,[rsi+d32]
        assert_eq!(imm(&APPLY_CURRENT, 15), CURRENT_BLOCK);
        assert!(has(&APPLY_CURRENT, 19, &[0x4C, 0x89, 0xF2])); // mov rdx,r14 (the new settings)
        assert!(has(&APPLY_CURRENT, 137, &[0x4C, 0x89, 0xE1])); // mov rcx,r12
        assert_eq!((APPLY_CURRENT.bytes[210], rip(&APPLY_CURRENT, 211, 215)), (0xE8, copy));
        assert!(has(&APPLY_CURRENT, 194, &[0x8B, 0x86])); // the old base profile is kept
        assert_eq!(imm(&APPLY_CURRENT, 196), CURRENT_BLOCK + model::BASE_PROFILE_OFFSET);
        assert!(has(&APPLY_CURRENT, 233, &[0x48, 0x81, 0xC6])); // add rsi,imm32
        assert_eq!(imm(&APPLY_CURRENT, 236), CURRENT_BLOCK + model::SYSTEM_PART);
        assert_eq!(rip(&APPLY_CURRENT, 246, 250), APPLY_SYSTEM.rva);
        // System part: output and scaling, at the model's field offsets.
        assert!(has(&APPLY_SYSTEM, 16, &[0x48, 0x89, 0xCE])); // mov rsi,rcx
        assert!(has(&APPLY_SYSTEM, 139, &[0x8B, 0x0D])); // mov ecx,[rip+d32]
        assert_eq!(rip(&APPLY_SYSTEM, 141, 145), OUTPUT_W);
        assert!(has(&APPLY_SYSTEM, 145, &[0x8B, 0x86]) && has(&APPLY_SYSTEM, 155, &[0x8B, 0x96]));
        let output_field = model::SYSTEM_PART + imm(&APPLY_SYSTEM, 147);
        assert_eq!(model::SYSTEM_PART + imm(&APPLY_SYSTEM, 157), output_field + 4);
        assert_eq!(rip(&APPLY_SYSTEM, 162, 166), OUTPUT_WRITER.rva);
        assert_eq!(rip(&APPLY_SYSTEM, 176, 180), OUTPUT_H);
        assert_eq!(rip(&APPLY_SYSTEM, 185, 189), OUTPUT_WRITER.rva);
        assert!(has(&APPLY_SYSTEM, 239, &[0x8B, 0x8E])); // mov ecx,[rsi+d32]
        let scaling_field = model::SYSTEM_PART + imm(&APPLY_SYSTEM, 241);
        assert_eq!(rip(&APPLY_SYSTEM, 246, 250), SCALING_WRITER.rva);
        let offset = |key: &str| model::FIELDS.iter().find(|f| f.key() == key).unwrap().offset;
        assert_eq!(offset("video.resolutionFullscreen"), output_field);
        assert_eq!(offset("advanced.scalingMode"), scaling_field);
        // Writers of the applied values and the render size.
        assert!(has(&OUTPUT_WRITER, 0, &[0x89, 0x0D]) && has(&OUTPUT_WRITER, 6, &[0x89, 0x15]));
        assert_eq!((rip(&OUTPUT_WRITER, 2, 6), rip(&OUTPUT_WRITER, 8, 12)), (OUTPUT_W, OUTPUT_H));
        assert!(has(&SCALING_WRITER, 0, &[0x89, 0x0D]));
        assert_eq!(rip(&SCALING_WRITER, 2, 6), SCALING_APPLIED);
        assert!(has(&RENDER_SIZE, 20, &[0x89, 0x05]) && has(&RENDER_SIZE, 62, &[0x89, 0x05])); // mov [rip+d32],eax
        assert_eq!((rip(&RENDER_SIZE, 22, 26), rip(&RENDER_SIZE, 64, 68)), (RENDER_W, RENDER_H));
        assert!(has(&RENDER_SIZE, 28, &[0x48, 0x8D, 0x0D]) && has(&RENDER_SIZE, 39, &[0x48, 0x8D, 0x15]));
        assert_eq!((rip(&RENDER_SIZE, 31, 35), rip(&RENDER_SIZE, 42, 46)), (RENDER_W, RENDER_H));
        // Base profile: X unless the device query says Series S.
        assert!(has(&BASE_PROFILE, 17, &[0x83, 0xF8, 0x02])); // cmp eax,2
        assert!(has(&BASE_PROFILE, 20, &[0xB8]) && has(&BASE_PROFILE, 25, &[0xBA]));
        assert_eq!(imm(&BASE_PROFILE, 21) as u32, model::SERIES_X_PROFILE);
        assert_eq!(imm(&BASE_PROFILE, 26) as u32, model::SERIES_S_PROFILE);
        assert!(has(&BASE_PROFILE, 36, &[0x0F, 0x44, 0xD0])); // cmove edx,eax
        assert!(has(&BASE_PROFILE, 39, &[0x89, 0x96])); // mov [rsi+d32],edx
        assert_eq!(imm(&BASE_PROFILE, 41), model::BASE_PROFILE_OFFSET);
        const { assert!(model::BASE_PROFILE_OFFSET + 4 <= model::BLOCK_SIZE) };
        assert_eq!(VTABLE_SLOTS[1], (MANAGER_VTABLE + 0x48, CURRENT_GETTER.rva));
    }

    #[test]
    fn settings_sites_globals_and_vtables_lie_in_their_sections() {
        let benchmark: Vec<CodeSite> = [COMMIT_RENDERED_FRAME, SCR_THREAD_UPDATE_ALL]
            .into_iter()
            .chain(CALLED_SITES)
            .chain(ANCHORS)
            .collect();
        for (i, s) in settings::SITES.iter().enumerate() {
            assert!(s.rva >= TEXT.0 && s.rva + s.bytes.len() <= TEXT.1, "{}", s.name);
            assert!(s.name.starts_with("settings:") && s.bytes.len() >= 7, "{}", s.name);
            let overlaps = |o: &CodeSite| s.rva < o.rva + o.bytes.len() && o.rva < s.rva + s.bytes.len();
            assert!(!benchmark.iter().any(overlaps), "{}", s.name);
            assert!(!settings::SITES[i + 1..].iter().any(overlaps), "{}", s.name);
        }
        for (rva, width) in settings::GLOBALS {
            assert!(rva >= DATA.0 && rva + width <= DATA.1 && rva % width == 0, "{rva:#x}");
            assert!(!DATA_GLOBALS.iter().any(|g| g.0 == rva), "{rva:#x}");
        }
        for vt in [settings::MANAGER_VTABLE, settings::BLOCK_VTABLE] {
            assert!(vt >= RDATA.0 && vt + 8 <= RDATA.1 && vt % 8 == 0, "{vt:#x}");
        }
        for (slot, f) in settings::VTABLE_SLOTS {
            assert!(slot >= RDATA.0 && slot + 8 <= RDATA.1 && slot % 8 == 0, "{slot:#x}");
            assert!(f >= TEXT.0 && f < TEXT.1, "{f:#x}");
        }
        assert!(TEXT.1 <= RDATA.0 && RDATA.1 <= DATA.0);
    }

    #[test]
    fn startup_sites_prove_every_address_and_offset() {
        use startup::*;
        let off = |s: &CodeSite, at: usize| imm(s, at);
        // The scheduler loop: count, array, free slots, ended states, kill entry.
        assert!(has(&UPDATE_LOOP, 0, &[0x44, 0x0F, 0xB7, 0x05])); // movzx r8d,word [rip+d32]
        assert_eq!(rip(&UPDATE_LOOP, 4, 8), THREAD_COUNT);
        assert!(has(&UPDATE_LOOP, 24, &[0x66, 0x83, 0x3D])); // cmp word [rip+d32],0
        assert_eq!((rip(&UPDATE_LOOP, 27, 32), UPDATE_LOOP.bytes[31]), (THREAD_COUNT, 0));
        assert!(has(&UPDATE_LOOP, 51, &[0x48, 0x8B, 0x05])); // mov rax,[rip+d32]
        assert_eq!(rip(&UPDATE_LOOP, 54, 58), THREADS);
        assert!(has(&UPDATE_LOOP, 58, &[0x4A, 0x8B, 0x3C, 0xF8])); // mov rdi,[rax+r15*8]
        assert!(has(&UPDATE_LOOP, 62, &[0x83, 0xBF])); // cmp dword [rdi+d32],0
        assert_eq!((off(&UPDATE_LOOP, 64), UPDATE_LOOP.bytes[68]), (THREAD_ID, 0));
        for (at, state) in [(71, STATE_ENDED), (81, STATE_ENDED + 1)] {
            assert!(has(&UPDATE_LOOP, at, &[0x8A, 0x87])); // mov al,[rdi+d32]
            assert_eq!(off(&UPDATE_LOOP, at + 2), THREAD_STATE);
            assert_eq!(&UPDATE_LOOP.bytes[at + 6..at + 8], &[0x3C, state]); // cmp al,state
        }
        // mov rax,[rdi]; mov rcx,rdi; call [rax+0x50]
        assert!(has(&UPDATE_LOOP, 91, &[0x48, 0x8B, 0x07, 0x48, 0x89, 0xF9, 0xFF, 0x50, KILL_SLOT as u8]));
        assert_eq!(UPDATE_LOOP.rva, SCR_THREAD_UPDATE_ALL.rva + 0x31);
        assert_eq!(ANCHOR_SCR_BODY.rva + ANCHOR_SCR_BODY.bytes.len(), UPDATE_LOOP.rva - 1);
        // The lookup by name hash.
        assert!(has(&HASH_LOOKUP, 0, &[0x0F, 0xB7, 0x0D])); // movzx ecx,word [rip+d32]
        assert_eq!(rip(&HASH_LOOKUP, 3, 7), THREAD_COUNT);
        assert!(has(&HASH_LOOKUP, 18, &[0x4C, 0x8B, 0x05])); // mov r8,[rip+d32]
        assert_eq!(rip(&HASH_LOOKUP, 21, 25), THREADS);
        assert!(has(&HASH_LOOKUP, 28, &[0x4B, 0x8B, 0x14, 0xC8])); // mov rdx,[r8+r9*8]
        assert!(has(&HASH_LOOKUP, 32, &[0x39, 0x82])); // cmp [rdx+d32],eax
        assert_eq!(off(&HASH_LOOKUP, 34), THREAD_NAME_HASH);
        // The title's own kill-all loop: every used slot, no state test.
        assert!(has(&KILL_ALL, 0, &[0x48, 0x8B, 0x15])); // mov rdx,[rip+d32]
        assert_eq!(rip(&KILL_ALL, 3, 7), THREADS);
        assert!(has(&KILL_ALL, 11, &[0x48, 0x8B, 0x0C, 0xF2])); // mov rcx,[rdx+rsi*8]
        assert!(has(&KILL_ALL, 15, &[0x83, 0xB9])); // cmp dword [rcx+d32],0
        assert_eq!((off(&KILL_ALL, 17), KILL_ALL.bytes[21]), (THREAD_ID, 0));
        assert_eq!(KILL_ALL.bytes[22], 0x75); // jne rel8: a used slot goes to the kill call
        assert_eq!(24 + usize::from(KILL_ALL.bytes[23]), 34);
        assert_eq!(KILL_ALL.bytes[30], 0x72); // jb rel8: back to the slot load
        assert_eq!(32 - (0x100 - usize::from(KILL_ALL.bytes[31])), 11);
        assert!(has(&KILL_ALL, 34, &[0x48, 0x8B, 0x01, 0xFF, 0x50, KILL_SLOT as u8])); // mov rax,[rcx]; call [rax+0x50]
        // The fade check: thunk to its body, which takes no argument.
        assert_eq!(FADED_OUT.bytes[0], 0xE9);
        assert_eq!(rip(&FADED_OUT, 1, 5), FADED_OUT_BODY.rva);
        assert!(has(&FADED_OUT_BODY, 0, &[0x48, 0x83, 0xEC, 0x28, 0xE8])); // sub rsp,0x28; call (no argument set up)
        assert!(has(&FADED_OUT_BODY, 31, &[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0xC3])); // xor eax,eax; add; ret
        // RENDER_SCRIPT_CAMS: five pushes and 0x40, so [rsp+0x90] / [rsp+0x98]
        // are the fifth and sixth argument; then the unchecked director.
        assert!(has(&RENDER_SCRIPT_CAMS, 0, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x40]));
        let frame = 5 * 8 + 0x40;
        assert!(has(&RENDER_SCRIPT_CAMS, 13, &[0x40, 0x8A, 0xAC, 0x24])); // mov bpl,[rsp+d32]
        assert_eq!(off(&RENDER_SCRIPT_CAMS, 17) - frame, 0x28);
        assert!(has(&RENDER_SCRIPT_CAMS, 21, &[0x44, 0x8B, 0xB4, 0x24])); // mov r14d,[rsp+d32]
        assert_eq!(off(&RENDER_SCRIPT_CAMS, 25) - frame, 0x30);
        assert!(has(&RENDER_SCRIPT_CAMS, 34, &[0x89, 0xCF])); // mov edi,ecx (render)
        assert!(has(&RENDER_SCRIPT_CAMS, 44, &[0x84, 0xD2])); // test dl,dl (ease)
        assert_eq!(RENDER_SCRIPT_CAMS.bytes[49], 0xE8);
        assert_eq!(rip(&RENDER_SCRIPT_CAMS, 50, 54), DIRECTOR_GETTER.rva);
        assert!(has(&RENDER_SCRIPT_CAMS, 54, &[0x44, 0x89, 0xB0])); // mov [rax+d32],r14d: no null check
        assert!(has(&DIRECTOR_GETTER, 0, &[0x48, 0x8B, 0x05])); // mov rax,[rip+d32]
        assert_eq!((rip(&DIRECTOR_GETTER, 3, 7), DIRECTOR_GETTER.bytes[7]), (CAM_DIRECTOR, 0xC3));
        // The story script's hash is the title's joaat of its name.
        assert_eq!(crate::startup::joaat("story000"), STORY000);
    }

    #[test]
    fn startup_sites_and_globals_lie_in_their_sections() {
        let others: Vec<CodeSite> = [COMMIT_RENDERED_FRAME, SCR_THREAD_UPDATE_ALL]
            .into_iter()
            .chain(CALLED_SITES)
            .chain(ANCHORS)
            .chain(settings::SITES)
            .collect();
        for (i, s) in startup::SITES.iter().enumerate() {
            assert!(s.rva >= TEXT.0 && s.rva + s.bytes.len() <= TEXT.1, "{}", s.name);
            assert!(s.name.starts_with("startup:") && s.bytes.len() >= 5, "{}", s.name);
            let overlaps = |o: &CodeSite| s.rva < o.rva + o.bytes.len() && o.rva < s.rva + s.bytes.len();
            assert!(!others.iter().any(overlaps), "{}", s.name);
            assert!(!startup::SITES[i + 1..].iter().any(overlaps), "{}", s.name);
        }
        for (rva, width) in startup::GLOBALS {
            assert!(rva >= DATA.0 && rva + width <= DATA.1 && rva % width == 0, "{rva:#x}");
            assert!(!DATA_GLOBALS.iter().any(|g| g.0 == rva), "{rva:#x}");
            assert!(!settings::GLOBALS.iter().any(|g| g.0 == rva), "{rva:#x}");
        }
        assert_eq!(startup::THREAD_COUNT, startup::THREADS + 8);
    }
    #[test]
    fn anchors_are_distinct_and_long_enough_to_be_unique() {
        for a in ANCHORS {
            assert!(a.bytes.len() >= 32, "{}", a.name);
        }
        assert_ne!(ANCHORS[0].bytes, ANCHORS[1].bytes);
        // The weather anchor starts with the exact prologue used for calls.
        assert!(ANCHOR_WEATHER.bytes.starts_with(WEATHER_FIND_TYPE.bytes));
    }
}
