// SPDX-License-Identifier: GPL-3.0-or-later
//! Vector math, RAGE 9 32 m sector packing and camera basis helpers.
//!
//! Pure functions only: everything here is covered by offline unit tests.

/// Edge length of one world sector in metres.
pub const SECTOR_SIZE: f32 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    pub fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    pub fn len(self) -> f32 {
        self.dot(self).sqrt()
    }

    pub fn dist(self, o: Self) -> f32 {
        (self - o).len()
    }

    pub fn normalize(self) -> Option<Self> {
        let l = self.len();
        (l > 1e-6 && l.is_finite()).then(|| self.scale(1.0 / l))
    }
}

impl std::ops::Add for Vec3 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl std::ops::Sub for Vec3 {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

/// Packs absolute world metres into the title's 32 m sector-relative `Vec3V`
/// `[lx, ly, z, bits((sy << 16) | (sx & 0xffff))]`.
///
/// The title decodes this layout in `camManager::CommitRenderedFrame`
/// (`0x140F51CB0`: `vsubps`/`vpsubw` against `0x14A02CF70`); sectors are
/// truncated toward zero.
pub fn pack_world_pos(p: Vec3) -> [f32; 4] {
    let sector = |v: f32| {
        (v / SECTOR_SIZE)
            .trunc()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
    };
    let sx = sector(p.x);
    let sy = sector(p.y);
    let lx = p.x - f32::from(sx) * SECTOR_SIZE;
    let ly = p.y - f32::from(sy) * SECTOR_SIZE;
    let w_bits = u32::from(sx as u16) | (u32::from(sy as u16) << 16);
    [lx, ly, p.z, f32::from_bits(w_bits)]
}

/// Exact inverse of [`pack_world_pos`].
pub fn unpack_world_pos(raw: [f32; 4]) -> Vec3 {
    let w_bits = raw[3].to_bits();
    let sx = (w_bits & 0xFFFF) as u16 as i16;
    let sy = (w_bits >> 16) as u16 as i16;
    Vec3::new(
        f32::from(sx) * SECTOR_SIZE + raw[0],
        f32::from(sy) * SECTOR_SIZE + raw[1],
        raw[2],
    )
}

/// Orthonormal right-handed Z-up camera basis `(Right, Forward, Up)` with a
/// level horizon (roll = 0): `Right x Forward = Up`.
pub fn build_basis(forward_hint: Vec3) -> (Vec3, Vec3, Vec3) {
    let fwd = forward_hint.normalize().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
    let world_up = Vec3::new(0.0, 0.0, 1.0);
    let right = fwd
        .cross(world_up)
        .normalize()
        .unwrap_or(Vec3::new(1.0, 0.0, 0.0));
    let up = right.cross(fwd).normalize().unwrap_or(world_up);
    (right, fwd, up)
}

/// Orthonormal right-handed Z-up camera basis `(Right, Forward, Up)` rotated
/// around `Forward` by `roll_rad` (right-handed: positive roll banks right,
/// rotating `Up` toward `Right`). Delegates to [`build_basis`] when `roll_rad`
/// is zero or non-finite.
pub fn build_basis_roll(forward_hint: Vec3, roll_rad: f32) -> (Vec3, Vec3, Vec3) {
    let (r, f, u) = build_basis(forward_hint);
    if roll_rad == 0.0 || !roll_rad.is_finite() {
        return (r, f, u);
    }
    let (s, c) = roll_rad.sin_cos();
    let right = r.scale(c) - u.scale(s);
    let up = u.scale(c) + r.scale(s);
    (right, f, up)
}

/// Unit forward direction in RAGE's right-handed Z-up frame from `pitch_rad`
/// and `yaw_rad`: `yaw = 0` points along `+Y`, `+pi/2` along `-X`, and
/// negative pitch looks down. Pitch is clamped to `+-85` degrees so
/// [`build_basis`] stays away from the vertical singularity. Non-finite
/// inputs default to `0.0`.
pub fn forward_from_pitch_yaw(pitch_rad: f32, yaw_rad: f32) -> Vec3 {
    let max_pitch = 85.0f32.to_radians();
    let pitch = if pitch_rad.is_finite() {
        pitch_rad.clamp(-max_pitch, max_pitch)
    } else {
        0.0
    };
    let yaw = if yaw_rad.is_finite() { yaw_rad } else { 0.0 };
    let (sp, cp) = pitch.sin_cos();
    let (sy, cy) = yaw.sin_cos();
    Vec3::new(-sy * cp, cy * cp, sp)
}

/// Tilts a direction to `pitch_deg` while keeping its azimuth.
pub fn apply_pitch_deg(dir: Vec3, pitch_deg: f32) -> Vec3 {
    let horiz = Vec3::new(dir.x, dir.y, 0.0)
        .normalize()
        .unwrap_or(Vec3::new(0.0, 1.0, 0.0));
    let pitch = pitch_deg.clamp(-85.0, 85.0).to_radians();
    let cp = pitch.cos();
    Vec3::new(horiz.x * cp, horiz.y * cp, pitch.sin())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sector_pack_round_trips_across_quadrants() {
        for p in [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(31.99, -31.99, 20.5),
            Vec3::new(32.0, -32.0, 0.0),
            Vec3::new(-432.0, 737.0, 5.5),
            Vec3::new(-720.0, -1025.0, 5.5),
            Vec3::new(1248.75, -2499.125, 42.3),
            Vec3::new(-5123.5, 4096.25, 19.8),
        ] {
            let packed = pack_world_pos(p);
            assert!(packed[0].abs() < SECTOR_SIZE && packed[1].abs() < SECTOR_SIZE);
            let back = unpack_world_pos(packed);
            assert!(back.dist(p) < 1e-3, "{p:?} -> {back:?}");
        }
    }

    #[test]
    fn sector_pack_uses_truncation_and_signed_16_bit_halves() {
        let packed = pack_world_pos(Vec3::new(-432.0, 737.0, 5.5));
        let bits = packed[3].to_bits();
        assert_eq!((bits & 0xFFFF) as u16 as i16, -13);
        assert_eq!((bits >> 16) as u16 as i16, 23);
        assert_eq!(packed[0], -16.0);
        assert_eq!(packed[1], 1.0);
        assert_eq!(packed[2], 5.5);
        // Clamped far outside the map instead of wrapping around.
        let far = unpack_world_pos(pack_world_pos(Vec3::new(1.0e9, -1.0e9, 0.0)));
        assert!(far.x > 0.0 && far.y < 0.0);
    }

    /// Heading (`0 = +Y`, `+90 = -X`) and pitch in degrees: the inverse of
    /// the direction the tests build.
    fn yaw_pitch_deg(fwd: Vec3) -> (f32, f32) {
        let yaw = (-fwd.x).atan2(fwd.y).to_degrees();
        let pitch = fwd.z.clamp(-1.0, 1.0).asin().to_degrees();
        (yaw, pitch)
    }

    #[test]
    fn basis_is_orthonormal_right_handed_and_level() {
        for yaw in [-180.0f32, -90.0, -35.0, 0.0, 45.0, 120.0] {
            for pitch in [-30.0f32, -7.0, -1.0, 0.0, 15.0] {
                let y = yaw.to_radians();
                let dir = apply_pitch_deg(Vec3::new(-y.sin(), y.cos(), 0.0), pitch);
                let (r, f, u) = build_basis(dir);
                for v in [r, f, u] {
                    assert!((v.len() - 1.0).abs() < 1e-5);
                }
                assert!(r.dot(f).abs() < 1e-5 && r.dot(u).abs() < 1e-5 && f.dot(u).abs() < 1e-5);
                assert!(r.cross(f).dist(u) < 1e-5);
                assert!(r.z.abs() < 1e-5);
                let (yy, pp) = yaw_pitch_deg(f);
                assert!((pp - pitch).abs() < 1e-3);
                let dy = (yy - yaw).rem_euclid(360.0);
                assert!(!(1e-3..=360.0 - 1e-3).contains(&dy), "yaw {yaw} -> {yy}");
            }
        }
        assert!(Vec3::new(0.0, 0.0, 0.0).normalize().is_none());
        assert!(Vec3::new(f32::NAN, 0.0, 0.0).normalize().is_none());
    }

    #[test]
    fn forward_from_pitch_yaw_matches_rage_convention_and_clamps_pitch() {
        use std::f32::consts::{FRAC_PI_2, PI};

        assert!(forward_from_pitch_yaw(0.0, 0.0).dist(Vec3::new(0.0, 1.0, 0.0)) < 1e-6);
        assert!(forward_from_pitch_yaw(0.0, FRAC_PI_2).dist(Vec3::new(-1.0, 0.0, 0.0)) < 1e-6);
        assert!(forward_from_pitch_yaw(0.0, -FRAC_PI_2).dist(Vec3::new(1.0, 0.0, 0.0)) < 1e-6);
        assert!(forward_from_pitch_yaw(0.0, PI).dist(Vec3::new(0.0, -1.0, 0.0)) < 1e-6);

        let down = forward_from_pitch_yaw((-30.0f32).to_radians(), 0.0);
        assert!(down.z < -0.49 && down.y > 0.86 && (down.len() - 1.0).abs() < 1e-6);

        for yaw in [-180.0f32, -135.0, -90.0, -35.0, 0.0, 45.0, 90.0, 179.5] {
            for pitch in [-85.0f32, -45.0, -7.0, 0.0, 15.0, 85.0] {
                let y = yaw.to_radians();
                let fwd = forward_from_pitch_yaw(pitch.to_radians(), y);
                assert!((fwd.len() - 1.0).abs() < 1e-5);
                let via_pitch = apply_pitch_deg(Vec3::new(-y.sin(), y.cos(), 0.0), pitch);
                assert!(fwd.dist(via_pitch) < 1e-5, "yaw {yaw} pitch {pitch}: {fwd:?} vs {via_pitch:?}");
                let (yy, pp) = yaw_pitch_deg(fwd);
                assert!((pp - pitch).abs() < 1e-3, "pitch {pitch} -> {pp}");
                let dy = (yy - yaw).rem_euclid(360.0);
                assert!(!(1e-2..=360.0 - 1e-2).contains(&dy), "yaw {yaw} -> {yy}");
            }
        }

        // Pitch clamped to +-85 degrees to stay away from the vertical singularity.
        let max_sin = 85.0f32.to_radians().sin();
        let up_clamped = forward_from_pitch_yaw(FRAC_PI_2, 0.0);
        let up_over = forward_from_pitch_yaw(120.0f32.to_radians(), 0.0);
        assert!((up_clamped.z - max_sin).abs() < 1e-6 && up_clamped == up_over);
        let down_clamped = forward_from_pitch_yaw(-FRAC_PI_2, 0.0);
        let down_over = forward_from_pitch_yaw((-120.0f32).to_radians(), 0.0);
        assert!((down_clamped.z + max_sin).abs() < 1e-6 && down_clamped == down_over);

        // Non-finite inputs fall back to 0.0 cleanly.
        assert!(forward_from_pitch_yaw(f32::NAN, 0.0).dist(Vec3::new(0.0, 1.0, 0.0)) < 1e-6);
        assert!(forward_from_pitch_yaw(0.0, f32::NAN).dist(Vec3::new(0.0, 1.0, 0.0)) < 1e-6);
        assert!(forward_from_pitch_yaw(f32::INFINITY, FRAC_PI_2).dist(Vec3::new(-1.0, 0.0, 0.0)) < 1e-6);
        let p_only = forward_from_pitch_yaw((-10.0f32).to_radians(), f32::NEG_INFINITY);
        assert!(p_only.dist(forward_from_pitch_yaw((-10.0f32).to_radians(), 0.0)) < 1e-6);
    }

    #[test]
    fn build_basis_roll_delegates_on_zero_or_non_finite_and_rotates_around_forward() {
        use std::f32::consts::{FRAC_PI_2, PI};

        let dir = forward_from_pitch_yaw((-12.0f32).to_radians(), 35.0f32.to_radians());
        let level = build_basis(dir);
        for roll in [0.0f32, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(build_basis_roll(dir, roll), level, "roll {roll}");
        }

        // Looking +Y: +90 deg roll banks right (Right -> -Z, Up -> +X).
        let (r, f, u) = build_basis_roll(Vec3::new(0.0, 1.0, 0.0), FRAC_PI_2);
        assert!(f.dist(Vec3::new(0.0, 1.0, 0.0)) < 1e-6);
        assert!(r.dist(Vec3::new(0.0, 0.0, -1.0)) < 1e-6);
        assert!(u.dist(Vec3::new(1.0, 0.0, 0.0)) < 1e-6);

        let (r, f, u) = build_basis_roll(Vec3::new(0.0, 1.0, 0.0), -FRAC_PI_2);
        assert!(f.dist(Vec3::new(0.0, 1.0, 0.0)) < 1e-6);
        assert!(r.dist(Vec3::new(0.0, 0.0, 1.0)) < 1e-6);
        assert!(u.dist(Vec3::new(-1.0, 0.0, 0.0)) < 1e-6);

        let (r, _, u) = build_basis_roll(Vec3::new(0.0, 1.0, 0.0), PI);
        assert!(r.dist(Vec3::new(-1.0, 0.0, 0.0)) < 1e-6);
        assert!(u.dist(Vec3::new(0.0, 0.0, -1.0)) < 1e-6);

        for yaw in [-120.0f32, 0.0, 65.0] {
            for pitch in [-35.0f32, 0.0, 20.0] {
                let fwd_hint = forward_from_pitch_yaw(pitch.to_radians(), yaw.to_radians());
                let (r0, f0, u0) = build_basis(fwd_hint);
                for roll_deg in [-180.0f32, -90.0, -25.0, 15.0, 90.0, 135.0] {
                    let roll = roll_deg.to_radians();
                    let (r, f, u) = build_basis_roll(fwd_hint, roll);
                    assert_eq!(f, f0);
                    for v in [r, f, u] {
                        assert!((v.len() - 1.0).abs() < 1e-5);
                    }
                    assert!(r.dot(f).abs() < 1e-5 && r.dot(u).abs() < 1e-5 && f.dot(u).abs() < 1e-5);
                    assert!(r.cross(f).dist(u) < 1e-5);
                    assert!((r.dot(r0) - roll.cos()).abs() < 1e-5);
                    assert!((r.dot(u0) + roll.sin()).abs() < 1e-5);
                    assert!((u.dot(u0) - roll.cos()).abs() < 1e-5);
                    assert!((u.dot(r0) - roll.sin()).abs() < 1e-5);
                }
            }
        }

        // Degenerate forward hint still produces a valid orthonormal basis.
        let (r, f, u) = build_basis_roll(Vec3::new(0.0, 0.0, 0.0), 0.5);
        assert!(r.cross(f).dist(u) < 1e-5 && (r.len() - 1.0).abs() < 1e-5);
    }
}
