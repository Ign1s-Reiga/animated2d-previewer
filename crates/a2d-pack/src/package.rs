//! Reading and writing `.a2dpack` directories.
//!
//! ```text
//! character.a2dpack/
//! ├─ manifest.json    human-readable index
//! ├─ model.bin        normalized IR, deterministic binary
//! ├─ textures/        texture pages, byte-for-byte as imported
//! ├─ animations/      motion files that live outside the IR (Cubism)
//! └─ metadata/        import report and other provenance
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use a2d_core::ir::cubism::CubismIr;
use a2d_core::ir::spine::SpineIr;
use a2d_core::{preferred_animation, AnimationInfo, DecodeError, LoadReport};

use crate::bin_io::{Reader, Writer};
use crate::manifest::{AnimationEntry, Manifest, ModelType, TextureEntry, FORMAT_VERSION};
use crate::{cubism_io, spine_io};

/// `model.bin` magic. Present so a stray file is diagnosed rather than parsed.
pub const MODEL_MAGIC: &[u8; 4] = b"A2DM";

/// A texture page as stored, still in its original encoding.
///
/// The package never re-encodes images: decoding belongs to the renderer, and
/// re-encoding would break byte-level golden comparisons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureFile {
    pub file: String,
    pub bytes: Vec<u8>,
}

/// The normalized model a package carries.
///
/// A package holds exactly one model, so the size gap between the variants costs
/// nothing, and boxing the Cubism one would change every pattern that matches it.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum PackageModel {
    Spine(SpineIr),
    Cubism(CubismIr),
}

impl PackageModel {
    pub fn model_type(&self) -> ModelType {
        match self {
            PackageModel::Spine(_) => ModelType::Spine,
            PackageModel::Cubism(_) => ModelType::Cubism,
        }
    }

    pub fn as_spine(&self) -> Option<&SpineIr> {
        match self {
            PackageModel::Spine(ir) => Some(ir),
            _ => None,
        }
    }

    pub fn as_cubism(&self) -> Option<&CubismIr> {
        match self {
            PackageModel::Cubism(ir) => Some(ir),
            _ => None,
        }
    }
}

/// A whole package, in memory.
#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub manifest: Manifest,
    pub model: PackageModel,
    pub textures: Vec<TextureFile>,
}

impl Package {
    /// Builds a package from a decoded Spine skeleton, filling in the manifest
    /// fields that can be derived from the model itself.
    pub fn from_spine(ir: SpineIr, display_name: impl Into<String>) -> Package {
        let mut manifest = Manifest::new(ModelType::Spine, display_name);
        manifest.source_format = source_format_of(&ir);
        manifest.animations =
            ir.animations.iter().map(|a| AnimationEntry { name: a.name.clone(), duration: a.duration }).collect();
        manifest.default_animation = default_animation_of(&ir);
        manifest.textures = ir
            .atlas
            .pages
            .iter()
            .map(|p| TextureEntry {
                file: p.name.clone(),
                size: p.size.map(|(w, h)| [w, h]),
                premultiplied_alpha: p.premultiplied_alpha,
            })
            .collect();
        Package { manifest, model: PackageModel::Spine(ir), textures: Vec::new() }
    }

    /// Builds a package from a decoded Cubism model.
    ///
    /// The manifest lists the model's motions and names a default by the same
    /// rule the Spine side uses. A model with no motions lists none and names
    /// no default: `inspect` and `validate` both report that.
    pub fn from_cubism(ir: CubismIr, display_name: impl Into<String>, source_format: impl Into<String>) -> Package {
        let mut manifest = Manifest::new(ModelType::Cubism, display_name);
        manifest.source_format = source_format.into();
        manifest.animations =
            ir.motions.iter().map(|m| AnimationEntry { name: m.name.clone(), duration: m.duration }).collect();
        let infos: Vec<AnimationInfo> = ir
            .motions
            .iter()
            .map(|m| AnimationInfo { name: m.name.clone(), duration: m.duration, then: None })
            .collect();
        // The source's own default wins; the name heuristic is the fallback.
        manifest.default_animation =
            ir.default_motion.clone().or_else(|| preferred_animation(&infos).map(str::to_string));
        Package { manifest, model: PackageModel::Cubism(ir), textures: Vec::new() }
    }

    /// Encodes `model.bin`.
    ///
    /// Fails, naming the field, when the model holds a value the reader would
    /// refuse (a motion with a negative fade, say), so a package that writes
    /// is a package that loads.
    pub fn encode_model(&self) -> Result<Vec<u8>, DecodeError> {
        let mut w = Writer::with_capacity(64 * 1024);
        w.raw(MODEL_MAGIC);
        w.u32(FORMAT_VERSION);
        match &self.model {
            PackageModel::Spine(ir) => {
                w.u8(0);
                spine_io::write(&mut w, ir);
            }
            PackageModel::Cubism(ir) => {
                w.u8(1);
                cubism_io::write(&mut w, ir)?;
            }
        }
        Ok(w.into_bytes())
    }

    /// Decodes `model.bin`.
    pub fn decode_model(bytes: &[u8]) -> Result<PackageModel, DecodeError> {
        if bytes.len() < 9 || &bytes[..4] != MODEL_MAGIC {
            return Err(DecodeError::UnsupportedFormat("model.bin does not start with the A2DM magic".into()));
        }
        let mut r = Reader::new(&bytes[4..]);
        let version = r.u32()?;
        if version == 0 {
            return Err(DecodeError::UnsupportedFormat("model.bin format version 0 never existed".into()));
        }
        if version > FORMAT_VERSION {
            return Err(DecodeError::UnsupportedFormat(format!(
                "model.bin format version {version} is newer than this build supports ({FORMAT_VERSION})"
            )));
        }
        let model = match r.u8()? {
            0 => PackageModel::Spine(spine_io::read(&mut r, version)?),
            1 => PackageModel::Cubism(cubism_io::read(&mut r, version)?),
            other => {
                return Err(DecodeError::UnsupportedFormat(format!("unknown model kind tag {other} in model.bin")))
            }
        };
        r.expect_eof()?;
        Ok(model)
    }

    /// Writes the package to `dir`, creating it if needed.
    pub fn write_to(&self, dir: &Path) -> Result<(), DecodeError> {
        let io = |path: &Path, e: std::io::Error| DecodeError::io(path.display().to_string(), e);

        // Everything that can be refused is computed before the directory is
        // touched, so a refused model leaves nothing behind.
        let manifest_json = self.manifest.to_json()?;
        let model_bytes = self.encode_model()?;
        // File names too: a name that would escape `textures/` is refused here,
        // before `manifest.json` and `model.bin` have been written, not after.
        let texture_names =
            self.textures.iter().map(|t| safe_file_name(&t.file)).collect::<Result<Vec<String>, DecodeError>>()?;
        for entry in &self.manifest.textures {
            safe_file_name(&entry.file)?;
        }
        // Names equal but for case are one file on Windows and macOS, so the
        // second would overwrite the first.
        let mut folded: Vec<String> = texture_names.iter().map(|n| n.to_lowercase()).collect();
        folded.sort();
        if let Some(pair) = folded.windows(2).find(|w| w[0] == w[1]) {
            return Err(DecodeError::corrupt(format!(
                "two texture files are named {:?} apart from case, which would be one file on some systems",
                pair[0]
            )));
        }

        fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
        let manifest_path = dir.join("manifest.json");
        fs::write(&manifest_path, manifest_json).map_err(|e| io(&manifest_path, e))?;
        let model_path = dir.join("model.bin");
        fs::write(&model_path, model_bytes).map_err(|e| io(&model_path, e))?;

        if !self.textures.is_empty() {
            let textures = dir.join("textures");
            fs::create_dir_all(&textures).map_err(|e| io(&textures, e))?;
            for (texture, name) in self.textures.iter().zip(&texture_names) {
                let path = textures.join(name);
                fs::write(&path, &texture.bytes).map_err(|e| io(&path, e))?;
            }
        }

        if !self.manifest.import_warnings.is_empty() || !self.manifest.import_notes.is_empty() {
            let metadata = dir.join("metadata");
            fs::create_dir_all(&metadata).map_err(|e| io(&metadata, e))?;
            let report = metadata.join("import-report.txt");
            let mut text = String::new();
            for (heading, entries) in [
                ("Loaded with warnings:", &self.manifest.import_warnings),
                ("Information (nothing was dropped or approximated):", &self.manifest.import_notes),
            ] {
                if entries.is_empty() {
                    continue;
                }
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(heading);
                text.push('\n');
                for entry in entries {
                    text.push_str("- ");
                    text.push_str(entry);
                    text.push('\n');
                }
            }
            fs::write(&report, text).map_err(|e| io(&report, e))?;
        }
        Ok(())
    }

    /// Reads a package from `dir`.
    pub fn read_from(dir: &Path) -> Result<Package, DecodeError> {
        let io = |path: &PathBuf, e: std::io::Error| DecodeError::io(path.display().to_string(), e);

        let manifest = Manifest::read_from(dir)?;

        let model_path = dir.join("model.bin");
        let model_bytes = fs::read(&model_path).map_err(|e| io(&model_path, e))?;
        let model = Package::decode_model(&model_bytes)?;

        if model.model_type() != manifest.model_type {
            return Err(DecodeError::corrupt(format!(
                "manifest says {} but model.bin holds {}",
                manifest.model_type.as_str(),
                model.model_type().as_str()
            )));
        }

        let mut textures = Vec::with_capacity(manifest.textures.len());
        let mut read = std::collections::HashSet::new();
        for entry in &manifest.textures {
            let name = safe_file_name(&entry.file)?;
            // One copy of a file is enough, however often it is listed: a page is
            // looked up by its name.
            if !read.insert(name.to_lowercase()) {
                continue;
            }
            let path = dir.join("textures").join(&name);
            match fs::read(&path) {
                Ok(bytes) => textures.push(TextureFile { file: entry.file.clone(), bytes }),
                // A missing page is reported by `validate`, not by refusing to
                // open the package; a partial load is more useful than none.
                Err(_) => continue,
            }
        }

        Ok(Package { manifest, model, textures })
    }

    /// Checks the package for the problems spec §14 lists for `validate`.
    ///
    /// The report holds what these checks find in the package as it is now,
    /// plus the entries of `manifest.import_warnings` (as `recorded at import:
    /// ...`), because many import-time degradations leave no trace in the model
    /// and cannot be re-derived here. An import warning whose text equals a
    /// finding the checks produced is not repeated. `manifest.import_notes`
    /// hold only information (the package plays as the source would) and are
    /// not included, so they never fail validation.
    ///
    /// A package older than format 9 kept notes and warnings together in
    /// `import_warnings`; it gets one extra note saying so.
    pub fn validate(&self) -> LoadReport {
        let mut findings = LoadReport::new();
        match &self.model {
            PackageModel::Spine(ir) => {
                crate::validate::validate_spine(ir, self.manifest.format_version, &self.textures, &mut findings)
            }
            PackageModel::Cubism(ir) => crate::validate::validate_cubism(
                ir,
                self.manifest.format_version,
                &self.manifest.textures,
                &self.textures,
                &mut findings,
            ),
        }
        let derived: Vec<String> = findings.warnings().iter().map(|w| w.to_string()).collect();

        // An older package of a grouped model kept only the decoder's warning,
        // not the groups, so it still paints flat. Both phrases are the wording
        // frozen in old manifests and must not follow the decoder's; the second
        // is in that warning only for a grouped model, not a damaged flat list.
        let lost_groups = |w: &str| {
            self.manifest.format_version < 12
                && matches!(self.model, PackageModel::Cubism(_))
                && w.contains("draw-order groups of an unsupported shape")
                && w.contains("objects that are not art meshes")
        };
        // Such a package recorded that its rig's rate was not applied, and did
        // not store it. The phrase is frozen wording from old manifests.
        let lost_rate = |w: &str| {
            self.manifest.format_version < 14
                && matches!(self.model, PackageModel::Cubism(_))
                && w.contains("the rig states a frame rate of")
        };
        // Blend shapes and keyform colours were once left out of models under
        // this warning. The phrase is frozen wording from old manifests.
        let lost_blend = |w: &str| {
            self.manifest.format_version < 16
                && matches!(self.model, PackageModel::Cubism(_))
                && w.contains("is newer than any layout checked against a real model")
        };
        // Such a package recorded that a skin's constraint lists were not
        // applied, and did not store them. Frozen wording from old manifests.
        let lost_skin_constraints = |w: &str| {
            self.manifest.format_version < 24
                && matches!(self.model, PackageModel::Spine(_))
                && w.contains("skin-scoped ")
        };
        // Such a package recorded that a pose file was not applied, and did not
        // store it. Frozen wording from old manifests.
        let lost_pose = |w: &str| {
            self.manifest.format_version < 25
                && matches!(self.model, PackageModel::Cubism(_))
                && w.contains("a pose file is listed and not applied")
        };
        let mut report = LoadReport::new();
        for warning in &self.manifest.import_warnings {
            // The notes below say it better than the recorded warning.
            let replaced =
                [&lost_groups as &dyn Fn(&str) -> bool, &lost_rate, &lost_blend, &lost_skin_constraints, &lost_pose]
                    .iter()
                    .any(|lost| lost(warning));
            if !derived.contains(warning) && !replaced {
                report.note(format!("recorded at import: {warning}"));
            }
        }
        if self.manifest.format_version < 9 && !self.manifest.import_warnings.is_empty() {
            report.note(
                "this package predates classified import notes (format 9): some of the entries recorded at import \
                 may only be information; re-import the source to separate them",
            );
        }
        if self.manifest.import_warnings.iter().any(|w| lost_groups(w)) {
            report.note(
                "this package predates stored draw-order groups (format 12): parts are painted flat, at the wrong \
                 depth; re-import the source to include them",
            );
        }
        if self.manifest.import_warnings.iter().any(|w| lost_rate(w)) {
            report.note(
                "this package predates the stored physics frame rate (format 14): the rig states one, but physics \
                 takes 60 steps a second and may swing differently; re-import the source to include it",
            );
        }
        if self.manifest.import_warnings.iter().any(|w| lost_blend(w)) {
            report.note(
                "this package predates stored blend shapes and keyform colours (format 16): if the source has \
                 blend shapes or keyform colours they are not included; import it again to get them",
            );
        }
        if self.manifest.import_warnings.iter().any(|w| lost_skin_constraints(w)) {
            report.note(
                "this package predates stored skin constraints (format 24): constraints of one skin act in every \
                 skin; re-import the source to include them",
            );
        }
        if self.manifest.import_warnings.iter().any(|w| lost_pose(w)) {
            report.note(
                "this package predates stored poses (format 25): parts that stand in for each other may show \
                 together; re-import the source to include the pose",
            );
        }
        // Likewise part opacity. Such a package either recorded that its curves
        // were not applied or, from fade motion data, holds them as parameter
        // curves that name parts.
        if self.manifest.format_version < 13 {
            if let PackageModel::Cubism(ir) = &self.model {
                // Both phrases are frozen wording from old manifests. The recorded
                // line stays in the report because it names the parts.
                let recorded = self.manifest.import_warnings.iter().any(|w| {
                    w.contains("part opacity is not applied") || w.contains("binding(s) on CubismPart property")
                });
                let stored = ir.motions.iter().flat_map(|m| &m.curves);
                let mut stored = stored.filter(|c| ir.motion_target(&c.target).is_none());
                if recorded || stored.any(|c| ir.part_target(&c.target).is_some()) {
                    report.note(
                        "this package predates stored part opacity (format 13): parts that a motion hides are drawn \
                         anyway, so alternate arms or props show together; re-import the source to include it",
                    );
                }
            }
        }
        report.absorb(findings);
        report
    }
}

/// Rejects a file name that would escape the package directory.
///
/// Region and page names come from an atlas written by a game's toolchain, so
/// they are untrusted for path purposes even though the assets are the user's.
pub fn safe_file_name(name: &str) -> Result<String, DecodeError> {
    let trimmed = name.trim();
    let rejected = trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        // Both separators are checked explicitly rather than via `Path`, whose
        // parsing is platform-dependent: a package written on Windows must not
        // become unsafe when read on Linux.
        || trimmed.chars().any(|c| matches!(c, '/' | '\\' | ':' | '?' | '*' | '<' | '>' | '|' | '"') || c.is_control())
        // Windows drops a trailing dot, so the file would not be the one named.
        || trimmed.ends_with('.')
        || is_reserved_device_name(trimmed);
    if rejected {
        return Err(DecodeError::corrupt(format!("texture file name {name:?} is not a plain file name")));
    }
    Ok(trimmed.to_string())
}

/// Names Windows reserves for devices, with or without an extension.
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.chars().count() == 4
            && matches!(stem.chars().nth(3), Some('1'..='9' | '¹' | '²' | '³')))
}
fn source_format_of(ir: &SpineIr) -> String {
    let version = &ir.metadata.source_version;
    let mut parts = version.split('.');
    match (parts.next(), parts.next()) {
        (Some(major), Some(minor)) if !major.is_empty() => format!("spine-{major}.{minor}"),
        _ => "spine".to_string(),
    }
}

fn default_animation_of(ir: &SpineIr) -> Option<String> {
    let infos: Vec<AnimationInfo> = ir
        .animations
        .iter()
        .map(|a| AnimationInfo { name: a.name.clone(), duration: a.duration, then: None })
        .collect();
    preferred_animation(&infos).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::ir::atlas::{Atlas, AtlasPage, AtlasRegion};
    use a2d_core::ir::ids::{AtlasPageId, AttachmentId, BoneId, PhysicsConstraintId, SkinId, SlotId};
    use a2d_core::ir::spine::*;
    use a2d_core::{BlendMode, Interpolation, Rgb, Rgba, Vec2};

    #[test]
    fn a_mesh_whose_triangles_leave_its_vertices_is_corrupt() {
        // Each damage alone must be refused: an index past the vertices, and a
        // triangle list that is not whole triangles (indices still in range).
        let damages: [fn(&mut MeshAttachment); 2] = [|m| m.triangles[1] = 5, |m| m.triangles.push(0)];
        for damage in damages {
            let mut ir = rich_ir();
            let mesh = ir
                .attachments
                .iter_mut()
                .find_map(|a| match &mut a.kind {
                    AttachmentKind::Mesh(m) if m.triangles.len() >= 3 => Some(m),
                    _ => None,
                })
                .expect("rich_ir has a mesh");
            damage(mesh); // the mesh has two vertices
            let bytes = Package::from_spine(ir, "t").encode_model().expect("encodes");
            let err = Package::decode_model(&bytes).expect_err("must be refused");
            assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
            assert!(err.to_string().contains("do not match its 2 uvs"), "{err}");
        }
    }

    #[test]
    fn more_events_than_a_handle_can_address_is_corrupt() {
        let mut ir = rich_ir();
        ir.events = vec![ir.events[0].clone(); 65_537];
        let bytes = Package::from_spine(ir, "t").encode_model().expect("encodes");
        let err = Package::decode_model(&bytes).expect_err("must be refused");
        assert!(matches!(err, DecodeError::Corrupt { .. }), "{err}");
        assert!(err.to_string().contains("65537 events"), "{err}");
    }

    /// A skeleton exercising every construct the encoder handles.
    fn rich_ir() -> SpineIr {
        let mut ir = SpineIr {
            metadata: SkeletonMetadata {
                name: Some("hero".into()),
                source_version: "3.8.99".into(),
                hash: Some("abc".into()),
                origin: Vec2::new(-1.0, -2.0),
                size: Vec2::new(100.0, 200.0),
                fps: Some(30.0),
                images_path: Some("./images/".into()),
                audio_path: None,
            },
            bones: vec![
                Bone::new("root", None),
                Bone {
                    length: 50.0,
                    setup: BoneLocal {
                        position: Vec2::new(1.0, 2.0),
                        rotation: 30.0,
                        scale: Vec2::new(2.0, 3.0),
                        shear: Vec2::new(4.0, 5.0),
                    },
                    inherit: TransformInherit::NoScaleOrReflection,
                    skin_required: true,
                    ..Bone::new("torso", Some(BoneId(0)))
                },
            ],
            slots: vec![
                Slot {
                    color: Rgba::new(0.1, 0.2, 0.3, 0.4),
                    dark_color: Some(Rgb::new(0.5, 0.6, 0.7)),
                    setup_attachment: Some("body".into()),
                    blend_mode: BlendMode::Screen,
                    ..Slot::new("body", BoneId(1))
                },
                Slot::new("clip", BoneId(0)),
            ],
            skins: vec![Skin::new("default"), Skin { bones: vec![BoneId(1)], ..Skin::new("blue") }],
            attachments: vec![
                Attachment {
                    name: "body".into(),
                    kind: AttachmentKind::Mesh(MeshAttachment {
                        path: "body".into(),
                        region: Some(a2d_core::ir::ids::AtlasRegionId(0)),
                        uvs: vec![Vec2::ZERO, Vec2::ONE],
                        triangles: vec![0, 1, 0],
                        vertices: VertexData::Weighted(WeightedVertices {
                            offsets: vec![0, 1, 2],
                            influences: vec![
                                VertexInfluence { bone: BoneId(0), position: Vec2::new(1.0, 2.0), weight: 0.5 },
                                VertexInfluence { bone: BoneId(1), position: Vec2::new(3.0, 4.0), weight: 0.5 },
                            ],
                        }),
                        hull_length: 2,
                        edges: vec![0, 1],
                        size: Vec2::new(10.0, 20.0),
                        color: Rgba::new(1.0, 0.5, 0.25, 1.0),
                        linked_to: Some(LinkedMesh {
                            skin: Some("default".into()),
                            slot: SlotId(0),
                            parent: "body".into(),
                            inherit_timelines: false,
                            resolved: Some(AttachmentId(0)),
                        }),
                        sequence: Some(Sequence { count: 4, start: 1, digits: 2, setup_index: 0, frames: Vec::new() }),
                    }),
                },
                Attachment {
                    name: "clip".into(),
                    kind: AttachmentKind::Clipping(ClippingAttachment {
                        end_slot: Some(SlotId(0)),
                        vertices: VertexData::Rigid(vec![Vec2::ZERO, Vec2::ONE, Vec2::new(0.0, 1.0)]),
                        color: Rgba::WHITE,
                    }),
                },
                Attachment {
                    name: "hit".into(),
                    kind: AttachmentKind::BoundingBox(BoundingBoxAttachment {
                        vertices: VertexData::Rigid(vec![Vec2::ZERO, Vec2::ONE, Vec2::new(1.0, 0.0)]),
                        color: Rgba::WHITE,
                    }),
                },
                Attachment {
                    name: "muzzle".into(),
                    kind: AttachmentKind::Point(PointAttachment {
                        position: Vec2::new(5.0, 6.0),
                        rotation: 45.0,
                        color: Rgba::WHITE,
                    }),
                },
                Attachment {
                    name: "route".into(),
                    kind: AttachmentKind::Path(PathAttachment {
                        closed: true,
                        constant_speed: false,
                        lengths: vec![1.0, 2.0],
                        vertices: VertexData::Rigid(vec![Vec2::ZERO; 6]),
                        color: Rgba::WHITE,
                    }),
                },
                Attachment {
                    name: "plain".into(),
                    kind: AttachmentKind::Region(RegionAttachment {
                        path: "plain".into(),
                        region: None,
                        position: Vec2::new(1.0, 2.0),
                        rotation: 15.0,
                        scale: Vec2::new(1.5, 2.5),
                        size: Vec2::new(8.0, 9.0),
                        color: Rgba::WHITE,
                        sequence: None,
                    }),
                },
            ],
            ik_constraints: vec![IkConstraint {
                name: "aim".into(),
                order: 1,
                skin_required: true,
                bones: vec![BoneId(1)],
                target: BoneId(0),
                mix: 0.75,
                softness: 2.0,
                bend_positive: false,
                compress: true,
                stretch: true,
                uniform: true,
                stretch_zeroes_child_y: false,
            }],
            transform_constraints: vec![TransformConstraint {
                name: "tc".into(),
                order: 0,
                skin_required: false,
                bones: vec![BoneId(1)],
                target: BoneId(0),
                offset_rotation: 45.0,
                offset_x: 1.0,
                offset_y: 2.0,
                offset_scale_x: 0.5,
                offset_scale_y: 0.25,
                offset_shear_y: 0.125,
                mix_rotate: 0.9,
                mix_x: 0.8,
                mix_y: 0.7,
                mix_scale_x: 0.6,
                mix_scale_y: 0.5,
                mix_shear_y: 0.4,
                relative: true,
                local: true,
                shortest_turn: true,
            }],
            path_constraints: vec![PathConstraint {
                name: "pc".into(),
                order: 2,
                skin_required: false,
                bones: vec![BoneId(1)],
                target_slot: SlotId(1),
                position_mode: PathPositionMode::Fixed,
                spacing_mode: PathSpacingMode::Proportional,
                rotate_mode: PathRotateMode::ChainScale,
                offset_rotation: 10.0,
                position: 20.0,
                spacing: 30.0,
                mix_rotate: 0.1,
                mix_x: 0.2,
                mix_y: 0.3,
            }],
            physics_constraints: Vec::new(),
            reference_scale: DEFAULT_REFERENCE_SCALE,
            keeps_constrained: false,
            events: vec![EventData {
                name: "step".into(),
                int_value: 7,
                float_value: 1.5,
                string_value: "left".into(),
                audio_path: Some("step.wav".into()),
                volume: 0.5,
                balance: -0.25,
            }],
            atlas: Atlas {
                pages: vec![AtlasPage {
                    name: "hero.png".into(),
                    size: Some((1024, 2048)),
                    premultiplied_alpha: true,
                    ..AtlasPage::new("hero.png")
                }],
                regions: vec![AtlasRegion {
                    name: "body".into(),
                    page: AtlasPageId(0),
                    xy: (2, 3),
                    size: (10, 20),
                    rotate_deg: 90,
                    offset: (-1, -2),
                    original_size: (20, 10),
                    index: 3,
                    splits: Some([1, 2, 3, 4]),
                    pads: Some([5, 6, 7, 8]),
                }],
            },
            animations: vec![Animation {
                name: "idle".into(),
                duration: 1.5,
                timelines: vec![
                    Timeline::BoneRotate {
                        bone: BoneId(1),
                        keys: vec![ScalarKey {
                            time: 0.0,
                            value: 45.0,
                            interp: Interpolation::Bezier(a2d_core::math::Bezier::new(0.1, 0.2, 0.3, 0.4)),
                        }],
                    },
                    Timeline::BoneTranslate {
                        bone: BoneId(1),
                        axes: Axes::X,
                        keys: vec![Vec2Key::shared(0.5, Vec2::new(1.0, 2.0), Interpolation::Stepped)],
                    },
                    Timeline::BoneScale {
                        bone: BoneId(1),
                        axes: Axes::Y,
                        keys: vec![Vec2Key::shared(0.0, Vec2::ONE, Interpolation::Linear)],
                    },
                    Timeline::BoneShear {
                        bone: BoneId(1),
                        axes: Axes::Both,
                        keys: vec![Vec2Key::shared(0.0, Vec2::ZERO, Interpolation::Linear)],
                    },
                    Timeline::SlotColor {
                        slot: SlotId(0),
                        channels: ColorChannels::Rgb,
                        keys: vec![ColorKey::shared(0.0, Rgba::WHITE, Interpolation::Linear)],
                    },
                    Timeline::SlotTwoColor {
                        slot: SlotId(0),
                        channels: ColorChannels::Rgba,
                        keys: vec![TwoColorKey::shared(0.0, Rgba::WHITE, Rgb::BLACK, Interpolation::Linear)],
                    },
                    Timeline::SlotAlpha {
                        slot: SlotId(0),
                        keys: vec![ScalarKey { time: 0.0, value: 0.5, interp: Interpolation::Linear }],
                    },
                    Timeline::SlotAttachment {
                        slot: SlotId(0),
                        keys: vec![
                            AttachmentKey { time: 0.0, name: Some("body".into()) },
                            AttachmentKey { time: 1.0, name: None },
                        ],
                    },
                    Timeline::Deform {
                        slot: SlotId(0),
                        skin: DEFAULT_SKIN,
                        attachment: AttachmentId(0),
                        keys: vec![DeformKey {
                            time: 0.0,
                            offset: 2,
                            values: vec![1.0, 2.0],
                            interp: Interpolation::Linear,
                        }],
                    },
                    Timeline::DrawOrder {
                        keys: vec![
                            DrawOrderKey { time: 0.0, order: Some(vec![SlotId(1), SlotId(0)]) },
                            DrawOrderKey { time: 1.0, order: None },
                        ],
                    },
                    Timeline::Event {
                        keys: vec![EventKey {
                            time: 0.25,
                            event: a2d_core::ir::ids::EventId(0),
                            int_value: 9,
                            float_value: 2.5,
                            string_value: Some("right".into()),
                            volume: 1.0,
                            balance: 0.0,
                        }],
                    },
                    Timeline::IkConstraint {
                        constraint: a2d_core::ir::ids::IkConstraintId(0),
                        keys: vec![IkKey {
                            time: 0.0,
                            mix: 1.0,
                            softness: 0.0,
                            bend_positive: true,
                            compress: false,
                            stretch: true,
                            interp: [Interpolation::Linear; 2],
                        }],
                    },
                    Timeline::TransformConstraint {
                        constraint: a2d_core::ir::ids::TransformConstraintId(0),
                        keys: vec![TransformKey {
                            time: 0.0,
                            mix_rotate: 0.1,
                            mix_x: 0.2,
                            mix_y: 0.3,
                            mix_scale_x: 0.4,
                            mix_scale_y: 0.5,
                            mix_shear_y: 0.6,
                            interp: [Interpolation::Linear; 6],
                        }],
                    },
                    Timeline::PathPosition {
                        constraint: a2d_core::ir::ids::PathConstraintId(0),
                        keys: vec![ScalarKey { time: 0.0, value: 1.0, interp: Interpolation::Linear }],
                    },
                    Timeline::PathSpacing {
                        constraint: a2d_core::ir::ids::PathConstraintId(0),
                        keys: vec![ScalarKey { time: 0.0, value: 2.0, interp: Interpolation::Linear }],
                    },
                    Timeline::PathMix {
                        constraint: a2d_core::ir::ids::PathConstraintId(0),
                        keys: vec![PathMixKey {
                            time: 0.0,
                            mix_rotate: 0.1,
                            mix_x: 0.2,
                            mix_y: 0.3,
                            interp: [Interpolation::Linear; 3],
                        }],
                    },
                ],
            }],
            constraint_order: Vec::new(),
        };
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(0) });
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(1), name: "clip".into(), attachment: AttachmentId(1) });
        ir.skins[1].entries.push(SkinEntry { slot: SlotId(0), name: "body".into(), attachment: AttachmentId(5) });
        ir.rebuild_derived();
        ir
    }

    /// A curve told apart from every other by `x`.
    fn bezier(x: f32) -> Interpolation {
        Interpolation::Bezier(a2d_core::math::Bezier::new(x, 0.25, 0.5, 0.75))
    }

    /// `rich_ir` with everything that formats 21 and 22 added, none of it at its
    /// default.
    fn rich_ir_22() -> SpineIr {
        let mut ir = rich_ir();
        ir.reference_scale = 50.0;
        ir.keeps_constrained = true;
        ir.transform_constraints[0].shortest_turn = false;
        // Two bones, so that this format is seen to keep `uniform` on them. The
        // second constraint has the two flags the other way round.
        ir.ik_constraints[0].bones.push(BoneId(0));
        let (uniform, stretch_zeroes_child_y) = (false, true);
        ir.ik_constraints.push(IkConstraint { uniform, stretch_zeroes_child_y, ..ir.ik_constraints[0].clone() });
        let base = PhysicsConstraint {
            name: "hair".into(),
            order: 3,
            skin_required: true,
            bone: BoneId(1),
            x: 0.1,
            y: 0.2,
            rotate: 0.3,
            scale_x: 0.4,
            shear_x: 0.5,
            limit: 600.0,
            fps: 30,
            inertia: 0.6,
            strength: 70.0,
            damping: 0.8,
            mass_inverse: 0.9,
            wind: 11.0,
            gravity: 12.0,
            mix: 0.15,
            inertia_global: false,
            strength_global: false,
            damping_global: false,
            mass_global: false,
            wind_global: false,
            gravity_global: false,
            mix_global: false,
        };
        // Over the three constraints, flag n of the seven holds the bits of n,
        // so that no two flags read alike.
        let constraint = |bit: u32, name: &str| {
            let flag = |n: u32| n >> bit & 1 == 1;
            PhysicsConstraint {
                name: name.into(),
                inertia_global: flag(1),
                strength_global: flag(2),
                damping_global: flag(3),
                mass_global: flag(4),
                wind_global: flag(5),
                gravity_global: flag(6),
                mix_global: flag(7),
                ..base.clone()
            }
        };
        ir.physics_constraints = vec![constraint(0, "hair"), constraint(1, "tail"), constraint(2, "ear")];
        let timelines = &mut ir.animations[0].timelines;
        for t in timelines.iter_mut() {
            match t {
                Timeline::IkConstraint { keys, .. } => keys[0].interp = [bezier(0.01), bezier(0.02)],
                Timeline::TransformConstraint { keys, .. } => {
                    keys[0].interp = [0.11, 0.12, 0.13, 0.14, 0.15, 0.16].map(bezier)
                }
                Timeline::PathMix { keys, .. } => keys[0].interp = [0.21, 0.22, 0.23].map(bezier),
                _ => {}
            }
        }
        timelines.push(Timeline::BoneInherit {
            bone: BoneId(1),
            keys: vec![
                InheritKey { time: 0.25, inherit: TransformInherit::NoScale },
                InheritKey { time: 0.5, inherit: TransformInherit::OnlyTranslation },
            ],
        });
        let properties = [
            PhysicsProperty::Inertia,
            PhysicsProperty::Strength,
            PhysicsProperty::Damping,
            PhysicsProperty::Mass,
            PhysicsProperty::Wind,
            PhysicsProperty::Gravity,
            PhysicsProperty::Mix,
        ];
        for (i, property) in properties.into_iter().enumerate() {
            timelines.push(Timeline::Physics {
                constraint: (i > 0).then_some(PhysicsConstraintId(1)),
                property,
                keys: vec![ScalarKey { time: 0.5, value: i as f32, interp: bezier(0.3) }],
            });
        }
        timelines.push(Timeline::PhysicsReset { constraint: None, times: vec![0.0, 0.75] });
        timelines.push(Timeline::PhysicsReset { constraint: Some(PhysicsConstraintId(1)), times: vec![1.25] });
        ir.rebuild_derived();
        ir
    }

    /// `rich_ir_22` with what format 23 added.
    fn rich_ir_23() -> SpineIr {
        let mut ir = rich_ir_22();
        let AttachmentKind::Mesh(mesh) = &mut ir.attachments[0].kind else { unreachable!("a mesh") };
        let frames = &mut mesh.sequence.as_mut().expect("a sequence").frames;
        *frames = vec![Some(a2d_core::ir::ids::AtlasRegionId(0)), None];
        let modes = [
            SequenceMode::Hold,
            SequenceMode::Once,
            SequenceMode::Loop,
            SequenceMode::PingPong,
            SequenceMode::OnceReverse,
            SequenceMode::LoopReverse,
            SequenceMode::PingPongReverse,
        ];
        let keys = modes.into_iter().zip(0..).map(|(mode, i)| SequenceKey {
            time: i as f32 * 0.125,
            mode,
            index: i,
            delay: 0.25,
        });
        ir.animations[0].timelines.push(Timeline::Sequence {
            slot: SlotId(0),
            skin: SkinId(0),
            attachment: AttachmentId(0),
            keys: keys.collect(),
        });
        ir.rebuild_derived();
        ir
    }

    /// `rich_ir_23` with what format 24 added.
    fn rich_ir_24() -> SpineIr {
        use ConstraintKind::{Ik, Path, Physics, Transform};
        let mut ir = rich_ir_23();
        ir.skins[1].constraints = vec![(Ik, 1), (Transform, 0), (Path, 0), (Physics, 2)];
        ir
    }

    /// What a package from before format 24 reads as.
    fn before_24(mut ir: SpineIr) -> SpineIr {
        ir.ik_constraints.iter_mut().for_each(|c| c.skin_required = false);
        ir.transform_constraints.iter_mut().for_each(|c| c.skin_required = false);
        ir.path_constraints.iter_mut().for_each(|c| c.skin_required = false);
        ir.physics_constraints.iter_mut().for_each(|c| c.skin_required = false);
        ir
    }

    /// Takes out the empty constraint list of both skins of `rich_ir`, which
    /// format 24 added.
    fn without_skin_lists(mut bytes: Vec<u8>) -> Vec<u8> {
        // How each skin ends: its last entry's attachment, then its bones.
        for (attachment, bones) in [(1u32, &[0u8, 0, 0, 0][..]), (5, &[1, 0, 0, 0, 1, 0])] {
            let end: Vec<u8> = attachment.to_le_bytes().iter().chain(bones).chain(&[0; 4]).copied().collect();
            let at = bytes.windows(end.len()).position(|w| w == end).expect("the skin");
            bytes.drain(at + end.len() - 4..at + end.len());
        }
        bytes
    }

    /// Takes out the empty frame list of the one sequence of `rich_ir`, which
    /// format 23 added.
    fn without_frame_list(mut bytes: Vec<u8>) -> Vec<u8> {
        let fields: Vec<u8> = [4u32, 1, 2, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let at = bytes.windows(fields.len()).position(|w| w == fields).expect("the sequence");
        bytes.drain(at + 16..at + 20);
        bytes
    }

    #[test]
    fn a_version_23_spine_model_lets_every_constraint_act_in_every_skin() {
        let mut ir = rich_ir_23();
        ir.ik_constraints[0].skin_required = true;
        ir.transform_constraints[0].skin_required = true;
        ir.path_constraints[0].skin_required = true;
        ir.physics_constraints[0].skin_required = true;
        let mut bytes = without_skin_lists(Package::from_spine(ir.clone(), "Hero").encode_model().unwrap());
        bytes[4..8].copy_from_slice(&23u32.to_le_bytes());
        let decoded = Package::decode_model(&bytes).unwrap();
        assert_eq!(decoded.as_spine().unwrap(), &before_24(ir));
    }

    #[test]
    fn a_skin_naming_something_missing_is_rejected_on_load() {
        use ConstraintKind::{Ik, Path, Physics, Transform};
        for (kind, index) in [(Ik, 2), (Transform, 1), (Path, 1), (Physics, 3)] {
            let mut ir = rich_ir_24();
            ir.skins[1].constraints = vec![(kind, index)];
            let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
            let err = Package::decode_model(&bytes).unwrap_err().to_string();
            let expected = format!("{} constraint {index} which does not exist", kind.as_str());
            assert!(err.contains(&expected), "{err}");
        }
        let mut ir = rich_ir_24();
        ir.skins[1].bones = vec![BoneId(2)];
        let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
        let err = Package::decode_model(&bytes).unwrap_err().to_string();
        assert!(err.contains("lists bone 2 which does not exist"), "{err}");
    }

    #[test]
    fn a_version_22_spine_model_has_sequences_without_frames() {
        let ir = rich_ir_22();
        let bytes = Package::from_spine(ir.clone(), "Hero").encode_model().unwrap();
        let mut bytes = without_frame_list(without_skin_lists(bytes));
        bytes[4..8].copy_from_slice(&22u32.to_le_bytes());
        let decoded = Package::decode_model(&bytes).unwrap();
        assert_eq!(decoded.as_spine().unwrap(), &before_24(ir));
    }

    #[test]
    fn a_version_20_spine_model_copies_its_one_curve_into_every_value() {
        // Generated by the version 20 writer from `rich_ir()` with these three
        // curves on its constraint keys.
        let bytes = include_bytes!("../tests/fixtures/spine_v20.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 20);
        let mut expected = rich_ir();
        for t in &mut expected.animations[0].timelines {
            match t {
                Timeline::IkConstraint { keys, .. } => keys[0].interp = [Interpolation::Stepped; 2],
                Timeline::TransformConstraint { keys, .. } => keys[0].interp = [bezier(0.1); 6],
                Timeline::PathMix { keys, .. } => keys[0].interp = [bezier(0.2); 3],
                _ => {}
            }
        }
        let decoded = Package::decode_model(bytes).unwrap();
        assert_eq!(decoded.as_spine().unwrap(), &before_24(expected));
    }

    #[test]
    fn a_version_21_spine_model_does_not_keep_constrained_bones() {
        // Format 22 put one flag behind everything else.
        let ir = rich_ir_22();
        let bytes = Package::from_spine(ir.clone(), "Hero").encode_model().unwrap();
        let mut bytes = without_frame_list(without_skin_lists(bytes));
        assert_eq!(bytes.pop(), Some(1));
        bytes[4..8].copy_from_slice(&21u32.to_le_bytes());
        let decoded = Package::decode_model(&bytes).unwrap();
        assert_eq!(decoded.as_spine().unwrap(), &before_24(SpineIr { keeps_constrained: false, ..ir }));
    }

    #[test]
    fn an_older_package_clears_uniform_on_two_ik_bones() {
        // The version 20 fixture, with a second bone put into its one-bone
        // constraint, which has `uniform` set.
        let mut bytes = include_bytes!("../tests/fixtures/spine_v20.model.bin").to_vec();
        let name = b"\x03\0\0\0aim";
        let at = bytes.windows(name.len()).position(|w| w == name).expect("the ik constraint");
        // Past the name: order (4 bytes), skin (1), then the bone count.
        let count = at + name.len() + 5;
        assert_eq!(bytes[count], 1);
        bytes[count] = 2;
        bytes.splice(count + 4..count + 4, 0u16.to_le_bytes());
        let decoded = Package::decode_model(&bytes).unwrap();
        let c = &decoded.as_spine().unwrap().ik_constraints[0];
        assert_eq!(c.bones, [BoneId(0), BoneId(1)]);
        assert!(!c.uniform && !c.stretch_zeroes_child_y);
    }

    #[test]
    fn a_physics_timeline_naming_a_missing_constraint_is_rejected_on_load() {
        let far = Some(PhysicsConstraintId(3));
        for timeline in [
            Timeline::Physics { constraint: far, property: PhysicsProperty::Mix, keys: vec![] },
            Timeline::PhysicsReset { constraint: far, times: vec![] },
        ] {
            let mut ir = rich_ir_22();
            ir.animations[0].timelines.push(timeline);
            let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
            let err = Package::decode_model(&bytes).unwrap_err();
            assert!(err.to_string().contains("physics constraint 3 which does not exist"), "{err}");
        }
    }

    #[test]
    fn a_physics_constraint_without_steps_is_rejected_on_load() {
        let mut ir = rich_ir_22();
        ir.physics_constraints[0].fps = 0;
        let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
        let err = Package::decode_model(&bytes).unwrap_err();
        assert!(err.to_string().contains("0 steps a second"), "{err}");
    }

    #[test]
    fn a_rich_skeleton_round_trips_through_model_bin() {
        for keeps_constrained in [true, false] {
            let ir = SpineIr { keeps_constrained, ..rich_ir_24() };
            let package = Package::from_spine(ir.clone(), "Hero");
            let bytes = package.encode_model().unwrap();
            let decoded = Package::decode_model(&bytes).unwrap();
            assert_eq!(decoded.as_spine().unwrap(), &ir);
        }
    }

    #[test]
    fn encoding_is_byte_stable_across_runs() {
        let a = Package::from_spine(rich_ir(), "Hero").encode_model().unwrap();
        let b = Package::from_spine(rich_ir(), "Hero").encode_model().unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn re_encoding_a_decoded_model_reproduces_the_same_bytes() {
        // This is the property golden tests rely on.
        let first = Package::from_spine(rich_ir_24(), "Hero").encode_model().unwrap();
        let decoded = Package::decode_model(&first).unwrap();
        let PackageModel::Spine(ir) = decoded else { panic!("a Spine package must decode as one") };
        let second = Package::from_spine(ir, "Hero").encode_model().unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn model_bin_starts_with_its_magic_and_version() {
        let bytes = Package::from_spine(rich_ir(), "Hero").encode_model().unwrap();
        assert_eq!(&bytes[..4], MODEL_MAGIC);
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), FORMAT_VERSION);
    }

    #[test]
    fn a_version_1_spine_model_reads_exactly_as_before() {
        // Generated by the version 1 writer from `rich_ir()`. The Spine layout
        // did not change in version 2, so the same bytes must still decode.
        let bytes = include_bytes!("../tests/fixtures/spine_v1.model.bin");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 1);
        let decoded = Package::decode_model(bytes).unwrap();
        assert_eq!(decoded.as_spine().unwrap(), &before_24(rich_ir()));
    }

    #[test]
    fn writers_always_write_the_current_version() {
        let bytes = Package::from_spine(rich_ir(), "Hero").encode_model().unwrap();
        assert_eq!(FORMAT_VERSION, 25);
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 25);
    }

    #[test]
    fn a_file_without_the_magic_is_refused() {
        let err = Package::decode_model(b"not a model at all").unwrap_err();
        assert!(matches!(err, DecodeError::UnsupportedFormat(_)), "{err}");
    }

    #[test]
    fn an_empty_file_is_refused() {
        assert!(Package::decode_model(&[]).is_err());
    }

    #[test]
    fn a_newer_model_version_is_refused_rather_than_misread() {
        let mut bytes = Package::from_spine(rich_ir(), "Hero").encode_model().unwrap();
        bytes[4..8].copy_from_slice(&(FORMAT_VERSION + 1).to_le_bytes());
        let err = Package::decode_model(&bytes).unwrap_err();
        assert!(err.to_string().contains("newer"), "{err}");
    }

    #[test]
    fn truncating_model_bin_anywhere_is_an_error_and_never_a_panic() {
        let full = Package::from_spine(rich_ir_23(), "Hero").encode_model().unwrap();
        for cut in (0..full.len()).step_by(17) {
            let _ = Package::decode_model(&full[..cut]);
        }
    }

    #[test]
    fn corrupting_single_bytes_never_panics() {
        let full = Package::from_spine(rich_ir_23(), "Hero").encode_model().unwrap();
        for at in (8..full.len()).step_by(29) {
            let mut bytes = full.clone();
            bytes[at] ^= 0xff;
            let _ = Package::decode_model(&bytes);
        }
    }

    #[test]
    fn a_dangling_bone_parent_is_rejected_on_load() {
        let mut ir = rich_ir();
        ir.bones[1].parent = Some(BoneId(99));
        let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
        let err = Package::decode_model(&bytes).unwrap_err();
        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn a_bone_parented_to_a_later_bone_is_rejected_on_load() {
        let mut ir = rich_ir();
        ir.bones[0].parent = Some(BoneId(1));
        let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
        let err = Package::decode_model(&bytes).unwrap_err();
        assert!(err.to_string().contains("not before it"), "{err}");
    }

    #[test]
    fn a_dangling_skin_attachment_is_rejected_on_load() {
        let mut ir = rich_ir();
        ir.skins[0].entries[0].attachment = AttachmentId(999);
        let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
        let err = Package::decode_model(&bytes).unwrap_err();
        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn a_constraint_naming_a_missing_bone_or_slot_is_rejected_on_load() {
        // Each of these would index the bone or slot arena out of range at
        // playback, so the package is refused on read instead.
        type Corruption = (&'static str, fn(&mut SpineIr));
        let corruptions: [Corruption; 7] = [
            ("ik bone", |ir| ir.ik_constraints[0].bones[0] = BoneId(99)),
            ("ik target", |ir| ir.ik_constraints[0].target = BoneId(99)),
            ("transform bone", |ir| ir.transform_constraints[0].bones[0] = BoneId(99)),
            ("transform target", |ir| ir.transform_constraints[0].target = BoneId(99)),
            ("path bone", |ir| ir.path_constraints[0].bones[0] = BoneId(99)),
            ("path target slot", |ir| ir.path_constraints[0].target_slot = SlotId(99)),
            ("physics bone", |ir| ir.physics_constraints[0].bone = BoneId(99)),
        ];
        for (what, corrupt) in corruptions {
            let mut ir = rich_ir_22();
            corrupt(&mut ir);
            let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
            let err = Package::decode_model(&bytes).expect_err(what);
            assert!(err.to_string().contains("99 which does not exist"), "{what}: {err}");
        }
    }

    #[test]
    fn slots_that_make_one_frame_too_big_are_rejected_on_load() {
        // 17 slots share one mesh of a sixteenth of the limit.
        let mut ir = rich_ir();
        let (slot, entry) = (ir.slots[0].clone(), ir.skins[0].entries[0].clone());
        let id = AttachmentId::from_index(ir.attachments.len()).unwrap();
        let mut shared = ir.attachments.iter().find(|a| matches!(a.kind, AttachmentKind::Mesh(_))).unwrap().clone();
        let AttachmentKind::Mesh(mesh) = &mut shared.kind else { unreachable!() };
        mesh.triangles = vec![0; MAX_FRAME_GEOMETRY / 16 / 3 * 3];
        ir.attachments.push(shared);
        for _ in 0..17 {
            let slot_id = SlotId::from_index(ir.slots.len()).unwrap();
            ir.slots.push(slot.clone());
            ir.skins[0].entries.push(SkinEntry { slot: slot_id, attachment: id, ..entry.clone() });
        }
        let bytes = Package::from_spine(ir, "Hero").encode_model().unwrap();
        let err = Package::decode_model(&bytes).unwrap_err();
        assert!(err.to_string().contains("one frame can hold"), "{err}");
    }

    #[test]
    fn the_manifest_is_derived_from_the_model() {
        let package = Package::from_spine(rich_ir(), "Hero");
        assert_eq!(package.manifest.display_name, "Hero");
        assert_eq!(package.manifest.source_format, "spine-3.8");
        assert_eq!(package.manifest.default_animation.as_deref(), Some("idle"));
        assert_eq!(package.manifest.animations.len(), 1);
        assert_eq!(package.manifest.textures.len(), 1);
        assert_eq!(package.manifest.textures[0].size, Some([1024, 2048]));
        assert!(package.manifest.textures[0].premultiplied_alpha);
    }

    #[test]
    fn names_windows_cannot_store_as_named_are_refused() {
        for name in [
            "a?.png",
            "a*.png",
            "a<b.png",
            "a>b.png",
            "a|b.png",
            "a\"b.png",
            "a\u{1}b.png",
            "page.",
            "CON",
            "con.png",
            "Nul.txt",
            "AUX.png",
            "PRN",
            "COM1.png",
            "lpt9",
            "com5.tga",
            "COM¹.png",
            "lpt³",
        ] {
            assert!(safe_file_name(name).is_err(), "{name:?} should be refused");
        }
        for name in ["COM0.png", "COM10.png", "console.png", "auxiliary.png", "a.b.png", "hero_2.png"] {
            assert!(safe_file_name(name).is_ok(), "{name:?} should be accepted");
        }
    }

    #[test]
    fn two_texture_names_equal_but_for_case_are_refused_before_anything_is_written() {
        let dir = std::env::temp_dir().join(format!("a2d-pack-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut package = Package::from_spine(rich_ir(), "X");
        package.textures.push(TextureFile { file: "Hero.png".into(), bytes: vec![1] });
        package.textures.push(TextureFile { file: "hero.png".into(), bytes: vec![2] });
        let err = package.write_to(&dir).unwrap_err();
        assert!(err.to_string().contains("apart from case"), "{err}");
        assert!(!dir.exists());
    }

    #[test]
    fn a_page_listed_more_than_once_is_read_once() {
        let dir = std::env::temp_dir().join(format!("a2d-pack-listed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut package = Package::from_spine(rich_ir(), "X");
        for file in ["hero.png", "hero.png", " Hero.png", "other.png"] {
            package.manifest.textures.push(TextureEntry { file: file.into(), size: None, premultiplied_alpha: false });
        }
        for file in ["hero.png", "other.png"] {
            package.textures.push(TextureFile { file: file.into(), bytes: vec![1, 2, 3] });
        }
        package.write_to(&dir).unwrap();
        let back = Package::read_from(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(back.manifest.textures.len(), package.manifest.textures.len());
        assert_eq!(back.textures, package.textures);
    }

    #[test]
    fn a_texture_name_that_escapes_the_directory_leaves_nothing_on_disk() {
        let dir = std::env::temp_dir().join(format!("a2d-pack-unsafe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut package = Package::from_spine(rich_ir(), "X");
        package.textures.push(TextureFile { file: "images/page.png".into(), bytes: vec![1, 2, 3] });
        let err = package.write_to(&dir).unwrap_err();
        assert!(err.to_string().contains("not a plain file name"), "{err}");
        assert!(!dir.exists(), "the refusal must come before anything is written");

        // A bad name in the manifest alone is refused the same way.
        let mut package = Package::from_spine(rich_ir(), "X");
        package.manifest.textures[0].file = "..".into();
        assert!(package.write_to(&dir).is_err());
        assert!(!dir.exists());
    }
    #[test]
    fn the_spine_manifest_default_follows_the_shared_rule() {
        for (names, want) in [(["attack", "stand"], "stand"), (["attack", "x_normal"], "x_normal")] {
            let mut ir = rich_ir();
            let template = ir.animations[0].clone();
            ir.animations = names.iter().map(|n| Animation { name: (*n).into(), ..template.clone() }).collect();
            ir.rebuild_derived();
            assert_eq!(Package::from_spine(ir, "X").manifest.default_animation.as_deref(), Some(want));
        }
    }

    #[test]
    fn a_model_with_no_idle_falls_back_to_its_first_animation() {
        let mut ir = rich_ir();
        ir.animations[0].name = "attack".into();
        ir.rebuild_derived();
        assert_eq!(Package::from_spine(ir, "X").manifest.default_animation.as_deref(), Some("attack"));
    }

    #[test]
    fn plain_file_names_are_accepted() {
        assert_eq!(safe_file_name("texture_00.png").unwrap(), "texture_00.png");
        assert_eq!(safe_file_name("  hero.png  ").unwrap(), "hero.png");
    }

    #[test]
    fn file_names_that_would_escape_the_package_are_refused() {
        for name in ["../secret", "a/b.png", "/etc/passwd", "..", "", "   "] {
            assert!(safe_file_name(name).is_err(), "{name:?} should be refused");
        }
    }

    #[test]
    fn windows_style_paths_are_refused() {
        assert!(safe_file_name("..\\secret").is_err());
        assert!(safe_file_name("dir\\file.png").is_err());
    }

    /// A package whose checks find nothing.
    fn healthy_package() -> Package {
        let package = Package::from_spine(SpineIr::default(), "Hero");
        assert!(package.validate().is_empty(), "{}", package.validate());
        package
    }

    /// A package with one defect the checks themselves find.
    fn defective_package() -> Package {
        let mut ir = SpineIr::default();
        ir.atlas.pages.push(AtlasPage { size: Some((64, 64)), ..AtlasPage::new("hero.png") });
        let package = Package::from_spine(ir, "Hero");
        assert!(!package.validate().is_empty());
        package
    }

    #[test]
    fn import_notes_never_fail_validation() {
        let mut package = healthy_package();
        package.manifest.import_notes = vec!["motions were recovered from clips".into()];
        assert!(package.validate().is_empty(), "{}", package.validate());
    }

    #[test]
    fn an_import_warning_fails_validation_even_when_the_model_shows_no_trace() {
        let mut package = healthy_package();
        package.manifest.import_warnings = vec!["ik constraint \"reach\" unsupported".into()];
        let report = package.validate();
        assert!(!report.is_empty());
        assert!(report.to_string().contains("recorded at import: ik constraint \"reach\" unsupported"), "{report}");
    }

    #[test]
    fn an_import_warning_the_checks_rederive_is_listed_once() {
        let mut package = defective_package();
        let derived: Vec<String> = package.validate().warnings().iter().map(|w| w.to_string()).collect();
        package.manifest.import_warnings = derived.clone();
        let report = package.validate();
        assert_eq!(report.len(), derived.len(), "{report}");
        assert!(!report.to_string().contains("recorded at import"), "{report}");
    }

    #[test]
    fn a_package_older_than_format_9_with_import_warnings_gets_the_hint() {
        let mut package = healthy_package();
        package.manifest.import_warnings = vec!["something the importer said".into()];
        package.manifest.format_version = 8;
        let text = package.validate().to_string();
        assert!(text.contains("predates classified import notes"), "{text}");
        assert!(text.contains("recorded at import: something the importer said"), "{text}");

        package.manifest.format_version = FORMAT_VERSION;
        assert!(!package.validate().to_string().contains("predates classified import notes"));

        // Nothing recorded, nothing to say.
        package.manifest.format_version = 8;
        package.manifest.import_warnings.clear();
        assert!(package.validate().is_empty());
    }

    #[test]
    fn an_older_package_with_skin_constraints_is_told_to_re_import() {
        let old = "skin-scoped ik constraint \"a\" unsupported";
        let notes = |format_version: u32| {
            let mut package = healthy_package();
            package.manifest.format_version = format_version;
            package.manifest.import_warnings = vec![old.to_string()];
            package.validate().to_string()
        };
        let text = notes(23);
        assert!(text.contains("predates stored skin constraints (format 24)"), "{text}");
        assert!(!text.contains(old), "the note replaces the recorded warning: {text}");
        let text = notes(FORMAT_VERSION);
        assert!(text.contains(old) && !text.contains("predates stored skin constraints"), "{text}");
    }

    #[test]
    fn an_older_package_whose_pose_file_was_not_applied_is_told_to_re_import() {
        let old = "a pose file is listed and not applied (poses are not supported)";
        let notes = |format_version: u32| {
            let mut package = Package::from_cubism(a2d_core::ir::cubism::CubismIr::default(), "Hero", "x");
            package.manifest.format_version = format_version;
            package.manifest.import_warnings = vec![old.to_string()];
            package.validate().to_string()
        };
        let text = notes(24);
        assert!(text.contains("predates stored poses (format 25)"), "{text}");
        assert!(!text.contains(old), "the note replaces the recorded warning: {text}");
        let text = notes(FORMAT_VERSION);
        assert!(text.contains(old) && !text.contains("predates stored poses"), "{text}");
    }

    #[test]
    fn corruption_sweep_spine_model_bin_and_manifest_never_panic() {
        let package = Package::from_spine(rich_ir_24(), "Hero");
        let full = package.encode_model().unwrap();
        assert!(Package::decode_model(&full).is_ok(), "baseline must decode");
        a2d_core::sweep::sweep("a2dpack spine model.bin", &full, |b| {
            let _ = Package::decode_model(b);
        });
        let json = package.manifest.to_json().unwrap();
        a2d_core::sweep::sweep_text("a2dpack manifest.json", json.as_bytes(), |b| {
            if let Ok(s) = std::str::from_utf8(b) {
                let _ = Manifest::from_json(s);
            }
        });
    }
}
