// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything BenchFlight knows about title build 1.0.2.1
//! (`game_scarlett_master.exe`, SHA-256 `e95020b2...a08993`, preferred image
//! base `0x140000000`). Single source of truth: every RVA, prologue and
//! struct offset below was checked byte for byte in Ghidra (see
//! `docs/ARCHITECTURE.md`, section "Binary verification").
//!
//! RVAs are relative to the image base, which differs between ports.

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
pub const PE_CHECKSUM: u32 = 0x072A_A97F;
pub const PE_ENTRY_RVA: u32 = 0x056A_1EC8;
pub const BUILD_NAME: &str = "1.0.2.1";
pub const TITLE_SHA256: &str = "e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993";
/// `.text` `[start, end)` (VirtualAddress, VirtualSize 0x05F3F966).
pub const TEXT: (usize, usize) = (0x0000_1000, 0x05F4_0966);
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

/// `CWeather`: type count (`u32`), types array (`ptr`, stride 0x38, hash at +0).
pub const WEATHER_NUM_TYPES: usize = 0x0AB4_5E80;
pub const WEATHER_TYPES: usize = 0x0AB4_5EB8;
pub const WEATHER_TYPE_STRIDE: usize = 0x38;
pub const WEATHER_PREV: usize = 0x0AB4_6190;
pub const WEATHER_NEXT: usize = 0x0AB4_6194;
pub const WEATHER_FORCED: usize = 0x0AB4_61CC;
pub const WEATHER_FROZEN: usize = 0x0AB4_61D0;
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

/// All `.data` RVAs touched by BenchFlight (with access width).
pub const DATA_GLOBALS: [(usize, usize); 21] = [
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
    (WEATHER_FORCED, 4),
    (WEATHER_FROZEN, 1),
    (WEATHER_WET_A, 4),
    (WEATHER_WET_B, 4),
    (DOF_MANAGER, 8),
    (PED_COMP_STRIDE, 4),
    (PED_COMP_MAP, 8),
    (PED_COMP_POOLS, 8),
];

#[cfg(test)]
mod tests {
    use super::*;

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
