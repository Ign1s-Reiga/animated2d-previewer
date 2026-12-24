//! The assembly both Cubism importers share: a MOC3 payload, then motions and
//! physics, into a package, with the same checks and notes either way.

use a2d_core::ir::cubism::{CubismIr, Physics};
use a2d_core::{DecodeError, Degradation, LoadReport};
use a2d_pack::Package;

use crate::games::Importer;

/// Decodes the MOC3 into the IR, reporting its notes. The string is the
/// package's `sourceFormat`.
pub(crate) fn decode_moc(bytes: &[u8], report: &mut LoadReport) -> Result<(CubismIr, String), DecodeError> {
    let parsed = a2d_cubism::Moc3::parse(bytes)?;
    let source_format = format!("cubism-moc3-v{}", parsed.version);
    if !parsed.is_verified_version() {
        report.warn(Degradation::Note(format!(
            "{source_format} is newer than any layout checked against a real model; it is read on the same layout rather than refused"
        )));
    }
    for note in &parsed.notes {
        report.warn(Degradation::Note(note.clone()));
    }
    Ok((parsed.into(), source_format))
}

/// A package from a model that already carries its motions; textures are the
/// caller's to add.
pub(crate) fn package(
    mut model: CubismIr,
    physics: Option<Physics>,
    name: String,
    source_format: String,
    importer: Importer,
    report: &mut LoadReport,
) -> Package {
    // Curves aimed at ids the model lacks (model-level opacity, say) are kept
    // and playback skips them; saying so here keeps that visible at import.
    for degradation in model.unresolved_motion_targets() {
        report.warn(degradation);
    }
    // A parameter the motions suggest should repeat but the source does not
    // mark (or, with no stored flags, one inferred to repeat); say so.
    for degradation in model.repeat_degradations() {
        report.warn(degradation);
    }
    model.physics = physics;
    for degradation in model.unresolved_physics_targets() {
        report.warn(degradation);
    }
    let mut package = Package::from_cubism(model, name, source_format);
    // Informational only: the importer is the last layer allowed to know this,
    // and nothing downstream branches on it (spec §2).
    package.manifest.source_game = importer.as_str().to_string();
    package
}

/// Copies the import report into the manifest, so `preview` and `validate`
/// can show it after the source is gone. Notes and other degradations are kept
/// apart; see [`crate::generic::record_report`].
///
/// Unresolved motion and physics targets and repeat notes are left out: they are re-derived
/// from the IR every time the package is opened and validated, so persisting
/// them as well would print each one twice. Order is the report's insertion order, which is
/// deterministic for a given source.
pub(crate) fn record_warnings(package: &mut Package, report: &LoadReport) {
    let rederived = match &package.model {
        a2d_pack::PackageModel::Cubism(ir) => {
            let mut all = ir.unresolved_motion_targets();
            all.extend(ir.unresolved_physics_targets());
            all.extend(ir.repeat_degradations());
            all
        }
        _ => Vec::new(),
    };
    crate::generic::record_report(package, report.warnings().iter().filter(|w| !rederived.contains(w)));
}

/// The motion's name from its source path: the file stem without
/// `.motion3.json`, falling back to the behaviour's own name.
pub(crate) fn motion_stem(motion_name: &str, behaviour_name: &str) -> String {
    let file = motion_name.rsplit(['/', '\\']).next().unwrap_or(motion_name);
    let lower = file.to_ascii_lowercase();
    let stem = match lower.strip_suffix(".motion3.json") {
        Some(_) => &file[..file.len() - ".motion3.json".len()],
        None => file,
    };
    if !stem.is_empty() {
        stem.to_string()
    } else if !behaviour_name.is_empty() {
        behaviour_name.to_string()
    } else {
        "motion".to_string()
    }
}

/// Gives every name a unique form, deterministically, reporting each rename.
///
/// Input order decides who keeps the bare name, so callers sort first.
pub(crate) fn dedupe_names(names: &mut [String], report: &mut LoadReport) {
    for i in 0..names.len() {
        let taken = |candidate: &str, upto: usize, names: &[String]| names[..upto].iter().any(|n| n == candidate);
        if !taken(&names[i], i, names) {
            continue;
        }
        let original = names[i].clone();
        let mut n = 2usize;
        // A suffixed name must not collide with a later, genuine one either.
        let unique = loop {
            let candidate = format!("{original}_{n}");
            if !taken(&candidate, i, names) && !names[i + 1..].contains(&candidate) {
                break candidate;
            }
            n += 1;
        };
        report.note(format!("two motions are named {original:?}; the later one is renamed {unique:?}"));
        names[i] = unique;
    }
}
