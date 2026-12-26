//! Post-decode normalisation shared by the JSON and binary decoders.
//!
//! Both decoders produce an IR with two kinds of dangling reference: linked
//! meshes that borrow geometry from another attachment, and attachments that
//! name an atlas region by string. Resolving them here rather than in each
//! decoder is what keeps the two decoders honest about producing the same shape.

use a2d_core::ir::ids::AttachmentId;
use a2d_core::ir::spine::{AttachmentKind, ScalarKey, SpineIr, DEFAULT_SKIN};
use a2d_core::{DecodeError, Degradation, LoadReport};

/// The most mesh data that linked meshes may copy from their parents, in total.
/// The largest of 555 real packages copies about 35,000.
const MAX_LINKED_COPY: usize = 1 << 24;

/// Resolves linked meshes and atlas regions, then rebuilds sorted invariants.
pub fn finish(ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    note_repeated_skin_names(ir, report);
    ir.rebuild_derived();
    resolve_linked_meshes(ir, report)?;
    resolve_regions(ir, report);
    ir.rebuild_derived();
    match ir.frame_geometry_problem() {
        Some(problem) => Err(DecodeError::corrupt(problem)),
        None => Ok(()),
    }
}

/// Notes skin names that repeat, once for all of them: each such skin is kept,
/// but a lookup by name finds the first.
fn note_repeated_skin_names(ir: &SpineIr, report: &mut LoadReport) {
    let (mut seen, mut listed) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    // Each repeated name once, however many times it repeats.
    let repeated: Vec<String> = ir
        .skins
        .iter()
        .filter(|s| !seen.insert(s.name.as_str()) && listed.insert(s.name.as_str()))
        .map(|s| format!("{:?}", s.name))
        .collect();
    if !repeated.is_empty() {
        let shown = repeated.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        let more = if repeated.len() > 5 { ", ..." } else { "" };
        report.note(format!(
            "skins: {} repeated skin name(s) ({shown}{more}); a lookup by name finds the first",
            repeated.len()
        ));
    }
}

/// Rewrites rotate keys so that interpolating them directly takes the shortest arc.
///
/// Spine 3.x interpolates a rotate timeline along the shortest arc: the
/// difference between consecutive key angles is wrapped into `[-180, 180)`
/// before the curve percent is applied (an exact `+180` difference becomes
/// `-180`). Spine 4.0 dropped the wrap and uses key values as written, and so
/// does the IR (and the runtime that plays it). A 3.x source whose keys go
/// `21 -> 341 -> 25` therefore means "swing back 40 degrees", and the IR must
/// say `21 -> -19 -> 25`.
///
/// Keep key 0; every later key becomes the previous unwrapped value plus the
/// wrapped difference between the two RAW angles. Applying a curve percent to
/// the wrapped difference equals lerping between the unwrapped keys, so this is
/// exact for linear and Bezier spans; stepped spans are unaffected visually.
/// Keys must already be sorted by time. Call it only for sources that wrap.
pub(crate) fn unwrap_rotate_keys(keys: &mut [ScalarKey]) {
    // Each key is its raw angle plus a whole number of turns. Tracking the
    // offset (rather than re-adding wrapped differences) keeps keys that never
    // cross the seam bit-exact and stops rounding error from accumulating.
    let mut offset = 0.0f32;
    let mut prev_raw: Option<f32> = None;
    for key in keys.iter_mut() {
        let raw = key.value;
        match prev_raw {
            Some(prev) if raw.is_finite() && prev.is_finite() => {
                let d = raw - prev;
                offset -= (d / 360.0 + 0.5).floor() * 360.0;
                key.value = raw + offset;
            }
            // First key, or a non-finite neighbour: leave the key alone and
            // start over, so one bad key does not poison the rest.
            _ => offset = 0.0,
        }
        prev_raw = Some(raw);
    }
}

/// Copies geometry from each linked mesh's parent.
///
/// A linked mesh stores only its own colour, path and deform timelines; its
/// vertices, UVs and triangles belong to the mesh it points at. Resolution runs
/// in two passes so the source and destination borrows never overlap.
fn resolve_linked_meshes(ir: &mut SpineIr, report: &mut LoadReport) -> Result<(), DecodeError> {
    let mut jobs: Vec<(usize, Option<AttachmentId>)> = Vec::new();
    for (i, att) in ir.attachments.iter().enumerate() {
        let AttachmentKind::Mesh(m) = &att.kind else { continue };
        let Some(link) = &m.linked_to else { continue };
        if link.resolved.is_some() {
            continue;
        }
        let skin = match link.skin.as_deref() {
            None => Some(DEFAULT_SKIN),
            Some(name) => ir.skin_by_name(name),
        };
        let parent = skin.and_then(|s| ir.resolve_attachment(s, link.slot, &link.parent));
        jobs.push((i, parent));
    }

    let mut copied = 0usize;
    for (i, parent) in jobs {
        let Some(parent_id) = parent else {
            let name = ir.attachments[i].name.clone();
            report.warn(Degradation::MissingReference { kind: "linked mesh parent".into(), name });
            continue;
        };
        if parent_id.index() == i {
            let name = ir.attachments[i].name.clone();
            report.warn(Degradation::MissingReference { kind: "linked mesh parent (self-reference)".into(), name });
            continue;
        }
        // Take a copy rather than a borrow so the destination can be mutated.
        let source = match &ir.attachments[parent_id.index()].kind {
            AttachmentKind::Mesh(m) => {
                let size = m.uvs.len() + m.triangles.len() + m.edges.len() + m.vertices.posed_len();
                copied = copied.saturating_add(size);
                if copied > MAX_LINKED_COPY {
                    return Err(DecodeError::corrupt(format!(
                        "linked meshes copy more than {MAX_LINKED_COPY} values from their parents"
                    )));
                }
                Some((m.uvs.clone(), m.triangles.clone(), m.vertices.clone(), m.hull_length, m.edges.clone()))
            }
            _ => None,
        };
        let Some((uvs, triangles, vertices, hull_length, edges)) = source else {
            let name = ir.attachments[i].name.clone();
            report.warn(Degradation::MissingReference { kind: "linked mesh parent is not a mesh".into(), name });
            continue;
        };
        if let AttachmentKind::Mesh(m) = &mut ir.attachments[i].kind {
            m.uvs = uvs;
            m.triangles = triangles;
            m.vertices = vertices;
            m.hull_length = hull_length;
            m.edges = edges;
            if let Some(link) = &mut m.linked_to {
                link.resolved = Some(parent_id);
            }
        }
    }
    Ok(())
}

/// Binds every textured attachment to its atlas region.
///
/// A missing region is a degradation, not a load failure: the rest of the model
/// still draws, and `validate` surfaces the gap.
fn resolve_regions(ir: &mut SpineIr, report: &mut LoadReport) {
    if ir.atlas.is_empty() {
        return;
    }
    let mut missing: Vec<String> = Vec::new();
    for att in &mut ir.attachments {
        let path = match &att.kind {
            AttachmentKind::Region(r) => r.path.clone(),
            AttachmentKind::Mesh(m) => m.path.clone(),
            _ => continue,
        };
        let found = ir.atlas.find(&path);
        if found.is_none() {
            missing.push(path);
        }
        match &mut att.kind {
            AttachmentKind::Region(r) => r.region = found,
            AttachmentKind::Mesh(m) => m.region = found,
            _ => {}
        }
    }
    for name in missing {
        report.warn(Degradation::MissingReference { kind: "atlas region".into(), name });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::ir::atlas::{Atlas, AtlasPage, AtlasRegion};
    use a2d_core::ir::ids::{AtlasPageId, BoneId, SkinId, SlotId};
    use a2d_core::ir::spine::{
        Attachment, LinkedMesh, MeshAttachment, RegionAttachment, Skin, SkinEntry, Slot, VertexData, VertexInfluence,
        WeightedVertices,
    };
    use a2d_core::Interpolation;
    use a2d_core::{Rgba, Vec2};

    fn rot(values: &[f32]) -> Vec<ScalarKey> {
        values
            .iter()
            .enumerate()
            .map(|(i, &value)| ScalarKey { time: i as f32, value, interp: Interpolation::Linear })
            .collect()
    }

    fn values(keys: &[ScalarKey]) -> Vec<f32> {
        keys.iter().map(|k| k.value).collect()
    }

    #[test]
    fn repeated_skin_names_are_noted_once() {
        let skins = ["default", "a", "a", "a", "b", "default", "b", "c"];
        let mut ir = SpineIr { skins: skins.iter().map(|n| Skin::new(*n)).collect(), ..Default::default() };
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert_eq!(ir.skins.len(), 8, "every skin is kept");
        let text = report.to_string();
        assert!(text.contains("3 repeated skin name(s) (\"a\", \"default\", \"b\")"), "{text}");
        assert_eq!(report.warnings().len(), 1, "{text}");

        let mut ir = SpineIr { skins: vec![Skin::new("default"), Skin::new("a")], ..Default::default() };
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn unwrap_takes_the_short_way_round() {
        let mut keys = rot(&[21.086, 340.927, 24.719]);
        unwrap_rotate_keys(&mut keys);
        let v = values(&keys);
        assert!((v[0] - 21.086).abs() < 1e-3);
        assert!((v[1] - (-19.073)).abs() < 1e-3, "{v:?}");
        assert!((v[2] - 24.719).abs() < 1e-3, "{v:?}");
    }

    #[test]
    fn unwrap_maps_an_exact_half_turn_to_minus_180() {
        let mut keys = rot(&[0.0, 180.0]);
        unwrap_rotate_keys(&mut keys);
        assert_eq!(values(&keys), vec![0.0, -180.0]);
    }

    #[test]
    fn unwrap_crosses_the_seam_the_other_way() {
        let mut keys = rot(&[170.0, -170.0]);
        unwrap_rotate_keys(&mut keys);
        assert_eq!(values(&keys), vec![170.0, 190.0]);
    }

    #[test]
    fn unwrap_accumulates_across_many_keys() {
        let mut keys = rot(&[0.0, 350.0, 340.0, 10.0]);
        unwrap_rotate_keys(&mut keys);
        assert_eq!(values(&keys), vec![0.0, -10.0, -20.0, 10.0]);
    }

    #[test]
    fn unwrap_keeps_an_exact_minus_180_step() {
        let mut keys = rot(&[180.0, 0.0]);
        unwrap_rotate_keys(&mut keys);
        assert_eq!(values(&keys), vec![180.0, 0.0]);
        let mut keys = rot(&[0.0, -180.0]);
        unwrap_rotate_keys(&mut keys);
        assert_eq!(values(&keys), vec![0.0, -180.0]);
    }

    #[test]
    fn unwrap_leaves_keys_that_never_wrap_bit_identical() {
        let input = [-27.163141, 12.5, 89.9, -45.123456, 100.0001];
        let mut keys = rot(&input);
        unwrap_rotate_keys(&mut keys);
        assert_eq!(values(&keys), input.to_vec());
    }

    #[test]
    fn unwrap_accumulates_whole_turns() {
        let mut keys = rot(&[0.0, 120.0, 240.0, 0.0]);
        unwrap_rotate_keys(&mut keys);
        assert_eq!(values(&keys), vec![0.0, 120.0, 240.0, 360.0]);
    }

    #[test]
    fn unwrap_survives_a_non_finite_key() {
        let mut keys = rot(&[10.0, f32::NAN, 350.0, 10.0]);
        unwrap_rotate_keys(&mut keys);
        let v = values(&keys);
        assert_eq!(v[0], 10.0);
        assert!(v[1].is_nan());
        // Restarts at the first finite key after the bad one.
        assert_eq!(v[2], 350.0);
        assert_eq!(v[3], 370.0);
        let mut keys = rot(&[10.0, f32::INFINITY, 5.0]);
        unwrap_rotate_keys(&mut keys);
        assert_eq!(values(&keys), vec![10.0, f32::INFINITY, 5.0]);
    }

    #[test]
    fn unwrap_leaves_short_lists_alone() {
        let mut none: Vec<ScalarKey> = vec![];
        unwrap_rotate_keys(&mut none);
        assert!(none.is_empty());
        let mut one = rot(&[400.0]);
        unwrap_rotate_keys(&mut one);
        assert_eq!(values(&one), vec![400.0]);
    }

    fn mesh(name: &str, path: &str, link: Option<LinkedMesh>) -> Attachment {
        Attachment {
            name: name.into(),
            kind: AttachmentKind::Mesh(MeshAttachment {
                path: path.into(),
                region: None,
                uvs: if link.is_some() { vec![] } else { vec![Vec2::ZERO, Vec2::ONE] },
                triangles: if link.is_some() { vec![] } else { vec![0, 1, 0] },
                vertices: VertexData::Rigid(if link.is_some() {
                    vec![]
                } else {
                    vec![Vec2::new(1.0, 2.0), Vec2::new(3.0, 4.0)]
                }),
                hull_length: if link.is_some() { 0 } else { 2 },
                edges: vec![],
                size: Vec2::ZERO,
                color: Rgba::WHITE,
                linked_to: link,
                sequence: None,
            }),
        }
    }

    fn ir_with_link(link: LinkedMesh) -> SpineIr {
        let mut ir = SpineIr {
            bones: vec![a2d_core::ir::spine::Bone::new("root", None)],
            slots: vec![Slot::new("body", BoneId(0))],
            skins: vec![Skin::new("default"), Skin::new("blue")],
            attachments: vec![mesh("body", "body", None), mesh("body-blue", "body_blue", Some(link))],
            ..Default::default()
        };
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(0) });
        ir.skins[1].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(1) });
        ir
    }

    fn geometry(ir: &SpineIr, id: AttachmentId) -> (usize, usize, usize) {
        match &ir.attachment(id).unwrap().kind {
            AttachmentKind::Mesh(m) => (m.uvs.len(), m.triangles.len(), m.vertices.vertex_count()),
            other => panic!("expected a mesh, got {other:?}"),
        }
    }

    #[test]
    fn a_linked_mesh_inherits_its_parents_geometry() {
        let link =
            LinkedMesh { skin: None, slot: SlotId(0), parent: "body".into(), inherit_timelines: true, resolved: None };
        let mut ir = ir_with_link(link);
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();

        assert_eq!(geometry(&ir, AttachmentId(1)), (2, 3, 2));
        match &ir.attachment(AttachmentId(1)).unwrap().kind {
            AttachmentKind::Mesh(m) => {
                assert_eq!(m.linked_to.as_ref().unwrap().resolved, Some(AttachmentId(0)));
                // Its own path is kept; only geometry is inherited.
                assert_eq!(m.path, "body_blue");
            }
            other => panic!("expected a mesh, got {other:?}"),
        }
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn a_linked_mesh_can_name_the_skin_holding_its_parent() {
        let link = LinkedMesh {
            skin: Some("default".into()),
            slot: SlotId(0),
            parent: "body".into(),
            inherit_timelines: true,
            resolved: None,
        };
        let mut ir = ir_with_link(link);
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert_eq!(geometry(&ir, AttachmentId(1)), (2, 3, 2));
    }

    #[test]
    fn an_unresolvable_linked_mesh_is_reported_rather_than_fatal() {
        let link = LinkedMesh {
            skin: None,
            slot: SlotId(0),
            parent: "nonexistent".into(),
            inherit_timelines: true,
            resolved: None,
        };
        let mut ir = ir_with_link(link);
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert_eq!(geometry(&ir, AttachmentId(1)), (0, 0, 0));
        assert!(report.to_string().contains("linked mesh parent"), "{report}");
    }

    #[test]
    fn a_linked_mesh_naming_an_unknown_skin_is_reported() {
        let link = LinkedMesh {
            skin: Some("ghost".into()),
            slot: SlotId(0),
            parent: "body".into(),
            inherit_timelines: true,
            resolved: None,
        };
        let mut ir = ir_with_link(link);
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert!(report.to_string().contains("linked mesh parent"), "{report}");
    }

    #[test]
    fn resolution_is_idempotent() {
        let link =
            LinkedMesh { skin: None, slot: SlotId(0), parent: "body".into(), inherit_timelines: true, resolved: None };
        let mut ir = ir_with_link(link);
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        let snapshot = ir.clone();
        finish(&mut ir, &mut report).unwrap();
        assert_eq!(ir, snapshot);
    }

    fn atlas_with(names: &[&str]) -> Atlas {
        let mut atlas = Atlas {
            pages: vec![AtlasPage { size: Some((64, 64)), ..AtlasPage::new("p.png") }],
            regions: names
                .iter()
                .map(|n| AtlasRegion {
                    name: (*n).into(),
                    page: AtlasPageId(0),
                    xy: (0, 0),
                    size: (8, 8),
                    rotate_deg: 0,
                    offset: (0, 0),
                    original_size: (8, 8),
                    index: -1,
                    splits: None,
                    pads: None,
                })
                .collect(),
        };
        atlas.sort_regions();
        atlas
    }

    #[test]
    fn attachments_bind_to_their_atlas_region() {
        let mut ir = SpineIr {
            attachments: vec![Attachment {
                name: "head".into(),
                kind: AttachmentKind::Region(RegionAttachment {
                    path: "head".into(),
                    region: None,
                    position: Vec2::ZERO,
                    rotation: 0.0,
                    scale: Vec2::ONE,
                    size: Vec2::ZERO,
                    color: Rgba::WHITE,
                    sequence: None,
                }),
            }],
            atlas: atlas_with(&["head", "torso"]),
            ..Default::default()
        };
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert!(ir.attachments[0].kind.region().is_some());
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn a_missing_atlas_region_is_reported_and_leaves_the_binding_empty() {
        let mut ir = SpineIr {
            attachments: vec![mesh("body", "not_in_atlas", None)],
            atlas: atlas_with(&["head"]),
            ..Default::default()
        };
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert!(ir.attachments[0].kind.region().is_none());
        assert!(report.to_string().contains("not_in_atlas"), "{report}");
    }

    #[test]
    fn region_resolution_is_skipped_when_no_atlas_was_supplied() {
        let mut ir = SpineIr { attachments: vec![mesh("body", "body", None)], ..Default::default() };
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        // No atlas means no claim either way, so nothing is reported.
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn a_self_referential_linked_mesh_is_reported_rather_than_looping() {
        let mut ir = SpineIr {
            slots: vec![Slot::new("body", BoneId(0))],
            skins: vec![Skin::new("default")],
            attachments: vec![mesh(
                "body",
                "body",
                Some(LinkedMesh {
                    skin: None,
                    slot: SlotId(0),
                    parent: "body".into(),
                    inherit_timelines: true,
                    resolved: None,
                }),
            )],
            ..Default::default()
        };
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(0) });
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert!(report.to_string().contains("self-reference"), "{report}");
    }

    #[test]
    fn skin_lookup_by_id_still_works_after_normalisation() {
        let link =
            LinkedMesh { skin: None, slot: SlotId(0), parent: "body".into(), inherit_timelines: true, resolved: None };
        let mut ir = ir_with_link(link);
        let mut report = LoadReport::new();
        finish(&mut ir, &mut report).unwrap();
        assert_eq!(ir.resolve_attachment(SkinId(1), SlotId(0), "body"), Some(AttachmentId(1)));
    }

    /// One weighted parent of `each` copied values, and `links` linked to it.
    fn many_links(links: usize, each: usize, edges: usize) -> SpineIr {
        let link =
            LinkedMesh { skin: None, slot: SlotId(0), parent: "body".into(), inherit_timelines: true, resolved: None };
        let mut ir = ir_with_link(link);
        if let AttachmentKind::Mesh(m) = &mut ir.attachments[0].kind {
            let pull = VertexInfluence { bone: BoneId(0), position: Vec2::ZERO, weight: 1.0 };
            m.vertices = VertexData::Weighted(WeightedVertices { offsets: vec![0, 1, 3], influences: vec![pull; 3] });
            m.edges = vec![0; edges];
            // 2 UVs, 2 vertices, 3 influences and 2 edges make up the rest.
            m.triangles = vec![0; each - 9];
        }
        let linked = ir.attachments[1].clone();
        ir.attachments.extend(std::iter::repeat_with(|| linked.clone()).take(links - 1));
        ir
    }

    #[test]
    fn linked_copies_past_the_limit_are_refused() {
        // Sixteen copies of a sixteenth of the limit each.
        let each = MAX_LINKED_COPY / 16;
        finish(&mut many_links(16, each, 2), &mut LoadReport::new()).unwrap();
        let err = finish(&mut many_links(16, each, 3), &mut LoadReport::new()).unwrap_err().to_string();
        assert!(err.contains("linked meshes copy"), "{err}");
    }
}
