//! Skeleton pose state and world transform evaluation.
//!
//! The transform maths follows the reference Spine runtime closely and
//! deliberately: matching it term-for-term is the only practical way to hit the
//! "nearly identical geometry at the same timestamp" bar in spec §17.4. Where
//! this file departs from the reference, the comment says why.

use std::collections::HashSet;
use std::sync::Arc;

use a2d_core::ir::ids::{AttachmentId, BoneId, SkinId, SlotId};
use a2d_core::ir::spine::{
    AttachmentKind, BoneLocal, ConstraintKind, PathConstraint, PathPositionMode, PathRotateMode, PathSpacingMode,
    PhysicsConstraint, PhysicsProperty, SpineIr, TransformConstraint, TransformInherit, VertexData, DEFAULT_SKIN,
};
use a2d_core::math::lerp;
use a2d_core::{Affine2, Degradation, LoadReport, Rgb, Rgba, Vec2};

use crate::spine::physics::{PhysicsState, Step};

/// Per-bone pose: the applied local transform plus the derived world transform.
#[derive(Debug, Clone, PartialEq)]
pub struct BonePose {
    /// Local transform after animation and after any constraint that writes
    /// back to local space. This is the reference runtime's "applied" transform.
    pub local: BoneLocal,
    /// The mode in force, which timelines can change.
    pub inherit: TransformInherit,
    pub world: Affine2,
}

/// Per-slot pose.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotPose {
    pub color: Rgba,
    pub dark_color: Option<Rgb>,
    /// Resolved attachment, or `None` when the slot shows nothing.
    pub attachment: Option<AttachmentId>,
    /// Deform offsets for the current attachment, indexed the way
    /// [`VertexData::deform_len`] describes. Empty means "no deformation".
    ///
    /// [`VertexData::deform_len`]: a2d_core::ir::spine::VertexData::deform_len
    pub deform: Vec<f32>,
    /// Frame a timeline picked of the attachment's image sequence, which
    /// belongs to that attachment. `None` shows the setup frame.
    pub sequence_index: Option<u32>,
}

impl SlotPose {
    fn set_attachment(&mut self, ir: &SpineIr, attachment: Option<AttachmentId>) {
        if self.attachment != attachment {
            if !same_timelines(ir, self.attachment, attachment) {
                self.deform.clear();
            }
            self.attachment = attachment;
            self.sequence_index = None;
        }
    }
}

/// The attachment whose timelines `id` follows: for most its own, for a linked mesh
/// that says so those of the mesh it is linked to.
pub(crate) fn timelines_of(ir: &SpineIr, id: AttachmentId) -> AttachmentId {
    match ir.attachment(id).map(|a| &a.kind) {
        Some(AttachmentKind::Mesh(m)) => {
            m.linked_to.as_ref().filter(|l| l.inherit_timelines).and_then(|l| l.resolved).unwrap_or(id)
        }
        _ => id,
    }
}

/// Whether a deform of one attachment also fits the other.
fn same_timelines(ir: &SpineIr, a: Option<AttachmentId>, b: Option<AttachmentId>) -> bool {
    a == b || a.map(|id| timelines_of(ir, id)) == b.map(|id| timelines_of(ir, id))
}

/// Runtime mix values for an IK constraint, which timelines can animate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IkPose {
    pub mix: f32,
    pub softness: f32,
    pub bend_positive: bool,
    pub compress: bool,
    pub stretch: bool,
}

/// Runtime mix values for a transform constraint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformPose {
    pub mix_rotate: f32,
    pub mix_x: f32,
    pub mix_y: f32,
    pub mix_scale_x: f32,
    pub mix_scale_y: f32,
    pub mix_shear_y: f32,
}

/// Runtime values for a path constraint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathPose {
    /// Distance along the path of the first bone, in world units or as a
    /// fraction of the path length depending on the position mode.
    pub position: f32,
    /// Gap between consecutive bones, interpreted by the spacing mode.
    pub spacing: f32,
    pub mix_rotate: f32,
    pub mix_x: f32,
    pub mix_y: f32,
}

/// The values of one physics constraint that timelines can animate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysicsPose {
    pub inertia: f32,
    pub strength: f32,
    pub damping: f32,
    pub mass_inverse: f32,
    pub wind: f32,
    pub gravity: f32,
    pub mix: f32,
}

impl PhysicsPose {
    pub(crate) fn setup(c: &PhysicsConstraint) -> Self {
        PhysicsPose {
            inertia: c.inertia,
            strength: c.strength,
            damping: c.damping,
            mass_inverse: c.mass_inverse,
            wind: c.wind,
            gravity: c.gravity,
            mix: c.mix,
        }
    }

    /// The value `property` animates; for mass that is its inverse.
    pub(crate) fn value_mut(&mut self, property: PhysicsProperty) -> &mut f32 {
        match property {
            PhysicsProperty::Inertia => &mut self.inertia,
            PhysicsProperty::Strength => &mut self.strength,
            PhysicsProperty::Damping => &mut self.damping,
            PhysicsProperty::Mass => &mut self.mass_inverse,
            PhysicsProperty::Wind => &mut self.wind,
            PhysicsProperty::Gravity => &mut self.gravity,
            PhysicsProperty::Mix => &mut self.mix,
        }
    }
}

/// Blends two inverse masses as the masses they stand for, `w` of the way from
/// `a` to `b`. An inverse of 0, an endless mass, stays 0 until the far end.
pub(crate) fn mix_mass_inverse(a: f32, b: f32, w: f32) -> f32 {
    if a == b || w <= 0.0 {
        a
    } else if w >= 1.0 {
        b
    } else {
        1.0 / ((1.0 - w) / a + w / b)
    }
}

/// The mutable pose of one skeleton instance.
///
/// Several instances can share one [`SpineIr`], which is why the data is behind
/// an `Arc` and everything mutable lives here.
#[derive(Debug, Clone)]
pub struct SkeletonPose {
    ir: Arc<SpineIr>,
    pub bones: Vec<BonePose>,
    pub slots: Vec<SlotPose>,
    /// Current draw order; defaults to the setup-pose slot order.
    pub draw_order: Vec<SlotId>,
    skin: SkinId,
    /// Whole-skeleton offset, applied to the root.
    pub position: Vec2,
    /// Whole-skeleton scale. Negative components flip the character.
    pub scale: Vec2,
    pub ik: Vec<IkPose>,
    pub transform: Vec<TransformPose>,
    pub path: Vec<PathPose>,
    pub physics: Vec<PhysicsPose>,
    /// Set once when an unsupported constraint mode is first encountered, so
    /// the report is not spammed once per frame.
    reported_unsupported: Vec<String>,
    /// Bone local transforms as animation left them this evaluation.
    animated: Vec<BoneLocal>,
    /// Which bones each constraint re-updates, derived once from the hierarchy.
    plans: Arc<UpdatePlans>,
    /// Which bones the current skin leaves in play.
    active_bones: Vec<bool>,
    /// The same for constraints, indexed like `ir.constraint_order`.
    active_constraints: Vec<bool>,
}

/// One bone to recompute after a constraint has run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UpdateStep {
    bone: u32,
    /// Put the bone's local transform back to its animated value first, unless
    /// the rig keeps what constraints gave it. False for the constrained bones
    /// themselves.
    reset: bool,
}

/// Post-constraint update lists, indexed like the IR's constraint vectors.
#[derive(Debug, Default)]
struct UpdatePlans {
    ik: Vec<Box<[UpdateStep]>>,
    transform: Vec<Box<[UpdateStep]>>,
    path: Vec<Box<[UpdateStep]>>,
    physics: Vec<Box<[UpdateStep]>>,
}

/// Bones to recompute after a constraint on `roots`, parents before children:
/// every strict descendant of a root, plus the roots too when `include_roots`
/// (local-mode constraints change the constrained bones' local transform, so
/// their world has to be recomposed; the other kinds write world directly or
/// recompose the bones themselves). Relies on parents preceding children.
fn build_plan(ir: &SpineIr, roots: &[BoneId], include_roots: bool) -> Box<[UpdateStep]> {
    let n = ir.bones.len();
    let mut below = vec![false; n];
    let mut is_root = vec![false; n];
    let mut lowest = n;
    for r in roots {
        let i = r.index();
        if i < n {
            below[i] = true;
            is_root[i] = true;
            lowest = lowest.min(i);
        }
    }
    let mut steps = Vec::new();
    for i in lowest..n {
        let descendant = ir.bones[i].parent.is_some_and(|p| below.get(p.index()).copied().unwrap_or(false));
        if descendant {
            below[i] = true;
        }
        if is_root[i] {
            if include_roots {
                steps.push(UpdateStep { bone: i as u32, reset: false });
            }
        } else if descendant {
            steps.push(UpdateStep { bone: i as u32, reset: true });
        }
    }
    steps.into_boxed_slice()
}

impl UpdatePlans {
    fn new(ir: &SpineIr) -> Self {
        Self {
            ik: ir.ik_constraints.iter().map(|c| build_plan(ir, &c.bones, false)).collect(),
            transform: ir.transform_constraints.iter().map(|c| build_plan(ir, &c.bones, c.local)).collect(),
            path: ir.path_constraints.iter().map(|c| build_plan(ir, &c.bones, false)).collect(),
            physics: ir.physics_constraints.iter().map(|c| build_plan(ir, &[c.bone], false)).collect(),
        }
    }
}

impl SkeletonPose {
    pub fn new(ir: Arc<SpineIr>) -> Self {
        let bones = ir
            .bones
            .iter()
            .map(|b| BonePose { local: b.setup, inherit: b.inherit, world: Affine2::IDENTITY })
            .collect();
        let slots = ir
            .slots
            .iter()
            .map(|s| SlotPose {
                color: s.color,
                dark_color: s.dark_color,
                attachment: None,
                deform: Vec::new(),
                sequence_index: None,
            })
            .collect();
        let draw_order = (0..ir.slots.len()).filter_map(SlotId::from_index).collect();
        let ik = ir
            .ik_constraints
            .iter()
            .map(|c| IkPose {
                mix: c.mix,
                softness: c.softness,
                bend_positive: c.bend_positive,
                compress: c.compress,
                stretch: c.stretch,
            })
            .collect();
        let transform = ir
            .transform_constraints
            .iter()
            .map(|c| TransformPose {
                mix_rotate: c.mix_rotate,
                mix_x: c.mix_x,
                mix_y: c.mix_y,
                mix_scale_x: c.mix_scale_x,
                mix_scale_y: c.mix_scale_y,
                mix_shear_y: c.mix_shear_y,
            })
            .collect();
        let path = ir
            .path_constraints
            .iter()
            .map(|c| PathPose {
                position: c.position,
                spacing: c.spacing,
                mix_rotate: c.mix_rotate,
                mix_x: c.mix_x,
                mix_y: c.mix_y,
            })
            .collect();

        let physics = ir.physics_constraints.iter().map(PhysicsPose::setup).collect();

        let plans = Arc::new(UpdatePlans::new(&ir));
        let mut pose = SkeletonPose {
            ir,
            bones,
            slots,
            draw_order,
            skin: DEFAULT_SKIN,
            position: Vec2::ZERO,
            scale: Vec2::ONE,
            ik,
            transform,
            path,
            physics,
            reported_unsupported: Vec::new(),
            animated: Vec::new(),
            plans,
            active_bones: Vec::new(),
            active_constraints: Vec::new(),
        };
        pose.update_activity();
        pose.reset_to_setup();
        pose.update_world_transforms();
        pose
    }

    pub fn ir(&self) -> &Arc<SpineIr> {
        &self.ir
    }

    pub fn skin(&self) -> SkinId {
        self.skin
    }

    /// Switches the active skin and re-resolves every slot's attachment.
    pub fn set_skin(&mut self, skin: SkinId) {
        self.skin = skin;
        self.update_activity();
        self.reset_attachments_to_setup();
    }

    /// Whether the current skin leaves `bone` in play; false for a bone that
    /// does not exist.
    pub(crate) fn bone_active(&self, bone: BoneId) -> bool {
        self.active_bones.get(bone.index()).copied().unwrap_or(false)
    }

    /// Works out what the current skin switches on. A bone is active unless it
    /// is skin required, and also when the skin lists it or one below it. A
    /// constraint is active when its target bone is and, if it is skin required,
    /// the skin lists it. The default skin's lists count like any other's.
    fn update_activity(&mut self) {
        let ir = &self.ir;
        let skin = ir.skins.get(self.skin.index());
        self.active_bones.clear();
        self.active_bones.extend(ir.bones.iter().map(|b| !b.skin_required));
        // Each bone is walked through once, which keeps long lists and chains linear.
        let mut walked = vec![false; ir.bones.len()];
        for &listed in skin.into_iter().flat_map(|s| &s.bones) {
            let mut next = Some(listed);
            while let Some(i) = next.map(BoneId::index).filter(|&i| walked.get(i) == Some(&false)) {
                walked[i] = true;
                self.active_bones[i] = true;
                next = ir.bones[i].parent;
            }
        }
        let listed: HashSet<(ConstraintKind, u16)> = skin.into_iter().flat_map(|s| &s.constraints).copied().collect();
        let active = ir
            .constraint_order
            .iter()
            .map(|entry| {
                let i = usize::from(entry.index);
                let target = match entry.kind {
                    ConstraintKind::Ik => ir.ik_constraints.get(i).map(|c| (c.target, c.skin_required)),
                    ConstraintKind::Transform => ir.transform_constraints.get(i).map(|c| (c.target, c.skin_required)),
                    ConstraintKind::Path => {
                        ir.path_constraints.get(i).and_then(|c| Some((ir.slot(c.target_slot)?.bone, c.skin_required)))
                    }
                    ConstraintKind::Physics => ir.physics_constraints.get(i).map(|c| (c.bone, c.skin_required)),
                };
                target.is_some_and(|(bone, required)| {
                    self.bone_active(bone) && (!required || listed.contains(&(entry.kind, entry.index)))
                })
            })
            .collect();
        self.active_constraints = active;
    }

    /// Restores every animatable value to the setup pose.
    ///
    /// Called at the start of every evaluation, so that timelines describe an
    /// absolute pose rather than accumulating frame to frame.
    pub fn reset_to_setup(&mut self) {
        for (pose, data) in self.bones.iter_mut().zip(&self.ir.bones) {
            pose.local = data.setup;
            pose.inherit = data.inherit;
        }
        for (pose, data) in self.slots.iter_mut().zip(&self.ir.slots) {
            pose.color = data.color;
            pose.dark_color = data.dark_color;
            pose.deform.clear();
            pose.sequence_index = None;
        }
        for (pose, data) in self.ik.iter_mut().zip(&self.ir.ik_constraints) {
            pose.mix = data.mix;
            pose.softness = data.softness;
            pose.bend_positive = data.bend_positive;
            pose.compress = data.compress;
            pose.stretch = data.stretch;
        }
        for (pose, data) in self.transform.iter_mut().zip(&self.ir.transform_constraints) {
            pose.mix_rotate = data.mix_rotate;
            pose.mix_x = data.mix_x;
            pose.mix_y = data.mix_y;
            pose.mix_scale_x = data.mix_scale_x;
            pose.mix_scale_y = data.mix_scale_y;
            pose.mix_shear_y = data.mix_shear_y;
        }
        for (pose, data) in self.path.iter_mut().zip(&self.ir.path_constraints) {
            pose.position = data.position;
            pose.spacing = data.spacing;
            pose.mix_rotate = data.mix_rotate;
            pose.mix_x = data.mix_x;
            pose.mix_y = data.mix_y;
        }
        for (pose, data) in self.physics.iter_mut().zip(&self.ir.physics_constraints) {
            *pose = PhysicsPose::setup(data);
        }
        self.reset_draw_order();
        self.reset_attachments_to_setup();
    }

    /// World positions for a vertex set, applying deform offsets and skinning.
    ///
    /// Rigid vertices ride the slot's bone; weighted ones are a weighted sum
    /// over the bones that influence them. Deform offsets index vertices in the
    /// rigid case and *influences* in the weighted one, which is why the two
    /// branches read `deform` differently.
    pub fn world_vertices(&self, vertices: &VertexData, deform: &[f32], slot_bone: Affine2) -> Vec<Vec2> {
        match vertices {
            VertexData::Rigid(local) => local
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let dx = deform.get(i * 2).copied().unwrap_or(0.0);
                    let dy = deform.get(i * 2 + 1).copied().unwrap_or(0.0);
                    slot_bone.transform_point(Vec2::new(v.x + dx, v.y + dy))
                })
                .collect(),
            VertexData::Weighted(w) => {
                let mut out = Vec::with_capacity(w.vertex_count());
                for vertex in 0..w.vertex_count() {
                    let start = w.offsets.get(vertex).copied().unwrap_or(0) as usize;
                    let mut sum = Vec2::ZERO;
                    for (n, influence) in w.influences_for(vertex).iter().enumerate() {
                        let f = (start + n) * 2;
                        let dx = deform.get(f).copied().unwrap_or(0.0);
                        let dy = deform.get(f + 1).copied().unwrap_or(0.0);
                        let local = Vec2::new(influence.position.x + dx, influence.position.y + dy);
                        let Some(bone) = self.bones.get(influence.bone.index()) else { continue };
                        sum += bone.world.transform_point(local) * influence.weight;
                    }
                    out.push(sum);
                }
                out
            }
        }
    }

    pub fn reset_draw_order(&mut self) {
        self.draw_order.clear();
        self.draw_order.extend((0..self.ir.slots.len()).filter_map(SlotId::from_index));
    }

    pub fn reset_attachments_to_setup(&mut self) {
        for (i, data) in self.ir.slots.iter().enumerate() {
            let resolved = data.setup_attachment.as_ref().and_then(|name| {
                SlotId::from_index(i).and_then(|slot| self.ir.resolve_attachment(self.skin, slot, name))
            });
            self.slots[i].set_attachment(&self.ir, resolved);
        }
    }

    /// Sets a slot's attachment from a placeholder name, resolving through the
    /// active skin. `None` hides the slot.
    pub fn set_slot_attachment(&mut self, slot: SlotId, name: Option<&str>) {
        let resolved = name.and_then(|n| self.ir.resolve_attachment(self.skin, slot, n));
        if let Some(s) = self.slots.get_mut(slot.index()) {
            s.set_attachment(&self.ir, resolved);
        }
    }

    /// Overwrites every animated value with the mix of `from` (the outgoing
    /// animation posed on its own) and `to` (the incoming one), `w` of the way
    /// from `from` to `to`. Both were posed from the same base this pose holds.
    ///
    /// Continuous values lerp; the rest follow `to` at once. Rotation takes the
    /// shorter way round, chosen on the first mixed frame and then held: `dirs`
    /// keeps, per bone, the signed turn from `from` to `to` last used, and each
    /// frame picks the equivalent turn closest to it, so a pair that drifts past
    /// half a turn apart keeps going the same way instead of flipping. `dirs`
    /// must be empty at the start of a fade. The skeleton's own position, scale
    /// and skin, and the reported degradations, are left alone.
    pub(crate) fn mix_from(&mut self, from: &SkeletonPose, to: &SkeletonPose, w: f32, dirs: &mut Vec<f32>) {
        dirs.resize(self.bones.len(), 0.0);
        for (i, bone) in self.bones.iter_mut().enumerate() {
            let (Some(a), Some(b)) = (from.bones.get(i), to.bones.get(i)) else { continue };
            bone.inherit = b.inherit;
            let (a, b) = (&a.local, &b.local);
            let reference = dirs[i];
            let d = reference + wrap_degrees(b.rotation - a.rotation - reference);
            // A non-finite sample must not poison the held direction.
            if d.is_finite() {
                dirs[i] = d;
            }
            bone.local.rotation = a.rotation + d * w;
            bone.local.position = a.position.lerp(b.position, w);
            bone.local.shear = a.shear.lerp(b.shear, w);
            // The incoming sign is taken at once, so a flip never shrinks
            // through zero.
            let flip = |a: f32, b: f32| if a * b < 0.0 { -a } else { a };
            bone.local.scale = Vec2::new(
                lerp(flip(a.scale.x, b.scale.x), b.scale.x, w),
                lerp(flip(a.scale.y, b.scale.y), b.scale.y, w),
            );
        }
        for (i, slot) in self.slots.iter_mut().enumerate() {
            let (Some(a), Some(b)) = (from.slots.get(i), to.slots.get(i)) else { continue };
            slot.color = a.color.lerp(b.color, w);
            slot.dark_color = match (a.dark_color, b.dark_color) {
                (None, None) => None,
                (x, y) => Some(x.unwrap_or(Rgb::BLACK).lerp(y.unwrap_or(Rgb::BLACK), w)),
            };
            // A frame is discrete, and goes with its attachment.
            slot.attachment = b.attachment;
            slot.sequence_index = b.sequence_index;
            // A deform only means something on attachments with the same timelines,
            // so when the two sides show others the outgoing deform counts as zeros.
            let same = same_timelines(&self.ir, a.attachment, b.attachment);
            let len = if same { a.deform.len().max(b.deform.len()) } else { b.deform.len() };
            slot.deform.clear();
            slot.deform.extend((0..len).map(|v| {
                let x = if same { a.deform.get(v).copied().unwrap_or(0.0) } else { 0.0 };
                lerp(x, b.deform.get(v).copied().unwrap_or(0.0), w)
            }));
        }
        self.draw_order.clone_from(&to.draw_order);
        for ((p, a), b) in self.ik.iter_mut().zip(&from.ik).zip(&to.ik) {
            p.mix = lerp(a.mix, b.mix, w);
            p.softness = lerp(a.softness, b.softness, w);
            (p.bend_positive, p.compress, p.stretch) = (b.bend_positive, b.compress, b.stretch);
        }
        for ((p, a), b) in self.transform.iter_mut().zip(&from.transform).zip(&to.transform) {
            p.mix_rotate = lerp(a.mix_rotate, b.mix_rotate, w);
            p.mix_x = lerp(a.mix_x, b.mix_x, w);
            p.mix_y = lerp(a.mix_y, b.mix_y, w);
            p.mix_scale_x = lerp(a.mix_scale_x, b.mix_scale_x, w);
            p.mix_scale_y = lerp(a.mix_scale_y, b.mix_scale_y, w);
            p.mix_shear_y = lerp(a.mix_shear_y, b.mix_shear_y, w);
        }
        for ((p, a), b) in self.path.iter_mut().zip(&from.path).zip(&to.path) {
            p.position = lerp(a.position, b.position, w);
            p.spacing = lerp(a.spacing, b.spacing, w);
            p.mix_rotate = lerp(a.mix_rotate, b.mix_rotate, w);
            p.mix_x = lerp(a.mix_x, b.mix_x, w);
            p.mix_y = lerp(a.mix_y, b.mix_y, w);
        }
        for ((p, a), b) in self.physics.iter_mut().zip(&from.physics).zip(&to.physics) {
            p.inertia = lerp(a.inertia, b.inertia, w);
            p.strength = lerp(a.strength, b.strength, w);
            p.damping = lerp(a.damping, b.damping, w);
            p.mass_inverse = mix_mass_inverse(a.mass_inverse, b.mass_inverse, w);
            p.wind = lerp(a.wind, b.wind, w);
            p.gravity = lerp(a.gravity, b.gravity, w);
            p.mix = lerp(a.mix, b.mix, w);
        }
    }

    /// Recomputes every bone's world transform, then applies constraints, with
    /// physics at rest.
    pub fn update_world_transforms(&mut self) {
        self.update_world_transforms_with(None);
    }

    /// `physics` is the model's simulations and the real time step.
    pub(crate) fn update_world_transforms_with(&mut self, physics: Option<(&mut [PhysicsState], f32)>) {
        // What the timelines left, before any constraint touches a local
        // transform; without `keeps_constrained` descendants are put back to it
        // when they are re-updated.
        self.animated.clear();
        self.animated.extend(self.bones.iter().map(|b| b.local));
        for i in 0..self.bones.len() {
            self.update_bone_world(i);
        }
        self.apply_constraints(physics);
    }

    /// Computes one bone's world transform from its applied local transform and
    /// its parent's world transform.
    fn update_bone_world(&mut self, index: usize) {
        self.bones[index].world = self.compose_world(index, self.bones[index].local);
    }

    /// The world transform `local` would give bone `index` under its parent's
    /// current world transform. Pure: nothing is written.
    fn compose_world(&self, index: usize, local: BoneLocal) -> Affine2 {
        let data = &self.ir.bones[index];
        let inherit = self.bones[index].inherit;
        let (sx, sy) = (self.scale.x, self.scale.y);

        let Some(parent_id) = data.parent else {
            // Root: the skeleton transform stands in for a parent.
            let rotation_y = local.rotation + 90.0 + local.shear.y;
            let rx = (local.rotation + local.shear.x).to_radians();
            let ry = rotation_y.to_radians();
            return Affine2 {
                a: rx.cos() * local.scale.x * sx,
                b: ry.cos() * local.scale.y * sx,
                c: rx.sin() * local.scale.x * sy,
                d: ry.sin() * local.scale.y * sy,
                tx: local.position.x * sx + self.position.x,
                ty: local.position.y * sy + self.position.y,
            };
        };

        let p = self.bones[parent_id.index()].world;
        let (mut pa, mut pb, mut pc, mut pd) = (p.a, p.b, p.c, p.d);
        let tx = pa * local.position.x + pb * local.position.y + p.tx;
        let ty = pc * local.position.x + pd * local.position.y + p.ty;

        let (a, b, c, d) = match inherit {
            TransformInherit::Normal => {
                let rx = (local.rotation + local.shear.x).to_radians();
                let ry = (local.rotation + 90.0 + local.shear.y).to_radians();
                let la = rx.cos() * local.scale.x;
                let lb = ry.cos() * local.scale.y;
                let lc = rx.sin() * local.scale.x;
                let ld = ry.sin() * local.scale.y;
                return Affine2 {
                    a: pa * la + pb * lc,
                    b: pa * lb + pb * ld,
                    c: pc * la + pd * lc,
                    d: pc * lb + pd * ld,
                    tx,
                    ty,
                };
            }
            TransformInherit::OnlyTranslation => {
                let rx = (local.rotation + local.shear.x).to_radians();
                let ry = (local.rotation + 90.0 + local.shear.y).to_radians();
                (rx.cos() * local.scale.x, ry.cos() * local.scale.y, rx.sin() * local.scale.x, ry.sin() * local.scale.y)
            }
            TransformInherit::NoRotationOrReflection => {
                let mut s = pa * pa + pc * pc;
                let prx;
                if s > 0.0001 {
                    s = (pa * pd - pb * pc).abs() / s;
                    pa /= sx;
                    pc /= sy;
                    pb = pc * s;
                    pd = pa * s;
                    prx = pc.atan2(pa).to_degrees();
                } else {
                    pa = 0.0;
                    pc = 0.0;
                    prx = 90.0 - pd.atan2(pb).to_degrees();
                }
                let rx = (local.rotation + local.shear.x - prx).to_radians();
                let ry = (local.rotation + local.shear.y - prx + 90.0).to_radians();
                let la = rx.cos() * local.scale.x;
                let lb = ry.cos() * local.scale.y;
                let lc = rx.sin() * local.scale.x;
                let ld = ry.sin() * local.scale.y;
                (pa * la - pb * lc, pa * lb - pb * ld, pc * la + pd * lc, pc * lb + pd * ld)
            }
            TransformInherit::NoScale | TransformInherit::NoScaleOrReflection => {
                let rad = local.rotation.to_radians();
                let (sin, cos) = rad.sin_cos();
                let mut za = (pa * cos + pb * sin) / sx;
                let mut zc = (pc * cos + pd * sin) / sy;
                let mut s = (za * za + zc * zc).sqrt();
                if s > 0.00001 {
                    s = 1.0 / s;
                }
                za *= s;
                zc *= s;
                s = (za * za + zc * zc).sqrt();
                // Reflection is preserved only in `NoScale` mode.
                if inherit == TransformInherit::NoScale && ((pa * pd - pb * pc < 0.0) != ((sx < 0.0) != (sy < 0.0))) {
                    s = -s;
                }
                let r = std::f32::consts::FRAC_PI_2 + zc.atan2(za);
                let zb = r.cos() * s;
                let zd = r.sin() * s;
                let la = local.shear.x.to_radians().cos() * local.scale.x;
                let lb = (90.0 + local.shear.y).to_radians().cos() * local.scale.y;
                let lc = local.shear.x.to_radians().sin() * local.scale.x;
                let ld = (90.0 + local.shear.y).to_radians().sin() * local.scale.y;
                (za * la + zb * lc, za * lb + zb * ld, zc * la + zd * lc, zc * lb + zd * ld)
            }
        };

        // Every non-`Normal` mode ignores part of the parent's transform, so the
        // skeleton scale has to be reapplied here.
        Affine2 { a: a * sx, b: b * sx, c: c * sy, d: d * sy, tx, ty }
    }

    /// Sets bone `index`'s local transform to one that `compose_world` maps back
    /// onto its current world matrix, leaving `world` as a constraint wrote it.
    ///
    /// World-mode constraints write only `world`; without this a later IK or
    /// local-mode constraint reads the stale local and recomposes it away.
    /// Every inherit mode is linear in the local 2x2 matrix once the parent (and
    /// for the NoScale modes, the rotation) is fixed, so `W2 = B * L` with `B`
    /// found by composing an identity probe, and `L` is then decomposed exactly.
    fn local_from_world(&mut self, index: usize) {
        let (Some(data), Some(pose)) = (self.ir.bones.get(index), self.bones.get(index)) else { return };
        let (inherit, parent) = (pose.inherit, data.parent);
        let (cur, w) = (pose.local, pose.world);

        let position = match parent {
            None => {
                if self.scale.x == 0.0 || self.scale.y == 0.0 {
                    return;
                }
                Vec2::new((w.tx - self.position.x) / self.scale.x, (w.ty - self.position.y) / self.scale.y)
            }
            Some(p) => {
                let Some(pw) = self.bones.get(p.index()).map(|b| b.world) else { return };
                let Some(v) = pw.world_to_local(w.translation()) else { return };
                v
            }
        };

        // The NoScale basis depends on the rotation, so the probe keeps it there.
        let keep =
            parent.is_some() && matches!(inherit, TransformInherit::NoScale | TransformInherit::NoScaleOrReflection);
        // There the rotation is whatever carries the world x axis, in the
        // parent's space, so that the shear left over stays near zero and the
        // bone looks like a Normal one to a later local-mode constraint.
        let rotation = match (keep, parent.and_then(|p| self.bones.get(p.index()).map(|b| b.world))) {
            (true, Some(pw)) => {
                let p2 = Affine2::new(pw.a, pw.b, pw.c, pw.d, 0.0, 0.0);
                match p2.inverse() {
                    Some(inv) => {
                        let v = inv.transform_vector(Vec2::new(w.a, w.c));
                        if v.length() > 1e-6 && v.x.is_finite() && v.y.is_finite() {
                            v.y.atan2(v.x).to_degrees()
                        } else {
                            cur.rotation
                        }
                    }
                    None => cur.rotation,
                }
            }
            _ => 0.0,
        };
        let probe = BoneLocal { position: cur.position, rotation, scale: Vec2::ONE, shear: Vec2::ZERO };
        let b = self.compose_world(index, probe);
        let b = Affine2::new(b.a, b.b, b.c, b.d, 0.0, 0.0);
        let det = b.determinant();
        if !det.is_finite() || det.abs() <= 1e-12 {
            return;
        }
        let Some(inv) = b.inverse() else { return };
        let r = inv.then(Affine2::new(w.a, w.b, w.c, w.d, 0.0, 0.0));
        if !r.is_finite() {
            return;
        }

        let (c0, c1) = (Vec2::new(r.a, r.c), Vec2::new(r.b, r.d));
        let k = if r.determinant() < 0.0 { -1.0f32 } else { 1.0 };
        let mut sx = c0.length();
        let sy = k * c1.length();
        let angle1 = (k * c1.y).atan2(k * c1.x).to_degrees();
        let (angle0, shear_rel) = if sx < 1e-6 {
            sx = 0.0;
            (angle1 - 90.0, 0.0)
        } else {
            let a0 = c0.y.atan2(c0.x).to_degrees();
            (a0, wrap_degrees(angle1 - a0 - 90.0))
        };

        let local = &mut self.bones[index].local;
        local.position = position;
        local.scale = Vec2::new(sx, sy);
        if keep {
            local.rotation = rotation;
            local.shear = Vec2::new(angle0, wrap_degrees(shear_rel + angle0));
        } else {
            local.rotation = angle0;
            local.shear = Vec2::new(0.0, shear_rel);
        }
    }

    /// Notes that a world-mode constraint placed `bone`, whose local transform has
    /// to follow. With [`SpineIr::keeps_constrained`] it does at once, so a child
    /// listed before its parent is held against where the parent was.
    fn placed(&mut self, bone: usize, changed: &mut Vec<usize>) {
        if self.ir.keeps_constrained {
            self.local_from_world(bone);
        } else {
            changed.push(bone);
        }
    }

    /// Derives the locals of the bones that [`Self::placed`] left for the end of
    /// the constraint's list, once every world is final: a list holding both a
    /// bone and its parent derives the child against the moved parent.
    fn derive_locals(&mut self, bones: &[usize]) {
        for &i in bones {
            self.local_from_world(i);
        }
    }

    /// Applies the constraints in declared order, IK -> Transform -> Path as
    /// the skeleton authored them. One the skin leaves inactive is passed over,
    /// with its descendant update.
    ///
    /// This follows the reference runtime's update cache. After a constraint
    /// runs, the *descendants* of the bones it constrains are updated again
    /// from their own pose (their parents just moved) and nothing else is. A
    /// bone that an earlier constraint placed, and that is not below the bones
    /// of a later one, keeps what the earlier constraint gave it. Updating every
    /// bone with a higher index instead would silently undo that.
    ///
    /// Known differences from the reference runtime, none of which a rig in
    /// the target set is known to hit:
    /// - Without [`SpineIr::keeps_constrained`]: a bone X whose locals an earlier
    ///   constraint changed (IK, local mode, or a world-mode transform or path
    ///   constraint, whose placement is kept as derived locals), when a later
    ///   constraint moves an ancestor of X and a still later one is a local-mode
    ///   transform on X or a 2-bone IK with X as its child: the reference keeps
    ///   the first result on X (its cache only unmarks X and the last constraint
    ///   does not re-sort it); here X is reset to its animated local when the
    ///   ancestor's constraint re-updates it. (For a world-mode or path first
    ///   constraint the reference likewise keeps its placement of X; here X goes
    ///   back to its animated pose.)
    /// - Without the flag, a 2-bone IK at mix 0: the reference's
    ///   `child.updateWorldTransform()` drops an earlier local-mode result on the
    ///   child; the early return here keeps it. With the flag both return early.
    /// - A constraint that lists a bone and its grandchild but not the bone
    ///   between, when a later constraint moves the first or one above it: the
    ///   reference leaves the grandchild where it was, unless something used the
    ///   bone between first; here it is updated again. The same goes for a
    ///   local-mode list with such a gap, or with a child before its parent.
    /// - The locals that the reference derives from a world placement are not
    ///   exact where there is shear or uneven scale, or where the bone does not
    ///   inherit normally, and with the flag later updates start from them. Ours
    ///   are exact.
    /// - Timelines of inactive targets are still applied, so an active bone
    ///   below an inactive one is posed normally here, where the reference uses
    ///   the parent's stale transform.
    ///
    /// Two details carry over from the reference on purpose:
    /// - the descendant update runs whether or not the constraint did anything
    ///   (mix 0, no path attached), because the reference's cache is static;
    /// - what an earlier constraint left on a descendant moves along with the
    ///   ancestor with [`SpineIr::keeps_constrained`]. Without it that is lost,
    ///   because the reference then recomputes the descendant from its *animated*
    ///   local transform. Constrained bones themselves are never reset by their
    ///   own constraint.
    fn apply_constraints(&mut self, mut physics: Option<(&mut [PhysicsState], f32)>) {
        let ir = Arc::clone(&self.ir);
        let plans = Arc::clone(&self.plans);
        for (n, entry) in ir.constraint_order.iter().enumerate() {
            let i = entry.index as usize;
            if !self.active_constraints.get(n).copied().unwrap_or(false) {
                // Time goes on for it, or an old swing would resume with its skin.
                if let (ConstraintKind::Physics, Some((states, dt))) = (entry.kind, &mut physics) {
                    if let Some(state) = states.get_mut(i) {
                        state.wait(*dt);
                    }
                }
                continue;
            }
            let steps = match entry.kind {
                ConstraintKind::Ik => {
                    self.apply_ik(i);
                    plans.ik.get(i)
                }
                ConstraintKind::Transform => {
                    self.apply_transform_constraint(i);
                    plans.transform.get(i)
                }
                ConstraintKind::Path => {
                    self.apply_path_constraint(i);
                    plans.path.get(i)
                }
                ConstraintKind::Physics => {
                    if let Some((states, dt)) = &mut physics {
                        if let Some(state) = states.get_mut(i) {
                            self.apply_physics(i, state, *dt);
                        }
                    }
                    plans.physics.get(i)
                }
            };
            if let Some(steps) = steps {
                self.update_steps(steps);
            }
        }
    }

    fn apply_physics(&mut self, index: usize, state: &mut PhysicsState, dt: f32) {
        let Some(constraint) = self.ir.physics_constraints.get(index) else { return };
        let Some(&values) = self.physics.get(index) else { return };
        let i = constraint.bone.index();
        let (Some(data), Some(bone)) = (self.ir.bones.get(i), self.bones.get(i)) else { return };
        let before = bone.world;
        let step = Step {
            constraint,
            values,
            bone_length: data.length,
            skeleton_scale: self.scale,
            reference_scale: self.ir.reference_scale,
            dt,
        };
        let world = state.apply(&step, before);
        if world != before {
            self.bones[i].world = world;
            self.local_from_world(i);
        }
    }

    /// Recomputes the bones of one constraint's update plan, in index order.
    fn update_steps(&mut self, steps: &[UpdateStep]) {
        for step in steps {
            let i = step.bone as usize;
            if step.reset && !self.ir.keeps_constrained {
                if let Some(animated) = self.animated.get(i) {
                    self.bones[i].local = *animated;
                }
            }
            self.update_bone_world(i);
        }
    }

    fn note_unsupported(&mut self, what: &str) {
        if !self.reported_unsupported.iter().any(|s| s == what) {
            self.reported_unsupported.push(what.to_string());
        }
    }

    /// Degradations discovered while posing, for the caller's load report.
    pub fn degradations(&self) -> Vec<Degradation> {
        self.reported_unsupported
            .iter()
            .map(|what| Degradation::UnsupportedConstraint { name: "*".into(), kind: what.clone() })
            .collect()
    }

    /// Folds pose-time degradations into a report.
    pub fn absorb_degradations(&self, report: &mut LoadReport) {
        for d in self.degradations() {
            report.warn(d);
        }
    }

    // ------------------------------------------------------------ IK

    fn apply_ik(&mut self, index: usize) {
        let ir = self.ir.clone();
        let Some(constraint) = ir.ik_constraints.get(index) else { return };
        let Some(pose) = self.ik.get(index).copied() else { return };
        if pose.mix == 0.0 || constraint.bones.is_empty() {
            return;
        }
        let target = self.bones[constraint.target.index()].world.translation();
        let bend_dir = if pose.bend_positive { 1.0f32 } else { -1.0 };

        match constraint.bones.len() {
            1 => {
                let b = constraint.bones[0];
                self.apply_ik_one(b, target, pose.compress, pose.stretch, constraint.uniform, pose.mix);
            }
            _ => {
                let (parent, child) = (constraint.bones[0], constraint.bones[1]);
                let zero_child_y = pose.stretch && constraint.stretch_zeroes_child_y;
                self.apply_ik_two(
                    parent,
                    child,
                    target,
                    bend_dir,
                    pose.stretch,
                    zero_child_y,
                    constraint.uniform,
                    pose.softness,
                    pose.mix,
                );
            }
        }
    }

    /// Single-bone IK: rotate the bone so its `+X` axis points at the target.
    fn apply_ik_one(&mut self, bone: BoneId, target: Vec2, compress: bool, stretch: bool, uniform: bool, alpha: f32) {
        let i = bone.index();
        let data = &self.ir.bones[i];
        let local = self.bones[i].local;
        let inherit = self.bones[i].inherit;
        let mut rotation_ik = -local.shear.x - local.rotation;
        let from_bone = target - self.bones[i].world.translation();

        let (tx, ty) = match data.parent {
            // A bone that takes only its parent's translation turns as a root does.
            Some(parent_id) if inherit != TransformInherit::OnlyTranslation => {
                let p = self.bones[parent_id.index()].world;
                let (mut pa, mut pb, mut pc, mut pd) = (p.a, p.b, p.c, p.d);
                if inherit == TransformInherit::NoRotationOrReflection {
                    let s = (pa * pd - pb * pc).abs() / (pa * pa + pc * pc).max(1e-9);
                    let sa = pa / self.scale.x;
                    let sc = pc / self.scale.y;
                    pb = -sc * s * self.scale.x;
                    pd = sa * s * self.scale.y;
                    rotation_ik += sc.atan2(sa).to_degrees();
                    pa = sa * self.scale.x;
                    pc = sc * self.scale.y;
                }
                let x = target.x - p.tx;
                let y = target.y - p.ty;
                let det = pa * pd - pb * pc;
                if det.abs() < 1e-9 {
                    return;
                }
                ((x * pd - y * pb) / det - local.position.x, (y * pa - x * pc) / det - local.position.y)
            }
            _ => (from_bone.x * self.scale.x.signum(), from_bone.y * self.scale.y.signum()),
        };

        rotation_ik += ty.atan2(tx).to_degrees();
        if local.scale.x < 0.0 {
            rotation_ik += 180.0;
        }
        rotation_ik = a2d_core::math::wrap_degrees(rotation_ik);

        let mut sx = local.scale.x;
        let mut sy = local.scale.y;
        if compress || stretch {
            let length = data.length * sx;
            // The parent's scale does not reach the length of a bone that ignores it.
            let dist = match inherit {
                TransformInherit::NoScale | TransformInherit::NoScaleOrReflection => from_bone.length(),
                _ => (tx * tx + ty * ty).sqrt(),
            };
            if length > 0.0001 && ((compress && dist < length) || (stretch && dist > length)) {
                let s = (dist / length - 1.0) * alpha + 1.0;
                sx *= s;
                if uniform {
                    sy *= s;
                }
            }
        }

        self.bones[i].local =
            BoneLocal { rotation: local.rotation + rotation_ik * alpha, scale: Vec2::new(sx, sy), ..local };
        self.update_bone_world(i);
    }

    /// Two-bone IK. Ported from the reference solver, including its handling of
    /// non-uniform parent scale, softness and stretch.
    #[allow(clippy::too_many_arguments)]
    fn apply_ik_two(
        &mut self,
        parent: BoneId,
        child: BoneId,
        target: Vec2,
        bend_dir: f32,
        stretch: bool,
        zero_child_y: bool,
        uniform: bool,
        softness: f32,
        alpha: f32,
    ) {
        let (pi, ci) = (parent.index(), child.index());
        // The solver assumes that both inherit normally. 4.2 leaves other bones
        // alone, and earlier editors did not allow them here.
        if [pi, ci].iter().any(|&i| self.bones[i].inherit != TransformInherit::Normal) {
            return;
        }
        let Some(grandparent) = self.ir.bones[pi].parent else {
            // Without a grandparent the solver has no space to work in; fall
            // back to the single-bone case rather than producing garbage.
            self.apply_ik_one(parent, target, false, stretch, false, alpha);
            // The child is a constrained bone, so no plan recomputes it.
            self.update_bone_world(ci);
            return;
        };

        let p_local = self.bones[pi].local;
        let c_local = self.bones[ci].local;
        let (px, py) = (p_local.position.x, p_local.position.y);
        let mut sx = p_local.scale.x;
        let mut sy = p_local.scale.y;
        let mut psx = p_local.scale.x;
        let mut psy = p_local.scale.y;
        let mut csx = c_local.scale.x;

        let (os1, mut s2) = if psx < 0.0 {
            psx = -psx;
            (180.0f32, -1.0f32)
        } else {
            (0.0, 1.0)
        };
        if psy < 0.0 {
            psy = -psy;
            s2 = -s2;
        }
        let os2 = if csx < 0.0 {
            csx = -csx;
            180.0f32
        } else {
            0.0
        };

        let pw = self.bones[pi].world;
        let cx = c_local.position.x;
        // With non-uniform parent scale the solver works on the parent's own axis
        // and the child is placed there too: its local Y becomes zero, not only
        // for solving. Keeping the authored Y would leave the tip off the target.
        // `zero_child_y` asks for the same under any parent scale.
        let uniform_parent = (psx - psy).abs() <= 0.0001;
        let (cy, cwx, cwy) = if uniform_parent && !zero_child_y {
            let cy = c_local.position.y;
            (cy, pw.a * cx + pw.b * cy + pw.tx, pw.c * cx + pw.d * cy + pw.ty)
        } else {
            (0.0, pw.a * cx + pw.tx, pw.c * cx + pw.ty)
        };

        let gp = self.bones[grandparent.index()].world;
        let det = gp.a * gp.d - gp.b * gp.c;
        if det.abs() < 1e-9 {
            return;
        }
        let id = 1.0 / det;
        let x = cwx - gp.tx;
        let y = cwy - gp.ty;
        let dx = (x * gp.d - y * gp.b) * id - px;
        let dy = (y * gp.a - x * gp.c) * id - py;
        let l1 = (dx * dx + dy * dy).sqrt();
        let l2 = self.ir.bones[ci].length * csx;

        if l1 < 0.0001 {
            self.apply_ik_one(parent, target, false, stretch, false, alpha);
            self.bones[ci].local = BoneLocal { position: Vec2::new(cx, cy), rotation: 0.0, ..c_local };
            self.update_bone_world(ci);
            return;
        }

        let x = target.x - gp.tx;
        let y = target.y - gp.ty;
        let mut tx = (x * gp.d - y * gp.b) * id - px;
        let mut ty = (y * gp.a - x * gp.c) * id - py;
        let mut dd = tx * tx + ty * ty;

        if softness != 0.0 {
            let softness = softness * (psx * (csx + 1.0) / 2.0);
            if softness > 0.0 {
                let td = dd.sqrt();
                let sd = td - l1 - l2 * psx + softness;
                if sd > 0.0 {
                    let mut p = (sd / (softness * 2.0)).min(1.0) - 1.0;
                    p = (sd - softness * (1.0 - p * p)) / td;
                    tx -= p * tx;
                    ty -= p * ty;
                    dd = tx * tx + ty * ty;
                }
            }
        }

        let (a1, a2) = if uniform_parent {
            let l2 = l2 * psx;
            let mut cos = (dd - l1 * l1 - l2 * l2) / (2.0 * l1 * l2);
            if cos < -1.0 {
                cos = -1.0;
            } else if cos > 1.0 {
                cos = 1.0;
                if stretch {
                    let s = (dd.sqrt() / (l1 + l2) - 1.0) * alpha + 1.0;
                    sx *= s;
                    if uniform {
                        sy *= s;
                    }
                }
            }
            let a2 = cos.acos() * bend_dir;
            let a = l1 + l2 * cos;
            let b = l2 * a2.sin();
            ((ty * a - tx * b).atan2(tx * a + ty * b), a2)
        } else {
            solve_two_bone_nonuniform(psx, psy, l1, l2, tx, ty, dd, bend_dir)
        };

        let os = cy.atan2(cx) * s2;
        let rotation = p_local.rotation;
        let mut a1 = (a1 - os).to_degrees() + os1 - rotation;
        a1 = a2d_core::math::wrap_degrees(a1);
        self.bones[pi].local =
            BoneLocal { rotation: rotation + a1 * alpha, scale: Vec2::new(sx, sy), shear: Vec2::ZERO, ..p_local };
        self.update_bone_world(pi);

        let rotation = c_local.rotation;
        let mut a2 = ((a2 + os).to_degrees() - c_local.shear.x) * s2 + os2 - rotation;
        a2 = a2d_core::math::wrap_degrees(a2);
        self.bones[ci].local = BoneLocal { position: Vec2::new(cx, cy), rotation: rotation + a2 * alpha, ..c_local };
        self.update_bone_world(ci);
    }

    // ------------------------------------------------------------ transform constraints

    fn apply_transform_constraint(&mut self, index: usize) {
        let ir = self.ir.clone();
        let Some(constraint) = ir.transform_constraints.get(index) else { return };
        let Some(mix) = self.transform.get(index).copied() else { return };

        // The reference runtime splits these four cases into four functions
        // and so does this: they share the meaning of the fields and nothing
        // else. `local` reads and writes the local transform of the bone where
        // `world` works on the composed matrix; `relative` adds the transform
        // of the target on top where absolute replaces it.
        match (constraint.local, constraint.relative) {
            (false, false) => self.apply_transform_absolute_world(constraint, mix),
            (false, true) => self.apply_transform_relative_world(constraint, mix),
            (true, false) => self.apply_transform_absolute_local(constraint, mix),
            (true, true) => self.apply_transform_relative_local(constraint, mix),
        }
    }

    /// Replaces the world transform of each bone with that of the target.
    fn apply_transform_absolute_world(&mut self, constraint: &TransformConstraint, mix: TransformPose) {
        let t = self.bones[constraint.target.index()].world;
        let reflect = if t.a * t.d - t.b * t.c > 0.0 { 1.0f32 } else { -1.0 };
        let offset_rotation = constraint.offset_rotation.to_radians() * reflect;
        let offset_shear_y = constraint.offset_shear_y.to_radians() * reflect;
        let offset_world = t.transform_point(Vec2::new(constraint.offset_x, constraint.offset_y));

        let mut changed = Vec::new();
        for bone_id in &constraint.bones {
            let i = bone_id.index();
            let Some(pose) = self.bones.get_mut(i) else { continue };
            let mut w = pose.world;
            let mut modified = false;

            if mix.mix_rotate != 0.0 {
                let mut r = t.c.atan2(t.a) - w.c.atan2(w.a) + offset_rotation;
                r = wrap_radians(r) * mix.mix_rotate;
                let (sin, cos) = r.sin_cos();
                let (a, b, c, d) = (w.a, w.b, w.c, w.d);
                w.a = cos * a - sin * c;
                w.b = cos * b - sin * d;
                w.c = sin * a + cos * c;
                w.d = sin * b + cos * d;
                modified = true;
            }
            if mix.mix_x != 0.0 || mix.mix_y != 0.0 {
                w.tx += (offset_world.x - w.tx) * mix.mix_x;
                w.ty += (offset_world.y - w.ty) * mix.mix_y;
                modified = true;
            }
            if mix.mix_scale_x > 0.0 || mix.mix_scale_y > 0.0 {
                let mut s = (w.a * w.a + w.c * w.c).sqrt();
                if s != 0.0 {
                    s = (s + ((t.a * t.a + t.c * t.c).sqrt() - s + constraint.offset_scale_x) * mix.mix_scale_x) / s;
                }
                w.a *= s;
                w.c *= s;
                let mut s = (w.b * w.b + w.d * w.d).sqrt();
                if s != 0.0 {
                    s = (s + ((t.b * t.b + t.d * t.d).sqrt() - s + constraint.offset_scale_y) * mix.mix_scale_y) / s;
                }
                w.b *= s;
                w.d *= s;
                modified = true;
            }
            if mix.mix_shear_y > 0.0 {
                let by = w.d.atan2(w.b);
                let mut r = t.d.atan2(t.b) - t.c.atan2(t.a) - (by - w.c.atan2(w.a));
                r = wrap_radians(r);
                let r = by + (r + offset_shear_y) * mix.mix_shear_y;
                let s = (w.b * w.b + w.d * w.d).sqrt();
                w.b = r.cos() * s;
                w.d = r.sin() * s;
                modified = true;
            }

            if modified {
                pose.world = w;
                self.placed(i, &mut changed);
            }
        }
        self.derive_locals(&changed);
    }

    /// Adds the world transform of the target on top, rather than replacing.
    fn apply_transform_relative_world(&mut self, constraint: &TransformConstraint, mix: TransformPose) {
        let t = self.bones[constraint.target.index()].world;
        let reflect = if t.a * t.d - t.b * t.c > 0.0 { 1.0f32 } else { -1.0 };
        let offset_rotation = constraint.offset_rotation.to_radians() * reflect;
        let offset_shear_y = constraint.offset_shear_y.to_radians() * reflect;
        let offset_world = t.transform_point(Vec2::new(constraint.offset_x, constraint.offset_y));

        let mut changed = Vec::new();
        for bone_id in &constraint.bones {
            let i = bone_id.index();
            let Some(pose) = self.bones.get_mut(i) else { continue };
            let mut w = pose.world;
            let mut modified = false;

            if mix.mix_rotate != 0.0 {
                // The rotation the bone already has is not subtracted. That
                // single omission is the whole difference from absolute mode:
                // the rotation of the target is added on top instead of matched.
                let r = wrap_radians(t.c.atan2(t.a) + offset_rotation) * mix.mix_rotate;
                let (sin, cos) = r.sin_cos();
                let (a, b, c, d) = (w.a, w.b, w.c, w.d);
                w.a = cos * a - sin * c;
                w.b = cos * b - sin * d;
                w.c = sin * a + cos * c;
                w.d = sin * b + cos * d;
                modified = true;
            }
            if mix.mix_x != 0.0 || mix.mix_y != 0.0 {
                // The same point as in absolute mode, the target's own position
                // included, added instead of moved towards.
                w.tx += offset_world.x * mix.mix_x;
                w.ty += offset_world.y * mix.mix_y;
                modified = true;
            }
            if mix.mix_scale_x != 0.0 {
                let s = ((t.a * t.a + t.c * t.c).sqrt() - 1.0 + constraint.offset_scale_x) * mix.mix_scale_x + 1.0;
                w.a *= s;
                w.c *= s;
                modified = true;
            }
            if mix.mix_scale_y != 0.0 {
                let s = ((t.b * t.b + t.d * t.d).sqrt() - 1.0 + constraint.offset_scale_y) * mix.mix_scale_y + 1.0;
                w.b *= s;
                w.d *= s;
                modified = true;
            }
            if mix.mix_shear_y > 0.0 {
                let r = wrap_radians(t.d.atan2(t.b) - t.c.atan2(t.a));
                let by = w.d.atan2(w.b);
                let r = by + (r - std::f32::consts::FRAC_PI_2 + offset_shear_y) * mix.mix_shear_y;
                let s = (w.b * w.b + w.d * w.d).sqrt();
                w.b = r.cos() * s;
                w.d = r.sin() * s;
                modified = true;
            }

            if modified {
                pose.world = w;
                self.placed(i, &mut changed);
            }
        }
        self.derive_locals(&changed);
    }

    /// Replaces the *local* transform of each bone with that of the target.
    ///
    /// Local modes are easier to reason about but more expensive to apply: the
    /// constrained bones themselves have to be recomposed, not just whatever
    /// hangs off them.
    fn apply_transform_absolute_local(&mut self, constraint: &TransformConstraint, mix: TransformPose) {
        let t = self.bones[constraint.target.index()].local;
        let turn = |r: f32| if constraint.shortest_turn { wrap_degrees(r) } else { r };

        for bone_id in &constraint.bones {
            let i = bone_id.index();
            let Some(pose) = self.bones.get_mut(i) else { continue };
            let mut l = pose.local;

            if mix.mix_rotate != 0.0 {
                let r = turn(t.rotation - l.rotation + constraint.offset_rotation);
                l.rotation += r * mix.mix_rotate;
            }
            l.position.x += (t.position.x - l.position.x + constraint.offset_x) * mix.mix_x;
            l.position.y += (t.position.y - l.position.y + constraint.offset_y) * mix.mix_y;
            // The reference divides the result by the old scale in 3.8, 4.1 and
            // 4.2, so artwork made with these expects that. 4.3 does not.
            if mix.mix_scale_x != 0.0 && l.scale.x != 0.0 {
                let s = l.scale.x;
                l.scale.x = (s + (t.scale.x - s + constraint.offset_scale_x) * mix.mix_scale_x) / s;
            }
            if mix.mix_scale_y != 0.0 && l.scale.y != 0.0 {
                let s = l.scale.y;
                l.scale.y = (s + (t.scale.y - s + constraint.offset_scale_y) * mix.mix_scale_y) / s;
            }
            if mix.mix_shear_y != 0.0 {
                let r = turn(t.shear.y - l.shear.y + constraint.offset_shear_y);
                l.shear.y += r * mix.mix_shear_y;
            }

            pose.local = l;
        }
    }

    /// Adds the local transform of the target to the one the bone already has.
    fn apply_transform_relative_local(&mut self, constraint: &TransformConstraint, mix: TransformPose) {
        let t = self.bones[constraint.target.index()].local;

        for bone_id in &constraint.bones {
            let i = bone_id.index();
            let Some(pose) = self.bones.get_mut(i) else { continue };
            let mut l = pose.local;

            l.rotation += (t.rotation + constraint.offset_rotation) * mix.mix_rotate;
            l.position.x += (t.position.x + constraint.offset_x) * mix.mix_x;
            l.position.y += (t.position.y + constraint.offset_y) * mix.mix_y;
            // Scale composes by multiplication, so the neutral value is 1 and
            // what the target contributes is its deviation from it.
            l.scale.x *= (t.scale.x - 1.0 + constraint.offset_scale_x) * mix.mix_scale_x + 1.0;
            l.scale.y *= (t.scale.y - 1.0 + constraint.offset_scale_y) * mix.mix_scale_y + 1.0;
            l.shear.y += (t.shear.y + constraint.offset_shear_y) * mix.mix_shear_y;

            pose.local = l;
        }
    }

    // ------------------------------------------------------------ path

    /// Places a chain of bones along a path attachment.
    ///
    /// The path is whatever the target slot currently has attached, so it moves
    /// with the skeleton and deforms with it. A slot with no path attached is
    /// not an error: a skin may legitimately leave it off, and the constraint
    /// then has nothing to follow.
    fn apply_path_constraint(&mut self, index: usize) {
        let ir = self.ir.clone();
        let Some(constraint) = ir.path_constraints.get(index) else { return };
        let Some(pose) = self.path.get(index).copied() else { return };
        if constraint.bones.is_empty() || (pose.mix_rotate == 0.0 && pose.mix_x == 0.0 && pose.mix_y == 0.0) {
            return;
        }

        // Everything is read from the pose before anything is written back, so
        // the whole chain is placed against one consistent skeleton.
        let Some((geometry, slot_bone)) = self.path_geometry(constraint) else { return };
        if geometry.is_empty() {
            self.note_unsupported("path attachment with too few control points");
            return;
        }

        let tangents = constraint.rotate_mode == PathRotateMode::Tangent;
        let chain_scale = constraint.rotate_mode == PathRotateMode::ChainScale;
        let bone_count = constraint.bones.len();
        // The chain modes aim each bone at where the next one sits, so they need
        // one sample beyond the last bone. Tangent mode reads the direction of
        // the path itself and does not.
        let sample_count = if tangents { bone_count } else { bone_count + 1 };

        // Setup lengths, and the same lengths under the current world scale.
        let setup_lengths: Vec<f32> =
            constraint.bones.iter().map(|b| self.ir.bones.get(b.index()).map_or(0.0, |x| x.length)).collect();
        let world_lengths: Vec<f32> = constraint
            .bones
            .iter()
            .zip(&setup_lengths)
            .map(|(id, setup)| {
                if *setup < PATH_EPSILON {
                    return 0.0;
                }
                let w = self.bones[id.index()].world;
                Vec2::new(setup * w.a, setup * w.c).length()
            })
            .collect();

        let path_length = geometry.length();
        let later_rules = self.ir.keeps_constrained;
        let spaces = path_spaces(
            constraint,
            pose.spacing,
            path_length,
            sample_count,
            &setup_lengths,
            &world_lengths,
            later_rules,
        );

        // Sample the path once per bone, walking forward by the gaps.
        let mut distance = match constraint.position_mode {
            PathPositionMode::Percent => pose.position * path_length,
            PathPositionMode::Fixed if later_rules => pose.position,
            PathPositionMode::Fixed => pose.position * geometry.stretch,
        };
        let mut samples = Vec::with_capacity(sample_count);
        for space in spaces.iter().take(sample_count) {
            distance += space;
            let Some(sample) = geometry.sample(distance) else { return };
            samples.push(sample);
        }

        // A non-zero offset rotates the bone away from the path, and reflects
        // with the slot so a mirrored skeleton bends the same way.
        let offset_rotation = if constraint.offset_rotation == 0.0 {
            0.0
        } else {
            let reflect = if slot_bone.a * slot_bone.d - slot_bone.b * slot_bone.c > 0.0 { 1.0f32 } else { -1.0 };
            constraint.offset_rotation.to_radians() * reflect
        };
        // With no offset, a chain also drags the next bone onto its own tip
        // instead of onto the path, which is what keeps the chain joined up
        // rather than merely parallel to the path.
        let tip = constraint.offset_rotation == 0.0 && constraint.rotate_mode == PathRotateMode::Chain;

        let mut here = samples[0].point;
        let mut changed = Vec::new();
        for i in 0..bone_count {
            let bone_index = constraint.bones[i].index();
            let Some(bone) = self.bones.get_mut(bone_index) else { continue };
            let mut w = bone.world;

            w.tx += (here.x - w.tx) * pose.mix_x;
            w.ty += (here.y - w.ty) * pose.mix_y;

            // Where the next bone goes, before any tip correction. Tangent
            // mode samples one point per bone and so has none to spare past the
            // last one, which only the chain modes would have read anyway.
            let mut next = samples.get(i + 1).map_or(here, |s| s.point);
            let delta = next - here;

            if pose.mix_rotate != 0.0 {
                // A chain aims at the next sample.
                let aim = if tangents {
                    // Tangent mode follows the path itself rather than the
                    // shape of the chain.
                    samples[i].angle
                } else if spaces[i + 1] < PATH_EPSILON {
                    // The next sample is no further along, so the path's own
                    // direction stands in. The gap says so and not `delta`,
                    // which starts at the tip of the bone before.
                    samples[i + 1].angle
                } else {
                    delta.angle_rad()
                };

                if chain_scale && world_lengths[i] > PATH_EPSILON {
                    let s = (delta.length() / world_lengths[i] - 1.0) * pose.mix_rotate + 1.0;
                    w.a *= s;
                    w.c *= s;
                }

                let mut r = aim - w.c.atan2(w.a);
                if tip {
                    // Blend the next position between the path sample and where
                    // this bone's tip actually lands once rotated.
                    let (sin, cos) = r.sin_cos();
                    let length = setup_lengths[i];
                    let point = Vec2::new(length * (cos * w.a - sin * w.c), length * (sin * w.a + cos * w.c));
                    next += (point - delta) * pose.mix_rotate;
                } else {
                    r += offset_rotation;
                }
                r = wrap_radians(r) * pose.mix_rotate;

                let (sin, cos) = r.sin_cos();
                let (a, b, c, d) = (w.a, w.b, w.c, w.d);
                w.a = cos * a - sin * c;
                w.b = cos * b - sin * d;
                w.c = sin * a + cos * c;
                w.d = sin * b + cos * d;
            }

            bone.world = w;
            self.placed(bone_index, &mut changed);
            here = next;
        }
        self.derive_locals(&changed);
    }

    /// Resolves the path a constraint follows and measures it in world space.
    fn path_geometry(&self, constraint: &PathConstraint) -> Option<(PathGeometry, Affine2)> {
        let slot_index = constraint.target_slot.index();
        let slot_pose = self.slots.get(slot_index)?;
        let attachment = self.ir.attachment(slot_pose.attachment?)?;
        let AttachmentKind::Path(path) = &attachment.kind else { return None };
        let slot_bone = self.bones.get(self.ir.slots.get(slot_index)?.bone.index())?.world;
        let world = self.world_vertices(&path.vertices, &slot_pose.deform, slot_bone);
        let geometry = PathGeometry::measure(&world, path.closed, path.constant_speed, &path.lengths);
        Some((geometry, slot_bone))
    }

    /// World-space bounds of the current pose's bone origins.
    ///
    /// Attachment geometry gives tighter bounds; this is the cheap version used
    /// before anything is emitted.
    pub fn bone_bounds(&self) -> a2d_core::Aabb {
        let mut b = a2d_core::Aabb::EMPTY;
        for bone in &self.bones {
            b.extend(bone.world.translation());
        }
        b
    }
}

/// The non-uniform-parent-scale branch of the two-bone solver.
///
/// Split out because the reference implementation uses a labelled break that
/// has no direct Rust equivalent.
#[allow(clippy::too_many_arguments)]
fn solve_two_bone_nonuniform(
    psx: f32,
    psy: f32,
    l1: f32,
    l2: f32,
    tx: f32,
    ty: f32,
    dd: f32,
    bend_dir: f32,
) -> (f32, f32) {
    let a = psx * l2;
    let b = psy * l2;
    let aa = a * a;
    let bb = b * b;
    let ta = ty.atan2(tx);
    let c = bb * l1 * l1 + aa * dd - aa * bb;
    let c1 = -2.0 * bb * l1;
    let c2 = bb - aa;
    let d = c1 * c1 - 4.0 * c2 * c;

    if d >= 0.0 && c2 != 0.0 {
        let mut q = d.sqrt();
        if c1 < 0.0 {
            q = -q;
        }
        q = -(c1 + q) / 2.0;
        if q != 0.0 {
            let r0 = q / c2;
            let r1 = c / q;
            let r = if r0.abs() < r1.abs() { r0 } else { r1 };
            if r * r <= dd {
                let y = (dd - r * r).sqrt() * bend_dir;
                return (ta - y.atan2(r), (y / psy).atan2((r - l1) / psx));
            }
        }
    }

    // No exact solution: pick whichever extreme of the reachable arc is closer
    // to the target distance, exactly as the reference does.
    let mut min_angle = std::f32::consts::PI;
    let mut min_x = l1 - a;
    let mut min_dist = min_x * min_x;
    let mut min_y = 0.0f32;
    let mut max_angle = 0.0f32;
    let mut max_x = l1 + a;
    let mut max_dist = max_x * max_x;
    let mut max_y = 0.0f32;

    if aa - bb != 0.0 {
        let c = -a * l1 / (aa - bb);
        if (-1.0..=1.0).contains(&c) {
            let c = c.acos();
            let x = a * c.cos() + l1;
            let y = b * c.sin();
            let d = x * x + y * y;
            if d < min_dist {
                min_angle = c;
                min_dist = d;
                min_x = x;
                min_y = y;
            }
            if d > max_dist {
                max_angle = c;
                max_dist = d;
                max_x = x;
                max_y = y;
            }
        }
    }

    if dd <= (min_dist + max_dist) / 2.0 {
        (ta - (min_y * bend_dir).atan2(min_x), min_angle * bend_dir)
    } else {
        (ta - (max_y * bend_dir).atan2(max_x), max_angle * bend_dir)
    }
}

/// Distances below this are treated as zero.
const PATH_EPSILON: f32 = 1e-5;
/// Samples per curve used to build a constant-speed arc-length table.
///
/// Sixteen is enough that the residual error is far below a pixel for the curve
/// sizes a character rig uses, and the table is built once per frame per path.
const PATH_SAMPLES: usize = 16;

/// One place on a path: where it is, and which way the path points there.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PathSample {
    point: Vec2,
    angle: f32,
}

/// A path attachment measured in world space, ready to be sampled by distance.
struct PathGeometry {
    curves: Vec<[Vec2; 4]>,
    /// Cumulative length at the end of each curve.
    ends: Vec<f32>,
    /// Per-curve arc-length tables, cumulative within the curve. Empty when the
    /// authored lengths are used instead of measured ones.
    tables: Vec<Vec<f32>>,
    /// Measured length over the authored one; 1 when there is nothing to compare.
    stretch: f32,
    closed: bool,
}

impl PathGeometry {
    fn measure(world: &[Vec2], closed: bool, constant_speed: bool, authored: &[f32]) -> PathGeometry {
        let curves = path_curves(world, closed);
        let mut ends = Vec::with_capacity(curves.len());
        let mut tables = Vec::new();
        let mut stretch = 1.0;

        // A path authored without constant speed carries its own cumulative
        // lengths and is walked by curve parameter; one with constant speed has
        // to be measured, so that equal distances are equal along the curve
        // rather than equal in parameter.
        if constant_speed || authored.len() < curves.len() {
            let mut total = 0.0;
            for curve in &curves {
                let mut table = Vec::with_capacity(PATH_SAMPLES + 1);
                table.push(0.0);
                let mut run = 0.0;
                let mut previous = bezier_point(curve, 0.0);
                for step in 1..=PATH_SAMPLES {
                    let point = bezier_point(curve, step as f32 / PATH_SAMPLES as f32);
                    run += (point - previous).length();
                    table.push(run);
                    previous = point;
                }
                total += run;
                ends.push(total);
                tables.push(table);
            }
            // An open path's authored lengths end with an entry for a closing
            // curve it does not have, so the last one is not its length.
            let authored = curves.len().checked_sub(1).and_then(|last| authored.get(last));
            let ratio = total / authored.copied().unwrap_or(total);
            if ratio >= 0.0 && ratio.is_finite() {
                stretch = ratio;
            }
        } else {
            ends.extend_from_slice(&authored[..curves.len()]);
        }

        PathGeometry { curves, ends, tables, stretch, closed }
    }

    fn is_empty(&self) -> bool {
        self.curves.is_empty()
    }

    fn length(&self) -> f32 {
        self.ends.last().copied().unwrap_or(0.0)
    }

    /// The place `distance` along the path.
    ///
    /// A closed path wraps. An open one extends along its end tangents, so a
    /// bone pushed past either end keeps going in a straight line rather than
    /// piling up at the last control point.
    fn sample(&self, distance: f32) -> Option<PathSample> {
        let total = self.length();
        let mut distance = distance;

        if self.closed {
            if total <= PATH_EPSILON {
                return None;
            }
            distance = distance.rem_euclid(total);
        } else if distance < 0.0 {
            let curve = self.curves.first()?;
            let direction = unit_tangent(curve, 0.0);
            return Some(PathSample {
                point: bezier_point(curve, 0.0) + direction * distance,
                angle: direction.angle_rad(),
            });
        } else if distance > total {
            let curve = self.curves.last()?;
            let direction = unit_tangent(curve, 1.0);
            return Some(PathSample {
                point: bezier_point(curve, 1.0) + direction * (distance - total),
                angle: direction.angle_rad(),
            });
        }

        // By halving, as every bone of a constraint asks and a path can have very many curves.
        let index = self.ends.partition_point(|end| distance > *end);
        let start = if index == 0 { 0.0 } else { self.ends[index - 1] };
        let span = self.ends.get(index)? - start;
        let fraction = if span > PATH_EPSILON { (distance - start) / span } else { 0.0 };

        let curve = self.curves.get(index)?;
        let t = match self.tables.get(index) {
            Some(table) => arc_length_to_t(table, fraction),
            None => fraction,
        };
        Some(PathSample { point: bezier_point(curve, t), angle: unit_tangent(curve, t).angle_rad() })
    }
}

/// Splits a path attachment's control points into cubic segments.
///
/// Anchors sit at vertices 1, 4, 7, ..., with two handles between each pair.
/// Vertex 0 and the final vertex are the leading and trailing handles: unused
/// by an open path, and the handles of the wrapping segment when closed.
fn path_curves(world: &[Vec2], closed: bool) -> Vec<[Vec2; 4]> {
    let count = world.len();
    let mut curves = Vec::new();
    if count < 3 {
        return curves;
    }
    let mut i = 1;
    while i + 3 < count {
        curves.push([world[i], world[i + 1], world[i + 2], world[i + 3]]);
        i += 3;
    }
    if closed {
        curves.push([world[count - 2], world[count - 1], world[0], world[1]]);
    }
    curves
}

/// The gap in world units before each sample, with `spaces[0]` always zero so
/// the first bone lands exactly on the position the constraint asks for.
/// `later_rules` is [`SpineIr::keeps_constrained`].
fn path_spaces(
    constraint: &PathConstraint,
    spacing: f32,
    path_length: f32,
    sample_count: usize,
    setup_lengths: &[f32],
    world_lengths: &[f32],
    later_rules: bool,
) -> Vec<f32> {
    let chain_scale = constraint.rotate_mode == PathRotateMode::ChainScale;
    let mut spaces = vec![0.0f32; sample_count];
    // `spaces[0]` stays zero: the gaps sit *before* each sample, so the first
    // bone lands exactly on the position the constraint asks for.
    for (b, space) in spaces.iter_mut().enumerate().skip(1).map(|(i, s)| (i - 1, s)) {
        let (setup, world) =
            (setup_lengths.get(b).copied().unwrap_or(0.0), world_lengths.get(b).copied().unwrap_or(0.0));
        *space = match constraint.spacing_mode {
            PathSpacingMode::Percent if setup < PATH_EPSILON && chain_scale && !later_rules => 0.0,
            // A fraction of the whole path, so a chain keeps its share of the
            // path as the path grows or shrinks.
            PathSpacingMode::Percent => spacing * path_length,
            // Proportional to bone length, normalised below.
            PathSpacingMode::Proportional => world,
            // World units, scaled by how much the bone itself is scaled.
            _ if setup < PATH_EPSILON => {
                if later_rules {
                    spacing
                } else {
                    0.0
                }
            }
            PathSpacingMode::Length => (setup + spacing) * world / setup,
            PathSpacingMode::Fixed => spacing * world / setup,
        };
    }

    if constraint.spacing_mode == PathSpacingMode::Proportional {
        // Spread the bones over `spacing` of the path, sharing it out in
        // proportion to their lengths.
        let sum: f32 = spaces.iter().sum();
        let factor = if sum > PATH_EPSILON { spacing * path_length / sum } else { 0.0 };
        for space in spaces.iter_mut() {
            *space *= factor;
        }
    }
    spaces
}

/// Maps a fraction of a curve's arc length to its Bézier parameter.
fn arc_length_to_t(table: &[f32], fraction: f32) -> f32 {
    let steps = table.len().saturating_sub(1);
    let total = table.last().copied().unwrap_or(0.0);
    if steps == 0 || total <= PATH_EPSILON {
        return fraction;
    }
    let target = fraction.clamp(0.0, 1.0) * total;
    // The table is monotonic, so walking it and interpolating inside the
    // bracketing pair is both correct and cheap at this resolution.
    for i in 1..=steps {
        if table[i] >= target {
            let span = table[i] - table[i - 1];
            let within = if span > PATH_EPSILON { (target - table[i - 1]) / span } else { 0.0 };
            return (i as f32 - 1.0 + within) / steps as f32;
        }
    }
    1.0
}

fn bezier_point(c: &[Vec2; 4], t: f32) -> Vec2 {
    let u = 1.0 - t;
    c[0] * (u * u * u) + c[1] * (3.0 * u * u * t) + c[2] * (3.0 * u * t * t) + c[3] * (t * t * t)
}

/// Unit direction of the curve at `t`.
///
/// A cubic can have a zero-length derivative where two control points coincide,
/// which is common at the ends of an authored path; the neighbouring chord
/// stands in there so the direction is never arbitrary.
fn unit_tangent(c: &[Vec2; 4], t: f32) -> Vec2 {
    let u = 1.0 - t;
    let d = (c[1] - c[0]) * (3.0 * u * u) + (c[2] - c[1]) * (6.0 * u * t) + (c[3] - c[2]) * (3.0 * t * t);
    if d.length() > PATH_EPSILON {
        return d / d.length();
    }
    let chord = c[3] - c[0];
    if chord.length() > PATH_EPSILON {
        return chord / chord.length();
    }
    Vec2::new(1.0, 0.0)
}

/// Wraps degrees into `[-180, 180)`.
///
/// The local modes interpolate rotations in degrees, and without this a
/// constraint would take the long way round whenever the two angles straddle
/// the wrap point.
fn wrap_degrees(r: f32) -> f32 {
    r - (r / 360.0 + 0.5).floor() * 360.0
}

#[inline]
fn wrap_radians(mut r: f32) -> f32 {
    const PI2: f32 = std::f32::consts::PI * 2.0;
    if r > std::f32::consts::PI {
        r -= PI2;
    } else if r < -std::f32::consts::PI {
        r += PI2;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::ir::spine::{Attachment, Bone, IkConstraint, PathAttachment, Skin, SkinEntry, Slot};

    fn assert_close(a: f32, b: f32, what: &str) {
        assert!((a - b).abs() < 1e-3, "{what}: {a} != {b}");
    }

    fn chain_ir(bones: Vec<Bone>) -> Arc<SpineIr> {
        let mut ir = SpineIr { bones, ..Default::default() };
        ir.rebuild_derived();
        Arc::new(ir)
    }

    fn bone(name: &str, parent: Option<u16>, local: BoneLocal, length: f32) -> Bone {
        Bone { length, setup: local, ..Bone::new(name, parent.map(BoneId)) }
    }

    fn at(x: f32, y: f32) -> BoneLocal {
        BoneLocal { position: Vec2::new(x, y), ..BoneLocal::default() }
    }

    // ---------------------------------------------------- transform constraints
    //
    // These pin down the four modes by the property that distinguishes each,
    // not by numbers copied from a reference run: absolute replaces, relative
    // adds, local works in the space the bone was authored in, world works on
    // the composed matrix. Spec §17.4 cross-implementation comparison against
    // the official runtime is still outstanding, and would be the thing to
    // catch a term that is subtly in the wrong place.

    struct Tc {
        local: bool,
        relative: bool,
        target: BoneLocal,
        constrained: BoneLocal,
        mix: f32,
        mix_shear_y: f32,
        offset_x: f32,
        child: bool,
    }

    impl Tc {
        fn new(local: bool, relative: bool) -> Self {
            Tc {
                local,
                relative,
                target: BoneLocal::default(),
                constrained: BoneLocal::default(),
                mix: 1.0,
                mix_shear_y: 0.0,
                offset_x: 0.0,
                child: false,
            }
        }

        /// Bone 0 is the root, bone 1 the target, bone 2 the constrained bone,
        /// and bone 3 its child when asked for. The target precedes the
        /// constrained bone, which is the order a real skeleton is sorted into.
        fn pose(self) -> SkeletonPose {
            let mut bones = vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("target", Some(0), self.target, 0.0),
                bone("bone", Some(0), self.constrained, 0.0),
            ];
            if self.child {
                bones.push(bone("child", Some(2), at(10.0, 0.0), 0.0));
            }
            let mut ir = SpineIr { bones, ..Default::default() };
            ir.transform_constraints.push(TransformConstraint {
                name: "tc".into(),
                order: 0,
                skin_required: false,
                bones: vec![BoneId(2)],
                target: BoneId(1),
                offset_rotation: 0.0,
                offset_x: self.offset_x,
                offset_y: 0.0,
                offset_scale_x: 0.0,
                offset_scale_y: 0.0,
                offset_shear_y: 0.0,
                mix_rotate: self.mix,
                mix_x: self.mix,
                mix_y: self.mix,
                mix_scale_x: self.mix,
                mix_scale_y: self.mix,
                mix_shear_y: self.mix_shear_y,
                relative: self.relative,
                local: self.local,
                shortest_turn: true,
            });
            ir.rebuild_derived();
            SkeletonPose::new(Arc::new(ir))
        }
    }

    fn spun(rotation: f32) -> BoneLocal {
        BoneLocal { rotation, ..BoneLocal::default() }
    }

    #[test]
    fn a_zero_mix_leaves_every_mode_alone() {
        for (local, relative) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut tc = Tc::new(local, relative);
            tc.target = BoneLocal {
                position: Vec2::new(50.0, 60.0),
                rotation: 40.0,
                scale: Vec2::new(3.0, 3.0),
                shear: Vec2::ZERO,
            };
            tc.constrained = at(7.0, 8.0);
            tc.mix = 0.0;
            let pose = tc.pose();
            let p = pose.bones[2].world.translation();
            assert_close(p.x, 7.0, "x");
            assert_close(p.y, 8.0, "y");
            assert_close(pose.bones[2].world.rotation_x_rad(), 0.0, "rotation");
        }
    }

    #[test]
    fn absolute_world_matches_the_rotation_of_the_target() {
        let mut tc = Tc::new(false, false);
        tc.target = spun(30.0);
        tc.constrained = spun(20.0);
        let pose = tc.pose();
        assert_close(pose.bones[2].world.rotation_x_rad().to_degrees(), 30.0, "matched");
    }

    #[test]
    fn relative_world_adds_the_rotation_of_the_target() {
        let mut tc = Tc::new(false, true);
        tc.target = spun(30.0);
        tc.constrained = spun(20.0);
        let pose = tc.pose();
        // 20 of its own plus 30 from the target, where absolute mode would
        // have landed on 30 exactly.
        assert_close(pose.bones[2].world.rotation_x_rad().to_degrees(), 50.0, "added");
    }

    #[test]
    fn relative_world_adds_the_position_of_the_target() {
        let mut tc = Tc::new(false, true);
        tc.target = at(10.0, 4.0);
        tc.constrained = at(1.0, 2.0);
        tc.mix = 0.5;
        let p = tc.pose().bones[2].world.translation();
        assert_close(p.x, 6.0, "x");
        assert_close(p.y, 4.0, "y");
    }

    #[test]
    fn a_world_mode_offset_turns_with_the_target() {
        // A quarter turn takes the offset (3, 0) to (0, 3), so the point is (10, 7).
        for (relative, want) in [(true, (11.0, 9.0)), (false, (10.0, 7.0))] {
            let mut tc = Tc::new(false, relative);
            tc.target = BoneLocal { rotation: 90.0, ..at(10.0, 4.0) };
            tc.constrained = at(1.0, 2.0);
            tc.offset_x = 3.0;
            let p = tc.pose().bones[2].world.translation();
            assert_close(p.x, want.0, "x");
            assert_close(p.y, want.1, "y");
        }
    }

    #[test]
    fn absolute_local_mixes_the_scale_before_dividing_and_leaves_zero_alone() {
        let mut tc = Tc::new(true, false);
        tc.target.scale = Vec2::new(3.0, 3.0);
        tc.constrained.scale = Vec2::new(2.0, 0.0);
        tc.mix = 0.5;
        let scale = tc.pose().bones[2].local.scale;
        assert_close(scale.x, 1.25, "(2 + (3 - 2) / 2) / 2");
        assert_close(scale.y, 0.0, "zero");
    }

    #[test]
    fn absolute_local_takes_the_local_transform_of_the_target() {
        let mut tc = Tc::new(true, false);
        tc.target =
            BoneLocal { position: Vec2::new(5.0, 7.0), rotation: 30.0, scale: Vec2::new(2.0, 3.0), shear: Vec2::ZERO };
        tc.constrained =
            BoneLocal { position: Vec2::new(1.0, 2.0), rotation: 10.0, scale: Vec2::new(4.0, 5.0), shear: Vec2::ZERO };
        let pose = tc.pose();
        let l = pose.bones[2].local;
        assert_close(l.rotation, 30.0, "rotation");
        assert_close(l.position.x, 5.0, "x");
        assert_close(l.position.y, 7.0, "y");
        // The scale is divided by the one the bone had: 2 / 4 and 3 / 5.
        assert_close(l.scale.x, 0.5, "scale x");
        assert_close(l.scale.y, 0.6, "scale y");
        // The world transform must have been rebuilt from the new local one.
        assert_close(pose.bones[2].world.translation().x, 5.0, "world x");
    }

    #[test]
    fn relative_local_adds_the_local_transform_of_the_target() {
        let mut tc = Tc::new(true, true);
        tc.target =
            BoneLocal { position: Vec2::new(5.0, 7.0), rotation: 30.0, scale: Vec2::new(3.0, 1.0), shear: Vec2::ZERO };
        tc.constrained =
            BoneLocal { position: Vec2::new(1.0, 2.0), rotation: 10.0, scale: Vec2::new(2.0, 1.0), shear: Vec2::ZERO };
        let pose = tc.pose();
        let l = pose.bones[2].local;
        assert_close(l.rotation, 40.0, "rotation adds");
        assert_close(l.position.x, 6.0, "x adds");
        assert_close(l.position.y, 9.0, "y adds");
        // Scale composes by multiplication: 2 * ((3 - 1) * 1 + 1).
        assert_close(l.scale.x, 6.0, "scale multiplies");
        assert_close(l.scale.y, 1.0, "a neutral target scale changes nothing");
    }

    #[test]
    fn half_a_mix_lands_half_way_in_local_mode() {
        let mut tc = Tc::new(true, false);
        tc.target = spun(40.0);
        tc.constrained = spun(20.0);
        tc.mix = 0.5;
        let pose = tc.pose();
        assert_close(pose.bones[2].local.rotation, 30.0, "half way");
    }

    #[test]
    fn a_local_mode_constraint_carries_its_children_with_it() {
        // Regression: local modes write local transforms, so the constrained
        // bone itself has to be recomposed and not only its descendants. A
        // rebuild that started one bone too late would leave the child behind.
        let mut tc = Tc::new(true, false);
        tc.target = spun(90.0);
        tc.child = true;
        let pose = tc.pose();
        let p = pose.bones[3].world.translation();
        assert_close(p.x, 0.0, "child x");
        assert_close(p.y, 10.0, "child y");
    }

    #[test]
    fn the_local_modes_take_the_short_way_round() {
        // 350 and 10 degrees are 20 apart, not 340.
        let mut tc = Tc::new(true, false);
        tc.target = spun(10.0);
        tc.constrained = spun(350.0);
        tc.mix = 0.5;
        let pose = tc.pose();
        assert_close(pose.bones[2].local.rotation, 360.0, "halfway the short way");
    }

    #[test]
    fn wrapping_degrees_picks_the_nearer_direction() {
        assert_close(wrap_degrees(0.0), 0.0, "zero");
        assert_close(wrap_degrees(90.0), 90.0, "inside");
        assert_close(wrap_degrees(190.0), -170.0, "just over");
        assert_close(wrap_degrees(-190.0), 170.0, "just under");
        assert_close(wrap_degrees(710.0), -10.0, "twice round");
    }

    #[test]
    fn no_mode_is_reported_as_unsupported_any_more() {
        for (local, relative) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut tc = Tc::new(local, relative);
            tc.target = spun(30.0);
            let pose = tc.pose();
            assert!(pose.degradations().is_empty(), "local={local} relative={relative}: {:?}", pose.degradations());
        }
    }

    #[test]
    fn a_lone_root_sits_at_its_local_position() {
        let ir = chain_ir(vec![bone("root", None, at(10.0, 20.0), 0.0)]);
        let pose = SkeletonPose::new(ir);
        assert_eq!(pose.bones[0].world.translation(), Vec2::new(10.0, 20.0));
    }

    #[test]
    fn a_child_inherits_its_parents_translation() {
        let ir = chain_ir(vec![bone("root", None, at(10.0, 0.0), 0.0), bone("a", Some(0), at(5.0, 0.0), 0.0)]);
        let pose = SkeletonPose::new(ir);
        assert_eq!(pose.bones[1].world.translation(), Vec2::new(15.0, 0.0));
    }

    #[test]
    fn a_child_inherits_its_parents_rotation() {
        let root = BoneLocal { rotation: 90.0, ..BoneLocal::default() };
        let ir = chain_ir(vec![bone("root", None, root, 0.0), bone("a", Some(0), at(10.0, 0.0), 0.0)]);
        let pose = SkeletonPose::new(ir);
        let p = pose.bones[1].world.translation();
        assert_close(p.x, 0.0, "x");
        assert_close(p.y, 10.0, "y");
    }

    #[test]
    fn a_child_inherits_its_parents_scale() {
        let root = BoneLocal { scale: Vec2::new(2.0, 3.0), ..BoneLocal::default() };
        let ir = chain_ir(vec![bone("root", None, root, 0.0), bone("a", Some(0), at(10.0, 10.0), 0.0)]);
        let pose = SkeletonPose::new(ir);
        let p = pose.bones[1].world.translation();
        assert_close(p.x, 20.0, "x");
        assert_close(p.y, 30.0, "y");
    }

    #[test]
    fn only_translation_mode_ignores_parent_rotation() {
        let root = BoneLocal { rotation: 90.0, ..BoneLocal::default() };
        let mut child = bone("a", Some(0), at(10.0, 0.0), 0.0);
        child.inherit = TransformInherit::OnlyTranslation;
        let ir = chain_ir(vec![bone("root", None, root, 0.0), child]);
        let pose = SkeletonPose::new(ir);
        // The origin still moves with the parent...
        let p = pose.bones[1].world.translation();
        assert_close(p.x, 0.0, "x");
        assert_close(p.y, 10.0, "y");
        // ...but the axes do not rotate.
        assert_close(pose.bones[1].world.rotation_x_rad(), 0.0, "rotation");
    }

    #[test]
    fn no_scale_mode_ignores_parent_scale() {
        let root = BoneLocal { scale: Vec2::new(4.0, 4.0), ..BoneLocal::default() };
        let mut child = bone("a", Some(0), at(1.0, 0.0), 0.0);
        child.inherit = TransformInherit::NoScale;
        let ir = chain_ir(vec![bone("root", None, root, 0.0), child]);
        let pose = SkeletonPose::new(ir);
        // Position still scales, because it comes from the parent's matrix.
        assert_close(pose.bones[1].world.tx, 4.0, "x");
        // The child's own axes stay unit length.
        let s = pose.bones[1].world.scale();
        assert_close(s.x, 1.0, "scale x");
        assert_close(s.y, 1.0, "scale y");
    }

    #[test]
    fn skeleton_scale_flips_the_whole_rig() {
        let ir = chain_ir(vec![bone("root", None, at(10.0, 20.0), 0.0), bone("a", Some(0), at(5.0, 0.0), 0.0)]);
        let mut pose = SkeletonPose::new(ir);
        pose.scale = Vec2::new(-1.0, 1.0);
        pose.update_world_transforms();
        assert_close(pose.bones[0].world.tx, -10.0, "root x");
        assert_close(pose.bones[1].world.tx, -15.0, "child x");
        assert_close(pose.bones[1].world.ty, 20.0, "child y");
    }

    #[test]
    fn skeleton_position_offsets_the_root() {
        let ir = chain_ir(vec![bone("root", None, at(0.0, 0.0), 0.0)]);
        let mut pose = SkeletonPose::new(ir);
        pose.position = Vec2::new(100.0, -50.0);
        pose.update_world_transforms();
        assert_eq!(pose.bones[0].world.translation(), Vec2::new(100.0, -50.0));
    }

    /// Root at the origin, a 100-long bone pointing along +X, and a target.
    fn one_bone_ik(target: Vec2, mix: f32) -> SkeletonPose {
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("arm", Some(0), BoneLocal::default(), 100.0),
                bone("target", Some(0), at(target.x, target.y), 0.0),
            ],
            ..Default::default()
        };
        ir.ik_constraints.push(IkConstraint {
            name: "ik".into(),
            order: 0,
            skin_required: false,
            bones: vec![BoneId(1)],
            target: BoneId(2),
            mix,
            softness: 0.0,
            bend_positive: true,
            compress: false,
            stretch: false,
            uniform: false,
            stretch_zeroes_child_y: false,
        });
        ir.rebuild_derived();
        SkeletonPose::new(Arc::new(ir))
    }

    #[test]
    fn one_bone_ik_points_the_bone_at_the_target() {
        let pose = one_bone_ik(Vec2::new(0.0, 50.0), 1.0);
        // The bone should now point straight up.
        assert_close(pose.bones[1].world.rotation_x_rad().to_degrees(), 90.0, "rotation");
    }

    #[test]
    fn one_bone_ik_points_backwards_when_the_target_is_behind() {
        let pose = one_bone_ik(Vec2::new(-50.0, 0.0), 1.0);
        let deg = pose.bones[1].world.rotation_x_rad().to_degrees();
        assert!((deg.abs() - 180.0).abs() < 1e-3, "expected +/-180, got {deg}");
    }

    #[test]
    fn one_bone_ik_with_zero_mix_leaves_the_bone_alone() {
        let pose = one_bone_ik(Vec2::new(0.0, 50.0), 0.0);
        assert_close(pose.bones[1].world.rotation_x_rad(), 0.0, "rotation");
    }

    #[test]
    fn one_bone_ik_with_half_mix_rotates_half_way() {
        let pose = one_bone_ik(Vec2::new(0.0, 50.0), 0.5);
        assert_close(pose.bones[1].world.rotation_x_rad().to_degrees(), 45.0, "rotation");
    }

    /// A two-bone chain of 100 + 100 along +X, plus a target bone.
    fn two_bone_ik(target: Vec2, bend_positive: bool) -> SkeletonPose {
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("upper", Some(0), BoneLocal::default(), 100.0),
                bone("lower", Some(1), at(100.0, 0.0), 100.0),
                bone("target", Some(0), at(target.x, target.y), 0.0),
            ],
            ..Default::default()
        };
        ir.ik_constraints.push(IkConstraint {
            name: "ik".into(),
            order: 0,
            skin_required: false,
            bones: vec![BoneId(1), BoneId(2)],
            target: BoneId(3),
            mix: 1.0,
            softness: 0.0,
            bend_positive,
            compress: false,
            stretch: false,
            uniform: false,
            stretch_zeroes_child_y: false,
        });
        ir.rebuild_derived();
        SkeletonPose::new(Arc::new(ir))
    }

    #[test]
    fn two_bone_ik_leaves_bones_alone_that_do_not_inherit_normally() {
        let target = Vec2::new(100.0, 100.0);
        for odd in [1, 2] {
            let mut ir = SpineIr::clone(two_bone_ik(target, true).ir());
            ir.bones[odd].inherit = TransformInherit::NoScale;
            let tip = end_effector(&SkeletonPose::new(Arc::new(ir)));
            assert_close(tip.x, 200.0, "x");
            assert_close(tip.y, 0.0, "y");
        }
    }

    #[test]
    fn two_bone_ik_goes_by_the_posed_inherit_mode() {
        for odd in [1, 2] {
            let mut pose = two_bone_ik(Vec2::new(100.0, 100.0), true);
            pose.reset_to_setup();
            pose.bones[odd].inherit = TransformInherit::NoScale;
            pose.update_world_transforms();
            let tip = end_effector(&pose);
            assert_close(tip.x, 200.0, "x");
            assert_close(tip.y, 0.0, "y");
        }
    }

    #[test]
    fn one_bone_ik_goes_by_the_posed_inherit_mode() {
        // Under a root turned 30 degrees the solver has to add that turn back for
        // a bone that does not take it over.
        let mut ir = SpineIr::clone(one_bone_ik(Vec2::new(0.0, 50.0), 1.0).ir());
        ir.bones[0].setup.rotation = 30.0;
        let mut pose = SkeletonPose::new(Arc::new(ir));
        pose.reset_to_setup();
        pose.bones[1].inherit = TransformInherit::NoRotationOrReflection;
        pose.update_world_transforms();
        // The target at (0, 50) under the turned root is 120 degrees in the world.
        assert_close(pose.bones[1].world.rotation_x_rad().to_degrees(), 120.0, "rotation");
    }

    #[test]
    fn a_stretched_one_bone_ik_reaches_its_target_in_every_inherit_mode() {
        let scales = [Vec2::new(1.0, 1.0), Vec2::new(-1.0, 1.0), Vec2::new(1.0, -1.0)];
        for (inherit, scale) in INHERITS.iter().flat_map(|&i| scales.map(|s| (i, s))) {
            let mut ir = SpineIr::clone(one_bone_ik(Vec2::new(40.0, 130.0), 1.0).ir());
            ir.bones[0].setup = BoneLocal { scale: Vec2::new(2.0, 2.0), ..spun(30.0) };
            ir.bones[1].setup.position = Vec2::new(10.0, 20.0);
            ir.bones[1].inherit = inherit;
            (ir.ik_constraints[0].stretch, ir.bones[1].length) = (true, 50.0);
            let mut pose = SkeletonPose::new(Arc::new(ir));
            pose.reset_to_setup();
            pose.scale = scale;
            pose.update_world_transforms();
            let (tip, target) =
                (pose.bones[1].world.transform_point(Vec2::new(50.0, 0.0)), pose.bones[2].world.translation());
            assert!((tip - target).length() < 1e-2, "{inherit:?} {scale:?}: {tip:?} instead of {target:?}");
        }
    }

    #[test]
    fn ik_on_a_root_bone_follows_the_target_when_mirrored() {
        let mut ir = SpineIr::clone(one_bone_ik(Vec2::ZERO, 1.0).ir());
        ir.bones[1].parent = None;
        ir.bones[2] = bone("target", None, at(30.0, 40.0), 0.0);
        let mut pose = SkeletonPose::new(Arc::new(ir));
        pose.reset_to_setup();
        pose.scale.x = -1.0;
        pose.update_world_transforms();
        let tip = pose.bones[1].world.transform_point(Vec2::new(50.0, 0.0));
        assert!((tip - Vec2::new(-30.0, 40.0)).length() < 1e-3, "{tip:?}");
    }

    #[test]
    fn without_the_shortest_turn_rotation_and_shear_go_straight_to_the_target() {
        // From 170 to -170 at half mix: 20 the short way (180), -340 straight (0).
        for (shortest_turn, want) in [(true, 180.0), (false, 0.0)] {
            let mut tc = Tc::new(true, false);
            tc.constrained = BoneLocal { shear: Vec2::new(0.0, 170.0), ..spun(170.0) };
            tc.target = BoneLocal { shear: Vec2::new(0.0, -170.0), ..spun(-170.0) };
            tc.mix = 0.5;
            tc.mix_shear_y = 0.5;
            let mut ir = SpineIr::clone(tc.pose().ir());
            ir.transform_constraints[0].shortest_turn = shortest_turn;
            let l = SkeletonPose::new(Arc::new(ir)).bones[2].local;
            assert_close(l.rotation, want, "rotation");
            assert_close(l.shear.y, want, "shear");
        }
    }

    #[test]
    fn a_stretched_two_bone_limb_follows_the_4x_rules() {
        // A child at (60, 80), 100 long, so the parent's segment is 100, or 60
        // with y taken as 0. The target (400, 0) is past the end, so both bones
        // lie along one line and s = 400 / (segment + 100): 2, or 2.5. With y
        // kept the parent turns by -atan2(80, 60), whose cos and sin are 0.6 and
        // -0.8, and the child by as much back.
        // (stretch, zero y, uniform) -> parent scale, child origin, tip.
        let cases = [
            ((false, true, true), (1.0, 1.0), (100.0, 0.0), (200.0, 0.0)),
            // Only x scales, so (120, 80) turns to (136, -48) and the child is skewed.
            ((true, false, false), (2.0, 1.0), (136.0, -48.0), (272.0, -96.0)),
            ((true, false, true), (2.0, 2.0), (200.0, 0.0), (400.0, 0.0)),
            ((true, true, false), (2.5, 1.0), (150.0, 0.0), (400.0, 0.0)),
            ((true, true, true), (2.5, 2.5), (150.0, 0.0), (400.0, 0.0)),
        ];
        for (flags, scale, child, tip) in cases {
            let mut ir = SpineIr::clone(two_bone_ik(Vec2::new(400.0, 0.0), true).ir());
            ir.bones[2].setup.position = Vec2::new(60.0, 80.0);
            let ik = &mut ir.ik_constraints[0];
            (ik.stretch, ik.stretch_zeroes_child_y, ik.uniform) = flags;
            let pose = SkeletonPose::new(Arc::new(ir));
            let got = [pose.bones[1].local.scale, pose.bones[2].world.translation(), end_effector(&pose)];
            for (got, want) in got.into_iter().zip([scale, child, tip]) {
                assert_close(got.x, want.0, &format!("{flags:?} x"));
                assert_close(got.y, want.1, &format!("{flags:?} y"));
            }
        }
    }

    #[test]
    fn a_stretch_keyed_off_keeps_the_childs_y() {
        let mut ir = SpineIr::clone(two_bone_ik(Vec2::new(400.0, 0.0), true).ir());
        ir.bones[2].setup.position = Vec2::new(60.0, 80.0);
        (ir.ik_constraints[0].stretch, ir.ik_constraints[0].stretch_zeroes_child_y) = (true, true);
        let mut pose = SkeletonPose::new(Arc::new(ir));
        pose.reset_to_setup();
        pose.ik[0].stretch = false;
        pose.update_world_transforms();
        // The parent's segment is 100 long with y kept, and 60 without it.
        let (child, tip) = (pose.bones[2].world.translation(), end_effector(&pose));
        assert_close(child.x, 100.0, "child x");
        assert_close(tip.x, 200.0, "tip x");
    }

    /// World position of the chain's end effector.
    fn end_effector(pose: &SkeletonPose) -> Vec2 {
        pose.bones[2].world.transform_point(Vec2::new(pose.ir().bones[2].length, 0.0))
    }

    #[test]
    fn two_bone_ik_reaches_a_target_inside_its_range() {
        let target = Vec2::new(100.0, 100.0);
        let pose = two_bone_ik(target, true);
        let tip = end_effector(&pose);
        assert!((tip - target).length() < 0.5, "tip {tip:?} should reach {target:?}");
    }

    #[test]
    fn two_bone_ik_reaches_a_target_behind_the_root() {
        let target = Vec2::new(-80.0, 60.0);
        let pose = two_bone_ik(target, true);
        let tip = end_effector(&pose);
        assert!((tip - target).length() < 0.5, "tip {tip:?} should reach {target:?}");
    }

    #[test]
    fn two_bone_ik_straightens_towards_an_unreachable_target() {
        let target = Vec2::new(500.0, 0.0);
        let pose = two_bone_ik(target, true);
        let tip = end_effector(&pose);
        // It cannot reach 500, but it should extend to its full 200 length.
        assert_close(tip.length(), 200.0, "extended length");
        assert!(tip.x > 199.0, "should point at the target, got {tip:?}");
    }

    #[test]
    fn the_bend_direction_selects_between_the_two_solutions() {
        let target = Vec2::new(100.0, 100.0);
        let positive = two_bone_ik(target, true);
        let negative = two_bone_ik(target, false);
        // Both reach the target...
        assert!((end_effector(&positive) - target).length() < 0.5);
        assert!((end_effector(&negative) - target).length() < 0.5);
        // ...but the elbow is on opposite sides.
        let elbow_p = positive.bones[2].world.translation();
        let elbow_n = negative.bones[2].world.translation();
        assert!((elbow_p - elbow_n).length() > 1.0, "elbows should differ: {elbow_p:?} {elbow_n:?}");
    }

    #[test]
    fn two_bone_ik_reaches_with_an_offset_child_under_any_parent_scale() {
        let target = Vec2::new(90.0, 70.0);
        for scale_x in [1.0, 0.9] {
            let mut ir = (**two_bone_ik(target, true).ir()).clone();
            ir.bones[1].setup.scale.x = scale_x;
            ir.bones[2].setup.position.y = 30.0;
            let pose = SkeletonPose::new(Arc::new(ir));
            let tip = end_effector(&pose);
            assert!((tip - target).length() < 0.5, "scale {scale_x}: tip {tip:?} should reach {target:?}");
        }
    }

    #[test]
    fn two_bone_ik_puts_a_child_offset_only_sideways_on_a_non_uniform_parent() {
        // With its Y taken as zero the child sits on the parent's origin, so
        // there is no limb to bend and the solver leaves by its short exit.
        let mut ir = (**two_bone_ik(Vec2::new(90.0, 70.0), true).ir()).clone();
        ir.bones[1].setup.scale.x = 0.9;
        ir.bones[2].setup.position = Vec2::new(0.0, 30.0);
        let pose = SkeletonPose::new(Arc::new(ir));
        let (parent, child) = (pose.bones[1].world.translation(), pose.bones[2].world.translation());
        assert!((child - parent).length() < 1e-3, "child {child:?} should sit on its parent {parent:?}");
    }

    #[test]
    fn ik_propagates_to_descendants_of_the_chain() {
        let target = Vec2::new(0.0, 200.0);
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("upper", Some(0), BoneLocal::default(), 100.0),
                bone("lower", Some(1), at(100.0, 0.0), 100.0),
                bone("hand", Some(2), at(100.0, 0.0), 0.0),
                bone("target", Some(0), at(target.x, target.y), 0.0),
            ],
            ..Default::default()
        };
        ir.ik_constraints.push(IkConstraint {
            name: "ik".into(),
            order: 0,
            skin_required: false,
            bones: vec![BoneId(1), BoneId(2)],
            target: BoneId(4),
            mix: 1.0,
            softness: 0.0,
            bend_positive: true,
            compress: false,
            stretch: false,
            uniform: false,
            stretch_zeroes_child_y: false,
        });
        ir.rebuild_derived();
        let pose = SkeletonPose::new(Arc::new(ir));
        let hand = pose.bones[3].world.translation();
        assert!((hand - target).length() < 0.5, "the hand bone should follow the chain, got {hand:?}");
    }

    #[test]
    fn attachments_resolve_from_the_setup_pose() {
        use a2d_core::ir::spine::{Attachment, AttachmentKind, PointAttachment, Skin, SkinEntry};
        let mut ir = SpineIr {
            bones: vec![bone("root", None, BoneLocal::default(), 0.0)],
            slots: vec![Slot { setup_attachment: Some("shirt".into()), ..Slot::new("body", BoneId(0)) }],
            skins: vec![Skin::new("default")],
            attachments: vec![Attachment {
                name: "shirt".into(),
                kind: AttachmentKind::Point(PointAttachment {
                    position: Vec2::ZERO,
                    rotation: 0.0,
                    color: Rgba::WHITE,
                }),
            }],
            ..Default::default()
        };
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "shirt".into(), attachment: AttachmentId(0) });
        ir.rebuild_derived();
        let mut pose = SkeletonPose::new(Arc::new(ir));
        assert_eq!(pose.slots[0].attachment, Some(AttachmentId(0)));

        pose.set_slot_attachment(SlotId(0), None);
        assert_eq!(pose.slots[0].attachment, None);
        pose.set_slot_attachment(SlotId(0), Some("shirt"));
        assert_eq!(pose.slots[0].attachment, Some(AttachmentId(0)));
        pose.set_slot_attachment(SlotId(0), Some("nonexistent"));
        assert_eq!(pose.slots[0].attachment, None);
    }

    #[test]
    fn reset_restores_the_setup_pose_after_mutation() {
        let ir = chain_ir(vec![bone("root", None, at(1.0, 2.0), 0.0)]);
        let mut pose = SkeletonPose::new(ir);
        pose.bones[0].local.rotation = 45.0;
        pose.reset_to_setup();
        assert_eq!(pose.bones[0].local.rotation, 0.0);
        assert_eq!(pose.bones[0].local.position, Vec2::new(1.0, 2.0));
    }

    // ------------------------------------------------------- path constraints
    //
    // A straight path is the fixture of choice: its arc length is exactly the
    // distance between its ends, so where each bone should land can be worked
    // out by hand instead of copied from a reference run. The control-point
    // layout -- anchors at vertices 1, 4, 7, ... with the first and last
    // vertices as unused handles -- is inferred from the two places the
    // reference runtime indexes into it, and is what the §11 cross-check
    // against the official runtime would confirm.

    /// A straight horizontal path from `(0, 0)` to `(length, 0)` as one cubic,
    /// with handles placed so the parameterisation is uniform.
    fn straight_path(length: f32) -> Vec<Vec2> {
        vec![
            Vec2::new(-1.0, 0.0),               // leading handle, unused
            Vec2::new(0.0, 0.0),                // anchor: the start
            Vec2::new(length / 3.0, 0.0),       // handle
            Vec2::new(length * 2.0 / 3.0, 0.0), // handle
            Vec2::new(length, 0.0),             // anchor: the end
            Vec2::new(length + 1.0, 0.0),       // trailing handle, unused
        ]
    }

    struct Pc {
        vertices: Vec<Vec2>,
        closed: bool,
        constant_speed: bool,
        lengths: Vec<f32>,
        bones: usize,
        bone_length: f32,
        position: f32,
        spacing: f32,
        position_mode: PathPositionMode,
        spacing_mode: PathSpacingMode,
        rotate_mode: PathRotateMode,
        offset_rotation: f32,
        mix: f32,
    }

    impl Pc {
        fn new(bones: usize) -> Self {
            Pc {
                vertices: straight_path(100.0),
                closed: false,
                constant_speed: true,
                lengths: Vec::new(),
                bones,
                bone_length: 10.0,
                position: 0.0,
                spacing: 10.0,
                position_mode: PathPositionMode::Fixed,
                spacing_mode: PathSpacingMode::Fixed,
                rotate_mode: PathRotateMode::Tangent,
                offset_rotation: 0.0,
                mix: 1.0,
            }
        }

        /// Bone 0 carries the path slot; the constrained bones follow it.
        fn pose(self) -> SkeletonPose {
            let mut ir = self.ir();
            ir.rebuild_derived();
            SkeletonPose::new(Arc::new(ir))
        }

        /// The same skeleton before the derived tables are built, for tests that
        /// add constraints of their own.
        fn ir(self) -> SpineIr {
            let mut bones = vec![bone("root", None, BoneLocal::default(), 0.0)];
            for i in 0..self.bones {
                bones.push(bone(&format!("b{i}"), Some(0), BoneLocal::default(), self.bone_length));
            }
            let count = self.vertices.len();
            let mut ir = SpineIr {
                bones,
                slots: vec![Slot { setup_attachment: Some("route".into()), ..Slot::new("route", BoneId(0)) }],
                attachments: vec![Attachment {
                    name: "route".into(),
                    kind: AttachmentKind::Path(PathAttachment {
                        closed: self.closed,
                        constant_speed: self.constant_speed,
                        lengths: self.lengths.clone(),
                        vertices: VertexData::Rigid(self.vertices.clone()),
                        color: Rgba::WHITE,
                    }),
                }],
                skins: vec![Skin::new("default")],
                ..Default::default()
            };
            let _ = count;
            ir.skins[0].entries.push(SkinEntry {
                slot: SlotId(0),
                name: "route".into(),
                attachment: a2d_core::ir::ids::AttachmentId(0),
            });
            ir.path_constraints.push(PathConstraint {
                name: "pc".into(),
                order: 0,
                skin_required: false,
                bones: (0..self.bones).map(|i| BoneId(i as u16 + 1)).collect(),
                target_slot: SlotId(0),
                position_mode: self.position_mode,
                spacing_mode: self.spacing_mode,
                rotate_mode: self.rotate_mode,
                offset_rotation: self.offset_rotation,
                position: self.position,
                spacing: self.spacing,
                mix_rotate: self.mix,
                mix_x: self.mix,
                mix_y: self.mix,
            });
            ir
        }
    }

    #[test]
    fn a_chain_is_laid_out_along_a_straight_path() {
        // Fixed spacing with unit bone scale means the gaps are the spacing
        // outright: bones land at 0, 10, 20 along a 100-unit path.
        let mut pc = Pc::new(3);
        pc.spacing = 10.0;
        let pose = pc.pose();
        for (i, expected) in [0.0, 10.0, 20.0].into_iter().enumerate() {
            let p = pose.bones[i + 1].world.translation();
            assert_close(p.x, expected, &format!("bone {i} x"));
            assert_close(p.y, 0.0, &format!("bone {i} y"));
        }
    }

    #[test]
    fn the_position_offsets_the_whole_chain() {
        let mut pc = Pc::new(2);
        pc.position = 25.0;
        pc.spacing = 10.0;
        let pose = pc.pose();
        assert_close(pose.bones[1].world.translation().x, 25.0, "first");
        assert_close(pose.bones[2].world.translation().x, 35.0, "second");
    }

    #[test]
    fn percent_position_is_a_fraction_of_the_path() {
        let mut pc = Pc::new(1);
        pc.position_mode = PathPositionMode::Percent;
        pc.position = 0.25;
        let pose = pc.pose();
        assert_close(pose.bones[1].world.translation().x, 25.0, "quarter of the way");
    }

    #[test]
    fn percent_spacing_is_a_fraction_of_the_path() {
        let mut pc = Pc::new(2);
        pc.spacing_mode = PathSpacingMode::Percent;
        pc.spacing = 0.2;
        let pose = pc.pose();
        assert_close(pose.bones[1].world.translation().x, 0.0, "first");
        assert_close(pose.bones[2].world.translation().x, 20.0, "a fifth of 100");
    }

    #[test]
    fn length_spacing_adds_the_bone_length_to_the_gap() {
        // Length mode places bones a bone-length plus the spacing apart, which
        // is what keeps a chain of bones touching end to end.
        let mut pc = Pc::new(2);
        pc.spacing_mode = PathSpacingMode::Length;
        pc.bone_length = 10.0;
        pc.spacing = 5.0;
        let pose = pc.pose();
        assert_close(pose.bones[2].world.translation().x, 15.0, "length plus spacing");
    }

    #[test]
    fn tangent_mode_points_every_bone_along_the_path() {
        let mut pc = Pc::new(2);
        pc.rotate_mode = PathRotateMode::Tangent;
        pc.vertices = straight_path(100.0).into_iter().map(|v| Vec2::new(v.y, v.x)).collect();
        let pose = pc.pose();
        // The path now runs straight up, so the bones should too.
        for bone in &pose.bones[1..=2] {
            assert_close(bone.world.rotation_x_rad().to_degrees(), 90.0, "points up");
        }
    }

    #[test]
    fn a_zero_mix_leaves_the_chain_where_it_was() {
        let mut pc = Pc::new(2);
        pc.position = 50.0;
        pc.mix = 0.0;
        let pose = pc.pose();
        assert_close(pose.bones[1].world.translation().x, 0.0, "untouched");
        assert_close(pose.bones[2].world.translation().x, 0.0, "untouched");
    }

    #[test]
    fn half_a_translation_mix_lands_half_way_there() {
        let mut pc = Pc::new(1);
        pc.position = 40.0;
        pc.mix = 0.5;
        let pose = pc.pose();
        // From 0 towards 40, half way.
        assert_close(pose.bones[1].world.translation().x, 20.0, "half way");
    }

    #[test]
    fn running_off_the_end_continues_in_a_straight_line() {
        // An open path must extrapolate rather than pile bones up on the last
        // control point, or a chain longer than its path collapses.
        let mut pc = Pc::new(2);
        pc.position = 95.0;
        pc.spacing = 20.0;
        let pose = pc.pose();
        assert_close(pose.bones[1].world.translation().x, 95.0, "still on the path");
        assert_close(pose.bones[2].world.translation().x, 115.0, "past the end");
    }

    #[test]
    fn a_negative_position_extrapolates_backwards() {
        let mut pc = Pc::new(1);
        pc.position = -15.0;
        let pose = pc.pose();
        assert_close(pose.bones[1].world.translation().x, -15.0, "before the start");
    }

    #[test]
    fn a_chain_without_gaps_follows_the_path_instead_of_turning_back() {
        for spacing in [0.0, -5.0] {
            let pc =
                Pc { rotate_mode: PathRotateMode::Chain, position: 20.0, spacing, bone_length: 30.0, ..Pc::new(3) };
            // Each tip lies ahead of where the next bone is sampled.
            for bone in &pc.pose().bones[1..] {
                assert_close(bone.world.a, 1.0, "along the path");
            }
        }
    }

    #[test]
    fn a_corner_belongs_to_the_curve_before_it() {
        // 30 to the right, 30 up, 30 to the right again.
        let corners = [(0.0, 0.0), (30.0, 0.0), (30.0, 30.0), (60.0, 30.0)].map(|(x, y)| Vec2::new(x, y));
        let mut world = vec![corners[0]];
        for pair in corners.windows(2) {
            let step = (pair[1] - pair[0]) * (1.0 / 3.0);
            world.extend([pair[0], pair[0] + step, pair[1] - step]);
        }
        world.extend([corners[3]; 2]);
        let angle = |path: &PathGeometry, distance| path.sample(distance).expect("on the path").angle.to_degrees();
        for lengths in [&[][..], &[30.0, 60.0, 90.0]] {
            let path = PathGeometry::measure(&world, false, lengths.is_empty(), lengths);
            let angles = [0.0, 30.0, 30.1, 60.0, 60.1, 90.0].map(|d| angle(&path, d).round());
            assert_eq!(angles, [0.0, 0.0, 90.0, 90.0, 0.0, 0.0], "{lengths:?}");
        }
    }

    #[test]
    fn around_a_corner_a_chain_aims_at_the_next_bone_or_along_the_path_there() {
        let turned = |position, spacing| {
            let (rotate_mode, vertices) = (PathRotateMode::Chain, square_path(100.0));
            let pc = Pc { rotate_mode, vertices, closed: true, position, spacing, ..Pc::new(1) };
            let world = pc.pose().bones[1].world;
            world.c.atan2(world.a).to_degrees()
        };
        // From ten before the corner to ten after it.
        assert_close(turned(90.0, 20.0), 45.0, "towards the next");
        // The other way round: along the edge before the corner.
        assert_close(turned(110.0, -20.0), 0.0, "along the path at the next");
    }

    #[test]
    fn a_closed_path_wraps_instead_of_extrapolating() {
        // Four cubics round a square, 100 a side: the corners are the anchors.
        let mut pc = Pc::new(1);
        pc.closed = true;
        pc.vertices = square_path(100.0);
        pc.position = 410.0; // once round (400) plus 10
        let pose = pc.pose();
        let p = pose.bones[1].world.translation();
        assert_close(p.x, 10.0, "wrapped x");
        assert_close(p.y, 0.0, "wrapped y");
    }

    /// A closed square path, side `side`, anticlockwise from the origin.
    ///
    /// Closed layout, for four segments: anchors at 1, 4, 7, 10, and the
    /// wrapping segment is `[10, 11, 0, 1]` -- so its two handles sit at
    /// opposite ends of the array. Handles lie on the edges, keeping each side
    /// straight and every side exactly `side` long.
    fn square_path(side: f32) -> Vec<Vec2> {
        let a = [Vec2::ZERO, Vec2::new(side, 0.0), Vec2::new(side, side), Vec2::new(0.0, side)];
        vec![
            lerp_vec(a[3], a[0], 2.0 / 3.0), // second handle of the wrapping segment
            a[0],
            lerp_vec(a[0], a[1], 1.0 / 3.0),
            lerp_vec(a[0], a[1], 2.0 / 3.0),
            a[1],
            lerp_vec(a[1], a[2], 1.0 / 3.0),
            lerp_vec(a[1], a[2], 2.0 / 3.0),
            a[2],
            lerp_vec(a[2], a[3], 1.0 / 3.0),
            lerp_vec(a[2], a[3], 2.0 / 3.0),
            a[3],
            lerp_vec(a[3], a[0], 1.0 / 3.0), // first handle of the wrapping segment
        ]
    }

    fn lerp_vec(a: Vec2, b: Vec2, t: f32) -> Vec2 {
        a + (b - a) * t
    }

    #[test]
    fn a_path_with_too_few_points_is_reported_rather_than_guessed() {
        let mut pc = Pc::new(1);
        pc.vertices = vec![Vec2::ZERO, Vec2::new(1.0, 0.0)];
        let pose = pc.pose();
        assert!(!pose.degradations().is_empty(), "a degenerate path should be reported");
    }

    #[test]
    fn a_slot_with_no_path_attached_is_not_an_error() {
        // A skin may leave the path off; the constraint then has nothing to do
        // and must not report a problem.
        let mut ir = SpineIr {
            bones: vec![bone("root", None, BoneLocal::default(), 0.0), bone("b", Some(0), at(5.0, 0.0), 10.0)],
            slots: vec![Slot::new("route", BoneId(0))],
            ..Default::default()
        };
        ir.path_constraints.push(PathConstraint {
            name: "pc".into(),
            order: 0,
            skin_required: false,
            bones: vec![BoneId(1)],
            target_slot: SlotId(0),
            position_mode: PathPositionMode::default(),
            spacing_mode: PathSpacingMode::default(),
            rotate_mode: PathRotateMode::default(),
            offset_rotation: 0.0,
            position: 0.0,
            spacing: 0.0,
            mix_rotate: 1.0,
            mix_x: 1.0,
            mix_y: 1.0,
        });
        ir.rebuild_derived();
        let pose = SkeletonPose::new(Arc::new(ir));
        assert!(pose.degradations().is_empty(), "{:?}", pose.degradations());
        // The bone keeps its own placement.
        assert_close(pose.bones[1].world.translation().x, 5.0, "left alone");
    }

    #[test]
    fn an_authored_length_is_used_when_the_path_is_not_constant_speed() {
        // The authored cumulative length stands in for measuring, so a path
        // declaring itself 200 long puts the half-way bone at parameter 0.5.
        let mut pc = Pc::new(1);
        pc.constant_speed = false;
        pc.lengths = vec![200.0];
        pc.position = 100.0;
        let pose = pc.pose();
        assert_close(pose.bones[1].world.translation().x, 50.0, "half the curve, not half the geometry");
    }

    /// Where the bones after the root lie along the straight path, by the older
    /// and by the later rules.
    fn by_rules(pc: impl Fn() -> Pc) -> [Vec<f32>; 2] {
        [false, true].map(|keeps_constrained| {
            let pose = built(SpineIr { keeps_constrained, ..pc().ir() });
            pose.bones[1..].iter().map(|b| b.world.translation().x).collect()
        })
    }

    #[test]
    fn by_the_older_rules_a_fixed_position_stretches_with_the_path() {
        let at = |constant_speed, lengths: &[f32]| {
            by_rules(|| Pc { constant_speed, lengths: lengths.to_vec(), position: 25.0, ..Pc::new(1) })
        };
        // 100 long where 50 were authored. The second entry belongs to the curve
        // that would close the path.
        assert_eq!(at(true, &[50.0, 400.0]), [[50.0], [25.0]]);
        // Nothing to compare with.
        for lengths in [&[0.0, 0.0][..], &[-5.0, 0.0], &[1e-39, 0.0], &[f32::NAN, 0.0], &[]] {
            assert_eq!(at(true, lengths), [[25.0], [25.0]]);
        }
        // Walked by its authored length, so a stretch would count twice.
        assert_eq!(at(false, &[50.0, 400.0]), [[50.0], [50.0]]);
        // A damaged file's: the start of the path, not a place that is no number.
        assert_eq!(at(false, &[f32::INFINITY, 1.0]), [[0.0], [0.0]]);
        // 400 long where 200 were authored, which a closed path's last entry says.
        let closed = by_rules(|| Pc {
            vertices: square_path(100.0),
            closed: true,
            lengths: vec![10.0, 20.0, 30.0, 200.0],
            position: 25.0,
            ..Pc::new(1)
        });
        assert_close(closed[0][0], 50.0, "older rules");
        assert_close(closed[1][0], 25.0, "later rules");
        // Shrunk to a point, which the bone stays on.
        let mut ir = Pc { lengths: vec![50.0], position: 25.0, ..Pc::new(1) }.ir();
        ir.bones[0].setup.scale = Vec2::ZERO;
        ir.bones[1].parent = None;
        assert_eq!(built(ir).bones[1].world.translation(), Vec2::ZERO);
    }

    #[test]
    fn by_the_older_rules_a_bone_without_length_leaves_no_gap() {
        let at = |spacing_mode, rotate_mode, spacing| {
            by_rules(|| Pc { spacing_mode, rotate_mode, spacing, bone_length: 0.0, ..Pc::new(2) })
        };
        let (tangent, scaled) = (PathRotateMode::Tangent, PathRotateMode::ChainScale);
        assert_eq!(at(PathSpacingMode::Fixed, tangent, 10.0), [[0.0, 0.0], [0.0, 10.0]]);
        assert_eq!(at(PathSpacingMode::Length, tangent, 10.0), [[0.0, 0.0], [0.0, 10.0]]);
        // A share of the path asks for no bone length, except where bones are scaled.
        assert_eq!(at(PathSpacingMode::Percent, tangent, 0.25), [[0.0, 25.0], [0.0, 25.0]]);
        assert_eq!(at(PathSpacingMode::Percent, scaled, 0.25), [[0.0, 0.0], [0.0, 25.0]]);
    }

    // ---------------------------------------------------- constraint update order
    //
    // After a constraint only the descendants of the bones it constrains are
    // recomputed. Bones an earlier constraint placed, and that lie elsewhere in
    // the hierarchy, must keep their result however high their index is.

    fn world_tc(order: u32, bones: &[u16], target: u16, local: bool) -> TransformConstraint {
        TransformConstraint {
            name: format!("tc{order}"),
            order,
            skin_required: false,
            bones: bones.iter().copied().map(BoneId).collect(),
            target: BoneId(target),
            offset_rotation: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            offset_scale_x: 0.0,
            offset_scale_y: 0.0,
            offset_shear_y: 0.0,
            mix_rotate: 1.0,
            mix_x: 1.0,
            mix_y: 1.0,
            mix_scale_x: 0.0,
            mix_scale_y: 0.0,
            mix_shear_y: 0.0,
            relative: false,
            local,
            shortest_turn: true,
        }
    }

    fn ik_for(order: u32, bone: u16, target: u16) -> IkConstraint {
        IkConstraint {
            name: format!("ik{order}"),
            order,
            skin_required: false,
            bones: vec![BoneId(bone)],
            target: BoneId(target),
            mix: 1.0,
            softness: 0.0,
            bend_positive: true,
            compress: false,
            stretch: false,
            uniform: false,
            stretch_zeroes_child_y: false,
        }
    }

    fn built(mut ir: SpineIr) -> SkeletonPose {
        ir.rebuild_derived();
        SkeletonPose::new(Arc::new(ir))
    }

    fn world_at(pose: &SkeletonPose, bone: usize) -> Vec2 {
        pose.bones[bone].world.translation()
    }

    // ---------------------------------------------------- skin constraints

    /// Bone 3 is moved by a constraint of `kind` that the "on" skin lists, after
    /// an always-on constraint has placed its child, bone 4, on bone 1.
    fn skin_only(kind: ConstraintKind) -> SpineIr {
        let mut ir = Pc::new(0).ir();
        ir.bones.extend([
            bone("first_target", Some(0), at(50.0, 20.0), 0.0),
            bone("target", Some(0), at(0.0, 100.0), 0.0),
            bone("moved", Some(0), at(0.0, 30.0), 100.0),
            bone("child", Some(3), at(10.0, 0.0), 0.0),
        ]);
        ir.transform_constraints.push(world_tc(0, &[4], 1, false));
        match kind {
            ConstraintKind::Path => {
                let path = &mut ir.path_constraints[0];
                (path.order, path.bones, path.skin_required) = (1, vec![BoneId(3)], true);
            }
            _ => ir.path_constraints.clear(),
        }
        match kind {
            ConstraintKind::Ik => {
                ir.ik_constraints.push(IkConstraint { skin_required: true, ..ik_for(1, 3, 2) });
            }
            ConstraintKind::Transform => {
                let tc = TransformConstraint { skin_required: true, ..world_tc(1, &[3], 2, false) };
                ir.transform_constraints.push(tc);
            }
            _ => {}
        }
        let index = u16::from(kind == ConstraintKind::Transform);
        let mut on = Skin::new("on");
        on.constraints = vec![(kind, 99), (kind, index)];
        ir.skins.push(on);
        ir
    }

    const KINDS: [ConstraintKind; 3] = [ConstraintKind::Ik, ConstraintKind::Transform, ConstraintKind::Path];

    /// Where the moved bone's child is, with `skin` set.
    fn child_in(pose: &mut SkeletonPose, skin: u16) -> Vec2 {
        pose.set_skin(SkinId(skin));
        pose.reset_to_setup();
        pose.update_world_transforms();
        world_at(pose, 4)
    }

    #[test]
    fn a_skin_constraint_acts_only_with_a_skin_that_lists_it() {
        // Left out, it does not update the bones below it either: the child
        // stays where the earlier constraint put it.
        let placed = Vec2::new(50.0, 20.0);
        let moved = [Vec2::new(0.0, 40.0), Vec2::new(10.0, 100.0), Vec2::new(10.0, 0.0)];
        for (kind, moved) in KINDS.into_iter().zip(moved) {
            let mut pose = built(skin_only(kind));
            for (skin, want) in [(0, placed), (1, moved), (0, placed), (1, moved)] {
                let got = child_in(&mut pose, skin);
                assert!((got - want).length() < 1e-3, "{kind:?}, skin {skin}: {got:?}");
            }
        }
    }

    #[test]
    fn a_skin_constraint_that_no_skin_lists_never_acts() {
        for kind in KINDS {
            let mut ir = skin_only(kind);
            // Another kind under the same numbers is not this one.
            ir.skins[1].constraints = vec![(ConstraintKind::Physics, 0), (ConstraintKind::Physics, 1)];
            assert!((child_in(&mut built(ir), 1) - Vec2::new(50.0, 20.0)).length() < 1e-3, "{kind:?}");
        }
    }

    #[test]
    fn a_constraint_with_an_inactive_target_bone_does_not_act() {
        for kind in KINDS {
            let mut ir = skin_only(kind);
            ir.ik_constraints.iter_mut().for_each(|c| c.skin_required = false);
            ir.transform_constraints.iter_mut().for_each(|c| c.skin_required = false);
            ir.path_constraints.iter_mut().for_each(|c| c.skin_required = false);
            // The path slot is on the root, the others aim at bone 2.
            let target: u16 = if kind == ConstraintKind::Path { 0 } else { 2 };
            ir.bones[usize::from(target)].skin_required = true;
            // Without the root nothing else may be listed, as that would switch it on.
            if target == 0 {
                ir.transform_constraints.clear();
            }
            ir.skins[1].bones = vec![BoneId(target)];
            let mut pose = built(ir);
            let untouched = if target == 0 { Vec2::new(10.0, 30.0) } else { Vec2::new(50.0, 20.0) };
            assert!((child_in(&mut pose, 0) - untouched).length() < 1e-3, "{kind:?} off");
            assert!((child_in(&mut pose, 1) - untouched).length() > 1.0, "{kind:?} on");
        }
    }

    #[test]
    fn an_earlier_world_transform_constraint_survives_a_later_one_on_a_lower_bone() {
        // 0 root, 1 target of the second constraint, 2 its constrained bone
        // (low index), 3 target of the first, 4 its constrained bone (high
        // index), 5 child of 4. The second constraint runs last and touches
        // nothing below bone 2, so bones 4 and 5 stay where the first put them.
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("t2", Some(0), at(7.0, 7.0), 0.0),
                bone("low", Some(0), at(0.0, 10.0), 0.0),
                bone("t1", Some(0), at(50.0, 20.0), 0.0),
                bone("hi", Some(0), at(0.0, 0.0), 0.0),
                bone("hi_child", Some(4), at(10.0, 0.0), 0.0),
            ],
            ..Default::default()
        };
        ir.transform_constraints.push(world_tc(0, &[4], 3, false));
        ir.transform_constraints.push(world_tc(1, &[2], 1, false));
        let pose = built(ir);
        assert_close(world_at(&pose, 2).x, 7.0, "low x");
        assert_close(world_at(&pose, 2).y, 7.0, "low y");
        assert_close(world_at(&pose, 4).x, 50.0, "hi x");
        assert_close(world_at(&pose, 4).y, 20.0, "hi y");
        // The first constraint's own descendant update carried the child.
        assert_close(world_at(&pose, 5).x, 60.0, "child x");
        assert_close(world_at(&pose, 5).y, 20.0, "child y");
    }

    #[test]
    fn an_earlier_path_constraint_survives_a_later_transform_constraint_on_a_lower_bone() {
        // Bones 2 and 3 ride the path (at x = 0 and 10); bone 1 sits below them
        // in index order and is pulled to the root by a later constraint.
        let mut ir = Pc::new(3).ir();
        ir.bones[1].setup = at(0.0, 30.0);
        ir.path_constraints[0].bones = vec![BoneId(2), BoneId(3)];
        ir.transform_constraints.push(world_tc(1, &[1], 0, false));
        let pose = built(ir);
        assert_close(world_at(&pose, 1).y, 0.0, "constrained bone pulled to the root");
        assert_close(world_at(&pose, 2).x, 0.0, "first path bone");
        assert_close(world_at(&pose, 3).x, 10.0, "second path bone");
        assert_close(world_at(&pose, 3).y, 0.0, "second path bone y");
    }

    #[test]
    fn a_child_listed_before_its_parent_keeps_its_offset_from_where_that_was() {
        // Bone 3 is a child of bone 2 and comes first in each list, and a later
        // IK recomposes it from its own local transform.
        let listed = |mut ir: SpineIr, keeps_constrained| {
            ir.bones[3].parent = Some(BoneId(2));
            ir.ik_constraints.push(ik_for(1, 3, 0));
            world_at(&built(SpineIr { keeps_constrained, ..ir }), 3)
        };
        // The path puts bone 3 at x = 0 and then bone 2, from (0, 30), at x = 10.
        let mut on_path = Pc::new(3).ir();
        on_path.bones[2].setup = at(0.0, 30.0);
        on_path.path_constraints[0].bones = vec![BoneId(3), BoneId(2)];
        assert!((listed(on_path.clone(), true) - Vec2::new(10.0, -30.0)).length() < 1e-3);
        assert!(listed(on_path.clone(), false).length() < 1e-3);
        // A relative constraint moves each of them by 100.
        let mut moved = on_path;
        moved.path_constraints.clear();
        moved.bones[2].setup = BoneLocal::default();
        moved.bones[3].setup = at(10.0, 0.0);
        let tc = TransformConstraint { relative: true, offset_x: 100.0, ..world_tc(0, &[3, 2], 0, false) };
        moved.transform_constraints.push(tc);
        assert!((listed(moved.clone(), true) - Vec2::new(210.0, 0.0)).length() < 1e-3);
        assert!((listed(moved, false) - Vec2::new(110.0, 0.0)).length() < 1e-3);
    }

    #[test]
    fn the_plan_covers_every_descendant_of_a_later_constraints_bone() {
        // Guards the plan's coverage (this also held before the fix; it is not
        // the regression test for it).
        // 0 root, 1 target of the first constraint, 2 target of the second at
        // (0, 100), 3 the later constraint's bone, 4 its child, constrained by
        // the first constraint, 5 a child of 4.
        // The second constraint moves bone 3, so everything below it is
        // recomposed from its own pose: bone 5 follows, and bone 4 loses the
        // placement the first constraint gave it, as in the reference runtime
        // up to 3.8, whose update cache re-updates descendants from the
        // animated pose. From 4.0 it keeps (50, 20) from its parent.
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("t1", Some(0), at(50.0, 20.0), 0.0),
                bone("t2", Some(0), at(0.0, 100.0), 0.0),
                bone("anc", Some(0), at(0.0, 0.0), 0.0),
                bone("mid", Some(3), at(0.0, 0.0), 0.0),
                bone("leaf", Some(4), at(10.0, 0.0), 0.0),
            ],
            ..Default::default()
        };
        ir.transform_constraints.push(world_tc(0, &[4], 1, false));
        ir.transform_constraints.push(world_tc(1, &[3], 2, false));
        let kept = built(SpineIr { keeps_constrained: true, ..ir.clone() });
        assert!((world_at(&kept, 4) - Vec2::new(50.0, 120.0)).length() < 1e-3, "mid keeps its placement");
        assert!((world_at(&kept, 5) - Vec2::new(60.0, 120.0)).length() < 1e-3, "and the leaf follows it");
        let pose = built(ir);
        assert_close(world_at(&pose, 3).y, 100.0, "ancestor");
        assert_close(world_at(&pose, 4).x, 0.0, "mid is below the ancestor again");
        assert_close(world_at(&pose, 4).y, 100.0, "mid y");
        assert_close(world_at(&pose, 5).x, 10.0, "leaf follows");
        assert_close(world_at(&pose, 5).y, 100.0, "leaf y");
    }

    #[test]
    fn the_plan_of_a_local_mode_constraint_includes_its_own_bone_and_children() {
        // Guards the plan's coverage (this also held before the fix; it is not
        // the regression test for it).
        // The local constraint (order 0) sets bone 3's local rotation to 30
        // and its position to the target's (the origin). A later constraint on
        // the lower bone 2 must neither undo that nor skip the child.
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("t", Some(0), BoneLocal { rotation: 30.0, ..BoneLocal::default() }, 0.0),
                bone("low", Some(0), at(0.0, 10.0), 0.0),
                bone("local", Some(0), at(5.0, 5.0), 0.0),
                bone("child", Some(3), at(10.0, 0.0), 0.0),
            ],
            ..Default::default()
        };
        ir.transform_constraints.push(world_tc(0, &[3], 1, true));
        ir.transform_constraints.push(world_tc(1, &[2], 0, false));
        let pose = built(ir);
        assert_close(pose.bones[3].world.rotation_x_rad().to_degrees(), 30.0, "rotation");
        assert_close(world_at(&pose, 3).x, 0.0, "x");
        assert_close(world_at(&pose, 4).x, 10.0 * 30f32.to_radians().cos(), "child x");
        assert_close(world_at(&pose, 4).y, 10.0 * 30f32.to_radians().sin(), "child y");
    }

    #[test]
    fn the_plan_leaves_an_ik_result_alone_when_a_later_constraint_is_unrelated() {
        // Guards the plan's coverage (this also held before the fix: IK writes
        // local, so the old blanket recompute reproduced it).
        // 0 root, 1 target of the transform constraint, 2 its bone, 3 the IK
        // bone (length 100, pointed at (0, 50)), 4 the IK target, 5 child of 3.
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("t", Some(0), at(5.0, 5.0), 0.0),
                bone("low", Some(0), at(0.0, 10.0), 0.0),
                bone("arm", Some(0), BoneLocal::default(), 100.0),
                bone("aim", Some(0), at(0.0, 50.0), 0.0),
                bone("hand", Some(3), at(100.0, 0.0), 0.0),
            ],
            ..Default::default()
        };
        ir.ik_constraints.push(ik_for(0, 3, 4));
        ir.transform_constraints.push(world_tc(1, &[2], 1, false));
        let pose = built(ir);
        assert_close(pose.bones[3].world.rotation_x_rad().to_degrees(), 90.0, "arm still aimed");
        assert_close(world_at(&pose, 5).x, 0.0, "hand x");
        assert_close(world_at(&pose, 5).y, 100.0, "hand y");
        assert_close(world_at(&pose, 2).x, 5.0, "the later constraint did apply");
    }

    #[test]
    fn an_ik_result_is_lost_when_a_later_constraint_moves_an_ancestor() {
        // Matches the reference: the IK bone sits below a bone a later
        // constraint moves, so it is recomposed from its animated pose.
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("anc", Some(0), at(0.0, 0.0), 0.0),
                bone("arm", Some(1), BoneLocal::default(), 100.0),
                bone("aim", Some(0), at(0.0, 50.0), 0.0),
                bone("t", Some(0), at(0.0, 100.0), 0.0),
            ],
            ..Default::default()
        };
        ir.ik_constraints.push(ik_for(0, 2, 3));
        ir.transform_constraints.push(world_tc(1, &[1], 4, false));
        let pose = built(ir);
        assert_close(world_at(&pose, 2).y, 100.0, "arm rides its ancestor");
        assert_close(pose.bones[2].world.rotation_x_rad().to_degrees(), 0.0, "IK aim dropped");
    }

    #[test]
    fn a_two_bone_ik_on_a_root_bone_carries_the_child_with_it() {
        // The parent has no grandparent, so the solver falls back to aiming the
        // parent at the target. Bone 0 (root) turns to point at (0, 100), and
        // its child, 100 along its axis, must follow to (0, 100) rather than
        // stay at (100, 0).
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 100.0),
                bone("child", Some(0), at(100.0, 0.0), 50.0),
                bone("aim", None, at(0.0, 100.0), 0.0),
            ],
            ..Default::default()
        };
        let mut ik = ik_for(0, 0, 2);
        ik.bones = vec![BoneId(0), BoneId(1)];
        ir.ik_constraints.push(ik);
        let pose = built(ir);
        assert_close(pose.bones[0].world.rotation_x_rad().to_degrees(), 90.0, "parent aimed");
        assert_close(world_at(&pose, 1).x, 0.0, "child x");
        assert_close(world_at(&pose, 1).y, 100.0, "child y");
    }

    #[test]
    fn evaluating_twice_gives_the_same_pose() {
        // The animated snapshot must not leak from one evaluation into the next.
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("anc", Some(0), at(0.0, 0.0), 0.0),
                bone("arm", Some(1), BoneLocal::default(), 100.0),
                bone("aim", Some(0), at(0.0, 50.0), 0.0),
                bone("t", Some(0), at(0.0, 100.0), 0.0),
            ],
            ..Default::default()
        };
        ir.ik_constraints.push(ik_for(0, 2, 3));
        ir.transform_constraints.push(world_tc(1, &[1], 4, false));
        let mut pose = built(ir);
        let first = pose.bones.clone();
        pose.reset_to_setup();
        pose.update_world_transforms();
        assert_eq!(first, pose.bones);
    }

    // ------------------------------------------- applied transform (world modes)

    const INHERITS: [TransformInherit; 5] = [
        TransformInherit::Normal,
        TransformInherit::OnlyTranslation,
        TransformInherit::NoRotationOrReflection,
        TransformInherit::NoScale,
        TransformInherit::NoScaleOrReflection,
    ];

    fn random_local(rng: &mut crate::idle::Rng) -> BoneLocal {
        let scale = |rng: &mut crate::idle::Rng| {
            let m = rng.range(0.5, 2.0);
            if rng.unit() < 0.3 {
                -m
            } else {
                m
            }
        };
        BoneLocal {
            position: Vec2::new(rng.range(-80.0, 80.0), rng.range(-80.0, 80.0)),
            rotation: rng.range(-180.0, 180.0),
            scale: Vec2::new(scale(rng), scale(rng)),
            shear: Vec2::new(rng.range(-40.0, 40.0), rng.range(-40.0, 40.0)),
        }
    }

    fn assert_affine_close(a: Affine2, b: Affine2, what: &str) {
        // The 2x2 part and the translation get their own tolerances, so large
        // translations do not loosen the matrix check.
        let lin = [a.a, a.b, a.c, a.d, b.a, b.b, b.c, b.d];
        let eps_lin = 2e-4 * (1.0 + lin.iter().fold(0.0f32, |x, v| x.max(v.abs())));
        let eps_t = 2e-4 * (1.0 + [a.tx, a.ty, b.tx, b.ty].iter().fold(0.0f32, |x, v| x.max(v.abs())));
        let ok = (a.a - b.a).abs() < eps_lin
            && (a.b - b.b).abs() < eps_lin
            && (a.c - b.c).abs() < eps_lin
            && (a.d - b.d).abs() < eps_lin
            && (a.tx - b.tx).abs() < eps_t
            && (a.ty - b.ty).abs() < eps_t;
        assert!(ok, "{what}: {a:?} != {b:?}");
    }

    #[test]
    fn local_from_world_round_trips_through_compose_world() {
        let mut rng = crate::idle::Rng::new(1234);
        for round in 0..300 {
            // Bone 0 is a root, bone 1 a child of it in each inherit mode; both
            // go through the same code, so a root case is checked every round.
            for inherit in INHERITS {
                let ir = chain_ir(vec![
                    bone("root", None, random_local(&mut rng), 0.0),
                    bone("child", Some(0), random_local(&mut rng), 0.0),
                ]);
                let mut pose = SkeletonPose::new(ir);
                // The mode in force, not the setup one, decides both directions.
                pose.bones[1].inherit = inherit;
                pose.position = Vec2::new(rng.range(-50.0, 50.0), rng.range(-50.0, 50.0));
                pose.scale = Vec2::new(rng.range(0.5, 2.0), rng.range(0.5, 2.0));
                if round % 3 == 1 {
                    pose.scale.x = -pose.scale.x;
                }
                if round % 3 == 2 {
                    pose.scale = Vec2::new(-pose.scale.x, -pose.scale.y);
                }
                for index in [0usize, 1] {
                    // A world matrix some constraint could plausibly have written.
                    pose.bones[0].local = random_local(&mut rng);
                    pose.update_bone_world(0);
                    let local = random_local(&mut rng);
                    pose.bones[index].local = local;
                    pose.update_bone_world(index);
                    let world = pose.bones[index].world;
                    // A stale local: the result must come from the world alone (for the NoScale
                    // modes that includes the rotation, which is re-derived, not kept).
                    pose.bones[index].local = random_local(&mut rng);
                    pose.local_from_world(index);
                    assert_eq!(pose.bones[index].world, world, "world is left as written");
                    let back = pose.compose_world(index, pose.bones[index].local);
                    assert_affine_close(back, world, &format!("{inherit:?} bone {index} round {round}"));
                    if index == 1
                        && matches!(inherit, TransformInherit::NoScale | TransformInherit::NoScaleOrReflection)
                    {
                        // The rotation carries the x axis, so shear x is left at
                        // 0; a negative scale x comes back as positive scale with
                        // the rotation turned 180 instead.
                        let sx = pose.bones[1].local.shear.x.abs();
                        assert!(sx < 1e-2, "{inherit:?} round {round}: shear x {sx}");
                    }
                }
            }
        }
    }

    /// A world-mode transform constraint (copy the target's position) followed
    /// by IK on the same bone. Bones: root, target T at (100,0), goal G at
    /// (100,50), constrained bone X at the origin.
    fn transform_then_ik(
        inherit: TransformInherit,
        ik_bones: &[u16],
        extra: Option<Bone>,
        root_rotation: f32,
    ) -> SkeletonPose {
        // T and G are placed so that their *world* positions are (100,0) and
        // (100,50) whatever the root's rotation.
        let (sin, cos) = (-root_rotation).to_radians().sin_cos();
        let under_root = |x: f32, y: f32| at(cos * x - sin * y, sin * x + cos * y);
        let mut bones = vec![
            bone("root", None, BoneLocal { rotation: root_rotation, ..BoneLocal::default() }, 0.0),
            bone("t", Some(0), under_root(100.0, 0.0), 0.0),
            bone("g", Some(0), under_root(100.0, 50.0), 0.0),
            Bone { inherit, ..bone("x", Some(0), BoneLocal::default(), 100.0) },
        ];
        bones.extend(extra);
        let mut ir = SpineIr { bones, ..Default::default() };
        ir.transform_constraints.push(TransformConstraint {
            name: "tc".into(),
            order: 0,
            skin_required: false,
            bones: vec![BoneId(3)],
            target: BoneId(1),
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
        ir.ik_constraints.push(IkConstraint {
            name: "ik".into(),
            order: 1,
            skin_required: false,
            bones: ik_bones.iter().map(|&b| BoneId(b)).collect(),
            target: BoneId(2),
            mix: 1.0,
            softness: 0.0,
            bend_positive: true,
            compress: false,
            stretch: false,
            uniform: false,
            stretch_zeroes_child_y: false,
        });
        ir.rebuild_derived();
        SkeletonPose::new(Arc::new(ir))
    }

    #[test]
    fn ik_keeps_the_position_a_world_transform_constraint_gave_the_bone() {
        let pose = transform_then_ik(TransformInherit::Normal, &[3], None, 0.0);
        let w = pose.bones[3].world;
        // Before the applied transform was recovered this was origin (0,0) and
        // about 26.57 degrees: the IK recomposed the stale local.
        assert_close(w.tx, 100.0, "x");
        assert_close(w.ty, 0.0, "y");
        assert_close(w.rotation_x_rad().to_degrees(), 90.0, "rotation");
    }

    #[test]
    fn ik_keeps_the_world_transform_constraint_for_a_no_rotation_bone() {
        // The root is turned 40 degrees so the parent-rotation fold of this
        // mode is part of the forward maths being inverted. The IK runs at half
        // mix: the derived rotation is 0 and the IK adds half of its 90 degree
        // turn, so 45. At mix 1 the IK would replace the rotation outright and
        // hide a wrong fold (off by 40, it would end at 25 or 65 here).
        let mut pose = transform_then_ik(TransformInherit::NoRotationOrReflection, &[3], None, 40.0);
        pose.reset_to_setup();
        pose.ik[0].mix = 0.5;
        pose.update_world_transforms();
        let w = pose.bones[3].world;
        assert_close(w.tx, 100.0, "x");
        assert_close(w.ty, 0.0, "y");
        assert_close(w.rotation_x_rad().to_degrees(), 45.0, "rotation");
    }

    #[test]
    fn two_bone_ik_keeps_a_parent_moved_by_a_world_transform_constraint() {
        let child = Bone::new("c", Some(BoneId(3)));
        let child = Bone { length: 100.0, setup: at(100.0, 0.0), ..child };
        let pose = transform_then_ik(TransformInherit::Normal, &[3, 4], Some(child), 0.0);
        let w = pose.bones[3].world;
        assert_close(w.tx, 100.0, "parent x");
        assert_close(w.ty, 0.0, "parent y");
        // Goal (100,50) is 50 from the moved parent, inside its 200 reach.
        let tip = pose.bones[4].world.transform_point(Vec2::new(100.0, 0.0));
        assert!((tip - Vec2::new(100.0, 50.0)).length() < 0.5, "tip {tip:?}");
    }

    #[test]
    fn a_world_constraint_with_every_mix_zero_leaves_local_bit_identical() {
        for relative in [false, true] {
            let mut tc = Tc::new(false, relative);
            tc.constrained = BoneLocal {
                position: Vec2::new(7.0, 8.0),
                rotation: 33.0,
                scale: Vec2::new(-1.3, 0.7),
                shear: Vec2::new(5.0, -9.0),
            };
            tc.mix = 0.0;
            let expected = tc.constrained;
            let pose = tc.pose();
            assert_eq!(pose.bones[2].local, expected);
        }
    }

    /// Constraint-order-0 world transform constraint (absolute unless
    /// `relative`) on `tc_bones`, then a 1-bone IK (order 1) on `ik_bone`
    /// aimed at `goal`. Offsets are applied in x only.
    fn world_tc_then_ik(
        bones: Vec<Bone>,
        tc_bones: &[u16],
        target: u16,
        relative: bool,
        offset_x: f32,
        ik_bone: u16,
        goal: u16,
    ) -> SkeletonPose {
        let mut ir = SpineIr { bones, ..Default::default() };
        ir.transform_constraints.push(TransformConstraint {
            name: "tc".into(),
            order: 0,
            skin_required: false,
            bones: tc_bones.iter().map(|&b| BoneId(b)).collect(),
            target: BoneId(target),
            offset_rotation: 0.0,
            offset_x,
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
            relative,
            local: false,
            shortest_turn: true,
        });
        ir.ik_constraints.push(IkConstraint {
            name: "ik".into(),
            order: 1,
            skin_required: false,
            bones: vec![BoneId(ik_bone)],
            target: BoneId(goal),
            mix: 1.0,
            softness: 0.0,
            bend_positive: true,
            compress: false,
            stretch: false,
            uniform: false,
            stretch_zeroes_child_y: false,
        });
        ir.rebuild_derived();
        SkeletonPose::new(Arc::new(ir))
    }

    #[test]
    fn a_constraint_listing_a_bone_and_its_parent_derives_after_both_moved() {
        // T (100,0); P at the origin; X child of P at (10,0). The constraint
        // lists [X, P]: X goes to (100,0), then P goes to (100,0) and carries X
        // with it unless X's local was derived afterwards. From 4.0 it is derived
        // per bone, against the unmoved P: X ends at (200,0), aiming at (100,50).
        let pose = world_tc_then_ik(
            vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("t", Some(0), at(100.0, 0.0), 0.0),
                bone("g", Some(0), at(100.0, 50.0), 0.0),
                bone("p", Some(0), BoneLocal::default(), 0.0),
                bone("x", Some(3), at(10.0, 0.0), 100.0),
            ],
            &[4, 3],
            1,
            false,
            0.0,
            4,
            2,
        );
        let w = pose.bones[4].world;
        assert_close(w.tx, 100.0, "x");
        assert_close(w.ty, 0.0, "y");
        assert_close(w.rotation_x_rad().to_degrees(), 90.0, "rotation");

        let w = built(SpineIr { keeps_constrained: true, ..SpineIr::clone(pose.ir()) }).bones[4].world;
        assert!((w.translation() - Vec2::new(200.0, 0.0)).length() < 1e-3, "{w:?}");
        assert!((w.rotation_x_rad().to_degrees() - 153.43495).abs() < 1e-3, "{w:?}");
    }

    #[test]
    fn ik_keeps_the_placement_a_relative_world_constraint_gave_the_bone() {
        // Relative world: the target (identity world) contributes offset_x = 100
        // in its own basis, so X moves from (0,0) to (100,0). Without the derived
        // local the IK recomposes (0,0) and aims at ~26.57 degrees.
        let pose = world_tc_then_ik(
            vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("t", Some(0), BoneLocal::default(), 0.0),
                bone("g", Some(0), at(100.0, 50.0), 0.0),
                bone("x", Some(0), BoneLocal::default(), 100.0),
            ],
            &[3],
            1,
            true,
            100.0,
            3,
            2,
        );
        let w = pose.bones[3].world;
        assert_close(w.tx, 100.0, "x");
        assert_close(w.ty, 0.0, "y");
        assert_close(w.rotation_x_rad().to_degrees(), 90.0, "rotation");
    }

    #[test]
    fn ik_keeps_the_placement_a_path_constraint_gave_the_bone() {
        // The tangent chain puts the single bone at 25 along the straight path,
        // pointing along +X. The IK then aims it at (25,50): origin stays
        // (25,0), rotation 90. Without the derived local the origin is (0,0).
        let mut pc = Pc::new(1);
        pc.position = 25.0;
        let mut ir = pc.ir();
        ir.bones.push(bone("goal", Some(0), at(25.0, 50.0), 0.0));
        ir.ik_constraints.push(IkConstraint {
            name: "ik".into(),
            order: 1,
            skin_required: false,
            bones: vec![BoneId(1)],
            target: BoneId(2),
            mix: 1.0,
            softness: 0.0,
            bend_positive: true,
            compress: false,
            stretch: false,
            uniform: false,
            stretch_zeroes_child_y: false,
        });
        ir.rebuild_derived();
        let pose = SkeletonPose::new(Arc::new(ir));
        let w = pose.bones[1].world;
        assert_close(w.tx, 25.0, "x");
        assert_close(w.ty, 0.0, "y");
        assert_close(w.rotation_x_rad().to_degrees(), 90.0, "rotation");
    }

    #[test]
    fn a_rotated_no_scale_bone_reads_as_a_rotation_to_a_later_local_constraint() {
        // Constraint 0 (world, absolute) turns the NoScale bone to its target's
        // 30 degrees; constraint 1 (absolute local, rotate and shear y at mix 1)
        // targets the same bone. The derived local must be rotation 30 with no
        // shear, so the local constraint changes nothing and the axes stay 90
        // degrees apart. Stored as rotation 0 / shear x 30 instead, the local
        // constraint would set rotation 30 on top of shear x 30 (x axis at 60)
        // and shear y 30 -> 0 (y axis at 120 in world space).
        let mut ir = SpineIr {
            bones: vec![
                bone("root", None, BoneLocal::default(), 0.0),
                bone("t", Some(0), BoneLocal { rotation: 30.0, ..BoneLocal::default() }, 0.0),
                Bone { inherit: TransformInherit::NoScale, ..bone("x", Some(0), BoneLocal::default(), 0.0) },
            ],
            ..Default::default()
        };
        let tc = |order: u32, local: bool| TransformConstraint {
            name: format!("tc{order}"),
            order,
            skin_required: false,
            bones: vec![BoneId(2)],
            target: BoneId(1),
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
            mix_shear_y: if local { 1.0 } else { 0.0 },
            relative: false,
            local,
            shortest_turn: true,
        };
        ir.transform_constraints.push(tc(0, false));
        ir.transform_constraints.push(tc(1, true));
        ir.rebuild_derived();
        let pose = SkeletonPose::new(Arc::new(ir));
        let w = pose.bones[2].world;
        assert_close(w.rotation_x_rad().to_degrees(), 30.0, "rotation");
        assert_close(w.a * w.b + w.c * w.d, 0.0, "axes stay perpendicular");
        let l = pose.bones[2].local;
        assert_close(l.rotation, 30.0, "local rotation");
        assert_close(l.shear.x, 0.0, "local shear x");
    }
}
