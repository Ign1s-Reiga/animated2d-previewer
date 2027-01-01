//! Animation decoding from JSON.
//!
//! Curves are resolved in a second pass because Spine 4.x stores control points
//! in absolute coordinates that only make sense relative to the *next*
//! keyframe. Each timeline is therefore read into [`RawKey`] values first and
//! converted afterwards.

use a2d_core::ir::ids::{BoneId, EventId, PhysicsConstraintId, SlotId};
use a2d_core::ir::spine::{
    Animation, AttachmentKey, Axes, ColorChannels, ColorKey, DeformKey, DrawOrderKey, EventKey, IkKey, InheritKey,
    PathMixKey, PhysicsProperty, ScalarKey, SequenceKey, SequenceMode, SpineIr, Timeline, TransformInherit,
    TransformKey, TwoColorKey, Vec2Key,
};
use a2d_core::{DecodeError, Degradation, Interpolation, LoadReport, Rgb, Rgba, Vec2};
use serde_json::Value;

use crate::detect::SpineFamily;
use crate::json::curve::{keep_apart, read_raw_curve, resolve, RawCurve};
use crate::json::fields::Fields;
use crate::json::{usable, ABOVE_ZERO, ANY, ZERO_UP};

/// The values of an IK key. The first two have a curve, the flags are discrete.
#[derive(Clone)]
pub(crate) struct RawIk {
    pub mix: f32,
    pub softness: f32,
    pub bend_positive: bool,
    pub compress: bool,
    pub stretch: bool,
}

/// A keyframe as read, before its curve has been resolved.
pub(crate) struct RawKey<V> {
    pub time: f32,
    pub value: V,
    pub curve: RawCurve,
}

/// Decodes every animation in the `animations` object.
pub fn read_animations(
    value: &Value,
    ir: &mut SpineIr,
    family: SpineFamily,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let animations = Fields::new(value, "animations");
    let mut out = Vec::with_capacity(animations.len());
    let mut draw_order_entries = 0;
    for (name, body) in animations.entries() {
        out.push(read_animation(name, body, ir, family, &mut draw_order_entries, report)?);
    }
    ir.animations = out;
    Ok(())
}

fn read_animation(
    name: &str,
    value: &Value,
    ir: &SpineIr,
    family: SpineFamily,
    draw_order_entries: &mut usize,
    report: &mut LoadReport,
) -> Result<Animation, DecodeError> {
    let context = format!("animations.{name}");
    let mut f = Fields::new(value, context.clone());
    let mut anim = Animation::new(name);

    if let Some(bones) = f.get("bones") {
        read_bone_timelines(bones, &context, ir, family, &mut anim, report)?;
    }
    if let Some(slots) = f.get("slots") {
        read_slot_timelines(slots, &context, ir, family, &mut anim, report)?;
    }
    if let Some(ik) = f.get("ik") {
        read_ik_timelines(ik, &context, ir, family, &mut anim, report);
    }
    if let Some(tc) = f.get("transform") {
        read_transform_timelines(tc, &context, ir, family, &mut anim, report);
    }
    // 3.6 and 3.7 write `paths`.
    if let Some(path) = f.get("path").or_else(|| f.get("paths")) {
        read_path_timelines(path, &context, ir, family, &mut anim, report);
    }
    if let Some(physics) = f.get("physics") {
        read_physics_timelines(physics, &context, ir, family, &mut anim, report)?;
    }
    // Spine 4.1 moved deform timelines into `attachments`, as one object of
    // named timelines (`deform`, `sequence`) per attachment.
    if let Some(deform) = f.get("deform") {
        read_deform_timelines(deform, false, &context, ir, family, &mut anim, report)?;
    }
    if let Some(attachments) = f.get("attachments") {
        read_deform_timelines(attachments, true, &context, ir, family, &mut anim, report)?;
    }
    if let Some(order) = f.get("drawOrder").or_else(|| f.get("draworder")) {
        read_draw_order(order, &context, ir, &mut anim, draw_order_entries, report)?;
    }
    if let Some(events) = f.get("events") {
        read_events(events, &context, ir, &mut anim, report);
    }
    f.finish(report);

    anim.timelines.retain(|t| !t.is_empty());
    anim.duration = anim.max_key_time();
    Ok(anim)
}

// ---------------------------------------------------------------- bones

fn read_bone_timelines(
    value: &Value,
    context: &str,
    ir: &SpineIr,
    family: SpineFamily,
    anim: &mut Animation,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    for (bone_name, channels) in Fields::new(value, context).entries() {
        let Some(bone) = ir.bone_by_name(bone_name) else {
            report.warn(Degradation::MissingReference { kind: "bone".into(), name: bone_name.clone() });
            continue;
        };
        let context = format!("{context}.bones.{bone_name}");
        let mut f = Fields::new(channels, context.clone());

        if let Some(keys) = f.get("rotate") {
            // Spine 3.x names the value `angle`; 4.x names it `value`.
            let raw = read_scalar_keys(keys, &context, family, 1, &["angle", "value"], 0.0, report)?;
            let mut keys = resolve_scalar(raw);
            // Spine 3.x interpolates rotation along the shortest arc; the IR
            // (4.x shape) interpolates key values directly, so unwrap.
            // 2.x is believed to wrap too, but that is unverified, so the 2.x
            // family is left unchanged rather than guessed at.
            if family == SpineFamily::V3 {
                crate::normalize::unwrap_rotate_keys(&mut keys);
            }
            anim.timelines.push(Timeline::BoneRotate { bone, keys });
        }
        for (key, default, make) in [
            ("translate", 0.0f32, TranslateKind::Translate),
            ("scale", 1.0, TranslateKind::Scale),
            ("shear", 0.0, TranslateKind::Shear),
        ] {
            if let Some(keys) = f.get(key) {
                let raw = read_vec2_keys(keys, &context, family, default, report)?;
                anim.timelines.push(make.build(bone, Axes::Both, resolve_vec2(raw)));
            }
        }
        // Spine 4.x single-axis channels.
        for (key, kind, axis, default) in [
            ("translatex", TranslateKind::Translate, Axes::X, 0.0f32),
            ("translatey", TranslateKind::Translate, Axes::Y, 0.0),
            ("scalex", TranslateKind::Scale, Axes::X, 1.0),
            ("scaley", TranslateKind::Scale, Axes::Y, 1.0),
            ("shearx", TranslateKind::Shear, Axes::X, 0.0),
            ("sheary", TranslateKind::Shear, Axes::Y, 0.0),
        ] {
            if let Some(keys) = f.get(key) {
                let raw = read_scalar_keys(keys, &context, family, 1, &["value"], default, report)?;
                let resolved = resolve_scalar(raw);
                let keys = resolved
                    .into_iter()
                    .map(|k| {
                        let value = match axis {
                            Axes::Y => Vec2::new(default, k.value),
                            _ => Vec2::new(k.value, default),
                        };
                        Vec2Key { time: k.time, value, interp_x: k.interp, interp_y: k.interp }
                    })
                    .collect();
                anim.timelines.push(kind.build(bone, axis, keys));
            }
        }
        if let Some(keys) = f.get("inherit") {
            anim.timelines.push(Timeline::BoneInherit { bone, keys: read_inherit_keys(keys, &context, report) });
        }
        f.finish(report);
    }
    Ok(())
}

/// A key with a mode that cannot be read is left out, so the one before it holds.
fn read_inherit_keys(value: &Value, context: &str, report: &mut LoadReport) -> Vec<InheritKey> {
    let mut keys = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let mut f = Fields::new(key, format!("{context}.inherit[{i}]"));
        let time = f.f32("time", 0.0);
        match f.get("inherit") {
            None => keys.push(InheritKey { time, inherit: TransformInherit::Normal }),
            Some(mode) => match mode.as_str().and_then(TransformInherit::parse) {
                Some(inherit) => keys.push(InheritKey { time, inherit }),
                None => report.note(format!("{}: unknown inherit mode {mode}, key skipped", f.context())),
            },
        }
        f.finish(report);
    }
    sort_by_time(&mut keys, &format!("{context}.inherit"), report, |k| k.time);
    keys
}

#[derive(Clone, Copy)]
enum TranslateKind {
    Translate,
    Scale,
    Shear,
}

impl TranslateKind {
    fn build(self, bone: BoneId, axes: Axes, keys: Vec<Vec2Key>) -> Timeline {
        match self {
            TranslateKind::Translate => Timeline::BoneTranslate { bone, axes, keys },
            TranslateKind::Scale => Timeline::BoneScale { bone, axes, keys },
            TranslateKind::Shear => Timeline::BoneShear { bone, axes, keys },
        }
    }
}

// ---------------------------------------------------------------- slots

fn read_slot_timelines(
    value: &Value,
    context: &str,
    ir: &SpineIr,
    family: SpineFamily,
    anim: &mut Animation,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    for (slot_name, channels) in Fields::new(value, context).entries() {
        let Some(slot) = ir.slot_by_name(slot_name) else {
            report.warn(Degradation::MissingReference { kind: "slot".into(), name: slot_name.clone() });
            continue;
        };
        let context = format!("{context}.slots.{slot_name}");
        let mut f = Fields::new(channels, context.clone());

        if let Some(keys) = f.get("attachment") {
            anim.timelines.push(Timeline::SlotAttachment { slot, keys: read_attachment_keys(keys, &context, report) });
        }

        // `color` is the 3.x spelling of `rgba`.
        for (key, channels) in
            [("color", ColorChannels::Rgba), ("rgba", ColorChannels::Rgba), ("rgb", ColorChannels::Rgb)]
        {
            if let Some(keys) = f.get(key) {
                let raw = read_color_keys(keys, &context, family, channels, report)?;
                anim.timelines.push(Timeline::SlotColor { slot, channels, keys: resolve_color(raw, channels) });
            }
        }

        if let Some(keys) = f.get("alpha") {
            let raw = read_scalar_keys(keys, &context, family, 1, &["value", "color"], 0.0, report)?;
            anim.timelines.push(Timeline::SlotAlpha { slot, keys: resolve_scalar(raw) });
        }

        // `twoColor` is the 3.x spelling of `rgba2`.
        for (key, channels) in
            [("twoColor", ColorChannels::Rgba), ("rgba2", ColorChannels::Rgba), ("rgb2", ColorChannels::Rgb)]
        {
            if let Some(keys) = f.get(key) {
                let raw = read_two_color_keys(keys, &context, family, channels, report)?;
                anim.timelines.push(Timeline::SlotTwoColor { slot, channels, keys: resolve_two_color(raw, channels) });
            }
        }
        f.finish(report);
    }
    Ok(())
}

fn read_attachment_keys(value: &Value, context: &str, report: &mut LoadReport) -> Vec<AttachmentKey> {
    let mut keys = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let mut f = Fields::new(key, format!("{context}.attachment[{i}]"));
        let time = f.f32("time", 0.0);
        // A null name hides the slot, which is different from the key being absent.
        let name = f.get("name").and_then(|v| v.as_str()).map(str::to_string);
        f.finish(report);
        keys.push(AttachmentKey { time, name });
    }
    sort_by_time(&mut keys, &format!("{context}.attachment"), report, |k| k.time);
    keys
}

// ---------------------------------------------------------------- constraints

fn read_ik_timelines(
    value: &Value,
    context: &str,
    ir: &SpineIr,
    family: SpineFamily,
    anim: &mut Animation,
    report: &mut LoadReport,
) {
    for (name, keys) in Fields::new(value, context).entries() {
        let Some(index) = ir.ik_constraints.iter().position(|c| c.name == *name) else {
            report.warn(Degradation::MissingReference { kind: "ik constraint".into(), name: name.clone() });
            continue;
        };
        let context = format!("{context}.ik.{name}");
        let mut raw: Vec<RawKey<RawIk>> = Vec::new();
        for (i, key) in array_of(keys).iter().enumerate() {
            let mut f = Fields::new(key, format!("{context}[{i}]"));
            let time = f.f32("time", 0.0);
            let mix = f.f32("mix", 1.0);
            let softness = f.f32("softness", 0.0);
            let bend = f.bool("bendPositive", true);
            let compress = f.bool("compress", false);
            let stretch = f.bool("stretch", false);
            let curve = read_raw_curve(&mut f, family, 2, report);
            f.finish(report);
            raw.push(RawKey { time, value: RawIk { mix, softness, bend_positive: bend, compress, stretch }, curve });
        }
        sort_by_time(&mut raw, &context, report, |k| k.time);
        let keys = resolve_ik(raw);
        anim.timelines
            .push(Timeline::IkConstraint { constraint: a2d_core::ir::ids::IkConstraintId(index as u16), keys });
    }
}

fn read_transform_timelines(
    value: &Value,
    context: &str,
    ir: &SpineIr,
    family: SpineFamily,
    anim: &mut Animation,
    report: &mut LoadReport,
) {
    for (name, keys) in Fields::new(value, context).entries() {
        let Some(index) = ir.transform_constraints.iter().position(|c| c.name == *name) else {
            report.warn(Degradation::MissingReference { kind: "transform constraint".into(), name: name.clone() });
            continue;
        };
        let context = format!("{context}.transform.{name}");
        let mut raw: Vec<RawKey<[f32; 6]>> = Vec::new();
        for (i, key) in array_of(keys).iter().enumerate() {
            let mut f = Fields::new(key, format!("{context}[{i}]"));
            let time = f.f32("time", 0.0);
            // Spine 3.x groups translate/scale into single mixes; 4.x splits
            // them per axis. Reading both spellings makes the IR uniform.
            let legacy_translate = f.opt_f32("translateMix");
            let legacy_scale = f.opt_f32("scaleMix");
            let legacy_rotate = f.opt_f32("rotateMix");
            let legacy_shear = f.opt_f32("shearMix");
            // 4.x leaves out a y mix that is the same as the x mix.
            let mix_x = f.opt_f32("mixX").or(legacy_translate).unwrap_or(1.0);
            let mix_scale_x = f.opt_f32("mixScaleX").or(legacy_scale).unwrap_or(1.0);
            let mix = [
                f.opt_f32("mixRotate").or(legacy_rotate).unwrap_or(1.0),
                mix_x,
                f.f32("mixY", mix_x),
                mix_scale_x,
                f.f32("mixScaleY", mix_scale_x),
                f.opt_f32("mixShearY").or(legacy_shear).unwrap_or(1.0),
            ];
            let curve = read_raw_curve(&mut f, family, 6, report);
            f.finish(report);
            raw.push(RawKey { time, value: mix, curve });
        }
        sort_by_time(&mut raw, &context, report, |k| k.time);
        let keys = resolve_transform(raw);
        anim.timelines.push(Timeline::TransformConstraint {
            constraint: a2d_core::ir::ids::TransformConstraintId(index as u16),
            keys,
        });
    }
}

fn read_path_timelines(
    value: &Value,
    context: &str,
    ir: &SpineIr,
    family: SpineFamily,
    anim: &mut Animation,
    report: &mut LoadReport,
) {
    for (name, channels) in Fields::new(value, context).entries() {
        let Some(index) = ir.path_constraints.iter().position(|c| c.name == *name) else {
            report.warn(Degradation::MissingReference { kind: "path constraint".into(), name: name.clone() });
            continue;
        };
        let id = a2d_core::ir::ids::PathConstraintId(index as u16);
        let context = format!("{context}.path.{name}");
        let mut f = Fields::new(channels, context.clone());

        for (key, make) in [("position", 0usize), ("spacing", 1usize)] {
            if let Some(keys) = f.get(key) {
                match read_scalar_keys(keys, &context, family, 1, &["position", "spacing", "value"], 0.0, report) {
                    Ok(raw) => {
                        let resolved = resolve_scalar(raw);
                        anim.timelines.push(if make == 0 {
                            Timeline::PathPosition { constraint: id, keys: resolved }
                        } else {
                            Timeline::PathSpacing { constraint: id, keys: resolved }
                        });
                    }
                    Err(e) => report.note(format!("{context}.{key}: {e}")),
                }
            }
        }

        if let Some(keys) = f.get("mix") {
            let mut raw: Vec<RawKey<[f32; 3]>> = Vec::new();
            for (i, key) in array_of(keys).iter().enumerate() {
                let mut kf = Fields::new(key, format!("{context}.mix[{i}]"));
                let time = kf.f32("time", 0.0);
                let legacy_translate = kf.opt_f32("translateMix");
                let legacy_rotate = kf.opt_f32("rotateMix");
                let mix_x = kf.opt_f32("mixX").or(legacy_translate).unwrap_or(1.0);
                let mix = [kf.opt_f32("mixRotate").or(legacy_rotate).unwrap_or(1.0), mix_x, kf.f32("mixY", mix_x)];
                let curve = read_raw_curve(&mut kf, family, 3, report);
                kf.finish(report);
                raw.push(RawKey { time, value: mix, curve });
            }
            sort_by_time(&mut raw, &context, report, |k| k.time);
            let keys = resolve_path_mix(raw);
            anim.timelines.push(Timeline::PathMix { constraint: id, keys });
        }
        f.finish(report);
    }
}

/// The key, property, range and stand-in for an unusable value of each physics
/// timeline, shared with the binary decoder.
pub(crate) const PHYSICS_KEYS: [(&str, PhysicsProperty, (f32, f32), f32); 7] = [
    ("inertia", PhysicsProperty::Inertia, ANY, 1.0),
    ("strength", PhysicsProperty::Strength, ZERO_UP, 100.0),
    ("damping", PhysicsProperty::Damping, (0.0, 1.0), 1.0),
    ("mass", PhysicsProperty::Mass, ABOVE_ZERO, 1.0),
    ("wind", PhysicsProperty::Wind, ANY, 0.0),
    ("gravity", PhysicsProperty::Gravity, ANY, 0.0),
    ("mix", PhysicsProperty::Mix, ANY, 1.0),
];

/// Spine 4.2. The name `""` stands for every constraint.
fn read_physics_timelines(
    value: &Value,
    context: &str,
    ir: &SpineIr,
    family: SpineFamily,
    anim: &mut Animation,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    if !value.is_object() {
        report.note(format!("{context}.physics: expected an object of constraints, found {}", json_type(value)));
        return Ok(());
    }
    for (name, channels) in Fields::new(value, context).entries() {
        let constraint = if name.is_empty() {
            None
        } else {
            let index = ir.physics_constraints.iter().position(|c| c.name == *name);
            let Some(id) = index.and_then(PhysicsConstraintId::from_index) else {
                report.warn(Degradation::MissingReference { kind: "physics constraint".into(), name: name.clone() });
                continue;
            };
            Some(id)
        };
        let context = format!("{context}.physics.{name}");
        if !channels.is_object() {
            report.note(format!("{context}: expected an object of timelines, found {}", json_type(channels)));
            continue;
        }
        let mut f = Fields::new(channels, context.clone());
        let is_array = |keys: &Value, what: &str, report: &mut LoadReport| {
            if !keys.is_array() {
                report.note(format!("{context}.{what}: expected an array of keys, found {}", json_type(keys)));
            }
            keys.is_array()
        };

        for (key, property, range, fallback) in PHYSICS_KEYS {
            let Some(keys) = f.get(key) else { continue };
            if !is_array(keys, key, report) {
                continue;
            }
            let context = format!("{context}.{key}");
            let mut raw = read_scalar_keys(keys, &context, family, 1, &["value"], 0.0, report)?;
            for k in &mut raw {
                k.value = usable(k.value, range, fallback, &context, "value", report);
            }
            anim.timelines.push(Timeline::Physics { constraint, property, keys: resolve_scalar(raw) });
        }

        if let Some(keys) = f.get("reset").filter(|keys| is_array(keys, "reset", report)) {
            let mut times = Vec::new();
            for (i, key) in array_of(keys).iter().enumerate() {
                let mut kf = Fields::new(key, format!("{context}.reset[{i}]"));
                times.push(kf.f32("time", 0.0));
                kf.finish(report);
            }
            sort_by_time(&mut times, &format!("{context}.reset"), report, |t| *t);
            anim.timelines.push(Timeline::PhysicsReset { constraint, times });
        }
        f.finish(report);
    }
    Ok(())
}

// ---------------------------------------------------------------- deform

fn read_deform_timelines(
    value: &Value,
    named: bool,
    context: &str,
    ir: &SpineIr,
    family: SpineFamily,
    anim: &mut Animation,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    for (skin_name, slots) in Fields::new(value, context).entries() {
        let Some(skin) = ir.skin_by_name(skin_name) else {
            report.warn(Degradation::MissingReference { kind: "skin".into(), name: skin_name.clone() });
            continue;
        };
        if !slots.is_object() {
            report.note(format!("{context}.{skin_name}: expected an object of slots, found {}", json_type(slots)));
            continue;
        }
        for (slot_name, attachments) in Fields::new(slots, context).entries() {
            let Some(slot) = ir.slot_by_name(slot_name) else {
                report.warn(Degradation::MissingReference { kind: "slot".into(), name: slot_name.clone() });
                continue;
            };
            if !attachments.is_object() {
                report.note(format!(
                    "{context}.{skin_name}.{slot_name}: expected an object of attachments, found {}",
                    json_type(attachments)
                ));
                continue;
            }
            for (att_name, keys) in Fields::new(attachments, context).entries() {
                let key = if named { "attachments" } else { "deform" };
                let path = format!("{context}.{key}.{skin_name}.{slot_name}.{att_name}");
                // 4.1 `attachments` holds named timelines; tolerate the 4.0 key array too.
                let keys = match keys {
                    Value::Object(timelines) if named => {
                        for (kind, value) in timelines {
                            match kind.as_str() {
                                "deform" => {}
                                "sequence" => match ir.resolve_attachment(skin, slot, att_name) {
                                    Some(attachment) => {
                                        let keys = read_sequence_keys(value, &format!("{path}.sequence"), report);
                                        anim.timelines.push(Timeline::Sequence { slot, skin, attachment, keys });
                                    }
                                    None => report.warn(Degradation::MissingReference {
                                        kind: "sequence target attachment".into(),
                                        name: format!("{skin_name}/{slot_name}/{att_name}"),
                                    }),
                                },
                                _ => report.note(format!("{path}: ignored unknown key `{kind}`")),
                            }
                        }
                        match timelines.get("deform") {
                            Some(keys) => keys,
                            None => continue,
                        }
                    }
                    other => other,
                };
                if !keys.is_array() {
                    report.note(format!("{path}: expected an array of deform keys, found {}", json_type(keys)));
                    continue;
                }
                let Some(attachment) = ir.resolve_attachment(skin, slot, att_name) else {
                    report.warn(Degradation::MissingReference {
                        kind: "deform target attachment".into(),
                        name: format!("{skin_name}/{slot_name}/{att_name}"),
                    });
                    continue;
                };
                let context = path;
                let deform_len =
                    ir.attachment(attachment).and_then(|a| a.kind.deformable_vertices()).map(|v| v.deform_len());
                let Some(deform_len) = deform_len else {
                    report.warn(Degradation::UnsupportedTimeline {
                        animation: anim.name.clone(),
                        kind: format!("deform on non-deformable attachment {att_name:?}"),
                    });
                    continue;
                };
                let keys = read_deform_keys(keys, &context, family, deform_len, report)?;
                anim.timelines.push(Timeline::Deform { slot, skin, attachment, keys });
            }
        }
    }
    Ok(())
}

fn read_sequence_keys(value: &Value, context: &str, report: &mut LoadReport) -> Vec<SequenceKey> {
    if !value.is_array() {
        report.note(format!("{context}: expected an array of sequence keys, found {}", json_type(value)));
    }
    // A key without a delay takes the one before it in the file.
    let mut delay = 0.0;
    let mut keys = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let mut f = Fields::new(key, format!("{context}[{i}]"));
        let mode = match f.str("mode").unwrap_or("hold") {
            "hold" => SequenceMode::Hold,
            "once" => SequenceMode::Once,
            "loop" => SequenceMode::Loop,
            "pingpong" => SequenceMode::PingPong,
            "onceReverse" => SequenceMode::OnceReverse,
            "loopReverse" => SequenceMode::LoopReverse,
            "pingpongReverse" => SequenceMode::PingPongReverse,
            other => {
                report.note(format!("{}: unknown sequence mode {other:?}, using hold", f.context()));
                SequenceMode::Hold
            }
        };
        delay = f.f32("delay", delay);
        let index = sequence_index(f.i32("index", 0), f.context(), report);
        keys.push(SequenceKey { time: f.f32("time", 0.0), mode, index, delay });
        f.finish(report);
    }
    sort_by_time(&mut keys, context, report, |k| k.time);
    keys
}

/// A negative frame number, which only a damaged file holds, becomes 0.
pub(crate) fn sequence_index(index: i32, context: &str, report: &mut LoadReport) -> u32 {
    u32::try_from(index).unwrap_or_else(|_| {
        report.warn(Degradation::ClampedValue {
            context: context.to_string(),
            field: "index".into(),
            detail: format!("{index} is before the first frame, using 0"),
        });
        0
    })
}

fn read_deform_keys(
    value: &Value,
    context: &str,
    family: SpineFamily,
    deform_len: usize,
    report: &mut LoadReport,
) -> Result<Vec<DeformKey>, DecodeError> {
    let mut raw: Vec<RawKey<(u32, Vec<f32>)>> = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let mut f = Fields::new(key, format!("{context}[{i}]"));
        let time = f.f32("time", 0.0);
        let offset = f.u32("offset", 0);
        let values = f.f32_array("vertices")?;
        if offset as usize + values.len() > deform_len {
            report.warn(Degradation::ClampedValue {
                context: context.to_string(),
                field: "vertices".into(),
                detail: format!(
                    "key {i} writes {} floats at offset {offset} but the attachment has {deform_len}",
                    values.len()
                ),
            });
        }
        let curve = read_raw_curve(&mut f, family, 1, report);
        f.finish(report);
        raw.push(RawKey { time, value: (offset, values), curve });
    }
    sort_by_time(&mut raw, context, report, |k| k.time);
    Ok(raw
        .iter()
        .enumerate()
        .map(|(i, k)| DeformKey {
            time: k.time,
            offset: k.value.0,
            values: k.value.1.clone(),
            // Deform curves ease the whole vertex set together, so the curve is
            // normalised against a synthetic 0..1 value span.
            interp: resolve_one(&k.curve, 0, k.time, 0.0, raw.get(i + 1).map(|n| (n.time, 1.0))),
        })
        .collect())
}

// ---------------------------------------------------------------- draw order & events

fn read_draw_order(
    value: &Value,
    context: &str,
    ir: &SpineIr,
    anim: &mut Animation,
    draw_order_entries: &mut usize,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    let mut keys = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let mut f = Fields::new(key, format!("{context}.drawOrder[{i}]"));
        let time = f.f32("time", 0.0);
        let order = match f.get("offsets") {
            Some(offsets) => {
                count_draw_order_key(draw_order_entries, ir.slots.len())?;
                Some(apply_draw_order_offsets(offsets, ir, context, report))
            }
            None => None,
        };
        f.finish(report);
        keys.push(DrawOrderKey { time, order });
    }
    sort_by_time(&mut keys, &format!("{context}.drawOrder"), report, |k| k.time);
    anim.timelines.push(Timeline::DrawOrder { keys });
    Ok(())
}

/// The most slot entries that a file's draw-order keys may expand to. The
/// largest of 555 real packages holds about 25,000.
const MAX_DRAW_ORDER_ENTRIES: usize = 1 << 24;

/// Counts one key's expansion, before it is allocated: a key that moves one
/// slot still lists every slot. `total` runs over the whole file.
pub(crate) fn count_draw_order_key(total: &mut usize, slots: usize) -> Result<(), DecodeError> {
    *total = total.saturating_add(slots);
    if *total > MAX_DRAW_ORDER_ENTRIES {
        return Err(DecodeError::corrupt(format!(
            "draw-order keys list more than {MAX_DRAW_ORDER_ENTRIES} slots between them"
        )));
    }
    Ok(())
}

/// Turns Spine's sparse `{slot, offset}` list into an explicit draw order.
///
/// Spine stores only the slots that move. The reference algorithm removes those
/// slots from the setup order, places each at `setup_index + offset`, then fills
/// the gaps with the untouched slots in their original order.
fn apply_draw_order_offsets(offsets: &Value, ir: &SpineIr, context: &str, report: &mut LoadReport) -> Vec<SlotId> {
    let n = ir.slots.len();
    let mut result: Vec<Option<SlotId>> = vec![None; n];
    let mut unchanged: Vec<SlotId> = Vec::with_capacity(n);
    let mut moved = vec![false; n];

    let mut placements: Vec<(usize, SlotId)> = Vec::new();
    for entry in array_of(offsets) {
        let mut f = Fields::new(entry, context);
        let Some(name) = f.str("slot") else {
            report.note(format!("{context}: draw order entry without a slot name"));
            continue;
        };
        let Some(slot) = ir.slot_by_name(name) else {
            report.warn(Degradation::MissingReference { kind: "slot".into(), name: name.to_string() });
            continue;
        };
        let offset = f.i32("offset", 0);
        f.finish(report);
        let target = slot.index() as i64 + offset as i64;
        if target < 0 || target as usize >= n {
            report.warn(Degradation::ClampedValue {
                context: context.to_string(),
                field: "drawOrder offset".into(),
                detail: format!("slot {name:?} offset {offset} lands outside the slot range"),
            });
            continue;
        }
        moved[slot.index()] = true;
        placements.push((target as usize, slot));
    }

    for (i, _) in ir.slots.iter().enumerate() {
        if !moved[i] {
            if let Some(id) = SlotId::from_index(i) {
                unchanged.push(id);
            }
        }
    }

    for (target, slot) in placements {
        if result[target].is_some() {
            report.warn(Degradation::ClampedValue {
                context: context.to_string(),
                field: "drawOrder offset".into(),
                detail: format!("two slots claim draw position {target}"),
            });
            continue;
        }
        result[target] = Some(slot);
    }

    let mut fill = unchanged.into_iter();
    result.into_iter().map(|slot| slot.or_else(|| fill.next()).unwrap_or(SlotId(0))).collect()
}

fn read_events(value: &Value, context: &str, ir: &SpineIr, anim: &mut Animation, report: &mut LoadReport) {
    let mut keys = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let mut f = Fields::new(key, format!("{context}.events[{i}]"));
        let time = f.f32("time", 0.0);
        let Some(name) = f.str("name") else {
            report.note(format!("{context}.events[{i}]: event without a name"));
            continue;
        };
        let Some(index) = ir.events.iter().position(|e| e.name == name) else {
            report.warn(Degradation::MissingReference { kind: "event".into(), name: name.to_string() });
            continue;
        };
        let default = &ir.events[index];
        let key = EventKey {
            time,
            event: EventId(index as u16),
            int_value: f.i32("int", default.int_value),
            float_value: f.f32("float", default.float_value),
            string_value: f.string("string"),
            volume: f.f32("volume", default.volume),
            balance: f.f32("balance", default.balance),
        };
        f.finish(report);
        keys.push(key);
    }
    sort_by_time(&mut keys, &format!("{context}.events"), report, |k| k.time);
    anim.timelines.push(Timeline::Event { keys });
}

// ---------------------------------------------------------------- shared key readers

fn read_scalar_keys(
    value: &Value,
    context: &str,
    family: SpineFamily,
    components: usize,
    value_keys: &[&'static str],
    default: f32,
    report: &mut LoadReport,
) -> Result<Vec<RawKey<f32>>, DecodeError> {
    let mut raw = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let mut f = Fields::new(key, format!("{context}[{i}]"));
        let time = f.f32("time", 0.0);
        // Try each spelling; every one is marked consumed so that the unused
        // spellings are not reported as unknown keys.
        let mut found = None;
        for name in value_keys {
            let v = f.opt_f32(name);
            if found.is_none() {
                found = v;
            }
        }
        let curve = read_raw_curve(&mut f, family, components, report);
        f.finish(report);
        raw.push(RawKey { time, value: found.unwrap_or(default), curve });
    }
    sort_by_time(&mut raw, context, report, |k| k.time);
    Ok(raw)
}

fn read_vec2_keys(
    value: &Value,
    context: &str,
    family: SpineFamily,
    default: f32,
    report: &mut LoadReport,
) -> Result<Vec<RawKey<Vec2>>, DecodeError> {
    let mut raw = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let mut f = Fields::new(key, format!("{context}[{i}]"));
        let time = f.f32("time", 0.0);
        let v = Vec2::new(f.f32("x", default), f.f32("y", default));
        let curve = read_raw_curve(&mut f, family, 2, report);
        f.finish(report);
        raw.push(RawKey { time, value: v, curve });
    }
    sort_by_time(&mut raw, context, report, |k| k.time);
    Ok(raw)
}

fn read_color_keys(
    value: &Value,
    context: &str,
    family: SpineFamily,
    channels: ColorChannels,
    report: &mut LoadReport,
) -> Result<Vec<RawKey<Rgba>>, DecodeError> {
    let mut raw = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let ctx = format!("{context}[{i}]");
        let mut f = Fields::new(key, ctx.clone());
        let time = f.f32("time", 0.0);
        let color = read_hex(&mut f, "color", Rgba::WHITE, &ctx, report);
        let curve = read_raw_curve(&mut f, family, channels.component_count(), report);
        f.finish(report);
        raw.push(RawKey { time, value: color, curve });
    }
    sort_by_time(&mut raw, context, report, |k| k.time);
    Ok(raw)
}

fn read_two_color_keys(
    value: &Value,
    context: &str,
    family: SpineFamily,
    channels: ColorChannels,
    report: &mut LoadReport,
) -> Result<Vec<RawKey<(Rgba, Rgb)>>, DecodeError> {
    let mut raw = Vec::new();
    for (i, key) in array_of(value).iter().enumerate() {
        let ctx = format!("{context}[{i}]");
        let mut f = Fields::new(key, ctx.clone());
        let time = f.f32("time", 0.0);
        let light = read_hex(&mut f, "light", Rgba::WHITE, &ctx, report);
        let dark = read_hex(&mut f, "dark", Rgba::new(0.0, 0.0, 0.0, 1.0), &ctx, report).rgb();
        let curve = read_raw_curve(&mut f, family, channels.component_count() + 3, report);
        f.finish(report);
        raw.push(RawKey { time, value: (light, dark), curve });
    }
    sort_by_time(&mut raw, context, report, |k| k.time);
    Ok(raw)
}

fn read_hex(f: &mut Fields<'_>, key: &'static str, default: Rgba, context: &str, report: &mut LoadReport) -> Rgba {
    match f.str(key) {
        None => default,
        Some(hex) => match Rgba::from_hex(hex) {
            Some(c) => c,
            None => {
                report.note(format!("{context}: malformed `{key}` value {hex:?}, using the default"));
                default
            }
        },
    }
}

// ---------------------------------------------------------------- curve resolution

pub(crate) fn resolve_scalar(raw: Vec<RawKey<f32>>) -> Vec<ScalarKey> {
    let raw = separate(raw, |v| [v]);
    raw.iter()
        .enumerate()
        .map(|(i, k)| ScalarKey {
            time: k.time,
            value: k.value,
            interp: resolve_one(&k.curve, 0, k.time, k.value, raw.get(i + 1).map(|n| (n.time, n.value))),
        })
        .collect()
}

pub(crate) fn resolve_vec2(raw: Vec<RawKey<Vec2>>) -> Vec<Vec2Key> {
    let raw = separate(raw, |v| [&mut v.x, &mut v.y]);
    raw.iter()
        .enumerate()
        .map(|(i, k)| {
            let next = raw.get(i + 1);
            Vec2Key {
                time: k.time,
                value: k.value,
                interp_x: resolve_one(&k.curve, 0, k.time, k.value.x, next.map(|n| (n.time, n.value.x))),
                interp_y: resolve_one(&k.curve, 1, k.time, k.value.y, next.map(|n| (n.time, n.value.y))),
            }
        })
        .collect()
}

pub(crate) fn resolve_color(raw: Vec<RawKey<Rgba>>, channels: ColorChannels) -> Vec<ColorKey> {
    let raw = separate(raw, |v| [&mut v.r, &mut v.g, &mut v.b, &mut v.a]);
    raw.iter()
        .enumerate()
        .map(|(i, k)| {
            let next = raw.get(i + 1);
            let comps = k.value.to_array();
            let mut interp = [Interpolation::Linear; 4];
            for (c, slot) in interp.iter_mut().enumerate() {
                // An `rgb` timeline has no alpha curve; alpha keeps linear.
                if c == 3 && !channels.has_alpha() {
                    continue;
                }
                *slot = resolve_one(&k.curve, c, k.time, comps[c], next.map(|n| (n.time, n.value.to_array()[c])));
            }
            ColorKey { time: k.time, value: k.value, interp }
        })
        .collect()
}

pub(crate) fn resolve_two_color(raw: Vec<RawKey<(Rgba, Rgb)>>, channels: ColorChannels) -> Vec<TwoColorKey> {
    let raw = if channels.has_alpha() {
        separate(raw, |(l, d)| [&mut l.r, &mut l.g, &mut l.b, &mut l.a, &mut d.r, &mut d.g, &mut d.b])
    } else {
        separate(raw, |(l, d)| [&mut l.r, &mut l.g, &mut l.b, &mut d.r, &mut d.g, &mut d.b])
    };
    let light_components = channels.component_count();
    raw.iter()
        .enumerate()
        .map(|(i, k)| {
            let next = raw.get(i + 1);
            let light = k.value.0.to_array();
            let dark = k.value.1.to_array();
            let mut interp_light = [Interpolation::Linear; 4];
            for (c, slot) in interp_light.iter_mut().enumerate().take(light_components) {
                *slot = resolve_one(&k.curve, c, k.time, light[c], next.map(|n| (n.time, n.value.0.to_array()[c])));
            }
            let mut interp_dark = [Interpolation::Linear; 3];
            for (c, slot) in interp_dark.iter_mut().enumerate() {
                *slot = resolve_one(
                    &k.curve,
                    light_components + c,
                    k.time,
                    dark[c],
                    next.map(|n| (n.time, n.value.1.to_array()[c])),
                );
            }
            TwoColorKey { time: k.time, light: k.value.0, dark: k.value.1, interp_light, interp_dark }
        })
        .collect()
}

pub(crate) fn resolve_ik(raw: Vec<RawKey<RawIk>>) -> Vec<IkKey> {
    let raw = separate(raw, |v| [&mut v.mix, &mut v.softness]);
    raw.iter()
        .enumerate()
        .map(|(i, k)| {
            let next = raw.get(i + 1);
            IkKey {
                time: k.time,
                mix: k.value.mix,
                softness: k.value.softness,
                bend_positive: k.value.bend_positive,
                compress: k.value.compress,
                stretch: k.value.stretch,
                interp: [
                    resolve_one(&k.curve, 0, k.time, k.value.mix, next.map(|n| (n.time, n.value.mix))),
                    resolve_one(&k.curve, 1, k.time, k.value.softness, next.map(|n| (n.time, n.value.softness))),
                ],
            }
        })
        .collect()
}

pub(crate) fn resolve_transform(raw: Vec<RawKey<[f32; 6]>>) -> Vec<TransformKey> {
    let raw = separate(raw, |v| v.each_mut());
    raw.iter()
        .enumerate()
        .map(|(i, k)| TransformKey {
            time: k.time,
            mix_rotate: k.value[0],
            mix_x: k.value[1],
            mix_y: k.value[2],
            mix_scale_x: k.value[3],
            mix_scale_y: k.value[4],
            mix_shear_y: k.value[5],
            interp: resolve_each(k, raw.get(i + 1)),
        })
        .collect()
}

pub(crate) fn resolve_path_mix(raw: Vec<RawKey<[f32; 3]>>) -> Vec<PathMixKey> {
    let raw = separate(raw, |v| v.each_mut());
    raw.iter()
        .enumerate()
        .map(|(i, k)| PathMixKey {
            time: k.time,
            mix_rotate: k.value[0],
            mix_x: k.value[1],
            mix_y: k.value[2],
            interp: resolve_each(k, raw.get(i + 1)),
        })
        .collect()
}

/// Puts a key in front of each one that a curve only reaches by [`keep_apart`]:
/// at the same time, with the moved values. The curve runs to that key, and from
/// its time on the values are again exactly as written, which matters for a zero
/// that turns something off. `values` lists a key's values in the order of their
/// curves.
fn separate<V: Clone, const N: usize>(raw: Vec<RawKey<V>>, values: impl Fn(&mut V) -> [&mut f32; N]) -> Vec<RawKey<V>> {
    let mut keys: Vec<RawKey<V>> = Vec::with_capacity(raw.len());
    for next in raw {
        if let Some(key) = keys.last_mut() {
            let mut end = next.value.clone();
            let mut moved = false;
            for (c, (v0, v1)) in values(&mut key.value).into_iter().zip(values(&mut end)).enumerate() {
                moved |= keep_apart(&key.curve, c, *v0, v1);
            }
            if moved {
                keys.push(RawKey { time: next.time, value: end, curve: RawCurve::Linear });
            }
        }
        keys.push(next);
    }
    keys
}

/// One curve for each value of a key.
fn resolve_each<const N: usize>(k: &RawKey<[f32; N]>, next: Option<&RawKey<[f32; N]>>) -> [Interpolation; N] {
    std::array::from_fn(|c| resolve_one(&k.curve, c, k.time, k.value[c], next.map(|n| (n.time, n.value[c]))))
}

/// Resolves one component's curve, defaulting to linear for the final keyframe.
fn resolve_one(raw: &RawCurve, component: usize, t0: f32, v0: f32, next: Option<(f32, f32)>) -> Interpolation {
    match next {
        // The last keyframe has nothing to ease into. Stepped still matters,
        // because it holds the value for the rest of the animation.
        None => match raw {
            RawCurve::Stepped => Interpolation::Stepped,
            _ => Interpolation::Linear,
        },
        Some((t1, v1)) => resolve(raw, component, t0, v0, t1, v1),
    }
}

pub(super) fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn array_of(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}

/// Sorts keyframes by time, stably.
///
/// Exports are normally already sorted, but a hand-edited or tool-merged file
/// may not be, and every timeline lookup binary searches. Keys of a damaged file
/// whose time is no number, or infinite, are dropped: they have no place in the
/// order, and as the last key they would give the animation its length.
fn sort_by_time<T>(keys: &mut Vec<T>, context: &str, report: &mut LoadReport, time: impl Fn(&T) -> f32) {
    let all = keys.len();
    keys.retain(|key| time(key).is_finite());
    if keys.len() < all {
        report.note(format!("{context}: dropped {} keys without a usable time", all - keys.len()));
    }
    keys.sort_by(|a, b| time(a).partial_cmp(&time(b)).unwrap_or(std::cmp::Ordering::Equal));
}

/// Re-exported for the binary decoder, which shares the draw-order algorithm.
pub(crate) fn draw_order_from_offsets(setup_len: usize, moves: &[(SlotId, i32)]) -> Option<Vec<SlotId>> {
    let n = setup_len;
    let mut result: Vec<Option<SlotId>> = vec![None; n];
    let mut moved = vec![false; n];
    for (slot, offset) in moves {
        let target = slot.index() as i64 + *offset as i64;
        if target < 0 || target as usize >= n {
            return None;
        }
        moved[slot.index()] = true;
        if result[target as usize].is_some() {
            return None;
        }
        result[target as usize] = Some(*slot);
    }
    let mut fill = (0..n).filter(|i| !moved[*i]).filter_map(SlotId::from_index);
    Some(result.into_iter().map(|s| s.or_else(|| fill.next()).unwrap_or(SlotId(0))).collect())
}

/// For the tests of both decoders: the time of every key and its values, in the
/// order of their curves.
#[cfg(test)]
pub(crate) fn key_values(timeline: &Timeline) -> Vec<(f32, Vec<f32>)> {
    match timeline {
        Timeline::BoneRotate { keys, .. } | Timeline::SlotAlpha { keys, .. } => {
            keys.iter().map(|k| (k.time, vec![k.value])).collect()
        }
        Timeline::BoneTranslate { keys, .. } => keys.iter().map(|k| (k.time, vec![k.value.x, k.value.y])).collect(),
        Timeline::SlotColor { keys, channels, .. } => {
            keys.iter().map(|k| (k.time, k.value.to_array()[..channels.component_count()].to_vec())).collect()
        }
        Timeline::SlotTwoColor { keys, channels, .. } => keys
            .iter()
            .map(|k| (k.time, [&k.light.to_array()[..channels.component_count()], &k.dark.to_array()].concat()))
            .collect(),
        Timeline::IkConstraint { keys, .. } => keys.iter().map(|k| (k.time, vec![k.mix, k.softness])).collect(),
        Timeline::TransformConstraint { keys, .. } => keys
            .iter()
            .map(|k| (k.time, vec![k.mix_rotate, k.mix_x, k.mix_y, k.mix_scale_x, k.mix_scale_y, k.mix_shear_y]))
            .collect(),
        Timeline::PathMix { keys, .. } => keys.iter().map(|k| (k.time, vec![k.mix_rotate, k.mix_x, k.mix_y])).collect(),
        other => panic!("no values for {other:?}"),
    }
}

/// For the same tests: `timeline` was written with two keys whose values are all
/// 1, a second apart, where only the curve of value `swing` leaves that 1.
#[cfg(test)]
pub(crate) fn assert_kept_apart(timeline: &Timeline, swing: usize) {
    let keys = key_values(timeline);
    assert_eq!(keys.iter().map(|k| k.0).collect::<Vec<_>>(), [0.0, 1.0, 1.0], "{timeline:?}");
    let swing = swing % keys[0].1.len();
    for (i, (_, values)) in keys.iter().enumerate() {
        for (c, v) in values.iter().enumerate() {
            let moved = i == 1 && c == swing;
            assert!((*v != 1.0) == moved && (v - 1.0).abs() < 1e-5, "key {i} value {c}: {timeline:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::ir::spine::{Bone, EventData, Skin, Slot};
    use serde_json::json;

    fn base_ir() -> SpineIr {
        let mut ir = SpineIr {
            bones: vec![Bone::new("root", None), Bone::new("torso", Some(BoneId(0)))],
            slots: vec![Slot::new("body", BoneId(1)), Slot::new("head", BoneId(1)), Slot::new("hat", BoneId(1))],
            skins: vec![Skin::new("default")],
            events: vec![EventData {
                name: "footstep".into(),
                int_value: 1,
                float_value: 2.0,
                string_value: "left".into(),
                audio_path: None,
                volume: 1.0,
                balance: 0.0,
            }],
            ..Default::default()
        };
        ir.rebuild_derived();
        ir
    }

    fn decode(json: serde_json::Value, family: SpineFamily) -> (Animation, LoadReport) {
        let mut ir = base_ir();
        let mut report = LoadReport::new();
        read_animations(&json, &mut ir, family, &mut report).unwrap();
        (ir.animations.into_iter().next().expect("one animation"), report)
    }

    #[test]
    fn v3_rotate_uses_the_angle_key() {
        let (anim, report) = decode(
            json!({"idle": {"bones": {"torso": {"rotate": [{"time": 0, "angle": 0}, {"time": 1, "angle": 45}]}}}}),
            SpineFamily::V3,
        );
        assert_eq!(anim.name, "idle");
        assert_eq!(anim.duration, 1.0);
        match &anim.timelines[0] {
            Timeline::BoneRotate { bone, keys } => {
                assert_eq!(*bone, BoneId(1));
                assert_eq!(keys.len(), 2);
                assert_eq!(keys[1].value, 45.0);
            }
            other => panic!("expected a rotate timeline, got {other:?}"),
        }
        assert!(report.is_empty(), "{report}");
    }

    fn rotate_values(anim: &Animation) -> Vec<f32> {
        match &anim.timelines[0] {
            Timeline::BoneRotate { keys, .. } => keys.iter().map(|k| k.value).collect(),
            other => panic!("expected a rotate timeline, got {other:?}"),
        }
    }

    #[test]
    fn v3_rotate_keys_are_unwrapped_to_the_shortest_arc() {
        let (anim, _) = decode(
            json!({"idle": {"bones": {"torso": {"rotate": [{"time": 0, "angle": 10}, {"time": 1, "angle": 350}]}}}}),
            SpineFamily::V3,
        );
        assert_eq!(rotate_values(&anim), vec![10.0, -10.0]);
    }

    #[test]
    fn v3_rotate_keys_are_unwrapped_after_sorting_by_time() {
        let (anim, _) = decode(
            json!({"idle": {"bones": {"torso": {"rotate": [
                {"time": 1, "angle": 350}, {"time": 0, "angle": 10}
            ]}}}}),
            SpineFamily::V3,
        );
        assert_eq!(rotate_values(&anim), vec![10.0, -10.0]);
    }

    #[test]
    fn v4_rotate_keys_are_used_as_written() {
        let (anim, _) = decode(
            json!({"idle": {"bones": {"torso": {"rotate": [{"time": 0, "value": 10}, {"time": 1, "value": 350}]}}}}),
            SpineFamily::V4,
        );
        assert_eq!(rotate_values(&anim), vec![10.0, 350.0]);
    }

    #[test]
    fn v2_rotate_keys_are_left_unchanged_because_2x_is_unverified() {
        let (anim, _) = decode(
            json!({"idle": {"bones": {"torso": {"rotate": [{"time": 0, "angle": 10}, {"time": 1, "angle": 350}]}}}}),
            SpineFamily::V2,
        );
        assert_eq!(rotate_values(&anim), vec![10.0, 350.0]);
    }

    #[test]
    fn v4_rotate_uses_the_value_key() {
        let (anim, report) = decode(
            json!({"idle": {"bones": {"torso": {"rotate": [{"time": 0, "value": 0}, {"time": 1, "value": 45}]}}}}),
            SpineFamily::V4,
        );
        match &anim.timelines[0] {
            Timeline::BoneRotate { keys, .. } => assert_eq!(keys[1].value, 45.0),
            other => panic!("expected a rotate timeline, got {other:?}"),
        }
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn translate_reads_both_axes_and_defaults_them_to_zero() {
        let (anim, _) = decode(
            json!({"idle": {"bones": {"torso": {"translate": [{"time": 0, "x": 5}, {"time": 1, "y": 7}]}}}}),
            SpineFamily::V3,
        );
        match &anim.timelines[0] {
            Timeline::BoneTranslate { axes, keys, .. } => {
                assert_eq!(*axes, Axes::Both);
                assert_eq!(keys[0].value, Vec2::new(5.0, 0.0));
                assert_eq!(keys[1].value, Vec2::new(0.0, 7.0));
            }
            other => panic!("expected a translate timeline, got {other:?}"),
        }
    }

    #[test]
    fn scale_defaults_to_one_not_zero() {
        let (anim, _) =
            decode(json!({"idle": {"bones": {"torso": {"scale": [{"time": 0, "x": 2}]}}}}), SpineFamily::V3);
        match &anim.timelines[0] {
            Timeline::BoneScale { keys, .. } => assert_eq!(keys[0].value, Vec2::new(2.0, 1.0)),
            other => panic!("expected a scale timeline, got {other:?}"),
        }
    }

    #[test]
    fn v4_single_axis_timelines_carry_an_axis_mask() {
        let (anim, report) = decode(
            json!({"idle": {"bones": {"torso": {
                "translatex": [{"time": 0, "value": 3}],
                "scaley": [{"time": 0, "value": 2}]
            }}}}),
            SpineFamily::V4,
        );
        let mut seen = Vec::new();
        for t in &anim.timelines {
            match t {
                Timeline::BoneTranslate { axes, keys, .. } => {
                    assert_eq!(*axes, Axes::X);
                    assert_eq!(keys[0].value.x, 3.0);
                    seen.push("translatex");
                }
                Timeline::BoneScale { axes, keys, .. } => {
                    assert_eq!(*axes, Axes::Y);
                    assert_eq!(keys[0].value.y, 2.0);
                    // The unkeyed axis holds the channel's neutral value.
                    assert_eq!(keys[0].value.x, 1.0);
                    seen.push("scaley");
                }
                other => panic!("unexpected timeline {other:?}"),
            }
        }
        seen.sort_unstable();
        assert_eq!(seen, vec!["scaley", "translatex"]);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn a_timeline_for_an_unknown_bone_is_reported_not_fatal() {
        let (anim, report) = decode(json!({"idle": {"bones": {"ghost": {"rotate": [{"time": 0}]}}}}), SpineFamily::V3);
        assert!(anim.timelines.is_empty());
        assert!(report.to_string().contains("ghost"), "{report}");
    }

    #[test]
    fn v3_color_and_v4_rgba_produce_the_same_timeline() {
        for (family, key) in [(SpineFamily::V3, "color"), (SpineFamily::V4, "rgba")] {
            let (anim, report) =
                decode(json!({"idle": {"slots": {"body": {key: [{"time": 0, "color": "ff0000ff"}]}}}}), family);
            match &anim.timelines[0] {
                Timeline::SlotColor { slot, channels, keys } => {
                    assert_eq!(*slot, SlotId(0));
                    assert_eq!(*channels, ColorChannels::Rgba);
                    assert_eq!(keys[0].value, Rgba::new(1.0, 0.0, 0.0, 1.0));
                }
                other => panic!("expected a colour timeline, got {other:?}"),
            }
            assert!(report.is_empty(), "{report}");
        }
    }

    #[test]
    fn an_rgb_timeline_is_marked_as_leaving_alpha_alone() {
        let (anim, _) =
            decode(json!({"idle": {"slots": {"body": {"rgb": [{"time": 0, "color": "00ff00"}]}}}}), SpineFamily::V4);
        match &anim.timelines[0] {
            Timeline::SlotColor { channels, .. } => assert_eq!(*channels, ColorChannels::Rgb),
            other => panic!("expected a colour timeline, got {other:?}"),
        }
    }

    #[test]
    fn an_alpha_timeline_is_read_on_its_own() {
        let (anim, _) =
            decode(json!({"idle": {"slots": {"body": {"alpha": [{"time": 0.5, "value": 0.25}]}}}}), SpineFamily::V4);
        match &anim.timelines[0] {
            Timeline::SlotAlpha { keys, .. } => {
                assert_eq!(keys[0].time, 0.5);
                assert_eq!(keys[0].value, 0.25);
            }
            other => panic!("expected an alpha timeline, got {other:?}"),
        }
    }

    #[test]
    fn two_colour_timelines_read_light_and_dark() {
        for (family, key) in [(SpineFamily::V3, "twoColor"), (SpineFamily::V4, "rgba2")] {
            let (anim, report) = decode(
                json!({"idle": {"slots": {"body": {key: [{"time": 0, "light": "ff0000ff", "dark": "000080"}]}}}}),
                family,
            );
            match &anim.timelines[0] {
                Timeline::SlotTwoColor { keys, .. } => {
                    assert_eq!(keys[0].light, Rgba::new(1.0, 0.0, 0.0, 1.0));
                    assert!((keys[0].dark.b - 128.0 / 255.0).abs() < 1e-5);
                }
                other => panic!("expected a two-colour timeline, got {other:?}"),
            }
            assert!(report.is_empty(), "{report}");
        }
    }

    #[test]
    fn attachment_timelines_distinguish_hiding_from_naming() {
        let (anim, _) = decode(
            json!({"idle": {"slots": {"body": {"attachment": [
                {"time": 0, "name": "shirt"}, {"time": 1, "name": null}
            ]}}}}),
            SpineFamily::V3,
        );
        match &anim.timelines[0] {
            Timeline::SlotAttachment { keys, .. } => {
                assert_eq!(keys[0].name.as_deref(), Some("shirt"));
                assert_eq!(keys[1].name, None);
            }
            other => panic!("expected an attachment timeline, got {other:?}"),
        }
    }

    #[test]
    fn v3_transform_mixes_expand_into_the_per_axis_form() {
        let mut ir = base_ir();
        ir.transform_constraints.push(a2d_core::ir::spine::TransformConstraint {
            name: "tc".into(),
            order: 0,
            skin_required: false,
            bones: vec![BoneId(1)],
            target: BoneId(0),
            offset_rotation: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            offset_scale_x: 0.0,
            offset_scale_y: 0.0,
            offset_shear_y: 0.0,
            mix_rotate: 1.0,
            mix_x: 1.0,
            mix_y: 1.0,
            mix_scale_x: 1.0,
            mix_scale_y: 1.0,
            mix_shear_y: 1.0,
            relative: false,
            local: false,
            shortest_turn: true,
        });
        ir.rebuild_derived();
        let mut report = LoadReport::new();
        let json = json!({"idle": {"transform": {"tc": [
            {"time": 0, "rotateMix": 0.5, "translateMix": 0.25, "scaleMix": 0.75, "shearMix": 0.1}
        ]}}});
        read_animations(&json, &mut ir, SpineFamily::V3, &mut report).unwrap();
        match &ir.animations[0].timelines[0] {
            Timeline::TransformConstraint { keys, .. } => {
                let k = keys[0];
                assert_eq!(k.mix_rotate, 0.5);
                assert_eq!(k.mix_x, 0.25);
                assert_eq!(k.mix_y, 0.25);
                assert_eq!(k.mix_scale_x, 0.75);
                assert_eq!(k.mix_scale_y, 0.75);
                assert_eq!(k.mix_shear_y, 0.1);
            }
            other => panic!("expected a transform timeline, got {other:?}"),
        }
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn draw_order_offsets_expand_into_an_explicit_order() {
        // Move `hat` (index 2) back two places, to the front.
        let (anim, report) = decode(
            json!({"idle": {"drawOrder": [{"time": 0, "offsets": [{"slot": "hat", "offset": -2}]}]}}),
            SpineFamily::V3,
        );
        match &anim.timelines[0] {
            Timeline::DrawOrder { keys } => {
                let order = keys[0].order.as_ref().expect("offsets produce an explicit order");
                assert_eq!(order, &vec![SlotId(2), SlotId(0), SlotId(1)]);
            }
            other => panic!("expected a draw order timeline, got {other:?}"),
        }
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn a_draw_order_key_without_offsets_restores_the_setup_order() {
        let (anim, _) = decode(json!({"idle": {"drawOrder": [{"time": 0.5}]}}), SpineFamily::V3);
        match &anim.timelines[0] {
            Timeline::DrawOrder { keys } => assert!(keys[0].order.is_none()),
            other => panic!("expected a draw order timeline, got {other:?}"),
        }
    }

    #[test]
    fn an_out_of_range_draw_order_offset_is_reported() {
        let (_, report) = decode(
            json!({"idle": {"drawOrder": [{"time": 0, "offsets": [{"slot": "body", "offset": -5}]}]}}),
            SpineFamily::V3,
        );
        assert!(report.to_string().contains("outside"), "{report}");
    }

    #[test]
    fn events_inherit_their_declared_defaults() {
        let (anim, report) = decode(json!({"idle": {"events": [{"time": 0.5, "name": "footstep"}]}}), SpineFamily::V3);
        match &anim.timelines[0] {
            Timeline::Event { keys } => {
                assert_eq!(keys[0].event, EventId(0));
                assert_eq!(keys[0].int_value, 1);
                assert_eq!(keys[0].float_value, 2.0);
                assert_eq!(keys[0].string_value, None);
            }
            other => panic!("expected an event timeline, got {other:?}"),
        }
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn events_can_override_their_defaults() {
        let (anim, _) = decode(
            json!({"idle": {"events": [{"time": 0, "name": "footstep", "int": 9, "string": "right"}]}}),
            SpineFamily::V3,
        );
        match &anim.timelines[0] {
            Timeline::Event { keys } => {
                assert_eq!(keys[0].int_value, 9);
                assert_eq!(keys[0].string_value.as_deref(), Some("right"));
            }
            other => panic!("expected an event timeline, got {other:?}"),
        }
    }

    #[test]
    fn an_undeclared_event_is_reported_not_fatal() {
        let (anim, report) = decode(json!({"idle": {"events": [{"time": 0, "name": "explode"}]}}), SpineFamily::V3);
        assert!(anim.timelines.is_empty());
        assert!(report.to_string().contains("explode"), "{report}");
    }

    /// The standard sort may panic where the comparison is no order, as with times
    /// that are no numbers.
    #[test]
    fn keys_without_a_usable_time_are_dropped_and_reported() {
        let mut state = 1u32;
        let mut scrambled = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state >> 16
        };
        for _ in 0..50 {
            let mut keys: Vec<_> = (0..40)
                .map(|_| if scrambled() % 4 == 0 { json!({"time": "NaN"}) } else { json!({"time": scrambled() % 100}) })
                .collect();
            keys.extend([json!({"time": 1e39}), json!({"time": 100}), json!({"time": "NaN"})]);
            let usable = keys.iter().filter(|k| k["time"].is_u64()).count();
            let (anim, report) = decode(json!({"idle": {"bones": {"torso": {"rotate": keys}}}}), SpineFamily::V3);
            let times = match &anim.timelines[0] {
                Timeline::BoneRotate { keys, .. } => keys.iter().map(|k| k.time).collect::<Vec<_>>(),
                other => panic!("expected a rotate timeline, got {other:?}"),
            };
            assert!(times.is_sorted() && times.iter().all(|t| t.is_finite()), "{times:?}");
            assert_eq!(times.len(), usable);
            assert_eq!(anim.duration, 100.0);
            let dropped = format!("dropped {} keys without a usable time", 43 - usable);
            assert!(report.to_string().contains(&dropped), "{report}");
        }
    }

    #[test]
    fn keyframes_are_sorted_by_time() {
        let (anim, _) = decode(
            json!({"idle": {"bones": {"torso": {"rotate": [
                {"time": 2, "angle": 20}, {"time": 0, "angle": 0}, {"time": 1, "angle": 10}
            ]}}}}),
            SpineFamily::V3,
        );
        match &anim.timelines[0] {
            Timeline::BoneRotate { keys, .. } => {
                let times: Vec<f32> = keys.iter().map(|k| k.time).collect();
                assert_eq!(times, vec![0.0, 1.0, 2.0]);
            }
            other => panic!("expected a rotate timeline, got {other:?}"),
        }
    }

    #[test]
    fn the_last_keyframe_gets_a_linear_curve_but_keeps_stepped() {
        let (anim, _) = decode(
            json!({"idle": {"bones": {"torso": {"rotate": [
                {"time": 0, "angle": 0, "curve": "stepped"},
                {"time": 1, "angle": 10, "curve": "stepped"}
            ]}}}}),
            SpineFamily::V3,
        );
        match &anim.timelines[0] {
            Timeline::BoneRotate { keys, .. } => {
                assert_eq!(keys[0].interp, Interpolation::Stepped);
                assert_eq!(keys[1].interp, Interpolation::Stepped);
            }
            other => panic!("expected a rotate timeline, got {other:?}"),
        }
    }

    #[test]
    fn empty_timelines_are_dropped() {
        let (anim, _) = decode(json!({"idle": {"bones": {"torso": {"rotate": []}}}}), SpineFamily::V3);
        assert!(anim.timelines.is_empty());
        assert_eq!(anim.duration, 0.0);
    }

    #[test]
    fn unknown_animation_keys_are_reported() {
        let (_, report) = decode(json!({"idle": {"mysteryChannel": {}}}), SpineFamily::V4);
        assert!(report.to_string().contains("mysteryChannel"), "{report}");
    }

    #[test]
    fn draw_order_helper_rejects_conflicting_placements() {
        assert!(draw_order_from_offsets(3, &[(SlotId(0), 1), (SlotId(2), -1)]).is_none());
        assert!(draw_order_from_offsets(3, &[(SlotId(0), 9)]).is_none());
        assert_eq!(draw_order_from_offsets(3, &[(SlotId(2), -2)]), Some(vec![SlotId(2), SlotId(0), SlotId(1)]));
    }

    #[test]
    fn draw_order_keys_past_the_limit_are_refused_across_animations() {
        // 4,096 slots, so 4,096 keys are exactly the limit.
        let slots = (0..4096).map(|i| Slot::new(format!("s{i}"), BoneId(0))).collect();
        let mut ir = SpineIr { slots, ..base_ir() };
        let keys = |n: usize| {
            let mut keys = vec![json!({ "offsets": [] }); n];
            keys.push(json!({})); // no offsets, so nothing to expand
            json!({ "drawOrder": keys })
        };
        let mut read = |second: usize| {
            let json = json!({ "a": keys(2048), "b": keys(second) });
            read_animations(&json, &mut ir, SpineFamily::V3, &mut LoadReport::new())
        };
        read(2048).unwrap();
        let err = read(2049).unwrap_err().to_string();
        assert!(err.contains("draw-order keys"), "{err}");
    }
}
