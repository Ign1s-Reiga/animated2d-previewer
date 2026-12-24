//! `cubism_files`: a loose Cubism folder, as the editor exports it.
//!
//! A `.model3.json` names the `.moc3`, the texture pages, the motions and the
//! physics rig. Only what it names is read, and every path in it is untrusted:
//! it must stay inside the folder of the `.model3.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use a2d_core::ir::cubism::{HitArea, HitPrecision, Motion, Physics};
use a2d_core::{DecodeError, Degradation, LoadReport};
use a2d_cubism::model3::{Model3, MotionRef};
use a2d_pack::manifest::TextureEntry;
use a2d_pack::package::TextureFile;
use a2d_pack::Package;

use crate::cubism::{decode_moc, dedupe_names, motion_stem, record_warnings};
use crate::detect::{classify, AssetKind};
use crate::games::Importer;

const MODEL3_SUFFIX: &str = ".model3.json";
/// Files that only a Cubism export holds, by name.
const SIDECARS: [&str; 6] = [".moc3", ".motion3.json", ".physics3.json", ".cdi3.json", ".pose3.json", ".exp3.json"];

/// What an import found.
#[derive(Debug, Clone)]
pub struct CubismFiles {
    pub package: Package,
    /// The `.model3.json` that was read.
    pub model3: PathBuf,
    /// One per texture page, in `model3` order.
    pub pages: Vec<CubismFilesPage>,
}

/// One texture page as the `model3` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CubismFilesPage {
    pub source: String,
    /// `None` when the page is missing or unreadable.
    pub size: Option<(u32, u32)>,
}

fn refused(message: String) -> DecodeError {
    DecodeError::Reconstruction { game: Importer::CubismFiles.as_str().into(), message }
}

/// The names of the files directly in `dir`, sorted. Names only: a folder may
/// hold thousands.
fn file_names(dir: &Path) -> Result<Vec<String>, DecodeError> {
    let entries = std::fs::read_dir(dir).map_err(|e| DecodeError::io(dir.display().to_string(), e))?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    Ok(names)
}

/// The `model3` candidates among `names`, confirmed by content. Unrecognised
/// content stays a candidate, so that import says what is wrong with it.
fn model3_files<'a>(dir: &Path, names: &'a [String]) -> Vec<&'a String> {
    names
        .iter()
        .filter(|n| n.to_ascii_lowercase().ends_with(MODEL3_SUFFIX))
        .filter(|n| {
            std::fs::read(dir.join(n))
                .map_or(true, |b| matches!(classify(&b), AssetKind::CubismJson("model3.json") | AssetKind::Unknown))
        })
        .collect()
}

/// Whether a named file is Cubism's: a `model3`, or one of the files one lists.
pub(crate) fn claims_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_lowercase();
    if SIDECARS.iter().chain([&MODEL3_SUFFIX]).any(|s| name.ends_with(s)) {
        return true;
    }
    // A renamed file: only these two could be one, so nothing else is read.
    name.ends_with(".json") && std::fs::read(path).is_ok_and(|b| matches!(classify(&b), AssetKind::CubismJson(_)))
}

/// Whether a folder is a Cubism one: it holds a `model3`, or Cubism files and
/// no Spine ones (import then says what is missing). A `model3` beside a Spine
/// skeleton is ambiguous.
pub(crate) fn claims_dir(dir: &Path) -> Result<bool, DecodeError> {
    // An unreadable path is for the other guesses to fall through on.
    let Ok(names) = file_names(dir) else { return Ok(false) };
    let has_model3 = !model3_files(dir, &names).is_empty();
    let has_sidecar = names.iter().any(|n| SIDECARS.iter().any(|s| n.to_ascii_lowercase().ends_with(s)));
    if !has_model3 && !has_sidecar {
        return Ok(false);
    }
    match spine_importer(dir, &names) {
        None => Ok(true),
        Some(spine) if has_model3 => Err(DecodeError::Ambiguous {
            candidates: vec![Importer::CubismFiles.as_str().into(), spine.as_str().into()],
        }),
        Some(_) => Ok(false),
    }
}

/// The importer for the Spine files in a folder, if it holds any.
fn spine_importer(dir: &Path, names: &[String]) -> Option<Importer> {
    let lower: Vec<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
    if lower.iter().any(|n| n.ends_with(".skel.bytes") || n.ends_with(".atlas.txt")) {
        return Some(Importer::SpineBytes);
    }
    if lower.iter().any(|n| n.ends_with(".skel") || n.ends_with(".atlas")) {
        return Some(Importer::Generic);
    }
    // shortcut: a skeleton under a plain `.json`/`.txt`/`.bytes` name is looked
    // for in the first 256 such files only, so that guessing stays cheap.
    names
        .iter()
        .zip(&lower)
        .filter(|(_, n)| {
            (n.ends_with(".json") && !n.ends_with("3.json")) || n.ends_with(".txt") || n.ends_with(".bytes")
        })
        .take(256)
        .any(|(name, _)| std::fs::read(dir.join(name)).is_ok_and(|b| classify(&b).is_spine_skeleton()))
        .then_some(Importer::Generic)
}

/// Finds the `model3` that `path` means.
fn locate(path: &Path) -> Result<PathBuf, DecodeError> {
    let meta = std::fs::metadata(path).map_err(|e| DecodeError::io(path.display().to_string(), e))?;
    if !meta.is_dir() {
        let bytes = std::fs::read(path).map_err(|e| DecodeError::io(path.display().to_string(), e))?;
        return match classify(&bytes) {
            kind @ (AssetKind::CubismMoc3 { .. }
            | AssetKind::CubismJson(
                "motion3.json" | "physics3.json" | "cdi3.json" | "pose3.json" | "exp3.json",
            )) => Err(refused(format!(
                "expected a .model3.json, but {} is a {}; name the .model3.json that lists it, or its folder",
                path.display(),
                kind.label()
            ))),
            _ => Ok(path.to_path_buf()),
        };
    }
    let names = file_names(path)?;
    match model3_files(path, &names)[..] {
        [one] => Ok(path.join(one)),
        [] => {
            let found: Vec<String> = SIDECARS
                .iter()
                .filter_map(|s| {
                    let n = names.iter().filter(|n| n.to_ascii_lowercase().ends_with(s)).count();
                    (n > 0).then(|| format!("{n} {s}"))
                })
                .collect();
            let found = if found.is_empty() { "no Cubism files".to_string() } else { found.join(", ") };
            Err(refused(format!(
                "expected a *{MODEL3_SUFFIX} directly in {}, found none (it holds {found})",
                path.display()
            )))
        }
        ref several => Err(DecodeError::Ambiguous { candidates: several.iter().map(|n| (*n).clone()).collect() }),
    }
}

/// The file a `model3` path names, refused unless it stays inside `dir`.
fn inside(dir: &Path, relative: &str) -> Result<PathBuf, String> {
    let parts: Vec<&str> = relative.split(['/', '\\']).filter(|p| *p != ".").collect();
    // An empty part is a leading separator (absolute) or a doubled one; a colon
    // is a drive letter or a stream.
    if parts.is_empty() || parts.iter().any(|p| p.is_empty() || *p == ".." || p.contains(':')) {
        return Err("refused: not a plain path inside the model's folder".into());
    }
    let joined = parts.iter().fold(dir.to_path_buf(), |path, part| path.join(part));
    // Resolved, so a link or a device name cannot lead out either.
    let (Ok(real), Ok(root)) = (joined.canonicalize(), dir.canonicalize()) else { return Err("missing".into()) };
    if !real.starts_with(&root) {
        return Err("refused: it leads outside the model's folder".into());
    }
    if !real.is_file() {
        return Err("missing".into());
    }
    Ok(real)
}

/// Reports why a listed file was not read.
fn not_read(report: &mut LoadReport, kind: &str, file: &str, why: &str) {
    if why == "missing" {
        report.warn(Degradation::MissingReference { kind: kind.into(), name: file.into() });
    } else {
        report.note(format!("{kind} {file:?} {why}"));
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("was not read: {e}"))
}

/// Imports the model that `path` (a folder or its `.model3.json`) holds.
pub fn import_cubism_files(path: &Path, report: &mut LoadReport) -> Result<CubismFiles, DecodeError> {
    let model3 = locate(path)?;
    let dir = model3.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let text = std::fs::read_to_string(&model3).map_err(|e| DecodeError::io(model3.display().to_string(), e))?;
    let listed = a2d_cubism::model3::parse(&text, report)?;

    let moc_refused = |why: &str| refused(format!("the MOC3 {:?} that the model3 names is {why}", listed.moc));
    let moc = inside(dir, &listed.moc).map_err(|why| moc_refused(&why))?;
    let bytes = std::fs::read(&moc).map_err(|e| DecodeError::io(moc.display().to_string(), e))?;
    let (mut model, source_format) = decode_moc(&bytes, report)?;

    model.hit_areas = hit_areas(&listed, &model.drawable_ids, report);
    model.motions = motions(dir, &listed.motions, report);
    let physics = listed.physics.as_deref().and_then(|file| physics(dir, file, report));

    let file_name = model3.file_name().and_then(|n| n.to_str()).unwrap_or("model");
    let name = match file_name.len().checked_sub(MODEL3_SUFFIX.len()) {
        Some(at) if at > 0 && file_name.to_ascii_lowercase().ends_with(MODEL3_SUFFIX) => &file_name[..at],
        _ => file_name.rsplit_once('.').map_or(file_name, |(stem, _)| stem),
    };
    let mut package =
        crate::cubism::package(model, physics, name.to_string(), source_format, Importer::CubismFiles, report);

    let mut pages = Vec::with_capacity(listed.textures.len());
    for (index, source) in listed.textures.iter().enumerate() {
        // Named by place, so the name is safe and unique whatever the source's.
        let file = format!("texture_{index:02}.png");
        let read = inside(dir, source).and_then(|path| {
            let bytes = std::fs::read(path).map_err(|e| format!("was not read: {e}"))?;
            let size = crate::png::check_png(&bytes).map_err(|e| format!("was not stored: {e}"))?;
            Ok((bytes, size))
        });
        let size = match read {
            Ok((bytes, size)) => {
                package.textures.push(TextureFile { file: file.clone(), bytes });
                Some(size)
            }
            Err(why) => {
                not_read(report, "texture page", source, &why);
                None
            }
        };
        // A page that could not be had keeps its slot: drawables index pages.
        package.manifest.textures.push(TextureEntry {
            file,
            size: size.map(|(w, h)| [w, h]),
            premultiplied_alpha: false,
        });
        pages.push(CubismFilesPage { source: source.clone(), size });
    }
    if pages.is_empty() {
        report.warn(Degradation::MissingReference { kind: "texture".into(), name: "any texture page".into() });
    }

    record_warnings(&mut package, report);
    Ok(CubismFiles { package, model3, pages })
}

fn hit_areas(listed: &Model3, drawable_ids: &[String], report: &mut LoadReport) -> Vec<HitArea> {
    let mut areas = Vec::new();
    for area in &listed.hit_areas {
        match drawable_ids.iter().position(|id| *id == area.drawable_id) {
            // The SDK's own hit test uses the drawable's bounding box.
            Some(index) => areas.push(HitArea {
                name: area.name.clone(),
                drawable: index as u32,
                precision: HitPrecision::BoundingBox,
            }),
            None => report.warn(Degradation::MissingReference {
                kind: "hit area drawable".into(),
                name: format!("{} (hit area {:?}); the area is not applied", area.drawable_id, area.name),
            }),
        }
    }
    areas
}

/// The listed motions, sorted by name and made unique as the bundle path does.
fn motions(dir: &Path, listed: &[MotionRef], report: &mut LoadReport) -> Vec<Motion> {
    // Keyed by the resolved file, so one listed twice (or spelled two ways) is
    // one motion.
    let mut files: BTreeMap<PathBuf, &MotionRef> = BTreeMap::new();
    for entry in listed {
        match inside(dir, &entry.file) {
            Ok(path) => {
                let first = *files.entry(path).or_insert(entry);
                if (first.fade_in, first.fade_out) != (entry.fade_in, entry.fade_out) {
                    report.note(format!(
                        "motion file {:?} is listed twice with different fades; the first entry's are used",
                        entry.file
                    ));
                }
            }
            Err(why) => not_read(report, "motion file", &entry.file, &why),
        }
    }
    let mut files: Vec<(String, PathBuf, &MotionRef)> =
        files.into_iter().map(|(path, entry)| (motion_stem(&entry.file, ""), path, entry)).collect();
    files.sort_by(|a, b| (&a.0, &a.2.file).cmp(&(&b.0, &b.2.file)));

    let mut motions = Vec::new();
    for (name, path, entry) in files {
        match read_text(&path).map(|text| a2d_cubism::motion3::parse(&text, &name, report)) {
            Ok(Ok(mut motion)) => {
                motion.fade_in = entry.fade_in.unwrap_or(motion.fade_in);
                motion.fade_out = entry.fade_out.unwrap_or(motion.fade_out);
                motions.push(motion);
            }
            Ok(Err(e)) => report.note(format!("motion {name:?} was not recovered: {e}")),
            Err(why) => not_read(report, "motion file", &entry.file, &why),
        }
    }
    // Only motions that decoded take a name.
    let mut names: Vec<String> = motions.iter().map(|m| m.name.clone()).collect();
    dedupe_names(&mut names, report);
    for (motion, name) in motions.iter_mut().zip(names) {
        motion.name = name;
    }
    motions.sort_by(|a, b| a.name.cmp(&b.name));
    motions
}

fn physics(dir: &Path, file: &str, report: &mut LoadReport) -> Option<Physics> {
    let text = match inside(dir, file).and_then(|path| read_text(&path)) {
        Ok(text) => text,
        Err(why) => {
            not_read(report, "physics file", file, &why);
            return None;
        }
    };
    a2d_cubism::physics3::parse(&text, report).unwrap_or_else(|e| {
        report.note(format!("physics file {file:?} was not recovered: {e}"));
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::{guess_importer, Importer};
    use a2d_cubism::moc3::testing::Builder;

    const PHYSICS: &str = r#"{"Version":3,"Meta":{"EffectiveForces":{"Gravity":{"X":0,"Y":-1},"Wind":{"X":0,"Y":0}}},
        "PhysicsSettings":[{"Id":"S","Input":[{"Source":{"Target":"Parameter","Id":"ParamAngleX"},"Weight":100,"Type":"X","Reflect":false}],
        "Output":[{"Destination":{"Target":"Parameter","Id":"ParamEyeLOpen"},"VertexIndex":1,"Scale":1,"Weight":100,"Type":"Angle","Reflect":false}],
        "Vertices":[{"Mobility":1,"Delay":1,"Acceleration":1,"Radius":0},{"Mobility":1,"Delay":1,"Acceleration":1,"Radius":3}],
        "Normalization":{"Position":{"Minimum":-10,"Default":0,"Maximum":10},"Angle":{"Minimum":-10,"Default":0,"Maximum":10}}}]}"#;

    const MOTION: &str = r#"{"Version":3,"Meta":{"Duration":2,"FadeInTime":0.5,"FadeOutTime":0.5},
        "Curves":[{"Target":"Parameter","Id":"ParamAngleX","Segments":[0,0,0,2,10]}]}"#;

    /// Two pages; `idle` listed twice; `b/tap` and `a/tap` sharing a stem.
    const MODEL3: &str = r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Textures":["t/second.png","t/first.png"],
        "Physics":"m.physics3.json","Motions":{
          "a":[{"File":"motions/idle.motion3.json","FadeInTime":0.25}],
          "b":[{"File":"./motions\\idle.motion3.json","FadeInTime":0.25},{"File":"b/tap.motion3.json","FadeOutTime":0}],
          "c":[{"File":"a/tap.motion3.json"}]}},
        "HitAreas":[{"Id":"ArtMesh2","Name":"Head"},{"Id":"Nowhere","Name":"Tail"}]}"#;

    struct Folder(PathBuf);

    impl Folder {
        fn new(tag: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("a2d-cubism-files-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            Folder(dir)
        }

        fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(&path, bytes).expect("write");
            path
        }

        fn remove(&self, name: &str) {
            std::fs::remove_file(self.0.join(name)).expect("remove");
        }

        /// A complete model, named `hero`.
        fn complete(tag: &str) -> Folder {
            let f = Folder::new(tag);
            f.write("hero.model3.json", MODEL3);
            f.write("m.moc3", Builder::new().drawables(2).build());
            f.write("m.physics3.json", PHYSICS);
            f.write("t/second.png", png(2));
            f.write("t/first.png", png(1));
            for motion in ["motions/idle", "b/tap", "a/tap"] {
                f.write(&format!("{motion}.motion3.json"), MOTION);
            }
            f
        }

        fn import(&self) -> (CubismFiles, String) {
            let mut report = LoadReport::new();
            let found = import_cubism_files(&self.0, &mut report).expect("imports");
            (found, report.to_string())
        }

        fn error(&self) -> String {
            import_cubism_files(&self.0, &mut LoadReport::new()).unwrap_err().to_string()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn png(width: u32) -> Vec<u8> {
        crate::png::encode_png(width, 1, &vec![128; width as usize * 4], "t").expect("png")
    }

    #[test]
    fn a_folder_becomes_a_package_and_reads_back() {
        let folder = Folder::complete("whole");
        let (found, report) = folder.import();
        let package = found.package;
        assert_eq!(package.manifest.source_game, "cubism_files");
        assert_eq!(package.manifest.source_format, "cubism-moc3-v2");
        assert_eq!(package.manifest.display_name, "hero");
        assert_eq!(package.manifest.default_animation.as_deref(), Some("idle"));

        // Page order is the model3's, not the file names'; bytes are unchanged.
        let pages: Vec<_> = package.manifest.textures.iter().map(|t| (t.file.as_str(), t.size)).collect();
        assert_eq!(pages, [("texture_00.png", Some([2, 1])), ("texture_01.png", Some([1, 1]))]);
        assert!(package.manifest.textures.iter().all(|t| !t.premultiplied_alpha));
        assert_eq!(package.textures.iter().map(|t| t.bytes.clone()).collect::<Vec<_>>(), [png(2), png(1)]);

        let ir = package.model.as_cubism().expect("cubism");
        let motions: Vec<_> = ir.motions.iter().map(|m| (m.name.as_str(), m.fade_in, m.fade_out)).collect();
        // `a/tap` sorts before `b/tap`, so it keeps the bare name.
        assert_eq!(motions, [("idle", 0.25, 0.5), ("tap", 0.5, 0.5), ("tap_2", 0.5, 0.0)]);
        assert!(report.contains("two motions are named \"tap\""), "{report}");
        assert_eq!(ir.hit_areas, [HitArea { name: "Head".into(), drawable: 1, precision: HitPrecision::BoundingBox }]);
        assert!(report.contains("Nowhere (hit area \"Tail\")"), "{report}");
        assert_eq!(ir.physics.as_ref().map(|p| p.groups.len()), Some(1));

        let out = folder.0.join("out.a2dpack");
        package.write_to(&out).expect("writes");
        let back = Package::read_from(&out).expect("reads");
        assert_eq!((&back.manifest, &back.textures), (&package.manifest, &package.textures));
        assert_eq!(back.model.as_cubism(), Some(ir));

        // The model3 itself means the same as its folder.
        let named = import_cubism_files(&folder.0.join("hero.model3.json"), &mut LoadReport::new()).expect("file");
        assert_eq!(named.package.manifest, package.manifest);
    }

    #[test]
    fn a_bad_page_keeps_its_slot_and_is_reported() {
        let folder = Folder::complete("pages");
        for (bytes, wanted) in [
            (None, "missing texture page: t/second.png"),
            (Some(b"\xff\xd8\xff\xe0 a jpeg".to_vec()), "was not stored: not a readable PNG"),
            (Some(png(2)[..40].to_vec()), "was not stored: not a readable PNG"),
        ] {
            match bytes {
                Some(bytes) => drop(folder.write("t/second.png", bytes)),
                None => folder.remove("t/second.png"),
            }
            let (found, report) = folder.import();
            assert!(report.contains(wanted), "{wanted}: {report}");
            let sizes: Vec<_> = found.package.manifest.textures.iter().map(|t| t.size).collect();
            assert_eq!(sizes, [None, Some([1, 1])]);
            let files: Vec<_> = found.package.textures.iter().map(|t| t.file.as_str()).collect();
            assert_eq!(files, ["texture_01.png"]);
            assert!(found.package.manifest.import_warnings.iter().any(|w| w.contains("second.png")));
        }
    }

    #[test]
    fn a_missing_or_broken_motion_or_physics_file_leaves_the_rest() {
        let folder = Folder::complete("parts");
        folder.remove("b/tap.motion3.json");
        folder.write("a/tap.motion3.json", "{ broken");
        folder.remove("m.physics3.json");
        let (found, report) = folder.import();
        for wanted in [
            "missing motion file: b/tap.motion3.json",
            "motion \"tap\" was not recovered",
            "missing physics file: m.physics3.json",
        ] {
            assert!(report.contains(wanted), "{wanted}: {report}");
        }
        let ir = found.package.model.as_cubism().expect("cubism");
        assert_eq!(ir.motions.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["idle"]);
        assert!(ir.physics.is_none());

        folder.write("m.physics3.json", "{ broken");
        let (found, report) = folder.import();
        assert!(report.contains("physics file \"m.physics3.json\" was not recovered"), "{report}");
        assert!(found.package.model.as_cubism().expect("cubism").physics.is_none());
    }

    #[test]
    fn a_missing_or_broken_moc_is_an_error() {
        let folder = Folder::complete("moc");
        folder.write("m.moc3", b"not a moc");
        assert!(folder.error().contains("corrupt asset"), "{}", folder.error());
        folder.remove("m.moc3");
        assert!(folder.error().contains("\"m.moc3\" that the model3 names is missing"), "{}", folder.error());
    }

    #[test]
    fn paths_that_leave_the_folder_are_refused() {
        let folder = Folder::new("outside");
        let inner = folder.0.join("inner");
        // Real files outside the model's folder, so only the refusal keeps them out.
        folder.write("secret.moc3", Builder::new().build());
        folder.write("secret.png", png(1));
        folder.write("inner/m.moc3", Builder::new().build());
        let absolute = folder.0.join("secret.png").display().to_string().replace('\\', "/");
        for path in
            ["../secret.png", "..\\\\secret.png", "a/../../secret.png", &absolute, "/secret.png", "C:secret.png"]
        {
            let model3 = format!(
                r#"{{"Version":3,"FileReferences":{{"Moc":"m.moc3","Textures":["{path}"],"Physics":"{path}",
                    "Motions":{{"a":[{{"File":"{path}"}}]}}}}}}"#
            );
            folder.write("inner/hero.model3.json", model3);
            let mut report = LoadReport::new();
            let found = import_cubism_files(&inner, &mut report).expect("imports");
            let report = report.to_string();
            assert!(found.package.textures.is_empty(), "{path}");
            for kind in ["texture page", "physics file", "motion file"] {
                let line = report.lines().find(|l| l.contains(kind));
                assert!(line.is_some_and(|l| l.contains("refused")), "{path} {kind}: {report}");
            }
        }
        folder.write("inner/hero.model3.json", r#"{"Version":3,"FileReferences":{"Moc":"../secret.moc3"}}"#);
        let err = import_cubism_files(&inner, &mut LoadReport::new()).unwrap_err().to_string();
        assert!(err.contains("refused"), "{err}");
    }

    #[test]
    fn a_folder_or_a_model3_is_guessed_by_content() {
        let folder = Folder::complete("guess");
        let guess = |p: &Path| guess_importer(p).expect("guess");
        assert_eq!(guess(&folder.0), Importer::CubismFiles);
        assert_eq!(guess(&folder.0.join("hero.model3.json")), Importer::CubismFiles);
        assert_eq!(guess(&folder.write("renamed.json", MODEL3)), Importer::CubismFiles);

        // A `.model3.json` name on something else is not a second model.
        folder.write("fake.model3.json", MOTION);
        assert_eq!(folder.import().0.model3, folder.0.join("hero.model3.json"));
    }

    #[test]
    fn two_models_or_a_spine_skeleton_beside_one_are_ambiguous() {
        let folder = Folder::complete("two");
        folder.write("other.model3.json", MODEL3);
        let err = folder.error();
        assert!(err.contains("ambiguous") && err.contains("hero.model3.json, other.model3.json"), "{err}");
        folder.remove("other.model3.json");

        for (name, bytes, spine) in
            [("s.json", crate::test_fixtures::SKELETON_JSON, "generic"), ("s.atlas.txt", "x", "spine_bytes")]
        {
            folder.write(name, bytes);
            let err = guess_importer(&folder.0).unwrap_err().to_string();
            assert!(err.ends_with(&format!("candidates: cubism_files, {spine}")), "{err}");
            folder.remove(name);
        }
    }

    #[test]
    fn cubism_files_without_a_model3_say_what_is_missing() {
        let folder = Folder::new("bare");
        let moc = folder.write("m.moc3", Builder::new().build());
        let motion = folder.write("idle.motion3.json", MOTION);
        assert_eq!(guess_importer(&folder.0).expect("guess"), Importer::CubismFiles);
        let err = folder.error();
        assert!(err.contains("expected a *.model3.json") && err.contains("1 .moc3, 1 .motion3.json"), "{err}");
        for file in [moc, motion] {
            assert_eq!(guess_importer(&file).expect("guess"), Importer::CubismFiles);
            let err = import_cubism_files(&file, &mut LoadReport::new()).unwrap_err().to_string();
            assert!(err.contains("expected a .model3.json"), "{err}");
        }

        // Stray Cubism files do not take a Spine folder over.
        folder.write("s.json", crate::test_fixtures::SKELETON_JSON);
        assert_eq!(guess_importer(&folder.0).expect("guess"), Importer::Generic);
    }
}
