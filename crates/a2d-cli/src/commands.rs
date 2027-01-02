//! Command implementations.
//!
//! Every command prints the [`LoadReport`] it produced. Spec §16 requires
//! degradations to be surfaced, and a warning that no CLI surface prints is a
//! bug — so the printing lives here, once, and every path goes through it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use a2d_core::{AnimatedModel, DecodeError, LoadReport, RenderList, Rgba, RuntimeError};
use a2d_cubism::{CubismEmit, CubismEval};
use a2d_desktop::{LoadedModel, Viewer, ViewerError};
use a2d_import::games::{self, Importer};
use a2d_import::generic;
use a2d_pack::Package;
use a2d_render::{Camera, FrameSettings, GpuContext, OffscreenTarget, RenderError, Renderer, Rgba8Image, Viewport};
use a2d_runtime::GenericSpineModel;

/// Anything a command can fail with.
///
/// Kept local to the CLI rather than folded into [`DecodeError`]: a failed
/// `writeln!` to stdout is a property of this program, not of asset decoding,
/// and [`DecodeError::Io`] carries an asset path that would be a lie here.
#[derive(Debug)]
pub enum CliError {
    Decode(DecodeError),
    Runtime(RuntimeError),
    Render(RenderError),
    Viewer(ViewerError),
    Output(std::io::Error),
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::Decode(e) => write!(f, "{e}"),
            CliError::Runtime(e) => write!(f, "{e}"),
            CliError::Render(e) => write!(f, "{e}"),
            CliError::Viewer(e) => write!(f, "{e}"),
            CliError::Output(e) => write!(f, "could not write output: {e}"),
        }
    }
}

impl std::error::Error for CliError {}

impl From<DecodeError> for CliError {
    fn from(e: DecodeError) -> Self {
        CliError::Decode(e)
    }
}

impl From<RuntimeError> for CliError {
    fn from(e: RuntimeError) -> Self {
        CliError::Runtime(e)
    }
}

impl From<RenderError> for CliError {
    fn from(e: RenderError) -> Self {
        CliError::Render(e)
    }
}

impl From<ViewerError> for CliError {
    fn from(e: ViewerError) -> Self {
        CliError::Viewer(e)
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        CliError::Output(e)
    }
}

/// Renders a report to a writer, or says the load was clean.
pub fn print_report(out: &mut dyn std::io::Write, report: &LoadReport) -> std::io::Result<()> {
    if report.is_empty() {
        writeln!(out, "\nLoaded cleanly.")
    } else {
        writeln!(out, "\n{report}")
    }
}

fn resolve_importer(input: &Path, requested: Option<&str>) -> Result<Importer, DecodeError> {
    match requested {
        None => {
            // A bundle is identified by what it holds, and one that holds both
            // shapes or neither is an error rather than a guess (spec §10).
            if let Some(bytes) = unity_bundle_bytes(input) {
                return games::identify_bundle(&bytes).map_err(game_hint);
            }
            games::guess_importer(input).map_err(game_hint)
        }
        Some(name) => named_importer(name),
    }
}

/// The importer a `--game` flag names.
fn named_importer(name: &str) -> Result<Importer, DecodeError> {
    Importer::parse(name).ok_or_else(|| {
        DecodeError::UnsupportedFormat(format!(
            "unknown importer {name:?}; expected one of: {}",
            Importer::all().iter().map(|i| i.as_str()).collect::<Vec<_>>().join(", ")
        ))
    })
}

/// A bundle that could be either family lists the flags that choose one.
fn game_hint(e: DecodeError) -> DecodeError {
    match e {
        DecodeError::Ambiguous { candidates } if candidates.iter().all(|c| Importer::parse(c).is_some()) => {
            DecodeError::Ambiguous { candidates: candidates.iter().map(|c| format!("--game {c}")).collect() }
        }
        other => other,
    }
}

/// Reads an optional `--game` value for `preview`.
pub fn parse_game(name: Option<&str>) -> Result<Option<Importer>, CliError> {
    Ok(name.map(named_importer).transpose()?)
}

/// The refusal for a loose-file importer pointed at a Unity bundle.
fn loose_importer_on_bundle(importer: Importer) -> DecodeError {
    DecodeError::UnsupportedFormat(format!("the {} importer reads loose files, not Unity bundles", importer.as_str()))
}

/// One line on a model's physics rig, shared by `inspect` and `validate`.
fn physics_summary(physics: Option<&a2d_core::ir::cubism::Physics>) -> String {
    match physics {
        None => "none".to_string(),
        Some(p) => {
            let sum = |f: fn(&a2d_core::ir::cubism::PhysicsGroup) -> usize| p.groups.iter().map(f).sum::<usize>();
            let rate = p.fps.map(|fps| format!(", {fps} steps/s")).unwrap_or_default();
            format!(
                "{} groups, {} inputs, {} outputs, {} particles{rate}",
                p.groups.len(),
                sum(|g| g.inputs.len()),
                sum(|g| g.outputs.len()),
                sum(|g| g.particles.len())
            )
        }
    }
}

/// One line on a model's pose, shared by `inspect` and `validate`.
fn pose_summary(pose: Option<&a2d_core::ir::cubism::PartPose>) -> String {
    match pose {
        None => "none".to_string(),
        Some(p) => format!("{} groups, {} s fade", p.groups.len(), p.fade),
    }
}

/// `animated2d inspect <input>`
pub fn inspect(out: &mut dyn std::io::Write, input: &Path, game: Option<&str>) -> Result<(), CliError> {
    writeln!(out, "Input:    {}", input.display())?;

    // A Unity bundle holds a whole model rather than files on disk, so it is
    // opened directly. Which importer applies cannot be told from the container
    // alone -- Spine and Cubism ship in identical archives -- so the answer
    // comes from what is inside, and is printed there rather than guessed here.
    if let Some(bytes) = unity_bundle_bytes(input) {
        return inspect_unity_bundle(out, &bytes, game);
    }

    let importer = resolve_importer(input, game)?;
    writeln!(out, "Importer: {}", importer.as_str())?;
    if importer == Importer::CubismFiles {
        return inspect_cubism_files(out, input);
    }

    // Identify every file first, so a directory that holds nothing loadable
    // still tells the user what it does hold.
    let listing = classify_path(input);
    if !listing.is_empty() {
        writeln!(out, "\nFiles:")?;
        for (name, kind) in &listing {
            writeln!(out, "  {name}  —  {kind}")?;
        }
    }

    let sets = games::discover(importer, input)?;
    let mut report = LoadReport::new();

    for set in &sets {
        writeln!(out, "\nCharacter: {}", set.name)?;
        writeln!(out, "  skeleton: {}", set.skeleton.display())?;
        writeln!(out, "  version:  spine {}", set.skeleton_version)?;
        match &set.atlas {
            Some(atlas) => writeln!(out, "  atlas:    {}", atlas.display())?,
            None => writeln!(out, "  atlas:    (none found)")?,
        }

        let ir = generic::decode_ir(set, &mut report)?;

        writeln!(out, "  bones:    {}", ir.bones.len())?;
        writeln!(out, "  slots:    {}", ir.slots.len())?;
        writeln!(out, "  skins:    {}", ir.skins.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "))?;
        writeln!(out, "  attachments: {}", ir.attachment_count())?;

        writeln!(out, "  textures:")?;
        if ir.atlas.pages.is_empty() {
            writeln!(out, "    (none)")?;
        }
        for page in &ir.atlas.pages {
            let size = page.size.map(|(w, h)| format!("{w}x{h}")).unwrap_or_else(|| "size unknown".into());
            let pma = if page.premultiplied_alpha { ", premultiplied" } else { "" };
            writeln!(out, "    {} ({size}{pma})", page.name)?;
        }

        writeln!(out, "  animations:")?;
        if ir.animations.is_empty() {
            writeln!(out, "    (none)")?;
        }
        for animation in &ir.animations {
            writeln!(
                out,
                "    {:<28} {:>7.3}s  {} timelines",
                animation.name,
                animation.duration,
                animation.timelines.len()
            )?;
        }

        // Bounds come from the runtime posing the setup pose, which is the same
        // path the viewer takes.
        let model = GenericSpineModel::load(Arc::new(ir), &set.name);
        let bounds = model.bounds();
        if bounds.is_empty() {
            writeln!(out, "  bounds:   (empty — nothing drawable)")?;
        } else {
            let size = bounds.size();
            writeln!(
                out,
                "  bounds:   {:.1},{:.1} to {:.1},{:.1}  ({:.0}x{:.0})",
                bounds.min.x, bounds.min.y, bounds.max.x, bounds.max.y, size.x, size.y
            )?;
        }
        model.absorb_degradations(&mut report);
    }

    print_report(out, &report)?;
    Ok(())
}

/// `inspect` of a loose Cubism folder: imports it in memory and lists the result.
fn inspect_cubism_files(out: &mut dyn std::io::Write, input: &Path) -> Result<(), CliError> {
    let mut report = LoadReport::new();
    let found = a2d_import::import_cubism_files(input, &mut report)?;
    let Some(ir) = found.package.model.as_cubism() else {
        return Err(DecodeError::UnsupportedFormat("the importer did not produce a Cubism model".into()).into());
    };
    writeln!(out, "\nCubism model: {}", found.package.manifest.display_name)?;
    writeln!(out, "  model3:      {}", found.model3.display())?;
    writeln!(out, "  source:      {}", found.package.manifest.source_format)?;
    let c = ir.canvas;
    writeln!(out, "  canvas:      {} x {} px at {} px/unit", c.size.0, c.size.1, c.pixels_per_unit)?;
    writeln!(out, "  parameters:  {}", ir.parameters.len())?;
    writeln!(out, "  parts:       {}", ir.part_ids.len())?;
    writeln!(out, "  drawables:   {}", ir.drawables.len())?;
    let vertices: usize = ir.drawables.iter().map(|d| d.uvs.len()).sum();
    let triangles: usize = ir.drawables.iter().map(|d| d.indices.len() / 3).sum();
    writeln!(out, "  mesh:        {vertices} vertices, {triangles} triangles")?;
    writeln!(
        out,
        "  deformers:   {} ({} warp, {} rotation)",
        ir.deformers.len(),
        ir.warp_deformers.len(),
        ir.rotation_deformers.len()
    )?;
    if !ir.glues.is_empty() {
        writeln!(out, "  glues:       {}", ir.glues.len())?;
    }

    writeln!(out, "\n  textures:")?;
    if found.pages.is_empty() {
        writeln!(out, "    (none)")?;
    }
    for page in &found.pages {
        let source = page.source.as_deref().unwrap_or("(not a path)");
        match page.size {
            Some((w, h)) => writeln!(out, "    {source}  ({w}x{h})")?,
            None => writeln!(out, "    {source}  (not read)")?,
        }
    }

    writeln!(out, "\n  motions:")?;
    if ir.motions.is_empty() {
        writeln!(out, "    (none)")?;
    }
    for motion in &ir.motions {
        writeln!(
            out,
            "    {:<28} {:>7.3}s  {} curves",
            motion.name,
            motion.duration,
            motion.curves.len() + motion.part_curves.len()
        )?;
    }

    writeln!(out, "\n  physics:     {}", physics_summary(ir.physics.as_ref()))?;
    writeln!(out, "  pose:        {}", pose_summary(ir.part_pose.as_ref()))?;
    print_hit_areas(out, &ir.hit_areas, &ir.drawable_ids)?;
    print_report(out, &report)?;
    Ok(())
}

/// `animated2d import <input> -o <output>`
pub fn import(out: &mut dyn std::io::Write, input: &Path, output: &Path, game: Option<&str>) -> Result<(), CliError> {
    let (package, report) = import_input(input, game)?;
    package.write_to(output)?;
    describe_import(out, output, &package, &report)
}

/// Reconstructs the one character `input` holds.
fn import_input(input: &Path, game: Option<&str>) -> Result<(Package, LoadReport), DecodeError> {
    let importer = resolve_importer(input, game)?;

    // A Unity bundle arrives as one file holding one character, so it needs
    // none of the pairing that discovery does for loose files; the importer
    // layer reads it whole.
    // A loose-file importer pointed at a bundle goes the same way, to be refused
    // with a message that says why.
    if matches!(importer, Importer::UnityCubism | Importer::UnitySpine) || unity_bundle_bytes(input).is_some() {
        return games::import_bundle_file(importer, input);
    }

    if importer == Importer::CubismFiles {
        let mut report = LoadReport::new();
        let package = a2d_import::import_cubism_files(input, &mut report)?.package;
        return Ok((package, report));
    }

    let sets = games::discover(importer, input)?;

    if sets.len() > 1 {
        // A package holds one character; ask for a narrower input instead. File
        // names, because a `.json` and a `.skel` of one character share a stem.
        let file =
            |s: &generic::SpineSourceSet| s.skeleton.file_name().unwrap_or_default().to_string_lossy().into_owned();
        return Err(DecodeError::Ambiguous { candidates: sets.iter().map(file).collect() });
    }
    games::import(importer, &sets[0])
}

/// The shape every `import` prints, whichever importer produced the package.
fn describe_import(
    out: &mut dyn std::io::Write,
    output: &Path,
    package: &Package,
    report: &LoadReport,
) -> Result<(), CliError> {
    writeln!(out, "Imported {} -> {}", package.manifest.display_name, output.display())?;
    writeln!(out, "  model type:    {}", package.manifest.model_type.as_str())?;
    writeln!(out, "  source format: {}", package.manifest.source_format)?;
    writeln!(out, "  source game:   {}", package.manifest.source_game)?;
    writeln!(out, "  animations:    {}", package.manifest.animations.len())?;
    writeln!(out, "  textures:      {}", package.textures.len())?;
    if let Some(default) = &package.manifest.default_animation {
        writeln!(out, "  default:       {default}")?;
    }
    if let Some(ir) = package.model.as_cubism() {
        print_hit_areas(out, &ir.hit_areas, &ir.drawable_ids)?;
    }
    print_report(out, report)?;
    Ok(())
}

/// `animated2d validate <package>`
pub fn validate(out: &mut dyn std::io::Write, package_dir: &Path) -> Result<bool, CliError> {
    let package = Package::read_from(package_dir)?;
    writeln!(out, "Package:  {}", package_dir.display())?;
    writeln!(out, "  name:          {}", package.manifest.display_name)?;
    writeln!(out, "  model type:    {}", package.manifest.model_type.as_str())?;
    writeln!(out, "  source format: {}", package.manifest.source_format)?;
    writeln!(out, "  animations:    {}", package.manifest.animations.len())?;
    writeln!(out, "  textures:      {}/{}", package.textures.len(), package.manifest.textures.len())?;
    if let Some(ir) = package.model.as_cubism() {
        writeln!(out, "  physics:       {}", physics_summary(ir.physics.as_ref()))?;
        writeln!(out, "  pose:          {}", pose_summary(ir.part_pose.as_ref()))?;
        print_handovers(out, ir)?;
        print_look(out, ir.look.as_ref())?;
        print_hit_areas(out, &ir.hit_areas, &ir.drawable_ids)?;
    }
    if let Some(ir) = package.model.as_spine() {
        // Information, not a warning: an empty animation is legitimate source
        // data and plays as authored, so it is listed but does not fail the
        // check.
        for animation in ir.animations.iter().filter(|a| a.timelines.is_empty()) {
            writeln!(
                out,
                "  empty animation: {:?} (no timelines, duration {:.3} s)",
                animation.name, animation.duration
            )?;
        }
    }

    // `manifest.import_notes` holds only the entries the importer marked as
    // information (the package plays as the source would). They were shown at
    // import and never fail the check.
    if !package.manifest.import_notes.is_empty() {
        writeln!(out, "\nRecorded at import (information, does not fail validation):")?;
        for note in &package.manifest.import_notes {
            writeln!(out, "- {note}")?;
        }
    }

    // The checks' findings decide pass or fail. They include every entry the
    // importer recorded except information, as `recorded at import:` lines, so a
    // dropped or approximated piece of data fails here whatever its kind.
    let mut report = package.validate();
    if predates_spine_4_rules(&package) {
        report.note(
            "this package predates the curve and constraint rules of Spine 4.x (package format 22): some parts may \
             move differently from the source; re-import the source",
        );
    }
    if report.is_empty() {
        writeln!(out, "\nNo problems found.")?;
    } else {
        writeln!(out, "\nProblems:")?;
        for finding in report.warnings() {
            writeln!(out, "- {finding}")?;
        }
    }
    Ok(report.is_empty())
}

/// Here and not in [`Package::validate`], because a2d-pack may not branch on the
/// version of a source.
fn predates_spine_4_rules(package: &Package) -> bool {
    let version = package.model.as_spine().and_then(|ir| a2d_spine::SpineVersion::parse(&ir.metadata.source_version));
    package.manifest.format_version < 22 && version.is_some_and(|v| v.major == 4)
}

/// Timestamps rendered when exporting frames, and by the visual regression
/// tests.
///
/// Fixed by spec §17.3 so a regression is always compared at the same instants.
pub const REGRESSION_TIMESTAMPS: [f32; 4] = [0.0, 0.25, 0.5, 1.0];

/// Size of an exported frame, in pixels.
const EXPORT_SIZE: u32 = 512;

/// `animated2d preview <input> [-o <dir>]`
///
/// Without `-o`, opens the character in the desktop viewer (spec §14). With `-o`,
/// renders the regression timestamps offscreen and writes them as PNGs, which
/// is what a machine with no display or no compositor can still do.
/// Renders a Cubism model straight out of a Unity bundle.
///
/// The package pipeline does not reach Cubism yet, so this goes from bundle to
/// pixels directly. It exists to answer one question -- does the model come out
/// looking like the character -- which nothing structural can answer.
/// Opens a Spine rig from a Unity bundle in the desktop window.
///
/// Phase 5's goal: a Unity-packaged rig shown through the ordinary Generic
/// Spine runtime, with no Unity knowledge below the importer.
fn open_spine_bundle(
    out: &mut dyn std::io::Write,
    path: &Path,
    bytes: Vec<u8>,
    mut report: LoadReport,
    frames_dir: Option<&Path>,
    flags: ViewerFlags,
) -> Result<(), CliError> {
    // The same discovery `import` uses, so what is previewed is what imports.
    let mut rig = a2d_import::discover_single_rig(&bytes, &mut report)?;
    drop(bytes);
    let ir = a2d_import::decode_rig(&rig, &mut report)?;
    writeln!(out, "Rig:       {} bones, {} slots, {}", ir.bones.len(), ir.slots.len(), rig.skeleton_version)?;

    // A page with no texture keeps its slot so texture ids stay aligned with
    // the atlas.
    let mut pages = Vec::with_capacity(ir.atlas.pages.len());
    for (page, (_, image)) in ir.atlas.pages.iter().zip(std::mem::take(&mut rig.pages)) {
        let sampler = a2d_render::SamplerConfig {
            min_filter: page.min_filter,
            mag_filter: page.mag_filter,
            u_wrap: page.u_wrap,
            v_wrap: page.v_wrap,
        };
        let image = image.map(|t| Rgba8Image { width: t.width, height: t.height, pixels: t.rgba });
        if image.is_none() {
            report.note(format!("texture page {:?} is missing or could not be read", page.name));
        } else {
            writeln!(out, "Texture:   {}", page.name)?;
        }
        pages.push((page.name.clone(), image, page.premultiplied_alpha, sampler));
    }

    let name = rig.name.clone();
    drop(rig);
    let mut model = a2d_runtime::GenericSpineModel::load(std::sync::Arc::new(ir), &name);
    // Pose before framing: a skeleton's setup pose can be degenerate, and the
    // bounds are what say whether there is anything to look at.
    if let Some(first) = model.default_animation().map(str::to_string) {
        let _ = a2d_core::AnimatedModel::pose_at(&mut model, &first, 0.0);
        writeln!(out, "Animation: {first}")?;
    }
    let bounds = a2d_core::AnimatedModel::bounds(&model);
    writeln!(out, "Bounds:    x {:.1}..{:.1}  y {:.1}..{:.1}", bounds.min.x, bounds.max.x, bounds.min.y, bounds.max.y)?;
    let loaded = a2d_desktop::LoadedModel::from_parts(path, Box::new(model), pages, &mut report);
    if let Some(dir) = frames_dir {
        return render_frames(out, loaded, dir, report);
    }
    run_viewer(out, Some(path), vec![loaded], report, flags)
}

/// One decoded texture page: its file name, the image (`None` when it could
/// not be had) and whether it is premultiplied.
type CubismPage = (String, Option<Rgba8Image>, bool);

/// Decodes the pages a Cubism package lists, one entry per manifest entry.
///
/// A page that is missing or does not decode keeps its slot as `None` and is
/// noted in `report`: skipping it would shift every later page into its place
/// and draw the wrong art.
fn cubism_pages(package: &Package, report: &mut LoadReport) -> Vec<CubismPage> {
    let decoded = a2d_render::decode_pages(&package.manifest.textures, |entry| {
        let file = package.textures.iter().find(|t| t.file == entry.file)?;
        Some((&file.bytes, &entry.file))
    });
    let mut pages = Vec::with_capacity(decoded.len());
    for (entry, decoded) in package.manifest.textures.iter().zip(decoded) {
        let image = match decoded {
            Some(Ok(image)) => Some(image),
            Some(Err(e)) => {
                report.note(format!(
                    "texture page {:?} could not be decoded, so a placeholder is drawn instead: {e}",
                    entry.file
                ));
                None
            }
            None => {
                report.note(format!(
                    "texture page {:?} is listed but missing from the package; a placeholder is drawn instead",
                    entry.file
                ));
                None
            }
        };
        pages.push((entry.file.clone(), image, entry.premultiplied_alpha));
    }
    let listed = pages.len();
    if listed == 0 {
        report.note("the package lists no texture; a placeholder is drawn instead");
    } else if let Some(ir) = package.model.as_cubism() {
        let beyond = ir.drawables.iter().filter(|d| d.texture as usize >= listed).count();
        if beyond > 0 {
            report.note(format!(
                "{beyond} drawable(s) name a texture page beyond the {listed} listed; a placeholder is drawn instead"
            ));
        }
    }
    pages
}

/// Whether `input` is for the package reader and not for an importer: a package,
/// a broken one, or nothing at all, which the reader says best.
fn is_package(input: &Path) -> bool {
    !input.exists() || input.join("model.bin").exists() || a2d_pack::Manifest::read_from(input).is_ok()
}

/// Seeds a report with what the importer recorded in a package read from disk.
///
/// A package imported in memory (a bundle opened directly) already has its
/// warnings in the live import report, and `record_warnings` copied the same
/// ones into the manifest; seeding from the manifest as well would print each
/// twice. So the manifest is read back only when the package came from disk.
fn seed_report(recorded: &[String], report: &mut LoadReport, from_disk: bool) {
    if !from_disk {
        return;
    }
    for warning in recorded {
        report.note(format!("recorded at import: {warning}"));
    }
}

/// The most files a folder may hold to be imported by the viewer.
const MOST_FILES: usize = 2000;

fn is_crowded(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok_and(|files| files.take(MOST_FILES + 1).count() > MOST_FILES)
}

/// Whether [`open_character`] makes the same model of `input` as was made of it
/// with `game`, so that the next start can.
fn reopens(input: &Path, game: Option<Importer>) -> bool {
    game.is_none() && !is_crowded(input)
}

/// Opens a character for the viewer, whichever family it is of: a package, or
/// anything else `import` takes, which is imported in memory.
fn open_character(path: &Path, report: &mut LoadReport) -> Result<LoadedModel, ViewerError> {
    let package = if is_package(path) {
        let package = Package::read_from(path)?;
        seed_report(&package.manifest.recorded_at_import(), report, true);
        package
    } else {
        // The Spine importers read every file of a folder. In one with thousands
        // that takes minutes, and the viewer can open nothing else meanwhile.
        // shortcut: this counts files and not bytes; tell a file's kind by its
        // first bytes in the importer if folders of large files get dropped.
        if is_crowded(path) {
            let message = format!("{} holds over {MOST_FILES} files; choose one of the character's", path.display());
            return Err(DecodeError::UnsupportedFormat(message).into());
        }
        let (package, imported) = import_input(path, None)?;
        report.absorb(imported);
        package
    };
    let model = match package.manifest.model_type {
        a2d_pack::ModelType::Spine => LoadedModel::from_package(path, &package, report)?,
        a2d_pack::ModelType::Cubism => cubism_loaded(path, &package, report)?.0,
    };
    Ok(model.reopenable())
}

/// Turns a Cubism package into a viewer-ready model with its texture pages, and
/// the lines describing it for whoever has somewhere to print them.
///
/// Every Cubism path -- a package, or a bundle imported into one -- goes through
/// here, so the window and the frame export show the same thing, motions
/// included. `a2d-desktop` cannot build this itself (it may not depend on a
/// decoder, spec §3), so the model is built here and handed over behind the
/// shared interface.
fn cubism_loaded(
    path: &Path,
    package: &Package,
    report: &mut LoadReport,
) -> Result<(LoadedModel, String), DecodeError> {
    let ir = package
        .model
        .as_cubism()
        .ok_or_else(|| DecodeError::UnsupportedFormat("the package does not hold a Cubism model".into()))?;
    let mut summary = format!("Model:     {} drawables, {} parameters\n", ir.drawables.len(), ir.parameters.len());

    let mut pages = Vec::new();
    for (name, image, premultiplied) in cubism_pages(package, report) {
        if let Some(image) = &image {
            summary += &format!("Texture:   {name} {}x{}\n", image.width, image.height);
        }
        pages.push((name, image, premultiplied, Default::default()));
    }
    if pages.is_empty() {
        pages.push(("missing".to_string(), None, false, Default::default()));
    }

    let model = a2d_cubism::GenericCubismModel::load(ir.clone(), package.manifest.display_name.clone());
    if !model.unstable().is_empty() {
        report.note(format!("{} drawable(s) could not be posed and are drawn undeformed", model.unstable().len()));
    }
    match a2d_core::preferred_animation(model.animations()) {
        Some(name) => summary += &format!("Animation: {name} ({} motion(s))\n", model.animations().len()),
        None => summary += "Animation: none; the model has no motions\n",
    }
    Ok((LoadedModel::from_parts(path, Box::new(model), pages, report), summary))
}

/// Opens a Cubism package in the desktop window, or renders its frames.
///
/// `report` carries whatever produced the package (a bundle import, say).
/// `path` is the input the user gave; whether it was a bundle or a package on
/// disk decides if the recorded import warnings are the only copy.
fn preview_cubism(
    out: &mut dyn std::io::Write,
    path: &Path,
    package: Package,
    mut report: LoadReport,
    frames_dir: Option<&Path>,
    flags: ViewerFlags,
) -> Result<(), CliError> {
    seed_report(&package.manifest.recorded_at_import(), &mut report, is_package(path));
    if let Some(dir) = frames_dir {
        return render_cubism_frames(out, path, &package, dir, report);
    }
    let (loaded, summary) = cubism_loaded(path, &package, &mut report)?;
    drop(package); // Its files would stay in memory for as long as the window is open.
    write!(out, "{summary}")?;
    run_viewer(out, Some(path), vec![loaded], report, flags)
}

/// Renders a Cubism package at the regression timestamps of its default motion.
///
/// A model with no motions has nothing to play, so it keeps a single rest-pose
/// frame rather than four identical ones.
fn render_cubism_frames(
    out: &mut dyn std::io::Write,
    path: &Path,
    package: &Package,
    frames_dir: &Path,
    mut report: LoadReport,
) -> Result<(), CliError> {
    let ir = package
        .model
        .as_cubism()
        .ok_or_else(|| DecodeError::UnsupportedFormat("the package does not hold a Cubism model".into()))?;
    if ir.motions.is_empty() {
        writeln!(out, "  note: the model has no motions; rendering its rest pose only (pose.png)")?;
        let pages = cubism_pages(package, &mut report);
        return render_cubism_pose(out, ir, &pages, frames_dir, &report);
    }
    let (loaded, summary) = cubism_loaded(path, package, &mut report)?;
    write!(out, "{summary}")?;
    // The camera is fitted from the model's canvas (see `GenericCubismModel::bounds`),
    // so the frames are framed the way the single rest-pose export is.
    render_frames(out, loaded, frames_dir, report)
}

/// Renders a Cubism model's rest pose to a single frame, once its pages exist.
fn render_cubism_pose(
    out: &mut dyn std::io::Write,
    model: &a2d_cubism::CubismIr,
    pages: &[CubismPage],
    frames_dir: &Path,
    report: &LoadReport,
) -> Result<(), CliError> {
    let pose = model.pose(&a2d_cubism::start_values(model));
    writeln!(out, "Model:     {} drawables, {} parameters", model.drawables.len(), model.parameters.len())?;
    if !pose.is_stable() {
        writeln!(out, "  note: {} drawable(s) could not be posed", pose.unstable.len())?;
    }

    let mut list = RenderList::new();
    model.emit(&pose, &mut list);
    writeln!(out, "Meshes:    {}", list.meshes().len())?;

    let gpu = GpuContext::headless()?;
    writeln!(out, "GPU:       {} ({})", gpu.adapter_name, gpu.backend)?;
    let mut renderer = Renderer::new(gpu.clone());
    // In list order, so that each page takes the slot its drawables name. A
    // missing one still takes its slot.
    for (name, image, premultiplied) in pages {
        match image {
            Some(image) => {
                writeln!(out, "Texture:   {name} {}x{}", image.width, image.height)?;
                renderer.textures_mut().upload(&gpu, name, image, *premultiplied, Default::default())?;
            }
            None => {
                writeln!(out, "Texture:   {name} unavailable; drawing a placeholder")?;
                renderer.textures_mut().install_fallback(&gpu)?;
            }
        }
    }
    if pages.is_empty() {
        writeln!(out, "Texture:   none; drawing a placeholder")?;
    }
    // Last, so that it takes no page's slot and catches any index past them.
    renderer.textures_mut().install_fallback(&gpu)?;

    let target = OffscreenTarget::new(&gpu, EXPORT_SIZE, EXPORT_SIZE)?;
    let viewport = Viewport::new(EXPORT_SIZE, EXPORT_SIZE);

    // Frame by the canvas, not by the posed bounds. A single drawable that
    // poses wrongly would otherwise dominate the fit and shrink the character
    // to nothing, which is exactly what happened first time round.
    let canvas = model.canvas;
    let (half_w, half_h) = (canvas.size.0 / canvas.pixels_per_unit * 0.5, canvas.size.1 / canvas.pixels_per_unit * 0.5);
    let mut frame = a2d_core::Aabb::EMPTY;
    frame.extend(a2d_core::Vec2::new(-half_w, -half_h));
    frame.extend(a2d_core::Vec2::new(half_w, half_h));
    if let Some((lo, hi)) = model.bounds(&pose) {
        writeln!(out, "Bounds:    x {:.3}..{:.3}  y {:.3}..{:.3}", lo.x, hi.x, lo.y, hi.y)?;
    }
    writeln!(out, "Canvas:    {:.3} x {:.3} units", half_w * 2.0, half_h * 2.0)?;
    let camera = Camera::fit(frame, viewport, 0.04);

    let settings = FrameSettings::new(viewport, camera).with_clear_color(Rgba::new(0.0, 0.0, 0.0, 0.0));
    let stats = renderer.render(target.view(), target.format(), settings, &list)?;
    let image = target.read_pixels(&gpu)?;

    std::fs::create_dir_all(frames_dir)
        .map_err(|e| DecodeError::corrupt(format!("could not create {}: {e}", frames_dir.display())))?;
    let path = frames_dir.join("pose.png");
    let png = a2d_render::encode_png(&image)?;
    std::fs::write(&path, png).map_err(|e| DecodeError::corrupt(format!("could not write {}: {e}", path.display())))?;

    let covered = image.pixels.chunks_exact(4).filter(|p| p[3] > 0).count();
    writeln!(out, "Wrote:     {}", path.display())?;
    let left_out = left_out(stats.skipped_meshes);
    writeln!(out, "Draws:     {} calls, {} triangles{left_out}", stats.draw_calls, stats.triangles)?;
    writeln!(out, "Coverage:  {:.1}% of the frame", covered as f64 * 100.0 / (EXPORT_SIZE * EXPORT_SIZE) as f64)?;
    print_report(out, report)?;
    Ok(())
}

/// What to say about a frame that lacks some of the model.
fn left_out(count: usize) -> String {
    match count {
        0 => String::new(),
        _ => format!(", {count} meshes or masks left out as damaged"),
    }
}

/// How `preview` opens the interactive viewer. Ignored when rendering frames.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ViewerFlags {
    /// Quit automatically after this long.
    pub exit_after: Option<Duration>,
    /// Create the window invisible and unfocused, for scripted runs and tests.
    pub hidden: bool,
    /// The importer to use for what is no package instead of detecting one,
    /// which is the override for an input detection refuses.
    pub game: Option<Importer>,
}

/// How `preview` runs the viewer. A second viewer is started as `preview` too.
fn run_options(package: Option<&Path>, flags: ViewerFlags) -> a2d_desktop::RunOptions {
    a2d_desktop::RunOptions {
        packages: package.map(Path::to_path_buf).into_iter().collect(),
        exit_after: flags.exit_after,
        hidden: flags.hidden,
        relaunch: vec!["preview".into()],
    }
}

pub fn preview(
    out: &mut dyn std::io::Write,
    package_dir: &Path,
    frames_dir: Option<&Path>,
    flags: ViewerFlags,
) -> Result<(), CliError> {
    // A Unity bundle is not a package, but it is what a Cubism model arrives
    // in, so `preview` opens one directly rather than refusing.
    if let Some(bytes) = unity_bundle_bytes(package_dir) {
        writeln!(out, "Input:     {}", package_dir.display())?;

        // A bundle holds one family or the other; both, or neither, is an
        // error from the same check `import` uses rather than a pick.
        let importer = match flags.game {
            Some(importer) => importer,
            None => games::identify_bundle(&bytes).map_err(game_hint)?,
        };
        match importer {
            Importer::UnitySpine => {
                return open_spine_bundle(out, package_dir, bytes, LoadReport::new(), frames_dir, flags);
            }
            Importer::UnityCubism => {}
            other => return Err(loose_importer_on_bundle(other).into()),
        }

        // Through the importer, so the motions recovered from the bundle come
        // along; the model itself is built from the package, as for any other.
        let mut report = LoadReport::new();
        let package = a2d_import::import_bundle(&bytes, &mut report)?;
        drop(bytes);
        return preview_cubism(out, package_dir, package, report, frames_dir, flags);
    }
    if !is_package(package_dir) {
        writeln!(out, "Input:     {}", package_dir.display())?;
        let (package, mut report) = import_input(package_dir, flags.game.map(Importer::as_str))?;
        if package.manifest.model_type == a2d_pack::ModelType::Cubism {
            return preview_cubism(out, package_dir, package, report, frames_dir, flags);
        }
        let model = LoadedModel::from_package(package_dir, &package, &mut report)?;
        drop(package); // Its files would stay in memory for as long as the window is open.
        return match frames_dir {
            Some(dir) => render_frames(out, model, dir, report),
            None => run_viewer(out, Some(package_dir), vec![model], report, flags),
        };
    }
    // A package already records its importer, so the flag would change nothing.
    // A missing path falls through to the loader, which says it is missing.
    if flags.game.is_some() && package_dir.exists() {
        return Err(DecodeError::UnsupportedFormat(format!(
            "--game chooses the importer, and {} is already a package",
            package_dir.display()
        ))
        .into());
    }

    if let Ok(package) = Package::read_from(package_dir) {
        if package.manifest.model_type == a2d_pack::ModelType::Cubism {
            writeln!(out, "Package:   {}", package_dir.display())?;
            return preview_cubism(out, package_dir, package, LoadReport::new(), frames_dir, flags);
        }
    }

    match frames_dir {
        Some(dir) => export_frames(out, package_dir, dir),
        None => open_viewer(out, Some(package_dir), flags),
    }
}

/// The viewer's controls, printed whenever it opens.
fn print_controls(out: &mut dyn std::io::Write) -> std::io::Result<()> {
    writeln!(
        out,
        "  drag to move, scroll to scale, Space pauses, Tab cycles animations, L follows the cursor, Esc quits."
    )?;
    writeln!(out, "  M next model, T always on top, C click-through, F mirror, R resets size and position.")?;
    writeln!(out, "  the tray menu has all of these; Position there moves the character.")?;
    writeln!(out, "  drop a package, a model's folder or a Unity bundle on the window to open it.")
}

/// Opens the viewer on a package, or without one on the character it last showed.
pub fn open_viewer(
    out: &mut dyn std::io::Write,
    package_dir: Option<&Path>,
    flags: ViewerFlags,
) -> Result<(), CliError> {
    run_viewer(out, package_dir, Vec::new(), LoadReport::new(), flags)
}

/// Runs the viewer on `input`, which is a package unless its model is
/// `preloaded`, and prints what came of it.
fn run_viewer(
    out: &mut dyn std::io::Write,
    input: Option<&Path>,
    preloaded: Vec<LoadedModel>,
    mut report: LoadReport,
    flags: ViewerFlags,
) -> Result<(), CliError> {
    match input {
        Some(input) => writeln!(out, "\nOpening {} in the desktop viewer.", input.display())?,
        None => writeln!(out, "Reopening the last character in the desktop viewer.")?,
    }
    print_controls(out)?;
    if let Some(after) = flags.exit_after {
        writeln!(out, "  quitting automatically after {:.1}s.", after.as_secs_f32())?;
    }
    writeln!(out)?;

    let reopens = input.is_some_and(|input| reopens(input, flags.game));
    let preloaded = preloaded.into_iter().map(|model| if reopens { model.reopenable() } else { model }).collect();
    let options = run_options(input, flags);
    let result = a2d_desktop::run_with(options, preloaded, open_character, &mut report);
    if input.is_none() && report.is_empty() && matches!(result, Err(ViewerError::NoModels)) {
        writeln!(
            out,
            "No character is remembered yet. Open one with: animated2d preview <input> (see also: animated2d help)"
        )?;
    } else {
        print_report(out, &report)?;
    }

    let summary = result?;
    // Frames presented is the one observable proof that the window really drew,
    // and it is what a smoke test asserts on.
    writeln!(
        out,
        "
Presented {} frames in {:.1}s ({:.0} fps) on {} with {} alpha.",
        summary.frames,
        summary.elapsed.as_secs_f32(),
        summary.frames as f32 / summary.elapsed.as_secs_f32().max(f32::MIN_POSITIVE),
        summary.backend,
        summary.alpha_mode
    )?;
    writeln!(out, "{}", summary.pacing_line())?;
    Ok(())
}

fn export_frames(out: &mut dyn std::io::Write, package_dir: &Path, frames_dir: &Path) -> Result<(), CliError> {
    let mut report = LoadReport::new();
    let model = open_character(package_dir, &mut report)?;
    writeln!(out, "Package:   {}", package_dir.display())?;
    render_frames(out, model, frames_dir, report)
}

/// Renders the regression timestamps of a model that is already loaded.
fn render_frames(
    out: &mut dyn std::io::Write,
    model: LoadedModel,
    frames_dir: &Path,
    mut report: LoadReport,
) -> Result<(), CliError> {
    writeln!(out, "Model:     {}", model.model.display_name())?;
    let animation = model
        .model
        .default_animation()
        .map(str::to_string)
        .ok_or_else(|| DecodeError::UnsupportedFormat("the package has no animations to render".into()))?;
    let missing = model.missing_pages().len();
    if missing > 0 {
        writeln!(out, "  note: {missing} texture page(s) missing; placeholders were used")?;
    }

    let gpu = GpuContext::headless()?;
    writeln!(out, "GPU:       {} ({})", gpu.adapter_name, gpu.backend)?;
    let target = OffscreenTarget::new(&gpu, EXPORT_SIZE, EXPORT_SIZE)?;
    let viewport = Viewport::new(EXPORT_SIZE, EXPORT_SIZE);
    let mut viewer = Viewer::new(gpu.clone(), model)?;

    writeln!(out, "Animation: {animation}")?;

    // One camera fitted from the setup pose and then held. Refitting per frame
    // would cancel out the very movement the frames exist to show.
    viewer.pose_at(&animation, 0.0)?;
    let camera = viewer.camera(viewport, 1.0, a2d_core::Vec2::ZERO, false);

    std::fs::create_dir_all(frames_dir).map_err(|e| DecodeError::io(frames_dir.display().to_string(), e))?;

    writeln!(
        out,
        "
Rendered frames:"
    )?;
    for time in REGRESSION_TIMESTAMPS {
        viewer.pose_at(&animation, time)?;
        let stats = viewer.render(target.view(), target.format(), viewport, camera, false)?;
        let image = target.read_pixels(&gpu)?;

        let path = frames_dir.join(format!("frame_{time:.2}.png"));
        std::fs::write(&path, a2d_render::encode_png(&image)?)
            .map_err(|e| DecodeError::io(path.display().to_string(), e))?;

        writeln!(
            out,
            "  t={time:<5}  {:>3} draws  {:>5} tris  fingerprint {:016x}  ->  {}{}",
            stats.draw_calls,
            stats.triangles,
            image.fingerprint(),
            path.display(),
            left_out(stats.skipped_meshes)
        )?;
    }

    viewer.active().model.absorb_degradations(&mut report);
    print_report(out, &report)?;
    Ok(())
}

/// Classifies every file at `path` for the `inspect` listing.
/// Prints what the MOC3 itself declares, beside what Unity recorded.
fn print_moc3(
    out: &mut dyn std::io::Write,
    model: &a2d_cubism::Moc3,
    inventory: &a2d_import::CubismInventory,
) -> Result<(), CliError> {
    let c = model.canvas;
    writeln!(out, "  canvas:      {} x {} px at {} px/unit", c.size.0, c.size.1, c.pixels_per_unit)?;

    // A count that disagrees with the Unity components means one of the two
    // readings is wrong, and saying which is which beats picking one.
    let rows: [(&str, u32, usize); 3] = [
        ("parameters:", model.counts.parameters, inventory.parameters),
        ("parts:", model.counts.parts, inventory.parts),
        ("drawables:", model.counts.drawables, inventory.drawables),
    ];
    for (label, from_moc, from_unity) in rows {
        let note =
            if from_moc as usize == from_unity { String::new() } else { format!("  (Unity reports {from_unity})") };
        writeln!(out, "  {label:<12} {from_moc}{note}")?;
    }
    let vertices: usize = model.drawables.iter().map(|d| d.vertex_count()).sum();
    let triangles: usize = model.drawables.iter().map(|d| d.triangle_count()).sum();
    writeln!(out, "  mesh:        {vertices} vertices, {triangles} triangles")?;
    writeln!(
        out,
        "  keyforms:    {} ({} warp, {} drawable)",
        model.keyforms.len(),
        model.keyforms.warp_offsets.len(),
        model.keyforms.drawable_offsets.len()
    )?;
    writeln!(
        out,
        "  deformers:   {} ({} warp, {} rotation)",
        model.counts.deformers, model.counts.warp_deformers, model.counts.rotation_deformers
    )?;
    if !model.blend_shapes.is_empty() {
        writeln!(
            out,
            "  blend:       {} blend shape(s), {} limit(s)",
            model.blend_shapes.len(),
            model.blend_limits.len()
        )?;
    }
    if model.counts.glues > 0 {
        let pairs: usize = model.glues.iter().map(|g| g.pairs.len()).sum();
        writeln!(out, "  glues:       {} ({pairs} stitched vertex pairs, applied when posing)", model.counts.glues)?;
    }
    if !model.is_verified_version() {
        writeln!(out, "  note:        MOC3 version {} is newer than any checked against a real model", model.version)?;
    }
    Ok(())
}

/// Reads `input` when it is a Unity bundle, by content rather than by name.
fn unity_bundle_bytes(input: &Path) -> Option<Vec<u8>> {
    if !input.is_file() {
        return None;
    }
    let bytes = std::fs::read(input).ok()?;
    matches!(a2d_import::classify(&bytes), a2d_import::AssetKind::UnityBundle { .. }).then_some(bytes)
}

/// Prints the structured inventory of a Unity bundle (spec §12).
/// Prints what a Unity bundle holding Spine rigs contains.
///
/// Spine survives Unity intact -- the skeleton and atlas are the editor's own
/// bytes -- so this reports the same things `inspect` reports for loose files,
/// and says so. Every rig is listed with the atlas it was paired with.
fn inspect_spine_bundle(
    out: &mut dyn std::io::Write,
    inventory: a2d_import::SpineInventory,
    mut report: LoadReport,
) -> Result<(), CliError> {
    writeln!(out, "Importer: unity_spine")?;
    writeln!(
        out,
        "
Unity bundle"
    )?;
    writeln!(out, "  built with:  {}", inventory.unity_revision)?;
    writeln!(out, "  objects:     {}", inventory.object_count)?;
    if !inventory.components.is_empty() {
        writeln!(out, "  components:  {}", inventory.components.join(", "))?;
    }
    writeln!(out, "  rigs:        {}", inventory.rigs.len())?;

    for rig in &inventory.rigs {
        writeln!(
            out,
            "
Spine rig: {}",
            rig.skeleton_name
        )?;
        writeln!(out, "  skeleton:    {} bytes", rig.skeleton.len())?;
        writeln!(out, "  version:     spine skeleton {}", rig.skeleton_version)?;
        if let Some(path) = &rig.skeleton_path {
            writeln!(out, "  authored at: {path}")?;
        }
        match (&rig.atlas_name, &rig.atlas) {
            (Some(name), Some(bytes)) => writeln!(out, "  atlas:       {name} ({} bytes)", bytes.len())?,
            _ => writeln!(out, "  atlas:       (none paired)")?,
        }
        for (page, image) in &rig.pages {
            match image {
                Some(i) => writeln!(out, "  page:        {page} ({}x{})", i.width, i.height)?,
                None => writeln!(out, "  page:        {page} (missing or not read)")?,
            }
        }

        // The rig itself, decoded exactly as import does. Doing it here rather
        // than only reporting sizes is what shows the extraction is faithful.
        match a2d_import::decode_rig(rig, &mut report) {
            Ok(ir) => {
                writeln!(out, "  bones:       {}", ir.bones.len())?;
                writeln!(out, "  slots:       {}", ir.slots.len())?;
                writeln!(out, "  attachments: {}", ir.attachments.len())?;
                writeln!(
                    out,
                    "
  animations:"
                )?;
                for animation in &ir.animations {
                    writeln!(out, "    {:<30} {:.3}s", animation.name, animation.duration)?;
                }
            }
            Err(e) => writeln!(out, "  contents:    unreadable — {e}")?,
        }
    }

    writeln!(
        out,
        "
  textures:"
    )?;
    if inventory.textures.is_empty() {
        writeln!(out, "    (none)")?;
    }
    for texture in &inventory.textures {
        match &texture.asset_path {
            Some(path) => writeln!(out, "    {}  ({path})", texture.name)?,
            None => writeln!(out, "    {}", texture.name)?,
        }
    }
    if !inventory.other_text_assets.is_empty() {
        writeln!(
            out,
            "
  other text assets: {}",
            inventory.other_text_assets.join(", ")
        )?;
    }

    print_report(out, &report)?;
    Ok(())
}

fn inspect_unity_bundle(out: &mut dyn std::io::Write, bytes: &[u8], game: Option<&str>) -> Result<(), CliError> {
    let mut report = LoadReport::new();

    // Which family is inside is decided once, in the importer layer. A bundle
    // that holds both, or cannot be read, is an error there; one that holds
    // neither is still described below, since that is what inspect is for.
    let chosen = match game {
        Some(name) => Some(named_importer(name)?),
        None => games::detect_bundle(bytes).map_err(game_hint)?,
    };
    match chosen {
        Some(Importer::UnitySpine) => {
            let spine = a2d_import::inspect_spine_bundle(bytes, &mut report)?;
            return inspect_spine_bundle(out, spine, report);
        }
        Some(Importer::UnityCubism) | None => {}
        Some(other) => return Err(loose_importer_on_bundle(other).into()),
    }

    let inventory = a2d_import::inspect_bundle(bytes, &mut report)?;

    writeln!(out, "Importer: {}", if inventory.is_cubism() { "unity_cubism" } else { "(undetermined)" })?;
    writeln!(out, "\nUnity bundle")?;
    writeln!(out, "  built with:  {}", inventory.unity_revision)?;
    writeln!(out, "  objects:     {}", inventory.object_count)?;

    match &inventory.moc {
        Some(moc) => {
            writeln!(out, "\nCubism model: {}", moc.name)?;
            writeln!(out, "  moc3:        {} bytes, format version {}", moc.bytes.len(), moc.version)?;
            if let Some(path) = &moc.asset_path {
                writeln!(out, "  authored at: {path}")?;
            }
            // The Unity side counts components; the MOC3 counts what the
            // model itself declares. Reporting both is what makes a
            // disagreement visible rather than quietly averaged over.
            match a2d_cubism::Moc3::parse(&moc.bytes) {
                Ok(model) => print_moc3(out, &model, &inventory)?,
                Err(e) => {
                    writeln!(out, "  contents:    unreadable — {e}")?;
                    writeln!(out, "  parameters:  {} (counted from the Unity components)", inventory.parameters)?;
                    writeln!(out, "  parts:       {}", inventory.parts)?;
                    writeln!(out, "  drawables:   {}", inventory.drawables)?;
                }
            }
            writeln!(out, "  hierarchy:   {} GameObjects", inventory.game_objects)?;
        }
        None => writeln!(out, "\nNo CubismMoc found: this bundle holds no Live2D model.")?,
    }

    writeln!(out, "\n  textures:")?;
    if inventory.textures.is_empty() {
        writeln!(out, "    (none)")?;
    }
    for texture in &inventory.textures {
        match &texture.asset_path {
            Some(path) => writeln!(out, "    {}  ({path})", texture.name)?,
            None => writeln!(out, "    {}", texture.name)?,
        }
    }

    writeln!(out, "\n  motions:")?;
    if inventory.motions.is_empty() {
        writeln!(out, "    (none)")?;
    }
    for motion in &inventory.motions {
        // Whether fade data survives decides how much of a motion's original
        // authoring is available. This listing decodes no motion; it only says
        // what is present (the handover section below does decode them).
        let fade = if motion.has_fade_data { "  (fade data present)" } else { "  (clip only, no fade data)" };
        writeln!(out, "    {}{fade}", motion.name)?;
    }

    writeln!(out, "\n  physics:     {}", physics_summary(inventory.physics.as_ref()))?;
    print_look(out, inventory.look.as_ref())?;
    print_hit_areas(out, &inventory.hit_areas, &inventory.drawable_ids)?;

    print_controllers_and_sources(out, &inventory)?;

    // The default motion and handovers exist only once motions are decoded, so
    // this decodes the clips and the animator controller (not textures, and no
    // package) and reports what the controller yielded and why not more.
    if inventory.is_cubism() {
        match a2d_import::inspect_handovers(bytes) {
            Ok(found) => {
                print_default_and_handovers(out, found.default_motion.as_deref(), &found.handovers)?;
                for note in &found.notes {
                    writeln!(out, "    note: {note}")?;
                }
            }
            Err(e) => writeln!(out, "\n  default motion / handovers: not reconstructed - {e}")?,
        }
    }

    print_report(out, &report)?;
    writeln!(
        out,
        "\nThis reports what the bundle holds. `animated2d import` reconstructs a loadable \npackage from it, and `animated2d preview` opens it directly."
    )?;
    Ok(())
}

/// One line on the hit areas, shared by `import`, `inspect` and `validate`.
/// An area with no name of its own is shown by its drawable's ID, or by the
/// drawable's index when the caller has no IDs to look it up in (an
/// inspected bundle whose MOC3 did not parse).
fn print_hit_areas(
    out: &mut dyn std::io::Write,
    areas: &[a2d_core::ir::cubism::HitArea],
    drawable_ids: &[String],
) -> std::io::Result<()> {
    use a2d_core::ir::cubism::HitPrecision;
    if areas.is_empty() {
        return writeln!(out, "  hit areas:   (none)");
    }
    let parts: Vec<String> = areas
        .iter()
        .map(|a| {
            let name = if !a.name.is_empty() {
                a.name.clone()
            } else {
                drawable_ids.get(a.drawable as usize).cloned().unwrap_or_else(|| format!("drawable {}", a.drawable))
            };
            let how = match a.precision {
                HitPrecision::BoundingBox => "bounding box",
                HitPrecision::Triangles => "triangles",
            };
            format!("{name} ({how})")
        })
        .collect();
    writeln!(out, "  hit areas:   {}", parts.join(", "))
}

/// The look-at rig, shared by `inspect` and `validate`.
fn print_look(out: &mut dyn std::io::Write, look: Option<&a2d_core::ir::cubism::LookRig>) -> std::io::Result<()> {
    use a2d_core::ir::cubism::{LookAxis, LookBlend};
    let Some(rig) = look else { return writeln!(out, "  look-at rig: (none recovered)") };
    let blend = match rig.blend {
        LookBlend::Additive => "additive",
        LookBlend::Multiply => "multiply",
        LookBlend::Override => "override",
    };
    let (tx, ty, tz) = rig.rest_target;
    let (cx, cy, cz) = rig.center;
    writeln!(out, "  look-at rig: {blend} blend, damping {:.3} s", rig.damping)?;
    writeln!(
        out,
        "    rest target: ({tx:.5}, {ty:.5}, {tz:.5})  center: ({cx:.5}, {cy:.5}, {cz:.5})  (model-space units)"
    )?;
    for p in &rig.parameters {
        let axis = match p.axis {
            LookAxis::X => "X",
            LookAxis::Y => "Y",
            LookAxis::Z => "Z",
            LookAxis::Xy => "X*Y",
        };
        writeln!(out, "    {}  axis {axis}  factor {}", p.parameter, p.factor)?;
    }
    Ok(())
}

/// The default motion and the handovers, shared by `inspect` and `validate`.
fn print_handovers(out: &mut dyn std::io::Write, ir: &a2d_core::ir::cubism::CubismIr) -> std::io::Result<()> {
    print_default_and_handovers(out, ir.default_motion.as_deref(), &ir.handovers)
}

fn print_default_and_handovers(
    out: &mut dyn std::io::Write,
    default_motion: Option<&str>,
    handovers: &[a2d_core::ir::cubism::MotionHandover],
) -> std::io::Result<()> {
    match default_motion {
        Some(name) => writeln!(out, "\n  default motion: {name}")?,
        None => writeln!(out, "\n  default motion: (none recovered)")?,
    }
    if handovers.is_empty() {
        return writeln!(out, "  handovers:      (none)");
    }
    writeln!(out, "  handovers:")?;
    for h in handovers {
        writeln!(
            out,
            "    {} -> {}  at {:.3} s, mix {:.3} s{}",
            h.from,
            h.handover.animation,
            h.handover.at,
            h.handover.mix,
            h.handover.starts_in.as_ref().map(|start| format!(", starts in {start}")).unwrap_or_default()
        )?;
    }
    Ok(())
}

/// The animator controllers and the original motion sources. Both always
/// print: an empty list is a finding (a bundle with no fade motion data is the
/// normal case for real exports), and omitting the heading would leave the
/// reader unable to tell "absent" from "not looked for".
fn print_controllers_and_sources(
    out: &mut dyn std::io::Write,
    inventory: &a2d_import::CubismInventory,
) -> std::io::Result<()> {
    writeln!(
        out,
        "
  animator controllers:"
    )?;
    if inventory.animator_controllers.is_empty() {
        writeln!(out, "    (none: no AnimatorController in this bundle)")?;
    }
    for name in &inventory.animator_controllers {
        writeln!(out, "    {name}")?;
    }

    writeln!(
        out,
        "
  original motion sources:"
    )?;
    if inventory.fade_sources.is_empty() {
        writeln!(out, "    (none: no fade motion entry names a .motion3.json)")?;
    }
    for path in &inventory.fade_sources {
        writeln!(out, "    {path}")?;
    }
    Ok(())
}

fn classify_path(path: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if path.is_file() {
        if let Ok(bytes) = std::fs::read(path) {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_string();
            out.push((name, a2d_import::classify(&bytes).label()));
        }
        return out;
    }
    let Ok(entries) = std::fs::read_dir(path) else { return out };
    for entry in entries.flatten() {
        let file = entry.path();
        if !file.is_file() {
            continue;
        }
        let Some(name) = file.file_name().and_then(|n| n.to_str()) else { continue };
        let Ok(bytes) = std::fs::read(&file) else { continue };
        out.push((name.to_string(), a2d_import::classify(&bytes).label()));
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::Degradation;

    #[test]
    fn an_older_package_of_a_spine_4_source_is_told_to_reimport() {
        let noted = |version: &str, format: u32| {
            let mut ir = a2d_core::ir::spine::SpineIr::default();
            ir.metadata.source_version = version.into();
            let mut package = Package::from_spine(ir, "rig");
            package.manifest.format_version = format;
            predates_spine_4_rules(&package)
        };
        assert!(noted("4.0.64", 21));
        assert!(!noted("4.0.64", 22), "a current package follows the source");
        assert!(!noted("3.8.99", 21), "the older rules are right for 3.8");
    }

    #[test]
    fn a_second_viewer_is_started_with_arguments_the_parser_takes() {
        let hidden = ViewerFlags { hidden: true, exit_after: Some(Duration::from_secs(1)), game: None };
        let mut args = run_options(None, hidden).relaunch;
        args.push("p".into());
        let expected = crate::args::Command::Preview {
            package: Some("p".into()),
            out: None,
            exit_after: None,
            hidden: false,
            game: None,
        };
        assert_eq!(crate::args::parse(args).expect("it should parse"), expected);
    }

    #[test]
    fn a_loose_cubism_folder_is_inspected_imported_and_validated() {
        let dir = std::env::temp_dir().join(format!("a2d-loose-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let image = Rgba8Image { width: 1, height: 1, pixels: vec![255; 4] };
        std::fs::write(dir.join("t.png"), a2d_render::encode_png(&image).expect("png")).expect("texture");
        std::fs::write(dir.join("m.moc3"), a2d_cubism::moc3::testing::Builder::new().opacities(&[1.0; 3]).build())
            .expect("moc");
        let model3 = r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Textures":["t.png"]}}"#;
        std::fs::write(dir.join("hero.model3.json"), model3).expect("model3");

        let text = |out: Vec<u8>| String::from_utf8(out).expect("utf8");
        let mut out = Vec::new();
        inspect(&mut out, &dir, None).expect("inspects");
        let listed = text(out);
        assert!(listed.contains("Importer: cubism_files") && listed.contains("t.png  (1x1)"), "{listed}");

        let package = dir.join("out.a2dpack");
        let mut out = Vec::new();
        import(&mut out, &dir.join("hero.model3.json"), &package, None).expect("imports");
        assert!(text(out).contains("source game:   cubism_files"));
        let mut out = Vec::new();
        assert!(validate(&mut out, &package).expect("validates"), "{}", text(out));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bundle_of_either_family_names_the_flags_that_choose() {
        let both = DecodeError::Ambiguous { candidates: vec!["unity_spine".into(), "unity_cubism".into()] };
        assert_eq!(
            game_hint(both).to_string(),
            "ambiguous format detection, candidates: --game unity_spine, --game unity_cubism"
        );
        // Ambiguity --game cannot settle, such as two rigs, is left as it is.
        let rigs = DecodeError::Ambiguous { candidates: vec!["hero".into(), "zed".into()] };
        assert_eq!(game_hint(rigs).to_string(), "ambiguous format detection, candidates: hero, zed");
    }

    #[test]
    fn hit_areas_print_by_name_then_drawable_id_then_index() {
        use a2d_core::ir::cubism::{HitArea, HitPrecision};
        let area = |name: &str, drawable: u32, precision| HitArea { name: name.into(), drawable, precision };
        let text = |areas: &[HitArea], ids: &[String]| {
            let mut out = Vec::new();
            print_hit_areas(&mut out, areas, ids).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(
            text(&[], &[]),
            "  hit areas:   (none)
"
        );
        let ids = vec!["ArtMesh1".to_string(), "HitArea".to_string()];
        let areas = [
            area("", 1, HitPrecision::BoundingBox),
            area("Face", 0, HitPrecision::Triangles),
            area("", 9, HitPrecision::BoundingBox),
        ];
        assert_eq!(
            text(&areas, &ids),
            "  hit areas:   HitArea (bounding box), Face (triangles), drawable 9 (bounding box)
"
        );
        assert_eq!(
            text(&areas[..1], &[]),
            "  hit areas:   drawable 1 (bounding box)
"
        );
    }

    #[test]
    fn the_pose_summary_counts_or_says_none() {
        use a2d_core::ir::cubism::PartPose;
        assert_eq!(pose_summary(None), "none");
        let pose = PartPose { fade: 0.25, groups: vec![Vec::new(), Vec::new()] };
        assert_eq!(pose_summary(Some(&pose)), "2 groups, 0.25 s fade");
    }

    #[test]
    fn the_physics_summary_counts_or_says_none() {
        use a2d_core::ir::cubism::{Physics, PhysicsGroup, PhysicsInput, PhysicsOutput, PhysicsParticle};
        assert_eq!(physics_summary(None), "none");
        let group = PhysicsGroup {
            inputs: vec![PhysicsInput::default(); 3],
            outputs: vec![PhysicsOutput::default(); 2],
            particles: vec![PhysicsParticle::default(); 4],
            ..PhysicsGroup::default()
        };
        let physics = Physics { groups: vec![group.clone(), group], ..Physics::default() };
        assert_eq!(physics_summary(Some(&physics)), "2 groups, 6 inputs, 4 outputs, 8 particles");
        let physics = Physics { fps: Some(30.0), ..physics };
        assert_eq!(physics_summary(Some(&physics)), "2 groups, 6 inputs, 4 outputs, 8 particles, 30 steps/s");
    }

    #[test]
    fn a_clean_report_says_so() {
        let mut out = Vec::new();
        print_report(&mut out, &LoadReport::new()).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "\nLoaded cleanly.\n");
    }

    #[test]
    fn empty_controller_and_fade_lists_are_stated_not_omitted() {
        let mut inventory = a2d_import::CubismInventory {
            unity_revision: String::new(),
            object_count: 0,
            moc: None,
            textures: vec![],
            motions: vec![],
            animator_controllers: vec![],
            game_objects: 0,
            parameters: 0,
            parts: 0,
            drawables: 0,
            fade_sources: vec![],
            physics: None,
            look: None,
            hit_areas: Vec::new(),
            drawable_ids: Vec::new(),
        };
        let mut out = Vec::new();
        print_controllers_and_sources(&mut out, &inventory).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains(
                "animator controllers:
    (none: no AnimatorController"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "original motion sources:
    (none: no fade motion entry names a .motion3.json)"
            ),
            "{text}"
        );

        inventory.animator_controllers = vec!["Ctrl".into()];
        inventory.fade_sources = vec!["a.motion3.json".into()];
        let mut out = Vec::new();
        print_controllers_and_sources(&mut out, &inventory).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains(
                "animator controllers:
    Ctrl"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "original motion sources:
    a.motion3.json"
            ),
            "{text}"
        );
        assert!(!text.contains("(none"), "{text}");
    }

    #[test]
    fn warnings_are_printed_in_the_documented_shape() {
        let mut report = LoadReport::new();
        report.warn(Degradation::UnsupportedTimeline { animation: "idle".into(), kind: "path mix".into() });
        report.warn(Degradation::MissingReference { kind: "expression".into(), name: "smile_02".into() });
        let mut out = Vec::new();
        print_report(&mut out, &report).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Loaded with warnings:"), "{text}");
        assert!(text.contains("- path mix timeline unsupported in animation \"idle\""), "{text}");
        assert!(text.contains("- missing expression: smile_02"), "{text}");
    }

    #[test]
    fn an_unknown_importer_name_lists_the_valid_ones() {
        let err = resolve_importer(Path::new("."), Some("not_a_known_shape")).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("not_a_known_shape"), "{text}");
        for name in ["generic", "spine_bytes", "unity_cubism", "unity_spine", "cubism_files"] {
            assert!(text.contains(name), "{text}");
        }
    }

    #[test]
    fn a_known_importer_name_resolves() {
        assert_eq!(resolve_importer(Path::new("."), Some("spine_bytes")).unwrap(), Importer::SpineBytes);
    }

    #[test]
    fn classifying_a_missing_path_yields_nothing_rather_than_failing() {
        assert!(classify_path(Path::new("no/such/file")).is_empty());
    }

    #[test]
    fn an_opened_cubism_package_that_is_active_on_save_stays_in_the_config() {
        let dir = std::env::temp_dir().join(format!("a2d-opened-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("model.a2dpack");
        Package::from_cubism(a2d_pack::testing::model(), "Model", "test").write_to(&path).expect("writes");

        let loaded = open_character(&path, &mut LoadReport::new()).expect("opens");
        let entries = vec![loaded.entry()];
        let mut config = a2d_desktop::Config::default();
        a2d_desktop::ViewerState::from_config(&config, entries).write_into(&mut config);
        assert_eq!(config.active_model().map(|m| m.package.as_path()), Some(path.as_path()), "{:?}", config.models);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_no_package_opens_with_its_import_notes_and_may_be_remembered() {
        let dir = std::env::temp_dir().join(format!("a2d-dropped-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m.moc3"), a2d_cubism::moc3::testing::Builder::new().build()).unwrap();
        let model3 = r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Physics":"gone.physics3.json"}}"#;
        std::fs::write(dir.join("hero.model3.json"), model3).unwrap();

        let mut report = LoadReport::new();
        let loaded = open_character(&dir, &mut report).expect("opens");
        assert!(loaded.entry().reopenable);
        assert!(report.to_string().contains("gone.physics3.json"), "{report}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_with_thousands_of_files_is_not_searched_for_a_character() {
        let dir = std::env::temp_dir().join(format!("a2d-crowded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..=MOST_FILES {
            std::fs::write(dir.join(n.to_string()), "").unwrap();
        }
        let refusal = |path: &Path| open_character(path, &mut LoadReport::new()).unwrap_err().to_string();
        assert!(refusal(&dir).contains("holds over 2000 files"), "{}", refusal(&dir));
        assert!(!reopens(&dir, None));
        std::fs::remove_file(dir.join("0")).unwrap();
        assert!(refusal(&dir).contains("no Spine skeleton found"), "{}", refusal(&dir));
        assert!(reopens(&dir, None) && !reopens(&dir, Some(Importer::SpineBytes)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bundle_import_does_not_repeat_its_warnings_as_recorded_ones() {
        let recorded = vec!["a curve was dropped".to_string()];
        let mut report = LoadReport::new();
        report.note("a curve was dropped");
        seed_report(&recorded, &mut report, false);
        assert_eq!(report.len(), 1, "{report}");
        assert!(!report.to_string().contains("recorded at import"), "{report}");
    }

    #[test]
    fn a_package_is_told_from_what_an_importer_reads() {
        let dir = std::env::temp_dir().join(format!("a2d-origin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bundle = dir.join("model.bundle");
        let mut bytes = b"UnityFS\0".to_vec();
        bytes.extend_from_slice(&[0u8; 32]);
        std::fs::write(&bundle, &bytes).unwrap();
        let package = dir.join("model.a2dpack");
        std::fs::create_dir_all(&package).unwrap();
        // Another program's file of that name does not make a package.
        std::fs::write(package.join("manifest.json"), "{}").unwrap();
        assert!(!is_package(&package));
        std::fs::write(package.join("model.bin"), "").unwrap();

        // The decision `preview` really makes, end to end: input kind to
        // whether recorded warnings are printed. Passing "from disk" for a
        // bundle would double every warning.
        let recorded = vec!["a curve was dropped".to_string()];
        for (input, expected) in [(&bundle, 0), (&package, 1)] {
            let mut report = LoadReport::new();
            seed_report(&recorded, &mut report, is_package(input));
            assert_eq!(report.len(), expected, "{}: {report}", input.display());
        }
        assert!(!is_package(&bundle));
        assert!(is_package(&package));
        assert!(is_package(&dir.join("missing")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_package_from_disk_prints_its_recorded_warnings_once() {
        let recorded = vec!["a curve was dropped".to_string()];
        let mut report = LoadReport::new();
        seed_report(&recorded, &mut report, true);
        assert_eq!(report.len(), 1);
        assert!(report.to_string().contains("recorded at import: a curve was dropped"), "{report}");
    }
}
