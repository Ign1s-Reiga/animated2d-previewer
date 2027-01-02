//! Cubism IR fixtures shared by this crate's tests and, through the `testing`
//! feature, by other crates' sweeps. Not part of the public API.

use a2d_core::ir::cubism::*;
use a2d_core::{Handover, Rgb};

/// A small model exercising every table the format writes: two deformers of
/// different kinds, a masked drawable, a two-axis binding, and both
/// per-keyform tracks.
pub fn model() -> CubismIr {
    CubismIr {
        canvas: Canvas { pixels_per_unit: 3500.0, origin: (1750.0, 3101.0), size: (3500.0, 6202.0) },
        parameters: vec![
            Parameter { id: "ParamAngleX".into(), minimum: -30.0, maximum: 30.0, default: 0.0 },
            Parameter { id: "ParamEyeLOpen".into(), minimum: 0.0, maximum: 1.2, default: 1.0 },
        ],
        parameter_repeats: None,
        part_ids: vec!["Part01".into()],
        part_parents: Vec::new(),
        deformer_ids: vec!["Rotation1".into(), "Warp1".into()],
        drawable_ids: vec!["ArtMesh1".into(), "ArtMesh2".into()],
        glue_ids: vec![],
        glues: vec![],
        glue_intensities: vec![],
        warp_keyform_opacities: vec![],
        physics: None,
        default_motion: None,
        handovers: vec![],
        underlay: None,
        look: None,
        hit_areas: Vec::new(),
        part_pose: None,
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
            split_cells: false,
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
        draw_groups: vec![],
        drawable_keyform_opacities: vec![1.0, 1.0, 0.0, 1.0, 0.5, 0.25],
        drawable_keyform_draw_orders: vec![500.0; 3],
        blend_shapes: vec![],
        blend_limits: vec![],
        warp_keyform_colors: vec![],
        rotation_keyform_colors: vec![],
        drawable_keyform_colors: vec![],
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
            loop_gap: 0.0,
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
            part_curves: vec![],
        },
        Motion { name: "Idle".into(), duration: 4.0, ..Motion::default() },
    ];
    ir
}

/// `with_motions()` plus a glue joining the two drawables, with three
/// intensity keyforms over the three-key axis the glue is bound to.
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

/// `with_glue()` plus a physics rig whose ids all resolve against `model()`'s
/// parameters, touching every field the layout holds.
pub fn with_physics() -> CubismIr {
    let mut ir = with_glue();
    ir.physics = Some(Physics {
        gravity: (0.0, -1.0),
        wind: (0.25, -0.5),
        fps: None,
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
    MotionHandover { from: from.into(), handover: Handover { animation: to.into(), at, mix, starts_in: None } }
}

/// `with_motions()` plus a default and one handover back to it.
pub fn with_handovers() -> CubismIr {
    let mut ir = with_motions();
    ir.default_motion = Some("Idle".into());
    ir.handovers = vec![handover("Walk", "Idle", 2.25, 0.5)];
    ir
}

pub fn look_param(id: &str, axis: LookAxis, factor: f32) -> LookParameter {
    LookParameter { parameter: id.into(), axis, factor }
}

/// `with_handovers()` plus a look rig over parameters `model()` has.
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

/// `with_look()` plus one hit area of each precision.
pub fn with_hit_areas() -> CubismIr {
    let mut ir = with_look();
    assert!(ir.drawables.len() >= 2, "the fixture model needs two drawables");
    ir.hit_areas = vec![hit_area("Head", 0, HitPrecision::BoundingBox), hit_area("", 1, HitPrecision::Triangles)];
    ir
}

/// `with_draw_groups()` with a second part inside the first and a part curve.
pub fn with_parts() -> CubismIr {
    let mut ir = with_draw_groups();
    ir.part_ids.push("Part02".into());
    ir.part_parents = vec![None, Some(0)];
    ir.motions[0].part_curves = vec![MotionCurve {
        target: "Part02".into(),
        fade_in: None,
        fade_out: None,
        keys: vec![CurveKey { stepped: true, ..key(0.0, 1.0) }, key(1.0, 0.0)],
    }];
    ir
}

/// `with_look()` with drawable 0 grouped under a keyed part.
pub fn with_draw_groups() -> CubismIr {
    let mut ir = with_look();
    let part = DrawOrderObject::Group { group: 1, binding: 0, draw_orders: vec![400.0, 500.0, 600.0] };
    ir.draw_groups = vec![
        DrawOrderGroup { objects: vec![DrawOrderObject::Drawable(1), part] },
        DrawOrderGroup { objects: vec![DrawOrderObject::Drawable(0)] },
    ];
    ir
}

/// `with_draw_groups()` with a blend shape on every kind of target, a limit and
/// all three colour tables.
pub fn with_blend_shapes() -> CubismIr {
    let mut ir = with_draw_groups();
    let glued = with_glue();
    (ir.glue_ids, ir.glues, ir.glue_intensities) = (glued.glue_ids, glued.glues, glued.glue_intensities);
    ir.warp_keyform_opacities = glued.warp_keyform_opacities;
    // Two difference keyforms in every table, after the three ordinary ones,
    // with coordinates of their own.
    let pool = ir.keyforms.positions.len() as u32;
    ir.keyforms.positions.resize(ir.keyforms.positions.len() + 2 * 12 + 2 * 6, 0.5);
    ir.keyforms.warp_offsets.extend([pool, pool + 12]);
    ir.keyforms.drawable_offsets.extend([pool + 24, pool + 30]);
    ir.rotation_keyforms.extend([RotationKeyform::default(); 2]);
    ir.glue_intensities.extend([0.0, -0.5]);
    ir.warp_keyform_opacities.extend([0.0, -0.5]);
    ir.drawable_keyform_opacities.truncate(3);
    ir.drawable_keyform_opacities.extend([0.0, -0.5]);
    ir.drawable_keyform_draw_orders.extend([0.0, -20.0]);
    let shape = |target, limits| BlendShape { target, parameter: 1, keys: vec![0.0, 1.2], keyform_begin: 3, limits };
    ir.blend_shapes = vec![
        shape(BlendTarget::Warp(0), vec![0]),
        shape(BlendTarget::Rotation(0), vec![]),
        shape(BlendTarget::Drawable(1), vec![0, 0]),
        shape(BlendTarget::Glue(0), vec![]),
        shape(BlendTarget::Group { group: 1, draw_orders: vec![0.0, -20.0] }, vec![]),
    ];
    ir.blend_limits = vec![BlendLimit { parameter: 0, points: vec![(-30.0, 0.0), (30.0, 1.0)] }];
    let color = |v: f32| KeyformColor { multiply: Rgb::new(v, 0.5, 1.0), screen: Rgb::new(0.0, v, 0.25) };
    ir.warp_keyform_colors = (0..5).map(|i| color(i as f32 * 0.25)).collect();
    ir.rotation_keyform_colors = (0..5).map(|i| color(i as f32 * 0.125)).collect();
    ir.drawable_keyform_colors = (0..5).map(|i| color(i as f32 * 0.375)).collect();
    ir
}
