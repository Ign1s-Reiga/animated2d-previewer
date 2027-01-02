//! Spine JSON skeleton decoder.
//!
//! One decoder covers the 2.x/3.x and 4.x JSON dialects; every place they
//! differ is handled explicitly and commented with which version wrote what.
//! Nothing about the version escapes into the IR.

pub mod animation;
pub mod attachment;
pub mod curve;
pub mod fields;
mod keys;

use std::collections::HashMap;

use a2d_core::ir::atlas::Atlas;
use a2d_core::ir::ids::{AttachmentId, BoneId, SkinId, SlotId};
use a2d_core::ir::spine::{
    Attachment, AttachmentKind, Bone, BoneLocal, ConstraintKind, IkConstraint, PathConstraint, PathPositionMode,
    PathRotateMode, PathSpacingMode, PhysicsConstraint, SkeletonMetadata, Skin, SkinEntry, Slot, SpineIr,
    TransformConstraint, TransformInherit,
};
use a2d_core::ir::spine::{EventData, DEFAULT_REFERENCE_SCALE, DEFAULT_SKIN};
use a2d_core::{BlendMode, DecodeError, Degradation, LoadReport, Rgb, Rgba, Vec2};
use serde_json::Value;

use crate::detect::{SpineDetection, SpineFamily, SpineVersion};
use crate::json::attachment::{clipping_end_name, read_attachment, read_color};
use crate::json::fields::Fields;

/// Decodes a JSON skeleton into the Generic Spine IR.
///
/// `atlas` is consumed into the IR; pass [`Atlas::default`] when regions are
/// resolved later, which is what `inspect` does when only the skeleton is
/// available.
pub fn decode(
    bytes: &[u8],
    detection: &SpineDetection,
    atlas: Atlas,
    report: &mut LoadReport,
) -> Result<SpineIr, DecodeError> {
    let root: Value = serde_json::from_slice(bytes)
        .map_err(|e| DecodeError::corrupt_at(format!("skeleton JSON is not parseable: {e}"), e.line() as u64))?;
    let (repeated, total) = keys::repeated_keys(bytes, 5);
    if total > 0 {
        let more = if total > repeated.len() { ", ..." } else { "" };
        report.note(format!(
            "{total} repeated JSON key(s) ({}{more}); only the last value of each is read",
            repeated.join(", ")
        ));
    }
    let family = detection.family().ok_or_else(|| {
        DecodeError::unsupported_version(
            a2d_core::ModelKind::Spine,
            detection.raw_version.clone(),
            "no decoder for this Spine major version",
        )
    })?;

    // 4.3 moved every constraint into one `constraints` array, which would read here as none.
    if detection.version >= SpineVersion::new(4, 3, 0) || root.get("constraints").is_some_and(Value::is_array) {
        return Err(DecodeError::unsupported_version(
            a2d_core::ModelKind::Spine,
            detection.raw_version.clone(),
            "Spine 4.3 and later are not supported; export the skeleton as 4.2",
        ));
    }

    let mut f = Fields::new(&root, "skeleton");
    let mut ir = SpineIr { atlas, keeps_constrained: family == SpineFamily::V4, ..Default::default() };

    ir.metadata = read_metadata(&mut f, &mut ir.reference_scale, detection, report);
    read_bones(&mut f, &mut ir, report)?;
    read_slots(&mut f, &mut ir, report)?;
    read_ik(&mut f, &mut ir, family, report)?;
    read_transform(&mut f, &mut ir, detection.version, report)?;
    read_path(&mut f, &mut ir, family, report)?;
    read_physics(&mut f, &mut ir, report)?;
    read_skins(&mut f, &mut ir, report)?;
    if detection.version < SpineVersion::new(3, 7, 0) {
        // Before 3.7 a fixed position did not stretch with its path. Without a
        // length to compare it does not here either, and nothing else reads it.
        for a in &mut ir.attachments {
            if let AttachmentKind::Path(p) = &mut a.kind {
                if p.constant_speed {
                    p.lengths.clear();
                }
            }
        }
        let differs = |c: &&PathConstraint| {
            let scaled = c.rotate_mode == PathRotateMode::ChainScale;
            matches!((c.spacing_mode, scaled), (PathSpacingMode::Fixed, false) | (PathSpacingMode::Percent, true))
        };
        for c in ir.path_constraints.iter().filter(differs) {
            report.note(format!("path constraint {:?} spaces its bones as Spine 3.7 does, not as before it", c.name));
        }
    }
    read_events(&mut f, &mut ir, report);

    // Timelines narrow constraint and event positions to their u16 handles.
    ir.check_handles()?;
    // Skins must be complete before animations, because deform timelines
    // address attachments through them.
    ir.rebuild_derived();
    if let Some(animations) = f.get("animations") {
        animation::read_animations(animations, &mut ir, family, report)?;
    }
    f.finish(report);

    crate::normalize::finish(&mut ir, report)?;
    Ok(ir)
}

fn read_metadata(
    f: &mut Fields<'_>,
    reference_scale: &mut f32,
    detection: &SpineDetection,
    report: &mut LoadReport,
) -> SkeletonMetadata {
    let Some(value) = f.get("skeleton") else {
        return SkeletonMetadata { source_version: detection.raw_version.clone(), ..Default::default() };
    };
    let mut s = Fields::new(value, "skeleton.skeleton");
    let meta = SkeletonMetadata {
        name: s.string("name"),
        source_version: s.string("spine").unwrap_or_else(|| detection.raw_version.clone()),
        hash: s.string("hash"),
        origin: Vec2::new(s.f32("x", 0.0), s.f32("y", 0.0)),
        size: Vec2::new(s.f32("width", 0.0), s.f32("height", 0.0)),
        fps: s.opt_f32("fps"),
        images_path: s.string("images"),
        audio_path: s.string("audio"),
    };
    *reference_scale = read_setting(&mut s, "referenceScale", DEFAULT_REFERENCE_SCALE, ABOVE_ZERO, report);
    s.finish(report);
    meta
}

fn read_bones(f: &mut Fields<'_>, ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    let Some(bones) = f.array("bones") else { return Ok(()) };
    for (i, value) in bones.iter().enumerate() {
        let context = format!("bones[{i}]");
        let mut b = Fields::new(value, context.clone());
        let name = b.require_str("name")?.to_string();

        // Spine writes parents before children, so a forward reference means a
        // malformed file rather than an ordering the decoder should fix up.
        let parent = match b.str("parent") {
            None => None,
            Some(parent_name) => match ir.bone_by_name(parent_name) {
                Some(id) => Some(id),
                None => {
                    return Err(DecodeError::corrupt(format!(
                        "{context}: bone {name:?} names parent {parent_name:?}, which is not defined before it"
                    )))
                }
            },
        };
        if parent.is_none() && i != 0 {
            report.note(format!("{context}: bone {name:?} has no parent but is not the root"));
        }

        // Spine 4.2 renamed `transform` to `inherit`; the value names are the same.
        let inherit = match b.str("transform") {
            Some(s) => TransformInherit::parse(s).unwrap_or_else(|| {
                report.note(format!("{context}: unknown transform mode {s:?}, using normal"));
                TransformInherit::Normal
            }),
            None => match b.str("inherit") {
                Some(s) => TransformInherit::parse(s).unwrap_or_else(|| {
                    report.note(format!("{context}: unknown inherit mode {s:?}, using normal"));
                    TransformInherit::Normal
                }),
                None => TransformInherit::Normal,
            },
        };

        let bone = Bone {
            name,
            parent,
            length: b.f32("length", 0.0),
            setup: BoneLocal {
                position: Vec2::new(b.f32("x", 0.0), b.f32("y", 0.0)),
                rotation: b.f32("rotation", 0.0),
                scale: Vec2::new(b.f32("scaleX", 1.0), b.f32("scaleY", 1.0)),
                shear: Vec2::new(b.f32("shearX", 0.0), b.f32("shearY", 0.0)),
            },
            inherit,
            skin_required: b.bool("skin", false),
        };
        // Editor-only decoration.
        b.mark("color");
        b.mark("icon");
        b.mark("visible");
        b.finish(report);

        if BoneId::from_index(ir.bones.len()).is_none() {
            return Err(DecodeError::corrupt("skeleton has more bones than the bone handle can address"));
        }
        ir.bones.push(bone);
    }
    Ok(())
}

fn read_slots(f: &mut Fields<'_>, ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    let Some(slots) = f.array("slots") else { return Ok(()) };
    for (i, value) in slots.iter().enumerate() {
        let context = format!("slots[{i}]");
        let mut s = Fields::new(value, context.clone());
        let name = s.require_str("name")?.to_string();
        let bone_name = s.require_str("bone")?;
        let bone = ir.bone_by_name(bone_name).ok_or_else(|| {
            DecodeError::corrupt(format!("{context}: slot {name:?} targets undefined bone {bone_name:?}"))
        })?;

        let blend_name = s.str("blend").unwrap_or("normal").to_string();
        let blend_mode = parse_blend_mode(&blend_name).unwrap_or_else(|| {
            report.warn(Degradation::UnsupportedBlendMode {
                slot: name.clone(),
                requested: blend_name.clone(),
                fallback: "normal".into(),
            });
            BlendMode::Normal
        });

        let slot = Slot {
            color: read_color(&mut s, "color", Rgba::WHITE, &context, report),
            dark_color: s.str("dark").map(|hex| {
                Rgba::from_hex(hex).map(|c| c.rgb()).unwrap_or_else(|| {
                    report.note(format!("{context}: malformed `dark` value {hex:?}, using black"));
                    Rgb::BLACK
                })
            }),
            setup_attachment: s.string("attachment"),
            blend_mode,
            name,
            bone,
        };
        // Editor-only.
        s.mark("visible");
        s.finish(report);

        if SlotId::from_index(ir.slots.len()).is_none() {
            return Err(DecodeError::corrupt("skeleton has more slots than the slot handle can address"));
        }
        ir.slots.push(slot);
    }
    Ok(())
}

fn parse_blend_mode(s: &str) -> Option<BlendMode> {
    Some(match s {
        "normal" => BlendMode::Normal,
        "additive" => BlendMode::Additive,
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        _ => return None,
    })
}

/// The names listed under `key`. An empty object counts as an empty list.
fn name_list<'a>(f: &mut Fields<'a>, key: &'static str, context: &str) -> Result<Vec<&'a str>, DecodeError> {
    let names = match f.get(key) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(map)) if map.is_empty() => return Ok(Vec::new()),
        Some(value) => value,
    };
    let names = names.as_array().ok_or_else(|| DecodeError::corrupt(format!("{context}: `{key}` is not a list")))?;
    let name = |v: &'a Value| {
        v.as_str().ok_or_else(|| DecodeError::corrupt(format!("{context}: `{key}` contains a non-string entry")))
    };
    names.iter().map(name).collect()
}

fn read_bone_list(
    f: &mut Fields<'_>,
    ir: &SpineIr,
    context: &str,
    report: &mut LoadReport,
) -> Result<Vec<BoneId>, DecodeError> {
    let names = name_list(f, "bones", context)?;
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        match ir.bone_by_name(name) {
            Some(id) => out.push(id),
            None => report.warn(Degradation::MissingReference { kind: "constrained bone".into(), name: name.into() }),
        }
    }
    Ok(out)
}

/// Where each constraint is, by kind and name; the first where a name repeats.
fn index_constraints(ir: &SpineIr) -> HashMap<(ConstraintKind, String), u16> {
    use ConstraintKind::{Ik, Path, Physics, Transform};
    let ik = ir.ik_constraints.iter().map(|c| &c.name).enumerate().map(|(i, n)| (Ik, i, n));
    let transform = ir.transform_constraints.iter().map(|c| &c.name).enumerate().map(|(i, n)| (Transform, i, n));
    let path = ir.path_constraints.iter().map(|c| &c.name).enumerate().map(|(i, n)| (Path, i, n));
    let physics = ir.physics_constraints.iter().map(|c| &c.name).enumerate().map(|(i, n)| (Physics, i, n));
    let mut out = HashMap::new();
    for (kind, i, name) in ik.chain(transform).chain(path).chain(physics) {
        if let Ok(i) = u16::try_from(i) {
            out.entry((kind, name.clone())).or_insert(i);
        }
    }
    out
}

/// The constraints a skin lists, one list of names per kind.
fn read_constraint_lists(
    f: &mut Fields<'_>,
    constraints: &HashMap<(ConstraintKind, String), u16>,
    context: &str,
    report: &mut LoadReport,
) -> Result<Vec<(ConstraintKind, u16)>, DecodeError> {
    use ConstraintKind::{Ik, Path, Physics, Transform};
    let mut out = Vec::new();
    for kind in [Ik, Transform, Path, Physics] {
        let key = kind.as_str();
        for name in name_list(f, key, context)? {
            match constraints.get(&(kind, name.to_string())) {
                Some(&index) => out.push((kind, index)),
                None => report
                    .warn(Degradation::MissingReference { kind: format!("skin {key} constraint"), name: name.into() }),
            }
        }
    }
    Ok(out)
}

fn read_ik(
    f: &mut Fields<'_>,
    ir: &mut SpineIr,
    family: SpineFamily,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let Some(list) = f.array("ik") else { return Ok(()) };
    let list = list.clone();
    for (i, value) in list.iter().enumerate() {
        let context = format!("ik[{i}]");
        let mut c = Fields::new(value, context.clone());
        let name = c.require_str("name")?.to_string();
        let bones = read_bone_list(&mut c, ir, &context, report)?;
        let target_name = c.require_str("target")?;
        let Some(target) = ir.bone_by_name(target_name) else {
            report.warn(Degradation::MissingReference { kind: "ik target bone".into(), name: target_name.into() });
            c.finish(report);
            continue;
        };
        if bones.len() > 2 {
            report.warn(Degradation::UnsupportedConstraint {
                name: name.clone(),
                kind: format!("ik with a {}-bone chain", bones.len()),
            });
        }
        let constraint = IkConstraint {
            order: c.u32("order", 0),
            skin_required: c.bool("skin", false),
            mix: c.f32("mix", 1.0),
            softness: c.f32("softness", 0.0),
            bend_positive: c.bool("bendPositive", true),
            compress: c.bool("compress", false),
            stretch: c.bool("stretch", false),
            // Before 4.x the two-bone solver does not know `uniform`.
            uniform: c.bool("uniform", false) && (family == SpineFamily::V4 || bones.len() < 2),
            stretch_zeroes_child_y: family == SpineFamily::V4,
            name,
            bones,
            target,
        };
        c.finish(report);
        ir.ik_constraints.push(constraint);
    }
    Ok(())
}

fn read_transform(
    f: &mut Fields<'_>,
    ir: &mut SpineIr,
    version: SpineVersion,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let Some(list) = f.array("transform") else { return Ok(()) };
    let list = list.clone();
    for (i, value) in list.iter().enumerate() {
        let context = format!("transform[{i}]");
        let mut c = Fields::new(value, context.clone());
        let name = c.require_str("name")?.to_string();
        let bones = read_bone_list(&mut c, ir, &context, report)?;
        let target_name = c.require_str("target")?;
        let Some(target) = ir.bone_by_name(target_name) else {
            report
                .warn(Degradation::MissingReference { kind: "transform target bone".into(), name: target_name.into() });
            c.finish(report);
            continue;
        };

        // Spine 3.x uses one mix per channel group; 4.x splits them per axis.
        let legacy_translate = c.opt_f32("translateMix");
        let legacy_scale = c.opt_f32("scaleMix");
        let legacy_rotate = c.opt_f32("rotateMix");
        let legacy_shear = c.opt_f32("shearMix");

        // 4.x leaves out a y mix that is the same as the x mix.
        let mix_x = c.opt_f32("mixX").or(legacy_translate).unwrap_or(1.0);
        let mix_scale_x = c.opt_f32("mixScaleX").or(legacy_scale).unwrap_or(1.0);
        let constraint = TransformConstraint {
            order: c.u32("order", 0),
            skin_required: c.bool("skin", false),
            offset_rotation: c.f32("rotation", 0.0),
            offset_x: c.f32("x", 0.0),
            offset_y: c.f32("y", 0.0),
            offset_scale_x: c.f32("scaleX", 0.0),
            offset_scale_y: c.f32("scaleY", 0.0),
            offset_shear_y: c.f32("shearY", 0.0),
            mix_rotate: c.opt_f32("mixRotate").or(legacy_rotate).unwrap_or(1.0),
            mix_x,
            mix_y: c.f32("mixY", mix_x),
            mix_scale_x,
            mix_scale_y: c.f32("mixScaleY", mix_scale_x),
            mix_shear_y: c.opt_f32("mixShearY").or(legacy_shear).unwrap_or(1.0),
            relative: c.bool("relative", false),
            local: c.bool("local", false),
            shortest_turn: version < SpineVersion::new(4, 2, 0),
            name,
            bones,
            target,
        };
        c.finish(report);
        ir.transform_constraints.push(constraint);
    }
    Ok(())
}

fn read_path(
    f: &mut Fields<'_>,
    ir: &mut SpineIr,
    _family: SpineFamily,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let Some(list) = f.array("path") else { return Ok(()) };
    let list = list.clone();
    for (i, value) in list.iter().enumerate() {
        let context = format!("path[{i}]");
        let mut c = Fields::new(value, context.clone());
        let name = c.require_str("name")?.to_string();
        let bones = read_bone_list(&mut c, ir, &context, report)?;
        let target_name = c.require_str("target")?;
        let Some(target_slot) = ir.slot_by_name(target_name) else {
            report.warn(Degradation::MissingReference { kind: "path target slot".into(), name: target_name.into() });
            c.finish(report);
            continue;
        };

        let position_mode = match c.str("positionMode").unwrap_or("percent") {
            "fixed" => PathPositionMode::Fixed,
            "percent" => PathPositionMode::Percent,
            other => {
                report.note(format!("{context}: unknown positionMode {other:?}, using percent"));
                PathPositionMode::Percent
            }
        };
        let spacing_mode = match c.str("spacingMode").unwrap_or("length") {
            "length" => PathSpacingMode::Length,
            "fixed" => PathSpacingMode::Fixed,
            "percent" => PathSpacingMode::Percent,
            "proportional" => PathSpacingMode::Proportional,
            other => {
                report.note(format!("{context}: unknown spacingMode {other:?}, using length"));
                PathSpacingMode::Length
            }
        };
        let rotate_mode = match c.str("rotateMode").unwrap_or("tangent") {
            "tangent" => PathRotateMode::Tangent,
            "chain" => PathRotateMode::Chain,
            "chainScale" => PathRotateMode::ChainScale,
            other => {
                report.note(format!("{context}: unknown rotateMode {other:?}, using tangent"));
                PathRotateMode::Tangent
            }
        };

        let legacy_translate = c.opt_f32("translateMix");
        let legacy_rotate = c.opt_f32("rotateMix");
        let mix_x = c.opt_f32("mixX").or(legacy_translate).unwrap_or(1.0);
        let constraint = PathConstraint {
            order: c.u32("order", 0),
            skin_required: c.bool("skin", false),
            offset_rotation: c.f32("rotation", 0.0),
            position: c.f32("position", 0.0),
            spacing: c.f32("spacing", 0.0),
            mix_rotate: c.opt_f32("mixRotate").or(legacy_rotate).unwrap_or(1.0),
            mix_x,
            // The official C#, TypeScript and C++ readers do this, the Java one takes 1.
            mix_y: c.f32("mixY", mix_x),
            name,
            bones,
            target_slot,
            position_mode,
            spacing_mode,
            rotate_mode,
        };
        c.finish(report);
        ir.path_constraints.push(constraint);
    }
    Ok(())
}

/// The ranges a physics value can be used in; none of them holds NaN or an infinity.
pub(crate) const ANY: (f32, f32) = (f32::MIN, f32::MAX);
pub(crate) const ZERO_UP: (f32, f32) = (0.0, f32::MAX);
pub(crate) const ABOVE_ZERO: (f32, f32) = (f32::MIN_POSITIVE, f32::MAX);

/// `value` where it lies in the range, else a replacement and a report: the
/// nearest end of the range, or `default` for a value that is not finite and for
/// one below a range that starts above 0.
pub(crate) fn usable(
    value: f32,
    (min, max): (f32, f32),
    default: f32,
    context: &str,
    field: &str,
    report: &mut LoadReport,
) -> f32 {
    if (min..=max).contains(&value) {
        return value;
    }
    let used = if !value.is_finite() || (value < min && min > 0.0) { default } else { value.clamp(min, max) };
    replaced(value, used, context, field, report)
}

/// Reports that `used` stands in for `value`.
fn replaced(value: f32, used: f32, context: &str, field: &str, report: &mut LoadReport) -> f32 {
    report.warn(Degradation::ClampedValue {
        context: context.to_string(),
        field: field.to_string(),
        detail: format!("{value} cannot be used, using {used}"),
    });
    used
}

fn read_setting(
    f: &mut Fields<'_>,
    key: &'static str,
    default: f32,
    range: (f32, f32),
    report: &mut LoadReport,
) -> f32 {
    let value = f.f32(key, default);
    usable(value, range, default, f.context(), key, report)
}

/// Spine 4.2.
fn read_physics(f: &mut Fields<'_>, ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    let Some(value) = f.get("physics") else { return Ok(()) };
    let Some(list) = value.as_array() else {
        report.note(format!("physics: expected an array of constraints, found {}", animation::json_type(value)));
        return Ok(());
    };
    for (i, value) in list.iter().enumerate() {
        let mut c = Fields::new(value, format!("physics[{i}]"));
        let name = c.require_str("name")?.to_string();
        let bone_name = c.require_str("bone")?;
        let Some(bone) = ir.bone_by_name(bone_name) else {
            report.warn(Degradation::MissingReference { kind: "physics bone".into(), name: bone_name.into() });
            continue;
        };
        let fps = c.f32("fps", 60.0);
        // A rate that is not whole has no nearest end to go to.
        let fps = if fps.fract() == 0.0 {
            usable(fps, (1.0, 255.0), 60.0, c.context(), "fps", report)
        } else {
            replaced(fps, 60.0, c.context(), "fps", report)
        } as u8;
        let constraint = PhysicsConstraint {
            order: c.u32("order", 0),
            skin_required: c.bool("skin", false),
            x: read_setting(&mut c, "x", 0.0, ZERO_UP, report),
            y: read_setting(&mut c, "y", 0.0, ZERO_UP, report),
            rotate: read_setting(&mut c, "rotate", 0.0, ZERO_UP, report),
            scale_x: read_setting(&mut c, "scaleX", 0.0, ZERO_UP, report),
            shear_x: read_setting(&mut c, "shearX", 0.0, ZERO_UP, report),
            limit: read_setting(&mut c, "limit", 5000.0, ZERO_UP, report),
            fps,
            inertia: read_setting(&mut c, "inertia", 1.0, ANY, report),
            strength: read_setting(&mut c, "strength", 100.0, ZERO_UP, report),
            damping: read_setting(&mut c, "damping", 1.0, (0.0, 1.0), report),
            mass_inverse: 1.0 / read_setting(&mut c, "mass", 1.0, ABOVE_ZERO, report),
            wind: read_setting(&mut c, "wind", 0.0, ANY, report),
            gravity: read_setting(&mut c, "gravity", 0.0, ANY, report),
            mix: read_setting(&mut c, "mix", 1.0, ANY, report),
            inertia_global: c.bool("inertiaGlobal", false),
            strength_global: c.bool("strengthGlobal", false),
            damping_global: c.bool("dampingGlobal", false),
            mass_global: c.bool("massGlobal", false),
            wind_global: c.bool("windGlobal", false),
            gravity_global: c.bool("gravityGlobal", false),
            mix_global: c.bool("mixGlobal", false),
            name,
            bone,
        };
        c.finish(report);
        ir.physics_constraints.push(constraint);
    }
    Ok(())
}

/// Clipping attachments name their end slot; resolution needs the slot table,
/// so the pairs are collected here and applied once every skin is read.
type PendingClip = (AttachmentId, String);

fn read_skins(f: &mut Fields<'_>, ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    let mut pending_clips: Vec<PendingClip> = Vec::new();

    // Spine 3.8 and later write an array of skin objects; 3.7 and earlier write
    // an object keyed by skin name.
    let skins: Vec<(String, &Value, Option<&Value>)> = match f.get("skins") {
        None => Vec::new(),
        Some(Value::Array(list)) => {
            let mut out = Vec::with_capacity(list.len());
            for (i, value) in list.iter().enumerate() {
                let name = value
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| DecodeError::corrupt(format!("skins[{i}]: skin has no name")))?;
                out.push((name.to_string(), value.get("attachments").unwrap_or(&Value::Null), Some(value)));
            }
            out
        }
        Some(Value::Object(map)) => map.iter().map(|(k, v)| (k.clone(), v, None)).collect(),
        Some(_) => return Err(DecodeError::corrupt("`skins` is neither an array nor an object")),
    };

    // The default skin is always index 0, so lookups never special-case it.
    // Every other entry is its own skin, as in the binary format, even when a
    // name repeats (`normalize::finish` notes that).
    ir.skins.push(Skin::new("default"));
    let mut indices = Vec::with_capacity(skins.len());
    for (name, _, _) in &skins {
        if name == "default" {
            indices.push(0);
            continue;
        }
        indices.push(ir.skins.len());
        ir.skins.push(Skin::new(name));
    }
    ir.check_handles()?;
    let merged_default = indices.iter().filter(|&&i| i == 0).count() > 1;
    if merged_default {
        report.note(
            "skins: a second skin named \"default\" is merged into the default skin; where both bind a \
             placeholder the later one wins, and the later entry's bone and constraint lists replace the earlier ones",
        );
    }

    let constraints = index_constraints(ir);
    for ((skin_name, attachments, meta), index) in skins.into_iter().zip(indices) {
        let skin_id = SkinId::from_index(index).ok_or_else(|| DecodeError::corrupt("skin index out of range"))?;

        if let Some(meta) = meta {
            let mut m = Fields::new(meta, format!("skins.{skin_name}"));
            m.mark("name");
            m.mark("attachments");
            let bones = read_bone_list(&mut m, ir, &format!("skins.{skin_name}"), report)?;
            ir.skins[skin_id.index()].bones = bones;
            let constraints = read_constraint_lists(&mut m, &constraints, &format!("skins.{skin_name}"), report)?;
            ir.skins[skin_id.index()].constraints = constraints;
            m.mark("color");
            m.finish(report);
        }

        for (slot_name, placeholders) in Fields::new(attachments, format!("skins.{skin_name}")).entries() {
            let Some(slot) = ir.slot_by_name(slot_name) else {
                report.warn(Degradation::MissingReference { kind: "slot".into(), name: slot_name.clone() });
                continue;
            };
            for (placeholder, value) in Fields::new(placeholders, format!("skins.{skin_name}")).entries() {
                let context = format!("skins.{skin_name}.{slot_name}.{placeholder}");
                let attachment = read_attachment(value, placeholder, slot, &context, report)?;
                let id = AttachmentId::from_index(ir.attachments.len()).ok_or_else(|| {
                    DecodeError::corrupt("skeleton has more attachments than the attachment handle can address")
                })?;
                if let Some(end) = clipping_end_name(value) {
                    pending_clips.push((id, end.to_string()));
                }
                ir.attachments.push(attachment);
                ir.skins[skin_id.index()].entries.push(SkinEntry { slot, name: placeholder.clone(), attachment: id });
            }
        }
    }
    if merged_default {
        // Spine makes the last `default` entry the default skin, so a later binding
        // wins: reversed, a stable sort puts it first among equal keys, and dedup
        // keeps the first.
        let skin = &mut ir.skins[DEFAULT_SKIN.index()];
        skin.entries.reverse();
        skin.sort_entries();
        skin.entries.dedup_by(|a, b| a.slot == b.slot && a.name == b.name);
    }

    for (id, end_name) in pending_clips {
        match ir.slot_by_name(&end_name) {
            Some(end) => {
                if let Some(Attachment { kind: AttachmentKind::Clipping(c), .. }) = ir.attachments.get_mut(id.index()) {
                    c.end_slot = Some(end);
                }
            }
            None => report.warn(Degradation::MissingReference { kind: "clipping end slot".into(), name: end_name }),
        }
    }
    Ok(())
}

fn read_events(f: &mut Fields<'_>, ir: &mut SpineIr, report: &mut LoadReport) {
    let Some(events) = f.get("events") else { return };
    for (name, value) in Fields::new(events, "events").entries() {
        let mut e = Fields::new(value, format!("events.{name}"));
        let data = EventData {
            name: name.clone(),
            int_value: e.i32("int", 0),
            float_value: e.f32("float", 0.0),
            string_value: e.string("string").unwrap_or_default(),
            audio_path: e.string("audio"),
            volume: e.f32("volume", 1.0),
            balance: e.f32("balance", 0.0),
        };
        e.finish(report);
        ir.events.push(data);
    }
    ir.events.sort_by(|a, b| a.name.cmp(&b.name));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect;
    use a2d_core::ir::ids::PhysicsConstraintId;
    use a2d_core::ir::spine::Timeline;
    use a2d_core::ir::spine::DEFAULT_SKIN;

    fn skeleton(body: &str) -> Vec<u8> {
        format!("{{\"skeleton\":{{\"spine\":\"3.8.99\",\"hash\":\"abc\"}},{body}}}").into_bytes()
    }

    #[test]
    fn more_events_than_a_handle_can_address_is_corrupt() {
        // Past 65,536 an event timeline's EventId would wrap to an earlier event.
        let events: Vec<String> = (0..65_537).map(|i| format!("\"e{i}\":{{}}")).collect();
        let bytes = skeleton(&format!("\"bones\":[{{\"name\":\"root\"}}],\"events\":{{{}}}", events.join(",")));
        let d = detect::detect(&bytes).expect("detectable");
        let err = decode(&bytes, &d, Atlas::default(), &mut LoadReport::new()).unwrap_err();
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
        assert!(err.to_string().contains("65537 events"), "{err}");
    }

    #[test]
    fn more_skins_than_a_handle_can_address_names_the_count() {
        // 65,536 named skins plus the implicit default is one past the handle's range.
        let skins: Vec<String> = (0..65_536).map(|i| format!("{{\"name\":\"s{i}\"}}")).collect();
        let bytes = skeleton(&format!("\"bones\":[{{\"name\":\"root\"}}],\"skins\":[{}]", skins.join(",")));
        let d = detect::detect(&bytes).expect("detectable");
        let err = decode(&bytes, &d, Atlas::default(), &mut LoadReport::new()).unwrap_err();
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
        assert!(err.to_string().contains("65537 skins"), "{err}");
    }

    fn decode_str(bytes: &[u8]) -> (SpineIr, LoadReport) {
        let d = detect::detect(bytes).expect("detectable");
        let mut report = LoadReport::new();
        let ir = decode(bytes, &d, Atlas::default(), &mut report).expect("decodable");
        (ir, report)
    }

    #[test]
    fn constraint_behaviour_follows_the_source_version() {
        // (version, 4.x stretch, uniform and bones that keep their placement, shortest turn)
        let cases = [
            ("2.1.27", false, true),
            ("3.8.99", false, true),
            ("4.0.64", true, true),
            ("4.1.23", true, true),
            ("4.2.00-beta", true, false),
            ("4.2.40", true, false),
        ];
        for (version, four, shortest) in cases {
            let bytes = format!(
                r#"{{"skeleton":{{"spine":"{version}"}},
                    "bones":[{{"name":"root"}},{{"name":"a","parent":"root"}},{{"name":"b","parent":"a"}}],
                    "ik":[{{"name":"one","bones":["a"],"target":"root","stretch":true,"uniform":true}},
                          {{"name":"two","bones":["a","b"],"target":"root","stretch":true,"uniform":true}}],
                    "transform":[{{"name":"t","bones":["a"],"target":"root","local":true}}]}}"#
            );
            let (ir, _) = decode_str(bytes.as_bytes());
            let [one, two] = ir.ik_constraints.as_slice() else { panic!("two ik constraints") };
            assert_eq!((one.stretch_zeroes_child_y, two.stretch_zeroes_child_y), (four, four), "{version}");
            assert_eq!((one.uniform, two.uniform), (true, four), "{version}");
            assert_eq!(
                (ir.keeps_constrained, ir.transform_constraints[0].shortest_turn),
                (four, shortest),
                "{version}"
            );
        }
    }

    #[test]
    fn a_path_from_before_3_7_has_no_length_to_stretch_a_position_by() {
        for (version, constant_speed, lengths) in
            [("3.6.53", true, &[][..]), ("3.6.53", false, &[9.0, 12.0]), ("3.7.94", true, &[9.0, 12.0])]
        {
            let bytes = format!(
                r#"{{"skeleton":{{"spine":"{version}"}},"bones":[{{"name":"root"}}],"slots":[{{"name":"s","bone":"root"}}],
                    "skins":{{"default":{{"s":{{"p":{{"type":"path","constantSpeed":{constant_speed},"lengths":[9,12],
                    "vertexCount":6,"vertices":[0,0,0,0,3,0,6,0,9,0,9,0]}}}}}}}}}}"#
            );
            let (ir, _) = decode_str(bytes.as_bytes());
            let AttachmentKind::Path(p) = &ir.attachments[0].kind else { panic!("a path") };
            assert_eq!(p.lengths, lengths, "{version} {constant_speed}");
        }
    }

    #[test]
    fn spacing_that_followed_another_rule_before_3_7_is_noted() {
        for (version, noted) in [("3.6.53", &["fixed chain", "percent chainScale"][..]), ("3.7.94", &[])] {
            let all = ["length", "fixed", "percent"].map(|spacing| {
                ["chain", "chainScale"].map(|rotate| {
                    format!(
                        r#"{{"name":"{spacing} {rotate}","bones":["root"],"target":"s","spacingMode":"{spacing}","rotateMode":"{rotate}"}}"#
                    )
                })
            });
            let bytes = format!(
                r#"{{"skeleton":{{"spine":"{version}"}},"bones":[{{"name":"root"}}],"slots":[{{"name":"s","bone":"root"}}],
                    "path":[{}]}}"#,
                all.concat().join(",")
            );
            let (_, report) = decode_str(bytes.as_bytes());
            let text = report.to_string();
            assert_eq!(text.matches("not as before it").count(), noted.len(), "{text}");
            assert!(noted.iter().all(|name| text.contains(&format!("{name:?} spaces"))), "{text}");
        }
    }

    #[test]
    fn metadata_is_read_from_the_skeleton_object() {
        let bytes = br#"{"skeleton":{"spine":"3.8.99","hash":"h1","x":-10,"y":-20,"width":100,"height":200,
                        "fps":30,"images":"./images/"},"bones":[{"name":"root"}]}"#;
        let (ir, report) = decode_str(bytes);
        assert_eq!(ir.metadata.source_version, "3.8.99");
        assert_eq!(ir.metadata.hash.as_deref(), Some("h1"));
        assert_eq!(ir.metadata.origin, Vec2::new(-10.0, -20.0));
        assert_eq!(ir.metadata.size, Vec2::new(100.0, 200.0));
        assert_eq!(ir.metadata.fps, Some(30.0));
        assert_eq!(ir.metadata.images_path.as_deref(), Some("./images/"));
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn bones_are_read_with_their_hierarchy_and_setup_pose() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},
                       {"name":"torso","parent":"root","length":50,"x":1,"y":2,"rotation":30,
                        "scaleX":2,"scaleY":3,"shearX":4,"shearY":5,"transform":"noScale"}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        assert_eq!(ir.bones.len(), 2);
        let torso = &ir.bones[1];
        assert_eq!(torso.parent, Some(BoneId(0)));
        assert_eq!(torso.length, 50.0);
        assert_eq!(torso.setup.position, Vec2::new(1.0, 2.0));
        assert_eq!(torso.setup.rotation, 30.0);
        assert_eq!(torso.setup.scale, Vec2::new(2.0, 3.0));
        assert_eq!(torso.setup.shear, Vec2::new(4.0, 5.0));
        assert_eq!(torso.inherit, TransformInherit::NoScale);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn the_spine_42_inherit_key_is_accepted_too() {
        let bytes = skeleton(r#""bones":[{"name":"root"},{"name":"b","parent":"root","inherit":"onlyTranslation"}]"#);
        let (ir, _) = decode_str(&bytes);
        assert_eq!(ir.bones[1].inherit, TransformInherit::OnlyTranslation);
    }

    #[test]
    fn a_forward_parent_reference_is_corrupt() {
        let bytes = skeleton(r#""bones":[{"name":"child","parent":"parent"},{"name":"parent"}]"#);
        let d = detect::detect(&bytes).unwrap();
        let mut report = LoadReport::new();
        let err = decode(&bytes, &d, Atlas::default(), &mut report).unwrap_err();
        assert!(err.to_string().contains("not defined before"), "{err}");
    }

    #[test]
    fn slots_resolve_their_bone_and_blend_mode() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],
               "slots":[{"name":"body","bone":"root","color":"ff0000ff","dark":"112233",
                         "attachment":"shirt","blend":"additive"}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        let slot = &ir.slots[0];
        assert_eq!(slot.bone, BoneId(0));
        assert_eq!(slot.color, Rgba::new(1.0, 0.0, 0.0, 1.0));
        assert!(slot.dark_color.is_some());
        assert_eq!(slot.setup_attachment.as_deref(), Some("shirt"));
        assert_eq!(slot.blend_mode, BlendMode::Additive);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn an_unknown_blend_mode_is_reported_and_falls_back() {
        let bytes = skeleton(r#""bones":[{"name":"root"}],"slots":[{"name":"s","bone":"root","blend":"overlay"}]"#);
        let (ir, report) = decode_str(&bytes);
        assert_eq!(ir.slots[0].blend_mode, BlendMode::Normal);
        assert!(report.to_string().contains("overlay"), "{report}");
    }

    #[test]
    fn a_slot_on_an_undefined_bone_is_corrupt() {
        let bytes = skeleton(r#""bones":[{"name":"root"}],"slots":[{"name":"s","bone":"ghost"}]"#);
        let d = detect::detect(&bytes).unwrap();
        let mut report = LoadReport::new();
        assert!(decode(&bytes, &d, Atlas::default(), &mut report).is_err());
    }

    #[test]
    fn the_default_skin_exists_even_when_the_source_declares_none() {
        let bytes = skeleton(r#""bones":[{"name":"root"}]"#);
        let (ir, _) = decode_str(&bytes);
        assert_eq!(ir.skins.len(), 1);
        assert_eq!(ir.skins[DEFAULT_SKIN.index()].name, "default");
    }

    #[test]
    fn the_38_skin_array_form_is_read() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],"slots":[{"name":"body","bone":"root"}],
               "skins":[{"name":"default","attachments":{"body":{"shirt":{}}}},
                        {"name":"blue","attachments":{"body":{"shirt":{"path":"shirt_blue"}}}}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        assert_eq!(ir.skins.len(), 2);
        assert_eq!(ir.skins[0].name, "default");
        let blue = ir.skin_by_name("blue").unwrap();
        let id = ir.resolve_attachment(blue, SlotId(0), "shirt").unwrap();
        assert_eq!(ir.attachment(id).unwrap().kind.region_path(), Some("shirt_blue"));
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn a_repeated_skin_name_keeps_each_skin_apart() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],"slots":[{"name":"body","bone":"root"}],
               "skins":[{"name":"blue","attachments":{"body":{"shirt":{}}}},
                        {"name":"blue","attachments":{"body":{"hat":{}}}},
                        {"name":"default","attachments":{"body":{"a":{}}}},
                        {"name":"default","attachments":{"body":{"b":{}}}}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        // As in the binary format: each entry is its own skin, and the name finds the first.
        assert_eq!(ir.skins.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["default", "blue", "blue"]);
        let (first, second) = (SkinId(1), SkinId(2));
        assert_eq!(ir.skin_by_name("blue"), Some(first));
        assert!(ir.skins[1].find(SlotId(0), "shirt").is_some() && ir.skins[1].find(SlotId(0), "hat").is_none());
        assert!(ir.skins[2].find(SlotId(0), "hat").is_some() && ir.skins[2].find(SlotId(0), "shirt").is_none());
        assert!(ir.resolve_attachment(second, SlotId(0), "hat").is_some());
        // Two default entries have only one place to go.
        assert!(ir.resolve_attachment(DEFAULT_SKIN, SlotId(0), "a").is_some());
        assert!(ir.resolve_attachment(DEFAULT_SKIN, SlotId(0), "b").is_some());
        let text = report.to_string();
        assert!(text.contains("1 repeated skin name(s) (\"blue\")"), "{text}");
        assert!(text.contains("second skin named \"default\" is merged"), "{text}");
    }

    #[test]
    fn a_later_default_entry_wins_a_shared_placeholder() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"arm","parent":"root"}],"slots":[{"name":"body","bone":"root"}],
               "ik":[{"name":"i","bones":["arm"],"target":"root"}],
               "transform":[{"name":"t","bones":["arm"],"target":"root"}],
               "skins":[{"name":"default","bones":["arm"],"ik":["i"],
                         "attachments":{"body":{"shirt":{"path":"old"},"hat":{}}}},
                        {"name":"default","transform":["t"],"attachments":{"body":{"shirt":{"path":"new"}}}}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        let shirt = ir.resolve_attachment(DEFAULT_SKIN, SlotId(0), "shirt").expect("bound");
        assert_eq!(ir.attachment(shirt).unwrap().kind.region_path(), Some("new"));
        let shirts = ir.skins[0].entries.iter().filter(|e| e.name == "shirt").count();
        assert_eq!(shirts, 1, "the later entry replaces the earlier one");
        assert!(ir.resolve_attachment(DEFAULT_SKIN, SlotId(0), "hat").is_some(), "unshared placeholders merge");
        assert!(ir.skins[0].bones.is_empty(), "the later entry's (empty) bone list wins too");
        assert_eq!(ir.skins[0].constraints, [(ConstraintKind::Transform, 0)]);
        assert!(report.to_string().contains("the later one wins"), "{report}");
    }

    #[test]
    fn the_pre_38_skin_object_form_is_read() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],"slots":[{"name":"body","bone":"root"}],
               "skins":{"default":{"body":{"shirt":{}}}}"#,
        );
        let (ir, _) = decode_str(&bytes);
        assert_eq!(ir.skins.len(), 1);
        assert!(ir.resolve_attachment(DEFAULT_SKIN, SlotId(0), "shirt").is_some());
    }

    #[test]
    fn a_clipping_attachment_resolves_its_end_slot() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],
               "slots":[{"name":"clip","bone":"root"},{"name":"body","bone":"root"}],
               "skins":[{"name":"default","attachments":{"clip":{"mask":{
                   "type":"clipping","end":"body","vertexCount":3,"vertices":[0,0,1,0,0,1]}}}}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        let id = ir.resolve_attachment(DEFAULT_SKIN, SlotId(0), "mask").unwrap();
        match &ir.attachment(id).unwrap().kind {
            AttachmentKind::Clipping(c) => assert_eq!(c.end_slot, Some(SlotId(1))),
            other => panic!("expected clipping, got {other:?}"),
        }
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn a_clipping_end_slot_that_does_not_exist_is_reported() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],"slots":[{"name":"clip","bone":"root"}],
               "skins":[{"name":"default","attachments":{"clip":{"mask":{
                   "type":"clipping","end":"ghost","vertexCount":3,"vertices":[0,0,1,0,0,1]}}}}]"#,
        );
        let (_, report) = decode_str(&bytes);
        assert!(report.to_string().contains("ghost"), "{report}");
    }

    #[test]
    fn ik_constraints_are_read() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"},{"name":"t","parent":"root"}],
               "ik":[{"name":"aim","order":3,"bones":["a"],"target":"t","mix":0.5,"softness":2,
                      "bendPositive":false,"compress":true,"stretch":true}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        let c = &ir.ik_constraints[0];
        assert_eq!(c.name, "aim");
        assert_eq!(c.order, 3);
        assert_eq!(c.bones, vec![BoneId(1)]);
        assert_eq!(c.target, BoneId(2));
        assert_eq!(c.mix, 0.5);
        assert_eq!(c.softness, 2.0);
        assert!(!c.bend_positive);
        assert!(c.compress && c.stretch);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn v3_transform_mixes_expand_to_the_per_axis_form() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
               "transform":[{"name":"tc","bones":["a"],"target":"root",
                             "rotateMix":0.5,"translateMix":0.25,"scaleMix":0.75,"shearMix":0.1}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        let c = &ir.transform_constraints[0];
        assert_eq!(c.mix_rotate, 0.5);
        assert_eq!((c.mix_x, c.mix_y), (0.25, 0.25));
        assert_eq!((c.mix_scale_x, c.mix_scale_y), (0.75, 0.75));
        assert_eq!(c.mix_shear_y, 0.1);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn v4_transform_mixes_are_read_directly() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
               "transform":[{"name":"tc","bones":["a"],"target":"root",
                             "mixRotate":0.1,"mixX":0.2,"mixY":0.3,"mixScaleX":0.4,"mixScaleY":0.5,"mixShearY":0.6}]"#,
        );
        let (ir, _) = decode_str(&bytes);
        let c = &ir.transform_constraints[0];
        assert_eq!((c.mix_rotate, c.mix_x, c.mix_y), (0.1, 0.2, 0.3));
        assert_eq!((c.mix_scale_x, c.mix_scale_y, c.mix_shear_y), (0.4, 0.5, 0.6));
    }

    #[test]
    fn values_that_4_x_leaves_out_follow_the_x_mix_or_are_zero() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
               "slots":[{"name":"s","bone":"root"}],
               "transform":[{"name":"tc","bones":["a"],"target":"root","mixX":0.2,"mixScaleX":0.4}],
               "path":[{"name":"pc","bones":["a"],"target":"s","mixX":0.3},
                       {"name":"own","bones":["a"],"target":"s","mixX":0.3,"mixY":0.1}],
               "animations":{"idle":{
                 "slots":{"s":{"alpha":[{"value":1},{"time":1}]}},
                 "transform":{"tc":[{"mixX":0.5,"mixScaleX":0.6},
                                    {"time":1,"mixX":0.5,"mixY":0.1,"mixScaleX":0.6,"mixScaleY":0.2}]},
                 "path":{"pc":{"mix":[{"mixX":0.7},{"time":1,"mixX":0.7,"mixY":0.1}]}}}}"#,
        );
        let (ir, report) = decode_str(&String::from_utf8(bytes).unwrap().replace("3.8.99", "4.1.23").into_bytes());
        assert_eq!(ir.metadata.source_version, "4.1.23");
        let c = &ir.transform_constraints[0];
        assert_eq!((c.mix_x, c.mix_y, c.mix_scale_x, c.mix_scale_y), (0.2, 0.2, 0.4, 0.4));
        assert_eq!((c.mix_rotate, c.mix_shear_y), (1.0, 1.0));
        let [c, own] = ir.path_constraints.as_slice() else { panic!("two path constraints") };
        assert_eq!((c.mix_x, c.mix_y, own.mix_x, own.mix_y), (0.3, 0.3, 0.3, 0.1));
        for timeline in &ir.animations[0].timelines {
            match timeline {
                Timeline::SlotAlpha { keys, .. } => assert_eq!((keys[0].value, keys[1].value), (1.0, 0.0)),
                Timeline::TransformConstraint { keys, .. } => {
                    let mixes = |i: usize| [keys[i].mix_x, keys[i].mix_y, keys[i].mix_scale_x, keys[i].mix_scale_y];
                    assert_eq!((mixes(0), mixes(1)), ([0.5, 0.5, 0.6, 0.6], [0.5, 0.1, 0.6, 0.2]));
                }
                Timeline::PathMix { keys, .. } => {
                    assert_eq!((keys[0].mix_y, keys[1].mix_y), (0.7, 0.1));
                }
                other => panic!("unexpected timeline {other:?}"),
            }
        }
        assert_eq!(ir.animations[0].timelines.len(), 3);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn constraint_keys_of_4_x_keep_one_curve_per_value() {
        // Value `c` goes from 0 to 1 along a curve with its first control point at `c / 8`.
        let curve = |values: usize| {
            let quads: Vec<_> = (0..values).map(|c| format!("0.25,{},0.75,1", c as f32 / 8.0)).collect();
            format!("[{}]", quads.join(","))
        };
        let body = r#""bones":[{"name":"root"},{"name":"a","parent":"root"},{"name":"b","parent":"root"}],
               "slots":[{"name":"s","bone":"root"}],
               "ik":[{"name":"i","bones":["a"],"target":"b"}],
               "transform":[{"name":"t","bones":["a"],"target":"b"}],
               "path":[{"name":"p","bones":["a"],"target":"s"}],
               "animations":{"idle":{
                 "ik":{"i":[{"mix":0,"softness":0,"curve":C2},{"time":1,"mix":1,"softness":1}]},
                 "transform":{"t":[{"mixRotate":0,"mixX":0,"mixScaleX":0,"mixShearY":0,"curve":C6},{"time":1}]},
                 "path":{"p":{"mix":[{"mixRotate":0,"mixX":0,"curve":C3},{"time":1}]}}}}"#;
        let body = body.replace("C2", &curve(2)).replace("C6", &curve(6)).replace("C3", &curve(3));
        let bytes = String::from_utf8(skeleton(&body)).unwrap().replace("3.8.99", "4.1.23").into_bytes();
        let (ir, report) = decode_str(&bytes);
        assert!(report.is_empty(), "{report}");
        let starts = |interp: &[a2d_core::Interpolation]| -> Vec<f32> {
            let start = |i: &a2d_core::Interpolation| match i {
                a2d_core::Interpolation::Bezier(b) => b.cy1 * 8.0,
                _ => -1.0,
            };
            interp.iter().map(start).collect()
        };
        let [Timeline::IkConstraint { keys: ik, .. }, Timeline::TransformConstraint { keys: transform, .. }, Timeline::PathMix { keys: path, .. }] =
            ir.animations[0].timelines.as_slice()
        else {
            panic!("{:?}", ir.animations[0].timelines);
        };
        assert_eq!(starts(&ik[0].interp), [0.0, 1.0]);
        assert_eq!(starts(&transform[0].interp), [0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(starts(&path[0].interp), [0.0, 1.0, 2.0]);
    }

    #[test]
    fn a_value_that_swings_out_and_back_gets_a_key_of_its_own() {
        for swing in 0..7 {
            let keys = |fields: &str, values: usize| {
                let handle = |c: usize| if c == swing % values { "0.25,3,0.75,3" } else { "0.25,1,0.75,1" };
                let curve = (0..values).map(handle).collect::<Vec<_>>().join(",");
                format!(r#"[{{{fields},"curve":[{curve}]}},{{"time":1,{fields}}}]"#)
            };
            let mixes = r#""mixRotate":1,"mixX":1,"mixY":1"#;
            let body = format!(
                r#""bones":[{{"name":"root"}},{{"name":"a","parent":"root"}}],"slots":[{{"name":"s","bone":"root"}}],
                   "ik":[{{"name":"i","bones":["a"],"target":"root"}}],
                   "transform":[{{"name":"t","bones":["a"],"target":"root"}}],
                   "path":[{{"name":"p","bones":["a"],"target":"s"}}],
                   "animations":{{"idle":{{
                     "slots":{{"s":{{"rgba":{},"rgb":{},"rgba2":{},"rgb2":{},"alpha":{}}}}},
                     "bones":{{"a":{{"rotate":{},"translate":{}}}}},
                     "ik":{{"i":{}}},"transform":{{"t":{}}},"path":{{"p":{{"mix":{}}}}}}}}}"#,
                keys(r#""color":"ffffffff""#, 4),
                keys(r#""color":"ffffff""#, 3),
                keys(r#""light":"ffffffff","dark":"ffffff""#, 7),
                keys(r#""light":"ffffff","dark":"ffffff""#, 6),
                keys(r#""value":1"#, 1),
                keys(r#""value":1"#, 1),
                keys(r#""x":1,"y":1"#, 2),
                keys(r#""mix":1,"softness":1"#, 2),
                keys(mixes, 6),
                keys(mixes, 3),
            );
            let bytes = String::from_utf8(skeleton(&body)).unwrap().replace("3.8.99", "4.1.23").into_bytes();
            let (ir, report) = decode_str(&bytes);
            assert!(report.is_empty(), "{report}");
            assert_eq!(ir.animations[0].timelines.len(), 10);
            ir.animations[0].timelines.iter().for_each(|t| crate::json::animation::assert_kept_apart(t, swing));
        }
    }

    #[test]
    fn a_3_x_path_mix_covers_both_axes() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
               "slots":[{"name":"s","bone":"root"}],
               "path":[{"name":"pc","bones":["a"],"target":"s","translateMix":0.3}],
               "animations":{"idle":{"path":{"pc":{"mix":[{"translateMix":0.7}]}}}}"#,
        );
        let (ir, _) = decode_str(&bytes);
        assert_eq!((ir.path_constraints[0].mix_x, ir.path_constraints[0].mix_y), (0.3, 0.3));
        let [Timeline::PathMix { keys, .. }] = ir.animations[0].timelines.as_slice() else {
            panic!("one path timeline, got {:?}", ir.animations[0].timelines);
        };
        assert_eq!((keys[0].mix_x, keys[0].mix_y), (0.7, 0.7));
    }

    #[test]
    fn a_constraint_without_an_order_comes_first() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"},{"name":"b","parent":"root"}],
               "slots":[{"name":"s","bone":"root"}],
               "ik":[{"name":"i3","order":3,"bones":["a"],"target":"b"},{"name":"i0","bones":["a"],"target":"b"}],
               "transform":[{"name":"t4","order":4,"bones":["a"],"target":"b"},{"name":"t0","bones":["a"],"target":"b"}],
               "path":[{"name":"p5","order":5,"bones":["a"],"target":"s"},{"name":"p0","bones":["a"],"target":"s"}]"#,
        );
        let (ir, _) = decode_str(&bytes);
        let orders = [
            ir.ik_constraints.iter().map(|c| c.order).collect::<Vec<_>>(),
            ir.transform_constraints.iter().map(|c| c.order).collect(),
            ir.path_constraints.iter().map(|c| c.order).collect(),
        ];
        assert_eq!(orders, [[3, 0], [4, 0], [5, 0]]);
    }

    #[test]
    fn path_timelines_are_read_under_both_of_their_names() {
        for key in ["path", "paths"] {
            let body = r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
                "slots":[{"name":"s","bone":"root"}],
                "path":[{"name":"pc","bones":["a"],"target":"s"}],
                "animations":{"idle":{"KEY":{"pc":{
                  "position":[{"position":2}],"spacing":[{"spacing":3}],"mix":[{"rotateMix":0.5,"translateMix":0.25}]}}}}"#;
            let (ir, report) = decode_str(&skeleton(&body.replace("KEY", key)));
            let [Timeline::PathPosition { keys: position, .. }, Timeline::PathSpacing { keys: spacing, .. }, Timeline::PathMix { keys: mix, .. }] =
                ir.animations[0].timelines.as_slice()
            else {
                panic!("{key}: {:?}", ir.animations[0].timelines);
            };
            assert_eq!((position[0].value, spacing[0].value), (2.0, 3.0), "{key}");
            assert_eq!((mix[0].mix_rotate, mix[0].mix_x, mix[0].mix_y), (0.5, 0.25, 0.25), "{key}");
            assert!(report.is_empty(), "{report}");
        }
    }

    #[test]
    fn path_constraints_read_their_modes() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
               "slots":[{"name":"route","bone":"root"}],
               "path":[{"name":"pc","bones":["a"],"target":"route","positionMode":"fixed",
                        "spacingMode":"percent","rotateMode":"chain","rotation":45,"position":10,"spacing":2}]"#,
        );
        let (ir, report) = decode_str(&bytes);
        let c = &ir.path_constraints[0];
        assert_eq!(c.position_mode, PathPositionMode::Fixed);
        assert_eq!(c.spacing_mode, PathSpacingMode::Percent);
        assert_eq!(c.rotate_mode, PathRotateMode::Chain);
        assert_eq!(c.offset_rotation, 45.0);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn constraint_update_order_is_built() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
               "ik":[{"name":"i","bones":["a"],"target":"root","order":5}],
               "transform":[{"name":"t","bones":["a"],"target":"root","order":1}]"#,
        );
        let (ir, _) = decode_str(&bytes);
        assert_eq!(ir.constraint_order.len(), 2);
        assert_eq!(ir.constraint_order[0].order, 1);
        assert_eq!(ir.constraint_order[1].order, 5);
    }

    #[test]
    fn events_are_declared_and_sorted() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],
               "events":{"zzz":{"int":1},"aaa":{"float":2.5,"string":"s","volume":0.5,"balance":-1}}"#,
        );
        let (ir, report) = decode_str(&bytes);
        assert_eq!(ir.events.len(), 2);
        assert_eq!(ir.events[0].name, "aaa");
        assert_eq!(ir.events[0].float_value, 2.5);
        assert_eq!(ir.events[0].string_value, "s");
        assert_eq!(ir.events[1].int_value, 1);
        assert!(report.is_empty(), "{report}");
    }

    fn skeleton_42(body: &str) -> Vec<u8> {
        String::from_utf8(skeleton(body)).unwrap().replace("3.8.99", "4.2.22").into_bytes()
    }

    fn one_bone_physics(constraints: &str) -> (SpineIr, LoadReport) {
        decode_str(&skeleton_42(&format!(r#""bones":[{{"name":"root"}}],"physics":[{constraints}]"#)))
    }

    #[test]
    fn a_physics_constraint_takes_the_defaults() {
        let (ir, report) = one_bone_physics(r#"{"name":"p","bone":"root"}"#);
        let expected = PhysicsConstraint {
            name: "p".into(),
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
        };
        assert_eq!(ir.physics_constraints, [expected]);
        assert_eq!(ir.reference_scale, 100.0);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn every_physics_key_reaches_its_field() {
        let bytes = String::from_utf8(skeleton_42(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
               "physics":[{"name":"p","bone":"a","order":3,"skin":true,"x":0.1,"y":0.2,"rotate":0.3,"scaleX":0.4,
                           "shearX":0.5,"limit":600,"fps":30,"inertia":0.6,"strength":70,"damping":0.8,"mass":4,
                           "wind":9,"gravity":-10,"mix":0.25,"inertiaGlobal":true},
                          {"name":"g1","bone":"a","strengthGlobal":true},{"name":"g2","bone":"a","dampingGlobal":true},
                          {"name":"g3","bone":"a","massGlobal":true},{"name":"g4","bone":"a","windGlobal":true},
                          {"name":"g5","bone":"a","gravityGlobal":true},{"name":"g6","bone":"a","mixGlobal":true}]"#,
        ))
        .unwrap()
        .replace(r#""hash":"abc""#, r#""hash":"abc","referenceScale":250"#);
        let (ir, report) = decode_str(bytes.as_bytes());
        assert!(report.is_empty(), "{report}");
        assert_eq!(ir.reference_scale, 250.0);
        let c = &ir.physics_constraints[0];
        assert_eq!((c.order, c.skin_required, c.bone, c.fps), (3, true, BoneId(1), 30));
        assert_eq!((c.x, c.y, c.rotate, c.scale_x, c.shear_x, c.limit), (0.1, 0.2, 0.3, 0.4, 0.5, 600.0));
        assert_eq!((c.inertia, c.strength, c.damping, c.mass_inverse), (0.6, 70.0, 0.8, 0.25));
        assert_eq!((c.wind, c.gravity, c.mix), (9.0, -10.0, 0.25));
        let globals: Vec<_> = ir
            .physics_constraints
            .iter()
            .map(|c| {
                [
                    c.inertia_global,
                    c.strength_global,
                    c.damping_global,
                    c.mass_global,
                    c.wind_global,
                    c.gravity_global,
                    c.mix_global,
                ]
            })
            .collect();
        let only = |i: usize| std::array::from_fn::<bool, 7, _>(|j| i == j);
        assert_eq!(globals, (0..7).map(only).collect::<Vec<_>>());
    }

    #[test]
    fn an_unusable_physics_value_is_reported_and_replaced() {
        for (fps, used) in [("0", 60), ("-3", 60), ("256", 255), ("300", 255), ("1.5", 60), ("300.5", 60)] {
            let (ir, report) = one_bone_physics(&format!(r#"{{"name":"p","bone":"root","fps":{fps}}}"#));
            assert_eq!(ir.physics_constraints[0].fps, used, "{fps}");
            assert!(report.to_string().contains("fps"), "{fps}: {report}");
        }
        for fps in [1u8, 255] {
            let (ir, report) = one_bone_physics(&format!(r#"{{"name":"p","bone":"root","fps":{fps}}}"#));
            assert_eq!(ir.physics_constraints[0].fps, fps);
            assert!(report.is_empty(), "{report}");
        }
        for (key, value) in [
            ("mass", "0"),
            ("mass", "-2"),
            ("mass", "1e39"),
            ("x", "-1"),
            ("y", "-1"),
            ("rotate", "-1"),
            ("scaleX", "-1"),
            ("shearX", "-1"),
            ("inertia", "\"NaN\""),
            ("wind", "1e39"),
            ("gravity", "1e39"),
            ("mix", "1e39"),
        ] {
            let (ir, report) = one_bone_physics(&format!(r#"{{"name":"p","bone":"root","{key}":{value}}}"#));
            let (plain, _) = one_bone_physics(r#"{"name":"p","bone":"root"}"#);
            assert_eq!(ir.physics_constraints, plain.physics_constraints, "{key} {value}");
            assert!(report.to_string().contains(key), "{key} {value}: {report}");
        }
        // A finite value outside its range goes to the nearest end of it.
        for (key, value, used) in
            [("limit", -1.0, 0.0), ("strength", -1.0, 0.0), ("damping", -0.1, 0.0), ("damping", 2.0, 1.0)]
        {
            let (ir, report) = one_bone_physics(&format!(r#"{{"name":"p","bone":"root","{key}":{value}}}"#));
            let c = &ir.physics_constraints[0];
            let read = match key {
                "limit" => c.limit,
                "strength" => c.strength,
                _ => c.damping,
            };
            assert_eq!(read, used, "{key} {value}");
            let expected = format!("{value} cannot be used, using {used}");
            assert!(report.to_string().contains(&expected), "{key} {value}: {report}");
        }
        let bytes = String::from_utf8(skeleton_42(r#""bones":[{"name":"root"}]"#)).unwrap();
        let (ir, report) =
            decode_str(bytes.replace(r#""hash":"abc""#, r#""hash":"abc","referenceScale":0"#).as_bytes());
        assert_eq!(ir.reference_scale, 100.0);
        assert!(report.to_string().contains("referenceScale"), "{report}");
    }

    #[test]
    fn usable_physics_values_are_kept_without_a_report() {
        for (key, value) in [
            ("damping", 0.0),
            ("strength", 0.0),
            ("limit", 0.0),
            ("inertia", -0.5),
            ("mix", -0.5),
            ("mix", 1.5),
            ("wind", -1.0),
            ("gravity", -1.0),
        ] {
            let (ir, report) = one_bone_physics(&format!(r#"{{"name":"p","bone":"root","{key}":{value}}}"#));
            let c = &ir.physics_constraints[0];
            let read = match key {
                "damping" => c.damping,
                "strength" => c.strength,
                "limit" => c.limit,
                "inertia" => c.inertia,
                "mix" => c.mix,
                "wind" => c.wind,
                _ => c.gravity,
            };
            assert_eq!(read, value, "{key}");
            assert!(report.is_empty(), "{key} {value}: {report}");
            // `limit` has no timeline.
            if key == "limit" {
                continue;
            }
            let (ir, report) = decode_str(&skeleton_42(&format!(
                r#""bones":[{{"name":"root"}}],"physics":[{{"name":"p","bone":"root"}}],
                   "animations":{{"idle":{{"physics":{{"p":{{"{key}":[{{"value":{value}}}]}}}}}}}}"#
            )));
            let Timeline::Physics { keys, .. } = &ir.animations[0].timelines[0] else { panic!("physics") };
            assert_eq!(keys[0].value, value, "{key}");
            assert!(report.is_empty(), "{key} {value}: {report}");
        }
    }

    #[test]
    fn the_first_of_two_physics_constraints_with_a_name_gets_its_timeline() {
        let (ir, _) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root"}],"physics":[{"name":"p","bone":"root"},{"name":"p","bone":"root"}],
               "animations":{"idle":{"physics":{"p":{"wind":[{"value":1}]}}}}"#,
        ));
        let Timeline::Physics { constraint, .. } = &ir.animations[0].timelines[0] else { panic!("physics") };
        assert_eq!(*constraint, Some(PhysicsConstraintId(0)));
    }

    #[test]
    fn the_constraints_a_skin_lists_are_read() {
        let (ir, report) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root"}],"slots":[{"name":"s","bone":"root"}],
               "ik":[{"name":"i0","bones":["root"],"target":"root"},{"name":"i1","bones":["root"],"target":"root"}],
               "transform":[{"name":"t","bones":["root"],"target":"root"}],
               "path":[{"name":"p","bones":["root"],"target":"s"}],
               "physics":[{"name":"ph","bone":"root"}],
               "skins":[{"name":"a","physics":["ph"],"path":["p"],"transform":["t"],"ik":["i1","ghost"]},
                        {"name":"b","ik":{}}]"#,
        ));
        use a2d_core::ir::spine::ConstraintKind::{Ik, Path, Physics, Transform};
        assert_eq!(ir.skins[1].constraints, [(Ik, 1), (Transform, 0), (Path, 0), (Physics, 0)]);
        assert!(ir.skins[2].constraints.is_empty());
        let [Degradation::MissingReference { kind, name }] = report.warnings() else { panic!("{report}") };
        assert_eq!((kind.as_str(), name.as_str()), ("skin ik constraint", "ghost"));
    }

    #[test]
    fn a_skin_list_that_holds_or_is_something_else_is_corrupt() {
        for (list, message) in [
            (r#""path":[1]"#, "`path` contains a non-string entry"),
            (r#""path":"p""#, "`path` is not a list"),
            (r#""bones":{"0":"root"}"#, "`bones` is not a list"),
        ] {
            let bytes = skeleton_42(&format!(r#""bones":[{{"name":"root"}}],"skins":[{{"name":"a",{list}}}]"#));
            let d = detect::detect(&bytes).expect("detectable");
            let err = decode(&bytes, &d, Atlas::default(), &mut LoadReport::new()).unwrap_err();
            assert!(err.to_string().contains(message), "{err}");
        }
    }

    #[test]
    fn a_skin_takes_the_first_of_two_constraints_of_a_name() {
        let (ir, _) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root"}],"physics":[{"name":"p","bone":"root"},{"name":"p","bone":"root"}],
               "skins":[{"name":"a","physics":["p"]}]"#,
        ));
        assert_eq!(ir.skins[1].constraints, [(ConstraintKind::Physics, 0)]);
    }

    #[test]
    fn a_constraints_key_that_is_no_array_does_not_refuse_the_file() {
        let (ir, report) = decode_str(&skeleton_42(r#""bones":[{"name":"root"}],"constraints":{}"#));
        assert_eq!(ir.bones.len(), 1);
        assert!(report.to_string().contains("constraints"), "{report}");
    }

    #[test]
    fn physics_data_of_the_wrong_type_is_noted() {
        for (body, at) in [
            (r#""physics":{}"#, "physics: expected an array"),
            (r#""animations":{"idle":{"physics":[]}}"#, "idle.physics: expected an object"),
            (r#""animations":{"idle":{"physics":{"":1}}}"#, "physics.: expected an object"),
            (r#""animations":{"idle":{"physics":{"":{"wind":{}}}}}"#, "physics..wind: expected an array"),
            (r#""animations":{"idle":{"physics":{"":{"reset":2}}}}"#, "physics..reset: expected an array"),
        ] {
            let (ir, report) = decode_str(&skeleton_42(&format!(r#""bones":[{{"name":"root"}}],{body}"#)));
            assert!(report.to_string().contains(at), "{body}: {report}");
            assert!(ir.physics_constraints.is_empty() && ir.animations.iter().all(|a| a.timelines.is_empty()));
        }
    }

    #[test]
    fn a_physics_constraint_on_a_missing_bone_is_reported() {
        let (ir, report) = one_bone_physics(r#"{"name":"p","bone":"ghost"},{"name":"q","bone":"root"}"#);
        assert_eq!(ir.physics_constraints.len(), 1);
        assert!(report.to_string().contains("ghost"), "{report}");
    }

    #[test]
    fn physics_constraints_are_merged_into_the_update_order() {
        let (ir, _) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root"},{"name":"a","parent":"root"}],
               "ik":[{"name":"i","bones":["a"],"target":"root","order":1}],
               "physics":[{"name":"tie","bone":"a","order":1},{"name":"first","bone":"a"}]"#,
        ));
        use a2d_core::ir::spine::ConstraintKind::{Ik, Physics};
        let order: Vec<_> = ir.constraint_order.iter().map(|s| (s.kind, s.index)).collect();
        assert_eq!(order, [(Physics, 1), (Ik, 0), (Physics, 0)]);
    }

    #[test]
    fn physics_timelines_are_read_with_their_curves() {
        use a2d_core::ir::ids::PhysicsConstraintId;
        use a2d_core::ir::spine::PhysicsProperty::*;
        let keys = r#"[{"value":0.25,"curve":[0.25,0.25,0.75,0.75]},{"time":1,"value":0.75}]"#;
        let body = r#""bones":[{"name":"root"}],"physics":[{"name":"other","bone":"root"},{"name":"p","bone":"root"}],
            "animations":{"idle":{"physics":{
              "p":{"inertia":K,"strength":K,"damping":K,"mass":K,"wind":K,"gravity":K,"mix":K,
                   "reset":[{"time":2},{}]},
              "":{"wind":[{"time":1}],"reset":[{"time":0.5}]}}}}"#
            .replace('K', keys);
        let (ir, report) = decode_str(&skeleton_42(&body));
        assert!(report.is_empty(), "{report}");
        assert_eq!(ir.animations[0].duration, 2.0);
        let mut named = Vec::new();
        for timeline in &ir.animations[0].timelines {
            match timeline {
                Timeline::Physics { constraint: Some(id), property, keys } => {
                    assert_eq!(*id, PhysicsConstraintId(1));
                    assert_eq!((keys[0].value, keys[1].value, keys[1].time), (0.25, 0.75, 1.0));
                    let third = a2d_core::math::Bezier::new(0.25, 0.0, 0.75, 1.0);
                    assert_eq!(keys[0].interp, a2d_core::Interpolation::Bezier(third));
                    named.push(*property);
                }
                Timeline::Physics { constraint: None, property, keys } => {
                    assert_eq!((*property, keys[0].time, keys[0].value), (Wind, 1.0, 0.0));
                }
                Timeline::PhysicsReset { constraint: Some(id), times } => {
                    assert_eq!((*id, times.as_slice()), (PhysicsConstraintId(1), [0.0, 2.0].as_slice()));
                }
                Timeline::PhysicsReset { constraint: None, times } => assert_eq!(times, &[0.5]),
                other => panic!("unexpected timeline {other:?}"),
            }
        }
        assert_eq!(named, [Inertia, Strength, Damping, Mass, Wind, Gravity, Mix]);
        assert_eq!(ir.animations[0].timelines.len(), 10);
    }

    #[test]
    fn a_physics_curve_that_comes_back_gets_a_key_of_its_own() {
        let (ir, report) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root"}],"physics":[{"name":"p","bone":"root"}],
               "animations":{"idle":{"physics":{"p":{"wind":[{"value":1,"curve":[0.25,3,0.75,3]},
                                                            {"time":1,"value":1}]}}}}"#,
        ));
        assert!(report.is_empty(), "{report}");
        let Timeline::Physics { keys, .. } = &ir.animations[0].timelines[0] else { panic!("physics") };
        assert_eq!(keys.len(), 3);
    }

    #[test]
    fn unknown_physics_names_are_reported_and_the_rest_is_read() {
        let (ir, report) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root"}],"physics":[{"name":"p","bone":"root"}],
               "animations":{"idle":{"physics":{
                 "ghost":{"wind":[{}]},"p":{"spin":[{}],"wind":[{}]}}}}"#,
        ));
        assert_eq!(ir.animations[0].timelines.len(), 1);
        let text = report.to_string();
        assert!(text.contains("ghost") && text.contains("`spin`"), "{text}");
    }

    #[test]
    fn unusable_physics_keys_are_reported_and_replaced() {
        // A key without a value is 0, which no mass can be.
        let (ir, report) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root"}],"physics":[{"name":"p","bone":"root"}],
               "animations":{"idle":{"physics":{"p":{
                 "mass":[{}],"strength":[{"value":-1}],"damping":[{"value":2}],"inertia":[{"value":1e39}],
                 "wind":[{"value":1e39}],"gravity":[{"value":1e39}],"mix":[{"value":1e39}]}}}}"#,
        ));
        let values: Vec<_> = ir.animations[0]
            .timelines
            .iter()
            .map(|t| match t {
                Timeline::Physics { keys, .. } => keys[0].value,
                other => panic!("unexpected timeline {other:?}"),
            })
            .collect();
        assert_eq!(values, [1.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0]);
        assert_eq!(report.to_string().matches("cannot be used").count(), 7, "{report}");
    }

    #[test]
    fn inherit_keys_are_read_and_an_unknown_mode_is_skipped() {
        use TransformInherit::*;
        let (ir, report) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root"}],
               "animations":{"idle":{"bones":{"root":{"inherit":[
                 {"time":1,"inherit":"onlyTranslation"},{"inherit":"noScale"},{"time":2},
                 {"time":3,"inherit":"sideways"},{"time":4,"inherit":"noRotationOrReflection"},
                 {"time":5,"inherit":"noScaleOrReflection"}]}}}}"#,
        ));
        let [Timeline::BoneInherit { bone: BoneId(0), keys }] = ir.animations[0].timelines.as_slice() else {
            panic!("{:?}", ir.animations[0].timelines);
        };
        let read: Vec<_> = keys.iter().map(|k| (k.time, k.inherit)).collect();
        let expected = [
            (0.0, NoScale),
            (1.0, OnlyTranslation),
            (2.0, Normal),
            (4.0, NoRotationOrReflection),
            (5.0, NoScaleOrReflection),
        ];
        assert_eq!(read, expected);
        assert!(report.to_string().contains("sideways"), "{report}");
    }

    #[test]
    fn editor_keys_are_not_reported() {
        let (_, report) = decode_str(&skeleton_42(
            r#""bones":[{"name":"root","visible":false,"icon":"x"}],
               "slots":[{"name":"s","bone":"root","visible":false}]"#,
        ));
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn spine_43_is_refused() {
        for (version, extra) in [("4.3.00-beta", ""), ("4.3.1", ""), ("4.2.22", r#","constraints":[]"#)] {
            let bytes = format!(r#"{{"skeleton":{{"spine":"{version}"}},"bones":[{{"name":"root"}}]{extra}}}"#);
            let d = detect::detect(bytes.as_bytes()).expect("detectable");
            let err = decode(bytes.as_bytes(), &d, Atlas::default(), &mut LoadReport::new()).unwrap_err();
            assert!(matches!(err, DecodeError::UnsupportedVersion { .. }), "{version}: {err}");
        }
    }

    #[test]
    fn unknown_top_level_keys_are_reported() {
        let bytes = skeleton(r#""bones":[{"name":"root"}],"futureSection":{"a":1}"#);
        let (_, report) = decode_str(&bytes);
        assert!(report.to_string().contains("futureSection"), "{report}");
    }

    #[test]
    fn malformed_json_is_a_located_corruption() {
        let bytes = br#"{"skeleton":{"spine":"3.8.99"},"bones":[}"#;
        let d = detect::detect(bytes).unwrap();
        let mut report = LoadReport::new();
        let err = decode(bytes, &d, Atlas::default(), &mut report).unwrap_err();
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
    }

    #[test]
    fn an_animation_survives_a_full_round_of_decoding() {
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],"slots":[{"name":"body","bone":"root"}],
               "animations":{"idle":{"bones":{"root":{"rotate":[{"time":0,"angle":0},{"time":1,"angle":10}]}}}}"#,
        );
        let (ir, report) = decode_str(&bytes);
        assert_eq!(ir.animations.len(), 1);
        assert_eq!(ir.animations[0].name, "idle");
        assert_eq!(ir.animations[0].duration, 1.0);
        assert!(ir.animation_by_name("idle").is_some());
        assert!(report.is_empty(), "{report}");
    }

    /// A 4.1 skeleton with one mesh whose animation body is `anim`.
    fn deform_doc(anim: &str) -> Vec<u8> {
        br#"{"skeleton":{"spine":"4.1.23"},"bones":[{"name":"root"}],"slots":[{"name":"s","bone":"root"}],
          "skins":[{"name":"default","attachments":{"s":{"m":{"type":"mesh","uvs":[0,0,1,0,1,1],
            "triangles":[0,1,2],"vertices":[0,0,1,0,1,1],"hull":3}}}}],
          "animations":{"idle":"#
            .iter()
            .copied()
            .chain(anim.bytes())
            .chain(*b"}}")
            .collect()
    }

    fn only_deform(ir: &SpineIr) -> &a2d_core::ir::spine::Timeline {
        let t = &ir.animations[0].timelines;
        let n = t.iter().filter(|t| matches!(t, a2d_core::ir::spine::Timeline::Deform { .. })).count();
        assert_eq!(n, 1, "expected exactly one deform timeline among {t:?}");
        t.iter()
            .find(|t| matches!(t, a2d_core::ir::spine::Timeline::Deform { .. }))
            .expect("counted one deform timeline")
    }

    fn deform_count(ir: &SpineIr) -> usize {
        ir.animations[0].timelines.len()
    }

    #[test]
    fn a_4_1_attachments_object_decodes_its_deform_timeline() {
        let (ir, report) = decode_str(&deform_doc(
            r#"{"attachments":{"default":{"s":{"m":{"deform":[{"time":0,"offset":2,"vertices":[1,2]},{"time":1}]}}}}}"#,
        ));
        match only_deform(&ir) {
            a2d_core::ir::spine::Timeline::Deform { slot, skin, attachment, keys } => {
                assert_eq!(ir.slots[slot.0 as usize].name, "s");
                assert_eq!(ir.skins[skin.0 as usize].name, "default");
                assert!(ir.attachment(*attachment).is_some());
                assert_eq!(keys.len(), 2);
                assert_eq!((keys[0].offset, keys[0].values.clone()), (2, vec![1.0, 2.0]));
            }
            other => panic!("expected deform, got {other:?}"),
        }
        assert!(report.is_empty(), "{report}");
    }

    fn sequence_keys(ir: &SpineIr) -> Vec<(f32, a2d_core::ir::spine::SequenceMode, u32, f32)> {
        let keys = ir.animations[0].timelines.iter().find_map(|t| match t {
            a2d_core::ir::spine::Timeline::Sequence { keys, .. } => Some(keys),
            _ => None,
        });
        keys.expect("a sequence timeline").iter().map(|k| (k.time, k.mode, k.index, k.delay)).collect()
    }

    #[test]
    fn sequence_keys_take_their_defaults_and_the_delay_before_them() {
        use a2d_core::ir::spine::SequenceMode::*;
        let (ir, report) = decode_str(&deform_doc(
            r#"{"attachments":{"default":{"s":{"m":{"sequence":[
                {},{"time":1,"mode":"once","index":1,"delay":0.5},{"time":2,"mode":"loop"},
                {"time":3,"mode":"pingpong","delay":0.25},{"time":4,"mode":"onceReverse"},
                {"time":5,"mode":"loopReverse"},{"time":6,"mode":"pingpongReverse","index":7}],
                "deform":[{"time":0,"vertices":[1,2]}]}}}}}"#,
        ));
        assert!(report.is_empty(), "{report}");
        only_deform(&ir);
        assert_eq!(ir.animations[0].duration, 6.0);
        let want = [
            (0.0, Hold, 0, 0.0),
            (1.0, Once, 1, 0.5),
            (2.0, Loop, 0, 0.5),
            (3.0, PingPong, 0, 0.25),
            (4.0, OnceReverse, 0, 0.25),
            (5.0, LoopReverse, 0, 0.25),
            (6.0, PingPongReverse, 7, 0.25),
        ];
        assert_eq!(sequence_keys(&ir), want);
    }

    #[test]
    fn an_unusable_sequence_key_is_reported() {
        let (ir, report) = decode_str(&deform_doc(
            r#"{"attachments":{"default":{"s":{"m":{"sequence":[{"mode":"sideways","index":-3}]},
                "gone":{"sequence":[{}]}}}}}"#,
        ));
        assert_eq!(sequence_keys(&ir), [(0.0, a2d_core::ir::spine::SequenceMode::Hold, 0, 0.0)]);
        let text = report.to_string();
        assert!(text.contains("unknown sequence mode \"sideways\""), "{text}");
        assert!(text.contains("-3 is before the first frame"), "{text}");
        assert!(text.contains("sequence target attachment"), "{text}");
        assert_eq!(ir.animations[0].timelines.len(), 1);
    }

    #[test]
    fn an_array_under_attachments_still_decodes_as_deform_keys() {
        let (ir, report) =
            decode_str(&deform_doc(r#"{"attachments":{"default":{"s":{"m":[{"time":0,"vertices":[1,2]}]}}}}"#));
        assert_eq!(deform_count(&ir), 1);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn deform_and_attachments_in_one_animation_are_both_read() {
        let (ir, report) = decode_str(&deform_doc(
            r#"{"deform":{"default":{"s":{"m":[{"time":0,"vertices":[1,2]}]}}},
               "attachments":{"default":{"s":{"m":{"deform":[{"time":1,"vertices":[3,4]}]}}}}}"#,
        ));
        assert_eq!(deform_count(&ir), 2);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn the_4_0_and_4_1_spellings_decode_to_the_same_deform_timeline() {
        let keys = r#"[{"time":0,"offset":2,"vertices":[1,2],"curve":[0.2,0,0.8,1]},{"time":1}]"#;
        let old = deform_doc(&format!(r#"{{"deform":{{"default":{{"s":{{"m":{keys}}}}}}}}}"#));
        let old = String::from_utf8(old).expect("utf-8").replace("4.1.23", "4.0.64").into_bytes();
        let new = deform_doc(&format!(r#"{{"attachments":{{"default":{{"s":{{"m":{{"deform":{keys}}}}}}}}}}}"#));
        let ((a, ra), (b, rb)) = (decode_str(&old), decode_str(&new));
        assert!(ra.is_empty() && rb.is_empty(), "{ra} {rb}");
        assert_eq!(only_deform(&a), only_deform(&b));
    }

    #[test]
    fn a_non_array_deform_is_noted_not_dropped_silently() {
        for body in [
            r#"{"deform":{"default":{"s":{"m":{"time":0}}}}}"#,
            r#"{"attachments":{"default":{"s":{"m":{"deform":{}}}}}}"#,
            r#"{"attachments":{"default":{"s":{"m":{"deform":null}}}}}"#,
            r#"{"attachments":{"default":{"s":{"m":{"x":1}}}}}"#,
            r#"{"attachments":{"default":[]}}"#,
        ] {
            let (ir, report) = decode_str(&deform_doc(body));
            assert_eq!(deform_count(&ir), 0, "{body}");
            assert!(!report.is_empty(), "{body} loaded silently");
        }
    }

    // --- Corruption sweeps. ---

    use a2d_core::sweep::{check_cases, sweep, sweep_text, Xorshift};
    use std::cell::Cell;

    /// A 3.x-style skeleton: object-form skins, one IK constraint, a mesh.
    fn rich_3x() -> Vec<u8> {
        skeleton(
            r#""bones":[{"name":"root"},{"name":"arm","parent":"root","x":5,"rotation":10,"length":20}],
               "slots":[{"name":"body","bone":"root","attachment":"torso","color":"ffffffff"},
                        {"name":"hand","bone":"arm","attachment":"m"}],
               "ik":[{"name":"ik1","bones":["arm"],"target":"root","mix":1}],
               "skins":{"default":{"body":{"torso":{"width":10,"height":10}},
                 "hand":{"m":{"type":"mesh","uvs":[0,0,1,0,1,1],"triangles":[0,1,2],"vertices":[0,0,1,0,1,1],"hull":3}}}},
               "events":{"hit":{"int":1}},
               "animations":{"idle":{"bones":{"arm":{"rotate":[{"time":0,"angle":0,"curve":[0.25,0,0.75,10]},{"time":1,"angle":10}],
                 "translate":[{"time":0,"x":0,"y":0},{"time":1,"x":5,"y":5}]}},
                 "slots":{"body":{"color":[{"time":0,"color":"ffffffff"},{"time":1,"color":"ff000000"}]}},
                 "events":[{"time":0.5,"name":"hit"}]}}"#,
        )
    }

    /// A 4.x-style skeleton: array-form skins, a weighted mesh, transform and
    /// IK constraints, a deform timeline and Bezier curves.
    fn rich_4x() -> Vec<u8> {
        br#"{"skeleton":{"spine":"4.1.23","hash":"abc","x":-10,"y":-20,"width":100,"height":200},
          "bones":[{"name":"root"},
                   {"name":"arm","parent":"root","x":5,"rotation":10,"length":20},
                   {"name":"hand","parent":"arm","x":20,"length":10}],
          "slots":[{"name":"body","bone":"root","attachment":"torso"},
                   {"name":"skin","bone":"arm","attachment":"wm","blend":"additive"},
                   {"name":"flat","bone":"hand","attachment":"m"}],
          "ik":[{"name":"ik1","order":0,"bones":["arm","hand"],"target":"root","mix":0.5,"bendPositive":false}],
          "transform":[{"name":"tc1","order":1,"bones":["hand"],"target":"root","rotateMix":1,"mixRotate":1,"mixX":1}],
          "skins":[{"name":"default","attachments":{
              "body":{"torso":{"width":10,"height":10,"x":1,"y":2}},
              "skin":{"wm":{"type":"mesh","uvs":[0,0,1,0,1,1],"triangles":[0,1,2],"hull":3,
                            "vertices":[2,0,1,2,0.5,1,3,4,0.5, 1,1,5,6,1, 2,0,7,8,0.25,2,9,10,0.75]}},
              "flat":{"m":{"type":"mesh","uvs":[0,0,1,0,1,1,0,1],"triangles":[0,1,2,0,2,3],
                           "vertices":[0,0,1,0,1,1,0,1],"hull":4,"edges":[0,2,2,4,4,6,6,0]}}}},
            {"name":"alt","attachments":{"body":{"torso":{"width":12,"height":12}}}}],
          "events":{"hit":{"int":1,"float":0.5,"string":"s"}},
          "animations":{"idle":{
            "bones":{"arm":{"rotate":[{"time":0,"angle":0,"curve":[0.25,0,0.75,10]},{"time":0.5,"angle":10,"curve":"stepped"},{"time":1,"angle":0}],
                            "translate":[{"time":0,"x":0,"y":0,"curve":[0.1,0.2,0.3,0.4,0.5,0.6,0.7,0.8]},{"time":1,"x":5,"y":5}],
                            "scale":[{"time":0,"x":1,"y":1},{"time":1,"x":2,"y":2}]}},
            "slots":{"body":{"color":[{"time":0,"color":"ffffffff"},{"time":1,"color":"ff000000"}],
                             "attachment":[{"time":0,"name":"torso"},{"time":0.5,"name":null}]}},
            "ik":{"ik1":[{"time":0,"mix":1},{"time":1,"mix":0,"bendPositive":true}]},
            "transform":{"tc1":[{"time":0,"mixRotate":1},{"time":1,"mixRotate":0}]},
            "attachments":{"default":{"flat":{"m":{"deform":[{"time":0,"offset":2,"vertices":[1,2,3,4],"curve":[0.2,0,0.8,1]},{"time":1}]}}}},
            "drawOrder":[{"time":0.5,"offsets":[{"slot":"body","offset":1}]}],
            "events":[{"time":0.5,"name":"hit","int":2}]}}}"#
            .to_vec()
    }

    /// Decodes `b` and tallies `[cases, reached json::decode, decoded Ok]`.
    /// "Reached" means detection passed and the bytes parsed as JSON, so the
    /// decoder's own field handling ran.
    fn tally(stats: &Cell<[usize; 3]>, b: &[u8]) {
        let mut s = stats.get();
        s[0] += 1;
        let mut report = LoadReport::new();
        let result = crate::decode_skeleton(b, Atlas::default(), &mut report);
        if detect::detect(b).is_ok() && serde_json::from_slice::<Value>(b).is_ok() {
            s[1] += 1;
        }
        if result.is_ok() {
            s[2] += 1;
        }
        stats.set(s);
    }

    const EDGE_NUMBERS: [f64; 9] = [0.0, -1.0, 1.0, 1e9, -1e9, 65535.0, 65536.0, 2147483647.0, 0.5];

    fn pointers(v: &Value, at: String, out: &mut Vec<String>) {
        out.push(at.clone());
        match v {
            Value::Array(a) => a.iter().enumerate().for_each(|(i, c)| pointers(c, format!("{at}/{i}"), out)),
            Value::Object(m) => m
                .iter()
                .for_each(|(k, c)| pointers(c, format!("{at}/{}", k.replace('~', "~0").replace('/', "~1")), out)),
            _ => {}
        }
    }

    /// One seeded structural edit at a random node of `doc`.
    fn mutate_node(doc: &mut Value, rng: &mut Xorshift) -> String {
        let mut all = Vec::new();
        pointers(doc, String::new(), &mut all);
        let at = all[rng.below(all.len())].clone();
        let Some(node) = doc.pointer_mut(&at) else { return String::new() };
        let what = match node.clone() {
            Value::Number(_) => match rng.below(3) {
                0 => {
                    let n = EDGE_NUMBERS[rng.below(EDGE_NUMBERS.len())];
                    *node = serde_json::json!(n);
                    format!("number={n}")
                }
                1 => {
                    *node = Value::String(node.to_string());
                    "number->string".into()
                }
                _ => {
                    *node = serde_json::json!([]);
                    "number->array".into()
                }
            },
            Value::String(_) => match rng.below(4) {
                0 => {
                    *node = Value::String(String::new());
                    "string=\"\"".into()
                }
                1 => {
                    *node = Value::String("zz_unknown".into());
                    "string=unknown".into()
                }
                2 => {
                    *node = serde_json::json!(1);
                    "string->number".into()
                }
                _ => {
                    *node = Value::Null;
                    "string->null".into()
                }
            },
            Value::Array(a) => match rng.below(3) {
                0 => {
                    *node = Value::Array(Vec::new());
                    "array emptied".into()
                }
                1 => {
                    let keep = rng.below(a.len() + 1);
                    *node = Value::Array(a[..keep].to_vec());
                    format!("array truncated to {keep}")
                }
                _ => {
                    *node = serde_json::json!({});
                    "array->object".into()
                }
            },
            Value::Object(m) => match rng.below(3) {
                0 if !m.is_empty() => {
                    let key = m.keys().nth(rng.below(m.len())).cloned().unwrap_or_default();
                    if let Value::Object(m) = node {
                        m.remove(&key);
                    }
                    format!("key {key} deleted")
                }
                1 => {
                    *node = Value::Object(Default::default());
                    "object emptied".into()
                }
                _ => {
                    *node = serde_json::json!([]);
                    "object->array".into()
                }
            },
            _ => {
                *node = serde_json::json!(-1);
                "scalar=-1".into()
            }
        };
        format!("{at}: {what}")
    }

    fn structural_cases(fixture: &[u8], n: usize) -> Vec<(String, Vec<u8>)> {
        let base: Value = serde_json::from_slice(fixture).expect("fixture is JSON");
        let mut rng = Xorshift(0xD1B5_4A32_D192_ED03 ^ fixture.len() as u64);
        (0..n)
            .map(|case| {
                let mut doc = base.clone();
                let edits: Vec<String> = (0..1 + rng.below(3)).map(|_| mutate_node(&mut doc, &mut rng)).collect();
                (format!("case {case}: {}", edits.join("; ")), serde_json::to_vec(&doc).expect("serialises"))
            })
            .collect()
    }

    #[test]
    fn corruption_sweep_json_never_panics() {
        for (name, bytes) in [("3.x", rich_3x()), ("4.x", rich_4x())] {
            let mut report = LoadReport::new();
            let baseline = crate::decode_skeleton(&bytes, Atlas::default(), &mut report);
            assert!(report.is_empty(), "{name}: the fixture should load cleanly: {report}");
            assert!(baseline.is_ok(), "{name}: baseline must decode: {:?}", baseline.err());

            // Raw bytes: includes the non-ASCII and truncation cases that detection refuses.
            let raw = Cell::new([0; 3]);
            sweep(&format!("spine json {name} bytes"), &bytes, |b| tally(&raw, b));
            // Printable-ASCII, JSON-flavoured edits.
            let text = Cell::new([0; 3]);
            sweep_text(&format!("spine json {name} text"), &bytes, |b| tally(&text, b));
            // Structural edits of the parsed document.
            let structural = Cell::new([0; 3]);
            check_cases(&format!("spine json {name} structural"), structural_cases(&bytes, 2000), |b| {
                tally(&structural, b)
            });
            for (mode, c) in [("bytes", raw), ("text", text), ("structural", structural.clone())] {
                let [n, reached, ok] = c.get();
                println!("json {name} {mode}: {n} cases, {reached} reached json::decode, {ok} decoded Ok");
            }
            assert!(structural.get()[1] >= 1500, "{name}: most structural cases should reach the decoder");
        }
    }

    #[test]
    fn a_repeated_object_key_is_noted_and_its_last_value_read() {
        // The 3.7 object form keys skins by name, so a repeated skin is a repeated key.
        let bytes = skeleton(
            r#""bones":[{"name":"root"}],"slots":[{"name":"body","bone":"root"}],
               "skins":{"default":{},"blue":{"body":{"shirt":{}}},"blue":{"body":{"hat":{}}}}"#,
        );
        let (ir, report) = decode_str(&bytes);
        let blue = ir.skin_by_name("blue").expect("one blue skin");
        assert!(ir.resolve_attachment(blue, SlotId(0), "hat").is_some());
        assert!(ir.resolve_attachment(blue, SlotId(0), "shirt").is_none());
        let text = report.to_string();
        assert!(text.contains("1 repeated JSON key(s) (skeleton.skins.blue)"), "{text}");
    }

    #[test]
    fn a_draw_order_that_makes_one_frame_too_big_is_refused() {
        // One mesh of 30,000 indices, and a key that puts its slot in all 40 places.
        let indices = vec!["0"; 30_000].join(",");
        let slots: Vec<String> = (0..40).map(|i| format!("{{\"name\":\"s{i}\",\"bone\":\"root\"}}")).collect();
        let moves: Vec<String> = (0..40).map(|i| format!("{{\"slot\":\"s0\",\"offset\":{i}}}")).collect();
        let bytes = skeleton(&format!(
            "\"bones\":[{{\"name\":\"root\"}}],\"slots\":[{}],\
             \"skins\":[{{\"name\":\"default\",\"attachments\":{{\"s0\":{{\"m\":{{\"type\":\"mesh\",\
             \"uvs\":[0,0,1,0,1,1],\"vertices\":[0,0,1,0,1,1],\"triangles\":[{indices}]}}}}}}}}],\
             \"animations\":{{\"a\":{{\"drawOrder\":[{{\"offsets\":[{}]}}]}}}}",
            slots.join(","),
            moves.join(",")
        ));
        let d = detect::detect(&bytes).expect("detectable");
        let err = decode(&bytes, &d, Atlas::default(), &mut LoadReport::new()).unwrap_err().to_string();
        assert!(err.contains("one frame can hold"), "{err}");
    }
}
