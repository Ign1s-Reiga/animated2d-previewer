//! Deterministic encoding of the Generic Cubism model into `model.bin`.
//!
//! Field order here *is* the format. Adding, removing or reordering a field is
//! a layout change: bump [`crate::FORMAT_VERSION`] and handle the old layout in
//! the reader, or every existing package stops loading.
//!
//! # Versions
//!
//! * Version 1: everything up to and including the per-keyform draw orders.
//!   Motions did not exist in the IR, so a version 1 model reads with none.
//! * Version 2: appends the motion table.
//! * Version 3: appends the glue table (`glues: seq`, `glue_intensities: f32 seq`).
//!   A glue is `mesh_a, mesh_b, keyform_binding, keyform_begin, keyform_count: u32`
//!   then `pairs: seq` of `vertex_a, vertex_b: u32, weight_a, weight_b: f32`.
//!   A version 2 model reads with no glue; its package validates with a note
//!   telling the user to re-import.
//! * Version 4: appends `warp_keyform_opacities: f32 seq`. A version 3 model
//!   reads with an empty track, which draws as if no warp were ever faded; its
//!   package validates with a note telling the user to re-import.
//! * Version 5: appends `physics: opt` (a `u8` 0 or 1, then the rig). A rig is
//!   `gravity, wind` (two `f32` each) then `groups: seq`. A group is
//!   `inputs: seq`, `outputs: seq`, `particles: seq`, then six `f32`: the
//!   position range's `minimum, maximum, default`, then the angle range's. An
//!   input is `source: str, component: u8, weight: f32, reflect: u8`; an output
//!   is `destination: str, particle: u32, component: u8, scale: f32,
//!   weight: f32, reflect: u8`; a particle is `mobility, delay, acceleration,
//!   radius: f32`. A component is 0 (X), 1 (Y) or 2 (angle), and a flag is 0
//!   or 1. A version 4 model reads with no physics; its package validates with
//!   a note telling the user to re-import.
//! * Version 6: appends `parameter_repeats: opt` (a marker `u8`, written 0 or 1
//!   and read as present when non-zero like every `opt`, then a `seq` of one
//!   `u8` per parameter, each 0 or 1). A version 5 model reads with no
//!   flags, so repeating parameters are inferred from its motions; its package
//!   validates with a note telling the user to re-import.
//! * Version 7: appends `default_motion: opt str` then `handovers: seq`, each
//!   `from: str, to: str, at: f32, mix: f32`, so a version 6 body is a prefix
//!   of a version 7 one. A version 6 model reads with no default and no
//!   handovers; a package of that age that has motions validates with a note
//!   telling the user to re-import. Every name must be a motion in the table,
//!   no motion has two handovers, `at` and `mix` are finite and not negative,
//!   and `at` does not pass the end of the motion it leaves.
//! * Version 8: appends `look: opt`, a rig of `blend: u8, damping: f32,
//!   rest_target: 3 x f32, center: 3 x f32, parameters: seq`, each `parameter: str, axis: u8,
//!   factor: f32`, so a version 7 body is a prefix of a version 8 one. Blend is
//!   0 (additive), 1 (multiply) or 2 (override); axis is 0 (X), 1 (Y) or 2
//!   (Z). A version 7 model reads with no rig. No re-import note is given for
//!   an older package: the rig is optional, its absence changes nothing about
//!   how the model plays by default, and an older package cannot say whether
//!   its source had one, so a note would nag on every old package. Every
//!   parameter must be one of the model's and appear once, factors and the
//!   rest target and center are finite, and damping is finite and not negative.
//! * Version 11: appends `hit_areas: seq`, each `name: str, drawable: u32,
//!   precision: u8`, so a version 10 body is a prefix of a version 11 one.
//!   Precision is 0 (bounding box) or 1 (triangles). A version 10 or older
//!   model reads with no hit areas. No re-import note is given for an older
//!   package: it cannot say whether its source had any, and a model without
//!   them simply hits nothing. Every drawable index must be one of the
//!   model's.
//! * Version 12: appends `draw_groups: seq` of groups, group 0 the root, each
//!   `objects: seq`. An object is a `u8` kind: 0 then `drawable: u32`, or 1
//!   then `group: u32, binding: u32, draw_orders: f32 seq`, so a version 11 body
//!   is a prefix of a version 12 one. A version 11 or older model reads with no
//!   groups and paints flat. The groups must pass
//!   `CubismIr::draw_group_problem`. [`crate::Package::validate`] tells an older
//!   package of a grouped model to re-import if it recorded the decoder's
//!   warning; one written before that warning existed (format 4 or earlier, and
//!   early format 5) cannot be told apart and gets no note.
//! * Version 13: appends `part_parents: seq` of `opt u32`, one per part or none
//!   at all, then one `curves: seq` per motion, in motion order, holding its
//!   part curves (laid out as other curves, with a part id as the target). A
//!   version 12 body is a prefix of a version 13 one. A version 12 or older
//!   model reads with no parents and no part curves. The parents must pass
//!   `CubismIr::part_parent_problem`.
//! * Version 14: appends `physics_fps: opt f32`, the rig's frame rate, so a
//!   version 13 body is a prefix of a version 14 one. A version 13 or older
//!   model reads with none. A rate without a rig is refused, as is one outside
//!   `1..=1000`. [`crate::Package::validate`] tells an older package to
//!   re-import if it recorded that a stated rate was not applied.
//! * Version 15: appends one `loop_gap: f32` per motion, in motion order, so a
//!   version 14 body is a prefix of a version 15 one. A version 14 or older
//!   model reads with 0, which wraps at the duration. No re-import note is
//!   given for an older package: only motions read from `motion3.json` files have
//!   a gap, the model does not say whether its own were, and the manifest's
//!   `sourceGame` is informational, not something to branch on here.
//!
//! * Version 16: appends `blend_shapes: seq`, `blend_limits: seq`, then the
//!   keyform colours of the warps, the rotations and the drawables, each a `seq`
//!   of six `f32` (multiply r, g, b, screen r, g, b) that is empty when none of
//!   them changes anything. A blend shape is a `u8` target kind (0 warp,
//!   1 rotation, 2 drawable, 3 glue, 4 draw-order group), the target or group as
//!   `u32` (for kind 4 followed by `draw_orders: f32 seq`), then `parameter:
//!   u32, keys: f32 seq, keyform_begin: u32, limits: u32 seq`. A limit is
//!   `parameter: u32` then `points: seq` of two `f32`, value and weight. A
//!   version 15 body is a prefix of a version 16 one, and a version 15 or older
//!   model reads with none of it. They must pass
//!   `CubismIr::blend_shape_problem`. [`crate::Package::validate`] tells an
//!   older package whose import warned of a newer layout to import again.
//!
//! * Version 17: appends one `split_cells: bool` per warp, in warp order, so a
//!   version 16 body is a prefix of a version 17 one. A version 16 or older
//!   model reads every warp as bilinear, and `validate` says to import again.
//!
//! * Version 18: a look parameter's axis may be 3, the product of X and Y. The
//!   layout is that of version 17. An older package cannot say whether its
//!   source would have had such a tilt, so `validate` does not note it.
//!
//! * Version 19: appends `starts_in: opt str` per handover, in handover order,
//!   so a version 18 body is a prefix of a version 19 one. It must name a motion
//!   of the model. An older package cannot say whether its source would have had
//!   such motions, so `validate` does not note it.
//!
//! * Version 20: appends `underlay: opt str`, so a version 19 body is a prefix of
//!   a version 20 one. It must name a motion of the model. An older package
//!   cannot say whether its source would have had one either.
//! * Version 25: appends `part_pose: opt` (`fade: f32`, then `groups: seq` of
//!   `seq` of `part: u32, links: u32 seq`), so a version 24 body is a prefix of
//!   a version 25 one. Every index names a part and the fade is finite and not
//!   negative.
//!
//! A motion is `name: str, duration: f32, fade_in: f32, fade_out: f32,
//! curves: seq`. A curve is `target: str, fade_in: opt f32, fade_out: opt f32,
//! keys: seq`. A key is `time, value, in_slope, out_slope: f32` followed by
//! `stepped: u8` (0 or 1). Motions are written in IR order and never sorted:
//! the order is the order a viewer lists them in. A motion's part curves are
//! not in this record; they are stored in the version 13 tail.
//!
//! Durations and fades must be finite and not negative (`-0.0` passes). A
//! curve's fade is `None` to mean "use the motion's"; there is no sentinel
//! value. Cubism's own sources spell "unset" with a negative number, so an
//! importer must map that to `None` per curve, or to the default per motion,
//! before it reaches the IR. A negative fade is refused on read.
//!
//! # Why the model is stored rather than the MOC3
//!
//! A package could have carried the MOC3 bytes untouched, which would have
//! been shorter to write and lossless. It does not, for the reason spec §9
//! gives: `model.bin` holds the normalized IR and never a raw source-format
//! object graph. Storing the decoded model means loading a package needs no
//! MOC3 decoder, so a package stays readable if the format is ever revised,
//! and a package that loads is a package whose model already parsed.
//!
//! # What is checked on read
//!
//! A package is not hostile input, but it can be stale or hand-edited, and an
//! index that points outside its table would otherwise surface much later as
//! geometry in the wrong place. Every cross-reference is range-checked here,
//! where the error can still name the field.
//!
//! A drawable's blend mode is not written. It is derived from its constant
//! flags, and storing it too would let a package hold two answers to one
//! question.

use a2d_core::ir::cubism::*;
use a2d_core::{DecodeError, Handover, Rgb};

use crate::bin_io::{Reader, Writer};

/// Writes a whole model.
pub fn write(w: &mut Writer, ir: &CubismIr) -> Result<(), DecodeError> {
    // Refuse before the first byte, so a model that cannot be read back is
    // never half written.
    for m in &ir.motions {
        validate_motion(m)?;
    }
    validate_glues(ir)?;
    validate_warp_opacities(ir)?;
    validate_draw_order_track(ir)?;
    validate_physics(ir)?;
    validate_repeats(ir)?;
    validate_handovers(ir)?;
    validate_look(ir)?;
    validate_hit_areas(ir)?;
    validate_draw_groups(ir)?;
    validate_part_parents(ir)?;
    validate_drawable_parts(ir)?;
    validate_blend_shapes(ir)?;
    validate_part_pose(ir)?;
    write_canvas(w, &ir.canvas);
    w.seq(&ir.parameters, write_parameter);
    write_ids(w, &ir.part_ids);
    write_ids(w, &ir.deformer_ids);
    write_ids(w, &ir.drawable_ids);
    write_ids(w, &ir.glue_ids);
    w.seq(&ir.drawables, write_drawable);
    w.seq(&ir.warp_deformers, write_warp);
    w.seq(&ir.rotation_deformers, write_rotation);
    w.seq(&ir.rotation_keyforms, write_rotation_keyform);
    w.seq(&ir.deformers, write_deformer);
    w.seq(&ir.parameter_bindings, write_parameter_binding);
    w.seq(&ir.keyform_bindings, write_keyform_binding);
    write_keyforms(w, &ir.keyforms);
    w.u32_seq(&ir.draw_order);
    w.f32_seq(&ir.drawable_keyform_opacities);
    w.f32_seq(&ir.drawable_keyform_draw_orders);
    // Added in format version 2. Always written, so a motion-less model still
    // carries a zero count rather than ending early.
    w.seq(&ir.motions, write_motion);
    // Added in format version 3, after the motions so that a version 2 model
    // is a prefix of a version 3 one.
    w.seq(&ir.glues, write_glue);
    w.f32_seq(&ir.glue_intensities);
    // Added in format version 4.
    w.f32_seq(&ir.warp_keyform_opacities);
    // Added in format version 5.
    w.opt(ir.physics.as_ref(), write_physics);
    // Added in format version 6.
    w.opt(ir.parameter_repeats.as_ref(), |w, flags| w.seq(flags, |w, f| w.bool(*f)));
    // Added in format version 7.
    w.opt_str(ir.default_motion.as_deref());
    w.seq(&ir.handovers, |w, h| {
        w.str(&h.from);
        w.str(&h.handover.animation);
        w.f32(h.handover.at);
        w.f32(h.handover.mix);
    });
    // Added in format version 8.
    w.opt(ir.look.as_ref(), write_look);
    // Added in format version 11.
    w.seq(&ir.hit_areas, write_hit_area);
    // Added in format version 12.
    w.seq(&ir.draw_groups, |w, g| w.seq(&g.objects, write_draw_object));
    // Added in format version 13: the part parents, then each motion's part
    // curves in motion order.
    w.seq(&ir.part_parents, |w, p| w.opt(*p, |w, v| w.u32(v)));
    for m in &ir.motions {
        w.seq(&m.part_curves, write_curve);
    }
    // Added in format version 14. Apart from the rig so that the older layout
    // stays a prefix.
    w.opt(ir.physics.as_ref().and_then(|p| p.fps), |w, v| w.f32(v));
    // Added in format version 15.
    for m in &ir.motions {
        w.f32(m.loop_gap);
    }
    // Added in format version 16.
    w.seq(&ir.blend_shapes, write_blend_shape);
    w.seq(&ir.blend_limits, write_blend_limit);
    for colors in [&ir.warp_keyform_colors, &ir.rotation_keyform_colors, &ir.drawable_keyform_colors] {
        w.seq(colors, write_color);
    }
    // Added in format version 17: one flag per warp, in warp order.
    for d in &ir.warp_deformers {
        w.bool(d.split_cells);
    }
    // Added in format version 19: one per handover, in handover order.
    for h in &ir.handovers {
        w.opt_str(h.handover.starts_in.as_deref());
    }
    // Added in format version 20.
    w.opt_str(ir.underlay.as_deref());
    // Added in format version 25.
    w.opt(ir.part_pose.as_ref(), write_part_pose);
    Ok(())
}

/// Reads a whole model and checks that its tables refer to each other.
///
/// `version` is the format version from the `model.bin` header. A version 1
/// model ends after the draw-order tracks and has no motions; version 2 adds
/// the motion table, version 3 the glue table, version 4 the warp opacities and
/// version 5 the physics rig, version 6 the repeat flags, version 7 the default
/// motion and handovers and version 8 the look rig; later additions are listed
/// in the module documentation. The layout is chosen by the header, never
/// inferred from how many bytes happen to remain.
pub fn read(r: &mut Reader<'_>, version: u32) -> Result<CubismIr, DecodeError> {
    let mut ir = CubismIr {
        canvas: read_canvas(r)?,
        parameters: r.seq("parameter", 16, read_parameter)?,
        parameter_repeats: None,
        part_ids: read_ids(r, "part id")?,
        part_parents: Vec::new(),
        deformer_ids: read_ids(r, "deformer id")?,
        drawable_ids: read_ids(r, "drawable id")?,
        glue_ids: read_ids(r, "glue id")?,
        glues: Vec::new(),
        glue_intensities: Vec::new(),
        warp_keyform_opacities: Vec::new(),
        drawables: r.seq("drawable", 32, read_drawable)?,
        warp_deformers: r.seq("warp deformer", 24, read_warp)?,
        rotation_deformers: r.seq("rotation deformer", 20, read_rotation)?,
        rotation_keyforms: r.seq("rotation keyform", 20, read_rotation_keyform)?,
        deformers: r.seq("deformer", 12, read_deformer)?,
        parameter_bindings: r.seq("parameter binding", 8, read_parameter_binding)?,
        keyform_bindings: r.seq("keyform binding", 4, read_keyform_binding)?,
        keyforms: read_keyforms(r)?,
        draw_order: r.u32_seq()?,
        draw_groups: Vec::new(),
        drawable_keyform_opacities: r.f32_seq()?,
        drawable_keyform_draw_orders: r.f32_seq()?,
        motions: Vec::new(),
        physics: None,
        default_motion: None,
        handovers: Vec::new(),
        underlay: None,
        look: None,
        hit_areas: Vec::new(),
        part_pose: None,
        blend_shapes: Vec::new(),
        blend_limits: Vec::new(),
        warp_keyform_colors: Vec::new(),
        rotation_keyform_colors: Vec::new(),
        drawable_keyform_colors: Vec::new(),
    };
    if version >= 2 {
        ir.motions = r.seq("motion", 20, read_motion)?;
    }
    if version >= 3 {
        ir.glues = r.seq("glue", 24, read_glue)?;
        ir.glue_intensities = r.f32_seq()?;
    }
    if version >= 4 {
        ir.warp_keyform_opacities = r.f32_seq()?;
    }
    if version >= 5 {
        ir.physics = r.opt(read_physics)?;
    }
    if version >= 6 {
        ir.parameter_repeats = r.opt(|r| {
            r.seq("parameter repeat flag", 1, |r| match r.u8()? {
                0 => Ok(false),
                1 => Ok(true),
                other => Err(DecodeError::corrupt(format!("a parameter repeat flag is {other}, not 0 or 1"))),
            })
        })?;
    }
    if version >= 7 {
        ir.default_motion = r.opt_str()?;
        ir.handovers = r.seq("motion handover", 16, |r| {
            Ok(MotionHandover {
                from: r.str()?,
                handover: Handover { animation: r.str()?, at: r.f32()?, mix: r.f32()?, starts_in: None },
            })
        })?;
    }
    if version >= 8 {
        ir.look = r.opt(read_look)?;
    }
    if version >= 11 {
        ir.hit_areas = r.seq("hit area", 9, read_hit_area)?;
    }
    if version >= 12 {
        ir.draw_groups = r.seq("draw-order group", 4, |r| {
            Ok(DrawOrderGroup { objects: r.seq("draw-order object", 5, read_draw_object)? })
        })?;
    }
    if version >= 13 {
        ir.part_parents = r.seq("part parent", 1, |r| r.opt(|r| r.u32()))?;
        for m in &mut ir.motions {
            m.part_curves = r.seq("part curve", 10, read_curve)?;
            validate_motion(m)?;
        }
    }
    if version >= 14 {
        if let Some(fps) = r.opt(|r| r.f32())? {
            let rig = ir.physics.as_mut().ok_or_else(|| DecodeError::corrupt("a physics frame rate without a rig"))?;
            rig.fps = Some(fps);
        }
    }
    if version >= 15 {
        for m in &mut ir.motions {
            m.loop_gap = r.f32()?;
            validate_motion(m)?;
        }
    }
    if version >= 16 {
        ir.blend_shapes = r.seq("blend shape", 21, read_blend_shape)?;
        ir.blend_limits = r.seq("blend limit", 8, |r| {
            Ok(BlendLimit { parameter: r.u32()?, points: r.seq("blend limit point", 8, |r| Ok((r.f32()?, r.f32()?)))? })
        })?;
        for colors in [&mut ir.warp_keyform_colors, &mut ir.rotation_keyform_colors, &mut ir.drawable_keyform_colors] {
            *colors = r.seq("keyform colour", 24, |r| {
                Ok(KeyformColor {
                    multiply: Rgb::new(r.f32()?, r.f32()?, r.f32()?),
                    screen: Rgb::new(r.f32()?, r.f32()?, r.f32()?),
                })
            })?;
        }
    }
    if version >= 17 {
        for d in &mut ir.warp_deformers {
            d.split_cells = read_flag(r, "warp split")?;
        }
    }
    if version >= 19 {
        for h in &mut ir.handovers {
            h.handover.starts_in = r.opt_str()?;
        }
    }
    if version >= 20 {
        ir.underlay = r.opt_str()?;
    }
    if version >= 25 {
        ir.part_pose = r.opt(|r| {
            Ok(PartPose {
                fade: r.f32()?,
                groups: r.seq("pose group", 4, |r| {
                    r.seq("pose part", 8, |r| Ok(PosePart { part: r.u32()?, links: r.u32_seq()? }))
                })?,
            })
        })?;
    }
    validate_references(&ir)?;
    validate_glues(&ir)?;
    validate_warp_opacities(&ir)?;
    validate_draw_order_track(&ir)?;
    validate_physics(&ir)?;
    validate_repeats(&ir)?;
    validate_handovers(&ir)?;
    validate_look(&ir)?;
    validate_hit_areas(&ir)?;
    validate_draw_groups(&ir)?;
    validate_part_parents(&ir)?;
    validate_blend_shapes(&ir)?;
    validate_part_pose(&ir)?;
    Ok(ir)
}

fn write_part_pose(w: &mut Writer, pose: &PartPose) {
    w.f32(pose.fade);
    w.seq(&pose.groups, |w, group| {
        w.seq(group, |w, p| {
            w.u32(p.part);
            w.u32_seq(&p.links);
        });
    });
}

/// A pose's fade must be a time and every part it names one of the model's.
fn validate_part_pose(ir: &CubismIr) -> Result<(), DecodeError> {
    let Some(pose) = &ir.part_pose else { return Ok(()) };
    if !(pose.fade.is_finite() && pose.fade >= 0.0) {
        return Err(DecodeError::corrupt(format!("a pose fade is {}, not a number of seconds", pose.fade)));
    }
    let parts = ir.part_ids.len();
    let mut named = pose.groups.iter().flatten().flat_map(|p| std::iter::once(&p.part).chain(&p.links));
    match named.find(|part| **part as usize >= parts) {
        Some(part) => Err(DecodeError::corrupt(format!("a pose names part {part}, but the model has {parts}"))),
        None => Ok(()),
    }
}

fn validate_blend_shapes(ir: &CubismIr) -> Result<(), DecodeError> {
    match ir.blend_shape_problem() {
        Some(problem) => Err(DecodeError::corrupt(format!("blend shapes: {problem}"))),
        None => Ok(()),
    }
}

fn write_blend_limit(w: &mut Writer, l: &BlendLimit) {
    w.u32(l.parameter);
    w.seq(&l.points, |w, p| {
        w.f32(p.0);
        w.f32(p.1);
    });
}

fn write_color(w: &mut Writer, c: &KeyformColor) {
    for v in [c.multiply.r, c.multiply.g, c.multiply.b, c.screen.r, c.screen.g, c.screen.b] {
        w.f32(v);
    }
}

fn write_blend_shape(w: &mut Writer, s: &BlendShape) {
    let (kind, target) = match &s.target {
        BlendTarget::Warp(i) => (0, *i),
        BlendTarget::Rotation(i) => (1, *i),
        BlendTarget::Drawable(i) => (2, *i),
        BlendTarget::Glue(i) => (3, *i),
        BlendTarget::Group { group, .. } => (4, *group),
    };
    w.u8(kind);
    w.u32(target);
    if let BlendTarget::Group { draw_orders, .. } = &s.target {
        w.f32_seq(draw_orders);
    }
    w.u32(s.parameter);
    w.f32_seq(&s.keys);
    w.u32(s.keyform_begin);
    w.u32_seq(&s.limits);
}

fn read_blend_shape(r: &mut Reader<'_>) -> Result<BlendShape, DecodeError> {
    let (kind, target) = (r.u8()?, r.u32()?);
    let target = match kind {
        0 => BlendTarget::Warp(target),
        1 => BlendTarget::Rotation(target),
        2 => BlendTarget::Drawable(target),
        3 => BlendTarget::Glue(target),
        4 => BlendTarget::Group { group: target, draw_orders: r.f32_seq()? },
        other => return Err(DecodeError::corrupt(format!("a blend target kind is {other}, not 0 to 4"))),
    };
    Ok(BlendShape { target, parameter: r.u32()?, keys: r.f32_seq()?, keyform_begin: r.u32()?, limits: r.u32_seq()? })
}

/// The default motion, the underlay and the handovers must name motions the model has, each
/// motion leaves by at most one handover, and the timings must be usable: a
/// handover that starts after its motion has ended could never fire.
///
/// Motion names are not required to be unique; a name is looked up by its
/// first match, as playback does.
fn validate_handovers(ir: &CubismIr) -> Result<(), DecodeError> {
    let motion = |name: &str| ir.motions.iter().find(|m| m.name == name);
    for (what, name) in [("default motion", &ir.default_motion), ("underlay", &ir.underlay)] {
        if let Some(name) = name.as_ref().filter(|name| motion(name).is_none()) {
            return Err(DecodeError::corrupt(format!("{what} {name:?} names no motion in the model")));
        }
    }
    for (i, h) in ir.handovers.iter().enumerate() {
        let Some(from) = motion(&h.from) else {
            return Err(DecodeError::corrupt(format!("handover from {:?} names no motion in the model", h.from)));
        };
        if motion(&h.handover.animation).is_none() {
            return Err(DecodeError::corrupt(format!(
                "handover from {:?} goes to {:?}, which names no motion in the model",
                h.from, h.handover.animation
            )));
        }
        if let Some(start) = h.handover.starts_in.as_ref().filter(|s| motion(s).is_none()) {
            return Err(DecodeError::corrupt(format!(
                "handover from {:?} starts in {start:?}, which names no motion in the model",
                h.from
            )));
        }
        if ir.handovers[..i].iter().any(|earlier| earlier.from == h.from) {
            return Err(DecodeError::corrupt(format!("motion {:?} has more than one handover", h.from)));
        }
        for (what, value) in [("at", h.handover.at), ("mix", h.handover.mix)] {
            if !is_valid_duration(value) {
                return Err(DecodeError::corrupt(format!(
                    "handover from {:?} has {what} {value}, which is not a finite non-negative time",
                    h.from
                )));
            }
        }
        if h.handover.at > from.duration {
            return Err(DecodeError::corrupt(format!(
                "handover from {:?} starts at {}s, after the motion ends at {}s",
                h.from, h.handover.at, from.duration
            )));
        }
    }
    Ok(())
}

/// The look rig, when stored, must be usable with this model's parameters; the
/// rules live on [`LookRig::problem`] so writer and reader share them.
fn validate_look(ir: &CubismIr) -> Result<(), DecodeError> {
    match ir.look.as_ref().and_then(|l| l.problem(&ir.parameters)) {
        Some(problem) => Err(DecodeError::corrupt(format!("look rig: {problem}"))),
        None => Ok(()),
    }
}

/// Every hit area must name a drawable of the model.
fn validate_hit_areas(ir: &CubismIr) -> Result<(), DecodeError> {
    for (i, area) in ir.hit_areas.iter().enumerate() {
        if area.drawable as usize >= ir.drawables.len() {
            return Err(DecodeError::corrupt(format!(
                "hit area {i} ({:?}) names drawable {}, but the model has {}",
                area.name,
                area.drawable,
                ir.drawables.len()
            )));
        }
    }
    Ok(())
}

fn write_hit_area(w: &mut Writer, a: &HitArea) {
    w.str(&a.name);
    w.u32(a.drawable);
    w.u8(match a.precision {
        HitPrecision::BoundingBox => 0,
        HitPrecision::Triangles => 1,
    });
}

fn read_hit_area(r: &mut Reader<'_>) -> Result<HitArea, DecodeError> {
    Ok(HitArea {
        name: r.str()?,
        drawable: r.u32()?,
        precision: match r.u8()? {
            0 => HitPrecision::BoundingBox,
            1 => HitPrecision::Triangles,
            other => return Err(DecodeError::corrupt(format!("a hit precision is {other}, not 0 or 1"))),
        },
    })
}

fn write_look(w: &mut Writer, l: &LookRig) {
    w.u8(match l.blend {
        LookBlend::Additive => 0,
        LookBlend::Multiply => 1,
        LookBlend::Override => 2,
    });
    w.f32(l.damping);
    w.f32(l.rest_target.0);
    w.f32(l.rest_target.1);
    w.f32(l.rest_target.2);
    w.f32(l.center.0);
    w.f32(l.center.1);
    w.f32(l.center.2);
    w.seq(&l.parameters, |w, p| {
        w.str(&p.parameter);
        w.u8(match p.axis {
            LookAxis::X => 0,
            LookAxis::Y => 1,
            LookAxis::Z => 2,
            LookAxis::Xy => 3,
        });
        w.f32(p.factor);
    });
}

fn read_look(r: &mut Reader<'_>) -> Result<LookRig, DecodeError> {
    let blend = match r.u8()? {
        0 => LookBlend::Additive,
        1 => LookBlend::Multiply,
        2 => LookBlend::Override,
        other => return Err(DecodeError::corrupt(format!("a look blend is {other}, not 0, 1 or 2"))),
    };
    Ok(LookRig {
        blend,
        damping: r.f32()?,
        rest_target: (r.f32()?, r.f32()?, r.f32()?),
        center: (r.f32()?, r.f32()?, r.f32()?),
        parameters: r.seq("look parameter", 9, |r| {
            Ok(LookParameter {
                parameter: r.str()?,
                axis: match r.u8()? {
                    0 => LookAxis::X,
                    1 => LookAxis::Y,
                    2 => LookAxis::Z,
                    3 => LookAxis::Xy,
                    other => return Err(DecodeError::corrupt(format!("a look axis is {other}, not 0 to 3"))),
                },
                factor: r.f32()?,
            })
        })?,
    })
}

/// The repeat flags, when stored, are exactly one per parameter: a short list
/// would leave some parameters with no answer, and a long one would name
/// parameters that do not exist.
fn validate_repeats(ir: &CubismIr) -> Result<(), DecodeError> {
    match &ir.parameter_repeats {
        Some(flags) if flags.len() != ir.parameters.len() => Err(DecodeError::corrupt(format!(
            "{} parameter repeat flags for {} parameters",
            flags.len(),
            ir.parameters.len()
        ))),
        _ => Ok(()),
    }
}

/// The physics rig, if any, must be usable: the one rule set lives with the IR
/// ([`Physics::problem`]) so the importer, the writer and the reader agree.
fn validate_physics(ir: &CubismIr) -> Result<(), DecodeError> {
    match ir.physics.as_ref().and_then(Physics::problem) {
        Some(problem) => Err(DecodeError::corrupt(format!("physics: {problem}"))),
        None => Ok(()),
    }
}

fn write_physics(w: &mut Writer, p: &Physics) {
    w.f32(p.gravity.0);
    w.f32(p.gravity.1);
    w.f32(p.wind.0);
    w.f32(p.wind.1);
    w.seq(&p.groups, write_physics_group);
}

fn read_physics(r: &mut Reader<'_>) -> Result<Physics, DecodeError> {
    Ok(Physics {
        gravity: (r.f32()?, r.f32()?),
        wind: (r.f32()?, r.f32()?),
        // Stored at the end of the model, since version 14.
        fps: None,
        groups: r.seq("physics group", 36, read_physics_group)?,
    })
}

fn write_component(w: &mut Writer, c: PhysicsComponent) {
    w.u8(match c {
        PhysicsComponent::X => 0,
        PhysicsComponent::Y => 1,
        PhysicsComponent::Angle => 2,
    });
}

fn read_component(r: &mut Reader<'_>) -> Result<PhysicsComponent, DecodeError> {
    match r.u8()? {
        0 => Ok(PhysicsComponent::X),
        1 => Ok(PhysicsComponent::Y),
        2 => Ok(PhysicsComponent::Angle),
        other => Err(DecodeError::corrupt(format!("physics component is {other}, not 0, 1 or 2"))),
    }
}

fn read_flag(r: &mut Reader<'_>, what: &str) -> Result<bool, DecodeError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(DecodeError::corrupt(format!("{what} flag is {other}, not 0 or 1"))),
    }
}

fn write_norm(w: &mut Writer, n: &NormRange) {
    w.f32(n.minimum);
    w.f32(n.maximum);
    w.f32(n.default);
}

fn read_norm(r: &mut Reader<'_>) -> Result<NormRange, DecodeError> {
    Ok(NormRange { minimum: r.f32()?, maximum: r.f32()?, default: r.f32()? })
}

fn write_physics_group(w: &mut Writer, g: &PhysicsGroup) {
    w.seq(&g.inputs, |w, i| {
        w.str(&i.source);
        write_component(w, i.component);
        w.f32(i.weight);
        w.bool(i.reflect);
    });
    w.seq(&g.outputs, |w, o| {
        w.str(&o.destination);
        w.u32(o.particle);
        write_component(w, o.component);
        w.f32(o.scale);
        w.f32(o.weight);
        w.bool(o.reflect);
    });
    w.seq(&g.particles, |w, p| {
        w.f32(p.mobility);
        w.f32(p.delay);
        w.f32(p.acceleration);
        w.f32(p.radius);
    });
    write_norm(w, &g.normalization.position);
    write_norm(w, &g.normalization.angle);
}

fn read_physics_group(r: &mut Reader<'_>) -> Result<PhysicsGroup, DecodeError> {
    let inputs = r.seq("physics input", 10, |r| {
        Ok(PhysicsInput {
            source: r.str()?,
            component: read_component(r)?,
            weight: r.f32()?,
            reflect: read_flag(r, "physics reflect")?,
        })
    })?;
    let outputs = r.seq("physics output", 18, |r| {
        Ok(PhysicsOutput {
            destination: r.str()?,
            particle: r.u32()?,
            component: read_component(r)?,
            scale: r.f32()?,
            weight: r.f32()?,
            reflect: read_flag(r, "physics reflect")?,
        })
    })?;
    let particles = r.seq("physics particle", 16, |r| {
        Ok(PhysicsParticle { mobility: r.f32()?, delay: r.f32()?, acceleration: r.f32()?, radius: r.f32()? })
    })?;
    let normalization = PhysicsNormalization { position: read_norm(r)?, angle: read_norm(r)? };
    Ok(PhysicsGroup { inputs, outputs, particles, normalization })
}

/// The warp opacity track is empty or holds one finite opacity per warp keyform.
/// Real sources stray outside `[0, 1]`; posing clamps the blended value.
fn validate_warp_opacities(ir: &CubismIr) -> Result<(), DecodeError> {
    if let Some(bad) = ir.rotation_keyforms.iter().map(|k| k.opacity).find(|v| !v.is_finite()) {
        return Err(DecodeError::corrupt(format!("a rotation keyform opacity of {bad} is not finite")));
    }
    let track = &ir.warp_keyform_opacities;
    if track.is_empty() {
        return Ok(());
    }
    if track.len() != ir.keyforms.warp_offsets.len() {
        return Err(DecodeError::corrupt(format!(
            "{} warp keyform opacities for {} warp keyforms",
            track.len(),
            ir.keyforms.warp_offsets.len()
        )));
    }
    if let Some(bad) = track.iter().find(|v| !v.is_finite()) {
        return Err(DecodeError::corrupt(format!("a warp keyform opacity of {bad} is not finite")));
    }
    Ok(())
}

/// The drawable draw-order track is empty or holds one finite value per
/// drawable keyform. It decides paint order, so a short track would silently
/// rest some drawables at 500 and a NaN would be rounded to a layer.
fn validate_draw_order_track(ir: &CubismIr) -> Result<(), DecodeError> {
    let track = &ir.drawable_keyform_draw_orders;
    if track.is_empty() {
        return Ok(());
    }
    if track.len() != ir.keyforms.drawable_offsets.len() {
        return Err(DecodeError::corrupt(format!(
            "{} drawable draw orders for {} drawable keyforms",
            track.len(),
            ir.keyforms.drawable_offsets.len()
        )));
    }
    if let Some(bad) = track.iter().find(|v| !v.is_finite()) {
        return Err(DecodeError::corrupt(format!("a drawable draw order of {bad} is not finite")));
    }
    Ok(())
}

fn validate_draw_groups(ir: &CubismIr) -> Result<(), DecodeError> {
    match ir.draw_group_problem() {
        Some(problem) => Err(DecodeError::corrupt(format!("draw-order groups: {problem}"))),
        None => Ok(()),
    }
}

fn validate_part_parents(ir: &CubismIr) -> Result<(), DecodeError> {
    match ir.part_parent_problem() {
        Some(problem) => Err(DecodeError::corrupt(format!("part parents: {problem}"))),
        None => Ok(()),
    }
}

fn write_draw_object(w: &mut Writer, object: &DrawOrderObject) {
    match object {
        DrawOrderObject::Drawable(i) => {
            w.u8(0);
            w.u32(*i);
        }
        DrawOrderObject::Group { group, binding, draw_orders } => {
            w.u8(1);
            w.u32(*group);
            w.u32(*binding);
            w.f32_seq(draw_orders);
        }
    }
}

fn read_draw_object(r: &mut Reader<'_>) -> Result<DrawOrderObject, DecodeError> {
    match r.u8()? {
        0 => Ok(DrawOrderObject::Drawable(r.u32()?)),
        1 => Ok(DrawOrderObject::Group { group: r.u32()?, binding: r.u32()?, draw_orders: r.f32_seq()? }),
        other => Err(DecodeError::corrupt(format!("a draw-order object kind is {other}, not 0 or 1"))),
    }
}

/// The one set of rules for glue, applied by the writer before it emits a byte
/// and by the reader after it parses the table, like [`validate_motion`].
///
/// Everything here is an index that posing would otherwise follow blindly, or
/// a number it would multiply into a vertex.
fn validate_glues(ir: &CubismIr) -> Result<(), DecodeError> {
    if !ir.glues.is_empty() && ir.glues.len() != ir.glue_ids.len() {
        return Err(DecodeError::corrupt(format!(
            "the model has {} glue ids but {} glues",
            ir.glue_ids.len(),
            ir.glues.len()
        )));
    }
    if ir.glue_intensities.iter().any(|v| !v.is_finite()) {
        return Err(DecodeError::corrupt("a glue intensity is not finite".to_string()));
    }
    for (g, glue) in ir.glues.iter().enumerate() {
        let mesh = |what: &str, index: u32| -> Result<usize, DecodeError> {
            let d = ir.drawables.get(index as usize).ok_or_else(|| {
                DecodeError::corrupt(format!("glue {g} {what} is drawable {index} of {}", ir.drawables.len()))
            })?;
            Ok(d.vertex_count())
        };
        let vertices_a = mesh("mesh A", glue.mesh_a)?;
        let vertices_b = mesh("mesh B", glue.mesh_b)?;
        for (p, pair) in glue.pairs.iter().enumerate() {
            if pair.vertex_a as usize >= vertices_a || pair.vertex_b as usize >= vertices_b {
                return Err(DecodeError::corrupt(format!(
                    "glue {g} pair {p} names vertices {} and {} of meshes with {vertices_a} and {vertices_b}",
                    pair.vertex_a, pair.vertex_b
                )));
            }
            if !(pair.weight_a.is_finite() && pair.weight_b.is_finite()) {
                return Err(DecodeError::corrupt(format!("glue {g} pair {p} has a non-finite weight")));
            }
        }
        let binding = ir.keyform_bindings.get(glue.keyform_binding as usize).ok_or_else(|| {
            DecodeError::corrupt(format!(
                "glue {g} keyform binding {} of {}",
                glue.keyform_binding,
                ir.keyform_bindings.len()
            ))
        })?;
        let mut grid = 1u64;
        for axis in &binding.axes {
            let keys = ir.parameter_bindings.get(*axis as usize).map_or(0, |b| b.keys.len() as u64);
            grid = grid.saturating_mul(keys);
        }
        if grid != glue.keyform_count as u64 {
            return Err(DecodeError::corrupt(format!(
                "glue {g} has {} keyforms but its parameters imply {grid}",
                glue.keyform_count
            )));
        }
        let end = glue.keyform_begin as u64 + glue.keyform_count as u64;
        if end > ir.glue_intensities.len() as u64 {
            return Err(DecodeError::corrupt(format!(
                "glue {g} keyforms reach {end}, past the {} intensities stored",
                ir.glue_intensities.len()
            )));
        }
    }
    Ok(())
}

fn write_glue(w: &mut Writer, g: &Glue) {
    w.u32(g.mesh_a);
    w.u32(g.mesh_b);
    w.u32(g.keyform_binding);
    w.u32(g.keyform_begin);
    w.u32(g.keyform_count);
    w.seq(&g.pairs, |w, p| {
        w.u32(p.vertex_a);
        w.u32(p.vertex_b);
        w.f32(p.weight_a);
        w.f32(p.weight_b);
    });
}

fn read_glue(r: &mut Reader<'_>) -> Result<Glue, DecodeError> {
    Ok(Glue {
        mesh_a: r.u32()?,
        mesh_b: r.u32()?,
        keyform_binding: r.u32()?,
        keyform_begin: r.u32()?,
        keyform_count: r.u32()?,
        pairs: r.seq("glue pair", 16, |r| {
            Ok(GluePair { vertex_a: r.u32()?, vertex_b: r.u32()?, weight_a: r.f32()?, weight_b: r.f32()? })
        })?,
    })
}

/// Rejects a drawable whose part does not exist, on write as well as on read.
fn validate_drawable_parts(ir: &CubismIr) -> Result<(), DecodeError> {
    for part in ir.drawables.iter().filter_map(|d| d.part) {
        if part as usize >= ir.part_ids.len() {
            return Err(DecodeError::corrupt(format!("drawable part {part} of {}", ir.part_ids.len())));
        }
    }
    Ok(())
}

/// Blending visits every keyform an element's parameters imply, at every point
/// of its mesh, and every parameter, though one with a single key implies no
/// more keyforms. All of that together must fit what is stored, or a crafted
/// package could ask for far more work than its size. In a decoded MOC3 it does:
/// each of those keyforms has its own coordinates.
fn validate_blend_work(ir: &CubismIr) -> Result<(), DecodeError> {
    let grids = ir.keyform_grids();
    let warps = ir.warp_deformers.iter().map(|w| (w.keyform_binding, w.point_count as usize));
    let drawables = ir.drawables.iter().map(|d| (d.keyform_binding, d.vertex_count()));
    let rotations = ir.rotation_deformers.iter().map(|r| (r.keyform_binding, 0));
    let glues = ir.glues.iter().map(|g| (g.keyform_binding, 0));
    let groups = ir.draw_groups.iter().flat_map(|g| &g.objects).filter_map(|o| match o {
        DrawOrderObject::Group { binding, draw_orders, .. } => Some((*binding, draw_orders.len())),
        DrawOrderObject::Drawable(_) => None,
    });
    let axes = |b: u32| ir.keyform_bindings.get(b as usize).map_or(0, |b| b.axes.len());
    let elements = warps
        .chain(drawables)
        .chain(rotations)
        .chain(glues)
        .chain(groups.clone().map(|(b, _)| (b, 0)))
        .map(|(b, p)| (grids.get(b as usize).copied(), p, axes(b)));
    // A blend shape visits one keyform per key of its target's table.
    let blended = ir.blend_shapes.iter().filter_map(|s| {
        let points = match s.target {
            BlendTarget::Warp(i) => ir.warp_deformers.get(i as usize).map_or(0, |w| w.point_count as usize),
            BlendTarget::Drawable(i) => ir.drawables.get(i as usize).map_or(0, Drawable::vertex_count),
            BlendTarget::Rotation(_) | BlendTarget::Glue(_) => 0,
            // Its differences are its own.
            BlendTarget::Group { .. } => return None,
        };
        Some((Some(s.keys.len()), points, 0))
    });
    let (mut keyforms, mut floats) = (0usize, 0usize);
    for (grid, points, axes) in elements.chain(blended) {
        let grid = grid.unwrap_or(1);
        keyforms = keyforms.saturating_add(grid.max(axes));
        floats = floats.saturating_add(grid.saturating_mul(points).saturating_mul(2));
    }
    let stored = &ir.keyforms;
    let tables = stored.warp_offsets.len() + stored.drawable_offsets.len();
    let orders: usize = groups.map(|(_, orders)| orders).sum();
    let other = ir.rotation_keyforms.len() + ir.glue_intensities.len() + orders;
    if floats > stored.positions.len() || keyforms > stored.positions.len() + tables + other {
        return Err(DecodeError::corrupt(format!(
            "the parameters imply {keyforms} keyforms with {floats} coordinates, more than the package stores"
        )));
    }
    Ok(())
}

/// Rejects indices that point outside the table they name.
fn validate_references(ir: &CubismIr) -> Result<(), DecodeError> {
    let out_of_range = |what: &str, index: usize, len: usize| DecodeError::corrupt(format!("{what} {index} of {len}"));
    validate_drawable_parts(ir)?;

    for (i, d) in ir.drawables.iter().enumerate() {
        if let Some(parent) = d.parent_deformer {
            if parent as usize >= ir.deformers.len() {
                return Err(out_of_range("drawable parent deformer", parent as usize, ir.deformers.len()));
            }
        }
        if d.keyform_binding as usize >= ir.keyform_bindings.len() {
            return Err(out_of_range(
                "drawable keyform binding",
                d.keyform_binding as usize,
                ir.keyform_bindings.len(),
            ));
        }
        for mask in &d.masks {
            if *mask as usize >= ir.drawables.len() {
                return Err(out_of_range("clipping mask", *mask as usize, ir.drawables.len()));
            }
        }
        if d.indices.len() % 3 != 0 {
            return Err(DecodeError::corrupt(format!(
                "drawable {i} has {} indices, not a whole number of triangles",
                d.indices.len()
            )));
        }
        // Every index must land inside the drawable's own vertices, which is
        // the check that stops a stale package drawing another mesh's shape.
        for index in &d.indices {
            if *index as usize >= d.uvs.len() {
                return Err(DecodeError::corrupt(format!(
                    "drawable {i} names vertex {index} of its own {}",
                    d.uvs.len()
                )));
            }
        }
    }

    for d in &ir.deformers {
        match d.kind {
            DeformerKind::Warp(w) if w as usize >= ir.warp_deformers.len() => {
                return Err(out_of_range("warp deformer", w as usize, ir.warp_deformers.len()))
            }
            DeformerKind::Rotation(x) if x as usize >= ir.rotation_deformers.len() => {
                return Err(out_of_range("rotation deformer", x as usize, ir.rotation_deformers.len()))
            }
            _ => {}
        }
    }

    if let Some(problem) = Deformer::tree_problem(&ir.deformers).or_else(|| ir.mask_problem()) {
        return Err(DecodeError::corrupt(problem));
    }
    validate_blend_work(ir)?;

    for b in &ir.parameter_bindings {
        if b.parameter as usize >= ir.parameters.len() {
            return Err(out_of_range("bound parameter", b.parameter as usize, ir.parameters.len()));
        }
    }
    for b in &ir.keyform_bindings {
        for axis in &b.axes {
            if *axis as usize >= ir.parameter_bindings.len() {
                return Err(out_of_range("binding axis", *axis as usize, ir.parameter_bindings.len()));
            }
        }
    }
    for index in &ir.draw_order {
        if *index as usize >= ir.drawables.len() {
            return Err(out_of_range(
                "draw-order object list entry naming drawable",
                *index as usize,
                ir.drawables.len(),
            ));
        }
    }
    Ok(())
}

/// Durations and fades share one rule: finite and not negative. `-0.0` passes.
fn is_valid_duration(v: f32) -> bool {
    v.is_finite() && v >= 0.0
}

/// The one set of rules for a motion, applied by the writer before it emits a
/// byte and by the reader after it parses one, so anything that writes also
/// reads and the two cannot drift apart.
///
/// Errors are `Corrupt` on both sides, matching `Manifest::to_json`'s refusal
/// of non-finite durations: the value is bad data, whichever direction it
/// travels.
fn validate_motion(m: &Motion) -> Result<(), DecodeError> {
    let length = |v: f32| !is_valid_duration(v);
    // Looping wraps at the duration plus the loop gap, so a NaN or negative one
    // would stall or spin the playhead.
    if length(m.duration) {
        return Err(DecodeError::corrupt(format!(
            "motion {:?} has duration {}, which is not a finite non-negative length",
            m.name, m.duration
        )));
    }
    for (what, value) in [("loop gap", m.loop_gap), ("fade in", m.fade_in), ("fade out", m.fade_out)] {
        if length(value) {
            return Err(DecodeError::corrupt(format!(
                "motion {:?} has {what} {value}, which is not a finite non-negative length",
                m.name
            )));
        }
    }
    for c in m.curves.iter().chain(&m.part_curves) {
        for (what, value) in [("fade in", c.fade_in), ("fade out", c.fade_out)] {
            if let Some(value) = value.filter(|v| length(*v)) {
                return Err(DecodeError::corrupt(format!(
                    "curve {:?} has {what} {value}, which is not a finite non-negative length",
                    c.target
                )));
            }
        }
        for k in &c.keys {
            for (what, value) in
                [("time", k.time), ("value", k.value), ("in slope", k.in_slope), ("out slope", k.out_slope)]
            {
                if !value.is_finite() {
                    return Err(DecodeError::corrupt(format!(
                        "curve {:?} key {what} is not finite ({value})",
                        c.target
                    )));
                }
            }
        }
        // The sampler binary-searches by time, so unsorted keys would silently
        // select the wrong segment.
        if let Some(pair) = c.keys.windows(2).find(|w| w[0].time > w[1].time) {
            return Err(DecodeError::corrupt(format!(
                "curve {:?} has key times that are not non-decreasing: {} then {}",
                c.target, pair[0].time, pair[1].time
            )));
        }
    }
    Ok(())
}

fn write_motion(w: &mut Writer, m: &Motion) {
    w.str(&m.name);
    w.f32(m.duration);
    w.f32(m.fade_in);
    w.f32(m.fade_out);
    w.seq(&m.curves, write_curve);
}

fn read_motion(r: &mut Reader<'_>) -> Result<Motion, DecodeError> {
    let m = Motion {
        name: r.str()?,
        duration: r.f32()?,
        // Stored at the end of the model, since version 15.
        loop_gap: 0.0,
        fade_in: r.f32()?,
        fade_out: r.f32()?,
        curves: r.seq("motion curve", 10, read_curve)?,
        part_curves: Vec::new(),
    };
    validate_motion(&m)?;
    Ok(m)
}

fn write_curve(w: &mut Writer, c: &MotionCurve) {
    w.str(&c.target);
    w.opt(c.fade_in, |w, v| w.f32(v));
    w.opt(c.fade_out, |w, v| w.f32(v));
    w.seq(&c.keys, write_key);
}

fn read_curve(r: &mut Reader<'_>) -> Result<MotionCurve, DecodeError> {
    Ok(MotionCurve {
        target: r.str()?,
        fade_in: r.opt(|r| r.f32())?,
        fade_out: r.opt(|r| r.f32())?,
        keys: r.seq("curve key", 17, read_key)?,
    })
}

fn write_key(w: &mut Writer, k: &CurveKey) {
    w.f32(k.time);
    w.f32(k.value);
    w.f32(k.in_slope);
    w.f32(k.out_slope);
    w.bool(k.stepped);
}

fn read_key(r: &mut Reader<'_>) -> Result<CurveKey, DecodeError> {
    Ok(CurveKey {
        time: r.f32()?,
        value: r.f32()?,
        in_slope: r.f32()?,
        out_slope: r.f32()?,
        stepped: match r.u8()? {
            0 => false,
            1 => true,
            other => return Err(DecodeError::corrupt(format!("curve key stepped flag is {other}, not 0 or 1"))),
        },
    })
}

fn write_ids(w: &mut Writer, ids: &[String]) {
    w.seq(ids, |w, id| w.str(id));
}

fn read_ids(r: &mut Reader<'_>, what: &str) -> Result<Vec<String>, DecodeError> {
    r.seq(what, 4, |r| r.str())
}

fn write_canvas(w: &mut Writer, c: &Canvas) {
    w.f32(c.pixels_per_unit);
    w.f32(c.origin.0);
    w.f32(c.origin.1);
    w.f32(c.size.0);
    w.f32(c.size.1);
}

fn read_canvas(r: &mut Reader<'_>) -> Result<Canvas, DecodeError> {
    Ok(Canvas { pixels_per_unit: r.f32()?, origin: (r.f32()?, r.f32()?), size: (r.f32()?, r.f32()?) })
}

fn write_parameter(w: &mut Writer, p: &Parameter) {
    w.str(&p.id);
    w.f32(p.minimum);
    w.f32(p.maximum);
    w.f32(p.default);
}

fn read_parameter(r: &mut Reader<'_>) -> Result<Parameter, DecodeError> {
    let p = Parameter { id: r.str()?, minimum: r.f32()?, maximum: r.f32()?, default: r.f32()? };
    if !(p.minimum <= p.default && p.default <= p.maximum) {
        return Err(DecodeError::corrupt(format!(
            "parameter {:?} defaults to {} outside {}..{}",
            p.id, p.default, p.minimum, p.maximum
        )));
    }
    Ok(p)
}

fn write_drawable(w: &mut Writer, d: &Drawable) {
    w.str(&d.id);
    w.opt(d.parent_deformer, |w, v| w.u32(v));
    w.seq(&d.uvs, |w, uv| {
        w.f32(uv.0);
        w.f32(uv.1);
    });
    w.u16_seq(&d.indices);
    w.u32(d.keyform_begin);
    w.u32(d.keyform_count);
    w.u32(d.keyform_binding);
    w.u32_seq(&d.masks);
    w.u8(d.flags);
    w.opt(d.part, |w, v| w.u32(v));
    w.u32(d.texture);
}

fn read_drawable(r: &mut Reader<'_>) -> Result<Drawable, DecodeError> {
    Ok(Drawable {
        id: r.str()?,
        parent_deformer: r.opt(|r| r.u32())?,
        uvs: r.seq("uv", 8, |r| Ok((r.f32()?, r.f32()?)))?,
        indices: r.u16_seq()?,
        keyform_begin: r.u32()?,
        keyform_count: r.u32()?,
        keyform_binding: r.u32()?,
        masks: r.u32_seq()?,
        flags: r.u8()?,
        part: r.opt(|r| r.u32())?,
        texture: r.u32()?,
    })
}

fn write_warp(w: &mut Writer, d: &WarpDeformer) {
    w.str(&d.id);
    w.u32(d.divisions.0);
    w.u32(d.divisions.1);
    w.u32(d.point_count);
    w.u32(d.keyform_begin);
    w.u32(d.keyform_count);
    w.u32(d.keyform_binding);
}

fn read_warp(r: &mut Reader<'_>) -> Result<WarpDeformer, DecodeError> {
    let d = WarpDeformer {
        id: r.str()?,
        divisions: (r.u32()?, r.u32()?),
        point_count: r.u32()?,
        keyform_begin: r.u32()?,
        keyform_count: r.u32()?,
        keyform_binding: r.u32()?,
        split_cells: false,
    };
    // The grid is a lattice, so its point count is fixed by its divisions. A
    // package disagreeing with itself here would index past the pool.
    let expected = (u64::from(d.divisions.0) + 1).saturating_mul(u64::from(d.divisions.1) + 1);
    if u64::from(d.point_count) != expected {
        return Err(DecodeError::corrupt(format!(
            "warp {:?} declares {} points for a {:?} grid, which needs {expected}",
            d.id, d.point_count, d.divisions
        )));
    }
    Ok(d)
}

fn write_rotation(w: &mut Writer, d: &RotationDeformer) {
    w.str(&d.id);
    w.u32(d.keyform_binding);
    w.u32(d.keyform_begin);
    w.u32(d.keyform_count);
    w.f32(d.base_angle);
}

fn read_rotation(r: &mut Reader<'_>) -> Result<RotationDeformer, DecodeError> {
    Ok(RotationDeformer {
        id: r.str()?,
        keyform_binding: r.u32()?,
        keyform_begin: r.u32()?,
        keyform_count: r.u32()?,
        base_angle: r.f32()?,
    })
}

fn write_rotation_keyform(w: &mut Writer, k: &RotationKeyform) {
    w.f32(k.origin.0);
    w.f32(k.origin.1);
    w.f32(k.angle);
    w.f32(k.scale);
    w.f32(k.opacity);
}

fn read_rotation_keyform(r: &mut Reader<'_>) -> Result<RotationKeyform, DecodeError> {
    Ok(RotationKeyform { origin: (r.f32()?, r.f32()?), angle: r.f32()?, scale: r.f32()?, opacity: r.f32()? })
}

fn write_deformer(w: &mut Writer, d: &Deformer) {
    w.str(&d.id);
    w.opt(d.parent, |w, v| w.u32(v));
    match d.kind {
        DeformerKind::Warp(i) => {
            w.u8(0);
            w.u32(i);
        }
        DeformerKind::Rotation(i) => {
            w.u8(1);
            w.u32(i);
        }
    }
}

fn read_deformer(r: &mut Reader<'_>) -> Result<Deformer, DecodeError> {
    let id = r.str()?;
    let parent = r.opt(|r| r.u32())?;
    let tag = r.u8()?;
    let index = r.u32()?;
    let kind = match tag {
        0 => DeformerKind::Warp(index),
        1 => DeformerKind::Rotation(index),
        other => return Err(DecodeError::corrupt(format!("deformer {id:?} has kind {other}, not 0 or 1"))),
    };
    Ok(Deformer { id, parent, kind })
}

fn write_parameter_binding(w: &mut Writer, b: &ParameterBinding) {
    w.u32(b.parameter);
    w.f32_seq(&b.keys);
}

fn read_parameter_binding(r: &mut Reader<'_>) -> Result<ParameterBinding, DecodeError> {
    let b = ParameterBinding { parameter: r.u32()?, keys: r.f32_seq()? };
    // Keys are a lookup axis, so they have to be usable as one.
    if b.keys.is_empty() {
        return Err(DecodeError::corrupt(format!("the binding of parameter {} has no keys", b.parameter)));
    }
    if b.keys.windows(2).any(|w| w[0] >= w[1] || !w[0].is_finite()) {
        return Err(DecodeError::corrupt(format!("parameter binding keys are not strictly increasing: {:?}", b.keys)));
    }
    Ok(b)
}

fn write_keyform_binding(w: &mut Writer, b: &KeyformBinding) {
    w.u32_seq(&b.axes);
}

fn read_keyform_binding(r: &mut Reader<'_>) -> Result<KeyformBinding, DecodeError> {
    Ok(KeyformBinding { axes: r.u32_seq()? })
}

fn write_keyforms(w: &mut Writer, k: &Keyforms) {
    w.f32_seq(&k.positions);
    w.u32_seq(&k.warp_offsets);
    w.u32_seq(&k.drawable_offsets);
}

fn read_keyforms(r: &mut Reader<'_>) -> Result<Keyforms, DecodeError> {
    let k = Keyforms { positions: r.f32_seq()?, warp_offsets: r.u32_seq()?, drawable_offsets: r.u32_seq()? };
    // An offset past the pool would read another keyform's coordinates, or
    // none, and only show up as geometry in the wrong place.
    for offset in k.warp_offsets.iter().chain(&k.drawable_offsets) {
        if *offset as usize > k.positions.len() {
            return Err(DecodeError::corrupt(format!(
                "keyform offset {offset} is past the {} coordinates stored",
                k.positions.len()
            )));
        }
    }
    Ok(k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{Package, PackageModel};
    use crate::testing::*;

    fn round_trip(ir: &CubismIr) -> CubismIr {
        let package = Package::from_cubism(ir.clone(), "test", "cubism-moc3-v2");
        let bytes = package.encode_model().unwrap();
        let PackageModel::Cubism(back) = Package::decode_model(&bytes).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        back
    }

    #[test]
    fn a_model_round_trips_through_model_bin() {
        let ir = model();
        assert_eq!(round_trip(&ir), ir);
    }

    #[test]
    fn encoding_is_deterministic() {
        // Golden tests compare bytes, so the same model must encode the same
        // way every time and in any process.
        let package = Package::from_cubism(model(), "test", "cubism-moc3-v2");
        assert_eq!(package.encode_model().unwrap(), package.encode_model().unwrap());
        let again = Package::from_cubism(model(), "test", "cubism-moc3-v2");
        assert_eq!(package.encode_model().unwrap(), again.encode_model().unwrap());
    }

    #[test]
    fn a_package_that_names_a_missing_table_entry_is_refused() {
        // An index past its table would otherwise surface far downstream as
        // geometry in the wrong place, or as nothing at all.
        let mut ir = model();
        ir.drawables[0].parent_deformer = Some(9);
        let bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        let err = Package::decode_model(&bytes).expect_err("an out-of-range parent should be refused");
        assert!(format!("{err}").contains("drawable parent deformer"), "{err}");
    }

    #[test]
    fn a_drawable_naming_a_vertex_it_does_not_have_is_refused() {
        let mut ir = model();
        ir.drawables[0].indices = vec![0, 1, 7];
        let bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        let err = Package::decode_model(&bytes).expect_err("an out-of-range index should be refused");
        assert!(format!("{err}").contains("vertex 7"), "{err}");
    }

    #[test]
    fn a_warp_whose_points_contradict_its_divisions_is_refused() {
        let mut ir = model();
        ir.warp_deformers[0].point_count = 7;
        let bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        let err = Package::decode_model(&bytes).expect_err("a mismatched grid should be refused");
        assert!(format!("{err}").contains("points for a"), "{err}");
    }

    #[test]
    fn a_warp_grid_the_stored_coordinates_do_not_hold_is_refused() {
        // Each product is wrong or too large in 32 bits.
        for (divisions, points) in [(65_534, 65_535 * 65_535), (65_535, 0), (65_535, u32::MAX), (u32::MAX, 0)] {
            let mut ir = model();
            ir.warp_deformers[0].divisions = (divisions, divisions);
            ir.warp_deformers[0].point_count = points;
            let bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
            assert!(Package::decode_model(&bytes).is_err(), "{divisions} divisions, {points} points");
        }
    }

    /// Changes the model, and says why its package cannot be read.
    fn refusal(change: impl Fn(&mut CubismIr)) -> String {
        let mut ir = with_glue();
        change(&mut ir);
        let bytes = Package::from_cubism(ir, "test", "x").encode_model().expect("writes");
        Package::decode_model(&bytes).expect_err("should be refused").to_string()
    }

    #[test]
    fn a_deformer_that_is_its_own_ancestor_is_refused() {
        let why = refusal(|ir| ir.deformers[0].parent = Some(1));
        assert!(why.contains("deformer 0 is its own ancestor"), "{why}");
    }

    #[test]
    fn clipping_masks_far_larger_than_the_package_are_refused() {
        let why = refusal(|ir| ir.drawables[1].masks = vec![0; MAX_MASK_GEOMETRY / 6 + 1]);
        assert!(why.contains("the clipping masks hold"), "{why}");
    }

    #[test]
    fn blending_far_more_than_the_package_stores_is_refused() {
        // Sixteen axes of two keys each, a grid of 65,536.
        let wide = |ir: &mut CubismIr| {
            ir.keyform_bindings.push(KeyformBinding { axes: vec![1; 16] });
            ir.keyform_bindings.len() as u32 - 1
        };
        type Change = fn(&mut CubismIr, u32);
        let elements: [(&str, Change); 5] = [
            ("a warp", |ir, wide| ir.warp_deformers[0].keyform_binding = wide),
            ("a drawable", |ir, wide| ir.drawables[0].keyform_binding = wide),
            ("an empty drawable", |ir, wide| {
                ir.drawables[1].masks.clear();
                ir.glues[0].pairs.clear();
                (ir.drawables[0].uvs, ir.drawables[0].indices) = (vec![], vec![]);
                ir.drawables[0].keyform_binding = wide;
            }),
            ("a rotation", |ir, wide| ir.rotation_deformers[0].keyform_binding = wide),
            ("a glue", |ir, wide| {
                ir.glues[0].keyform_binding = wide;
                ir.glues[0].keyform_count = 65_536;
                // Its own keyforms are stored; a second glue shares them.
                ir.glue_intensities = vec![1.0; 65_536];
                ir.glue_ids.push("Glue2".into());
                ir.glues.push(ir.glues[0].clone());
            }),
        ];
        for (what, change) in elements {
            let why = refusal(|ir| {
                let binding = wide(ir);
                change(ir, binding);
            });
            assert!(why.contains("more than the package stores"), "{what}: {why}");
        }
        // Parameters with one key each imply a single keyform, but every element
        // looks at them all.
        let one_key: [(&str, Change); 2] = [
            ("a rotation", |ir, long| ir.rotation_deformers[0].keyform_binding = long),
            ("a draw-order group", |ir, long| {
                let group = DrawOrderObject::Group { group: 1, binding: long, draw_orders: vec![500.0] };
                let drawables = (0..ir.drawables.len() as u32).map(DrawOrderObject::Drawable).collect();
                ir.draw_groups = vec![DrawOrderGroup { objects: vec![group] }, DrawOrderGroup { objects: drawables }];
            }),
        ];
        for (what, change) in one_key {
            let why = refusal(|ir| {
                ir.parameter_bindings.push(ParameterBinding { parameter: 0, keys: vec![0.0] });
                let axes = vec![ir.parameter_bindings.len() as u32 - 1; 65_536];
                ir.keyform_bindings.push(KeyformBinding { axes });
                let long = ir.keyform_bindings.len() as u32 - 1;
                change(ir, long);
            });
            assert!(why.contains("more than the package stores"), "one-key parameters of {what}: {why}");
        }
        // A parameter without keys would hide the sixteen from that count.
        let why = refusal(|ir| {
            ir.parameter_bindings.push(ParameterBinding { parameter: 0, keys: vec![] });
            let binding = wide(ir);
            ir.keyform_bindings[binding as usize].axes.push(2);
            ir.rotation_deformers[0].keyform_binding = binding;
        });
        assert!(why.contains("the binding of parameter 0 has no keys"), "{why}");
    }

    #[test]
    fn a_warp_two_deformers_share_is_refused() {
        let mut ir = model();
        let warp = ir.deformers.iter().find(|d| matches!(d.kind, DeformerKind::Warp(_))).expect("a warp").clone();
        ir.deformers.push(warp);
        let bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        let err = Package::decode_model(&bytes).expect_err("a shared warp should be refused");
        assert!(format!("{err}").contains("more than one deformer is Warp"), "{err}");
    }

    #[test]
    fn keys_that_do_not_increase_are_refused() {
        let mut ir = model();
        ir.parameter_bindings[0].keys = vec![0.0, 0.0, 30.0];
        let bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        let err = Package::decode_model(&bytes).expect_err("a flat key axis should be refused");
        assert!(format!("{err}").contains("strictly increasing"), "{err}");
    }

    const SENTINEL: f32 = 913.25;

    /// Encodes `ir` after `set` has put [`SENTINEL`] into the field under test,
    /// then overwrites that one value in the bytes with `bad`. The writer
    /// refuses to produce such a value, so the reader's
    /// checks are reached by patching the bytes instead.
    fn refused(set: impl FnOnce(&mut CubismIr), bad: f32) -> String {
        let mut ir = with_motions();
        set(&mut ir);
        let mut bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        let needle = SENTINEL.to_bits().to_le_bytes();
        let hits: Vec<usize> = (0..bytes.len() - 3).filter(|&i| bytes[i..i + 4] == needle).collect();
        assert_eq!(hits.len(), 1, "the sentinel must appear exactly once");
        bytes[hits[0]..hits[0] + 4].copy_from_slice(&bad.to_bits().to_le_bytes());
        let err = Package::decode_model(&bytes).expect_err("a corrupt motion should be refused");
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err:?}");
        err.to_string()
    }

    #[test]
    fn motions_round_trip_and_re_encode_to_identical_bytes() {
        let ir = with_motions();
        let first = Package::from_cubism(ir.clone(), "test", "x").encode_model().unwrap();
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(back.motions[0].name, "Walk", "motion order must be preserved");
        assert_eq!(Package::from_cubism(back, "test", "x").encode_model().unwrap(), first);
    }

    #[test]
    fn a_version_1_model_reads_with_no_motions() {
        // Generated by the version 1 writer from `model()`. It ends exactly where
        // the motion table now begins.
        let bytes = include_bytes!("../tests/fixtures/cubism_v1.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 1);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v1 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert!(ir.motions.is_empty());
        assert_eq!(ir, model());
    }

    #[test]
    fn a_version_2_model_missing_its_motion_table_is_refused() {
        // The layout comes from the header, so a version 2 header over version 1
        // bytes is truncated rather than quietly accepted.
        let mut bytes = include_bytes!("../tests/fixtures/cubism_v1.model.bin").to_vec();
        bytes[4..8].copy_from_slice(&2u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn unsorted_key_times_are_refused() {
        // The writer refuses unsorted keys too, so the last key is patched
        // below its predecessor in the bytes.
        let msg = refused(|ir| ir.motions[0].curves[0].keys[3].time = SENTINEL, 0.5);
        assert!(msg.contains("non-decreasing"), "{msg}");
    }

    #[test]
    fn a_nan_key_time_is_refused() {
        let msg = refused(|ir| ir.motions[0].curves[0].keys[3].time = SENTINEL, f32::NAN);
        assert!(msg.contains("key time"), "{msg}");
    }

    #[test]
    fn a_non_finite_key_value_is_refused() {
        let msg = refused(|ir| ir.motions[0].curves[0].keys[0].value = SENTINEL, f32::NEG_INFINITY);
        assert!(msg.contains("key value"), "{msg}");
    }

    #[test]
    fn an_infinite_slope_is_refused() {
        let msg = refused(|ir| ir.motions[0].curves[0].keys[1].out_slope = SENTINEL, f32::INFINITY);
        assert!(msg.contains("out slope"), "{msg}");
        let msg = refused(|ir| ir.motions[0].curves[0].keys[1].in_slope = SENTINEL, f32::INFINITY);
        assert!(msg.contains("in slope"), "{msg}");
    }

    #[test]
    fn a_negative_or_nan_duration_is_refused() {
        for bad in [-1.0, f32::NAN, f32::INFINITY] {
            let msg = refused(|ir| ir.motions[0].duration = SENTINEL, bad);
            assert!(msg.contains("duration"), "{msg}");
        }
    }

    #[test]
    fn a_non_finite_or_negative_fade_is_refused() {
        for bad in [f32::NAN, f32::INFINITY, -0.5] {
            let msg = refused(|ir| ir.motions[0].fade_in = SENTINEL, bad);
            assert!(msg.contains("motion") && msg.contains("fade in"), "{msg}");
            let msg = refused(|ir| ir.motions[0].fade_out = SENTINEL, bad);
            assert!(msg.contains("motion") && msg.contains("fade out"), "{msg}");
            let msg = refused(|ir| ir.motions[0].curves[0].fade_in = Some(SENTINEL), bad);
            assert!(msg.contains("curve") && msg.contains("fade in"), "{msg}");
            let msg = refused(|ir| ir.motions[0].curves[0].fade_out = Some(SENTINEL), bad);
            assert!(msg.contains("curve") && msg.contains("fade out"), "{msg}");
        }
    }

    #[test]
    fn a_negative_zero_fade_and_duration_are_accepted() {
        let mut ir = with_motions();
        ir.motions[0].fade_in = -0.0;
        ir.motions[0].duration = -0.0;
        ir.motions[0].curves[0].fade_out = Some(-0.0);
        let bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        assert!(Package::decode_model(&bytes).is_ok());
    }

    #[test]
    fn the_writer_refuses_what_the_reader_would_refuse() {
        // Release builds included: this is an error, not an assertion. Each
        // case names the field that is wrong.
        type Edit = fn(&mut CubismIr);
        let cases: [(&str, Edit); 12] = [
            ("duration", |ir| ir.motions[0].duration = -1.0),
            ("duration", |ir| ir.motions[0].duration = f32::NAN),
            ("fade in", |ir| ir.motions[0].fade_in = -0.5),
            ("fade out", |ir| ir.motions[0].fade_out = f32::INFINITY),
            ("fade in", |ir| ir.motions[0].curves[0].fade_in = Some(f32::NAN)),
            ("fade out", |ir| ir.motions[0].curves[0].fade_out = Some(-1.0)),
            ("key time", |ir| ir.motions[0].curves[0].keys[0].time = f32::NAN),
            ("key value", |ir| ir.motions[0].curves[0].keys[0].value = f32::INFINITY),
            ("in slope", |ir| ir.motions[0].curves[0].keys[1].in_slope = f32::INFINITY),
            ("out slope", |ir| ir.motions[0].curves[0].keys[1].out_slope = f32::NEG_INFINITY),
            ("non-decreasing", |ir| ir.motions[0].curves[0].keys = vec![key(1.0, 0.0), key(0.5, 0.0)]),
            ("fade out", |ir| ir.motions[1].fade_out = f32::NAN),
        ];
        for (field, edit) in cases {
            let mut ir = with_motions();
            edit(&mut ir);
            let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("the writer should refuse");
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{err:?}");
            assert!(err.to_string().contains(field), "{field}: {err}");
        }
    }

    #[test]
    fn write_to_leaves_nothing_behind_when_the_model_is_refused() {
        let mut ir = with_motions();
        ir.motions[0].fade_in = -1.0;
        let dir = std::env::temp_dir().join(format!("a2d-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(Package::from_cubism(ir, "test", "x").write_to(&dir).is_err());
        assert!(!dir.join("manifest.json").exists() && !dir.join("model.bin").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_curve_aimed_at_a_missing_parameter_is_reported_by_validate() {
        let package = Package::from_cubism(with_motions(), "test", "x");
        let text = package.validate().warnings().iter().map(|w| w.to_string()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("NoSuchParam") && text.contains("Walk"), "{text}");
        assert!(!text.contains("ParamAngleX"), "{text}");
        // And it survives a trip through model.bin.
        let bytes = package.encode_model().unwrap();
        let PackageModel::Cubism(back) = Package::decode_model(&bytes).expect("decode") else { panic!() };
        assert_eq!(back.unresolved_motion_targets().len(), 1);
    }

    #[test]
    fn an_implausible_motion_count_is_refused_before_allocating() {
        let mut bytes = v12(&model());
        // The motion count is followed by the two empty glue tables, the empty
        // warp opacity track (a count each) and the physics flag (one byte).
        let at = bytes.len() - 17 - POST_V6_TAIL;
        bytes[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let err = Package::decode_model(&bytes).expect_err("a huge count should be refused");
        assert!(err.to_string().contains("motion count"), "{err}");
    }

    #[test]
    fn truncating_or_corrupting_motion_bytes_never_panics() {
        let full = Package::from_cubism(with_motions(), "test", "x").encode_model().unwrap();
        for cut in 0..full.len() {
            let _ = Package::decode_model(&full[..cut]);
        }
        for at in 8..full.len() {
            let mut bytes = full.clone();
            bytes[at] ^= 0xff;
            let _ = Package::decode_model(&bytes);
        }
    }

    #[test]
    fn the_manifest_lists_motions_and_defaults_to_the_preferred_one() {
        let package = Package::from_cubism(with_motions(), "test", "x");
        let names: Vec<_> = package.manifest.animations.iter().map(|a| (a.name.as_str(), a.duration)).collect();
        assert_eq!(names, [("Walk", 2.5), ("Idle", 4.0)]);
        assert_eq!(package.manifest.default_animation.as_deref(), Some("Idle"));

        let mut ir = with_motions();
        ir.motions.remove(1);
        let package = Package::from_cubism(ir, "test", "x");
        assert_eq!(package.manifest.default_animation.as_deref(), Some("Walk"));
    }

    #[test]
    fn a_model_without_motions_lists_none_and_names_no_default() {
        let package = Package::from_cubism(model(), "test", "x");
        assert!(package.manifest.animations.is_empty());
        assert_eq!(package.manifest.default_animation, None);
    }

    #[test]
    fn a_keyform_offset_past_the_pool_is_refused() {
        let mut ir = model();
        ir.keyforms.drawable_offsets = vec![48, 64, 4096];
        let bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        let err = Package::decode_model(&bytes).expect_err("an offset past the pool should be refused");
        assert!(format!("{err}").contains("past the"), "{err}");
    }

    /// `with_glue()` as a version 3 writer knew it: no warp opacity track.
    fn with_glue_v3() -> CubismIr {
        let mut ir = with_glue();
        ir.warp_keyform_opacities.clear();
        ir
    }

    #[test]
    fn a_version_3_model_reads_with_an_empty_warp_opacity_track() {
        // Generated by the version 3 layout from `with_glue_v3()`: glue is kept
        // and the file ends exactly where the opacity track now begins.
        let bytes = include_bytes!("../tests/fixtures/cubism_v3.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 3);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v3 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert!(ir.warp_keyform_opacities.is_empty());
        assert_eq!(ir, with_glue_v3());
    }

    #[test]
    fn a_version_4_header_over_version_3_bytes_is_refused() {
        let mut bytes = include_bytes!("../tests/fixtures/cubism_v3.model.bin").to_vec();
        bytes[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn warp_opacities_round_trip_and_re_encode_to_identical_bytes() {
        let mut ir = with_glue();
        ir.warp_keyform_opacities[0] = 1.000_000_1;
        let first = Package::from_cubism(ir.clone(), "test", "x").encode_model().unwrap();
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back.warp_keyform_opacities, [1.000_000_1, 0.5, 0.0]);
        assert_eq!(back, ir);
        assert_eq!(Package::from_cubism(back, "test", "x").encode_model().unwrap(), first);
    }

    #[test]
    fn a_bad_warp_opacity_track_is_refused_by_the_writer_and_the_reader_alike() {
        type Damage = fn(&mut CubismIr);
        let cases: [(&str, Damage); 3] = [
            ("not finite", |ir| ir.warp_keyform_opacities[1] = f32::INFINITY),
            ("not finite", |ir| ir.warp_keyform_opacities[2] = f32::NAN),
            ("warp keyform opacities for", |ir| ir.warp_keyform_opacities.truncate(2)),
        ];
        for (what, damage) in cases {
            let mut ir = with_glue();
            damage(&mut ir);
            let err = Package::from_cubism(ir.clone(), "test", "x").encode_model().expect_err(what);
            assert!(err.to_string().contains(what), "{what}: {err}");
            // Bypass the writer's check to prove the reader holds the same line.
            let mut w = Writer::new();
            let mut good = with_glue();
            good.warp_keyform_opacities.clear();
            write(&mut w, &good).unwrap();
            let mut bytes = w.into_bytes();
            strip_v13(&mut bytes, &good);
            // Drop the repeat flag and the physics flag, then the empty opacity track before them.
            bytes.truncate(bytes.len() - POST_V6_TAIL - 2 - 4);
            let mut tail = Writer::new();
            tail.f32_seq(&ir.warp_keyform_opacities);
            bytes.extend(tail.into_bytes());
            let mut r = Reader::new(&bytes);
            let err = read(&mut r, 4).expect_err(what);
            assert!(err.to_string().contains(what), "{what}: {err}");
        }
    }

    #[test]
    fn a_non_finite_rotation_opacity_is_refused_on_write_and_on_read() {
        for bad in [f32::NAN, f32::INFINITY] {
            let mut ir = with_glue();
            ir.rotation_keyforms[1].opacity = bad;
            let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("the writer must refuse");
            assert!(err.to_string().contains("rotation keyform opacity"), "{bad}: {err}");
        }
        // Reading: write a model whose rotation opacity is a value no other
        // float in it shares, then patch those four bytes to NaN.
        let mut ir = with_glue();
        ir.rotation_keyforms[1].opacity = 0.123;
        let mut bytes = Package::from_cubism(ir, "test", "x").encode_model().unwrap();
        let needle = 0.123f32.to_le_bytes();
        let at = bytes.windows(4).position(|w| w == needle).expect("the opacity is in the file");
        bytes[at..at + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        let err = Package::decode_model(&bytes).expect_err("the reader must refuse");
        assert!(err.to_string().contains("rotation keyform opacity"), "{err}");
    }

    #[test]
    fn a_package_without_warp_opacities_says_to_re_import_only_before_format_4() {
        let notes = |ir: CubismIr, format_version: u32| {
            let mut package = Package::from_cubism(ir, "test", "x");
            package.manifest.format_version = format_version;
            package.validate().warnings().iter().map(|w| w.to_string()).collect::<Vec<_>>().join(
                "
",
            )
        };
        // Written before format 4: the track may simply not have been stored.
        assert!(notes(with_glue_v3(), 3).contains("warp opacities"));
        // A current package with an empty track came from a source with none,
        // which the import already reported; validate says nothing more.
        assert!(!notes(with_glue_v3(), crate::FORMAT_VERSION).contains("warp opacities"));
        assert!(!notes(with_glue(), 3).contains("warp opacities"));
        assert!(!notes(with_glue(), crate::FORMAT_VERSION).contains("warp opacities"));
    }

    #[test]
    fn glue_round_trips_and_re_encodes_to_identical_bytes() {
        let ir = with_glue();
        let first = Package::from_cubism(ir.clone(), "test", "x").encode_model().unwrap();
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(Package::from_cubism(back, "test", "x").encode_model().unwrap(), first);
    }

    #[test]
    fn a_version_2_model_reads_with_no_glue() {
        // Generated by the version 2 writer from `with_motions()`, so it keeps
        // its motions and ends exactly where the glue table now begins.
        let bytes = include_bytes!("../tests/fixtures/cubism_v2.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 2);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v2 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert!(ir.glues.is_empty() && ir.glue_intensities.is_empty());
        assert_eq!(ir, with_motions());
    }

    #[test]
    fn a_version_3_header_over_version_2_bytes_is_refused() {
        let mut bytes = include_bytes!("../tests/fixtures/cubism_v2.model.bin").to_vec();
        bytes[4..8].copy_from_slice(&3u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn a_package_that_names_glues_it_cannot_apply_says_to_re_import() {
        let mut ir = with_glue();
        ir.glues.clear();
        ir.glue_intensities.clear();
        let text = Package::from_cubism(ir, "test", "x")
            .validate()
            .warnings()
            .iter()
            .map(|w| w.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("re-import"), "{text}");
        let healthy = Package::from_cubism(with_glue(), "test", "x").validate();
        assert!(healthy.warnings().iter().all(|w| !w.to_string().contains("re-import")));
    }

    #[test]
    fn bad_glue_is_refused_by_the_writer_and_the_reader_alike() {
        type Edit = fn(&mut CubismIr);
        let cases: [(&str, Edit); 9] = [
            ("mesh A", |ir| ir.glues[0].mesh_a = 9),
            ("mesh B", |ir| ir.glues[0].mesh_b = 9),
            ("names vertices", |ir| ir.glues[0].pairs[0].vertex_a = 3),
            ("names vertices", |ir| ir.glues[0].pairs[1].vertex_b = 3),
            ("non-finite weight", |ir| ir.glues[0].pairs[0].weight_b = f32::NAN),
            ("keyform binding", |ir| ir.glues[0].keyform_binding = 7),
            ("its parameters imply", |ir| ir.glues[0].keyform_count = 2),
            ("past the", |ir| ir.glue_intensities.truncate(2)),
            ("not finite", |ir| ir.glue_intensities[1] = f32::INFINITY),
        ];
        for (field, edit) in cases {
            let mut ir = with_glue();
            edit(&mut ir);
            let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("the writer should refuse");
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{err:?}");
            assert!(err.to_string().contains(field), "{field}: {err}");
        }

        // And the reader, reached by patching bytes since the writer refuses.
        // The glue table holds the only run of `0, 1, 0, 0, 3`: mesh A, mesh B,
        // binding, keyform begin and keyform count.
        let good = Package::from_cubism(with_glue(), "test", "x").encode_model().unwrap();
        let needle: Vec<u8> = [0u32, 1, 0, 0, 3].iter().flat_map(|v| v.to_le_bytes()).collect();
        let at = good.windows(needle.len()).position(|w| w == needle.as_slice()).expect("glue table");
        let mut bytes = good.clone();
        bytes[at..at + 4].copy_from_slice(&9u32.to_le_bytes());
        let err = Package::decode_model(&bytes).expect_err("a dangling mesh should be refused on read");
        assert!(err.to_string().contains("mesh A"), "{err}");
    }

    #[test]
    fn validate_warns_when_the_draw_order_track_is_empty() {
        let text = |ir: CubismIr| {
            Package::from_cubism(ir, "test", "x")
                .validate()
                .warnings()
                .iter()
                .map(|w| w.to_string())
                .collect::<Vec<_>>()
                .join(
                    "
",
                )
        };
        assert!(!text(model()).contains("draw-order track"));
        let mut ir = model();
        ir.drawable_keyform_draw_orders.clear();
        let warned = text(ir);
        assert!(warned.contains("no drawable draw-order track"), "{warned}");
        let mut ir = model();
        ir.draw_order.clear();
        assert!(text(ir).contains("no draw-order object list"));
    }

    #[test]
    fn a_bad_draw_order_track_is_refused_by_the_writer_and_the_reader_alike() {
        type Edit = fn(&mut CubismIr);
        let cases: [(&str, Edit); 3] = [
            ("for 3 drawable keyforms", |ir| ir.drawable_keyform_draw_orders.truncate(2)),
            ("for 3 drawable keyforms", |ir| ir.drawable_keyform_draw_orders.push(500.0)),
            ("not finite", |ir| ir.drawable_keyform_draw_orders[2] = f32::NAN),
        ];
        for (text, edit) in cases {
            let mut ir = model();
            edit(&mut ir);
            let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("the writer should refuse");
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{err:?}");
            assert!(err.to_string().contains(text), "{text}: {err}");
        }

        // The reader: patch the valid bytes. The track is 3 floats of 500.0
        // after the opacity track; its length prefix sits just before them.
        let good = Package::from_cubism(model(), "test", "x").encode_model().unwrap();
        let run: Vec<u8> = [500.0f32; 3].iter().flat_map(|v| v.to_le_bytes()).collect();
        let at = good.windows(run.len()).position(|w| w == run.as_slice()).expect("draw order track");
        let mut nan = good.clone();
        nan[at + 4..at + 8].copy_from_slice(&f32::NAN.to_le_bytes());
        let err = Package::decode_model(&nan).expect_err("a NaN should be refused on read");
        assert!(err.to_string().contains("not finite"), "{err}");

        // A wrong length: drop the last float of the track and shorten its
        // length prefix to match, so the stream stays well formed and only the
        // keyform count disagrees.
        let mut short = good.clone();
        short.drain(at + 8..at + 12);
        short[at - 4..at].copy_from_slice(&2u32.to_le_bytes());
        let err = Package::decode_model(&short).expect_err("a short track should be refused on read");
        assert!(err.to_string().contains("2 drawable draw orders for 3"), "{err}");
    }

    #[test]
    fn truncating_or_corrupting_glue_bytes_never_panics() {
        let full = Package::from_cubism(with_glue(), "test", "x").encode_model().unwrap();
        for cut in 0..full.len() {
            let _ = Package::decode_model(&full[..cut]);
        }
        for at in 8..full.len() {
            let mut bytes = full.clone();
            bytes[at] ^= 0xff;
            let _ = Package::decode_model(&bytes);
        }
    }

    /// Bytes versions 7, 8, 11 and 12 add after a version 6 model when it has no
    /// default motion, no handovers, no look rig, no hit areas and no groups:
    /// the absent marker and an empty handover count, the absent look marker,
    /// then the empty 4-byte hit area and draw-order group counts.
    const POST_V6_TAIL: usize = 1 + 4 + 1 + 4 + 4;

    /// The version 16 tail of a model with no blend shapes and no colours:
    /// five empty sequences.
    const V16_TAIL: [u8; 20] = [0; 20];

    /// What versions 16, 17, 19, 20 and 25 add after a model with no blend shapes, no
    /// colours, no split warps, no handover that says where it starts, no underlay
    /// and no pose.
    fn after_v15(ir: &CubismIr) -> Vec<u8> {
        [&V16_TAIL[..], &vec![0; ir.warp_deformers.len() + ir.handovers.len() + 2]].concat()
    }

    /// Removes the version 25, 20, 19, 17 and 16 tails, then the version 15 tail of a model
    /// with no loop gaps.
    fn strip_v15(bytes: &mut Vec<u8>, ir: &CubismIr) {
        assert!(bytes.ends_with(&after_v15(ir)), "the later tails of a model with none");
        bytes.truncate(bytes.len() - after_v15(ir).len());
        let at = bytes.len() - 4 * ir.motions.len();
        assert!(bytes[at..].iter().all(|b| *b == 0), "the version 15 tail of a model with none");
        bytes.truncate(at);
    }

    /// Removes the version 15 tail, then the version 14 tail of a model with no
    /// physics frame rate.
    fn strip_v14(bytes: &mut Vec<u8>, ir: &CubismIr) {
        strip_v15(bytes, ir);
        assert_eq!(bytes.pop(), Some(0), "the absent frame rate marker");
    }

    /// Removes the version 14 tail, then the version 13 tail of a model with no
    /// part parents and no part curves: an empty parent count, then an empty
    /// curve count per motion.
    fn strip_v13(bytes: &mut Vec<u8>, ir: &CubismIr) {
        strip_v14(bytes, ir);
        let at = bytes.len() - 4 - 4 * ir.motions.len();
        assert!(bytes[at..].iter().all(|b| *b == 0), "the version 13 tail of a model with none");
        bytes.truncate(at);
    }

    /// The model as a version 12 writer wrote it.
    fn v12(ir: &CubismIr) -> Vec<u8> {
        let mut bytes = encode(ir);
        strip_v13(&mut bytes, ir);
        bytes[4..8].copy_from_slice(&12u32.to_le_bytes());
        bytes
    }

    /// Removes the version 7, 8, 11 and 12 tails of a model with neither default nor handovers.
    fn strip_v7_tail(bytes: &mut Vec<u8>) {
        let at = bytes.len() - POST_V6_TAIL;
        assert_eq!(&bytes[at..], &[0u8; POST_V6_TAIL], "the version 7 tail of a model with none");
        bytes.truncate(at);
    }

    #[test]
    fn a_version_4_model_reads_with_no_physics() {
        // Generated by the version 4 layout from `with_glue()`: it ends exactly
        // where the physics flag now begins.
        let bytes = include_bytes!("../tests/fixtures/cubism_v4.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 4);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v4 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert!(ir.physics.is_none());
        assert_eq!(ir, with_glue());
    }

    #[test]
    fn a_version_5_header_over_version_4_bytes_is_refused() {
        let mut bytes = include_bytes!("../tests/fixtures/cubism_v4.model.bin").to_vec();
        bytes[4..8].copy_from_slice(&5u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn the_current_writer_without_repeat_flags_is_the_version_5_layout_plus_one_zero_byte() {
        let v5 = include_bytes!("../tests/fixtures/cubism_v5.model.bin");
        let mut now = v12(&with_physics());
        strip_v7_tail(&mut now);
        assert_eq!(&now[8..now.len() - 1], &v5[8..]);
        assert_eq!(now[now.len() - 1], 0);
    }

    #[test]
    fn a_version_5_model_reads_with_no_repeat_flags_and_its_physics_intact() {
        // Generated by the version 5 writer from `with_physics()`.
        let bytes = include_bytes!("../tests/fixtures/cubism_v5.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 5);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v5 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir.parameter_repeats, None);
        assert!(ir.physics.is_some());
        assert_eq!(ir, with_physics());
    }

    #[test]
    fn a_version_6_header_over_version_5_bytes_is_refused() {
        let mut bytes = include_bytes!("../tests/fixtures/cubism_v5.model.bin").to_vec();
        bytes[4..8].copy_from_slice(&6u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn repeat_flags_round_trip_and_re_encode_to_identical_bytes() {
        for flags in [None, Some(vec![false, false]), Some(vec![true, false]), Some(vec![false, true])] {
            let mut ir = with_physics();
            ir.parameter_repeats = flags.clone();
            let first = Package::from_cubism(ir.clone(), "test", "x").encode_model().unwrap();
            let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
                panic!("a Cubism package must decode as one")
            };
            assert_eq!(back.parameter_repeats, flags);
            assert_eq!(back, ir);
            assert_eq!(Package::from_cubism(back, "test", "x").encode_model().unwrap(), first);
        }
    }

    #[test]
    fn repeat_flags_of_the_wrong_length_are_refused_by_the_writer_and_the_reader_alike() {
        for flags in [vec![true], vec![true, false, false], vec![]] {
            let mut ir = with_physics();
            ir.parameter_repeats = Some(flags);
            let err = Package::from_cubism(ir.clone(), "test", "x").encode_model().expect_err("wrong length");
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{err:?}");
            assert!(err.to_string().contains("parameter repeat flags for 2 parameters"), "{err}");

            // Bypass the writer's check to prove the reader holds the same line.
            let mut good = with_physics();
            good.parameter_repeats = Some(vec![false, false]);
            let mut w = Writer::new();
            write(&mut w, &good).unwrap();
            let mut bytes = w.into_bytes();
            strip_v13(&mut bytes, &good);
            // Drop the flag sequence (opt byte, count, two flags) and put the bad one back.
            bytes.truncate(bytes.len() - POST_V6_TAIL - (1 + 4 + 2));
            let mut tail = Writer::new();
            tail.opt(ir.parameter_repeats.as_ref(), |w, f| w.seq(f, |w, f| w.bool(*f)));
            bytes.extend(tail.into_bytes());
            let err = read(&mut Reader::new(&bytes), 6).expect_err("wrong length");
            assert!(err.to_string().contains("parameter repeat flags for 2 parameters"), "{err}");
        }
    }

    #[test]
    fn a_repeat_flag_byte_other_than_zero_or_one_is_refused_on_read() {
        let mut ir = with_physics();
        ir.parameter_repeats = Some(vec![true, false]);
        let mut w = Writer::new();
        write(&mut w, &ir).unwrap();
        let mut bytes = w.into_bytes();
        strip_v13(&mut bytes, &ir);
        let n = bytes.len();
        bytes[n - POST_V6_TAIL - 2] = 2;
        let err = read(&mut Reader::new(&bytes), 6).expect_err("a flag of 2");
        assert!(err.to_string().contains("repeat flag is 2"), "{err}");
    }

    #[test]
    fn an_older_package_without_repeat_flags_says_to_re_import_and_a_current_one_does_not() {
        let notes = |package: Package| {
            package.validate().warnings().iter().map(|w| w.to_string()).collect::<Vec<_>>().join("\n")
        };
        let mut old = Package::from_cubism(with_glue(), "test", "x");
        old.manifest.format_version = 5;
        assert!(notes(old).contains("predates stored repeat flags"));
        let mut flagged = with_glue();
        flagged.parameter_repeats = Some(vec![false, false]);
        assert!(!notes(Package::from_cubism(flagged, "test", "x")).contains("repeat flags"));
        // A current package with none stored is a source that carried none: no nag.
        assert!(!notes(Package::from_cubism(with_glue(), "test", "x")).contains("predates"));
    }

    #[test]
    fn physics_round_trips_and_re_encodes_to_identical_bytes() {
        let ir = with_physics();
        let first = Package::from_cubism(ir.clone(), "test", "x").encode_model().unwrap();
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back.physics, ir.physics);
        assert_eq!(back, ir);
        assert_eq!(Package::from_cubism(back, "test", "x").encode_model().unwrap(), first);
    }

    #[test]
    fn bad_physics_is_refused_by_the_writer_and_the_reader_alike() {
        type Damage = fn(&mut Physics);
        let cases: [(&str, Damage); 10] = [
            ("not finite", |p| p.gravity.1 = f32::NAN),
            ("not finite", |p| p.wind.0 = f32::INFINITY),
            ("input weight 100.5 is outside", |p| p.groups[0].inputs[0].weight = 100.5),
            ("input weight -1 is outside", |p| p.groups[0].inputs[1].weight = -1.0),
            ("output weight NaN is outside", |p| p.groups[0].outputs[0].weight = f32::NAN),
            ("output scale is not finite", |p| p.groups[0].outputs[1].scale = f32::INFINITY),
            ("reads particle 3 of a chain of 3", |p| p.groups[0].outputs[1].particle = 3),
            ("reads particle 0", |p| p.groups[0].outputs[0].particle = 0),
            ("radius -2 is negative", |p| p.groups[0].particles[1].radius = -2.0),
            ("minimum 5 above maximum -5", |p| {
                p.groups[0].normalization.angle = NormRange { minimum: 5.0, maximum: -5.0, default: 0.0 }
            }),
        ];
        for (what, damage) in cases {
            let mut ir = with_physics();
            damage(ir.physics.as_mut().unwrap());
            let err = Package::from_cubism(ir.clone(), "test", "x").encode_model().expect_err(what);
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{err:?}");
            assert!(err.to_string().contains(what), "{what}: {err}");

            // Bypass the writer's check to prove the reader holds the same line.
            let mut w = Writer::new();
            let mut good = with_physics();
            good.physics = None;
            write(&mut w, &good).unwrap();
            let mut bytes = w.into_bytes();
            strip_v13(&mut bytes, &good);
            // The physics flag and the repeat flag after it.
            bytes.truncate(bytes.len() - POST_V6_TAIL - 2);
            let mut tail = Writer::new();
            tail.opt(ir.physics.as_ref(), write_physics);
            bytes.extend(tail.into_bytes());
            let err = read(&mut Reader::new(&bytes), 5).expect_err(what);
            assert!(err.to_string().contains(what), "{what}: {err}");
        }
    }

    #[test]
    fn a_physics_component_or_flag_outside_its_range_is_refused_on_read() {
        let mut w = Writer::new();
        write_physics(&mut w, with_physics().physics.as_ref().unwrap());
        let good = w.into_bytes();
        // The first input's string is followed by its component, a weight and a flag.
        let name = b"ParamAngleX";
        let at = good.windows(name.len()).position(|w| w == name).expect("the input id") + name.len();
        for (what, offset, value, message) in
            [("component", 0, 3u8, "component is 3"), ("reflect flag", 1 + 4, 2u8, "flag is 2")]
        {
            let mut bytes = good.clone();
            bytes[at + offset] = value;
            let err = read_physics(&mut Reader::new(&bytes)).expect_err(what);
            assert!(err.to_string().contains(message), "{what}: {err}");
        }
    }

    #[test]
    fn an_implausible_physics_count_is_refused_before_allocating() {
        let mut w = Writer::new();
        write_physics(&mut w, with_physics().physics.as_ref().unwrap());
        let mut bytes = w.into_bytes();
        // The group count follows gravity and wind: four floats.
        bytes[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        let err = read_physics(&mut Reader::new(&bytes)).expect_err("a huge count should be refused");
        assert!(err.to_string().contains("physics group count"), "{err}");
    }

    #[test]
    fn truncating_or_corrupting_physics_bytes_never_panics() {
        let full = Package::from_cubism(with_physics(), "test", "x").encode_model().unwrap();
        for cut in 0..full.len() {
            let _ = Package::decode_model(&full[..cut]);
        }
        for at in 8..full.len() {
            let mut bytes = full.clone();
            bytes[at] ^= 0xff;
            let _ = Package::decode_model(&bytes);
        }
    }

    #[test]
    fn an_older_package_without_physics_says_to_re_import_and_a_current_one_does_not() {
        let notes = |package: Package| {
            package.validate().warnings().iter().map(|w| w.to_string()).collect::<Vec<_>>().join("\n")
        };
        let mut old = Package::from_cubism(with_glue(), "test", "x");
        old.manifest.format_version = 4;
        assert!(notes(old).contains("predates stored physics"));
        assert!(!notes(Package::from_cubism(with_glue(), "test", "x")).contains("physics"));
        assert!(!notes(Package::from_cubism(with_physics(), "test", "x")).contains("predates"));
    }

    #[test]
    fn physics_ids_naming_no_parameter_are_reported_by_validate_and_survive_a_round_trip() {
        let mut ir = with_physics();
        ir.physics.as_mut().unwrap().groups[0].inputs[0].source = "ParamNoSuchInput".into();
        ir.physics.as_mut().unwrap().groups[0].outputs[1].destination = "ParamNoSuchOutput".into();
        let package = Package::from_cubism(ir, "test", "x");
        let text = package.validate().warnings().iter().map(|w| w.to_string()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("ParamNoSuchInput") && text.contains("read by physics group 0"), "{text}");
        assert!(text.contains("ParamNoSuchOutput") && text.contains("written by physics group 0"), "{text}");
        assert!(!text.contains("\"ParamAngleX\""), "{text}");

        let bytes = package.encode_model().unwrap();
        let PackageModel::Cubism(back) = Package::decode_model(&bytes).expect("decode") else { panic!() };
        assert_eq!(back.unresolved_physics_targets().len(), 2);
    }

    /// Writes the committed version 5 fixture. Run with `--ignored` and
    /// `UPDATE_GOLDEN=1` to regenerate it; nothing else touches the file.
    #[test]
    #[ignore = "regenerates tests/fixtures/cubism_v5.model.bin; needs UPDATE_GOLDEN=1"]
    fn regenerate_the_version_5_fixture() {
        // The fixture is frozen: it stands for what a version 5 writer wrote,
        // which is the current layout without its final repeat-flag byte.
        if std::env::var_os("UPDATE_GOLDEN").is_none() {
            return;
        }
        let mut bytes = v12(&with_physics());
        strip_v7_tail(&mut bytes);
        assert_eq!(bytes.pop(), Some(0), "the repeat-flag marker of a model with none");
        bytes[4..8].copy_from_slice(&5u32.to_le_bytes());
        let PackageModel::Cubism(ir) = Package::decode_model(&bytes).expect("the v5 bytes must decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir, with_physics(), "the regenerated v5 fixture must read back as the model it stands for");
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/cubism_v5.model.bin"), bytes).unwrap();
    }

    /// Writes the committed version 4 fixture. Run with `--ignored` and
    /// `UPDATE_GOLDEN=1` to regenerate it; nothing else touches the file.
    #[test]
    #[ignore = "regenerates tests/fixtures/cubism_v4.model.bin; needs UPDATE_GOLDEN=1"]
    fn regenerate_the_version_4_fixture() {
        // The fixture is frozen: it stands for what a version 4 writer wrote.
        if std::env::var_os("UPDATE_GOLDEN").is_none() {
            return;
        }
        let mut bytes = v12(&with_glue());
        // A version 12 body ends [physics 0][repeat flags 0]; a version 4 body ends before both.
        strip_v7_tail(&mut bytes);
        assert_eq!(bytes.pop(), Some(0), "the repeat-flag marker of a model with none");
        assert_eq!(bytes.pop(), Some(0), "the physics flag of a model with none");
        bytes[4..8].copy_from_slice(&4u32.to_le_bytes());
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/cubism_v4.model.bin"), bytes).unwrap();
    }

    // ---- Version 7: default motion and handovers ----

    fn encode(ir: &CubismIr) -> Vec<u8> {
        Package::from_cubism(ir.clone(), "test", "x").encode_model().unwrap()
    }

    /// The model's bytes with the version 7 tail replaced by `default` and `handovers`
    /// written as raw fields, bypassing the writer's checks.
    fn with_raw_tail(default: Option<&str>, handovers: &[(&str, &str, f32, f32)]) -> Vec<u8> {
        let mut w = Writer::new();
        write(&mut w, &with_motions()).unwrap();
        let mut bytes = w.into_bytes();
        strip_v13(&mut bytes, &with_motions());
        strip_v7_tail(&mut bytes);
        let mut tail = Writer::new();
        tail.opt_str(default);
        tail.seq(handovers, |w, (from, to, at, mix)| {
            w.str(from);
            w.str(to);
            w.f32(*at);
            w.f32(*mix);
        });
        tail.u8(0);
        bytes.extend(tail.into_bytes());
        bytes
    }

    #[test]
    fn a_version_6_model_reads_with_no_default_motion_and_no_handovers() {
        // Generated by the version 6 writer from `with_physics()`.
        let bytes = include_bytes!("../tests/fixtures/cubism_v6.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 6);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v6 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir.default_motion, None);
        assert!(ir.handovers.is_empty());
        assert_eq!(ir, with_physics());
    }

    #[test]
    fn the_current_writer_without_a_default_or_handovers_is_the_version_6_layout_plus_six_zero_bytes() {
        let v6 = include_bytes!("../tests/fixtures/cubism_v6.model.bin");
        let now = v12(&with_physics());
        assert_eq!(&now[8..now.len() - POST_V6_TAIL], &v6[8..]);
        assert_eq!(&now[now.len() - POST_V6_TAIL..], &[0u8; POST_V6_TAIL]);
    }

    #[test]
    fn a_version_7_header_over_version_6_bytes_is_refused() {
        let mut bytes = include_bytes!("../tests/fixtures/cubism_v6.model.bin").to_vec();
        bytes[4..8].copy_from_slice(&7u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn a_header_newer_than_the_current_version_is_refused_rather_than_misread() {
        let mut bytes = encode(&with_handovers());
        bytes[4..8].copy_from_slice(&(crate::FORMAT_VERSION + 1).to_le_bytes());
        let err = Package::decode_model(&bytes).expect_err("too new");
        assert!(err.to_string().contains("newer"), "{err}");
    }

    #[test]
    fn a_default_motion_and_handovers_round_trip_and_re_encode_to_identical_bytes() {
        let mut two = with_handovers();
        two.handovers.push(handover("Idle", "Walk", 0.0, 0.0));
        let mut only_default = with_motions();
        only_default.default_motion = Some("Walk".into());
        let mut only_handover = with_motions();
        only_handover.handovers = vec![handover("Idle", "Walk", 4.0, 0.125)];
        for ir in [with_motions(), with_handovers(), two, only_default, only_handover] {
            let first = encode(&ir);
            let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
                panic!("a Cubism package must decode as one")
            };
            assert_eq!(back, ir);
            assert_eq!(encode(&back), first);
        }
    }

    #[test]
    fn the_version_7_layout_is_the_default_then_each_handover_as_from_to_at_mix() {
        let bytes = v12(&with_handovers());
        let mut tail = Writer::new();
        tail.opt_str(Some("Idle"));
        tail.u32(1);
        tail.str("Walk");
        tail.str("Idle");
        tail.f32(2.25);
        tail.f32(0.5);
        let tail = tail.into_bytes();
        let end = bytes.len() - 1 - 8; // the absent look marker and the empty hit area and group counts
        assert_eq!(&bytes[end - tail.len()..end], &tail[..]);
    }

    #[test]
    fn bad_default_or_handovers_are_refused_by_the_writer_and_the_reader_alike() {
        type Edit = fn(&mut CubismIr);
        type Raw = (Option<&'static str>, Vec<(&'static str, &'static str, f32, f32)>);
        let cases: Vec<(&str, Edit, Raw)> = vec![
            (
                "default motion \"Run\" names no motion",
                |ir| ir.default_motion = Some("Run".into()),
                (Some("Run"), vec![]),
            ),
            (
                "handover from \"Run\" names no motion",
                |ir| ir.handovers = vec![handover("Run", "Idle", 0.0, 0.0)],
                (None, vec![("Run", "Idle", 0.0, 0.0)]),
            ),
            (
                "goes to \"Run\", which names no motion",
                |ir| ir.handovers = vec![handover("Walk", "Run", 0.0, 0.0)],
                (None, vec![("Walk", "Run", 0.0, 0.0)]),
            ),
            (
                "motion \"Walk\" has more than one handover",
                |ir| ir.handovers = vec![handover("Walk", "Idle", 0.0, 0.0), handover("Walk", "Idle", 1.0, 0.0)],
                (None, vec![("Walk", "Idle", 0.0, 0.0), ("Walk", "Idle", 1.0, 0.0)]),
            ),
            (
                "has at NaN",
                |ir| ir.handovers = vec![handover("Walk", "Idle", f32::NAN, 0.0)],
                (None, vec![("Walk", "Idle", f32::NAN, 0.0)]),
            ),
            (
                "has at -0.5",
                |ir| ir.handovers = vec![handover("Walk", "Idle", -0.5, 0.0)],
                (None, vec![("Walk", "Idle", -0.5, 0.0)]),
            ),
            (
                "has mix inf",
                |ir| ir.handovers = vec![handover("Walk", "Idle", 0.0, f32::INFINITY)],
                (None, vec![("Walk", "Idle", 0.0, f32::INFINITY)]),
            ),
            (
                "has mix -1",
                |ir| ir.handovers = vec![handover("Walk", "Idle", 0.0, -1.0)],
                (None, vec![("Walk", "Idle", 0.0, -1.0)]),
            ),
            (
                "starts at 2.75s, after the motion ends at 2.5s",
                |ir| ir.handovers = vec![handover("Walk", "Idle", 2.75, 0.0)],
                (None, vec![("Walk", "Idle", 2.75, 0.0)]),
            ),
        ];
        for (what, damage, (default, raw)) in cases {
            let mut ir = with_motions();
            damage(&mut ir);
            let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err(what);
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{what}: {err:?}");
            assert!(err.to_string().contains(what), "{what}: {err}");

            let bytes = with_raw_tail(default, &raw);
            let err = read(&mut Reader::new(&bytes), 7).expect_err(what);
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{what}: {err:?}");
            assert!(err.to_string().contains(what), "{what}: {err}");
        }
    }

    #[test]
    fn a_handover_at_exactly_the_end_of_its_motion_is_accepted() {
        let mut ir = with_motions();
        ir.handovers = vec![handover("Walk", "Idle", 2.5, 0.0)];
        assert!(Package::decode_model(&encode(&ir)).is_ok());
    }

    #[test]
    fn an_implausible_handover_count_is_refused_before_allocating() {
        let mut bytes = v12(&with_handovers());
        // The count precedes one handover: two 4-byte-prefixed 4-letter names, then at and mix.
        let count_at = bytes.len() - 1 - 8 - (4 + (4 + 4) + (4 + 4) + 4 + 4);
        bytes[count_at..count_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let err = Package::decode_model(&bytes).expect_err("a huge count should be refused");
        assert!(err.to_string().contains("motion handover count"), "{err}");
    }

    #[test]
    fn truncating_or_corrupting_handover_bytes_never_panics() {
        let full = encode(&with_handovers());
        for cut in 0..full.len() {
            let _ = Package::decode_model(&full[..cut]);
        }
        for at in 8..full.len() {
            let mut bytes = full.clone();
            bytes[at] ^= 0xff;
            let _ = Package::decode_model(&bytes);
        }
    }

    #[test]
    fn the_manifest_default_is_the_sources_default_motion_and_falls_back_to_the_name_guess() {
        // Without a stated default the name heuristic picks "Idle".
        let guessed = Package::from_cubism(with_motions(), "test", "x");
        assert_eq!(guessed.manifest.default_animation.as_deref(), Some("Idle"));
        // A stated default wins over it, even when it is the less idle-looking one.
        let mut ir = with_motions();
        ir.default_motion = Some("Walk".into());
        let stated = Package::from_cubism(ir, "test", "x");
        assert_eq!(stated.manifest.default_animation.as_deref(), Some("Walk"));
    }

    #[test]
    fn an_older_cubism_package_with_motions_says_to_re_import_and_a_current_one_does_not() {
        let notes = |package: Package| {
            package.validate().warnings().iter().map(|w| w.to_string()).collect::<Vec<_>>().join("\n")
        };
        let mut old = Package::from_cubism(with_motions(), "test", "x");
        old.manifest.format_version = 6;
        assert!(notes(old).contains("predates stored default motion and handovers"));
        // An older package with no motions has nothing to script.
        let mut no_motions = Package::from_cubism(model(), "test", "x");
        no_motions.manifest.format_version = 6;
        assert!(!notes(no_motions).contains("handovers"));
        // A current package that carries no controller data is a source that had none: no nag.
        assert!(!notes(Package::from_cubism(with_motions(), "test", "x")).contains("handovers"));
        assert!(!notes(Package::from_cubism(with_handovers(), "test", "x")).contains("handovers"));
    }

    /// Writes the committed version 6 fixture. Run with `--ignored` and
    /// `UPDATE_GOLDEN=1` to regenerate it; nothing else touches the file.
    #[test]
    #[ignore = "regenerates tests/fixtures/cubism_v6.model.bin; needs UPDATE_GOLDEN=1"]
    fn regenerate_the_version_6_fixture() {
        if std::env::var_os("UPDATE_GOLDEN").is_none() {
            return;
        }
        let mut bytes = v12(&with_physics());
        // A version 6 writer ended after the repeat flags: no default motion, no handovers.
        strip_v7_tail(&mut bytes);
        bytes[4..8].copy_from_slice(&6u32.to_le_bytes());
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/cubism_v6.model.bin"), bytes).unwrap();
    }

    // ---- Version 8: the look rig ----

    /// The model's bytes with the version 8 tail replaced by `look` written raw,
    /// bypassing the writer's checks.
    fn with_raw_look(look: impl FnOnce(&mut Writer)) -> Vec<u8> {
        let mut w = Writer::new();
        write(&mut w, &with_handovers()).unwrap();
        let mut bytes = w.into_bytes();
        strip_v13(&mut bytes, &with_handovers());
        assert_eq!(bytes.split_off(bytes.len() - 8), [0; 8], "the empty hit area and group counts");
        assert_eq!(bytes.pop(), Some(0), "the absent look marker");
        let mut tail = Writer::new();
        tail.u8(1);
        look(&mut tail);
        bytes.extend(tail.into_bytes());
        bytes.extend([0u8; 8]);
        bytes
    }

    fn raw_look(
        w: &mut Writer,
        blend: u8,
        damping: f32,
        target: [f32; 3],
        center: [f32; 3],
        params: &[(&str, u8, f32)],
    ) {
        w.u8(blend);
        w.f32(damping);
        for t in target.into_iter().chain(center) {
            w.f32(t);
        }
        w.seq(params, |w, (id, axis, factor)| {
            w.str(id);
            w.u8(*axis);
            w.f32(*factor);
        });
    }

    #[test]
    fn a_version_7_model_reads_with_no_look_rig() {
        // Generated by the version 7 writer from `with_handovers()`.
        let bytes = include_bytes!("../tests/fixtures/cubism_v7.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 7);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v7 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir.look, None);
        assert_eq!(ir, with_handovers());
    }

    #[test]
    fn the_current_writer_without_a_look_rig_or_hit_areas_is_the_version_7_layout_plus_nine_zero_bytes() {
        let v7 = include_bytes!("../tests/fixtures/cubism_v7.model.bin");
        let now = v12(&with_handovers());
        assert_eq!(&now[8..now.len() - 9], &v7[8..]);
        assert_eq!(&now[now.len() - 9..], &[0u8; 9]);
    }

    #[test]
    fn a_look_rig_round_trips_in_every_blend_and_axis_and_re_encodes_to_identical_bytes() {
        for blend in [LookBlend::Additive, LookBlend::Multiply, LookBlend::Override] {
            let mut ir = with_look();
            if let Some(look) = ir.look.as_mut() {
                look.blend = blend;
                look.parameters[0].axis = LookAxis::Y;
                look.parameters[1].axis = LookAxis::Xy;
            }
            let first = encode(&ir);
            let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
                panic!("a Cubism package must decode as one")
            };
            assert_eq!(back, ir);
            assert_eq!(encode(&back), first);
        }
        // A rig that drives nothing is still a rig.
        let mut empty = with_look();
        if let Some(look) = empty.look.as_mut() {
            look.parameters.clear();
        }
        assert!(matches!(Package::decode_model(&encode(&empty)), Ok(PackageModel::Cubism(c)) if c == empty));
    }

    #[test]
    fn the_version_8_layout_is_blend_damping_target_then_each_parameter_as_id_axis_factor() {
        let bytes = v12(&with_look());
        let ir = with_look();
        let (a, b) = (ir.parameters[0].id.clone(), ir.parameters[1].id.clone());
        let mut tail = Writer::new();
        tail.u8(1);
        raw_look(&mut tail, 0, 0.15, [0.25, -0.125, 0.5], [0.0625, 0.5, -0.75], &[(&a, 0, 0.5), (&b, 2, -2.0)]);
        let tail = tail.into_bytes();
        let end = bytes.len() - 8; // the empty hit area and group counts
        assert_eq!(&bytes[end - tail.len()..end], &tail[..]);
    }

    #[test]
    fn a_look_rig_is_encoded_deterministically() {
        assert_eq!(encode(&with_look()), encode(&with_look()));
    }

    #[test]
    fn a_bad_look_rig_is_refused_by_the_writer_and_the_reader_alike() {
        let ir = with_look();
        let (a, b) = (ir.parameters[0].id.clone(), ir.parameters[1].id.clone());
        type Edit = fn(&mut LookRig);
        let nan = f32::NAN;
        type Raw = (f32, [f32; 3], [f32; 3], Vec<(String, u8, f32)>);
        let cases: Vec<(&str, Edit, Raw)> = vec![
            (
                "names no parameter of the model",
                |l| l.parameters[0].parameter = "Ghost".into(),
                (0.1, [0.0; 3], [0.0; 3], vec![("Ghost".into(), 0, 1.0)]),
            ),
            (
                "is driven more than once",
                |l| l.parameters[1].parameter = l.parameters[0].parameter.clone(),
                (0.1, [0.0; 3], [0.0; 3], vec![(a.clone(), 0, 1.0), (a.clone(), 1, 1.0)]),
            ),
            (
                "has factor NaN",
                |l| l.parameters[0].factor = f32::NAN,
                (0.1, [0.0; 3], [0.0; 3], vec![(a.clone(), 0, nan)]),
            ),
            (
                "has factor inf",
                |l| l.parameters[0].factor = f32::INFINITY,
                (0.1, [0.0; 3], [0.0; 3], vec![(b.clone(), 0, f32::INFINITY)]),
            ),
            ("damping NaN", |l| l.damping = f32::NAN, (nan, [0.0; 3], [0.0; 3], vec![])),
            ("damping inf", |l| l.damping = f32::INFINITY, (f32::INFINITY, [0.0; 3], [0.0; 3], vec![])),
            ("damping -0.5", |l| l.damping = -0.5, (-0.5, [0.0; 3], [0.0; 3], vec![])),
            ("rest target", |l| l.rest_target.1 = f32::NAN, (0.1, [0.0, nan, 0.0], [0.0; 3], vec![])),
            ("center", |l| l.center.0 = f32::NEG_INFINITY, (0.1, [0.0; 3], [f32::NEG_INFINITY, 0.0, 0.0], vec![])),
            ("rest target", |l| l.rest_target.2 = f32::INFINITY, (0.1, [0.0, 0.0, f32::INFINITY], [0.0; 3], vec![])),
        ];
        for (what, damage, (damping, target, center, params)) in cases {
            let mut ir = with_look();
            if let Some(look) = ir.look.as_mut() {
                damage(look);
            }
            let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err(what);
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{what}: {err:?}");
            assert!(err.to_string().contains(what), "{what}: {err}");

            let raw: Vec<(&str, u8, f32)> = params.iter().map(|(i, ax, f)| (i.as_str(), *ax, *f)).collect();
            let bytes = with_raw_look(|w| raw_look(w, 0, damping, target, center, &raw));
            let err = read(&mut Reader::new(&bytes), 8).expect_err(what);
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{what}: {err:?}");
            assert!(err.to_string().contains(what), "{what}: {err}");
        }
    }

    #[test]
    fn an_unknown_look_blend_or_axis_is_refused_on_read() {
        let a = with_look().parameters[0].id.clone();
        let bytes = with_raw_look(|w| raw_look(w, 3, 0.1, [0.0; 3], [0.0; 3], &[]));
        let err = read(&mut Reader::new(&bytes), 8).expect_err("blend 3");
        assert!(err.to_string().contains("look blend"), "{err}");
        let bytes = with_raw_look(|w| raw_look(w, 0, 0.1, [0.0; 3], [0.0; 3], &[(&a, 4, 1.0)]));
        let err = read(&mut Reader::new(&bytes), 8).expect_err("axis 4");
        assert!(err.to_string().contains("look axis"), "{err}");
    }

    #[test]
    fn a_version_8_header_over_version_7_bytes_is_refused() {
        let mut bytes = include_bytes!("../tests/fixtures/cubism_v7.model.bin").to_vec();
        bytes[4..8].copy_from_slice(&8u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn truncating_or_corrupting_look_bytes_never_panics() {
        let full = encode(&with_look());
        for cut in 0..full.len() {
            let _ = Package::decode_model(&full[..cut]);
        }
        for at in 8..full.len() {
            let mut bytes = full.clone();
            bytes[at] ^= 0xff;
            let _ = Package::decode_model(&bytes);
        }
    }

    #[test]
    fn an_older_package_gets_no_note_about_a_missing_look_rig() {
        let mut old = Package::from_cubism(with_handovers(), "test", "x");
        old.manifest.format_version = 7;
        let notes: String = old.validate().warnings().iter().map(|w| w.to_string()).collect();
        assert!(!notes.to_lowercase().contains("look"), "{notes}");
    }

    /// Writes the committed version 7 fixture. Run with `--ignored` and
    /// `UPDATE_GOLDEN=1` to regenerate it; nothing else touches the file.
    #[test]
    #[ignore = "regenerates tests/fixtures/cubism_v7.model.bin; needs UPDATE_GOLDEN=1"]
    fn regenerate_the_version_7_fixture() {
        if std::env::var_os("UPDATE_GOLDEN").is_none() {
            return;
        }
        let mut bytes = v12(&with_handovers());
        // The current writer's output minus the trailing look marker and two counts. That is what a
        // version 7 writer wrote only while later versions merely append to version 7.
        assert_eq!(bytes.split_off(bytes.len() - 8), [0; 8]);
        assert_eq!(bytes.pop(), Some(0));
        bytes[4..8].copy_from_slice(&7u32.to_le_bytes());
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/cubism_v7.model.bin"), bytes).unwrap();
    }

    // ---- Version 11: hit areas ----

    /// The model's bytes with the (empty) hit area table replaced by `areas`
    /// written raw, bypassing the writer's checks.
    fn with_raw_hit_areas(areas: &[(&str, u32, u8)]) -> Vec<u8> {
        let mut bytes = v12(&with_look());
        assert_eq!(bytes.split_off(bytes.len() - 8), [0; 8], "the empty hit area and group counts");
        let mut tail = Writer::new();
        tail.seq(areas, |w, (name, drawable, precision)| {
            w.str(name);
            w.u32(*drawable);
            w.u8(*precision);
        });
        bytes.extend(tail.into_bytes());
        bytes.extend([0u8; 4]);
        bytes
    }

    #[test]
    fn hit_areas_round_trip_and_re_encode_to_identical_bytes() {
        let ir = with_hit_areas();
        let first = encode(&ir);
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(back.hit_areas.len(), 2);
        assert_eq!(encode(&back), first);
    }

    #[test]
    fn the_version_11_layout_is_each_hit_area_as_name_drawable_precision() {
        let bytes = v12(&with_hit_areas());
        let mut tail = Writer::new();
        tail.u32(2);
        tail.str("Head");
        tail.u32(0);
        tail.u8(0);
        tail.str("");
        tail.u32(1);
        tail.u8(1);
        tail.u32(0); // no draw-order groups
        let tail = tail.into_bytes();
        assert_eq!(&bytes[bytes.len() - tail.len()..], &tail[..]);
    }

    #[test]
    fn a_version_10_model_reads_with_no_hit_areas() {
        // The version 10 layout is the current one without the hit area table.
        let mut bytes = v12(&with_look());
        assert_eq!(bytes.split_off(bytes.len() - 8), [0; 8]);
        bytes[4..8].copy_from_slice(&10u32.to_le_bytes());
        let PackageModel::Cubism(ir) = Package::decode_model(&bytes).expect("v10 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert!(ir.hit_areas.is_empty());
        assert_eq!(ir, with_look());
        // Version 11 over those bytes is refused: the count is missing.
        bytes[4..8].copy_from_slice(&11u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn a_hit_area_naming_a_missing_drawable_is_refused_by_the_writer_and_the_reader_alike() {
        let mut ir = with_hit_areas();
        let count = ir.drawables.len() as u32;
        ir.hit_areas[1].drawable = count;
        let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("out of range");
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err:?}");
        assert!(err.to_string().contains("hit area"), "{err}");

        let bytes = with_raw_hit_areas(&[("Head", count, 0)]);
        let err = Package::decode_model(&bytes).expect_err("out of range");
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err:?}");
        assert!(err.to_string().contains("names drawable"), "{err}");
    }

    #[test]
    fn an_unknown_hit_precision_is_refused_on_read() {
        let bytes = with_raw_hit_areas(&[("Head", 0, 2)]);
        let err = Package::decode_model(&bytes).expect_err("precision 2");
        assert!(err.to_string().contains("hit precision"), "{err}");
    }

    #[test]
    fn truncating_or_corrupting_hit_area_bytes_never_panics() {
        let full = encode(&with_hit_areas());
        for cut in 0..full.len() {
            let _ = Package::decode_model(&full[..cut]);
        }
        for at in 8..full.len() {
            let mut bytes = full.clone();
            bytes[at] ^= 0xff;
            let _ = Package::decode_model(&bytes);
        }
    }

    #[test]
    fn an_older_package_gets_no_note_about_missing_hit_areas() {
        let mut old = Package::from_cubism(with_look(), "test", "x");
        old.manifest.format_version = 10;
        let notes: String = old.validate().warnings().iter().map(|w| w.to_string()).collect();
        assert!(!notes.to_lowercase().contains("hit"), "{notes}");
    }

    // ---- Version 12: draw-order groups ----

    #[test]
    fn draw_groups_round_trip_and_re_encode_to_identical_bytes() {
        let ir = with_draw_groups();
        let first = encode(&ir);
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(encode(&back), first);
    }

    #[test]
    fn a_version_11_model_reads_with_no_draw_groups() {
        let mut bytes = v12(&with_look());
        assert_eq!(bytes.split_off(bytes.len() - 4), [0; 4], "the empty group count");
        bytes[4..8].copy_from_slice(&11u32.to_le_bytes());
        let PackageModel::Cubism(ir) = Package::decode_model(&bytes).expect("v11 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir, with_look());
        bytes[4..8].copy_from_slice(&12u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn corrupt_draw_groups_are_refused_by_the_writer_and_the_reader_alike() {
        let mut ir = with_draw_groups();
        ir.draw_groups[1].objects.clear();
        let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("drawable 0 is nowhere");
        assert!(err.to_string().contains("drawable 0 is in no group"), "{err}");

        // The last object is `drawable 0` in group 1: name drawable 1 instead.
        let mut bytes = v12(&with_draw_groups());
        let at = bytes.len() - 4;
        bytes[at..].copy_from_slice(&1u32.to_le_bytes());
        let err = Package::decode_model(&bytes).expect_err("drawable 1 twice");
        assert!(err.to_string().contains("drawable 1 is listed more than once"), "{err}");
        bytes[at - 1] = 7;
        let err = Package::decode_model(&bytes).expect_err("kind 7");
        assert!(err.to_string().contains("object kind"), "{err}");
    }

    #[test]
    fn an_older_package_that_painted_groups_flat_is_told_to_re_import() {
        let notes = |warning: &str, format_version: u32| {
            let mut package = Package::from_cubism(with_look(), "test", "x");
            package.manifest.format_version = format_version;
            package.manifest.import_warnings = vec![warning.to_string()];
            package.validate().to_string()
        };
        // The wording old builds recorded, for a grouped model and a damaged list.
        let old = |issues: &str| {
            format!(
                "draw-order groups of an unsupported shape ({issues}); parts are ignored and drawables are painted by \
                 their own draw order, ties broken by their order in the object list"
            )
        };
        let grouped = old("24 groups, 23 objects that are not art meshes, 23 objects with a self index");
        let damaged = old("1 repeated entries, 1 drawables left out");
        let text = notes(&grouped, 11);
        assert!(text.contains("stored draw-order groups"), "{text}");
        assert!(!text.contains("recorded at import"), "{text}");
        for (warning, version) in [(&grouped, crate::FORMAT_VERSION), (&damaged, 11)] {
            let text = notes(warning, version);
            assert!(!text.contains("stored draw-order groups"), "{text}");
            assert!(text.contains("recorded at import"), "{text}");
        }
    }

    // ---- Version 13: part opacity ----

    #[test]
    fn part_parents_and_part_curves_round_trip_and_re_encode_to_identical_bytes() {
        let ir = with_parts();
        let first = encode(&ir);
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(encode(&back), first);
    }

    #[test]
    fn a_version_12_model_reads_with_no_part_parents_or_part_curves() {
        let mut bytes = v12(&with_draw_groups());
        let PackageModel::Cubism(ir) = Package::decode_model(&bytes).expect("v12 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir, with_draw_groups());
        bytes[4..8].copy_from_slice(&13u32.to_le_bytes());
        assert!(Package::decode_model(&bytes).is_err());
    }

    #[test]
    fn corrupt_part_tables_are_refused_by_the_writer_and_the_reader_alike() {
        let mut ir = with_parts();
        ir.part_parents = vec![Some(1), Some(0)];
        let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("a cycle");
        assert!(err.to_string().contains("its own ancestor"), "{err}");
        let mut ir = with_parts();
        ir.motions[0].part_curves[0].keys[0].value = f32::NAN;
        let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("not finite");
        assert!(err.to_string().contains("not finite"), "{err}");

        let mut ir = with_parts();
        ir.drawables[0].part = Some(9);
        let err = Package::from_cubism(ir, "test", "x").encode_model().expect_err("no such part");
        assert!(err.to_string().contains("drawable part 9 of"), "{err}");

        // Replace the tail of `with_draw_groups()` (no parts stated) by one that
        // names a parent out of range, then by a non-finite part key.
        let ir = with_draw_groups();
        let tail = |parents: &[Option<u32>], value: f32| {
            let mut bytes = encode(&ir);
            strip_v13(&mut bytes, &ir);
            let mut w = Writer::new();
            w.seq(parents, |w, p| w.opt(*p, |w, v| w.u32(v)));
            let curve = MotionCurve { target: "Part01".into(), keys: vec![key(0.0, value)], ..MotionCurve::default() };
            w.seq(std::slice::from_ref(&curve), write_curve);
            for _ in 1..ir.motions.len() {
                w.u32(0);
            }
            w.u8(0); // no physics frame rate
            for _ in &ir.motions {
                w.f32(0.0); // no loop gap
            }
            bytes.extend(w.into_bytes());
            bytes.extend(after_v15(&ir));
            Package::decode_model(&bytes)
        };
        assert!(tail(&[None], 0.0).is_ok());
        let err = tail(&[Some(9)], 0.0).expect_err("out of range");
        assert!(err.to_string().contains("parent 9 of 1"), "{err}");
        let err = tail(&[None], f32::NAN).expect_err("not finite");
        assert!(err.to_string().contains("not finite"), "{err}");
    }

    // ---- Version 14: the physics frame rate ----

    /// What `cubism_v13.model.bin` holds: parts and a physics rig.
    fn v13_model() -> CubismIr {
        let mut ir = with_parts();
        ir.physics = with_physics().physics;
        ir
    }

    fn with_rate(fps: f32) -> CubismIr {
        let mut ir = with_physics();
        ir.physics.as_mut().unwrap().fps = Some(fps);
        ir
    }

    #[test]
    fn a_version_13_model_reads_with_no_frame_rate() {
        // Written by the version 13 writer from `v13_model()`.
        let bytes = include_bytes!("../tests/fixtures/cubism_v13.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 13);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v13 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir, v13_model());
        // The current writer adds only the absent marker and the empty gaps.
        let mut now = encode(&ir);
        strip_v14(&mut now, &ir);
        assert_eq!(&now[8..], &bytes[8..]);
        let mut relabelled = bytes.to_vec();
        relabelled[4..8].copy_from_slice(&14u32.to_le_bytes());
        assert!(Package::decode_model(&relabelled).is_err());
    }

    #[test]
    fn a_frame_rate_round_trips_and_re_encodes_to_identical_bytes() {
        for fps in [1.0, 30.0, 1000.0] {
            let ir = with_rate(fps);
            let first = encode(&ir);
            let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
                panic!("a Cubism package must decode as one")
            };
            assert_eq!(back, ir);
            assert_eq!(encode(&back), first);
        }
    }

    #[test]
    fn a_bad_frame_rate_is_refused_by_the_writer_and_the_reader_alike() {
        let tail = |ir: &CubismIr, fps: f32| {
            let mut bytes = encode(ir);
            strip_v14(&mut bytes, ir);
            let mut w = Writer::new();
            w.opt(Some(fps), |w, v| w.f32(v));
            for _ in &ir.motions {
                w.f32(0.0);
            }
            bytes.extend(w.into_bytes());
            bytes.extend(after_v15(ir));
            Package::decode_model(&bytes)
        };
        for fps in [0.0, 0.5, -30.0, 1000.5, f32::NAN, f32::INFINITY] {
            let err = Package::from_cubism(with_rate(fps), "test", "x").encode_model().expect_err("bad rate");
            assert!(err.to_string().contains("outside 1..=1000"), "{fps}: {err}");
            let err = tail(&with_physics(), fps).expect_err("bad rate");
            assert!(err.to_string().contains("outside 1..=1000"), "{fps}: {err}");
        }
        assert!(tail(&with_physics(), 30.0).is_ok());
        let err = tail(&with_glue(), 30.0).expect_err("no rig");
        assert!(err.to_string().contains("frame rate without a rig"), "{err}");
    }

    #[test]
    fn an_older_package_of_a_rig_with_a_stated_rate_is_told_to_re_import() {
        let notes = |warning: &str, format_version: u32| {
            let mut package = Package::from_cubism(with_physics(), "test", "x");
            package.manifest.format_version = format_version;
            package.manifest.import_warnings = vec![warning.to_string()];
            package.validate().to_string()
        };
        let old = "physics: the rig states a frame rate of 30; it is not applied (one step per displayed frame)";
        let text = notes(old, 13);
        assert!(text.contains("predates the stored physics frame rate"), "{text}");
        assert!(!text.contains("recorded at import"), "{text}");
        let text = notes(old, crate::FORMAT_VERSION);
        assert!(!text.contains("predates the stored physics frame rate"), "{text}");
        assert!(!notes("something else", 13).contains("frame rate"));
    }

    #[test]
    fn an_older_package_whose_motions_hid_parts_is_told_to_re_import() {
        let notes = |ir: CubismIr, warning: &str, format_version: u32| {
            let mut package = Package::from_cubism(ir, "test", "x");
            package.manifest.format_version = format_version;
            package.manifest.import_warnings = vec![warning.to_string()];
            package.validate().to_string()
        };
        let old = "motion \"m\": 2 part-opacity curve(s) ignored (part opacity is not applied) on A, B";
        assert!(notes(with_look(), old, 12).contains("stored part opacity"));
        assert!(!notes(with_look(), old, crate::FORMAT_VERSION).contains("stored part opacity"));
        assert!(!notes(with_look(), "something else", 12).contains("stored part opacity"));
        let older = "motion \"m\": 2 binding(s) on CubismPart property 0x0123abcd ignored";
        assert!(notes(with_look(), older, 12).contains("stored part opacity"));
        // Fade motion data kept them as parameter curves naming parts.
        let mut fade = with_motions();
        fade.motions[0].curves[2].target = "Part01".into();
        assert!(notes(fade, "something else", 12).contains("stored part opacity"));
    }

    // ---- Version 15: the loop gap ----

    /// `v13_model` with a rate and a loop gap on its first motion, the rest
    /// left at none.
    fn with_loop_gap(gap: f32) -> CubismIr {
        let mut ir = v13_model();
        ir.physics.as_mut().unwrap().fps = Some(30.0);
        ir.motions[0].loop_gap = gap;
        ir
    }

    #[test]
    fn a_version_14_model_reads_with_no_loop_gap() {
        // Written by the version 14 writer from `with_loop_gap(0.0)`.
        let bytes = include_bytes!("../tests/fixtures/cubism_v14.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 14);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v14 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir, with_loop_gap(0.0));
        let mut now = encode(&ir);
        strip_v15(&mut now, &ir);
        assert_eq!(&now[8..], &bytes[8..]);
        let mut relabelled = bytes.to_vec();
        relabelled[4..8].copy_from_slice(&15u32.to_le_bytes());
        assert!(Package::decode_model(&relabelled).is_err());
    }

    #[test]
    fn a_loop_gap_round_trips_and_re_encodes_to_identical_bytes() {
        let mut ir = with_loop_gap(1.0 / 30.0);
        ir.motions.push(ir.motions[0].clone());
        ir.motions.last_mut().unwrap().loop_gap = 0.5;
        let first = encode(&ir);
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(encode(&back), first);
    }

    #[test]
    fn a_version_15_model_reads_with_no_blend_shapes_or_colours() {
        // Written by the version 15 writer from `with_loop_gap(1.0 / 30.0)`.
        let bytes = include_bytes!("../tests/fixtures/cubism_v15.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 15);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v15 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir, with_loop_gap(1.0 / 30.0));
        // The current writer adds only the empty tables and the warp flags.
        let now = encode(&ir);
        assert_eq!(&now[8..], [&bytes[8..], &after_v15(&ir)[..]].concat());
        let mut short = now.clone();
        short.truncate(now.len() - after_v15(&ir).len());
        assert!(Package::decode_model(&short).is_err(), "a current header needs the tail");
        let mut relabelled = bytes.to_vec();
        relabelled[4..8].copy_from_slice(&16u32.to_le_bytes());
        assert!(Package::decode_model(&relabelled).is_err());
    }

    #[test]
    fn a_bad_loop_gap_is_refused_by_the_writer_and_the_reader_alike() {
        let good = with_loop_gap(0.0);
        for gap in [-0.5, f32::NAN, f32::INFINITY] {
            let err = Package::from_cubism(with_loop_gap(gap), "test", "x").encode_model().expect_err("bad gap");
            assert!(err.to_string().contains("loop gap"), "{gap}: {err}");
            let mut bytes = encode(&good);
            strip_v15(&mut bytes, &good);
            let mut w = Writer::new();
            w.f32(gap);
            for _ in 1..good.motions.len() {
                w.f32(0.0);
            }
            bytes.extend(w.into_bytes());
            bytes.extend(after_v15(&good));
            let err = Package::decode_model(&bytes).expect_err("bad gap");
            assert!(err.to_string().contains("loop gap"), "{gap}: {err}");
        }
    }

    #[test]
    fn corruption_sweep_cubism_model_bin_never_panics() {
        let models = [
            ("base", model()),
            ("motions", with_motions()),
            ("glue", with_glue()),
            ("physics", with_physics()),
            ("handovers", with_handovers()),
            ("look", with_look()),
            ("hit areas", with_hit_areas()),
            ("draw groups", with_draw_groups()),
            ("parts", with_parts()),
            ("physics rate", with_rate(30.0)),
            ("loop gap", with_loop_gap(1.0 / 30.0)),
            ("blend shapes", with_blend_shapes()),
            ("pose", posed()),
        ];
        for (name, ir) in models {
            let full = crate::Package::from_cubism(ir, "Model", "test").encode_model().unwrap();
            assert!(crate::Package::decode_model(&full).is_ok(), "{name}: baseline must decode");
            a2d_core::sweep::sweep(&format!("a2dpack cubism model.bin, {name}"), &full, |b| {
                let _ = crate::Package::decode_model(b);
            });
        }
    }

    // ---- Version 16: blend shapes and keyform colours ----

    #[test]
    fn blend_shapes_and_colours_round_trip_and_re_encode_to_identical_bytes() {
        let ir = with_blend_shapes();
        let first = encode(&ir);
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(encode(&back), first);
    }

    #[test]
    fn bad_blend_shapes_are_refused_by_the_writer_and_the_reader_alike() {
        type Damage = fn(&mut CubismIr);
        let cases: [(&str, Damage); 9] = [
            ("names parameter 9", |ir| ir.blend_shapes[0].parameter = 9),
            ("increasing keys", |ir| ir.blend_shapes[0].keys = vec![1.0, 0.0]),
            ("names target 4", |ir| ir.blend_shapes[1].target = BlendTarget::Rotation(4)),
            ("keyforms past", |ir| ir.blend_shapes[2].keyform_begin = 4),
            ("names group 0", |ir| {
                ir.blend_shapes[4].target = BlendTarget::Group { group: 0, draw_orders: vec![0.0, 1.0] }
            }),
            ("names limit 7", |ir| ir.blend_shapes[0].limits = vec![7]),
            ("increasing values", |ir| ir.blend_limits[0].points = vec![]),
            ("warp keyform colours for", |ir| ir.warp_keyform_colors.truncate(1)),
            ("colour is not finite", |ir| ir.drawable_keyform_colors[0].screen.g = f32::NAN),
        ];
        for (what, damage) in cases {
            let mut ir = with_blend_shapes();
            damage(&mut ir);
            let err = Package::from_cubism(ir.clone(), "test", "x").encode_model().expect_err("the writer must refuse");
            assert!(err.to_string().contains(what), "{what}: {err}");
            // The same damage, written without the writer's checks.
            let good = with_blend_shapes();
            let tail = |ir: &CubismIr| {
                let mut w = Writer::new();
                w.seq(&ir.blend_shapes, write_blend_shape);
                w.seq(&ir.blend_limits, write_blend_limit);
                for c in [&ir.warp_keyform_colors, &ir.rotation_keyform_colors, &ir.drawable_keyform_colors] {
                    w.seq(c, write_color);
                }
                for d in &ir.warp_deformers {
                    w.bool(d.split_cells);
                }
                for h in &ir.handovers {
                    w.opt_str(h.handover.starts_in.as_deref());
                }
                w.opt_str(ir.underlay.as_deref());
                w.u8(0); // No pose.
                w.into_bytes()
            };
            let mut bytes = encode(&good);
            bytes.truncate(bytes.len() - tail(&good).len());
            bytes.extend(tail(&ir));
            let err = Package::decode_model(&bytes).expect_err("the reader must refuse");
            assert!(err.to_string().contains(what), "{what}: {err}");
        }
    }

    #[test]
    fn an_older_package_of_a_newer_moc3_is_told_to_re_import() {
        let notes = |warning: &str, format_version: u32| {
            let mut package = Package::from_cubism(model(), "test", "x");
            package.manifest.format_version = format_version;
            package.manifest.import_warnings = vec![warning.to_string()];
            package.validate().to_string()
        };
        let old =
            "cubism-moc3-v5 is newer than any layout checked against a real model; it is read on the same layout \
                   rather than refused";
        let text = notes(old, 15);
        assert!(text.contains("predates stored blend shapes") && !text.contains("recorded at import"), "{text}");
        assert!(!notes(old, crate::FORMAT_VERSION).contains("predates stored blend shapes"));
        // The warning's version does not matter: an old version 3 one gets it too.
        assert!(notes(&old.replace("v5", "v3"), 15).contains("predates stored blend shapes"));
        assert!(!notes("something else", 15).contains("predates stored blend shapes"));
    }

    // ---- Version 19: where a handover starts ----

    #[test]
    fn where_a_handover_starts_round_trips_and_a_version_18_model_reads_without_it() {
        let mut ir = with_handovers();
        ir.handovers[0].handover.starts_in = Some("Idle".into());
        let first = encode(&ir);
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(encode(&back), first);

        // A version 18 writer stopped before the marker of the one handover, and
        // so before the underlay's and the pose's.
        let mut old = encode(&with_handovers());
        assert_eq!([old.pop(), old.pop(), old.pop()], [Some(0); 3]);
        old[4..8].copy_from_slice(&18u32.to_le_bytes());
        let PackageModel::Cubism(back) = Package::decode_model(&old).expect("v18 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, with_handovers());
    }

    #[test]
    fn a_handover_that_starts_in_no_motion_is_refused_by_the_writer_and_the_reader_alike() {
        let refused = |result: Result<(), DecodeError>| {
            let err = result.expect_err("no motion of that name").to_string();
            assert!(err.contains("starts in \"Runs\", which names no motion"), "{err}");
        };
        let mut ir = with_handovers();
        ir.handovers[0].handover.starts_in = Some("Idle".into());
        let mut bytes = encode(&ir);
        let at = bytes.len() - 6;
        assert_eq!(&bytes[at..], b"Idle\0\0");
        bytes[at..at + 4].copy_from_slice(b"Runs");
        refused(Package::decode_model(&bytes).map(|_| ()));
        ir.handovers[0].handover.starts_in = Some("Runs".into());
        refused(Package::from_cubism(ir, "test", "x").encode_model().map(|_| ()));
    }

    // ---- Version 20: the underlay ----

    #[test]
    fn an_underlay_round_trips_must_name_a_motion_and_is_absent_from_a_version_19_model() {
        let mut ir = with_motions();
        ir.underlay = Some("Walk".into());
        let mut bytes = encode(&ir);
        let decoded = |bytes: &[u8]| match Package::decode_model(bytes).expect("should decode") {
            PackageModel::Cubism(back) => back,
            _ => panic!("a Cubism package must decode as one"),
        };
        assert_eq!(decoded(&bytes), ir);

        let refused = |result: Result<(), DecodeError>| {
            let err = result.expect_err("no motion of that name").to_string();
            assert!(err.contains("underlay \"Runs\" names no motion"), "{err}");
        };
        let at = bytes.len() - 5;
        assert_eq!(&bytes[at..], b"Walk\0");
        bytes[at..at + 4].copy_from_slice(b"Runs");
        refused(Package::decode_model(&bytes).map(|_| ()));
        ir.underlay = Some("Runs".into());
        refused(Package::from_cubism(ir, "test", "x").encode_model().map(|_| ()));

        // A version 19 writer stopped before the marker.
        let mut old = encode(&with_motions());
        assert_eq!([old.pop(), old.pop()], [Some(0); 2]);
        old[4..8].copy_from_slice(&19u32.to_le_bytes());
        assert_eq!(decoded(&old), with_motions());
    }

    // ---- Version 25: the pose ----

    /// `model()` with three parts and a pose in which every value differs.
    fn posed() -> CubismIr {
        let mut ir = model();
        ir.part_ids.extend(["Part02".into(), "Part03".into()]);
        let part = |part, links: &[u32]| PosePart { part, links: links.to_vec() };
        ir.part_pose = Some(PartPose { fade: 0.25, groups: vec![vec![part(1, &[2]), part(0, &[])], Vec::new()] });
        ir
    }

    #[test]
    fn a_pose_round_trips_and_a_version_24_model_reads_without_one() {
        let bytes = encode(&posed());
        let decoded = |bytes: &[u8]| match Package::decode_model(bytes).expect("should decode") {
            PackageModel::Cubism(back) => back,
            _ => panic!("a Cubism package must decode as one"),
        };
        assert_eq!(decoded(&bytes), posed());
        assert_eq!(encode(&decoded(&bytes)), bytes);

        // A version 24 writer stopped before the marker.
        let mut ir = posed();
        ir.part_pose = None;
        let mut old = encode(&ir);
        assert_eq!(old.pop(), Some(0));
        old[4..8].copy_from_slice(&24u32.to_le_bytes());
        assert_eq!(decoded(&old), ir);

        for cut in 1..=bytes.len() - old.len() {
            assert!(Package::decode_model(&bytes[..bytes.len() - cut]).is_err(), "{cut} bytes short");
        }
    }

    #[test]
    fn a_bad_pose_is_refused_by_the_writer_and_the_reader_alike() {
        type Damage = fn(&mut PartPose);
        let cases: [(&str, Damage); 4] = [
            ("a pose names part 3, but the model has 3", |p| p.groups[0][1].part = 3),
            ("a pose names part 9", |p| p.groups[0][0].links[0] = 9),
            ("a pose fade is -1", |p| p.fade = -1.0),
            ("a pose fade is NaN", |p| p.fade = f32::NAN),
        ];
        for (what, damage) in cases {
            let mut ir = posed();
            damage(ir.part_pose.as_mut().expect("a pose"));
            let err = Package::from_cubism(ir.clone(), "test", "x").encode_model().expect_err("the writer must refuse");
            assert!(err.to_string().contains(what), "{what}: {err}");
            // The same damage, written without the writer's checks.
            let pose = ir.part_pose.take().expect("a pose");
            let mut bytes = encode(&ir);
            assert_eq!(bytes.pop(), Some(0));
            let mut w = Writer::new();
            write_part_pose(&mut w, &pose);
            bytes.push(1);
            bytes.extend(w.into_bytes());
            let err = Package::decode_model(&bytes).expect_err("the reader must refuse");
            assert!(err.to_string().contains(what), "{what}: {err}");
        }
    }

    // ---- Version 17: split warp cells ----

    #[test]
    fn a_version_16_model_reads_with_every_warp_bilinear() {
        // Written by the version 16 writer from `with_blend_shapes()`.
        let bytes = include_bytes!("../tests/fixtures/cubism_v16.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 16);
        let PackageModel::Cubism(ir) = Package::decode_model(bytes).expect("v16 must still load") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(ir, with_blend_shapes());
        // The current writer adds only one flag per warp, one marker per handover, the
        // underlay's and the pose's.
        let flags = vec![0; ir.warp_deformers.len() + ir.handovers.len() + 2];
        assert!(flags.len() > 1);
        assert_eq!(&encode(&ir)[8..], [&bytes[8..], &flags[..]].concat());
        let mut relabelled = bytes.to_vec();
        relabelled[4..8].copy_from_slice(&17u32.to_le_bytes());
        assert!(Package::decode_model(&relabelled).is_err());
    }

    #[test]
    fn split_cells_round_trip_and_an_older_package_is_told_to_re_import() {
        let mut ir = model();
        ir.warp_deformers[0].split_cells = true;
        let first = encode(&ir);
        let PackageModel::Cubism(back) = Package::decode_model(&first).expect("should decode") else {
            panic!("a Cubism package must decode as one")
        };
        assert_eq!(back, ir);
        assert_eq!(encode(&back), first);
        // The model has one warp, so its flag is the last byte but the underlay's and
        // the pose's markers.
        let mut odd = first;
        let at = odd.len() - 3;
        odd[at] = 7;
        let err = Package::decode_model(&odd).expect_err("a flag of 7");
        assert!(err.to_string().contains("warp split flag is 7"), "{err}");

        let notes = |ir: CubismIr, format_version: u32| {
            let mut package = Package::from_cubism(ir, "test", "x");
            package.manifest.format_version = format_version;
            package.validate().to_string()
        };
        assert!(notes(model(), 16).contains("split their grid cells"));
        assert!(!notes(model(), crate::FORMAT_VERSION).contains("split their grid cells"));
        let mut no_warps = model();
        no_warps.warp_deformers.clear();
        assert!(!notes(no_warps, 16).contains("split their grid cells"));
    }
}
