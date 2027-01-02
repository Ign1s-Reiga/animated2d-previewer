//! The Generic Spine IR (spec §6).
//!
//! Source-version independent by construction. Version decoders in `a2d-spine`
//! translate *up* into this shape; nothing downstream may ask which Spine
//! version produced it.
//!
//! # Naming
//!
//! The spec calls both the normalised data and the playable object
//! `GenericSpineModel`. They are split here, the way Spine itself splits
//! `SkeletonData` from `Skeleton`: [`SpineIr`] is the immutable decoded data,
//! and `a2d_runtime::GenericSpineModel` is the `AnimatedModel` implementation
//! that holds a shared reference to one and owns the mutable pose. One `SpineIr`
//! can back several on-screen instances.

pub mod animation;
pub mod attachment;
pub mod constraint;
pub mod skeleton;

pub use animation::{
    search_keys, Animation, AttachmentKey, Axes, ColorChannels, ColorKey, DeformKey, DrawOrderKey, EventData, EventKey,
    IkKey, InheritKey, PathMixKey, PhysicsProperty, ScalarKey, SequenceKey, SequenceMode, Timeline, TransformKey,
    TwoColorKey, Vec2Key,
};
pub use attachment::{
    Attachment, AttachmentKind, BoundingBoxAttachment, ClippingAttachment, LinkedMesh, MeshAttachment, PathAttachment,
    PointAttachment, RegionAttachment, Sequence, VertexData, VertexInfluence, WeightedVertices,
};
pub use constraint::{
    build_update_order, ConstraintKind, ConstraintSlot, IkConstraint, PathConstraint, PathPositionMode, PathRotateMode,
    PathSpacingMode, PhysicsConstraint, TransformConstraint,
};
pub use skeleton::{Bone, BoneLocal, SkeletonMetadata, Skin, SkinEntry, Slot, TransformInherit, DEFAULT_SKIN};

use crate::ir::atlas::Atlas;
use crate::ir::ids::{
    AtlasPageId, AtlasRegionId, AttachmentId, BoneId, EventId, IkConstraintId, PathConstraintId, PhysicsConstraintId,
    SkinId, SlotId, TransformConstraintId,
};
use crate::DecodeError;

/// The most geometry that one frame may pose and draw. The largest of 555
/// real packages holds about 96,000.
pub const MAX_FRAME_GEOMETRY: usize = 1 << 20;

/// The most bones that the constraints of one frame may move between them, when
/// each moves all. The largest of 1,298 real rigs could move about 122,000.
pub const MAX_CONSTRAINED_BONES: usize = 1 << 22;

/// A fully normalised Spine skeleton.
#[derive(Debug, Clone, PartialEq)]
pub struct SpineIr {
    pub metadata: SkeletonMetadata,
    /// Parent-before-child, so world transforms need a single forward pass.
    pub bones: Vec<Bone>,
    /// In setup-pose draw order; index 0 draws first.
    pub slots: Vec<Slot>,
    /// Index 0 is always the default skin, even when the source did not name one.
    pub skins: Vec<Skin>,
    /// Flat arena. Skins reference entries by [`AttachmentId`], which lets two
    /// skins share one attachment and gives deform timelines a stable target.
    pub attachments: Vec<Attachment>,
    pub ik_constraints: Vec<IkConstraint>,
    pub transform_constraints: Vec<TransformConstraint>,
    pub path_constraints: Vec<PathConstraint>,
    pub physics_constraints: Vec<PhysicsConstraint>,
    /// The unit of length of physics. Wind and gravity on x and y are
    /// multiplied by it, whatever the bone's length; for rotation the bone's
    /// length is divided by it. Scale does not use it.
    pub reference_scale: f32,
    /// What happens to a bone that one constraint has placed when a later one
    /// moves a bone above it. Set: it keeps its placement
    /// relative to its parent. Clear: it goes back to its animated pose there.
    /// It also decides which parent counts for a child that a constraint lists
    /// before its parent: where that was (set), or where it is moved to (clear).
    /// Clear, a path constraint also stretches a fixed position along with a path
    /// of constant speed, and leaves no gap at a bone without length, except with
    /// percent spacing where the bones are not scaled.
    pub keeps_constrained: bool,
    /// Sorted by name, so lookup is a binary search.
    pub animations: Vec<Animation>,
    pub events: Vec<EventData>,
    /// Merged constraint evaluation order, built by [`SpineIr::rebuild_derived`].
    pub constraint_order: Vec<ConstraintSlot>,
    pub atlas: Atlas,
}

/// The reference scale of a source that states none.
pub const DEFAULT_REFERENCE_SCALE: f32 = 100.0;

impl Default for SpineIr {
    fn default() -> Self {
        SpineIr {
            metadata: SkeletonMetadata::default(),
            bones: Vec::new(),
            slots: Vec::new(),
            skins: Vec::new(),
            attachments: Vec::new(),
            ik_constraints: Vec::new(),
            transform_constraints: Vec::new(),
            path_constraints: Vec::new(),
            physics_constraints: Vec::new(),
            reference_scale: DEFAULT_REFERENCE_SCALE,
            keeps_constrained: false,
            animations: Vec::new(),
            events: Vec::new(),
            constraint_order: Vec::new(),
            atlas: Atlas::default(),
        }
    }
}

impl SpineIr {
    pub fn bone(&self, id: BoneId) -> Option<&Bone> {
        self.bones.get(id.index())
    }

    pub fn slot(&self, id: SlotId) -> Option<&Slot> {
        self.slots.get(id.index())
    }

    pub fn skin(&self, id: SkinId) -> Option<&Skin> {
        self.skins.get(id.index())
    }

    pub fn attachment(&self, id: AttachmentId) -> Option<&Attachment> {
        self.attachments.get(id.index())
    }

    pub fn bone_by_name(&self, name: &str) -> Option<BoneId> {
        self.bones.iter().position(|b| b.name == name).and_then(BoneId::from_index)
    }

    pub fn slot_by_name(&self, name: &str) -> Option<SlotId> {
        self.slots.iter().position(|s| s.name == name).and_then(SlotId::from_index)
    }

    pub fn skin_by_name(&self, name: &str) -> Option<SkinId> {
        self.skins.iter().position(|s| s.name == name).and_then(SkinId::from_index)
    }

    /// How many constraints of `kind` there are.
    pub fn constraint_count(&self, kind: ConstraintKind) -> usize {
        match kind {
            ConstraintKind::Ik => self.ik_constraints.len(),
            ConstraintKind::Transform => self.transform_constraints.len(),
            ConstraintKind::Path => self.path_constraints.len(),
            ConstraintKind::Physics => self.physics_constraints.len(),
        }
    }

    pub fn animation_by_name(&self, name: &str) -> Option<&Animation> {
        self.animations.binary_search_by(|a| a.name.as_str().cmp(name)).ok().map(|i| &self.animations[i])
    }

    /// Resolves a placeholder name for a slot, checking the active skin first
    /// and falling back to the default skin, which is what Spine does.
    pub fn resolve_attachment(&self, skin: SkinId, slot: SlotId, name: &str) -> Option<AttachmentId> {
        if let Some(s) = self.skin(skin) {
            if let Some(id) = s.find(slot, name) {
                return Some(id);
            }
        }
        if skin != DEFAULT_SKIN {
            if let Some(s) = self.skin(DEFAULT_SKIN) {
                return s.find(slot, name);
            }
        }
        None
    }

    /// Rejects an arena holding more entries than its handle type can address.
    ///
    /// Past the limit a handle would wrap to an earlier, valid-looking entry,
    /// so every decoder calls this before the IR is used.
    pub fn check_handles(&self) -> Result<(), DecodeError> {
        // Whether the handle type can address this index.
        type Addressable = fn(usize) -> bool;
        let arenas: [(&str, usize, Addressable); 11] = [
            ("bones", self.bones.len(), |i| BoneId::from_index(i).is_some()),
            ("slots", self.slots.len(), |i| SlotId::from_index(i).is_some()),
            ("skins", self.skins.len(), |i| SkinId::from_index(i).is_some()),
            ("attachments", self.attachments.len(), |i| AttachmentId::from_index(i).is_some()),
            ("ik constraints", self.ik_constraints.len(), |i| IkConstraintId::from_index(i).is_some()),
            ("transform constraints", self.transform_constraints.len(), |i| {
                TransformConstraintId::from_index(i).is_some()
            }),
            ("path constraints", self.path_constraints.len(), |i| PathConstraintId::from_index(i).is_some()),
            ("physics constraints", self.physics_constraints.len(), |i| PhysicsConstraintId::from_index(i).is_some()),
            ("events", self.events.len(), |i| EventId::from_index(i).is_some()),
            ("atlas pages", self.atlas.pages.len(), |i| AtlasPageId::from_index(i).is_some()),
            ("atlas regions", self.atlas.regions.len(), |i| AtlasRegionId::from_index(i).is_some()),
        ];
        for (what, len, addressable) in arenas {
            if len > 0 && !addressable(len - 1) {
                return Err(DecodeError::corrupt(format!("skeleton has {len} {what}, more than a handle can address")));
            }
        }
        Ok(())
    }

    /// Why one frame cannot be drawn, if it cannot: more than
    /// [`MAX_FRAME_GEOMETRY`]. Slots and draw-order keys repeat geometry the
    /// file stores once, so a crafted file could ask for far more than it holds.
    /// So can constraints, each of which moves the bones below its own again:
    /// more than [`MAX_CONSTRAINED_BONES`]. Call
    /// [`rebuild_derived`](Self::rebuild_derived) first, which lists them.
    pub fn frame_geometry_problem(&self) -> Option<String> {
        let constraints = self.constraint_order.len();
        let moved = constraints.saturating_mul(self.bones.len());
        if moved > MAX_CONSTRAINED_BONES {
            return Some(format!(
                "{constraints} constraints on {} bones can move {moved} bones a frame, more than {MAX_CONSTRAINED_BONES}",
                self.bones.len()
            ));
        }
        let size = |a: &Attachment| {
            // Boxes and paths are never drawn, but each slot still poses its own.
            let posed = a.kind.deformable_vertices().map_or(0, VertexData::posed_len);
            let drawn = match &a.kind {
                AttachmentKind::Region(_) => 10,
                AttachmentKind::Mesh(m) => m.triangles.len(),
                AttachmentKind::Clipping(c) => c.vertices.vertex_count().saturating_mul(3),
                _ => 0,
            };
            posed.saturating_add(drawn)
        };
        let sizes: Vec<usize> = self.attachments.iter().map(size).collect();
        // A slot shows one attachment at a time, so it counts its largest.
        let mut largest = vec![0; self.slots.len()];
        for entry in self.skins.iter().flat_map(|s| &s.entries) {
            if let (Some(slot), Some(&n)) = (largest.get_mut(entry.slot.index()), sizes.get(entry.attachment.index())) {
                *slot = n.max(*slot);
            }
        }
        let every_slot = largest.iter().copied().fold(0, usize::saturating_add);
        let total = self
            .animations
            .iter()
            .flat_map(|a| &a.timelines)
            .filter_map(|t| match t {
                Timeline::DrawOrder { keys } => Some(keys),
                _ => None,
            })
            .flatten()
            .filter_map(|k| k.order.as_ref())
            .map(|order| {
                order.iter().map(|s| largest.get(s.index()).copied().unwrap_or(0)).fold(0, usize::saturating_add)
            })
            .fold(every_slot, usize::max);
        // Each path constraint poses and measures the path in its slot again.
        let total = self
            .path_constraints
            .iter()
            .map(|c| largest.get(c.target_slot.index()).copied().unwrap_or(0))
            .fold(total, usize::saturating_add);
        (total > MAX_FRAME_GEOMETRY).then(|| {
            format!("one frame can hold {total} vertices, weights and indices, more than {MAX_FRAME_GEOMETRY}")
        })
    }

    /// Restores every sorted-order invariant and rebuilds the constraint order.
    ///
    /// Decoders call this once, at the end of normalisation. Everything that
    /// binary-searches depends on it. Constraint indices are only meaningful
    /// once [`check_handles`](Self::check_handles) has passed.
    pub fn rebuild_derived(&mut self) {
        for skin in &mut self.skins {
            skin.sort_entries();
        }
        self.animations.sort_by(|a, b| a.name.cmp(&b.name));
        self.atlas.sort_regions();
        self.constraint_order = build_update_order(
            &self.ik_constraints,
            &self.transform_constraints,
            &self.path_constraints,
            &self.physics_constraints,
        );
    }

    /// Total attachment count across all skins, counting shared attachments once.
    pub fn attachment_count(&self) -> usize {
        self.attachments.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::ids::AttachmentId;
    use crate::math::Vec2;

    fn ir() -> SpineIr {
        let mut ir = SpineIr {
            bones: vec![Bone::new("root", None), Bone::new("torso", Some(BoneId(0)))],
            slots: vec![Slot::new("body", BoneId(1)), Slot::new("head", BoneId(1))],
            skins: vec![Skin::new("default"), Skin::new("blue")],
            attachments: vec![
                Attachment {
                    name: "body".into(),
                    kind: AttachmentKind::Point(PointAttachment {
                        position: Vec2::ZERO,
                        rotation: 0.0,
                        color: crate::math::Rgba::WHITE,
                    }),
                },
                Attachment {
                    name: "body-blue".into(),
                    kind: AttachmentKind::Point(PointAttachment {
                        position: Vec2::ZERO,
                        rotation: 0.0,
                        color: crate::math::Rgba::WHITE,
                    }),
                },
            ],
            animations: vec![Animation::new("walk"), Animation::new("idle")],
            ..Default::default()
        };
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(0) });
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(1), name: "head".into(), attachment: AttachmentId(0) });
        ir.skins[1].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(1) });
        ir.rebuild_derived();
        ir
    }

    #[test]
    fn name_lookups_resolve_to_handles() {
        let ir = ir();
        assert_eq!(ir.bone_by_name("torso"), Some(BoneId(1)));
        assert_eq!(ir.slot_by_name("head"), Some(SlotId(1)));
        assert_eq!(ir.skin_by_name("blue"), Some(SkinId(1)));
        assert_eq!(ir.bone_by_name("nope"), None);
    }

    #[test]
    fn animation_lookup_works_after_the_sort() {
        let ir = ir();
        assert_eq!(ir.animations[0].name, "idle");
        assert!(ir.animation_by_name("walk").is_some());
        assert!(ir.animation_by_name("idle").is_some());
        assert!(ir.animation_by_name("run").is_none());
    }

    #[test]
    fn active_skin_shadows_the_default_skin() {
        let ir = ir();
        assert_eq!(ir.resolve_attachment(SkinId(1), SlotId(0), "body"), Some(AttachmentId(1)));
        assert_eq!(ir.resolve_attachment(DEFAULT_SKIN, SlotId(0), "body"), Some(AttachmentId(0)));
    }

    #[test]
    fn unmatched_placeholder_falls_back_to_the_default_skin() {
        let ir = ir();
        // "head" exists only in the default skin.
        assert_eq!(ir.resolve_attachment(SkinId(1), SlotId(1), "head"), Some(AttachmentId(0)));
    }

    #[test]
    fn a_placeholder_in_neither_skin_resolves_to_nothing() {
        let ir = ir();
        assert_eq!(ir.resolve_attachment(SkinId(1), SlotId(1), "hat"), None);
    }

    #[test]
    fn resolving_against_a_nonexistent_skin_still_checks_the_default() {
        let ir = ir();
        assert_eq!(ir.resolve_attachment(SkinId(99), SlotId(0), "body"), Some(AttachmentId(0)));
    }

    #[test]
    fn rebuild_derived_is_idempotent() {
        let mut a = ir();
        let before = a.clone();
        a.rebuild_derived();
        assert_eq!(a, before);
    }

    #[test]
    fn an_arena_past_its_handle_range_is_corrupt() {
        let event = |i: usize| EventData {
            name: format!("e{i}"),
            int_value: 0,
            float_value: 0.0,
            string_value: String::new(),
            audio_path: None,
            volume: 1.0,
            balance: 0.0,
        };
        let mut model = ir();
        assert!(model.check_handles().is_ok());
        // 65,536 entries is the most a u16 handle can address.
        model.events = (0..65_536).map(event).collect();
        assert!(model.check_handles().is_ok());
        model.events.push(event(65_536));
        let err = model.check_handles().unwrap_err().to_string();
        assert!(err.contains("65537 events"), "{err}");

        let mut model = ir();
        model.bones = (0..65_537).map(|i| Bone::new(format!("b{i}"), None)).collect();
        assert!(model.check_handles().unwrap_err().to_string().contains("65537 bones"));
    }

    /// A mesh with `triangles` indices and no vertices.
    fn indices(triangles: usize) -> Attachment {
        Attachment {
            name: "m".into(),
            kind: AttachmentKind::Mesh(MeshAttachment {
                path: "m".into(),
                region: None,
                uvs: vec![],
                triangles: vec![0; triangles],
                vertices: VertexData::Rigid(vec![]),
                hull_length: 0,
                edges: vec![],
                size: Vec2::ZERO,
                color: crate::math::Rgba::WHITE,
                linked_to: None,
                sequence: None,
            }),
        }
    }

    /// One skin binding `attachments[a]` to slot `s` for each `(s, a)`.
    fn bound(slots: usize, attachments: Vec<Attachment>, entries: &[(u16, u16)]) -> SpineIr {
        let mut skin = Skin::new("default");
        for &(s, a) in entries {
            skin.entries.push(SkinEntry { slot: SlotId(s), name: format!("{a}"), attachment: AttachmentId(a.into()) });
        }
        SpineIr {
            slots: (0..slots).map(|i| Slot::new(format!("s{i}"), BoneId(0))).collect(),
            skins: vec![skin],
            attachments,
            ..Default::default()
        }
    }

    fn with_order(mut ir: SpineIr, order: &[u16]) -> SpineIr {
        let mut anim = Animation::new("a");
        let order = order.iter().map(|&s| SlotId(s)).collect();
        anim.timelines.push(Timeline::DrawOrder { keys: vec![DrawOrderKey { time: 0.0, order: Some(order) }] });
        ir.animations.push(anim);
        ir
    }

    #[test]
    fn slots_sharing_a_mesh_each_count_it() {
        let attachments = vec![indices(MAX_FRAME_GEOMETRY / 16), indices(1)];
        let mut entries: Vec<(u16, u16)> = (0..16).map(|s| (s, 0)).collect();
        assert_eq!(bound(17, attachments.clone(), &entries).frame_geometry_problem(), None);
        entries.push((16, 1));
        let problem = bound(17, attachments, &entries).frame_geometry_problem().unwrap();
        assert!(problem.contains("1048577"), "{problem}");
    }

    #[test]
    fn alternates_on_one_slot_count_once_at_the_largest() {
        let mut ir = bound(1, vec![indices(MAX_FRAME_GEOMETRY), indices(5)], &[(0, 1), (0, 0), (0, 1)]);
        ir.skins.push(ir.skins[0].clone());
        assert_eq!(ir.frame_geometry_problem(), None);
        ir.attachments[0] = indices(MAX_FRAME_GEOMETRY + 1);
        assert!(ir.frame_geometry_problem().is_some());
    }

    #[test]
    fn a_draw_order_counts_a_repeated_slot_every_time() {
        let ir = bound(1, vec![indices(MAX_FRAME_GEOMETRY / 2)], &[(0, 0)]);
        assert_eq!(with_order(ir.clone(), &[0, 0]).frame_geometry_problem(), None);
        assert!(with_order(ir, &[0, 0, 0]).frame_geometry_problem().is_some());
    }

    #[test]
    fn each_attachment_kind_counts_its_own_geometry() {
        let square = || VertexData::Rigid(vec![Vec2::ZERO; 4]);
        let pull = VertexInfluence { bone: BoneId(0), position: Vec2::ZERO, weight: 1.0 };
        let weighted = || VertexData::Weighted(WeightedVertices { offsets: vec![0; 5], influences: vec![pull; 8] });
        let white = crate::math::Rgba::WHITE;
        let mesh = |vertices| {
            let mut a = indices(6);
            if let AttachmentKind::Mesh(m) = &mut a.kind {
                m.vertices = vertices;
            }
            a.kind
        };
        let region = AttachmentKind::Region(RegionAttachment {
            path: "r".into(),
            region: None,
            position: Vec2::ZERO,
            rotation: 0.0,
            scale: Vec2::ONE,
            size: Vec2::ONE,
            color: white,
            sequence: None,
        });
        let clip = |vertices| AttachmentKind::Clipping(ClippingAttachment { end_slot: None, vertices, color: white });
        let boxed = AttachmentKind::BoundingBox(BoundingBoxAttachment { vertices: square(), color: white });
        let path = AttachmentKind::Path(PathAttachment {
            closed: false,
            constant_speed: false,
            lengths: vec![],
            vertices: square(),
            color: white,
        });
        for (kind, size) in [
            (mesh(weighted()), 18),
            (mesh(square()), 10),
            (region, 10),
            (clip(square()), 16),
            (clip(weighted()), 24),
            (boxed, 4),
            (path, 4),
        ] {
            let times = MAX_FRAME_GEOMETRY / size + 1;
            let attachment = Attachment { name: "a".into(), kind };
            let ir = with_order(bound(1, vec![attachment], &[(0, 0)]), &vec![0; times]);
            let problem = ir.frame_geometry_problem().unwrap();
            assert!(problem.contains(&format!("hold {} ", times * size)), "{size}: {problem}");
        }
    }

    #[test]
    fn constraints_count_every_bone_they_could_move() {
        let ik = IkConstraint {
            name: "ik".into(),
            order: 0,
            skin_required: false,
            bones: vec![BoneId(0)],
            target: BoneId(0),
            mix: 1.0,
            softness: 0.0,
            bend_positive: true,
            compress: false,
            stretch: false,
            uniform: false,
            stretch_zeroes_child_y: false,
        };
        let bone = Bone::new("b", None);
        let rig = |bones: usize| {
            let mut ir = SpineIr {
                bones: vec![bone.clone(); bones],
                ik_constraints: vec![ik.clone(); MAX_CONSTRAINED_BONES / 1024],
                ..Default::default()
            };
            ir.rebuild_derived();
            ir
        };
        assert_eq!(rig(1024).frame_geometry_problem(), None);
        let problem = rig(1025).frame_geometry_problem().unwrap();
        assert!(problem.contains("4096 constraints on 1025 bones"), "{problem}");
    }

    #[test]
    fn a_path_counts_again_for_every_constraint_that_follows_it() {
        let follows = |times: usize, slot| {
            let mut ir = bound(1, vec![indices(MAX_FRAME_GEOMETRY / 4)], &[(0, 0)]);
            let path = PathConstraint {
                name: "p".into(),
                order: 0,
                skin_required: false,
                bones: Vec::new(),
                target_slot: SlotId(slot),
                position_mode: PathPositionMode::default(),
                spacing_mode: PathSpacingMode::default(),
                rotate_mode: PathRotateMode::default(),
                offset_rotation: 0.0,
                position: 0.0,
                spacing: 0.0,
                mix_rotate: 1.0,
                mix_x: 1.0,
                mix_y: 1.0,
            };
            ir.path_constraints = vec![path; times];
            ir.frame_geometry_problem()
        };
        assert_eq!(follows(3, 0), None);
        assert!(follows(4, 0).is_some());
        assert_eq!(follows(4, 9), None, "a slot that does not exist");
    }

    #[test]
    fn dangling_handles_count_nothing_rather_than_panicking() {
        let ir = bound(1, vec![indices(3)], &[(9, 0), (0, 9)]);
        assert_eq!(with_order(ir, &[9]).frame_geometry_problem(), None);
    }
}
