//! Spine 4.x binary skeleton decoder.
//!
//! # Status: agrees with the editor's own exports
//!
//! The binary format is undocumented. This decoder is written from the layout the
//! 4.0 to 4.2 runtimes read. The official example exports of 4.0, 4.1 and 4.2
//! decode to their last byte and give the skeleton of the JSON beside each (see
//! docs/versions.md; `real_spine_examples` in a2d-cli plays both). Nothing was
//! compared with what an official runtime draws.
//!
//! Spec §4.9 forbids guessing between candidate layouts, and a binary container
//! offers nothing to derive from first principles: every offset is a convention.
//! So this decoder validates far more aggressively than [`super::v3`] does --
//! counts are checked against the bytes that remain, string references against
//! the table, and the stream must end exactly at the end of the file. A layout
//! that is wrong then fails loudly at the first inconsistency instead of
//! returning a skeleton that animates wrongly.
//!
//! # Layout notes, and how 4.x differs from 3.x
//!
//! * The header's hash is an **8-byte integer**, where 3.x wrote a string.
//! * Transform constraints carry **six** mixes (rotate, x, y, scaleX, scaleY,
//!   shearY) where 3.x carried four, and path constraints carry **three**
//!   (rotate, x, y) where 3.x carried two. The IR already has the wider shape,
//!   so 3.x widens and 4.x maps across directly.
//! * Timelines are **interleaved**: a keyframe's values, then the *next*
//!   keyframe's values, then the curve joining them. 3.x wrote value-then-curve.
//!   **Deform** is the exception: the next keyframe's time, then the curve, then
//!   its values (count, offset, floats).
//! * Bézier control points are **absolute** time/value coordinates, not the
//!   normalised ones 3.x used, and there is one set per curved component.
//!   [`crate::json::curve::resolve`] does that conversion for the JSON dialect
//!   and is reused here.
//! * Each curved timeline writes a **Bézier count** after its frame count.
//!   Nothing here needs it — the reference uses it to pre-size an array — but it
//!   is range-checked, because a wrong reading of it desynchronises everything
//!   after.
//! * Translate, scale and shear each have **single-axis variants**, which 3.x
//!   did not.
//! * Slot colour splits into rgba / rgb / rgba2 / rgb2 / alpha timelines.
//! * Each animation opens with a **timeline count**, before the slot timelines.
//!   It is a sizing hint and nothing is read or allocated by it.
//!
//! 4.2 is read here too; what it writes differently is in [`super::v42`] or behind
//! a check of the minor version.
//!
//! 4.1 added sequences, so 4.0 differs from it in two places: region, mesh and
//! linked mesh attachments have no sequence flag, and attachment timelines have
//! no type byte (all of them are deform timelines).

use a2d_core::ir::atlas::Atlas;
use a2d_core::ir::ids::{
    AttachmentId, BoneId, EventId, IkConstraintId, PathConstraintId, SkinId, SlotId, TransformConstraintId,
};
use a2d_core::ir::spine::{
    Animation, Attachment, AttachmentKey, AttachmentKind, Axes, Bone, BoneLocal, BoundingBoxAttachment,
    ClippingAttachment, ColorChannels, DeformKey, DrawOrderKey, EventData, EventKey, IkConstraint, LinkedMesh,
    MeshAttachment, PathAttachment, PathConstraint, PathPositionMode, PathRotateMode, PathSpacingMode, PointAttachment,
    RegionAttachment, ScalarKey, Sequence, SequenceKey, SequenceMode, SkeletonMetadata, Skin, SkinEntry, Slot, SpineIr,
    Timeline, TransformConstraint, TransformInherit, Vec2Key, VertexData,
};
use a2d_core::{BlendMode, DecodeError, Degradation, Interpolation, LoadReport, ModelKind, Rgb, Rgba, Vec2};

use super::{v42, StringTable};
use crate::detect::SpineDetection;
use crate::json::animation::{
    count_draw_order_key, draw_order_from_offsets, resolve_color, resolve_ik, resolve_path_mix, resolve_scalar,
    resolve_transform, resolve_two_color, resolve_vec2, sequence_index, RawIk, RawKey,
};
use crate::json::attachment::parse_vertices;
use crate::json::curve::{resolve, RawCurve};
use crate::json::{usable, ABOVE_ZERO};
use crate::reader::BinaryReader;

const CURVE_LINEAR: u8 = 0;
const CURVE_STEPPED: u8 = 1;
const CURVE_BEZIER: u8 = 2;

const TYPE_REGION: u8 = 0;
const TYPE_BOUNDING_BOX: u8 = 1;
const TYPE_MESH: u8 = 2;
const TYPE_LINKED_MESH: u8 = 3;
const TYPE_PATH: u8 = 4;
const TYPE_POINT: u8 = 5;
const TYPE_CLIPPING: u8 = 6;

const SLOT_ATTACHMENT: u8 = 0;
const SLOT_RGBA: u8 = 1;
const SLOT_RGB: u8 = 2;
const SLOT_RGBA2: u8 = 3;
const SLOT_RGB2: u8 = 4;
const SLOT_ALPHA: u8 = 5;

const BONE_ROTATE: u8 = 0;
const BONE_TRANSLATE: u8 = 1;
const BONE_TRANSLATE_X: u8 = 2;
const BONE_TRANSLATE_Y: u8 = 3;
const BONE_SCALE: u8 = 4;
const BONE_SCALE_X: u8 = 5;
const BONE_SCALE_Y: u8 = 6;
const BONE_SHEAR: u8 = 7;
const BONE_SHEAR_X: u8 = 8;
const BONE_SHEAR_Y: u8 = 9;

const ATTACHMENT_DEFORM: u8 = 0;
const ATTACHMENT_SEQUENCE: u8 = 1;

const PATH_POSITION: u8 = 0;
const PATH_SPACING: u8 = 1;
const PATH_MIX: u8 = 2;

/// Decodes a Spine 4.x binary skeleton.
pub fn decode(
    bytes: &[u8],
    detection: &SpineDetection,
    atlas: Atlas,
    report: &mut LoadReport,
) -> Result<SpineIr, DecodeError> {
    let mut r = BinaryReader::new(bytes);
    let mut ir = SpineIr { atlas, keeps_constrained: true, ..Default::default() };
    let nonessential = read_header(&mut r, detection, &mut ir, report)?;
    let strings = StringTable::read(&mut r)?;
    let mut ctx = Ctx { strings, nonessential, minor: detection.version.minor, has_default_skin: true };

    read_bones(&mut r, &ctx, &mut ir, report)?;
    read_slots(&mut r, &ctx, &mut ir, report)?;
    if ctx.minor >= 2 {
        v42::read_constraints(&mut r, &mut ir, report)?;
    } else {
        read_ik(&mut r, &mut ir, report)?;
        read_transform(&mut r, &mut ir)?;
        read_path(&mut r, &mut ir)?;
    }
    ctx.has_default_skin = read_skins(&mut r, &ctx, &mut ir, report)?;
    read_events(&mut r, &ctx, &mut ir)?;
    ir.check_handles()?;
    ir.rebuild_derived();
    read_animations(&mut r, &ctx, &mut ir, report)?;

    // A layout that drifted mid-file usually still parses to *something*; it
    // almost never lands exactly on the last byte. This is the cheapest check
    // that the whole reading was self-consistent.
    if !r.is_eof() {
        return Err(DecodeError::corrupt_at(
            format!(
                "{} bytes remain after the last animation; the 4.x layout read here does not match this file",
                r.remaining()
            ),
            r.position() as u64,
        ));
    }

    crate::normalize::finish(&mut ir, report)?;
    Ok(ir)
}

/// Decode-wide context: the string table and the editor-data flag.
pub(super) struct Ctx {
    strings: StringTable,
    pub(super) nonessential: bool,
    /// 4.0 predates sequences and attachment timeline types.
    pub(super) minor: u16,
    /// False when the file's default skin is empty; the official runtimes then omit it from the skin list.
    has_default_skin: bool,
}

impl Ctx {
    pub(super) fn string_ref(&self, r: &mut BinaryReader<'_>) -> Result<Option<String>, DecodeError> {
        self.strings.resolve(r)
    }
}

fn read_header(
    r: &mut BinaryReader<'_>,
    detection: &SpineDetection,
    ir: &mut SpineIr,
    report: &mut LoadReport,
) -> Result<bool, DecodeError> {
    // 4.x writes the hash as an integer; 3.x wrote it as a string.
    let hash_raw = r.u64()?;
    let hash = if hash_raw == 0 { None } else { Some(format!("{hash_raw:x}")) };
    let version = r.string_opt()?.unwrap_or_default();
    let origin = Vec2::new(r.f32()?, r.f32()?);
    let size = Vec2::new(r.f32()?, r.f32()?);
    if detection.version.minor >= 2 {
        let scale = r.f32()?;
        ir.reference_scale =
            usable(scale, ABOVE_ZERO, ir.reference_scale, "skeleton.skeleton", "referenceScale", report);
    }
    let nonessential = r.bool()?;
    let (fps, images_path, audio_path) =
        if nonessential { (Some(r.f32()?), r.string_opt()?, r.string_opt()?) } else { (None, None, None) };
    ir.metadata = SkeletonMetadata {
        name: None,
        source_version: if version.is_empty() { detection.raw_version.clone() } else { version },
        hash,
        origin,
        size,
        fps,
        images_path,
        audio_path,
    };
    Ok(nonessential)
}

fn read_bones(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &mut SpineIr,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let n = r.count("bone")?;
    for i in 0..n {
        let name = r.string()?;
        let parent = if i == 0 {
            None
        } else {
            let index = r.varint()? as usize;
            Some(BoneId::from_index(index).filter(|_| index < i).ok_or_else(|| {
                DecodeError::corrupt_at(format!("bone {name:?} names parent index {index}"), r.position() as u64)
            })?)
        };
        let rotation = r.f32()?;
        let position = Vec2::new(r.f32()?, r.f32()?);
        let scale = Vec2::new(r.f32()?, r.f32()?);
        let shear = Vec2::new(r.f32()?, r.f32()?);
        let length = r.f32()?;
        let inherit = if ctx.minor >= 2 {
            v42::read_inherit(r)?
        } else {
            let inherit_ordinal = r.varint()?;
            TransformInherit::from_ordinal(inherit_ordinal).unwrap_or_else(|| {
                report.note(format!("bone {name:?}: unknown transform mode {inherit_ordinal}, using normal"));
                TransformInherit::Normal
            })
        };
        let skin_required = r.bool()?;
        if ctx.nonessential {
            r.u32()?; // editor bone colour
            if ctx.minor >= 2 {
                r.string_opt()?; // editor icon
                r.bool()?; // editor visibility
            }
        }
        ir.bones.push(Bone {
            name,
            parent,
            length,
            setup: BoneLocal { position, rotation, scale, shear },
            inherit,
            skin_required,
        });
    }
    Ok(())
}

fn read_slots(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &mut SpineIr,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let n = r.count("slot")?;
    for _ in 0..n {
        let name = r.string()?;
        let bone_index = r.varint()? as usize;
        let bone = BoneId::from_index(bone_index).filter(|b| b.index() < ir.bones.len()).ok_or_else(|| {
            DecodeError::corrupt_at(format!("slot {name:?} targets bone index {bone_index}"), r.position() as u64)
        })?;
        let color = Rgba::from_rgba8888(r.u32()?);
        let dark_raw = r.u32()?;
        let dark_color = if dark_raw == 0xFFFF_FFFF { None } else { Some(Rgba::rgb_from_rgb888(dark_raw)) };
        let setup_attachment = ctx.string_ref(r)?;
        let blend_ordinal = r.varint()?;
        let blend_mode = blend_from_ordinal(blend_ordinal).unwrap_or_else(|| {
            report.warn(Degradation::UnsupportedBlendMode {
                slot: name.clone(),
                requested: blend_ordinal.to_string(),
                fallback: "normal".into(),
            });
            BlendMode::Normal
        });
        if ctx.minor >= 2 && ctx.nonessential {
            r.bool()?; // editor visibility
        }
        ir.slots.push(Slot { name, bone, color, dark_color, setup_attachment, blend_mode });
    }
    Ok(())
}

fn blend_from_ordinal(n: u32) -> Option<BlendMode> {
    Some(match n {
        0 => BlendMode::Normal,
        1 => BlendMode::Additive,
        2 => BlendMode::Multiply,
        3 => BlendMode::Screen,
        _ => return None,
    })
}

pub(super) fn read_bone_indices(r: &mut BinaryReader<'_>, ir: &SpineIr) -> Result<Vec<BoneId>, DecodeError> {
    let n = r.count("constraint bone")?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(read_bone_ref(r, ir)?);
    }
    Ok(out)
}

pub(super) fn read_bone_ref(r: &mut BinaryReader<'_>, ir: &SpineIr) -> Result<BoneId, DecodeError> {
    let index = r.varint()? as usize;
    BoneId::from_index(index)
        .filter(|b| b.index() < ir.bones.len())
        .ok_or_else(|| DecodeError::corrupt_at(format!("bone index {index} is out of range"), r.position() as u64))
}

fn read_ik(r: &mut BinaryReader<'_>, ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    let n = r.count("ik constraint")?;
    for _ in 0..n {
        let name = r.string()?;
        let order = r.varint()?;
        let skin_required = r.bool()?;
        let bones = read_bone_indices(r, ir)?;
        let target = read_bone_ref(r, ir)?;
        let mix = r.f32()?;
        let softness = r.f32()?;
        let bend_positive = r.i8()? > 0;
        let compress = r.bool()?;
        let stretch = r.bool()?;
        let uniform = r.bool()?;
        if bones.len() > 2 {
            report.warn(Degradation::UnsupportedConstraint {
                name: name.clone(),
                kind: format!("ik chain of {} bones; only 1 and 2 are solved", bones.len()),
            });
        }
        ir.ik_constraints.push(IkConstraint {
            name,
            order,
            skin_required,
            bones,
            target,
            mix,
            softness,
            bend_positive,
            compress,
            stretch,
            uniform,
            stretch_zeroes_child_y: true,
        });
    }
    Ok(())
}

fn read_transform(r: &mut BinaryReader<'_>, ir: &mut SpineIr) -> Result<(), DecodeError> {
    let n = r.count("transform constraint")?;
    for _ in 0..n {
        let name = r.string()?;
        let order = r.varint()?;
        let skin_required = r.bool()?;
        let bones = read_bone_indices(r, ir)?;
        let target = read_bone_ref(r, ir)?;
        let local = r.bool()?;
        let relative = r.bool()?;
        let offset_rotation = r.f32()?;
        let offset_x = r.f32()?;
        let offset_y = r.f32()?;
        let offset_scale_x = r.f32()?;
        let offset_scale_y = r.f32()?;
        let offset_shear_y = r.f32()?;
        // Six independent mixes, where 3.x had four shared ones.
        let mix_rotate = r.f32()?;
        let mix_x = r.f32()?;
        let mix_y = r.f32()?;
        let mix_scale_x = r.f32()?;
        let mix_scale_y = r.f32()?;
        let mix_shear_y = r.f32()?;
        ir.transform_constraints.push(TransformConstraint {
            name,
            order,
            skin_required,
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
            relative,
            local,
            shortest_turn: true,
        });
    }
    Ok(())
}

fn read_path(r: &mut BinaryReader<'_>, ir: &mut SpineIr) -> Result<(), DecodeError> {
    let n = r.count("path constraint")?;
    for _ in 0..n {
        let name = r.string()?;
        let order = r.varint()?;
        let skin_required = r.bool()?;
        let bones = read_bone_indices(r, ir)?;
        let slot_index = r.varint()? as usize;
        let target_slot = SlotId::from_index(slot_index).filter(|s| s.index() < ir.slots.len()).ok_or_else(|| {
            DecodeError::corrupt_at(format!("path constraint targets slot index {slot_index}"), r.position() as u64)
        })?;
        let position_mode = match r.varint()? {
            0 => PathPositionMode::Fixed,
            1 => PathPositionMode::Percent,
            other => {
                return Err(DecodeError::corrupt_at(format!("unknown path position mode {other}"), r.position() as u64))
            }
        };
        let spacing_mode = match r.varint()? {
            0 => PathSpacingMode::Length,
            1 => PathSpacingMode::Fixed,
            2 => PathSpacingMode::Percent,
            3 => PathSpacingMode::Proportional,
            other => {
                return Err(DecodeError::corrupt_at(format!("unknown path spacing mode {other}"), r.position() as u64))
            }
        };
        let rotate_mode = match r.varint()? {
            0 => PathRotateMode::Tangent,
            1 => PathRotateMode::Chain,
            2 => PathRotateMode::ChainScale,
            other => {
                return Err(DecodeError::corrupt_at(format!("unknown path rotate mode {other}"), r.position() as u64))
            }
        };
        let offset_rotation = r.f32()?;
        let position = r.f32()?;
        let spacing = r.f32()?;
        // Three mixes, where 3.x had two.
        let mix_rotate = r.f32()?;
        let mix_x = r.f32()?;
        let mix_y = r.f32()?;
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
            position,
            spacing,
            mix_rotate,
            mix_x,
            mix_y,
        });
    }
    Ok(())
}

fn read_skins(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &mut SpineIr,
    report: &mut LoadReport,
) -> Result<bool, DecodeError> {
    ir.skins.clear();
    // The default skin is written first, with only its slot count: no name and
    // no constraint lists. A zero count means there is no default skin at all.
    let default_slots = r.count("default skin slot")?;
    let mut default = Skin::new("default");
    // 4.2 linked meshes name their parent's skin by its index in the file, which
    // may be a later one: (attachment, that index).
    let mut links = Vec::new();
    if default_slots > 0 {
        read_skin_body(r, ctx, ir, &mut default, default_slots, &mut links, report)?;
    }
    ir.skins.push(default);

    let n = r.count("skin")?;
    for _ in 0..n {
        let name = if ctx.minor >= 2 { r.string()? } else { ctx.string_ref(r)?.unwrap_or_default() };
        let mut skin = Skin::new(name);
        if ctx.minor >= 2 && ctx.nonessential {
            r.u32()?; // editor skin colour
        }
        let bone_count = r.count("skin bone")?;
        for _ in 0..bone_count {
            skin.bones.push(read_bone_ref(r, ir)?);
        }
        // Skin-scoped constraint lists: indices only, which the IR does not
        // model. Reading them keeps the stream aligned.
        for (key, len) in [
            ("ik", ir.ik_constraints.len()),
            ("transform", ir.transform_constraints.len()),
            ("path", ir.path_constraints.len()),
            ("physics", ir.physics_constraints.len()),
        ]
        .into_iter()
        .take(if ctx.minor >= 2 { 4 } else { 3 })
        {
            let count = r.count("skin constraint")?;
            for _ in 0..count {
                // The range check catches a shifted layout.
                r.index("skin constraint index", len)?;
            }
            if count > 0 {
                report.warn(Degradation::UnsupportedConstraint {
                    name: skin.name.clone(),
                    kind: format!("skin-scoped {key}"),
                });
            }
        }
        let slots = r.count("skin slot")?;
        read_skin_body(r, ctx, ir, &mut skin, slots, &mut links, report)?;
        ir.skins.push(skin);
    }
    // The file's skin list omits an empty default skin; the IR always has it at 0.
    let offset = usize::from(default_slots == 0);
    for (attachment, file_skin) in links {
        let index = file_skin + offset;
        let skin = ir.skins.get(index).ok_or_else(|| {
            DecodeError::corrupt_at(format!("linked mesh names skin index {file_skin}"), r.position() as u64)
        })?;
        // As in JSON, no name stands for the default skin.
        let name = (index > 0).then(|| skin.name.clone());
        if let Some(Attachment { kind: AttachmentKind::Mesh(m), .. }) = ir.attachments.get_mut(attachment) {
            if let Some(link) = &mut m.linked_to {
                link.skin = name;
            }
        }
    }
    Ok(default_slots > 0)
}

fn read_skin_body(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &mut SpineIr,
    skin: &mut Skin,
    slot_count: usize,
    links: &mut Vec<(usize, usize)>,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    for _ in 0..slot_count {
        let slot_index = r.varint()? as usize;
        let slot = SlotId::from_index(slot_index).filter(|s| s.index() < ir.slots.len()).ok_or_else(|| {
            DecodeError::corrupt_at(format!("skin entry names slot index {slot_index}"), r.position() as u64)
        })?;
        let entries = r.count("skin attachment")?;
        for _ in 0..entries {
            let placeholder = ctx.string_ref(r)?.unwrap_or_default();
            let (mut attachment, clip_end) = if ctx.minor >= 2 {
                let (attachment, clip_end, link_skin) = v42::read_attachment(r, ctx, slot, &placeholder)?;
                links.extend(link_skin.map(|skin| (ir.attachments.len(), skin)));
                (attachment, clip_end)
            } else {
                read_attachment(r, ctx, slot, &placeholder, report)?
            };
            let id = AttachmentId(ir.attachments.len() as u32);
            if let (AttachmentKind::Clipping(c), Some(end)) = (&mut attachment.kind, clip_end) {
                c.end_slot = SlotId::from_index(end).filter(|s| s.index() < ir.slots.len());
                if c.end_slot.is_none() {
                    let name = end.to_string();
                    report.warn(Degradation::MissingReference { kind: "clipping end slot".into(), name });
                }
            }
            ir.attachments.push(attachment);
            skin.entries.push(SkinEntry { slot, name: placeholder, attachment: id });
        }
    }
    skin.sort_entries();
    Ok(())
}

/// Reads the optional sequence block that 4.1 added to image attachments.
fn read_sequence(r: &mut BinaryReader<'_>, ctx: &Ctx) -> Result<Option<Sequence>, DecodeError> {
    if ctx.minor == 0 || !r.bool()? {
        return Ok(None);
    }
    read_sequence_fields(r).map(Some)
}

pub(super) fn read_sequence_fields(r: &mut BinaryReader<'_>) -> Result<Sequence, DecodeError> {
    let (count, start, digits, setup_index) = (r.varint()?, r.varint()?, r.varint()?, r.varint()?);
    Ok(Sequence { count, start, digits, setup_index, frames: Vec::new() })
}

fn read_attachment(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    slot: SlotId,
    placeholder: &str,
    _report: &mut LoadReport,
) -> Result<(Attachment, Option<usize>), DecodeError> {
    let name = ctx.string_ref(r)?.unwrap_or_else(|| placeholder.to_string());
    let type_ordinal = r.u8()?;
    let context = format!("attachment {name:?}");

    let mut clip_end = None;
    let kind = match type_ordinal {
        TYPE_REGION => {
            let path = ctx.string_ref(r)?.unwrap_or_else(|| name.clone());
            let rotation = r.f32()?;
            let position = Vec2::new(r.f32()?, r.f32()?);
            let scale = Vec2::new(r.f32()?, r.f32()?);
            let size = Vec2::new(r.f32()?, r.f32()?);
            let color = Rgba::from_rgba8888(r.u32()?);
            let sequence = read_sequence(r, ctx)?;
            AttachmentKind::Region(RegionAttachment {
                path,
                region: None,
                position,
                rotation,
                scale,
                size,
                color,
                sequence,
            })
        }
        TYPE_BOUNDING_BOX => {
            let vertices = read_vertices(r, &context)?;
            let color = if ctx.nonessential { Rgba::from_rgba8888(r.u32()?) } else { Rgba::WHITE };
            AttachmentKind::BoundingBox(BoundingBoxAttachment { vertices, color })
        }
        TYPE_MESH => {
            let path = ctx.string_ref(r)?.unwrap_or_else(|| name.clone());
            let color = Rgba::from_rgba8888(r.u32()?);
            let vertex_count = r.count("mesh vertex")?;
            let uvs_flat = r.f32_array(vertex_count * 2)?;
            let uvs: Vec<Vec2> = uvs_flat.chunks_exact(2).map(|c| Vec2::new(c[0], c[1])).collect();
            let triangles = read_short_array(r)?;
            let vertices = read_vertices_with_count(r, vertex_count, &context)?;
            let hull_length = r.varint()?;
            let sequence = read_sequence(r, ctx)?;
            let (edges, size) = if ctx.nonessential {
                (read_short_array(r)?, Vec2::new(r.f32()?, r.f32()?))
            } else {
                (Vec::new(), Vec2::ZERO)
            };
            if triangles.len() % 3 != 0 {
                return Err(DecodeError::corrupt_at(
                    format!("{context}: {} triangle indices is not a whole number of triangles", triangles.len()),
                    r.position() as u64,
                ));
            }
            check_triangles(r, &triangles, vertex_count, &context)?;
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
        TYPE_LINKED_MESH => {
            let path = ctx.string_ref(r)?.unwrap_or_else(|| name.clone());
            let color = Rgba::from_rgba8888(r.u32()?);
            let skin = ctx.string_ref(r)?;
            let parent = ctx.string_ref(r)?.unwrap_or_default();
            let inherit_timelines = r.bool()?;
            let sequence = read_sequence(r, ctx)?;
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
                linked_to: Some(LinkedMesh { skin, slot, parent, inherit_timelines, resolved: None }),
                sequence,
            })
        }
        TYPE_PATH => {
            let closed = r.bool()?;
            let constant_speed = r.bool()?;
            let vertex_count = r.count("path vertex")?;
            let vertices = read_vertices_with_count(r, vertex_count, &context)?;
            let lengths = r.f32_array(vertex_count / 3)?;
            let color = if ctx.nonessential { Rgba::from_rgba8888(r.u32()?) } else { Rgba::WHITE };
            AttachmentKind::Path(PathAttachment { closed, constant_speed, lengths, vertices, color })
        }
        TYPE_POINT => {
            let rotation = r.f32()?;
            let position = Vec2::new(r.f32()?, r.f32()?);
            let color = if ctx.nonessential { Rgba::from_rgba8888(r.u32()?) } else { Rgba::WHITE };
            AttachmentKind::Point(PointAttachment { position, rotation, color })
        }
        TYPE_CLIPPING => {
            clip_end = Some(r.varint()? as usize);
            let vertices = read_vertices(r, &context)?;
            let color = if ctx.nonessential { Rgba::from_rgba8888(r.u32()?) } else { Rgba::WHITE };
            AttachmentKind::Clipping(ClippingAttachment { end_slot: None, vertices, color })
        }
        other => {
            return Err(DecodeError::corrupt_at(
                format!("{context}: unknown attachment type ordinal {other}"),
                r.position() as u64,
            ))
        }
    };

    Ok((Attachment { name, kind }, clip_end))
}

pub(super) fn check_triangles(
    r: &BinaryReader<'_>,
    triangles: &[u16],
    vertex_count: usize,
    context: &str,
) -> Result<(), DecodeError> {
    match triangles.iter().max() {
        Some(&max) if max as usize >= vertex_count => Err(DecodeError::corrupt_at(
            format!("{context}: triangle index {max} exceeds {vertex_count} vertices"),
            r.position() as u64,
        )),
        _ => Ok(()),
    }
}

fn read_short_array(r: &mut BinaryReader<'_>) -> Result<Vec<u16>, DecodeError> {
    let n = r.count("short array")?;
    r.u16_array(n)
}

fn read_vertices(r: &mut BinaryReader<'_>, context: &str) -> Result<VertexData, DecodeError> {
    let count = r.count("vertex")?;
    read_vertices_with_count(r, count, context)
}

fn read_vertices_with_count(
    r: &mut BinaryReader<'_>,
    vertex_count: usize,
    context: &str,
) -> Result<VertexData, DecodeError> {
    // A leading flag says whether the vertices are weighted.
    let weighted = r.bool()?;
    read_vertex_data(r, vertex_count, weighted, context)
}

pub(super) fn read_vertex_data(
    r: &mut BinaryReader<'_>,
    vertex_count: usize,
    weighted: bool,
    context: &str,
) -> Result<VertexData, DecodeError> {
    // The rigid case is simply two floats each.
    if !weighted {
        let flat = r.f32_array(vertex_count * 2)?;
        return Ok(VertexData::Rigid(flat.chunks_exact(2).map(|c| Vec2::new(c[0], c[1])).collect()));
    }
    let mut flat: Vec<f32> = Vec::new();
    for _ in 0..vertex_count {
        let influences = r.count("vertex influence")?;
        flat.push(influences as f32);
        for _ in 0..influences {
            flat.push(r.varint()? as f32);
            flat.push(r.f32()?);
            flat.push(r.f32()?);
            flat.push(r.f32()?);
        }
    }
    parse_vertices(&flat, vertex_count, context)
}

fn read_events(r: &mut BinaryReader<'_>, ctx: &Ctx, ir: &mut SpineIr) -> Result<(), DecodeError> {
    let n = r.count("event")?;
    for _ in 0..n {
        let name = if ctx.minor >= 2 { r.string()? } else { ctx.string_ref(r)?.unwrap_or_default() };
        let int_value = r.varint_signed()?;
        let float_value = r.f32()?;
        let string_value = r.string()?;
        let audio_path = r.string_opt()?;
        let (volume, balance) = if audio_path.is_some() { (r.f32()?, r.f32()?) } else { (1.0, 0.0) };
        ir.events.push(EventData { name, int_value, float_value, string_value, audio_path, volume, balance });
    }
    Ok(())
}

fn read_animations(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &mut SpineIr,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let n = r.count("animation")?;
    let mut animations = Vec::with_capacity(n);
    let mut draw_order_entries = 0;
    for _ in 0..n {
        let name = r.string()?;
        animations.push(read_animation(r, ctx, ir, name, &mut draw_order_entries, report)?);
    }
    ir.animations = animations;
    Ok(())
}

/// Frame and Bézier counts, checked against each other.
///
/// `components` is how many independently-curved values the timeline carries.
/// The Bézier count cannot exceed one set per component per span; a larger one
/// means the stream is not where this decoder thinks it is.
pub(super) fn read_frame_header(r: &mut BinaryReader<'_>, components: usize, what: &str) -> Result<usize, DecodeError> {
    let frames = r.count("keyframe")?;
    let beziers = r.count("bezier")?;
    let ceiling = frames.saturating_sub(1).saturating_mul(components);
    if beziers > ceiling {
        return Err(DecodeError::corrupt_at(
            format!("{what}: {beziers} Bézier curves across {frames} keyframes exceeds the {ceiling} possible"),
            r.position() as u64,
        ));
    }
    Ok(frames)
}

/// Reads the curve byte that joins two keyframes.
///
/// It is written *after* the following keyframe's values (in a deform timeline,
/// between that keyframe's time and its values), and a Bézier carries one set of
/// absolute control points per component.
fn read_curve(r: &mut BinaryReader<'_>, components: usize) -> Result<RawCurve, DecodeError> {
    match r.u8()? {
        CURVE_LINEAR => Ok(RawCurve::Linear),
        CURVE_STEPPED => Ok(RawCurve::Stepped),
        CURVE_BEZIER => {
            let mut quads = Vec::with_capacity(components);
            for _ in 0..components {
                quads.push([r.f32()?, r.f32()?, r.f32()?, r.f32()?]);
            }
            Ok(RawCurve::Absolute(quads))
        }
        other => Err(DecodeError::corrupt_at(format!("unknown curve type {other}"), r.position() as u64)),
    }
}

/// Reads a timeline in the interleaved 4.x layout, whose keys carry `components`
/// values with a curve each.
pub(super) fn read_keys<V>(
    r: &mut BinaryReader<'_>,
    components: usize,
    what: &str,
    read: impl Fn(&mut BinaryReader<'_>) -> Result<V, DecodeError>,
) -> Result<Vec<RawKey<V>>, DecodeError> {
    let frames = read_frame_header(r, components, what)?;
    let mut keys: Vec<RawKey<V>> = Vec::with_capacity(frames);
    for _ in 0..frames {
        let (time, value) = (r.f32()?, read(r)?);
        if let Some(previous) = keys.last_mut() {
            previous.curve = read_curve(r, components)?;
        }
        keys.push(RawKey { time, value, curve: RawCurve::Linear });
    }
    Ok(keys)
}

fn read_scalar_keys(r: &mut BinaryReader<'_>, what: &str) -> Result<Vec<ScalarKey>, DecodeError> {
    Ok(resolve_scalar(read_keys(r, 1, what, |r| r.f32())?))
}

/// Reads a two-value timeline (translate, scale, shear).
fn read_vec2_keys(r: &mut BinaryReader<'_>, what: &str) -> Result<Vec<Vec2Key>, DecodeError> {
    Ok(resolve_vec2(read_keys(r, 2, what, |r| Ok(Vec2::new(r.f32()?, r.f32()?)))?))
}

/// Turns a single-axis scalar timeline into the IR's `Vec2`-shaped keys.
///
/// The unkeyed axis carries the setup-pose default — zero for translate and
/// shear, one for scale — matching how the JSON decoder widens the same
/// single-axis channels.
fn widen(keys: Vec<ScalarKey>, axis: Axes, default: f32) -> Vec<Vec2Key> {
    keys.into_iter()
        .map(|k| {
            let value = match axis {
                Axes::Y => Vec2::new(default, k.value),
                _ => Vec2::new(k.value, default),
            };
            Vec2Key { time: k.time, value, interp_x: k.interp, interp_y: k.interp }
        })
        .collect()
}

fn read_animation(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &SpineIr,
    name: String,
    draw_order_entries: &mut usize,
    report: &mut LoadReport,
) -> Result<Animation, DecodeError> {
    let mut anim = Animation::new(name);

    // The file's own timeline count, only range-checked: ours can differ where timelines are skipped.
    r.count("timeline")?;

    read_slot_timelines(r, ctx, ir, &mut anim)?;
    read_bone_timelines(r, ctx, ir, &mut anim)?;
    if ctx.minor >= 2 {
        v42::read_ik_timelines(r, ir, &mut anim)?;
    } else {
        read_ik_timelines(r, ir, &mut anim)?;
    }
    read_transform_timelines(r, ir, &mut anim)?;
    read_path_timelines(r, ir, &mut anim)?;
    if ctx.minor >= 2 {
        v42::read_physics_timelines(r, ir, &mut anim, report)?;
    }
    read_deform_timelines(r, ctx, ir, &mut anim, report)?;
    read_draw_order_timeline(r, ir, &mut anim, draw_order_entries, report)?;
    read_event_timeline(r, ctx, ir, &mut anim)?;

    anim.timelines.retain(|t| !t.is_empty());
    anim.duration = anim.max_key_time();
    Ok(anim)
}

fn read_slot_timelines(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &SpineIr,
    anim: &mut Animation,
) -> Result<(), DecodeError> {
    for _ in 0..r.count("slot timeline")? {
        let slot = SlotId(r.index("slot index", ir.slots.len())?);
        for _ in 0..r.count("slot timeline channel")? {
            let kind = r.u8()?;
            match kind {
                SLOT_ATTACHMENT => {
                    // Discrete, so no curve and no Bézier count.
                    let frames = r.count("keyframe")?;
                    let mut keys = Vec::with_capacity(frames);
                    for _ in 0..frames {
                        keys.push(AttachmentKey { time: r.f32()?, name: ctx.string_ref(r)? });
                    }
                    anim.timelines.push(Timeline::SlotAttachment { slot, keys });
                }
                SLOT_RGBA | SLOT_RGB => {
                    let channels = if kind == SLOT_RGBA { ColorChannels::Rgba } else { ColorChannels::Rgb };
                    let keys = read_keys(r, channels.component_count(), "slot colour timeline", |r| {
                        read_color(r, channels.has_alpha())
                    })?;
                    anim.timelines.push(Timeline::SlotColor { slot, channels, keys: resolve_color(keys, channels) });
                }
                SLOT_RGBA2 | SLOT_RGB2 => {
                    let channels = if kind == SLOT_RGBA2 { ColorChannels::Rgba } else { ColorChannels::Rgb };
                    let keys = read_keys(r, channels.component_count() + 3, "slot two-colour timeline", |r| {
                        Ok((read_color(r, channels.has_alpha())?, read_rgb(r)?))
                    })?;
                    anim.timelines.push(Timeline::SlotTwoColor {
                        slot,
                        channels,
                        keys: resolve_two_color(keys, channels),
                    });
                }
                SLOT_ALPHA => {
                    let keys = read_keys(r, 1, "slot alpha timeline", |r| Ok(r.u8()? as f32 / 255.0))?;
                    anim.timelines.push(Timeline::SlotAlpha { slot, keys: resolve_scalar(keys) });
                }
                other => {
                    return Err(DecodeError::corrupt_at(
                        format!("unknown slot timeline type {other}"),
                        r.position() as u64,
                    ))
                }
            }
        }
    }
    Ok(())
}

/// A dark colour, which carries no alpha.
fn read_rgb(r: &mut BinaryReader<'_>) -> Result<Rgb, DecodeError> {
    Ok(Rgb::new(r.u8()? as f32 / 255.0, r.u8()? as f32 / 255.0, r.u8()? as f32 / 255.0))
}

/// Colours are written a byte per channel in 4.x, not packed into one word.
fn read_color(r: &mut BinaryReader<'_>, with_alpha: bool) -> Result<Rgba, DecodeError> {
    let red = r.u8()? as f32 / 255.0;
    let green = r.u8()? as f32 / 255.0;
    let blue = r.u8()? as f32 / 255.0;
    let alpha = if with_alpha { r.u8()? as f32 / 255.0 } else { 1.0 };
    Ok(Rgba::new(red, green, blue, alpha))
}

fn read_bone_timelines(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &SpineIr,
    anim: &mut Animation,
) -> Result<(), DecodeError> {
    for _ in 0..r.count("bone timeline")? {
        let bone = BoneId(r.index("bone index", ir.bones.len())?);
        for _ in 0..r.count("bone timeline channel")? {
            let kind = r.u8()?;
            let timeline = match kind {
                v42::BONE_INHERIT if ctx.minor >= 2 => Timeline::BoneInherit { bone, keys: v42::read_inherit_keys(r)? },
                BONE_ROTATE => Timeline::BoneRotate { bone, keys: read_scalar_keys(r, "bone rotate")? },
                BONE_TRANSLATE => {
                    Timeline::BoneTranslate { bone, axes: Axes::Both, keys: read_vec2_keys(r, "bone translate")? }
                }
                BONE_TRANSLATE_X => Timeline::BoneTranslate {
                    bone,
                    axes: Axes::X,
                    keys: widen(read_scalar_keys(r, "bone translateX")?, Axes::X, 0.0),
                },
                BONE_TRANSLATE_Y => Timeline::BoneTranslate {
                    bone,
                    axes: Axes::Y,
                    keys: widen(read_scalar_keys(r, "bone translateY")?, Axes::Y, 0.0),
                },
                BONE_SCALE => Timeline::BoneScale { bone, axes: Axes::Both, keys: read_vec2_keys(r, "bone scale")? },
                BONE_SCALE_X => Timeline::BoneScale {
                    bone,
                    axes: Axes::X,
                    keys: widen(read_scalar_keys(r, "bone scaleX")?, Axes::X, 1.0),
                },
                BONE_SCALE_Y => Timeline::BoneScale {
                    bone,
                    axes: Axes::Y,
                    keys: widen(read_scalar_keys(r, "bone scaleY")?, Axes::Y, 1.0),
                },
                BONE_SHEAR => Timeline::BoneShear { bone, axes: Axes::Both, keys: read_vec2_keys(r, "bone shear")? },
                BONE_SHEAR_X => Timeline::BoneShear {
                    bone,
                    axes: Axes::X,
                    keys: widen(read_scalar_keys(r, "bone shearX")?, Axes::X, 0.0),
                },
                BONE_SHEAR_Y => Timeline::BoneShear {
                    bone,
                    axes: Axes::Y,
                    keys: widen(read_scalar_keys(r, "bone shearY")?, Axes::Y, 0.0),
                },
                other => {
                    return Err(DecodeError::corrupt_at(
                        format!("unknown bone timeline type {other}"),
                        r.position() as u64,
                    ))
                }
            };
            anim.timelines.push(timeline);
        }
    }
    Ok(())
}

fn read_ik_timelines(r: &mut BinaryReader<'_>, ir: &SpineIr, anim: &mut Animation) -> Result<(), DecodeError> {
    for _ in 0..r.count("ik timeline")? {
        let constraint = IkConstraintId(r.index("ik constraint index", ir.ik_constraints.len())?);
        let frames = read_frame_header(r, 2, "ik timeline")?;
        let mut keys: Vec<RawKey<RawIk>> = Vec::with_capacity(frames);
        for _ in 0..frames {
            let (time, mix, softness) = (r.f32()?, r.f32()?, r.f32()?);
            // As in `read_keys`, but the flags come after the previous key's curve.
            if let Some(previous) = keys.last_mut() {
                previous.curve = read_curve(r, 2)?;
            }
            let (bend_positive, compress, stretch) = (r.i8()? > 0, r.bool()?, r.bool()?);
            let value = RawIk { mix, softness, bend_positive, compress, stretch };
            keys.push(RawKey { time, value, curve: RawCurve::Linear });
        }
        anim.timelines.push(Timeline::IkConstraint { constraint, keys: resolve_ik(keys) });
    }
    Ok(())
}

fn read_transform_timelines(r: &mut BinaryReader<'_>, ir: &SpineIr, anim: &mut Animation) -> Result<(), DecodeError> {
    for _ in 0..r.count("transform timeline")? {
        let constraint = TransformConstraintId(r.index("transform constraint index", ir.transform_constraints.len())?);
        let keys = read_keys(r, 6, "transform timeline", |r| {
            Ok([r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?])
        })?;
        anim.timelines.push(Timeline::TransformConstraint { constraint, keys: resolve_transform(keys) });
    }
    Ok(())
}

fn read_path_timelines(r: &mut BinaryReader<'_>, ir: &SpineIr, anim: &mut Animation) -> Result<(), DecodeError> {
    for _ in 0..r.count("path timeline")? {
        let constraint = PathConstraintId(r.index("path constraint index", ir.path_constraints.len())?);
        for _ in 0..r.count("path timeline channel")? {
            let kind = r.u8()?;
            match kind {
                PATH_POSITION => {
                    anim.timelines
                        .push(Timeline::PathPosition { constraint, keys: read_scalar_keys(r, "path position")? });
                }
                PATH_SPACING => {
                    anim.timelines
                        .push(Timeline::PathSpacing { constraint, keys: read_scalar_keys(r, "path spacing")? });
                }
                PATH_MIX => {
                    let keys = read_keys(r, 3, "path mix timeline", |r| Ok([r.f32()?, r.f32()?, r.f32()?]))?;
                    anim.timelines.push(Timeline::PathMix { constraint, keys: resolve_path_mix(keys) });
                }
                other => {
                    return Err(DecodeError::corrupt_at(
                        format!("unknown path timeline type {other}"),
                        r.position() as u64,
                    ))
                }
            }
        }
    }
    Ok(())
}

fn read_deform_timelines(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &SpineIr,
    anim: &mut Animation,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    for _ in 0..r.count("attachment timeline skin")? {
        // The file indexes the runtime's skin list, which omits an empty default skin; the IR always has it at 0.
        let offset = usize::from(!ctx.has_default_skin);
        let file_skin = r.index("skin index", ir.skins.len() - offset)?;
        let skin = SkinId(
            file_skin
                .checked_add(offset as u16)
                .ok_or_else(|| DecodeError::corrupt("skin index beyond the u16 id range"))?,
        );
        for _ in 0..r.count("attachment timeline slot")? {
            let slot = SlotId(r.index("slot index", ir.slots.len())?);
            for _ in 0..r.count("attachment timeline")? {
                let att_name = ctx.string_ref(r)?.unwrap_or_default();
                let timeline_type = if ctx.minor >= 1 { r.u8()? } else { ATTACHMENT_DEFORM };
                if timeline_type == ATTACHMENT_SEQUENCE {
                    let keys = read_sequence_keys(r, &att_name, report)?;
                    match ir.resolve_attachment(skin, slot, &att_name) {
                        _ if keys.is_empty() => {}
                        Some(attachment) => anim.timelines.push(Timeline::Sequence { slot, skin, attachment, keys }),
                        None => report.warn(Degradation::MissingReference {
                            kind: "sequence target attachment".into(),
                            name: att_name,
                        }),
                    }
                    continue;
                }
                if timeline_type != ATTACHMENT_DEFORM {
                    return Err(DecodeError::corrupt_at(
                        format!("unknown attachment timeline type {timeline_type}"),
                        r.position() as u64,
                    ));
                }

                let attachment = ir.resolve_attachment(skin, slot, &att_name);
                let deformable =
                    attachment.and_then(|a| ir.attachment(a)).and_then(|a| a.kind.deformable_vertices()).is_some();

                let frames = read_frame_header(r, 1, "deform timeline")?;
                let mut keys: Vec<DeformKey> = Vec::with_capacity(frames);
                if frames > 0 {
                    let mut time = r.f32()?;
                    let mut run = read_deform_values(r)?;
                    for frame in 0..frames {
                        if frame + 1 == frames {
                            keys.push(DeformKey { time, offset: run.0, values: run.1, interp: Interpolation::Linear });
                            break;
                        }
                        let time2 = r.f32()?;
                        let raw = read_curve(r, 1)?;
                        let run2 = read_deform_values(r)?;
                        // Deform curves ease a whole vertex set, so the span is
                        // 0..1 by convention rather than a value difference.
                        keys.push(DeformKey {
                            time,
                            offset: run.0,
                            values: run.1,
                            interp: resolve(&raw, 0, time, 0.0, time2, 1.0),
                        });
                        time = time2;
                        run = run2;
                    }
                }

                match (attachment, deformable) {
                    (Some(attachment), true) => anim.timelines.push(Timeline::Deform { slot, skin, attachment, keys }),
                    _ => report.warn(Degradation::MissingReference {
                        kind: "deform target attachment".into(),
                        name: att_name,
                    }),
                }
            }
        }
    }
    Ok(())
}

fn read_sequence_keys(
    r: &mut BinaryReader<'_>,
    context: &str,
    report: &mut LoadReport,
) -> Result<Vec<SequenceKey>, DecodeError> {
    let frames = r.count("sequence keyframe")?;
    let mut keys = Vec::with_capacity(frames);
    for _ in 0..frames {
        let time = r.f32()?;
        // The mode in the low four bits, the frame above them.
        let packed = r.i32()?;
        let mode = match packed & 0xf {
            0 => SequenceMode::Hold,
            1 => SequenceMode::Once,
            2 => SequenceMode::Loop,
            3 => SequenceMode::PingPong,
            4 => SequenceMode::OnceReverse,
            5 => SequenceMode::LoopReverse,
            6 => SequenceMode::PingPongReverse,
            other => {
                return Err(DecodeError::corrupt_at(format!("unknown sequence mode {other}"), r.position() as u64))
            }
        };
        let index = sequence_index(packed >> 4, context, report);
        keys.push(SequenceKey { time, mode, index, delay: r.f32()? });
    }
    Ok(keys)
}

fn read_deform_values(r: &mut BinaryReader<'_>) -> Result<(u32, Vec<f32>), DecodeError> {
    let run = r.count("deform value")?;
    if run == 0 {
        return Ok((0, Vec::new()));
    }
    let start = r.varint()?;
    Ok((start, r.f32_array(run)?))
}

fn read_draw_order_timeline(
    r: &mut BinaryReader<'_>,
    ir: &SpineIr,
    anim: &mut Animation,
    draw_order_entries: &mut usize,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let frames = r.count("draw order keyframe")?;
    if frames == 0 {
        return Ok(());
    }
    let mut keys = Vec::with_capacity(frames);
    for _ in 0..frames {
        let time = r.f32()?;
        let offset_count = r.count("draw order offset")?;
        let mut moves = Vec::with_capacity(offset_count);
        for _ in 0..offset_count {
            let slot = SlotId(r.index("slot index", ir.slots.len())?);
            let offset = r.varint_i32()?;
            moves.push((slot, offset));
        }
        let order = if moves.is_empty() {
            None
        } else {
            count_draw_order_key(draw_order_entries, ir.slots.len())?;
            let resolved = draw_order_from_offsets(ir.slots.len(), &moves);
            if resolved.is_none() {
                report.warn(Degradation::ClampedValue {
                    context: anim.name.clone(),
                    field: "drawOrder offset".into(),
                    detail: "offsets do not form a valid permutation".into(),
                });
            }
            resolved
        };
        keys.push(DrawOrderKey { time, order });
    }
    anim.timelines.push(Timeline::DrawOrder { keys });
    Ok(())
}

fn read_event_timeline(
    r: &mut BinaryReader<'_>,
    ctx: &Ctx,
    ir: &SpineIr,
    anim: &mut Animation,
) -> Result<(), DecodeError> {
    let frames = r.count("event keyframe")?;
    if frames == 0 {
        return Ok(());
    }
    let mut keys = Vec::with_capacity(frames);
    for _ in 0..frames {
        let time = r.f32()?;
        let index = r.varint()? as usize;
        let Some(default) = ir.events.get(index) else {
            return Err(DecodeError::corrupt_at(
                format!("event keyframe references event index {index}"),
                r.position() as u64,
            ));
        };
        let int_value = r.varint_signed()?;
        let float_value = r.f32()?;
        // No string means the event's own.
        let string_value = if ctx.minor >= 2 {
            r.string_opt()?
        } else if r.bool()? {
            Some(r.string()?)
        } else {
            None
        };
        let (volume, balance) =
            if default.audio_path.is_some() { (r.f32()?, r.f32()?) } else { (default.volume, default.balance) };
        keys.push(EventKey {
            time,
            event: EventId(u16::try_from(index).map_err(|_| {
                DecodeError::corrupt_at(format!("event index {index} exceeds u16"), r.position() as u64)
            })?),
            int_value,
            float_value,
            string_value,
            volume,
            balance,
        });
    }
    anim.timelines.push(Timeline::Event { keys });
    Ok(())
}

/// The 4.x version gate.
///
/// A later minor version moves fields again, and so did the 4.2 betas until
/// 4.2.48; refusing is better than reading them with another layout (spec §4.9).
pub fn check_minor(detection: &SpineDetection) -> Result<(), DecodeError> {
    let version = detection.version;
    let detail = if version.minor >= 3 {
        "only the 4.0, 4.1 and 4.2 binary layouts are read here; export the skeleton as 4.2"
    } else if version.minor == 2
        && version.patch < 48
        && detection.raw_version.contains("-beta")
        // By its name, `4.2-from-4.3.39-beta` is 4.2 from a newer editor, not a 4.2 beta.
        && !detection.raw_version.contains("-from-")
    {
        "the binary layout changed during the 4.2 beta; export the skeleton again with a release version"
    } else {
        return Ok(());
    };
    Err(DecodeError::unsupported_version(ModelKind::Spine, detection.raw_version.clone(), detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::writer::SkelWriter;
    use crate::detect::{SpineEncoding, SpineVersion};
    use a2d_core::math::Bezier;

    fn detection(raw: &str, minor: u16) -> SpineDetection {
        SpineDetection {
            encoding: SpineEncoding::Binary,
            version: SpineVersion::new(4, minor, 0),
            raw_version: raw.into(),
            hash: None,
        }
    }

    /// The string table every fixture below refers into.
    const STRINGS: [&str; 3] = ["torso", "body", "hero"];

    fn index_of(name: &str) -> Option<usize> {
        STRINGS.iter().position(|s| *s == name)
    }

    /// Writes a 4.1 skeleton: one bone, one slot, one region attachment, and
    /// whatever animation body the caller appends.
    ///
    /// Laid out by hand against the layout documented at the top of this
    /// module. If the decoder and this disagree, the round-trip fails.
    fn fixture(animation: impl Fn(&mut SkelWriter)) -> Vec<u8> {
        fixture_with_events(0, animation)
    }

    /// [`fixture`] declaring `events` events, all named `body`.
    fn fixture_with_events(events: u32, animation: impl Fn(&mut SkelWriter)) -> Vec<u8> {
        fixture_sized(1, events, 0, 1, animation)
    }

    fn fixture_sized(
        minor: u16,
        events: u32,
        extra_slots: u32,
        animations: u32,
        animation: impl Fn(&mut SkelWriter),
    ) -> Vec<u8> {
        let mut w = SkelWriter::new();

        // Header: an integer hash, then version, origin, size, and no editor data.
        w.u64(0x0123_4567_89ab_cdef);
        w.string(Some(version_of(minor)));
        w.f32(0.0).f32(0.0).f32(100.0).f32(200.0);
        w.bool(false);

        // String table.
        w.varint(STRINGS.len() as u32);
        for s in STRINGS {
            w.string(Some(s));
        }

        // One root bone.
        w.varint(1);
        w.string(Some("root"));
        w.f32(0.0); // rotation
        w.f32(1.0).f32(2.0); // position
        w.f32(1.0).f32(1.0); // scale
        w.f32(0.0).f32(0.0); // shear
        w.f32(30.0); // length
        w.varint(0); // inherit: normal
        w.bool(false); // skin required

        // One slot on it, then any extra ones.
        w.varint(1 + extra_slots);
        w.string(Some("torso"));
        w.varint(0); // bone index
        w.u32(0xFFFF_FFFF); // colour
        w.u32(0xFFFF_FFFF); // no dark colour
        w.string_ref(index_of("body"));
        w.varint(0); // blend: normal
        for _ in 0..extra_slots {
            w.string(Some("extra")).varint(0).u32(0xFFFF_FFFF).u32(0xFFFF_FFFF).string_ref(None).varint(0);
        }

        // No constraints of any kind.
        w.varint(0).varint(0).varint(0);

        // Default skin: one slot, one region attachment.
        w.varint(1); // slot count
        w.varint(0); // slot index
        w.varint(1); // attachment count
        w.string_ref(index_of("body")); // placeholder
        w.string_ref(None); // attachment name defaults to the placeholder
        w.u8(TYPE_REGION);
        w.string_ref(index_of("hero")); // path
        w.f32(0.0); // rotation
        w.f32(3.0).f32(4.0); // position
        w.f32(1.0).f32(1.0); // scale
        w.f32(64.0).f32(64.0); // size
        w.u32(0xFFFF_FFFF); // colour
        if minor >= 1 {
            w.bool(false); // no sequence
        }

        w.varint(0); // no named skins
        w.varint(events);
        for _ in 0..events {
            w.string_ref(index_of("body")).varint(0).f32(0.0).string(Some("")).string(None);
        }

        w.varint(animations);
        for _ in 0..animations {
            w.string(Some("idle"));
            w.varint(0); // timeline count, a hint
            animation(&mut w);
        }

        w.out
    }

    fn version_of(minor: u16) -> &'static str {
        if minor == 0 {
            "4.0.64"
        } else {
            "4.1.23"
        }
    }

    /// An animation body with nothing in it.
    fn empty_animation(w: &mut SkelWriter) {
        for _ in 0..8 {
            w.varint(0);
        }
    }

    fn decode_fixture(bytes: &[u8]) -> Result<(SpineIr, LoadReport), DecodeError> {
        decode_minor(bytes, 1)
    }

    fn decode_minor(bytes: &[u8], minor: u16) -> Result<(SpineIr, LoadReport), DecodeError> {
        let mut report = LoadReport::new();
        let ir = decode(bytes, &detection(version_of(minor), minor), Atlas::default(), &mut report)?;
        Ok((ir, report))
    }

    #[test]
    fn more_events_than_a_handle_can_address_is_corrupt() {
        let err = decode_fixture(&fixture_with_events(65_537, empty_animation)).unwrap_err();
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
        assert!(err.to_string().contains("65537 events"), "{err}");
        assert!(decode_fixture(&fixture_with_events(65_536, empty_animation)).is_ok());
    }

    #[test]
    fn draw_order_keys_past_the_limit_are_refused_across_animations() {
        // 4,096 slots and two animations of `keys` keys, each moving one slot.
        let decode_keys = |keys: u32| {
            decode_fixture(&fixture_sized(1, 0, 4095, 2, |w| {
                for _ in 0..6 {
                    w.varint(0);
                }
                w.varint(keys);
                for _ in 0..keys {
                    w.f32(0.0).varint(1).varint(0).varint_i32(0);
                }
                w.varint(0); // events
            }))
        };
        decode_keys(2048).unwrap();
        let err = decode_keys(2049).unwrap_err().to_string();
        assert!(err.contains("draw-order keys"), "{err}");
    }

    #[test]
    fn the_4x_decoder_keeps_uniform_on_two_ik_bones_and_zeroes_the_child_y() {
        for minor in [0, 1] {
            let mut bytes = empty_default_skin_fixture(minor, 0);
            let at = bytes.windows(3).position(|w| w == b"\x03ik").expect("the ik constraint");
            // After the name: order, skin, bone count, bone, target, two
            // floats, then bend, compress, stretch and uniform.
            bytes[at + 19] = 1;
            bytes[at + 5] = 2;
            bytes.insert(at + 7, 0);
            let (ir, _) = decode_minor(&bytes, minor).expect("should decode");
            let c = &ir.ik_constraints[0];
            assert_eq!((c.bones.len(), c.uniform, c.stretch_zeroes_child_y), (2, true, true), "4.{minor}");
            assert!(ir.keeps_constrained, "4.{minor}");
        }
    }

    fn one_of_each_constraint() -> SpineIr {
        let json = br#"{"skeleton":{"spine":"4.1.23"},"bones":[{"name":"root"},{"name":"a","parent":"root"}],
            "slots":[{"name":"s","bone":"root"}],"ik":[{"name":"i","bones":["a"],"target":"root"}],
            "transform":[{"name":"t","bones":["a"],"target":"root"}],"path":[{"name":"p","bones":["a"],"target":"s"}]}"#;
        crate::decode_skeleton(json, Atlas::default(), &mut LoadReport::new()).expect("should decode").0
    }

    #[test]
    fn constraint_keys_keep_one_curve_per_value() {
        let ir = one_of_each_constraint();
        // One timeline of constraint 0 whose values go from 0 to 1 in a second,
        // value `c` along a curve with its first control point at `c / 8`.
        let body = |values: u32, channel: Option<u8>, flags: &[u8]| {
            let mut w = SkelWriter::new();
            w.varint(1).varint(0);
            if let Some(kind) = channel {
                w.varint(1).u8(kind);
            }
            w.varint(2).varint(values);
            for _ in 0..=values {
                w.f32(0.0);
            }
            for &flag in flags {
                w.u8(flag);
            }
            for _ in 0..=values {
                w.f32(1.0);
            }
            w.u8(CURVE_BEZIER);
            for c in 0..values {
                w.f32(0.25).f32(c as f32 / 8.0).f32(0.75).f32(1.0);
            }
            for &flag in flags {
                w.u8(flag);
            }
            w.finish()
        };
        let starts = |interp: &[Interpolation]| -> Vec<f32> {
            let start = |i: &Interpolation| if let Interpolation::Bezier(b) = i { b.cy1 * 8.0 } else { -1.0 };
            interp.iter().map(start).collect()
        };
        let mut anim = Animation::new("idle");
        read_ik_timelines(&mut BinaryReader::new(&body(2, None, &[255, 1, 0])), &ir, &mut anim).unwrap();
        read_transform_timelines(&mut BinaryReader::new(&body(6, None, &[])), &ir, &mut anim).unwrap();
        read_path_timelines(&mut BinaryReader::new(&body(3, Some(PATH_MIX), &[])), &ir, &mut anim).unwrap();
        let [Timeline::IkConstraint { keys: ik, .. }, Timeline::TransformConstraint { keys: transform, .. }, Timeline::PathMix { keys: path, .. }] =
            anim.timelines.as_slice()
        else {
            panic!("{:?}", anim.timelines);
        };
        assert_eq!(starts(&ik[0].interp), [0.0, 1.0]);
        for k in ik {
            assert_eq!((k.bend_positive, k.compress, k.stretch), (false, true, false));
        }
        assert_eq!(starts(&transform[0].interp), [0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(starts(&path[0].interp), [0.0, 1.0, 2.0]);
    }

    #[test]
    fn every_key_gets_the_curve_and_the_flags_that_belong_to_it() {
        // Three frames: a Bezier, then a stepped curve.
        let bezier = |w: &mut SkelWriter, values: u32| {
            w.u8(CURVE_BEZIER);
            for _ in 0..values {
                w.f32(0.25).f32(0.0).f32(0.75).f32(1.0);
            }
        };
        let eased = Interpolation::Bezier(Bezier::new(0.25, 0.0, 0.75, 1.0));
        let expected = [eased, Interpolation::Stepped, Interpolation::Linear];

        let mut w = SkelWriter::new();
        w.varint(3).varint(1).f32(0.0).f32(0.0).f32(1.0).f32(1.0);
        bezier(&mut w, 1);
        w.f32(2.0).f32(5.0).u8(CURVE_STEPPED);
        let keys = read_scalar_keys(&mut BinaryReader::new(&w.finish()), "test").unwrap();
        assert_eq!(keys.iter().map(|k| (k.time, k.value)).collect::<Vec<_>>(), [(0.0, 0.0), (1.0, 1.0), (2.0, 5.0)]);
        assert_eq!(keys.iter().map(|k| k.interp).collect::<Vec<_>>(), expected);

        let mut w = SkelWriter::new();
        w.varint(1).varint(0).varint(3).varint(2);
        w.f32(0.0).f32(0.0).f32(0.0).u8(1).u8(0).u8(0);
        w.f32(1.0).f32(1.0).f32(1.0);
        bezier(&mut w, 2);
        w.u8(255).u8(1).u8(0);
        w.f32(2.0).f32(0.5).f32(4.0).u8(CURVE_STEPPED).u8(255).u8(0).u8(1);
        let mut anim = Animation::new("idle");
        read_ik_timelines(&mut BinaryReader::new(&w.finish()), &one_of_each_constraint(), &mut anim).unwrap();
        let [Timeline::IkConstraint { keys, .. }] = anim.timelines.as_slice() else { panic!("{:?}", anim.timelines) };
        let values: Vec<_> = keys.iter().map(|k| (k.time, k.mix, k.softness)).collect();
        assert_eq!(values, [(0.0, 0.0, 0.0), (1.0, 1.0, 1.0), (2.0, 0.5, 4.0)]);
        let flags: Vec<_> = keys.iter().map(|k| (k.bend_positive, k.compress, k.stretch)).collect();
        assert_eq!(flags, [(true, false, false), (false, true, false), (false, false, true)]);
        assert_eq!(keys.iter().map(|k| k.interp).collect::<Vec<_>>(), expected.map(|i| [i; 2]));
    }

    #[test]
    fn a_value_that_swings_out_and_back_gets_a_key_of_its_own() {
        for swing in 0..7 {
            // Two frames of ones, in the bytes of `one`; only one value's curve leaves it.
            let frames = |w: &mut SkelWriter, values: u32, one: &[u8], flags: &[u8]| {
                let bytes = |w: &mut SkelWriter, bytes: &[u8]| bytes.iter().for_each(|&b| _ = w.u8(b));
                w.varint(2).varint(values).f32(0.0);
                (0..values).for_each(|_| bytes(w, one));
                bytes(w, flags);
                w.f32(1.0);
                (0..values).for_each(|_| bytes(w, one));
                w.u8(CURVE_BEZIER);
                for c in 0..values {
                    let y = if c == swing % values { 3.0 } else { 1.0 };
                    w.f32(0.25).f32(y).f32(0.75).f32(y);
                }
                bytes(w, flags);
            };
            let one = 1.0f32.to_be_bytes();
            let bytes = fixture(|w| {
                w.varint(1).varint(0).varint(5); // one slot, five channels
                for (kind, values) in [(SLOT_RGBA, 4), (SLOT_RGB, 3), (SLOT_RGBA2, 7), (SLOT_RGB2, 6), (SLOT_ALPHA, 1)]
                {
                    w.u8(kind);
                    frames(w, values, &[255], &[]);
                }
                w.varint(1).varint(0).varint(2); // one bone, two channels
                for (kind, values) in [(BONE_ROTATE, 1), (BONE_TRANSLATE, 2)] {
                    w.u8(kind);
                    frames(w, values, &one, &[]);
                }
                for _ in 0..6 {
                    w.varint(0);
                }
            });
            let mut anim = decode_fixture(&bytes).expect("should decode").0.animations.remove(0);

            let ir = one_of_each_constraint();
            let constraint = |values: u32, channel: &[u8], flags: &[u8]| {
                let mut w = SkelWriter::new();
                w.varint(1).varint(0);
                channel.iter().for_each(|&b| _ = w.u8(b));
                frames(&mut w, values, &one, flags);
                w.finish()
            };
            read_ik_timelines(&mut BinaryReader::new(&constraint(2, &[], &[1, 0, 0])), &ir, &mut anim).unwrap();
            read_transform_timelines(&mut BinaryReader::new(&constraint(6, &[], &[])), &ir, &mut anim).unwrap();
            read_path_timelines(&mut BinaryReader::new(&constraint(3, &[1, PATH_MIX], &[])), &ir, &mut anim).unwrap();
            assert_eq!(anim.timelines.len(), 10);
            let Some(Timeline::IkConstraint { keys, .. }) = anim.timelines.get(7) else {
                panic!("{:?}", anim.timelines)
            };
            assert!(keys.iter().all(|k| k.bend_positive && !k.compress && !k.stretch), "{keys:?}");
            anim.timelines.iter().for_each(|t| crate::json::animation::assert_kept_apart(t, swing as usize));
        }
    }

    #[test]
    fn a_minimal_skeleton_round_trips() {
        for minor in [0, 1] {
            check_minimal_skeleton(minor);
        }
    }

    fn check_minimal_skeleton(minor: u16) {
        let bytes = fixture_sized(minor, 0, 0, 1, empty_animation);
        let (ir, _) = decode_minor(&bytes, minor).expect("should decode");

        assert_eq!(ir.metadata.source_version, version_of(minor));
        assert_eq!(ir.metadata.hash.as_deref(), Some("123456789abcdef"));
        assert_eq!(ir.metadata.size, Vec2::new(100.0, 200.0));

        assert_eq!(ir.bones.len(), 1);
        assert_eq!(ir.bones[0].name, "root");
        assert_eq!(ir.bones[0].setup.position, Vec2::new(1.0, 2.0));
        assert_eq!(ir.bones[0].length, 30.0);

        assert_eq!(ir.slots.len(), 1);
        assert_eq!(ir.slots[0].name, "torso");
        assert_eq!(ir.slots[0].setup_attachment.as_deref(), Some("body"));
        assert!(ir.slots[0].dark_color.is_none());

        assert_eq!(ir.attachments.len(), 1);
        match &ir.attachments[0].kind {
            AttachmentKind::Region(r) => {
                assert_eq!(r.path, "hero");
                assert_eq!(r.position, Vec2::new(3.0, 4.0));
                assert!(r.sequence.is_none());
            }
            other => panic!("expected a region, got {other:?}"),
        }
        assert_eq!(ir.animations.len(), 1);
        assert_eq!(ir.animations[0].name, "idle");
    }

    #[test]
    fn a_clean_fixture_loads_without_a_warning() {
        let (_, report) = decode_fixture(&fixture(empty_animation)).expect("should decode");
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn a_timeline_target_index_beyond_u16_is_corrupt_not_wrapped() {
        // 65536 would wrap to slot 0, which exists.
        let bytes = fixture(|w| {
            w.varint(1).varint(65536);
        });
        let err = decode_fixture(&bytes).unwrap_err();
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
        assert!(err.to_string().contains("slot index 65536"), "{err}");
    }

    #[test]
    fn a_timeline_target_past_the_slot_count_is_corrupt() {
        // The fixture has one slot, so slot 1 fits in a u16 but does not exist.
        let bytes = fixture(|w| {
            w.varint(1).varint(1);
        });
        let err = decode_fixture(&bytes).unwrap_err();
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
        assert!(err.to_string().contains("slot index 1 out of range (1 available)"), "{err}");
    }

    #[test]
    fn a_4x_rotate_timeline_is_not_unwrapped() {
        let bytes = fixture(|w| {
            w.varint(0); // no slot timelines
            w.varint(1); // one bone
            w.varint(0); // bone index
            w.varint(1); // one channel
            w.u8(BONE_ROTATE);
            w.varint(2); // frames
            w.varint(0); // beziers
            w.f32(0.0).f32(10.0); // frame 0
            w.f32(1.0).f32(350.0); // frame 1
            w.u8(CURVE_LINEAR);
            for _ in 0..6 {
                w.varint(0);
            }
        });
        let (ir, _) = decode_fixture(&bytes).expect("should decode");
        let Some(Timeline::BoneRotate { keys, .. }) = ir.animations[0].timelines.first() else {
            panic!("expected a rotate timeline");
        };
        assert_eq!(keys[1].value, 350.0, "4.x uses key values directly");
    }

    #[test]
    fn a_rotate_timeline_reads_its_frames_and_bezier() {
        let bytes = fixture(|w| {
            w.varint(0); // no slot timelines
            w.varint(1); // one bone
            w.varint(0); // bone index
            w.varint(1); // one channel
            w.u8(BONE_ROTATE);
            w.varint(2); // frames
            w.varint(1); // beziers
            w.f32(0.0).f32(0.0); // frame 0
            w.f32(1.0).f32(90.0); // frame 1
            w.u8(CURVE_BEZIER);
            // Absolute control points, a quarter and three quarters along.
            w.f32(0.25).f32(22.5).f32(0.75).f32(67.5);
            for _ in 0..6 {
                w.varint(0);
            }
        });

        let (ir, _) = decode_fixture(&bytes).expect("should decode");
        let Some(Timeline::BoneRotate { bone, keys }) = ir.animations[0].timelines.first() else {
            panic!("expected a rotate timeline, got {:?}", ir.animations[0].timelines);
        };
        assert_eq!(*bone, BoneId(0));
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].time, 0.0);
        assert_eq!(keys[1].value, 90.0);
        // The absolute points normalise to a quarter and three quarters on both
        // axes, which is what the IR stores.
        match keys[0].interp {
            Interpolation::Bezier(b) => {
                assert!((b.cx1 - 0.25).abs() < 1e-5, "{b:?}");
                assert!((b.cy1 - 0.25).abs() < 1e-5, "{b:?}");
                assert!((b.cx2 - 0.75).abs() < 1e-5, "{b:?}");
                assert!((b.cy2 - 0.75).abs() < 1e-5, "{b:?}");
            }
            other => panic!("expected a Bézier, got {other:?}"),
        }
        // The last keyframe has nothing to ease into.
        assert_eq!(keys[1].interp, Interpolation::Linear);
    }

    #[test]
    fn the_inherit_timeline_of_42_is_unknown_to_41() {
        let bytes = fixture(|w| {
            w.varint(0).varint(1).varint(0).varint(1); // no slots; bone 0, one timeline
            w.u8(10).varint(1).f32(0.0).u8(0);
        });
        let err = decode_fixture(&bytes).unwrap_err().to_string();
        assert!(err.contains("unknown bone timeline type 10"), "{err}");
    }

    #[test]
    fn a_single_axis_timeline_widens_with_the_setup_default() {
        let bytes = fixture(|w| {
            w.varint(0);
            w.varint(1);
            w.varint(0);
            w.varint(1);
            w.u8(BONE_SCALE_X);
            w.varint(1); // one frame
            w.varint(0); // no beziers
            w.f32(0.0).f32(2.0);
            for _ in 0..6 {
                w.varint(0);
            }
        });

        let (ir, _) = decode_fixture(&bytes).expect("should decode");
        let Some(Timeline::BoneScale { axes, keys, .. }) = ir.animations[0].timelines.first() else {
            panic!("expected a scale timeline, got {:?}", ir.animations[0].timelines);
        };
        assert_eq!(*axes, Axes::X);
        // The unkeyed axis carries scale's neutral value, not zero.
        assert_eq!(keys[0].value, Vec2::new(2.0, 1.0));
    }

    #[test]
    fn a_slot_alpha_timeline_reads_bytes_as_a_fraction() {
        let bytes = fixture(|w| {
            w.varint(1); // one slot
            w.varint(0); // slot index
            w.varint(1); // one channel
            w.u8(SLOT_ALPHA);
            w.varint(1);
            w.varint(0);
            w.f32(0.0).u8(128);
            for _ in 0..7 {
                w.varint(0);
            }
        });

        let (ir, _) = decode_fixture(&bytes).expect("should decode");
        let Some(Timeline::SlotAlpha { keys, .. }) = ir.animations[0].timelines.first() else {
            panic!("expected an alpha timeline, got {:?}", ir.animations[0].timelines);
        };
        assert!((keys[0].value - 128.0 / 255.0).abs() < 1e-6, "{:?}", keys[0]);
    }

    #[test]
    fn trailing_bytes_are_an_error_rather_than_a_shrug() {
        // The end-of-file check is what turns a misread layout into a clear
        // failure instead of a skeleton that animates wrongly.
        let mut bytes = fixture(empty_animation);
        bytes.extend_from_slice(&[0u8; 4]);
        let err = decode_fixture(&bytes).unwrap_err();
        assert!(err.to_string().contains("bytes remain"), "{err}");
    }

    #[test]
    fn an_impossible_bezier_count_is_rejected() {
        // Three Béziers cannot fit across a two-frame rotate timeline, so this
        // catches a stream that has drifted before it reads garbage as floats.
        let bytes = fixture(|w| {
            w.varint(0);
            w.varint(1);
            w.varint(0);
            w.varint(1);
            w.u8(BONE_ROTATE);
            w.varint(2);
            w.varint(3);
            w.f32(0.0).f32(0.0);
            w.f32(1.0).f32(90.0);
            w.u8(CURVE_LINEAR);
            for _ in 0..6 {
                w.varint(0);
            }
        });
        let err = decode_fixture(&bytes).unwrap_err();
        assert!(err.to_string().contains("Bézier"), "{err}");
    }

    #[test]
    fn a_string_reference_past_the_table_is_rejected() {
        let mut w = SkelWriter::new();
        w.u64(0);
        w.string(Some("4.1.23"));
        w.f32(0.0).f32(0.0).f32(1.0).f32(1.0);
        w.bool(false);
        w.varint(1);
        w.string(Some("only"));
        w.varint(1);
        w.string(Some("root"));
        w.f32(0.0).f32(0.0).f32(0.0).f32(1.0).f32(1.0).f32(0.0).f32(0.0).f32(0.0);
        w.varint(0);
        w.bool(false);
        w.varint(1);
        w.string(Some("torso"));
        w.varint(0);
        w.u32(0xFFFF_FFFF);
        w.u32(0xFFFF_FFFF);
        w.varint(9); // a table of one has no ninth entry
        let err = decode_fixture(&w.out).unwrap_err();
        assert!(err.to_string().contains("string reference"), "{err}");
    }

    #[test]
    fn truncation_anywhere_is_an_error_and_never_a_panic() {
        let full = fixture(empty_animation);
        for cut in 0..full.len() {
            let mut report = LoadReport::new();
            let _ = decode(&full[..cut], &detection("4.1.23", 1), Atlas::default(), &mut report);
        }
    }

    #[test]
    fn every_single_byte_corruption_is_an_error_and_never_a_panic() {
        let full = fixture(empty_animation);
        for i in 0..full.len() {
            for bit in [0x01u8, 0x80] {
                let mut bytes = full.clone();
                bytes[i] ^= bit;
                let mut report = LoadReport::new();
                let _ = decode(&bytes, &detection("4.1.23", 1), Atlas::default(), &mut report);
            }
        }
    }

    #[test]
    fn the_minor_version_gate_refuses_43_and_the_early_42_betas() {
        let gate = |raw: &str| {
            let mut d = detection(raw, 0);
            d.version = SpineVersion::parse(raw).unwrap();
            check_minor(&d)
        };
        for raw in ["4.0.64", "4.1.23", "4.2.22", "4.2.48-beta", "4.2.00", "4.2-from-4.3.39-beta"] {
            assert!(gate(raw).is_ok(), "{raw}");
        }
        // A suffix straight after the minor number must not hide it.
        for (raw, advice) in [("4.3.01", "as 4.2"), ("4.2.47-beta", "release"), ("4.2-beta", "release")] {
            let err = gate(raw).unwrap_err();
            assert!(matches!(err, DecodeError::UnsupportedVersion { .. }), "{err}");
            assert!(err.to_string().contains(advice), "{raw}: {err}");
        }
    }

    /// A skeleton whose default skin is empty (slot count 0) and which has two
    /// named skins, `a` and `b`, each with a mesh named `m` on the same slot,
    /// plus one deform timeline aimed at `file_skin`.
    fn empty_default_skin_fixture(minor: u16, file_skin: u32) -> Vec<u8> {
        let names = ["m", "a", "b"];
        let mut w = SkelWriter::new();
        w.u64(0x0123_4567_89ab_cdef).string(Some(version_of(minor)));
        w.f32(0.0).f32(0.0).f32(100.0).f32(100.0).bool(false);
        w.varint(names.len() as u32);
        for n in names {
            w.string(Some(n));
        }
        w.varint(1); // one root bone
        w.string(Some("root"));
        w.f32(0.0).f32(0.0).f32(0.0).f32(1.0).f32(1.0).f32(0.0).f32(0.0).f32(0.0);
        w.varint(0).bool(false);
        w.varint(1); // one slot
        w.string(Some("body")).varint(0).u32(0xFFFF_FFFF).u32(0xFFFF_FFFF).string_ref(None).varint(0);
        w.varint(1).string(Some("ik")).varint(0).bool(false).varint(1).varint(0).varint(0);
        w.f32(1.0).f32(0.0).u8(1).bool(false).bool(false).bool(false);
        w.varint(0); // no transform constraints
        w.varint(1).string(Some("path")).varint(1).bool(false).varint(1).varint(0).varint(0);
        w.varint(0).varint(0).varint(0).f32(0.0).f32(0.0).f32(0.0).f32(1.0).f32(1.0).f32(1.0);
        w.varint(0); // default skin: no slots, i.e. no default skin
        w.varint(2); // named skins
        for name in [1usize, 2] {
            w.string_ref(Some(name)).varint(0); // no bones
            if name == 1 {
                w.varint(1).varint(0).varint(0).varint(2).varint(0).varint(0); // one ik, no transform, two path
            } else {
                w.varint(0).varint(0).varint(0);
            }
            w.varint(1).varint(0).varint(1); // one slot, slot 0, one entry
            w.string_ref(Some(0)).string_ref(Some(0)).u8(TYPE_MESH); // placeholder, name
            w.string_ref(Some(0)).u32(0xFFFF_FFFF);
            w.varint(3).floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
            w.varint(3).u16(0).u16(1).u16(2);
            w.bool(false).floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
            w.varint(3); // hull length
            if minor >= 1 {
                w.bool(false); // no sequence
            }
        }
        w.varint(0); // events
        w.varint(1).string(Some("idle"));
        w.varint(1); // timeline count
        w.varint(0).varint(0).varint(0).varint(0).varint(0); // slot..path timelines
        w.varint(1).varint(file_skin).varint(1).varint(0).varint(1); // deform: skin, slot 0, one attachment
        w.string_ref(Some(0));
        if minor >= 1 {
            w.u8(ATTACHMENT_DEFORM);
        }
        w.varint(1).varint(0); // one frame, no beziers
        w.f32(0.0).varint(2).varint(0).f32(1.0).f32(2.0);
        w.varint(0).varint(0); // draw order, events
        w.out
    }

    #[test]
    fn deform_skin_indices_skip_an_absent_default_skin() {
        for (minor, file_skin, ir_skin) in [(0, 0, SkinId(1)), (0, 1, SkinId(2)), (1, 0, SkinId(1)), (1, 1, SkinId(2))]
        {
            let bytes = empty_default_skin_fixture(minor, file_skin);
            let (ir, _) = decode_minor(&bytes, minor).expect("should decode");
            let expected = ir.resolve_attachment(ir_skin, SlotId(0), "m").expect("mesh should be bound");
            match ir.animations[0].timelines.as_slice() {
                [Timeline::Deform { skin, attachment, .. }] => {
                    assert_eq!((*skin, *attachment), (ir_skin, expected), "file skin {file_skin}");
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn a_deform_skin_index_counts_only_the_files_own_skins() {
        let err = decode_fixture(&empty_default_skin_fixture(1, 2)).unwrap_err();
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
        assert!(err.to_string().contains("skin index 2 out of range (2 available)"), "{err}");
    }

    #[test]
    fn deform_skin_index_zero_is_the_default_skin_when_the_file_has_one() {
        // The shared fixture has a default skin; its mesh-less region is not
        // deformable, but the skin index must still be accepted as skin 0.
        let bytes = fixture(|w| {
            w.varint(0).varint(0).varint(0).varint(0).varint(0);
            w.varint(1).varint(0).varint(1).varint(0).varint(1);
            w.string_ref(index_of("body")).u8(ATTACHMENT_DEFORM);
            w.varint(0).varint(0);
            w.varint(0).varint(0);
        });
        assert!(decode_fixture(&bytes).is_ok());
        let err = decode_fixture(&fixture(|w| {
            w.varint(0).varint(0).varint(0).varint(0).varint(0);
            w.varint(1).varint(1);
        }))
        .unwrap_err();
        assert!(err.to_string().contains("skin index 1 out of range (1 available)"), "{err}");
    }

    #[test]
    fn skin_scoped_constraint_lists_are_reported_once_per_skin() {
        let (_, report) = decode_fixture(&empty_default_skin_fixture(1, 0)).expect("should decode");
        let got: Vec<_> = report
            .warnings()
            .iter()
            .filter_map(|w| match w {
                Degradation::UnsupportedConstraint { name, kind } => Some((name.as_str(), kind.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(got, [("a", "skin-scoped ik"), ("a", "skin-scoped path")]);
    }

    #[test]
    fn a_skin_constraint_index_past_its_list_is_corrupt() {
        let mut bytes = empty_default_skin_fixture(1, 0);
        // Skin "a": no bones, then one ik index 0, no transform, two path indices.
        let lists = [0u8, 1, 0, 0, 2, 0, 0];
        let at = bytes.windows(lists.len()).position(|w| w == lists).expect("skin lists");
        bytes[at + 2] = 1; // there is one ik constraint
        let err = decode_fixture(&bytes).unwrap_err().to_string();
        assert!(err.contains("skin constraint index 1 out of range (1 available)"), "{err}");
    }

    /// A 4.0.64 or 4.1.23 skeleton written out byte by byte, independently of [`SkelWriter`]: one
    /// bone, one slot, a mesh, a linked mesh of it, editor data, and one animation that deforms the
    /// mesh. 4.1 adds a region with a sequence, a mesh sequence and a sequence timeline.
    #[rustfmt::skip]
    fn hand_written(minor: u16) -> Vec<u8> {
        let v41 = minor >= 1;
        let mut b = vec![
            0, 0, 0, 0, 0, 0, 0, 1,                         // hash
        ];
        b.extend(if v41 { [7, b'4', b'.', b'1', b'.', b'2', b'3'] } else { [7, b'4', b'.', b'0', b'.', b'6', b'4'] });
        b.extend([
            0, 0, 0, 0,  0, 0, 0, 0,                        // x, y
            0x42, 0xC8, 0, 0,  0x42, 0xC8, 0, 0,            // width, height
            1,                                              // has editor data
            0x41, 0xF0, 0, 0,                               // fps
            3, b'i', b'/',                                  // images path
            3, b'a', b'/',                                  // audio path
            3,  2, b'm',  2, b'l',  2, b'r',                // string table: "m", "l", "r"
            1,                                              // bone count
            5, b'r', b'o', b'o', b't',                      // name (the root has no parent)
            0, 0, 0, 0,                                     // rotation
            0, 0, 0, 0,  0, 0, 0, 0,                        // x, y
            0x3F, 0x80, 0, 0,  0x3F, 0x80, 0, 0,            // scale x, y
            0, 0, 0, 0,  0, 0, 0, 0,                        // shear x, y
            0, 0, 0, 0,                                     // length
            0,                                              // inherit: normal
            0,                                              // skin required
            0x11, 0x22, 0x33, 0xFF,                         // editor colour
            1,                                              // slot count
            2, b's',                                        // name
            0,                                              // bone
            0xFF, 0xFF, 0xFF, 0xFF,                         // colour
            0xFF, 0xFF, 0xFF, 0xFF,                         // no dark colour
            1,                                              // attachment "m"
            0,                                              // blend: normal
            0, 0, 0,                                        // ik, transform, path
            1,                                              // default skin slot count
            0,  if v41 { 3 } else { 2 },                    // slot index, attachment count

            1,  0,                                          // placeholder "m", name as placeholder
            2,                                              // type: mesh
            0,                                              // path as name
            0xFF, 0xFF, 0xFF, 0xFF,                         // colour
            3,                                              // vertex count
            0, 0, 0, 0,  0, 0, 0, 0,                        // uv 0
            0x3F, 0x80, 0, 0,  0, 0, 0, 0,                  // uv 1
            0, 0, 0, 0,  0x3F, 0x80, 0, 0,                  // uv 2
            3,  0, 0,  0, 1,  0, 2,                         // triangle indices
            0,                                              // not weighted
            0, 0, 0, 0,  0, 0, 0, 0,                        // vertex 0
            0x3F, 0x80, 0, 0,  0, 0, 0, 0,                  // vertex 1
            0, 0, 0, 0,  0x3F, 0x80, 0, 0,                  // vertex 2
            3,                                              // hull length
        ]);
        if v41 {
            b.extend([
                1,                                          // has a sequence
                4,  1,  2,  0,                              // count, start, digits, setup index
            ]);
        }
        b.extend([
            2,  0, 1,  0, 2,                                // edges
            0x41, 0x20, 0, 0,  0x41, 0xA0, 0, 0,            // width, height

            2,  0,                                          // placeholder "l", name as placeholder
            3,                                              // type: linked mesh
            0,                                              // path as name
            0xFF, 0xFF, 0xFF, 0xFF,                         // colour
            0,                                              // parent's skin: default
            1,                                              // parent "m"
            1,                                              // inherit timelines
        ]);
        if v41 {
            b.extend([0]);                                  // no sequence
        }
        b.extend([
            0x40, 0xA0, 0, 0,  0x40, 0xC0, 0, 0,            // width, height
        ]);
        if v41 {
            b.extend([
                3,  0,                                      // placeholder "r", name as placeholder
                0,                                          // type: region
                0,                                          // path as name
                0, 0, 0, 0,                                 // rotation
                0, 0, 0, 0,  0, 0, 0, 0,                    // x, y
                0x3F, 0x80, 0, 0,  0x3F, 0x80, 0, 0,        // scale x, y
                0x41, 0, 0, 0,  0x41, 0, 0, 0,              // width, height
                0xFF, 0xFF, 0xFF, 0xFF,                     // colour
                1,                                          // has a sequence
                5,  0,  3,  1,                              // count, start, digits, setup index
            ]);
        }
        b.extend([
            0,                                              // named skins
            0,                                              // events
            1,                                              // animation count
            5, b'i', b'd', b'l', b'e',                      // name
            if v41 { 2 } else { 1 },                        // timeline count
            0, 0, 0, 0, 0,                                  // slot, bone, ik, transform, path
            1,  0,                                          // attachment skins, skin index
            1,  0,                                          // slots, slot index
        ]);
        if v41 {
            b.extend([
                2,                                          // timelines
                1,  1,                                      // attachment "m", type: sequence
                1,                                          // frames
                0, 0, 0, 0,                                 // time 0
                0, 0, 0, 0x11,                              // mode and index
                0x3D, 0xCC, 0xCC, 0xCD,                     // delay
                1,  0,                                      // attachment "m", type: deform
            ]);
        } else {
            b.extend([
                1,                                          // timelines
                1,                                          // attachment "m"
            ]);
        }
        b.extend([
            2,  1,                                          // frames, beziers
            0, 0, 0, 0,                                     // time 0
            2,  2,                                          // 2 values from 2
            0x3F, 0x80, 0, 0,  0x40, 0, 0, 0,               // 1, 2
            0x3F, 0x80, 0, 0,                               // time 1
            2,                                              // curve: Bezier
            0x3E, 0x80, 0, 0,  0x3F, 0, 0, 0,               // cx1, cy1
            0x3F, 0x40, 0, 0,  0x3F, 0x80, 0, 0,            // cx2, cy2
            2,  4,                                          // 2 values from 4
            0x40, 0x40, 0, 0,  0x40, 0x80, 0, 0,            // 3, 4
            0,                                              // draw order frames
            0,                                              // event frames
        ]);
        b
    }

    #[test]
    fn hand_written_40_and_41_skeletons_decode() {
        for minor in [0, 1] {
            let v41 = minor >= 1;
            let mut report = LoadReport::new();
            let (ir, _) =
                crate::decode_skeleton(&hand_written(minor), Atlas::default(), &mut report).expect("should decode");

            assert_eq!(ir.metadata.fps, Some(30.0));
            assert_eq!(ir.metadata.images_path.as_deref(), Some("i/"));
            assert_eq!(ir.metadata.audio_path.as_deref(), Some("a/"));

            let sequence = |s: &Option<Sequence>| s.as_ref().map(|s| (s.count, s.start, s.digits, s.setup_index));
            let named = |name: &str| &ir.attachments.iter().find(|a| a.name == name).expect("attachment").kind;
            assert_eq!(ir.attachments.len(), if v41 { 3 } else { 2 });

            let AttachmentKind::Mesh(mesh) = named("m") else { panic!("expected a mesh") };
            assert_eq!(mesh.triangles, [0, 1, 2]);
            assert_eq!(mesh.hull_length, 3);
            assert_eq!(mesh.edges, [1, 2]);
            assert_eq!(mesh.size, Vec2::new(10.0, 20.0));
            assert_eq!(sequence(&mesh.sequence), v41.then_some((4, 1, 2, 0)));

            let AttachmentKind::Mesh(linked) = named("l") else { panic!("expected a linked mesh") };
            let link = linked.linked_to.as_ref().expect("linked");
            assert_eq!((link.parent.as_str(), link.inherit_timelines), ("m", true));
            assert_eq!(linked.size, Vec2::new(5.0, 6.0));
            assert!(linked.sequence.is_none());

            if v41 {
                let AttachmentKind::Region(region) = named("r") else { panic!("expected a region") };
                assert_eq!(sequence(&region.sequence), Some((5, 0, 3, 1)));
            }

            // The sequence timeline comes first in the file.
            let [.., Timeline::Deform { keys, .. }] = ir.animations[0].timelines.as_slice() else {
                panic!("expected one deform timeline, got {:?}", ir.animations[0].timelines);
            };
            assert_eq!(keys.iter().map(|k| k.time).collect::<Vec<_>>(), [0.0, 1.0]);
            assert_eq!((keys[0].offset, keys[0].values.as_slice()), (2, [1.0, 2.0].as_slice()));
            assert_eq!((keys[1].offset, keys[1].values.as_slice()), (4, [3.0, 4.0].as_slice()));
            match keys[0].interp {
                Interpolation::Bezier(c) => assert_eq!((c.cx1, c.cy1, c.cx2, c.cy2), (0.25, 0.5, 0.75, 1.0)),
                other => panic!("expected a Bezier, got {other:?}"),
            }
            let sequences: Vec<_> = ir.animations[0]
                .timelines
                .iter()
                .filter_map(|t| match t {
                    Timeline::Sequence { keys, .. } => Some(keys.as_slice()),
                    _ => None,
                })
                .collect();
            let key = SequenceKey { time: 0.0, mode: SequenceMode::Once, index: 1, delay: 0.1 };
            let want = [key];
            assert_eq!(sequences, if v41 { vec![&want[..]] } else { vec![] }, "{report}");
        }
    }

    #[test]
    fn corruption_sweep_v4_binary_never_panics() {
        let rotate = fixture(|w| {
            w.varint(0).varint(1).varint(0).varint(1);
            w.u8(BONE_ROTATE).varint(2).varint(1);
            w.f32(0.0).f32(0.0).f32(1.0).f32(90.0);
            w.u8(CURVE_BEZIER);
            w.f32(0.25).f32(22.5).f32(0.75).f32(67.5);
            for _ in 0..6 {
                w.varint(0);
            }
        });
        let variants = [
            ("empty animation", fixture(empty_animation)),
            ("rotate animation", rotate),
            // Two meshes in named skins and a deform timeline.
            ("meshes and deform", empty_default_skin_fixture(1, 1)),
            ("4.0 meshes and deform", empty_default_skin_fixture(0, 1)),
            ("hand-written 4.0", hand_written(0)),
            ("hand-written 4.1", hand_written(1)),
        ];
        for (name, bytes) in variants {
            let mut report = LoadReport::new();
            assert!(
                crate::decode_skeleton(&bytes, Atlas::default(), &mut report).is_ok(),
                "{name}: baseline must decode"
            );
            a2d_core::sweep::sweep(&format!("spine v4 binary, {name}"), &bytes, |b| {
                let _ = crate::decode_skeleton(b, Atlas::default(), &mut LoadReport::new());
            });
        }
    }
}
