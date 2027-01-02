//! The generic Spine importer: asset discovery and package reconstruction.
//!
//! Importers do discovery and reconstruction only (spec §9). This one contains
//! no game-specific knowledge; the per-game importers wrap it with their own
//! naming rules and layout expectations.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use a2d_core::ir::spine::SpineIr;
use a2d_core::{DecodeError, Degradation, LoadReport};
use a2d_pack::{Package, TextureFile};

use crate::detect::{classify, AssetKind};

/// Extensions that are stripped when grouping files into one character.
///
/// Spec §9.2 asks for `.skel.bytes` → `.skel` and `.atlas.txt` → `.atlas`
/// normalisation; stripping repeatedly generalises that to any stacking of
/// these suffixes without hard-coding each combination.
const STRIPPABLE: [&str; 9] = ["bytes", "txt", "skel", "atlas", "json", "png", "webp", "jpg", "jpeg"];

/// Reduces a file name to the character name it belongs to.
///
/// `hero.skel.bytes`, `hero.atlas.txt` and `hero.png` all reduce to `hero`.
pub fn normalize_asset_stem(file_name: &str) -> String {
    let mut stem = file_name;
    // Two rounds is enough for every stacked suffix real exports produce, and
    // bounding it stops `a.png.png.png` from eroding the whole name.
    for _ in 0..2 {
        let Some((head, ext)) = stem.rsplit_once('.') else { break };
        if head.is_empty() || !STRIPPABLE.contains(&ext.to_ascii_lowercase().as_str()) {
            break;
        }
        stem = head;
    }
    stem.to_string()
}

/// One character's source files, already identified by content.
#[derive(Debug, Clone)]
pub struct SpineSourceSet {
    /// Character name, from the normalised stem.
    pub name: String,
    pub skeleton: PathBuf,
    pub skeleton_version: String,
    pub atlas: Option<PathBuf>,
    /// Texture pages the atlas names, paired with the file that supplies them.
    /// A page with no file present is `None` and reported by `validate`.
    pub textures: Vec<(String, Option<PathBuf>)>,
}

/// Finds every Spine character reachable from `path`.
///
/// `path` may be a directory or a single file.
///
/// A directory is scanned whole: every file is classified by content, atlases
/// are paired to skeletons by stem, and a lone atlas is used for a skeleton that
/// has none of its name.
///
/// A named file means "this character, in this directory", and pairing then
/// works from file names alone. Only the files sharing the named file's
/// normalised stem are read, and the atlases it is a variant of ([`is_variant`]);
/// once each, and classified by content, so the named file must still be a
/// skeleton, or have one of its stem beside it. A named skeleton is taken even
/// where another of its stem sits beside it: the editor can export both a
/// `.json` and a `.skel`. Nothing else in the folder is opened, so there is no
/// lone-atlas fallback: with no atlas of a fitting name, the atlas is reported
/// missing. Point at the directory for the fallback.
pub fn discover(path: &Path) -> Result<Vec<SpineSourceSet>, DecodeError> {
    let (dir, named) = if path.is_dir() {
        (path.to_path_buf(), None)
    } else {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| DecodeError::corrupt(format!("{} has no usable file name", path.display())))?;
        (dir, Some((name, normalize_asset_stem(name))))
    };

    let files = scan_dir(&dir)?;
    // A named file pairs by stem alone, from file names, so a lone image in a
    // folder of tens of thousands of assets is answered at once and a neighbour
    // of an unrelated name is never opened.
    let fits = |name: &str, stem: &str| {
        let other = normalize_asset_stem(name);
        other == stem || (is_variant(stem, &other) && name.to_ascii_lowercase().contains(".atlas"))
    };
    let candidates: Vec<&(PathBuf, String)> = match &named {
        Some((_, stem)) => files.iter().filter(|(_, name)| fits(name, stem)).collect(),
        None => files.iter().collect(),
    };

    let mut skeletons: Vec<(String, PathBuf, String)> = Vec::new();
    let mut atlases: BTreeMap<String, PathBuf> = BTreeMap::new();

    for (file_path, name) in candidates {
        let Ok(bytes) = std::fs::read(file_path) else { continue };
        match classify(&bytes) {
            AssetKind::SpineSkeleton { version, .. } => {
                skeletons.push((normalize_asset_stem(name), file_path.clone(), version));
            }
            AssetKind::SpineAtlas => {
                atlases.insert(normalize_asset_stem(name), file_path.clone());
            }
            _ => {}
        }
    }

    if let Some((name, stem)) = &named {
        skeletons.retain(|(s, _, _)| s == stem);
        let is_named = |p: &Path| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name));
        if skeletons.iter().any(|(_, p, _)| is_named(p)) {
            skeletons.retain(|(_, p, _)| is_named(p));
        }
        if skeletons.is_empty() {
            return Err(DecodeError::MissingSkeleton(format!(
                "{} is not a Spine skeleton and no skeleton named {stem:?} sits beside it",
                path.display()
            )));
        }
    }
    if skeletons.is_empty() {
        return Err(DecodeError::MissingSkeleton(format!("no Spine skeleton found in {}", dir.display())));
    }

    let mut out = Vec::with_capacity(skeletons.len());
    for (stem, skeleton, version) in skeletons {
        let atlas = pair_atlas(&stem, &atlases)?;
        let textures = match &atlas {
            None => Vec::new(),
            Some(atlas_path) => texture_pages(atlas_path, &dir, &files)?,
        };
        out.push(SpineSourceSet { name: stem, skeleton, skeleton_version: version, atlas, textures });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// True when `stem` is `base` with a suffix after a hyphen, as in `hero-pro`.
/// The editor's own examples export several skeletons so, over one `hero.atlas`.
fn is_variant(stem: &str, base: &str) -> bool {
    stem.strip_prefix(base).is_some_and(|rest| rest.starts_with('-'))
}

/// Chooses the atlas for a skeleton.
///
/// An exact stem match wins, then the longest stem the skeleton's is a variant
/// of ([`is_variant`]). Failing that, a directory holding exactly one atlas is
/// unambiguous enough to use. Two or more candidates is an error, not a coin
/// flip (spec §15).
pub(crate) fn pair_atlas<T: Clone>(stem: &str, atlases: &BTreeMap<String, T>) -> Result<Option<T>, DecodeError> {
    let base = || atlases.iter().filter(|(k, _)| is_variant(stem, k)).max_by_key(|(k, _)| k.len()).map(|(_, v)| v);
    if let Some(found) = atlases.get(stem).or_else(base) {
        return Ok(Some(found.clone()));
    }
    match atlases.len() {
        0 => Ok(None),
        1 => Ok(atlases.values().next().cloned()),
        _ => Err(DecodeError::Ambiguous { candidates: atlases.keys().map(|k| format!("{k}.atlas")).collect() }),
    }
}

/// Resolves each page the atlas names to a file on disk.
fn texture_pages(
    atlas_path: &Path,
    dir: &Path,
    files: &[(PathBuf, String)],
) -> Result<Vec<(String, Option<PathBuf>)>, DecodeError> {
    let text = std::fs::read_to_string(atlas_path).map_err(|e| DecodeError::io(atlas_path.display().to_string(), e))?;
    let (atlas, _) = a2d_spine::parse_atlas(&text)?;

    Ok(atlas
        .pages
        .iter()
        .map(|page| {
            // An atlas may come from anyone, so its names must not lead elsewhere.
            if let Ok(direct) = crate::cubism_files::inside(dir, &page.name) {
                return (page.name.clone(), Some(direct));
            }
            // Exports do occasionally disagree with the atlas about case, or
            // append a suffix such as `.png.bytes`.
            let wanted = normalize_asset_stem(&page.name).to_ascii_lowercase();
            let found = files.iter().find(|(path, name)| {
                normalize_asset_stem(name).to_ascii_lowercase() == wanted
                    && std::fs::read(path).map(|b| matches!(classify(&b), AssetKind::Texture(_))).unwrap_or(false)
            });
            (page.name.clone(), found.map(|(path, _)| path.clone()))
        })
        .collect())
}

fn scan_dir(dir: &Path) -> Result<Vec<(PathBuf, String)>, DecodeError> {
    let entries = std::fs::read_dir(dir).map_err(|e| DecodeError::io(dir.display().to_string(), e))?;
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        // The directory entry already knows its type; a stat per file made a folder
        // of tens of thousands of assets take seconds to list.
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        out.push((path.clone(), name.to_string()));
    }
    // Sorted so discovery is deterministic regardless of filesystem order.
    out.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(out)
}

/// Decodes a discovered character into a package.
pub fn import(set: &SpineSourceSet, source_game: &str) -> Result<(Package, LoadReport), DecodeError> {
    let mut report = LoadReport::new();
    let ir = decode_ir(set, &mut report)?;

    let mut package = Package::from_spine(ir, &set.name);
    package.manifest.source_game = source_game.to_string();

    for (page, path) in &set.textures {
        match path {
            Some(path) => {
                let bytes = std::fs::read(path).map_err(|e| DecodeError::io(path.display().to_string(), e))?;
                package.textures.push(TextureFile { file: page.clone(), bytes });
            }
            None => report.warn(Degradation::MissingReference { kind: "texture page".into(), name: page.clone() }),
        }
    }

    record_report(&mut package, report.warnings());
    Ok((package, report))
}

/// Copies degradations into the manifest, sorted by what they mean for the
/// package: a [`Degradation::Info`] (the package plays as the source would;
/// nothing dropped or approximated) goes to `import_notes`, and every other
/// variant, [`Degradation::Note`] included, goes to `import_warnings` and fails
/// `validate`.
///
/// Information is opt-in: a `Note` may describe real data loss, and many
/// degradations leave no trace in the IR, so `validate` could not find them
/// again. Keeping the two apart is what lets it fail on losses while letting
/// the informational entries pass.
pub(crate) fn record_report<'a>(package: &mut Package, degradations: impl IntoIterator<Item = &'a Degradation>) {
    let mut warnings = Vec::new();
    let mut notes = Vec::new();
    for degradation in degradations {
        match degradation {
            Degradation::Info(_) => notes.push(degradation.to_string()),
            _ => warnings.push(degradation.to_string()),
        }
    }
    package.manifest.import_warnings = warnings;
    package.manifest.import_notes = notes;
}

/// Decodes just the IR, without reading texture bytes. Used by `inspect`.
pub fn decode_ir(set: &SpineSourceSet, report: &mut LoadReport) -> Result<SpineIr, DecodeError> {
    let atlas = match &set.atlas {
        None => {
            report.warn(Degradation::MissingReference { kind: "atlas".into(), name: format!("{}.atlas", set.name) });
            a2d_core::ir::atlas::Atlas::default()
        }
        Some(path) => {
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            if normalize_asset_stem(&file) != set.name {
                report.info(format!("no atlas is named {:?}; using {file:?}", set.name));
            }
            let text = std::fs::read_to_string(path).map_err(|e| DecodeError::io(path.display().to_string(), e))?;
            let (mut atlas, atlas_report) = a2d_spine::parse_atlas(&text)?;
            report.absorb(atlas_report);
            fill_missing_page_sizes(&mut atlas, set, report);
            atlas
        }
    };

    let bytes = std::fs::read(&set.skeleton).map_err(|e| DecodeError::io(set.skeleton.display().to_string(), e))?;
    let (ir, _) = a2d_spine::decode_skeleton(&bytes, atlas, report)?;
    Ok(ir)
}

/// Fills in page sizes that the atlas omitted, by reading the image header.
///
/// UV computation needs the page size, and older atlas dialects leave it out.
fn fill_missing_page_sizes(atlas: &mut a2d_core::ir::atlas::Atlas, set: &SpineSourceSet, report: &mut LoadReport) {
    for page in &mut atlas.pages {
        if page.size.is_some() {
            continue;
        }
        let path = set.textures.iter().find(|(name, _)| *name == page.name).and_then(|(_, p)| p.as_ref());
        let size = path.and_then(|p| std::fs::read(p).ok()).and_then(|bytes| png_size(&bytes));
        match size {
            Some(size) => page.size = Some(size),
            None => report.warn(Degradation::MissingReference {
                kind: "page size (atlas omitted it and the image could not be measured)".into(),
                name: page.name.clone(),
            }),
        }
    }
}

/// Reads width and height from a PNG's `IHDR` chunk.
///
/// Only PNG is handled: it is what every target export uses, and pulling in a
/// full image decoder here would put decoding in the wrong layer.
pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != PNG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (width > 0 && height > 0).then_some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_report_keeps_only_information_as_a_note() {
        let mut report = LoadReport::new();
        report.info("how it was reconstructed");
        report.note("a note, which may be a loss");
        report.warn(Degradation::MissingReference { kind: "texture page".into(), name: "hero.png".into() });
        report.warn(Degradation::UnsupportedConstraint { name: "reach".into(), kind: "ik".into() });
        report.warn(Degradation::ClampedValue { context: "motion".into(), field: "f".into(), detail: "d".into() });
        let mut package = Package::from_spine(SpineIr::default(), "hero");
        record_report(&mut package, report.warnings());
        assert_eq!(package.manifest.import_notes, vec!["how it was reconstructed".to_string()]);
        assert_eq!(
            package.manifest.import_warnings,
            vec![
                "a note, which may be a loss".to_string(),
                "missing texture page: hero.png".to_string(),
                "ik constraint \"reach\" unsupported".to_string(),
                "clamped f in motion: d".to_string(),
            ]
        );
    }

    #[test]
    fn compound_suffixes_normalise_to_the_character_name() {
        assert_eq!(normalize_asset_stem("hero.skel.bytes"), "hero");
        assert_eq!(normalize_asset_stem("hero.atlas.txt"), "hero");
        assert_eq!(normalize_asset_stem("hero.json.txt"), "hero");
        assert_eq!(normalize_asset_stem("hero.png"), "hero");
        assert_eq!(normalize_asset_stem("hero.skel"), "hero");
        assert_eq!(normalize_asset_stem("hero.atlas"), "hero");
    }

    #[test]
    fn normalisation_is_case_insensitive_about_the_extension() {
        assert_eq!(normalize_asset_stem("hero.SKEL.BYTES"), "hero");
        assert_eq!(normalize_asset_stem("hero.PNG"), "hero");
    }

    #[test]
    fn unknown_extensions_are_left_alone() {
        assert_eq!(normalize_asset_stem("hero.moc3"), "hero.moc3");
        assert_eq!(normalize_asset_stem("hero"), "hero");
        assert_eq!(normalize_asset_stem("hero.v2.skel"), "hero.v2");
    }

    #[test]
    fn a_dotfile_is_not_eroded_to_nothing() {
        assert_eq!(normalize_asset_stem(".png"), ".png");
    }

    #[test]
    fn stripping_is_bounded() {
        // Three stacked suffixes strip only two, which keeps the name non-empty.
        assert_eq!(normalize_asset_stem("a.png.png.png"), "a.png");
    }

    #[test]
    fn png_dimensions_are_read_from_the_header() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1024u32.to_be_bytes());
        png.extend_from_slice(&2048u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        assert_eq!(png_size(&png), Some((1024, 2048)));
    }

    #[test]
    fn a_non_png_has_no_readable_size() {
        assert_eq!(png_size(b"not a png at all, really not"), None);
        assert_eq!(png_size(&[]), None);
    }

    #[test]
    fn a_zero_sized_png_header_is_rejected() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        assert_eq!(png_size(&png), None);
    }

    fn atlases(names: &[&str]) -> BTreeMap<String, PathBuf> {
        names.iter().map(|n| ((*n).to_string(), PathBuf::from(format!("{n}.atlas")))).collect()
    }

    #[test]
    fn an_exact_stem_match_wins() {
        let found = pair_atlas("hero", &atlases(&["hero", "villain"])).unwrap();
        assert_eq!(found, Some(PathBuf::from("hero.atlas")));
    }

    #[test]
    fn a_variant_takes_the_atlas_of_the_longest_stem_it_builds_on() {
        let all = atlases(&["hero", "hero-run", "heron"]);
        for (stem, atlas) in [("hero-pro", "hero"), ("hero-run-pro", "hero-run"), ("hero-run", "hero-run")] {
            assert_eq!(pair_atlas(stem, &all).unwrap(), Some(PathBuf::from(format!("{atlas}.atlas"))), "{stem}");
        }
        assert!(pair_atlas("heroes", &all).is_err(), "a longer word is another name");
    }

    #[test]
    fn a_lone_atlas_is_used_even_without_a_stem_match() {
        let found = pair_atlas("skeleton", &atlases(&["hero"])).unwrap();
        assert_eq!(found, Some(PathBuf::from("hero.atlas")));
    }

    #[test]
    fn two_candidate_atlases_are_ambiguous_rather_than_guessed() {
        let err = pair_atlas("skeleton", &atlases(&["hero", "villain"])).unwrap_err();
        assert!(matches!(err, DecodeError::Ambiguous { .. }), "{err}");
        assert!(err.to_string().contains("hero.atlas"), "{err}");
        assert!(err.to_string().contains("villain.atlas"), "{err}");
    }

    #[test]
    fn no_atlas_at_all_is_not_an_error_here() {
        // The missing atlas is reported during decode, so a skeleton-only
        // directory can still be inspected.
        assert_eq!(pair_atlas("hero", &atlases(&[])).unwrap(), None);
    }

    mod named_file {
        use super::*;
        use crate::test_fixtures::{atlas_text, SKELETON_JSON};

        fn dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("a2d-named-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            dir
        }

        #[test]
        fn a_file_named_without_its_folder_is_looked_for_in_the_current_one() {
            // Tests run in the crate's folder, which holds this file and no skeleton.
            let err = discover(Path::new("Cargo.toml")).unwrap_err();
            assert!(matches!(err, DecodeError::MissingSkeleton(_)), "{err}");
        }

        #[test]
        fn a_named_non_skeleton_is_a_missing_skeleton() {
            let dir = dir("image");
            std::fs::write(dir.join("hero.png"), b"\x89PNG\r\n\x1a\nxxxx").expect("png");
            std::fs::write(dir.join("other.json"), SKELETON_JSON).expect("other skeleton");
            let err = discover(&dir.join("hero.png")).unwrap_err();
            assert!(matches!(err, DecodeError::MissingSkeleton(_)), "{err}");
            assert!(err.to_string().contains("no skeleton named"), "{err}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn an_atlas_page_is_only_taken_from_inside_the_folder() {
            let dir = dir("outside");
            let model = dir.join("model");
            std::fs::create_dir_all(model.join("images")).expect("dir");
            std::fs::write(model.join("hero.json"), SKELETON_JSON).expect("skeleton");
            for file in [dir.join("outside.png"), model.join("images/page.png")] {
                std::fs::write(file, b"\x89PNG\r\n\x1a\nxxxx").expect("png");
            }
            let absolute = dir.join("outside.png").display().to_string();
            for (page, found) in [("images/page.png", true), ("../outside.png", false), (absolute.as_str(), false)] {
                std::fs::write(model.join("hero.atlas"), atlas_text(page)).expect("atlas");
                let sets = discover(&model).expect("discover");
                assert_eq!(sets[0].textures.len(), 1);
                assert_eq!(sets[0].textures[0].1.is_some(), found, "{page}: {:?}", sets[0].textures);
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_named_skeleton_pairs_with_its_atlas_and_never_reads_the_rest() {
            let dir = dir("pair");
            std::fs::write(dir.join("hero.json"), SKELETON_JSON).expect("skeleton");
            std::fs::write(dir.join("hero.atlas"), atlas_text("hero.png")).expect("atlas");
            // Neighbours of another name, one of them not even text.
            std::fs::write(dir.join("zzz.json"), b"{ this is not valid").expect("garbage");
            std::fs::write(dir.join("zzz.atlas"), SKELETON_JSON).expect("misnamed");
            let sets = discover(&dir.join("hero.json")).expect("discover");
            assert_eq!(sets.len(), 1);
            assert_eq!(sets[0].name, "hero");
            assert!(sets[0].atlas.as_ref().is_some_and(|a| a.ends_with("hero.atlas")));
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// The layout of the editor's own examples.
        #[test]
        fn a_named_skeleton_is_taken_from_an_export_of_several() {
            let dir = dir("export");
            for skeleton in ["hero-ess.json", "hero-ess.skel", "hero-pro.json", "hero-pro.skel"] {
                std::fs::write(dir.join(skeleton), SKELETON_JSON).expect("skeleton");
            }
            for atlas in ["hero.atlas", "hero-run.atlas"] {
                std::fs::write(dir.join(atlas), atlas_text("hero.png")).expect("atlas");
            }
            for name in ["hero-pro.json", "hero-pro.skel", "hero-ess.skel"] {
                let sets = discover(&dir.join(name)).expect("discover");
                assert_eq!(sets.len(), 1, "{name}");
                assert!(sets[0].skeleton.ends_with(name), "{name}: {:?}", sets[0].skeleton);
                assert!(
                    sets[0].atlas.as_ref().is_some_and(|a| a.ends_with("hero.atlas")),
                    "{name}: {:?}",
                    sets[0].atlas
                );
                let mut report = LoadReport::new();
                decode_ir(&sets[0], &mut report).expect("decode");
                assert!(report.to_string().contains("; using \"hero.atlas\""), "{name}: {report}");
            }
            // The image does not say which of its two skeletons is meant.
            std::fs::write(dir.join("hero-pro.png"), b"\x89PNG\r\n\x1a\nxxxx").expect("png");
            assert_eq!(discover(&dir.join("hero-pro.png")).expect("discover").len(), 2);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_named_skeleton_has_no_lone_atlas_fallback_but_its_directory_does() {
            let dir = dir("lone");
            std::fs::write(dir.join("hero.json"), SKELETON_JSON).expect("skeleton");
            std::fs::write(dir.join("sheet.atlas"), atlas_text("sheet.png")).expect("atlas");
            let named = discover(&dir.join("hero.json")).expect("named");
            assert!(named[0].atlas.is_none(), "reported missing rather than found by scanning the folder");
            let whole = discover(&dir).expect("directory");
            assert!(whole[0].atlas.as_ref().is_some_and(|a| a.ends_with("sheet.atlas")));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_named_atlas_finds_its_skeleton() {
            let dir = dir("atlas");
            std::fs::write(dir.join("hero.json"), SKELETON_JSON).expect("skeleton");
            std::fs::write(dir.join("hero.atlas"), atlas_text("hero.png")).expect("atlas");
            let sets = discover(&dir.join("hero.atlas")).expect("discover");
            assert_eq!(sets[0].name, "hero");
            assert!(sets[0].skeleton.ends_with("hero.json"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
