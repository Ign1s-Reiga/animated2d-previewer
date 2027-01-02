//! Finding a Cubism model inside a Unity AssetBundle.
//!
//! This is discovery, not decoding: it says what is in the bundle and where,
//! and hands back the payloads. Turning MOC3 bytes into a model belongs to
//! `a2d-cubism`, and nothing downstream of here learns that the assets came
//! out of Unity at all (spec §2).
//!
//! # What a Cubism model looks like once Unity has packed it
//!
//! The editor's `.model3.json` is gone. What survives, verified against a real
//! 2022.3 bundle, is a set of `MonoBehaviour`s whose C# classes name their
//! roles:
//!
//! * `CubismMoc` — a `byte[]` holding the untouched `.moc3` payload.
//! * `CubismModel`, `CubismParameter`, `CubismPart`, `CubismDrawable` — the
//!   model split across one `GameObject` per element. The drawable and
//!   parameter names live on those objects, not in the MOC3 wrapper.
//! * `CubismFadeMotionData` — one per motion. It keeps the path of the
//!   `.motion3.json` it was built from and the parameter curves themselves, so
//!   it is what `import_bundle` recovers motions from (see `fade_motion`).
//! * `CubismFadeMotionList` — the index tying those to their clips.
//! * `CubismPhysicsController` — the physics rig, as serialized fields (see
//!   `physics`). There is no `.physics3.json` in a bundle.
//!
//! The same motions also exist as Unity `AnimationClip`s. Shipping bundles often
//! hold *only* those, compressed, with no fade data at all; `import_bundle`
//! decodes such a clip itself (see `clip_motion`) and uses the fade data when
//! there is some. Textures become `Texture2D`. The bundle's own container table
//! maps each of these back to the path it was authored under.

mod clip_motion;
mod drivers;
mod fade_motion;
mod handover;
mod hit_area;
mod look;
mod physics;

use std::collections::{HashMap, HashSet};

use a2d_core::ir::cubism::{CubismIr, Motion, Physics};
use a2d_core::{DecodeError, Degradation, LoadReport};
use a2d_pack::manifest::TextureEntry as PackTextureEntry;
use a2d_pack::package::TextureFile;
use a2d_pack::Package;

use crate::cubism::{decode_moc, dedupe_names, motion_stem, record_warnings};
use crate::png::encode_png;
use a2d_unity::{
    animator_controller_pptr, animator_hierarchy_paths, behaviour_body, behaviour_owner_id, behaviour_owner_name,
    AnimationClip, AnimatorController, Bundle, ClassId, Inventory, ObjectInfo, PPtr, Reader, SerializedFile,
};

/// The `.moc3` payload plus how it was found.
#[derive(Debug, Clone)]
pub struct MocPayload {
    /// Name of the `CubismMoc` object, which is normally the character's.
    pub name: String,
    /// Path the asset was authored under, when the bundle still records it.
    pub asset_path: Option<String>,
    /// Format version from the MOC3 header.
    pub version: u8,
    pub bytes: Vec<u8>,
}

/// One motion, as Unity left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MotionEntry {
    pub name: String,
    pub asset_path: Option<String>,
    /// Whether a matching `CubismFadeMotionData` was found beside the clip.
    /// When it was, the motion is recovered from that; otherwise from the
    /// clip's own compressed curves.
    pub has_fade_data: bool,
}

/// A texture page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureEntry {
    pub name: String,
    pub asset_path: Option<String>,
}

/// Everything found in one bundle.
#[derive(Debug, Clone)]
pub struct CubismInventory {
    /// The exact player revision the bundle was built with.
    pub unity_revision: String,
    /// Total objects in the serialized file.
    pub object_count: usize,
    pub moc: Option<MocPayload>,
    pub textures: Vec<TextureEntry>,
    pub motions: Vec<MotionEntry>,
    /// Names of `AnimatorController` objects, which sequence the motions.
    pub animator_controllers: Vec<String>,
    /// `GameObject` count, which is the size of the model's element hierarchy.
    pub game_objects: usize,
    pub parameters: usize,
    pub parts: usize,
    pub drawables: usize,
    /// Fade motion entries that name their original `.motion3.json`.
    pub fade_sources: Vec<String>,
    /// The physics rig recovered from the model's `CubismPhysicsController`.
    /// `None` when the bundle has none or it could not be recovered; the
    /// report says which.
    pub physics: Option<Physics>,
    /// The look-at rig recovered from the model's look components, before it
    /// is checked against the model's parameters (import does that). `None`
    /// when the bundle has none or it could not be recovered; the report says
    /// which.
    pub look: Option<a2d_core::ir::cubism::LookRig>,
    /// The hit areas bound to the model's drawables. Empty when the bundle has
    /// none, or when the MOC3 did not parse so there was nothing to bind to.
    pub hit_areas: Vec<a2d_core::ir::cubism::HitArea>,
    /// The model's drawable IDs, so a hit area can be shown by the name
    /// `hit_test` returns. Empty when the MOC3 did not parse.
    pub drawable_ids: Vec<String>,
}

impl CubismInventory {
    /// Whether enough was found to be worth reconstructing.
    pub fn is_cubism(&self) -> bool {
        self.moc.is_some()
    }
}

/// The MOC3 magic and the version byte that follows it.
const MOC3_MAGIC: &[u8; 4] = b"MOC3";

/// Reads a bundle and reports the Cubism assets in it.
pub fn inspect_bundle(bytes: &[u8], report: &mut LoadReport) -> Result<CubismInventory, DecodeError> {
    let (inventory, scan) = inspect_scanned(bytes, report)?;
    drivers::note_scan(&scan, report);
    Ok(inventory)
}

/// [`inspect_bundle`] without the runtime-driver notes, which are returned as
/// the scan they come from so that `import_bundle` can check the look rig
/// against the model before saying what became of it.
fn inspect_scanned(bytes: &[u8], report: &mut LoadReport) -> Result<(CubismInventory, drivers::Scan), DecodeError> {
    let bundle = Bundle::parse(bytes)?;
    let node = bundle.nodes.iter().find(|n| n.is_serialized()).ok_or_else(|| DecodeError::Reconstruction {
        game: "unity_cubism".into(),
        message: format!(
            "the bundle holds no serialized file, only {:?}",
            bundle.nodes.iter().map(|n| &n.path).collect::<Vec<_>>()
        ),
    })?;
    let file = SerializedFile::parse(bundle.node_data(node)?)?;
    let inventory = Inventory::build(&file);

    let moc = read_moc(&file, &inventory, report)?;

    let textures = inventory
        .by_class(ClassId::TEXTURE_2D)
        .map(|o| TextureEntry {
            name: o.name.clone().unwrap_or_else(|| format!("texture#{}", o.path_id)),
            asset_path: o.asset_path.clone(),
        })
        .collect();

    // Fade data names the `.motion3.json` a clip came from; matching them lets
    // the report say which motions kept their provenance.
    let fade_sources: Vec<String> =
        inventory.by_script("CubismFadeMotionData").filter_map(|o| motion3_path(&file, o)).collect();

    let motions = inventory
        .by_class(ClassId::ANIMATION_CLIP)
        .map(|o| {
            let name = o.name.clone().unwrap_or_else(|| format!("clip#{}", o.path_id));
            let has_fade_data = fade_sources.iter().any(|p| names_clip(p, &name));
            MotionEntry { name, asset_path: o.asset_path.clone(), has_fade_data }
        })
        .collect();

    let animator_controllers = inventory
        .by_class(ClassId::ANIMATOR_CONTROLLER)
        .map(|o| o.name.clone().unwrap_or_else(|| format!("controller#{}", o.path_id)))
        .collect();

    let physics = recover_physics(&file, &inventory, report);
    let mut scan = drivers::scan(&file, &inventory);
    // The same check import runs against the model, so that inspecting a bundle
    // and importing it report one outcome. A payload that does not parse is
    // import's error to report; the rig is then left as recovered.
    let mut drawable_ids = Vec::new();
    if let Some(parsed) = moc.as_ref().and_then(|m| a2d_cubism::Moc3::parse(&m.bytes).ok()) {
        scan.validate_look(&parsed.parameters);
        scan.resolve_hit_areas(&parsed.drawable_ids);
        drawable_ids = parsed.drawable_ids.clone();
    }

    let out = CubismInventory {
        unity_revision: bundle.unity_revision.clone(),
        object_count: inventory.objects.len(),
        moc,
        textures,
        motions,
        animator_controllers,
        game_objects: inventory.by_class(ClassId::GAME_OBJECT).count(),
        parameters: inventory.by_script("CubismParameter").count(),
        parts: inventory.by_script("CubismPart").count(),
        drawables: inventory.by_script("CubismDrawable").count(),
        fade_sources,
        physics,
        look: scan.look.clone(),
        hit_areas: scan.hit_areas.clone(),
        drawable_ids,
    };

    if out.moc.is_none() {
        report.warn(Degradation::MissingReference { kind: "CubismMoc".into(), name: "the model payload".into() });
    }
    if out.textures.is_empty() {
        report.warn(Degradation::MissingReference { kind: "texture".into(), name: "any Texture2D".into() });
    }
    Ok((out, scan))
}

/// Pulls the `.moc3` bytes out of the `CubismMoc` behaviour.
///
/// The class is a `ScriptableObject` with one `byte[]` field, so after the
/// standard behaviour header and its name comes a length and then the payload,
/// untouched from the editor.
fn read_moc(
    file: &SerializedFile,
    inventory: &Inventory,
    report: &mut LoadReport,
) -> Result<Option<MocPayload>, DecodeError> {
    let mut found = inventory.by_script("CubismMoc");
    let Some(info) = found.next() else { return Ok(None) };
    if found.next().is_some() {
        // Two models in one bundle is not something this understands; saying so
        // beats picking one and being quietly wrong.
        report.warn(Degradation::Note("the bundle holds more than one CubismMoc; only the first is read".into()));
    }

    let object = file
        .objects
        .iter()
        .find(|o| o.path_id == info.path_id)
        .ok_or_else(|| DecodeError::corrupt("the CubismMoc object vanished between passes".to_string()))?;
    let data = file.object_data(object)?;

    // Header: PPtr m_GameObject (12) + m_Enabled (1, aligned to 4) + PPtr
    // m_Script (12) + m_Name (length-prefixed, padded) + the array length.
    let name_len_at = 12 + 4 + 12;
    let name_len = read_i32(data, name_len_at)?;
    if !(0..=4096).contains(&name_len) {
        return Err(DecodeError::corrupt(format!("the CubismMoc name declares {name_len} bytes")));
    }
    let after_name = name_len_at + 4 + name_len as usize;
    let payload_len_at = (after_name + 3) & !3; // the string is padded to four
    let payload_len = read_i32(data, payload_len_at)?;
    if payload_len <= 0 {
        return Err(DecodeError::corrupt(format!("the CubismMoc payload declares {payload_len} bytes")));
    }
    let start = payload_len_at + 4;
    let end = start.checked_add(payload_len as usize).filter(|e| *e <= data.len()).ok_or_else(|| {
        DecodeError::corrupt(format!(
            "the CubismMoc payload claims {payload_len} bytes at {start}, past the {} the object holds",
            data.len()
        ))
    })?;
    let bytes = data[start..end].to_vec();

    if bytes.len() < 8 || &bytes[..4] != MOC3_MAGIC {
        return Err(DecodeError::Reconstruction {
            game: "unity_cubism".into(),
            message: format!(
                "the CubismMoc payload does not start with the MOC3 magic (found {:02x?}); \
                 the field layout of this Cubism SDK build is not the one read here",
                &bytes[..bytes.len().min(4)]
            ),
        });
    }
    let version = bytes[4];

    Ok(Some(MocPayload {
        name: info.name.clone().unwrap_or_else(|| "model".into()),
        asset_path: info.asset_path.clone(),
        version,
        bytes,
    }))
}

/// The `.motion3.json` path a `CubismFadeMotionData` records: its first field
/// after the behaviour's own name.
fn motion3_path(file: &SerializedFile, info: &ObjectInfo) -> Option<String> {
    let object = file.objects.iter().find(|o| o.path_id == info.path_id)?;
    let (mut body, _) = behaviour_body(file, object).ok()?;
    let text = body.string().ok()?;
    text.contains(".motion3.json").then_some(text)
}

/// The lower-cased file stem of a motion source path, which is what a clip is
/// matched on: `Assets/x/Hero_idle.motion3.json` is `hero_idle`.
fn source_stem(path: &str) -> String {
    motion_stem(path, "").to_ascii_lowercase()
}

/// Whether a source path names a given clip: an exact, case-insensitive match
/// of file stems. Unity lower-cases container paths but keeps the authored
/// casing inside the asset, so `Hero_idle` matches `.../hero_idle.motion3.json`
/// while `idle` does not match `idle_02.motion3.json`.
fn names_clip(path: &str, clip: &str) -> bool {
    source_stem(path) == clip.to_ascii_lowercase()
}

fn read_i32(data: &[u8], at: usize) -> Result<i32, DecodeError> {
    let slice = data
        .get(at..at + 4)
        .ok_or_else(|| DecodeError::corrupt(format!("wanted four bytes at {at}, the object holds {}", data.len())))?;
    let b: [u8; 4] = slice.try_into().unwrap_or([0; 4]);
    Ok(i32::from_le_bytes(b))
}

/// Reconstructs a loadable package from a bundle.
///
/// This is the whole of spec §8's "asset discovery and reconstruction" for
/// `unity_cubism`: find the model, decode it, decode its texture pages, and
/// write both into the shape the viewer loads. Nothing downstream learns that
/// any of it came out of Unity.
///
/// Motions are recovered from the `CubismFadeMotionData` behaviours, which keep
/// each motion's parameter curves, and, for every `AnimationClip` with no
/// matching fade data, from the clip itself. A motion that cannot be decoded is
/// reported through `report` and the model still loads.
pub fn import_bundle(bytes: &[u8], report: &mut LoadReport) -> Result<Package, DecodeError> {
    let (inventory, scan) = inspect_scanned(bytes, report)?;
    let physics = inventory.physics;
    let moc = inventory.moc.ok_or_else(|| DecodeError::Reconstruction {
        game: "unity_cubism".into(),
        message: "the bundle holds no CubismMoc, so there is no model to reconstruct".into(),
    })?;

    let (mut model, source_format) = decode_moc(&moc.bytes, report)?;
    // Already checked against this model's parameters while inspecting (a rig
    // naming one the model lacks would make the package writer refuse the
    // whole model); what is left is usable.
    model.look = scan.look.clone();
    model.hit_areas = scan.hit_areas.clone();
    drivers::note_scan(&scan, report);

    let bundle = Bundle::parse(bytes)?;
    let node = bundle.nodes.iter().find(|n| n.is_serialized()).ok_or_else(|| DecodeError::Reconstruction {
        game: "unity_cubism".into(),
        message: "the bundle holds no serialized file".into(),
    })?;
    let file = SerializedFile::parse(bundle.node_data(node)?)?;

    let inventory = Inventory::build(&file);
    let set = recover_motions(&file, &inventory, &model, report);
    let recovered = recover_handovers(&file, &inventory, &set, report);
    model.motions = set.motions;
    model.default_motion = recovered.default_motion;
    model.handovers = recovered.handovers;
    // Physics was recovered once, while inspecting, so its notes are not
    // reported twice.
    let importer = crate::games::Importer::UnityCubism;
    let mut package = crate::cubism::package(model, physics, moc.name.clone(), source_format, importer, report);

    // Texture pages. Unity stores these block-compressed, so they are decoded
    // and re-encoded as PNG: a package holds pages the viewer can read without
    // knowing anything about Unity's formats.
    add_pages(&mut package, a2d_unity::read_textures(&file)?, report)?;

    record_warnings(&mut package, report);
    Ok(package)
}

/// Writes a bundle's textures into `package` as its pages.
///
/// Drawables name pages by number, but a bundle stores its textures in object
/// order. With several pages they are sorted by the number in `texture_NN`;
/// when the names do not count from 0 without a gap, object order is kept and
/// reported.
fn add_pages(
    package: &mut Package,
    mut textures: Vec<a2d_unity::Texture>,
    report: &mut LoadReport,
) -> Result<(), DecodeError> {
    if textures.len() > 1 {
        let number = |name: &str| {
            let digits = name.strip_prefix("texture_")?;
            digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse::<u32>().ok()).flatten()
        };
        let numbers: Option<std::collections::HashSet<u32>> = textures.iter().map(|t| number(&t.name)).collect();
        // All different and all below the count: exactly 0, 1, 2 and so on. With a
        // gap, a page would land in a slot other than its own number.
        if numbers.is_some_and(|n| n.len() == textures.len() && n.iter().all(|i| (*i as usize) < textures.len())) {
            textures.sort_by_key(|t| number(&t.name));
        } else {
            report.warn(Degradation::Note(
                "the texture names do not number the pages from 0 without a gap; \
                 they are kept in bundle order, which is unconfirmed"
                    .into(),
            ));
        }
    }
    let mut names: Vec<String> = textures.iter().enumerate().map(|(i, t)| sanitize(&t.name, i)).collect();
    let distinct: std::collections::HashSet<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
    if distinct.len() < names.len() {
        // A page is looked up by its file name, so sharing one shows the wrong image.
        names = (0..names.len()).map(|i| format!("texture_{i:02}")).collect();
    }
    for (texture, name) in textures.into_iter().zip(names) {
        let name = format!("{name}.png");
        let png = encode_png(texture.width, texture.height, &texture.rgba, &name)?;
        package.manifest.textures.push(PackTextureEntry {
            file: name.clone(),
            size: Some([texture.width, texture.height]),
            // Cubism atlases are straight alpha, not premultiplied.
            premultiplied_alpha: false,
        });
        package.textures.push(TextureFile { file: name, bytes: png });
    }
    if package.textures.is_empty() {
        report.warn(Degradation::MissingReference { kind: "texture".into(), name: "any Texture2D".into() });
    }
    Ok(())
}

/// The default motion and handovers of a bundle, found without assembling a
/// package, and the notes about how they were found.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HandoverInspection {
    pub default_motion: Option<String>,
    pub handovers: Vec<a2d_core::ir::cubism::MotionHandover>,
    /// Why a controller, a state or a handover was not read. Only notes about
    /// the controller: motion recovery's own notes are not included.
    pub notes: Vec<Degradation>,
}

/// Recovers the default motion and handovers the way `import_bundle` does, but
/// stops there: it decodes the bundle's motions (clips and fade data) and its
/// animator controller, and builds no textures and no package.
pub fn inspect_handovers(bytes: &[u8]) -> Result<HandoverInspection, DecodeError> {
    let bundle = Bundle::parse(bytes)?;
    let node = bundle.nodes.iter().find(|n| n.is_serialized()).ok_or_else(|| DecodeError::Reconstruction {
        game: "unity_cubism".into(),
        message: "the bundle holds no serialized file".into(),
    })?;
    let file = SerializedFile::parse(bundle.node_data(node)?)?;
    let inventory = Inventory::build(&file);
    // Motion recovery's notes belong to the motions, which `inspect` lists itself.
    // Only names and durations are used here, so no model is needed to tell
    // part curves apart.
    let set = recover_motions(&file, &inventory, &CubismIr::default(), &mut LoadReport::new());
    let mut notes = LoadReport::new();
    let recovered = recover_handovers(&file, &inventory, &set, &mut notes);
    Ok(HandoverInspection {
        default_motion: recovered.default_motion,
        handovers: recovered.handovers,
        notes: notes.warnings().to_vec(),
    })
}

/// What motion recovery found: the motions, and for each `AnimationClip` object
/// (by path id) the motion it became.
struct MotionSet {
    motions: Vec<Motion>,
    /// Clip object to the final (de-duplicated) name of its motion, so a
    /// controller's clip pointer is followed to its motion without comparing
    /// strings.
    by_clip: HashMap<i64, String>,
    /// Clip objects set aside because fade data supplied their motion.
    fade_covered: HashSet<i64>,
}

/// Follows each of a controller's clip pointers to the motion it became, or
/// says why it became none.
fn resolve_clips<'a>(
    pointers: &[PPtr],
    set: &'a MotionSet,
) -> Vec<Result<handover::ClipMotion<'a>, handover::ClipGap>> {
    use handover::ClipGap;
    pointers
        .iter()
        .map(|pointer| {
            if !pointer.is_local() {
                return Err(ClipGap::OtherFile);
            }
            match set.by_clip.get(&pointer.path_id) {
                Some(name) => set
                    .motions
                    .iter()
                    .find(|m| &m.name == name)
                    .map(|m| handover::ClipMotion { name: &m.name, duration: m.duration })
                    .ok_or(ClipGap::NotConverted),
                None if set.fade_covered.contains(&pointer.path_id) => Err(ClipGap::FromFadeData),
                None => Err(ClipGap::NotConverted),
            }
        })
        .collect()
}

/// Reads the default motion and the handovers from the model's controller.
///
/// The controller is the one the model's `Animator` component points at; with
/// no such pointer, a bundle holding exactly one controller uses it. Several
/// candidates and no way to choose is a note, never a pick. A controller clip
/// is followed to its motion through the `AnimationClip` object it points at.
fn recover_handovers(
    file: &SerializedFile,
    inventory: &Inventory,
    set: &MotionSet,
    report: &mut LoadReport,
) -> handover::Recovered {
    let Some(path_id) = pick_controller(file, inventory, report) else { return handover::Recovered::default() };
    let label = inventory
        .objects
        .iter()
        .find(|o| o.path_id == path_id)
        .and_then(|o| o.name.clone())
        .unwrap_or_else(|| format!("controller#{path_id}"));
    let parsed = file
        .find_object(path_id)
        .ok_or_else(|| DecodeError::corrupt("the controller vanished between passes".to_string()))
        .and_then(|o| AnimatorController::parse(file.object_data(o)?));
    let controller = match parsed {
        Ok(c) => c,
        Err(error) => {
            report.note(format!("controller {label:?} was not decoded, so no default motion or handovers: {error}"));
            return handover::Recovered::default();
        }
    };
    handover::recover(&controller, &resolve_clips(&controller.clips, set), report)
}

/// The path id of the controller to read, or `None` after saying why there is
/// none. A bundle with no controller says nothing: `inspect` lists them.
fn pick_controller(file: &SerializedFile, inventory: &Inventory, report: &mut LoadReport) -> Option<i64> {
    let controllers: Vec<i64> = inventory.by_class(ClassId::ANIMATOR_CONTROLLER).map(|o| o.path_id).collect();
    if controllers.is_empty() {
        return None;
    }
    let mut referenced: Vec<i64> = Vec::new();
    let mut foreign: Vec<String> = Vec::new();
    for info in inventory.by_class(ClassId::ANIMATOR) {
        let pointer = file
            .find_object(info.path_id)
            .ok_or_else(|| DecodeError::corrupt("an Animator vanished between passes".to_string()))
            .and_then(|o| animator_controller_pptr(file.object_data(o)?));
        match pointer {
            // An Animator with no controller names nothing and conflicts with nothing.
            Ok(p) if p.is_null() => {}
            Ok(p) if p.is_local() && controllers.contains(&p.path_id) => {
                if !referenced.contains(&p.path_id) {
                    referenced.push(p.path_id);
                }
            }
            Ok(p) => foreign.push(if p.is_local() {
                match inventory.objects.iter().find(|o| o.path_id == p.path_id) {
                    Some(o) => format!("a {}", o.type_label()),
                    None => "an object the bundle does not hold".to_string(),
                }
            } else {
                "an object in another file".to_string()
            }),
            Err(error) => report.note(format!("an Animator component was not read: {error}")),
        }
    }
    pick_among(&controllers, &referenced, &foreign, report)
}

/// The choice of [`pick_controller`], apart from the bundle: `referenced` are
/// the controllers an Animator names, `foreign` what the other pointers name
/// instead, `all` every controller there is.
fn pick_among(all: &[i64], referenced: &[i64], foreign: &[String], report: &mut LoadReport) -> Option<i64> {
    // A pointer at something that is not a controller of this bundle (an
    // override controller, an object in another file) means the model plays
    // something this does not read; the only controller is not its stand-in.
    if !foreign.is_empty() {
        report.note(format!(
            "an Animator's controller pointer names {} rather than an AnimatorController of this bundle; \
             no default motion or handovers are recovered",
            foreign.join(", ")
        ));
        return None;
    }
    match (referenced, all) {
        ([one], _) => Some(*one),
        ([], [one]) => {
            report.note("no Animator names the bundle's only controller; it is read anyway");
            Some(*one)
        }
        ([], _) => {
            report.note(format!(
                "the bundle holds {} controllers and no Animator names one; no default motion or handovers are recovered",
                all.len()
            ));
            None
        }
        (several, _) => {
            report.note(format!(
                "the model's Animator components name {} different controllers; no default motion or handovers are recovered",
                several.len()
            ));
            None
        }
    }
}

/// Recovers the physics rig from the model's `CubismPhysicsController`.
///
/// A bundle with no controller simply has no physics and says nothing. Every
/// other way of coming up empty is reported: a body that fits no known layout,
/// a controller the source had switched off, a second controller (the first is
/// used), and whatever conversion had to drop.
///
/// A disabled controller (`m_Enabled` is 0) is not recovered, on the assumption
/// that the source ran with no physics (unverified: an older SDK may still run
/// it), and it is reported as a failing note, not as information. The body is still decoded first, so a
/// layout change is reported either way.
fn recover_physics(file: &SerializedFile, inventory: &Inventory, report: &mut LoadReport) -> Option<Physics> {
    let mut controllers = inventory.by_script("CubismPhysicsController");
    let info = controllers.next()?;
    if controllers.next().is_some() {
        report.note("the bundle holds more than one CubismPhysicsController; only the first is read");
    }
    let label = info.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("physics#{}", info.path_id));
    let Some(object) = file.find_object(info.path_id) else {
        report.note(format!("physics controller {label:?} vanished between passes; physics is not recovered"));
        return None;
    };
    let raw = match behaviour_body(file, object).and_then(|(body, _)| physics::decode(&body)) {
        Ok(raw) => raw,
        Err(error) => {
            report.note(format!("physics controller {label:?} was not recovered: {error}"));
            return None;
        }
    };
    // `m_Enabled` is the byte right after the owner's `PPtr` (12 bytes).
    let enabled = file.object_data(object).ok().and_then(|data| data.get(12).copied());
    physics_if_enabled(&raw, enabled, &label, report)
}

/// The enabled-switch decision of [`recover_physics`], apart from the bundle.
fn physics_if_enabled(
    raw: &physics::RawRig,
    enabled: Option<u8>,
    label: &str,
    report: &mut LoadReport,
) -> Option<Physics> {
    if enabled == Some(0) {
        // A note, not information: an older SDK may still run a disabled controller
        // through an update controller, so "disabled means no physics" is not
        // established (docs/cubism-physics.md).
        report.note(format!(
            "physics controller {label:?} is disabled in the source (m_Enabled is 0); it is not recovered, \
             assuming the source ran without physics"
        ));
        return None;
    }
    physics::to_physics(raw, report)
}

/// Decodes every `CubismFadeMotionData` into a motion.
///
/// One that fails is reported by name and left out; the others are unaffected.
/// The result is sorted by name, with duplicate names made unique, so the
/// package serializes the same way on every run.
///
/// The set also records which `AnimationClip` object became which motion.
/// `model` supplies the ids that tell fade data's part curves apart.
fn recover_motions(
    file: &SerializedFile,
    inventory: &Inventory,
    model: &CubismIr,
    report: &mut LoadReport,
) -> MotionSet {
    let items = inventory.by_script("CubismFadeMotionData").map(|info| {
        let label = info.name.clone().unwrap_or_else(|| format!("fade#{}", info.path_id));
        let body = file
            .objects
            .iter()
            .find(|o| o.path_id == info.path_id)
            .ok_or_else(|| DecodeError::corrupt("the fade motion object vanished between passes".to_string()))
            .and_then(|object| behaviour_body(file, object));
        (label, body)
    });
    let (mut motions, covered) = motions_from_bodies(items, model, report);
    let from_clips = clip_motions(file, inventory, &covered, report);
    let by_clip = merge_motions(&mut motions, from_clips, report);
    let fade_covered = inventory
        .by_class(ClassId::ANIMATION_CLIP)
        .filter(|o| is_covered(&covered, &o.name.clone().unwrap_or_else(|| format!("clip#{}", o.path_id))))
        .map(|o| o.path_id)
        .collect();
    MotionSet { motions, by_clip, fade_covered }
}

/// Adds clip-derived motions to the fade-derived ones and puts the whole list
/// in its final, deterministic order with unique names.
///
/// The stable sort keeps bundle order between equal names, so the result is
/// the same on every run.
fn merge_motions(
    motions: &mut Vec<Motion>,
    from_clips: Vec<(i64, Motion)>,
    report: &mut LoadReport,
) -> HashMap<i64, String> {
    if from_clips.is_empty() {
        return HashMap::new();
    }
    let mut all: Vec<(Option<i64>, Motion)> = motions.drain(..).map(|m| (None, m)).collect();
    all.extend(from_clips.into_iter().map(|(id, m)| (Some(id), m)));
    all.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    let mut names: Vec<String> = all.iter().map(|(_, m)| m.name.clone()).collect();
    dedupe_names(&mut names, report);
    let mut by_clip = HashMap::new();
    for ((id, mut motion), name) in all.into_iter().zip(names) {
        motion.name = name.clone();
        if let Some(id) = id {
            by_clip.insert(id, name);
        }
        motions.push(motion);
    }
    by_clip
}

/// Whether a clip's own name is among the lower-cased stems of fade motions
/// that decoded.
fn is_covered(covered: &HashSet<String>, clip: &str) -> bool {
    covered.contains(&clip.to_ascii_lowercase())
}

/// The hierarchy the clips' parameter curves bind against: the subtree of the
/// one enabled `Animator`, provided that `Animator` sits on the `GameObject`
/// that carries the `CubismModel`. The reason is returned when it cannot be
/// vouched for.
fn model_hierarchy(file: &SerializedFile, inventory: &Inventory) -> Result<HashSet<String>, String> {
    let found = animator_hierarchy_paths(file).map_err(|e| e.to_string())?;
    let on_model = inventory
        .by_script("CubismModel")
        .filter_map(|o| file.find_object(o.path_id))
        .any(|o| matches!(behaviour_owner_id(file, o), Ok(Some(id)) if id == found.game_object));
    if on_model {
        Ok(found.paths)
    } else {
        Err("the Animator's GameObject does not carry the CubismModel".to_string())
    }
}

/// Attaches the model's hierarchy to the name table when it can be vouched
/// for; otherwise nothing is claimed about unmatched bindings and the reason
/// comes back.
fn with_model_hierarchy(
    names: clip_motion::NameTable,
    file: &SerializedFile,
    inventory: &Inventory,
) -> (clip_motion::NameTable, Option<String>) {
    match model_hierarchy(file, inventory) {
        Ok(paths) => names.with_hierarchy(&paths),
        Err(reason) => (names, Some(reason)),
    }
}

/// One note, when bindings that match no parameter were reported (more
/// `MissingReference` entries than `before`) while the hierarchy was not
/// attached: they could not be told apart from bindings to absent objects.
fn note_unread_hierarchy(report: &mut LoadReport, before: usize, reason: Option<&str>) {
    let Some(reason) = reason else { return };
    let missing = report.warnings().iter().filter(|w| matches!(w, Degradation::MissingReference { .. })).count();
    if missing > before {
        report.note(format!(
            "clip bindings to objects absent from the prefab could not be told apart from other unmatched bindings: {reason}"
        ));
    }
}

/// Decodes every `AnimationClip` that has no matching fade data.
///
/// Parameter names come from the `GameObject` that carries each
/// `CubismParameter`, because a clip names its targets only by hash. A clip that
/// fails is reported by name and the others are unaffected.
fn clip_motions(
    file: &SerializedFile,
    inventory: &Inventory,
    covered: &HashSet<String>,
    report: &mut LoadReport,
) -> Vec<(i64, Motion)> {
    let pending: Vec<&ObjectInfo> = inventory
        .by_class(ClassId::ANIMATION_CLIP)
        .filter(|o| {
            let name = o.name.clone().unwrap_or_else(|| format!("clip#{}", o.path_id));
            !is_covered(covered, &name)
        })
        .collect();
    if pending.is_empty() {
        return Vec::new();
    }

    let mut ids: Vec<String> = Vec::new();
    let mut unnamed = 0usize;
    for info in inventory.by_script("CubismParameter") {
        let owner = file
            .find_object(info.path_id)
            .ok_or_else(|| DecodeError::corrupt("a CubismParameter vanished between passes".to_string()))
            .and_then(|object| behaviour_owner_name(file, object));
        match owner {
            Ok(Some(name)) if !name.is_empty() => ids.push(name),
            _ => unnamed += 1,
        }
    }
    if unnamed > 0 {
        report.note(format!(
            "{unnamed} CubismParameter(s) have no readable owner name, so clip curves aimed at them cannot be matched"
        ));
    }
    // An unreadable owner is left out; a curve bound to it is then reported as
    // on a part not named in this bundle.
    let part_ids: Vec<String> = inventory
        .by_script("CubismPart")
        .filter_map(|info| {
            let object = file.find_object(info.path_id)?;
            behaviour_owner_name(file, object).ok().flatten().filter(|n| !n.is_empty())
        })
        .collect();
    let (names, hierarchy_reason) = match clip_motion::NameTable::new(ids.iter().map(String::as_str)) {
        // Without the whole model hierarchy nothing is claimed about a binding
        // that matches no parameter: it stays a failing entry.
        Ok(names) => with_model_hierarchy(names.with_parts(part_ids.iter().map(String::as_str)), file, inventory),
        Err(error) => {
            report.note(format!("{} AnimationClip(s) were not recovered: {error}", pending.len()));
            return Vec::new();
        }
    };
    let fades_may_be_authored = drivers::fades_may_be_authored(file, inventory);
    let script_class =
        |p: PPtr| p.is_local().then(|| inventory.script(p.path_id)).flatten().map(|s| s.class_name.clone());

    let missing_before = report.warnings().iter().filter(|w| matches!(w, Degradation::MissingReference { .. })).count();
    let mut motions = Vec::new();
    for info in pending {
        let label = info.name.clone().unwrap_or_else(|| format!("clip#{}", info.path_id));
        let clip = file
            .find_object(info.path_id)
            .ok_or_else(|| DecodeError::corrupt("the AnimationClip vanished between passes".to_string()))
            .and_then(|object| AnimationClip::parse(file.object_data(object)?));
        match clip {
            Ok(clip) => {
                if let Some(motion) =
                    clip_motion::to_motion(&clip, &names, &script_class, fades_may_be_authored, report)
                {
                    motions.push((info.path_id, motion));
                }
            }
            Err(error) => report.note(format!("motion {label:?} was not recovered from its AnimationClip: {error}")),
        }
    }
    note_unread_hierarchy(report, missing_before, hierarchy_reason.as_deref());
    motions
}

/// The part of motion recovery that needs no bundle: each item is a label and
/// either a body reader with its behaviour name, or the error that kept it
/// from being read.
fn motions_from_bodies<'a>(
    items: impl IntoIterator<Item = (String, Result<(Reader<'a>, String), DecodeError>)>,
    model: &CubismIr,
    report: &mut LoadReport,
) -> (Vec<Motion>, HashSet<String>) {
    let mut decoded = Vec::new();
    for (label, body) in items {
        let result = body.and_then(|(body, name)| Ok((name, fade_motion::decode(&body)?)));
        match result {
            Ok((behaviour_name, fade)) => {
                let stem = motion_stem(&fade.motion_name, &behaviour_name);
                decoded.push((stem, fade));
            }
            Err(error) => report.note(format!("motion {label:?} was not recovered: {error}")),
        }
    }
    decoded.sort_by(|a, b| (&a.0, &a.1.motion_name).cmp(&(&b.0, &b.1.motion_name)));

    let mut names: Vec<String> = decoded.iter().map(|(stem, _)| stem.clone()).collect();
    dedupe_names(&mut names, report);

    let mut motions: Vec<Motion> =
        decoded.iter().zip(names).map(|((_, fade), name)| fade_motion::to_motion(fade, name, report)).collect();
    for motion in &mut motions {
        fade_motion::split_part_curves(motion, model);
    }
    motions.sort_by(|a, b| a.name.cmp(&b.name));
    // Only motions that actually decoded cover a clip, so a clip whose fade
    // data is unreadable falls back to its own curves.
    let covered = decoded.iter().map(|(stem, _)| stem.to_ascii_lowercase()).collect();
    (motions, covered)
}

/// A file name that is safe to write and stable across runs.
///
/// Unity object names are arbitrary strings; a package's file names end up on
/// disk, so anything outside a conservative set is replaced rather than
/// escaped. An empty result falls back to the page's index so two pages never
/// collide on one name.
fn sanitize(name: &str, index: usize) -> String {
    let cleaned: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        format!("texture_{index:02}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_is_matched_to_its_source_regardless_of_case() {
        let path = "Assets/.../motions/Hero_idle.motion3.json";
        assert!(names_clip(path, "Hero_idle"));
        assert!(names_clip(path, "hero_idle"), "container paths are lower-cased");
        assert!(!names_clip(path, "Hero_smile"));
        assert!(!names_clip("x/idle_02.motion3.json", "idle"), "a prefix is not a match");
        assert!(!names_clip("x/my_idle.motion3.json", "idle"), "nor is a suffix");
    }

    #[test]
    fn reading_past_an_object_is_an_error_and_never_a_panic() {
        assert!(read_i32(&[1, 2], 0).is_err());
        assert!(read_i32(&[1, 2, 3, 4], 2).is_err());
        assert_eq!(read_i32(&[1, 0, 0, 0], 0).unwrap(), 1);
    }

    fn cubism_package(motions: Vec<a2d_core::ir::cubism::Motion>) -> Package {
        let ir = a2d_core::ir::cubism::CubismIr { motions, ..Default::default() };
        Package::from_cubism(ir, "m", "cubism-moc3-v3")
    }

    #[test]
    fn only_information_is_recorded_as_a_note_and_everything_else_as_a_warning() {
        let mut package = cubism_package(Vec::new());
        let mut report = LoadReport::new();
        report.info("an information line");
        report.note("a note that may describe a loss");
        report.warn(Degradation::MissingReference { kind: "texture".into(), name: "any Texture2D".into() });
        record_warnings(&mut package, &report);
        assert_eq!(package.manifest.import_notes, vec!["an information line".to_string()]);
        assert_eq!(
            package.manifest.import_warnings,
            vec!["a note that may describe a loss".to_string(), "missing texture: any Texture2D".to_string()]
        );
    }

    #[test]
    fn unresolved_motion_targets_are_not_persisted_because_they_are_rederived() {
        use a2d_core::ir::cubism::{Motion, MotionCurve};
        let motion = Motion {
            name: "Idle".into(),
            duration: 1.0,
            curves: vec![MotionCurve { target: "ParamNoSuchThing".into(), ..MotionCurve::default() }],
            ..Motion::default()
        };
        let mut package = cubism_package(vec![motion]);
        let a2d_pack::PackageModel::Cubism(ir) = &package.model else { panic!("cubism package expected") };
        let mut report = LoadReport::new();
        for d in ir.unresolved_motion_targets() {
            report.warn(d);
        }
        report.info("kept");
        assert_eq!(report.len(), 2);
        record_warnings(&mut package, &report);
        assert_eq!(package.manifest.import_notes, vec!["kept".to_string()]);
        assert!(package.manifest.import_warnings.is_empty(), "{:?}", package.manifest.import_warnings);
    }

    #[test]
    fn repeat_notes_are_reported_at_import_and_not_persisted_because_they_are_rederived() {
        use a2d_core::ir::cubism::{CurveKey, Motion, MotionCurve, Parameter};
        let key = |t: f32, v: f32| CurveKey { time: t, value: v, in_slope: 0.0, out_slope: 0.0, stepped: false };
        let motion = Motion {
            name: "Idle".into(),
            duration: 1.0,
            curves: vec![MotionCurve {
                target: "ParamSpin".into(),
                keys: vec![key(0.0, 360.0), key(1.0, 360.0)],
                ..MotionCurve::default()
            }],
            ..Motion::default()
        };
        let mut package = cubism_package(vec![motion]);
        let a2d_pack::PackageModel::Cubism(ir) = &mut package.model else { panic!("cubism package expected") };
        ir.parameters.push(Parameter { id: "ParamSpin".into(), minimum: -30.0, maximum: 30.0, default: 0.0 });
        let mut report = LoadReport::new();
        for d in ir.repeat_degradations() {
            report.warn(d);
        }
        assert_eq!(report.len(), 1);
        report.info("kept");
        record_warnings(&mut package, &report);
        assert_eq!(package.manifest.import_notes, vec!["kept".to_string()]);
        assert!(package.manifest.import_warnings.is_empty(), "{:?}", package.manifest.import_warnings);
        // Validation derives the same note once, so import then validate shows it once.
        let a2d_pack::PackageModel::Cubism(ir) = &package.model else { panic!("cubism package expected") };
        let mut validated = LoadReport::new();
        a2d_pack::validate::validate_cubism(ir, a2d_pack::FORMAT_VERSION, &[], &[], &mut validated);
        let repeats = validated.warnings().iter().filter(|w| w.to_string().contains("repeating")).count();
        assert_eq!(repeats, 1);
    }

    #[test]
    fn a_repeat_flag_disagreeing_with_the_motions_is_reported_at_import_and_once_on_validate() {
        use a2d_core::ir::cubism::{CurveKey, Motion, MotionCurve, Parameter};
        let key = |t: f32, v: f32| CurveKey { time: t, value: v, in_slope: 0.0, out_slope: 0.0, stepped: false };
        let motion = Motion {
            name: "Idle".into(),
            duration: 1.0,
            curves: vec![MotionCurve {
                target: "ParamSpin".into(),
                keys: vec![key(0.0, 360.0), key(1.0, 360.0)],
                ..MotionCurve::default()
            }],
            ..Motion::default()
        };
        let mut package = cubism_package(vec![motion]);
        let a2d_pack::PackageModel::Cubism(ir) = &mut package.model else { panic!("cubism package expected") };
        ir.parameters.push(Parameter { id: "ParamSpin".into(), minimum: -30.0, maximum: 30.0, default: 0.0 });
        let flags = vec![false; ir.parameters.len()];
        ir.parameter_repeats = Some(flags);
        let mut report = LoadReport::new();
        for d in ir.repeat_degradations() {
            report.warn(d);
        }
        assert_eq!(report.len(), 1);
        report.info("kept");
        record_warnings(&mut package, &report);
        assert_eq!(package.manifest.import_notes, vec!["kept".to_string()]);
        assert!(package.manifest.import_warnings.is_empty(), "{:?}", package.manifest.import_warnings);
        let a2d_pack::PackageModel::Cubism(ir) = &package.model else { panic!("cubism package expected") };
        let mut validated = LoadReport::new();
        a2d_pack::validate::validate_cubism(ir, a2d_pack::FORMAT_VERSION, &[], &[], &mut validated);
        let notes = validated.warnings().iter().filter(|w| w.to_string().contains("does not mark it")).count();
        assert_eq!(notes, 1);

        // Marked in the source, the motions agree: nothing at import or on validate.
        let a2d_pack::PackageModel::Cubism(ir) = &mut package.model else { panic!("cubism package expected") };
        if let Some(flags) = ir.parameter_repeats.as_mut() {
            let last = flags.len() - 1;
            flags[last] = true;
        }
        assert!(ir.repeat_degradations().is_empty());
    }

    #[test]
    fn a_part_curve_in_fade_data_is_moved_to_the_part_curves() {
        use super::fade_motion::tests::{body, sample};
        use a2d_unity::Endian;

        // The sample keys `ParamA` and `ParamAngleX`; here the first is a part.
        let bytes = body(&sample(), true);
        let items = vec![("hero".to_string(), Ok((Reader::new(&bytes, Endian::Little), "hero".to_string())))];
        let model = CubismIr { part_ids: vec!["ParamA".into()], ..CubismIr::default() };
        let (motions, _) = motions_from_bodies(items, &model, &mut LoadReport::new());
        assert_eq!(motions[0].part_curves.iter().map(|c| c.target.as_str()).collect::<Vec<_>>(), ["ParamA"]);
        assert_eq!(motions[0].curves.iter().map(|c| c.target.as_str()).collect::<Vec<_>>(), ["ParamAngleX"]);
    }

    #[test]
    fn clips_are_covered_by_decoded_fade_data_only_by_exact_stem_and_the_merge_is_deterministic() {
        use super::fade_motion::tests::{body, sample};
        use a2d_unity::Endian;

        let mk = |path: &str| fade_motion::FadeMotion { motion_name: path.into(), ..sample() };
        let bytes_hero = body(&mk("x/Hero.motion3.json"), true);
        let bytes_idle2 = body(&mk("x/Idle_02.motion3.json"), false);
        let junk = vec![9u8; 8];
        fn rd(b: &[u8]) -> Reader<'_> {
            Reader::new(b, Endian::Little)
        }
        let items = vec![
            ("hero".to_string(), Ok((rd(&bytes_hero), "hero".to_string()))),
            ("idle2".to_string(), Ok((rd(&bytes_idle2), "idle2".to_string()))),
            // Fade data that fails to decode must not hide its clip.
            ("broken".to_string(), Ok((rd(&junk), "broken".to_string()))),
        ];
        let mut report = LoadReport::new();
        let (mut motions, covered) = motions_from_bodies(items, &CubismIr::default(), &mut report);
        assert_eq!(motions.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Hero", "Idle_02"]);

        // `idle` is a substring of `idle_02` but is not covered by it.
        let clips = ["hero", "idle", "idle_02", "broken", "idle"];
        let uncovered: Vec<&str> = clips.iter().copied().filter(|c| !is_covered(&covered, c)).collect();
        assert_eq!(uncovered, ["idle", "broken", "idle"]);

        let stub = |name: &str| Motion { name: name.into(), duration: 1.0, ..Motion::default() };
        let mut merge_report = LoadReport::new();
        let by_clip = merge_motions(
            &mut motions,
            uncovered.iter().enumerate().map(|(i, n)| (i as i64, stub(n))).collect(),
            &mut merge_report,
        );
        let names: Vec<&str> = motions.iter().map(|m| m.name.as_str()).collect();
        // Byte order puts the upper-case fade-derived names first; the clash
        // between the two `idle` clips is resolved by suffix.
        assert_eq!(names, ["Hero", "Idle_02", "broken", "idle", "idle_2"]);
        // Each clip finds its own motion by object, whatever the rename did.
        let by = |i: i64| by_clip.get(&i).map(String::as_str);
        assert_eq!((by(0), by(1), by(2)), (Some("idle"), Some("broken"), Some("idle_2")));
        assert_eq!(merge_report.len(), 1);
        assert!(merge_report.to_string().contains("renamed"), "{merge_report}");
        let text = report.to_string();
        assert!(text.contains("\"broken\"") && text.contains("not recovered"), "{text}");
    }

    #[test]
    fn the_controller_is_the_one_an_animator_names_else_the_only_one_else_none() {
        let mut r = LoadReport::new();
        assert_eq!(pick_among(&[7, 8], &[8], &[], &mut r), Some(8));
        assert_eq!(pick_among(&[7], &[7], &[], &mut r), Some(7));
        assert!(r.is_empty());
        assert_eq!(pick_among(&[7, 8], &[], &[], &mut r), None);
        assert_eq!(pick_among(&[7, 8], &[7, 8], &[], &mut r), None);
        let text = r.to_string();
        assert!(text.contains("2 controllers and no Animator names one"), "{text}");
        assert!(text.contains("name 2 different controllers"), "{text}");
    }

    #[test]
    fn a_pointer_at_something_else_is_a_note_and_never_falls_back_to_the_only_controller() {
        let mut r = LoadReport::new();
        let foreign = ["a AnimatorOverrideController".to_string()];
        assert_eq!(pick_among(&[7], &[], &foreign, &mut r), None);
        assert_eq!(pick_among(&[7], &[7], &foreign, &mut r), None, "a second Animator does not rescue the first");
        let text = r.to_string();
        assert!(text.contains("AnimatorOverrideController rather than an AnimatorController"), "{text}");
    }

    #[test]
    fn using_the_only_controller_with_no_animator_naming_it_is_said() {
        let mut r = LoadReport::new();
        assert_eq!(pick_among(&[7], &[], &[], &mut r), Some(7));
        assert!(r.to_string().contains("no Animator names the bundle's only controller"), "{r}");
    }

    #[test]
    fn clip_pointers_resolve_by_object_with_a_reason_when_they_do_not() {
        use handover::ClipGap;
        let motions = vec![
            Motion { name: "Pose".into(), duration: 2.0, ..Motion::default() },
            Motion { name: "Pose_2".into(), duration: 3.0, ..Motion::default() },
        ];
        let by_clip = HashMap::from([(10, "Pose".to_string()), (11, "Pose_2".to_string())]);
        let set = MotionSet { motions, by_clip, fade_covered: HashSet::from([12]) };
        let local = |id| PPtr { file_index: 0, path_id: id };
        let resolved = resolve_clips(&[local(11), PPtr { file_index: 1, path_id: 10 }, local(12), local(13)], &set);
        assert_eq!(resolved[0], Ok(handover::ClipMotion { name: "Pose_2", duration: 3.0 }));
        assert_eq!(resolved[1], Err(ClipGap::OtherFile));
        assert_eq!(resolved[2], Err(ClipGap::FromFadeData));
        assert_eq!(resolved[3], Err(ClipGap::NotConverted));
    }

    #[test]
    fn a_disabled_physics_controller_is_reported_and_not_recovered() {
        let rig = physics::tests::sample();
        let mut report = LoadReport::new();
        assert!(physics_if_enabled(&rig, Some(0), "ctl", &mut report).is_none());
        assert!(report.to_string().contains("disabled in the source"), "{report}");
        // Not verified to match the source, so it is a failing Note, never Info.
        assert!(matches!(report.warnings()[0], Degradation::Note(_)), "{report}");

        for enabled in [Some(1), None] {
            let mut report = LoadReport::new();
            assert!(physics_if_enabled(&rig, enabled, "ctl", &mut report).is_some());
            assert!(report.is_empty(), "{report}");
        }
    }

    #[test]
    fn recovered_physics_packs_and_its_unresolved_ids_are_rederived_not_persisted() {
        let rig = physics::tests::sample();
        let mut report = LoadReport::new();
        let physics = physics::to_physics(&rig, &mut report).unwrap();
        let ir = a2d_core::ir::cubism::CubismIr {
            parameters: vec![a2d_core::ir::cubism::Parameter {
                id: "ParamAngleX".into(),
                minimum: -30.0,
                maximum: 30.0,
                default: 0.0,
            }],
            physics: Some(physics),
            ..Default::default()
        };
        // Three ids name nothing: ParamAngleZ, ParamHairA, ParamHairB.
        let unresolved = ir.unresolved_physics_targets();
        assert_eq!(unresolved.len(), 3, "{unresolved:?}");
        let mut package = Package::from_cubism(ir, "m", "cubism-moc3-v3");
        let mut report = LoadReport::new();
        for d in unresolved {
            report.warn(d);
        }
        report.info("kept");
        record_warnings(&mut package, &report);
        assert_eq!(package.manifest.import_notes, vec!["kept".to_string()]);
        assert!(package.manifest.import_warnings.is_empty(), "{:?}", package.manifest.import_warnings);
        assert!(package.encode_model().is_ok());
    }

    #[test]
    fn several_pages_are_sorted_by_their_number_or_reported_as_unconfirmed() {
        let order = |names: &[&str]| {
            let textures = names
                .iter()
                .map(|n| a2d_unity::Texture {
                    name: (*n).into(),
                    width: 1,
                    height: 1,
                    format: a2d_unity::TextureFormat::Rgba32,
                    rgba: vec![0; 4],
                })
                .collect();
            let mut package = cubism_package(Vec::new());
            let mut report = LoadReport::new();
            add_pages(&mut package, textures, &mut report).expect("pages should encode");
            let files: Vec<String> = package.manifest.textures.iter().map(|t| t.file.clone()).collect();
            (files, report.to_string().contains("unconfirmed"))
        };
        let sorted = |files: &[&str]| files.iter().map(|f| format!("{f}.png")).collect::<Vec<_>>();
        assert_eq!(order(&["texture_01", "texture_00"]), (sorted(&["texture_00", "texture_01"]), false));
        // By number, not by text.
        let mixed = ["texture_02", "texture_1", "texture_0"];
        assert_eq!(order(&mixed), (sorted(&["texture_0", "texture_1", "texture_02"]), false));
        // A gap or a start other than 0 would put a page in another page's slot.
        assert_eq!(order(&["texture_02", "texture_00"]), (sorted(&["texture_02", "texture_00"]), true));
        assert_eq!(order(&["texture_02", "texture_01"]), (sorted(&["texture_02", "texture_01"]), true));
        assert_eq!(order(&["texture_01", "body"]), (sorted(&["texture_01", "body"]), true));
        assert_eq!(order(&["texture_01", "texture_1"]), (sorted(&["texture_01", "texture_1"]), true));
        // Names that become one file name would make every such page show the first.
        assert_eq!(order(&["Body", "body", "x"]), (sorted(&["texture_00", "texture_01", "texture_02"]), true));
        // One page is left alone whatever it is called.
        assert_eq!(order(&["body"]), (sorted(&["body"]), false));
    }

    #[test]
    fn a_bundle_that_is_not_one_is_refused() {
        let mut report = LoadReport::new();
        assert!(inspect_bundle(b"not a bundle at all", &mut report).is_err());
    }

    #[test]
    fn an_inventory_without_a_moc_is_not_cubism() {
        let empty = CubismInventory {
            look: None,
            hit_areas: Vec::new(),
            drawable_ids: Vec::new(),
            unity_revision: "2022.3".into(),
            object_count: 0,
            moc: None,
            textures: Vec::new(),
            motions: Vec::new(),
            animator_controllers: Vec::new(),
            game_objects: 0,
            parameters: 0,
            parts: 0,
            drawables: 0,
            fade_sources: Vec::new(),
            physics: None,
        };
        assert!(!empty.is_cubism());
    }

    // --- The hierarchy the clips bind against. ---

    mod hierarchy {
        use super::super::drivers::tests::{behaviour, build, mono_script, put_i32, put_pptr, put_string};
        use super::*;

        fn go(components: &[i64], name: &str) -> Vec<u8> {
            let mut o = Vec::new();
            put_i32(&mut o, components.len() as i32);
            for c in components {
                put_pptr(&mut o, 0, *c);
            }
            put_i32(&mut o, 0);
            put_string(&mut o, name);
            o
        }

        fn transform(owner: i64, children: &[i64], father: i64) -> Vec<u8> {
            let mut o = Vec::new();
            put_pptr(&mut o, 0, owner);
            o.extend_from_slice(&[0; 40]);
            put_i32(&mut o, children.len() as i32);
            for c in children {
                put_pptr(&mut o, 0, *c);
            }
            put_pptr(&mut o, 0, father);
            o
        }

        fn animator(owner: i64) -> Vec<u8> {
            let mut o = Vec::new();
            put_pptr(&mut o, 0, owner);
            o.extend_from_slice(&[1, 0, 0, 0]);
            put_pptr(&mut o, 0, 0);
            put_pptr(&mut o, 0, 0);
            o
        }

        /// Wrapper(10) > Model(20) > Parameters(30). The `CubismModel` is on the
        /// model; the one Animator is on `animator_on`.
        fn scene(animator_on: i64) -> SerializedFile {
            build(&[
                (10, 0, go(&[11], "Wrapper")),
                (11, 3, transform(10, &[21], 0)),
                (20, 0, go(&[21, 22], "Model")),
                (21, 3, transform(20, &[31], 11)),
                (22, 2, behaviour(20, 90, &[])),
                (30, 0, go(&[31], "Parameters")),
                (31, 3, transform(30, &[], 21)),
                (90, 1, mono_script("CubismModel")),
                (99, 4, animator(animator_on)),
            ])
        }

        #[test]
        fn the_animator_must_sit_on_the_gameobject_that_carries_the_cubism_model() {
            // On the model's own GameObject the model's subtree is the answer.
            // (The model has a parent here, which the strict reader refuses, so
            // build the same scene with the model as the root.)
            let rooted = build(&[
                (20, 0, go(&[21, 22], "Model")),
                (21, 3, transform(20, &[], 0)),
                (22, 2, behaviour(20, 90, &[])),
                (90, 1, mono_script("CubismModel")),
                (99, 4, animator(20)),
            ]);
            let paths = model_hierarchy(&rooted, &Inventory::build(&rooted)).unwrap();
            assert!(paths.contains(""));
            // An Animator on the wrapper above the model: not the model's subtree.
            let wrapped = scene(10);
            let why = model_hierarchy(&wrapped, &Inventory::build(&wrapped)).unwrap_err();
            assert!(why.contains("does not carry the CubismModel"), "{why}");
            // An Animator on the model that is not a root is refused by the reader.
            let inner = scene(20);
            assert!(model_hierarchy(&inner, &Inventory::build(&inner)).is_err());
        }

        #[test]
        fn a_refused_hierarchy_attaches_nothing_and_says_why_once_when_bindings_failed() {
            let names = clip_motion::NameTable::new(["P"]).unwrap();
            let wrapped = scene(10);
            let (names, reason) = with_model_hierarchy(names, &wrapped, &Inventory::build(&wrapped));
            let reason = reason.expect("refused");
            // A hierarchy that is the model's own but lacks a parameter's path.
            let paths: HashSet<String> = ["", "Other"].into_iter().map(String::from).collect();
            assert!(names.with_hierarchy(&paths).1.is_some());

            let mut report = LoadReport::new();
            note_unread_hierarchy(&mut report, 0, Some(&reason));
            assert!(report.is_empty(), "no unmatched binding failed, so nothing to explain");
            report.warn(Degradation::MissingReference { kind: "parameter".into(), name: "x".into() });
            note_unread_hierarchy(&mut report, 0, Some(&reason));
            note_unread_hierarchy(&mut report, 1, Some(&reason));
            note_unread_hierarchy(&mut report, 0, None);
            let notes: Vec<_> = report.warnings().iter().filter(|w| matches!(w, Degradation::Note(_))).collect();
            assert_eq!(notes.len(), 1, "{report}");
            assert!(notes[0].to_string().contains(&reason), "{report}");
        }
    }
}
