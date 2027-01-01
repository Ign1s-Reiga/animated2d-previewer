//! Corruption sweep past decoding: a damaged `model.bin` that still decodes
//! must load into its runtime and play without panicking.
//!
//! The a2d-pack sweeps stop at `Package::decode_model`, yet about 40 percent of
//! mutations decode `Ok`, and such an IR can hold indices the runtime uses
//! directly (a bone parent, a constraint's bones, a timeline target, a drawable
//! or parameter index). A panic there would take the viewer down on a damaged
//! package (CLAUDE.md section 4, rule 13).
//!
//! Like the desktop viewer, this does not validate before loading: the point is
//! what a damaged package does to the viewer. `Err` from any call is fine; a
//! panic is not.
//!
//! Fixtures: Spine is a 3.8 JSON skeleton authored here that touches every
//! constraint kind and the attachment and timeline types the runtime indexes
//! (the a2d-pack `rich_ir` is private to that crate and is a layout fixture, not a
//! playable rig). Cubism is the a2d-pack layout fixtures (base, motions, glue,
//! physics, handovers, look, hit areas), shared through `a2d_pack::testing`, so
//! they are the same IRs the pack sweeps use.

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use a2d_core::ir::ids::{AttachmentId, BoneId, PhysicsConstraintId};
use a2d_core::ir::spine::{
    AttachmentKind, InheritKey, PhysicsConstraint, PhysicsProperty, ScalarKey, Sequence, SequenceKey, SequenceMode,
    SpineIr, Timeline, TransformInherit, DEFAULT_SKIN,
};
use a2d_core::sweep::sweep;
use a2d_core::{AnimatedModel, Interpolation, LoadReport, PlayOptions, RenderList};
use a2d_pack::{Package, PackageModel};

#[path = "support/mod.rs"]
mod support;

/// Draws a frame and checks every mesh is drawable, which holds in release
/// builds too, where `push_mesh`'s own debug check is compiled out. Returns the
/// number of meshes drawn.
fn draw(model: &dyn AnimatedModel) -> usize {
    let mut list = RenderList::new();
    model.emit(&mut list);
    assert!(list.meshes().iter().all(|m| m.is_well_formed()), "emitted a malformed mesh");
    list.meshes().len()
}

/// Drives a loaded model the way the viewer does, and a bit harder. Returns
/// the meshes drawn in the setup pose.
fn drive(model: &mut dyn AnimatedModel) -> usize {
    let _ = model.bounds();
    for dt in [1.0 / 60.0, 1.0 / 60.0, 1.0 / 60.0, 0.5] {
        let _ = model.update(Duration::from_secs_f32(dt));
    }
    let drawn = draw(model);
    let names: Vec<String> = model.animations().iter().map(|a| a.name.clone()).collect();
    for name in &names {
        let _ = model.play_animation(name, PlayOptions::default());
        for dt in [1.0 / 60.0, 0.5] {
            let _ = model.update(Duration::from_secs_f32(dt));
            draw(model);
        }
        // As on a click: once, with another queued behind it.
        let _ = model.play_animation(name, PlayOptions::once());
        let _ = model.play_animation(name, PlayOptions { queued: true, ..PlayOptions::default() });
        for dt in [1.0 / 60.0, 0.5] {
            let _ = model.update(Duration::from_secs_f32(dt));
            draw(model);
        }
        // As for finding the size of a character that is opened.
        let _ = model.pose_at(name, 0.5);
    }
    let _ = model.bounds();
    for (x, y) in [(0.0, 0.0), (0.5, 0.5), (-0.5, 0.25), (100.0, -100.0)] {
        let _ = model.hit_test(x, y);
    }
    let _ = model.has_hit_areas();
    model.dispose();
    drawn
}

/// `[cases, decoded Ok, reached the runtime]`.
type Tally = Cell<[usize; 3]>;

/// Returns the meshes drawn in the setup pose, 0 when the bytes do not decode.
fn load_and_drive(bytes: &[u8], tally: &Tally) -> usize {
    let mut t = tally.get();
    t[0] += 1;
    let mut drawn = 0;
    if let Ok(model) = Package::decode_model(bytes) {
        t[1] += 1;
        tally.set(t);
        drawn = match model {
            PackageModel::Spine(ir) => drive(&mut a2d_runtime::GenericSpineModel::load(Arc::new(ir), "rig")),
            PackageModel::Cubism(ir) => drive(&mut a2d_cubism::GenericCubismModel::load(ir, "model")),
        };
        t[2] += 1;
    }
    tally.set(t);
    drawn
}

fn run(name: &str, package: Package) {
    let full = package.encode_model().expect("fixture encodes");
    let tally = Tally::default();
    let drawn = load_and_drive(&full, &tally);
    assert_eq!(tally.get(), [1, 1, 1], "{name}: the baseline must decode, load and play");
    assert!(drawn > 0, "{name}: the baseline must draw something, or the sweep checks nothing");
    tally.set([0; 3]);
    // The full-length baseline is also case zero of the sweep; harmless.
    let started = std::time::Instant::now();
    let cases = sweep(&format!("runtime {name}"), &full, |b| {
        load_and_drive(b, &tally);
    });
    let [n, ok, played] = tally.get();
    eprintln!("{name}: {cases} cases, {ok} decoded Ok, {played} played, {:?}", started.elapsed());
    assert_eq!(n, cases);
    // Reached-the-runtime must be non-trivial or the sweep proves nothing.
    assert!(ok > cases / 20, "{name}: only {ok} of {cases} cases decoded; the sweep is not reaching the runtime");
}

fn spine_package() -> Package {
    let (atlas, _) = a2d_spine::parse_atlas(&support::Fixture::atlas_text("rig.png")).expect("atlas");
    let mut report = LoadReport::new();
    let (ir, _) = a2d_spine::decode_skeleton(SPINE_JSON.as_bytes(), atlas, &mut report).expect("fixture decodes");
    assert!(!ir.ik_constraints.is_empty() && !ir.transform_constraints.is_empty() && !ir.path_constraints.is_empty());
    assert_eq!(ir.animations.len(), 2, "{report}");
    let mut ir = ir;
    add_physics_and_inherit_keys(&mut ir);
    Package::from_spine(ir, "Rig")
}

/// What no decoder here writes yet, so the sweep damages it too.
fn add_physics_and_inherit_keys(ir: &mut SpineIr) {
    ir.physics_constraints.push(PhysicsConstraint {
        name: "sway".into(),
        order: 4,
        skin_required: false,
        bone: BoneId(5),
        x: 1.0,
        y: 1.0,
        rotate: 1.0,
        scale_x: 1.0,
        shear_x: 1.0,
        limit: 5000.0,
        fps: 60,
        inertia: 1.0,
        strength: 100.0,
        damping: 1.0,
        mass_inverse: 1.0,
        wind: 0.0,
        gravity: 10.0,
        mix: 1.0,
        inertia_global: false,
        strength_global: false,
        damping_global: false,
        mass_global: false,
        wind_global: true,
        gravity_global: false,
        mix_global: false,
    });
    let constraint = Some(PhysicsConstraintId(0));
    // An image sequence on every textured attachment, each with its timeline.
    for (i, attachment) in ir.attachments.iter_mut().enumerate() {
        let (own, sequence) = match &mut attachment.kind {
            AttachmentKind::Region(r) => (r.region, &mut r.sequence),
            AttachmentKind::Mesh(m) => (m.region, &mut m.sequence),
            _ => continue,
        };
        *sequence = Some(Sequence { count: 3, start: 0, digits: 0, setup_index: 1, frames: vec![own, None, own] });
        let attachment = AttachmentId(i as u32);
        let Some(entry) = ir.skins[0].entries.iter().find(|e| e.attachment == attachment) else { continue };
        let keys = vec![SequenceKey { time: 0.0, mode: SequenceMode::PingPong, index: 2, delay: 0.1 }];
        ir.animations[0].timelines.push(Timeline::Sequence { slot: entry.slot, skin: DEFAULT_SKIN, attachment, keys });
    }
    ir.animations[0].timelines.extend([
        Timeline::BoneInherit {
            bone: BoneId(5),
            keys: vec![InheritKey { time: 0.25, inherit: TransformInherit::NoScale }],
        },
        Timeline::Physics {
            constraint,
            property: PhysicsProperty::Wind,
            keys: vec![ScalarKey { time: 0.0, value: 1.0, interp: Interpolation::Linear }],
        },
        Timeline::PhysicsReset { constraint, times: vec![0.5] },
    ]);
    ir.rebuild_derived();
}

#[test]
fn spine_runtime_survives_corrupted_model_bin() {
    run("spine", spine_package());
}

#[test]
fn cubism_runtime_survives_corrupted_model_bin() {
    use a2d_pack::testing::*;
    let models = [
        ("base", model()),
        ("motions", with_motions()),
        ("glue", with_glue()),
        ("physics", with_physics()),
        ("handovers", with_handovers()),
        ("look", with_look()),
        ("hit areas", with_hit_areas()),
    ];
    for (name, ir) in models {
        run(&format!("cubism {name}"), Package::from_cubism(ir, "Model", "test"));
    }
}

/// A 3.8 skeleton: IK (one and two bone), transform, and path constraints, a
/// weighted mesh, clipping, bounding box and path attachments, a second skin,
/// and timelines for bones, slots, constraints, deform, draw order and events.
const SPINE_JSON: &str = r#"{
  "skeleton": { "spine": "3.8.99", "x": -16, "y": 0, "width": 32, "height": 48, "fps": 30 },
  "bones": [
    { "name": "root" },
    { "name": "torso", "parent": "root", "y": 8, "length": 20 },
    { "name": "arm", "parent": "torso", "x": 5, "length": 20, "rotation": 10 },
    { "name": "hand", "parent": "arm", "x": 20, "length": 10 },
    { "name": "target", "parent": "root", "x": 30, "y": 30 },
    { "name": "tail", "parent": "torso", "x": -5, "length": 10 },
    { "name": "tail2", "parent": "tail", "x": 10, "length": 10 }
  ],
  "slots": [
    { "name": "body", "bone": "torso", "attachment": "body" },
    { "name": "clip", "bone": "torso", "attachment": "clip" },
    { "name": "head", "bone": "hand", "attachment": "head", "color": "ffffffff", "dark": "000000", "blend": "additive" },
    { "name": "route", "bone": "root", "attachment": "route" },
    { "name": "box", "bone": "root", "attachment": "box" }
  ],
  "ik": [
    { "name": "reach", "order": 0, "bones": ["arm", "hand"], "target": "target", "mix": 0.5, "bendPositive": false },
    { "name": "aim", "order": 1, "bones": ["torso"], "target": "target", "softness": 2, "compress": true }
  ],
  "transform": [
    { "name": "follow", "order": 2, "bones": ["hand"], "target": "root", "rotateMix": 1, "translateMix": 0.5,
      "scaleMix": 0.5, "shearMix": 0.5, "local": true, "relative": true }
  ],
  "path": [
    { "name": "along", "order": 3, "bones": ["tail", "tail2"], "target": "route", "positionMode": "percent",
      "spacingMode": "length", "rotateMode": "tangent", "rotateMix": 1, "translateMix": 1 }
  ],
  "skins": [
    { "name": "default", "attachments": {
        "body": { "body": {
          "type": "mesh",
          "uvs": [0, 0, 1, 0, 1, 1, 0, 1],
          "triangles": [0, 1, 2, 2, 3, 0],
          "vertices": [
            1, 1, -16, -16, 1,
            1, 1, 16, -16, 1,
            2, 1, 16, 16, 0.5, 2, 16, -4, 0.5,
            2, 1, -16, 16, 0.5, 2, -16, -4, 0.5
          ],
          "hull": 4, "width": 32, "height": 32
        } },
        "clip": { "clip": { "type": "clipping", "end": "head", "vertexCount": 3, "vertices": [0, 0, 20, 0, 10, 20] } },
        "head": { "head": { "width": 16, "height": 16 } },
        "route": { "route": { "type": "path", "closed": false, "constantSpeed": true, "lengths": [20, 40],
                              "vertexCount": 6, "vertices": [0, 0, 5, 5, 10, 10, 20, 10, 30, 0, 40, 0] } },
        "box": { "box": { "type": "boundingbox", "vertexCount": 3, "vertices": [0, 0, 10, 0, 5, 10] } }
    } },
    { "name": "alt", "attachments": { "head": { "head": { "width": 20, "height": 20 } } } }
  ],
  "events": { "footstep": { "int": 1, "string": "left" } },
  "animations": {
    "idle": {
      "bones": {
        "torso": { "rotate": [ { "time": 0, "angle": 0 }, { "time": 0.5, "angle": 5, "curve": "stepped" },
                               { "time": 1, "angle": 0, "curve": [0.25, 0, 0.75, 1] } ],
                   "scale": [ { "time": 0, "x": 1, "y": 1 }, { "time": 1, "x": 1.1, "y": 0.9 } ],
                   "shear": [ { "time": 0, "x": 0, "y": 0 }, { "time": 1, "x": 3, "y": 3 } ] },
        "target": { "translate": [ { "time": 0, "x": 0, "y": 0 }, { "time": 1, "x": 5, "y": 10 } ] }
      },
      "slots": {
        "head": { "color": [ { "time": 0, "color": "ffffffff" }, { "time": 1, "color": "ffffff80" } ] },
        "body": { "attachment": [ { "time": 0, "name": "body" }, { "time": 0.5, "name": null } ] }
      },
      "ik": { "reach": [ { "time": 0, "mix": 1 }, { "time": 1, "mix": 0, "bendPositive": true } ] },
      "transform": { "follow": [ { "time": 0, "rotateMix": 1 }, { "time": 1, "rotateMix": 0 } ] },
      "paths": { "along": { "position": [ { "time": 0, "position": 0 }, { "time": 1, "position": 1 } ],
                            "mix": [ { "time": 0, "rotateMix": 1, "translateMix": 1 } ] } },
      "deform": { "default": { "body": { "body": [
        { "time": 0 },
        { "time": 1, "offset": 2, "vertices": [1, 1] }
      ] } } },
      "events": [ { "time": 0.25, "name": "footstep" } ]
    },
    "walk": {
      "bones": { "arm": { "translate": [ { "time": 0, "x": 0 }, { "time": 0.5, "x": 4 } ] } },
      "drawOrder": [ { "time": 0, "offsets": [ { "slot": "head", "offset": -1 } ] } ]
    }
  }
}
"#;
