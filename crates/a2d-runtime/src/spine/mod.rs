//! The Generic Spine runtime.

pub mod apply;
pub mod emit;
mod physics;
pub mod pose;
pub mod state;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use a2d_core::ir::ids::{SkinId, SlotId};
use a2d_core::ir::spine::{AttachmentKind, SpineIr, DEFAULT_SKIN};
use a2d_core::{
    Aabb, AnimatedModel, AnimationInfo, ExpressionInfo, HitAreaId, LoadReport, PlayOptions, RenderList, RuntimeError,
    Vec2,
};

pub use apply::{FiredEvent, MixBlend};
pub use pose::SkeletonPose;
pub use state::AnimationState;

/// A playable Spine model.
///
/// Holds a shared reference to the decoded [`SpineIr`] plus this instance's own
/// mutable pose and animation state, so several characters can share one
/// decode. The spec's single `GenericSpineModel` is split this way for the same
/// reason Spine itself splits `SkeletonData` from `Skeleton`.
///
/// A crossfade poses the outgoing and incoming animations each at full weight
/// and mixes the two poses: continuous values lerp (rotation the short way
/// round, a scale sign flip at once), while attachments, draw order, inherit
/// modes and IK flags are discrete and follow the incoming side from the first faded frame. Events
/// fire from both sides, outgoing first, except the outgoing side's final step.
///
/// Queued entries follow the shared contract of [`PlayOptions::queued`] and
/// [`PlayOptions::handover_at`]. A switch with a mix (or a queued takeover)
/// while the track is still crossfading fades out of the pose last shown, held
/// still, instead of jumping to the interrupted entry. That pose is the track's
/// mix before constraints ran, and it includes what lower tracks showed at the
/// time. This is the Cubism model's rule for a switch by hand. At a queued
/// takeover Cubism freezes the mix at the takeover moment, where this holds the
/// last frame shown; with two switches and no frame between, Cubism freezes the
/// first animation where this keeps it playing.
///
/// Physics constraints are simulated by [`AnimatedModel::update`] alone, over
/// the time step it is given; the speed of an animation does not change that.
#[derive(Debug)]
pub struct GenericSpineModel {
    ir: Arc<SpineIr>,
    pose: SkeletonPose,
    state: AnimationState,
    /// One simulation per physics constraint.
    physics: Vec<physics::PhysicsState>,
    animations: Vec<AnimationInfo>,
    /// Spine has no expression concept; skins are the closest analogue and are
    /// surfaced through the shared trait so the viewer needs only one control.
    expressions: Vec<ExpressionInfo>,
    display_name: String,
    /// Whole-model alpha, multiplied into every emitted mesh.
    pub alpha: f32,
    disposed: bool,
}

/// Above this many skins times what putting one on goes through, none is looked for.
const SKIN_SEARCH: usize = 1 << 22;

/// Puts `skin` on, and poses the setup pose in it.
fn wear(pose: &mut SkeletonPose, skin: SkinId) {
    pose.set_skin(skin);
    pose.reset_to_setup();
    pose.update_world_transforms();
}

/// Puts on the skin a model starts in: the default one, unless it shows less
/// than half as many parts as the fullest skin, and then the first of the
/// fullest. A part is a slot that shows a region or mesh in the setup pose on an
/// active bone. Of skins with one name only the first counts, the one that name
/// puts on. This rule is our own: no file or format states one.
fn wear_start_skin(pose: &mut SkeletonPose) {
    let ir = pose.ir().clone();
    let names: usize = ir.slots.iter().filter_map(|s| s.setup_attachment.as_ref()).map(String::len).sum();
    // shortcut: skins times slots grows with the square of a crafted file, so a
    // larger rig stays in its default skin; raise the limit if a real one does.
    let each = ir.slots.len() + names + ir.bones.len() + ir.constraint_order.len();
    if ir.skins.len() < 2 || ir.skins.len().saturating_mul(each) > SKIN_SEARCH {
        return;
    }
    let mut parts = |skin| {
        pose.set_skin(skin);
        let shows = |(slot, data): &(&a2d_core::ir::spine::Slot, &pose::SlotPose)| {
            let kind = data.attachment.and_then(|id| ir.attachment(id)).map(|a| &a.kind);
            matches!(kind, Some(AttachmentKind::Region(_) | AttachmentKind::Mesh(_))) && pose.bone_active(slot.bone)
        };
        ir.slots.iter().zip(&pose.slots).filter(shows).count()
    };
    let default = parts(DEFAULT_SKIN);
    let (mut fullest, mut most) = (DEFAULT_SKIN, default);
    let mut seen = HashSet::new();
    for (i, data) in ir.skins.iter().enumerate() {
        let Some(skin) = SkinId::from_index(i).filter(|_| seen.insert(&data.name)) else { continue };
        let count = parts(skin);
        if count > most {
            (fullest, most) = (skin, count);
        }
    }
    wear(pose, if default.saturating_mul(2) < most { fullest } else { DEFAULT_SKIN });
}

impl GenericSpineModel {
    /// Builds a playable model from decoded IR.
    pub fn load(ir: Arc<SpineIr>, display_name: impl Into<String>) -> Self {
        let animations = ir
            .animations
            .iter()
            .map(|a| AnimationInfo { name: a.name.clone(), duration: a.duration, then: None })
            .collect();
        let expressions = ir.skins.iter().map(|s| ExpressionInfo { name: s.name.clone() }).collect();
        let mut pose = SkeletonPose::new(ir.clone());
        wear_start_skin(&mut pose);
        let physics = vec![Default::default(); ir.physics_constraints.len()];
        GenericSpineModel {
            ir,
            pose,
            state: AnimationState::new(),
            physics,
            animations,
            expressions,
            display_name: display_name.into(),
            alpha: 1.0,
            disposed: false,
        }
    }

    pub fn ir(&self) -> &Arc<SpineIr> {
        &self.ir
    }

    pub fn pose(&self) -> &SkeletonPose {
        &self.pose
    }

    pub fn state(&self) -> &AnimationState {
        &self.state
    }

    /// Events fired by the most recent [`AnimatedModel::update`].
    pub fn events(&self) -> &[FiredEvent] {
        &self.state.events
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.state.paused = paused;
    }

    pub fn is_paused(&self) -> bool {
        self.state.paused
    }

    /// Position offset applied to the whole skeleton.
    pub fn set_position(&mut self, position: Vec2) {
        self.pose.position = position;
    }

    /// Scale applied to the whole skeleton. Negative components flip it.
    pub fn set_scale(&mut self, scale: Vec2) {
        // A flip or resize is not movement for physics to follow. Hosts call
        // this every frame, so only a change counts.
        if scale != self.pose.scale {
            self.physics.fill(Default::default());
        }
        self.pose.scale = scale;
    }

    /// A sensible animation to start with: `idle` if present, else the first.
    pub fn default_animation(&self) -> Option<&str> {
        a2d_core::preferred_animation(&self.animations)
    }

    /// Poses the skeleton at an exact time without advancing any track.
    ///
    /// Visual regression tests render fixed timestamps (spec §17.3); this is how
    /// they get a reproducible frame regardless of how `dt` would have been cut.
    /// The scrub does not loop, so `time == duration` poses the final frame
    /// rather than wrapping back to the first. Physics shows at rest and starts
    /// over with the next update.
    pub fn pose_at(&mut self, animation: &str, time: f32) -> Result<(), RuntimeError> {
        let index = self.animation_index(animation)?;
        self.state.clear_all();
        self.state.set_animation(0, index, false, 1.0, 0.0, 0.0);
        // `seek` rather than `update`: advancing a non-looping animation to its
        // own duration would retire the track before the pose was applied.
        self.state.seek(0, time);
        self.state.apply(&mut self.pose);
        self.physics.fill(Default::default());
        Ok(())
    }

    /// Degradations discovered while posing, for the caller's report.
    pub fn absorb_degradations(&self, report: &mut LoadReport) {
        self.pose.absorb_degradations(report);
    }

    fn animation_index(&self, name: &str) -> Result<usize, RuntimeError> {
        self.ir
            .animations
            .iter()
            .position(|a| a.name == name)
            .ok_or_else(|| RuntimeError::UnknownAnimation(name.to_string()))
    }
}

impl AnimatedModel for GenericSpineModel {
    fn update(&mut self, dt: Duration) -> Result<(), RuntimeError> {
        if self.disposed {
            return Err(RuntimeError::InvalidState("model has been disposed".into()));
        }
        let dt = dt.as_secs_f32();
        self.state.update(&self.ir, dt);
        let step = if self.state.paused { 0.0 } else { dt };
        self.state.play(&mut self.pose, &mut self.physics, step);
        Ok(())
    }

    fn emit(&self, out: &mut RenderList) {
        if self.disposed {
            return;
        }
        emit::emit(&self.pose, self.alpha, out);
    }

    fn play_animation(&mut self, name: &str, opts: PlayOptions) -> Result<(), RuntimeError> {
        let index = self.animation_index(name)?;
        let track = opts.track as usize;
        let speed = opts.speed;
        let delay = opts.delay.as_secs_f32();
        let mix = opts.mix_duration.as_secs_f32();
        if opts.queued {
            let at = opts.handover_at.map(|d| d.as_secs_f32());
            self.state.add_animation_at(track, index, opts.looping, speed, delay, mix, at);
        } else {
            self.state.set_animation(track, index, opts.looping, speed, delay, mix);
        }
        Ok(())
    }

    fn stop_animation(&mut self, name: &str) {
        // Stopping something that is not playing is not an error.
        if let Ok(index) = self.animation_index(name) {
            self.state.stop_animation(index);
        }
    }

    /// Track 0's current entry. It changes when a crossfade into a new entry
    /// starts, including a queued takeover, and is `None` once a one-shot has
    /// ended with nothing queued.
    fn current_animation(&self) -> Option<&str> {
        let entry = self.state.track(0)?.current()?;
        self.ir.animations.get(entry.animation).map(|a| a.name.as_str())
    }

    fn is_still(&self) -> bool {
        self.state.is_still(&self.ir)
    }

    fn set_expression(&mut self, name: &str) -> Result<(), RuntimeError> {
        let skin = self.ir.skin_by_name(name).ok_or_else(|| RuntimeError::UnknownExpression(name.to_string()))?;
        wear(&mut self.pose, skin);
        Ok(())
    }

    fn current_expression(&self) -> Option<&str> {
        self.ir.skins.get(self.pose.skin().index()).map(|s| s.name.as_str())
    }

    fn animations(&self) -> &[AnimationInfo] {
        &self.animations
    }

    fn expressions(&self) -> &[ExpressionInfo] {
        &self.expressions
    }

    fn bounds(&self) -> Aabb {
        emit::pose_bounds(&self.pose)
    }

    /// True when `hit_test` could return a bounding box in the current skin.
    ///
    /// `hit_test` only sees the attachment a slot shows right now, resolved
    /// through the active skin (falling back to the default skin). So a slot
    /// counts when its setup attachment, or a name some animation's attachment
    /// timeline switches it to, resolves in the active skin to a bounding box
    /// and the slot's bone is active. Boxes only in an inactive skin, or on a slot
    /// that nothing ever shows, do not count. It is evaluated on demand, so it
    /// follows `set_expression`.
    ///
    /// [`hit_test`]: AnimatedModel::hit_test
    fn has_hit_areas(&self) -> bool {
        use a2d_core::ir::spine::Timeline;
        let ir = &*self.ir;
        let skin = self.pose.skin();
        let is_box = |slot: SlotId, name: &str| {
            ir.resolve_attachment(skin, slot, name)
                .and_then(|id| ir.attachment(id))
                .is_some_and(|a| matches!(a.kind, AttachmentKind::BoundingBox(_)))
                && ir.slot(slot).is_some_and(|s| self.pose.bone_active(s.bone))
        };
        let setup = ir.slots.iter().enumerate().any(|(i, s)| {
            SlotId::from_index(i).zip(s.setup_attachment.as_deref()).is_some_and(|(slot, name)| is_box(slot, name))
        });
        setup
            || ir.animations.iter().flat_map(|a| &a.timelines).any(|t| match t {
                Timeline::SlotAttachment { slot, keys } => {
                    keys.iter().any(|k| k.name.as_deref().is_some_and(|n| is_box(*slot, n)))
                }
                _ => false,
            })
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<HitAreaId> {
        let point = Vec2::new(x, y);
        // Front to back, so the topmost hit area wins.
        for slot_id in self.pose.draw_order.iter().rev() {
            let Some(polygon) = emit::bounding_box_polygon(&self.pose, *slot_id) else { continue };
            if emit::point_in_polygon(&polygon, point) {
                let name = self
                    .pose
                    .slots
                    .get(slot_id.index())
                    .and_then(|s| s.attachment)
                    .and_then(|a| self.ir.attachment(a))
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| self.slot_name(*slot_id));
                return Some(HitAreaId(name));
            }
        }
        None
    }

    fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.state.clear_all();
        self.disposed = true;
    }

    fn set_scale(&mut self, scale: a2d_core::Vec2) {
        GenericSpineModel::set_scale(self, scale);
    }

    fn pose_at(&mut self, animation: &str, time: f32) -> Result<(), RuntimeError> {
        GenericSpineModel::pose_at(self, animation, time)
    }

    fn absorb_degradations(&self, report: &mut a2d_core::LoadReport) {
        GenericSpineModel::absorb_degradations(self, report);
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }
}

impl GenericSpineModel {
    fn slot_name(&self, slot: SlotId) -> String {
        self.ir.slot(slot).map(|s| s.name.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::ir::atlas::{Atlas, AtlasPage, AtlasRegion};
    use a2d_core::ir::ids::{AtlasPageId, AttachmentId, BoneId};
    use a2d_core::ir::spine::{
        Animation, Attachment, AttachmentKey, AttachmentKind, Bone, BoundingBoxAttachment, RegionAttachment, ScalarKey,
        SequenceKey, SequenceMode, Skin, SkinEntry, Slot, Timeline, VertexData,
    };
    use a2d_core::{Interpolation, Rgba};

    /// Trig-derived coordinates carry the same rounding the reference runtime
    /// has, so geometry is compared with a tolerance rather than exactly.
    fn assert_close2(a: Vec2, b: Vec2) {
        assert!((a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() < 1e-3, "{a:?} != {b:?}");
    }

    fn model() -> GenericSpineModel {
        let mut ir = SpineIr {
            bones: vec![Bone::new("root", None), Bone::new("torso", Some(BoneId(0)))],
            slots: vec![
                Slot { setup_attachment: Some("body".into()), ..Slot::new("body", BoneId(1)) },
                Slot { setup_attachment: Some("hit".into()), ..Slot::new("hitbox", BoneId(0)) },
            ],
            skins: vec![Skin::new("default"), Skin::new("blue")],
            attachments: vec![
                Attachment {
                    name: "body".into(),
                    kind: AttachmentKind::Region(RegionAttachment {
                        path: "body".into(),
                        region: Some(a2d_core::ir::ids::AtlasRegionId(0)),
                        position: Vec2::ZERO,
                        rotation: 0.0,
                        scale: Vec2::ONE,
                        size: Vec2::new(20.0, 40.0),
                        color: Rgba::WHITE,
                        sequence: None,
                    }),
                },
                Attachment {
                    name: "hit".into(),
                    kind: AttachmentKind::BoundingBox(BoundingBoxAttachment {
                        vertices: VertexData::Rigid(vec![
                            Vec2::new(-10.0, -10.0),
                            Vec2::new(10.0, -10.0),
                            Vec2::new(10.0, 10.0),
                            Vec2::new(-10.0, 10.0),
                        ]),
                        color: Rgba::WHITE,
                    }),
                },
            ],
            animations: vec![
                Animation {
                    name: "idle".into(),
                    duration: 1.0,
                    timelines: vec![Timeline::BoneRotate {
                        bone: BoneId(1),
                        keys: vec![
                            ScalarKey { time: 0.0, value: 0.0, interp: Interpolation::Linear },
                            ScalarKey { time: 1.0, value: 90.0, interp: Interpolation::Linear },
                        ],
                    }],
                },
                Animation::new("wave"),
            ],
            atlas: Atlas {
                pages: vec![AtlasPage { size: Some((64, 64)), ..AtlasPage::new("p.png") }],
                regions: vec![AtlasRegion {
                    name: "body".into(),
                    page: AtlasPageId(0),
                    xy: (0, 0),
                    size: (20, 40),
                    rotate_deg: 0,
                    offset: (0, 0),
                    original_size: (20, 40),
                    index: -1,
                    splits: None,
                    pads: None,
                }],
            },
            ..Default::default()
        };
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(0) });
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(1), name: "hit".into(), attachment: AttachmentId(1) });
        ir.skins[1].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(0) });
        ir.rebuild_derived();
        GenericSpineModel::load(Arc::new(ir), "Test")
    }

    /// A skin per entry, filling that many of six slots with a region; the
    /// default skin is first. Every slot's setup attachment is "x".
    fn skinned(filled: &[usize]) -> SpineIr {
        let mut ir = (*model().ir).clone();
        ir.slots = (0..6)
            .map(|i| Slot { setup_attachment: Some("x".into()), ..Slot::new(format!("s{i}"), BoneId(0)) })
            .collect();
        ir.animations = Vec::new();
        ir.skins = filled
            .iter()
            .enumerate()
            .map(|(n, &count)| {
                let mut skin = Skin::new(if n == 0 { "default".to_string() } else { format!("skin{n}") });
                skin.entries.extend((0..count as u16).map(|slot| SkinEntry {
                    slot: SlotId(slot),
                    name: "x".into(),
                    attachment: AttachmentId(0),
                }));
                skin
            })
            .collect();
        ir.rebuild_derived();
        ir
    }

    fn starts_in(ir: SpineIr) -> String {
        GenericSpineModel::load(Arc::new(ir), "T").current_expression().unwrap().to_string()
    }

    #[test]
    fn a_model_starts_in_its_default_skin_unless_that_shows_less_than_half() {
        assert_eq!(starts_in(skinned(&[6])), "default");
        assert_eq!(starts_in(skinned(&[0])), "default");
        assert_eq!(starts_in(skinned(&[3, 6])), "default", "half is enough");
        assert_eq!(starts_in(skinned(&[2, 5])), "skin1");
        assert_eq!(starts_in(skinned(&[0, 3, 5, 5])), "skin2", "the first of the fullest");
        // The fuller "skin1" is out of reach by its name.
        let mut ir = skinned(&[0, 1, 6, 3]);
        ir.skins[2].name = "skin1".into();
        assert_eq!(starts_in(ir), "skin3");
    }

    #[test]
    fn a_part_is_a_region_or_mesh_on_an_active_bone() {
        // Bounding boxes are no parts.
        let mut ir = skinned(&[1, 6]);
        ir.skins[1].entries.iter_mut().for_each(|e| e.attachment = AttachmentId(1));
        ir.rebuild_derived();
        assert_eq!(starts_in(ir), "default");

        // Nor is what hangs on a bone that the skin leaves out, until it lists it.
        let mut ir = skinned(&[1, 6]);
        ir.bones[1].skin_required = true;
        ir.slots.iter_mut().skip(1).for_each(|s| s.bone = BoneId(1));
        assert_eq!(starts_in(ir.clone()), "default");
        ir.skins[1].bones = vec![BoneId(1)];
        assert_eq!(starts_in(ir), "skin1");
    }

    #[test]
    fn a_rig_too_large_to_search_stays_in_its_default_skin() {
        let mut ir = skinned(&[0, 6]);
        let skins = SKIN_SEARCH / (ir.slots.len() + ir.bones.len()) + 1;
        ir.skins.resize(skins, Skin::new("spare"));
        ir.rebuild_derived();
        assert_eq!(starts_in(ir), "default");

        // Each skin compares the names.
        let mut ir = skinned(&[0, 6]);
        let name = "x".repeat(SKIN_SEARCH / 2);
        ir.slots[0].setup_attachment = Some(name.clone());
        ir.skins[1].entries[0].name = name;
        ir.rebuild_derived();
        assert_eq!(starts_in(ir), "default");
    }

    #[test]
    fn the_chosen_skin_is_posed_and_stays() {
        let mut ir = skinned(&[0, 6]);
        ir.animations = vec![Animation::new("idle")];
        let mut m = GenericSpineModel::load(Arc::new(ir), "T");
        let mut list = RenderList::new();
        m.emit(&mut list);
        assert_eq!(list.meshes().len(), 6, "before any update");
        m.pose_at("idle", 0.0).unwrap();
        assert_eq!(m.current_expression(), Some("skin1"));
        assert!(!m.bounds().is_empty());
        // Putting one on poses it, for a host that asks before any update.
        m.set_scale(Vec2::new(2.0, 2.0));
        m.set_expression("skin1").unwrap();
        assert_close2(m.bounds().max, Vec2::new(20.0, 40.0));
    }

    #[test]
    fn animations_are_listed_with_their_durations() {
        let m = model();
        let names: Vec<&str> = m.animations().iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["idle", "wave"]);
        assert_eq!(m.animations()[0].duration, 1.0);
        assert!(m.has_animation("idle"));
        assert!(!m.has_animation("run"));
    }

    #[test]
    fn a_model_is_still_while_it_shows_an_animation_without_length() {
        let mut m = model();
        for (name, still) in [("idle", false), ("wave", true)] {
            m.play_animation(name, PlayOptions::looping()).unwrap();
            assert_eq!(m.is_still(), still, "{name}");
        }
    }

    #[test]
    fn skins_are_surfaced_as_expressions() {
        let m = model();
        let names: Vec<&str> = m.expressions().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["default", "blue"]);
    }

    #[test]
    fn setting_an_unknown_expression_is_an_error() {
        let mut m = model();
        assert!(m.set_expression("blue").is_ok());
        assert!(matches!(m.set_expression("ghost"), Err(RuntimeError::UnknownExpression(_))));
    }

    #[test]
    fn playing_an_unknown_animation_is_an_error() {
        let mut m = model();
        let err = m.play_animation("nope", PlayOptions::default()).unwrap_err();
        assert!(matches!(err, RuntimeError::UnknownAnimation(_)));
    }

    #[test]
    fn updating_advances_the_pose() {
        let mut m = model();
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        m.update(Duration::from_millis(500)).unwrap();
        let rotation = m.pose().bones[1].local.rotation;
        assert!((rotation - 45.0).abs() < 1e-3, "got {rotation}");
    }

    #[test]
    fn stopping_an_animation_that_is_not_playing_is_silent() {
        let mut m = model();
        m.stop_animation("wave");
        m.stop_animation("does-not-exist");
    }

    #[test]
    fn emitting_produces_drawable_geometry() {
        let mut m = model();
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        m.update(Duration::from_millis(100)).unwrap();
        let mut list = RenderList::new();
        m.emit(&mut list);
        assert_eq!(list.meshes().len(), 1);
        assert!(list.meshes()[0].is_well_formed());
    }

    #[test]
    fn bounds_cover_the_visible_geometry() {
        let m = model();
        let b = m.bounds();
        assert!(!b.is_empty());
        // The bounding box attachment spans 20x20 and the region 20x40.
        assert_close2(b.size(), Vec2::new(20.0, 40.0));
    }

    #[test]
    fn hit_testing_finds_the_bounding_box_attachment() {
        let m = model();
        assert_eq!(m.hit_test(0.0, 0.0), Some(HitAreaId("hit".into())));
        assert_eq!(m.hit_test(100.0, 100.0), None);
    }

    #[test]
    fn has_hit_areas_agrees_with_what_hit_test_can_show() {
        assert!(model().has_hit_areas());
        // Box present only in the (inactive) "blue" skin: not reachable.
        let mut ir = (*model().ir).clone();
        ir.skins[0].entries.retain(|e| e.attachment != AttachmentId(1));
        ir.skins[1].entries.push(SkinEntry { slot: SlotId(1), name: "hit".into(), attachment: AttachmentId(1) });
        ir.rebuild_derived();
        let mut m = GenericSpineModel::load(Arc::new(ir), "BlueOnly");
        assert!(!m.has_hit_areas());
        assert_eq!(m.hit_test(0.0, 0.0), None);
        m.set_expression("blue").unwrap();
        assert!(m.has_hit_areas());
        assert_eq!(m.hit_test(0.0, 0.0), Some(HitAreaId("hit".into())));
    }

    /// The image and box of `model` on an arm that only the "blue" skin
    /// switches on, by listing the hand two bones below it, and a second image
    /// that always shows.
    fn skin_bone_model() -> GenericSpineModel {
        let mut ir = (*model().ir).clone();
        let skin_bone = |name: &str, parent: u16| Bone { skin_required: true, ..Bone::new(name, Some(BoneId(parent))) };
        ir.bones[1] = skin_bone("arm", 0);
        ir.bones[1].setup.position = Vec2::new(100.0, 0.0);
        ir.bones.push(Bone::new("elbow", Some(BoneId(1))));
        ir.bones.push(skin_bone("hand", 2));
        ir.bones.push(skin_bone("finger", 3));
        ir.slots[1].bone = BoneId(1);
        ir.slots.push(Slot { setup_attachment: Some("body".into()), ..Slot::new("torso", BoneId(0)) });
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(2), name: "body".into(), attachment: AttachmentId(0) });
        // A handle past the end is passed over.
        ir.skins[1].bones = vec![BoneId(99), BoneId(3), BoneId(3)];
        ir.rebuild_derived();
        GenericSpineModel::load(Arc::new(ir), "Skins")
    }

    #[test]
    fn a_skin_bone_and_those_above_it_show_only_in_a_skin_that_lists_it() {
        let mut m = skin_bone_model();
        for (skin, on) in [("default", false), ("blue", true), ("default", false), ("blue", true)] {
            m.set_expression(skin).unwrap();
            m.update(Duration::ZERO).unwrap();
            let mut list = RenderList::new();
            m.emit(&mut list);
            assert_eq!(list.meshes().len(), if on { 2 } else { 1 }, "{skin}");
            assert_eq!(m.hit_test(100.0, 0.0), on.then(|| HitAreaId("hit".into())), "{skin}");
            assert_eq!(m.has_hit_areas(), on, "{skin}");
            assert_close2(m.bounds().size(), Vec2::new(if on { 120.0 } else { 20.0 }, 40.0));
            let active = [0, 1, 2, 3, 4].map(|b| m.pose().bone_active(BoneId(b)));
            assert_eq!(active, [true, on, true, on, false], "{skin}");
        }
    }

    #[test]
    fn a_skin_change_during_a_crossfade_keeps_the_new_activity() {
        let mut m = skin_bone_model();
        let mix = PlayOptions { mix_duration: Duration::from_secs(1), ..PlayOptions::looping() };
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        m.update(Duration::from_millis(100)).unwrap();
        m.play_animation("wave", mix.clone()).unwrap();
        m.update(Duration::from_millis(100)).unwrap();
        // The second switch fades out of the pose held from before the change.
        m.set_expression("blue").unwrap();
        m.play_animation("idle", mix).unwrap();
        m.update(Duration::from_millis(100)).unwrap();
        let mut list = RenderList::new();
        m.emit(&mut list);
        assert_eq!(list.meshes().len(), 2);
    }

    #[test]
    fn has_hit_areas_counts_a_box_an_animation_switches_on() {
        let mut ir = (*model().ir).clone();
        ir.slots[1].setup_attachment = None;
        ir.animations[0].timelines.push(Timeline::SlotAttachment {
            slot: SlotId(1),
            keys: vec![a2d_core::ir::spine::AttachmentKey { time: 0.0, name: Some("hit".into()) }],
        });
        ir.rebuild_derived();
        assert!(GenericSpineModel::load(Arc::new(ir.clone()), "T").has_hit_areas());
        // Never shown at all: no setup attachment and no timeline.
        ir.animations[0].timelines.pop();
        assert!(!GenericSpineModel::load(Arc::new(ir), "T").has_hit_areas());
    }

    #[test]
    fn posing_at_a_fixed_time_is_reproducible() {
        let mut a = model();
        let mut b = model();
        a.pose_at("idle", 0.25).unwrap();
        b.pose_at("idle", 0.25).unwrap();
        assert_eq!(a.pose().bones[1].local.rotation, b.pose().bones[1].local.rotation);
        assert!((a.pose().bones[1].local.rotation - 22.5).abs() < 1e-3);
    }

    #[test]
    fn posing_at_the_four_regression_timestamps_gives_four_distinct_poses() {
        let mut m = model();
        let mut seen = Vec::new();
        for t in [0.0f32, 0.25, 0.5, 1.0] {
            m.pose_at("idle", t).unwrap();
            seen.push(m.pose().bones[1].local.rotation);
        }
        assert_eq!(seen, vec![0.0, 22.5, 45.0, 90.0]);
    }

    #[test]
    fn the_default_animation_prefers_one_named_idle() {
        assert_eq!(model().default_animation(), Some("idle"));
    }

    #[test]
    fn pausing_freezes_playback() {
        let mut m = model();
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        m.update(Duration::from_millis(200)).unwrap();
        let frozen = m.pose().bones[1].local.rotation;
        m.set_paused(true);
        m.update(Duration::from_millis(500)).unwrap();
        assert_eq!(m.pose().bones[1].local.rotation, frozen);
        assert!(m.is_paused());
    }

    #[test]
    fn disposing_stops_playback_and_emits_nothing() {
        let mut m = model();
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        m.dispose();
        let mut list = RenderList::new();
        m.emit(&mut list);
        assert!(list.is_empty());
        assert!(matches!(m.update(Duration::ZERO), Err(RuntimeError::InvalidState(_))));
    }

    #[test]
    fn a_look_target_is_ignored_by_the_default_trait_method() {
        let mut m = model();
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        m.update(Duration::from_millis(100)).unwrap();
        let before = m.bounds();
        m.set_look_target(Some(Vec2::new(500.0, -500.0)));
        m.update(Duration::ZERO).unwrap();
        assert_close2(m.bounds().center(), before.center());
        assert_close2(m.bounds().size(), before.size());
        m.set_look_target(None);
    }

    #[test]
    fn disposing_twice_is_harmless() {
        let mut m = model();
        m.dispose();
        m.dispose();
    }

    #[test]
    fn model_scale_and_position_move_the_emitted_geometry() {
        let mut m = model();
        m.set_position(Vec2::new(100.0, 0.0));
        m.set_scale(Vec2::new(2.0, 2.0));
        m.update(Duration::ZERO).unwrap();
        let b = m.bounds();
        assert_close2(b.center(), Vec2::new(100.0, 0.0));
        assert_close2(b.size(), Vec2::new(40.0, 80.0));
    }

    #[test]
    fn model_alpha_multiplies_the_emitted_tint() {
        let mut m = model();
        m.alpha = 0.5;
        m.update(Duration::ZERO).unwrap();
        let mut list = RenderList::new();
        m.emit(&mut list);
        assert!((list.meshes()[0].color.a - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_queued_animation_follows_a_one_shot() {
        let mut m = model();
        m.play_animation("idle", PlayOptions::once()).unwrap();
        m.play_animation("wave", PlayOptions::looping().queued()).unwrap();
        for _ in 0..12 {
            m.update(Duration::from_millis(100)).unwrap();
        }
        let playing = m.state().track(0).unwrap().current().unwrap().animation;
        assert_eq!(m.ir().animations[playing].name, "wave");
    }

    #[test]
    fn current_animation_follows_play_takeover_end_and_stop() {
        let mut m = model();
        assert_eq!(m.current_animation(), None);
        m.play_animation("idle", PlayOptions::once().with_mix(Duration::from_millis(100))).unwrap();
        assert_eq!(m.current_animation(), Some("idle"));
        m.play_animation("wave", PlayOptions::looping().queued()).unwrap();
        assert_eq!(m.current_animation(), Some("idle"), "queued, not yet taken over");
        for _ in 0..12 {
            m.update(Duration::from_millis(100)).unwrap();
        }
        assert_eq!(m.current_animation(), Some("wave"));
        m.stop_animation("wave");
        assert_eq!(m.current_animation(), None);
        m.play_animation("idle", PlayOptions::once()).unwrap();
        for _ in 0..30 {
            m.update(Duration::from_millis(100)).unwrap();
        }
        assert_eq!(m.current_animation(), None, "a finished one-shot leaves the track empty");
    }

    #[test]
    fn a_queued_animation_takes_over_a_looping_one_at_its_wrap_through_the_model() {
        let mut m = model();
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        m.play_animation("wave", PlayOptions::looping().queued()).unwrap();
        m.update(Duration::from_millis(100)).unwrap();
        assert_eq!(m.current_animation(), Some("idle"));
        for _ in 0..60 {
            m.update(Duration::from_millis(100)).unwrap();
        }
        assert_eq!(m.current_animation(), Some("wave"));
    }

    #[test]
    fn a_handover_time_reaches_the_state_through_the_model() {
        let mut m = model();
        m.play_animation("idle", PlayOptions::looping()).unwrap();
        let at = Duration::from_millis(50);
        m.play_animation("wave", PlayOptions::looping().queued().with_handover_at(at)).unwrap();
        m.update(Duration::from_millis(20)).unwrap();
        assert_eq!(m.current_animation(), Some("idle"));
        m.update(Duration::from_millis(40)).unwrap();
        assert_eq!(m.current_animation(), Some("wave"));
    }

    /// A slot that shows the image sequence "a" of four frames, 10 to 40 wide,
    /// where frame 3 has no region. "b" has two of them and "plain" none; "own"
    /// and "lent" are meshes linked to "a", of which only "own" does not follow
    /// its timelines.
    fn sequence_ir() -> SpineIr {
        use a2d_core::ir::ids::AtlasRegionId;
        use a2d_core::ir::spine::{LinkedMesh, MeshAttachment, Sequence};
        let region = |i: u32| AtlasRegion {
            name: format!("f{i}"),
            page: AtlasPageId(0),
            xy: (100 * i, 0),
            size: (10 * (i + 1), 10),
            offset: (0, 0),
            original_size: (10 * (i + 1), 10),
            rotate_deg: 0,
            index: -1,
            splits: None,
            pads: None,
        };
        let sequence = |count, frames: &[Option<u32>]| Sequence {
            count,
            start: 0,
            digits: 0,
            setup_index: 1,
            frames: frames.iter().map(|f| f.map(AtlasRegionId)).collect(),
        };
        let all = sequence(4, &[Some(0), Some(1), Some(2)]);
        let image = |name: &str, own: u32, sequence: Option<Sequence>| Attachment {
            name: name.into(),
            kind: AttachmentKind::Region(RegionAttachment {
                path: name.into(),
                region: Some(AtlasRegionId(own)),
                position: Vec2::ZERO,
                rotation: 0.0,
                scale: Vec2::ONE,
                size: Vec2::new(20.0, 20.0),
                color: Rgba::WHITE,
                sequence,
            }),
        };
        let linked = |name: &str, inherit_timelines| Attachment {
            name: name.into(),
            kind: AttachmentKind::Mesh(MeshAttachment {
                path: name.into(),
                region: Some(AtlasRegionId(1)),
                uvs: vec![Vec2::ZERO, Vec2::new(1.0, 0.0), Vec2::ONE],
                triangles: vec![0, 1, 2],
                vertices: VertexData::Rigid(vec![Vec2::ZERO, Vec2::new(10.0, 0.0), Vec2::new(10.0, 10.0)]),
                hull_length: 3,
                edges: Vec::new(),
                size: Vec2::ZERO,
                color: Rgba::WHITE,
                linked_to: Some(LinkedMesh {
                    skin: None,
                    slot: SlotId(0),
                    parent: "a".into(),
                    inherit_timelines,
                    resolved: Some(AttachmentId(0)),
                }),
                sequence: Some(all.clone()),
            }),
        };
        let attachments = vec![
            image("a", 1, Some(all.clone())),
            image("b", 1, Some(sequence(2, &[Some(0), Some(1)]))),
            image("plain", 0, None),
            linked("lent", true),
            linked("own", false),
        ];
        let mut skin = Skin::new("default");
        skin.entries = (0..attachments.len() as u32)
            .map(|i| SkinEntry {
                slot: SlotId(0),
                name: attachments[i as usize].name.clone(),
                attachment: AttachmentId(i),
            })
            .collect();
        let mut ir = SpineIr {
            bones: vec![Bone::new("root", None)],
            slots: vec![Slot { setup_attachment: Some("a".into()), ..Slot::new("image", BoneId(0)) }],
            skins: vec![skin],
            attachments,
            atlas: Atlas {
                pages: vec![AtlasPage { size: Some((1000, 10)), ..AtlasPage::new("p.png") }],
                regions: (0..3).map(region).collect(),
            },
            ..Default::default()
        };
        ir.rebuild_derived();
        ir
    }

    /// A sequence timeline on the attachment "a".
    fn frame_keys(keys: &[(f32, SequenceMode, u32)]) -> Timeline {
        Timeline::Sequence {
            slot: SlotId(0),
            skin: a2d_core::ir::spine::DEFAULT_SKIN,
            attachment: AttachmentId(0),
            keys: keys.iter().map(|&(time, mode, index)| SequenceKey { time, mode, index, delay: 0.1 }).collect(),
        }
    }

    fn switch(keys: &[(f32, &str)]) -> Timeline {
        let keys = keys.iter().map(|&(time, n)| AttachmentKey { time, name: Some(n.into()) }).collect();
        Timeline::SlotAttachment { slot: SlotId(0), keys }
    }

    fn sequence_model(animations: Vec<Vec<Timeline>>) -> GenericSpineModel {
        let mut ir = sequence_ir();
        for (i, timelines) in animations.into_iter().enumerate() {
            let mut a = Animation { timelines, ..Animation::new(format!("{i}")) };
            a.duration = a.max_key_time();
            ir.animations.push(a);
        }
        GenericSpineModel::load(Arc::new(ir), "T")
    }

    /// The frame of the region that is drawn, by its place on the page.
    fn drawn(m: &GenericSpineModel) -> Option<u32> {
        let mut list = RenderList::new();
        m.emit(&mut list);
        let mesh = list.meshes().first()?;
        let left = mesh.uvs.iter().map(|uv| uv.x).fold(f32::MAX, f32::min);
        Some((left * 10.0).round() as u32)
    }

    fn drawn_at(m: &mut GenericSpineModel, animation: &str, time: f32) -> Option<u32> {
        m.pose_at(animation, time).unwrap();
        drawn(m)
    }

    /// A deform timeline on the attachment "a" that moves the first vertex to (3, 4).
    fn deform_keys() -> Timeline {
        let key = |time| a2d_core::ir::spine::DeformKey {
            time,
            offset: 0,
            values: vec![3.0, 4.0],
            interp: Interpolation::Linear,
        };
        Timeline::Deform {
            slot: SlotId(0),
            skin: a2d_core::ir::spine::DEFAULT_SKIN,
            attachment: AttachmentId(0),
            keys: vec![key(0.0), key(1.0)],
        }
    }

    #[test]
    fn a_crossfade_keeps_a_deform_that_both_meshes_follow() {
        let mut ir = sequence_ir();
        // A second mesh that follows "a", and the one that does not.
        let second = ir.attachments[3].clone();
        ir.attachments.push(Attachment { name: "lent2".into(), ..second });
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "lent2".into(), attachment: AttachmentId(5) });
        ir.rebuild_derived();
        for name in ["lent", "lent2", "own"] {
            let timelines = vec![switch(&[(0.0, name), (1.0, name)]), deform_keys()];
            ir.animations.push(Animation { duration: 1.0, timelines, ..Animation::new(name) });
        }
        let mut m = GenericSpineModel::load(Arc::new(ir), "T");
        let mix = PlayOptions { mix_duration: Duration::from_secs(1), ..PlayOptions::looping() };
        for (to, x) in [("lent2", 3.0), ("own", 0.0)] {
            m.play_animation("lent", PlayOptions::looping()).unwrap();
            m.update(Duration::from_millis(100)).unwrap();
            m.play_animation(to, mix.clone()).unwrap();
            m.update(Duration::from_millis(100)).unwrap();
            let mut list = RenderList::new();
            m.emit(&mut list);
            let at = list.meshes()[0].vertices[0].x;
            assert!((at - x).abs() < 1e-4, "to {to}: {at}");
        }
    }

    #[test]
    fn a_switch_drops_the_deform_of_a_mesh_with_other_timelines() {
        let mut pose = SkeletonPose::new(Arc::new(sequence_ir()));
        for (to, kept) in [("a", true), ("own", false)] {
            pose.set_slot_attachment(SlotId(0), Some("lent"));
            pose.slots[0].deform = vec![3.0, 4.0];
            pose.set_slot_attachment(SlotId(0), Some(to));
            assert_eq!(!pose.slots[0].deform.is_empty(), kept, "to {to}");
        }
    }

    #[test]
    fn a_deform_timeline_moves_the_linked_meshes_that_follow_it() {
        let mut m = sequence_model(vec![vec![switch(&[(0.0, "lent"), (1.0, "own")]), deform_keys()]]);
        for (time, first) in [(0.5, Vec2::new(3.0, 4.0)), (1.0, Vec2::ZERO)] {
            m.pose_at("0", time).unwrap();
            let mut list = RenderList::new();
            m.emit(&mut list);
            let at = list.meshes()[0].vertices[0];
            assert!((at - first).length() < 1e-4, "at {time}: {at:?}");
        }
    }

    #[test]
    fn a_sequence_plays_from_the_time_of_its_animation() {
        use SequenceMode::{Hold, Loop};
        let mut m = sequence_model(vec![vec![frame_keys(&[(0.2, Loop, 0), (1.0, Hold, 9)])]]);
        assert_eq!(drawn(&m), Some(1), "the setup frame");
        // The setup frame before the first key, then 0, 1, 2, and 3 has no region.
        let times = [0.0, 0.25, 0.35, 0.45, 0.55, 0.65];
        let shown = [Some(1), Some(0), Some(1), Some(2), None, Some(0)];
        assert_eq!(times.map(|t| drawn_at(&mut m, "0", t)), shown);
        // Scrubbed backwards.
        for (t, frame) in times.into_iter().zip(shown).rev() {
            assert_eq!(drawn_at(&mut m, "0", t), frame, "at {t}");
        }
        // A picked index past the last frame shows the last, which has none here.
        assert_eq!(drawn_at(&mut m, "0", 1.0), None);
        // The box is that of the frame that shows.
        m.pose_at("0", 0.45).unwrap();
        assert_close2(m.bounds().size(), Vec2::new(20.0, 20.0));
        let mut list = RenderList::new();
        m.emit(&mut list);
        assert_close2(list.meshes()[0].vertices[2] - list.meshes()[0].vertices[0], Vec2::new(20.0, 20.0));
        // Playing in steps of any size ends on the frame of the time reached.
        for steps in [1, 3, 25] {
            m.play_animation("0", PlayOptions::looping()).unwrap();
            for _ in 0..steps {
                m.update(Duration::from_secs_f32(0.45 / steps as f32)).unwrap();
            }
            assert_eq!(drawn(&m), Some(2), "{steps} steps");
        }
        assert!(!m.is_still(), "the picture changes between two keys");
    }

    #[test]
    fn a_trimmed_frame_keeps_the_attachment_in_place() {
        let mut ir = sequence_ir();
        ir.atlas.regions[2] =
            AtlasRegion { size: (10, 5), offset: (5, 5), original_size: (20, 10), ..ir.atlas.regions[2].clone() };
        let mut a = Animation::new("0");
        a.timelines.push(frame_keys(&[(0.0, SequenceMode::Hold, 2)]));
        ir.animations.push(a);
        let mut m = GenericSpineModel::load(Arc::new(ir), "T");
        m.pose_at("0", 0.0).unwrap();
        let b = m.bounds();
        assert_close2(b.min, Vec2::new(-5.0, 0.0));
        assert_close2(b.max, Vec2::new(5.0, 10.0));
    }

    #[test]
    fn a_sequence_timeline_acts_on_what_it_names_and_what_follows_it() {
        use SequenceMode::{Hold, Loop};
        let keys = || frame_keys(&[(0.0, Hold, 2)]);
        let mut m = sequence_model(vec![
            vec![switch(&[(0.0, "lent")]), keys()],
            vec![switch(&[(0.0, "own")]), keys()],
            vec![switch(&[(0.0, "b")]), keys()],
            vec![switch(&[(0.0, "plain")]), keys()],
        ]);
        assert_eq!(drawn_at(&mut m, "0", 0.0), Some(2), "a linked mesh that follows");
        assert_eq!(drawn_at(&mut m, "1", 0.0), Some(1), "one that does not");
        assert_eq!(drawn_at(&mut m, "2", 0.0), Some(1), "another attachment");
        assert_eq!(drawn_at(&mut m, "3", 0.0), Some(0), "one without a sequence");

        // The count is that of the shown mesh, not of the named attachment.
        let mut ir = (*m.ir).clone();
        if let AttachmentKind::Mesh(mesh) = &mut ir.attachments[3].kind {
            if let Some(s) = &mut mesh.sequence {
                s.count = 2;
            }
        }
        ir.animations[0].timelines[1] = frame_keys(&[(0.0, Loop, 2)]);
        // "b" has one image only, which any picked frame shows.
        if let AttachmentKind::Region(r) = &mut ir.attachments[1].kind {
            if let Some(s) = &mut r.sequence {
                s.frames.clear();
            }
        }
        ir.animations[2].timelines[1] = Timeline::Sequence {
            slot: SlotId(0),
            skin: a2d_core::ir::spine::DEFAULT_SKIN,
            attachment: AttachmentId(1),
            keys: vec![SequenceKey { time: 0.0, mode: Hold, index: 1, delay: 0.0 }],
        };
        let mut m = GenericSpineModel::load(Arc::new(ir), "T");
        assert_eq!(drawn_at(&mut m, "0", 0.0), Some(0));
        assert_eq!(drawn_at(&mut m, "2", 0.0), Some(1));
    }

    #[test]
    fn a_switch_of_attachment_drops_the_frame() {
        use SequenceMode::Hold;
        let mut m = sequence_model(vec![
            vec![frame_keys(&[(0.0, Hold, 2)]), switch(&[(0.0, "a")])],
            vec![switch(&[(0.0, "a"), (0.5, "b"), (1.0, "a")]), frame_keys(&[(0.0, Hold, 2)])],
        ]);
        // In "1" the switch comes before the frames, as the decoders order them.
        assert_eq!([0.0, 0.5, 1.0].map(|t| drawn_at(&mut m, "1", t)), [Some(2), Some(1), Some(2)]);

        m.pose_at("0", 0.0).unwrap();
        let mut pose = m.pose.clone();
        pose.set_slot_attachment(SlotId(0), Some("a"));
        assert_eq!(pose.slots[0].sequence_index, Some(2), "the same attachment keeps it");
        pose.set_slot_attachment(SlotId(0), Some("b"));
        assert_eq!(pose.slots[0].sequence_index, None);
        pose.set_slot_attachment(SlotId(0), Some("a"));
        assert_eq!(pose.slots[0].sequence_index, None, "and does not bring it back");

        // The mix strength plays no part, and before the first key nothing is picked.
        let mut a = Animation { timelines: vec![frame_keys(&[(0.5, Hold, 3)])], ..Animation::new("late") };
        a.duration = a.max_key_time();
        crate::spine::apply::apply_animation(&mut pose, &a, -1.0, 0.5, 0.5, MixBlend::Replace, &mut Vec::new());
        assert_eq!(pose.slots[0].sequence_index, Some(3));
        crate::spine::apply::apply_animation(&mut pose, &a, -1.0, 0.0, 1.0, MixBlend::Replace, &mut Vec::new());
        assert_eq!(pose.slots[0].sequence_index, Some(3), "a higher track leaves it");
        crate::spine::apply::apply_animation(&mut pose, &a, -1.0, 0.0, 1.0, MixBlend::Setup, &mut Vec::new());
        assert_eq!(pose.slots[0].sequence_index, None);
    }

    #[test]
    fn a_crossfade_takes_the_incoming_frame() {
        use SequenceMode::Hold;
        let mut m = sequence_model(vec![
            vec![frame_keys(&[(0.0, Hold, 2), (1.0, Hold, 2)])],
            vec![frame_keys(&[(0.0, Hold, 0), (1.0, Hold, 0)])],
            vec![switch(&[(0.0, "a"), (1.0, "a")])],
        ]);
        let mix = PlayOptions { mix_duration: Duration::from_secs(1), ..PlayOptions::looping() };
        let mut frames = Vec::new();
        // The last keys no frame: the setup one shows from the first faded frame.
        for (name, opts) in [("0", PlayOptions::looping()), ("1", mix.clone()), ("2", mix)] {
            m.play_animation(name, opts).unwrap();
            m.update(Duration::from_millis(100)).unwrap();
            frames.push(drawn(&m));
        }
        assert_eq!(frames, [Some(2), Some(0), Some(1)]);
    }
}
