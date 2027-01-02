//! Deterministic encoding of the Generic Spine IR into `model.bin`.
//!
//! Field order here *is* the format. Adding, removing or reordering a field is
//! a layout change: bump [`crate::FORMAT_VERSION`] and handle the old layout in
//! the reader, or every existing package stops loading.
//!
//! Derived data (`constraint_order`, sort invariants) is not written. It is
//! rebuilt on load, which keeps the file smaller and makes it impossible for a
//! package to contain a derived value that disagrees with its source.

use a2d_core::ir::atlas::{Atlas, AtlasPage, AtlasRegion, TextureFilter, TextureWrap};
use a2d_core::ir::ids::{
    AtlasPageId, AtlasRegionId, AttachmentId, BoneId, EventId, IkConstraintId, PathConstraintId, PhysicsConstraintId,
    SkinId, SlotId, TransformConstraintId,
};
use a2d_core::ir::spine::*;
use a2d_core::math::Bezier;
use a2d_core::{BlendMode, DecodeError, Interpolation, Rgb, Rgba, Vec2};

use crate::bin_io::{Reader, Writer};

/// First format with physics constraints, the reference scale, the two
/// behaviour flags of constraints, inherit keys and one curve per constraint
/// value.
const PHYSICS_FORMAT: u32 = 21;

/// First format that says whether bones keep what constraints gave them.
const KEEPS_CONSTRAINED_FORMAT: u32 = 22;

/// First format with the frames of sequences and sequence timelines.
const SEQUENCE_FORMAT: u32 = 23;

/// First format with the constraints that skins list.
const SKIN_CONSTRAINTS_FORMAT: u32 = 24;

/// Writes a whole skeleton.
pub fn write(w: &mut Writer, ir: &SpineIr) {
    write_metadata(w, &ir.metadata);
    w.f32(ir.reference_scale);
    w.seq(&ir.bones, write_bone);
    w.seq(&ir.slots, write_slot);
    w.seq(&ir.skins, write_skin);
    w.seq(&ir.attachments, write_attachment);
    w.seq(&ir.ik_constraints, write_ik);
    w.seq(&ir.transform_constraints, write_transform);
    w.seq(&ir.path_constraints, write_path);
    w.seq(&ir.physics_constraints, write_physics);
    w.seq(&ir.events, write_event_data);
    w.seq(&ir.animations, write_animation);
    write_atlas(w, &ir.atlas);
    w.bool(ir.keeps_constrained);
}

/// Reads a whole skeleton written as format `version` and restores its derived
/// invariants.
pub fn read(r: &mut Reader<'_>, version: u32) -> Result<SpineIr, DecodeError> {
    let new = version >= PHYSICS_FORMAT;
    let mut ir = SpineIr {
        metadata: read_metadata(r)?,
        reference_scale: if new { r.f32()? } else { DEFAULT_REFERENCE_SCALE },
        bones: r.seq("bone", 24, read_bone)?,
        slots: r.seq("slot", 16, read_slot)?,
        skins: r.seq("skin", 8, |r| read_skin(r, version))?,
        attachments: r.seq("attachment", 8, |r| read_attachment(r, version))?,
        ik_constraints: r.seq("ik constraint", 24, |r| read_ik(r, version))?,
        transform_constraints: r.seq("transform constraint", 48, |r| read_transform(r, version))?,
        path_constraints: r.seq("path constraint", 32, read_path)?,
        physics_constraints: if new { r.seq("physics constraint", 32, read_physics)? } else { Vec::new() },
        events: r.seq("event", 16, read_event_data)?,
        animations: r.seq("animation", 8, |r| read_animation(r, version))?,
        atlas: read_atlas(r)?,
        keeps_constrained: version >= KEEPS_CONSTRAINED_FORMAT && r.bool()?,
        constraint_order: Vec::new(),
    };
    if version < SKIN_CONSTRAINTS_FORMAT {
        // No skin lists a constraint here, so each acts in every skin, as it did.
        ir.ik_constraints.iter_mut().for_each(|c| c.skin_required = false);
        ir.transform_constraints.iter_mut().for_each(|c| c.skin_required = false);
        ir.path_constraints.iter_mut().for_each(|c| c.skin_required = false);
        ir.physics_constraints.iter_mut().for_each(|c| c.skin_required = false);
    }
    ir.check_handles()?;
    ir.rebuild_derived();
    validate_references(&ir)?;
    if let Some(problem) = ir.frame_geometry_problem() {
        return Err(DecodeError::corrupt(problem));
    }
    Ok(ir)
}

/// Rejects handles that point outside their arena.
///
/// A package is not trusted input in the security sense, but it can be stale or
/// hand-edited, and an out-of-range handle would otherwise surface as silently
/// missing geometry much later.
fn validate_references(ir: &SpineIr) -> Result<(), DecodeError> {
    let fail = |what: String| Err(DecodeError::corrupt(what));
    for (i, bone) in ir.bones.iter().enumerate() {
        if let Some(parent) = bone.parent {
            if parent.index() >= ir.bones.len() {
                return fail(format!("bone {i} names parent {} which does not exist", parent.0));
            }
            if parent.index() >= i {
                return fail(format!("bone {i} names parent {} which is not before it", parent.0));
            }
        }
    }
    for (i, slot) in ir.slots.iter().enumerate() {
        if slot.bone.index() >= ir.bones.len() {
            return fail(format!("slot {i} targets bone {} which does not exist", slot.bone.0));
        }
    }
    for skin in &ir.skins {
        if let Some(b) = skin.bones.iter().find(|b| b.index() >= ir.bones.len()) {
            return fail(format!("skin {:?} lists bone {} which does not exist", skin.name, b.0));
        }
        for &(kind, index) in &skin.constraints {
            if usize::from(index) >= ir.constraint_count(kind) {
                let kind = kind.as_str();
                return fail(format!("skin {:?} lists {kind} constraint {index} which does not exist", skin.name));
            }
        }
        for entry in &skin.entries {
            if entry.slot.index() >= ir.slots.len() {
                return fail(format!("skin {:?} binds to slot {} which does not exist", skin.name, entry.slot.0));
            }
            if entry.attachment.index() >= ir.attachments.len() {
                return fail(format!(
                    "skin {:?} binds attachment {} which does not exist",
                    skin.name, entry.attachment.0
                ));
            }
        }
    }
    // The runtime indexes the bone arena directly with a constraint's bones and
    // target, so a dangling one would panic at playback rather than degrade.
    let missing_bone = |kind: &str, name: &str, bones: &[BoneId], target: Option<BoneId>| {
        let dangling = bones.iter().copied().chain(target).find(|b| b.index() >= ir.bones.len());
        match dangling {
            Some(b) => fail(format!("{kind} constraint {name:?} names bone {} which does not exist", b.0)),
            None => Ok(()),
        }
    };
    for c in &ir.ik_constraints {
        missing_bone("ik", &c.name, &c.bones, Some(c.target))?;
    }
    for c in &ir.transform_constraints {
        missing_bone("transform", &c.name, &c.bones, Some(c.target))?;
    }
    for c in &ir.path_constraints {
        missing_bone("path", &c.name, &c.bones, None)?;
        if c.target_slot.index() >= ir.slots.len() {
            return fail(format!("path constraint {:?} targets slot {} which does not exist", c.name, c.target_slot.0));
        }
    }
    for c in &ir.physics_constraints {
        missing_bone("physics", &c.name, &[c.bone], None)?;
    }
    for timeline in ir.animations.iter().flat_map(|a| &a.timelines) {
        if let Timeline::Physics { constraint: Some(id), .. } | Timeline::PhysicsReset { constraint: Some(id), .. } =
            timeline
        {
            if id.index() >= ir.physics_constraints.len() {
                return fail(format!("a timeline names physics constraint {} which does not exist", id.0));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- metadata

fn write_metadata(w: &mut Writer, m: &SkeletonMetadata) {
    w.opt_str(m.name.as_deref());
    w.str(&m.source_version);
    w.opt_str(m.hash.as_deref());
    write_vec2(w, m.origin);
    write_vec2(w, m.size);
    w.opt(m.fps, |w, v| w.f32(v));
    w.opt_str(m.images_path.as_deref());
    w.opt_str(m.audio_path.as_deref());
}

fn read_metadata(r: &mut Reader<'_>) -> Result<SkeletonMetadata, DecodeError> {
    Ok(SkeletonMetadata {
        name: r.opt_str()?,
        source_version: r.str()?,
        hash: r.opt_str()?,
        origin: read_vec2(r)?,
        size: read_vec2(r)?,
        fps: r.opt(|r| r.f32())?,
        images_path: r.opt_str()?,
        audio_path: r.opt_str()?,
    })
}

// ---------------------------------------------------------------- primitives

fn write_vec2(w: &mut Writer, v: Vec2) {
    w.f32(v.x);
    w.f32(v.y);
}

fn read_vec2(r: &mut Reader<'_>) -> Result<Vec2, DecodeError> {
    Ok(Vec2::new(r.f32()?, r.f32()?))
}

fn write_rgba(w: &mut Writer, c: Rgba) {
    w.f32(c.r);
    w.f32(c.g);
    w.f32(c.b);
    w.f32(c.a);
}

fn read_rgba(r: &mut Reader<'_>) -> Result<Rgba, DecodeError> {
    Ok(Rgba::new(r.f32()?, r.f32()?, r.f32()?, r.f32()?))
}

fn write_rgb(w: &mut Writer, c: Rgb) {
    w.f32(c.r);
    w.f32(c.g);
    w.f32(c.b);
}

fn read_rgb(r: &mut Reader<'_>) -> Result<Rgb, DecodeError> {
    Ok(Rgb::new(r.f32()?, r.f32()?, r.f32()?))
}

fn write_interp(w: &mut Writer, i: Interpolation) {
    match i {
        Interpolation::Linear => w.u8(0),
        Interpolation::Stepped => w.u8(1),
        Interpolation::Bezier(b) => {
            w.u8(2);
            w.f32(b.cx1);
            w.f32(b.cy1);
            w.f32(b.cx2);
            w.f32(b.cy2);
        }
    }
}

fn read_interp(r: &mut Reader<'_>) -> Result<Interpolation, DecodeError> {
    match r.u8()? {
        0 => Ok(Interpolation::Linear),
        1 => Ok(Interpolation::Stepped),
        2 => Ok(Interpolation::Bezier(Bezier::new(r.f32()?, r.f32()?, r.f32()?, r.f32()?))),
        other => Err(DecodeError::corrupt(format!("unknown interpolation tag {other}"))),
    }
}

fn write_blend(w: &mut Writer, b: BlendMode) {
    w.u8(match b {
        BlendMode::Normal => 0,
        BlendMode::Additive => 1,
        BlendMode::Multiply => 2,
        BlendMode::Screen => 3,
    });
}

fn read_blend(r: &mut Reader<'_>) -> Result<BlendMode, DecodeError> {
    Ok(match r.u8()? {
        0 => BlendMode::Normal,
        1 => BlendMode::Additive,
        2 => BlendMode::Multiply,
        3 => BlendMode::Screen,
        other => return Err(DecodeError::corrupt(format!("unknown blend mode tag {other}"))),
    })
}

// ---------------------------------------------------------------- skeleton

fn write_bone(w: &mut Writer, b: &Bone) {
    w.str(&b.name);
    w.opt(b.parent, |w, id| w.u16(id.0));
    w.f32(b.length);
    write_vec2(w, b.setup.position);
    w.f32(b.setup.rotation);
    write_vec2(w, b.setup.scale);
    write_vec2(w, b.setup.shear);
    write_inherit(w, b.inherit);
    w.bool(b.skin_required);
}

fn read_bone(r: &mut Reader<'_>) -> Result<Bone, DecodeError> {
    let name = r.str()?;
    let parent = r.opt(|r| r.u16())?.map(BoneId);
    let length = r.f32()?;
    let position = read_vec2(r)?;
    let rotation = r.f32()?;
    let scale = read_vec2(r)?;
    let shear = read_vec2(r)?;
    let inherit = read_inherit(r)?;
    Ok(Bone {
        name,
        parent,
        length,
        setup: BoneLocal { position, rotation, scale, shear },
        inherit,
        skin_required: r.bool()?,
    })
}

fn write_inherit(w: &mut Writer, inherit: TransformInherit) {
    w.u8(match inherit {
        TransformInherit::Normal => 0,
        TransformInherit::OnlyTranslation => 1,
        TransformInherit::NoRotationOrReflection => 2,
        TransformInherit::NoScale => 3,
        TransformInherit::NoScaleOrReflection => 4,
    });
}

fn read_inherit(r: &mut Reader<'_>) -> Result<TransformInherit, DecodeError> {
    let ordinal = u32::from(r.u8()?);
    TransformInherit::from_ordinal(ordinal)
        .ok_or_else(|| DecodeError::corrupt(format!("unknown transform inherit tag {ordinal}")))
}

fn write_slot(w: &mut Writer, s: &Slot) {
    w.str(&s.name);
    w.u16(s.bone.0);
    write_rgba(w, s.color);
    w.opt(s.dark_color, write_rgb);
    w.opt_str(s.setup_attachment.as_deref());
    write_blend(w, s.blend_mode);
}

fn read_slot(r: &mut Reader<'_>) -> Result<Slot, DecodeError> {
    Ok(Slot {
        name: r.str()?,
        bone: BoneId(r.u16()?),
        color: read_rgba(r)?,
        dark_color: r.opt(read_rgb)?,
        setup_attachment: r.opt_str()?,
        blend_mode: read_blend(r)?,
    })
}

fn write_skin(w: &mut Writer, s: &Skin) {
    w.str(&s.name);
    w.seq(&s.entries, |w, e| {
        w.u16(e.slot.0);
        w.str(&e.name);
        w.u32(e.attachment.0);
    });
    w.seq(&s.bones, |w, b| w.u16(b.0));
    w.seq(&s.constraints, |w, &(kind, index)| {
        w.u8(match kind {
            ConstraintKind::Ik => 0,
            ConstraintKind::Transform => 1,
            ConstraintKind::Path => 2,
            ConstraintKind::Physics => 3,
        });
        w.u16(index);
    });
}

fn read_constraint_ref(r: &mut Reader<'_>) -> Result<(ConstraintKind, u16), DecodeError> {
    let kind = match r.u8()? {
        0 => ConstraintKind::Ik,
        1 => ConstraintKind::Transform,
        2 => ConstraintKind::Path,
        3 => ConstraintKind::Physics,
        other => return Err(DecodeError::corrupt(format!("unknown constraint kind {other}"))),
    };
    Ok((kind, r.u16()?))
}

fn read_skin(r: &mut Reader<'_>, version: u32) -> Result<Skin, DecodeError> {
    Ok(Skin {
        name: r.str()?,
        entries: r.seq("skin entry", 10, |r| {
            Ok(SkinEntry { slot: SlotId(r.u16()?), name: r.str()?, attachment: AttachmentId(r.u32()?) })
        })?,
        bones: r.seq("skin bone", 2, |r| Ok(BoneId(r.u16()?)))?,
        constraints: if version >= SKIN_CONSTRAINTS_FORMAT {
            r.seq("skin constraint", 3, read_constraint_ref)?
        } else {
            Vec::new()
        },
    })
}

// ---------------------------------------------------------------- attachments

fn write_vertices(w: &mut Writer, v: &VertexData) {
    match v {
        VertexData::Rigid(positions) => {
            w.u8(0);
            w.seq(positions, |w, p| write_vec2(w, *p));
        }
        VertexData::Weighted(weighted) => {
            w.u8(1);
            w.u32_seq(&weighted.offsets);
            w.seq(&weighted.influences, |w, i| {
                w.u16(i.bone.0);
                write_vec2(w, i.position);
                w.f32(i.weight);
            });
        }
    }
}

fn read_vertices(r: &mut Reader<'_>) -> Result<VertexData, DecodeError> {
    match r.u8()? {
        0 => Ok(VertexData::Rigid(r.seq("vertex", 8, read_vec2)?)),
        1 => {
            let offsets = r.u32_seq()?;
            let influences = r.seq("influence", 14, |r| {
                Ok(VertexInfluence { bone: BoneId(r.u16()?), position: read_vec2(r)?, weight: r.f32()? })
            })?;
            let weighted = WeightedVertices { offsets, influences };
            if !weighted.is_well_formed() {
                return Err(DecodeError::corrupt("weighted vertex offsets are not a valid CSR layout"));
            }
            Ok(VertexData::Weighted(weighted))
        }
        other => Err(DecodeError::corrupt(format!("unknown vertex layout tag {other}"))),
    }
}

fn write_sequence(w: &mut Writer, s: &Sequence) {
    w.u32(s.count);
    w.u32(s.start);
    w.u32(s.digits);
    w.u32(s.setup_index);
    w.seq(&s.frames, |w, f| w.opt(*f, |w, id| w.u32(id.0)));
}

fn read_sequence(r: &mut Reader<'_>, version: u32) -> Result<Sequence, DecodeError> {
    let (count, start, digits, setup_index) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    let frames = if version >= SEQUENCE_FORMAT {
        r.seq("sequence frame", 1, |r| Ok(r.opt(|r| r.u32())?.map(AtlasRegionId)))?
    } else {
        Vec::new()
    };
    Ok(Sequence { count, start, digits, setup_index, frames })
}

fn write_attachment(w: &mut Writer, a: &Attachment) {
    w.str(&a.name);
    match &a.kind {
        AttachmentKind::Region(r) => {
            w.u8(0);
            w.str(&r.path);
            w.opt(r.region, |w, id| w.u32(id.0));
            write_vec2(w, r.position);
            w.f32(r.rotation);
            write_vec2(w, r.scale);
            write_vec2(w, r.size);
            write_rgba(w, r.color);
            w.opt(r.sequence.as_ref(), write_sequence);
        }
        AttachmentKind::Mesh(m) => {
            w.u8(1);
            w.str(&m.path);
            w.opt(m.region, |w, id| w.u32(id.0));
            w.seq(&m.uvs, |w, uv| write_vec2(w, *uv));
            w.u16_seq(&m.triangles);
            write_vertices(w, &m.vertices);
            w.u32(m.hull_length);
            w.u16_seq(&m.edges);
            write_vec2(w, m.size);
            write_rgba(w, m.color);
            w.opt(m.linked_to.as_ref(), |w, link| {
                w.opt_str(link.skin.as_deref());
                w.u16(link.slot.0);
                w.str(&link.parent);
                w.bool(link.inherit_timelines);
                w.opt(link.resolved, |w, id| w.u32(id.0));
            });
            w.opt(m.sequence.as_ref(), write_sequence);
        }
        AttachmentKind::Clipping(c) => {
            w.u8(2);
            w.opt(c.end_slot, |w, id| w.u16(id.0));
            write_vertices(w, &c.vertices);
            write_rgba(w, c.color);
        }
        AttachmentKind::BoundingBox(b) => {
            w.u8(3);
            write_vertices(w, &b.vertices);
            write_rgba(w, b.color);
        }
        AttachmentKind::Point(p) => {
            w.u8(4);
            write_vec2(w, p.position);
            w.f32(p.rotation);
            write_rgba(w, p.color);
        }
        AttachmentKind::Path(p) => {
            w.u8(5);
            w.bool(p.closed);
            w.bool(p.constant_speed);
            w.f32_seq(&p.lengths);
            write_vertices(w, &p.vertices);
            write_rgba(w, p.color);
        }
    }
}

fn read_attachment(r: &mut Reader<'_>, version: u32) -> Result<Attachment, DecodeError> {
    let name = r.str()?;
    let kind = match r.u8()? {
        0 => AttachmentKind::Region(RegionAttachment {
            path: r.str()?,
            region: r.opt(|r| r.u32())?.map(AtlasRegionId),
            position: read_vec2(r)?,
            rotation: r.f32()?,
            scale: read_vec2(r)?,
            size: read_vec2(r)?,
            color: read_rgba(r)?,
            sequence: r.opt(|r| read_sequence(r, version))?,
        }),
        1 => AttachmentKind::Mesh(MeshAttachment {
            path: r.str()?,
            region: r.opt(|r| r.u32())?.map(AtlasRegionId),
            uvs: r.seq("uv", 8, read_vec2)?,
            triangles: r.u16_seq()?,
            vertices: read_vertices(r)?,
            hull_length: r.u32()?,
            edges: r.u16_seq()?,
            size: read_vec2(r)?,
            color: read_rgba(r)?,
            linked_to: r.opt(|r| {
                Ok(LinkedMesh {
                    skin: r.opt_str()?,
                    slot: SlotId(r.u16()?),
                    parent: r.str()?,
                    inherit_timelines: r.bool()?,
                    resolved: r.opt(|r| r.u32())?.map(AttachmentId),
                })
            })?,
            sequence: r.opt(|r| read_sequence(r, version))?,
        }),
        2 => AttachmentKind::Clipping(ClippingAttachment {
            end_slot: r.opt(|r| r.u16())?.map(SlotId),
            vertices: read_vertices(r)?,
            color: read_rgba(r)?,
        }),
        3 => AttachmentKind::BoundingBox(BoundingBoxAttachment { vertices: read_vertices(r)?, color: read_rgba(r)? }),
        4 => {
            AttachmentKind::Point(PointAttachment { position: read_vec2(r)?, rotation: r.f32()?, color: read_rgba(r)? })
        }
        5 => AttachmentKind::Path(PathAttachment {
            closed: r.bool()?,
            constant_speed: r.bool()?,
            lengths: r.f32_seq()?,
            vertices: read_vertices(r)?,
            color: read_rgba(r)?,
        }),
        other => return Err(DecodeError::corrupt(format!("unknown attachment tag {other}"))),
    };
    if let AttachmentKind::Mesh(m) = &kind {
        // The renderer draws a mesh only if its triangles index its own vertices.
        let n = m.uvs.len();
        if m.vertices.vertex_count() != n
            || m.triangles.len() % 3 != 0
            || m.triangles.iter().any(|&t| usize::from(t) >= n)
        {
            return Err(DecodeError::corrupt(format!(
                "mesh {name:?}: its triangles or vertices do not match its {n} uvs"
            )));
        }
    }
    Ok(Attachment { name, kind })
}

// ---------------------------------------------------------------- constraints

fn write_ik(w: &mut Writer, c: &IkConstraint) {
    w.str(&c.name);
    w.u32(c.order);
    w.bool(c.skin_required);
    w.seq(&c.bones, |w, b| w.u16(b.0));
    w.u16(c.target.0);
    w.f32(c.mix);
    w.f32(c.softness);
    w.bool(c.bend_positive);
    w.bool(c.compress);
    w.bool(c.stretch);
    w.bool(c.uniform);
    w.bool(c.stretch_zeroes_child_y);
}

fn read_ik(r: &mut Reader<'_>, version: u32) -> Result<IkConstraint, DecodeError> {
    let mut c = IkConstraint {
        name: r.str()?,
        order: r.u32()?,
        skin_required: r.bool()?,
        bones: r.seq("ik bone", 2, |r| Ok(BoneId(r.u16()?)))?,
        target: BoneId(r.u16()?),
        mix: r.f32()?,
        softness: r.f32()?,
        bend_positive: r.bool()?,
        compress: r.bool()?,
        stretch: r.bool()?,
        uniform: r.bool()?,
        stretch_zeroes_child_y: if version >= PHYSICS_FORMAT { r.bool()? } else { false },
    };
    // Older packages kept the flag of sources whose two-bone solver ignores it.
    if version < PHYSICS_FORMAT && c.bones.len() >= 2 {
        c.uniform = false;
    }
    Ok(c)
}

fn write_transform(w: &mut Writer, c: &TransformConstraint) {
    w.str(&c.name);
    w.u32(c.order);
    w.bool(c.skin_required);
    w.seq(&c.bones, |w, b| w.u16(b.0));
    w.u16(c.target.0);
    for v in [c.offset_rotation, c.offset_x, c.offset_y, c.offset_scale_x, c.offset_scale_y, c.offset_shear_y] {
        w.f32(v);
    }
    for v in [c.mix_rotate, c.mix_x, c.mix_y, c.mix_scale_x, c.mix_scale_y, c.mix_shear_y] {
        w.f32(v);
    }
    w.bool(c.relative);
    w.bool(c.local);
    w.bool(c.shortest_turn);
}

fn read_transform(r: &mut Reader<'_>, version: u32) -> Result<TransformConstraint, DecodeError> {
    Ok(TransformConstraint {
        name: r.str()?,
        order: r.u32()?,
        skin_required: r.bool()?,
        bones: r.seq("transform bone", 2, |r| Ok(BoneId(r.u16()?)))?,
        target: BoneId(r.u16()?),
        offset_rotation: r.f32()?,
        offset_x: r.f32()?,
        offset_y: r.f32()?,
        offset_scale_x: r.f32()?,
        offset_scale_y: r.f32()?,
        offset_shear_y: r.f32()?,
        mix_rotate: r.f32()?,
        mix_x: r.f32()?,
        mix_y: r.f32()?,
        mix_scale_x: r.f32()?,
        mix_scale_y: r.f32()?,
        mix_shear_y: r.f32()?,
        relative: r.bool()?,
        local: r.bool()?,
        shortest_turn: if version >= PHYSICS_FORMAT { r.bool()? } else { true },
    })
}

fn write_path(w: &mut Writer, c: &PathConstraint) {
    w.str(&c.name);
    w.u32(c.order);
    w.bool(c.skin_required);
    w.seq(&c.bones, |w, b| w.u16(b.0));
    w.u16(c.target_slot.0);
    w.u8(match c.position_mode {
        PathPositionMode::Fixed => 0,
        PathPositionMode::Percent => 1,
    });
    w.u8(match c.spacing_mode {
        PathSpacingMode::Length => 0,
        PathSpacingMode::Fixed => 1,
        PathSpacingMode::Percent => 2,
        PathSpacingMode::Proportional => 3,
    });
    w.u8(match c.rotate_mode {
        PathRotateMode::Tangent => 0,
        PathRotateMode::Chain => 1,
        PathRotateMode::ChainScale => 2,
    });
    for v in [c.offset_rotation, c.position, c.spacing, c.mix_rotate, c.mix_x, c.mix_y] {
        w.f32(v);
    }
}

fn read_path(r: &mut Reader<'_>) -> Result<PathConstraint, DecodeError> {
    let name = r.str()?;
    let order = r.u32()?;
    let skin_required = r.bool()?;
    let bones = r.seq("path bone", 2, |r| Ok(BoneId(r.u16()?)))?;
    let target_slot = SlotId(r.u16()?);
    let position_mode = match r.u8()? {
        0 => PathPositionMode::Fixed,
        1 => PathPositionMode::Percent,
        other => return Err(DecodeError::corrupt(format!("unknown path position mode {other}"))),
    };
    let spacing_mode = match r.u8()? {
        0 => PathSpacingMode::Length,
        1 => PathSpacingMode::Fixed,
        2 => PathSpacingMode::Percent,
        3 => PathSpacingMode::Proportional,
        other => return Err(DecodeError::corrupt(format!("unknown path spacing mode {other}"))),
    };
    let rotate_mode = match r.u8()? {
        0 => PathRotateMode::Tangent,
        1 => PathRotateMode::Chain,
        2 => PathRotateMode::ChainScale,
        other => return Err(DecodeError::corrupt(format!("unknown path rotate mode {other}"))),
    };
    Ok(PathConstraint {
        name,
        order,
        skin_required,
        bones,
        target_slot,
        position_mode,
        spacing_mode,
        rotate_mode,
        offset_rotation: r.f32()?,
        position: r.f32()?,
        spacing: r.f32()?,
        mix_rotate: r.f32()?,
        mix_x: r.f32()?,
        mix_y: r.f32()?,
    })
}

fn write_physics(w: &mut Writer, c: &PhysicsConstraint) {
    w.str(&c.name);
    w.u32(c.order);
    w.bool(c.skin_required);
    w.u16(c.bone.0);
    for v in [c.x, c.y, c.rotate, c.scale_x, c.shear_x, c.limit] {
        w.f32(v);
    }
    w.u8(c.fps);
    for v in [c.inertia, c.strength, c.damping, c.mass_inverse, c.wind, c.gravity, c.mix] {
        w.f32(v);
    }
    for v in [
        c.inertia_global,
        c.strength_global,
        c.damping_global,
        c.mass_global,
        c.wind_global,
        c.gravity_global,
        c.mix_global,
    ] {
        w.bool(v);
    }
}

fn read_physics(r: &mut Reader<'_>) -> Result<PhysicsConstraint, DecodeError> {
    let c = PhysicsConstraint {
        name: r.str()?,
        order: r.u32()?,
        skin_required: r.bool()?,
        bone: BoneId(r.u16()?),
        x: r.f32()?,
        y: r.f32()?,
        rotate: r.f32()?,
        scale_x: r.f32()?,
        shear_x: r.f32()?,
        limit: r.f32()?,
        fps: r.u8()?,
        inertia: r.f32()?,
        strength: r.f32()?,
        damping: r.f32()?,
        mass_inverse: r.f32()?,
        wind: r.f32()?,
        gravity: r.f32()?,
        mix: r.f32()?,
        inertia_global: r.bool()?,
        strength_global: r.bool()?,
        damping_global: r.bool()?,
        mass_global: r.bool()?,
        wind_global: r.bool()?,
        gravity_global: r.bool()?,
        mix_global: r.bool()?,
    };
    // A simulation of no steps a second would never catch up with the time.
    if c.fps == 0 {
        return Err(DecodeError::corrupt(format!("physics constraint {:?} takes 0 steps a second", c.name)));
    }
    Ok(c)
}

// ---------------------------------------------------------------- animations

fn write_event_data(w: &mut Writer, e: &EventData) {
    w.str(&e.name);
    w.i32(e.int_value);
    w.f32(e.float_value);
    w.str(&e.string_value);
    w.opt_str(e.audio_path.as_deref());
    w.f32(e.volume);
    w.f32(e.balance);
}

fn read_event_data(r: &mut Reader<'_>) -> Result<EventData, DecodeError> {
    Ok(EventData {
        name: r.str()?,
        int_value: r.i32()?,
        float_value: r.f32()?,
        string_value: r.str()?,
        audio_path: r.opt_str()?,
        volume: r.f32()?,
        balance: r.f32()?,
    })
}

fn write_axes(w: &mut Writer, a: Axes) {
    w.u8(match a {
        Axes::Both => 0,
        Axes::X => 1,
        Axes::Y => 2,
    });
}

fn read_axes(r: &mut Reader<'_>) -> Result<Axes, DecodeError> {
    Ok(match r.u8()? {
        0 => Axes::Both,
        1 => Axes::X,
        2 => Axes::Y,
        other => return Err(DecodeError::corrupt(format!("unknown axis mask tag {other}"))),
    })
}

fn write_channels(w: &mut Writer, c: ColorChannels) {
    w.u8(match c {
        ColorChannels::Rgba => 0,
        ColorChannels::Rgb => 1,
    });
}

fn read_channels(r: &mut Reader<'_>) -> Result<ColorChannels, DecodeError> {
    Ok(match r.u8()? {
        0 => ColorChannels::Rgba,
        1 => ColorChannels::Rgb,
        other => return Err(DecodeError::corrupt(format!("unknown colour channel tag {other}"))),
    })
}

fn write_animation(w: &mut Writer, a: &Animation) {
    w.str(&a.name);
    w.f32(a.duration);
    w.seq(&a.timelines, write_timeline);
}

fn read_animation(r: &mut Reader<'_>, version: u32) -> Result<Animation, DecodeError> {
    Ok(Animation {
        name: r.str()?,
        duration: r.f32()?,
        timelines: r.seq("timeline", 5, |r| read_timeline(r, version))?,
    })
}

/// The curves of one constraint key. Older formats hold one for all values.
fn read_curves<const N: usize>(r: &mut Reader<'_>, version: u32) -> Result<[Interpolation; N], DecodeError> {
    let mut curves = [read_interp(r)?; N];
    if version >= PHYSICS_FORMAT {
        for curve in curves.iter_mut().skip(1) {
            *curve = read_interp(r)?;
        }
    }
    Ok(curves)
}

fn write_physics_property(w: &mut Writer, p: PhysicsProperty) {
    w.u8(match p {
        PhysicsProperty::Inertia => 0,
        PhysicsProperty::Strength => 1,
        PhysicsProperty::Damping => 2,
        PhysicsProperty::Mass => 3,
        PhysicsProperty::Wind => 4,
        PhysicsProperty::Gravity => 5,
        PhysicsProperty::Mix => 6,
    });
}

fn read_physics_property(r: &mut Reader<'_>) -> Result<PhysicsProperty, DecodeError> {
    Ok(match r.u8()? {
        0 => PhysicsProperty::Inertia,
        1 => PhysicsProperty::Strength,
        2 => PhysicsProperty::Damping,
        3 => PhysicsProperty::Mass,
        4 => PhysicsProperty::Wind,
        5 => PhysicsProperty::Gravity,
        6 => PhysicsProperty::Mix,
        other => return Err(DecodeError::corrupt(format!("unknown physics property tag {other}"))),
    })
}

fn write_timeline(w: &mut Writer, t: &Timeline) {
    match t {
        Timeline::BoneRotate { bone, keys } => {
            w.u8(0);
            w.u16(bone.0);
            w.seq(keys, write_scalar_key);
        }
        Timeline::BoneTranslate { bone, axes, keys } => write_vec2_timeline(w, 1, *bone, *axes, keys),
        Timeline::BoneScale { bone, axes, keys } => write_vec2_timeline(w, 2, *bone, *axes, keys),
        Timeline::BoneShear { bone, axes, keys } => write_vec2_timeline(w, 3, *bone, *axes, keys),
        Timeline::SlotColor { slot, channels, keys } => {
            w.u8(4);
            w.u16(slot.0);
            write_channels(w, *channels);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                write_rgba(w, k.value);
                for i in k.interp {
                    write_interp(w, i);
                }
            });
        }
        Timeline::SlotTwoColor { slot, channels, keys } => {
            w.u8(5);
            w.u16(slot.0);
            write_channels(w, *channels);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                write_rgba(w, k.light);
                write_rgb(w, k.dark);
                for i in k.interp_light {
                    write_interp(w, i);
                }
                for i in k.interp_dark {
                    write_interp(w, i);
                }
            });
        }
        Timeline::SlotAlpha { slot, keys } => {
            w.u8(6);
            w.u16(slot.0);
            w.seq(keys, write_scalar_key);
        }
        Timeline::SlotAttachment { slot, keys } => {
            w.u8(7);
            w.u16(slot.0);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                w.opt_str(k.name.as_deref());
            });
        }
        Timeline::Deform { slot, skin, attachment, keys } => {
            w.u8(8);
            w.u16(slot.0);
            w.u16(skin.0);
            w.u32(attachment.0);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                w.u32(k.offset);
                w.f32_seq(&k.values);
                write_interp(w, k.interp);
            });
        }
        Timeline::DrawOrder { keys } => {
            w.u8(9);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                w.opt(k.order.as_ref(), |w, order| w.seq(order, |w, s| w.u16(s.0)));
            });
        }
        Timeline::Event { keys } => {
            w.u8(10);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                w.u16(k.event.0);
                w.i32(k.int_value);
                w.f32(k.float_value);
                w.opt_str(k.string_value.as_deref());
                w.f32(k.volume);
                w.f32(k.balance);
            });
        }
        Timeline::IkConstraint { constraint, keys } => {
            w.u8(11);
            w.u16(constraint.0);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                w.f32(k.mix);
                w.f32(k.softness);
                w.bool(k.bend_positive);
                w.bool(k.compress);
                w.bool(k.stretch);
                for i in k.interp {
                    write_interp(w, i);
                }
            });
        }
        Timeline::TransformConstraint { constraint, keys } => {
            w.u8(12);
            w.u16(constraint.0);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                for v in [k.mix_rotate, k.mix_x, k.mix_y, k.mix_scale_x, k.mix_scale_y, k.mix_shear_y] {
                    w.f32(v);
                }
                for i in k.interp {
                    write_interp(w, i);
                }
            });
        }
        Timeline::PathPosition { constraint, keys } => {
            w.u8(13);
            w.u16(constraint.0);
            w.seq(keys, write_scalar_key);
        }
        Timeline::PathSpacing { constraint, keys } => {
            w.u8(14);
            w.u16(constraint.0);
            w.seq(keys, write_scalar_key);
        }
        Timeline::PathMix { constraint, keys } => {
            w.u8(15);
            w.u16(constraint.0);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                w.f32(k.mix_rotate);
                w.f32(k.mix_x);
                w.f32(k.mix_y);
                for i in k.interp {
                    write_interp(w, i);
                }
            });
        }
        Timeline::BoneInherit { bone, keys } => {
            w.u8(16);
            w.u16(bone.0);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                write_inherit(w, k.inherit);
            });
        }
        Timeline::Physics { constraint, property, keys } => {
            w.u8(17);
            w.opt(*constraint, |w, id| w.u16(id.0));
            write_physics_property(w, *property);
            w.seq(keys, write_scalar_key);
        }
        Timeline::PhysicsReset { constraint, times } => {
            w.u8(18);
            w.opt(*constraint, |w, id| w.u16(id.0));
            w.f32_seq(times);
        }
        Timeline::Sequence { slot, skin, attachment, keys } => {
            w.u8(19);
            w.u16(slot.0);
            w.u16(skin.0);
            w.u32(attachment.0);
            w.seq(keys, |w, k| {
                w.f32(k.time);
                write_sequence_mode(w, k.mode);
                w.u32(k.index);
                w.f32(k.delay);
            });
        }
    }
}

fn write_sequence_mode(w: &mut Writer, mode: SequenceMode) {
    w.u8(match mode {
        SequenceMode::Hold => 0,
        SequenceMode::Once => 1,
        SequenceMode::Loop => 2,
        SequenceMode::PingPong => 3,
        SequenceMode::OnceReverse => 4,
        SequenceMode::LoopReverse => 5,
        SequenceMode::PingPongReverse => 6,
    });
}

fn read_sequence_mode(r: &mut Reader<'_>) -> Result<SequenceMode, DecodeError> {
    Ok(match r.u8()? {
        0 => SequenceMode::Hold,
        1 => SequenceMode::Once,
        2 => SequenceMode::Loop,
        3 => SequenceMode::PingPong,
        4 => SequenceMode::OnceReverse,
        5 => SequenceMode::LoopReverse,
        6 => SequenceMode::PingPongReverse,
        tag => return Err(DecodeError::corrupt(format!("unknown sequence mode tag {tag}"))),
    })
}

fn write_vec2_timeline(w: &mut Writer, tag: u8, bone: BoneId, axes: Axes, keys: &[Vec2Key]) {
    w.u8(tag);
    w.u16(bone.0);
    write_axes(w, axes);
    w.seq(keys, |w, k| {
        w.f32(k.time);
        write_vec2(w, k.value);
        write_interp(w, k.interp_x);
        write_interp(w, k.interp_y);
    });
}

fn write_scalar_key(w: &mut Writer, k: &ScalarKey) {
    w.f32(k.time);
    w.f32(k.value);
    write_interp(w, k.interp);
}

fn read_scalar_keys(r: &mut Reader<'_>) -> Result<Vec<ScalarKey>, DecodeError> {
    r.seq("keyframe", 9, |r| Ok(ScalarKey { time: r.f32()?, value: r.f32()?, interp: read_interp(r)? }))
}

fn read_vec2_keys(r: &mut Reader<'_>) -> Result<Vec<Vec2Key>, DecodeError> {
    r.seq("keyframe", 14, |r| {
        Ok(Vec2Key { time: r.f32()?, value: read_vec2(r)?, interp_x: read_interp(r)?, interp_y: read_interp(r)? })
    })
}

fn read_timeline(r: &mut Reader<'_>, version: u32) -> Result<Timeline, DecodeError> {
    Ok(match r.u8()? {
        0 => Timeline::BoneRotate { bone: BoneId(r.u16()?), keys: read_scalar_keys(r)? },
        1 => Timeline::BoneTranslate { bone: BoneId(r.u16()?), axes: read_axes(r)?, keys: read_vec2_keys(r)? },
        2 => Timeline::BoneScale { bone: BoneId(r.u16()?), axes: read_axes(r)?, keys: read_vec2_keys(r)? },
        3 => Timeline::BoneShear { bone: BoneId(r.u16()?), axes: read_axes(r)?, keys: read_vec2_keys(r)? },
        4 => Timeline::SlotColor {
            slot: SlotId(r.u16()?),
            channels: read_channels(r)?,
            keys: r.seq("keyframe", 24, |r| {
                Ok(ColorKey {
                    time: r.f32()?,
                    value: read_rgba(r)?,
                    interp: [read_interp(r)?, read_interp(r)?, read_interp(r)?, read_interp(r)?],
                })
            })?,
        },
        5 => Timeline::SlotTwoColor {
            slot: SlotId(r.u16()?),
            channels: read_channels(r)?,
            keys: r.seq("keyframe", 40, |r| {
                Ok(TwoColorKey {
                    time: r.f32()?,
                    light: read_rgba(r)?,
                    dark: read_rgb(r)?,
                    interp_light: [read_interp(r)?, read_interp(r)?, read_interp(r)?, read_interp(r)?],
                    interp_dark: [read_interp(r)?, read_interp(r)?, read_interp(r)?],
                })
            })?,
        },
        6 => Timeline::SlotAlpha { slot: SlotId(r.u16()?), keys: read_scalar_keys(r)? },
        7 => Timeline::SlotAttachment {
            slot: SlotId(r.u16()?),
            keys: r.seq("keyframe", 5, |r| Ok(AttachmentKey { time: r.f32()?, name: r.opt_str()? }))?,
        },
        8 => Timeline::Deform {
            slot: SlotId(r.u16()?),
            skin: SkinId(r.u16()?),
            attachment: AttachmentId(r.u32()?),
            keys: r.seq("keyframe", 13, |r| {
                Ok(DeformKey { time: r.f32()?, offset: r.u32()?, values: r.f32_seq()?, interp: read_interp(r)? })
            })?,
        },
        9 => Timeline::DrawOrder {
            keys: r.seq("keyframe", 5, |r| {
                Ok(DrawOrderKey { time: r.f32()?, order: r.opt(|r| r.seq("slot", 2, |r| Ok(SlotId(r.u16()?))))? })
            })?,
        },
        10 => Timeline::Event {
            keys: r.seq("keyframe", 23, |r| {
                Ok(EventKey {
                    time: r.f32()?,
                    event: EventId(r.u16()?),
                    int_value: r.i32()?,
                    float_value: r.f32()?,
                    string_value: r.opt_str()?,
                    volume: r.f32()?,
                    balance: r.f32()?,
                })
            })?,
        },
        11 => Timeline::IkConstraint {
            constraint: IkConstraintId(r.u16()?),
            keys: r.seq("keyframe", 16, |r| {
                Ok(IkKey {
                    time: r.f32()?,
                    mix: r.f32()?,
                    softness: r.f32()?,
                    bend_positive: r.bool()?,
                    compress: r.bool()?,
                    stretch: r.bool()?,
                    interp: read_curves(r, version)?,
                })
            })?,
        },
        12 => Timeline::TransformConstraint {
            constraint: TransformConstraintId(r.u16()?),
            keys: r.seq("keyframe", 29, |r| {
                Ok(TransformKey {
                    time: r.f32()?,
                    mix_rotate: r.f32()?,
                    mix_x: r.f32()?,
                    mix_y: r.f32()?,
                    mix_scale_x: r.f32()?,
                    mix_scale_y: r.f32()?,
                    mix_shear_y: r.f32()?,
                    interp: read_curves(r, version)?,
                })
            })?,
        },
        13 => Timeline::PathPosition { constraint: PathConstraintId(r.u16()?), keys: read_scalar_keys(r)? },
        14 => Timeline::PathSpacing { constraint: PathConstraintId(r.u16()?), keys: read_scalar_keys(r)? },
        15 => Timeline::PathMix {
            constraint: PathConstraintId(r.u16()?),
            keys: r.seq("keyframe", 17, |r| {
                Ok(PathMixKey {
                    time: r.f32()?,
                    mix_rotate: r.f32()?,
                    mix_x: r.f32()?,
                    mix_y: r.f32()?,
                    interp: read_curves(r, version)?,
                })
            })?,
        },
        16 if version >= PHYSICS_FORMAT => Timeline::BoneInherit {
            bone: BoneId(r.u16()?),
            keys: r.seq("keyframe", 5, |r| Ok(InheritKey { time: r.f32()?, inherit: read_inherit(r)? }))?,
        },
        17 if version >= PHYSICS_FORMAT => Timeline::Physics {
            constraint: r.opt(|r| r.u16())?.map(PhysicsConstraintId),
            property: read_physics_property(r)?,
            keys: read_scalar_keys(r)?,
        },
        19 if version >= SEQUENCE_FORMAT => Timeline::Sequence {
            slot: SlotId(r.u16()?),
            skin: SkinId(r.u16()?),
            attachment: AttachmentId(r.u32()?),
            keys: r.seq("keyframe", 13, |r| {
                Ok(SequenceKey { time: r.f32()?, mode: read_sequence_mode(r)?, index: r.u32()?, delay: r.f32()? })
            })?,
        },
        18 if version >= PHYSICS_FORMAT => {
            Timeline::PhysicsReset { constraint: r.opt(|r| r.u16())?.map(PhysicsConstraintId), times: r.f32_seq()? }
        }
        other => return Err(DecodeError::corrupt(format!("unknown timeline tag {other}"))),
    })
}

// ---------------------------------------------------------------- atlas

fn write_atlas(w: &mut Writer, atlas: &Atlas) {
    w.seq(&atlas.pages, |w, p| {
        w.str(&p.name);
        w.opt(p.size, |w, (width, height)| {
            w.u32(width);
            w.u32(height);
        });
        w.u8(filter_tag(p.min_filter));
        w.u8(filter_tag(p.mag_filter));
        w.u8(wrap_tag(p.u_wrap));
        w.u8(wrap_tag(p.v_wrap));
        w.bool(p.premultiplied_alpha);
    });
    w.seq(&atlas.regions, |w, r| {
        w.str(&r.name);
        w.u16(r.page.0);
        w.u32(r.xy.0);
        w.u32(r.xy.1);
        w.u32(r.size.0);
        w.u32(r.size.1);
        w.u16(r.rotate_deg);
        w.i32(r.offset.0);
        w.i32(r.offset.1);
        w.u32(r.original_size.0);
        w.u32(r.original_size.1);
        w.i32(r.index);
        w.opt(r.splits, |w, s| {
            for v in s {
                w.i32(v);
            }
        });
        w.opt(r.pads, |w, s| {
            for v in s {
                w.i32(v);
            }
        });
    });
}

fn read_atlas(r: &mut Reader<'_>) -> Result<Atlas, DecodeError> {
    Ok(Atlas {
        pages: r.seq("atlas page", 10, |r| {
            Ok(AtlasPage {
                name: r.str()?,
                size: r.opt(|r| Ok((r.u32()?, r.u32()?)))?,
                min_filter: read_filter(r)?,
                mag_filter: read_filter(r)?,
                u_wrap: read_wrap(r)?,
                v_wrap: read_wrap(r)?,
                premultiplied_alpha: r.bool()?,
            })
        })?,
        regions: r.seq("atlas region", 44, |r| {
            Ok(AtlasRegion {
                name: r.str()?,
                page: AtlasPageId(r.u16()?),
                xy: (r.u32()?, r.u32()?),
                size: (r.u32()?, r.u32()?),
                rotate_deg: r.u16()?,
                offset: (r.i32()?, r.i32()?),
                original_size: (r.u32()?, r.u32()?),
                index: r.i32()?,
                splits: r.opt(|r| Ok([r.i32()?, r.i32()?, r.i32()?, r.i32()?]))?,
                pads: r.opt(|r| Ok([r.i32()?, r.i32()?, r.i32()?, r.i32()?]))?,
            })
        })?,
    })
}

fn filter_tag(f: TextureFilter) -> u8 {
    match f {
        TextureFilter::Nearest => 0,
        TextureFilter::Linear => 1,
        TextureFilter::MipMap => 2,
        TextureFilter::MipMapNearestNearest => 3,
        TextureFilter::MipMapLinearNearest => 4,
        TextureFilter::MipMapNearestLinear => 5,
        TextureFilter::MipMapLinearLinear => 6,
    }
}

fn read_filter(r: &mut Reader<'_>) -> Result<TextureFilter, DecodeError> {
    Ok(match r.u8()? {
        0 => TextureFilter::Nearest,
        1 => TextureFilter::Linear,
        2 => TextureFilter::MipMap,
        3 => TextureFilter::MipMapNearestNearest,
        4 => TextureFilter::MipMapLinearNearest,
        5 => TextureFilter::MipMapNearestLinear,
        6 => TextureFilter::MipMapLinearLinear,
        other => return Err(DecodeError::corrupt(format!("unknown texture filter tag {other}"))),
    })
}

fn wrap_tag(w: TextureWrap) -> u8 {
    match w {
        TextureWrap::MirroredRepeat => 0,
        TextureWrap::ClampToEdge => 1,
        TextureWrap::Repeat => 2,
    }
}

fn read_wrap(r: &mut Reader<'_>) -> Result<TextureWrap, DecodeError> {
    Ok(match r.u8()? {
        0 => TextureWrap::MirroredRepeat,
        1 => TextureWrap::ClampToEdge,
        2 => TextureWrap::Repeat,
        other => return Err(DecodeError::corrupt(format!("unknown texture wrap tag {other}"))),
    })
}
