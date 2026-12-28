//! Turning a posed Cubism model into renderer-neutral primitives.
//!
//! Nothing here knows about a GPU. It produces world-space triangles, texture
//! coordinates and a draw order; `a2d-render` draws them, exactly as it draws
//! the Spine side, and never learns which of the two it is looking at.

use std::collections::HashMap;

use a2d_core::{MaskId, RenderList, Rgb, Rgba, TextureId, Vec2};

use crate::eval::Pose;
use crate::moc3::{CubismIr, DrawOrderObject, KeyformColor};

/// The draw order a drawable with no usable value is painted at, which is also
/// where an unanimated drawable rests.
const DEFAULT_DRAW_ORDER: i32 = 500;

/// The paint order of a flat model, back to front.
///
/// `draw_orders` holds each drawable's blended draw order; `tie_order` is the
/// model's draw-order object list, naming drawables. Drawables sort ascending
/// on the draw order *rounded to the nearest integer* -- blended weights sum to
/// one only within float error, so 500 can arrive as 499.99997, and truncating
/// that would invent a reorder. Equal draw orders are settled by position in
/// `tie_order`: the earlier entry paints first, further back.
///
/// A non-finite draw order counts as 500. A drawable `tie_order` does not name
/// goes after every one it does, but the draw orders still apply among the
/// unlisted ones (ties between them fall to index order), so an empty list
/// still animates; an entry naming no drawable, or repeating one, is ignored
/// (the first position wins). The result is always a permutation of
/// `0..count`: a missing draw order rests at 500 and an extra one is ignored,
/// so a pose that disagrees with the model in length neither panics nor drops
/// drawables.
fn paint_sequence_of(count: usize, draw_orders: &[f32], tie_order: &[u32]) -> Vec<usize> {
    let mut position = vec![u32::MAX; count];
    for (at, index) in tie_order.iter().enumerate() {
        if let Some(slot) = position.get_mut(*index as usize) {
            if *slot == u32::MAX {
                *slot = at as u32;
            }
        }
    }
    let key = |i: usize| {
        let rounded = rounded(draw_orders.get(i).copied());
        match position.get(i).copied() {
            Some(at) if at != u32::MAX => (false, rounded, at),
            // Unlisted: after every listed drawable, ordered among themselves
            // by draw order and then by index.
            _ => (true, rounded, i as u32),
        }
    };
    let mut sequence: Vec<usize> = (0..count).collect();
    sequence.sort_by_key(|i| key(*i));
    sequence
}

/// The layer a blended draw order lands on; missing or non-finite counts as 500.
fn rounded(order: Option<f32>) -> i32 {
    match order {
        Some(o) if o.is_finite() => o.round() as i32,
        _ => DEFAULT_DRAW_ORDER,
    }
}

/// The paint order of a posed model, back to front: what both emitting and hit
/// testing use.
///
/// A flat model sorts its drawables by rounded draw order, ties by position in
/// the model's object list. With draw-order groups, each
/// group's objects sort by rounded draw order (a part's own for a grouped part),
/// ties by list position, and a group is replaced in place by its own sorted
/// objects. The result is always a permutation of the drawables, even for groups
/// that fail [`CubismIr::draw_group_problem`].
pub fn paint_order(ir: &CubismIr, pose: &Pose) -> Vec<usize> {
    let count = ir.drawables.len();
    if ir.draw_groups.is_empty() {
        return paint_sequence_of(count, &pose.draw_orders, &ir.draw_order);
    }
    let order_of = |object: &DrawOrderObject| match object {
        DrawOrderObject::Drawable(i) => rounded(pose.draw_orders.get(*i as usize).copied()),
        DrawOrderObject::Group { group, .. } => rounded(pose.group_draw_orders.get(*group as usize).copied()),
    };
    let mut sequence = Vec::with_capacity(count);
    let mut painted = vec![false; count];
    let mut entered = vec![false; ir.draw_groups.len()];
    // An explicit stack, last to paint at the bottom: a file can nest very deeply.
    let root = DrawOrderObject::Group { group: 0, binding: 0, draw_orders: Vec::new() };
    let mut stack = vec![&root];
    let mut sorted: Vec<(i32, usize)> = Vec::new();
    while let Some(object) = stack.pop() {
        match object {
            DrawOrderObject::Drawable(i) => {
                if let Some(slot) = painted.get_mut(*i as usize).filter(|p| !**p) {
                    *slot = true;
                    sequence.push(*i as usize);
                }
            }
            DrawOrderObject::Group { group, .. } => {
                let at = *group as usize;
                let (Some(slot), Some(members)) = (entered.get_mut(at), ir.draw_groups.get(at)) else { continue };
                if std::mem::replace(slot, true) {
                    continue;
                }
                sorted.clear();
                sorted.extend(members.objects.iter().enumerate().map(|(n, o)| (order_of(o), n)));
                sorted.sort_unstable();
                stack.extend(sorted.iter().rev().filter_map(|(_, n)| members.objects.get(*n)));
            }
        }
    }
    sequence.extend((0..count).filter(|i| !painted[*i]));
    sequence
}

/// Whether a drawable at this opacity is left undrawn. A NaN is not hidden.
pub(crate) fn hidden(opacity: f32) -> bool {
    opacity <= 1.0 / 512.0
}

/// Turning a pose into renderer-neutral meshes.
///
/// A trait for the same reason as [`CubismEval`](crate::CubismEval): the model
/// is defined in `a2d-core` so that a package can store it.
pub trait CubismEmit {
    /// Appends one mesh per visible drawable, in paint order.
    fn emit(&self, pose: &Pose, out: &mut RenderList) {
        self.emit_scaled(pose, Vec2::ONE, out);
    }

    /// As [`CubismEmit::emit`], with every emitted position (meshes and the
    /// clip shapes alike) multiplied by `scale` about the model-space origin. A
    /// negative component mirrors. The renderer does not cull, so the flipped
    /// winding that a mirror causes needs no handling.
    fn emit_scaled(&self, pose: &Pose, scale: Vec2, out: &mut RenderList);

    /// The posed geometry's bounds, or `None` when nothing was posed.
    fn bounds(&self, pose: &Pose) -> Option<(Vec2, Vec2)>;
}

impl CubismEmit for CubismIr {
    /// Appends a posed model to `out`.
    ///
    /// Each mesh samples the page its drawable names: `TextureId(n)` is the
    /// model's page `n`, so the host uploads the pages in manifest order. An
    /// index past the last page is passed through for the host to report.
    ///
    /// Coordinates come out in canvas units — the space the canvas size is
    /// expressed in once divided by its pixels per unit — with `y` upwards.
    fn emit_scaled(&self, pose: &Pose, scale: Vec2, out: &mut RenderList) {
        // Paint order is decided per frame: each drawable's blended draw order
        // (which motions animate) picks its layer, and the model's draw-order
        // object list breaks ties, within draw-order groups where the model has
        // them. Neither is a sequence on its own; the list alone is wrong at
        // rest on three of the four models checked. Masks are shape sources
        // looked up by index below, so none of this changes what they clip.
        let order = paint_order(self, pose);

        // Masks are shared: a face's worth of drawables usually clip to the
        // same one or two meshes, so identical lists are registered once.
        let mut masks: HashMap<&[u32], Option<MaskId>> = HashMap::new();

        for (z, index) in order.into_iter().enumerate() {
            let Some(drawable) = self.drawables.get(index) else { continue };
            let Some(points) = pose.drawables.get(index) else { continue };
            if points.len() != drawable.uvs.len() || drawable.indices.len() < 3 {
                continue;
            }

            // A fully transparent drawable is not drawn at all. Cubism hides
            // parts this way -- a closed-eye variant sits on top of the open one
            // at zero opacity -- so painting them opaque covers what should show
            // through, which is worse than drawing nothing.
            let opacity = pose.opacities.get(index).copied().unwrap_or(1.0);
            if hidden(opacity) {
                continue;
            }

            let clip = if drawable.masks.is_empty() {
                None
            } else {
                *masks.entry(&drawable.masks).or_insert_with(|| {
                    let mut shape = out.take_mask();
                    for source in &drawable.masks {
                        let at = *source as usize;
                        let (Some(points), Some(mask)) = (pose.drawables.get(at), self.drawables.get(at)) else {
                            continue;
                        };
                        if points.len() != mask.uvs.len() {
                            continue;
                        }
                        let corners: Vec<Vec2> =
                            points.iter().map(|(x, y)| Vec2::new(*x * scale.x, *y * scale.y)).collect();
                        let uvs: Vec<Vec2> = mask.uvs.iter().map(|(u, v)| Vec2::new(*u, *v)).collect();
                        shape.push_layer(&corners, &uvs, &mask.indices, TextureId(mask.texture));
                    }
                    // An empty shape would clip everything away, so a mask
                    // that produced no triangles is treated as no mask.
                    (shape.indices.len() >= 3).then(|| out.push_mask_shape(shape))
                })
            };

            let mut mesh = out.take_mesh();
            mesh.vertices.extend(points.iter().map(|(x, y)| Vec2::new(*x * scale.x, *y * scale.y)));
            mesh.uvs.extend(drawable.uvs.iter().map(|(u, v)| Vec2::new(*u, *v)));
            mesh.indices.extend_from_slice(&drawable.indices);
            mesh.texture = TextureId(drawable.texture);
            // With multiply M and screen S the texel t becomes tM + S - tMS,
            // which is the two-colour tint t*light + (1-t)*dark with these.
            let KeyformColor { multiply: m, screen: s } =
                pose.colors.get(index).copied().unwrap_or(KeyformColor::NEUTRAL);
            let light = |m: f32, s: f32| s + m * (1.0 - s);
            mesh.color = Rgba::new(light(m.r, s.r), light(m.g, s.g), light(m.b, s.b), opacity);
            mesh.dark_color = (s != Rgb::BLACK).then_some(s);
            mesh.blend_mode = drawable.blend_mode();
            mesh.clipping_mask = clip;
            mesh.clip_inverted = clip.is_some() && drawable.inverted_mask();
            mesh.z_order = z as u32;
            if mesh.is_well_formed() {
                out.push_mesh(mesh);
            } else {
                // Recycling keeps the allocation; dropping it would not.
                mesh.vertices.clear();
                mesh.uvs.clear();
                mesh.indices.clear();
            }
        }
    }

    /// Where the posed model sits, in canvas units.
    fn bounds(&self, pose: &Pose) -> Option<(Vec2, Vec2)> {
        let mut lo = Vec2::new(f32::MAX, f32::MAX);
        let mut hi = Vec2::new(f32::MIN, f32::MIN);
        let mut any = false;
        for points in &pose.drawables {
            for (x, y) in points {
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                lo = Vec2::new(lo.x.min(*x), lo.y.min(*y));
                hi = Vec2::new(hi.x.max(*x), hi.y.max(*y));
                any = true;
            }
        }
        any.then_some((lo, hi))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CubismEval, Moc3};

    fn paint_sequence(draw_orders: &[f32], tie_order: &[u32]) -> Vec<usize> {
        paint_sequence_of(draw_orders.len(), draw_orders, tie_order)
    }

    #[test]
    fn meshes_are_painted_in_the_sequence_the_model_names() {
        // With every draw order equal, the object list (section 87) settles
        // everything: slot k names the drawable painted k-th. Read the other
        // way round it is the inverse permutation, which is plausible enough
        // to have shipped -- it paints a face's skin over its eyes. The
        // fixture uses a rotation rather than a reversal because a reversal is
        // its own inverse and could not tell the two apart.
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().drawables(3).build()).expect("should parse");
        assert_eq!(moc.draw_order, [1, 2, 0], "the table is read as a sequence, not as a per-drawable key");

        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        assert_eq!(list.meshes().len(), 3);

        // Each drawable carries its own `u`, so the first uv names its source.
        let painted: Vec<usize> = list.meshes().iter().map(|m| (m.uvs[0].x / 0.125).round() as usize).collect();
        assert_eq!(painted, [1, 2, 0], "emitted in the model's own order; the inverse would be [2, 0, 1]");
    }

    #[test]
    fn each_mesh_samples_the_page_its_drawable_names() {
        let mut moc = Moc3::parse(&crate::moc3::tests::Builder::new().drawables(3).build()).expect("should parse");
        moc.drawables[1].texture = 1;
        moc.drawables[2].texture = u32::MAX;
        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        let mut pages: Vec<(usize, u32)> =
            painted(&list).into_iter().zip(list.meshes()).map(|(d, m)| (d, m.texture.0)).collect();
        pages.sort_unstable();
        assert_eq!(pages, [(0, 0), (1, 1), (2, u32::MAX)]);
    }

    #[test]
    fn a_drawable_the_sequence_never_names_is_still_painted() {
        // A hand-built or damaged list can repeat an entry rather than
        // permuting cleanly (the decoder never produces one, but a package
        // could carry it). The drawables left unnamed must still be drawn, or
        // part of the character silently disappears.
        let mut moc = Moc3::parse(&crate::moc3::tests::Builder::new().drawables(3).build()).expect("should parse");
        moc.draw_order = vec![1, 1, 1];
        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        assert_eq!(list.meshes().len(), 3, "every drawable is painted exactly once");
        let painted: Vec<usize> = list.meshes().iter().map(|m| (m.uvs[0].x / 0.125).round() as usize).collect();
        assert_eq!(painted, [1, 0, 2], "the named one first, the rest in model order");
    }

    /// The drawable each emitted mesh came from, read from its tagged `u`.
    fn painted(list: &RenderList) -> Vec<usize> {
        list.meshes().iter().map(|m| (m.uvs[0].x / 0.125).round() as usize).collect()
    }

    #[test]
    fn the_blended_draw_order_picks_the_layer_and_the_list_breaks_ties() {
        // Orders [500, 500, 400, 500], list [1, 3, 2, 0]. Drawable 2 is lowest,
        // so it goes first; the rest tie at 500 and follow the list: 1, 3, 0.
        // The alternatives each give a different answer, so this pins both the
        // key and the tie direction:
        //   the list alone (ignoring draw order)  -> [1, 3, 2, 0]
        //   ties by drawable index                -> [2, 0, 1, 3]
        //   ties by the list reversed             -> [2, 0, 3, 1]
        assert_eq!(paint_sequence(&[500.0, 500.0, 400.0, 500.0], &[1, 3, 2, 0]), [2, 1, 3, 0]);
    }

    #[test]
    fn draw_orders_are_rounded_not_truncated() {
        // A weighted sum of 500s can come out a hair under 500. Truncated that
        // is 499 and would put drawable 0 in front of 1 against the list
        // [1, 0]; rounded it ties at 500 and the list puts 1 first.
        assert_eq!(paint_sequence(&[499.99997, 500.0], &[1, 0]), [1, 0]);
        // A genuine half-step still separates them: 500.4 rounds to 500, 500.6 to 501.
        assert_eq!(paint_sequence(&[500.6, 500.4], &[0, 1]), [1, 0]);
    }

    #[test]
    fn a_non_finite_draw_order_counts_as_500() {
        // NaN and infinities rest at 500, so against a 499 and a 501 they sit between.
        let orders = [f32::NAN, 499.0, 501.0, f32::INFINITY, f32::NEG_INFINITY];
        assert_eq!(paint_sequence(&orders, &[0, 1, 2, 3, 4]), [1, 0, 3, 4, 2]);
    }

    #[test]
    fn an_unlisted_drawable_goes_last_and_a_duplicate_entry_is_ignored() {
        // Drawables 1 and 3 are never named, so both follow every listed
        // drawable even though their draw orders are the lowest; between
        // themselves the draw orders still apply, so 3 (0) precedes 1 (100).
        assert_eq!(paint_sequence(&[500.0, 100.0, 500.0, 0.0], &[2, 0]), [2, 0, 3, 1]);
        // The repeated 2 and the entry naming no drawable change nothing: the
        // first position of each wins.
        assert_eq!(paint_sequence(&[500.0, 500.0, 500.0], &[2, 9, 0, 2, 1]), [2, 0, 1]);
        // No list at all: everything is unlisted, so draw order decides and
        // equal ones fall to index order.
        assert_eq!(paint_sequence(&[3.0, 2.0, 1.0], &[]), [2, 1, 0]);
        assert_eq!(paint_sequence(&[500.0, 500.0], &[]), [0, 1]);
        assert!(paint_sequence(&[], &[1]).is_empty());
    }

    #[test]
    fn an_empty_list_still_animates() {
        assert_eq!(paint_sequence(&[600.0, 400.0], &[]), [1, 0]);
    }

    #[test]
    fn a_pose_of_the_wrong_length_neither_panics_nor_paints_nothing() {
        let bytes = crate::moc3::tests::Builder::new().drawables(3).build();
        let moc = Moc3::parse(&bytes).expect("should parse");
        let ir = moc.model;
        let full = ir.pose(&[]);
        for orders in [vec![], vec![400.0], vec![500.0; 7]] {
            let pose = Pose { draw_orders: orders.clone(), ..full.clone() };
            let mut list = RenderList::new();
            ir.emit(&pose, &mut list);
            assert_eq!(list.meshes().len(), 3, "{} draw orders", orders.len());
        }
        // Missing entries rest at 500, extra ones are ignored.
        assert_eq!(paint_sequence_of(3, &[600.0], &[]), [1, 2, 0]);
        assert_eq!(paint_sequence_of(2, &[500.0, 400.0, 0.0, 0.0], &[]), [1, 0]);
    }

    #[test]
    fn an_animated_draw_order_reorders_the_emitted_meshes() {
        // Drawable 0's draw order is 400 / 400 / 600 at the keys -30 / 0 / 30
        // of the first parameter, so with p the fraction of the way from 0 to
        // 30 it is 400 + 200p. The others are keyed 500 throughout, so the
        // tie falls at p = 0.5.
        let bytes = crate::moc3::tests::Builder::new()
            .drawables(3)
            .tie_order(&[1, 2, 0])
            .draw_orders(&[400.0, 400.0, 600.0, 500.0, 500.0, 500.0, 500.0, 500.0, 500.0])
            .build();
        let moc = Moc3::parse(&bytes).expect("should parse");
        assert!(moc.notes.is_empty(), "{:?}", moc.notes);
        assert_eq!(moc.draw_order, [1, 2, 0]);
        let order_at = |p: f32| {
            let pose = moc.pose(&[30.0 * p, 1.0]);
            let mut list = RenderList::new();
            moc.emit(&pose, &mut list);
            (painted(&list), list.meshes().iter().map(|m| m.z_order).collect::<Vec<_>>())
        };
        // 400 and 450 are below the others' 500: drawable 0 is furthest back.
        assert_eq!(order_at(0.0).0, [0, 1, 2]);
        assert_eq!(order_at(0.25).0, [0, 1, 2]);
        // 500 ties, and the list puts 0 after 1 and 2. 600 is simply in front.
        assert_eq!(order_at(0.5).0, [1, 2, 0]);
        let (order, z) = order_at(1.0);
        assert_eq!(order, [1, 2, 0]);
        assert_eq!(z, [0, 1, 2], "z follows the paint sequence");
    }

    #[test]
    fn a_masked_drawable_carries_a_clip_and_its_blend_mode() {
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().masked().build()).expect("should parse");
        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);

        assert_eq!(list.masks().len(), 1, "one mask, shared rather than one per drawable");
        let clipped: Vec<_> = list.meshes().iter().filter(|m| m.clipping_mask.is_some()).collect();
        assert_eq!(clipped.len(), 1);
        assert_eq!(clipped[0].blend_mode, a2d_core::BlendMode::Multiply);
        // The mask carries the masking drawable's own triangles, not a bounding box.
        let mask = list.mask(clipped[0].clipping_mask.expect("present")).expect("registered");
        assert_eq!(mask.indices.len(), moc.drawables[0].indices.len());
        assert!(!clipped[0].clip_inverted);
    }

    #[test]
    fn drawables_with_the_same_mask_list_share_one_clip() {
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().drawables(4).build()).expect("should parse");
        let mut ir = (*moc).clone();
        for (drawable, masks) in [(1, vec![0]), (2, vec![0, 3]), (3, vec![0])] {
            ir.drawables[drawable].masks = masks;
        }
        let mut list = RenderList::new();
        ir.emit(&ir.pose(&[]), &mut list);
        // Painted in the fixture's order: 1, 2, 3, 0.
        let clips: Vec<_> = list.meshes().iter().map(|m| m.clipping_mask).collect();
        assert_eq!(clips, [Some(MaskId(0)), Some(MaskId(1)), Some(MaskId(0)), None]);
        let triangles: Vec<_> = list.masks().iter().map(|m| m.indices.len() / 3).collect();
        assert_eq!(triangles, [1, 2]);
    }

    #[test]
    fn a_mask_samples_the_page_of_the_drawable_it_comes_from() {
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().drawables(3).build()).expect("should parse");
        let mut ir = (*moc).clone();
        ir.drawables[0].texture = 1;
        ir.drawables[0].uvs = vec![(0.25, 0.5), (0.75, 0.5), (0.5, 1.0)];
        ir.drawables[2].masks = vec![0, 1];
        let mut list = RenderList::new();
        ir.emit(&ir.pose(&[]), &mut list);

        let mask = &list.masks()[0];
        let pages: Vec<_> = mask.layers.iter().map(|l| (l.texture, l.indices.clone())).collect();
        assert_eq!(pages, [(TextureId(1), 0..3), (TextureId(0), 3..6)]);
        assert_eq!(mask.uvs[..3], [Vec2::new(0.25, 0.5), Vec2::new(0.75, 0.5), Vec2::new(0.5, 1.0)]);
    }

    #[test]
    fn an_inverted_drawable_shares_the_mask_of_a_normal_one() {
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().drawables(4).build()).expect("should parse");
        let mut ir = (*moc).clone();
        ir.drawables[1].masks = vec![0];
        ir.drawables[2].masks = vec![0];
        ir.drawables[2].flags |= 0b1000;
        // Without a mask there is nothing to invert.
        ir.drawables[3].flags |= 0b1000;
        let mut list = RenderList::new();
        ir.emit(&ir.pose(&[]), &mut list);

        // Painted in the fixture's order: 1, 2, 3, 0.
        let clips: Vec<_> = list.meshes().iter().map(|m| (m.clipping_mask, m.clip_inverted)).collect();
        assert_eq!(clips, [(Some(MaskId(0)), false), (Some(MaskId(0)), true), (None, false), (None, false)]);
    }

    #[test]
    fn a_drawable_hidden_by_its_deformer_is_not_drawn_but_still_masks() {
        // Drawable 0 hangs off the warp, whose every keyform is transparent, and
        // is the mask of drawable 1, which hangs off nothing. Hiding the mask's
        // own drawable must not stop it clipping the one that shows.
        let bytes = crate::moc3::tests::Builder::new()
            .masked()
            .drawable_parents(&[1, u32::MAX])
            .warp_opacities(&[0.0, 0.0, 0.0])
            .build();
        let moc = Moc3::parse(&bytes).expect("should parse");
        let pose = moc.pose(&[]);
        assert_eq!(pose.opacities, [0.0, 1.0]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        assert_eq!(list.meshes().len(), 1, "only the drawable whose deformer is opaque is drawn");
        let id = list.meshes()[0].clipping_mask.expect("the survivor is still clipped");
        let mask = list.mask(id).expect("registered");
        assert_eq!(mask.indices.len(), moc.drawables[0].indices.len());
    }

    #[test]
    fn a_drawable_with_no_vertices_is_posed_and_skipped_without_harm() {
        // Real models contain empty placeholder art meshes: zero vertices, zero
        // indices, one keyform. Posing must give them an empty point list rather
        // than panic or invent geometry, emit must skip them, and the drawables
        // around them must be unaffected.
        let bytes = crate::moc3::tests::Builder::new().drawables(3).vertex_counts(&[3, 0, 3]).build();
        let moc = Moc3::parse(&bytes).expect("should parse");

        let pose = moc.pose(&[]);
        assert_eq!(pose.drawables.len(), 3);
        assert!(pose.drawables[1].is_empty(), "an empty drawable poses to no points");
        assert!(pose.drawables[0].iter().chain(&pose.drawables[2]).all(|(x, y)| x.is_finite() && y.is_finite()));

        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        assert_eq!(list.meshes().len(), 2, "the empty drawable is skipped, its neighbours are drawn");
        assert!(moc.bounds(&pose).is_some());
    }

    #[test]
    fn an_unmasked_model_registers_no_masks() {
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        assert!(list.masks().is_empty());
        assert!(list.meshes().iter().all(|m| m.clipping_mask.is_none()));
    }

    #[test]
    fn opacity_reaches_the_mesh_and_a_transparent_drawable_is_not_drawn() {
        // Cubism hides a part by taking it to zero opacity rather than by
        // removing it, so drawing one opaque covers what should show through.
        let bytes = crate::moc3::tests::Builder::new().opacities(&[0.5, 0.5, 0.5]).build();
        let moc = Moc3::parse(&bytes).expect("should parse");
        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        assert_eq!(list.meshes().len(), 1);
        assert!((list.meshes()[0].color.a - 0.5).abs() < 1e-5, "{:?}", list.meshes()[0].color);

        let bytes = crate::moc3::tests::Builder::new().opacities(&[0.0, 0.0, 0.0]).build();
        let moc = Moc3::parse(&bytes).expect("should parse");
        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        assert!(list.meshes().is_empty(), "a fully transparent drawable should not be emitted");
    }

    #[test]
    fn a_posed_model_emits_one_mesh_per_drawable() {
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);

        assert_eq!(list.meshes().len(), moc.drawables.len());
        let mesh = &list.meshes()[0];
        assert_eq!(mesh.vertices.len(), 3);
        assert_eq!(mesh.uvs.len(), 3);
        assert_eq!(mesh.indices, [0, 1, 2]);
        assert_eq!(mesh.texture, TextureId(0));
    }

    const NONE: u32 = u32::MAX;

    /// A grouped model of three or four drawables. Drawable keyform orders are
    /// three per drawable, part keyform orders three per part.
    fn grouped(objects: &[(u32, u32, u32)], groups: &[(u32, u32)], drawables: &[f32], parts: &[f32]) -> Moc3 {
        let keyed = |v: &[f32]| v.iter().flat_map(|o| [*o; 3]).collect::<Vec<_>>();
        let moc = Moc3::parse(
            &crate::moc3::testing::Builder::new()
                .drawables(drawables.len())
                .group_shape(objects, groups)
                .draw_orders(&keyed(drawables))
                .part_draw_orders(&keyed(parts))
                .build(),
        )
        .expect("fixture");
        assert!(moc.notes.is_empty() && !moc.draw_groups.is_empty(), "{:?}", moc.notes);
        moc
    }

    /// The drawables in emitted order, told apart by the `u` the builder tags them with.
    fn emitted_in_order(moc: &Moc3, values: &[f32]) -> Vec<usize> {
        let pose = moc.pose(values);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        let emitted: Vec<usize> = list.meshes().iter().map(|m| (m.uvs[0].x / 0.125) as usize).collect();
        assert_eq!(emitted, paint_order(moc, &pose));
        emitted
    }

    #[test]
    fn a_grouped_part_is_painted_as_one_layer_between_two_meshes() {
        // Flat, drawable 1 (900) would be last; its part (500) puts it between.
        let moc = grouped(
            &[(0, 2, NONE), (1, 0, 1), (0, 0, NONE), (0, 1, NONE)],
            &[(0, 3), (3, 1)],
            &[400.0, 900.0, 600.0],
            &[500.0, 500.0],
        );
        assert_eq!(emitted_in_order(&moc, &[]), [0, 1, 2]);
    }

    #[test]
    fn ties_are_settled_by_list_position_in_each_group() {
        let moc = grouped(
            &[(0, 2, NONE), (1, 0, 1), (0, 0, NONE), (0, 3, NONE), (0, 1, NONE)],
            &[(0, 3), (3, 2)],
            &[500.0; 4],
            &[500.0, 500.0],
        );
        assert_eq!(emitted_in_order(&moc, &[]), [2, 3, 1, 0]);
    }

    #[test]
    fn a_part_sorts_on_its_rounded_draw_order() {
        // 500.4 rounds to a tie with the meshes, so list position decides;
        // 500.6 does not.
        for (part, expected) in [(500.4, [1, 0, 2]), (500.6, [0, 2, 1])] {
            let moc = grouped(
                &[(1, 0, 1), (0, 0, NONE), (0, 2, NONE), (0, 1, NONE)],
                &[(0, 3), (3, 1)],
                &[500.0; 3],
                &[part, 500.0],
            );
            assert_eq!(emitted_in_order(&moc, &[]), expected, "{part}");
        }
    }

    #[test]
    fn a_keyed_part_draw_order_moves_its_whole_group() {
        let mut moc = grouped(
            &[(1, 0, 1), (0, 0, NONE), (0, 1, NONE), (0, 2, NONE)],
            &[(0, 2), (2, 2)],
            &[500.0; 3],
            &[500.0, 500.0],
        );
        let DrawOrderObject::Group { draw_orders, .. } = &mut moc.model.draw_groups[0].objects[0] else {
            panic!("the first object is the part")
        };
        *draw_orders = vec![400.0, 400.0, 600.0];
        assert_eq!(emitted_in_order(&moc, &[-30.0]), [1, 2, 0]);
        assert_eq!(emitted_in_order(&moc, &[30.0]), [0, 1, 2]);
    }

    #[test]
    fn groups_nest_two_levels_deep() {
        // root: d3(500), part0(600) -> [d0(900), part1(100) -> [d2, d1]].
        let moc = grouped(
            &[(1, 0, 1), (0, 3, NONE), (0, 0, NONE), (1, 1, 2), (0, 2, NONE), (0, 1, NONE)],
            &[(0, 2), (2, 2), (4, 2)],
            &[900.0, 500.0, 500.0, 500.0],
            &[600.0, 100.0],
        );
        assert_eq!(emitted_in_order(&moc, &[]), [3, 2, 1, 0]);
    }

    #[test]
    fn very_deep_nesting_is_walked_without_recursion() {
        const DEPTH: u32 = 200_000;
        let groups = (0..DEPTH)
            .map(|g| crate::moc3::DrawOrderGroup {
                objects: vec![if g + 1 < DEPTH {
                    DrawOrderObject::Group { group: g + 1, binding: 0, draw_orders: vec![500.0] }
                } else {
                    DrawOrderObject::Drawable(0)
                }],
            })
            .collect();
        let mut ir: CubismIr = Moc3::parse(&crate::moc3::testing::Builder::new().build()).expect("fixture").into();
        ir.draw_groups = groups;
        ir.keyform_bindings[0].axes.clear();
        assert_eq!(ir.draw_group_problem(), None);
        assert_eq!(paint_order(&ir, &ir.pose(&[])), [0]);
    }

    #[test]
    fn a_flat_model_and_a_single_group_give_the_same_sequence() {
        let mut moc = Moc3::parse(
            &crate::moc3::testing::Builder::new()
                .drawables(3)
                .draw_orders(&[600.0, 600.0, 600.0, 500.0, 500.0, 500.0, 500.0, 500.0, 500.0])
                .build(),
        )
        .expect("fixture");
        assert!(moc.draw_groups.is_empty());
        let pose = moc.pose(&[]);
        let flat = paint_order(&moc, &pose);
        assert_eq!(flat, paint_sequence(&pose.draw_orders, &moc.draw_order));
        assert_eq!(flat, [1, 2, 0]);
        let objects = moc.draw_order.iter().map(|i| DrawOrderObject::Drawable(*i)).collect();
        moc.model.draw_groups = vec![crate::moc3::DrawOrderGroup { objects }];
        assert_eq!(paint_order(&moc, &moc.pose(&[])), flat);
    }

    #[test]
    fn meshes_come_out_in_draw_order() {
        // Draw order is a permutation of the drawables, not their index order,
        // so emitting must sort rather than assume.
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        let pose = moc.pose(&[]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        let z: Vec<u32> = list.meshes().iter().map(|m| m.z_order).collect();
        let mut sorted = z.clone();
        sorted.sort_unstable();
        assert_eq!(z, sorted, "z order must increase as meshes are emitted");
    }

    #[test]
    fn bounds_cover_every_posed_vertex() {
        let moc = Moc3::parse(&crate::moc3::tests::Builder::new().build()).expect("should parse");
        let pose = moc.pose(&[]);
        let (lo, hi) = moc.bounds(&pose).expect("a posed model has bounds");
        for points in &pose.drawables {
            for (x, y) in points {
                assert!(*x >= lo.x && *x <= hi.x && *y >= lo.y && *y <= hi.y);
            }
        }
    }

    #[test]
    fn a_part_at_zero_still_masks() {
        let bytes = crate::moc3::tests::Builder::new().masked().drawable_parts(&[0, 1]).build();
        let moc = Moc3::parse(&bytes).expect("should parse");
        let pose = moc.pose(&[0.0, 1.0, 0.0, 1.0]);
        assert_eq!(pose.opacities, [0.0, 1.0]);
        let mut list = RenderList::new();
        moc.emit(&pose, &mut list);
        let id = list.meshes().iter().find_map(|m| m.clipping_mask).expect("the other mesh is still clipped");
        assert_eq!(list.mask(id).expect("registered").indices.len(), moc.drawables[0].indices.len());
    }
}
