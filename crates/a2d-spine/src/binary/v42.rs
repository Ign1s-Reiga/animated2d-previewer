//! What the Spine 4.2 binary layout writes differently from 4.0 and 4.1.
//!
//! [`super::v4`] reads the file and calls in here; the fields that differ by one
//! or two bytes are handled there, behind a check of the minor version. Against
//! 4.1:
//!
//! * IK, transform, path and physics constraints, and attachments, pack their
//!   switches into flag bytes and leave out values that are at their default.
//! * A mesh writes no triangle count: it follows from the vertex and hull
//!   counts. Its indices and edges are varints, and the hull count comes before
//!   the vertices.
//! * A linked mesh names its parent's skin by index.
//! * Bones may key their inherit mode; physics constraints have timelines.
//! * An IK key starts with a flag byte, which also says how the span that ends
//!   at that key is curved.

use a2d_core::ir::ids::{BoneId, IkConstraintId, PhysicsConstraintId, SlotId};
use a2d_core::ir::spine::{
    Animation, Attachment, AttachmentKind, BoundingBoxAttachment, ClippingAttachment, IkConstraint, InheritKey,
    LinkedMesh, MeshAttachment, PathAttachment, PathConstraint, PathPositionMode, PathRotateMode, PathSpacingMode,
    PhysicsConstraint, PointAttachment, RegionAttachment, SpineIr, Timeline, TransformConstraint, TransformInherit,
    VertexData,
};
use a2d_core::{DecodeError, Degradation, LoadReport, Rgba, Vec2};

use super::v4::{
    check_triangles, read_bone_indices, read_bone_ref, read_frame_header, read_keys, read_sequence_fields,
    read_vertex_data, Ctx,
};
use crate::json::animation::{resolve_ik, resolve_scalar, RawIk, RawKey, PHYSICS_KEYS};
use crate::json::curve::RawCurve;
use crate::json::{usable, ABOVE_ZERO, ANY, ZERO_UP};
use crate::reader::BinaryReader;

pub(super) const BONE_INHERIT: u8 = 10;
const PHYSICS_RESET: u8 = 8;

/// The four kinds of constraint, in the order the file writes them.
pub(super) fn read_constraints(
    r: &mut BinaryReader<'_>,
    ir: &mut SpineIr,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    read_ik(r, ir, report)?;
    read_transform(r, ir)?;
    read_path(r, ir)?;
    read_physics(r, ir, report)
}

fn read_ik(r: &mut BinaryReader<'_>, ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    for _ in 0..r.count("ik constraint")? {
        let name = r.string()?;
        let order = r.varint()?;
        let bones = read_bone_indices(r, ir)?;
        let target = read_bone_ref(r, ir)?;
        let flags = r.u8()?;
        // 32: the mix is not 0, and then 64: it is not 1 either.
        let mix = match (flags & 32 != 0, flags & 64 != 0) {
            (false, _) => 0.0,
            (true, false) => 1.0,
            (true, true) => r.f32()?,
        };
        let softness = optional(r, flags, 128, 0.0)?;
        if bones.len() > 2 {
            report.warn(Degradation::UnsupportedConstraint {
                name: name.clone(),
                kind: format!("ik chain of {} bones; only 1 and 2 are solved", bones.len()),
            });
        }
        ir.ik_constraints.push(IkConstraint {
            name,
            order,
            skin_required: flags & 1 != 0,
            bones,
            target,
            mix,
            softness,
            bend_positive: flags & 2 != 0,
            compress: flags & 4 != 0,
            stretch: flags & 8 != 0,
            uniform: flags & 16 != 0,
            stretch_zeroes_child_y: true,
        });
    }
    Ok(())
}

/// The float that `bit` of `flags` says is there.
fn optional(r: &mut BinaryReader<'_>, flags: u8, bit: u8, default: f32) -> Result<f32, DecodeError> {
    if flags & bit == 0 {
        Ok(default)
    } else {
        r.f32()
    }
}

fn read_transform(r: &mut BinaryReader<'_>, ir: &mut SpineIr) -> Result<(), DecodeError> {
    for _ in 0..r.count("transform constraint")? {
        let name = r.string()?;
        let order = r.varint()?;
        let bones = read_bone_indices(r, ir)?;
        let target = read_bone_ref(r, ir)?;
        let flags = r.u8()?;
        let offset_rotation = optional(r, flags, 8, 0.0)?;
        let offset_x = optional(r, flags, 16, 0.0)?;
        let offset_y = optional(r, flags, 32, 0.0)?;
        let offset_scale_x = optional(r, flags, 64, 0.0)?;
        let offset_scale_y = optional(r, flags, 128, 0.0)?;
        // The second flag byte follows the floats of the first.
        let more = r.u8()?;
        let offset_shear_y = optional(r, more, 1, 0.0)?;
        let mix_rotate = optional(r, more, 2, 0.0)?;
        let mix_x = optional(r, more, 4, 0.0)?;
        let mix_y = optional(r, more, 8, 0.0)?;
        let mix_scale_x = optional(r, more, 16, 0.0)?;
        let mix_scale_y = optional(r, more, 32, 0.0)?;
        let mix_shear_y = optional(r, more, 64, 0.0)?;
        ir.transform_constraints.push(TransformConstraint {
            name,
            order,
            skin_required: flags & 1 != 0,
            bones,
            target,
            offset_rotation,
            offset_x,
            offset_y,
            offset_scale_x,
            offset_scale_y,
            offset_shear_y,
            mix_rotate,
            mix_x,
            mix_y,
            mix_scale_x,
            mix_scale_y,
            mix_shear_y,
            local: flags & 2 != 0,
            relative: flags & 4 != 0,
            shortest_turn: false,
        });
    }
    Ok(())
}

fn read_path(r: &mut BinaryReader<'_>, ir: &mut SpineIr) -> Result<(), DecodeError> {
    for _ in 0..r.count("path constraint")? {
        let name = r.string()?;
        let order = r.varint()?;
        let skin_required = r.bool()?;
        let bones = read_bone_indices(r, ir)?;
        let target_slot = SlotId(r.index("path constraint target slot", ir.slots.len())?);
        let flags = r.u8()?;
        let position_mode = if flags & 1 == 0 { PathPositionMode::Fixed } else { PathPositionMode::Percent };
        let spacing_mode = match (flags >> 1) & 3 {
            0 => PathSpacingMode::Length,
            1 => PathSpacingMode::Fixed,
            2 => PathSpacingMode::Percent,
            _ => PathSpacingMode::Proportional,
        };
        let rotate_mode = match (flags >> 3) & 3 {
            0 => PathRotateMode::Tangent,
            1 => PathRotateMode::Chain,
            2 => PathRotateMode::ChainScale,
            other => {
                return Err(DecodeError::corrupt_at(format!("unknown path rotate mode {other}"), r.position() as u64))
            }
        };
        let offset_rotation = optional(r, flags, 128, 0.0)?;
        ir.path_constraints.push(PathConstraint {
            name,
            order,
            skin_required,
            bones,
            target_slot,
            position_mode,
            spacing_mode,
            rotate_mode,
            offset_rotation,
            position: r.f32()?,
            spacing: r.f32()?,
            mix_rotate: r.f32()?,
            mix_x: r.f32()?,
            mix_y: r.f32()?,
        });
    }
    Ok(())
}

/// Unusable values are replaced and reported as the JSON decoder does it, under
/// the names JSON gives them.
fn read_physics(r: &mut BinaryReader<'_>, ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    for i in 0..r.count("physics constraint")? {
        let context = format!("physics[{i}]");
        let name = r.string()?;
        let order = r.varint()?;
        let bone: BoneId = read_bone_ref(r, ir)?;
        let flags = r.u8()?;
        let mut check = |value, range, default, field| usable(value, range, default, &context, field, report);
        let x = check(optional(r, flags, 2, 0.0)?, ZERO_UP, 0.0, "x");
        let y = check(optional(r, flags, 4, 0.0)?, ZERO_UP, 0.0, "y");
        let rotate = check(optional(r, flags, 8, 0.0)?, ZERO_UP, 0.0, "rotate");
        let scale_x = check(optional(r, flags, 16, 0.0)?, ZERO_UP, 0.0, "scaleX");
        let shear_x = check(optional(r, flags, 32, 0.0)?, ZERO_UP, 0.0, "shearX");
        let limit = check(optional(r, flags, 64, 5000.0)?, ZERO_UP, 5000.0, "limit");
        let fps = r.u8()?;
        if fps == 0 {
            return Err(DecodeError::corrupt_at(format!("{context}: a rate of 0"), r.position() as u64));
        }
        let inertia = check(r.f32()?, ANY, 1.0, "inertia");
        let strength = check(r.f32()?, ZERO_UP, 100.0, "strength");
        let damping = check(r.f32()?, (0.0, 1.0), 1.0, "damping");
        // Written as the inverse, unlike JSON's `mass`.
        let mass_inverse = check(optional(r, flags, 128, 1.0)?, ABOVE_ZERO, 1.0, "mass");
        let wind = check(r.f32()?, ANY, 0.0, "wind");
        let gravity = check(r.f32()?, ANY, 0.0, "gravity");
        let global = r.u8()?;
        let mix = check(optional(r, global, 128, 1.0)?, ANY, 1.0, "mix");
        ir.physics_constraints.push(PhysicsConstraint {
            name,
            order,
            skin_required: flags & 1 != 0,
            bone,
            x,
            y,
            rotate,
            scale_x,
            shear_x,
            limit,
            fps,
            inertia,
            strength,
            damping,
            mass_inverse,
            wind,
            gravity,
            mix,
            inertia_global: global & 1 != 0,
            strength_global: global & 2 != 0,
            damping_global: global & 4 != 0,
            mass_global: global & 8 != 0,
            wind_global: global & 16 != 0,
            gravity_global: global & 32 != 0,
            mix_global: global & 64 != 0,
        });
    }
    Ok(())
}

/// An attachment, the slot a clipping one ends at, and the file's skin index of
/// a linked mesh's parent.
pub(super) fn read_attachment(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    slot: SlotId,
    placeholder: &str,
) -> Result<(Attachment, Option<usize>, Option<usize>), DecodeError> {
    // The low three bits are the type; the others belong to that type.
    let flags = r.u8()?;
    let flag = |bit: u8| flags & bit != 0;
    let name = if flag(8) { ctx.string_ref(r)? } else { None }.unwrap_or_else(|| placeholder.to_string());
    let context = format!("attachment {name:?}");
    let color = |r: &mut BinaryReader<'_>| {
        Ok::<_, DecodeError>(if ctx.nonessential { Rgba::from_rgba8888(r.u32()?) } else { Rgba::WHITE })
    };
    // What images start with: path, colour and sequence.
    let image = |r: &mut BinaryReader<'_>| {
        let path = if flag(16) { ctx.string_ref(r)? } else { None }.unwrap_or_else(|| name.clone());
        let color = if flag(32) { Rgba::from_rgba8888(r.u32()?) } else { Rgba::WHITE };
        let sequence = if flag(64) { Some(read_sequence_fields(r)?) } else { None };
        Ok::<_, DecodeError>((path, color, sequence))
    };

    let (mut clip_end, mut link_skin) = (None, None);
    let kind = match flags & 7 {
        0 => {
            let (path, color, sequence) = image(r)?;
            let rotation = optional(r, flags, 128, 0.0)?;
            AttachmentKind::Region(RegionAttachment {
                path,
                region: None,
                rotation,
                position: Vec2::new(r.f32()?, r.f32()?),
                scale: Vec2::new(r.f32()?, r.f32()?),
                size: Vec2::new(r.f32()?, r.f32()?),
                color,
                sequence,
            })
        }
        1 => {
            let vertices = read_vertices(r, flag(16), &context)?.1;
            AttachmentKind::BoundingBox(BoundingBoxAttachment { vertices, color: color(r)? })
        }
        2 => {
            let (path, color, sequence) = image(r)?;
            let hull_length = r.varint()?;
            let (vertex_count, vertices) = read_vertices(r, flag(128), &context)?;
            let uvs = r.f32_array(vertex_count * 2)?.chunks_exact(2).map(|c| Vec2::new(c[0], c[1])).collect();
            let triangle_count = (vertex_count * 2)
                .checked_sub(hull_length as usize)
                .and_then(|n| n.checked_sub(2))
                .ok_or_else(|| {
                    DecodeError::corrupt_at(
                        format!("{context}: a hull of {hull_length} in {vertex_count} vertices"),
                        r.position() as u64,
                    )
                })?;
            let triangles = r.varint_u16_array(triangle_count * 3)?;
            check_triangles(r, &triangles, vertex_count, &context)?;
            let (edges, size) = if ctx.nonessential {
                let n = r.count("edge")?;
                (r.varint_u16_array(n)?, Vec2::new(r.f32()?, r.f32()?))
            } else {
                (Vec::new(), Vec2::ZERO)
            };
            AttachmentKind::Mesh(MeshAttachment {
                path,
                region: None,
                uvs,
                triangles,
                vertices,
                hull_length,
                edges,
                size,
                color,
                linked_to: None,
                sequence,
            })
        }
        3 => {
            let (path, color, sequence) = image(r)?;
            link_skin = Some(r.varint()? as usize);
            let parent = ctx.string_ref(r)?.unwrap_or_default();
            let size = if ctx.nonessential { Vec2::new(r.f32()?, r.f32()?) } else { Vec2::ZERO };
            AttachmentKind::Mesh(MeshAttachment {
                path,
                region: None,
                uvs: Vec::new(),
                triangles: Vec::new(),
                vertices: VertexData::Rigid(Vec::new()),
                hull_length: 0,
                edges: Vec::new(),
                size,
                color,
                // The caller names the skin once all of them are read.
                linked_to: Some(LinkedMesh { skin: None, slot, parent, inherit_timelines: flag(128), resolved: None }),
                sequence,
            })
        }
        4 => {
            let (vertex_count, vertices) = read_vertices(r, flag(64), &context)?;
            let lengths = r.f32_array(vertex_count / 3)?;
            AttachmentKind::Path(PathAttachment {
                closed: flag(16),
                constant_speed: flag(32),
                lengths,
                vertices,
                color: color(r)?,
            })
        }
        5 => {
            let rotation = r.f32()?;
            let position = Vec2::new(r.f32()?, r.f32()?);
            AttachmentKind::Point(PointAttachment { position, rotation, color: color(r)? })
        }
        6 => {
            clip_end = Some(r.varint()? as usize);
            let vertices = read_vertices(r, flag(16), &context)?.1;
            AttachmentKind::Clipping(ClippingAttachment { end_slot: None, vertices, color: color(r)? })
        }
        other => {
            return Err(DecodeError::corrupt_at(
                format!("{context}: unknown attachment type ordinal {other}"),
                r.position() as u64,
            ))
        }
    };

    Ok((Attachment { name, kind }, clip_end, link_skin))
}

/// A vertex count and that many vertices, whose weighting the flag byte states.
fn read_vertices(r: &mut BinaryReader<'_>, weighted: bool, context: &str) -> Result<(usize, VertexData), DecodeError> {
    let count = r.count("vertex")?;
    Ok((count, read_vertex_data(r, count, weighted, context)?))
}

pub(super) fn read_inherit(r: &mut BinaryReader<'_>) -> Result<TransformInherit, DecodeError> {
    let ordinal = r.u8()?;
    TransformInherit::from_ordinal(ordinal.into())
        .ok_or_else(|| DecodeError::corrupt_at(format!("unknown inherit mode {ordinal}"), r.position() as u64))
}

pub(super) fn read_inherit_keys(r: &mut BinaryReader<'_>) -> Result<Vec<InheritKey>, DecodeError> {
    let frames = r.count("keyframe")?;
    let mut keys = Vec::new();
    for _ in 0..frames {
        keys.push(InheritKey { time: r.f32()?, inherit: read_inherit(r)? });
    }
    Ok(keys)
}

pub(super) fn read_ik_timelines(
    r: &mut BinaryReader<'_>,
    ir: &SpineIr,
    anim: &mut Animation,
) -> Result<(), DecodeError> {
    for _ in 0..r.count("ik timeline")? {
        let constraint = IkConstraintId(r.index("ik constraint index", ir.ik_constraints.len())?);
        let frames = read_frame_header(r, 2, "ik timeline")?;
        let mut keys: Vec<RawKey<RawIk>> = Vec::with_capacity(frames);
        for _ in 0..frames {
            let flags = r.u8()?;
            let time = r.f32()?;
            // 1: the mix is not 0, and then 2: it is not 1 either.
            let mix = match (flags & 1 != 0, flags & 2 != 0) {
                (false, _) => 0.0,
                (true, false) => 1.0,
                (true, true) => r.f32()?,
            };
            let value = RawIk {
                mix,
                softness: optional(r, flags, 4, 0.0)?,
                bend_positive: flags & 8 != 0,
                compress: flags & 16 != 0,
                stretch: flags & 32 != 0,
            };
            // The curve of the span that ends here; the first key ends none.
            if let Some(previous) = keys.last_mut() {
                if flags & 64 != 0 {
                    previous.curve = RawCurve::Stepped;
                } else if flags & 128 != 0 {
                    let mut quads = Vec::with_capacity(2);
                    for _ in 0..2 {
                        quads.push([r.f32()?, r.f32()?, r.f32()?, r.f32()?]);
                    }
                    previous.curve = RawCurve::Absolute(quads);
                }
            }
            keys.push(RawKey { time, value, curve: RawCurve::Linear });
        }
        anim.timelines.push(Timeline::IkConstraint { constraint, keys: resolve_ik(keys) });
    }
    Ok(())
}

pub(super) fn read_physics_timelines(
    r: &mut BinaryReader<'_>,
    ir: &SpineIr,
    anim: &mut Animation,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    for _ in 0..r.count("physics timeline")? {
        // One more than the constraint's index; 0 stands for every constraint.
        let index = r.index("physics constraint index", ir.physics_constraints.len() + 1)?;
        let constraint = index.checked_sub(1).map(PhysicsConstraintId);
        let name = constraint.and_then(|c| ir.physics_constraints.get(c.index())).map_or("", |c| c.name.as_str());
        for _ in 0..r.count("physics timeline channel")? {
            let kind = r.u8()?;
            if kind == PHYSICS_RESET {
                let frames = r.count("keyframe")?;
                let times = r.f32_array(frames)?;
                anim.timelines.push(Timeline::PhysicsReset { constraint, times });
                continue;
            }
            // 3 is unused, and 8 is the reset above.
            let row = match kind {
                0..=2 => usize::from(kind),
                4..=7 => usize::from(kind) - 1,
                other => {
                    return Err(DecodeError::corrupt_at(
                        format!("unknown physics timeline type {other}"),
                        r.position() as u64,
                    ))
                }
            };
            let (key, property, range, fallback) = PHYSICS_KEYS[row];
            let mut raw = read_keys(r, 1, "physics timeline", |r| r.f32())?;
            // The name is only copied for a value to report, or a file of many channels
            // under a long name takes quadratic time.
            let mut context = None;
            for k in &mut raw {
                if !(range.0..=range.1).contains(&k.value) {
                    let context =
                        context.get_or_insert_with(|| format!("animations.{}.physics.{name}.{key}", anim.name));
                    k.value = usable(k.value, range, fallback, context, "value", report);
                }
            }
            anim.timelines.push(Timeline::Physics { constraint, property, keys: resolve_scalar(raw) });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use a2d_core::ir::atlas::Atlas;
    use a2d_core::ir::ids::PhysicsConstraintId;
    use a2d_core::ir::spine::{AttachmentKind, PathRotateMode, PathSpacingMode, SpineIr, Timeline};
    use a2d_core::{DecodeError, LoadReport};

    /// The string table; attachment bytes refer into it from 1.
    const STRINGS: [&str; 16] = [
        "a_region", "b_region", "c_mesh", "d_mesh", "e_box", "f_box", "g_path", "h_path", "i_point", "j_clip",
        "k_clip", "l_full", "l_min", "zmesh", "named", "img",
    ];

    fn r(name: &str) -> u8 {
        STRINGS.iter().position(|s| *s == name).expect("in the table") as u8 + 1
    }

    fn s(text: &str) -> Vec<u8> {
        let mut out = vec![text.len() as u8 + 1];
        out.extend_from_slice(text.as_bytes());
        out
    }

    fn f(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// A 4.2.22 skeleton written out byte by byte, with editor data. Every count and index here is
    /// below 128, so each varint is one byte.
    #[rustfmt::skip]
    fn hand_written() -> Vec<u8> {
        let mut b: Vec<Vec<u8>> = vec![
            vec![0, 0, 0, 0, 0, 0, 0, 1], s("4.2.22"),
            f(&[1.0, 2.0, 3.0, 4.0, 50.0]),                     // x, y, width, height, reference scale
            vec![1], f(&[30.0]), s("i/"), s("a/"),              // editor data: fps, images, audio
            vec![STRINGS.len() as u8],
        ];
        b.extend(STRINGS.iter().map(|t| s(t)));
        b.extend([
            // Bones: rotation, x, y, scale, shear, length; inherit, skin, colour, icon, visible.
            vec![3],
            s("root"), f(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]), vec![0, 0, 1, 2, 3, 4], s("ic"), vec![1],
            s("a"), vec![0], f(&[9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0]), vec![1, 1, 1, 2, 3, 4], vec![0, 0],
            s("b"), vec![1], f(&[17.0, 18.0, 19.0, 20.0, 21.0, 22.0, 23.0, 24.0]), vec![4, 0, 1, 2, 3, 4], vec![1, 0],
            // Slots: bone, colour, dark, attachment, blend, visible.
            vec![2],
            s("s0"), vec![1, 0x11, 0x22, 0x33, 0x44, 0, 0x55, 0x66, 0x77, r("d_mesh"), 1, 1],
            s("s1"), vec![2, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 3, 0],
            // IK: order, bones, target, flags, mix, softness.
            vec![3],
            s("i0"), vec![0, 2, 1, 2, 0, 0xFB], f(&[0.25, 9.0]),
            s("i1"), vec![1, 1, 1, 0, 0x2C],
            s("i2"), vec![8, 1, 1, 0, 0x02],
            // Transform: order, bones, target, flags, offsets, flags, shear offset, mixes.
            vec![2],
            s("t0"), vec![2, 1, 1, 2, 0xFF], f(&[11.0, 12.0, 13.0, 14.0, 15.0]),
            vec![0x7F], f(&[16.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6]),
            s("t1"), vec![3, 1, 2, 0, 0x14], f(&[21.0]), vec![0x04], f(&[0.7]),
            // Path: order, skin, bones, slot, flags, offset, position, spacing, mixes.
            vec![2],
            s("p0"), vec![4, 0, 1, 1, 1, 0x92], f(&[31.0, 32.0, 33.0, 0.34, 0.35, 0.36]),
            s("p1"), vec![5, 1, 1, 2, 0, 0x0F], f(&[42.0, 43.0, 0.44, 0.45, 0.46]),
            // Physics: order, bone, flags, x, y, rotate, scaleX, shearX, limit, fps, inertia, strength,
            // damping, mass inverse, wind, gravity, flags, mix.
            vec![2],
            s("ph0"), vec![6, 1, 0xFF], f(&[0.15, 0.25, 0.35, 0.45, 0.55, 600.0]), vec![30],
            f(&[0.11, 70.0, 0.9, 0.5, 3.0, 4.0]), vec![0xD5], f(&[0.8]),
            s("ph1"), vec![7, 2, 0x08], f(&[0.65]), vec![60], f(&[1.0, 100.0, 1.0, 0.0, 0.0]), vec![0x2A],
            // Default skin: two slots.
            vec![2],
            vec![0, 5],
            // Region with every field: flags, name, path, colour, sequence, rotation, x, y, scale, size.
            vec![r("a_region"), 0xF8, r("named"), r("img"), 1, 2, 3, 4, 4, 2, 3, 1],
            f(&[5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0]),
            // Region with none.
            vec![r("b_region"), 0x00], f(&[12.0, 13.0, 14.0, 15.0, 16.0, 17.0]),
            // Weighted mesh with every field: hull, vertex count.
            vec![r("c_mesh"), 0xF2, r("img"), 5, 6, 7, 8, 2, 1, 2, 0, 3, 4],
            vec![1, 0], f(&[1.0, 2.0, 1.0]),
            vec![2, 1], f(&[3.0, 4.0, 0.25]), vec![2], f(&[5.0, 6.0, 0.75]),
            vec![1, 2], f(&[7.0, 8.0, 1.0]),
            vec![1, 0], f(&[9.0, 10.0, 1.0]),
            f(&[0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0]),       // uvs
            vec![0, 1, 2, 2, 3, 0, 1, 2, 3],                    // (2 * 4 - 3 - 2) * 3 indices
            vec![2, 0, 2], f(&[18.0, 19.0]),                    // edges, width, height
            // Plain mesh: hull, vertex count, vertices, uvs, 3 indices, no edges, size.
            vec![r("d_mesh"), 0x02, 3, 3], f(&[0.0, 0.0, 10.0, 0.0, 0.0, 20.0]),
            f(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]), vec![0, 1, 2, 0], f(&[0.0, 0.0]),
            // Bounding box: vertex count, vertices, colour.
            vec![r("e_box"), 0x01, 3], f(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]), vec![1, 1, 1, 1],
            vec![1, 6],
            vec![r("f_box"), 0x11, 1, 1, 2], f(&[1.0, 2.0, 1.0]), vec![2, 2, 2, 2],
            // Path: plain, then closed, constant speed and weighted; one length, colour.
            vec![r("g_path"), 0x04, 3], f(&[0.0, 0.0, 1.0, 0.0, 2.0, 0.0]), f(&[2.0]), vec![3, 3, 3, 3],
            vec![r("h_path"), 0x74, 3],
            vec![1, 0], f(&[0.0, 0.0, 1.0]), vec![1, 1], f(&[1.0, 0.0, 1.0]), vec![1, 2], f(&[2.0, 0.0, 1.0]),
            f(&[3.0]), vec![4, 4, 4, 4],
            // Point: rotation, x, y, colour.
            vec![r("i_point"), 0x05], f(&[45.0, 5.0, 6.0]), vec![5, 5, 5, 5],
            // Clipping: end slot, vertex count, vertices, colour.
            vec![r("j_clip"), 0x06, 1, 3], f(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]), vec![6, 6, 6, 6],
            vec![r("k_clip"), 0x16, 0, 1, 1, 1], f(&[1.0, 2.0, 1.0]), vec![7, 7, 7, 7],
            // Named skins: name, colour, bones, ik, transform, path, physics, slots.
            vec![2],
            s("y"), vec![9, 9, 9, 9, 1, 2, 1, 0, 0, 0, 1, 1],
            vec![1, 0, 2],
            // Linked mesh with every field: path, colour, sequence, skin index, parent, size.
            vec![r("l_full"), 0xF3, r("img"), 8, 7, 6, 5, 6, 5, 4, 3, 2, r("zmesh")], f(&[20.0, 21.0]),
            vec![r("l_min"), 0x03, 0, r("d_mesh")], f(&[22.0, 23.0]),
            s("z"), vec![8, 8, 8, 8, 0, 0, 0, 0, 0, 1],
            vec![0, 1],
            vec![r("zmesh"), 0x02, 3, 3], f(&[1.0, 1.0, 11.0, 1.0, 1.0, 21.0]),
            f(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]), vec![0, 1, 2, 0], f(&[24.0, 25.0]),
            // Events: name, int (zig-zag), float, string, audio, volume, balance.
            vec![2],
            s("e0"), vec![5], f(&[0.5]), s("hello"), vec![0],
            s("e1"), vec![8], f(&[1.5]), s(""), s("s.ogg"), f(&[0.25, -0.5]),
            // Animations: name, timeline count, slot timelines.
            vec![1], s("anim"), vec![9, 0],
            // Bone timelines: bone 1, inherit (no Bezier count).
            vec![1, 1, 1, 10, 2], f(&[0.0]), vec![3], f(&[1.0]), vec![2],
            // IK timelines: constraint 0, frames, beziers; then flags, time, mix, softness, curve.
            vec![1, 0, 4, 2],
            vec![0x0F], f(&[0.0, 0.5, 2.0]),
            vec![0x91], f(&[1.0]), f(&[0.25, 0.6, 0.75, 0.9]), f(&[0.3, 1.5, 0.7, 0.5]),
            vec![0x60], f(&[2.0]),
            vec![0x07], f(&[3.0, 0.75, 5.0]),
            vec![0, 0],                                         // transform, path
            // Physics timelines: every constraint (0) and ph0 (1).
            vec![2],
            vec![0, 2], vec![5, 1, 0], f(&[0.0, 6.0]), vec![8, 2], f(&[0.25, 0.75]),
            vec![1, 6],
            vec![0, 2, 1], f(&[0.0, 1.0, 1.0, 2.0]), vec![2], f(&[0.25, 1.25, 0.75, 1.75]),
            vec![1, 1, 0], f(&[0.0, 80.0]),
            vec![2, 1, 0], f(&[0.0, 0.4]),
            vec![4, 1, 0], f(&[0.0, 4.0]),
            vec![6, 1, 0], f(&[0.0, 7.0]),
            vec![7, 1, 0], f(&[0.0, 0.3]),
            // Deform: skin 0, slot 0, attachment, type, frames, beziers, time, count, start, values.
            vec![1, 0, 1, 0, 1, r("d_mesh"), 0, 1, 0], f(&[0.0]), vec![2, 0], f(&[1.0, 2.0]),
            vec![0],                                            // draw order
            // Event keys: time, event, int, float, string (none, then "x"), volume, balance.
            vec![2],
            f(&[1.0]), vec![0, 14], f(&[8.0]), vec![0],
            f(&[2.0]), vec![1, 17], f(&[10.0]), s("x"), f(&[0.1, 0.2]),
        ]);
        b.concat()
    }

    /// The same rig as the Spine editor would write it as JSON.
    const JSON: &str = r#"{
    "skeleton": {"hash": "1", "spine": "4.2.22", "x": 1, "y": 2, "width": 3, "height": 4,
        "referenceScale": 50, "fps": 30, "images": "i/", "audio": "a/"},
    "bones": [
        {"name": "root", "rotation": 1, "x": 2, "y": 3, "scaleX": 4, "scaleY": 5, "shearX": 6, "shearY": 7,
         "length": 8},
        {"name": "a", "parent": "root", "rotation": 9, "x": 10, "y": 11, "scaleX": 12, "scaleY": 13,
         "shearX": 14, "shearY": 15, "length": 16, "inherit": "onlyTranslation", "skin": true},
        {"name": "b", "parent": "a", "rotation": 17, "x": 18, "y": 19, "scaleX": 20, "scaleY": 21,
         "shearX": 22, "shearY": 23, "length": 24, "inherit": "noScaleOrReflection"}],
    "slots": [
        {"name": "s0", "bone": "a", "color": "11223344", "dark": "556677", "attachment": "d_mesh",
         "blend": "additive"},
        {"name": "s1", "bone": "b", "blend": "screen"}],
    "ik": [
        {"name": "i0", "bones": ["a", "b"], "target": "root", "skin": true, "stretch": true, "uniform": true,
         "mix": 0.25, "softness": 9},
        {"name": "i1", "order": 1, "bones": ["a"], "target": "root", "bendPositive": false, "compress": true,
         "stretch": true},
        {"name": "i2", "order": 8, "bones": ["a"], "target": "root", "mix": 0}],
    "transform": [
        {"name": "t0", "order": 2, "bones": ["a"], "target": "b", "skin": true, "local": true,
         "relative": true, "rotation": 11, "x": 12, "y": 13, "scaleX": 14, "scaleY": 15, "shearY": 16,
         "mixRotate": 0.1, "mixX": 0.2, "mixY": 0.3, "mixScaleX": 0.4, "mixScaleY": 0.5, "mixShearY": 0.6},
        {"name": "t1", "order": 3, "bones": ["b"], "target": "root", "relative": true, "x": 21,
         "mixRotate": 0, "mixX": 0.7, "mixY": 0, "mixScaleX": 0, "mixScaleY": 0, "mixShearY": 0}],
    "path": [
        {"name": "p0", "order": 4, "bones": ["a"], "target": "s1", "positionMode": "fixed",
         "spacingMode": "fixed", "rotateMode": "chainScale", "rotation": 31, "position": 32, "spacing": 33,
         "mixRotate": 0.34, "mixX": 0.35, "mixY": 0.36},
        {"name": "p1", "order": 5, "skin": true, "bones": ["b"], "target": "s0", "spacingMode": "proportional",
         "rotateMode": "chain", "position": 42, "spacing": 43, "mixRotate": 0.44, "mixX": 0.45, "mixY": 0.46}],
    "physics": [
        {"name": "ph0", "order": 6, "bone": "a", "skin": true, "x": 0.15, "y": 0.25, "rotate": 0.35,
         "scaleX": 0.45, "shearX": 0.55, "limit": 600, "fps": 30, "inertia": 0.11, "strength": 70,
         "damping": 0.9, "mass": 2, "wind": 3, "gravity": 4, "mix": 0.8, "inertiaGlobal": true,
         "dampingGlobal": true, "windGlobal": true, "mixGlobal": true},
        {"name": "ph1", "order": 7, "bone": "b", "rotate": 0.65, "strengthGlobal": true, "massGlobal": true,
         "gravityGlobal": true}],
    "skins": [
        {"name": "default", "attachments": {
            "s0": {
                "a_region": {"name": "named", "path": "img", "color": "01020304", "rotation": 5, "x": 6,
                    "y": 7, "scaleX": 8, "scaleY": 9, "width": 10, "height": 11,
                    "sequence": {"count": 4, "start": 2, "digits": 3, "setup": 1}},
                "b_region": {"x": 12, "y": 13, "scaleX": 14, "scaleY": 15, "width": 16, "height": 17},
                "c_mesh": {"type": "mesh", "path": "img", "color": "05060708", "hull": 3, "width": 18,
                    "height": 19, "sequence": {"count": 2, "start": 1, "digits": 2, "setup": 0},
                    "uvs": [0, 0, 1, 0, 1, 1, 0, 1], "triangles": [0, 1, 2, 2, 3, 0, 1, 2, 3],
                    "edges": [0, 2],
                    "vertices": [1, 0, 1, 2, 1, 2, 1, 3, 4, 0.25, 2, 5, 6, 0.75, 1, 2, 7, 8, 1, 1, 0, 9, 10, 1]},
                "d_mesh": {"type": "mesh", "hull": 3, "uvs": [0, 0, 1, 0, 0, 1], "triangles": [0, 1, 2],
                    "vertices": [0, 0, 10, 0, 0, 20]},
                "e_box": {"type": "boundingbox", "color": "01010101", "vertexCount": 3,
                    "vertices": [0, 0, 1, 0, 0, 1]}},
            "s1": {
                "f_box": {"type": "boundingbox", "color": "02020202", "vertexCount": 1,
                    "vertices": [1, 2, 1, 2, 1]},
                "g_path": {"type": "path", "constantSpeed": false, "color": "03030303", "vertexCount": 3,
                    "vertices": [0, 0, 1, 0, 2, 0], "lengths": [2]},
                "h_path": {"type": "path", "closed": true, "color": "04040404", "vertexCount": 3,
                    "vertices": [1, 0, 0, 0, 1, 1, 1, 1, 0, 1, 1, 2, 2, 0, 1], "lengths": [3]},
                "i_point": {"type": "point", "rotation": 45, "x": 5, "y": 6, "color": "05050505"},
                "j_clip": {"type": "clipping", "end": "s1", "color": "06060606", "vertexCount": 3,
                    "vertices": [0, 0, 1, 0, 0, 1]},
                "k_clip": {"type": "clipping", "end": "s0", "color": "07070707", "vertexCount": 1,
                    "vertices": [1, 1, 1, 2, 1]}}}},
        {"name": "y", "bones": ["b"], "ik": ["i0"], "physics": ["ph1"], "attachments": {"s0": {
            "l_full": {"type": "linkedmesh", "skin": "z", "parent": "zmesh", "path": "img", "color": "08070605",
                "width": 20, "height": 21, "sequence": {"count": 6, "start": 5, "digits": 4, "setup": 3}},
            "l_min": {"type": "linkedmesh", "parent": "d_mesh", "timelines": false, "width": 22,
                "height": 23}}}},
        {"name": "z", "attachments": {"s0": {
            "zmesh": {"type": "mesh", "hull": 3, "uvs": [0, 0, 1, 0, 0, 1], "triangles": [0, 1, 2],
                "vertices": [1, 1, 11, 1, 1, 21], "width": 24, "height": 25}}}}],
    "events": {"e0": {"int": -3, "float": 0.5, "string": "hello"},
        "e1": {"int": 4, "float": 1.5, "audio": "s.ogg", "volume": 0.25, "balance": -0.5}},
    "animations": {"anim": {
        "bones": {"a": {"inherit": [{"inherit": "noScale"}, {"time": 1, "inherit": "noRotationOrReflection"}]}},
        "ik": {"i0": [
            {"mix": 0.5, "softness": 2, "curve": [0.25, 0.6, 0.75, 0.9, 0.3, 1.5, 0.7, 0.5]},
            {"time": 1, "bendPositive": false, "compress": true, "curve": "stepped"},
            {"time": 2, "mix": 0, "bendPositive": false, "stretch": true},
            {"time": 3, "mix": 0.75, "softness": 5, "bendPositive": false}]},
        "physics": {
            "": {"wind": [{"value": 6}], "reset": [{"time": 0.25}, {"time": 0.75}]},
            "ph0": {"inertia": [{"value": 1, "curve": [0.25, 1.25, 0.75, 1.75]}, {"time": 1, "value": 2}],
                "strength": [{"value": 80}], "damping": [{"value": 0.4}], "mass": [{"value": 4}],
                "gravity": [{"value": 7}], "mix": [{"value": 0.3}]}},
        "attachments": {"default": {"s0": {"d_mesh": {"deform": [{"vertices": [1, 2]}]}}}},
        "events": [{"time": 1, "name": "e0", "int": 7, "float": 8},
            {"time": 2, "name": "e1", "int": -9, "float": 10, "string": "x", "volume": 0.1, "balance": 0.2}]}}
    }"#;

    fn decode(bytes: &[u8]) -> Result<(SpineIr, LoadReport), DecodeError> {
        let mut report = LoadReport::new();
        let (ir, _) = crate::decode_skeleton(bytes, Atlas::default(), &mut report)?;
        Ok((ir, report))
    }

    /// `bytes` with the one run of `from` replaced.
    fn patched(mut bytes: Vec<u8>, from: &[u8], to: &[u8]) -> Vec<u8> {
        let at: Vec<usize> = (0..bytes.len()).filter(|&i| bytes[i..].starts_with(from)).collect();
        assert_eq!(at.len(), 1, "{from:?}");
        bytes.splice(at[0]..at[0] + from.len(), to.iter().copied());
        bytes
    }

    #[test]
    fn a_hand_written_42_skeleton_equals_the_same_rig_as_json() {
        let (binary, report) = decode(&hand_written()).expect("binary");
        let (json, json_report) = decode(JSON.as_bytes()).expect("json");

        // Field by field first, so that a difference says where it is.
        assert_eq!(binary.metadata, json.metadata);
        assert_eq!((binary.reference_scale, binary.keeps_constrained), (50.0, true));
        assert_eq!(binary.bones, json.bones);
        assert_eq!(binary.slots, json.slots);
        assert_eq!(binary.ik_constraints, json.ik_constraints);
        assert_eq!(binary.transform_constraints, json.transform_constraints);
        assert!(binary.transform_constraints.iter().all(|c| !c.shortest_turn));
        assert_eq!(binary.path_constraints, json.path_constraints);
        assert_eq!(binary.physics_constraints, json.physics_constraints);
        assert_eq!(binary.attachments.len(), json.attachments.len());
        for (a, b) in binary.attachments.iter().zip(&json.attachments) {
            assert_eq!(a, b);
        }
        assert_eq!(binary.skins, json.skins);
        assert_eq!(binary.events, json.events);
        let (a, b) = (&binary.animations[0], &json.animations[0]);
        assert_eq!(a.timelines.len(), b.timelines.len());
        for (a, b) in a.timelines.iter().zip(&b.timelines) {
            assert_eq!(a, b);
        }
        assert_eq!(binary, json);

        let links: Vec<_> = binary
            .attachments
            .iter()
            .filter_map(|a| match &a.kind {
                AttachmentKind::Mesh(m) => m.linked_to.as_ref().map(|l| (l.skin.clone(), l.resolved.is_some())),
                _ => None,
            })
            .collect();
        assert_eq!(links, [(Some("z".into()), true), (None, true)]);
        assert!(matches!(a.timelines.last(), Some(Timeline::Event { .. })));

        assert_eq!(report.warnings(), json_report.warnings());
        use a2d_core::ir::spine::ConstraintKind::{Ik, Physics};
        assert_eq!(binary.skins[1].constraints, [(Ik, 0), (Physics, 1)]);
    }

    #[test]
    fn a_linked_mesh_skin_index_skips_an_absent_default_skin() {
        #[rustfmt::skip]
        let bytes = |parent_skin: u8| {
            [
                vec![0, 0, 0, 0, 0, 0, 0, 1], s("4.2.22"), f(&[0.0, 0.0, 0.0, 0.0, 100.0]), vec![0],
                vec![2], s("m"), s("l"),                        // strings
                vec![1], s("root"), f(&[0.0; 8]), vec![0, 0],   // bones
                vec![1], s("s"), vec![0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0],
                vec![0, 0, 0, 0],                               // no constraints
                vec![0, 2],                                     // no default skin, two named
                s("y"), vec![0, 0, 0, 0, 0, 1, 0, 1, 2, 0x03, parent_skin, 1],
                s("z"), vec![0, 0, 0, 0, 0, 1, 0, 1, 1, 0x02, 3, 3], f(&[0.0; 12]), vec![0, 1, 2],
                vec![0, 0],                                     // events, animations
            ]
            .concat()
        };
        let (ir, report) = decode(&bytes(1)).expect("should decode");
        let AttachmentKind::Mesh(m) = &ir.attachments[0].kind else { panic!("a linked mesh") };
        assert_eq!(m.linked_to.as_ref().and_then(|l| l.skin.as_deref()), Some("z"), "{report}");
        assert_eq!(m.triangles, [0, 1, 2]);
        let err = decode(&bytes(2)).unwrap_err().to_string();
        assert!(err.contains("skin index 2"), "{err}");
    }

    #[test]
    fn values_that_lose_the_place_are_corrupt() {
        let cases: [(&[u8], &[u8], &str); 5] = [
            // The plain mesh: a hull of 5 in 3 vertices.
            (&[0x02, 3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0x41], &[0x02, 5, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0x41], "a hull of 5"),
            (&[30, 0x3D, 0xE1], &[0, 0x3D, 0xE1], "a rate of 0"),
            // The inherit keys.
            (&[10, 2, 0, 0, 0, 0, 3], &[10, 2, 0, 0, 0, 0, 5], "unknown inherit mode 5"),
            (&[5, 1, 0, 0, 0, 0, 0], &[3, 1, 0, 0, 0, 0, 0], "unknown physics timeline type 3"),
            // The type of the point attachment.
            (&[0x05, 0x42, 0x34], &[0x07, 0x42, 0x34], "unknown attachment type ordinal 7"),
        ];
        for (from, to, message) in cases {
            let err = decode(&patched(hand_written(), from, to)).unwrap_err().to_string();
            assert!(err.contains(message), "{message}: {err}");
        }
    }

    #[test]
    fn unusable_physics_values_are_replaced_and_reported_as_in_json() {
        let bytes = patched(hand_written(), &f(&[70.0, 0.9]), &f(&[-1.0, 0.9]));
        let bytes = patched(bytes, &f(&[0.0, 4.0]), &f(&[0.0, 0.0]));
        let (binary, report) = decode(&bytes).expect("should decode");
        let json = JSON.replace("\"strength\": 70", "\"strength\": -1");
        let json = json.replace("\"mass\": [{\"value\": 4}]", "\"mass\": [{\"value\": 0}]");
        let (json, json_report) = decode(json.as_bytes()).expect("json");
        assert_eq!(binary, json);
        assert_eq!(binary.physics_constraints[0].strength, 0.0);
        assert_eq!(report.warnings(), json_report.warnings());
    }

    #[test]
    fn a_cut_or_damaged_42_file_never_panics() {
        let full = hand_written();
        for cut in 0..full.len() {
            assert!(decode(&full[..cut]).is_err(), "cut at {cut}");
        }
        for i in 0..full.len() {
            for bit in [0x01u8, 0x80, 0xFF] {
                let mut bytes = full.clone();
                bytes[i] ^= bit;
                let _ = decode(&bytes);
            }
        }
        a2d_core::sweep::sweep("spine 4.2 binary", &full, |b| {
            let _ = decode(b);
        });
        let mut longer = full;
        longer.push(0);
        assert!(decode(&longer).unwrap_err().to_string().contains("bytes remain"));
    }

    /// Games ship their files without editor data, which the other array has. Weighted vertices
    /// here are `count` times one influence of the bone 0 at (`n`, `n + 1`).
    #[rustfmt::skip]
    fn without_editor_data() -> Vec<u8> {
        let weighted = |count: u8, n: f32| {
            (0..count).flat_map(|i| [vec![1, 0], f(&[n + f32::from(i), n + 1.0, 1.0])].concat()).collect::<Vec<u8>>()
        };
        [
            vec![0, 0, 0, 0, 0, 0, 0, 1], s("4.2.22"), f(&[0.0, 0.0, 0.0, 0.0, 100.0]), vec![0],
            vec![10], s("r"), s("b"), s("p"), s("c"), s("w"), s("o"), s("m"), s("l"), s("n"), s("q"),
            vec![1], s("root"), f(&[0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0]), vec![0, 0], // bones
            vec![1], s("s"), vec![0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0],
            vec![0, 0, 0, 0],                                   // no constraints
            vec![1, 0, 9],                                      // default skin: slot 0, 9 entries
            // Region with a name of its own (9 is "n") and no path.
            vec![1, 0x08, 9], f(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
            vec![2, 0x11, 2], weighted(2, 10.0),                // box
            vec![3, 0x54, 3], weighted(3, 20.0), f(&[7.0]),     // path: closed, weighted, length
            vec![4, 0x16, 0, 3], weighted(3, 30.0),             // clipping: end slot
            vec![5, 0x82, 3, 3], weighted(3, 40.0), f(&[0.0, 0.1, 0.2, 0.3, 0.4, 0.5]), vec![2, 1, 0],
            vec![6, 0x05], f(&[50.0, 51.0, 52.0]),              // point
            vec![7, 0x02, 3, 3], f(&[60.0, 61.0, 62.0, 63.0, 64.0, 65.0]),
            f(&[0.6, 0.7, 0.8, 0.9, 1.0, 0.0]), vec![0, 1, 2],
            vec![8, 0x03, 0, 7],                                // linked mesh: skin 0, parent "m"
            vec![10, 0x14, 3], f(&[70.0, 71.0, 72.0, 73.0, 74.0, 75.0, 8.0]), // path: closed, length
            vec![0, 0, 0],                                      // skins, events, animations
        ]
        .concat()
    }

    const WITHOUT_EDITOR_DATA: &str = r#"{
    "skeleton": {"hash": "1", "spine": "4.2.22"},
    "bones": [{"name": "root"}],
    "slots": [{"name": "s", "bone": "root"}],
    "skins": [{"name": "default", "attachments": {"s": {
        "r": {"name": "n", "x": 1, "y": 2, "scaleX": 3, "scaleY": 4, "width": 5, "height": 6},
        "b": {"type": "boundingbox", "color": "ffffffff", "vertexCount": 2,
            "vertices": [1, 0, 10, 11, 1, 1, 0, 11, 11, 1]},
        "p": {"type": "path", "closed": true, "constantSpeed": false, "color": "ffffffff", "vertexCount": 3,
            "vertices": [1, 0, 20, 21, 1, 1, 0, 21, 21, 1, 1, 0, 22, 21, 1], "lengths": [7]},
        "c": {"type": "clipping", "end": "s", "color": "ffffffff", "vertexCount": 3,
            "vertices": [1, 0, 30, 31, 1, 1, 0, 31, 31, 1, 1, 0, 32, 31, 1]},
        "w": {"type": "mesh", "hull": 3, "uvs": [0, 0.1, 0.2, 0.3, 0.4, 0.5], "triangles": [2, 1, 0],
            "vertices": [1, 0, 40, 41, 1, 1, 0, 41, 41, 1, 1, 0, 42, 41, 1]},
        "o": {"type": "point", "rotation": 50, "x": 51, "y": 52, "color": "ffffffff"},
        "m": {"type": "mesh", "hull": 3, "uvs": [0.6, 0.7, 0.8, 0.9, 1, 0], "triangles": [0, 1, 2],
            "vertices": [60, 61, 62, 63, 64, 65]},
        "l": {"type": "linkedmesh", "parent": "m", "timelines": false},
        "q": {"type": "path", "closed": true, "constantSpeed": false, "color": "ffffffff", "vertexCount": 3,
            "vertices": [70, 71, 72, 73, 74, 75], "lengths": [8]}}}}]
    }"#;

    #[test]
    fn a_42_skeleton_without_editor_data_equals_the_same_rig_as_json() {
        let (binary, report) = decode(&without_editor_data()).expect("binary");
        let (json, _) = decode(WITHOUT_EDITOR_DATA.as_bytes()).expect("json");
        assert!(report.is_empty(), "{report}");
        assert_eq!(binary, json);
    }

    #[test]
    fn a_triangle_index_past_the_vertices_is_corrupt() {
        let bytes = patched(without_editor_data(), &[0, 1, 2, 8], &[0, 1, 9, 8]);
        let err = decode(&bytes).unwrap_err().to_string();
        assert!(err.contains("triangle index 9 exceeds 3 vertices"), "{err}");
    }

    /// Patches of [`hand_written`] that say the same in other bytes.
    #[test]
    fn flag_bits_without_a_value_take_no_bytes() {
        let (plain, _) = decode(&hand_written()).expect("decodes");
        let first_key = f(&[0.0, 0.5, 2.0]);
        let stepped_key = f(&[2.0]);
        let cases: [(Vec<u8>, Vec<u8>); 4] = [
            // Curve bits on the first key, which ends no span.
            ([vec![0x0F], first_key.clone()].concat(), [vec![0xCF], first_key].concat()),
            // Stepped and Bezier at once: stepped.
            ([vec![0x60], stepped_key.clone()].concat(), [vec![0xE0], stepped_key.clone()].concat()),
            // An IK key's "not 1" without "not 0".
            ([vec![0x60], stepped_key.clone()].concat(), [vec![0x62], stepped_key].concat()),
            // The same of an IK constraint.
            (vec![8, 1, 1, 0, 0x02], vec![8, 1, 1, 0, 0x42]),
        ];
        for (from, to) in cases {
            let (ir, _) = decode(&patched(hand_written(), &from, &to)).expect("decodes");
            assert_eq!(ir, plain, "{to:?}");
        }
    }

    #[test]
    fn path_flags_name_every_mode() {
        use PathRotateMode::*;
        use PathSpacingMode::*;
        let p1 = |flags: u8| decode(&patched(hand_written(), &[1, 1, 2, 0, 0x0F], &[1, 1, 2, 0, flags]));
        for (flags, spacing, rotate) in [(0x09, Length, Chain), (0x0D, Percent, Chain), (0x07, Proportional, Tangent)] {
            let (ir, _) = p1(flags).expect("decodes");
            let c = &ir.path_constraints[1];
            assert_eq!((c.spacing_mode, c.rotate_mode), (spacing, rotate), "{flags:#x}");
        }
        let err = p1(0x1F).unwrap_err().to_string();
        assert!(err.contains("unknown path rotate mode 3"), "{err}");
    }

    #[test]
    fn physics_timelines_reach_the_last_constraint_and_no_further() {
        let with_index = |index: u8| decode(&patched(hand_written(), &[1, 6, 0, 2, 1], &[index, 6, 0, 2, 1]));
        let (ir, _) = with_index(2).expect("the last");
        let last = Some(PhysicsConstraintId(1));
        assert!(ir.animations[0].timelines.iter().any(|t| matches!(
            t,
            Timeline::Physics { constraint, .. } if *constraint == last
        )));
        let err = with_index(3).unwrap_err().to_string();
        assert!(err.contains("physics constraint index 3 out of range"), "{err}");
        let err = decode(&patched(hand_written(), &[8, 2, 0x3E], &[9, 2, 0x3E])).unwrap_err().to_string();
        assert!(err.contains("unknown physics timeline type 9"), "{err}");
    }

    #[test]
    fn an_empty_event_key_string_overrides_the_events_own() {
        let key = |string: u8| [vec![0, 14], f(&[8.0]), vec![string]].concat();
        let (ir, _) = decode(&patched(hand_written(), &key(0), &key(1))).expect("decodes");
        let Some(Timeline::Event { keys }) = ir.animations[0].timelines.last() else { panic!("events") };
        assert_eq!((ir.events[0].string_value.as_str(), keys[0].string_value.as_deref()), ("hello", Some("")));
    }

    #[test]
    fn unusable_setup_values_are_replaced() {
        let bytes = patched(hand_written(), &f(&[4.0, 50.0]), &f(&[4.0, 0.0]));
        let bytes = patched(bytes, &f(&[0.11, 70.0, 0.9, 0.5]), &f(&[f32::INFINITY, 70.0, 2.0, 0.0]));
        let (ir, report) = decode(&bytes).expect("should decode");
        let c = &ir.physics_constraints[0];
        assert_eq!((ir.reference_scale, c.inertia, c.damping, c.mass_inverse), (100.0, 1.0, 1.0, 1.0));
        for field in ["referenceScale", "inertia", "damping", "mass"] {
            assert!(report.to_string().contains(field), "{field}: {report}");
        }
    }

    #[test]
    fn ik_on_more_than_two_bones_is_reported() {
        let (ir, report) =
            decode(&patched(hand_written(), &[0, 2, 1, 2, 0, 0xFB], &[0, 3, 1, 2, 1, 0, 0xFB])).expect("decodes");
        assert_eq!(ir.ik_constraints[0].bones.len(), 3);
        assert!(report.to_string().contains("ik chain of 3 bones"), "{report}");
    }

    #[test]
    fn a_clipping_end_slot_past_the_slots_is_reported() {
        let clip = |end: u8| [r("j_clip"), 0x06, end, 3];
        let (ir, report) = decode(&patched(hand_written(), &clip(1), &clip(9))).expect("loads");
        assert!(ir.attachments.iter().any(|a| matches!(&a.kind, AttachmentKind::Clipping(c) if c.end_slot.is_none())));
        assert!(report.to_string().contains("clipping end slot"), "{report}");
    }

    /// The hand-written skeleton with a sequence timeline of `frames` in front
    /// of its deform timeline.
    fn with_sequence(frames: &[(f32, [u8; 4], f32)]) -> Vec<u8> {
        let name = r("d_mesh");
        // One more attachment timeline: type 1, then per frame time, mode and index, delay.
        let mut sequence = vec![1, 0, 1, 0, 2, name, 1, frames.len() as u8];
        for (time, packed, delay) in frames {
            sequence.extend(f(&[*time]));
            sequence.extend(packed);
            sequence.extend(f(&[*delay]));
        }
        sequence.extend([name, 0]);
        patched(hand_written(), &[1, 0, 1, 0, 1, name, 0], &sequence)
    }

    #[test]
    fn a_sequence_timeline_decodes_the_same_from_binary_and_json() {
        // Every mode by its number, with that number as the frame.
        let frames: Vec<_> = (0u8..7).map(|n| (f32::from(n) * 0.5, [0, 0, 0, n * 0x11], 0.1)).collect();
        let bytes = with_sequence(&frames);
        let (binary, report) = decode(&bytes).expect("binary");
        let doc = JSON.replace(
            r#""d_mesh": {"deform""#,
            r#""d_mesh": {"sequence": [{"delay": 0.1},
                {"time": 0.5, "mode": "once", "index": 1}, {"time": 1, "mode": "loop", "index": 2},
                {"time": 1.5, "mode": "pingpong", "index": 3}, {"time": 2, "mode": "onceReverse", "index": 4},
                {"time": 2.5, "mode": "loopReverse", "index": 5},
                {"time": 3, "mode": "pingpongReverse", "index": 6}], "deform""#,
        );
        assert_ne!(doc, JSON);
        let (json, _) = decode(doc.as_bytes()).expect("json");
        assert!(!report.to_string().contains("sequence"), "{report}");
        assert_eq!(binary.animations, json.animations);
        assert!(binary.animations[0].timelines.iter().any(|t| matches!(t, Timeline::Sequence { .. })));
    }

    #[test]
    fn a_damaged_sequence_key_is_an_error_or_reported() {
        let err = decode(&with_sequence(&[(0.0, [0, 0, 0, 0x17], 0.1)])).unwrap_err().to_string();
        assert!(err.contains("unknown sequence mode 7"), "{err}");
        let (ir, report) = decode(&with_sequence(&[(0.0, [0xFF, 0xFF, 0xFF, 0xF1], 0.1)])).expect("loads");
        assert!(report.to_string().contains("-1 is before the first frame"), "{report}");
        let keys = ir.animations[0].timelines.iter().find_map(|t| match t {
            Timeline::Sequence { keys, .. } => Some(keys),
            _ => None,
        });
        assert_eq!(keys.expect("a sequence timeline")[0].index, 0);
    }
}
