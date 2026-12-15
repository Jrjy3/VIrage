// SPDX-License-Identifier: GPL-3.0-or-later
//! The title's settings as a run measured them (roadmap F6): a decoded copy
//! of the settings manager's current block, the settings fingerprint, the
//! standard benchmark profiles and the comparability seal.
//!
//! Where the numbers come from (title build 1.0.2.1; every location below
//! was checked in the binary, see `docs/ARCHITECTURE.md`, "Settings
//! reader"):
//! - The settings manager keeps the settings in effect in its *current
//!   block* (manager + `0x848`): an 8-byte vtable and a `0x6F0`-byte body
//!   ([`BLOCK_SIZE`]). A change is applied by copying a whole block into it;
//!   the same apply call hands block + `0x450` ([`SYSTEM_PART`]) to the
//!   function that sets the output size (block `0x654`/`0x658`), the
//!   scaling mode (`0x594`) and the frame-rate limit (`0x660`).
//! - The 117 members of the three reflected parser structures `graphics`,
//!   `advanced` and `video` ([`FIELDS`]): offset, type and name from the
//!   title's own reflection data, every name checked against the
//!   Jenkins one-at-a-time hash the title stores with it ([`joaat`]).
//! - The base profile the title loaded: block + `0x6F0`
//!   ([`SERIES_S_PROFILE`] when the device reports itself as a Series S,
//!   [`SERIES_X_PROFILE`] for every other device type).
//! - The applied output size, scaling mode and final render size: `.data`
//!   globals the title writes from that block (see the `.asi` reader).
//!
//! Nothing here touches the game: the `.asi` hands in the raw bytes
//! ([`Raw`]); the run document stores the decoded members only (never the
//! raw block: it also holds pointers and a string the reader does not
//! decode), and the verifier recomputes fingerprint, label, compliance and
//! seal from them.

use serde_json::{Map, Value, json};

use crate::framegen::FrameGenCheck;
use crate::report::{canonical_json, report_sha256, sha256_hex};

/// `settings.method` in the run document.
pub const METHOD: &str = "settings_manager_current_block";
/// Size of a settings block: vtable (8 bytes) + `0x6F0`-byte body (the
/// manager constructor clears exactly `0x6F0` bytes after the vtable, and
/// the pending (`+0xF40`) and restart (`+0x1638`) blocks follow the current
/// one at this stride).
pub const BLOCK_SIZE: usize = 0x6F8;
/// Offset of the base profile hash in a block (`FUN_145B56BC0`:
/// `mov [rsi+0x6F0], edx`).
pub const BASE_PROFILE_OFFSET: usize = 0x6F0;
/// Base profile of a device that reports itself as Xbox Series S: device
/// type 6 of the title's device query `FUN_1455DEB88`, which maps the
/// registry value `HKLM\Software\Microsoft\Windows NT\CurrentVersion\OEM`
/// `ConsoleMode` = `0x60` to 6. A port without that value is device type 1
/// (PC) and gets [`SERIES_X_PROFILE`].
pub const SERIES_S_PROFILE: u32 = 0xDEAD_BEEF;
/// Base profile of every other device type (Series X, devkit, PC).
pub const SERIES_X_PROFILE: u32 = 0xBEEF_BABE;
/// Block offset of the part the apply function receives (`block + 0x450`).
pub const SYSTEM_PART: usize = 0x450;

/// Decoded type of a member (parser type in brackets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `bool` (0): one byte.
    Bool,
    /// `u32` (6).
    U32,
    /// `s32` (5).
    S32,
    /// `f32` (7).
    F32,
    /// Enum (0x0E) of the shared quality table [`QUALITY`].
    Quality,
    /// Enum (0x0E) of the scaling table [`SCALING`].
    Scaling,
    /// 8-byte structure (0x0C) read as two `u32`; for
    /// `resolutionFullscreen` width and height (the apply function passes
    /// them to the output-size writer).
    Pair,
}

impl Kind {
    /// Bytes read for the member.
    pub fn size(self) -> usize {
        match self {
            Self::Bool => 1,
            Self::Pair => 8,
            _ => 4,
        }
    }
}

/// One reflected member of the settings block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    /// Offset in the block.
    pub offset: usize,
    pub group: &'static str,
    pub name: &'static str,
    pub kind: Kind,
    /// Name hash stored in the title's member descriptor (`joaat(name)`).
    pub hash: u32,
}

impl Field {
    /// `group.name`, the key used in diffs and comparisons.
    pub fn key(&self) -> String {
        format!("{}.{}", self.group, self.name)
    }
}

const fn f(offset: usize, group: &'static str, name: &'static str, kind: Kind, hash: u32) -> Field {
    Field { offset, group, name, kind, hash }
}

/// A reflected structure inside the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    pub name: &'static str,
    /// Offset of the structure in the block.
    pub offset: usize,
    pub size: usize,
    pub members: usize,
}

/// The three structures, back to back (`0x460..0x668`).
pub const GROUPS: [Group; 3] = [
    Group { name: "graphics", offset: 0x460, size: 0x80, members: 28 },
    Group { name: "advanced", offset: 0x4E0, size: 0x148, members: 80 },
    Group { name: "video", offset: 0x628, size: 0x40, members: 9 },
];

use Kind::{Bool, F32, Pair, Quality, S32, Scaling, U32};

/// Every member of the three structures, in block order.
pub const FIELDS: [Field; 117] = [
    f(0x470, "graphics", "hdr", Bool, 0xE65683E1),
    f(0x474, "graphics", "hdrIntensity", U32, 0x374DA11D),
    f(0x478, "graphics", "hdrPeakBrightnessUIDefaultNits", U32, 0xA71E6C3F),
    f(0x47C, "graphics", "hdrPeakBrightnessGameDefaultNits", U32, 0x742B9024),
    f(0x480, "graphics", "hdrPeakBrightnessManuallyChanged", Bool, 0xAA482BDF),
    f(0x484, "graphics", "hdrPeakBrightness", U32, 0xC6D21CBA),
    f(0x488, "graphics", "hdrBlackLevels", U32, 0x1E69F8C2),
    f(0x48C, "graphics", "hdrFilmicMode", Bool, 0x781C1BB9),
    f(0x490, "graphics", "gamma", U32, 0x606AE898),
    f(0x494, "graphics", "ambientLightingQuality", Quality, 0x1D63B691),
    f(0x498, "graphics", "anisotropicFiltering", U32, 0xC46AB757),
    f(0x49C, "graphics", "desiredFPS", U32, 0x64C0D88E),
    f(0x4A0, "graphics", "directionalShadowQuality", Quality, 0x2ACED5F9),
    f(0x4A4, "graphics", "fsrQuality", U32, 0x7CEFDA56),
    f(0x4A8, "graphics", "globalIlluminationQuality", Quality, 0x088B16FA),
    f(0x4AC, "graphics", "graphicsQualityPreset", F32, 0x6FA300DC),
    f(0x4B0, "graphics", "hairQuality", Quality, 0xA00C8E0E),
    f(0x4B4, "graphics", "lightingQuality", Quality, 0xA783E57D),
    f(0x4B8, "graphics", "localShadowQuality", Quality, 0x82FBA7F0),
    f(0x4BC, "graphics", "mirrorQuality", Quality, 0xAEB52773),
    f(0x4C0, "graphics", "particleQuality", Quality, 0x07E09260),
    f(0x4C4, "graphics", "reflectionQuality", Quality, 0xE8ED5F16),
    f(0x4C8, "graphics", "subsurfaceScatterQuality", Quality, 0x76E4A5A4),
    f(0x4CC, "graphics", "taa", Quality, 0x186DD95B),
    f(0x4D0, "graphics", "tessellation", Quality, 0x36E524DB),
    f(0x4D4, "graphics", "textureQuality", Quality, 0x8605863E),
    f(0x4D8, "graphics", "volumetricsQuality", Quality, 0x9FA6FD24),
    f(0x4DC, "graphics", "waterQuality", Quality, 0xFBBA0E4B),
    f(0x4F0, "advanced", "asyncComputeEnabled", Bool, 0x2FCE5D4F),
    f(0x4F4, "advanced", "alphaTransmission", Quality, 0xCE1EB1E5),
    f(0x4F8, "advanced", "bvhQuality", Quality, 0x630804F1),
    f(0x4FC, "advanced", "damageModelsEnabled", Bool, 0x05524475),
    f(0x500, "advanced", "decalQuality", Quality, 0xA35876D3),
    f(0x504, "advanced", "decorationResolutionShift", S32, 0xAC8EDF97),
    f(0x508, "advanced", "deepsurfaceQuality", Quality, 0xC2DA44E4),
    f(0x50C, "advanced", "directionalScreenSpaceShadowQuality", F32, 0x7AFF09DC),
    f(0x510, "advanced", "fsrSharpen", F32, 0x60AA515D),
    f(0x514, "advanced", "furDisplayQuality", Quality, 0x7F0DBEE6),
    f(0x518, "advanced", "grassLod", F32, 0xE19D3DA4),
    f(0x51C, "advanced", "hairGpuMemoryBudget", Quality, 0x04068FA6),
    f(0x520, "advanced", "hairSimulationQuality", Quality, 0x29B7A96C),
    f(0x524, "advanced", "lodScale", F32, 0x7EACF84B),
    f(0x528, "advanced", "texLodScale_Global", F32, 0x0DDBCA1A),
    f(0x52C, "advanced", "texLodScale_Mat_High", F32, 0x4704EBE7),
    f(0x530, "advanced", "texLodScale_Mat_Med", F32, 0xC16B86BB),
    f(0x534, "advanced", "texLodScale_Mat_Low", F32, 0xC5F86125),
    f(0x538, "advanced", "texLodScale_Buildings", F32, 0x88776D5B),
    f(0x53C, "advanced", "texLodScale_Objects", F32, 0x9FF52FCB),
    f(0x540, "advanced", "texLodScale_HD", F32, 0xD1EFEAA1),
    f(0x544, "advanced", "texLodScale_OrphanHD", F32, 0x2F3AE89A),
    f(0x548, "advanced", "texLodScale_LOD", F32, 0x3CDBE783),
    f(0x54C, "advanced", "texLodScale_SLOD1", F32, 0xA7299373),
    f(0x550, "advanced", "texLodScale_SLOD2", F32, 0x1C7C7E17),
    f(0x554, "advanced", "texLodScale_SLOD3", F32, 0x0A3CD998),
    f(0x558, "advanced", "texLodScale_SLOD4", F32, 0x792DB76C),
    f(0x55C, "advanced", "smallCullThreshold", F32, 0x9FDE7360),
    f(0x560, "advanced", "maxTexUpgradesPerFrame", S32, 0xF8C7FBF1),
    f(0x564, "advanced", "textureStreamingQuality", Quality, 0xF4E93D4C),
    f(0x568, "advanced", "lensFlaresScreenResDivExponent", S32, 0x0AF3377D),
    f(0x56C, "advanced", "motionBlur", Bool, 0x7D932E4B),
    f(0x570, "advanced", "motionBlurLimit", F32, 0x263D396E),
    f(0x574, "advanced", "motionBlurScale", F32, 0x0A51158E),
    f(0x578, "advanced", "particleLightingQuality", Quality, 0xC42D85EF),
    f(0x57C, "advanced", "pedMaxTextureQuality", Quality, 0xA8D2E681),
    f(0x580, "advanced", "pedPropMaxTextureQuality", Quality, 0xB44951E0),
    f(0x584, "advanced", "POMQuality", Quality, 0xAA0A86F2),
    f(0x588, "advanced", "rtDirectionalShadows", Quality, 0x8705A3E2),
    f(0x58C, "advanced", "rtLocalShadows", Quality, 0xDBFCD010),
    f(0x590, "advanced", "rtLODLightShadows", Bool, 0x513D0A6C),
    f(0x591, "advanced", "rtDynamicShadows", Bool, 0xF8D9E6C0),
    f(0x594, "advanced", "scalingMode", Scaling, 0x56D25A85),
    f(0x598, "advanced", "scatteringVolumeQuality", Quality, 0x909D3A13),
    f(0x59C, "advanced", "shadowAlphaShadowQuality", Quality, 0x007DB903),
    f(0x5A0, "advanced", "shadowAlphaTintedShadows", Bool, 0xECF5F31E),
    f(0x5A4, "advanced", "shadowGrassShadows", Quality, 0x6DD58BC1),
    f(0x5A8, "advanced", "shadowLongShadows", Bool, 0xE565CABB),
    f(0x5A9, "advanced", "shadowParticleShadows", Bool, 0x8128BD6F),
    f(0x5AC, "advanced", "shadowSoftShadows", Quality, 0x335F99CF),
    f(0x5B0, "advanced", "sharpenEnabled", Bool, 0x9F9065EE),
    f(0x5B4, "advanced", "sharpenIntensity", F32, 0xBFA89537),
    f(0x5B8, "advanced", "ssroSampleCount", S32, 0x5463499D),
    f(0x5BC, "advanced", "terrainQuality", Quality, 0xDCFD7006),
    f(0x5C0, "advanced", "terrainShadowQuality", Quality, 0xE807892F),
    f(0x5C4, "advanced", "transferQueuesEnabled", Bool, 0x53AE4AF3),
    f(0x5C8, "advanced", "treeQuality", Quality, 0x765CFFC8),
    f(0x5CC, "advanced", "treeTessellationEnabled", Bool, 0x0DB52C49),
    f(0x5D0, "advanced", "imposterQuality", Quality, 0x6CBA1E7F),
    f(0x5D4, "advanced", "vehicleLodBias", F32, 0x925BAED0),
    f(0x5D8, "advanced", "vehicleMaxTextureQuality", Quality, 0x9BA9F5BD),
    f(0x5DC, "advanced", "vehicleHDCount", S32, 0xEB93B34F),
    f(0x5E0, "advanced", "volumetricsLightingQuality", Quality, 0x3D10726F),
    f(0x5E4, "advanced", "volumetricsRaymarchQuality", Quality, 0xA7B422A1),
    f(0x5E8, "advanced", "volumetricsRaymarchResolutionUnclamped", Bool, 0x8AC89895),
    f(0x5EC, "advanced", "waterLightingQuality", Quality, 0x8BCF9DA6),
    f(0x5F0, "advanced", "waterReflectionResX", S32, 0xE63A6729),
    f(0x5F4, "advanced", "waterReflectionResY", S32, 0xE0715B97),
    f(0x5F8, "advanced", "waterReflectionSSR", Bool, 0x31409A4F),
    f(0x5FC, "advanced", "waterReflectionQuality", Quality, 0x9F9F7544),
    f(0x600, "advanced", "waterRefractionQuality", Quality, 0x0726D16D),
    f(0x604, "advanced", "waterSimulationQuality", Quality, 0x1006514A),
    f(0x608, "advanced", "waterSurfaceWaveSimQuality", Quality, 0x830EE97F),
    f(0x60C, "advanced", "waterTessellationQuality", Quality, 0x3F4D345E),
    f(0x610, "advanced", "weaponMaxTextureQuality", Quality, 0xFDA664E0),
    f(0x614, "advanced", "worldHeightShadowQuality", F32, 0xF41AA961),
    f(0x618, "advanced", "mapMSAA", Bool, 0xE7782A0F),
    f(0x619, "advanced", "vrsEnabled", Bool, 0xF9700874),
    f(0x61C, "advanced", "timecycleQuality", Quality, 0x3B0AA836),
    f(0x620, "advanced", "manualMipBias", F32, 0xC0173716),
    f(0x638, "video", "uiOverlay", Bool, 0x091F9F90),
    f(0x63C, "video", "uiResolution", Pair, 0x138807B2),
    f(0x644, "video", "adapterIndex", U32, 0x7C9E4CAC),
    f(0x648, "video", "outputIndex", U32, 0xE6667002),
    f(0x64C, "video", "refreshRate", Pair, 0xF4DF495E),
    f(0x654, "video", "resolutionFullscreen", Pair, 0xD556D2EA),
    f(0x65C, "video", "tripleBuffered", Bool, 0x492F95E8),
    f(0x660, "video", "frameRateLimit", U32, 0x72A45E99),
    f(0x664, "video", "vSync", U32, 0xE9E67B25),
];

/// The shared quality enum (`0x146D70D18`, enum hash `0xAAE5818C`):
/// `(name, name hash)`; the value is the index.
pub const QUALITY: [(&str, u32); 6] = [
    ("Low", 0x0AD8_68C9),
    ("Medium", 0x0738_9E6D),
    ("High", 0xFC31_4AF3),
    ("Ultra", 0xC1A9_9B04),
    ("Custom", 0x3A2E_ED8B),
    ("Special", 0xC2E5_D217),
];

/// The scaling-mode enum (`0x146C36128`, enum hash `0x6C30B5B0`): render
/// size = output size x the ratio in the name (`Mode2o3` = 2/3); the value
/// is the index.
pub const SCALING: [(&str, u32); 16] = [
    ("Mode1o1", 0x6EA9_E725),
    ("Mode1o2", 0x1999_BD62),
    ("Mode2o3", 0x5837_FE46),
    ("Mode3o4", 0x39C6_54D3),
    ("Mode4o5", 0x5DC2_EA6F),
    ("Mode5o6", 0x7059_09AF),
    ("Mode7o8", 0x1489_9F0F),
    ("Mode9o10", 0xA5A1_04A4),
    ("Mode11o12", 0xDB69_8D09),
    ("Mode14o15", 0xECAE_AF01),
    ("Mode29o30", 0x2261_267A),
    ("Mode5o4", 0x8B8D_C018),
    ("Mode3o2", 0x5DF9_1D38),
    ("Mode7o4", 0xFD92_F11E),
    ("Mode2o1", 0x5E4E_0A86),
    ("Mode5o2", 0x2B37_7F6D),
];

/// Members recorded but left out of the fingerprint: display calibration
/// (HDR brightness, black level and gamma values, the "changed by the user"
/// flag of the brightness) and the choice of adapter and monitor (a
/// property of the machine, which `system` describes). They are still
/// listed by [`compare`] when they differ.
pub const NOT_FINGERPRINTED: [&str; 9] = [
    "graphics.hdrIntensity",
    "graphics.hdrPeakBrightnessUIDefaultNits",
    "graphics.hdrPeakBrightnessGameDefaultNits",
    "graphics.hdrPeakBrightnessManuallyChanged",
    "graphics.hdrPeakBrightness",
    "graphics.hdrBlackLevels",
    "graphics.gamma",
    "video.adapterIndex",
    "video.outputIndex",
];

/// Jenkins one-at-a-time hash over the bytes as they are (the title's
/// parser hashes member names case-sensitively).
pub fn joaat(s: &str) -> u32 {
    let mut h: u32 = 0;
    for b in s.bytes() {
        h = h.wrapping_add(u32::from(b));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

fn field_index(key: &str) -> Option<usize> {
    let (g, n) = key.split_once('.')?;
    FIELDS.iter().position(|f| f.group == g && f.name == n)
}

fn fingerprinted(f: &Field) -> bool {
    let key = f.key();
    !NOT_FINGERPRINTED.contains(&key.as_str())
}

/// `Series S`, `Series X` or `unknown`.
pub fn base_profile_name(hash: u32) -> &'static str {
    match hash {
        SERIES_S_PROFILE => "Series S",
        SERIES_X_PROFILE => "Series X",
        _ => "unknown",
    }
}

/// `2560x1440`.
pub fn res(p: [u32; 2]) -> String {
    format!("{}x{}", p[0], p[1])
}

/// `1440p` for a 16:9 size, `3440x1440` otherwise.
pub fn output_name(p: [u32; 2]) -> String {
    if p[1] > 0 && u64::from(p[0]) * 9 == u64::from(p[1]) * 16 {
        format!("{}p", p[1])
    } else {
        res(p)
    }
}

fn enum_json(table: &[(&str, u32)], v: u32) -> Value {
    table
        .get(v as usize)
        .map_or_else(|| json!(v), |(name, _)| json!(name))
}

fn enum_value(table: &[(&str, u32)], v: &Value) -> Option<u32> {
    match v {
        Value::String(s) => table.iter().position(|(n, _)| n == s).map(|i| i as u32),
        Value::Number(_) => v.as_u64().and_then(|n| u32::try_from(n).ok()),
        _ => None,
    }
}

/// An `f32` as JSON: the shortest decimal that reads back to the same
/// `f32` (`0.7`, not `0.699999988079071`); non-finite values as text.
fn f32_json(v: f32) -> Value {
    if v.is_finite() {
        json!(format!("{v}").parse::<f64>().unwrap_or(0.0))
    } else {
        json!(format!("{v}"))
    }
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn decode_field(block: &[u8], f: &Field) -> Value {
    let o = f.offset;
    match f.kind {
        Kind::Bool => json!(block[o] != 0),
        Kind::U32 => json!(u32_at(block, o)),
        Kind::S32 => json!(u32_at(block, o) as i32),
        Kind::F32 => f32_json(f32::from_bits(u32_at(block, o))),
        Kind::Quality => enum_json(&QUALITY, u32_at(block, o)),
        Kind::Scaling => enum_json(&SCALING, u32_at(block, o)),
        Kind::Pair => json!([u32_at(block, o), u32_at(block, o + 4)]),
    }
}

fn pair(v: &Value) -> Option<[u32; 2]> {
    let a = v.as_array()?;
    if a.len() != 2 {
        return None;
    }
    let n = |x: &Value| x.as_u64().and_then(|n| u32::try_from(n).ok());
    Some([n(&a[0])?, n(&a[1])?])
}

/// The canonical JSON of a stored member value, `None` if the value cannot
/// be one of this kind.
fn canonical_value(kind: Kind, v: &Value) -> Option<Value> {
    Some(match kind {
        Kind::Bool => json!(v.as_bool()?),
        Kind::U32 => json!(u32::try_from(v.as_u64()?).ok()?),
        Kind::S32 => json!(i32::try_from(v.as_i64()?).ok()?),
        Kind::F32 => match v {
            Value::Number(_) => f32_json(v.as_f64()? as f32),
            Value::String(s) => f32_json(s.parse::<f32>().ok().filter(|x| !x.is_finite())?),
            _ => return None,
        },
        Kind::Quality => enum_json(&QUALITY, enum_value(&QUALITY, v)?),
        Kind::Scaling => enum_json(&SCALING, enum_value(&SCALING, v)?),
        Kind::Pair => json!(pair(v)?),
    })
}

/// What the `.asi` reads, unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raw {
    /// The current block, [`BLOCK_SIZE`] bytes.
    pub block: Vec<u8>,
    /// Manager `+0x2488`: a change waits for the next update (set by the
    /// title's `set`, cleared by its update).
    pub pending_apply: bool,
    /// Manager `+0x248B`: a change needs a restart of the game; until then
    /// the update applies no further change.
    pub restart_pending: bool,
    /// Applied output size (`.data`, written only from block `0x654/0x658`).
    pub output: [u32; 2],
    /// Final render size (`.data`, output x scaling ratio, possibly
    /// replaced by the upscaler callback).
    pub render: [u32; 2],
    /// Applied scaling mode (`.data`, written from block `0x594`).
    pub scaling_applied: u32,
}

/// The decoded settings at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub base_profile: u32,
    /// One canonical JSON value per [`FIELDS`] entry.
    pub values: Vec<Value>,
    pub output: [u32; 2],
    pub render: [u32; 2],
    pub scaling_applied: u32,
    pub pending_apply: bool,
    pub restart_pending: bool,
}

impl Snapshot {
    pub fn decode(raw: &Raw) -> Result<Self, String> {
        if raw.block.len() != BLOCK_SIZE {
            return Err(format!("settings block has {} bytes, expected {BLOCK_SIZE}", raw.block.len()));
        }
        Ok(Self {
            base_profile: u32_at(&raw.block, BASE_PROFILE_OFFSET),
            values: FIELDS.iter().map(|f| decode_field(&raw.block, f)).collect(),
            output: raw.output,
            render: raw.render,
            scaling_applied: raw.scaling_applied,
            pending_apply: raw.pending_apply,
            restart_pending: raw.restart_pending,
        })
    }

    /// A member by `group.name`.
    pub fn value(&self, key: &str) -> Option<&Value> {
        self.values.get(field_index(key)?)
    }

    pub fn motion_blur(&self) -> Option<bool> {
        self.value("advanced.motionBlur")?.as_bool()
    }

    /// `video.resolutionFullscreen`: the output size the settings ask for.
    pub fn output_setting(&self) -> Option<[u32; 2]> {
        pair(self.value("video.resolutionFullscreen")?)
    }

    pub fn scaling_setting(&self) -> Option<u32> {
        enum_value(&SCALING, self.value("advanced.scalingMode")?)
    }

    fn quality(&self, key: &str) -> String {
        self.value(key).map_or("?".to_owned(), |v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut groups: Map<String, Value> = Map::new();
        for g in GROUPS {
            groups.insert(g.name.to_owned(), json!({}));
        }
        for (f, v) in FIELDS.iter().zip(&self.values) {
            groups[f.group][f.name] = v.clone();
        }
        let mut doc = json!({
            "base_profile": base_profile_name(self.base_profile),
            "base_profile_hash": format!("{:#010x}", self.base_profile),
            "applied": {
                "output": self.output,
                "render": self.render,
                "scaling_mode": enum_json(&SCALING, self.scaling_applied),
            },
            "pending_apply": self.pending_apply,
            "restart_pending": self.restart_pending,
        });
        for (k, v) in groups {
            doc[k] = v;
        }
        doc
    }

    /// Reads a snapshot back from its JSON (the verifier). Values are
    /// normalised to their canonical form, so a stored value that is not
    /// canonical shows up as a difference when the member is recomputed.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let hash = v
            .get("base_profile_hash")
            .and_then(Value::as_str)
            .and_then(|h| h.strip_prefix("0x"))
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .ok_or("settings snapshot: base_profile_hash missing")?;
        let mut values = Vec::with_capacity(FIELDS.len());
        for f in &FIELDS {
            let raw = v
                .get(f.group)
                .and_then(|g| g.get(f.name))
                .ok_or_else(|| format!("settings snapshot: {} missing", f.key()))?;
            values.push(
                canonical_value(f.kind, raw).ok_or_else(|| format!("settings snapshot: {} is not a {:?} value", f.key(), f.kind))?,
            );
        }
        let applied = v.get("applied").ok_or("settings snapshot: applied missing")?;
        let flag = |k: &str| v.get(k).and_then(Value::as_bool).ok_or_else(|| format!("settings snapshot: {k} missing"));
        Ok(Self {
            base_profile: hash,
            values,
            output: applied.get("output").and_then(pair).ok_or("settings snapshot: applied.output malformed")?,
            render: applied.get("render").and_then(pair).ok_or("settings snapshot: applied.render malformed")?,
            scaling_applied: applied
                .get("scaling_mode")
                .and_then(|m| enum_value(&SCALING, m))
                .ok_or("settings snapshot: applied.scaling_mode malformed")?,
            pending_apply: flag("pending_apply")?,
            restart_pending: flag("restart_pending")?,
        })
    }

    /// What the fingerprint covers: the base profile and every member
    /// except [`NOT_FINGERPRINTED`]. Applied sizes are results of these
    /// settings and are compared separately.
    pub fn fingerprint_input(&self) -> Value {
        let members: Map<String, Value> = FIELDS
            .iter()
            .zip(&self.values)
            .filter(|(f, _)| fingerprinted(f))
            .map(|(f, v)| (f.key(), v.clone()))
            .collect();
        json!({
            "base_profile_hash": format!("{:#010x}", self.base_profile),
            "members": members,
        })
    }

    /// SHA-256 (hex) of `benchflight.settings.v1\n` + the canonical JSON of
    /// [`Snapshot::fingerprint_input`].
    pub fn fingerprint(&self) -> String {
        sha256_hex(format!("benchflight.settings.v1\n{}", canonical_json(&self.fingerprint_input())).as_bytes())
    }

    /// `1440p | Render 1706x960 | Base:X | RT:Low | Hair:High | MB:Off |
    /// FG:Off | cfg#0123456789ab`.
    pub fn label(&self, fg_short: &str) -> String {
        let rt = {
            let (d, l) = (self.quality("advanced.rtDirectionalShadows"), self.quality("advanced.rtLocalShadows"));
            if d == l { d } else { format!("{d}/{l}") }
        };
        format!(
            "{} | Render {} | Base:{} | RT:{rt} | Hair:{} | MB:{} | {fg_short} | {}",
            output_name(self.output),
            res(self.render),
            match self.base_profile {
                SERIES_S_PROFILE => "S".to_owned(),
                SERIES_X_PROFILE => "X".to_owned(),
                h => format!("{h:#010x}"),
            },
            self.quality("graphics.hairQuality"),
            match self.motion_blur() {
                Some(true) => "On",
                Some(false) => "Off",
                None => "?",
            },
            short_fingerprint(&self.fingerprint()),
        )
    }

    /// Keys whose value differs between `self` and `later`.
    pub fn changes(&self, later: &Snapshot) -> Vec<String> {
        let mut out = Vec::new();
        if self.base_profile != later.base_profile {
            out.push("base_profile".to_owned());
        }
        for (i, f) in FIELDS.iter().enumerate() {
            if self.values.get(i) != later.values.get(i) {
                out.push(f.key());
            }
        }
        for (key, differs) in [
            ("applied.output", self.output != later.output),
            ("applied.render", self.render != later.render),
            ("applied.scaling_mode", self.scaling_applied != later.scaling_applied),
            ("pending_apply", self.pending_apply != later.pending_apply),
            ("restart_pending", self.restart_pending != later.restart_pending),
        ] {
            if differs {
                out.push(key.to_owned());
            }
        }
        out
    }
}

/// `cfg#` + the first 12 hex digits of a fingerprint.
pub fn short_fingerprint(fp: &str) -> String {
    format!("cfg#{}", &fp[..fp.len().min(12)])
}

/// The standard profile a run claims (`preset` in `BenchFlight.ini`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Preset {
    /// No claim: always `CUSTOM / UNRANKED`.
    #[default]
    Custom,
    /// 1920x1080 output, Series S base profile, motion blur off, no frame
    /// generation, after a prewarm run.
    Standard1080,
    /// 2560x1440 output, Series X base profile, otherwise as above.
    High1440,
}

impl Preset {
    pub const ALL: [Self; 3] = [Self::Custom, Self::Standard1080, Self::High1440];

    pub fn key(self) -> &'static str {
        match self {
            Self::Custom => "custom",
            Self::Standard1080 => "1080p-standard",
            Self::High1440 => "1440p-high",
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        let v = v.trim();
        Self::ALL.into_iter().find(|p| p.key().eq_ignore_ascii_case(v))
    }

    /// `(output size, base profile)` a standard profile requires.
    pub fn target(self) -> Option<([u32; 2], u32)> {
        match self {
            Self::Custom => None,
            Self::Standard1080 => Some(([1920, 1080], SERIES_S_PROFILE)),
            Self::High1440 => Some(([2560, 1440], SERIES_X_PROFILE)),
        }
    }
}

/// The prewarm run a measured run follows (warm-up check).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrewarmRef {
    /// [`PrewarmRef::THIS_SESSION`] or [`PrewarmRef::SERIES_FOLDER`].
    pub source: String,
    pub file: String,
    pub report_sha256: String,
    pub valid: bool,
    /// Settings fingerprint of the prewarm run (`None`: not read).
    pub fingerprint: Option<String>,
}

impl PrewarmRef {
    /// Flown earlier in this game session.
    pub const THIS_SESSION: &str = "this_session";
    /// `prewarm.json` of the series folder, flown by an earlier process
    /// (the runner's restart after the warm-up).
    pub const SERIES_FOLDER: &str = "series_folder";

    /// From the prewarm run's document. Refused unless it is an intact
    /// prewarm document (its report hash recomputes) of the same route and
    /// the same port executable.
    pub fn from_doc(file: &str, doc: &Value, source: &str, route_sha256: &str, port_sha256: &str) -> Result<Self, String> {
        if doc.get("is_warmup_run") != Some(&Value::Bool(true)) {
            return Err(format!("{file} is not a prewarm run"));
        }
        let stored = doc.pointer("/integrity/report_sha256").and_then(Value::as_str).unwrap_or("");
        if stored != report_sha256(doc) {
            return Err(format!("{file}: report_sha256 does not match its content"));
        }
        if doc.pointer("/route/sha256").and_then(Value::as_str) != Some(route_sha256) {
            return Err(format!("{file} flew a different route"));
        }
        if doc.pointer("/integrity/port_binary_sha256").and_then(Value::as_str) != Some(port_sha256) {
            return Err(format!("{file} ran in a different port executable"));
        }
        Ok(Self {
            source: source.to_owned(),
            file: file.to_owned(),
            report_sha256: stored.to_owned(),
            valid: doc.get("valid") == Some(&Value::Bool(true)),
            fingerprint: doc.pointer("/settings/fingerprint").and_then(Value::as_str).map(str::to_owned),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source,
            "file": self.file,
            "report_sha256": self.report_sha256,
            "valid": self.valid,
            "fingerprint": self.fingerprint,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            source: s("source")?,
            file: s("file")?,
            report_sha256: s("report_sha256")?,
            valid: v.get("valid")?.as_bool()?,
            fingerprint: match v.get("fingerprint")? {
                Value::Null => None,
                f => Some(f.as_str()?.to_owned()),
            },
        })
    }
}

/// The settings of one run: read at the start and at the end of the
/// measurement.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsRecord {
    /// At the start of the measurement, or why not (`unavailable: ...`).
    pub start: Result<Snapshot, String>,
    /// At the end of the measurement, or why not.
    pub end: Result<Snapshot, String>,
    pub prewarm: Option<PrewarmRef>,
}

impl Default for SettingsRecord {
    /// A run whose settings were never read.
    fn default() -> Self {
        Self::unavailable("not read")
    }
}

fn unavailable(why: &str) -> String {
    if why.starts_with("unavailable") { why.to_owned() } else { format!("unavailable: {why}") }
}

/// Everything besides the settings that the seal depends on.
#[derive(Clone, Debug, PartialEq)]
pub struct RunFacts {
    pub preset: Preset,
    pub is_warmup_run: bool,
    pub valid: bool,
    pub invalid_reason: Option<String>,
    pub frame_generation: FrameGenCheck,
}

impl RunFacts {
    /// The same facts from a run document (the verifier).
    pub fn from_doc(doc: &Value) -> Result<Self, String> {
        let preset = doc
            .pointer("/config/preset")
            .and_then(Value::as_str)
            .and_then(Preset::parse)
            .ok_or("config.preset missing or unknown")?;
        Ok(Self {
            preset,
            is_warmup_run: doc.get("is_warmup_run") == Some(&Value::Bool(true)),
            valid: doc.get("valid") == Some(&Value::Bool(true)),
            invalid_reason: doc.get("invalid_reason").and_then(Value::as_str).map(str::to_owned),
            frame_generation: doc
                .get("frame_generation")
                .and_then(FrameGenCheck::from_json)
                .ok_or("frame_generation malformed")?,
        })
    }
}

/// The rules of `preset` that one snapshot decides on its own: base
/// profile, output size and whether it is applied, motion blur, render
/// size, applied scaling mode, no change waiting. Empty for `custom`. Part
/// of [`compliance`]; the `.asi` logs it before every run.
pub fn snapshot_problems(s: &Snapshot, preset: Preset) -> Vec<String> {
    let Some((out_target, profile_target)) = preset.target() else {
        return Vec::new();
    };
    let mut r = Vec::new();
    if s.base_profile != profile_target {
        r.push(format!(
            "base profile {} ({:#010x}), expected {} ({profile_target:#010x})",
            base_profile_name(s.base_profile),
            s.base_profile,
            base_profile_name(profile_target)
        ));
    }
    if s.output != out_target {
        r.push(format!("output {}, expected {}", res(s.output), res(out_target)));
    }
    match s.output_setting() {
        Some(o) if o == s.output => {}
        Some(o) => r.push(format!("output setting {} not applied (applied {})", res(o), res(s.output))),
        None => r.push("output setting unreadable".to_owned()),
    }
    if s.motion_blur() != Some(false) {
        r.push("motion blur on".to_owned());
    }
    if s.render[0] == 0 || s.render[1] == 0 {
        r.push("render resolution unknown".to_owned());
    }
    if s.scaling_setting() != Some(s.scaling_applied) {
        r.push(format!(
            "scaling mode {} not applied (applied {})",
            s.value("advanced.scalingMode").map_or("?".to_owned(), value_text),
            value_text(&enum_json(&SCALING, s.scaling_applied))
        ));
    }
    if s.restart_pending {
        r.push("settings changes wait for a game restart".to_owned());
    }
    if s.pending_apply {
        r.push("a settings change was being applied".to_owned());
    }
    r
}

/// Why a run does not meet its standard profile (empty: it does, or it
/// claims none, or it is a prewarm run).
pub fn compliance(rec: &SettingsRecord, facts: &RunFacts) -> Vec<String> {
    if facts.preset.target().is_none() || facts.is_warmup_run {
        return Vec::new();
    }
    let mut r = Vec::new();
    if !facts.valid {
        r.push(format!("run invalid ({})", facts.invalid_reason.as_deref().unwrap_or("?")));
    }
    match facts.frame_generation.detected() {
        Some(false) => {}
        Some(true) => r.push(format!("frame generation on ({})", facts.frame_generation.short())),
        None => r.push(format!("frame generation not verified ({})", facts.frame_generation.status)),
    }
    let start = rec.start.as_ref().ok();
    match &rec.prewarm {
        None => r.push("no prewarm run before this run (warmup_runs = 1)".to_owned()),
        Some(p) if !p.valid => r.push(format!("the prewarm run {} is invalid", p.file)),
        Some(p) if p.fingerprint.is_none() => r.push(format!("the settings of the prewarm run {} were not read", p.file)),
        Some(p) if start.is_some_and(|s| p.fingerprint.as_deref() != Some(s.fingerprint().as_str())) => {
            r.push("settings changed after the prewarm run".to_owned());
        }
        Some(_) => {}
    }
    let s = match &rec.start {
        Ok(s) => s,
        Err(e) => {
            r.push(format!("settings not read ({e})"));
            return r;
        }
    };
    r.extend(snapshot_problems(s, facts.preset));
    match &rec.end {
        Err(e) => r.push(format!("settings at the end of the measurement not read ({e})")),
        Ok(end) => {
            let changed = s.changes(end);
            if !changed.is_empty() {
                r.push(format!("settings changed during the run: {}", changed.join(", ")));
            }
        }
    }
    r
}

/// `VALIDATED · 1440P-HIGH`, `CUSTOM (NON-COMPLIANT: ...)`,
/// `CUSTOM / UNRANKED` or `NOT RATED (prewarm run)`.
pub fn seal(facts: &RunFacts, reasons: &[String]) -> String {
    if facts.is_warmup_run {
        return "NOT RATED (prewarm run)".to_owned();
    }
    match facts.preset.target() {
        None => "CUSTOM / UNRANKED".to_owned(),
        Some(_) if reasons.is_empty() => format!("VALIDATED \u{b7} {}", facts.preset.key().to_ascii_uppercase()),
        Some(_) => format!("CUSTOM (NON-COMPLIANT: {})", reasons.join("; ")),
    }
}

impl SettingsRecord {
    pub fn unavailable(why: &str) -> Self {
        Self {
            start: Err(unavailable(why)),
            end: Err(unavailable(why)),
            prewarm: None,
        }
    }

    /// The `settings` member of the run document: what was read plus
    /// everything derived from it (fingerprint, label, changes,
    /// compliance, seal), which the verifier recomputes.
    pub fn to_json(&self, facts: &RunFacts) -> Value {
        let fp = self.start.as_ref().ok().map(Snapshot::fingerprint);
        let reasons = compliance(self, facts);
        let rated = facts.preset.target().is_some() && !facts.is_warmup_run && reasons.is_empty();
        let changed = match (&self.start, &self.end) {
            (Ok(a), Ok(b)) => a.changes(b),
            _ => Vec::new(),
        };
        let status = |r: &Result<Snapshot, String>| match r {
            Ok(_) => "ok".to_owned(),
            Err(e) => e.clone(),
        };
        json!({
            "method": METHOD,
            "status": status(&self.start),
            "start": self.start.as_ref().ok().map(Snapshot::to_json),
            "end_status": status(&self.end),
            "end": self.end.as_ref().ok().map(Snapshot::to_json),
            "prewarm": self.prewarm.as_ref().map(PrewarmRef::to_json),
            "fingerprint": fp,
            "fingerprint_short": fp.as_deref().map(short_fingerprint),
            "label": self.start.as_ref().ok().map(|s| s.label(&facts.frame_generation.short())),
            "changed_during_run": changed,
            "compliance": { "preset": facts.preset.key(), "rated": rated, "reasons": reasons },
            "seal": seal(facts, &reasons),
        })
    }

    /// The measured part back from the `settings` member.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let side = |snap: &str, status: &str| -> Result<Result<Snapshot, String>, String> {
            let st = v.get(status).and_then(Value::as_str).ok_or_else(|| format!("settings.{status} missing"))?;
            match (st, v.get(snap)) {
                ("ok", Some(s)) if !s.is_null() => Ok(Ok(Snapshot::from_json(s)?)),
                ("ok", _) => Err(format!("settings.{status} is ok but settings.{snap} is missing")),
                (why, Some(Value::Null)) => Ok(Err(why.to_owned())),
                _ => Err(format!("settings.{snap} must be null when settings.{status} is not ok")),
            }
        };
        if v.get("method").and_then(Value::as_str) != Some(METHOD) {
            return Err(format!("settings.method must be {METHOD}"));
        }
        Ok(Self {
            start: side("start", "status")?,
            end: side("end", "end_status")?,
            prewarm: match v.get("prewarm") {
                None | Some(Value::Null) => None,
                Some(p) => Some(PrewarmRef::from_json(p).ok_or("settings.prewarm malformed")?),
            },
        })
    }
}

/// The settings seal of a run document (`None` for documents without one).
pub fn seal_of(doc: &Value) -> Option<&str> {
    doc.pointer("/settings/seal").and_then(Value::as_str)
}

pub const FAIR_MATCH: &str = "FAIR MATCH (Identical Settings)";
pub const MISMATCH: &str = "SETTINGS MISMATCH";
pub const UNKNOWN: &str = "SETTINGS UNKNOWN";
/// One run, read at both edges of its measurement and unchanged: there is
/// nothing to compare it with.
pub const SINGLE: &str = "SINGLE RUN (nothing to compare)";

/// What [`compare`] puts side by side for one edge (`start` or `end`) of
/// one run's measurement: `(key, value, compared)`; `compared = false` for
/// [`NOT_FINGERPRINTED`] members.
fn compare_items(doc: &Value, edge: &str) -> Result<Vec<(String, Value, bool)>, String> {
    let status = if edge == "start" { "status" } else { "end_status" };
    let st = doc.pointer(&format!("/settings/{status}")).and_then(Value::as_str).unwrap_or("not recorded");
    let snap = match doc.pointer(&format!("/settings/{edge}")) {
        Some(s) if st == "ok" && !s.is_null() => Snapshot::from_json(s)?,
        _ => return Err(st.to_owned()),
    };
    let mut items = vec![(
        "base_profile".to_owned(),
        json!(format!("{} ({:#010x})", base_profile_name(snap.base_profile), snap.base_profile)),
        true,
    )];
    for (f, v) in FIELDS.iter().zip(&snap.values) {
        items.push((f.key(), v.clone(), fingerprinted(f)));
    }
    let fg = doc
        .get("frame_generation")
        .and_then(FrameGenCheck::from_json)
        .map_or_else(|| "FG:?".to_owned(), |f| f.short());
    items.extend([
        ("applied.output".to_owned(), json!(res(snap.output)), true),
        ("applied.render".to_owned(), json!(res(snap.render)), true),
        ("applied.scaling_mode".to_owned(), enum_json(&SCALING, snap.scaling_applied), true),
        ("frame_generation".to_owned(), json!(fg), true),
    ]);
    Ok(items)
}

/// Compares the settings of run documents `(file, document)`: every
/// fingerprinted member, the base profile, the applied output, render size
/// and scaling mode, and the frame-generation state, each at the start and
/// at the end of every measurement (a change during a run is a difference
/// like one between runs; its end state is listed as `<file> (end)` in
/// `compared`). `FAIR MATCH (Identical Settings)` when all are equal,
/// `SETTINGS MISMATCH` with every differing item otherwise, `SETTINGS
/// UNKNOWN` when a run's settings were not read at both edges (or there is
/// no run), `SINGLE RUN` for one unchanged run. Differences of
/// [`NOT_FINGERPRINTED`] members are listed under `not_compared`.
pub fn compare(runs: &[(&str, &Value)]) -> Value {
    let mut unknown = Vec::new();
    let mut table: Vec<Vec<(String, Value, bool)>> = Vec::new();
    let mut compared: Vec<String> = Vec::new();
    for (file, doc) in runs {
        let start = match compare_items(doc, "start") {
            Ok(items) => items,
            Err(why) => {
                unknown.push(format!("{file}: {why}"));
                continue;
            }
        };
        match compare_items(doc, "end") {
            Ok(end) if end != start => {
                table.extend([start, end]);
                compared.extend([(*file).to_owned(), format!("{file} (end)")]);
            }
            Ok(_) => {
                table.push(start);
                compared.push((*file).to_owned());
            }
            Err(why) => unknown.push(format!("{file}: end of the measurement: {why}")),
        }
    }
    let mut differences = Vec::new();
    let mut not_compared = Vec::new();
    if unknown.is_empty()
        && let Some(first) = table.first()
    {
        for (i, (key, _, compared)) in first.iter().enumerate() {
            let values: Vec<Value> = table.iter().map(|items| items[i].1.clone()).collect();
            if values.iter().any(|v| *v != values[0]) {
                let entry = json!({ "setting": key, "values": values });
                if *compared {
                    differences.push(entry);
                } else {
                    not_compared.push(entry);
                }
            }
        }
    }
    let verdict = if !unknown.is_empty() || runs.is_empty() {
        UNKNOWN
    } else if !differences.is_empty() {
        MISMATCH
    } else if table.len() == 1 {
        SINGLE
    } else {
        FAIR_MATCH
    };
    let fingerprints: Vec<Value> = runs
        .iter()
        .map(|(file, d)| json!({ "file": file, "fingerprint": d.pointer("/settings/fingerprint_short") }))
        .collect();
    json!({
        "verdict": verdict,
        "runs": fingerprints,
        "compared": compared,
        "differences": differences,
        "not_compared": not_compared,
        "unknown": unknown,
    })
}

/// A compared value as text: strings unquoted, `[w, h]` pairs as `WxH`.
pub(crate) fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) if a.len() == 2 && a.iter().all(Value::is_u64) => format!("{}x{}", a[0], a[1]),
        other => other.to_string(),
    }
}

/// The result of [`compare`] as text.
pub fn compare_text(c: &Value) -> String {
    let runs = c["runs"].as_array().map_or(0, Vec::len);
    let mut t = format!("{} ({runs} runs)\n", c["verdict"].as_str().unwrap_or("?"));
    let list = |t: &mut String, title: &str, key: &str| {
        let items = c[key].as_array().map(Vec::as_slice).unwrap_or_default();
        if !items.is_empty() {
            *t += title;
            for d in items {
                let vals: Vec<String> = d["values"].as_array().into_iter().flatten().map(value_text).collect();
                *t += &format!("  {}: {}\n", d["setting"].as_str().unwrap_or("?"), vals.join(" | "));
            }
        }
    };
    list(&mut t, "Differences:\n", "differences");
    list(&mut t, "Not compared (display calibration, adapter and monitor):\n", "not_compared");
    for u in c["unknown"].as_array().into_iter().flatten() {
        t += &format!("  settings unknown: {}\n", u.as_str().unwrap_or("?"));
    }
    t
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn put(block: &mut [u8], key: &str, bytes: &[u8]) {
        let f = FIELDS[field_index(key).unwrap()];
        block[f.offset..f.offset + bytes.len()].copy_from_slice(bytes);
    }

    /// A Series X block at 2560x1440 (`Mode2o3`, render 1706x960), motion
    /// blur off, high hair, low RT shadows.
    pub(crate) fn sample_raw() -> Raw {
        let mut b = vec![0u8; BLOCK_SIZE];
        b[BASE_PROFILE_OFFSET..BASE_PROFILE_OFFSET + 4].copy_from_slice(&SERIES_X_PROFILE.to_le_bytes());
        let mut pair = [0u8; 8];
        pair[..4].copy_from_slice(&2560u32.to_le_bytes());
        pair[4..].copy_from_slice(&1440u32.to_le_bytes());
        put(&mut b, "video.resolutionFullscreen", &pair);
        put(&mut b, "advanced.scalingMode", &2u32.to_le_bytes());
        put(&mut b, "graphics.hairQuality", &2u32.to_le_bytes());
        put(&mut b, "graphics.gamma", &50u32.to_le_bytes());
        put(&mut b, "advanced.lodScale", &0.7f32.to_bits().to_le_bytes());
        put(&mut b, "video.frameRateLimit", &0u32.to_le_bytes());
        Raw {
            block: b,
            pending_apply: false,
            restart_pending: false,
            output: [2560, 1440],
            render: [1706, 960],
            scaling_applied: 2,
        }
    }

    pub(crate) fn sample_snapshot() -> Snapshot {
        Snapshot::decode(&sample_raw()).unwrap()
    }

    fn prewarm_for(s: &Snapshot) -> PrewarmRef {
        PrewarmRef {
            source: PrewarmRef::THIS_SESSION.into(),
            file: "prewarm.json".into(),
            report_sha256: "9".repeat(64),
            valid: true,
            fingerprint: Some(s.fingerprint()),
        }
    }

    pub(crate) fn compliant_record() -> SettingsRecord {
        let s = sample_snapshot();
        SettingsRecord {
            prewarm: Some(prewarm_for(&s)),
            start: Ok(s.clone()),
            end: Ok(s),
        }
    }

    pub(crate) fn facts(preset: Preset) -> RunFacts {
        RunFacts {
            preset,
            is_warmup_run: false,
            valid: true,
            invalid_reason: None,
            frame_generation: FrameGenCheck::measured(3600, 1, 3600),
        }
    }

    #[test]
    fn every_member_name_hashes_to_the_hash_the_title_stores() {
        let bad: Vec<String> = FIELDS.iter().filter(|f| joaat(f.name) != f.hash).map(Field::key).collect();
        assert!(bad.is_empty(), "{bad:?}");
        for (name, hash) in QUALITY.iter().chain(SCALING.iter()) {
            assert_eq!(joaat(name), *hash, "{name}");
        }
        // The title's own enum hashes.
        assert_eq!(joaat("Low"), 0x0AD8_68C9);
        assert_eq!(joaat("hdr"), 0xE656_83E1);
    }

    #[test]
    fn members_are_unique_ordered_and_inside_their_structure() {
        let mut keys: Vec<String> = FIELDS.iter().map(Field::key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), FIELDS.len());
        for w in FIELDS.windows(2) {
            assert!(w[0].offset + w[0].kind.size() <= w[1].offset, "{} overlaps {}", w[0].key(), w[1].key());
        }
        for g in GROUPS {
            let members: Vec<&Field> = FIELDS.iter().filter(|f| f.group == g.name).collect();
            assert_eq!(members.len(), g.members, "{}", g.name);
            for f in members {
                assert!(f.offset >= g.offset + 0x10 && f.offset + f.kind.size() <= g.offset + g.size, "{}", f.key());
            }
        }
        assert_eq!(GROUPS[0].offset + GROUPS[0].size, GROUPS[1].offset);
        assert_eq!(GROUPS[1].offset + GROUPS[1].size, GROUPS[2].offset);
        assert!(GROUPS[2].offset + GROUPS[2].size <= BASE_PROFILE_OFFSET && BASE_PROFILE_OFFSET + 4 <= BLOCK_SIZE);
        // Cross-checks with the title's apply function (block + 0x450 in rsi):
        // output [rsi+0x204]/[rsi+0x208], scaling [rsi+0x144], frame-rate
        // limit [rsi+0x210]; the restart comparator reads motion blur at 0x56C.
        let at = |k: &str| FIELDS[field_index(k).unwrap()].offset;
        assert_eq!(at("video.resolutionFullscreen"), SYSTEM_PART + 0x204);
        assert_eq!(at("advanced.scalingMode"), SYSTEM_PART + 0x144);
        assert_eq!(at("video.frameRateLimit"), SYSTEM_PART + 0x210);
        assert_eq!(at("advanced.motionBlur"), 0x56C);
        assert_eq!(FIELDS.iter().filter(|f| f.kind == Kind::Quality).count(), 48);
        for k in NOT_FINGERPRINTED {
            assert!(field_index(k).is_some(), "{k}");
        }
    }

    #[test]
    fn decoding_reads_every_kind_and_ignores_padding() {
        let mut raw = sample_raw();
        put(&mut raw.block, "advanced.lensFlaresScreenResDivExponent", &(-2i32).to_le_bytes());
        put(&mut raw.block, "advanced.manualMipBias", &f32::NAN.to_bits().to_le_bytes());
        put(&mut raw.block, "advanced.bvhQuality", &9u32.to_le_bytes());
        put(&mut raw.block, "advanced.motionBlur", &[1]);
        // Padding after the one-byte bools: the block copy moves whole
        // ranges, so these bytes can hold anything.
        let mb = FIELDS[field_index("advanced.motionBlur").unwrap()].offset;
        raw.block[mb + 1..mb + 4].copy_from_slice(&[0xAA, 0xBB, 0xCC]);
        let s = Snapshot::decode(&raw).unwrap();
        assert_eq!(s.value("advanced.lensFlaresScreenResDivExponent"), Some(&json!(-2)));
        assert_eq!(s.value("advanced.manualMipBias"), Some(&json!("NaN")));
        assert_eq!(s.value("advanced.bvhQuality"), Some(&json!(9)), "unknown enum values stay numbers");
        assert_eq!(s.value("advanced.lodScale"), Some(&json!(0.7)), "shortest f32 text, not 0.699999988");
        assert_eq!(s.value("graphics.hairQuality"), Some(&json!("High")));
        assert_eq!(s.value("advanced.scalingMode"), Some(&json!("Mode2o3")));
        assert_eq!(s.value("video.resolutionFullscreen"), Some(&json!([2560, 1440])));
        assert_eq!(s.motion_blur(), Some(true));
        assert_eq!((s.output_setting(), s.scaling_setting()), (Some([2560, 1440]), Some(2)));
        assert_eq!(s.base_profile, SERIES_X_PROFILE);
        let mut short = sample_raw();
        short.block.pop();
        assert!(Snapshot::decode(&short).is_err());
    }

    #[test]
    fn snapshots_round_trip_through_json_and_are_normalised() {
        let s = sample_snapshot();
        let j = s.to_json();
        assert_eq!(j["base_profile"], json!("Series X"));
        assert_eq!(j["base_profile_hash"], json!("0xbeefbabe"));
        assert_eq!(j["applied"], json!({ "output": [2560, 1440], "render": [1706, 960], "scaling_mode": "Mode2o3" }));
        assert_eq!(j["graphics"].as_object().unwrap().len(), 28);
        assert_eq!(j["advanced"].as_object().unwrap().len(), 80);
        assert_eq!(j["video"].as_object().unwrap().len(), 9);
        let text = serde_json::to_string_pretty(&j).unwrap();
        let back = Snapshot::from_json(&serde_json::from_str(&text).unwrap()).unwrap();
        assert_eq!(back, s);
        // A value that is not canonical reads back canonical, so the
        // recomputed member differs from the stored one.
        let mut edited = j.clone();
        edited["advanced"]["lodScale"] = json!(0.70000001);
        edited["graphics"]["hairQuality"] = json!(2);
        let n = Snapshot::from_json(&edited).unwrap();
        assert_eq!(n.to_json(), j, "0.70000001 is the same f32 as 0.7, quality 2 is High");
        let mut bad = j.clone();
        bad["graphics"]["hdr"] = json!(1);
        assert!(Snapshot::from_json(&bad).unwrap_err().contains("graphics.hdr"));
        let mut missing = j;
        missing["video"].as_object_mut().unwrap().remove("vSync");
        assert!(Snapshot::from_json(&missing).is_err());
    }

    #[test]
    fn fingerprint_covers_settings_but_not_calibration_or_results() {
        let s = sample_snapshot();
        let fp = s.fingerprint();
        assert_eq!(fp.len(), 64);
        assert_eq!(fp, sample_snapshot().fingerprint(), "deterministic");
        let with = |key: &str, v: Value| {
            let mut t = s.clone();
            t.values[field_index(key).unwrap()] = v;
            t
        };
        assert_eq!(with("graphics.gamma", json!(55)).fingerprint(), fp);
        assert_eq!(with("video.adapterIndex", json!(1)).fingerprint(), fp);
        assert_ne!(with("graphics.hairQuality", json!("Low")).fingerprint(), fp);
        assert_ne!(with("advanced.lodScale", json!(1.0)).fingerprint(), fp);
        let mut r = s.clone();
        r.render = [2560, 1440];
        assert_eq!(r.fingerprint(), fp, "applied sizes are results, compared separately");
        let mut p = s.clone();
        p.base_profile = SERIES_S_PROFILE;
        assert_ne!(p.fingerprint(), fp);
        assert_eq!(short_fingerprint(&fp), format!("cfg#{}", &fp[..12]));
    }

    #[test]
    fn label_has_the_documented_format() {
        let s = sample_snapshot();
        let fp = short_fingerprint(&s.fingerprint());
        assert_eq!(s.label("FG:Off"), format!("1440p | Render 1706x960 | Base:X | RT:Low | Hair:High | MB:Off | FG:Off | {fp}"));
        let mut t = s.clone();
        t.output = [3440, 1440];
        t.values[field_index("advanced.rtLocalShadows").unwrap()] = json!("High");
        t.base_profile = 7;
        assert!(t.label("FG:x2").starts_with("3440x1440 | Render 1706x960 | Base:0x00000007 | RT:Low/High |"), "{}", t.label("FG:x2"));
        assert_eq!(Preset::parse(" 1440P-High "), Some(Preset::High1440));
        assert_eq!(Preset::parse("4k"), None);
        assert_eq!(output_name([1920, 1080]), "1080p");
    }

    #[test]
    fn a_compliant_run_is_validated_and_each_rule_can_fail_it() {
        let rec = compliant_record();
        let hi = facts(Preset::High1440);
        assert!(compliance(&rec, &hi).is_empty(), "{:?}", compliance(&rec, &hi));
        assert_eq!(seal(&hi, &[]), "VALIDATED \u{b7} 1440P-HIGH");
        let doc = rec.to_json(&hi);
        assert_eq!(doc["seal"], json!("VALIDATED · 1440P-HIGH"));
        assert_eq!(doc["compliance"], json!({ "preset": "1440p-high", "rated": true, "reasons": [] }));
        assert_eq!(doc["changed_during_run"], json!([]));
        // The same settings against the other profile.
        let lo = facts(Preset::Standard1080);
        let r = compliance(&rec, &lo);
        assert_eq!(
            r,
            vec![
                "base profile Series X (0xbeefbabe), expected Series S (0xdeadbeef)".to_owned(),
                "output 2560x1440, expected 1920x1080".to_owned(),
            ]
        );
        assert_eq!(seal(&lo, &r), format!("CUSTOM (NON-COMPLIANT: {})", r.join("; ")));
        // Custom: never rated; prewarm runs are never rated.
        let c = facts(Preset::Custom);
        assert_eq!(rec.to_json(&c)["seal"], json!("CUSTOM / UNRANKED"));
        assert_eq!(rec.to_json(&c)["compliance"]["rated"], json!(false));
        let mut pre = facts(Preset::High1440);
        pre.is_warmup_run = true;
        assert_eq!(rec.to_json(&pre)["seal"], json!("NOT RATED (prewarm run)"));

        let fails = |rec: &SettingsRecord, f: &RunFacts, want: &str| {
            let r = compliance(rec, f);
            assert!(r.iter().any(|x| x.contains(want)), "{want}: {r:?}");
            assert!(rec.to_json(f)["seal"].as_str().unwrap().starts_with("CUSTOM (NON-COMPLIANT: "));
        };
        let edit = |f: &dyn Fn(&mut Snapshot)| {
            let mut r = compliant_record();
            if let Ok(s) = r.start.as_mut() {
                f(s);
            }
            r.prewarm = Some(prewarm_for(r.start.as_ref().unwrap()));
            r.end = r.start.clone();
            r
        };
        fails(&edit(&|s| s.values[field_index("advanced.motionBlur").unwrap()] = json!(true)), &hi, "motion blur on");
        fails(&edit(&|s| s.render = [0, 0]), &hi, "render resolution unknown");
        fails(&edit(&|s| s.scaling_applied = 0), &hi, "scaling mode Mode2o3 not applied (applied Mode1o1)");
        fails(&edit(&|s| s.restart_pending = true), &hi, "wait for a game restart");
        fails(&edit(&|s| s.pending_apply = true), &hi, "was being applied");
        fails(
            &edit(&|s| s.values[field_index("video.resolutionFullscreen").unwrap()] = json!([1920, 1080])),
            &hi,
            "output setting 1920x1080 not applied (applied 2560x1440)",
        );
        let mut f = facts(Preset::High1440);
        f.frame_generation = FrameGenCheck::measured(7200, 1, 3600);
        fails(&rec, &f, "frame generation on (FG:x2)");
        f.frame_generation = FrameGenCheck::unavailable("access denied");
        fails(&rec, &f, "frame generation not verified (unavailable: access denied)");
        let mut f = facts(Preset::High1440);
        f.valid = false;
        f.invalid_reason = Some("user_abort".into());
        fails(&rec, &f, "run invalid (user_abort)");
        let mut no_pre = compliant_record();
        no_pre.prewarm = None;
        fails(&no_pre, &hi, "no prewarm run");
        let mut bad_pre = compliant_record();
        bad_pre.prewarm.as_mut().unwrap().valid = false;
        fails(&bad_pre, &hi, "prewarm run prewarm.json is invalid");
        let mut other_pre = compliant_record();
        other_pre.prewarm.as_mut().unwrap().fingerprint = Some("0".repeat(64));
        fails(&other_pre, &hi, "settings changed after the prewarm run");
        let mut unread_pre = compliant_record();
        unread_pre.prewarm.as_mut().unwrap().fingerprint = None;
        fails(&unread_pre, &hi, "the settings of the prewarm run prewarm.json were not read");
        assert!(!compliance(&unread_pre, &hi).iter().any(|r| r.contains("changed after")));
        let mut changed = compliant_record();
        if let Ok(e) = changed.end.as_mut() {
            e.render = [1280, 720];
            e.values[field_index("graphics.hairQuality").unwrap()] = json!("Low");
        }
        fails(&changed, &hi, "settings changed during the run: graphics.hairQuality, applied.render");
        assert_eq!(changed.to_json(&hi)["changed_during_run"], json!(["graphics.hairQuality", "applied.render"]));
        let mut no_end = compliant_record();
        no_end.end = Err("unavailable: run ended before".into());
        fails(&no_end, &hi, "end of the measurement not read");
        let unread = SettingsRecord::unavailable("build check failed");
        fails(&unread, &hi, "settings not read (unavailable: build check failed)");
        assert_eq!(unread.to_json(&hi)["fingerprint"], Value::Null);
        assert_eq!(unread.to_json(&hi)["status"], json!("unavailable: build check failed"));
    }

    #[test]
    fn the_settings_member_round_trips_and_recomputes() {
        let hi = facts(Preset::High1440);
        for rec in [compliant_record(), SettingsRecord::unavailable("not read"), {
            let mut r = compliant_record();
            r.end = Err("unavailable: x".into());
            r.prewarm = None;
            r
        }] {
            let doc = rec.to_json(&hi);
            let text = serde_json::to_string(&doc).unwrap();
            let back = SettingsRecord::from_json(&serde_json::from_str(&text).unwrap()).unwrap();
            assert_eq!(back, rec);
            assert_eq!(back.to_json(&hi), doc);
        }
        let mut doc = compliant_record().to_json(&hi);
        doc["start"] = Value::Null;
        assert!(SettingsRecord::from_json(&doc).is_err(), "ok status needs a snapshot");
        let mut doc = compliant_record().to_json(&hi);
        doc["method"] = json!("guess");
        assert!(SettingsRecord::from_json(&doc).is_err());
    }

    #[test]
    fn snapshot_rules_alone() {
        let s = sample_snapshot();
        assert!(snapshot_problems(&s, Preset::High1440).is_empty());
        assert!(snapshot_problems(&s, Preset::Custom).is_empty());
        assert_eq!(
            snapshot_problems(&s, Preset::Standard1080),
            [
                "base profile Series X (0xbeefbabe), expected Series S (0xdeadbeef)",
                "output 2560x1440, expected 1920x1080",
            ]
        );
        let mut waiting = s.clone();
        waiting.restart_pending = true;
        assert_eq!(snapshot_problems(&waiting, Preset::High1440), ["settings changes wait for a game restart"]);
        // compliance() lists the same rules, after the run-level ones.
        let rec = SettingsRecord { start: Ok(waiting.clone()), end: Ok(waiting), ..compliant_record() };
        let reasons = compliance(&rec, &facts(Preset::High1440));
        assert_eq!(reasons.last().map(String::as_str), Some("settings changes wait for a game restart"));
    }

    fn pairs<'a>(runs: &[&'a (String, Value)]) -> Vec<(&'a str, &'a Value)> {
        runs.iter().map(|(f, d)| (f.as_str(), d)).collect()
    }

    fn run_doc(file: &str, rec: &SettingsRecord, fg: FrameGenCheck) -> (String, Value) {
        let mut f = facts(Preset::Custom);
        f.frame_generation = fg.clone();
        (file.to_owned(), json!({ "settings": rec.to_json(&f), "frame_generation": fg.to_json() }))
    }

    #[test]
    fn compare_finds_fair_matches_mismatches_and_unknown_settings() {
        let off = FrameGenCheck::measured(3600, 1, 3600);
        let a = run_doc("a.json", &compliant_record(), off.clone());
        let b = run_doc("b.json", &compliant_record(), off.clone());
        let same = compare(&pairs(&[&a, &b]));
        assert_eq!(same["verdict"], json!(FAIR_MATCH));
        assert_eq!(same["differences"], json!([]));
        assert!(compare_text(&same).starts_with("FAIR MATCH (Identical Settings) (2 runs)"));

        // Another run with these settings from start to end.
        let mut other = compliant_record();
        for s in [other.start.as_mut(), other.end.as_mut()].into_iter().flatten() {
            s.values[field_index("graphics.hairQuality").unwrap()] = json!("Low");
            s.values[field_index("graphics.gamma").unwrap()] = json!(60);
            s.render = [1280, 720];
        }
        let c = run_doc("c.json", &other, FrameGenCheck::measured(7200, 1, 3600));
        let diff = compare(&pairs(&[&a, &c]));
        assert_eq!(diff["verdict"], json!(MISMATCH));
        let keys: Vec<&str> = diff["differences"].as_array().unwrap().iter().map(|d| d["setting"].as_str().unwrap()).collect();
        assert_eq!(keys, vec!["graphics.hairQuality", "applied.render", "frame_generation"]);
        assert_eq!(diff["differences"][0]["values"], json!(["High", "Low"]));
        assert_eq!(diff["not_compared"][0]["setting"], json!("graphics.gamma"));
        let text = compare_text(&diff);
        assert!(text.contains("  graphics.hairQuality: High | Low\n") && text.contains("  applied.render: 1706x960 | 1280x720\n"), "{text}");
        assert!(text.contains("Not compared (display calibration, adapter and monitor):\n  graphics.gamma: 50 | 60\n"), "{text}");

        // Calibration alone does not break a fair match.
        let mut gamma = compliant_record();
        for s in [gamma.start.as_mut(), gamma.end.as_mut()].into_iter().flatten() {
            s.values[field_index("graphics.gamma").unwrap()] = json!(60);
        }
        let g = compare(&pairs(&[&a, &run_doc("g.json", &gamma, off.clone())]));
        assert_eq!(g["verdict"], json!(FAIR_MATCH));
        assert_eq!(g["not_compared"].as_array().unwrap().len(), 1);

        let unread = run_doc("u.json", &SettingsRecord::unavailable("build check failed"), off);
        let u = compare(&pairs(&[&a, &unread]));
        assert_eq!(u["verdict"], json!(UNKNOWN));
        assert_eq!(u["unknown"], json!(["u.json: unavailable: build check failed"]));
        assert_eq!(compare(&[])["verdict"], json!(UNKNOWN));
        assert_eq!(compare(&pairs(&[&b]))["verdict"], json!(SINGLE), "one run: nothing to compare");

        // A change during a measurement is a difference (start against end),
        // also for a single run; an end that was not read leaves it unknown.
        let mut changed = compliant_record();
        if let Ok(e) = changed.end.as_mut() {
            e.values[field_index("graphics.hairQuality").unwrap()] = json!("Ultra");
        }
        let ch = run_doc("ch.json", &changed, FrameGenCheck::measured(3600, 1, 3600));
        let mid = compare(&pairs(&[&a, &ch]));
        assert_eq!(mid["verdict"], json!(MISMATCH));
        assert_eq!(mid["compared"], json!(["a.json", "ch.json", "ch.json (end)"]));
        assert_eq!(mid["differences"][0]["values"], json!(["High", "High", "Ultra"]));
        assert_eq!(compare(&pairs(&[&ch]))["verdict"], json!(MISMATCH));
        let mut no_end = compliant_record();
        no_end.end = Err("unavailable: the end of the measurement was not seen".into());
        let ne = run_doc("ne.json", &no_end, FrameGenCheck::measured(3600, 1, 3600));
        let ne = compare(&pairs(&[&a, &ne]));
        assert_eq!(ne["verdict"], json!(UNKNOWN));
        assert_eq!(ne["unknown"], json!(["ne.json: end of the measurement: unavailable: the end of the measurement was not seen"]));
    }

    #[test]
    fn prewarm_references_accept_only_intact_matching_prewarm_documents() {
        let mut doc = json!({
            "is_warmup_run": true,
            "valid": true,
            "route": { "sha256": "a".repeat(64) },
            "settings": { "fingerprint": "f".repeat(64) },
            "integrity": { "port_binary_sha256": "2".repeat(64), "report_sha256": "" },
        });
        doc["integrity"]["report_sha256"] = json!(report_sha256(&doc));
        let (r, p) = ("a".repeat(64), "2".repeat(64));
        let ok = PrewarmRef::from_doc("prewarm.json", &doc, PrewarmRef::SERIES_FOLDER, &r, &p).unwrap();
        assert_eq!((ok.valid, ok.fingerprint.as_deref()), (true, Some("f".repeat(64).as_str())));
        assert_eq!(PrewarmRef::from_json(&ok.to_json()), Some(ok));
        assert!(PrewarmRef::from_doc("prewarm.json", &doc, "x", &"b".repeat(64), &p).unwrap_err().contains("different route"));
        assert!(PrewarmRef::from_doc("prewarm.json", &doc, "x", &r, &"3".repeat(64)).unwrap_err().contains("different port"));
        let mut edited = doc.clone();
        edited["valid"] = json!(false);
        assert!(PrewarmRef::from_doc("prewarm.json", &edited, "x", &r, &p).unwrap_err().contains("report_sha256"));
        let mut measured = doc;
        measured["is_warmup_run"] = json!(false);
        assert!(PrewarmRef::from_doc("run_01.json", &measured, "x", &r, &p).unwrap_err().contains("not a prewarm run"));
    }
}
