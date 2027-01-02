//! `cubism_files`: a loose Cubism folder, as the editor exports it.
//!
//! A `.model3.json` names the `.moc3`, the texture pages, the motions, the
//! physics rig and the pose. Only what it names is read, and every path in it is untrusted:
//! it must stay inside the folder of the `.model3.json`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use a2d_core::ir::cubism::{
    CubismIr, CurveKey, HitArea, HitPrecision, LookAxis, LookBlend, LookParameter, LookRig, Motion, MotionCurve,
    MotionHandover, Parameter, PartPose, Physics,
};
use a2d_core::{Aabb, AnimatedModel, DecodeError, Degradation, Handover, LoadReport, Vec2};
use a2d_cubism::model3::{Model3, MotionRef};
use a2d_cubism::{start_values, CubismEval, GenericCubismModel, Pose};
use a2d_pack::manifest::TextureEntry;
use a2d_pack::package::TextureFile;
use a2d_pack::Package;

use crate::cubism::{decode_moc, dedupe_names, motion_stem, record_warnings};
use crate::detect::{classify, AssetKind};
use crate::games::Importer;

const MODEL3_SUFFIX: &str = ".model3.json";
/// More pages than any model has; past it the list is not a model's.
const MAX_PAGES: usize = 256;
/// Files that only a Cubism export holds, by name.
const SIDECARS: [&str; 6] = [".moc3", ".motion3.json", ".physics3.json", ".cdi3.json", ".pose3.json", ".exp3.json"];

/// The standard parameters that turn a model toward a point, with the axis each
/// follows and its value when the point is half a canvas height away. These are
/// the numbers of the native sample. The eyes come first: see [`standard_look`].
const LOOK: [(&str, LookAxis, f32); 6] = [
    ("ParamEyeBallX", LookAxis::X, 1.0),
    ("ParamEyeBallY", LookAxis::Y, 1.0),
    ("ParamAngleX", LookAxis::X, 30.0),
    ("ParamAngleY", LookAxis::Y, 30.0),
    ("ParamBodyAngleX", LookAxis::X, 10.0),
    ("ParamAngleZ", LookAxis::Xy, -30.0),
];
/// Smoothing time of the look, in seconds: what every rig found in a Unity bundle states.
const LOOK_DAMPING: f32 = 0.15;
/// How the name of a drawable or a motion for a touch starts, in lower case.
const TOUCH: [&str; 3] = ["touch", "tap", "click"];
/// Seconds a touch motion blends into the resting one that follows it, and the
/// least any motion does. Our own choice: the files state no fade.
const WAY_MIX: f32 = 0.25;
/// A mark this many seconds before a motion's end, or later, is taken for the
/// moment it hands back to the resting one: half a second, and a frame for the
/// rounding of the times. One sooner than [`WAY_MIX`] after the start would leave
/// nothing to see of the motion, which then hands back at its end. In 271 real models 6,313 of 6,403 motions that are not
/// resting ones have their last mark exactly half a second before the end.
const LAST_HALF_SECOND: f32 = 0.52;
/// The name of the motion that plays under the others, in lower case. 228 of 271
/// real models have one.
const SCENERY: &str = "effect";
/// Seconds between two blinks, on average. This and the two below are the medians of
/// the 610 blinks in the `idle` motions of 257 real models.
const BLINK_EVERY: f32 = 4.0;
/// A blink: the seconds from its start, and how far open the eye is there.
const BLINK: [(f32, f32); 4] = [(0.0, 1.0), (0.15, 0.0), (0.2, 0.0), (0.4, 1.0)];
/// How far each blink is off the beat, in beats, so that the gaps differ as theirs do.
const OFF_BEAT: [f32; 4] = [-0.2, 0.15, -0.05, 0.2];
/// The share of the canvas above which what an eye moves is no eye. The largest part
/// a real one moves covers 3 %. In three of 271 real models a shutter over the whole
/// picture counts as an eye; it covers 59 % or more.
const NO_EYE: f32 = 0.1;
/// A value this close to a curve's first one, or to the resting one, is the same: motion files
/// round to three decimals, and one step of that up and one down is no movement.
const ROUNDING: f32 = 0.0025;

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
    /// `None` when the entry is not a path.
    pub source: Option<String>,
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
            let cubism = SIDECARS.iter().chain([&MODEL3_SUFFIX]).any(|s| n.ends_with(s));
            (n.ends_with(".json") && !cubism) || n.ends_with(".txt") || n.ends_with(".bytes")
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

/// Why a listed file was not used.
pub(crate) enum NotRead {
    Missing,
    /// What went wrong, worded to follow the file's name.
    Other(String),
}

impl std::fmt::Display for NotRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotRead::Missing => f.write_str("missing"),
            NotRead::Other(why) => f.write_str(why),
        }
    }
}

impl From<std::io::Error> for NotRead {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => NotRead::Missing,
            _ => NotRead::Other(format!("was not read: {e}")),
        }
    }
}

/// The file a `model3` or an atlas names, refused unless it stays inside `dir`.
pub(crate) fn inside(dir: &Path, relative: &str) -> Result<PathBuf, NotRead> {
    let parts: Vec<&str> = relative.split(['/', '\\']).filter(|p| *p != ".").collect();
    // An empty part is a leading separator (absolute) or a doubled one; a colon
    // is a drive letter or a stream.
    if parts.is_empty() || parts.iter().any(|p| p.is_empty() || *p == ".." || p.contains(':')) {
        return Err(NotRead::Other("refused: not a plain path inside the model's folder".into()));
    }
    let joined = parts.iter().fold(dir.to_path_buf(), |path, part| path.join(part));
    // Resolved, so a link or a device name cannot lead out either.
    let (real, root) = (joined.canonicalize()?, dir.canonicalize()?);
    if !real.starts_with(&root) {
        return Err(NotRead::Other("refused: it leads outside the model's folder".into()));
    }
    if !real.is_file() {
        return Err(NotRead::Other("is not a file".into()));
    }
    Ok(real)
}

/// Reports why a listed file was not read.
fn not_read(report: &mut LoadReport, kind: &str, file: &str, why: &NotRead) {
    match why {
        NotRead::Missing => report.warn(Degradation::MissingReference { kind: kind.into(), name: file.into() }),
        NotRead::Other(why) => report.note(format!("{kind} {file:?} {why}")),
    }
}

fn read_text(path: &Path) -> Result<String, NotRead> {
    Ok(std::fs::read_to_string(path)?)
}

/// Imports the model that `path` (a folder or its `.model3.json`) holds.
pub fn import_cubism_files(path: &Path, report: &mut LoadReport) -> Result<CubismFiles, DecodeError> {
    let model3 = locate(path)?;
    let dir = model3.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let text = std::fs::read_to_string(&model3).map_err(|e| DecodeError::io(model3.display().to_string(), e))?;
    let listed = a2d_cubism::model3::parse(&text, report)?;
    if listed.textures.len() > MAX_PAGES {
        return Err(refused(format!(
            "the model3 lists {} texture pages, above the {MAX_PAGES} limit",
            listed.textures.len()
        )));
    }

    let moc_refused = |why: NotRead| refused(format!("the MOC3 {:?} that the model3 names is {why}", listed.moc));
    let moc = inside(dir, &listed.moc).map_err(moc_refused)?;
    let bytes = std::fs::read(&moc).map_err(|e| DecodeError::io(moc.display().to_string(), e))?;
    let (mut model, source_format) = decode_moc(&bytes, report)?;
    // Before anything poses the model, so that a pose's hidden parts do not count.
    model.part_pose = listed.pose.as_deref().and_then(|file| part_pose(dir, file, &model.part_ids, report));

    model.hit_areas = hit_areas(&listed, &model.drawable_ids, report);
    let (eye_blink, missing): (Vec<String>, Vec<String>) =
        listed.eye_blink.iter().cloned().partition(|id| model.parameters.iter().any(|p| p.id == *id));
    if !missing.is_empty() {
        // No loss: the source has nothing to move there either.
        report.info(format!("the EyeBlink group names parameter(s) the MOC3 lacks: {missing:?}"));
    }
    let lip_sync = mouth_parameters(&listed.lip_sync, &model, report);
    let marks;
    (model.motions, marks, model.default_motion) = motions(dir, &listed.motions, &eye_blink, &lip_sync, report);
    if listed.hit_areas.is_empty() {
        model.hit_areas = named_hit_areas(&model.drawable_ids, &model.motions, report);
    }
    model.look = standard_look(&model, report);
    let physics = listed.physics.as_deref().and_then(|file| physics(dir, file, report));
    let ways = resting_ways(&model, physics.as_ref(), report);
    model.handovers = hand_backs(&model.motions, &marks, model.default_motion.as_deref(), ways, report);
    model.underlay = scenery(&mut model.motions, model.default_motion.as_deref(), &model.parameters, report);
    blinks(&mut model, &eye_blink, physics.as_ref(), report);

    let file_name = model3.file_name().and_then(|n| n.to_str()).unwrap_or("model");
    let name = match file_name.len().checked_sub(MODEL3_SUFFIX.len()) {
        Some(at) if at > 0 && file_name.to_ascii_lowercase().ends_with(MODEL3_SUFFIX) => &file_name[..at],
        _ => file_name.rsplit_once('.').map_or(file_name, |(stem, _)| stem),
    };
    let mut package =
        crate::cubism::package(model, physics, name.to_string(), source_format, Importer::CubismFiles, report);

    let mut pages = Vec::with_capacity(listed.textures.len());
    // An entry that is no path was reported when the model3 was read.
    let paths: Vec<_> = listed.textures.iter().map(|source| Some(inside(dir, source.as_deref()?))).collect();
    // Each resolved file is read and decoded once, however often it is listed.
    let files: Vec<_> = paths.iter().flatten().flatten().collect::<BTreeSet<_>>().into_iter().collect();
    let checked: HashMap<_, _> =
        files.iter().copied().zip(a2d_core::parallel_map(&files, |path| read_page(path))).collect();
    for (index, (source, path)) in listed.textures.into_iter().zip(&paths).enumerate() {
        // Named by place, so the name is safe and unique whatever the source's.
        let file = format!("texture_{index:02}.png");
        let size = source.as_deref().zip(path.as_ref()).and_then(|(source, path)| {
            match path.as_ref().and_then(|path| checked[path].as_ref()) {
                Ok((bytes, size)) => {
                    package.textures.push(TextureFile { file: file.clone(), bytes: bytes.clone() });
                    Some(*size)
                }
                Err(why) => {
                    // `validate` only knows the stored name, so say which page it is there.
                    not_read(report, "texture page", &format!("{source} ({file} in the package)"), why);
                    None
                }
            }
        });
        // A page that could not be had keeps its slot: drawables index pages.
        package.manifest.textures.push(TextureEntry {
            file,
            size: size.map(|(w, h)| [w, h]),
            premultiplied_alpha: false,
        });
        pages.push(CubismFilesPage { source, size });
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
            // The model3 states no precision. The bounding box is the choice
            // made here, as for a bundle's area that states none.
            Some(index) => {
                let matches = drawable_ids.iter().filter(|id| **id == area.drawable_id).count();
                if matches > 1 {
                    report.note(format!(
                        "{matches} drawables share the id {:?}; the hit area {:?} is bound to the first",
                        area.drawable_id, area.name
                    ));
                }
                areas.push(HitArea {
                    name: area.name.clone(),
                    drawable: index as u32,
                    precision: HitPrecision::BoundingBox,
                })
            }
            None => report.warn(Degradation::MissingReference {
                kind: "hit area drawable".into(),
                name: format!("{} (hit area {:?}); the area is not applied", area.drawable_id, area.name),
            }),
        }
    }
    areas
}

/// For a `model3` that lists no hit area: a drawable drawn for clicking is named
/// like the motion it plays. Once there is one, every other drawable with a
/// touch name is an area under its own id, because a model with areas reacts
/// nowhere else.
fn named_hit_areas(drawable_ids: &[String], motions: &[Motion], report: &mut LoadReport) -> Vec<HitArea> {
    let key =
        |name: &str| name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    // Exact names go in first, so that `touch_1_1` is not taken for `touch_11`.
    let mut names: HashMap<String, &String> = HashMap::new();
    for motion in motions {
        names.entry(motion.name.clone()).or_insert(&motion.name);
    }
    for motion in motions {
        names.entry(key(&motion.name)).or_insert(&motion.name);
    }
    let (mut areas, mut matched, mut unmatched) = (Vec::new(), Vec::new(), Vec::new());
    for (index, id) in drawable_ids.iter().enumerate() {
        let key = key(id);
        // The prefix keeps a visible mesh such as `Effect` from being the only clickable spot.
        if !TOUCH.iter().any(|word| key.starts_with(word)) {
            continue;
        }
        let motion = names.get(id).or_else(|| names.get(&key)).copied();
        match motion {
            Some(name) => matched.push(format!("{id:?} for {name:?}")),
            None => unmatched.push(format!("{id:?}")),
        }
        let name = motion.unwrap_or(id).clone();
        areas.push(HitArea { name, drawable: index as u32, precision: HitPrecision::BoundingBox });
    }
    if matched.is_empty() {
        return Vec::new();
    }
    let rest = match unmatched.is_empty() {
        true => String::new(),
        false => format!("; also clickable, with no motion of that name: {}", unmatched.join(", ")),
    };
    report.info(format!(
        "hit areas inferred from drawables named like a motion ({}): the model3 lists no usable one; \
         tested as bounding boxes{rest}",
        matched.join(", ")
    ));
    areas
}

/// A look-at rig over the [`LOOK`] parameters the model has. No file of a loose
/// folder states one: the source application sets it up in code. It rests at its
/// own centre, so it changes nothing until a host drives it.
///
/// The centre is the mean of the visible points that move with the first of them
/// to move any, in the default pose: the eyes, else the head. The native sample
/// measures from the middle of the canvas, which lies far from the face in a
/// full-body model.
fn standard_look(model: &CubismIr, report: &mut LoadReport) -> Option<LookRig> {
    let driven: Vec<_> =
        LOOK.iter().filter_map(|look| Some((model.parameters.iter().position(|p| p.id == look.0)?, look))).collect();
    if driven.is_empty() {
        return None;
    }
    let rest = start_values(model);
    let pose = model.pose(&rest);
    let middle_of_moved = |index: usize| {
        let posed = |value: f32| {
            let mut values = rest.clone();
            values[index] = value;
            model.pose(&values).drawables
        };
        let (low, high) = (posed(model.parameters[index].minimum), posed(model.parameters[index].maximum));
        let (mut x, mut y, mut count) = (0.0, 0.0, 0.0);
        for (drawable, points) in pose.drawables.iter().enumerate() {
            if pose.opacities[drawable] > 0.0 && !pose.unstable.contains(&drawable) {
                let ends = low[drawable].iter().zip(&high[drawable]);
                for (point, _) in points.iter().zip(ends).filter(|(_, (low, high))| low != high) {
                    (x, y, count) = (x + point.0, y + point.1, count + 1.0);
                }
            }
        }
        (count > 0.0).then_some((x / count, y / count, 0.0))
    };
    let half_height = model.canvas.size.1 / model.canvas.pixels_per_unit / 2.0;
    let rig = driven
        .iter()
        .find_map(|(index, _)| middle_of_moved(*index))
        .map(|center| LookRig {
            blend: LookBlend::Additive,
            damping: LOOK_DAMPING,
            rest_target: center,
            center,
            parameters: driven
                .iter()
                .map(|(_, (id, axis, reach))| LookParameter {
                    parameter: id.to_string(),
                    axis: *axis,
                    factor: if *axis == LookAxis::Xy { *reach } else { reach / half_height },
                })
                .collect(),
        })
        // A package refuses a rig with a number that is not finite.
        .filter(|rig| rig.problem(&model.parameters).is_none());
    let names = driven.iter().map(|(_, look)| look.0).collect::<Vec<_>>().join(", ");
    report.info(match rig {
        Some(_) => format!(
            "look-at rig inferred from the standard parameters {names}: the files state none; it moves nothing until \
             the viewer follows the cursor"
        ),
        None => format!("no look-at rig: the standard parameters {names} move nothing visible"),
    });
    rig
}

/// The `LipSync` ids that are parameters of the model, for the motions' mouth curves.
fn mouth_parameters(listed: &[String], model: &CubismIr, report: &mut LoadReport) -> Vec<String> {
    let (found, missing): (Vec<String>, Vec<String>) =
        listed.iter().cloned().partition(|id| model.parameters.iter().any(|p| p.id == *id));
    if !missing.is_empty() {
        report.note(format!(
            "the LipSync group names parameter(s) the MOC3 lacks, which take no mouth curve: {missing:?}"
        ));
    }
    found
}

/// A page's bytes, unchanged, and its size.
fn read_page(path: &Path) -> Result<(Vec<u8>, (u32, u32)), NotRead> {
    let bytes = std::fs::read(path)?;
    let size = crate::png::check_png(&bytes).map_err(|e| NotRead::Other(format!("was not stored: {e}")))?;
    Ok((bytes, size))
}

/// The listed motions, sorted and named as the bundle path does, and the one
/// to start on.
fn motions(
    dir: &Path,
    listed: &[MotionRef],
    eye_blink: &[String],
    lip_sync: &[String],
    report: &mut LoadReport,
) -> (Vec<Motion>, Vec<Option<f32>>, Option<String>) {
    // Keyed by the resolved file, so one listed twice (or spelled two ways) is
    // one motion.
    let mut files: BTreeMap<PathBuf, &MotionRef> = BTreeMap::new();
    // The files of the `Idle` group, in listed order.
    let mut idle = Vec::new();
    for entry in listed {
        match inside(dir, &entry.file) {
            Ok(path) => {
                if entry.group.eq_ignore_ascii_case("idle") {
                    idle.push(path.clone());
                }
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
    note_group_names(listed, report);

    // Sorted by stem, which decides who keeps a shared name. Names are final
    // before decoding, so that its notes use them; a broken file keeps its own.
    let mut files: Vec<(String, PathBuf, &MotionRef)> =
        files.into_iter().map(|(path, entry)| (motion_stem(&entry.file, ""), path, entry)).collect();
    files.sort_by(|a, b| (&a.0, &a.2.file).cmp(&(&b.0, &b.2.file)));
    let mut names: Vec<String> = files.iter().map(|f| f.0.clone()).collect();
    dedupe_names(&mut names, report);

    // Several at once: a virus scanner can take longer over opening a file than reading and
    // parsing it takes. Parsed one by one, so that the one report limits all notes.
    let texts = a2d_core::parallel_map(&files, |(_, path, _)| read_text(path));

    let (mut motions, mut hand_back) = (Vec::new(), Vec::new());
    let mut loaded: HashMap<PathBuf, String> = HashMap::new();
    for (((_, path, entry), name), text) in files.into_iter().zip(names).zip(texts) {
        match text.map(|text| a2d_cubism::motion3::parse(&text, &name, eye_blink, lip_sync, report)) {
            Ok(Ok((mut motion, marks))) => {
                let late = marks.into_iter().filter(|mark| *mark >= motion.duration - LAST_HALF_SECOND);
                let first = late.reduce(f32::min);
                hand_back.push(first.map(|m| if m < WAY_MIX { motion.duration } else { m.min(motion.duration) }));
                motion.fade_in = entry.fade_in.unwrap_or(motion.fade_in);
                motion.fade_out = entry.fade_out.unwrap_or(motion.fade_out);
                motions.push(motion);
                loaded.insert(path, name);
            }
            Ok(Err(e)) => report.note(format!("motion {name:?} ({:?}) was not recovered: {e}", entry.file)),
            Err(why) => not_read(report, "motion file", &entry.file, &why),
        }
    }
    // A group called `Idle` holding the resting motions is a convention of
    // Live2D's sample models, not part of the model3 format.
    let default = idle.iter().find_map(|path| loaded.get(path)).cloned();
    (motions, hand_back, default)
}

/// Whether a motion rests by its name: `idle`, `idle1`, `idle2`.
fn numbered_idle(motion: &Motion) -> bool {
    motion.name.to_ascii_lowercase().strip_prefix("idle").is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit()))
}

/// The motion the character rests in: the source's default, else `idle`.
fn resting_motion<'a>(motions: &'a [Motion], default: Option<&str>) -> Option<&'a Motion> {
    motions.iter().find(|m| default.map_or(m.name.eq_ignore_ascii_case("idle"), |name| m.name == name))
}

/// The touch motions that lead from one resting motion to another.
///
/// Some models have several resting motions, `idle`, `idle1`, `idle2`, each a
/// pose of its own, and touch motions that open on the pose of one and close on
/// the pose of another. No file of a loose folder says which leads where: the
/// source application knows it. So what shows at their ends is compared. A touch
/// motion starts in the resting motion whose first or last moment looks most like
/// its own first, and leads to the one whose first looks most like its last, or
/// back where it started when that shares nothing with any. Between equally near
/// ones the first by name is taken. What physics moves rests at its default, since
/// physics overwrites most of what the curves say of it.
fn resting_ways(model: &CubismIr, physics: Option<&Physics>, report: &mut LoadReport) -> Vec<MotionHandover> {
    let motions = &model.motions;
    let rests: Vec<&Motion> = motions.iter().filter(|m| numbered_idle(m)).collect();
    if rests.len() < 2 {
        return Vec::new();
    }
    let mut posed = model.clone();
    let simulated = simulated(physics);
    for motion in &mut posed.motions {
        // Played once, a motion ends on its last values; the gap would lead them back to its first.
        motion.loop_gap = 0.0;
        motion.curves.retain(|curve| !simulated.contains(curve.target.as_str()));
    }
    let mut player = GenericCubismModel::load(posed, "");
    let canvas = player.bounds();
    let mut seen = |motion: &Motion, time: f32| {
        // Fails for a name the model does not have, which none of these is.
        player.pose_at(&motion.name, time).map_or(Vec::new(), |()| in_sight(player.pose(), canvas))
    };
    let rest_views: Vec<(Sight, Sight)> = rests.iter().map(|m| (seen(m, 0.0), seen(m, m.duration))).collect();
    let reach = canvas.size().y * 0.1;
    let nearest = |apart: &dyn Fn(&(Sight, Sight)) -> f32| {
        let (apart, rest) =
            rest_views.iter().zip(&rests).map(|(v, r)| (apart(v), *r)).min_by(|a, b| a.0.total_cmp(&b.0))?;
        (apart < 1.0).then_some(rest)
    };
    let touches: Vec<&Motion> =
        motions.iter().filter(|m| TOUCH.iter().any(|word| m.name.to_ascii_lowercase().starts_with(word))).collect();
    let ways: Vec<MotionHandover> = touches
        .iter()
        .filter_map(|motion| {
            let (opens, closes) = (seen(motion, 0.0), seen(motion, motion.duration));
            // A resting motion may start or end on the pose that leads out of it.
            let start = nearest(&|(first, last)| unlike(first, &opens, reach).min(unlike(last, &opens, reach)))?;
            let end = nearest(&|(first, _)| unlike(first, &closes, reach)).unwrap_or(start);
            Some(MotionHandover {
                from: motion.name.clone(),
                handover: Handover {
                    animation: end.name.clone(),
                    at: motion.duration,
                    mix: WAY_MIX,
                    starts_in: Some(start.name.clone()),
                },
            })
        })
        .collect();
    if !ways.is_empty() {
        let on = ways.iter().filter(|w| w.handover.starts_in.as_ref() != Some(&w.handover.animation)).count();
        report.info(format!(
            "{} of {} touch motions are taken to start in the one of the {} resting motions that they open most like; \
             {on} of them are taken to lead to another, which they close most like: no file of the folder says so",
            ways.len(),
            touches.len(),
            rests.len()
        ));
    }
    ways
}

/// The parameters that physics writes over whatever a motion says.
fn simulated(physics: Option<&Physics>) -> BTreeSet<&str> {
    physics.iter().flat_map(|p| &p.groups).flat_map(|g| &g.outputs).map(|o| o.destination.as_str()).collect()
}

/// What shows in a pose: for each drawable on the canvas, the root of the area it
/// covers there, its opacity and its box.
type Sight = Vec<Option<(f32, f32, Aabb)>>;

fn in_sight(pose: &Pose, canvas: Aabb) -> Sight {
    let look = |(index, points): (usize, &Vec<(f32, f32)>)| {
        let mut bounds = Aabb::EMPTY;
        points.iter().for_each(|p| bounds.extend(Vec2::new(p.0, p.1)));
        let width = bounds.max.x.min(canvas.max.x) - bounds.min.x.max(canvas.min.x);
        let height = bounds.max.y.min(canvas.max.y) - bounds.min.y.max(canvas.min.y);
        let shows = width > 0.0 && height > 0.0 && !pose.unstable.contains(&index);
        shows.then(|| ((width * height).sqrt(), pose.opacities[index], bounds))
    };
    pose.drawables.iter().enumerate().map(look).collect()
}

/// How unlike two poses of a model look, from 0 to 1. A drawable counts by its
/// opacity and by the root of its area, so that a background does not outweigh the
/// figure before it. It is unlike by what it fades, wholly when only one pose shows
/// it, and by how far its box moves, wholly from `reach` on. Its points would tell
/// little more and take a second in a model with 50 resting motions.
fn unlike(a: &Sight, b: &Sight, reach: f32) -> f32 {
    let (mut all, mut apart) = (0.0, 0.0);
    for pair in a.iter().zip(b) {
        let (weight, shown, kept) = match pair {
            (Some((weight_a, opacity_a, a)), Some((weight_b, opacity_b, b))) => {
                let moved = ((a.min - b.min).length() + (a.max - b.max).length()) / 2.0;
                let kept = opacity_a.min(*opacity_b) * (1.0 - (moved / reach).min(1.0));
                (weight_a.max(*weight_b), opacity_a.max(*opacity_b), kept)
            }
            (Some((weight, opacity, _)), None) | (None, Some((weight, opacity, _))) => (*weight, *opacity, 0.0),
            (None, None) => continue,
        };
        all += weight * shown;
        apart += weight * (shown - kept);
    }
    // Two poses that show nothing do not say that they are the same.
    if all > 0.0 {
        apart / all
    } else {
        1.0
    }
}

/// Adds where the other motions hand back to the resting one, to the `ways` of
/// the touch motions, and when both do.
///
/// `marks` gives, for each motion, the first mark of its last half second, or the
/// motion's end where that comes too soon after its start. Nearly
/// every motion that is played once has one half a second before its end and no
/// resting motion has, so it is taken for the moment the source application leaves
/// the motion. What comes after it is often not meant to be seen whole: in some
/// models the last frame shows a cut to something else. So the crossfade starts at
/// the mark and ends with the motion. A motion without such a mark is left as it is,
/// and so is one that rests by its name; others of a model3's `Idle` group are not
/// told apart from motions that are played once.
fn hand_backs(
    motions: &[Motion],
    marks: &[Option<f32>],
    default: Option<&str>,
    mut ways: Vec<MotionHandover>,
    report: &mut LoadReport,
) -> Vec<MotionHandover> {
    let rest = resting_motion(motions, default).map(|m| m.name.as_str());
    let mut marked = 0;
    for (motion, mark) in motions.iter().zip(marks) {
        let Some(at) = *mark else { continue };
        let mix = (motion.duration - at).max(WAY_MIX);
        if let Some(way) = ways.iter_mut().find(|w| w.from == motion.name) {
            (way.handover.at, way.handover.mix) = (at, mix);
        } else {
            let once = !numbered_idle(motion) && !motion.name.eq_ignore_ascii_case(SCENERY);
            let Some(rest) = rest.filter(|rest| once && *rest != motion.name) else { continue };
            let handover = Handover { animation: rest.to_string(), at, mix, starts_in: None };
            ways.push(MotionHandover { from: motion.name.clone(), handover });
        }
        marked += 1;
    }
    if marked > 0 {
        report.info(format!(
            "{marked} motion(s) carry a mark in their last half second and are taken to hand back to the resting one \
             there: no file of the folder says what the mark means"
        ));
    }
    ways
}

/// The value of a curve that stands still, but for [`ROUNDING`].
fn held(keys: &[CurveKey]) -> Option<f32> {
    let value = keys.first()?.value;
    let near = |v: f32| (v - value).abs() <= ROUNDING;
    // Between two keys a curve stays within the control points that their slopes make.
    let flat = |k: &[CurveKey]| {
        let third = (k[1].time - k[0].time) / 3.0;
        near(k[0].value + k[0].out_slope * third) && near(k[1].value - k[1].in_slope * third)
    };
    (keys.iter().all(|k| near(k.value)) && keys.windows(2).all(flat)).then_some(value)
}

/// The motion that plays under all the others: the one named [`SCENERY`].
///
/// In many models it moves what surrounds the character, such as clouds,
/// bubbles or lamps, and hardly anything of the character: played alone it
/// leaves a statue, and without it the scenery stands still or is missing.
///
/// The other motions often key those parameters too, at one unchanging value.
/// Where that is the value the resting motion holds (or, where it has no curve,
/// the default), the curve says nothing and is dropped, so that the scenery moves
/// under it. One held elsewhere is a state of its own, a hidden background say,
/// and stays, as does one that moves.
fn scenery(
    motions: &mut [Motion],
    default: Option<&str>,
    parameters: &[Parameter],
    report: &mut LoadReport,
) -> Option<String> {
    let rest = resting_motion(motions, default)?;
    let under = motions.iter().position(|m| m.name.eq_ignore_ascii_case(SCENERY) && m.name != rest.name)?;
    let at_rest: HashMap<String, f32> = motions[under]
        .curves
        .iter()
        .filter(|c| held(&c.keys).is_none())
        .filter_map(|c| {
            let value = match rest.curves.iter().find(|r| r.target == c.target) {
                Some(curve) => held(&curve.keys)?,
                None => parameters.iter().find(|p| p.id == c.target)?.default,
            };
            Some((c.target.clone(), value))
        })
        .collect();
    let mut dropped = 0;
    for motion in motions.iter_mut() {
        let before = motion.curves.len();
        motion.curves.retain(|c| {
            let rest = at_rest.get(&c.target);
            !rest.zip(held(&c.keys)).is_some_and(|(rest, value)| (rest - value).abs() <= ROUNDING)
        });
        dropped += before - motion.curves.len();
    }
    let name = motions[under].name.clone();
    report.info(format!(
        "motion {name:?} is taken for the model's scenery and loops under every other motion, moving {} parameter(s) \
         that the resting motion leaves still; {dropped} curve(s) of the others that only hold those at rest were dropped: \
         no file of the folder says so",
        at_rest.len()
    ));
    Some(name)
}

/// Adds blinks to the resting motions that hold the eyes open from start to end.
///
/// `eyes` is the model3's `EyeBlink` group: the parameters that a host may blink by
/// itself. Most resting motions blink on their own and are left as they are, and so
/// is one that moves any of these, or where shutting them shows nothing or changes
/// more of the picture than an eye does.
fn blinks(model: &mut CubismIr, eyes: &[String], physics: Option<&Physics>, report: &mut LoadReport) {
    let simulated = simulated(physics);
    let rest = resting_motion(&model.motions, model.default_motion.as_deref()).map(|m| &m.name);
    let under = model.underlay.as_ref().and_then(|name| model.motions.iter().find(|m| m.name == *name));
    // The open eyes and how far open they are; none when one of them moves.
    let open = |motion: &Motion| -> Vec<(String, f32)> {
        let values = eyes.iter().filter(|id| !simulated.contains(id.as_str())).map(|id| {
            let mut curves = [Some(motion), under].into_iter().flatten().flat_map(|m| &m.curves);
            let value = match curves.find(|c| c.target == *id) {
                Some(curve) => held(&curve.keys)?,
                None => model.parameters.iter().find(|p| p.id == *id)?.default,
            };
            Some((id.clone(), value))
        });
        let values: Vec<_> = values.collect::<Option<_>>().unwrap_or_default();
        values.into_iter().filter(|(_, value)| *value > ROUNDING).collect()
    };
    // Blinks as close as the artists' closest, in a loop of 2 seconds less its last frame; the end only bounds the work.
    let long_enough = 1.95..=600.0;
    let staring: Vec<(usize, Vec<(String, f32)>)> = (model.motions.iter().enumerate())
        .filter(|(_, m)| (numbered_idle(m) || Some(&m.name) == rest) && long_enough.contains(&m.duration))
        .map(|(index, m)| (index, open(m)))
        .filter(|(_, eyes)| !eyes.is_empty())
        .collect();
    if staring.is_empty() {
        return;
    }

    // Each of them twice, named by number: as it is, and with the eyes shut.
    let mut posed = model.clone();
    posed.motions.clear();
    for (index, eyes) in &staring {
        let mut shut = model.motions[*index].clone();
        eyes.iter().for_each(|(id, _)| set_curve(&mut shut, id, vec![CurveKey::default()]));
        for motion in [model.motions[*index].clone(), shut] {
            posed.motions.push(Motion { name: posed.motions.len().to_string(), ..motion });
        }
    }
    posed.motions.extend(under.cloned());
    let mut player = GenericCubismModel::load(posed, "");
    let canvas = player.bounds();
    let most = (canvas.size().x * canvas.size().y * NO_EYE).sqrt();
    let mut seen = |motion: usize| {
        player.pose_at(&motion.to_string(), 0.0).map_or(Vec::new(), |()| in_sight(player.pose(), canvas))
    };
    let (mut blinking, all) = (0, staring.len());
    for (place, (index, eyes)) in staring.into_iter().enumerate() {
        let (open, shut) = (seen(2 * place), seen(2 * place + 1));
        let changed = open.iter().zip(&shut).filter(|(a, b)| a != b).flat_map(|(a, b)| [a, b]).flatten();
        let largest = changed.map(|(size, ..)| *size).fold(0.0, f32::max);
        if largest > 0.0 && largest <= most {
            let motion = &mut model.motions[index];
            for (id, value) in eyes {
                let keys = blink_keys(value, motion.duration);
                set_curve(motion, &id, keys);
            }
            blinking += 1;
        }
    }
    report.info(format!(
        "{all} resting motion(s) hold the eyes open from start to end; {blinking} of them are given blinks of the \
         parameters in the EyeBlink group, about every {BLINK_EVERY} seconds, though no file of the folder says when; in the \
         others shutting them would show nothing, or change more than an eye"
    ));
}

/// Keys that hold an eye at `open` and shut it for a moment about every [`BLINK_EVERY`] seconds.
fn blink_keys(open: f32, duration: f32) -> Vec<CurveKey> {
    let count = (duration / BLINK_EVERY).round().max(1.0);
    let key = |time, value| CurveKey { time, value, ..Default::default() };
    let mut keys = vec![key(0.0, open)];
    for beat in 0..count as usize {
        let start = (beat as f32 + 0.5 + OFF_BEAT[beat % OFF_BEAT.len()]) * duration / count;
        keys.extend(BLINK.map(|(at, share)| key(start + at, open * share)));
    }
    keys
}

/// Drives a parameter by `keys` alone.
fn set_curve(motion: &mut Motion, id: &str, keys: Vec<CurveKey>) {
    motion.curves.retain(|c| c.target != id);
    motion.curves.push(MotionCurve { target: id.to_string(), keys, ..Default::default() });
}

/// Says that motions go by file name, when a group name is more than that.
fn note_group_names(listed: &[MotionRef], report: &mut LoadReport) {
    let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for entry in listed {
        groups.entry(&entry.group).or_default().push(&entry.file);
    }
    let renamed: Vec<String> = groups
        .into_iter()
        .filter(|(group, files)| !matches!(files[..], [one] if motion_stem(one, "").eq_ignore_ascii_case(group)))
        .map(|(group, _)| format!("{group:?}"))
        .collect();
    if !renamed.is_empty() {
        report.info(format!("motions are named by file, not by their group: {}", renamed.join(", ")));
    }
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

fn part_pose(dir: &Path, file: &str, part_ids: &[String], report: &mut LoadReport) -> Option<PartPose> {
    let text = match inside(dir, file).and_then(|path| read_text(&path)) {
        Ok(text) => text,
        Err(why) => {
            not_read(report, "pose file", file, &why);
            return None;
        }
    };
    a2d_cubism::pose3::parse(&text, part_ids, report).unwrap_or_else(|e| {
        report.note(format!("pose file {file:?} was not recovered: {e}"));
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::{guess_importer, Importer};
    use a2d_core::ir::cubism::{
        Canvas, CurveKey, Drawable, KeyformBinding, MotionCurve, ParameterBinding, PhysicsGroup, PhysicsOutput,
    };
    use a2d_core::AnimatedModel;
    use a2d_cubism::moc3::testing::Builder;
    use a2d_cubism::GenericCubismModel;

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
    fn the_pose_file_is_read_and_a_bad_missing_or_outside_one_is_reported() {
        let folder = Folder::complete("pose");
        // Both meshes in `Part01`.
        folder.write("m.moc3", Builder::new().drawables(2).drawable_parts(&[0, 0]).build());
        folder.write("hero.model3.json", MODEL3.replace("\"Physics\"", "\"Pose\":\"p.pose3.json\",\"Physics\""));
        folder.write("p.pose3.json", r#"{"FadeInTime":0.25,"Groups":[[{"Id":"Part02"}]]}"#);
        let (found, report) = folder.import();
        let pose = found.package.model.as_cubism().expect("cubism").part_pose.clone().expect("a pose");
        assert_eq!((pose.fade, pose.groups.len(), pose.groups[0][0].part), (0.25, 1, 1), "{report}");

        // The pose is in place before the import looks at the model: with the meshes'
        // part hidden, the look-at rig finds nothing that moves.
        assert!(found.package.model.as_cubism().expect("cubism").look.is_some());
        folder.write("p.pose3.json", r#"{"Groups":[[{"Id":"Part02"},{"Id":"Part01"}]]}"#);
        let (found, report) = folder.import();
        assert!(found.package.model.as_cubism().expect("cubism").look.is_none(), "{report}");

        let without = |report: String, why: &str, found: CubismFiles| {
            assert!(report.contains(why), "{why}: {report}");
            assert!(found.package.model.as_cubism().expect("cubism").part_pose.is_none());
            assert_eq!(found.package.textures.len(), 2, "the rest loads");
        };
        folder.write("p.pose3.json", "{");
        let (found, report) = folder.import();
        without(report, "pose file \"p.pose3.json\" was not recovered", found);
        folder.remove("p.pose3.json");
        let (found, report) = folder.import();
        without(report, "missing pose file: p.pose3.json", found);
        folder.write("hero.model3.json", MODEL3.replace("\"Physics\"", "\"Pose\":\"../p.pose3.json\",\"Physics\""));
        let (found, report) = folder.import();
        without(report, "refused: not a plain path", found);
    }

    #[test]
    fn a_page_listed_often_is_read_for_every_slot_and_too_many_pages_are_refused() {
        let folder = Folder::complete("many");
        let model3 = |pages: &[&str]| {
            let pages = pages.join(",");
            folder.write(
                "hero.model3.json",
                format!(r#"{{"Version":3,"FileReferences":{{"Moc":"m.moc3","Textures":[{pages}]}}}}"#),
            );
        };
        // Two spellings of one file, one of them twice, and a `null`.
        model3(&[r#""t/first.png""#, "null", r#""./t/first.png""#, r#""t/first.png""#]);
        let (found, report) = folder.import();
        let sizes: Vec<_> = found.package.manifest.textures.iter().map(|t| t.size).collect();
        assert_eq!(sizes, [Some([1, 1]), None, Some([1, 1]), Some([1, 1])]);
        assert!(found.package.textures.iter().all(|t| t.bytes == png(1)));
        assert!(report.contains("Textures[1] was ignored"), "{report}");

        model3(&vec![r#""t/first.png""#; MAX_PAGES]);
        assert_eq!(folder.import().0.package.textures.len(), MAX_PAGES);
        model3(&vec![r#""t/first.png""#; MAX_PAGES + 1]);
        assert!(folder.error().contains("above the 256 limit"), "{}", folder.error());
    }

    #[test]
    fn a_model_that_lists_no_page_says_so() {
        let folder = Folder::complete("nopage");
        folder.write("hero.model3.json", r#"{"Version":3,"FileReferences":{"Moc":"m.moc3"}}"#);
        assert!(folder.import().1.contains("missing texture: any texture page"));
    }

    #[test]
    fn only_a_file_that_is_not_there_is_called_missing() {
        let folder = Folder::complete("why");
        folder.write(
            "hero.model3.json",
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Textures":["t","a\u0000.png","gone.png"]}}"#,
        );
        let report = folder.import().1;
        let at = |note: &str| report.find(note).unwrap_or_else(|| panic!("{note:?} is not in {report}"));
        let notes = [
            at("texture page \"t (texture_00.png in the package)\" is not a file"),
            at("texture page \"a\\0.png (texture_01.png in the package)\" was not read:"),
            at("missing texture page: gone.png (texture_02.png in the package)"),
        ];
        assert!(notes.is_sorted(), "not in the order of the pages: {report}");
    }

    #[test]
    fn a_link_that_leads_out_of_the_folder_is_refused() {
        let folder = Folder::new("link");
        let inner = folder.0.join("inner");
        folder.write("outside/secret.png", png(1));
        folder.write("inner/m.moc3", Builder::new().build());
        folder.write(
            "inner/hero.model3.json",
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Textures":["out/secret.png"]}}"#,
        );
        let (target, link) = (folder.0.join("outside"), inner.join("out"));
        // A junction needs no rights on Windows, where a symbolic link does.
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .expect("mklink")
            .status
            .success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        let mut report = LoadReport::new();
        let found = import_cubism_files(&inner, &mut report).expect("imports");
        assert!(found.package.textures.is_empty());
        assert!(report.to_string().contains("leads outside"), "{report}");
    }

    #[test]
    fn a_skeleton_is_looked_for_past_cubism_names_only_and_in_256_files() {
        let folder = Folder::complete("search");
        let ambiguous = || guess_importer(&folder.0).is_err();
        // A name that merely ends in `3.json` is not a Cubism one.
        folder.write("unit_103.json", crate::test_fixtures::SKELETON_JSON);
        assert!(ambiguous());
        folder.remove("unit_103.json");

        for i in 0..255 {
            folder.write(&format!("n{i:03}.json"), "{}");
        }
        folder.write("z.json", crate::test_fixtures::SKELETON_JSON);
        assert!(ambiguous(), "the 256th candidate is read");
        folder.write("n255.json", "{}");
        assert!(!ambiguous(), "the 257th is not");
    }

    #[test]
    fn a_motion_is_named_before_it_is_read() {
        let folder = Folder::complete("names");
        folder.write("b/tap.motion3.json", MOTION.replace("\"Curves\"", "\"Odd\":1,\"Curves\""));
        let report = folder.import().1;
        assert!(report.contains("motion \"tap_2\": ignored unknown key `Odd`"), "{report}");
        folder.write("b/tap.motion3.json", "{ broken");
        folder.write("a/tap.motion3.json", "{ broken");
        let (found, report) = folder.import();
        assert!(report.contains("motion \"tap\" (\"a/tap.motion3.json\") was not recovered"), "{report}");
        assert!(report.contains("motion \"tap_2\" (\"b/tap.motion3.json\") was not recovered"), "{report}");
        assert_eq!(found.package.model.as_cubism().expect("cubism").motions.len(), 1);
    }

    #[test]
    fn a_mouth_curve_drives_the_lip_sync_parameters_the_moc_has() {
        let folder = Folder::complete("mouth");
        folder.write(
            "hero.model3.json",
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Motions":{
                "a":[{"File":"a/tap.motion3.json"},{"File":"b/tap.motion3.json"}]}},
                "Groups":[{"Name":"LipSync","Ids":["Nope","ParamEyeLOpen"]}]}"#,
        );
        let mouth = MOTION.replace("]}]}", r#"]},{"Target":"Model","Id":"LipSync","Segments":[0,0.5]}]}"#);
        folder.write("a/tap.motion3.json", &mouth);
        folder.write("b/tap.motion3.json", &mouth);
        let (found, report) = folder.import();
        for motion in &found.package.model.as_cubism().expect("cubism").motions {
            let curves: Vec<_> = motion.curves.iter().map(|c| (c.target.as_str(), c.keys[0].value)).collect();
            assert_eq!(curves, [("ParamAngleX", 0.0), ("ParamEyeLOpen", 0.5)]);
        }
        assert_eq!(report.matches("Nope").count(), 1, "{report}");
        assert!(!report.contains("lip-sync") && !report.contains("ParamEyeLOpen"), "{report}");
    }

    #[test]
    fn an_eye_curve_drives_the_eye_blink_parameters_the_moc_has() {
        let folder = Folder::complete("eyes");
        folder.write(
            "hero.model3.json",
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Motions":{"a":[{"File":"a/tap.motion3.json"}]}},
                "Groups":[{"Name":"EyeBlink","Ids":["Nope","ParamEyeLOpen"]}]}"#,
        );
        let eyes = r#"]},{"Target":"Model","Id":"EyeBlink","Segments":[0,0.5]}]}"#;
        folder.write("a/tap.motion3.json", MOTION.replace("]}]}", eyes));
        let (found, report) = folder.import();
        let motion = &found.package.model.as_cubism().expect("cubism").motions[0];
        let curves: Vec<_> = motion.curves.iter().map(|c| (c.target.as_str(), c.keys[0].value)).collect();
        assert_eq!(curves, [("ParamAngleX", 0.0), ("ParamEyeLOpen", 0.5)]);
        assert!(!report.contains("eye-blink") && !report.contains("ParamEyeLOpen"), "{report}");
        assert_eq!(report.matches("Nope").count(), 1, "{report}");
    }

    /// A canvas 8 units high, and a mesh per parameter: two points that move with
    /// it, on average at (10 * place + 2, 4), and one that stays at (99, 99), in
    /// the file's downward y.
    fn a_mesh_per_parameter(ids: &[&str]) -> CubismIr {
        let mut ir = CubismIr {
            canvas: Canvas { pixels_per_unit: 10.0, origin: (0.0, 0.0), size: (100.0, 80.0) },
            ..CubismIr::default()
        };
        for (i, id) in ids.iter().enumerate() {
            let index = i as u32;
            ir.parameters.push(Parameter { id: id.to_string(), minimum: -1.0, maximum: 1.0, default: 0.0 });
            ir.parameter_bindings.push(ParameterBinding { parameter: index, keys: vec![-1.0, 0.0, 1.0] });
            ir.keyform_bindings.push(KeyformBinding { axes: vec![index] });
            ir.drawables.push(Drawable {
                id: format!("mesh of {id}"),
                parent_deformer: None,
                uvs: vec![(0.0, 0.0); 3],
                indices: Vec::new(),
                keyform_begin: 3 * index,
                keyform_count: 3,
                keyform_binding: index,
                masks: Vec::new(),
                flags: 0,
                part: None,
                texture: 0,
            });
            for step in [-1.0, 0.0, 1.0] {
                ir.keyforms.drawable_offsets.push(ir.keyforms.positions.len() as u32);
                let x = 10.0 * i as f32 + step;
                ir.keyforms.positions.extend([x, 2.0, x + 4.0, 6.0, 99.0, 99.0]);
            }
        }
        ir
    }

    #[test]
    fn a_look_rig_turns_the_model_only_once_it_is_driven() {
        let (found, report) = Folder::complete("look").import();
        let ir = found.package.model.as_cubism().expect("cubism");
        let rig = ir.look.as_ref().expect("a rig");
        assert_eq!((rig.blend, rig.damping, rig.rest_target), (LookBlend::Additive, 0.15, rig.center));
        assert!(report.contains("look-at rig inferred from the standard parameters ParamAngleX:"), "{report}");

        let mut model = GenericCubismModel::load(ir.clone(), "with");
        let mut without = GenericCubismModel::load(CubismIr { look: None, ..ir.clone() }, "without");
        let step = std::time::Duration::from_millis(50);
        for _ in 0..50 {
            model.update(step).expect("updates");
            without.update(step).expect("updates");
            assert_eq!(model.pose(), without.pose());
        }
        // The motion keys 0 to 10; half a canvas height to the left takes 30 off.
        let half_height = ir.canvas.size.1 / ir.canvas.pixels_per_unit / 2.0;
        model.set_look_target(Some(a2d_core::Vec2::new(rig.center.0 - half_height, rig.center.1)));
        for _ in 0..50 {
            model.update(step).expect("updates");
            without.update(step).expect("updates");
        }
        let angle = |m: &GenericCubismModel| m.parameter_value("ParamAngleX").expect("the parameter");
        assert!((angle(&model) - (angle(&without) - 30.0)).abs() < 1e-2, "{} {}", angle(&model), angle(&without));
    }

    #[test]
    fn a_look_rig_is_centred_on_what_the_eyes_move_else_on_the_head() {
        let mut ir = a_mesh_per_parameter(&[
            "ParamAngleY",
            "ParamOther",
            "ParamEyeBallY",
            "ParamBodyAngleX",
            "ParamEyeBallX",
            "ParamAngleX",
            "ParamAngleZ",
        ]);
        let rig = |ir: &CubismIr| standard_look(ir, &mut LoadReport::new());
        let center = |ir: &CubismIr| rig(ir).map(|r| r.center);
        let found = rig(&ir).expect("a rig");
        assert_eq!((found.center, found.rest_target), ((42.0, -4.0, 0.0), (42.0, -4.0, 0.0)));
        // Half the canvas is 4 units high.
        let driven: Vec<_> = found.parameters.iter().map(|p| (p.parameter.as_str(), p.axis, p.factor)).collect();
        let want = [
            ("ParamEyeBallX", LookAxis::X, 0.25),
            ("ParamEyeBallY", LookAxis::Y, 0.25),
            ("ParamAngleX", LookAxis::X, 7.5),
            ("ParamAngleY", LookAxis::Y, 7.5),
            ("ParamBodyAngleX", LookAxis::X, 2.5),
            ("ParamAngleZ", LookAxis::Xy, -30.0),
        ];
        assert_eq!(driven, want);

        // The default pose counts, also at an end of the range.
        ir.parameters[4].default = 1.0;
        assert_eq!(center(&ir), Some((43.0, -4.0, 0.0)));

        // Eyes in a part that the pose starts without are passed over too.
        let mut posed = ir.clone();
        posed.part_ids = vec!["shown".into(), "hidden".into()];
        posed.drawables[4].part = Some(1);
        let entry = |part| a2d_core::ir::cubism::PosePart { part, links: Vec::new() };
        posed.part_pose = Some(PartPose { fade: 0.5, groups: vec![vec![entry(0), entry(1)]] });
        assert_eq!(center(&posed), Some((22.0, -4.0, 0.0)));

        // Eyes that are hidden, that move nothing or that cannot be posed are passed over.
        ir.drawable_keyform_opacities = (0..21).map(|k| if k / 3 == 4 { 0.0 } else { 1.0 }).collect();
        assert_eq!(center(&ir), Some((22.0, -4.0, 0.0)));
        ir.parameter_bindings[2].parameter = 1;
        assert_eq!(center(&ir), Some((52.0, -4.0, 0.0)));
        ir.keyforms.positions[(3 * 5 + 1) * 6] = f32::NAN;
        assert_eq!(center(&ir), Some((2.0, -4.0, 0.0)));
    }

    #[test]
    fn no_look_rig_is_made_where_nothing_would_turn() {
        let mut report = LoadReport::new();
        assert_eq!(standard_look(&a_mesh_per_parameter(&["ParamOther"]), &mut report), None);
        assert!(report.is_empty(), "{report}");

        let mut ir = a_mesh_per_parameter(&["ParamAngleX"]);
        ir.drawable_keyform_opacities = vec![0.0; 3];
        assert_eq!(standard_look(&ir, &mut report), None);
        assert!(report.to_string().contains("ParamAngleX move nothing visible"), "{report}");

        // A rig a package would refuse.
        ir.drawable_keyform_opacities.clear();
        ir.canvas.size.1 = 0.0;
        assert_eq!(standard_look(&ir, &mut report), None);
    }

    #[test]
    fn one_file_listed_with_two_fades_takes_the_first_and_says_so() {
        let folder = Folder::complete("fades");
        folder.write(
            "hero.model3.json",
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Motions":{
                "a":[{"File":"a/tap.motion3.json","FadeInTime":1}],
                "b":[{"File":"a/tap.motion3.json","FadeInTime":2}]}}}"#,
        );
        let (found, report) = folder.import();
        assert!(report.contains("listed twice with different fades"), "{report}");
        let motions = &found.package.model.as_cubism().expect("cubism").motions;
        assert_eq!(motions.iter().map(|m| m.fade_in).collect::<Vec<_>>(), [1.0]);
    }

    #[test]
    fn the_idle_group_names_the_default_motion_and_other_group_names_are_reported() {
        let folder = Folder::complete("idle");
        let import = |motions: &str| {
            folder.write(
                "hero.model3.json",
                format!(r#"{{"Version":3,"FileReferences":{{"Moc":"m.moc3","Motions":{{{motions}}}}}}}"#),
            );
            let (found, report) = folder.import();
            let ir = found.package.model.as_cubism().expect("cubism");
            (ir.default_motion.clone(), found.package.manifest.default_animation.clone(), report)
        };
        // The first listed one that loaded, by its final name, whatever it is.
        let (default, manifest, report) = import(
            r#""IDLE":[{"File":"gone.motion3.json"},{"File":"b/tap.motion3.json"},{"File":"a/tap.motion3.json"}],
               "tap":[{"File":"motions/idle.motion3.json"}]"#,
        );
        assert_eq!((default.as_deref(), manifest.as_deref()), (Some("tap_2"), Some("tap_2")));
        assert!(report.contains("not by their group: \"IDLE\", \"tap\""), "{report}");

        // Groups that only repeat the file's name lose nothing.
        let (default, _, report) =
            import(r#""Idle":[{"File":"motions/idle.motion3.json"}],"tap":[{"File":"a/tap.motion3.json"}]"#);
        assert_eq!(default.as_deref(), Some("idle"));
        assert!(!report.contains("group"), "{report}");

        let (default, _, _) = import(r#""a":[{"File":"a/tap.motion3.json"}]"#);
        assert_eq!(default, None);
    }

    #[test]
    fn a_hit_area_on_a_shared_id_says_it_took_the_first() {
        let listed = Model3 {
            hit_areas: vec![a2d_cubism::model3::HitAreaRef { drawable_id: "A".into(), name: "Head".into() }],
            ..Model3::default()
        };
        let mut report = LoadReport::new();
        let areas = hit_areas(&listed, &["B".into(), "A".into(), "A".into()], &mut report);
        assert_eq!(areas[0].drawable, 1);
        assert!(report.to_string().contains("2 drawables share the id \"A\""), "{report}");
    }

    #[test]
    fn a_model3_without_hit_areas_takes_them_from_drawables_named_like_motions() {
        let folder = Folder::complete("touch");
        folder.write("m.moc3", Builder::new().drawable_ids(&["TouchBody", "ArtMesh1", "TouchHead"]).build());
        folder.write("touch_head.motion3.json", MOTION);
        folder.write("touch_body.motion3.json", MOTION);
        let import = |hit_areas: &str| {
            folder.write(
                "hero.model3.json",
                format!(
                    r#"{{"Version":3,"FileReferences":{{"Moc":"m.moc3","Motions":{{
                        "a":[{{"File":"touch_head.motion3.json"}},{{"File":"touch_body.motion3.json"}}]}}}},
                        "HitAreas":[{hit_areas}]}}"#
                ),
            );
            let (found, report) = folder.import();
            (found.package.model.as_cubism().expect("cubism").hit_areas.clone(), report)
        };
        let area = |name: &str, drawable| HitArea { name: name.into(), drawable, precision: HitPrecision::BoundingBox };

        let (areas, report) = import("");
        assert_eq!(areas, [area("touch_body", 0), area("touch_head", 2)]);
        assert!(report.contains(r#"("TouchBody" for "touch_body", "TouchHead" for "touch_head")"#), "{report}");
        assert!(!report.contains("also clickable"), "{report}");

        let (areas, report) = import(r#"{"Id":"ArtMesh1","Name":"Listed"}"#);
        assert_eq!(areas, [area("Listed", 1)]);
        assert!(!report.contains("hit areas inferred"), "{report}");
    }

    #[test]
    fn touch_drawables_are_areas_once_one_is_named_like_a_motion() {
        let motion = |name: &str| Motion { name: name.into(), ..Motion::default() };
        let infer = |ids: &[&str], motions: &[&str]| {
            let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
            let motions: Vec<Motion> = motions.iter().map(|s| motion(s)).collect();
            let mut report = LoadReport::new();
            let areas = named_hit_areas(&ids, &motions, &mut report);
            (areas.into_iter().map(|a| (a.name, a.drawable)).collect::<Vec<_>>(), report.to_string())
        };
        // Case and separators do not count; the first motion of a name is taken, but an exact one before it.
        let (areas, _) = infer(&["TAP_Body", "Click Me"], &["tap-body", "tapBody", "clickme"]);
        assert_eq!(areas, [("tap-body".to_string(), 0), ("clickme".to_string(), 1)]);
        assert_eq!(infer(&["touch_1_1"], &["touch_11", "touch_1_1"]).0, [("touch_1_1".to_string(), 0)]);
        // A touch drawable without a motion stays clickable beside one that has its own.
        let (areas, report) = infer(&["TouchHead", "ArtMesh1", "TouchBody"], &["touch_head", "touch_body_1"]);
        assert_eq!(areas, [("touch_head".to_string(), 0), ("TouchBody".to_string(), 2)]);
        assert!(report.contains("no motion of that name: \"TouchBody\""), "{report}");
        // Alone it is no area, and neither is a shared name without the prefix.
        let (areas, report) = infer(&["Effect", "TouchHead"], &["effect", "touch_head_2"]);
        assert!(areas.is_empty());
        assert!(!report.contains("hit areas inferred"), "{report}");
    }

    /// A motion over parameters `P0`, `P1`, ..., each from its first value to its last.
    fn motion(name: &str, ends: &[(f32, f32)]) -> Motion {
        let curves = ends.iter().enumerate().map(|(i, &(first, last))| MotionCurve {
            target: format!("P{i}"),
            keys: [(0.0, first), (2.0, last)]
                .map(|(time, value)| CurveKey { time, value, ..Default::default() })
                .into(),
            ..Default::default()
        });
        Motion { name: name.into(), duration: 2.0, curves: curves.collect(), ..Motion::default() }
    }

    #[test]
    fn a_touch_motion_leads_from_the_resting_motion_it_opens_on_to_the_one_it_closes_on() {
        let still = |v: f32| (v, v);
        let mut ir = a_mesh_per_parameter(&["P0", "P1"]);
        // Wide enough for both meshes; the frame's middle is at 0.
        ir.canvas.size.0 = 2000.0;
        // At -1 a mesh is gone.
        ir.drawable_keyform_opacities = vec![0.0, 1.0, 1.0, 0.0, 1.0, 1.0];
        ir.motions = vec![
            motion("idle", &[still(0.0), still(0.0)]),
            motion("idle1", &[still(1.0), still(0.0)]),
            // Ends on another pose than it starts on, one more like `idle`: `touch_idle3` opens there.
            motion("idle2", &[(1.0, 0.5), (1.0, 0.2)]),
            motion("touch_drag1", &[still(0.9), still(0.0)]),
            motion("touch_idle1", &[(0.0, 0.9), still(0.0)]),
            motion("touch_idle2", &[(1.0, 1.0), (0.0, 1.0)]),
            motion("touch_idle3", &[(0.5, 0.0), (0.2, 0.0)]),
            // Opens on `idle` and closes on what no resting pose shows.
            motion("touch_head", &[(0.0, -1.0), (0.0, -1.0)]),
            // Opens on it.
            motion("touch_body", &[(-1.0, 0.0), (-1.0, 0.0)]),
            // Closes on what `idle2` ends on, not on what it starts on.
            motion("touch_idle4", &[(1.0, 0.45), (0.0, 0.2)]),
            // Reaches its last pose early and holds it, though a loop would lead back.
            motion("touch_idle5", &[(0.0, 1.0), still(0.0)]),
            motion("login", &[(0.0, 1.0), still(0.0)]),
        ];
        let held = ir.motions.iter_mut().find(|m| m.name == "touch_idle5").expect("the motion");
        held.loop_gap = 1.0 / 30.0;
        held.curves[0].keys[1].time = 1.0;
        let ways_with = |ir: &CubismIr, physics: Option<&Physics>| -> Vec<String> {
            let ways = resting_ways(ir, physics, &mut LoadReport::new());
            assert!(ways.iter().all(|w| (w.handover.at, w.handover.mix) == (2.0, WAY_MIX)));
            let way = |w: &MotionHandover| {
                format!("{}: {} to {}", w.from, w.handover.starts_in.as_deref().unwrap(), w.handover.animation)
            };
            ways.iter().map(way).collect()
        };
        let ways = |ir: &CubismIr| ways_with(ir, None);
        let expected = [
            "touch_drag1: idle1 to idle1",
            "touch_idle1: idle to idle1",
            "touch_idle2: idle1 to idle2",
            "touch_idle3: idle2 to idle",
            "touch_head: idle to idle",
            "touch_idle4: idle1 to idle",
            "touch_idle5: idle to idle1",
        ];
        assert_eq!(ways(&ir), expected);

        // What does not show says nothing: hidden, or outside the canvas.
        let first_alone = "touch_idle2: idle1 to idle1".to_string();
        let hidden = vec![0.0, 1.0, 1.0, 0.0, 0.0, 0.0];
        assert!(ways(&CubismIr { drawable_keyform_opacities: hidden, ..ir.clone() }).contains(&first_alone));
        let narrow = Canvas { size: (100.0, 80.0), ..ir.canvas };
        assert!(ways(&CubismIr { canvas: narrow, ..ir.clone() }).contains(&first_alone));
        let nothing = CubismIr { drawable_keyform_opacities: vec![0.0; 6], ..ir.clone() };
        assert_eq!(ways(&nothing), Vec::<String>::new());

        // Nor does what physics moves.
        let outputs = vec![PhysicsOutput { destination: "P1".into(), ..Default::default() }];
        let swayed = Physics { groups: vec![PhysicsGroup { outputs, ..Default::default() }], ..Default::default() };
        assert!(ways_with(&ir, Some(&swayed)).contains(&first_alone));

        // One mesh that moves far is nearer than two that move half as far.
        let mut far = a_mesh_per_parameter(&["P0", "P1", "P2"]);
        far.canvas.size.0 = 2000.0;
        far.motions = vec![
            motion("idle", &[still(0.0), still(0.0), still(-1.0)]),
            motion("idle1", &[still(0.8), still(0.8), still(1.0)]),
            motion("touch", &[(0.8, 0.0), (0.8, 0.0), still(1.0)]),
            // Little in common with any (0.74), and most with `idle`.
            motion("touch_away", &[(0.8, -1.0), (0.8, -1.0), (1.0, 0.6)]),
        ];
        assert_eq!(ways(&far), ["touch: idle1 to idle", "touch_away: idle1 to idle"]);

        // One resting motion has nowhere to lead.
        ir.motions.retain(|m| m.name != "idle1" && m.name != "idle2");
        assert_eq!(ways(&ir), Vec::<String>::new());
    }

    #[test]
    fn what_is_on_the_canvas_is_in_sight_by_the_area_it_covers_there() {
        let canvas = Aabb { min: Vec2::new(-5.0, -5.0), max: Vec2::new(5.0, 5.0) };
        let drawables = vec![
            vec![(-2.0, 0.0), (2.0, 1.0)],
            vec![(1.0, 4.0), (14.0, 9.0)],
            vec![(6.0, 0.0), (7.0, 1.0)],
            vec![(0.0, -7.0), (1.0, -6.0)],
            vec![(0.0, 0.0), (1.0, 1.0)],
            vec![],
        ];
        let pose = Pose { opacities: vec![0.5; drawables.len()], drawables, unstable: vec![4], ..Pose::default() };
        let weights: Vec<_> = in_sight(&pose, canvas).into_iter().map(|d| d.map(|(weight, ..)| weight)).collect();
        assert_eq!(weights, [Some(2.0), Some(2.0), None, None, None, None]);
    }

    #[test]
    fn poses_are_unlike_by_what_moves_fades_or_comes() {
        let square = |x: f32| Aabb { min: Vec2::new(x, 0.0), max: Vec2::new(x + 1.0, 1.0) };
        let one = |weight: f32, opacity: f32, x: f32| Some((weight, opacity, square(x)));
        let apart = |a: Sight, b: Sight| (unlike(&a, &b, 2.0), unlike(&b, &a, 2.0));
        let whole = one(1.0, 1.0, 0.0);
        assert_eq!(apart(vec![whole], vec![whole]), (0.0, 0.0));
        // Half of `reach`, and past it.
        assert_eq!(apart(vec![whole], vec![one(1.0, 1.0, 1.0)]), (0.5, 0.5));
        assert_eq!(apart(vec![whole], vec![one(1.0, 1.0, 9.0)]), (1.0, 1.0));
        assert_eq!(apart(vec![whole], vec![one(1.0, 0.25, 0.0)]), (0.75, 0.75));
        // One corner stays where it was.
        let wider = Aabb { min: Vec2::ZERO, max: Vec2::new(3.0, 1.0) };
        assert_eq!(apart(vec![whole], vec![Some((1.0, 1.0, wider))]), (0.5, 0.5));
        // The larger one counts for more, the fainter for less.
        assert_eq!(apart(vec![whole, one(3.0, 1.0, 0.0)], vec![whole, None]), (0.75, 0.75));
        assert_eq!(apart(vec![whole, one(3.0, 0.5, 0.0)], vec![whole, None]), (0.6, 0.6));
        assert_eq!(apart(vec![None], vec![None]), (1.0, 1.0));
    }

    #[test]
    fn a_folder_with_two_resting_motions_says_where_its_touch_motions_lead() {
        let folder = Folder::complete("ways");
        // The eye moves nothing that shows.
        let ends = |angle: &str, eye: u8| {
            format!(
                r#"{{"Version":3,"Meta":{{"Duration":2}},"Curves":[
                    {{"Target":"Parameter","Id":"ParamAngleX","Segments":[{angle}]}},
                    {{"Target":"Parameter","Id":"ParamEyeLOpen","Segments":[0,{eye},0,2,{eye}]}}]}}"#
            )
        };
        folder.write("idle.motion3.json", ends("0,0,0,2,0", 0));
        folder.write("idle1.motion3.json", ends("0,10,0,2,10", 0));
        // Its first segment holds the next key's value, so it opens on 0, not on 7.
        folder.write("touch_1.motion3.json", ends("0,7,3,1,0,0,2,10", 1));
        folder.write(
            "hero.model3.json",
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Physics":"m.physics3.json","Motions":{"":[
                {"File":"idle.motion3.json"},{"File":"idle1.motion3.json"},{"File":"touch_1.motion3.json"}]}}}"#,
        );
        let (found, report) = folder.import();
        let ir = found.package.model.as_cubism().expect("cubism");
        let handover = Handover { animation: "idle1".into(), at: 2.0, mix: WAY_MIX, starts_in: Some("idle".into()) };
        assert_eq!(ir.handovers, [MotionHandover { from: "touch_1".into(), handover }]);
        assert!(
            report.contains("1 of 1 touch motions are taken to start in the one of the 2 resting motions"),
            "{report}"
        );
    }

    #[test]
    fn a_motion_hands_back_at_the_first_mark_of_its_last_half_second() {
        let folder = Folder::complete("marks");
        // Name, duration, the value the only curve goes from and to, the events.
        let event = |time: f32| format!(r#"{{"Time":{time},"Value":""}}"#);
        let marks = |times: &[f32]| times.iter().map(|t| event(*t)).collect::<Vec<_>>().join(",");
        let motions = [
            // Resting motions and the scenery play on, whatever they carry.
            ("idle", 2.0, (0, 0), marks(&[1.5])),
            ("idle1", 2.0, (10, 10), marks(&[1.5])),
            ("effect", 2.0, (0, 0), marks(&[1.5])),
            ("login", 2.0, (0, 5), marks(&[0.0, 1.9, 0.7, 1.5])),
            // Only at the end: the least crossfade.
            ("wave", 2.0, (0, 5), marks(&[0.0, 2.0])),
            // Past the end counts as at the end.
            ("late", 2.0, (0, 5), marks(&[2.5])),
            // Too short for a mark half a second before the end: seen whole.
            ("nod", 0.4, (0, 5), marks(&[-0.1, 0.0])),
            ("wink", 0.7, (0, 5), marks(&[0.2])),
            ("blink", 0.8, (0, 5), marks(&[0.3])),
            // A motion that leads from one resting motion to another keeps doing so.
            ("touch_1", 2.0, (0, 10), marks(&[1.6])),
            ("early", 2.0, (0, 5), marks(&[0.0, 1.47])),
            ("sound", 2.0, (0, 5), r#"{"Time":1.5,"Value":"bell"}"#.to_string()),
        ];
        for (name, duration, (from, to), events) in &motions {
            let text = format!(
                r#"{{"Version":3,"Meta":{{"Duration":{duration}}},"Curves":[
                    {{"Target":"Parameter","Id":"ParamAngleX","Segments":[0,{from},0,{duration},{to}]}}],
                    "UserData":[{events}]}}"#
            );
            folder.write(&format!("{name}.motion3.json"), text);
        }
        let model3 = |group: &str| {
            let listed: Vec<String> =
                motions.iter().map(|(name, ..)| format!(r#"{{"File":"{name}.motion3.json"}}"#)).collect();
            format!(
                r#"{{"Version":3,"FileReferences":{{"Moc":"m.moc3","Motions":{{{group}"":[{}]}}}}}}"#,
                listed.join(",")
            )
        };
        let found = |report: &mut String| {
            let (found, text) = folder.import();
            *report = text;
            let handovers = found.package.model.as_cubism().expect("cubism").handovers.clone();
            let line = |w: MotionHandover| {
                let Handover { animation, at, mix, starts_in } = w.handover;
                format!("{} {at} {mix:.2} {animation} {}", w.from, starts_in.unwrap_or_default())
            };
            handovers.into_iter().map(line).collect::<Vec<_>>()
        };
        let mut report = String::new();
        folder.write("hero.model3.json", model3(""));
        let mut expected = vec![
            "touch_1 1.6 0.40 idle1 idle",
            "blink 0.3 0.50 idle ",
            "late 2 0.25 idle ",
            "login 1.5 0.50 idle ",
            "nod 0.4 0.25 idle ",
            "wave 2 0.25 idle ",
            "wink 0.7 0.25 idle ",
        ];
        assert_eq!(found(&mut report), expected);
        assert!(report.contains("7 motion(s) carry a mark in their last half second"), "{report}");

        // The motion the source rests in is the one they hand back to.
        folder.write("hero.model3.json", model3(r#""Idle":[{"File":"wave.motion3.json"}],"#));
        expected.retain(|line| !line.starts_with("wave"));
        let to_wave = |line: &str| line.strip_suffix("idle ").map_or(line.to_string(), |line| format!("{line}wave "));
        assert_eq!(found(&mut report), expected.into_iter().map(to_wave).collect::<Vec<_>>());
    }

    #[test]
    fn without_a_resting_motion_there_is_nothing_to_hand_back_to() {
        let mut report = LoadReport::new();
        assert_eq!(hand_backs(&[motion("wave", &[])], &[Some(1.5)], None, Vec::new(), &mut report), []);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn the_scenery_plays_under_the_others_which_lose_what_they_only_hold_at_rest() {
        let still = |v: f32| (v, v);
        let parameters: Vec<Parameter> =
            (0..5).map(|i| Parameter { id: format!("P{i}"), minimum: 0.0, maximum: 10.0, default: 3.0 }).collect();
        // The scenery moves all but the last parameter.
        let effect = motion("Effect", &[(0.0, 9.0), (0.0, 9.0), (0.0, 9.0), (0.0, 9.0), (1.0, 1.001)]);
        let mut idle = motion("idle", &[(4.0, 4.001), still(4.0), (0.0, 1.0), still(0.0), still(1.0)]);
        idle.curves.remove(3); // P3 has no curve: it rests at its default.
        let mut motions = vec![
            effect.clone(),
            idle,
            // As at rest, but for rounding; a state of its own; held where `idle` moves; at the default; not moved by the scenery.
            motion("touch", &[(4.002, 4.001), still(5.0), still(0.0), still(3.0), still(1.0)]),
            motion("wave", &[(4.0, 5.0), still(4.0), still(1.0), still(4.0)]),
        ];
        let mut report = LoadReport::new();
        let name = scenery(&mut motions, None, &parameters, &mut report);
        assert_eq!(name.as_deref(), Some("Effect"));
        let text = report.to_string();
        assert!(text.contains("moving 3 parameter(s)") && text.contains("; 5 curve(s) of the others"), "{text}");
        let left = |i: usize| motions[i].curves.iter().map(|c| c.target.as_str()).collect::<Vec<_>>();
        assert_eq!(motions[0], effect);
        assert_eq!(left(1), ["P2", "P4"]);
        assert_eq!(left(2), ["P1", "P2", "P4"]);
        assert_eq!(left(3), ["P0", "P2", "P3"]);

        // Not where it is the resting motion itself, nor without one.
        let mut quiet = LoadReport::new();
        assert_eq!(scenery(&mut motions.clone(), Some("Effect"), &parameters, &mut quiet), None);
        assert_eq!(scenery(&mut [effect], None, &parameters, &mut quiet), None);
        assert!(quiet.is_empty(), "{quiet}");
    }

    #[test]
    fn a_curve_that_only_rounding_moves_stands_still() {
        let of = |v0: f32, out_slope: f32, in_slope: f32, v1: f32| {
            let first = CurveKey { value: v0, out_slope, ..Default::default() };
            held(&[first, CurveKey { time: 3.0, value: v1, in_slope, ..Default::default() }])
        };
        assert_eq!(of(1.1, 0.0, 0.0, 1.102), Some(1.1));
        assert_eq!(of(1.1, -0.002, 0.002, 1.1), Some(1.1));
        assert_eq!(of(1.1, 0.0, 0.0, 1.103), None);
        // Equal at both keys, and away in between.
        assert_eq!(of(1.1, 0.5, 0.0, 1.1), None);
        assert_eq!(of(1.1, 0.0, 0.5, 1.1), None);
        // Flat almost to the end, and then away.
        assert_eq!(of(1.1, 0.0, 1.0, 2.1), None);
        assert_eq!(held(&[CurveKey { value: 7.0, ..Default::default() }]), Some(7.0));
        assert_eq!(held(&[]), None);
    }

    #[test]
    fn a_folder_with_scenery_plays_it_while_the_character_rests() {
        let folder = Folder::complete("scenery");
        let still = |id: &str| format!(r#"{{"Target":"Parameter","Id":"{id}","Segments":[0,0,0,2,0]}}"#);
        let file =
            |curves: String| format!(r#"{{"Version":3,"Meta":{{"Duration":2,"Loop":true}},"Curves":[{curves}]}}"#);
        folder.write("idle.motion3.json", file(still("ParamAngleX")));
        folder.write("effect.motion3.json", MOTION);
        folder.write(
            "hero.model3.json",
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Motions":{"":[
                {"File":"effect.motion3.json"},{"File":"idle.motion3.json"}]}}}"#,
        );
        let (found, report) = folder.import();
        assert!(report.contains("\"effect\" is taken for the model's scenery"), "{report}");
        let ir = found.package.model.as_cubism().expect("cubism");
        let mut model = GenericCubismModel::load(ir.clone(), "hero");
        assert_eq!(model.current_animation(), Some("idle"));
        model.update(std::time::Duration::from_secs(1)).expect("update");
        assert_eq!(model.parameter_value("ParamAngleX"), Some(5.0));
    }

    #[test]
    fn a_resting_motion_that_holds_the_eyes_open_blinks() {
        let still = |v: f32| (v, v);
        let mut ir = a_mesh_per_parameter(&["P0", "P1"]);
        // The third point of each mesh near the others, and a canvas that no mesh covers a tenth of.
        ir.keyforms.positions.iter_mut().filter(|v| **v == 99.0).for_each(|v| *v = 0.0);
        ir.canvas.size.0 = 2000.0;
        ir.motions = vec![
            motion("idle", &[still(0.0), (0.8, 0.801)]),
            motion("idle1", &[still(0.8)]),
            motion("idle2", &[still(0.0), (0.8, 0.7)]),
            motion("idle3", &[still(0.0), (0.001, 0.0)]),
            motion("touch", &[still(0.0), still(0.8)]),
            Motion { duration: 1.9, ..motion("idle4", &[still(0.0), still(0.8)]) },
            Motion { duration: 1e9, ..motion("idle5", &[still(0.0), still(0.8)]) },
        ];
        let blinked_with = |mut ir: CubismIr, eyes: &[&str], physics: Option<&Physics>| {
            let (before, mut report) = (ir.motions.clone(), LoadReport::new());
            blinks(&mut ir, &eyes.iter().map(|e| e.to_string()).collect::<Vec<_>>(), physics, &mut report);
            let changed: Vec<String> =
                before.iter().zip(&ir.motions).filter(|(a, b)| a != b).map(|(a, _)| a.name.clone()).collect();
            assert!(report.to_string().contains(&format!("; {} of them are given blinks", changed.len())), "{report}");
            (changed, ir)
        };
        let blinked = |ir: CubismIr, eyes: &[&str]| blinked_with(ir, eyes, None);
        // Not one that moves them, holds them shut, is no resting motion, or is too short or too long.
        let (changed, done) = blinked(ir.clone(), &["P1"]);
        assert_eq!(changed, ["idle"]);
        let curve = |ir: &CubismIr, i: usize, id: &str| {
            ir.motions[i].curves.iter().find(|c| c.target == id).expect("a curve").keys.clone()
        };
        assert_eq!(curve(&done, 0, "P1"), blink_keys(0.8, 2.0));
        assert_eq!(curve(&done, 0, "P0"), curve(&ir, 0, "P0"));
        // One eye without a curve rests at its default, here shut, or where the scenery has it.
        let (changed, done) = blinked(ir.clone(), &["P0", "P1"]);
        assert_eq!(changed, ["idle", "idle1"]);
        assert_eq!(curve(&done, 0, "P0"), curve(&ir, 0, "P0"));
        let mut open = ir.clone();
        open.parameters[1].default = 0.5;
        let (changed, done) = blinked(open.clone(), &["P1"]);
        assert_eq!((changed, curve(&done, 1, "P1")), (vec!["idle".into(), "idle1".into()], blink_keys(0.5, 2.0)));
        open.motions.push(motion("effect", &[still(0.0), (0.0, 1.0)]));
        open.underlay = Some("effect".into());
        assert_eq!(blinked(open, &["P1"]).0, ["idle"]);

        // What only the scenery holds open shows by its curve, not at the default.
        let mut held = ir.clone();
        held.motions = vec![motion("idle", &[still(0.0)]), motion("effect", &[still(0.0), still(0.8)])];
        held.underlay = Some("effect".into());
        assert_eq!(blinked(held, &["P1"]).0, ["idle"]);
        // The one it rests in, whatever its name.
        let mut stand = ir.clone();
        stand.motions[4].name = "stand".into();
        stand.default_motion = Some("stand".into());
        assert_eq!(blinked(stand, &["P1"]).0, ["idle", "stand"]);
        // Physics would write over it.
        let outputs = vec![PhysicsOutput { destination: "P0".into(), ..Default::default() }];
        let swayed = Physics { groups: vec![PhysicsGroup { outputs, ..Default::default() }], ..Default::default() };
        assert_eq!(blinked_with(ir.clone(), &["P0", "P1"], Some(&swayed)).0, ["idle"]);

        // Not where it would shut more than an eye, on a canvas the mesh covers much of, or nothing in sight.
        let near = Canvas { size: (100.0, 80.0), ..ir.canvas };
        assert_eq!(blinked(CubismIr { canvas: near, ..ir.clone() }, &["P1"]).0, Vec::<String>::new());
        let hidden = vec![1.0, 1.0, 1.0, 0.0, 0.0, 0.0];
        assert_eq!(blinked(CubismIr { drawable_keyform_opacities: hidden, ..ir }, &["P1"]).0, Vec::<String>::new());
    }

    #[test]
    fn blinks_are_whole_and_a_few_seconds_apart_across_the_loop_too() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        let expected = [(0.0, 0.8), (0.6, 0.8), (0.75, 0.0), (0.8, 0.0), (1.0, 0.8)];
        let keys = blink_keys(0.8, 2.0);
        assert!(keys.iter().zip(expected).all(|(k, e)| near(k.time, e.0) && k.value == e.1 && !k.stepped), "{keys:?}");
        assert_eq!(keys.len(), expected.len());
        for duration in [2.0, 3.0, 5.9, 6.0, 13.8, 30.0, 600.0] {
            let keys = blink_keys(0.8, duration);
            assert!(keys.windows(2).all(|k| k[0].time < k[1].time), "{duration}");
            assert!(keys[0].time == 0.0 && keys[keys.len() - 1].time < duration, "{duration}");
            assert_eq!((keys[0].value, keys[keys.len() - 1].value), (0.8, 0.8));
            let shut: Vec<f32> = keys.iter().filter(|k| k.value == 0.0).map(|k| k.time).step_by(2).collect();
            let next = shut[1..].iter().copied().chain([shut[0] + duration]);
            for gap in shut.iter().zip(next).map(|(a, b)| b - a) {
                assert!((1.7..6.5).contains(&gap), "{duration}: {gap}");
            }
        }
    }

    #[test]
    fn a_folder_blinks_what_its_eye_blink_group_names() {
        let folder = Folder::complete("blink");
        // A canvas a hundred times as wide as the built one, which the mesh covers a quarter of.
        let mut moc = Builder::new().build();
        let scale = moc.windows(4).position(|b| b == 3792.0f32.to_le_bytes()).expect("pixels per unit");
        moc[scale..scale + 4].copy_from_slice(&37.92f32.to_le_bytes());
        folder.write("m.moc3", moc);
        folder.write(
            "idle.motion3.json",
            r#"{"Version":3,"Meta":{"Duration":4},"Curves":[
                {"Target":"Parameter","Id":"ParamAngleX","Segments":[0,10,0,4,10]}]}"#,
        );
        folder.write(
            "hero.model3.json",
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Motions":{"":[{"File":"idle.motion3.json"}]}},
                "Groups":[{"Name":"EyeBlink","Ids":["ParamAngleX"]}]}"#,
        );
        let (found, report) = folder.import();
        assert!(report.contains("1 resting motion(s) hold the eyes open from start to end; 1 of them"), "{report}");
        let mut model = GenericCubismModel::load(found.package.model.as_cubism().expect("cubism").clone(), "hero");
        let mut after = |ms| {
            model.update(std::time::Duration::from_millis(ms)).expect("update");
            model.parameter_value("ParamAngleX")
        };
        assert_eq!([after(1000), after(375), after(500)], [Some(10.0), Some(0.0), Some(10.0)]);

        // Scenery that moves the same parameter takes the held curve's place, and then nothing holds it.
        folder.write("effect.motion3.json", MOTION);
        let model3 = std::fs::read_to_string(folder.0.join("hero.model3.json")).expect("the model3");
        folder.write("hero.model3.json", model3.replace("[{\"File\"", r#"[{"File":"effect.motion3.json"},{"File""#));
        let (_, report) = folder.import();
        assert!(report.contains("taken for the model's scenery") && !report.contains("hold the eyes"), "{report}");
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
            "motion \"tap\" (\"a/tap.motion3.json\") was not recovered",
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
