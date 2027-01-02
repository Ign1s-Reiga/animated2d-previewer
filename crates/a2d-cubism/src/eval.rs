//! Posing a MOC3 model: parameter values in, vertex positions out.
//!
//! # Status: it poses, and the result has been looked at
//!
//! Everything the [`crate::moc3`] reader exposes was checked against an
//! independent source before being believed. This was checked for a long time
//! only by whether the result *landed* where a character should, and that
//! turned out to be much weaker than it reads: a model can put every drawable
//! at the right size in a plausible frame and still be a quarter turn over.
//!
//! What the chain is now checked by is drawing it with its own texture and
//! looking. Three characters from one source come out as coherent scenes —
//! each figure whole, correctly textured, and placed against its own scenery
//! inside its own canvas. That is not a reference render, but it is the first
//! criterion here that a wrong pose cannot quietly pass.
//!
//! # Blend shapes and colours
//!
//! Blend shapes are added to an element's blended keyforms before the tree is
//! walked, and each deformer's multiply and screen colours pass to what hangs
//! off it. The rule, its sources and what is unverified are in
//! `docs/cubism-moc3.md` section 6a.
//!
//! # How deformers compose
//!
//! Deformers are resolved into canvas space **parents first**, and a drawable
//! is then carried through its one resolved parent only. Keyform blending is
//! unchanged; what changed is how a deformer is placed under its parent.
//!
//! * A **warp** carries its own grid through its parent, so its lookup lands in
//!   canvas space. It adds no scale of its own: its total scale is its
//!   parent's, and one at the root.
//! * A **rotation under a rotation** sends its origin through the parent,
//!   adds the angles, and multiplies the scales.
//! * A **rotation under a warp** takes only a *position* and an *angle* from
//!   the warp. The origin goes through the warp. The turn is read from a short
//!   probe along the warp's own up axis, compared with where an unbent warp
//!   would point it. The total scale is the warp's (its parent's) times the
//!   rotation's own, so **a warp lends no scale at all** and everything below
//!   such a rotation stays rigid.
//!   If the warp is squashed so flat that no probe has a direction, the rotation
//!   keeps its origin and its own angle and the model keeps posing.
//!
//! ## Opacity
//!
//! Every deformer keyform carries an opacity (warps in MOC3 section 59,
//! rotations in 61), blended with the same weights as its geometry. A deformer's
//! resolved opacity is its parent's times its own, one at the root, and a
//! drawable's final opacity is its own blended opacity times its parent
//! deformer's resolved one. This is how an artist hides an alternate piece: by
//! fading the deformer it hangs off. It changes no vertex, and glue and masks
//! are unaffected. A model with no warp opacity track (`warp_keyform_opacities`
//! empty) fades no warp. See `docs/cubism-moc3.md` section 6.
//!
//! A point in a rotation's frame lands at `origin + R(angle) * (p * total
//! scale)`. A rotation's total scale is the product of every rotation scale
//! from the root down to it, with warps contributing one.
//!
//! ## What established it
//!
//! The Cubism Editor manual says of a rotation under a warp that moving the
//! warp's control points makes the rotation and its children "move and rotate
//! rather than deform". That is the rule above, stated by the authoring tool.
//! Two measurements on real models agree with it and disagree with the rule
//! this replaced:
//!
//! * **Texture proportions.** Every rigid mesh -- one keyform, hung off a
//!   rotation -- is an exact similarity of its own texture layout. Posed under
//!   the rule above it stays one, to within `1e-5` on three real models. Under
//!   the old rule a hem panel came out 4.2:1, and fabric strands stretched and
//!   contracted by up to seven times during a motion.
//! * **Twin meshes.** Some models carry two copies of the same local mesh on
//!   independent chains, one through several warps and rotations and one under
//!   a root warp. Their posed sizes agree exactly under this rule and differ by
//!   up to 14% under the old one.
//!
//! The old rule converted units: a rotation under a warp measured the warp's
//! grid extent per axis, and pushed its children through the warp's bilinear
//! lookup. It was found by reading one model's deformer tree, where a rotation
//! sits at `(0.501, 0.500)` -- the centre of a unit square -- while its child
//! is back at pixel coordinates. That observation is still right and is
//! explained by this rule: the rotation's origin is a position *in the warp*
//! and its children are in the rotation's own space. What was wrong was the
//! conclusion that the child space is rescaled by the warp. It was
//! measurable only against the texture, not against canvas fit.
//!
//! ## What is not verified
//!
//! * The probe length. The direction vector is read at `0.1` of the warp's unit
//!   square, retried from the other side and then ten times shorter, up to ten
//!   times, which is recalled from the Cubism 2 SDK and not re-read. Moving it
//!   to `0.01` changes a vertex by at most `1.1e-3` canvas units on the worst
//!   model measured and `1e-6` on the others.
//! * Warp inside warp. The child's grid is carried through the parent (the SDK's
//!   structure as recalled) rather than each point being walked through both
//!   warps. They differ by up to `0.02` canvas units at rest and `0.06` in
//!   motion on the worst model. Texture agreement leans weakly towards carrying
//!   the grid, and glue closure at rest is identical.
//! * Glue that has a gap at rest. A few glues do not coincide at rest (the
//!   widest is `0.3` canvas units on one model) and no choice of parameters
//!   closes the worst one. Glue pulls such a pair together, which can still
//!   stretch a mesh. Whether Cubism shows the same pull needs a reference.
//! * Glue toward a hidden mesh. A glue is applied whatever the opacity of
//!   either mesh. The large pulls toward a transparent partner that once showed
//!   were alternate pieces hidden by deformer opacity (below), which is now
//!   applied; what remains is a pull of up to `0.3` canvas units during a
//!   crossfade, taken as authored.
//! * Deformer opacity. Ancestors are combined by multiplication, which rests
//!   on the editor manual's wording and renders, not on a reference; a partial
//!   opacity has not been compared; the deformers' visibility and enabled
//!   flags are not read.
//! * A part's opacity multiplies every drawable under it, directly or through
//!   child parts. Masks are unaffected.
//!
//! # The grid orientation, and how it was found
//!
//! A warp's two division counts arrive with nothing in the layout to say which
//! is rows and which is columns, and for a square grid it cannot matter — the
//! lookup is identical either way. Reading every non-square grid in the same
//! six models both ways settled it: with `divisions.1 + 1` points to a stored
//! row, 713 of 729 such grids are perfectly monotone lattices and most of the
//! rest are coherently mirrored; with `divisions.0 + 1`, the rows interleave
//! and not one grid is monotone.
//!
//! # A correction, and what a determinant can and cannot show
//!
//! These coordinates were once read the other way round — point pairs swapped,
//! rotation angles negated, the lattice transposed — because a drawable's posed
//! geometry appeared *mirrored* against its own texture coordinates. The
//! measurement was sound as far as it went: a mesh is the same shape in uv
//! space as in canvas space, so only a mirror flips the sign of the map between
//! them, and the sign was consistent across three models.
//!
//! The expectation was what was wrong. It assumed one mirror must be present,
//! texture rows running down against `y` running up. But [`a2d_unity`] **flips
//! Unity's bottom-up rows** when it decodes a `Texture2D`, and that flip is
//! what makes the two agree: a correct model fits *positive*, and the reading
//! that looked broken was right all along.
//!
//! Two things are worth keeping from it. A determinant detects a mirror and
//! **nothing else** — it is blind to rotation, so it can never show that a
//! model is the right way up, and treating it as though it could is what turned
//! a correct decoder into a wrong one. And a convention reasoned out from first
//! principles is worth less than the same reasoning checked against the code
//! that runs: the row flip was in a neighbouring crate, had been read earlier
//! the same day, and was still forgotten.
//!
//! What none of this settles is whether a character stands up. The model these
//! were measured on is drawn reclining, head to the right, which is why every
//! attempt to assert that its face should be level produced a wrong answer.
//!
//! # How well it works, measured
//!
//! Landing inside the canvas is now known to be a weak criterion — see the
//! base angle below, where a rule that improved canvas fit on every model
//! visibly wrecked a pose that had been right — so it is reported here as a
//! smoke test rather than as evidence. On six models from one source every
//! drawable poses inside its own canvas, and no chain produces anything
//! unusable, so [`Pose::unstable`] is empty on all six.
//!
//! The sixth model, whose drawables measured up to four and a half canvases
//! across, turned out not to be a chain defect either. Its root deformer is
//! driven by a zoom parameter running 0 to 10 whose *stored default is 8*,
//! which scales the whole model by about five. Wound back to 0 the model
//! measures 0.91 by 0.96 against a canvas of 1.00 by 1.35, and the sheet that
//! read as an impossible backdrop is an ordinary canvas-wide one. The lesson
//! generalises: **a MOC3's stored parameter defaults are not necessarily the
//! values it is displayed at.** The display values live on the Unity side, one
//! `CubismParameter` component per parameter, and recovering them belongs to
//! the importer.
//!
//! Two further things support the composition independently. A warp's child
//! space really is normalised: drawables under a warp carry coordinates near
//! one whether their parent's grid is in `[0, 1]` or in units running to 64.
//! And the root rotation's scale is 0.00026192, whose reciprocal is 3818
//! against a canvas of 3792 pixels per unit — that deformer is the
//! pixels-to-units bridge, exactly as the transform predicts.
//!
//! # The base angle, and why aggregates could not find it
//!
//! A rotation deformer carries a constant angle of its own, beside the angle
//! its keyforms blend to; the frame's real angle is the two added. Leaving it
//! out poses every model subtly wrong and one of six catastrophically — its
//! character came out a quarter turn over and outside her own canvas while the
//! scenery beside her, which hangs off the model root rather than off a
//! deformer, stayed exactly where it belonged.
//!
//! That split is what makes the defect findable at all, and every aggregate
//! measure missed it. Drawables came out the right *size* — the map from a
//! mesh's texture coordinates to its posed positions had the same scale in the
//! broken model as in the sound ones — and they landed in a plausible frame,
//! so both of the criteria this module had been trusting passed. What settled
//! it was drawing the model with its own texture and looking: a figure lying
//! sideways in mid-air beside an upright dressing table is not a pose any
//! artist composed.
//!
//! Two criteria were tried on the way and are recorded here because they do
//! *not* work. Fitting a similarity from a mesh's uvs to its posed positions
//! and reading off the **angle** says nothing: across all six models those
//! angles have a mean resultant length of 0.08 to 0.46, so they are barely
//! concentrated at all — Cubism packs art meshes into the atlas at whatever
//! rotation fits. And **canvas fit** is far weaker than it looks: a wrong rule
//! tried here brought every model inside its canvas while visibly wrecking the
//! pose of a model that had been correct.
//!
//! # Keyform ordering
//!
//! An element's keyforms form a grid with one axis per parameter, and the
//! **first** axis varies fastest.
//!
//! Established by fitting each element's keyform values with an additive
//! model, `v[i][j] ~ mu + r_i + c_j`, and comparing the residual between the
//! competing reshapes. A rig's keyform grid is close to additively separable —
//! each parameter contributes its own offset — and the comparison is fair
//! because an `a x b` additive model and a `b x a` one have the same number of
//! free parameters over the same number of samples. That is what an earlier
//! smoothness argument got wrong: it counted neighbour pairs, and unequal axes
//! give the two reshapes different numbers of them.
//!
//! Across six models, 122 of the 128 decidable two-axis grids and all six
//! decidable three-axis grids come out first-axis-fastest, with a mean margin
//! of 0.38 against 0.06 for the exceptions. Grids whose axes are all the same
//! length cannot decide it either way — the two reshapes are transposes and
//! the fit is identical — so only unequal axes count.
//!
//! # Glue
//!
//! Meshes that were one surface before the artist split them hang off
//! unrelated deformer chains, so as parameters move the pieces drift apart and
//! a transparent gap opens along the seam. A *glue* stitches chosen vertex
//! pairs back together, and it is applied last, after every drawable has been
//! carried up its chain and before the y flip: see [`CubismEval::pose`] and
//! the rule in `a2d_core::ir::cubism::Glue`. Found by reproducing the gap from
//! parameters alone, with no motion involved, and by the pairs coinciding
//! exactly at the default pose on every glue of a real model. The rule closes
//! the gap in rendered output; it has not been compared with a reference
//! runtime, and only an intensity of one has been seen in real data.
//!
//! A pair closes by `I * (wa + wb)` of its gap, not always all of it. Weights
//! summing below one are real data (seen on two of three real models): the
//! Cubism Editor lets an artist partly or fully release glued vertices
//! (<https://docs.live2d.com/en/cubism-editor-manual/glue>), so such a pair is
//! left open on purpose and is not a decoding error. One vertex was also seen
//! in two glues; file order is applied and is unverified. Which weight belongs
//! to which mesh is supported by seam geometry (a pair's share `wa / (wa + wb)`
//! rises towards mesh B in all 282 glues whose weights vary, and swapping the
//! weights raises triangle flips) but not by a reference runtime. Open: a glue
//! can pull a visible mesh towards a fully transparent partner, and it is not
//! known whether Cubism skips such a glue, as this code does not.
//!
//! # What is still unverified
//!
//! **No reference runtime has been compared against.** The models now render
//! as coherent scenes, which is much stronger than landing in the right frame,
//! but a picture that looks right cannot show that a particular warp bends the
//! way Live2D bends it, or that blending weights are right *between* keys
//! rather than only on them.
//!
//! **Rotation composition** is the rule at the top of this module. Its
//! open points are listed there: the probe length, warp-in-warp order, and
//! glue that has a gap at rest.

use std::collections::BTreeSet;
use std::ops::Range;

use a2d_core::ir::cubism::MAX_BLEND_AXES;
use a2d_core::Rgb;

use crate::emit::hidden;
use crate::moc3::{
    BlendShape, BlendTarget, CubismIr, DeformerKind, DrawOrderObject, KeyformBinding, KeyformColor, RotationKeyform,
    WarpDeformer,
};

/// A posed model: where every drawable's vertices ended up.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pose {
    /// One entry per drawable, in the model's own order, holding `x, y` pairs
    /// in canvas units.
    ///
    /// [`CubismEval::pose`] fills all of them. A playing model's pose leaves
    /// empty those that nothing draws, clips with, glues to or hit-tests, and
    /// one that is only glued to may lack the glues after that.
    pub drawables: Vec<Vec<(f32, f32)>>,
    /// One opacity per drawable, blended from its keyforms.
    ///
    /// A model that carries no opacity track leaves these at one, which draws
    /// exactly as it did before the track was read.
    pub opacities: Vec<f32>,
    /// One draw order per drawable, blended from its keyforms.
    ///
    /// Cubism animates draw order, so a hand passing in front of a face is a
    /// change in this rather than a change in geometry. With no track every
    /// drawable rests at 500, so the model's draw-order object list alone
    /// decides the paint order.
    pub draw_orders: Vec<f32>,
    /// The blended draw order of the part that opens each draw-order group, by
    /// group index (the root's entry is unused). Empty for a flat model.
    pub group_draw_orders: Vec<f32>,
    /// The multiply and screen colour of each drawable, its deformers' applied,
    /// each in `0..=1`. Empty when the model has no colours, which leaves every
    /// drawable as its texture has it.
    pub colors: Vec<KeyformColor>,
    /// Drawables whose deformer chain produced something unusable, and which
    /// therefore hold their own coordinates rather than a posed result. A
    /// drawable without points is not examined.
    ///
    /// Empty on every model measured so far, but not a formality: a chain
    /// composed in the wrong units overflows within a few levels, and this is
    /// where that lands. A caller should treat a non-zero count as "this pose
    /// is not finished" rather than as a rounding detail.
    pub unstable: Vec<usize>,
}

impl Pose {
    /// Whether every drawable came through its deformer chain intact.
    pub fn is_stable(&self) -> bool {
        self.unstable.is_empty()
    }
}

/// How far beyond its keys an element still shows. Keys and motion values are
/// both stored to three decimals, so two meant to be equal can be a step
/// apart. The distance is chosen here, not taken from Cubism; two states keyed
/// one step apart both show at either key.
const KEY_TOLERANCE: f32 = 0.0015;

/// Per parameter, the stretches of it over which some deformer or drawable
/// shows, for those that do not show over all of it, by where they start.
pub(crate) fn partial_stretches(ir: &CubismIr) -> Vec<Vec<(f32, f32)>> {
    let mut out = vec![Vec::new(); ir.parameters.len()];
    let warps = ir.warp_deformers.iter().map(|w| w.keyform_binding);
    let rotations = ir.rotation_deformers.iter().map(|r| r.keyform_binding);
    let bindings = warps.chain(rotations).chain(ir.drawables.iter().map(|d| d.keyform_binding));
    // Each once: many elements can share a binding with a great many axes.
    let bindings: BTreeSet<u32> = bindings.collect();
    let axes = bindings.iter().filter_map(|b| ir.keyform_bindings.get(*b as usize)).flat_map(|b| &b.axes);
    for axis in axes.collect::<BTreeSet<_>>() {
        let Some(pb) = ir.parameter_bindings.get(*axis as usize) else { continue };
        let at = pb.parameter as usize;
        let (Some(p), Some(shown), Some(first), Some(last)) =
            (ir.parameters.get(at), out.get_mut(at), pb.keys.first(), pb.keys.last())
        else {
            continue;
        };
        if *first > p.minimum + KEY_TOLERANCE || *last < p.maximum - KEY_TOLERANCE {
            shown.push((first - KEY_TOLERANCE, last + KEY_TOLERANCE));
        }
    }
    for shown in &mut out {
        shown.sort_by(|a: &(f32, f32), b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        shown.dedup();
    }
    out
}

/// Whether `a` and `b` are separate states: something shows only at one of
/// them, something else only at the other, and somewhere on the way nothing that
/// changes shows. Pieces that hand over to each other are not separate.
pub(crate) fn separate_states(stretches: &[(f32, f32)], a: f32, b: f32) -> bool {
    let holds = |s: &(f32, f32), v: f32| s.0 <= v && v <= s.1;
    let only = |here: f32, there: f32| stretches.iter().any(|s| holds(s, here) && !holds(s, there));
    if !(only(a, b) && only(b, a)) {
        return false;
    }
    // How far something that changes shows without a break. What shows at both
    // ends, such as a sleeve over two hands, does not fill the gap.
    let mut reach = a.min(b);
    for s in stretches.iter().filter(|s| !(holds(s, a) && holds(s, b))) {
        if s.0 > reach {
            return reach < a.max(b);
        }
        reach = reach.max(s.1);
    }
    false
}

/// Per parameter, whether elements follow it but none that is in sight in any of
/// `poses`, each given by its drawable opacities, so that nobody can see it
/// change. What [`EvalInternals::read_drawables`] needs counts as in sight: also
/// the masks and glue partners of what shows, and every hit area. So does
/// whatever moves a physics chain or a part's draw order.
pub(crate) fn unseen_parameters(ir: &CubismIr, poses: &[&[f32]]) -> Vec<bool> {
    // Per slot: followed by nothing, by unseen elements only, or by a seen one.
    fn mark(slots: &mut [Option<bool>], at: u32, seen: bool) {
        if let Some(slot) = slots.get_mut(at as usize) {
            *slot = Some(seen || *slot == Some(true));
        }
    }
    let reads: Vec<Vec<bool>> = poses.iter().map(|opacities| ir.read_drawables(opacities)).collect();
    let read = |i: usize| reads.iter().any(|read| read.get(i) != Some(&false));
    let read_drawables: Vec<bool> = (0..ir.drawables.len()).map(read).collect();
    let needed = ir.needed_deformers(&ir.parents_first(), &read_drawables);
    let (mut warps, mut rotations) = (vec![false; ir.warp_deformers.len()], vec![false; ir.rotation_deformers.len()]);
    for (d, needed) in ir.deformers.iter().zip(needed) {
        let slot = match d.kind {
            DeformerKind::Warp(k) => warps.get_mut(k as usize),
            DeformerKind::Rotation(k) => rotations.get_mut(k as usize),
        };
        if let Some(slot) = slot {
            *slot |= needed;
        }
    }

    // Bindings first: many elements can share one with a great many axes.
    let mut bindings = vec![None; ir.keyform_bindings.len()];
    ir.drawables.iter().enumerate().for_each(|(i, d)| mark(&mut bindings, d.keyform_binding, read(i)));
    ir.warp_deformers.iter().zip(&warps).for_each(|(w, seen)| mark(&mut bindings, w.keyform_binding, *seen));
    ir.rotation_deformers.iter().zip(&rotations).for_each(|(r, seen)| mark(&mut bindings, r.keyform_binding, *seen));
    ir.glues.iter().for_each(|g| mark(&mut bindings, g.keyform_binding, read(g.mesh_a as usize)));
    for object in ir.draw_groups.iter().flat_map(|g| &g.objects) {
        if let DrawOrderObject::Group { binding, .. } = object {
            mark(&mut bindings, *binding, true);
        }
    }

    let mut parameters = vec![None; ir.parameters.len()];
    for (binding, seen) in ir.keyform_bindings.iter().zip(bindings) {
        let Some(seen) = seen else { continue };
        for axis in binding.axes.iter().filter_map(|a| ir.parameter_bindings.get(*a as usize)) {
            mark(&mut parameters, axis.parameter, seen);
        }
    }
    for shape in &ir.blend_shapes {
        let seen = match shape.target {
            BlendTarget::Warp(k) => warps.get(k as usize) == Some(&true),
            BlendTarget::Rotation(k) => rotations.get(k as usize) == Some(&true),
            BlendTarget::Drawable(k) => read(k as usize),
            BlendTarget::Glue(k) => ir.glues.get(k as usize).is_some_and(|g| read(g.mesh_a as usize)),
            BlendTarget::Group { .. } => true,
        };
        mark(&mut parameters, shape.parameter, seen);
        for limit in shape.limits.iter().filter_map(|l| ir.blend_limits.get(*l as usize)) {
            mark(&mut parameters, limit.parameter, seen);
        }
    }
    for input in ir.physics.iter().flat_map(|p| &p.groups).flat_map(|g| &g.inputs) {
        if let Some(at) = ir.parameters.iter().position(|p| p.id == input.source) {
            mark(&mut parameters, at as u32, true);
        }
    }
    parameters.iter().map(|p| *p == Some(false)).collect()
}

/// Where one parameter's value falls among a binding's keys.
#[derive(Debug, Clone, Copy)]
struct AxisPosition {
    /// Index of the key at or below the value.
    lower: usize,
    /// How far towards the next key, in `0..=1`.
    fraction: f32,
}

/// Posing, on the normalized model.
///
/// A trait rather than inherent methods, because [`CubismIr`] belongs to
/// `a2d-core` -- a package stores it, and `a2d-pack` may not depend on a
/// format crate -- while the evaluation belongs here, beside the decoder the
/// model was derived from. The orphan rule reserves inherent impls for the
/// crate that defines a type, so this is what "methods on the IR" has to look
/// like. [`Moc3`] derefs to the model, so `moc.pose(..)` still reads the same.
pub trait CubismEval {
    /// Poses the model at the given parameter values.
    ///
    /// `values` is indexed by parameter, in the model's own order; anything
    /// short is filled from the parameters' defaults, and every value is
    /// clamped into its parameter's range before use. Part opacities may
    /// follow the parameters, in part order; an absent one is 1.
    fn pose(&self, values: &[f32]) -> Pose;
}

/// The parts of posing that are not API.
///
/// Kept off [`CubismEval`] so that having the model does not mean publishing
/// how it is walked; a trait only because the helpers call each other through
/// `self` and the type is foreign.
trait EvalInternals {
    /// As [`CubismEval::pose`]; without `all`, a drawable that
    /// [`EvalInternals::read_drawables`] leaves out holds no points.
    fn pose_some(&self, values: &[f32], all: bool) -> Pose;
    /// Which drawables have their points read.
    fn read_drawables(&self, opacities: &[f32]) -> Vec<bool>;
    fn resolve_values(&self, values: &[f32]) -> Vec<f32>;
    fn part_opacities(&self, values: &[f32]) -> Vec<f32>;
    fn weights(&self, values: &[f32]) -> Weights;
    fn within_keys(&self, axes: &[u32], values: &[f32]) -> bool;
    fn parents_first(&self) -> Vec<usize>;
    fn shades(&self, order: &[usize], warps: &[Shade], rotations: &[Shade]) -> Vec<Shade>;
    fn needed_deformers(&self, order: &[usize], read: &[bool]) -> Vec<bool>;
    fn frames(
        &self,
        order: &[usize],
        needed: &[bool],
        warps: Vec<Vec<(f32, f32)>>,
        rotations: &[RotationKeyform],
    ) -> Vec<Resolved>;
    fn blends(&self, values: &[f32]) -> Vec<Blend<'_>>;
    fn apply_glue(
        &self,
        drawables: &mut [Vec<(f32, f32)>],
        unstable: &[usize],
        weights: &Weights,
        blends: &[Blend<'_>],
    );
}

/// What every keyform binding blends at one set of values. Worked out once, since
/// several elements usually share a binding.
struct Weights {
    bindings: Vec<Corners>,
    /// The axes that lie between two keys: how far towards the upper one, and how
    /// many keyforms further that one is.
    between: Vec<(f32, usize)>,
}

/// One binding's keyforms: the first, and the axes that add more to it.
struct Corners {
    base: usize,
    between: Range<usize>,
    /// Whether every value is within its keys.
    within: bool,
}

impl Weights {
    /// Keyforms, counted from an element's first, and the weight of each. Every
    /// axis between two keys doubles them, so they are not stored.
    fn of(&self, binding: u32) -> impl Iterator<Item = (usize, f32)> + '_ {
        let corners = self.bindings.get(binding as usize);
        let base = corners.map_or(0, |c| c.base);
        let between = corners.map_or(&[][..], |c| &self.between[c.between.clone()]);
        (0..1usize << between.len()).filter_map(move |corner| {
            let mut index = base;
            let mut weight = 1.0f32;
            for (axis, (fraction, stride)) in between.iter().enumerate() {
                if corner >> axis & 1 == 1 {
                    weight *= fraction;
                    index = index.saturating_add(*stride);
                } else {
                    weight *= 1.0 - fraction;
                }
            }
            // Keyform counts are 32-bit, so this stays past every table
            // without overflowing what is added to it.
            (weight > 0.0).then_some((index.min(u32::MAX as usize), weight))
        })
    }

    fn within_keys(&self, binding: u32) -> bool {
        self.bindings.get(binding as usize).is_none_or(|c| c.within)
    }
}

/// A blend shape at the current values: the difference keyforms either side of
/// its parameter, counted from its first, and the weight of each. The weights
/// include the limit factor and are zero where the shape does nothing.
struct Blend<'a> {
    shape: &'a BlendShape,
    weights: [(usize, f32); 2],
}

impl Blend<'_> {
    /// The keyforms to add, as indices into the target's table.
    fn keyforms(&self) -> impl Iterator<Item = (usize, f32)> + '_ {
        let begin = self.shape.keyform_begin as usize;
        self.weights.iter().filter(|w| w.1 != 0.0).map(move |(k, w)| (begin + k, *w))
    }
}

impl CubismEval for CubismIr {
    /// Poses the model at the given parameter values.
    ///
    /// `values` is indexed by parameter, in the model's own order; anything
    /// short is filled from the parameters' defaults, and every value is
    /// clamped into its parameter's range before use.
    fn pose(&self, values: &[f32]) -> Pose {
        self.pose_some(values, true)
    }
}

/// The pose playback needs: what is drawn or hit-tested is as [`CubismEval::pose`]
/// has it, and a drawable nothing reads holds no points.
pub(crate) fn pose_shown(ir: &CubismIr, values: &[f32]) -> Pose {
    ir.pose_some(values, false)
}

impl EvalInternals for CubismIr {
    fn pose_some(&self, values: &[f32], all: bool) -> Pose {
        let resolved = self.resolve_values(values);

        // Each element's keyforms are blended first, then its blend shapes are
        // added, then the tree is walked, because a deformer's own shape has to
        // exist before it can move a child.
        let blends = self.blends(&resolved);
        let weights = self.weights(&resolved);
        let mut warp_shades: Vec<Shade> = self
            .warp_deformers
            .iter()
            .map(|w| {
                // No track at all means the source never faded a warp, which
                // is fully opaque rather than fully transparent.
                let opacity = if self.warp_keyform_opacities.is_empty() { 1.0 } else { 0.0 };
                let mut shade = Shade { opacity, color: base_color(&self.warp_keyform_colors) };
                for (keyform, weight) in weights.of(w.keyform_binding) {
                    let at = w.keyform_begin as usize + keyform;
                    if let Some(o) = self.warp_keyform_opacities.get(at) {
                        shade.opacity += o * weight;
                    }
                    add_color(&mut shade.color, &self.warp_keyform_colors, at, weight);
                }
                shade
            })
            .collect();
        for blend in &blends {
            let BlendTarget::Warp(i) = blend.shape.target else { continue };
            let Some(shade) = warp_shades.get_mut(i as usize) else { continue };
            for (at, weight) in blend.keyforms() {
                if let Some(o) = self.warp_keyform_opacities.get(at) {
                    shade.opacity += o * weight;
                }
                add_color(&mut shade.color, &self.warp_keyform_colors, at, weight);
            }
        }
        for (shade, w) in warp_shades.iter_mut().zip(&self.warp_deformers) {
            if !weights.within_keys(w.keyform_binding) {
                shade.opacity = 0.0;
            }
        }

        let mut rotation_colors = Vec::with_capacity(self.rotation_deformers.len());
        let mut rotations: Vec<RotationKeyform> = self
            .rotation_deformers
            .iter()
            .map(|r| {
                let mut out = RotationKeyform::default();
                let mut color = base_color(&self.rotation_keyform_colors);
                for (keyform, weight) in weights.of(r.keyform_binding) {
                    let at = r.keyform_begin as usize + keyform;
                    add_color(&mut color, &self.rotation_keyform_colors, at, weight);
                    if let Some(k) = self.rotation_keyforms.get(at) {
                        add_rotation(&mut out, k, weight);
                    }
                }
                rotation_colors.push(color);
                out
            })
            .collect();
        let mut blended = vec![false; rotations.len()];
        for blend in &blends {
            let BlendTarget::Rotation(i) = blend.shape.target else { continue };
            let i = i as usize;
            let (Some(out), Some(color)) = (rotations.get_mut(i), rotation_colors.get_mut(i)) else {
                continue;
            };
            blended[i] = true;
            for (at, weight) in blend.keyforms() {
                add_color(color, &self.rotation_keyform_colors, at, weight);
                if let Some(k) = self.rotation_keyforms.get(at) {
                    add_rotation(out, k, weight);
                }
            }
        }
        let order = self.parents_first();
        // Whether a rotation lies at or above each deformer.
        let mut turned = vec![false; self.deformers.len()];
        for &i in &order {
            let d = &self.deformers[i];
            let nested = d.parent.is_some_and(|p| turned.get(p as usize) == Some(&true));
            turned[i] = nested || matches!(d.kind, DeformerKind::Rotation(_));
            let DeformerKind::Rotation(r) = d.kind else { continue };
            let r = r as usize;
            // Only a blend shape can carry a value out of its range, so only the
            // deformers that have one are held to it.
            let Some(out) = rotations.get_mut(r).filter(|_| blended[r]) else { continue };
            // A rotation with no other above it, whatever warps are, stores its
            // scale in canvas units per pixel.
            let ppu = self.canvas.pixels_per_unit;
            let unit = if !nested && ppu > 0.0 { ppu } else { 1.0 };
            out.scale = out.scale.clamp(0.0001 / unit, 100.0 / unit);
            out.angle = out.angle.clamp(-3600.0, 3600.0);
        }
        // The keyforms are measured from the deformer's base angle, so the
        // frame's real angle is the two together. The base is a constant of the
        // deformer, not of a keyform, so it is added once rather than blended.
        for (out, r) in rotations.iter_mut().zip(&self.rotation_deformers) {
            out.angle += r.base_angle;
            if !weights.within_keys(r.keyform_binding) {
                out.opacity = 0.0;
            }
        }

        let rotation_shades: Vec<Shade> =
            rotations.iter().zip(rotation_colors).map(|(r, color)| Shade { opacity: r.opacity, color }).collect();
        let shades = self.shades(&order, &warp_shades, &rotation_shades);
        let part_opacities = self.part_opacities(values);

        let mut own_opacities = Vec::with_capacity(self.drawables.len());
        let mut draw_orders = Vec::with_capacity(self.drawables.len());
        let mut own_colors = Vec::with_capacity(self.drawables.len());
        for d in &self.drawables {
            let mut opacity = if self.drawable_keyform_opacities.is_empty() { 1.0 } else { 0.0 };
            // The artist's animated value, which rests at 500 where a model
            // carries no track for it.
            let mut order = if self.drawable_keyform_draw_orders.is_empty() { 500.0 } else { 0.0 };
            let mut color = base_color(&self.drawable_keyform_colors);
            for (keyform, weight) in weights.of(d.keyform_binding) {
                let at = d.keyform_begin as usize + keyform;
                if let Some(o) = self.drawable_keyform_opacities.get(at) {
                    opacity += o * weight;
                }
                if let Some(o) = self.drawable_keyform_draw_orders.get(at) {
                    order += o * weight;
                }
                add_color(&mut color, &self.drawable_keyform_colors, at, weight);
            }
            own_opacities.push(opacity);
            draw_orders.push(order);
            own_colors.push(color);
        }
        for blend in &blends {
            let BlendTarget::Drawable(i) = blend.shape.target else { continue };
            let i = i as usize;
            let (Some(opacity), Some(order), Some(color)) =
                (own_opacities.get_mut(i), draw_orders.get_mut(i), own_colors.get_mut(i))
            else {
                continue;
            };
            for (at, weight) in blend.keyforms() {
                if let Some(o) = self.drawable_keyform_opacities.get(at) {
                    *opacity += o * weight;
                }
                if let Some(o) = self.drawable_keyform_draw_orders.get(at) {
                    *order += o * weight;
                }
                add_color(color, &self.drawable_keyform_colors, at, weight);
            }
        }
        for blend in &blends {
            let BlendTarget::Drawable(i) = blend.shape.target else { continue };
            if let Some(order) = draw_orders.get_mut(i as usize) {
                *order = order.clamp(0.0, 1000.0);
            }
        }
        for (opacity, d) in own_opacities.iter_mut().zip(&self.drawables) {
            if !weights.within_keys(d.keyform_binding) {
                *opacity = 0.0;
            }
        }

        let colored = !(self.warp_keyform_colors.is_empty()
            && self.rotation_keyform_colors.is_empty()
            && self.drawable_keyform_colors.is_empty());
        let mut colors = Vec::new();
        let mut opacities = Vec::with_capacity(self.drawables.len());
        for (d, (opacity, color)) in self.drawables.iter().zip(own_opacities.into_iter().zip(own_colors)) {
            let parent = d.parent_deformer.and_then(|p| shades.get(p as usize));
            // What the artist hid by fading a deformer is hidden here too: the
            // drawable shows its own opacity times its parent's, which already
            // carries every ancestor's.
            let inherited = parent.map_or(1.0, |p| p.opacity);
            // A non-finite factor must not reach a renderer as a NaN alpha, so
            // it counts as fully faded.
            let product = opacity * inherited;
            let shown = if product.is_finite() { product.clamp(0.0, 1.0) } else { 0.0 };
            // The drawable's own part and every part around it; a deformer's
            // part plays no role. Masks read geometry only, so are unaffected.
            let part = d.part.and_then(|p| part_opacities.get(p as usize));
            opacities.push(shown * part.copied().unwrap_or(1.0));
            if colored {
                colors.push(under(parent.map_or(KeyformColor::NEUTRAL, |p| p.color), color));
            }
        }

        // Every number above is worked out for every element; the points only for
        // the drawables something reads and the deformers they hang off. An empty
        // one passes through what follows.
        let read = if all { vec![true; self.drawables.len()] } else { self.read_drawables(&opacities) };
        let needed = self.needed_deformers(&order, &read);
        let mut warps: Vec<Vec<(f32, f32)>> = vec![Vec::new(); self.warp_deformers.len()];
        for (deformer, _) in self.deformers.iter().zip(&needed).filter(|(_, needed)| **needed) {
            let DeformerKind::Warp(i) = deformer.kind else { continue };
            let i = i as usize;
            let (Some(grid), Some(w)) = (warps.get_mut(i), self.warp_deformers.get(i)) else { continue };
            *grid = vec![(0.0f32, 0.0f32); w.point_count as usize];
            for (keyform, weight) in weights.of(w.keyform_binding) {
                if let Some(source) = self.keyforms.warp(w.keyform_begin as usize + keyform, grid.len()) {
                    add_points(grid, source, weight);
                }
            }
        }
        for blend in &blends {
            let BlendTarget::Warp(i) = blend.shape.target else { continue };
            let Some(grid) = warps.get_mut(i as usize).filter(|grid| !grid.is_empty()) else { continue };
            for (at, weight) in blend.keyforms() {
                if let Some(source) = self.keyforms.warp(at, grid.len()) {
                    add_points(grid, source, weight);
                }
            }
        }
        let frames = self.frames(&order, &needed, warps, &rotations);

        let mut drawables = Vec::with_capacity(self.drawables.len());
        for (d, read) in self.drawables.iter().zip(read) {
            let mut points = Vec::new();
            if read {
                points.resize(d.vertex_count(), (0.0f32, 0.0f32));
                for (keyform, weight) in weights.of(d.keyform_binding) {
                    let at = d.keyform_begin as usize + keyform;
                    if let Some(source) = self.keyforms.drawable(at, points.len()) {
                        add_points(&mut points, source, weight);
                    }
                }
            }
            drawables.push(points);
        }
        for blend in &blends {
            let BlendTarget::Drawable(i) = blend.shape.target else { continue };
            let Some(points) = drawables.get_mut(i as usize) else { continue };
            for (at, weight) in blend.keyforms() {
                if let Some(source) = self.keyforms.drawable(at, points.len()) {
                    add_points(points, source, weight);
                }
            }
        }

        let mut unstable = Vec::new();
        let mut local = Vec::new();
        for (index, (d, points)) in self.drawables.iter().zip(&mut drawables).enumerate() {
            let parent = d.parent_deformer.and_then(|p| frames.get(p as usize));
            // Keep the un-deformed coordinates: if the chain produces something
            // unusable they are what is reported, so a caller never receives a
            // non-finite vertex to hand to a renderer.
            local.clear();
            local.extend_from_slice(points);
            if let Some(parent) = parent {
                parent.carry(points);
            }
            if points.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
                points.clone_from(&local);
                unstable.push(index);
            }
        }

        // Glue runs last of everything that moves a vertex: it joins positions
        // that only exist once every drawable has been carried up its own
        // chain, and it is what closes the seams those chains open.
        self.apply_glue(&mut drawables, &unstable, &weights, &blends);

        // A MOC3 stores y running down the canvas, the way an image's rows
        // do; everything downstream of `formats/` takes y as running up.
        // Converting here rather than at emit keeps `bounds` and `emit`
        // agreeing, and keeps the whole chain above -- deformer grids,
        // rotation frames, keyform blending -- working in the file's own
        // space, where the numbers mean what the format says they mean.
        for points in &mut drawables {
            for point in points {
                point.1 = -point.1;
            }
        }

        let mut group_draw_orders = vec![500.0f32; self.draw_groups.len()];
        for object in self.draw_groups.iter().flat_map(|g| &g.objects) {
            let DrawOrderObject::Group { group, binding, draw_orders: keyed } = object else { continue };
            let Some(slot) = group_draw_orders.get_mut(*group as usize) else { continue };
            if keyed.is_empty() {
                continue;
            }
            *slot = weights.of(*binding).filter_map(|(keyform, weight)| keyed.get(keyform).map(|o| o * weight)).sum();
        }
        for blend in &blends {
            let BlendTarget::Group { group, draw_orders: keyed } = &blend.shape.target else { continue };
            let Some(slot) = group_draw_orders.get_mut(*group as usize) else { continue };
            for (k, weight) in blend.weights {
                *slot += keyed.get(k).map_or(0.0, |o| o * weight);
            }
        }
        for blend in &blends {
            let BlendTarget::Group { group, .. } = blend.shape.target else { continue };
            if let Some(slot) = group_draw_orders.get_mut(group as usize) {
                *slot = slot.clamp(0.0, 1000.0);
            }
        }

        Pose { drawables, opacities, draw_orders, group_draw_orders, colors, unstable }
    }

    fn read_drawables(&self, opacities: &[f32]) -> Vec<bool> {
        let mut read: Vec<bool> = opacities.iter().map(|o| !hidden(*o)).collect();
        let mark = |read: &mut Vec<bool>, i: u32| {
            if let Some(slot) = read.get_mut(i as usize) {
                *slot = true;
            }
        };
        for (d, opacity) in self.drawables.iter().zip(opacities) {
            if !hidden(*opacity) {
                d.masks.iter().for_each(|m| mark(&mut read, *m));
            }
        }
        // Hit testing ignores opacity.
        self.hit_areas.iter().for_each(|a| mark(&mut read, a.drawable));
        // A glue reads both meshes as the glues before it left them, so last to first.
        for glue in self.glues.iter().rev() {
            if [glue.mesh_a, glue.mesh_b].iter().any(|m| read.get(*m as usize) == Some(&true)) {
                mark(&mut read, glue.mesh_a);
                mark(&mut read, glue.mesh_b);
            }
        }
        read
    }

    /// Parameter values, defaulted and clamped.
    fn resolve_values(&self, values: &[f32]) -> Vec<f32> {
        self.parameters
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let raw = values.get(i).copied().filter(|v| v.is_finite()).unwrap_or(p.default);
                p.clamp(raw)
            })
            .collect()
    }

    /// Each part's opacity times that of every part around it.
    fn part_opacities(&self, values: &[f32]) -> Vec<f32> {
        const UNKNOWN: f32 = -1.0;
        const ON_PATH: f32 = -2.0;
        let own = |part: usize| {
            values.get(self.parameters.len() + part).filter(|v| v.is_finite()).map_or(1.0, |v| v.clamp(0.0, 1.0))
        };
        let mut out = vec![UNKNOWN; self.part_ids.len()];
        let mut path = Vec::new();
        for start in 0..out.len() {
            // Up to a root or a part already worked out, then back down, so
            // each part is visited once. A cycle stops at its own mark.
            let mut at = Some(start);
            while let Some(part) = at.filter(|p| out.get(*p) == Some(&UNKNOWN)) {
                out[part] = ON_PATH;
                path.push(part);
                at = self.part_parents.get(part).copied().flatten().map(|p| p as usize);
            }
            let mut product = at.and_then(|p| out.get(p)).copied().filter(|v| *v >= 0.0).unwrap_or(1.0);
            while let Some(part) = path.pop() {
                product *= own(part);
                out[part] = product;
            }
        }
        out
    }

    /// Where the values fall in every binding's keyform grid.
    ///
    /// The grid has one axis per parameter binding, so a value between two keys
    /// on every axis lands between `2^axes` keyforms, weighted multilinearly —
    /// the same rule as bilinear interpolation, in as many dimensions as there
    /// are parameters.
    fn weights(&self, values: &[f32]) -> Weights {
        let mut between = Vec::new();
        let mut corners = |axes: &[u32]| {
            let start = between.len();
            // Only an axis between two keys doubles the corners; one on a key just
            // moves the base.
            let (mut base, mut stride) = (0usize, 1usize);
            for axis in axes {
                let pb = self.parameter_bindings.get(*axis as usize)?;
                let value = pb.parameter.try_into().ok().and_then(|i: usize| values.get(i).copied()).unwrap_or(0.0);
                let AxisPosition { lower, fraction } = locate(&pb.keys, value);
                let mut key = lower;
                if fraction != 0.0 && fraction != 1.0 && between.len() - start < MAX_BLEND_AXES {
                    if fraction.is_nan() {
                        return None;
                    }
                    between.push((fraction, stride));
                } else if fraction >= 0.5 {
                    // On the upper key, or past the cap and snapped to the nearer.
                    key += 1;
                }
                // The first axis varies fastest. Saturating: a hand-edited binding
                // can name more axes than an index holds.
                base = base.saturating_add(key.saturating_mul(stride));
                stride = stride.saturating_mul(pb.keys.len());
            }
            Some((base, start..between.len()))
        };
        let bindings = self
            .keyform_bindings
            .iter()
            .map(|KeyformBinding { axes }| {
                // One with an axis that names no parameter binding, or a value that is
                // not a number, rests on the first keyform.
                let (base, between) = corners(axes).unwrap_or_default();
                Corners { base, between, within: self.within_keys(axes, values) }
            })
            .collect();
        Weights { bindings, between }
    }

    /// Whether every parameter an element follows is within the element's own
    /// keys. A deformer or a drawable that is not is fully transparent
    /// (docs/cubism-moc3.md, "Parameters to keyforms", for why).
    fn within_keys(&self, axes: &[u32], values: &[f32]) -> bool {
        axes.iter().filter_map(|axis| self.parameter_bindings.get(*axis as usize)).all(|pb| {
            let (Some(first), Some(last)) = (pb.keys.first(), pb.keys.last()) else { return true };
            let value = values.get(pb.parameter as usize).copied().unwrap_or(0.0);
            (first - KEY_TOLERANCE..=last + KEY_TOLERANCE).contains(&value)
        })
    }

    /// Where every blend shape stands.
    fn blends(&self, values: &[f32]) -> Vec<Blend<'_>> {
        let value_of = |parameter: u32| values.get(parameter as usize).copied().unwrap_or(0.0);
        self.blend_shapes
            .iter()
            .map(|shape| {
                let value = value_of(shape.parameter);
                // The differences at the key 0 are all zero.
                let factor = if value == 0.0 && shape.keys.contains(&0.0) {
                    0.0
                } else {
                    shape
                        .limits
                        .iter()
                        .filter_map(|l| self.blend_limits.get(*l as usize))
                        .map(|l| limit_at(&l.points, value_of(l.parameter)))
                        .fold(1.0, f32::min)
                };
                let weights = if factor == 0.0 {
                    [(0, 0.0); 2]
                } else {
                    let AxisPosition { lower, fraction } = locate(&shape.keys, value);
                    [(lower, (1.0 - fraction) * factor), (lower + 1, fraction * factor)]
                };
                Blend { shape, weights }
            })
            .collect()
    }

    /// Pulls each glue's vertex pairs together.
    ///
    /// The intensity is blended through the glue's own keyform binding, with
    /// the same weights machinery as any other keyform, then for every pair
    /// `A' = A + (B - A) * wa * I` and `B' = B + (A - B) * wb * I`, both read
    /// before either is written. Glues run in file order, each seeing the
    /// result of the ones before it.
    ///
    /// A glue is skipped when either mesh is unstable: such a mesh holds its
    /// own un-deformed coordinates, which are in the wrong space to join to.
    fn apply_glue(
        &self,
        drawables: &mut [Vec<(f32, f32)>],
        unstable: &[usize],
        weights: &Weights,
        blends: &[Blend<'_>],
    ) {
        // What the blend shapes add to each glue's intensity, where any does.
        let mut added: Vec<Option<f32>> = vec![None; self.glues.len()];
        for blend in blends {
            let BlendTarget::Glue(i) = blend.shape.target else { continue };
            let Some(slot) = added.get_mut(i as usize) else { continue };
            let sum = slot.get_or_insert(0.0);
            for (at, weight) in blend.keyforms() {
                *sum += self.glue_intensities.get(at).map_or(0.0, |i| i * weight);
            }
        }
        for (glue, added) in self.glues.iter().zip(added) {
            let (a, b) = (glue.mesh_a as usize, glue.mesh_b as usize);
            if unstable.contains(&a) || unstable.contains(&b) {
                continue;
            }
            let mut intensity = 0.0f32;
            for (keyform, weight) in weights.of(glue.keyform_binding) {
                if let Some(i) = self.glue_intensities.get(glue.keyform_begin as usize + keyform) {
                    intensity += i * weight;
                }
            }
            if let Some(added) = added {
                intensity = (intensity + added).clamp(0.0, 1.0);
            }
            if intensity == 0.0 || !intensity.is_finite() {
                continue;
            }
            for pair in &glue.pairs {
                let (va, vb) = (pair.vertex_a as usize, pair.vertex_b as usize);
                let (Some(pa), Some(pb)) = (
                    drawables.get(a).and_then(|m| m.get(va)).copied(),
                    drawables.get(b).and_then(|m| m.get(vb)).copied(),
                ) else {
                    continue;
                };
                let (ka, kb) = (pair.weight_a * intensity, pair.weight_b * intensity);
                let moved_a = (pa.0 + (pb.0 - pa.0) * ka, pa.1 + (pb.1 - pa.1) * ka);
                let moved_b = (pb.0 + (pa.0 - pb.0) * kb, pb.1 + (pa.1 - pb.1) * kb);
                // Weights are only required to be finite, so a huge one can
                // overflow here. A pair that would produce a non-finite vertex
                // is left where it was rather than handed on to emit.
                let finite = |p: (f32, f32)| p.0.is_finite() && p.1.is_finite();
                if !finite(moved_a) || !finite(moved_b) {
                    continue;
                }
                if let Some(slot) = drawables.get_mut(a).and_then(|m| m.get_mut(va)) {
                    *slot = moved_a;
                }
                if let Some(slot) = drawables.get_mut(b).and_then(|m| m.get_mut(vb)) {
                    *slot = moved_b;
                }
            }
        }
    }

    /// Every deformer once, each after its parent.
    fn parents_first(&self) -> Vec<usize> {
        let mut listed = vec![false; self.deformers.len()];
        let mut order = Vec::with_capacity(self.deformers.len());
        let mut chain = Vec::new();
        for start in 0..self.deformers.len() {
            // Up to a root or one already listed, then back down. The tree is
            // checked acyclic on parse; a cycle would stop at its own mark.
            let mut at = Some(start);
            while let Some(i) = at.filter(|i| listed.get(*i) == Some(&false)) {
                listed[i] = true;
                chain.push(i);
                at = self.deformers[i].parent.map(|p| p as usize);
            }
            order.extend(chain.drain(..).rev());
        }
        order
    }

    /// What every deformer hands down of its opacity and colours, from those of
    /// the warps and rotations themselves. Indexed like `self.deformers`.
    fn shades(&self, order: &[usize], warps: &[Shade], rotations: &[Shade]) -> Vec<Shade> {
        let mut out = vec![Shade::NEUTRAL; self.deformers.len()];
        for &i in order {
            let deformer = &self.deformers[i];
            let parent = deformer.parent.and_then(|p| out.get(p as usize)).copied().unwrap_or(Shade::NEUTRAL);
            let own = match deformer.kind {
                DeformerKind::Warp(w) => warps.get(w as usize),
                DeformerKind::Rotation(r) => rotations.get(r as usize),
            };
            let own = own.copied().unwrap_or(Shade::NEUTRAL);
            out[i] =
                Shade { opacity: parent.opacity * own.opacity.clamp(0.0, 1.0), color: under(parent.color, own.color) };
        }
        out
    }

    /// The deformers that move a drawable whose points are read.
    fn needed_deformers(&self, order: &[usize], read: &[bool]) -> Vec<bool> {
        let mut needed = vec![false; self.deformers.len()];
        for (d, _) in self.drawables.iter().zip(read).filter(|(_, read)| **read) {
            if let Some(slot) = d.parent_deformer.and_then(|p| needed.get_mut(p as usize)) {
                *slot = true;
            }
        }
        // Children first, so that each hands it on to its parent.
        for &i in order.iter().rev() {
            let on = needed[i];
            if let Some(slot) = self.deformers[i].parent.and_then(|p| needed.get_mut(p as usize)) {
                *slot |= on;
            }
        }
        needed
    }

    /// Resolves the needed deformers into canvas space.
    ///
    /// See the module doc for the rule. The result is indexed like
    /// `self.deformers`; one that is not needed is left as the identity. A
    /// deformer whose parent index points nowhere is resolved as a root, the same
    /// as one with no parent.
    fn frames(
        &self,
        order: &[usize],
        needed: &[bool],
        mut warps: Vec<Vec<(f32, f32)>>,
        rotations: &[RotationKeyform],
    ) -> Vec<Resolved> {
        let mut out: Vec<Resolved> = (0..self.deformers.len()).map(|_| Resolved::identity()).collect();
        for &i in order.iter().filter(|i| needed[**i]) {
            let deformer = &self.deformers[i];
            let parent = deformer.parent.and_then(|p| out.get(p as usize));
            out[i] = match deformer.kind {
                // No other deformer names this grid (`Deformer::tree_problem`).
                DeformerKind::Warp(w) => resolve_warp(
                    warps.get_mut(w as usize).map(std::mem::take).unwrap_or_default(),
                    self.warp_deformers.get(w as usize),
                    parent,
                ),
                DeformerKind::Rotation(r) => resolve_rotation(rotations.get(r as usize), parent),
            };
        }
        out
    }
}

/// An opacity and a colour: a deformer's own, or with those of every deformer
/// from the root down to it.
#[derive(Debug, Clone, Copy)]
struct Shade {
    opacity: f32,
    color: KeyformColor,
}

impl Shade {
    const NEUTRAL: Shade = Shade { opacity: 1.0, color: KeyformColor::NEUTRAL };
}

/// A deformer resolved into canvas space.
#[derive(Debug, Clone)]
struct Resolved {
    frame: Frame,
    /// The product of every rotation's scale from the root down to here. A warp
    /// adds none of its own: it passes its parent's through.
    total_scale: f32,
}

/// What an element's colour starts from before its keyforms are added: nothing
/// where the model holds colours for its kind, else the colours that change
/// nothing.
fn base_color(table: &[KeyformColor]) -> KeyformColor {
    if table.is_empty() {
        KeyformColor::NEUTRAL
    } else {
        KeyformColor::default()
    }
}

fn add_color(out: &mut KeyformColor, table: &[KeyformColor], at: usize, weight: f32) {
    let Some(c) = table.get(at) else { return };
    let add = |out: &mut Rgb, c: Rgb| {
        out.r += c.r * weight;
        out.g += c.g * weight;
        out.b += c.b * weight;
    };
    add(&mut out.multiply, c.multiply);
    add(&mut out.screen, c.screen);
}

/// `own` colours, held to `0..=1`, seen through a parent's: multiply colours
/// multiply, screen colours screen. That they combine this way is assumed, not
/// taken from Cubism.
fn under(parent: KeyformColor, own: KeyformColor) -> KeyformColor {
    let each = |p: Rgb, o: Rgb, f: fn(f32, f32) -> f32| {
        Rgb::new(f(p.r, o.r.clamp(0.0, 1.0)), f(p.g, o.g.clamp(0.0, 1.0)), f(p.b, o.b.clamp(0.0, 1.0)))
    };
    KeyformColor {
        multiply: each(parent.multiply, own.multiply, |p, o| p * o),
        screen: each(parent.screen, own.screen, |p, o| p + o - p * o),
    }
}

fn add_points(out: &mut [(f32, f32)], source: &[f32], weight: f32) {
    for (out, pair) in out.iter_mut().zip(source.chunks_exact(2)) {
        out.0 += pair[0] * weight;
        out.1 += pair[1] * weight;
    }
}

fn add_rotation(out: &mut RotationKeyform, k: &RotationKeyform, weight: f32) {
    out.origin.0 += k.origin.0 * weight;
    out.origin.1 += k.origin.1 * weight;
    out.angle += k.angle * weight;
    out.scale += k.scale * weight;
    out.opacity += k.opacity * weight;
}

/// A limit's weight at `value`: linear between its points, held beyond them.
fn limit_at(points: &[(f32, f32)], value: f32) -> f32 {
    let upper = points.partition_point(|p| p.0 <= value);
    match (upper.checked_sub(1).and_then(|i| points.get(i)), points.get(upper)) {
        (Some(a), Some(b)) => a.1 + (b.1 - a.1) * (value - a.0) / (b.0 - a.0),
        (Some(a), None) => a.1,
        (None, Some(b)) => b.1,
        (None, None) => 1.0,
    }
}

#[derive(Debug, Clone)]
enum Frame {
    /// A warp, with its grid already carried into canvas space.
    Warp(Warp),
    /// A rotation, with its origin in canvas space and its angle in degrees,
    /// the sum of everything above it. `turn` is that angle's sine and cosine,
    /// worked out once rather than for every point.
    Rotation { origin: (f32, f32), angle: f32, turn: (f32, f32) },
    /// Maps a point to itself: a deformer that could not be found or is not needed,
    /// or a warp without a cell.
    Identity,
}

impl Frame {
    fn rotation(origin: (f32, f32), angle: f32) -> Self {
        Frame::Rotation { origin, angle, turn: angle.to_radians().sin_cos() }
    }
}

impl Resolved {
    fn identity() -> Self {
        Self { frame: Frame::Identity, total_scale: 1.0 }
    }

    /// Carries points from this deformer's child space into canvas space.
    fn carry(&self, points: &mut [(f32, f32)]) {
        match &self.frame {
            Frame::Warp(warp) => points.iter_mut().for_each(|p| *p = warp.at(*p)),
            Frame::Rotation { origin, turn, .. } => {
                points.iter_mut().for_each(|p| *p = rotate_point(*origin, *turn, self.total_scale, *p))
            }
            Frame::Identity => {}
        }
    }

    fn map(&self, point: (f32, f32)) -> (f32, f32) {
        let mut one = [point];
        self.carry(&mut one);
        one[0]
    }
}

fn resolve_warp(mut grid: Vec<(f32, f32)>, shape: Option<&WarpDeformer>, parent: Option<&Resolved>) -> Resolved {
    if let Some(p) = parent {
        p.carry(&mut grid);
    }
    // The second division count is the one that runs along a stored row (see
    // `WarpDeformer::divisions`), so it is the number of columns.
    let (rows, columns) = shape.map_or((0, 0), |s| s.divisions);
    let split = shape.is_some_and(|s| s.split_cells);
    let warp = Warp::new(grid, columns as usize, rows as usize, split);
    Resolved { frame: warp.map_or(Frame::Identity, Frame::Warp), total_scale: parent.map_or(1.0, |p| p.total_scale) }
}

/// How far along a warp's own up axis the probe that reads a rotation's turn
/// reaches at first, in the warp's unit square.
const TURN_PROBE: f32 = 0.1;

fn resolve_rotation(key: Option<&RotationKeyform>, parent: Option<&Resolved>) -> Resolved {
    let Some(key) = key else { return Resolved::identity() };
    let Some(p) = parent else {
        return Resolved { frame: Frame::rotation(key.origin, key.angle), total_scale: key.scale };
    };
    let (origin, angle) = match &p.frame {
        Frame::Rotation { angle: parent_angle, .. } => (p.map(key.origin), key.angle + parent_angle),
        Frame::Warp(_) => {
            let origin = p.map(key.origin);
            // Only the warp's position and orientation reach a rotation below
            // it, so the turn is read off a short probe along the warp's own
            // up axis and compared with where that probe would point in an
            // unbent warp. A probe that collapses onto the origin is retried
            // from the other side, then shorter.
            let mut reach = TURN_PROBE;
            let mut found = None;
            for _ in 0..10 {
                let forward = p.map((key.origin.0, key.origin.1 - reach));
                let d = (forward.0 - origin.0, forward.1 - origin.1);
                if d != (0.0, 0.0) {
                    found = Some(d);
                    break;
                }
                let back = p.map((key.origin.0, key.origin.1 + reach));
                let d = (origin.0 - back.0, origin.1 - back.1);
                if d != (0.0, 0.0) {
                    found = Some(d);
                    break;
                }
                reach *= 0.1;
            }
            // A warp squashed flat has no direction to offer. The rotation then
            // keeps its place and its own angle and the model keeps posing, as
            // the SDK does; non-finite results are caught per drawable.
            match found {
                Some(d) => (origin, key.angle + d.1.atan2(d.0).to_degrees() + 90.0),
                None => (origin, key.angle),
            }
        }
        Frame::Identity => (key.origin, key.angle),
    };
    Resolved { frame: Frame::rotation(origin, angle), total_scale: p.total_scale * key.scale }
}

/// Where a value falls among a sorted key list.
///
/// Outside the ends it clamps rather than extrapolating. A deformer or a
/// drawable is not shown there (see `within_keys`), but its shape still clips
/// and pulls on what it is glued to.
fn locate(keys: &[f32], value: f32) -> AxisPosition {
    if keys.len() < 2 {
        return AxisPosition { lower: 0, fraction: 0.0 };
    }
    if value <= keys[0] {
        return AxisPosition { lower: 0, fraction: 0.0 };
    }
    if value >= keys[keys.len() - 1] {
        return AxisPosition { lower: keys.len() - 2, fraction: 1.0 };
    }
    // Keys are strictly increasing, checked on parse.
    let upper = keys.partition_point(|k| *k <= value).max(1);
    let lower = upper - 1;
    let span = keys[upper] - keys[lower];
    let fraction = if span > f32::EPSILON { (value - keys[lower]) / span } else { 0.0 };
    AxisPosition { lower, fraction }
}

/// A warp's grid of `columns` by `rows` cells, and what it does to its children.
#[derive(Debug, Clone)]
struct Warp {
    grid: Vec<(f32, f32)>,
    columns: usize,
    rows: usize,
    split: bool,
    /// The even frame the grid's four corners give: its middle, and its sides
    /// along a row and down a column.
    middle: (f32, f32),
    right: (f32, f32),
    down: (f32, f32),
}

impl Warp {
    /// `None` when the grid has no cell, or holds fewer points than its cells need.
    fn new(grid: Vec<(f32, f32)>, columns: usize, rows: usize, split: bool) -> Option<Warp> {
        if columns == 0 || rows == 0 || grid.len() < (columns + 1) * (rows + 1) {
            return None;
        }
        let last = rows * (columns + 1);
        let corners = [grid[0], grid[columns], grid[last], grid[last + columns]];
        let (x, y) = (corners.map(|p| p.0), corners.map(|p| p.1));
        let middle = |[a, b, c, d]: [f32; 4]| (a + b + c + d) * 0.25;
        let right = |[a, b, c, d]: [f32; 4]| (b - a + d - c) * 0.5;
        let down = |[a, b, c, d]: [f32; 4]| (c - a + d - b) * 0.5;
        Some(Warp {
            columns,
            rows,
            split,
            middle: (middle(x), middle(y)),
            right: (right(x), right(y)),
            down: (down(x), down(y)),
            grid,
        })
    }

    /// Lookup in the grid: bilinear within a cell, or with `split` two flat
    /// triangles (see [`in_split_cell`]).
    ///
    /// A child of a warp lives in the grid's unit square, so its coordinates are
    /// the lookup. Outside the square, see [`Warp::around`].
    fn at(&self, point: (f32, f32)) -> (f32, f32) {
        if !((0.0..=1.0).contains(&point.0) && (0.0..=1.0).contains(&point.1)) {
            return self.around(point);
        }
        let fx = point.0 * self.columns as f32;
        let fy = point.1 * self.rows as f32;
        let ix = (fx as usize).min(self.columns - 1);
        let iy = (fy as usize).min(self.rows - 1);
        let tx = fx - ix as f32;
        let ty = fy - iy as f32;

        let above = iy * (self.columns + 1) + ix;
        let below = above + self.columns + 1;
        let (a, b, c, d) = (self.grid[above], self.grid[above + 1], self.grid[below], self.grid[below + 1]);
        if self.split {
            return in_split_cell([a, b, c, d], tx, ty);
        }
        let top = (a.0 + (b.0 - a.0) * tx, a.1 + (b.1 - a.1) * tx);
        let bottom = (c.0 + (d.0 - c.0) * tx, c.1 + (d.1 - c.1) * tx);
        (top.0 + (bottom.0 - top.0) * ty, top.1 + (bottom.1 - top.1) * ty)
    }

    /// Where the even frame puts a point.
    fn even(&self, u: f32, v: f32) -> (f32, f32) {
        let along = |middle: f32, right: f32, down: f32| middle + right * (u - 0.5) + down * (v - 0.5);
        (along(self.middle.0, self.right.0, self.down.0), along(self.middle.1, self.right.1, self.down.1))
    }

    /// Where the warp carries a point outside its unit square
    /// (docs/cubism-moc3.md, section 4, for how this was measured).
    ///
    /// From [`RING`] on, only the grid's four corners count: they give an even
    /// frame, and the point goes where that frame puts it. In between lies a ring of
    /// cells, one for each border cell and one at each corner, from the grid's border
    /// to that frame. Each is split in two flat triangles, from its top right to its
    /// bottom left, whatever the warp does inside.
    fn around(&self, (u, v): (f32, f32)) -> (f32, f32) {
        let ring = -RING..=1.0 + RING;
        if !(ring.contains(&u) && ring.contains(&v)) {
            return self.even(u, v);
        }
        // Both ends of the cell a coordinate is in, each with its grid line if it is
        // on one.
        let cell = |x: f32, n: usize| {
            if x < 0.0 {
                [(-RING, None), (0.0, Some(0))]
            } else if x > 1.0 {
                [(1.0, Some(n)), (1.0 + RING, None)]
            } else {
                let i = ((x * n as f32) as usize).min(n - 1);
                [i, i + 1].map(|i| (i as f32 / n as f32, Some(i)))
            }
        };
        let (across, down) = (cell(u, self.columns), cell(v, self.rows));
        let at = |x: usize, y: usize| match (across[x], down[y]) {
            ((_, Some(column)), (_, Some(row))) => self.grid[row * (self.columns + 1) + column],
            ((u, _), (v, _)) => self.even(u, v),
        };
        let s = (u - across[0].0) / (across[1].0 - across[0].0);
        let t = (v - down[0].0) / (down[1].0 - down[0].0);
        in_split_cell([at(0, 0), at(1, 0), at(0, 1), at(1, 1)], s, t)
    }
}

/// How far the ring around a warp's unit square reaches, in the square's own
/// widths.
const RING: f32 = 2.0;

/// A point at `(s, t)` of a cell with corners top left, top right, bottom left
/// and bottom right, split into two flat triangles from top right to bottom left.
fn in_split_cell([a, b, c, d]: [(f32, f32); 4], s: f32, t: f32) -> (f32, f32) {
    let from = |o: (f32, f32), p: (f32, f32), q: (f32, f32), s: f32, t: f32| {
        (o.0 + (p.0 - o.0) * s + (q.0 - o.0) * t, o.1 + (p.1 - o.1) * s + (q.1 - o.1) * t)
    };
    if s + t <= 1.0 {
        from(a, b, c, s, t)
    } else {
        from(d, c, b, 1.0 - s, 1.0 - t)
    }
}

/// Places a point in a rotation deformer's frame: `origin + R(angle) * (p * scale)`.
///
/// The angle comes as its sine and cosine. `scale` is the deformer's total
/// scale, the product down the rotation chain.
fn rotate_point(origin: (f32, f32), (sin, cos): (f32, f32), scale: f32, point: (f32, f32)) -> (f32, f32) {
    let x = point.0 * scale;
    let y = point.1 * scale;
    (origin.0 + x * cos - y * sin, origin.1 + x * sin + y * cos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moc3::testing::{Builder, Delta, Shape};
    use crate::moc3::Deformer;
    use crate::{CubismEmit, Moc3};

    fn warp_point(grid: &[(f32, f32)], columns: usize, rows: usize, split: bool, point: (f32, f32)) -> (f32, f32) {
        Warp::new(grid.to_vec(), columns, rows, split).expect("the grid has cells").at(point)
    }

    #[test]
    fn a_grid_without_a_cell_or_with_too_few_points_is_no_warp() {
        for (columns, rows, points) in [(0, 1, 9), (1, 0, 9), (2, 2, 8)] {
            assert!(Warp::new(vec![(1.0, 1.0); points], columns, rows, false).is_none(), "{columns} {rows} {points}");
        }
        assert!(Warp::new(vec![(1.0, 1.0); 9], 2, 2, false).is_some());
    }

    #[test]
    fn only_deformers_above_a_read_drawable_are_needed_and_parents_come_first() {
        let mut moc = hand_model(&[], None, &[(0.0, 0.0)]);
        let kind = DeformerKind::Warp(0);
        let parents = [Some(2), Some(2), Some(4), None, None];
        moc.deformers = parents.map(|parent| Deformer { id: String::new(), parent, kind }).into();
        let mut drawable = moc.drawables[0].clone();
        moc.drawables = [Some(0), Some(1), Some(3), None]
            .map(|parent| {
                drawable.parent_deformer = parent;
                drawable.clone()
            })
            .into();
        let order = moc.parents_first();
        assert_eq!(order, [4, 2, 0, 1, 3]);
        let needed = |read: [bool; 4]| moc.needed_deformers(&order, &read);
        assert_eq!(needed([true, false, false, true]), [true, false, true, false, true]);
        assert_eq!(needed([false, false, true, true]), [false, false, false, true, false]);
        assert_eq!(needed([false; 4]), [false; 5]);
    }

    #[test]
    fn each_binding_has_its_own_weights_and_an_unusable_one_rests_on_the_first_keyform() {
        use crate::moc3::ParameterBinding;
        let keyed = |parameter, keys: &[f32]| ParameterBinding { parameter, keys: keys.to_vec() };
        let ir = CubismIr {
            parameter_bindings: vec![keyed(0, &[0.0, 1.0]), keyed(1, &[0.0, 1.0, 2.0]), keyed(2, &[0.0, 1.0])],
            keyform_bindings: [&[0][..], &[1, 0], &[], &[0, 2], &[0, 9]]
                .map(|axes| KeyformBinding { axes: axes.to_vec() })
                .into(),
            ..CubismIr::default()
        };
        let weights = ir.weights(&[0.25, 1.5, f32::NAN]);
        let of = |binding| weights.of(binding).collect::<Vec<_>>();
        assert_eq!(of(0), [(0, 0.75), (1, 0.25)]);
        assert_eq!(of(1), [(1, 0.375), (2, 0.375), (4, 0.125), (5, 0.125)]);
        for unusable in [2, 3, 4, 5] {
            assert_eq!(of(unusable), [(0, 1.0)], "binding {unusable}");
        }
        assert_eq!([0, 1, 2, 3, 4, 5].map(|b| weights.within_keys(b)), [true, true, true, false, true, true]);

        // The cap on axes between keys is each binding's own.
        let one = KeyformBinding { axes: vec![0] };
        let many = CubismIr { keyform_bindings: vec![one; MAX_BLEND_AXES + 1], ..ir };
        assert_eq!(many.weights(&[0.25]).of(MAX_BLEND_AXES as u32).collect::<Vec<_>>(), [(0, 0.75), (1, 0.25)]);
    }

    #[test]
    fn a_binding_wider_than_the_cap_neither_panics_nor_loses_weight() {
        use crate::moc3::{CubismIr, ParameterBinding};
        let ir = |keys: Vec<f32>, axes: usize| CubismIr {
            parameter_bindings: vec![ParameterBinding { parameter: 0, keys }],
            keyform_bindings: vec![KeyformBinding { axes: vec![0; axes] }],
            ..CubismIr::default()
        };
        let weights_at = |ir: &CubismIr, value: f32| ir.weights(&[value]).of(0).collect::<Vec<_>>();
        // 65 one-key axes used to overflow the corner shift.
        let narrow = ir(vec![0.0], 65);
        assert_eq!(weights_at(&narrow, 0.0), [(0, 1.0)]);
        assert!(narrow.blend_degradations().is_empty());
        assert!(ir(vec![0.0, 1.0], MAX_BLEND_AXES).blend_degradations().is_empty());

        // One past the cap, a quarter of the way: the last axis snaps down.
        let wide = ir(vec![0.0, 1.0], MAX_BLEND_AXES + 1);
        let weights = weights_at(&wide, 0.25);
        assert_eq!(weights.len(), 1 << MAX_BLEND_AXES);
        assert!((weights.iter().map(|w| w.1).sum::<f32>() - 1.0).abs() < 1e-3);
        assert!(weights.iter().all(|w| w.0 < 1 << MAX_BLEND_AXES));
        assert_eq!(wide.blend_degradations().len(), 1);
        // Three quarters: it snaps up.
        assert!(weights_at(&wide, 0.75).iter().all(|w| w.0 >= 1 << MAX_BLEND_AXES));
        // More axes than an index holds.
        let _ = weights_at(&ir(vec![0.0, 1.0], 70), 1.0);
    }

    #[test]
    fn a_model_without_an_opacity_track_poses_fully_opaque() {
        // Every model read before these sections were identified drew opaque,
        // and must keep doing so rather than turning invisible.
        let moc = crate::Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        assert!(moc.drawable_keyform_opacities.is_empty());
        let pose = moc.pose(&[]);
        assert!(pose.opacities.iter().all(|o| *o == 1.0), "{:?}", pose.opacities);
    }

    #[test]
    fn opacity_blends_across_keyforms_like_position_does() {
        // The fixture's parameter has keys at -30, 0 and 30, so a value of 15
        // sits halfway between the second and third keyform.
        let bytes = crate::moc3::tests::Builder::new().opacities(&[1.0, 1.0, 0.0]).build();
        let moc = crate::Moc3::parse(&bytes).expect("should parse");
        assert_eq!(moc.drawable_keyform_opacities.len(), moc.keyforms.drawable_offsets.len());

        let at = |value: f32| {
            let mut values: Vec<f32> = moc.parameters.iter().map(|p| p.default).collect();
            values[0] = value;
            moc.pose(&values).opacities[0]
        };
        assert!((at(0.0) - 1.0).abs() < 1e-5, "{}", at(0.0));
        assert!((at(30.0) - 0.0).abs() < 1e-5, "{}", at(30.0));
        assert!((at(15.0) - 0.5).abs() < 1e-5, "halfway between keys should be halfway: {}", at(15.0));
    }

    fn keys(values: &[f32]) -> Vec<f32> {
        values.to_vec()
    }

    /// The fixture in `moc3` has one parameter with keys at -30, 0 and 30, a
    /// quad that doubles across them, and a drawable in the warp's unit square.
    /// Converts an expectation written in the file's own space.
    ///
    /// The fixture's keyforms are authored the way a MOC3 stores them, with y
    /// running down; `pose` hands back the upward y everything downstream uses.
    /// Keeping the expectations in the authored space and converting them here
    /// means each test still reads against the numbers the fixture contains.
    fn up(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
        points.iter().map(|(x, y)| (*x, -*y)).collect()
    }

    fn posed(angle: f32) -> Vec<(f32, f32)> {
        let moc = crate::Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        moc.pose(&[angle]).drawables.into_iter().next().expect("one drawable")
    }

    #[test]
    fn a_parameter_on_a_key_poses_that_keyform_outright() {
        // At zero the grid is the unit quad, so the drawable's corners land on
        // it: (0,0), (1,0) and (0,1) of the square map to the quad's corners.
        let points = posed(0.0);
        assert_eq!(points, up(&[(0.0, 0.0), (10.0, 0.0), (0.0, 20.0)]));
    }

    #[test]
    fn a_parameter_between_keys_blends_the_keyforms_around_it() {
        // Half way from key 0 to key 30 blends a unit quad with a doubled one.
        let points = posed(15.0);
        assert_eq!(points, up(&[(0.0, 0.0), (15.0, 0.0), (0.0, 30.0)]));
    }

    #[test]
    fn a_parameter_past_its_range_is_clamped_before_it_is_used() {
        // The parameter's own maximum is 30, so anything beyond poses as 30.
        assert_eq!(posed(999.0), posed(30.0));
        assert_eq!(posed(30.0), up(&[(0.0, 0.0), (20.0, 0.0), (0.0, 40.0)]));
    }

    #[test]
    fn an_absent_value_falls_back_to_the_parameter_default() {
        let moc = crate::Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        // ParamAngleX defaults to zero, so an empty slice poses the same.
        assert_eq!(moc.pose(&[]).drawables, moc.pose(&[0.0]).drawables);
    }

    #[test]
    fn a_value_between_two_keys_lands_proportionally_between_them() {
        let k = keys(&[-30.0, 0.0, 30.0]);
        let at = locate(&k, 15.0);
        assert_eq!(at.lower, 1);
        assert!((at.fraction - 0.5).abs() < 1e-6, "{at:?}");
    }

    #[test]
    fn a_value_on_a_key_takes_that_key_outright() {
        let k = keys(&[0.0, 1.0, 1.2]);
        let at = locate(&k, 1.0);
        assert_eq!(at.lower, 1);
        assert_eq!(at.fraction, 0.0);
    }

    #[test]
    fn a_value_past_either_end_clamps_rather_than_extrapolating() {
        let k = keys(&[-30.0, 0.0, 30.0]);
        let low = locate(&k, -999.0);
        assert_eq!((low.lower, low.fraction), (0, 0.0));
        let high = locate(&k, 999.0);
        assert_eq!((high.lower, high.fraction), (1, 1.0));
    }

    #[test]
    fn a_single_key_axis_has_nowhere_to_interpolate_to() {
        let at = locate(&keys(&[5.0]), 99.0);
        assert_eq!((at.lower, at.fraction), (0, 0.0));
    }

    /// The two-axis fixture, posed at exact key values, with the drawable
    /// parented straight to the model root so nothing but the keyform blend
    /// stands between the stored numbers and the result.
    ///
    /// Its axes are a two-key one first and a three-key one second, and its
    /// keyform `k` reaches `k + 1` along each side of the triangle, so the
    /// vertex that comes back names the keyform the blend chose.
    fn keyform_reach(first: f32, second: f32) -> f32 {
        let bytes = crate::moc3::tests::Builder::new().two_axis().drawable_parents(&[u32::MAX]).build();
        let moc = crate::Moc3::parse(&bytes).expect("should parse");
        let points = moc.pose(&[first, second]).drawables.into_iter().next().expect("one drawable");
        points[1].0
    }

    #[test]
    fn the_first_axis_of_a_keyform_grid_is_the_one_that_varies_fastest() {
        // Axis lengths 2 and 3, so index = i0 + i1 * 2 with the first axis
        // fastest, and i0 * 3 + i1 with the last. Reach is the keyform index
        // plus one, so the two readings are distinguishable at every corner
        // where the indices differ.
        assert_eq!(keyform_reach(-30.0, 0.0), 1.0, "keyform 0 is the near corner either way");
        // i0 = 1, i1 = 0: first-fastest picks keyform 1, last-fastest 3.
        assert_eq!(keyform_reach(30.0, 0.0), 2.0);
        // i0 = 0, i1 = 2: first-fastest picks keyform 4, last-fastest 2.
        assert_eq!(keyform_reach(-30.0, 1.2), 5.0);
        // i0 = 1, i1 = 2: the far corner, which both readings agree on.
        assert_eq!(keyform_reach(30.0, 1.2), 6.0);
    }

    #[test]
    fn a_rotation_deformer_turns_by_its_base_angle_as_well_as_its_keyforms() {
        // The fixture's rotation deformer sits at the root with an identity
        // frame, so its base angle is the only rotation in the chain and the
        // quad it carries has to come back turned by exactly that much.
        let turned = |degrees: f32| {
            let bytes = crate::moc3::tests::Builder::new().rotation_base_angle(degrees).build();
            let moc = crate::Moc3::parse(&bytes).expect("should parse");
            moc.pose(&[0.0]).drawables.into_iter().next().expect("one drawable")
        };
        // Without one, the fixture poses as every other test here expects.
        assert_eq!(turned(0.0), up(&[(0.0, 0.0), (10.0, 0.0), (0.0, 20.0)]));
        // A quarter turn in the file's downward-y space sends +x to +y.
        let quarter = turned(90.0);
        assert!((quarter[1].0 - 0.0).abs() < 1e-4, "{quarter:?}");
        assert!((quarter[1].1 + 10.0).abs() < 1e-4, "{quarter:?}");
        assert!((quarter[2].0 + 20.0).abs() < 1e-4, "{quarter:?}");
        assert!((quarter[2].1 - 0.0).abs() < 1e-3, "{quarter:?}");
    }

    #[test]
    fn a_model_that_carries_no_base_angle_section_poses_as_it_always_did() {
        // The section is read optionally, so a layout without it must leave
        // every frame exactly where it was rather than refusing the model.
        let moc = crate::Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        assert!(moc.rotation_deformers.iter().all(|r| r.base_angle == 0.0));
        assert_eq!(moc.pose(&[0.0]).drawables, vec![posed(0.0)]);
    }

    #[test]
    fn a_non_square_grid_reads_its_columns_from_the_second_division() {
        // A regular 10-by-20 lattice with one row division and two column
        // divisions. Its corners only land back on themselves when the second
        // division count is read as the number of columns; read the other way
        // the rows interleave and the right edge collapses onto the middle
        // column, which is the defect this pins down.
        let bytes = crate::moc3::tests::Builder::new().warp_divisions(1, 2).build();
        let moc = crate::Moc3::parse(&bytes).expect("should parse");
        let points = moc.pose(&[0.0]).drawables.into_iter().next().expect("one drawable");
        assert_eq!(points, up(&[(0.0, 0.0), (10.0, 0.0), (0.0, 20.0)]));
    }

    /// Two triangles sharing a seam. Drawable 0 hangs off the model root and
    /// never moves; drawable 1 hangs off a rotation deformer that ParamAngleX
    /// turns by exactly that many degrees (keys -30, 0, 30). So at zero the
    /// two coincide, and anywhere else the second swings away from the first.
    ///
    /// The glue stitches vertex 1 to vertex 1 with weights 0.25 and 0.75, and
    /// vertex 2 to vertex 2 with 0.5 and 0.5, at the given intensity per key.
    fn glued_pair(intensities: &[f32]) -> crate::Moc3 {
        let bytes = crate::moc3::tests::Builder::new()
            .glued(intensities)
            .rotation_angles(&[-30.0, 0.0, 30.0])
            .drawable_parents(&[u32::MAX, 0])
            .build();
        crate::Moc3::parse(&bytes).expect("should parse")
    }

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5
    }

    #[test]
    fn glued_vertices_that_coincide_at_rest_stay_together() {
        let moc = glued_pair(&[1.0; 3]);
        let pose = moc.pose(&[0.0]);
        assert!(close(pose.drawables[0][1], pose.drawables[1][1]), "{:?}", pose.drawables);
        assert!(close(pose.drawables[0][2], pose.drawables[1][2]), "{:?}", pose.drawables);
    }

    #[test]
    fn glue_closes_the_gap_a_turned_deformer_opens() {
        let mut moc = glued_pair(&[1.0; 3]);
        let (c, s) = (30f32.to_radians().cos(), 30f32.to_radians().sin());

        // Without the glue the second triangle has swung off the first: the
        // premise of the test, asserted rather than assumed.
        let glued = moc.glues.clone();
        moc.glues.clear();
        let raw = moc.pose(&[30.0]);
        let gap = |p: &Pose, v: usize| {
            let (a, b) = (p.drawables[0][v], p.drawables[1][v]);
            ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
        };
        assert!(gap(&raw, 1) > 0.1 && gap(&raw, 2) > 0.1, "{:?}", raw.drawables);

        // With it, both ends of each pair land on the weighted point. Pair one
        // has weights 0.25 for A and 0.75 for B, so A' = A + 0.25 (B - A) and
        // B' = B + 0.75 (A - B), which are the same point, 0.75 A + 0.25 B.
        // In the file's space A = (1, 0) and B = (cos 30, sin 30); the pose
        // then flips y.
        moc.glues = glued;
        let pose = moc.pose(&[30.0]);
        let expect1 = (0.75 * 1.0 + 0.25 * c, -(0.25 * s));
        assert!(close(pose.drawables[0][1], expect1), "{:?} vs {expect1:?}", pose.drawables[0][1]);
        assert!(close(pose.drawables[1][1], expect1), "{:?} vs {expect1:?}", pose.drawables[1][1]);
        // Pair two is 0.5 and 0.5: the midpoint of (0, 1) and (-sin 30, cos 30).
        let expect2 = (0.5 * (0.0 - s), -(0.5 * (1.0 + c)));
        assert!(close(pose.drawables[0][2], expect2), "{:?} vs {expect2:?}", pose.drawables[0][2]);
        assert!(close(pose.drawables[1][2], expect2), "{:?} vs {expect2:?}", pose.drawables[1][2]);

        // Vertices no pair names are left alone.
        assert_eq!(pose.drawables[0][0], raw.drawables[0][0]);
        assert_eq!(pose.drawables[1][0], raw.drawables[1][0]);
    }

    #[test]
    fn a_half_intensity_glue_pulls_half_as_far() {
        // The same pose at intensity one and at one half, from the same raw
        // positions: the pull of every glued vertex must halve.
        let full = glued_pair(&[1.0, 1.0, 1.0]).pose(&[30.0]);
        let half_moc = glued_pair(&[1.0, 1.0, 0.5]);
        let half = half_moc.pose(&[30.0]);
        let mut raw_moc = glued_pair(&[1.0; 3]);
        raw_moc.glues.clear();
        let raw = raw_moc.pose(&[30.0]);

        for (mesh, vertex) in [(0, 1), (1, 1), (0, 2), (1, 2)] {
            let pull = |p: &Pose| {
                let (a, b) = (p.drawables[mesh][vertex], raw.drawables[mesh][vertex]);
                (a.0 - b.0, a.1 - b.1)
            };
            let (f, h) = (pull(&full), pull(&half));
            assert!(f.0.abs() + f.1.abs() > 0.01, "the premise is a glue that moves something");
            assert!(close((h.0 * 2.0, h.1 * 2.0), f), "mesh {mesh} vertex {vertex}: {h:?} vs {f:?}");
        }
        // A glue on a binding of its own, here one that stays on the first keyform.
        let mut own = half_moc.clone();
        own.glues[0].keyform_binding = own.keyform_bindings.len() as u32;
        own.keyform_bindings.push(KeyformBinding { axes: Vec::new() });
        assert_eq!(own.pose(&[30.0]).drawables, full.drawables);

        // The two meshes no longer coincide at half intensity.
        assert!(!close(half.drawables[0][1], half.drawables[1][1]));

        // Pair one at intensity one half, worked by hand: A = (1, 0) and
        // B = (cos 30, sin 30) before the flip, so
        // A' = A + 0.25 * 0.5 * (B - A) and B' = B + 0.75 * 0.5 * (A - B).
        let (c, s) = (30f32.to_radians().cos(), 30f32.to_radians().sin());
        let a = (1.0 + 0.125 * (c - 1.0), -(0.125 * s));
        let b = (c + 0.375 * (1.0 - c), -(s + 0.375 * (0.0 - s)));
        assert!(close(half.drawables[0][1], a), "{:?} vs {a:?}", half.drawables[0][1]);
        assert!(close(half.drawables[1][1], b), "{:?} vs {b:?}", half.drawables[1][1]);
    }

    #[test]
    fn intensity_blends_between_keys_like_any_other_keyform() {
        // Keys at 0 and 30 carry intensities 1 and 0, so 15 degrees sits
        // halfway and pulls half as far as the full-intensity pose would.
        let moc = glued_pair(&[1.0, 1.0, 0.0]);
        let mut raw_moc = glued_pair(&[1.0; 3]);
        raw_moc.glues.clear();
        let at_30 = moc.pose(&[30.0]);
        let raw_30 = raw_moc.pose(&[30.0]);
        assert_eq!(at_30.drawables, raw_30.drawables, "intensity zero is no glue at all");
        let mid = moc.pose(&[15.0]);
        let mid_raw = raw_moc.pose(&[15.0]);
        // At 15 the intensity is 0.5 and the pair-one weights apply to it.
        let a = (
            mid_raw.drawables[0][1].0 + (mid_raw.drawables[1][1].0 - mid_raw.drawables[0][1].0) * 0.25 * 0.5,
            mid_raw.drawables[0][1].1 + (mid_raw.drawables[1][1].1 - mid_raw.drawables[0][1].1) * 0.25 * 0.5,
        );
        assert!(close(mid.drawables[0][1], a), "{:?} vs {a:?}", mid.drawables[0][1]);
    }

    /// The glue-cleared pose at 30 degrees, for the tests below.
    fn raw_at_30() -> Pose {
        let mut raw_moc = glued_pair(&[1.0; 3]);
        raw_moc.glues.clear();
        raw_moc.pose(&[30.0])
    }

    #[test]
    fn a_partly_released_pair_closes_only_its_share() {
        // Weights summing below one are real data (the editor lets an artist
        // release glued vertices), so the pair must close by exactly
        // I * (wa + wb) of its gap. Pair one gets 0.3 and 0.2 here.
        let mut moc = glued_pair(&[1.0; 3]);
        moc.glues[0].pairs[0].weight_a = 0.3;
        moc.glues[0].pairs[0].weight_b = 0.2;
        let raw = raw_at_30();
        let pose = moc.pose(&[30.0]);
        // A = (1, 0) and B = (cos 30, sin 30) in the file's space; y flips.
        let (c, s) = (30f32.to_radians().cos(), 30f32.to_radians().sin());
        let (a, b) = ((1.0, 0.0f32), (c, -s));
        let expect_a = (a.0 + 0.3 * (b.0 - a.0), a.1 + 0.3 * (b.1 - a.1));
        let expect_b = (b.0 + 0.2 * (a.0 - b.0), b.1 + 0.2 * (a.1 - b.1));
        assert!(close(pose.drawables[0][1], expect_a), "{:?} vs {expect_a:?}", pose.drawables[0][1]);
        assert!(close(pose.drawables[1][1], expect_b), "{:?} vs {expect_b:?}", pose.drawables[1][1]);
        // The gap left is (1 - 0.5) of the one the pose had without glue.
        let before = dist(raw.drawables[0][1], raw.drawables[1][1]);
        let after = dist(pose.drawables[0][1], pose.drawables[1][1]);
        assert!(before > 0.1, "the premise is a gap");
        assert!((after - 0.5 * before).abs() < 1e-5, "{after} vs half of {before}");
    }

    #[test]
    fn a_fully_released_pair_stays_where_its_chains_put_it() {
        let mut moc = glued_pair(&[1.0; 3]);
        moc.glues[0].pairs[0].weight_a = 0.0;
        moc.glues[0].pairs[0].weight_b = 0.0;
        let raw = raw_at_30();
        let pose = moc.pose(&[30.0]);
        assert_eq!(pose.drawables[0][1], raw.drawables[0][1]);
        assert_eq!(pose.drawables[1][1], raw.drawables[1][1]);
        // The other pair of the same glue still closes.
        assert!(close(pose.drawables[0][2], pose.drawables[1][2]));
    }

    #[test]
    fn one_sided_weights_move_only_one_mesh() {
        let mut moc = glued_pair(&[1.0; 3]);
        moc.glues[0].pairs[0].weight_a = 1.0;
        moc.glues[0].pairs[0].weight_b = 0.0;
        let raw = raw_at_30();
        let pose = moc.pose(&[30.0]);
        // A lands exactly on B's un-glued position and B does not move.
        assert!(close(pose.drawables[0][1], raw.drawables[1][1]), "{:?}", pose.drawables);
        assert_eq!(pose.drawables[1][1], raw.drawables[1][1]);
    }

    #[test]
    fn a_vertex_in_two_glues_sees_the_earlier_glues_result() {
        // UNVERIFIED against Cubism: this pins the order the code chose (file
        // order, each glue reading what the ones before it wrote). One real
        // model names a single vertex twice and no one-pass order closes both
        // of its glues, so the rule is a guess; change this test with it.
        let mut moc = glued_pair(&[1.0; 3]);
        let mut second = moc.glues[0].clone();
        // Mesh 1 vertex 1 is already in the first glue; pull it fully onto
        // mesh 0 vertex 2, which is also already named there.
        second.mesh_a = 1;
        second.mesh_b = 0;
        second.pairs = vec![a2d_core::ir::cubism::GluePair { vertex_a: 1, vertex_b: 2, weight_a: 1.0, weight_b: 0.0 }];
        moc.glues.push(second);
        let raw = raw_at_30();
        let pose = moc.pose(&[30.0]);
        // The first glue puts pair two (0.5, 0.5) on the midpoint of its raw
        // positions and pair one on 0.75 A + 0.25 B.
        let (a1, b1) = (raw.drawables[0][1], raw.drawables[1][1]);
        let (a2, b2) = (raw.drawables[0][2], raw.drawables[1][2]);
        let mid2 = (0.5 * (a2.0 + b2.0), 0.5 * (a2.1 + b2.1));
        let p1 = (0.75 * a1.0 + 0.25 * b1.0, 0.75 * a1.1 + 0.25 * b1.1);
        // The second then moves mesh 1 vertex 1 onto what mesh 0 vertex 2 is
        // by then: the midpoint, not its raw position.
        assert!(close(pose.drawables[0][1], p1), "{:?}", pose.drawables);
        assert!(close(pose.drawables[1][1], mid2), "{:?} vs {mid2:?}", pose.drawables[1][1]);
        assert!(close(pose.drawables[0][2], mid2));
        assert!(close(pose.drawables[1][2], mid2));
    }

    #[test]
    fn a_pair_whose_pull_would_overflow_is_left_where_it_was() {
        let mut moc = glued_pair(&[4.0; 3]);
        let mut raw_moc = glued_pair(&[4.0; 3]);
        raw_moc.glues.clear();
        moc.glues[0].pairs[0].weight_a = f32::MAX;
        let pose = moc.pose(&[30.0]);
        let raw = raw_moc.pose(&[30.0]);
        assert!(pose.drawables.iter().flatten().all(|(x, y)| x.is_finite() && y.is_finite()));
        // The overflowing pair is untouched; the healthy one still applies.
        assert_eq!(pose.drawables[0][1], raw.drawables[0][1]);
        assert_eq!(pose.drawables[1][1], raw.drawables[1][1]);
        assert_ne!(pose.drawables[0][2], raw.drawables[0][2]);
    }

    #[test]
    fn a_glue_joining_a_mesh_to_itself_is_applied() {
        let mut moc = glued_pair(&[1.0; 3]);
        moc.glues[0].mesh_b = 0;
        moc.glues[0].pairs = vec![crate::moc3::GluePair { vertex_a: 1, vertex_b: 2, weight_a: 0.25, weight_b: 0.75 }];
        // Vertices (1, 0) and (0, 1) of mesh 0: both read before either is
        // written, so both land on 0.75 A + 0.25 B = (0.75, 0.25), then y flips.
        let pose = moc.pose(&[0.0]);
        assert!(close(pose.drawables[0][1], (0.75, -0.25)), "{:?}", pose.drawables[0]);
        assert!(close(pose.drawables[0][2], (0.75, -0.25)), "{:?}", pose.drawables[0]);
    }

    #[test]
    fn a_glue_leaves_an_unstable_mesh_alone() {
        let moc = glued_pair(&[1.0; 3]);
        let start = vec![vec![(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)], vec![(5.0, 5.0), (6.0, 5.0), (5.0, 6.0)]];
        let mut stable = start.clone();
        moc.apply_glue(&mut stable, &[], &moc.weights(&[0.0]), &[]);
        assert_ne!(stable, start, "the premise is that this glue moves these");
        let mut skipped = start.clone();
        moc.apply_glue(&mut skipped, &[1], &moc.weights(&[0.0]), &[]);
        assert_eq!(skipped, start);
    }

    #[test]
    fn a_model_with_no_glue_poses_as_it_did() {
        let moc = crate::Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        assert!(moc.glues.is_empty());
        assert_eq!(moc.pose(&[15.0]).drawables, vec![posed(15.0)]);
    }

    #[test]
    fn a_warp_grid_reproduces_its_own_corners() {
        // A 1x1 grid is a quad; looking it up at the corners must return them.
        let grid = vec![(0.0, 0.0), (10.0, 0.0), (0.0, 20.0), (10.0, 20.0)];
        assert_eq!(warp_point(&grid, 1, 1, false, (0.0, 0.0)), (0.0, 0.0));
        assert_eq!(warp_point(&grid, 1, 1, false, (1.0, 0.0)), (10.0, 0.0));
        assert_eq!(warp_point(&grid, 1, 1, false, (0.0, 1.0)), (0.0, 20.0));
        assert_eq!(warp_point(&grid, 1, 1, false, (1.0, 1.0)), (10.0, 20.0));
        // And the middle is the middle.
        assert_eq!(warp_point(&grid, 1, 1, false, (0.5, 0.5)), (5.0, 10.0));
    }

    #[test]
    fn a_split_cell_is_two_flat_triangles() {
        // The trapezoid: 10 wide at the top, 30 at the bottom.
        let grid = [(0.0, 0.0), (10.0, 0.0), (0.0, 10.0), (30.0, 10.0)];
        let both = |u, v| (warp_point(&grid, 1, 1, true, (u, v)), warp_point(&grid, 1, 1, false, (u, v)));
        // Above the diagonal, below it and on it.
        assert_eq!(both(0.25, 0.25), ((2.5, 2.5), (3.75, 2.5)));
        assert_eq!(both(0.75, 0.75), ((17.5, 7.5), (18.75, 7.5)));
        assert_eq!(both(0.75, 0.25), ((7.5, 2.5), (11.25, 2.5)));
        assert_eq!(both(0.5, 0.5), ((5.0, 5.0), (10.0, 5.0)));
        // The corners are the same under both.
        assert_eq!(both(1.0, 1.0), ((30.0, 10.0), (30.0, 10.0)));
    }

    #[test]
    fn each_warp_is_posed_by_its_own_rule() {
        // Two root warps over the same trapezoid, one of each kind.
        let grid = vec![(0.0, 0.0), (10.0, 0.0), (0.0, 10.0), (30.0, 10.0)];
        let nodes = [
            Node::SplitWarp { parent: None, divisions: (1, 1), grid: grid.clone() },
            Node::Warp { parent: None, divisions: (1, 1), grid },
        ];
        // Posed positions run y up.
        for (deformer, expected) in [(0, (2.5, -2.5)), (1, (3.75, -2.5))] {
            let pose = hand_model(&nodes, Some(deformer), &[(0.25, 0.25)]).pose(&[]);
            assert_eq!(pose.drawables[0], [expected], "under deformer {deformer}");
        }
    }

    #[test]
    fn around_a_warp_a_ring_of_triangles_leads_to_the_frame_of_its_corners() {
        // A trapezoid, 10 wide at the top and 30 at the bottom. The frame of its
        // corners is (20u + 10v - 5, 10v).
        let grid = [(0.0, 0.0), (10.0, 0.0), (0.0, 10.0), (30.0, 10.0)];
        let at = |u, v| warp_point(&grid, 1, 1, false, (u, v));
        // Two widths out and beyond, the frame alone.
        assert_eq!(at(-3.0, 0.5), (-60.0, 5.0));
        assert_eq!(at(-2.0, 0.5), (-40.0, 5.0));
        assert_eq!(at(0.5, 4.0), (45.0, 40.0));
        // Half way through the ring, on the diagonal of its cells: between
        // the grid's top left (0, 0) and the frame at (-2, 1), then between the
        // frame at (0, -2) and at (-2, 0).
        assert_eq!(at(-1.0, 0.5), (-17.5, 5.0));
        assert_eq!(at(-1.0, -1.0), (-35.0, -10.0));
        // On either side of that diagonal, a flat triangle each.
        assert_eq!(at(-1.5, 0.25), (-31.25, 2.5));
        assert_eq!(at(-0.5, 0.75), (-8.75, 7.5));
        // Nothing jumps where the ring begins.
        let (inside, outside) = (at(1.0, 0.5), at(1.0 + 1e-5, 0.5));
        assert!((inside.0 - outside.0).abs() < 1e-3 && (inside.1 - outside.1).abs() < 1e-3, "{inside:?} {outside:?}");
    }

    #[test]
    fn an_even_grid_goes_on_evenly_outside_the_square() {
        let grid: Vec<(f32, f32)> = (0..12).map(|i| ((i % 4) as f32 * 10.0, (i / 4) as f32 * 20.0)).collect();
        for (u, v) in [(-0.5, 0.25), (1.75, 0.6), (0.5, -1.5), (0.1, 1.2), (-1.0, 1.5), (5.0, -4.0)] {
            let (x, y) = warp_point(&grid, 3, 2, false, (u, v));
            assert!((x - u * 30.0).abs() < 1e-3 && (y - v * 40.0).abs() < 1e-3, "({u}, {v}) went to ({x}, {y})");
        }
    }

    #[test]
    fn a_rotation_frame_places_turns_and_scales() {
        let out = rotate_point((100.0, 50.0), 90.0f32.to_radians().sin_cos(), 2.0, (1.0, 0.0));
        // Two units along x, turned a quarter turn, from the origin.
        assert!((out.0 - 100.0).abs() < 1e-4, "{out:?}");
        assert!((out.1 - 52.0).abs() < 1e-4, "{out:?}");
    }

    #[test]
    fn an_identity_frame_leaves_a_point_where_it_was() {
        let out = rotate_point((0.0, 0.0), 0.0f32.sin_cos(), 1.0, (3.0, -4.0));
        assert!((out.0 - 3.0).abs() < 1e-6 && (out.1 + 4.0).abs() < 1e-6, "{out:?}");
    }

    // ---- Hand-built deformer trees -------------------------------------------

    enum Node {
        Warp {
            parent: Option<u32>,
            divisions: (u32, u32),
            grid: Vec<(f32, f32)>,
        },
        /// A warp whose cells are split into triangles.
        SplitWarp {
            parent: Option<u32>,
            divisions: (u32, u32),
            grid: Vec<(f32, f32)>,
        },
        Rotation {
            parent: Option<u32>,
            origin: (f32, f32),
            angle: f32,
            scale: f32,
        },
    }

    /// A model with the given deformer nodes (indexed in order) and one drawable
    /// carrying `points` under `drawable_parent`. No parameters, so every
    /// element has exactly its one keyform.
    fn hand_model(nodes: &[Node], drawable_parent: Option<u32>, points: &[(f32, f32)]) -> CubismIr {
        use crate::moc3::{Drawable, RotationDeformer};
        let mut moc = CubismIr::default();
        let mut floats: Vec<f32> = Vec::new();
        let store = |floats: &mut Vec<f32>, data: &[(f32, f32)]| -> u32 {
            let offset = floats.len() as u32;
            for (x, y) in data {
                floats.push(*x);
                floats.push(*y);
            }
            offset
        };
        for node in nodes {
            let id = format!("d{}", moc.deformers.len());
            match node {
                Node::Warp { parent, divisions, grid } | Node::SplitWarp { parent, divisions, grid } => {
                    let index = moc.warp_deformers.len() as u32;
                    moc.warp_deformers.push(WarpDeformer {
                        id: format!("warp{index}"),
                        divisions: *divisions,
                        split_cells: matches!(node, Node::SplitWarp { .. }),
                        point_count: grid.len() as u32,
                        keyform_begin: moc.keyforms.warp_offsets.len() as u32,
                        keyform_count: 1,
                        keyform_binding: 0,
                    });
                    moc.keyforms.warp_offsets.push(store(&mut floats, grid));
                    moc.deformers.push(Deformer { id, parent: *parent, kind: DeformerKind::Warp(index) });
                }
                Node::Rotation { parent, origin, angle, scale } => {
                    let index = moc.rotation_deformers.len() as u32;
                    moc.rotation_deformers.push(RotationDeformer {
                        id: format!("rot{index}"),
                        keyform_binding: 0,
                        keyform_begin: moc.rotation_keyforms.len() as u32,
                        keyform_count: 1,
                        base_angle: 0.0,
                    });
                    moc.rotation_keyforms.push(RotationKeyform {
                        origin: *origin,
                        angle: *angle,
                        scale: *scale,
                        opacity: 1.0,
                    });
                    moc.deformers.push(Deformer { id, parent: *parent, kind: DeformerKind::Rotation(index) });
                }
            }
        }
        moc.keyforms.drawable_offsets.push(store(&mut floats, points));
        moc.keyforms.positions = floats;
        moc.drawables.push(Drawable {
            id: "mesh".into(),
            parent_deformer: drawable_parent,
            uvs: vec![(0.0, 0.0); points.len()],
            indices: vec![],
            keyform_begin: 0,
            keyform_count: 1,
            keyform_binding: 0,
            masks: vec![],
            flags: 0,
            part: None,
            texture: 0,
        });
        moc
    }

    fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
        ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
    }

    /// A one-cell warp, a rotation at the cell's centre under it, and a
    /// right-angled corner with 40-unit edges under that.
    fn rotation_under_warp(grid: [(f32, f32); 4], scale: f32) -> Pose {
        let nodes = [
            Node::Warp { parent: None, divisions: (1, 1), grid: grid.to_vec() },
            Node::Rotation { parent: Some(0), origin: (0.5, 0.5), angle: 0.0, scale },
        ];
        hand_model(&nodes, Some(1), &[(0.0, 0.0), (40.0, 0.0), (0.0, -40.0)]).pose(&[])
    }

    #[test]
    fn a_rotation_under_a_warp_moves_and_turns_but_does_not_stretch() {
        let grid = [(0.0, 0.0), (200.0, 0.0), (0.0, 100.0), (260.0, 140.0)];
        let pose = rotation_under_warp(grid, 1.0);
        assert!(pose.is_stable());

        // Pose flips y; work in the file's space.
        let p: Vec<(f32, f32)> = pose.drawables[0].iter().map(|(x, y)| (*x, -*y)).collect();
        // The warp maps its centre to the mean of its corners.
        assert!(close(p[0], (115.0, 60.0)), "{:?}", p[0]);
        // Edges stay exactly 40 and stay perpendicular.
        assert!((dist(p[1], p[0]) - 40.0).abs() < 1e-3, "{}", dist(p[1], p[0]));
        assert!((dist(p[2], p[0]) - 40.0).abs() < 1e-3, "{}", dist(p[2], p[0]));
        let (e1, e2) = ((p[1].0 - p[0].0, p[1].1 - p[0].1), (p[2].0 - p[0].0, p[2].1 - p[0].1));
        assert!((e1.0 * e2.0 + e1.1 * e2.1).abs() < 1e-2, "{e1:?} {e2:?}");

        // The turn is the warp's local up axis against an unbent one. By hand
        // the probe from (0.5, 0.4) lands on (112, 48), so it points along
        // (-3, -12) from the origin.
        let turn = (-12.0f32).atan2(-3.0).to_degrees() + 90.0;
        let (s, c) = turn.to_radians().sin_cos();
        assert!((e1.0 - 40.0 * c).abs() < 1e-2 && (e1.1 - 40.0 * s).abs() < 1e-2, "{e1:?} vs turn {turn}");
    }

    #[test]
    fn a_warp_lends_a_rotation_no_scale() {
        // A 100 by 300 rectangle turned a quarter so its u axis runs down y.
        // Under the old rule the 40 by 40 square came out 9:1 (180 by 20).
        let grid = [(0.0, 0.0), (0.0, 300.0), (100.0, 0.0), (100.0, 300.0)];
        let pose = rotation_under_warp(grid, 1.5);
        let p = &pose.drawables[0];
        assert!((dist(p[1], p[0]) - 60.0).abs() < 1e-3, "{}", dist(p[1], p[0]));
        assert!((dist(p[2], p[0]) - 60.0).abs() < 1e-3, "{}", dist(p[2], p[0]));
        assert!(close(p[0], (50.0, -150.0)), "{:?}", p[0]);
    }

    #[test]
    fn rotation_scales_multiply_down_a_chain_through_warps() {
        // The warp is a rectangle three times taller than wide, turned a
        // quarter so its u axis runs down y. An axis-aligned one would let the
        // old per-axis unit cancel against the bilinear lookup and hide the
        // difference; a turned one leaves it 9:1.
        for size in [10.0f32, 1000.0] {
            let nodes = [
                Node::Rotation { parent: None, origin: (0.0, 0.0), angle: 0.0, scale: 0.5 },
                Node::Warp {
                    parent: Some(0),
                    divisions: (1, 1),
                    grid: vec![(0.0, 0.0), (0.0, 3.0 * size), (size, 0.0), (size, 3.0 * size)],
                },
                Node::Rotation { parent: Some(1), origin: (0.5, 0.5), angle: 0.0, scale: 2.0 },
            ];
            let pose = hand_model(&nodes, Some(2), &[(0.0, 0.0), (40.0, 0.0), (0.0, -40.0)]).pose(&[]);
            let p = &pose.drawables[0];
            assert!((dist(p[1], p[0]) - 40.0).abs() < 1e-2, "grid {size}: {}", dist(p[1], p[0]));
            assert!((dist(p[2], p[0]) - 40.0).abs() < 1e-2, "grid {size}: {}", dist(p[2], p[0]));
        }
    }

    #[test]
    fn a_rotation_under_a_rotation_composes_as_before() {
        let nodes = [
            Node::Rotation { parent: None, origin: (100.0, 50.0), angle: 90.0, scale: 2.0 },
            Node::Rotation { parent: Some(0), origin: (10.0, 0.0), angle: 30.0, scale: 3.0 },
        ];
        let pose = hand_model(&nodes, Some(1), &[(1.0, 0.0)]).pose(&[]);
        // Origin: the parent's frame sends (10, 0) to (100, 50) + 2 * (0, 10).
        // Angles add to 120 degrees and scales multiply to 6.
        let (s, c) = 120f32.to_radians().sin_cos();
        let expect = (100.0 + 6.0 * c, -(70.0 + 6.0 * s));
        assert!(close(pose.drawables[0][0], expect), "{:?} vs {expect:?}", pose.drawables[0][0]);
    }

    #[test]
    fn a_warp_squashed_flat_leaves_its_rotation_children_posed_at_its_origin() {
        // Every control point equal: no probe has a direction. The rotation
        // keeps its origin and its own angle, and the model stays stable.
        let nodes = [
            Node::Warp { parent: None, divisions: (1, 1), grid: vec![(5.0, 5.0); 4] },
            Node::Rotation { parent: Some(0), origin: (0.5, 0.5), angle: 0.0, scale: 1.0 },
        ];
        let pose = hand_model(&nodes, Some(1), &[(0.0, 0.0), (40.0, 0.0), (0.0, -40.0)]).pose(&[]);
        assert!(pose.is_stable(), "{:?}", pose.unstable);
        let expect = [(5.0, -5.0), (45.0, -5.0), (5.0, 35.0)];
        for (got, want) in pose.drawables[0].iter().zip(expect) {
            assert!(close(*got, want), "{:?}", pose.drawables[0]);
        }
    }

    #[test]
    fn a_warp_that_goes_non_finite_reports_what_hangs_below_it_unstable() {
        let nodes = [
            Node::Warp { parent: None, divisions: (1, 1), grid: vec![(f32::NAN, 0.0); 4] },
            Node::Rotation { parent: Some(0), origin: (0.5, 0.5), angle: 0.0, scale: 1.0 },
        ];
        let pose = hand_model(&nodes, Some(1), &[(0.0, 0.0), (40.0, 0.0), (0.0, -40.0)]).pose(&[]);
        assert_eq!(pose.unstable, vec![0]);
        assert!(pose.drawables.iter().flatten().all(|(x, y)| x.is_finite() && y.is_finite()), "{:?}", pose.drawables);
    }

    #[test]
    fn a_collapsed_forward_probe_is_read_from_the_other_side() {
        // Two cells stacked in v (two row divisions, one column). The lower
        // cell is squashed flat, the upper one is skewed to the right. The
        // rotation sits on the seam at (0.5, 0.5), so the forward probe, at
        // v = 0.4, lands in the flat cell and returns the origin itself.
        let grid = vec![(0.0, 100.0), (100.0, 100.0), (0.0, 100.0), (100.0, 100.0), (30.0, 200.0), (130.0, 200.0)];
        let nodes = [
            Node::Warp { parent: None, divisions: (2, 1), grid },
            Node::Rotation { parent: Some(0), origin: (0.5, 0.5), angle: 0.0, scale: 1.0 },
        ];
        let pose = hand_model(&nodes, Some(1), &[(0.0, 0.0), (40.0, 0.0), (0.0, -40.0)]).pose(&[]);
        let p: Vec<(f32, f32)> = pose.drawables[0].iter().map(|(x, y)| (*x, -*y)).collect();
        assert!(close(p[0], (50.0, 100.0)), "{:?}", p[0]);
        // The back probe at v = 0.6 is 20% up the skewed cell: (56, 120). The
        // direction is origin - back = (-6, -20), not its negation, so the turn
        // is atan2(-20, -6) + 90 = -16.7 degrees. A sign slip would give 163.3.
        let turn = (-20.0f32).atan2(-6.0).to_degrees() + 90.0;
        assert!((turn + 16.699).abs() < 1e-2, "the expectation itself: {turn}");
        let (s, c) = turn.to_radians().sin_cos();
        let e1 = (p[1].0 - p[0].0, p[1].1 - p[0].1);
        assert!((e1.0 - 40.0 * c).abs() < 1e-2 && (e1.1 - 40.0 * s).abs() < 1e-2, "{e1:?}");
    }

    #[test]
    fn a_warp_inside_a_warp_carries_its_grid_through_the_parent() {
        // The parent is not affine (its far corner is pushed out), and the
        // child is a distorted patch of its unit square. Carrying the child's
        // corners through the parent -- (0,0), (50,0), (0,50) and (131.25,
        // 131.25) -- and interpolating gives (45.3125, 45.3125) for the
        // child's centre; walking the point through both warps in turn gives
        // (41.015625, 41.015625). The documented rule is the first.
        let parent = vec![(0.0, 0.0), (100.0, 0.0), (0.0, 100.0), (200.0, 200.0)];
        let child = vec![(0.0, 0.0), (0.5, 0.0), (0.0, 0.5), (0.75, 0.75)];
        let nodes = [
            Node::Warp { parent: None, divisions: (1, 1), grid: parent },
            Node::Warp { parent: Some(0), divisions: (1, 1), grid: child },
        ];
        let pose = hand_model(&nodes, Some(1), &[(0.5, 0.5)]).pose(&[]);
        assert!(close(pose.drawables[0][0], (45.3125, -45.3125)), "{:?}", pose.drawables[0]);
    }

    #[test]
    fn a_warp_under_a_rotation_lives_in_the_rotations_turned_and_scaled_space() {
        let nodes = [
            Node::Rotation { parent: None, origin: (10.0, 20.0), angle: 90.0, scale: 2.0 },
            Node::Warp {
                parent: Some(0),
                divisions: (1, 1),
                grid: vec![(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)],
            },
        ];
        let pose = hand_model(&nodes, Some(1), &[(0.5, 0.5), (1.0, 0.0)]).pose(&[]);
        // (0.5, 0.5) doubles to (1, 1), a quarter turn makes it (-1, 1).
        assert!(close(pose.drawables[0][0], (9.0, -21.0)), "{:?}", pose.drawables[0]);
        // (1, 0) doubles to (2, 0), a quarter turn makes it (0, 2).
        assert!(close(pose.drawables[0][1], (10.0, -22.0)), "{:?}", pose.drawables[0]);
    }

    fn warp_node(parent: Option<u32>) -> Node {
        Node::Warp { parent, divisions: (1, 1), grid: vec![(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] }
    }

    fn rotation_node(parent: Option<u32>) -> Node {
        Node::Rotation { parent, origin: (0.0, 0.0), angle: 0.0, scale: 1.0 }
    }

    #[test]
    fn a_rotation_deformers_opacity_reaches_the_drawables_below_it() {
        let nodes = [rotation_node(None)];
        let opaque = hand_model(&nodes, Some(0), &[(1.0, 2.0), (3.0, 4.0)]);
        let mut faded = opaque.clone();
        faded.rotation_keyforms[0].opacity = 0.5;
        let (before, after) = (opaque.pose(&[]), faded.pose(&[]));
        assert_eq!(before.opacities, [1.0]);
        assert!((after.opacities[0] - 0.5).abs() < 1e-6, "{:?}", after.opacities);
        // Opacity is not geometry: nothing moves.
        assert_eq!(before.drawables, after.drawables);
    }

    #[test]
    fn opacity_multiplies_down_the_whole_chain() {
        // rotation 0.5, then a warp 0.4 under it, then the drawable's own 0.5.
        let nodes = [rotation_node(None), warp_node(Some(0))];
        let mut moc = hand_model(&nodes, Some(1), &[(0.5, 0.5)]);
        moc.rotation_keyforms[0].opacity = 0.5;
        moc.warp_keyform_opacities = vec![0.4];
        moc.drawable_keyform_opacities = vec![0.5];
        let pose = moc.pose(&[]);
        assert!((pose.opacities[0] - 0.1).abs() < 1e-6, "0.5 * 0.4 * 0.5 is 0.1, got {:?}", pose.opacities);
    }

    #[test]
    fn a_deformer_opacity_outside_zero_to_one_counts_as_the_nearer_end() {
        // rotation -> warp -> drawable at 0.5
        let shown = |rotation: f32, warp: f32| {
            let mut moc = hand_model(&[rotation_node(None), warp_node(Some(0))], Some(1), &[(0.5, 0.5)]);
            moc.rotation_keyforms[0].opacity = rotation;
            moc.warp_keyform_opacities = vec![warp];
            moc.drawable_keyform_opacities = vec![0.5];
            moc.pose(&[]).opacities[0]
        };
        assert_eq!(shown(1.5, 1.0), 0.5);
        assert_eq!(shown(1.0, 1.5), 0.5);
        // Unclamped, two negatives would show what both deformers hide.
        assert_eq!(shown(-0.5, -0.5), 0.0);
    }

    #[test]
    fn a_drawable_with_no_parent_deformer_keeps_its_own_opacity() {
        let mut moc = hand_model(&[], None, &[(0.5, 0.5)]);
        moc.drawable_keyform_opacities = vec![0.25];
        assert!((moc.pose(&[]).opacities[0] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn a_fully_transparent_ancestor_hides_a_deformer_chain_whatever_is_below() {
        let nodes = [warp_node(None), rotation_node(Some(0)), warp_node(Some(1))];
        let mut moc = hand_model(&nodes, Some(2), &[(0.5, 0.5)]);
        moc.warp_keyform_opacities = vec![0.0, 1.0];
        assert_eq!(moc.pose(&[]).opacities, [0.0]);
    }

    #[test]
    fn a_warp_keyform_opacity_blends_like_its_grid() {
        // Keys at -30, 0 and 30: the warp is opaque at the first two and
        // transparent at the third, so 15 is halfway between 1 and 0.
        let bytes = crate::moc3::tests::Builder::new().warp_opacities(&[1.0, 1.0, 0.0]).build();
        let moc = crate::Moc3::parse(&bytes).expect("should parse");
        let at = |value: f32| {
            let mut values: Vec<f32> = moc.parameters.iter().map(|p| p.default).collect();
            values[0] = value;
            moc.pose(&values).opacities[0]
        };
        assert!((at(0.0) - 1.0).abs() < 1e-5, "{}", at(0.0));
        assert!((at(15.0) - 0.5).abs() < 1e-5, "{}", at(15.0));
        assert!(at(30.0).abs() < 1e-5, "{}", at(30.0));
    }

    #[test]
    fn a_rotation_keyform_opacity_blends_like_its_angle() {
        let bytes = crate::moc3::tests::Builder::new().rotation_opacities(&[1.0, 1.0, 0.0]).build();
        let moc = crate::Moc3::parse(&bytes).expect("should parse");
        let mut values: Vec<f32> = moc.parameters.iter().map(|p| p.default).collect();
        values[0] = 15.0;
        // The drawable hangs off the warp, which hangs off the rotation.
        assert!((moc.pose(&values).opacities[0] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn a_model_without_a_warp_opacity_track_draws_as_before() {
        let bytes = crate::moc3::tests::Builder::new().without_warp_opacity().build();
        let moc = crate::Moc3::parse(&bytes).expect("should parse");
        assert!(moc.warp_keyform_opacities.is_empty());
        assert_eq!(moc.pose(&[]).opacities, [1.0]);
    }

    #[test]
    fn a_non_finite_deformer_opacity_never_reaches_a_renderer_as_nan() {
        use crate::CubismEmit;
        for bad in [f32::NAN, f32::INFINITY] {
            let mut moc = crate::Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
            moc.rotation_keyforms[0].opacity = bad;
            moc.warp_keyform_opacities = vec![bad; moc.keyforms.warp_offsets.len()];
            let pose = moc.pose(&[]);
            assert!(pose.opacities.iter().all(|o| o.is_finite() && (0.0..=1.0).contains(o)), "{:?}", pose.opacities);
            let mut list = a2d_core::RenderList::new();
            moc.emit(&pose, &mut list);
            assert!(list.meshes().iter().all(|m| !m.color.a.is_nan()));
        }
    }

    // ---- part opacity ----

    /// Two drawables: the first in part 0, the second in part 1, which sits in
    /// part 0. Values are the two parameters, then the two parts.
    fn nested_parts() -> crate::moc3::Moc3 {
        let bytes =
            crate::moc3::testing::Builder::new().drawables(2).part_parents(&[u32::MAX, 0]).drawable_parts(&[0, 1]);
        crate::moc3::Moc3::parse(&bytes.build()).expect("fixture")
    }

    fn opacities(ir: &CubismIr, part0: f32, part1: f32) -> Vec<f32> {
        ir.pose(&[0.0, 1.0, part0, part1]).opacities
    }

    #[test]
    fn part_opacity_is_the_product_up_the_part_chain() {
        let moc = nested_parts();
        assert_eq!(opacities(&moc, 1.0, 1.0), [1.0, 1.0]);
        assert_eq!(opacities(&moc, 0.5, 0.5), [0.5, 0.25]);
        assert_eq!(opacities(&moc, 1.0, 0.0), [1.0, 0.0]);
        // Values that name no parts leave every part at 1.
        assert_eq!(moc.pose(&[0.0, 1.0]).opacities, [1.0, 1.0]);
    }

    #[test]
    fn a_parent_without_meshes_hides_its_childs_meshes() {
        let mut moc = nested_parts();
        moc.drawables[0].part = Some(1);
        assert_eq!(opacities(&moc, 0.0, 1.0), [0.0, 0.0]);
    }

    #[test]
    fn a_parent_listed_after_its_child_still_applies() {
        let mut moc = nested_parts();
        moc.part_parents = vec![Some(1), None];
        assert_eq!(opacities(&moc, 0.5, 0.25), [0.125, 0.25]);
    }

    #[test]
    fn part_values_outside_the_unit_range_are_clamped() {
        let moc = nested_parts();
        assert_eq!(opacities(&moc, 3.0, 0.5), [1.0, 0.5]);
        assert_eq!(opacities(&moc, 0.5, -2.0), [0.5, 0.0]);
        assert_eq!(opacities(&moc, f32::NAN, 0.5), [1.0, 0.5]);
    }

    #[test]
    fn part_opacity_multiplies_the_drawables_own_and_its_deformers() {
        let mut moc = nested_parts();
        moc.drawable_keyform_opacities = vec![0.5; 6];
        moc.warp_keyform_opacities = vec![0.5; 3];
        assert_eq!(opacities(&moc, 0.5, 1.0), [0.125, 0.125]);
    }

    #[test]
    fn a_cycle_of_parts_in_a_hand_built_model_still_poses() {
        let mut moc = nested_parts();
        moc.part_parents = vec![Some(1), Some(0)];
        assert!(moc.part_parent_problem().is_some());
        assert_eq!(opacities(&moc, 0.5, 0.5).len(), 2);
    }

    // ---- Blend shapes ----

    fn shape(target: BlendTarget, parameter: u32, keys: &[f32], deltas: &[Delta]) -> Shape {
        Shape { target, parameter, keys: keys.to_vec(), deltas: deltas.to_vec(), limits: Vec::new() }
    }

    fn shift(x: f32, y: f32) -> Delta {
        Delta { shift: (x, y), ..Delta::default() }
    }

    /// The fixture with a blend-shape parameter (index 2) running -1 to 2. Its
    /// drawables hang off a warp whose resting grid is (0,0) (10,0) (0,20)
    /// (10,20), so the unit triangle poses to (0,0) (10,0) (0,-20).
    fn fixture() -> Builder {
        Builder::new().version(5).parameter("ParamBlend", -1.0, 2.0, 0.0)
    }

    /// Drawables at the model root keep their own unit triangle.
    fn rooted() -> Builder {
        fixture().drawable_parents(&[u32::MAX])
    }

    fn posed_with(builder: Builder, values: &[f32]) -> Pose {
        Moc3::parse(&builder.build()).expect("fixture").pose(values)
    }

    fn near(a: (f32, f32), b: (f32, f32)) {
        assert!((a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3, "{a:?} != {b:?}");
    }

    #[test]
    fn a_blend_shape_grows_from_the_base_key_to_the_last_and_stays_there() {
        let full = Delta { shift: (4.0, 0.0), opacity: -0.5, draw_order: 100.0, ..Delta::default() };
        let model = || rooted().blend(shape(BlendTarget::Drawable(0), 2, &[0.0, 1.0], &[Delta::default(), full]));
        // (value, x of the first vertex, opacity, draw order), from 1 and 510.
        for (value, x, opacity, order) in
            [(0.0, 0.0, 1.0, 510.0), (0.5, 2.0, 0.75, 560.0), (1.0, 4.0, 0.5, 610.0), (2.0, 4.0, 0.5, 610.0)]
        {
            let pose = posed_with(model(), &[0.0, 1.0, value]);
            near(pose.drawables[0][0], (x, 0.0));
            assert_eq!((pose.opacities[0], pose.draw_orders[0]), (opacity, order), "at {value}");
        }
    }

    #[test]
    fn the_negative_side_of_a_blend_shape_has_its_own_keyform() {
        let model = rooted().blend(shape(
            BlendTarget::Drawable(0),
            2,
            &[-1.0, 0.0, 1.0],
            &[shift(-6.0, 0.0), Delta::default(), shift(4.0, 0.0)],
        ));
        // Half way from the base to -6.
        near(posed_with(model, &[0.0, 1.0, -0.5]).drawables[0][0], (-3.0, 0.0));
    }

    #[test]
    fn blend_shapes_add_up_and_the_smallest_limit_scales_each() {
        let on = |x: f32, limits: Vec<u32>| Shape {
            limits,
            ..shape(BlendTarget::Drawable(0), 2, &[0.0, 1.0], &[Delta::default(), shift(x, 0.0)])
        };
        let model = || {
            rooted()
                .limit(0, &[(-30.0, 0.2), (30.0, 1.0)])
                .limit(0, &[(0.0, 0.25), (10.0, 0.75)])
                .blend(on(4.0, vec![0, 1]))
                .blend(on(1.0, Vec::new()))
        };
        // At 0 the limits give 0.6 and 0.25 (held): 4 * 0.25 + 1.
        near(posed_with(model(), &[0.0, 1.0, 1.0]).drawables[0][0], (2.0, 0.0));
        // At 5 they give 0.6667 and 0.5 (between its points): 4 * 0.5 + 1.
        near(posed_with(model(), &[5.0, 1.0, 1.0]).drawables[0][0], (3.0, 0.0));
        // Below its first point the second holds 0.25, above the first's 0.2.
        near(posed_with(model(), &[-30.0, 1.0, 1.0]).drawables[0][0], (1.8, 0.0));
    }

    #[test]
    fn a_blended_draw_order_and_opacity_are_held_to_their_ranges() {
        let delta = |draw_order: f32| Delta { draw_order, opacity: 1.0, ..Delta::default() };
        let model = |order: f32| {
            rooted().blend(shape(BlendTarget::Drawable(0), 2, &[0.0, 1.0], &[Delta::default(), delta(order)]))
        };
        let pose = posed_with(model(1000.0), &[0.0, 1.0, 1.0]);
        assert_eq!((pose.draw_orders[0], pose.opacities[0]), (1000.0, 1.0));
        assert_eq!(posed_with(model(-900.0), &[0.0, 1.0, 1.0]).draw_orders[0], 0.0);
    }

    #[test]
    fn a_warp_blend_shape_moves_and_fades_the_drawable_under_it() {
        let delta = Delta { opacity: -0.25, ..shift(3.0, 2.0) };
        let model = fixture().blend(shape(BlendTarget::Warp(0), 2, &[0.0, 1.0], &[Delta::default(), delta]));
        let pose = posed_with(model, &[0.0, 1.0, 1.0]);
        near(pose.drawables[0][0], (3.0, -2.0));
        near(pose.drawables[0][1], (13.0, -2.0));
        assert_eq!(pose.opacities[0], 0.75);
    }

    #[test]
    fn a_rotation_blend_shape_turns_scales_and_moves_what_hangs_off_it() {
        let model = |delta: Delta| {
            fixture().rotation_base_angle(30.0).blend(shape(
                BlendTarget::Rotation(0),
                2,
                &[0.0, 1.0],
                &[Delta::default(), delta],
            ))
        };
        // One canvas unit a pixel, so the fixture's root scale of 1 is in range.
        let posed = |delta: Delta| {
            let mut moc = Moc3::parse(&model(delta).build()).expect("fixture");
            moc.model.canvas.pixels_per_unit = 1.0;
            moc.pose(&[0.0, 1.0, 1.0])
        };
        // A quarter turn in all (30 + 60), twice the size, 5 to the right: the
        // grid's (10, 0) becomes (20, 0), turned to (0, 20), moved to (5, 20).
        let delta = Delta { angle: 60.0, scale: 1.0, origin: (5.0, 0.0), ..Delta::default() };
        near(posed(delta).drawables[0][1], (5.0, -20.0));
        // 4000 is held to 3600, ten whole turns, before the base angle of 30.
        let delta = Delta { angle: 4000.0, ..Delta::default() };
        near(posed(delta).drawables[0][1], (8.6603, -5.0));
        // A scale of -1 is held to 0.0001.
        let delta = Delta { scale: -2.0, ..Delta::default() };
        near(posed(delta).drawables[0][1], (0.000_866, -0.0005));
    }

    #[test]
    fn a_glue_blend_shape_changes_how_far_the_seam_closes() {
        let intensity = |intensity: f32| Delta { intensity, ..Delta::default() };
        // The second mesh is pushed 8 to the right, so vertex 1 of the two sits
        // at x = 1 and x = 9, and the first moves 0.25 * I of the way.
        let model = |delta: f32| {
            Builder::new()
                .version(5)
                .glued(&[1.0; 3])
                .drawable_parents(&[u32::MAX, u32::MAX])
                .parameter("ParamMove", 0.0, 1.0, 0.0)
                .parameter("ParamGlue", 0.0, 1.0, 0.0)
                .blend(shape(BlendTarget::Drawable(1), 2, &[0.0, 1.0], &[Delta::default(), shift(8.0, 0.0)]))
                .blend(shape(BlendTarget::Glue(0), 3, &[0.0, 1.0], &[Delta::default(), intensity(delta)]))
        };
        let x = |delta: f32, value: f32| posed_with(model(delta), &[0.0, 1.0, 1.0, value]).drawables[0][1].0;
        assert_eq!(x(-1.0, 0.0), 3.0);
        assert_eq!(x(-1.0, 0.5), 2.0);
        assert_eq!(x(-1.0, 1.0), 1.0);
        assert_eq!(x(1.0, 1.0), 3.0, "an intensity of 2 is held to 1");
    }

    #[test]
    fn a_part_blend_shape_moves_the_draw_order_of_its_group() {
        const NONE: u32 = u32::MAX;
        let part = BlendTarget::Group { group: 0, draw_orders: Vec::new() };
        let order = Delta { draw_order: 50.0, ..Delta::default() };
        let model = Builder::new()
            .version(5)
            .drawables(2)
            .parameter("ParamBlend", 0.0, 1.0, 0.0)
            .group_shape(&[(0, 1, NONE), (1, 0, 1), (0, 0, NONE)], &[(0, 2), (2, 1)])
            .blend(shape(part, 2, &[0.0, 1.0], &[Delta::default(), order]));
        assert_eq!(posed_with(model, &[0.0, 1.0, 1.0]).group_draw_orders[1], 550.0);
    }

    /// A rotation under a warp and one nested in it, on a canvas of 100 pixels
    /// per unit, both at the scale a real file gives them, with `delta` blended
    /// onto rotation `target`. With another warp `between` them, the nested one
    /// is listed first, before what is above it.
    fn scaled(between: bool, target: u32, delta: f32) -> Pose {
        let rotation = |parent, scale| Node::Rotation { parent: Some(parent), origin: (0.0, 0.0), angle: 0.0, scale };
        let warp = |parent| Node::Warp {
            parent,
            divisions: (1, 1),
            grid: vec![(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)],
        };
        let (nodes, parent) = if between {
            (vec![warp(None), rotation(3, 1.0), rotation(0, 0.01), warp(Some(2))], 1)
        } else {
            (vec![warp(None), rotation(0, 0.01), rotation(1, 1.0)], 2)
        };
        let mut moc = hand_model(&nodes, Some(parent), &[(10.0, 0.0)]);
        moc.canvas.pixels_per_unit = 100.0;
        moc.parameters.push(a2d_core::ir::cubism::Parameter {
            id: "ParamBlend".into(),
            minimum: 0.0,
            maximum: 1.0,
            default: 0.0,
        });
        moc.blend_shapes.push(BlendShape {
            target: BlendTarget::Rotation(target),
            parameter: 0,
            keys: vec![0.0, 1.0],
            keyform_begin: 2,
            limits: Vec::new(),
        });
        for scale in [0.0, delta] {
            moc.rotation_keyforms.push(RotationKeyform { scale, ..RotationKeyform::default() });
        }
        moc.pose(&[1.0])
    }

    #[test]
    fn a_blended_scale_is_held_to_its_range_in_the_units_it_is_stored_in() {
        let x = |target, delta| scaled(false, target, delta).drawables[0][0].0;
        let near = |a: f32, b: f32| assert!((a - b).abs() <= b * 1e-4, "{a} != {b}");
        // The outer one's range is 0.000001 to 1: twice its size is within it, and
        // the chain's product times the point of 10 is what shows.
        near(x(0, 0.01), 0.2);
        near(x(0, 5.0), 10.0);
        near(x(0, -1.0), 0.000_01);
        // The nested one's is 0.0001 to 100, under the outer one's 0.01.
        near(x(1, 1.0), 0.2);
        near(x(1, 500.0), 10.0);
        near(x(1, -5.0), 0.000_01);
        // So is that of one with a warp in between: 2 would be out of the other range.
        let below_a_warp = |delta| scaled(true, 0, delta).drawables[0][0].0;
        near(below_a_warp(1.0), 2.0 * below_a_warp(0.0));
    }

    /// Picks the keyform binding of one element.
    type Element = fn(&mut CubismIr) -> &mut u32;

    /// Opacity of the fixture's drawable at a value of ParamAngleX (-30 to 30),
    /// with the element `binding` picks keyed from 0 to 20 only.
    fn shown_at(value: f32, binding: Element) -> f32 {
        // Blend shapes that would make each element opaque again.
        let lit =
            |target| shape(target, 2, &[0.0, 1.0], &[Delta::default(), Delta { opacity: 1.0, ..Delta::default() }]);
        let model = fixture().blend(lit(BlendTarget::Warp(0))).blend(lit(BlendTarget::Rotation(0)));
        let mut moc = Moc3::parse(&model.blend(lit(BlendTarget::Drawable(0))).build()).expect("fixture");
        let model = &mut moc.model;
        model
            .parameter_bindings
            .push(a2d_core::ir::cubism::ParameterBinding { parameter: 0, keys: vec![0.0, 10.0, 20.0] });
        // The element also follows a parameter that stays within its keys.
        model.parameter_bindings.push(a2d_core::ir::cubism::ParameterBinding { parameter: 1, keys: vec![1.0] });
        let axis = model.parameter_bindings.len() as u32 - 2;
        model.keyform_bindings.push(KeyformBinding { axes: vec![axis + 1, axis] });
        *binding(model) = model.keyform_bindings.len() as u32 - 1;
        moc.pose(&[value, 1.0, 1.0]).opacities[0]
    }

    #[test]
    fn an_element_shows_only_while_its_parameter_is_within_its_keys() {
        let elements: [(&str, Element); 3] = [
            ("drawable", |m| &mut m.drawables[0].keyform_binding),
            ("warp above it", |m| &mut m.warp_deformers[0].keyform_binding),
            ("rotation above it", |m| &mut m.rotation_deformers[0].keyform_binding),
        ];
        for (what, binding) in elements {
            // A thousandth off the end is rounding.
            for value in [0.0, 5.0, 20.0, -0.001, 20.001] {
                assert_eq!(shown_at(value, binding), 1.0, "{what} at {value}");
            }
            for value in [-0.01, -30.0, 20.01, 30.0] {
                assert_eq!(shown_at(value, binding), 0.0, "{what} at {value}");
            }
        }
    }

    #[test]
    fn a_shape_whose_keys_do_not_contain_zero_still_applies_at_zero() {
        let model =
            rooted().blend(shape(BlendTarget::Drawable(0), 2, &[-1.0, 1.0], &[shift(-2.0, 0.0), shift(4.0, 0.0)]));
        near(posed_with(model, &[0.0, 1.0, 0.0]).drawables[0][0], (1.0, 0.0));
    }

    #[test]
    fn a_blend_parameter_starts_from_its_default_and_is_held_to_its_range() {
        let model = || {
            Builder::new()
                .version(5)
                .parameter("ParamBlend", -1.0, 0.5, 0.25)
                .drawable_parents(&[u32::MAX])
                // Its last key lies past the parameter's maximum.
                .blend(shape(BlendTarget::Drawable(0), 2, &[0.0, 1.0], &[Delta::default(), shift(8.0, 0.0)]))
        };
        near(posed_with(model(), &[0.0, 1.0]).drawables[0][0], (2.0, 0.0));
        near(posed_with(model(), &[0.0, 1.0, 1.0]).drawables[0][0], (4.0, 0.0));
    }

    #[test]
    fn a_blended_group_draw_order_is_held_to_its_range() {
        const NONE: u32 = u32::MAX;
        for (delta, order) in [(900.0, 1000.0), (-900.0, 0.0)] {
            let part = BlendTarget::Group { group: 0, draw_orders: Vec::new() };
            let delta = Delta { draw_order: delta, ..Delta::default() };
            let model = Builder::new()
                .version(5)
                .drawables(2)
                .parameter("ParamBlend", 0.0, 1.0, 0.0)
                .group_shape(&[(0, 1, NONE), (1, 0, 1), (0, 0, NONE)], &[(0, 2), (2, 1)])
                .blend(shape(part, 2, &[0.0, 1.0], &[Delta::default(), delta]));
            assert_eq!(posed_with(model, &[0.0, 1.0, 1.0]).group_draw_orders[1], order);
        }
    }

    // ---- Keyform colours ----

    fn color(multiply: [f32; 3], screen: [f32; 3]) -> KeyformColor {
        let rgb = |c: [f32; 3]| Rgb::new(c[0], c[1], c[2]);
        KeyformColor { multiply: rgb(multiply), screen: rgb(screen) }
    }

    /// Drawable colours that differ between the first two keys, under a warp
    /// and a rotation with colours of their own.
    fn coloured(version: u8) -> Builder {
        let warp = color([0.5, 0.5, 1.0], [0.0, 0.5, 0.0]);
        let rotation = color([1.0, 1.0, 0.5], [0.0, 0.0, 0.5]);
        Builder::new()
            .version(version)
            .parameter("ParamBlend", 0.0, 1.0, 0.0)
            .drawable_colors(&[color([1.0, 0.0, 0.0], [0.0; 3]), color([0.5, 1.0, 1.0], [0.2, 0.0, 0.0])])
            .warp_colors(&[warp; 3])
            .rotation_colors(&[rotation; 3])
    }

    #[test]
    fn every_element_blends_by_its_own_binding() {
        let model = coloured(5).warp_opacities(&[0.2, 0.4, 0.6]).rotation_angles(&[-30.0, 0.0, 30.0]);
        let mut moc = Moc3::parse(&model.build()).expect("fixture");
        let model = &mut moc.model;
        // No two keyforms alike.
        model.keyforms.positions.iter_mut().enumerate().for_each(|(i, p)| *p += i as f32 * 0.01);
        let expected = model.pose(&[10.0]);
        // The same grid under another number, and one without axes under the old.
        let grid = std::mem::take(&mut model.keyform_bindings[0]);
        model.keyform_bindings.push(grid);
        let at = model.keyform_bindings.len() as u32 - 1;
        model.warp_deformers.iter_mut().for_each(|w| w.keyform_binding = at);
        model.rotation_deformers.iter_mut().for_each(|r| r.keyform_binding = at);
        model.drawables.iter_mut().for_each(|d| d.keyform_binding = at);
        assert_eq!(model.pose(&[10.0]), expected);
    }

    #[test]
    fn colours_blend_between_keyforms_and_pass_down_the_deformers_into_the_tint() {
        for version in [4, 5] {
            let moc = Moc3::parse(&coloured(version).build()).expect("fixture");
            let pose = moc.pose(&[-15.0, 1.0, 0.0]);
            // Own (0.75, 0.5, 0.5) / (0.1, 0, 0), times the warp's and the
            // rotation's: multiply colours multiply, screen colours screen.
            assert_eq!(pose.colors, [color([0.375, 0.25, 0.25], [0.1, 0.5, 0.5])], "v{version}");

            let mut list = a2d_core::RenderList::new();
            moc.emit(&pose, &mut list);
            let mesh = &list.meshes()[0];
            let (light, dark) = (mesh.color, mesh.dark_color.expect("a screen colour"));
            // The renderer's t*light + (1-t)*dark is what multiplying by M and
            // then screening by S gives.
            for t in [[0.8, 0.4, 1.0], [0.0, 1.0, 0.25]] {
                for (i, (l, d)) in [(light.r, dark.r), (light.g, dark.g), (light.b, dark.b)].into_iter().enumerate() {
                    let (m, s) = ([0.375, 0.25, 0.25][i], [0.1, 0.5, 0.5][i]);
                    let direct = t[i] * m + s - t[i] * m * s;
                    assert!((t[i] * l + (1.0 - t[i]) * d - direct).abs() < 1e-6, "channel {i} at {t:?}");
                }
            }
        }
    }

    #[test]
    fn a_blend_shape_adds_to_colours_which_stay_within_zero_to_one() {
        let delta = Delta { color: color([-0.25, 2.0, 0.0], [0.0; 3]), ..Delta::default() };
        let model = coloured(5).blend(shape(BlendTarget::Drawable(0), 2, &[0.0, 1.0], &[Delta::default(), delta]));
        // Own multiply (0.75, 0.5, 0.5) becomes (0.5, 1 held, 0.5).
        let pose = posed_with(model, &[-15.0, 1.0, 1.0]);
        assert_eq!(pose.colors, [color([0.25, 0.5, 0.25], [0.1, 0.5, 0.5])]);
    }

    #[test]
    fn a_blend_shape_adds_to_the_colours_of_a_warp_and_of_a_rotation() {
        // On the second key the drawable is (0.5, 1, 1) / (0.2, 0, 0).
        let delta = Delta { color: color([-0.25, 0.0, -0.25], [0.0, 0.0, 0.25]), ..Delta::default() };
        for (target, expected) in [
            // The warp's (0.5, 0.5, 1) / (0, 0.5, 0) becomes (0.25, 0.5, 0.75) / (0, 0.5, 0.25).
            (BlendTarget::Warp(0), color([0.125, 0.5, 0.375], [0.2, 0.5, 0.625])),
            // The rotation's (1, 1, 0.5) / (0, 0, 0.5) becomes (0.75, 1, 0.25) / (0, 0, 0.75).
            (BlendTarget::Rotation(0), color([0.1875, 0.5, 0.25], [0.2, 0.5, 0.75])),
        ] {
            let model = coloured(5).blend(shape(target, 2, &[0.0, 1.0], &[Delta::default(), delta]));
            assert_eq!(posed_with(model, &[0.0, 1.0, 1.0]).colors, [expected]);
        }
    }

    #[test]
    fn a_model_without_colours_is_drawn_plain() {
        let moc = Moc3::parse(&Builder::new().version(5).build()).expect("fixture");
        let pose = moc.pose(&[]);
        assert!(pose.colors.is_empty());
        let mut list = a2d_core::RenderList::new();
        moc.emit(&pose, &mut list);
        let mesh = &list.meshes()[0];
        assert_eq!((mesh.color.r, mesh.color.g, mesh.color.b, mesh.dark_color), (1.0, 1.0, 1.0, None));
    }
}
