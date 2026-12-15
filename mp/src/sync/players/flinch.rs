//! A short, cosmetic flinch on a remote player's copy the moment one of our shots hits it (0.21.0).
//!
//! The victim's real reaction reaches our screen one round trip plus the playback buffer later
//! (100-350 ms). Until then the copy bends away from the shot on the hit body part. It only adds
//! a small rotation on top of the received pose and fades to nothing, so the victim's own pose
//! takes over without a pop. No native, no ragdoll, no health change.

use vicelink_game::ped::pose::{
    LocalPoseFrame, POSE_PALETTE_V1, Quat, SkeletonBindModel, Vec3, quat_conj, quat_from_axis_angle, quat_mul,
};

use crate::sync::combat::BodyPart;

/// The flinch reaches full strength here (ms after the hit).
pub const FLINCH_PEAK_MS: f64 = 60.0;
/// ... and is gone here: past one typical round trip plus the playback buffer.
pub const FLINCH_END_MS: f64 = 300.0;

/// One flinch on a copy: what was hit, the bullet's horizontal travel direction (world), when.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flinch {
    pub part: BodyPart,
    pub dir: [f32; 2],
    pub at_ms: f64,
}

impl Flinch {
    /// `None` when the shot direction is unknown (shooter on top of the copy).
    pub fn new(part: BodyPart, shooter: Vec3, copy: Vec3, at_ms: f64) -> Option<Self> {
        let (dx, dy) = (copy[0] - shooter[0], copy[1] - shooter[1]);
        let len = dx.hypot(dy);
        (len.is_finite() && len > 0.05).then(|| Self { part, dir: [dx / len, dy / len], at_ms })
    }

    /// `true` once it has faded out (then it can be dropped).
    pub fn done(&self, now_ms: f64) -> bool {
        now_ms - self.at_ms >= FLINCH_END_MS
    }
}

/// Strength `0..=1` at `elapsed_ms`: a quick rise, a smooth fall, `0` at both ends.
pub fn envelope(elapsed_ms: f64) -> f32 {
    if !(elapsed_ms > 0.0 && elapsed_ms < FLINCH_END_MS) {
        return 0.0;
    }
    let smooth = |t: f64| t * t * (3.0 - 2.0 * t);
    let k = if elapsed_ms <= FLINCH_PEAK_MS {
        smooth(elapsed_ms / FLINCH_PEAK_MS)
    } else {
        1.0 - smooth((elapsed_ms - FLINCH_PEAK_MS) / (FLINCH_END_MS - FLINCH_PEAK_MS))
    };
    k as f32
}

/// Palette indices (see [`POSE_PALETTE_V1`]) and peak angles (degrees) bent for a hit part.
fn bones_for(part: BodyPart) -> &'static [(usize, f32)] {
    // Spine1, Spine3, Spine5 share the torso bend; the limbs get most of it themselves.
    match part {
        BodyPart::Torso => &[(4, 3.0), (6, 3.0), (8, 3.0)],
        BodyPart::Head => &[(6, 2.5), (8, 2.5), (10, 6.0)],
        BodyPart::LeftArm => &[(6, 2.0), (12, 6.0), (13, 10.0)],
        BodyPart::RightArm => &[(6, 2.0), (16, 6.0), (17, 10.0)],
        BodyPart::LeftLeg => &[(4, 2.0), (20, 8.0)],
        BodyPart::RightLeg => &[(4, 2.0), (24, 8.0)],
    }
}

/// Object-space orientation of `bone` in `frame` (product of the local rotations up its parents).
fn object_quat(frame: &LocalPoseFrame, bind: &SkeletonBindModel, bone: usize) -> Option<Quat> {
    let mut chain = [0usize; 64];
    let mut n = 0;
    let mut b = bone as i32;
    while b >= 0 {
        let u = b as usize;
        if n == chain.len() || !frame.is_valid(u) {
            return None;
        }
        chain[n] = u;
        n += 1;
        b = i32::from(*bind.parents.get(u)?);
    }
    Some(chain[..n].iter().rev().fold([0.0, 0.0, 0.0, 1.0], |q, &u| quat_mul(q, frame.local_quats[u])))
}

/// Adds the flinch to a decoded same-model pose. `heading_deg` is the copy's heading (the frame
/// is in the copy's own space: `x` right, `y` forward, `z` up). Returns how many bones moved.
pub fn apply(frame: &mut LocalPoseFrame, bind: &SkeletonBindModel, f: &Flinch, heading_deg: f32, now_ms: f64) -> usize {
    let k = envelope(now_ms - f.at_ms);
    if k <= 0.0 || !heading_deg.is_finite() {
        return 0;
    }
    let (s, c) = heading_deg.to_radians().sin_cos();
    // World to the copy's space: right = (cos h, sin h), forward = (-sin h, cos h).
    let d = [f.dir[0] * c + f.dir[1] * s, -f.dir[0] * s + f.dir[1] * c, 0.0];
    // Turning +z about up x d tips the top of the bone along the bullet: away from the shooter.
    let axis = [-d[1], d[0], 0.0];
    let mut moved = 0;
    for &(k_pal, deg) in bones_for(f.part) {
        let Some(b) = bind.palette_bone_idx.get(k_pal).and_then(|&b| usize::try_from(b).ok()) else { continue };
        debug_assert!(k_pal < POSE_PALETTE_V1.len());
        let Some(p) = bind.parents.get(b).and_then(|&p| usize::try_from(p).ok()) else { continue };
        // Parent orientation as it is now (bones moved earlier in this loop are its ancestors,
        // so this already includes them): the turn is about the same object axis for each.
        let (Some(qp), true) = (object_quat(frame, bind, p), frame.is_valid(b)) else { continue };
        let turn = quat_from_axis_angle(axis, (deg * k).to_radians());
        let local_turn = quat_mul(quat_mul(quat_conj(qp), turn), qp);
        frame.local_quats[b] = quat_mul(local_turn, frame.local_quats[b]);
        moved += 1;
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use vicelink_game::ped::pose::{QUAT_IDENTITY, quat_rot};

    #[test]
    fn envelope_starts_and_ends_at_zero_and_peaks_once() {
        assert_eq!(envelope(0.0), 0.0);
        assert_eq!(envelope(-5.0), 0.0);
        assert_eq!(envelope(FLINCH_END_MS), 0.0);
        assert_eq!(envelope(10_000.0), 0.0);
        assert!((envelope(FLINCH_PEAK_MS) - 1.0).abs() < 1e-6);
        // No jumps: neighbouring frames (1 ms apart) never differ by more than a few percent.
        let mut prev = 0.0f32;
        for ms in 1..=(FLINCH_END_MS as i32 + 5) {
            let v = envelope(f64::from(ms));
            assert!((v - prev).abs() < 0.03, "step at {ms} ms: {prev} -> {v}");
            prev = v;
        }
    }

    #[test]
    fn no_direction_when_the_shooter_stands_on_the_copy() {
        assert!(Flinch::new(BodyPart::Torso, [1.0, 1.0, 0.0], [1.0, 1.01, 5.0], 0.0).is_none());
        let f = Flinch::new(BodyPart::Torso, [0.0, 0.0, 0.0], [3.0, 4.0, 0.0], 0.0).unwrap();
        assert!((f.dir[0] - 0.6).abs() < 1e-6 && (f.dir[1] - 0.8).abs() < 1e-6);
    }

    /// A straight chain: root (0) -> spine_root (1) -> spine0..spine5 (2..7); palette maps onto it.
    fn spine_bind() -> (SkeletonBindModel, LocalPoseFrame) {
        let parents: Vec<i16> = vec![-1, 0, 1, 2, 3, 4, 5, 6];
        let n = parents.len();
        let mut palette = [-1i16; vicelink_game::ped::pose::PALETTE_LEN];
        for (pal, raw) in [(0, 0), (2, 1), (3, 2), (4, 3), (5, 4), (6, 5), (7, 6), (8, 7)] {
            palette[pal] = raw;
        }
        let bind = SkeletonBindModel::build(parents, vec![QUAT_IDENTITY; n], vec![[0.0; 3]; n], palette);
        let mut frame = LocalPoseFrame { part0_bones: n, total_bones: n, local_quats: vec![QUAT_IDENTITY; n], ..Default::default() };
        frame.local_pos = vec![[0.0; 3]; n];
        for b in 0..n {
            frame.set_valid(b);
        }
        (bind, frame)
    }

    #[test]
    fn a_torso_hit_bends_the_top_away_from_the_shooter_and_fades_out() {
        let (bind, mut frame) = spine_bind();
        // Shooter south of the copy, copy facing north (heading 0): the bullet travels +y.
        let f = Flinch::new(BodyPart::Torso, [0.0, -10.0, 0.0], [0.0, 0.0, 0.0], 1000.0).unwrap();
        assert_eq!(apply(&mut frame, &bind, &f, 0.0, 1000.0 + FLINCH_PEAK_MS), 3);
        let top = object_quat(&frame, &bind, 7).unwrap();
        let up = quat_rot(top, [0.0, 0.0, 1.0]);
        assert!(up[1] > 0.1, "leans back, away from the shooter: {up:?}");
        assert!(up[0].abs() < 1e-4, "no sideways lean for a shot from straight ahead: {up:?}");
        let total = up[1].atan2(up[2]).to_degrees();
        assert!((total - 9.0).abs() < 0.1, "three spine bones, 3 degrees each: {total}");

        // The copy turned to face east (heading -90): the same shot now comes from its right side.
        let (bind, mut frame) = spine_bind();
        apply(&mut frame, &bind, &f, -90.0, 1000.0 + FLINCH_PEAK_MS);
        let up = quat_rot(object_quat(&frame, &bind, 7).unwrap(), [0.0, 0.0, 1.0]);
        assert!(up[0] < -0.1 && up[1].abs() < 1e-4, "leans to its left: {up:?}");

        // Faded out: the received pose is left exactly as it was.
        let (bind, mut frame) = spine_bind();
        let before = frame.local_quats.clone();
        assert_eq!(apply(&mut frame, &bind, &f, 0.0, 1000.0 + FLINCH_END_MS), 0);
        assert_eq!(frame.local_quats, before);
    }

    #[test]
    fn bones_the_copy_lacks_are_skipped() {
        let (bind, mut frame) = spine_bind();
        let f = Flinch::new(BodyPart::LeftArm, [0.0, -10.0, 0.0], [0.0, 0.0, 0.0], 0.0).unwrap();
        // Only Spine3 (palette 6) exists of the arm set in this skeleton.
        assert_eq!(apply(&mut frame, &bind, &f, 0.0, FLINCH_PEAK_MS), 1);
    }
}
