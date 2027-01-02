//! Physics constraints: a bone that swings and lags behind its own movement.
//!
//! The formulas were worked out by reading the reference runtimes, and none of their
//! code is used; see "Physics" in a2d-spine's docs/versions.md. The simulation
//! belongs to the playing model; a pose that is only looked at (a scrub, the
//! bounds of a new model, a crossfade copy) shows physics at rest.

use a2d_core::ir::spine::{PhysicsConstraint, PhysicsProperty, DEFAULT_REFERENCE_SCALE};
use a2d_core::{Affine2, Vec2};

use crate::spine::pose::PhysicsPose;

/// Whether a timeline for all constraints sets this one's `property`.
pub(crate) fn is_global(c: &PhysicsConstraint, property: PhysicsProperty) -> bool {
    match property {
        PhysicsProperty::Inertia => c.inertia_global,
        PhysicsProperty::Strength => c.strength_global,
        PhysicsProperty::Damping => c.damping_global,
        PhysicsProperty::Mass => c.mass_global,
        PhysicsProperty::Wind => c.wind_global,
        PhysicsProperty::Gravity => c.gravity_global,
        PhysicsProperty::Mix => c.mix_global,
    }
}

/// The most seconds one update simulates. Our own choice: a stalled host must
/// not cost thousands of steps.
const MAX_DELTA: f32 = 1.0;

/// A state value beyond this has run away. Our own choice, far outside any rig
/// and far enough from the end of `f32` that children stay finite.
const MAX_STATE: f32 = 1e9;

/// One value that swings: how far it is off, and how fast that changes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Spring {
    offset: f32,
    velocity: f32,
}

/// The simulation of one constraint. The default is the reset state.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct PhysicsState {
    anchored: bool,
    /// Where the bone was before this step's own offset, for x and y.
    anchor: Vec2,
    /// Where the bone ended up, and its tip from there, for rotation and scale.
    position: Vec2,
    tip: Vec2,
    x: Spring,
    y: Spring,
    rotate: Spring,
    scale: Spring,
    /// Time not yet stepped.
    remaining: f32,
    /// Time that passed while the mix was 0 or the skin left the constraint
    /// out, which the next step takes.
    pending: f32,
}

/// What one step reads besides the state and the bone.
pub(crate) struct Step<'a> {
    pub constraint: &'a PhysicsConstraint,
    pub values: PhysicsPose,
    pub bone_length: f32,
    pub skeleton_scale: Vec2,
    pub reference_scale: f32,
    /// Real seconds since the last evaluation; 0 while paused. In a step of 0 a
    /// move of the bone causes no swing. A turn does, as in the reference.
    pub dt: f32,
}

impl PhysicsState {
    /// Lets time pass without a step.
    pub(crate) fn wait(&mut self, dt: f32) {
        self.pending += dt;
    }

    /// Advances the simulation and returns the bone's new world transform.
    /// Damaged values leave the bone where it is.
    pub(crate) fn apply(&mut self, step: &Step, world: Affine2) -> Affine2 {
        if step.values.mix == 0.0 {
            self.wait(step.dt);
            return world;
        }
        let mut next = *self;
        let out = next.advance(step, world);
        // The result is bounded too: a finite offset times a huge amount would
        // still overflow in a child.
        if next.is_sane() && [out.a, out.b, out.c, out.d, out.tx, out.ty].iter().all(|v| v.abs() < MAX_STATE) {
            *self = next;
            out
        } else {
            *self = Self::default();
            world
        }
    }

    fn is_sane(&self) -> bool {
        let springs = [self.x, self.y, self.rotate, self.scale];
        [self.anchor, self.position, self.tip]
            .iter()
            .flat_map(|v| [v.x, v.y])
            .chain(springs.iter().flat_map(|s| [s.offset, s.velocity]))
            .all(|v| v.abs() < MAX_STATE)
    }

    fn advance(&mut self, step: &Step, mut world: Affine2) -> Affine2 {
        let (c, v) = (step.constraint, step.values);
        // A negative amount moves nothing; `max` also turns NaN into 0.
        let (ax, ay) = (c.x.max(0.0), c.y.max(0.0));
        let (rotate, shear, stretch) = (c.rotate.max(0.0), c.shear_x.max(0.0), c.scale_x.max(0.0));
        let mix = v.mix;

        let reset = !self.anchored;
        // With no time passed no move is followed (the limit is 0) and nothing is
        // stepped, but anchor and previous position stay with the bone.
        let delta = self.pending + step.dt;
        let moving = delta > 0.0;

        let h = 1.0 / f32::from(if c.fps == 0 { 60 } else { c.fps });
        let decay = v.damping.clamp(0.0, 1.0).powf(60.0 * h);
        let m = v.mass_inverse.max(0.0) * h;
        let strength = v.strength.max(0.0);
        let f = step.reference_scale;
        let f = if f > 0.0 && f.is_finite() { f } else { DEFAULT_REFERENCE_SCALE };
        // Not `f32::clamp`, which panics on a NaN bound.
        let limit = if c.limit >= 0.0 { c.limit.min(f32::MAX) } else { 0.0 };
        let sk = step.skeleton_scale;
        let (qx, qy) = (limit * delta * sk.x.abs(), limit * delta * sk.y.abs());
        let within = |value: f32, q: f32| value.max(-q).min(q);

        let mut steps = 0;
        if moving {
            self.remaining = (self.remaining + delta).min(MAX_DELTA);
            self.pending = 0.0;
        }
        if reset {
            self.anchored = true;
            self.anchor = world.translation();
        } else {
            while moving && self.remaining >= h {
                self.remaining -= h;
                steps += 1;
            }
            let b = world.translation();
            if ax > 0.0 {
                self.x.offset += within((self.anchor.x - b.x) * v.inertia, qx);
                self.anchor.x = b.x;
                for _ in 0..steps {
                    self.x.velocity += (v.wind * f * sk.x - strength * self.x.offset) * m;
                    self.x.offset += self.x.velocity * h;
                    self.x.velocity *= decay;
                }
            }
            if ay > 0.0 {
                self.y.offset += within((self.anchor.y - b.y) * v.inertia, qy);
                self.anchor.y = b.y;
                for _ in 0..steps {
                    self.y.velocity -= (v.gravity * f * sk.y + strength * self.y.offset) * m;
                    self.y.offset += self.y.velocity * h;
                    self.y.velocity *= decay;
                }
            }
        }
        world.tx += self.x.offset * mix * ax;
        world.ty += self.y.offset * mix * ay;

        let turns = rotate > 0.0 || shear > 0.0;
        if !reset && (turns || stretch > 0.0) {
            let theta = world.c.atan2(world.a);
            let dx = within(self.position.x - world.tx, qx);
            let dy = within(self.position.y - world.ty, qy);
            let k = (rotate + shear) * mix;
            let mut phi = theta;
            if turns {
                let r = (dy + self.tip.y).atan2(dx + self.tip.x) - theta - self.rotate.offset * k;
                let r = r - (r / std::f32::consts::TAU).round() * std::f32::consts::TAU;
                self.rotate.offset += r * v.inertia;
                phi = self.rotate.offset * k + theta;
            }
            let length = step.bone_length * world.a.hypot(world.c);
            if stretch > 0.0 && length > 0.0 {
                self.scale.offset += (dx * phi.cos() + dy * phi.sin()) * v.inertia / length;
            }
            let height = step.bone_length / f;
            for _ in 0..steps {
                if stretch > 0.0 {
                    self.scale.velocity +=
                        (v.wind * phi.cos() - v.gravity * phi.sin() - strength * self.scale.offset) * m;
                    self.scale.offset += self.scale.velocity * h;
                    self.scale.velocity *= decay;
                }
                if turns {
                    let pull = (v.wind * phi.sin() + v.gravity * phi.cos()) * height;
                    self.rotate.velocity -= (pull + strength * self.rotate.offset) * m;
                    self.rotate.offset += self.rotate.velocity * h;
                    self.rotate.velocity *= decay;
                    phi = self.rotate.offset * k + theta;
                }
            }
        }
        self.position = world.translation();

        let turn = |x: f32, y: f32, angle: f32| {
            let (sin, cos) = angle.sin_cos();
            (x * cos - y * sin, x * sin + y * cos)
        };
        let angle = self.rotate.offset * mix;
        if angle != 0.0 {
            (world.a, world.c) = turn(world.a, world.c, angle * (rotate + shear));
            (world.b, world.d) = turn(world.b, world.d, angle * rotate);
        }
        let grow = 1.0 + self.scale.offset * mix * stretch;
        world.a *= grow;
        world.c *= grow;

        self.tip = Vec2::new(world.a, world.c) * step.bone_length;
        world
    }
}

#[cfg(test)]
impl PhysicsState {
    /// A state that a reset changes.
    pub(crate) fn dirty() -> Self {
        PhysicsState { anchored: true, ..Self::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spine::apply::{apply_animation, MixBlend};
    use crate::spine::pose::{mix_mass_inverse, SkeletonPose};
    use crate::spine::GenericSpineModel;
    use a2d_core::ir::ids::{BoneId, PhysicsConstraintId};
    use a2d_core::ir::spine::{
        Animation, Bone, ConstraintKind, IkConstraint, ScalarKey, Skin, SpineIr, Timeline, TransformConstraint,
    };
    use a2d_core::{AnimatedModel, Interpolation, PlayOptions};
    use std::sync::Arc;
    use std::time::Duration;

    const FRAME: f32 = 1.0 / 60.0;

    /// The values of the pinned cases, with every amount 0.
    fn constraint() -> PhysicsConstraint {
        PhysicsConstraint {
            name: "sway".into(),
            order: 0,
            skin_required: false,
            bone: BoneId(0),
            x: 0.0,
            y: 0.0,
            rotate: 0.0,
            scale_x: 0.0,
            shear_x: 0.0,
            limit: 5000.0,
            fps: 60,
            inertia: 1.0,
            strength: 100.0,
            damping: 1.0,
            mass_inverse: 1.0,
            wind: 0.0,
            gravity: 0.0,
            mix: 1.0,
            inertia_global: false,
            strength_global: false,
            damping_global: false,
            mass_global: false,
            wind_global: false,
            gravity_global: false,
            mix_global: false,
        }
    }

    /// A bone of length 100 along +x with the constraint, and a child at its tip.
    fn ir(c: PhysicsConstraint, animations: Vec<Animation>) -> SpineIr {
        let mut root = Bone::new("root", None);
        root.length = 100.0;
        let mut child = Bone::new("child", Some(BoneId(0)));
        child.setup.position = Vec2::new(100.0, 0.0);
        let mut ir =
            SpineIr { bones: vec![root, child], physics_constraints: vec![c], animations, ..Default::default() };
        ir.rebuild_derived();
        ir
    }

    fn model(ir: SpineIr) -> GenericSpineModel {
        GenericSpineModel::load(Arc::new(ir), "rig")
    }

    /// A model that has had the `update(0)` which anchors it.
    fn anchored(change: impl FnOnce(&mut PhysicsConstraint)) -> GenericSpineModel {
        let mut c = constraint();
        change(&mut c);
        let mut m = model(ir(c, Vec::new()));
        step(&mut m, 0.0);
        m
    }

    fn step(m: &mut GenericSpineModel, dt: f32) {
        m.update(Duration::from_secs_f32(dt)).unwrap();
    }

    fn root(m: &GenericSpineModel) -> Affine2 {
        m.pose().bones[0].world
    }

    fn near(got: f32, expected: f32) {
        assert!((got - expected).abs() < 1e-4, "{got} != {expected}");
    }

    #[test]
    fn a_skin_physics_constraint_acts_only_with_a_skin_that_lists_it() {
        let mut c = constraint();
        (c.x, c.skin_required) = (1.0, true);
        let mut ir = ir(c, Vec::new());
        let mut on = Skin::new("on");
        on.constraints = vec![(ConstraintKind::Physics, 0)];
        ir.skins = vec![Skin::new("default"), on];
        for (skin, x) in [("default", 6.0), ("on", 0.166667)] {
            let mut m = model(ir.clone());
            m.set_expression(skin).unwrap();
            step(&mut m, 0.0);
            m.set_position(Vec2::new(6.0, 0.0));
            step(&mut m, FRAME);
            near(root(&m).tx, x);
        }
        // Not skin required, but on a bone the skin leaves out.
        ir.physics_constraints[0].skin_required = false;
        ir.bones[0].skin_required = true;
        let mut m = model(ir);
        step(&mut m, 0.0);
        m.set_position(Vec2::new(6.0, 0.0));
        step(&mut m, FRAME);
        near(root(&m).tx, 6.0);
    }

    #[test]
    fn a_swing_has_died_down_when_its_skin_comes_back() {
        let mut c = constraint();
        (c.x, c.skin_required, c.damping) = (1.0, true, 0.8);
        let mut ir = ir(c, Vec::new());
        let mut on = Skin::new("on");
        on.constraints = vec![(ConstraintKind::Physics, 0)];
        ir.skins = vec![Skin::new("default"), on];
        let mut m = model(ir);
        m.set_expression("on").unwrap();
        step(&mut m, 0.0);
        m.set_position(Vec2::new(6.0, 0.0));
        step(&mut m, FRAME);
        assert!(root(&m).tx < 1.0, "it lags: {}", root(&m).tx);
        m.set_expression("default").unwrap();
        for _ in 0..60 {
            step(&mut m, FRAME);
        }
        m.set_expression("on").unwrap();
        step(&mut m, FRAME);
        // One second of steps leaves about 0.001 of a swing of 6.
        assert!((root(&m).tx - 6.0).abs() < 0.01, "{}", root(&m).tx);
    }

    #[test]
    fn an_inactive_physics_constraint_leaves_the_bones_below_it_alone() {
        let mut c = constraint();
        (c.x, c.skin_required, c.order) = (1.0, true, 1);
        let mut ir = ir(c, Vec::new());
        let mut target = Bone::new("target", None);
        target.setup.position = Vec2::new(50.0, 20.0);
        ir.bones.push(target);
        ir.transform_constraints.push(TransformConstraint {
            name: "hold".into(),
            order: 0,
            skin_required: false,
            bones: vec![BoneId(1)],
            target: BoneId(2),
            offset_rotation: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            offset_scale_x: 0.0,
            offset_scale_y: 0.0,
            offset_shear_y: 0.0,
            mix_rotate: 0.0,
            mix_x: 1.0,
            mix_y: 1.0,
            mix_scale_x: 0.0,
            mix_scale_y: 0.0,
            mix_shear_y: 0.0,
            relative: false,
            local: false,
            shortest_turn: true,
        });
        ir.rebuild_derived();
        let child = model(ir).pose().bones[1].world;
        near(child.tx, 50.0);
        near(child.ty, 20.0);
    }

    #[test]
    fn a_moved_bone_lags_and_springs_back() {
        let mut m = anchored(|c| c.x = 1.0);
        m.set_position(Vec2::new(6.0, 0.0));
        step(&mut m, FRAME);
        near(m.physics[0].x.offset, -5.833333);
        near(root(&m).tx, 0.166667);
        // The child goes with it.
        near(m.pose().bones[1].world.tx, 100.166667);
        step(&mut m, FRAME);
        near(m.physics[0].x.offset, -5.504_63);
        near(root(&m).tx, 0.495370);
    }

    #[test]
    fn damping_takes_speed_from_every_step() {
        let mut m = anchored(|c| (c.x, c.damping) = (1.0, 0.5));
        m.set_position(Vec2::new(6.0, 0.0));
        step(&mut m, FRAME);
        step(&mut m, FRAME);
        near(m.physics[0].x.offset, -5.587963);
        near(root(&m).tx, 0.412037);
    }

    #[test]
    fn only_so_much_movement_is_followed() {
        let mut m = anchored(|c| (c.x, c.limit) = (1.0, 60.0));
        m.set_position(Vec2::new(6.0, 0.0));
        step(&mut m, FRAME);
        near(m.physics[0].x.offset, -0.972222);
        near(root(&m).tx, 5.027778);
    }

    #[test]
    fn time_short_of_a_step_waits() {
        let mut m = anchored(|c| c.x = 1.0);
        m.set_position(Vec2::new(6.0, 0.0));
        step(&mut m, FRAME / 2.0);
        near(root(&m).tx, 0.0);
        step(&mut m, FRAME / 2.0);
        near(root(&m).tx, 0.166667);
    }

    #[test]
    fn gravity_and_wind_push_the_bone() {
        let mut m = anchored(|c| (c.y, c.gravity) = (1.0, 10.0));
        step(&mut m, FRAME);
        near(root(&m).ty, -0.277778);
        let mut m = anchored(|c| (c.x, c.wind) = (1.0, 10.0));
        step(&mut m, FRAME);
        near(root(&m).tx, 0.277778);
        // Mirrored, the wind blows the other way in the world.
        m.set_scale(Vec2::new(-1.0, 1.0));
        step(&mut m, 0.0);
        step(&mut m, FRAME);
        near(root(&m).tx, -0.277778);
        let mut m = anchored(|c| (c.y, c.gravity, c.damping) = (1.0, 10.0, 0.5));
        (0..600).for_each(|_| step(&mut m, FRAME));
        near(root(&m).ty, -10.0);
    }

    #[test]
    fn a_bone_turns_behind_its_movement_and_under_gravity() {
        let mut m = anchored(|c| c.rotate = 1.0);
        m.set_position(Vec2::new(0.0, 10.0));
        step(&mut m, FRAME);
        near(root(&m).c.atan2(root(&m).a), -0.096_900_1);
        let mut m = anchored(|c| (c.rotate, c.gravity) = (1.0, 10.0));
        step(&mut m, FRAME);
        near(root(&m).c.atan2(root(&m).a), -0.002_777_78);
    }

    #[test]
    fn a_bone_stretches_behind_its_movement() {
        let mut m = anchored(|c| c.scale_x = 1.0);
        m.set_position(Vec2::new(-10.0, 0.0));
        step(&mut m, FRAME);
        near(root(&m).a - 1.0, 0.097_222_2);
    }

    fn busy(c: &mut PhysicsConstraint) {
        (c.x, c.y, c.rotate, c.scale_x, c.shear_x) = (1.0, 1.0, 1.0, 1.0, 0.5);
        (c.gravity, c.wind) = (10.0, 3.0);
    }

    /// The same second in steps of one and of two frames, after one movement.
    fn two_step_sizes(change: fn(&mut PhysicsConstraint)) -> [GenericSpineModel; 2] {
        let mut fine = anchored(change);
        let mut coarse = anchored(change);
        for m in [&mut fine, &mut coarse] {
            m.set_position(Vec2::new(6.0, 4.0));
        }
        (0..60).for_each(|_| step(&mut fine, FRAME));
        (0..30).for_each(|_| step(&mut coarse, 2.0 * FRAME));
        assert_ne!(root(&fine), Affine2::IDENTITY);
        [fine, coarse]
    }

    #[test]
    fn the_same_time_in_other_step_sizes_is_the_same_state() {
        let [fine, coarse] = two_step_sizes(|c| (c.x, c.y, c.gravity, c.wind) = (1.0, 1.0, 10.0, 3.0));
        assert_eq!(fine.physics, coarse.physics);
        // Rotation and scale read their own angle back once per update, so they
        // agree up to rounding. They do see x and y move between updates, which
        // is why those two are left out here.
        let [fine, coarse] = two_step_sizes(|c| (c.rotate, c.scale_x, c.gravity, c.wind) = (1.0, 1.0, 10.0, 3.0));
        let (a, b) = (root(&fine), root(&coarse));
        for (a, b) in [(a.a, b.a), (a.b, b.b), (a.c, b.c), (a.d, b.d)] {
            near(a, b);
        }
    }

    #[test]
    fn a_pause_changes_nothing() {
        let mut m = anchored(busy);
        m.set_position(Vec2::new(6.0, 4.0));
        step(&mut m, FRAME);
        let (state, world) = (m.physics[0], root(&m));
        step(&mut m, 0.0);
        m.set_paused(true);
        step(&mut m, 0.5);
        let now = m.physics[0];
        assert_eq!((now.x, now.y, now.scale, now.remaining), (state.x, state.y, state.scale, state.remaining));
        assert_eq!(now.rotate.velocity, state.rotate.velocity);
        near(now.rotate.offset, state.rotate.offset);
        for (a, b) in [(root(&m).a, world.a), (root(&m).c, world.c), (root(&m).ty, world.ty)] {
            near(a, b);
        }
    }

    #[test]
    fn a_jump_during_a_step_of_zero_is_not_movement() {
        let mut m = anchored(|c| (c.x, c.y, c.rotate, c.scale_x) = (1.0, 1.0, 1.0, 1.0));
        m.set_position(Vec2::new(6.0, 10.0));
        step(&mut m, 0.0);
        step(&mut m, FRAME);
        let w = root(&m);
        near(w.tx, 6.0);
        near(w.ty, 10.0);
        near(w.a, 1.0);
        near(w.c, 0.0);
    }

    #[test]
    fn a_turn_during_a_step_of_zero_is_followed() {
        let key = ScalarKey { time: 0.0, value: 30.0, interp: Interpolation::Linear };
        let turned = Animation {
            duration: 1.0,
            timelines: vec![Timeline::BoneRotate { bone: BoneId(0), keys: vec![key] }],
            ..Animation::new("turned")
        };
        let mut c = constraint();
        c.rotate = 1.0;
        let mut m = model(ir(c, vec![turned]));
        step(&mut m, 0.0);
        m.play_animation("turned", PlayOptions::looping()).unwrap();
        step(&mut m, 0.0);
        near(root(&m).c, 0.0);
        // One step of 1/60 then pulls it by a 36th of the way: 30 / 36 degrees.
        step(&mut m, FRAME);
        near(root(&m).c, (30f32 / 36.0).to_radians().sin());
    }

    #[test]
    fn time_spent_at_mix_zero_counts_in_a_step_of_zero() {
        let off = |mix: f32| Animation {
            duration: 1.0,
            timelines: vec![Timeline::Physics {
                constraint: Some(PhysicsConstraintId(0)),
                property: PhysicsProperty::Mix,
                keys: vec![ScalarKey { time: 0.0, value: mix, interp: Interpolation::Stepped }],
            }],
            ..Animation::new(if mix == 0.0 { "off" } else { "on" })
        };
        let mut c = constraint();
        c.x = 1.0;
        let mut m = model(ir(c, vec![off(0.0), off(1.0)]));
        step(&mut m, 0.0);
        m.play_animation("off", PlayOptions::looping()).unwrap();
        m.set_position(Vec2::new(6.0, 0.0));
        step(&mut m, FRAME);
        m.play_animation("on", PlayOptions::looping()).unwrap();
        step(&mut m, 0.0);
        // The first pinned case: one step that follows a move of 6.
        near(root(&m).tx, 0.166_667);
    }

    #[test]
    fn a_thousand_steps_of_zero_move_nothing() {
        let mut m = anchored(|c| {
            busy(c);
            c.inertia = 0.5;
        });
        m.set_position(Vec2::new(6.0, 4.0));
        (0..20).for_each(|_| step(&mut m, FRAME));
        let before = root(&m);
        (0..1000).for_each(|_| step(&mut m, 0.0));
        let w = root(&m);
        for (a, b) in
            [(w.a, before.a), (w.b, before.b), (w.c, before.c), (w.d, before.d), (w.tx, before.tx), (w.ty, before.ty)]
        {
            assert!((a - b).abs() < 1e-3, "{w:?} != {before:?}");
        }
    }

    #[test]
    fn a_mix_of_zero_leaves_the_bone_alone_and_keeps_the_time() {
        let mut m = anchored(|c| (c.y, c.gravity, c.mix) = (1.0, 10.0, 0.0));
        let rest = root(&m);
        step(&mut m, FRAME);
        assert_eq!(root(&m), rest);
        assert_eq!(m.physics[0].pending, FRAME);
    }

    /// One frame after the anchoring `update(0)`, with the bone moved to `to`.
    fn one_frame(change: fn(&mut PhysicsConstraint), to: (f32, f32)) -> Affine2 {
        let mut m = anchored(change);
        m.set_position(Vec2::new(to.0, to.1));
        step(&mut m, FRAME);
        root(&m)
    }

    // The numbers of the next tests were worked out apart from this code, in
    // double precision.

    #[test]
    fn rotate_shear_and_mix_turn_each_column_by_their_share() {
        let w = one_frame(|c| (c.rotate, c.shear_x, c.mix) = (0.5, 0.25, 0.5), (0.0, 10.0));
        near(w.a, 0.999_340);
        near(w.b, 0.024_223);
        near(w.c, -0.036_330);
        near(w.d, 0.999_707);
    }

    #[test]
    fn rotation_is_measured_after_x_and_y() {
        let w = one_frame(|c| (c.x, c.y, c.rotate) = (0.5, 0.5, 1.0), (6.0, 10.0));
        near(w.tx, 3.083_333);
        near(w.ty, 5.138_889);
        near(w.c, -0.051_480);
    }

    #[test]
    fn inertia_mass_and_strength_weigh_the_pull() {
        let w = one_frame(|c| (c.x, c.inertia, c.mass_inverse, c.strength) = (1.0, 0.5, 0.5, 50.0), (6.0, 0.0));
        near(w.tx, 3.020_833);
    }

    #[test]
    fn a_turn_reads_its_own_angle_back_through_the_mix() {
        // r = atan(-10 / 100). The first frame takes half of it (inertia) and
        // the spring 1/36 of that; the second adds nothing of its own.
        let mut m = anchored(|c| (c.rotate, c.inertia, c.mix) = (1.0, 0.5, 0.5));
        m.set_position(Vec2::new(0.0, 10.0));
        step(&mut m, FRAME);
        near(angle(root(&m)), -0.024_225);
        step(&mut m, FRAME);
        near(angle(root(&m)), -0.022_860);
    }

    #[test]
    fn the_limit_grows_with_the_skeleton_scale() {
        let mut c = constraint();
        (c.x, c.limit) = (1.0, 60.0);
        let mut m = model(ir(c, Vec::new()));
        m.set_scale(Vec2::new(-2.0, 1.0));
        step(&mut m, 0.0);
        m.set_position(Vec2::new(6.0, 0.0));
        step(&mut m, FRAME);
        near(root(&m).tx, 4.055_556);
    }

    #[test]
    fn the_reference_scale_sizes_gravity() {
        let mut c = constraint();
        (c.rotate, c.y, c.gravity) = (1.0, 1.0, 10.0);
        let mut rig = ir(c, Vec::new());
        rig.reference_scale = 50.0;
        let mut m = model(rig);
        step(&mut m, 0.0);
        step(&mut m, FRAME);
        near(root(&m).ty, -0.138_889);
        near(root(&m).c, -0.004_205);
    }

    #[test]
    fn damping_counts_by_the_length_of_a_step() {
        let mut m = anchored(|c| (c.x, c.damping, c.fps) = (1.0, 0.5, 30));
        m.set_position(Vec2::new(6.0, 0.0));
        (0..6).for_each(|_| step(&mut m, FRAME));
        near(root(&m).tx, 2.123_971);
    }

    #[test]
    fn a_turn_is_followed_the_short_way() {
        let key = |time, value| ScalarKey { time, value, interp: Interpolation::Stepped };
        let turn = Animation {
            duration: 1.0,
            timelines: vec![Timeline::BoneRotate { bone: BoneId(0), keys: vec![key(0.0, 170.0), key(0.01, -170.0)] }],
            ..Animation::new("turn")
        };
        let mut c = constraint();
        c.rotate = 1.0;
        let mut m = model(ir(c, vec![turn]));
        m.play_animation("turn", PlayOptions::looping()).unwrap();
        step(&mut m, 0.0);
        step(&mut m, FRAME);
        near(root(&m).a, -0.986_445);
        near(root(&m).c, 0.164_091);
    }

    #[test]
    fn wind_turns_and_stretches_by_the_bone_direction() {
        // A bone pointing up, wind 10: the pull is wind * sin(90) * 100 / 100,
        // so the velocity is -10/60 and the offset -10/3600 rad. The x column is
        // then (cos(90 - that), ..) = (sin(10/3600), ..).
        let mut c = constraint();
        (c.rotate, c.wind) = (1.0, 10.0);
        let mut up = ir(c, Vec::new());
        up.bones[0].setup.rotation = 90.0;
        let mut m = model(up);
        step(&mut m, 0.0);
        step(&mut m, FRAME);
        near(root(&m).a, 0.002_777_8);
        // Along +x, wind 10 pushes the stretch by 10 * cos(0) / 60, and a step
        // of that velocity is 10/3600.
        let w = one_frame(|c| (c.scale_x, c.wind) = (1.0, 10.0), (0.0, 0.0));
        near(w.a, 1.002_777_8);
    }

    #[test]
    fn the_time_spent_at_mix_zero_is_caught_up() {
        let key = |time, value| ScalarKey { time, value, interp: Interpolation::Stepped };
        let off = Animation {
            duration: 1.0,
            timelines: vec![Timeline::Physics {
                constraint: Some(PhysicsConstraintId(0)),
                property: PhysicsProperty::Mix,
                keys: vec![key(0.0, 1.0), key(0.01, 0.0), key(0.5, 1.0)],
            }],
            ..Animation::new("off")
        };
        let mut c = constraint();
        (c.x, c.y, c.gravity, c.limit) = (1.0, 1.0, 10.0, 12.0);
        let mut m = model(ir(c.clone(), vec![off]));
        m.play_animation("off", PlayOptions::looping()).unwrap();
        let mut at_once = model(ir(c, Vec::new()));
        step(&mut m, 0.0);
        step(&mut at_once, 0.0);
        m.set_position(Vec2::new(6.0, 0.0));
        at_once.set_position(Vec2::new(6.0, 0.0));
        (0..3).for_each(|_| step(&mut m, 0.125));
        assert_eq!(root(&m).tx, 6.0);
        step(&mut m, 0.125);
        // Half a second at once: 30 steps, and a limit wide enough for all of
        // the 6 that a single eighth would not be (12 * 0.125).
        step(&mut at_once, 0.5);
        assert_eq!(root(&m), root(&at_once));
        assert!(root(&m).ty < -0.01);
    }

    /// Root and a child at its tip, both of length 100, each with gravity on its
    /// rotation; the child's constraint runs first when `child_first`.
    fn chain(child_first: bool) -> SpineIr {
        let mut c = constraint();
        (c.rotate, c.gravity) = (1.0, 10.0);
        let mut rig = ir(c.clone(), Vec::new());
        rig.keeps_constrained = true;
        rig.bones[1].length = 100.0;
        c.bone = BoneId(1);
        c.order = 1;
        if child_first {
            rig.physics_constraints[0].order = 1;
            c.order = 0;
        }
        rig.physics_constraints.push(c);
        rig.rebuild_derived();
        rig
    }

    fn angle(w: Affine2) -> f32 {
        w.c.atan2(w.a)
    }

    fn one_frame_of(rig: SpineIr) -> GenericSpineModel {
        let mut m = model(rig);
        step(&mut m, 0.0);
        step(&mut m, FRAME);
        m
    }

    #[test]
    fn a_chain_adds_up_when_the_child_goes_first() {
        let m = one_frame_of(chain(true));
        near(angle(m.pose().bones[1].world), -0.005_555_56);
    }

    #[test]
    fn a_child_that_goes_second_lags_behind_its_parent() {
        // The parent turns by -1/360. The child then sees its base move by that
        // (r = 2 * atan of the same, less rounding) and falls under gravity.
        let m = one_frame_of(chain(false));
        near(angle(m.pose().bones[0].world), -0.002_777_78);
        near(angle(m.pose().bones[1].world), -0.000_154_33);
    }

    /// A target at 0 degrees and half of the way there.
    fn pulled_back(local_transform: bool) -> SpineIr {
        let mut c = constraint();
        (c.rotate, c.gravity) = (1.0, 10.0);
        let mut rig = ir(c, Vec::new());
        rig.bones[1].parent = None;
        rig.bones[1].setup.position = Vec2::new(50.0, 0.0);
        if local_transform {
            rig.transform_constraints.push(TransformConstraint {
                local: true,
                mix_rotate: 0.5,
                ..turning(BoneId(0), BoneId(1))
            });
        } else {
            rig.ik_constraints.push(IkConstraint {
                name: "aim".into(),
                order: 1,
                skin_required: false,
                bones: vec![BoneId(0)],
                target: BoneId(1),
                mix: 0.5,
                softness: 0.0,
                bend_positive: true,
                compress: false,
                stretch: false,
                uniform: false,
                stretch_zeroes_child_y: false,
            });
        }
        rig.rebuild_derived();
        rig
    }

    /// A transform constraint of order 1 that copies only rotation.
    fn turning(bone: BoneId, target: BoneId) -> TransformConstraint {
        TransformConstraint {
            name: "turn".into(),
            order: 1,
            skin_required: false,
            bones: vec![bone],
            target,
            offset_rotation: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            offset_scale_x: 0.0,
            offset_scale_y: 0.0,
            offset_shear_y: 0.0,
            mix_rotate: 1.0,
            mix_x: 0.0,
            mix_y: 0.0,
            mix_scale_x: 0.0,
            mix_scale_y: 0.0,
            mix_shear_y: 0.0,
            relative: false,
            local: false,
            shortest_turn: true,
        }
    }

    #[test]
    fn a_later_constraint_starts_from_where_physics_put_the_bone() {
        for local_transform in [true, false] {
            let m = one_frame_of(pulled_back(local_transform));
            near(angle(m.pose().bones[0].world), -0.002_777_78 / 2.0);
        }
    }

    #[test]
    fn a_physics_bone_rides_along_when_a_later_constraint_moves_its_parent() {
        let mut c = constraint();
        (c.rotate, c.gravity, c.bone) = (1.0, 10.0, BoneId(1));
        let mut rig = ir(c, Vec::new());
        rig.keeps_constrained = true;
        rig.bones[1].length = 100.0;
        let mut target = Bone::new("target", None);
        target.setup.rotation = 30.0;
        rig.bones.push(target);
        rig.transform_constraints.push(turning(BoneId(0), BoneId(2)));
        rig.rebuild_derived();
        let m = one_frame_of(rig);
        near(angle(m.pose().bones[1].world), 30.0f32.to_radians() - 0.002_777_78);
    }

    #[test]
    fn a_mass_is_blended_as_a_mass() {
        let mass = |name: &str, value| Animation {
            duration: 1.0,
            timelines: vec![Timeline::Physics {
                constraint: Some(PhysicsConstraintId(0)),
                property: PhysicsProperty::Mass,
                keys: vec![ScalarKey { time: 0.0, value, interp: Interpolation::Linear }],
            }],
            ..Animation::new(name)
        };
        // Across a crossfade.
        let mut m = model(ir(constraint(), vec![mass("a", 1.0), mass("b", 0.25)]));
        m.play_animation("a", PlayOptions::looping()).unwrap();
        step(&mut m, 0.25);
        m.play_animation("b", PlayOptions::looping().with_mix(Duration::from_millis(500))).unwrap();
        step(&mut m, 0.25);
        near(m.pose().physics[0].mass_inverse, 1.6);
        // A key applied half way over the setup mass of 1, and an endless mass.
        let rig = Arc::new(ir(constraint(), vec![mass("a", 0.25)]));
        for (setup, expected) in [(1.0, 1.6), (0.0, 0.0)] {
            for blend in [MixBlend::Setup, MixBlend::Replace] {
                let mut rig = (*rig).clone();
                rig.physics_constraints[0].mass_inverse = setup;
                let mut pose = SkeletonPose::new(Arc::new(rig.clone()));
                apply_animation(&mut pose, &rig.animations[0], -1.0, 0.0, 0.5, blend, &mut Vec::new());
                near(pose.physics[0].mass_inverse, expected);
            }
        }
        assert_eq!(mix_mass_inverse(0.0, 4.0, 0.5), 0.0);
        assert_eq!(mix_mass_inverse(4.0, 0.0, 0.5), 0.0);
        assert_eq!(mix_mass_inverse(0.0, 0.0, 0.5), 0.0);
    }

    #[test]
    fn a_rig_with_physics_is_never_still() {
        assert!(!model(ir(constraint(), Vec::new())).is_still());
    }

    #[test]
    fn a_scrub_shows_rest_and_playback_starts_over_without_a_jolt() {
        let animations = vec![Animation { duration: 1.0, ..Animation::new("idle") }];
        let mut c = constraint();
        busy(&mut c);
        let mut m = model(ir(c.clone(), animations.clone()));
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        m.set_position(Vec2::new(6.0, 4.0));
        (0..20).for_each(|_| step(&mut m, FRAME));
        m.pose_at("idle", 0.5).unwrap();
        let mut rest = Affine2::IDENTITY;
        (rest.tx, rest.ty) = (6.0, 4.0);
        near(root(&m).tx, rest.tx);
        near(root(&m).ty, rest.ty);
        assert_eq!(m.physics[0], PhysicsState::default());

        let mut fresh = model(ir(c, animations));
        fresh.set_position(Vec2::new(6.0, 4.0));
        for _ in 0..5 {
            step(&mut m, FRAME);
            step(&mut fresh, FRAME);
            assert_eq!(root(&m), root(&fresh));
        }
    }

    #[test]
    fn a_change_of_scale_starts_over_and_the_same_scale_does_not() {
        let mut m = anchored(busy);
        m.set_position(Vec2::new(6.0, 4.0));
        step(&mut m, FRAME);
        let state = m.physics.clone();
        m.set_scale(Vec2::ONE);
        assert_eq!(m.physics, state);
        m.set_scale(Vec2::new(-1.0, 1.0));
        step(&mut m, FRAME);
        near(root(&m).tx, 6.0);
        near(root(&m).ty, 4.0);
        assert_eq!(m.physics[0].x, Spring::default());
    }

    /// The updates, counted from 1, after which the constraint was just reset,
    /// so that gravity has not moved the bone.
    fn resets(key: f32, dt: f32, updates: usize) -> Vec<usize> {
        let idle = Animation {
            duration: 0.5,
            timelines: vec![Timeline::PhysicsReset { constraint: None, times: vec![key] }],
            ..Animation::new("idle")
        };
        let mut c = constraint();
        (c.y, c.gravity) = (1.0, 10.0);
        let mut m = model(ir(c, vec![idle]));
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        let mut out = Vec::new();
        for i in 1..=updates {
            step(&mut m, dt);
            if root(&m).ty == 0.0 {
                out.push(i);
            }
            // Neither a pause nor an empty step fires the key again.
            let state = m.physics.clone();
            step(&mut m, 0.0);
            m.set_paused(true);
            step(&mut m, dt);
            m.set_paused(false);
            assert_eq!(m.physics, state, "update {i}");
        }
        out
    }

    #[test]
    fn a_reset_key_fires_once_in_every_pass() {
        // The first update anchors whatever the keys say.
        assert_eq!(resets(0.25, 0.125, 11), [1, 2, 6, 10]);
        assert_eq!(resets(0.0, 0.125, 12), [1, 4, 8, 12]);
        assert_eq!(resets(0.5, 0.125, 12), [1, 4, 8, 12]);
        // A step over several passes still resets.
        assert_eq!(resets(0.25, 1.75, 3), [1, 2, 3]);
    }

    #[test]
    fn a_reset_key_at_zero_fires_as_the_animation_starts() {
        let idle = Animation {
            duration: 1.0,
            timelines: vec![Timeline::PhysicsReset { constraint: Some(PhysicsConstraintId(0)), times: vec![0.0] }],
            ..Animation::new("idle")
        };
        let mut c = constraint();
        (c.y, c.gravity) = (1.0, 10.0);
        let mut m = model(ir(c, vec![idle, Animation { duration: 1.0, ..Animation::new("other") }]));
        m.play_animation("other", PlayOptions::looping()).unwrap();
        (0..5).for_each(|_| step(&mut m, FRAME));
        assert!(root(&m).ty < 0.0);
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        step(&mut m, FRAME);
        assert_eq!(root(&m).ty, 0.0);
    }

    #[test]
    fn a_reset_key_in_the_last_step_of_an_entry_still_fires() {
        for queued in [false, true] {
            let hit = Animation {
                duration: 0.5,
                timelines: vec![Timeline::PhysicsReset { constraint: None, times: vec![0.5] }],
                ..Animation::new("hit")
            };
            let mut c = constraint();
            (c.y, c.gravity) = (1.0, 10.0);
            let mut m = model(ir(c, vec![hit, Animation { duration: 1.0, ..Animation::new("idle") }]));
            // A loop that is taken over at its wrap, or a one-shot that ends.
            let opts = if queued { PlayOptions::looping() } else { PlayOptions::once() };
            m.play_animation("hit", opts).unwrap();
            if queued {
                // Into the second pass, so that the takeover moves the clock back.
                (0..4).for_each(|_| step(&mut m, 0.125));
                m.play_animation("idle", PlayOptions::looping().queued()).unwrap();
            }
            (0..3).for_each(|_| step(&mut m, 0.125));
            assert!(root(&m).ty < 0.0);
            step(&mut m, 0.125);
            assert_eq!(root(&m).ty, 0.0, "queued: {queued}");
        }
    }

    #[test]
    fn at_most_one_second_is_simulated_in_an_update() {
        let mut stalled = anchored(busy);
        let mut second = anchored(busy);
        step(&mut stalled, 1e6);
        step(&mut second, 1.0);
        assert_eq!(stalled.physics, second.physics);
    }

    #[test]
    fn a_child_keeps_up_with_a_turned_bone() {
        let mut m = anchored(|c| (c.rotate, c.gravity) = (1.0, 10.0));
        step(&mut m, FRAME);
        let tip = root(&m).transform_point(Vec2::new(100.0, 0.0));
        assert_eq!(m.pose().bones[1].world.translation(), tip);
        assert!(tip.y < 0.0);
    }

    #[test]
    fn a_key_for_all_constraints_reaches_those_that_are_global() {
        let key = |time, value| ScalarKey { time, value, interp: Interpolation::Linear };
        let idle = |constraint| Animation {
            duration: 1.0,
            timelines: vec![
                Timeline::Physics { constraint, property: PhysicsProperty::Wind, keys: vec![key(0.0, 7.0)] },
                Timeline::Physics { constraint, property: PhysicsProperty::Mass, keys: vec![key(0.0, 4.0)] },
            ],
            ..Animation::new("idle")
        };
        for (target, expected) in
            [(None, [(0.0, 1.0), (7.0, 0.25)]), (Some(PhysicsConstraintId(0)), [(7.0, 0.25), (0.0, 1.0)])]
        {
            let mut ir = ir(constraint(), vec![idle(target)]);
            let global = PhysicsConstraint { wind_global: true, mass_global: true, ..constraint() };
            ir.physics_constraints.push(global);
            ir.rebuild_derived();
            let mut m = model(ir);
            m.play_animation("idle", PlayOptions::looping()).unwrap();
            step(&mut m, FRAME);
            let got: Vec<_> = m.pose().physics.iter().map(|p| (p.wind, p.mass_inverse)).collect();
            assert_eq!(got, expected, "{target:?}");
        }
    }

    #[test]
    fn a_crossfade_mixes_the_values() {
        let wind = |name: &str, value| Animation {
            duration: 1.0,
            timelines: vec![Timeline::Physics {
                constraint: Some(PhysicsConstraintId(0)),
                property: PhysicsProperty::Wind,
                keys: vec![ScalarKey { time: 0.0, value, interp: Interpolation::Linear }],
            }],
            ..Animation::new(name)
        };
        let mut m = model(ir(constraint(), vec![wind("a", 2.0), wind("b", 6.0)]));
        m.play_animation("a", PlayOptions::looping()).unwrap();
        step(&mut m, 0.25);
        m.play_animation("b", PlayOptions::looping().with_mix(Duration::from_millis(500))).unwrap();
        step(&mut m, 0.25);
        assert_eq!(m.pose().physics[0].wind, 4.0);
    }

    #[test]
    fn damaged_values_end_in_finite_bones() {
        type Set = fn(&mut PhysicsConstraint, f32);
        let fields: [(&str, Set); 9] = [
            ("inertia", |c, v| c.inertia = v),
            ("strength", |c, v| c.strength = v),
            ("damping", |c, v| c.damping = v),
            ("mass", |c, v| c.mass_inverse = v),
            ("wind", |c, v| c.wind = v),
            ("gravity", |c, v| c.gravity = v),
            ("mix", |c, v| c.mix = v),
            ("limit", |c, v| c.limit = v),
            ("amounts", |c, v| (c.x, c.y, c.rotate, c.scale_x, c.shear_x) = (v, v, v, v, v)),
        ];
        let bad = [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, 1e7];
        let run = |label: &str, ir: SpineIr| {
            let mut m = model(ir);
            for i in 0..200u16 {
                m.set_position(Vec2::new(f32::from(i % 7), f32::from(i % 5)));
                step(&mut m, if i % 50 == 49 { 1e6 } else { FRAME });
                for bone in &m.pose().bones {
                    let w = bone.world;
                    // Also bounded: a runaway state is reset long before `f32` ends.
                    assert!([w.a, w.b, w.c, w.d, w.tx, w.ty].iter().all(|v| v.abs() < 1e12), "{label}: {w:?}");
                }
            }
        };
        for value in bad {
            for (name, set) in fields {
                let mut c = constraint();
                busy(&mut c);
                set(&mut c, value);
                run(&format!("{name} = {value}"), ir(c, Vec::new()));
            }
            let mut c = constraint();
            busy(&mut c);
            let mut damaged = ir(c, Vec::new());
            damaged.reference_scale = value;
            run(&format!("reference scale = {value}"), damaged);
        }
        let mut c = constraint();
        busy(&mut c);
        c.fps = 0;
        run("fps = 0", ir(c, Vec::new()));
        // Without a length the stretch has only wind to feed it, which a huge
        // amount turns into a huge matrix out of a small state.
        let mut c = constraint();
        (c.scale_x, c.wind) = (f32::MAX, 3.0);
        let mut short = ir(c, Vec::new());
        short.bones[0].length = 0.0;
        run("no length", short);
    }
}
