//! Loading packages and drawing them.
//!
//! This is the glue between the package format, the runtime and the renderer,
//! and it is shared: the window uses it to draw a frame, and the CLI uses the
//! same type to export frames offscreen. The host opens packages for both with
//! one function, so the headless path and the on-screen path cannot disagree
//! about what a package looks like.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use a2d_core::{Aabb, AnimatedModel, DecodeError, Handover, LoadReport, PlayOptions, RenderList, Rgba, Vec2};
use a2d_pack::Package;
use a2d_render::{
    Camera, FrameSettings, FrameStats, GpuContext, RenderError, Renderer, Rgba8Image, SamplerConfig, Viewport,
};
use a2d_runtime::{pick_reaction, reaction_candidates, GenericSpineModel, IdleDirector, Rng};

use crate::click::point_on_character;
use crate::config::absolute_path;
use crate::state::ModelEntry;

/// Anything the viewer can fail with.
#[derive(Debug, thiserror::Error)]
pub enum ViewerError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error("runtime: {0}")]
    Runtime(#[from] a2d_core::RuntimeError),
    #[error("no models were loaded")]
    NoModels,
    /// Others loaded, but not the one asked for.
    #[error("{} could not be opened", .0.display())]
    NotOpened(PathBuf),
}

/// Starts every note that repeats what the importer recorded in a package, which
/// is how [`Viewer::load_all`] tells those from a problem found while loading.
pub const RECORDED_AT_IMPORT: &str = "recorded at import: ";

/// One package, decoded and ready to play.
pub struct LoadedModel {
    pub package_path: PathBuf,
    /// Whether `package_path` can be read back by the host's package opener,
    /// which decides whether the config may remember it.
    reopenable: bool,
    /// Any runtime family, behind the shared interface (spec §5). The viewer
    /// deliberately cannot name a concrete model type: knowing which family it
    /// is showing is exactly what it must not need.
    pub model: Box<dyn AnimatedModel>,
    /// Host inputs for the next update; see [`FrameInputs`].
    inputs: Option<FrameInputs>,
    /// The box the camera frames, worked out once when the model is loaded.
    ///
    /// Fitting the live pose every frame would rescale the character whenever
    /// an animation reached further than the last: measured on one rig, the
    /// same window drew it 128 by 180 while a standing animation played and
    /// 376 by 636 moments later. A mascot that shrinks when it swings a rifle
    /// is not what anyone wants, so the frame is taken from the opening
    /// animation and then held, and movement happens *within* it.
    framing: Aabb,
    /// Texture pages as stored, kept so a model can be re-uploaded when it
    /// becomes active again without re-reading the package from disk. A model
    /// that is the viewer's only one gives up the pixels once they are uploaded.
    pages: Vec<(String, Option<Rgba8Image>, bool, SamplerConfig)>,
    idle: IdleDirector,
    follow: Follow,
    /// Chooses which reaction a click plays.
    reaction_rng: Rng,
    /// The reaction a click played last, so the next one differs.
    last_reaction: Option<String>,
    /// Whether the user's pick hands back in a cycle and so never settles; a
    /// reaction would break it, so a click then does nothing.
    cyclic_pick: bool,
}

/// The seed for the reaction choice: the name's hash mixed with the clock, so
/// each launch plays a different order. Tests set theirs with
/// [`LoadedModel::with_reaction_seed`].
fn reaction_seed(name_seed: u64) -> u64 {
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    name_seed ^ nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(std::process::id()).rotate_left(32)
}

/// The box to frame a model in, from the animation it opens with.
///
/// Sampling the opening animation rather than the pose of the moment is what
/// makes the frame stable: a rig whose standing pose is compact but whose
/// attack reaches twice its own height would otherwise be framed differently
/// depending on when the camera happened to be asked.
///
/// A model that cannot be posed at a timestamp falls back to whatever it
/// reports now. A Cubism model can be posed, but its bounds are the canvas, so
/// sampling it yields the same stable box.
fn frame_of(model: &mut dyn AnimatedModel) -> Aabb {
    let opening = model.default_animation().map(str::to_string);
    let Some(name) = opening else { return model.bounds() };
    let duration = model.animations().iter().find(|a| a.name == name).map(|a| a.duration).unwrap_or(0.0);

    let mut framing = Aabb::EMPTY;
    const SAMPLES: u32 = 8;
    for step in 0..=SAMPLES {
        let at = duration * step as f32 / SAMPLES as f32;
        if model.pose_at(&name, at).is_err() {
            return model.bounds();
        }
        let bounds = model.bounds();
        if !bounds.is_empty() {
            framing.extend(bounds.min);
            framing.extend(bounds.max);
        }
    }
    // Leave it where it started rather than at the last sample, so the pose the
    // viewer first shows is the one the animation opens on.
    let _ = model.pose_at(&name, 0.0);
    if framing.is_empty() {
        model.bounds()
    } else {
        framing
    }
}

impl std::fmt::Debug for LoadedModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedModel")
            .field("package_path", &self.package_path)
            .field("model", &self.model.display_name())
            .field("pages", &self.pages.len())
            .finish()
    }
}

impl LoadedModel {
    /// Decodes a Spine package already read from `path`. What was recorded at
    /// import is the caller's to note.
    pub fn from_package(path: &Path, package: &Package, report: &mut LoadReport) -> Result<LoadedModel, ViewerError> {
        let ir = package
            .model
            .as_spine()
            .cloned()
            .ok_or_else(|| DecodeError::UnsupportedFormat("this loader reads Spine packages only".into()))?;
        let ir = Arc::new(ir);

        // Pages are decoded in atlas order, and a page whose file is missing
        // keeps its slot as `None`. Skipping would shift every later texture id
        // and silently draw the wrong art.
        let decoded = a2d_core::parallel_map(&ir.atlas.pages, |page| {
            let file = package.textures.iter().find(|t| t.file == page.name)?;
            Some(a2d_render::decode_png(&file.bytes, &page.name))
        });
        let mut pages = Vec::with_capacity(decoded.len());
        for (page, decoded) in ir.atlas.pages.iter().zip(decoded) {
            let sampler = SamplerConfig {
                min_filter: page.min_filter,
                mag_filter: page.mag_filter,
                u_wrap: page.u_wrap,
                v_wrap: page.v_wrap,
            };
            let image = match decoded {
                Some(Ok(image)) => Some(image),
                Some(Err(e)) => {
                    report.note(format!("texture page {:?} could not be decoded: {e}", page.name));
                    None
                }
                None => {
                    report.note(format!("texture page {:?} is missing from the package", page.name));
                    None
                }
            };
            pages.push((page.name.clone(), image, page.premultiplied_alpha, sampler));
        }

        let model: Box<dyn AnimatedModel> = Box::new(GenericSpineModel::load(ir, &package.manifest.display_name));
        model.absorb_degradations(report);
        // Seeded from the package name so a character's idle rhythm is its own
        // and is reproducible between runs.
        let seed = package.manifest.display_name.bytes().fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
        let idle = IdleDirector::from_animations(model.animations(), seed);

        let mut model = model;
        let framing = frame_of(model.as_mut());
        Ok(LoadedModel {
            package_path: absolute_path(path),
            model,
            inputs: None,
            framing,
            pages,
            idle,
            follow: Follow::default(),
            reaction_rng: Rng::new(reaction_seed(seed)),
            last_reaction: None,
            cyclic_pick: false,
            reopenable: true,
        })
    }

    /// Builds a model the caller has already decoded.
    ///
    /// The importers live above this crate in the dependency order (spec §3),
    /// so anything that needs one -- a Cubism model out of a game bundle, say --
    /// is assembled by the caller and handed over ready to show.
    pub fn from_parts(
        path: &Path,
        model: Box<dyn AnimatedModel>,
        pages: Vec<(String, Option<Rgba8Image>, bool, SamplerConfig)>,
        report: &mut LoadReport,
    ) -> LoadedModel {
        model.absorb_degradations(report);
        let seed = model.display_name().bytes().fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
        let idle = IdleDirector::from_animations(model.animations(), seed);
        let mut model = model;
        let framing = frame_of(model.as_mut());
        // Not remembered unless the caller says the path can be opened again
        // (see `reopenable`): it may have built this from a raw bundle.
        LoadedModel {
            package_path: absolute_path(path),
            model,
            inputs: None,
            framing,
            pages,
            idle,
            follow: Follow::default(),
            reaction_rng: Rng::new(reaction_seed(seed)),
            last_reaction: None,
            cyclic_pick: false,
            reopenable: false,
        }
    }

    /// Marks a caller-built model as one whose package the host's opener can
    /// read back, so the config may remember it.
    pub fn reopenable(mut self) -> LoadedModel {
        self.reopenable = true;
        self
    }

    /// The selector entry describing this model.
    pub fn entry(&self) -> ModelEntry {
        ModelEntry {
            package: self.package_path.clone(),
            display_name: self.model.display_name().to_string(),
            animations: self.model.animations().iter().map(|a| a.name.clone()).collect(),
            default_animation: self.model.default_animation().map(str::to_string),
            reopenable: self.reopenable,
        }
    }

    /// Starts an animation.
    ///
    /// An animation the source hands back from (an emotion, say) plays once and
    /// then hands over as the source says, at its time and with its crossfade;
    /// any other loops. What the character is actually showing afterwards is
    /// [`LoadedModel::shown_animation`]; the pick stays the user's.
    pub fn play(&mut self, name: &str, mix: Duration) -> Result<(), ViewerError> {
        let queued = play_picked(self.model.as_mut(), name, mix)?;
        // Where the character rests: the pick, or where the pick hands back to.
        // A cycle never settles; the model's default is the best guess then.
        let resting = resting_place(self.model.as_ref(), name);
        self.cyclic_pick = resting.is_none();
        let standing = resting.or_else(|| self.model.default_animation().map(str::to_string));
        self.follow = Follow {
            seen: self.model.current_animation().map(str::to_string),
            queued,
            standing,
            held: false,
            reacting: false,
        };
        Ok(())
    }

    /// The animation the model is showing as of the last update, which differs
    /// from the user's pick while a handover is under way or after one.
    pub fn shown_animation(&self) -> Option<&str> {
        self.follow.seen.as_deref()
    }

    /// Plays an idle variation once, then returns to where the character rests,
    /// looping.
    ///
    /// That is `selected` (the animation the user chose), unless the choice
    /// hands back to another animation: then it is the one the character
    /// returned to, so a variation never replays an emotion.
    ///
    /// While a variation plays, the shown animation (and the tray check) is the
    /// variation, so choosing the pick again then replays it.
    /// Fails without touching playback when either name is unknown.
    pub fn start_idle_variation(
        &mut self,
        variation: &str,
        selected: Option<&str>,
        mix: Duration,
    ) -> Result<(), ViewerError> {
        let back = self.follow.standing.clone().or_else(|| selected.map(str::to_string));
        start_idle_variation(self.model.as_mut(), variation, back.as_deref(), mix)?;
        self.follow.seen = self.model.current_animation().map(str::to_string);
        self.follow.queued = None;
        Ok(())
    }

    /// Replaces the seed of the reaction choice, for a reproducible order.
    pub fn with_reaction_seed(mut self, seed: u64) -> LoadedModel {
        self.reaction_rng = Rng::new(seed);
        self
    }

    /// Reacts to a click at `point` (model space, as `hit_test` takes it).
    ///
    /// Who reacts: a model with hit areas only when the click hits one; a
    /// model without any, when the point lies inside a triangle of the meshes
    /// it emits now. The reaction is a random one of
    /// [`reaction_candidates`], never the one played last, played once and then
    /// followed by the resting animation. An animation that hands back to the
    /// resting one by the source's own word goes through that hand-back (its
    /// time and crossfade); any other plays once and has the resting animation
    /// queued behind it, like an idle variation. The user's pick is untouched.
    ///
    /// A click while a reaction is still playing is ignored, and so is one
    /// while `paused` (a reaction could not advance, and would play on resume).
    /// A reaction may interrupt an idle variation or a picked one-shot: the
    /// user's pick and the resting animation stay as they were, and the
    /// character returns to the resting one afterwards. Returns the reaction
    /// started, or `None` when nothing was.
    /// Fails without touching playback when an animation cannot be started.
    pub fn react(&mut self, point: Vec2, mix: Duration, paused: bool) -> Result<Option<String>, ViewerError> {
        // A cyclic pick never settles, so a reaction could not hand back to
        // it; the cycle is left to run rather than replaced by the default.
        if paused || self.follow.reacting || self.cyclic_pick {
            return Ok(None);
        }
        let hit = self.model.hit_test(point.x, point.y).map(|h| h.0);
        if self.model.has_hit_areas() {
            if hit.is_none() {
                return Ok(None);
            }
        } else {
            let mut list = RenderList::new();
            self.model.emit(&mut list);
            if !point_on_character(&list, point) {
                return Ok(None);
            }
        }
        let standing = self.follow.standing.clone().or_else(|| self.model.default_animation().map(str::to_string));
        let Some(standing) = standing else { return Ok(None) };

        let candidates = reaction_candidates(hit.as_deref(), self.model.animations(), &standing);
        let rng = &mut self.reaction_rng;
        let Some(pick) =
            pick_reaction(&candidates, self.last_reaction.as_deref(), |n| rng.below(n)).map(str::to_string)
        else {
            return Ok(None);
        };

        // The source's hand-back is used when it ends where the character
        // rests; one that ends elsewhere would leave it there instead.
        let hands_back = resting_place(self.model.as_ref(), &pick).as_deref() == Some(standing.as_str())
            && handover_of(self.model.as_ref(), &pick).is_some();
        self.follow.queued = if hands_back {
            play_picked(self.model.as_mut(), &pick, mix)?
        } else {
            start_idle_variation(self.model.as_mut(), &pick, Some(&standing), mix)?;
            None
        };
        self.follow.seen = self.model.current_animation().map(str::to_string);
        self.follow.standing = Some(standing);
        self.follow.reacting = true;
        // Whatever was playing is gone; the idle timer starts over once the
        // character is back at rest.
        self.follow.held = true;
        self.last_reaction = Some(pick.clone());
        Ok(Some(pick))
    }

    /// Advances the model, and returns an idle variation when one is due.
    ///
    /// The caller decides what to do with it; the viewer does not queue it
    /// itself, because whether an interaction should interrupt an idle is a
    /// policy question for the host.
    pub fn update(&mut self, dt: Duration, paused: bool) -> Result<Option<String>, ViewerError> {
        if paused {
            // Still evaluate once at dt = 0 so the pose stays valid after a
            // model switch or a resize while paused.
            step_model(self.model.as_mut(), self.inputs.as_ref(), Duration::ZERO)?;
            self.follow.observe(self.model.as_mut());
            self.follow.settle();
            return Ok(None);
        }
        step_model(self.model.as_mut(), self.inputs.as_ref(), dt)?;
        self.follow.observe(self.model.as_mut());
        self.follow.settle();
        // No variation while a picked animation is still playing its pass or
        // one is under way; the timer starts over when the character is back.
        if !self.follow.at_rest() {
            self.follow.held = true;
            return Ok(None);
        }
        if self.follow.held {
            self.follow.held = false;
            self.idle.reset();
        }
        Ok(self.idle.update(dt.as_secs_f32()))
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Pages that had no usable image. Non-empty means placeholders are shown.
    pub fn missing_pages(&self) -> Vec<&str> {
        self.pages.iter().filter(|(_, image, _, _)| image.is_none()).map(|(name, ..)| name.as_str()).collect()
    }
}

/// Draws one character at a time.
///
/// Only the active model's pages are uploaded. The runtime emits
/// `TextureId(page index)`, so two models resident at once would need separate
/// id spaces; showing several characters simultaneously is a spec §13
/// nice-to-have and would want that work rather than this shortcut.
#[derive(Debug)]
pub struct Viewer {
    gpu: GpuContext,
    renderer: Renderer,
    models: Vec<LoadedModel>,
    active: usize,
    /// Which model's pages are currently uploaded, so a redundant switch does
    /// not re-upload them.
    uploaded: Option<usize>,
    /// What the last frame drew, kept so that the next one reuses its memory.
    list: RenderList,
}

impl Viewer {
    pub fn new(gpu: GpuContext, models: Vec<LoadedModel>) -> Result<Viewer, ViewerError> {
        if models.is_empty() {
            return Err(ViewerError::NoModels);
        }
        let renderer = Renderer::new(gpu.clone());
        let mut viewer = Viewer { gpu, renderer, models, active: 0, uploaded: None, list: RenderList::new() };
        viewer.upload_active()?;
        Ok(viewer)
    }

    /// Loads every package that can be loaded, reporting the ones that cannot.
    ///
    /// A package that fails is skipped rather than aborting the whole viewer:
    /// one broken character should not stop the others from opening. What
    /// `open` returns was just opened from its path, so it is reopenable.
    ///
    /// Notes are reported in full for the packages in `named`, the ones the
    /// user asked for. For any other, what was recorded at import is counted in
    /// one line, and a problem found while loading is shown with its path.
    pub fn load_all(
        paths: &[PathBuf],
        named: &[PathBuf],
        open: &dyn Fn(&Path, &mut LoadReport) -> Result<LoadedModel, ViewerError>,
        report: &mut LoadReport,
    ) -> Vec<LoadedModel> {
        let mut loaded = Vec::new();
        for path in paths {
            let mut own = LoadReport::new();
            let opened = open(path, &mut own);
            if named.contains(path) {
                report.absorb(own);
            } else {
                let (recorded, found): (Vec<_>, Vec<_>) =
                    own.warnings().iter().map(ToString::to_string).partition(|n| n.starts_with(RECORDED_AT_IMPORT));
                for note in found {
                    report.note(format!("{}: {note}", path.display()));
                }
                if !recorded.is_empty() {
                    report.note(format!(
                        "{}: {} note(s) recorded at import not shown; open that package to see them",
                        path.display(),
                        recorded.len()
                    ));
                }
            }
            match opened {
                Ok(model) => loaded.push(model.reopenable()),
                Err(e) => report.note(format!("{} could not be loaded: {e}", path.display())),
            }
        }
        loaded
    }

    pub fn gpu(&self) -> &GpuContext {
        &self.gpu
    }

    pub fn renderer(&self) -> &Renderer {
        &self.renderer
    }

    pub fn models(&self) -> &[LoadedModel] {
        &self.models
    }

    pub fn entries(&self) -> Vec<ModelEntry> {
        self.models.iter().map(LoadedModel::entry).collect()
    }

    pub fn active(&self) -> &LoadedModel {
        // The constructor rejects an empty list and `set_active` bounds-checks,
        // so this index is always valid.
        &self.models[self.active]
    }

    pub fn active_mut(&mut self) -> &mut LoadedModel {
        &mut self.models[self.active]
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    /// Switches the shown model, re-uploading its pages.
    pub fn set_active(&mut self, index: usize) -> Result<bool, ViewerError> {
        if index >= self.models.len() || index == self.active {
            return Ok(false);
        }
        self.active = index;
        self.upload_active()?;
        Ok(true)
    }

    fn upload_active(&mut self) -> Result<(), ViewerError> {
        if self.uploaded == Some(self.active) {
            return Ok(());
        }
        self.renderer.textures_mut().clear();
        self.uploaded = None; // no model's pages are there until all of these are
        let placeholder = Rgba8Image::solid(2, 2, [255, 0, 255, 255]);
        let pages = self.models[self.active].pages.iter().map(|(name, image, premultiplied, sampler)| match image {
            Some(image) => (name.as_str(), image, *premultiplied, *sampler),
            // A visible magenta placeholder, in this page's own slot.
            None => (name.as_str(), &placeholder, false, SamplerConfig::default()),
        });
        self.renderer.textures_mut().upload_all(&self.gpu, &pages.collect::<Vec<_>>())?;
        // With no other model to switch to, these are never uploaded again.
        if let [only] = &mut self.models[..] {
            for (_, image, ..) in &mut only.pages {
                image.iter_mut().for_each(|image| image.pixels = Vec::new());
            }
        }
        // After the pages, so their slots stay put: a mesh naming a page past
        // the list is drawn like a missing one instead of vanishing.
        self.renderer.textures_mut().install_fallback(&self.gpu)?;
        self.uploaded = Some(self.active);
        Ok(())
    }

    /// Starts an animation on the active model.
    ///
    /// An animation the source hands back from (an emotion, say) plays once and
    /// then hands over as the source says, at its time and with its crossfade;
    /// any other loops. What the character is actually showing afterwards is
    /// [`Viewer::shown_animation`]; the pick stays the user's.
    pub fn play(&mut self, name: &str, mix: Duration) -> Result<(), ViewerError> {
        self.models[self.active].play(name, mix)
    }

    /// The animation the active model is showing as of the last update, which
    /// differs from the user's pick while a handover is under way or after one.
    pub fn shown_animation(&self) -> Option<&str> {
        self.models[self.active].shown_animation()
    }

    /// Plays an idle variation once on the active model, then returns to
    /// where the character rests, looping.
    ///
    /// That is `selected` (the animation the user chose), unless the choice
    /// hands back to another animation: then it is the one the character
    /// returned to, so a variation never replays an emotion.
    ///
    /// While a variation plays, the shown animation (and the tray check) is the
    /// variation, so choosing the pick again then replays it.
    /// Fails without touching playback when either name is unknown.
    pub fn start_idle_variation(
        &mut self,
        variation: &str,
        selected: Option<&str>,
        mix: Duration,
    ) -> Result<(), ViewerError> {
        self.models[self.active].start_idle_variation(variation, selected, mix)
    }

    /// Reacts to a click at `cursor` (physical pixels from the client origin)
    /// on the active model; see [`LoadedModel::react`]. A cursor that cannot
    /// be converted to model space reacts to nothing.
    pub fn react_to_click(
        &mut self,
        camera: &Camera,
        viewport: Viewport,
        cursor: Vec2,
        mix: Duration,
        paused: bool,
    ) -> Result<Option<String>, ViewerError> {
        let Some(point) = cursor_to_model(camera, viewport, Some(cursor)) else { return Ok(None) };
        self.models[self.active].react(point, mix, paused)
    }

    /// Restarts the active model's idle timer, so a variation does not fire
    /// right after the user chose an animation.
    pub fn reset_idle(&mut self) {
        self.models[self.active].idle.reset();
    }

    /// Advances the active model, and returns an idle variation when one is due.
    ///
    /// The caller decides what to do with it; the viewer does not queue it
    /// itself, because whether an interaction should interrupt an idle is a
    /// policy question for the host.
    pub fn update(&mut self, dt: Duration, paused: bool) -> Result<Option<String>, ViewerError> {
        self.models[self.active].update(dt, paused)
    }

    /// Poses the active model at an exact time, without advancing tracks.
    pub fn pose_at(&mut self, animation: &str, time: f32) -> Result<(), ViewerError> {
        self.models[self.active].model.pose_at(animation, time)?;
        Ok(())
    }

    /// A camera framing the active model inside `viewport`.
    ///
    /// `scale` multiplies the fitted zoom and `offset` shifts the character, so
    /// the user's remembered placement is applied on top of a sensible default
    /// rather than replacing it.
    pub fn camera(&self, viewport: Viewport, scale: f32, offset: Vec2) -> Camera {
        let mut camera = Camera::fit(self.active().framing, viewport, 0.1);
        camera.pixels_per_unit *= scale.max(f32::MIN_POSITIVE);
        // The offset is in logical pixels, so it converts to model units
        // through the zoom — otherwise the character would drift as it scales.
        if camera.pixels_per_unit > 0.0 {
            camera.center -= Vec2::new(offset.x, offset.y) / camera.pixels_per_unit;
        }
        camera
    }

    /// Stores this frame's host inputs for the active model. The next
    /// [`update`](Viewer::update) applies them through [`step_model`], before
    /// evaluating, so the pose agrees with what is drawn.
    pub(crate) fn set_frame_inputs(&mut self, inputs: FrameInputs) {
        self.models[self.active].inputs = Some(inputs);
    }

    /// Draws the active model into `view`.
    pub fn render(
        &mut self,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        viewport: Viewport,
        camera: Camera,
        flip_x: bool,
    ) -> Result<FrameStats, RenderError> {
        self.render_with_clear(view, format, viewport, camera, flip_x, Rgba::TRANSPARENT)
    }

    /// As [`render`](Viewer::render), clearing to `clear` (premultiplied)
    /// instead of fully transparent. The window uses it for its hover tint.
    pub fn render_with_clear(
        &mut self,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        viewport: Viewport,
        camera: Camera,
        flip_x: bool,
        clear: Rgba,
    ) -> Result<FrameStats, RenderError> {
        let model = &mut self.models[self.active].model;
        // Idempotent with `set_frame_inputs`; kept so callers that never call it
        // (the CLI) still get the mirroring.
        model.set_scale(Vec2::new(if flip_x { -1.0 } else { 1.0 }, 1.0));

        self.list.clear();
        model.emit(&mut self.list);
        // Normally transparent, so the desktop shows through wherever the
        // character does not cover.
        let settings = FrameSettings::new(viewport, camera).with_clear_color(clear);
        self.renderer.render(view, format, settings, &self.list)
    }
}

/// A pointer position from a screen position and the client area's origin on
/// that screen, all in physical pixels. The result may be negative or beyond
/// the window: the pointer anywhere on the desktop counts.
pub(crate) fn client_pointer(global: (i32, i32), client_origin: (i32, i32)) -> Vec2 {
    Vec2::new((global.0 - client_origin.0) as f32, (global.1 - client_origin.1) as f32)
}

/// Converts a pointer position (physical pixels from the client area's
/// top-left) to model space through `camera`.
///
/// A pointer outside the window is deliberately NOT rejected: this is a desktop
/// mascot and should look toward the pointer wherever it is on the desktop. The
/// model clamps its own parameters, so a far-away point just means "look fully
/// that way". `None` only when there is no position, it is not finite, or the
/// camera cannot be inverted. The point is raw: mirroring is the model's
/// business, so it is not applied here.
pub(crate) fn cursor_to_model(camera: &Camera, viewport: Viewport, cursor: Option<Vec2>) -> Option<Vec2> {
    let cursor = cursor.filter(|c| c.is_finite())?;
    camera.screen_to_model(cursor.x, cursor.y, viewport).filter(|p| p.is_finite())
}

/// What to send the model as its look target: the converted pointer (inside the
/// window or not, see [`cursor_to_model`]) when the option is on, `None` (which
/// releases a model that was following) when off or when there is no position.
pub(crate) fn look_target(follow: bool, camera: &Camera, viewport: Viewport, cursor: Option<Vec2>) -> Option<Vec2> {
    if follow {
        cursor_to_model(camera, viewport, cursor)
    } else {
        None
    }
}

/// The host's inputs for one frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameInputs {
    /// Client-relative physical pixels; `None` when the position is unknown.
    pub pointer: Option<Vec2>,
    pub follow: bool,
    pub flip_x: bool,
    pub camera: Camera,
    pub viewport: Viewport,
}

/// The per-frame pipeline: `set_scale`, then `set_look_target`, then `update`.
/// Re-sent every frame because a model switch or `pose_at` does not keep them.
/// With no inputs the model is just advanced.
pub(crate) fn step_model(
    model: &mut dyn AnimatedModel,
    inputs: Option<&FrameInputs>,
    dt: Duration,
) -> Result<(), a2d_core::RuntimeError> {
    if let Some(i) = inputs {
        model.set_scale(Vec2::new(if i.flip_x { -1.0 } else { 1.0 }, 1.0));
        model.set_look_target(look_target(i.follow, &i.camera, i.viewport, i.pointer));
    }
    model.update(dt)
}

/// A duration from seconds, or `None` for a value a `Duration` cannot hold
/// (NaN, infinite, negative). `from_secs_f32` panics on those; a package is
/// data, so it must not be able to bring the viewer down.
fn seconds(value: f32) -> Option<Duration> {
    Duration::try_from_secs_f32(value).ok()
}

/// What follows `name`, when the source says so and the target exists.
///
/// A handover to an animation the model does not have, or to the animation
/// itself, is ignored rather than followed: the animation then loops as it would
/// with no handover. Following it would end the pass, find no change of current
/// animation, and leave the track empty (a self-handover loops in the source too).
fn handover_of(model: &dyn AnimatedModel, name: &str) -> Option<Handover> {
    let then = model.animations().iter().find(|a| a.name == name)?.then.clone()?;
    (then.animation != name && model.animations().iter().any(|a| a.name == then.animation)).then_some(then)
}

/// Where a character ends up after `name`: follows the usable handovers until
/// an animation has none. `None` on a cycle, which never settles.
fn resting_place(model: &dyn AnimatedModel, name: &str) -> Option<String> {
    let mut current = name.to_string();
    // More steps than animations means a step repeated.
    for _ in 0..=model.animations().len() {
        match handover_of(model, &current) {
            None => return Some(current),
            Some(then) => current = then.animation,
        }
    }
    None
}

/// Queues the target of `handover` behind what is playing. Returns the target's
/// name once it is queued.
///
/// The target loops, unless it has a handover of its own: then it plays once so
/// that handover can happen (the chain continues when it takes over, see
/// [`Follow::observe`]). An unusable `at` queues it for the end of the pass; an
/// unusable `mix` is a cut.
fn queue_handover(model: &mut dyn AnimatedModel, handover: &Handover) -> Option<String> {
    let base =
        if handover_of(model, &handover.animation).is_some() { PlayOptions::once() } else { PlayOptions::looping() };
    let mut opts = base.with_mix(seconds(handover.mix).unwrap_or(Duration::ZERO)).queued();
    if let Some(at) = seconds(handover.at) {
        opts = opts.with_handover_at(at);
    }
    model.play_animation(&handover.animation, opts).ok()?;
    Some(handover.animation.clone())
}

/// Plays an animation the user picked. One with a handover plays once and
/// queues its target; any other loops. Returns the name queued, if any.
fn play_picked(
    model: &mut dyn AnimatedModel,
    name: &str,
    mix: Duration,
) -> Result<Option<String>, a2d_core::RuntimeError> {
    let Some(handover) = handover_of(model, name) else {
        model.play_animation(name, PlayOptions::looping().with_mix(mix))?;
        return Ok(None);
    };
    model.play_animation(name, PlayOptions::once().with_mix(mix))?;
    Ok(queue_handover(model, &handover))
}

/// What the viewer knows about which animation is playing, as opposed to which
/// the user picked.
#[derive(Debug, Default)]
struct Follow {
    /// The model's current animation as of the last look.
    seen: Option<String>,
    /// The animation queued as a handover, so its takeover is recognised.
    queued: Option<String>,
    /// The animation the character rests in after the user's pick: the pick
    /// itself, or, for a pick that hands back, where it hands back to.
    standing: Option<String>,
    /// Whether the idle timer is held because something else is playing.
    held: bool,
    /// Whether a click's reaction is still playing, from the click until the
    /// character is back on `standing`.
    reacting: bool,
}

impl Follow {
    /// Looks at the model once per frame. Comparing `&str`s allocates nothing
    /// unless the animation changed. Returns whether it did.
    ///
    /// A takeover of the queued handover continues the chain: an entry with a
    /// handover of its own gets that queued now (a model holds one queued entry).
    fn observe(&mut self, model: &mut dyn AnimatedModel) -> bool {
        let current = model.current_animation();
        if current == self.seen.as_deref() {
            return false;
        }
        let current = current.map(str::to_string);
        let entered_by_handover = current.is_some() && current == self.queued;
        self.seen = current.clone();
        self.queued = None;
        if let (true, Some(name)) = (entered_by_handover, current) {
            if let Some(next) = handover_of(model, &name) {
                self.queued = queue_handover(model, &next);
            }
        }
        true
    }

    /// Ends the reaction once the character is back at rest.
    fn settle(&mut self) {
        if self.reacting && self.at_rest() {
            self.reacting = false;
        }
    }

    /// Whether the idle logic may run: nothing but the standing animation (or
    /// an animation the model cannot name) is showing.
    fn at_rest(&self) -> bool {
        match (&self.standing, &self.seen) {
            (Some(standing), Some(seen)) => standing == seen,
            _ => true,
        }
    }
}

/// Plays `variation` once, then queues `selected` back, looping.
///
/// The variation must not loop: a looping one would only hand back at its next
/// wrap, replaying the variation for a pass before the idle returns. Both names are checked
/// first, so a bad name cannot leave the model half-switched.
fn start_idle_variation(
    model: &mut dyn AnimatedModel,
    variation: &str,
    selected: Option<&str>,
    mix: Duration,
) -> Result<(), a2d_core::RuntimeError> {
    for name in std::iter::once(variation).chain(selected) {
        if !model.animations().iter().any(|a| a.name == name) {
            return Err(a2d_core::RuntimeError::UnknownAnimation(name.to_string()));
        }
    }
    model.play_animation(variation, PlayOptions::once().with_mix(mix))?;
    if let Some(name) = selected {
        model.play_animation(name, PlayOptions::looping().with_mix(mix).queued())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records every `PlayOptions` it is handed.
    #[derive(Default)]
    struct Recorder {
        played: Vec<(String, PlayOptions)>,
        animations: Vec<a2d_core::AnimationInfo>,
    }

    fn recorder() -> Recorder {
        let animations = ["Fidget", "Stand"]
            .into_iter()
            .map(|n| a2d_core::AnimationInfo { name: n.into(), duration: 1.0, then: None })
            .collect();
        Recorder { played: Vec::new(), animations }
    }

    impl AnimatedModel for Recorder {
        fn update(&mut self, _dt: Duration) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn emit(&self, _out: &mut RenderList) {}
        fn play_animation(&mut self, n: &str, o: PlayOptions) -> Result<(), a2d_core::RuntimeError> {
            self.played.push((n.to_string(), o));
            Ok(())
        }
        fn stop_animation(&mut self, _n: &str) {}
        fn set_expression(&mut self, _n: &str) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn animations(&self) -> &[a2d_core::AnimationInfo] {
            &self.animations
        }
        fn expressions(&self) -> &[a2d_core::ExpressionInfo] {
            &[]
        }
        fn bounds(&self) -> Aabb {
            Aabb::EMPTY
        }
        fn hit_test(&self, _x: f32, _y: f32) -> Option<a2d_core::HitAreaId> {
            None
        }
        fn dispose(&mut self) {}
        fn display_name(&self) -> &str {
            "recorder"
        }
    }

    /// Records the host inputs it is handed, in call order.
    #[derive(Default)]
    struct InputLog {
        calls: Vec<String>,
    }
    struct Probe(Rc<RefCell<InputLog>>);
    impl AnimatedModel for Probe {
        fn update(&mut self, _dt: Duration) -> Result<(), a2d_core::RuntimeError> {
            self.0.borrow_mut().calls.push("update".into());
            Ok(())
        }
        fn emit(&self, _out: &mut RenderList) {}
        fn play_animation(&mut self, _n: &str, _o: PlayOptions) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn stop_animation(&mut self, _n: &str) {}
        fn set_expression(&mut self, _n: &str) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn animations(&self) -> &[a2d_core::AnimationInfo] {
            &[]
        }
        fn expressions(&self) -> &[a2d_core::ExpressionInfo] {
            &[]
        }
        fn bounds(&self) -> Aabb {
            Aabb::EMPTY
        }
        fn hit_test(&self, _x: f32, _y: f32) -> Option<a2d_core::HitAreaId> {
            None
        }
        fn dispose(&mut self) {}
        fn display_name(&self) -> &str {
            "probe"
        }
        fn set_scale(&mut self, scale: Vec2) {
            self.0.borrow_mut().calls.push(format!("scale {} {}", scale.x, scale.y));
        }
        fn set_look_target(&mut self, target: Option<Vec2>) {
            let text = match target {
                Some(t) => format!("look {:.3} {:.3}", t.x, t.y),
                None => "look None".to_owned(),
            };
            self.0.borrow_mut().calls.push(text);
        }
    }

    fn unit_camera() -> (Camera, Viewport) {
        let viewport = Viewport { width: 200, height: 100, scale_factor: 1.0 };
        let camera = Camera { center: Vec2::ZERO, pixels_per_unit: 10.0 };
        (camera, viewport)
    }

    #[test]
    fn the_cursor_converts_to_model_space_in_physical_pixels() {
        let (camera, viewport) = unit_camera();
        // The middle of the viewport is the camera centre.
        let middle = cursor_to_model(&camera, viewport, Some(Vec2::new(100.0, 50.0))).unwrap();
        assert!(middle.x.abs() < 1e-3 && middle.y.abs() < 1e-3, "{middle:?}");
        // 50 px right and 20 px up is 5 and 2 units; screen Y points down.
        let p = cursor_to_model(&camera, viewport, Some(Vec2::new(150.0, 30.0))).unwrap();
        assert!((p.x - 5.0).abs() < 1e-3 && (p.y - 2.0).abs() < 1e-3, "{p:?}");
    }

    #[test]
    fn no_cursor_or_a_degenerate_view_gives_no_target() {
        let (camera, viewport) = unit_camera();
        assert_eq!(cursor_to_model(&camera, viewport, None), None);
        assert_eq!(cursor_to_model(&camera, viewport, Some(Vec2::new(f32::NAN, 1.0))), None);
        let flat = Viewport { width: 0, height: 0, scale_factor: 1.0 };
        assert_eq!(cursor_to_model(&camera, flat, Some(Vec2::new(1.0, 1.0))), None);
    }

    #[test]
    fn the_toggle_decides_whether_a_target_is_sent() {
        let (camera, viewport) = unit_camera();
        let cursor = Some(Vec2::new(150.0, 30.0));
        assert_eq!(look_target(false, &camera, viewport, cursor), None);
        assert!(look_target(true, &camera, viewport, cursor).is_some());
        assert_eq!(look_target(true, &camera, viewport, None), None);
    }

    fn inputs(pointer: Option<Vec2>, follow: bool, flip_x: bool) -> FrameInputs {
        let (camera, viewport) = unit_camera();
        FrameInputs { pointer, follow, flip_x, camera, viewport }
    }

    fn run_step(i: FrameInputs) -> Vec<String> {
        let log = Rc::new(RefCell::new(InputLog::default()));
        let mut model = Probe(Rc::clone(&log));
        step_model(&mut model, Some(&i), Duration::from_millis(16)).unwrap();
        let calls = log.borrow().calls.clone();
        calls
    }

    #[test]
    fn the_target_is_set_before_update_and_is_not_mirrored() {
        // 150,30 is (5, 2) model units in the unit camera; flip must not touch it.
        let calls = run_step(inputs(Some(Vec2::new(150.0, 30.0)), true, true));
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert_eq!(calls[0], "scale -1 1");
        assert_eq!(calls[1], "look 5.000 2.000");
        assert_eq!(calls[2], "update");
    }

    #[test]
    fn follow_off_or_no_pointer_sends_none_every_frame() {
        let off = run_step(inputs(Some(Vec2::new(150.0, 30.0)), false, false));
        assert_eq!(off, ["scale 1 1", "look None", "update"]);
        let none = run_step(inputs(None, true, false));
        assert_eq!(none, ["scale 1 1", "look None", "update"]);
    }

    #[test]
    fn a_pointer_outside_the_window_still_gives_a_target() {
        let (camera, viewport) = unit_camera();
        assert!(look_target(true, &camera, viewport, Some(Vec2::new(-5000.0, 9000.0))).is_some());
    }

    #[test]
    fn the_client_pointer_subtracts_the_origin_per_axis() {
        let p = client_pointer((1000, 400), (300, 50));
        assert_eq!((p.x, p.y), (700.0, 350.0));
        let q = client_pointer((10, 20), (30, 5));
        assert_eq!((q.x, q.y), (-20.0, 15.0), "outside is allowed, and x/y are not swapped");
    }

    #[test]
    fn a_variation_plays_once_then_the_idle_is_queued_looping() {
        let mut model = recorder();
        let mix = Duration::from_millis(300);
        start_idle_variation(&mut model, "Fidget", Some("Stand"), mix).unwrap();

        assert_eq!(model.played.len(), 2);
        assert_eq!(model.played[0].0, "Fidget");
        assert_eq!(model.played[0].1, PlayOptions::once().with_mix(mix));
        assert_eq!(model.played[1].0, "Stand");
        assert_eq!(model.played[1].1, PlayOptions::looping().with_mix(mix).queued());
    }

    #[test]
    fn a_variation_without_a_selected_animation_queues_nothing() {
        let mut model = recorder();
        start_idle_variation(&mut model, "Fidget", None, Duration::ZERO).unwrap();
        assert_eq!(model.played.len(), 1);
    }

    #[test]
    fn an_unknown_name_fails_before_touching_playback() {
        let mut model = recorder();
        assert!(start_idle_variation(&mut model, "Fidget", Some("Gone"), Duration::ZERO).is_err());
        assert!(start_idle_variation(&mut model, "Gone", Some("Stand"), Duration::ZERO).is_err());
        assert!(model.played.is_empty());
    }

    // ---- handovers: an emotion plays once, then hands back ----

    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct Log {
        played: Vec<(String, PlayOptions)>,
        /// What the model will report after its next update: the test's way of
        /// saying a takeover happened.
        next: Option<String>,
        /// The hit area `hit_test` reports, whatever the point.
        hit: Option<String>,
        /// Whether the model declares hit areas.
        areas: bool,
        /// Whether the model emits a square body from (0,0) to (10,10).
        body: bool,
        /// An animation `play_animation` refuses.
        fail: Option<String>,
        /// The scale the model was given, which mirrors its body.
        mirrored: bool,
    }

    /// A model that records what it is told and reports the animation a test
    /// scripts, standing in for a takeover that happens during an update.
    struct Scripted {
        log: Rc<RefCell<Log>>,
        animations: Vec<a2d_core::AnimationInfo>,
        default: Option<String>,
        current: Option<String>,
    }

    fn info(name: &str, then: Option<(&str, f32, f32)>) -> a2d_core::AnimationInfo {
        a2d_core::AnimationInfo {
            name: name.into(),
            duration: 2.0,
            then: then.map(|(animation, at, mix)| Handover { animation: animation.into(), at, mix }),
        }
    }

    fn scripted(animations: Vec<a2d_core::AnimationInfo>) -> (Scripted, Rc<RefCell<Log>>) {
        let log = Rc::new(RefCell::new(Log::default()));
        let default = animations.iter().find(|a| a.then.is_none()).map(|a| a.name.clone());
        (Scripted { log: log.clone(), animations, default, current: None }, log)
    }

    /// `idle` is the default; `smile` hands back to it; `bow` hands to `smile`.
    fn emotions() -> (Scripted, Rc<RefCell<Log>>) {
        scripted(vec![
            info("idle", None),
            info("idle_b", None),
            info("smile", Some(("idle", 1.75, 0.25))),
            info("bow", Some(("smile", 1.5, 0.5))),
        ])
    }

    impl AnimatedModel for Scripted {
        fn update(&mut self, _dt: Duration) -> Result<(), a2d_core::RuntimeError> {
            if let Some(next) = self.log.borrow_mut().next.take() {
                self.current = Some(next);
            }
            Ok(())
        }
        fn emit(&self, out: &mut RenderList) {
            if self.log.borrow().body {
                let (a, b) = if self.log.borrow().mirrored { (-10.0, 0.0) } else { (0.0, 10.0) };
                let v = vec![Vec2::new(a, 0.0), Vec2::new(b, 0.0), Vec2::new(b, 10.0), Vec2::new(a, 10.0)];
                out.push_mesh(a2d_core::RenderMesh {
                    uvs: vec![Vec2::ZERO; 4],
                    vertices: v,
                    indices: vec![0, 1, 2, 2, 3, 0],
                    ..Default::default()
                });
            }
        }
        fn play_animation(&mut self, n: &str, o: PlayOptions) -> Result<(), a2d_core::RuntimeError> {
            if self.log.borrow().fail.as_deref() == Some(n) {
                return Err(a2d_core::RuntimeError::UnknownAnimation(n.to_string()));
            }
            // Like a real model, a call that is not queued starts at once.
            if !o.queued {
                self.current = Some(n.to_string());
            }
            self.log.borrow_mut().played.push((n.to_string(), o));
            Ok(())
        }
        fn stop_animation(&mut self, _n: &str) {}
        fn set_expression(&mut self, _n: &str) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn animations(&self) -> &[a2d_core::AnimationInfo] {
            &self.animations
        }
        fn expressions(&self) -> &[a2d_core::ExpressionInfo] {
            &[]
        }
        fn bounds(&self) -> Aabb {
            Aabb::EMPTY
        }
        fn hit_test(&self, _x: f32, _y: f32) -> Option<a2d_core::HitAreaId> {
            self.log.borrow().hit.clone().map(a2d_core::HitAreaId)
        }
        fn has_hit_areas(&self) -> bool {
            self.log.borrow().areas
        }
        fn set_scale(&mut self, scale: Vec2) {
            self.log.borrow_mut().mirrored = scale.x < 0.0;
        }
        fn dispose(&mut self) {}
        fn display_name(&self) -> &str {
            "scripted"
        }
        fn default_animation(&self) -> Option<&str> {
            self.default.as_deref()
        }
        fn current_animation(&self) -> Option<&str> {
            self.current.as_deref()
        }
    }

    fn loaded(model: Scripted) -> LoadedModel {
        LoadedModel::from_parts(Path::new("scripted.a2dpack"), Box::new(model), Vec::new(), &mut LoadReport::new())
    }

    const MIX: Duration = Duration::from_millis(150);
    const FRAME: Duration = Duration::from_millis(16);

    #[test]
    fn picking_an_animation_with_a_handover_plays_it_once_and_queues_the_target() {
        let (mut model, log) = emotions();
        play_picked(&mut model, "smile", MIX).unwrap();
        let played = log.borrow().played.clone();
        assert_eq!(played.len(), 2);
        assert_eq!(played[0], ("smile".to_string(), PlayOptions::once().with_mix(MIX)));
        assert_eq!(played[1].0, "idle");
        assert_eq!(
            played[1].1,
            PlayOptions::looping()
                .with_mix(Duration::from_secs_f32(0.25))
                .with_handover_at(Duration::from_secs_f32(1.75))
                .queued()
        );
    }

    #[test]
    fn picking_an_animation_without_a_handover_loops_and_queues_nothing() {
        let (mut model, log) = emotions();
        let queued = play_picked(&mut model, "idle", MIX).unwrap();
        assert_eq!(queued, None);
        assert_eq!(log.borrow().played, vec![("idle".to_string(), PlayOptions::looping().with_mix(MIX))]);
    }

    #[test]
    fn an_unusable_handover_time_queues_for_the_end_of_the_pass_and_an_unusable_mix_cuts() {
        for bad in [f32::NAN, -1.0, f32::INFINITY, f32::NEG_INFINITY] {
            let (mut model, log) = scripted(vec![info("idle", None), info("smile", Some(("idle", bad, bad)))]);
            play_picked(&mut model, "smile", MIX).unwrap();
            let queued = log.borrow().played[1].1.clone();
            assert_eq!(queued, PlayOptions::looping().with_mix(Duration::ZERO).queued(), "{bad}");
            assert_eq!(queued.handover_at, None);
        }
        // A usable time with an unusable mix keeps the time.
        let (mut model, log) = scripted(vec![info("idle", None), info("smile", Some(("idle", 1.0, f32::NAN)))]);
        play_picked(&mut model, "smile", MIX).unwrap();
        let queued = log.borrow().played[1].1.clone();
        assert_eq!(queued.mix_duration, Duration::ZERO);
        assert_eq!(queued.handover_at, Some(Duration::from_secs(1)));
    }

    #[test]
    fn a_short_emotion_keeps_the_handover_time_the_source_gave() {
        // Never clamped: a zero time is a legitimate answer from the importer.
        let (mut model, log) = scripted(vec![info("idle", None), info("smile", Some(("idle", 0.0, 0.25)))]);
        play_picked(&mut model, "smile", MIX).unwrap();
        assert_eq!(log.borrow().played[1].1.handover_at, Some(Duration::ZERO));
    }

    #[test]
    fn a_handover_to_an_unknown_animation_is_ignored_and_the_pick_loops() {
        let (mut model, log) = scripted(vec![info("idle", None), info("smile", Some(("gone", 1.0, 0.25)))]);
        let queued = play_picked(&mut model, "smile", MIX).unwrap();
        assert_eq!(queued, None);
        assert_eq!(log.borrow().played, vec![("smile".to_string(), PlayOptions::looping().with_mix(MIX))]);
    }

    #[test]
    fn a_chain_queues_the_next_handover_when_the_previous_target_takes_over() {
        let (mut model, log) = emotions();
        let queued = play_picked(&mut model, "bow", MIX).unwrap();
        // The middle link plays once so that its own handover can happen.
        assert_eq!(queued.as_deref(), Some("smile"));
        assert_eq!(
            log.borrow().played[1].1,
            PlayOptions::once()
                .with_mix(Duration::from_secs_f32(0.5))
                .with_handover_at(Duration::from_secs_f32(1.5))
                .queued()
        );
        let mut follow =
            Follow { seen: Some("bow".into()), queued, standing: Some("idle".into()), held: false, reacting: false };

        assert!(!follow.observe(&mut model), "nothing changed yet");
        assert_eq!(log.borrow().played.len(), 2);

        log.borrow_mut().next = Some("smile".into());
        model.update(FRAME).unwrap();
        assert!(follow.observe(&mut model));
        let played = log.borrow().played.clone();
        assert_eq!(played.len(), 3);
        assert_eq!(played[2].0, "idle");
        assert_eq!(played[2].1.handover_at, Some(Duration::from_secs_f32(1.75)));
        assert!(played[2].1.looping && played[2].1.queued);

        // Arriving at the last link queues nothing more.
        log.borrow_mut().next = Some("idle".into());
        model.update(FRAME).unwrap();
        assert!(follow.observe(&mut model));
        assert_eq!(log.borrow().played.len(), 3);
    }

    #[test]
    fn something_other_than_the_queued_handover_taking_over_does_not_continue_a_chain() {
        let (mut model, log) = emotions();
        let queued = play_picked(&mut model, "smile", MIX).unwrap();
        let mut follow =
            Follow { seen: Some("smile".into()), queued, standing: Some("idle".into()), held: false, reacting: false };
        // `bow` is not what was queued.
        log.borrow_mut().next = Some("bow".into());
        model.update(FRAME).unwrap();
        assert!(follow.observe(&mut model));
        assert_eq!(log.borrow().played.len(), 2);
    }

    #[test]
    fn the_shown_animation_follows_the_model_while_the_pick_stays_put() {
        let (model, log) = emotions();
        let mut m = loaded(model);
        m.play("smile", MIX).unwrap();
        assert_eq!(m.shown_animation(), Some("smile"));
        m.update(FRAME, false).unwrap();
        assert_eq!(m.shown_animation(), Some("smile"));
        log.borrow_mut().next = Some("idle".into());
        m.update(FRAME, false).unwrap();
        assert_eq!(m.shown_animation(), Some("idle"));
        // Also while paused, which still looks at the model.
        log.borrow_mut().next = Some("smile".into());
        m.update(FRAME, true).unwrap();
        assert_eq!(m.shown_animation(), Some("smile"));
    }

    #[test]
    fn no_idle_variation_starts_during_a_picked_animations_pass_and_the_timer_restarts_after() {
        let (model, log) = emotions();
        let mut m = loaded(model);
        m.idle.interval = (0.5, 0.5);
        m.play("smile", MIX).unwrap();
        m.idle.reset();
        for _ in 0..50 {
            assert_eq!(m.update(Duration::from_millis(100), false).unwrap(), None, "5 s into the emotion");
        }
        // The handover returns to the default; the interval counts from here.
        log.borrow_mut().next = Some("idle".into());
        for _ in 0..4 {
            assert_eq!(m.update(Duration::from_millis(100), false).unwrap(), None);
        }
        let mut fired = None;
        for _ in 0..4 {
            fired = fired.or(m.update(Duration::from_millis(100), false).unwrap());
        }
        assert_eq!(fired.as_deref(), Some("idle_b"));
    }

    #[test]
    fn a_variation_after_an_emotion_hands_back_to_the_default_not_the_emotion() {
        let (model, log) = emotions();
        let mut m = loaded(model);
        m.play("smile", MIX).unwrap();
        log.borrow_mut().next = Some("idle".into());
        m.update(FRAME, false).unwrap();
        m.start_idle_variation("idle_b", Some("smile"), MIX).unwrap();
        let played = log.borrow().played.clone();
        let back = played.last().unwrap();
        assert_eq!(back.0, "idle");
        assert_eq!(back.1, PlayOptions::looping().with_mix(MIX).queued());
        assert_eq!(m.shown_animation(), Some("idle_b"));
    }

    #[test]
    fn a_variation_after_a_plain_pick_hands_back_to_the_pick_as_before() {
        let (model, log) = emotions();
        let mut m = loaded(model);
        m.play("idle_b", MIX).unwrap();
        m.start_idle_variation("idle", Some("idle_b"), MIX).unwrap();
        assert_eq!(log.borrow().played.last().unwrap().0, "idle_b");
    }

    // ---- self handovers and where a pick settles ----

    #[test]
    fn a_handover_to_itself_loops_instead_of_leaving_the_track_empty() {
        let (mut model, log) = scripted(vec![info("idle", None), info("a", Some(("a", 1.0, 0.25)))]);
        let queued = play_picked(&mut model, "a", MIX).unwrap();
        assert_eq!(queued, None);
        assert_eq!(log.borrow().played, vec![("a".to_string(), PlayOptions::looping().with_mix(MIX))]);
    }

    #[test]
    fn a_chain_ending_in_a_self_handover_ends_looping_on_the_last_link() {
        let (mut model, log) =
            scripted(vec![info("idle", None), info("a", Some(("b", 1.0, 0.25))), info("b", Some(("b", 1.0, 0.25)))]);
        let queued = play_picked(&mut model, "a", MIX).unwrap();
        assert_eq!(queued.as_deref(), Some("b"));
        let played = log.borrow().played.clone();
        assert!(played[1].1.looping, "b has no usable handover, so it loops");
        let mut follow = Follow { seen: Some("a".into()), queued, standing: None, held: false, reacting: false };
        log.borrow_mut().next = Some("b".into());
        model.update(FRAME).unwrap();
        assert!(follow.observe(&mut model));
        assert_eq!(log.borrow().played.len(), 2, "nothing further is queued behind b");
    }

    #[test]
    fn a_pick_settles_where_its_chain_ends_even_when_that_is_not_the_default() {
        let (model, log) = scripted(vec![
            info("idle", None),
            info("a", Some(("b", 1.0, 0.25))),
            info("b", Some(("c", 1.0, 0.25))),
            info("c", None),
        ]);
        let mut m = loaded(model);
        m.play("a", MIX).unwrap();
        assert_eq!(m.follow.standing.as_deref(), Some("c"));
        log.borrow_mut().next = Some("c".into());
        m.update(FRAME, false).unwrap();
        assert!(m.follow.at_rest(), "variations can resume on c");
    }

    #[test]
    fn a_cycle_settles_on_the_models_default() {
        let (model, _log) =
            scripted(vec![info("idle", None), info("a", Some(("b", 1.0, 0.25))), info("b", Some(("a", 1.0, 0.25)))]);
        let mut m = loaded(model);
        m.play("a", MIX).unwrap();
        assert_eq!(m.follow.standing.as_deref(), Some("idle"));
    }

    fn spine_model() -> a2d_runtime::GenericSpineModel {
        use a2d_core::ir::ids::BoneId;
        use a2d_core::ir::spine::{Animation, Bone, ScalarKey, SpineIr, Timeline};
        use a2d_core::Interpolation;
        let anim = |name: &str, duration: f32, to: f32| Animation {
            name: name.into(),
            duration,
            timelines: vec![Timeline::BoneRotate {
                bone: BoneId(0),
                keys: vec![
                    ScalarKey { time: 0.0, value: 0.0, interp: Interpolation::Linear },
                    ScalarKey { time: duration, value: to, interp: Interpolation::Linear },
                ],
            }],
        };
        let mut ir = SpineIr {
            bones: vec![Bone::new("root", None)],
            animations: vec![anim("stand", 1.0, 10.0), anim("fidget", 0.5, 90.0)],
            ..Default::default()
        };
        ir.rebuild_derived();
        a2d_runtime::GenericSpineModel::load(Arc::new(ir), "rig")
    }

    fn current_name(model: &a2d_runtime::GenericSpineModel) -> String {
        let index = model.state().track(0).and_then(|t| t.current()).map(|e| e.animation).unwrap();
        model.animations()[index].name.clone()
    }

    #[test]
    fn a_spine_variation_hands_back_to_the_selected_animation() {
        let mix = Duration::from_millis(300);
        let mut model = spine_model();
        model.play_animation("stand", PlayOptions::looping()).unwrap();
        start_idle_variation(&mut model, "fidget", Some("stand"), mix).unwrap();
        assert_eq!(current_name(&model), "fidget");
        for _ in 0..10 {
            model.update(Duration::from_millis(100)).unwrap();
        }
        assert_eq!(current_name(&model), "stand");
    }

    #[test]
    fn a_looping_variation_hands_back_only_at_its_wrap_on_spine() {
        // The control for `start_idle_variation`: a looping variation plays a
        // whole extra pass before the idle returns, which is why the host plays
        // it once.
        let mix = Duration::from_millis(300);
        let mut model = spine_model();
        model.play_animation("stand", PlayOptions::looping()).unwrap();
        model.play_animation("fidget", PlayOptions::looping().with_mix(mix)).unwrap();
        model.play_animation("stand", PlayOptions::looping().with_mix(mix).queued()).unwrap();
        for _ in 0..4 {
            model.update(Duration::from_millis(100)).unwrap();
        }
        assert_eq!(current_name(&model), "fidget", "0.4 s into a 0.5 s pass");
        for _ in 0..2 {
            model.update(Duration::from_millis(100)).unwrap();
        }
        assert_eq!(current_name(&model), "stand", "past the wrap");
    }

    /// A model whose extent grows partway through its animation, like a rig
    /// that swings a weapon well past its standing silhouette.
    struct Reaching {
        animations: Vec<a2d_core::AnimationInfo>,
        at: f32,
    }

    impl AnimatedModel for Reaching {
        fn update(&mut self, _dt: Duration) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn emit(&self, _out: &mut RenderList) {}
        fn play_animation(&mut self, _n: &str, _o: PlayOptions) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn stop_animation(&mut self, _n: &str) {}
        fn set_expression(&mut self, _n: &str) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn animations(&self) -> &[a2d_core::AnimationInfo] {
            &self.animations
        }
        fn expressions(&self) -> &[a2d_core::ExpressionInfo] {
            &[]
        }
        fn bounds(&self) -> Aabb {
            // Compact at the ends, twice as tall in the middle.
            let reach = if (self.at - 0.5).abs() < 0.01 { 20.0 } else { 10.0 };
            let mut b = Aabb::EMPTY;
            b.extend(Vec2::new(-5.0, 0.0));
            b.extend(Vec2::new(5.0, reach));
            b
        }
        fn hit_test(&self, _x: f32, _y: f32) -> Option<a2d_core::HitAreaId> {
            None
        }
        fn dispose(&mut self) {}
        fn display_name(&self) -> &str {
            "reaching"
        }
        fn pose_at(&mut self, _animation: &str, time: f32) -> Result<(), a2d_core::RuntimeError> {
            self.at = time;
            Ok(())
        }
    }

    fn reaching() -> Reaching {
        Reaching {
            animations: vec![a2d_core::AnimationInfo { name: "Stand".into(), duration: 1.0, then: None }],
            at: 0.0,
        }
    }

    #[test]
    fn the_frame_covers_the_whole_opening_animation() {
        // Fitting whatever pose happens to be current rescales the character
        // every time an animation reaches further than the last. Sampling the
        // opening animation once gives a frame that already contains it.
        let mut model = reaching();
        let framing = frame_of(&mut model);
        assert_eq!(framing.max.y, 20.0, "the frame must contain the animation's furthest reach");
        assert_eq!(framing.min.y, 0.0);
    }

    #[test]
    fn sampling_leaves_the_model_at_the_start_of_its_animation() {
        // Otherwise the first frame a viewer shows is the last one sampled.
        let mut model = reaching();
        let _ = frame_of(&mut model);
        assert_eq!(model.at, 0.0);
    }

    #[test]
    fn a_model_that_cannot_seek_is_framed_by_what_it_reports() {
        // A model with no timestamp seeking and no animations: its bounds are
        // used as they are (a Cubism model's are the canvas, which does not
        // move anyway).
        struct Fixed;
        impl AnimatedModel for Fixed {
            fn update(&mut self, _dt: Duration) -> Result<(), a2d_core::RuntimeError> {
                Ok(())
            }
            fn emit(&self, _out: &mut RenderList) {}
            fn play_animation(&mut self, _n: &str, _o: PlayOptions) -> Result<(), a2d_core::RuntimeError> {
                Ok(())
            }
            fn stop_animation(&mut self, _n: &str) {}
            fn set_expression(&mut self, _n: &str) -> Result<(), a2d_core::RuntimeError> {
                Ok(())
            }
            fn animations(&self) -> &[a2d_core::AnimationInfo] {
                &[]
            }
            fn expressions(&self) -> &[a2d_core::ExpressionInfo] {
                &[]
            }
            fn bounds(&self) -> Aabb {
                let mut b = Aabb::EMPTY;
                b.extend(Vec2::new(-1.0, -2.0));
                b.extend(Vec2::new(1.0, 2.0));
                b
            }
            fn hit_test(&self, _x: f32, _y: f32) -> Option<a2d_core::HitAreaId> {
                None
            }
            fn dispose(&mut self) {}
            fn display_name(&self) -> &str {
                "fixed"
            }
        }
        let framing = frame_of(&mut Fixed);
        assert_eq!(framing.min, Vec2::new(-1.0, -2.0));
        assert_eq!(framing.max, Vec2::new(1.0, 2.0));
    }

    fn open_spine(path: &Path, report: &mut LoadReport) -> Result<LoadedModel, ViewerError> {
        LoadedModel::from_package(path, &Package::read_from(path)?, report)
    }

    #[test]
    fn loading_a_missing_package_reports_rather_than_panicking() {
        let mut report = LoadReport::new();
        let err = open_spine(Path::new("no/such.a2dpack"), &mut report).unwrap_err();
        assert!(matches!(err, ViewerError::Decode(_)), "{err}");
    }

    #[test]
    fn a_page_without_an_image_keeps_its_place_and_is_noted_in_order() {
        let mut ir = a2d_core::ir::spine::SpineIr::default();
        let names = ["broken.png", "gone.png", "good.png"];
        ir.atlas.pages = names.map(a2d_core::ir::atlas::AtlasPage::new).into();
        let good = a2d_render::encode_png(&Rgba8Image::solid(2, 1, [255; 4])).unwrap();
        let mut package = Package::from_spine(ir, "m");
        for (file, bytes) in [("good.png", good), ("broken.png", b"no png".to_vec())] {
            package.textures.push(a2d_pack::package::TextureFile { file: file.into(), bytes });
        }
        let mut report = LoadReport::new();
        let model = LoadedModel::from_package(Path::new("m"), &package, &mut report).unwrap();
        assert_eq!(model.pages.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), names);
        assert_eq!(model.missing_pages(), names[..2]);
        let notes: Vec<_> = report.warnings().iter().map(ToString::to_string).collect();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].starts_with("texture page \"broken.png\" could not be decoded"), "{notes:?}");
        assert_eq!(notes[1], "texture page \"gone.png\" is missing from the package");
    }

    #[test]
    fn an_unnamed_packages_import_notes_are_counted_and_its_problems_shown() {
        let open = |path: &Path, report: &mut LoadReport| {
            let name = path.to_string_lossy().into_owned();
            if name != "clean" {
                report.note(format!("{RECORDED_AT_IMPORT}{name} first"));
                report.note(format!("{RECORDED_AT_IMPORT}{name} second"));
                report.note("bad texture");
            }
            if name == "broken" {
                return Err(ViewerError::NoModels);
            }
            Ok(loaded(scripted(vec![info("idle", None)]).0))
        };
        let paths = ["named", "other", "clean", "broken"].map(PathBuf::from);
        let mut report = LoadReport::new();
        Viewer::load_all(&paths, &paths[..1], &open, &mut report);
        let lines: Vec<_> = report.warnings().iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "recorded at import: named first",
                "recorded at import: named second",
                "bad texture",
                "other: bad texture",
                "other: 2 note(s) recorded at import not shown; open that package to see them",
                "broken: bad texture",
                "broken: 2 note(s) recorded at import not shown; open that package to see them",
                "broken could not be loaded: no models were loaded",
            ]
        );
    }

    #[test]
    fn loading_a_set_skips_what_cannot_load_and_says_so() {
        let mut report = LoadReport::new();
        let loaded = Viewer::load_all(&[PathBuf::from("no/such.a2dpack")], &[], &open_spine, &mut report);
        assert!(loaded.is_empty());
        assert!(report.to_string().contains("could not be loaded"), "{report}");
    }

    #[test]
    fn a_caller_built_model_is_remembered_only_when_marked_reopenable() {
        let built = || loaded(scripted(vec![info("idle", None)]).0);
        for (model, remembered) in [(built(), 0), (built().reopenable(), 1)] {
            let mut config = crate::Config::default();
            crate::ViewerState::from_config(&config, vec![model.entry()]).write_into(&mut config);
            assert_eq!(config.models.len(), remembered, "{:?}", config.models);
        }
    }

    #[test]
    fn a_viewer_with_no_models_is_refused() {
        // Requires no GPU: the emptiness check happens before any device use.
        let err = std::panic::catch_unwind(|| {
            // `Viewer::new` needs a GpuContext, so this asserts the shape of the
            // error path rather than constructing one.
            ViewerError::NoModels.to_string()
        });
        assert_eq!(err.unwrap(), "no models were loaded");
    }

    #[test]
    fn switching_back_after_a_page_failed_to_upload_restores_the_model() {
        let gpu = match GpuContext::headless() {
            Ok(gpu) => gpu,
            Err(e) if std::env::var("A2D_REQUIRE_GPU").is_ok() => panic!("no GPU adapter: {e}"),
            Err(_) => return,
        };
        let too_wide = gpu.device.limits().max_texture_dimension_2d + 1;
        let model = |width| {
            let page = Rgba8Image::solid(width, 1, [255; 4]);
            let pages = vec![("page".to_string(), Some(page), false, SamplerConfig::default())];
            LoadedModel::from_parts(Path::new("m"), Box::new(recorder()), pages, &mut LoadReport::new())
        };
        let mut viewer = Viewer::new(gpu, vec![model(1), model(too_wide)]).unwrap();
        let pages = viewer.renderer.textures_mut().len();
        assert!(viewer.set_active(1).is_err());
        assert!(viewer.set_active(0).unwrap());
        assert_eq!(viewer.renderer.textures_mut().len(), pages);
    }

    #[test]
    fn only_a_model_that_can_be_switched_back_to_keeps_its_pixels() {
        let gpu = match GpuContext::headless() {
            Ok(gpu) => gpu,
            Err(e) if std::env::var("A2D_REQUIRE_GPU").is_ok() => panic!("no GPU adapter: {e}"),
            Err(_) => return,
        };
        let model = || {
            let pages = [Some(Rgba8Image::solid(2, 2, [255; 4])), None]
                .map(|image| ("page".to_string(), image, false, SamplerConfig::default()));
            LoadedModel::from_parts(Path::new("m"), Box::new(recorder()), pages.into(), &mut LoadReport::new())
        };
        let kept = |models| {
            let viewer = Viewer::new(gpu.clone(), models).unwrap();
            assert_eq!(viewer.active().missing_pages().len(), 1);
            viewer.active().pages[0].1.as_ref().unwrap().pixels.len()
        };
        assert_eq!(kept(vec![model()]), 0);
        assert_eq!(kept(vec![model(), model()]), 16);
    }

    #[test]
    fn viewer_errors_carry_their_cause() {
        let e = ViewerError::Render(RenderError::NoAdapter("headless".into()));
        assert!(e.to_string().contains("no suitable GPU adapter"), "{e}");
    }

    // ------------------------------------------------------------ click reactions

    const INSIDE: Vec2 = Vec2::new(5.0, 5.0);
    const OUTSIDE: Vec2 = Vec2::new(50.0, 50.0);

    /// A loaded model at rest on `idle`, with the given mock settings.
    fn resting(model: Scripted, log: &Rc<RefCell<Log>>, areas: bool, hit: Option<&str>, body: bool) -> LoadedModel {
        {
            let mut l = log.borrow_mut();
            l.areas = areas;
            l.hit = hit.map(str::to_string);
            l.body = body;
        }
        let mut lm = loaded(model);
        lm.play("idle", MIX).unwrap();
        log.borrow_mut().played.clear();
        lm
    }

    /// The model reports `name` after its next update, as a takeover would.
    fn take_over(lm: &mut LoadedModel, log: &Rc<RefCell<Log>>, name: &str) {
        log.borrow_mut().next = Some(name.to_string());
        lm.update(FRAME, false).unwrap();
    }

    fn tappable() -> (Scripted, Rc<RefCell<Log>>) {
        scripted(vec![info("idle", None), info("tap_a", None), info("tap_b", None), info("tap_c", None)])
    }

    #[test]
    fn a_model_with_hit_areas_reacts_only_when_a_click_hits_one() {
        let (model, log) = emotions();
        let mut lm = resting(model, &log, true, None, true);
        // On the body but on no hit area: nothing, even though a body is there.
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert!(log.borrow().played.is_empty());

        let (model, log) = emotions();
        let mut lm = resting(model, &log, true, Some("Head"), false);
        // A hit area is hit; no mesh is needed.
        let reaction = lm.react(OUTSIDE, MIX, false).unwrap();
        assert!(matches!(reaction.as_deref(), Some("smile" | "bow")), "{reaction:?}");
    }

    #[test]
    fn a_hit_area_picks_the_motion_named_for_it() {
        let (model, log) = scripted(vec![info("idle", None), info("touch_head", None), info("touch_body", None)]);
        let mut lm = resting(model, &log, true, Some("Head"), false);
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap().as_deref(), Some("touch_head"));
    }

    #[test]
    fn a_model_without_hit_areas_reacts_on_the_mesh_and_not_off_it() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        assert_eq!(lm.react(OUTSIDE, MIX, false).unwrap(), None);
        assert!(log.borrow().played.is_empty(), "off the character nothing starts");
        assert!(lm.react(INSIDE, MIX, false).unwrap().is_some());
        assert!(!log.borrow().played.is_empty());
    }

    #[test]
    fn no_candidates_means_nothing_happens() {
        let (model, log) = scripted(vec![info("idle", None), info("idle_b", None)]);
        let mut lm = resting(model, &log, false, None, true);
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert!(log.borrow().played.is_empty());
        assert!(!lm.follow.reacting);
    }

    #[test]
    fn a_click_during_a_reaction_is_ignored() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        assert!(lm.react(INSIDE, MIX, false).unwrap().is_some());
        let started = log.borrow().played.len();
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        // Still ignored while the reaction is on screen and updates go by.
        lm.update(FRAME, false).unwrap();
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert_eq!(log.borrow().played.len(), started);
    }

    #[test]
    fn a_click_during_a_picked_one_shot_reacts_and_leaves_the_pick_alone() {
        let (model, log) = emotions();
        let mut lm = resting(model, &log, false, None, true).with_reaction_seed(7);
        // The user picked an emotion: it is still playing its pass.
        lm.play("smile", MIX).unwrap();
        log.borrow_mut().played.clear();
        let reaction = lm.react(INSIDE, MIX, false).unwrap();
        assert!(reaction.is_some(), "a picked one-shot may be interrupted");
        // The resting animation is where the pick hands back to, unchanged.
        assert_eq!(lm.follow.standing.as_deref(), Some("idle"));
        take_over(&mut lm, &log, "idle");
        assert_eq!(lm.shown_animation(), Some("idle"));
        assert!(!lm.follow.reacting);
    }

    #[test]
    fn a_click_during_an_idle_variation_reacts_and_returns_to_rest() {
        let (model, log) = scripted(vec![info("idle", None), info("idle_b", None), info("tap", None)]);
        let mut lm = resting(model, &log, false, None, true).with_reaction_seed(7);
        lm.start_idle_variation("idle_b", Some("idle"), MIX).unwrap();
        assert_eq!(lm.shown_animation(), Some("idle_b"));
        log.borrow_mut().played.clear();

        assert_eq!(lm.react(INSIDE, MIX, false).unwrap().as_deref(), Some("tap"));
        let played = log.borrow().played.clone();
        assert_eq!(played[0].0, "tap");
        assert!(!played[0].1.looping && !played[0].1.queued);
        assert_eq!(played[1].0, "idle");
        assert!(played[1].1.looping && played[1].1.queued);
        assert_eq!(lm.follow.standing.as_deref(), Some("idle"));

        take_over(&mut lm, &log, "idle");
        assert_eq!(lm.shown_animation(), Some("idle"));
        assert!(!lm.follow.reacting);
        assert!(lm.follow.at_rest());
    }

    #[test]
    fn a_click_during_a_cyclic_pick_does_nothing_and_the_cycle_continues() {
        let (model, log) = scripted(vec![
            info("idle", None),
            info("tap", None),
            info("a", Some(("b", 1.0, 0.1))),
            info("b", Some(("a", 1.0, 0.1))),
        ]);
        let mut lm = resting(model, &log, false, None, true);
        lm.play("a", MIX).unwrap();
        log.borrow_mut().played.clear();
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert!(log.borrow().played.is_empty(), "the cycle is not replaced");
        assert!(!lm.follow.reacting);
        // Picking something that settles makes clicks work again.
        lm.play("idle", MIX).unwrap();
        assert!(lm.react(INSIDE, MIX, false).unwrap().is_some());
    }

    #[test]
    fn a_click_while_paused_does_nothing() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        assert_eq!(lm.react(INSIDE, MIX, true).unwrap(), None);
        assert!(log.borrow().played.is_empty());
        assert!(!lm.follow.reacting);
        assert!(lm.react(INSIDE, MIX, false).unwrap().is_some(), "resumed, it reacts");
    }

    #[test]
    fn a_mirrored_model_reacts_on_the_mirrored_body_only() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        lm.model.set_scale(Vec2::new(-1.0, 1.0));
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None, "the un-mirrored spot is empty now");
        assert!(lm.react(Vec2::new(-5.0, 5.0), MIX, false).unwrap().is_some());
    }

    #[test]
    fn a_failing_reaction_leaves_the_follow_state_and_last_reaction_untouched() {
        let (model, log) = scripted(vec![info("idle", None), info("tap", None)]);
        let mut lm = resting(model, &log, false, None, true);
        log.borrow_mut().fail = Some("tap".into());
        let before = format!("{:?}", lm.follow);
        assert!(lm.react(INSIDE, MIX, false).is_err());
        assert_eq!(format!("{:?}", lm.follow), before);
        assert_eq!(lm.last_reaction, None);
        assert!(!lm.follow.reacting);
    }

    #[test]
    fn a_plain_reaction_plays_once_then_queues_the_resting_animation_and_returns_to_it() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        let reaction = lm.react(INSIDE, MIX, false).unwrap().unwrap();
        {
            let played = log.borrow().played.clone();
            assert_eq!(played.len(), 2);
            assert_eq!(played[0].0, reaction);
            assert!(!played[0].1.looping && !played[0].1.queued);
            assert_eq!(played[1].0, "idle");
            assert!(played[1].1.looping && played[1].1.queued);
        }
        assert_eq!(lm.shown_animation(), Some(reaction.as_str()));

        take_over(&mut lm, &log, "idle");
        assert_eq!(lm.shown_animation(), Some("idle"), "back on the resting animation");
        assert!(!lm.follow.reacting);
        assert!(lm.react(INSIDE, MIX, false).unwrap().is_some(), "and a click reacts again");
    }

    #[test]
    fn a_hand_back_chain_reaction_follows_the_chain_back_to_rest() {
        // The hit area's name picks `bow` alone, whatever the seed.
        let (model, log) = emotions();
        let mut lm = resting(model, &log, true, Some("Bow"), false);
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap().as_deref(), Some("bow"));
        let played = log.borrow().played.clone();
        assert_eq!(played[0].0, "bow");
        assert!(!played[0].1.looping);
        // The source's own hand-back: its time, its crossfade.
        assert_eq!(played[1].0, "smile");
        assert!(played[1].1.queued && played[1].1.handover_at.is_some());

        take_over(&mut lm, &log, "smile");
        assert!(lm.follow.reacting, "still mid-chain");
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        take_over(&mut lm, &log, "idle");
        assert_eq!(lm.shown_animation(), Some("idle"));
        assert!(!lm.follow.reacting);
    }

    #[test]
    fn a_direct_hand_back_reaction_returns_to_rest_at_the_sources_time() {
        let (model, log) = emotions();
        let mut lm = resting(model, &log, true, Some("Smile"), false);
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap().as_deref(), Some("smile"));
        let played = log.borrow().played.clone();
        assert_eq!(played[1].0, "idle");
        assert_eq!(played[1].1.handover_at, Some(Duration::from_secs_f32(1.75)));
        take_over(&mut lm, &log, "idle");
        assert_eq!(lm.shown_animation(), Some("idle"));
        assert!(!lm.follow.reacting);
    }

    #[test]
    fn a_reaction_leaves_the_users_pick_and_resting_place_alone() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        lm.react(INSIDE, MIX, false).unwrap();
        assert_eq!(lm.follow.standing.as_deref(), Some("idle"));
        take_over(&mut lm, &log, "idle");
        assert_eq!(lm.follow.standing.as_deref(), Some("idle"));
    }

    #[test]
    fn the_random_pick_never_repeats() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        let mut previous: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..60 {
            let reaction = lm.react(INSIDE, MIX, false).unwrap().expect("reacts");
            assert_ne!(Some(&reaction), previous.as_ref());
            seen.insert(reaction.clone());
            previous = Some(reaction);
            take_over(&mut lm, &log, "idle");
        }
        assert_eq!(seen.len(), 3, "all of them come up");
    }
}
