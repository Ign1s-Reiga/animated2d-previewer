//! Evaluating a model's own motions.
//!
//! Lives here rather than in `a2d-runtime` because CLAUDE.md §5 keeps Spine and
//! Cubism from sharing animation machinery below `AnimatedModel`.
//!
//! Curves are sampled as authored: cubic Hermite between the keys, with no
//! resampling to a fixed step, so the easing the author drew is the easing that
//! plays. Authored fades are stored in the IR but not applied here; crossfades
//! between motions are the model's business (`GenericCubismModel`).

use a2d_core::ir::cubism::{CubismIr, CurveKey, Motion, Parameter};

/// Samples a curve at `t` seconds.
///
/// Holds the first value before the first key and the last value after the last
/// key. A segment leaving a `stepped` key holds that key's value until the next
/// key. An empty curve has nothing to say and returns `None`, so the parameter
/// keeps whatever it had rather than being forced to zero.
pub fn sample(keys: &[CurveKey], t: f32) -> Option<f32> {
    let first = keys.first()?;
    let last = keys.last()?;
    // Index of the first key strictly after `t`. A NaN time compares false
    // everywhere and so lands on the first key, which is a safe answer.
    let next = keys.partition_point(|k| k.time <= t);
    if next == 0 {
        return Some(first.value);
    }
    if next >= keys.len() {
        return Some(last.value);
    }
    let (k0, k1) = (&keys[next - 1], &keys[next]);
    if k0.stepped {
        return Some(k0.value);
    }
    let span = k1.time - k0.time;
    // Finite keys can still be far enough apart that the span overflows, which
    // would turn the division below into 0 * inf. Treat it like a zero span.
    if !span.is_finite() || span <= f32::EPSILON {
        return Some(k1.value);
    }
    let s = (t - k0.time) / span;
    let (s2, s3) = (s * s, s * s * s);
    // Hermite basis. The slopes are per second, so they scale by the span to
    // become the per-segment tangents the basis expects.
    let h00 = 2.0 * s3 - 3.0 * s2 + 1.0;
    let h10 = s3 - 2.0 * s2 + s;
    let h01 = -2.0 * s3 + 3.0 * s2;
    let h11 = s3 - s2;
    let v = h00 * k0.value + h10 * span * k0.out_slope + h01 * k1.value + h11 * span * k1.in_slope;
    // Huge opposite tangent terms can still overflow to inf - inf. A finite key
    // value is a better answer than NaN, which `Parameter::clamp` lets through.
    Some(if v.is_finite() { v } else { k0.value })
}

/// [`sample`], plus the closing of a looping pass that ends at `end`: past the
/// last key the value runs linearly to the first key's, which it reaches at
/// `end`, unless the final segment is stepped and holds, or the last key is and
/// shows the first value from its own time on. For a parameter that repeats,
/// given as `repeat`, it goes the short way round the range (the native
/// framework goes straight across, which spins a full turn back in one frame).
pub(crate) fn sample_closing(keys: &[CurveKey], t: f32, end: f32, repeat: Option<&Parameter>) -> Option<f32> {
    let value = sample(keys, t)?;
    let (first, last) = (keys.first()?, keys.last()?);
    if last.stepped && t >= last.time {
        return Some(first.value);
    }
    let stepped = keys.len() >= 2 && keys[keys.len() - 2].stepped;
    if stepped || t.is_nan() || t <= last.time {
        return Some(value);
    }
    let s = ((t - last.time) / (end - last.time)).clamp(0.0, 1.0);
    let span = repeat.map(|p| p.maximum - p.minimum).filter(|span| span.is_finite() && *span > 0.0);
    let short = span.and_then(|span| {
        let turn = (first.value - last.value).rem_euclid(span);
        let turn = if turn > span / 2.0 { turn - span } else { turn };
        Some(last.value + turn * s).filter(|v| v.is_finite())
    });
    // Weighted rather than `last + (first - last) * s`, whose difference can overflow.
    let v = short.unwrap_or(last.value * (1.0 - s) + first.value * s);
    Some(if v.is_finite() { v } else { last.value })
}

/// Maps a playhead onto a motion of `duration` seconds.
///
/// Looping wraps (also for a negative playhead, which backwards playback makes);
/// otherwise the playhead is clamped to the motion. A zero or negative duration
/// has nowhere to go and gives `0.0`.
pub fn wrap_time(t: f32, duration: f32, looping: bool) -> f32 {
    if duration.is_nan() || duration <= 0.0 || !t.is_finite() {
        return 0.0;
    }
    if looping {
        t.rem_euclid(duration)
    } else {
        t.clamp(0.0, duration)
    }
}

/// A motion being played: its curves bound to parameter indices once, plus a
/// playhead.
#[derive(Debug, Clone)]
pub struct MotionPlayer {
    motion: usize,
    /// `(curve index, parameter index, repeats)` for every curve that resolved.
    bindings: Vec<(usize, usize, bool)>,
    /// (part curve, part) pairs.
    part_bindings: Vec<(usize, usize)>,
    time: f32,
    looping: bool,
    /// [`Motion::loop_gap`] for a player started looping, else 0. It outlives
    /// `looping`, so that a handover can play out or hold the whole pass.
    gap: f32,
    speed: f32,
    finished: bool,
}

impl MotionPlayer {
    /// Binds motion `motion` of `ir`. `None` if there is no such motion.
    pub fn new(ir: &CubismIr, motion: usize, looping: bool, speed: f32) -> Option<MotionPlayer> {
        let m = ir.motions.get(motion)?;
        let mut bindings = Vec::new();
        let repeating = ir.repeating_parameters();
        for (ci, c) in m.curves.iter().enumerate() {
            // A curve that resolves to nothing is simply not bound; it is
            // reported through `CubismIr::unresolved_motion_targets`.
            if let Some(pi) = ir.motion_target(&c.target) {
                bindings.push((ci, pi, repeating.contains(&pi)));
            }
        }
        let part_bindings =
            m.part_curves.iter().enumerate().filter_map(|(ci, c)| Some((ci, ir.part_target(&c.target)?))).collect();
        let speed = if speed.is_finite() { speed } else { 1.0 };
        // Backwards playback starts at the end, looping or not; starting at 0 would
        // count the very first step as a finished pass.
        let start = if speed < 0.0 { m.duration.max(0.0) } else { 0.0 };
        let gap = if looping && m.loop_gap > 0.0 && (m.duration + m.loop_gap).is_finite() { m.loop_gap } else { 0.0 };
        Some(MotionPlayer { motion, bindings, part_bindings, time: start, looping, gap, speed, finished: false })
    }

    pub fn motion_index(&self) -> usize {
        self.motion
    }

    /// Playhead within the motion, in seconds. Used by tests.
    #[cfg(test)]
    pub fn playhead(&self) -> f32 {
        self.time
    }

    /// Puts the playhead at `t` seconds, clamped to the motion and never
    /// finished. A non-finite `t` gives the start.
    pub fn seek(&mut self, ir: &CubismIr, t: f32) {
        let duration = ir.motions.get(self.motion).map_or(0.0, |m| m.duration);
        self.time = wrap_time(t, duration, false);
        self.finished = false;
    }

    /// Stops the playhead at the end it is heading for and stops looping, so
    /// what is left is a hold of the last frame shown. Used for the outgoing
    /// side of a queued handover.
    pub fn hold_end(&mut self, ir: &CubismIr) {
        let duration = ir.motions.get(self.motion).map_or(0.0, |m| m.duration);
        self.time = if self.speed < 0.0 { 0.0 } else { duration.max(0.0) + self.gap };
        self.looping = false;
    }

    /// Detaches this player from its pass at `at` seconds: the playhead goes
    /// there and the motion stops looping, so advancing it further plays out
    /// the rest of the pass and clamps at the end. Used for the outgoing side
    /// of a handover that starts before the pass ends.
    pub fn detach_at(&mut self, ir: &CubismIr, at: f32) {
        self.seek(ir, at);
        self.looping = false;
    }

    /// Whether advancing by `dt` wall-clock seconds moves the playhead across
    /// `at` (seconds into the pass), and if so how much of `dt` was past it.
    ///
    /// Only a forward playhead can cross: `None` for a zero or negative speed,
    /// for an `at` that is not within `[0, duration)`, for a playhead already
    /// beyond `at`, and for a step of no time. A step that lands exactly on `at`
    /// crosses, with an overshoot of zero. Does not move the playhead.
    pub fn crossing(&self, ir: &CubismIr, dt: f32, at: f32) -> Option<f32> {
        let m = ir.motions.get(self.motion)?;
        if dt.is_nan()
            || dt <= 0.0
            || self.speed.is_nan()
            || self.speed <= 0.0
            || !at.is_finite()
            || at < 0.0
            || at >= m.duration
        {
            return None;
        }
        let raw = self.time + dt * self.speed;
        (self.time <= at && raw >= at).then_some((raw - at) / self.speed)
    }

    /// Whether a non-looping motion has reached its end.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Moves the playhead by `dt` seconds of wall time, scaled by the speed.
    ///
    /// Returns `Some(leftover)` when a pass ended during this step: a looping
    /// motion wrapped, or a non-looping one reached its end. `leftover` is the
    /// wall-clock time that was past the end, so a queued motion taking over
    /// can start that far in rather than dropping it. A step of zero or less
    /// time never ends a pass.
    pub fn advance(&mut self, ir: &CubismIr, dt: f32) -> Option<f32> {
        let Some(m) = ir.motions.get(self.motion) else {
            self.finished = true;
            return Some(0.0);
        };
        if dt <= 0.0 || dt.is_nan() {
            // No time passed: leave the playhead alone. Wrapping it here would
            // turn a backwards motion's start at `duration` into 0.
            return None;
        }
        let raw = self.time + dt * self.speed;
        let pass = m.duration + self.gap;
        self.time = wrap_time(raw, pass, self.looping);
        let past = if self.speed > 0.0 {
            raw - pass
        } else if self.speed < 0.0 {
            -raw
        } else {
            -1.0
        };
        let ran_off = past >= 0.0;
        if !self.looping {
            // Running off either end of a motion that does not loop ends it.
            self.finished = ran_off;
        }
        ran_off.then(|| if self.speed != 0.0 { past / self.speed.abs() } else { 0.0 })
    }

    /// Writes this motion's value at the playhead into `values`, clamped to
    /// each parameter's range, or wrapped into it for a parameter that repeats
    /// (see [`CubismIr::repeating_parameters`]). Curves with no keys leave their
    /// parameter alone. A pure function of the playhead: the wrap keeps no state.
    ///
    /// Part opacities, clamped to 0..1, go after the parameters in `values`.
    pub fn apply(&self, ir: &CubismIr, values: &mut [f32]) {
        let Some(m) = ir.motions.get(self.motion) else { return };
        for &(ci, pi, repeats) in &self.bindings {
            let (Some(curve), Some(param)) = (m.curves.get(ci), ir.parameters.get(pi)) else { continue };
            let Some(v) = self.value(m, &curve.keys, repeats.then_some(param)) else { continue };
            if let Some(slot) = values.get_mut(pi) {
                *slot = if repeats { param.wrap(v) } else { param.clamp(v) };
            }
        }
        for (part, v) in self.part_values(ir) {
            if let Some(slot) = values.get_mut(ir.parameters.len() + part) {
                *slot = v.clamp(0.0, 1.0);
            }
        }
    }

    /// `(part, value)` for every part curve, at the playhead.
    pub fn part_values<'a>(&'a self, ir: &'a CubismIr) -> impl Iterator<Item = (usize, f32)> + 'a {
        ir.motions.get(self.motion).into_iter().flat_map(move |m| {
            self.part_bindings
                .iter()
                .filter_map(move |&(ci, part)| Some((part, self.value(m, &m.part_curves.get(ci)?.keys, None)?)))
        })
    }

    fn value(&self, m: &Motion, keys: &[CurveKey], repeat: Option<&Parameter>) -> Option<f32> {
        if self.gap > 0.0 {
            sample_closing(keys, self.time, m.duration + self.gap, repeat)
        } else {
            sample(keys, self.time)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(time: f32, value: f32, in_slope: f32, out_slope: f32) -> CurveKey {
        CurveKey { time, value, in_slope, out_slope, stepped: false }
    }

    #[test]
    fn a_linear_segment_is_exact_at_the_midpoint() {
        // Chord from (0, 0) to (2, 4) is slope 2; the midpoint is 2.
        let keys = [key(0.0, 0.0, 2.0, 2.0), key(2.0, 4.0, 2.0, 2.0)];
        assert!((sample(&keys, 1.0).unwrap() - 2.0).abs() < 1e-6);
        assert!((sample(&keys, 0.5).unwrap() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_hermite_segment_matches_a_hand_computed_cubic() {
        // v0 = 0, v1 = 1, span 1, m0 = m1 = 0 is smoothstep: 3s^2 - 2s^3.
        // At s = 0.25: 3/16 - 2/64 = 0.15625.
        let keys = [key(0.0, 0.0, 0.0, 0.0), key(1.0, 1.0, 0.0, 0.0)];
        assert!((sample(&keys, 0.25).unwrap() - 0.15625).abs() < 1e-6);
        // v0 = 1, v1 = 2, span 2, m0 = 1, m1 = -1, s = 0.5:
        // h00 = h01 = 0.5, h10 = 0.125, h11 = -0.125.
        // 0.5*1 + 0.125*2*1 + 0.5*2 + (-0.125)*2*(-1) = 0.5 + 0.25 + 1 + 0.25 = 2.0
        let keys = [key(0.0, 1.0, 0.0, 1.0), key(2.0, 2.0, -1.0, 0.0)];
        assert!((sample(&keys, 1.0).unwrap() - 2.0).abs() < 1e-6);
    }

    #[test]
    fn a_span_that_overflows_does_not_produce_nan() {
        // Both times are finite but their difference is inf.
        let keys = [key(-3e38, 1.0, 0.0, 0.0), key(3e38, 2.0, 0.0, 0.0)];
        let v = sample(&keys, 0.0).unwrap();
        assert!(v.is_finite(), "{v}");
    }

    #[test]
    fn opposite_huge_tangents_do_not_produce_nan() {
        // h10 * span * out_slope and h11 * span * in_slope overflow with
        // opposite signs, so their sum would be inf - inf.
        let keys = [key(0.0, 1.0, 0.0, 3e38), key(4000.0, 2.0, 3e38, 0.0)];
        let v = sample(&keys, 2000.0).unwrap();
        assert!(v.is_finite(), "{v}");
        assert_eq!(v, 1.0, "falls back to the segment's starting value");
    }

    #[test]
    fn a_stepped_segment_holds_until_the_next_key() {
        let mut k0 = key(0.0, 3.0, 0.0, 0.0);
        k0.stepped = true;
        let keys = [k0, key(1.0, 7.0, 0.0, 0.0), key(2.0, 9.0, 0.0, 0.0)];
        assert_eq!(sample(&keys, 0.0), Some(3.0));
        assert_eq!(sample(&keys, 0.999), Some(3.0));
        assert_eq!(sample(&keys, 1.0), Some(7.0));
    }

    #[test]
    fn it_holds_before_the_first_key_and_after_the_last() {
        let keys = [key(1.0, 5.0, 0.0, 0.0), key(2.0, 8.0, 0.0, 0.0)];
        assert_eq!(sample(&keys, -3.0), Some(5.0));
        assert_eq!(sample(&keys, 0.5), Some(5.0));
        assert_eq!(sample(&keys, 2.0), Some(8.0));
        assert_eq!(sample(&keys, 99.0), Some(8.0));
    }

    #[test]
    fn a_single_key_is_a_constant_and_an_empty_curve_is_nothing() {
        let keys = [key(0.5, 4.0, 9.0, 9.0)];
        assert_eq!(sample(&keys, 0.0), Some(4.0));
        assert_eq!(sample(&keys, 100.0), Some(4.0));
        assert_eq!(sample(&[], 1.0), None);
    }

    #[test]
    fn a_nan_time_does_not_panic() {
        let keys = [key(0.0, 1.0, 0.0, 0.0), key(1.0, 2.0, 0.0, 0.0)];
        assert_eq!(sample(&keys, f32::NAN), Some(1.0));
    }

    #[test]
    fn looping_wraps_and_non_looping_clamps() {
        assert_eq!(wrap_time(2.0, 2.0, true), 0.0);
        assert!((wrap_time(2.5, 2.0, true) - 0.5).abs() < 1e-6);
        assert!((wrap_time(-0.5, 2.0, true) - 1.5).abs() < 1e-6);
        assert_eq!(wrap_time(2.0, 2.0, false), 2.0);
        assert_eq!(wrap_time(5.0, 2.0, false), 2.0);
        assert_eq!(wrap_time(-1.0, 2.0, false), 0.0);
        assert_eq!(wrap_time(1.0, 0.0, true), 0.0);
    }
    // ---- repeating parameters ----

    use a2d_core::ir::cubism::{Motion, MotionCurve, Parameter};

    fn curve(target: &str, keys: Vec<CurveKey>) -> MotionCurve {
        MotionCurve { target: target.into(), keys, ..MotionCurve::default() }
    }

    /// Parameter `A` on [-30, 30]. Motion 0 ramps it linearly 0 -> 180 over 4 s
    /// (slope 45/s). With `marked`, motion 1 holds `A` at 360 (a rest phase wholly
    /// beyond the range), which is what marks it as repeating; without it the
    /// ramp alone, which has an in-range key, is not evidence of a loop.
    fn ramp_ir(marked: bool) -> CubismIr {
        let mut motions = vec![Motion {
            name: "ramp".into(),
            duration: 4.0,
            curves: vec![curve("A", vec![key(0.0, 0.0, 45.0, 45.0), key(4.0, 180.0, 45.0, 45.0)])],
            ..Motion::default()
        }];
        if marked {
            motions.push(Motion {
                name: "rest".into(),
                duration: 1.0,
                curves: vec![curve("A", vec![key(0.0, 360.0, 0.0, 0.0)])],
                ..Motion::default()
            });
        }
        let parameters = vec![Parameter { id: "A".into(), minimum: -30.0, maximum: 30.0, default: 0.0 }];
        CubismIr { parameters, motions, ..CubismIr::default() }
    }

    fn value_at(ir: &CubismIr, motion: usize, t: f32) -> f32 {
        let mut player = MotionPlayer::new(ir, motion, true, 1.0).expect("motion");
        player.seek(ir, t);
        let mut values = vec![0.0];
        player.apply(ir, &mut values);
        values[0]
    }

    #[test]
    fn a_repeating_parameter_wraps_instead_of_clamping() {
        let ir = ramp_ir(true);
        assert_eq!(ir.repeating_parameters(), vec![0]);
        // 45 t wrapped into [-30, 30): t=1 -> 45 -> -15, t=2 -> 90 -> -30,
        // t=3 -> 135 -> 15, t=4 -> 180 -> 0, the same as t=0.
        assert!((value_at(&ir, 0, 1.0) - -15.0).abs() < 1e-3);
        let two = value_at(&ir, 0, 2.0);
        assert!((two - -30.0).abs() < 1e-3 || (two - 30.0).abs() < 1e-3, "{two}");
        assert!((value_at(&ir, 0, 3.0) - 15.0).abs() < 1e-3);
        assert!(value_at(&ir, 0, 4.0).abs() < 1e-3);
        assert!((value_at(&ir, 0, 4.0) - value_at(&ir, 0, 0.0)).abs() < 1e-3);
        // The held rest phase 360 is six turns round: 0.
        assert!(value_at(&ir, 1, 0.0).abs() < 1e-3);
    }

    #[test]
    fn without_evidence_of_a_loop_the_same_ramp_clamps() {
        let ir = ramp_ir(false);
        assert!(ir.repeating_parameters().is_empty());
        assert_eq!(value_at(&ir, 0, 1.0), 30.0);
        assert_eq!(value_at(&ir, 0, 3.0), 30.0);
    }

    #[test]
    fn an_overshoot_just_past_the_range_still_clamps() {
        let mut ir = ramp_ir(false);
        ir.motions[0].curves[0].keys = vec![key(0.0, 30.5, 0.0, 0.0), key(4.0, 30.5, 0.0, 0.0)];
        assert!(ir.repeating_parameters().is_empty());
        assert_eq!(value_at(&ir, 0, 1.0), 30.0);
    }

    #[test]
    fn a_looping_player_is_continuous_across_every_wrap_of_a_repeating_parameter() {
        // Three passes at 60 Hz of a ramp that turns the parameter 1.5 times per
        // pass. Each step moves at most slope/60 round the circle; the pass
        // boundary adds no jump because 180 is three whole turns.
        let ir = ramp_ir(true);
        let mut player = MotionPlayer::new(&ir, 0, true, 1.0).expect("motion");
        let mut values = vec![0.0];
        player.apply(&ir, &mut values);
        let mut last = values[0];
        let mut wraps = 0;
        for _ in 0..(3 * 4 * 60) {
            if player.advance(&ir, 1.0 / 60.0).is_some() {
                wraps += 1;
            }
            player.apply(&ir, &mut values);
            let raw = (values[0] - last).rem_euclid(60.0);
            let step = raw.min(60.0 - raw);
            assert!(step <= 45.0 / 60.0 + 1e-3, "jumped {step} to {} from {last}", values[0]);
            last = values[0];
        }
        assert!(wraps >= 2, "{wraps}");
    }

    // ---- the closing of a looping pass ----

    /// A two second motion with a half second gap. Parameters `L` (linear 0 to
    /// 8), `B` (eased 1 to 3), `S` (stepped 2 then 6), `E` (1 to 5, ending at
    /// 1 s), `O` (one key, 7) on [-30, 30], `R` the same but repeating (0 to
    /// 50), and a part `P` fading 1 to 0.
    fn closing_ir() -> CubismIr {
        let linear = |to: f32, from: f32, end: f32| {
            let slope = (to - from) / end;
            vec![key(0.0, from, slope, slope), key(end, to, slope, slope)]
        };
        let mut stepped = key(0.0, 2.0, 0.0, 0.0);
        stepped.stepped = true;
        let motion = Motion {
            name: "m".into(),
            duration: 2.0,
            loop_gap: 0.5,
            curves: vec![
                curve("L", linear(8.0, 0.0, 2.0)),
                curve("B", vec![key(0.0, 1.0, 0.0, 0.0), key(2.0, 3.0, 0.0, 0.0)]),
                curve("S", vec![stepped, key(2.0, 6.0, 0.0, 0.0)]),
                curve("E", linear(5.0, 1.0, 1.0)),
                curve("O", vec![key(0.5, 7.0, 0.0, 0.0)]),
                curve("R", linear(50.0, 0.0, 2.0)),
            ],
            part_curves: vec![curve("P", linear(0.0, 1.0, 2.0))],
            ..Motion::default()
        };
        let parameters = ["L", "B", "S", "E", "O", "R"].map(|id| Parameter {
            id: id.into(),
            minimum: -30.0,
            maximum: 30.0,
            default: 0.0,
        });
        CubismIr {
            parameters: parameters.to_vec(),
            parameter_repeats: Some(vec![false, false, false, false, false, true]),
            part_ids: vec!["P".into()],
            motions: vec![motion],
            ..CubismIr::default()
        }
    }

    fn values(ir: &CubismIr, player: &MotionPlayer) -> Vec<f32> {
        let mut values = vec![0.0; ir.parameters.len() + ir.part_ids.len()];
        player.apply(ir, &mut values);
        values
    }

    fn close(got: &[f32], want: &[f32]) {
        assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-4), "{got:?}, expected {want:?}");
    }

    /// A player advanced from the start to `t`.
    fn played(ir: &CubismIr, looping: bool, t: f32) -> MotionPlayer {
        let mut player = MotionPlayer::new(ir, 0, looping, 1.0).expect("motion");
        player.advance(ir, t);
        player
    }

    #[test]
    fn a_looping_pass_closes_from_the_last_key_to_the_first() {
        let ir = closing_ir();
        //                      L    B    S    E          O    R     P
        for (t, want) in [
            (1.0, [4.0, 2.0, 2.0, 5.0, 7.0, 25.0, 0.5]),
            // E is a third of the way from 5 (at 1 s) to 1 (at 2.5 s) at 1.5 s.
            (1.5, [6.0, 2.6875, 2.0, 11.0 / 3.0, 7.0, -22.5, 0.25]),
            (2.0, [8.0, 3.0, 6.0, 7.0 / 3.0, 7.0, -10.0, 0.0]),
            // R goes the short way, 50 (-10) up to 60 (0), not back down.
            (2.125, [6.0, 2.5, 6.0, 2.0, 7.0, -7.5, 0.25]),
            (2.25, [4.0, 2.0, 6.0, 5.0 / 3.0, 7.0, -5.0, 0.5]),
            (2.375, [2.0, 1.5, 6.0, 4.0 / 3.0, 7.0, -2.5, 0.75]),
        ] {
            close(&values(&ir, &played(&ir, true, t)), &want);
        }
        // Played once, or without a gap, the last key is held.
        let held = [8.0, 3.0, 6.0, 5.0, 7.0, -10.0, 0.0];
        close(&values(&ir, &played(&ir, false, 2.25)), &held);
        let mut flat = closing_ir();
        flat.motions[0].loop_gap = 0.0;
        let mut player = played(&flat, true, 1.5);
        assert_eq!(values(&flat, &player)[3], 5.0);
        assert_eq!(player.advance(&flat, 0.5), Some(0.0));
    }

    #[test]
    fn a_looping_pass_lasts_the_duration_and_the_gap_in_both_directions() {
        let ir = closing_ir();
        let mut player = played(&ir, true, 2.25);
        assert_eq!(player.playhead(), 2.25);
        assert_eq!(player.advance(&ir, 0.5), Some(0.25));
        assert_eq!(player.playhead(), 0.25);
        // A step longer than the gap, over all of it.
        let mut player = played(&ir, true, 1.875);
        assert_eq!(player.advance(&ir, 1.0), Some(0.375));
        assert_eq!(player.playhead(), 0.375);

        let mut back = MotionPlayer::new(&ir, 0, true, -1.0).expect("motion");
        assert_eq!(back.playhead(), 2.0);
        assert_eq!(back.advance(&ir, 1.0), None);
        assert_eq!(back.advance(&ir, 1.25), Some(0.25));
        assert_eq!(back.playhead(), 2.25);
        close(&values(&ir, &back)[..1], &[4.0]);

        let once = played(&ir, false, 2.25);
        assert_eq!((once.playhead(), once.is_finished()), (2.0, true));
        let mut once = MotionPlayer::new(&ir, 0, false, 1.0).expect("motion");
        assert_eq!(once.advance(&ir, 2.25), Some(0.25));
    }

    #[test]
    fn a_held_or_detached_looping_player_keeps_the_whole_pass() {
        let ir = closing_ir();
        let first = [0.0, 1.0, 6.0, 1.0, 7.0, 0.0, 1.0];
        let mut held = played(&ir, true, 2.75);
        held.hold_end(&ir);
        assert_eq!(held.playhead(), 2.5);
        close(&values(&ir, &held), &first);

        let mut detached = played(&ir, true, 0.5);
        detached.detach_at(&ir, 1.0);
        assert_eq!(detached.advance(&ir, 10.0), Some(8.5));
        assert_eq!((detached.playhead(), detached.is_finished()), (2.5, true));
        close(&values(&ir, &detached), &first);

        // No handover starts inside the gap.
        assert_eq!(played(&ir, true, 1.75).crossing(&ir, 0.5, 2.125), None);

        // A still picture stops at the duration.
        let mut sought = played(&ir, true, 0.5);
        sought.seek(&ir, 9.0);
        assert_eq!(sought.playhead(), 2.0);
        close(&values(&ir, &sought)[..1], &[8.0]);
    }

    #[test]
    fn closing_stays_finite_and_falls_back_on_an_unusable_range() {
        let keys = [key(0.0, -3e38, 0.0, 0.0), key(1.0, 3e38, 0.0, 0.0)];
        let param = |minimum, maximum| Parameter { id: "A".into(), minimum, maximum, default: 0.0 };
        for repeat in [None, Some(param(0.0, 0.0)), Some(param(f32::MIN, f32::MAX)), Some(param(-30.0, 30.0))] {
            for t in [1.25, 1.5, 2.0] {
                let v = sample_closing(&keys, t, 2.0, repeat.as_ref()).unwrap();
                assert!(v.is_finite(), "{repeat:?} at {t}: {v}");
            }
        }
        // No usable range: straight across, 4 to 0.
        let keys = [key(0.0, 0.0, 0.0, 0.0), key(1.0, 4.0, 0.0, 0.0)];
        for range in [param(0.0, 0.0), param(f32::NAN, 1.0), param(1.0, -1.0)] {
            assert_eq!(sample_closing(&keys, 1.5, 2.0, Some(&range)), Some(2.0));
        }
        // Only the final segment decides: stepped, then linear, still closes.
        let mut steps = [key(0.0, 0.0, 0.0, 0.0), key(0.5, 2.0, 4.0, 0.0), key(1.0, 4.0, 4.0, 4.0)];
        steps[0].stepped = true;
        assert_eq!(sample_closing(&steps, 1.5, 2.0, None), Some(2.0));
        // The short way can also be downwards: 4 back to 0, not up to 60.
        assert_eq!(sample_closing(&keys, 1.5, 2.0, Some(&param(-30.0, 30.0))), Some(2.0));
        assert_eq!(sample_closing(&[], 1.5, 2.0, None), None);
    }

    #[test]
    fn pose_just_before_the_end_meets_the_start_for_a_repeating_parameter() {
        let ir = ramp_ir(true);
        let end = value_at(&ir, 0, 4.0 - 1e-3);
        let start = value_at(&ir, 0, 0.0);
        let raw = (end - start).rem_euclid(60.0);
        assert!(raw.min(60.0 - raw) < 0.1, "{end} vs {start}");
    }
}
