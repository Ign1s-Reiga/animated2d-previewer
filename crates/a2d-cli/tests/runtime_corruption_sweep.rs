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
//! physics, handovers, look, hit areas), copied here because they are private
//! test functions there; they are the same IRs the pack sweeps use.

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use a2d_core::sweep::sweep;
use a2d_core::{AnimatedModel, LoadReport, PlayOptions, RenderList};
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
    Package::from_spine(ir, "Rig")
}

#[test]
fn spine_runtime_survives_corrupted_model_bin() {
    run("spine", spine_package());
}

#[test]
fn cubism_runtime_survives_corrupted_model_bin() {
    use fixtures::*;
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

mod fixtures {
    #![allow(clippy::all)]
    use a2d_core::ir::cubism::*;
    use a2d_core::Handover;

    pub fn model() -> CubismIr {
        CubismIr {
            canvas: Canvas { pixels_per_unit: 3500.0, origin: (1750.0, 3101.0), size: (3500.0, 6202.0) },
            parameters: vec![
                Parameter { id: "ParamAngleX".into(), minimum: -30.0, maximum: 30.0, default: 0.0 },
                Parameter { id: "ParamEyeLOpen".into(), minimum: 0.0, maximum: 1.2, default: 1.0 },
            ],
            parameter_repeats: None,
            part_ids: vec!["Part01".into()],
            deformer_ids: vec!["Rotation1".into(), "Warp1".into()],
            drawable_ids: vec!["ArtMesh1".into(), "ArtMesh2".into()],
            glue_ids: vec![],
            glues: vec![],
            glue_intensities: vec![],
            warp_keyform_opacities: vec![],
            physics: None,
            default_motion: None,
            handovers: vec![],
            look: None,
            hit_areas: Vec::new(),
            drawables: vec![
                Drawable {
                    id: "ArtMesh1".into(),
                    parent_deformer: Some(1),
                    uvs: vec![(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)],
                    indices: vec![0, 1, 2],
                    keyform_begin: 0,
                    keyform_count: 3,
                    keyform_binding: 0,
                    masks: vec![],
                    flags: 4,
                    part: Some(0),
                    texture: 0,
                },
                Drawable {
                    id: "ArtMesh2".into(),
                    // Parented to the model root, which the sentinel spells.
                    parent_deformer: None,
                    uvs: vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)],
                    indices: vec![0, 1, 2],
                    keyform_begin: 3,
                    keyform_count: 3,
                    keyform_binding: 1,
                    masks: vec![0],
                    flags: 6,
                    part: None,
                    texture: 0,
                },
            ],
            warp_deformers: vec![WarpDeformer {
                id: "Warp1".into(),
                divisions: (1, 2),
                point_count: 6,
                keyform_begin: 0,
                keyform_count: 3,
                keyform_binding: 0,
            }],
            rotation_deformers: vec![RotationDeformer {
                id: "Rotation1".into(),
                keyform_binding: 0,
                keyform_begin: 0,
                keyform_count: 3,
                base_angle: 90.0,
            }],
            rotation_keyforms: vec![
                RotationKeyform { origin: (0.0, 0.0), angle: 0.0, scale: 1.0, opacity: 1.0 },
                RotationKeyform { origin: (1.0, 2.0), angle: 15.0, scale: 1.5, opacity: 0.5 },
                RotationKeyform { origin: (2.0, 4.0), angle: 30.0, scale: 2.0, opacity: 0.0 },
            ],
            deformers: vec![
                Deformer { id: "Rotation1".into(), parent: None, kind: DeformerKind::Rotation(0) },
                Deformer { id: "Warp1".into(), parent: Some(0), kind: DeformerKind::Warp(0) },
            ],
            parameter_bindings: vec![
                ParameterBinding { parameter: 0, keys: vec![-30.0, 0.0, 30.0] },
                ParameterBinding { parameter: 1, keys: vec![0.0, 1.2] },
            ],
            keyform_bindings: vec![KeyformBinding { axes: vec![0] }, KeyformBinding { axes: vec![0, 1] }],
            keyforms: Keyforms {
                positions: (0..96).map(|i| i as f32 * 0.25).collect(),
                warp_offsets: vec![0, 16, 32],
                drawable_offsets: vec![48, 64, 80],
            },
            draw_order: vec![1, 0],
            drawable_keyform_opacities: vec![1.0, 1.0, 0.0, 1.0, 0.5, 0.25],
            drawable_keyform_draw_orders: vec![500.0; 3],
            motions: vec![],
        }
    }

    pub fn key(time: f32, value: f32) -> CurveKey {
        CurveKey { time, value, in_slope: 0.5, out_slope: -0.25, stepped: false }
    }

    pub fn with_motions() -> CubismIr {
        let mut ir = model();
        ir.motions = vec![
            Motion {
                // Deliberately not alphabetical: order is meaningful.
                name: "Walk".into(),
                duration: 2.5,
                fade_in: 0.25,
                fade_out: 0.5,
                curves: vec![
                    MotionCurve {
                        target: "ParamAngleX".into(),
                        fade_in: Some(0.1),
                        fade_out: Some(0.2),
                        keys: vec![
                            key(0.0, -10.0),
                            CurveKey { stepped: true, ..key(1.0, 10.0) },
                            // Equal times are allowed: non-decreasing.
                            key(1.0, 5.0),
                            key(2.5, 0.0),
                        ],
                    },
                    MotionCurve { target: "ParamEyeLOpen".into(), fade_in: None, fade_out: Some(0.0), keys: vec![] },
                    MotionCurve {
                        target: "NoSuchParam".into(),
                        fade_in: Some(0.3),
                        fade_out: None,
                        keys: vec![key(0.0, 1.0)],
                    },
                ],
            },
            Motion { name: "Idle".into(), duration: 4.0, fade_in: 0.0, fade_out: 0.0, curves: vec![] },
        ];
        ir
    }

    pub fn with_glue() -> CubismIr {
        let mut ir = with_motions();
        ir.glue_ids = vec!["Glue1".into()];
        ir.glues = vec![Glue {
            mesh_a: 0,
            mesh_b: 1,
            keyform_binding: 0,
            keyform_begin: 0,
            keyform_count: 3,
            pairs: vec![
                GluePair { vertex_a: 1, vertex_b: 2, weight_a: 0.25, weight_b: 0.75 },
                GluePair { vertex_a: 2, vertex_b: 0, weight_a: 0.5, weight_b: 0.5 },
            ],
        }];
        ir.glue_intensities = vec![1.0, 0.5, 0.25];
        ir.warp_keyform_opacities = vec![1.0, 0.5, 0.0];
        ir
    }

    pub fn with_physics() -> CubismIr {
        let mut ir = with_glue();
        ir.physics = Some(Physics {
            gravity: (0.0, -1.0),
            wind: (0.25, -0.5),
            groups: vec![
                PhysicsGroup {
                    inputs: vec![
                        PhysicsInput {
                            source: "ParamAngleX".into(),
                            component: PhysicsComponent::X,
                            weight: 60.0,
                            reflect: false,
                        },
                        PhysicsInput {
                            source: "ParamAngleX".into(),
                            component: PhysicsComponent::Angle,
                            weight: 40.0,
                            reflect: true,
                        },
                    ],
                    outputs: vec![
                        PhysicsOutput {
                            destination: "ParamEyeLOpen".into(),
                            particle: 1,
                            component: PhysicsComponent::Angle,
                            scale: 25.5,
                            weight: 100.0,
                            reflect: false,
                        },
                        PhysicsOutput {
                            destination: "ParamEyeLOpen".into(),
                            particle: 2,
                            component: PhysicsComponent::Y,
                            scale: -0.5,
                            weight: 25.0,
                            reflect: true,
                        },
                    ],
                    particles: vec![
                        PhysicsParticle { mobility: 1.0, delay: 1.0, acceleration: 1.0, radius: 0.0 },
                        PhysicsParticle { mobility: 0.9, delay: 0.8, acceleration: 1.2, radius: 10.0 },
                        PhysicsParticle { mobility: 0.85, delay: 0.7, acceleration: 1.5, radius: 12.5 },
                    ],
                    normalization: PhysicsNormalization {
                        position: NormRange { minimum: -10.0, maximum: 10.0, default: 0.0 },
                        angle: NormRange { minimum: -40.0, maximum: 40.0, default: 2.5 },
                    },
                },
                // A group with no outputs is legitimate; one with no chain is not.
                PhysicsGroup {
                    particles: vec![PhysicsParticle { mobility: 1.0, delay: 1.0, acceleration: 1.0, radius: 0.0 }],
                    ..PhysicsGroup::default()
                },
            ],
        });
        ir
    }

    pub fn handover(from: &str, to: &str, at: f32, mix: f32) -> MotionHandover {
        MotionHandover { from: from.into(), handover: Handover { animation: to.into(), at, mix } }
    }

    pub fn with_handovers() -> CubismIr {
        let mut ir = with_motions();
        ir.default_motion = Some("Idle".into());
        ir.handovers = vec![handover("Walk", "Idle", 2.25, 0.5)];
        ir
    }

    pub fn look_param(id: &str, axis: LookAxis, factor: f32) -> LookParameter {
        LookParameter { parameter: id.into(), axis, factor }
    }

    pub fn with_look() -> CubismIr {
        let mut ir = with_handovers();
        let id = |i: usize| ir.parameters[i].id.clone();
        let (a, b) = (id(0), id(1));
        ir.look = Some(LookRig {
            blend: LookBlend::Additive,
            damping: 0.15,
            rest_target: (0.25, -0.125, 0.5),
            center: (0.0625, 0.5, -0.75),
            parameters: vec![look_param(&a, LookAxis::X, 0.5), look_param(&b, LookAxis::Z, -2.0)],
        });
        ir
    }

    pub fn hit_area(name: &str, drawable: u32, precision: HitPrecision) -> HitArea {
        HitArea { name: name.into(), drawable, precision }
    }

    pub fn with_hit_areas() -> CubismIr {
        let mut ir = with_look();
        assert!(ir.drawables.len() >= 2, "the fixture model needs two drawables");
        ir.hit_areas = vec![hit_area("Head", 0, HitPrecision::BoundingBox), hit_area("", 1, HitPrecision::Triangles)];
        ir
    }
}
