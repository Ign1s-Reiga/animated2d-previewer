//! Real Spine exports play the same from `.skel` and from `.json`.
//!
//! The editor can write a skeleton in both formats. A field that the binary
//! decoder reads from the wrong place shows as two characters that move
//! differently. A mistake that both decoders or the runtime make does not show.
//!
//! Gated on `A2D_FIXTURE_SPINE_EXAMPLES`, a folder that is searched for `.skel`
//! files with a `.json` and an `.atlas` beside them. The official example projects
//! of the editor are such a folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use a2d_core::{AnimatedModel, LoadReport, PlayOptions, RenderList, RenderMesh};
use a2d_runtime::GenericSpineModel;

/// In units of the rigs, which are some hundred high. The text form rounds its
/// numbers, which adds up along a chain of bones and shows most where a 3.8
/// curve, stated with three decimals, starts steeply (5.6 at worst).
const TOLERANCE: f32 = 8.0;

fn skeletons(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("the folder should be readable") {
        let path = entry.expect("the entry should be readable").path();
        if path.is_dir() {
            skeletons(&path, out);
        } else if path.extension().is_some_and(|e| e == "skel")
            && path.with_extension("json").is_file()
            && atlas_beside(&path).is_some()
        {
            out.push(path);
        }
    }
}

/// The atlas with the longest name that the skeleton's name starts with, or else any.
fn atlas_beside(path: &Path) -> Option<PathBuf> {
    let files = std::fs::read_dir(path.parent()?).ok()?.flatten().map(|e| e.path());
    let stem = |p: &Path| p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    files.filter(|p| p.extension().is_some_and(|e| e == "atlas")).max_by_key(|p| {
        if stem(path).starts_with(&stem(p)) {
            stem(p).len()
        } else {
            0
        }
    })
}

/// The model, and how many of its skins hold something: the editor leaves empty
/// ones out of the binary.
fn load(path: &Path) -> (GenericSpineModel, usize) {
    let atlas = std::fs::read_to_string(atlas_beside(path).unwrap()).unwrap();
    let (atlas, _) = a2d_spine::parse_atlas(&atlas).unwrap();
    let mut report = LoadReport::new();
    let (ir, _) = a2d_spine::decode_skeleton(&std::fs::read(path).unwrap(), atlas, &mut report)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let skins = ir.skins.iter().filter(|s| !s.entries.is_empty()).count();
    (GenericSpineModel::load(Arc::new(ir), "rig"), skins)
}

#[test]
#[ignore = "needs real assets; set A2D_FIXTURE_SPINE_EXAMPLES to a directory"]
fn a_skel_and_the_json_beside_it_play_the_same() {
    let Ok(root) = std::env::var("A2D_FIXTURE_SPINE_EXAMPLES") else { return };
    let mut paths = Vec::new();
    skeletons(Path::new(&root), &mut paths);
    assert!(!paths.is_empty(), "no .skel with a .json beside it in {root}");

    let (mut frames, mut worst) = (0, 0.0f32);
    for path in &paths {
        let ((mut skel, skel_skins), (mut json, json_skins)) = (load(path), load(&path.with_extension("json")));
        let skins = skel.expressions().to_vec();
        let counts = [(skel.animations().len(), skel_skins), (json.animations().len(), json_skins)];
        assert!(skel_skins > 0 && counts[0] == counts[1], "{}: {counts:?}", path.display());
        let mut drawn = 0;
        let animations = skel.animations().to_vec();
        // Every skin: some rigs draw nothing in their default one.
        for (animation, skin) in animations.iter().flat_map(|a| skins.iter().map(move |s| (a, s))) {
            let context = format!("{}, {}, {}", path.display(), animation.name, skin.name);
            // Played, not scrubbed to, so that physics takes part.
            for model in [&mut skel, &mut json] {
                model.set_expression(&skin.name).expect(&context);
                model.play_animation(&animation.name, PlayOptions::looping()).expect(&context);
                model.update(Duration::ZERO).unwrap();
            }
            for frame in 0..180 {
                // No multiple of a frame, so that no sample lands on a key,
                // where the rounded time of the text form would decide.
                let step = Duration::from_micros(16_213);
                let [a, b] = [&mut skel, &mut json].map(|model| {
                    model.update(step).unwrap();
                    let mut list = RenderList::new();
                    model.emit(&mut list);
                    list
                });
                assert_eq!(a.meshes().len(), b.meshes().len(), "{context}, frame {frame}: number of meshes");
                assert_eq!(a.masks().len(), b.masks().len(), "{context}, frame {frame}: number of clips");
                let clips = a.masks().iter().zip(b.masks()).map(|(x, y)| (&x.vertices, &y.vertices));
                let mut shapes: Vec<_> = clips.collect();
                for (x, y) in a.meshes().iter().zip(b.meshes()) {
                    // Two of the official pairs differ in the curves of parts nobody sees.
                    if x.color.a == 0.0 && y.color.a == 0.0 {
                        continue;
                    }
                    let fixed = |m: &RenderMesh| (m.texture, m.blend_mode, m.clipping_mask, m.indices.clone());
                    assert_eq!(fixed(x), fixed(y), "{context}, frame {frame}");
                    let tint = |m: &RenderMesh| {
                        let dark = m.dark_color.unwrap_or_default();
                        [m.color.r, m.color.g, m.color.b, m.color.a, dark.r, dark.g, dark.b]
                    };
                    let off = tint(x).iter().zip(tint(y)).map(|(p, q)| (p - q).abs()).fold(0.0, f32::max);
                    assert!(off < 0.02, "{context}, frame {frame}: {:?} against {:?}", tint(x), tint(y));
                    for (p, q) in x.uvs.iter().zip(&y.uvs) {
                        assert!((*p - *q).length() < 1e-3, "{context}, frame {frame}: texture at {p:?} against {q:?}");
                    }
                    shapes.push((&x.vertices, &y.vertices));
                    drawn += 1;
                }
                for (x, y) in shapes {
                    assert_eq!(x.len(), y.len(), "{context}, frame {frame}: number of vertices");
                    for (p, q) in x.iter().zip(y) {
                        let apart = (*p - *q).length();
                        assert!(apart < TOLERANCE, "{context}, frame {frame}: {apart} units apart");
                        worst = worst.max(apart);
                    }
                }
                frames += 1;
            }
        }
        assert!(drawn > 0, "{}: nothing was drawn", path.display());
    }
    println!("{} skeletons, {frames} frames, at most {worst} units apart", paths.len());
}
