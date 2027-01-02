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
    Camera, FrameSettings, FrameStats, GpuContext, PreparedPage, RenderError, Renderer, Rgba8Image, SamplerConfig,
    TextureUpload, Viewport,
};
use a2d_runtime::{pick_reaction, reaction_candidates, GenericSpineModel, IdleDirector, Rng};

use crate::click::{point_on_character, Shown};
use crate::config::absolute_path;
use crate::state::{ModelEntry, ViewerState};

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

/// One package, decoded and ready to play.
pub struct LoadedModel {
    pub package_path: PathBuf,
    /// Whether the host's opener makes the same model of `package_path`, which
    /// the config may then remember. Any other (its importer was named by the
    /// user, say) stays in memory with its pixels.
    pub(crate) reopenable: bool,
    /// Any runtime family, behind the shared interface (spec §5). The viewer
    /// deliberately cannot name a concrete model type: knowing which family it
    /// is showing is exactly what it must not need.
    pub model: Box<dyn AnimatedModel + Send>,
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
    /// The skin it opened in, which `model` no longer tells once another is on.
    start_skin: Option<String>,
    /// Texture pages, ready for the GPU. One that is `reopenable` gives up the
    /// pixels once they are uploaded.
    pages: Vec<PreparedPage>,
    /// Where each page shows anything. `None` for one without an image.
    shown: Vec<Option<Shown>>,
    /// The pages that have no image, by name. A placeholder has their slot.
    missing: Vec<String>,
    idle: IdleDirector,
    follow: Follow,
    /// Chooses which reaction a click plays.
    reaction_rng: Rng,
    /// What a click or the idle timer played last, so the next click differs.
    last_reaction: Option<String>,
    /// Whether the user's pick hands back in a cycle and so never settles; a
    /// reaction or a variation would break it, so a click and the idle timer
    /// then do nothing.
    cyclic_pick: bool,
}

/// The seed for the reaction choice and the idle timer: the name's hash mixed
/// with the clock, so each launch plays a different order. Tests set the one for
/// reactions with [`LoadedModel::with_reaction_seed`].
fn launch_seed(name_seed: u64) -> u64 {
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    name_seed ^ nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(std::process::id()).rotate_left(32)
}

/// The box to frame a model in, from the animation it opens with.
///
/// Sampling the opening animation rather than the pose of the moment is what
/// makes the frame stable: a rig whose standing pose is compact but which later
/// reaches out would otherwise be framed differently depending on when the
/// camera happened to be asked. What reaches out far and only briefly is left
/// out, see [`frame_around`].
///
/// A model that cannot be posed at a timestamp falls back to whatever it
/// reports now.
fn frame_of(model: &mut dyn AnimatedModel) -> Aabb {
    let opening = model.default_animation().map(str::to_string);
    let Some(name) = opening else { return model.bounds() };
    let duration = model.animations().iter().find(|a| a.name == name).map(|a| a.duration).unwrap_or(0.0);

    let mut boxes = Vec::new();
    const SAMPLES: u32 = 16;
    let last = if model.bounds_follow_pose() { SAMPLES } else { 0 };
    for step in 0..=last {
        let at = duration * step as f32 / SAMPLES as f32;
        if model.pose_at(&name, at).is_err() {
            return model.bounds();
        }
        let bounds = model.bounds();
        if !bounds.is_empty() {
            boxes.push(bounds);
        }
    }
    // Leave it where it started rather than at the last sample, so the pose the
    // viewer first shows is the one the animation opens on.
    let _ = model.pose_at(&name, 0.0);
    if boxes.is_empty() {
        model.bounds()
    } else {
        frame_around(&boxes)
    }
}

/// How many skins a model is framed for.
const SKINS_FRAMED: usize = 256;

/// The box to frame a model in that can change its skin: the one around
/// [`frame_of`] in every skin, so that the character keeps its size and place
/// when another is put on. Leaves it in `worn`, the skin it is in now.
fn frame_of_skins(model: &mut dyn AnimatedModel, worn: &str) -> Aabb {
    // shortcut: a crafted file can list any number of skins, each posed several
    // times here. One past the limit, or one that shows nothing until later in the
    // opening animation, may reach out of the window.
    let others = model.expressions().iter().map(|e| e.name.clone()).filter(|name| name != worn);
    let others: Vec<String> = others.take(SKINS_FRAMED).collect();
    let (mut frame, mut list) = (Aabb::EMPTY, RenderList::default());
    // Where nothing shows, the box is one around bones, some of them far out.
    let mut shows = |model: &dyn AnimatedModel| {
        list.clear();
        model.emit(&mut list);
        list.meshes().iter().any(|m| m.color.a > 0.0)
    };
    for skin in &others {
        if model.set_expression(skin).is_err() {
            continue;
        }
        let around = frame_of(model);
        if shows(model) {
            frame.union(&around);
        }
    }
    if !others.is_empty() {
        let _ = model.set_expression(worn);
    }
    let own = frame_of(model);
    if frame.is_empty() {
        return own;
    }
    if shows(model) {
        frame.union(&own);
    }
    frame
}

/// The box around all of `boxes`, without the bursts [`span`] leaves out.
fn frame_around(boxes: &[Aabb]) -> Aabb {
    let (left, right) = span(boxes.iter().map(|b| (b.min.x, b.max.x)));
    let (bottom, top) = span(boxes.iter().map(|b| (b.min.y, b.max.y)));
    Aabb::new(Vec2::new(left, bottom), Vec2::new(right, top))
}

/// The range that holds all of `ranges`, or, where that is over one and a half
/// times as long, the one three quarters of them stay in at each end: a short
/// burst of effects is cut at the window's edge instead of drawing the character
/// small. Nothing tells an effect from the body, so a brief lunge that far is
/// cut too.
fn span(ranges: impl Iterator<Item = (f32, f32)>) -> (f32, f32) {
    let (mut low, mut high): (Vec<f32>, Vec<f32>) = ranges.unzip();
    low.sort_unstable_by(f32::total_cmp);
    high.sort_unstable_by(f32::total_cmp);
    let without = |n: usize| (low[n], high[high.len() - 1 - n]);
    let (whole, usual) = (without(0), without(low.len() / 4));
    let length = |(from, to): (f32, f32)| to - from;
    if length(usual) > 0.0 && length(whole) > 1.5 * length(usual) {
        usual
    } else {
        whole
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
        let decoded = a2d_render::decode_pages(&ir.atlas.pages, |page| {
            let file = package.textures.iter().find(|t| t.file == page.name)?;
            Some((&file.bytes, &page.name))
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

        let model = Box::new(GenericSpineModel::load(ir, &package.manifest.display_name));
        Ok(LoadedModel::from_parts(path, model, pages, report))
    }

    /// Builds a model the caller has already decoded.
    ///
    /// The importers live above this crate in the dependency order (spec §3),
    /// so anything that needs one -- a Cubism model out of a game bundle, say --
    /// is assembled by the caller and handed over ready to show.
    pub fn from_parts(
        path: &Path,
        model: Box<dyn AnimatedModel + Send>,
        pages: Vec<(String, Option<Rgba8Image>, bool, SamplerConfig)>,
        report: &mut LoadReport,
    ) -> LoadedModel {
        // Several at once, and here rather than at the upload, so that a thread
        // which only reads a model does this work too.
        let prepared = a2d_core::parallel_map(&pages, |(name, image, premultiplied, sampler)| {
            let page = PreparedPage::new(name, image.as_ref()?, *premultiplied, *sampler);
            Some(page.map(|page| (page, image.as_ref().map(Shown::of))))
        });
        let mut missing = Vec::new();
        let slots = pages.into_iter().zip(prepared).map(|((name, ..), prepared)| {
            prepared.and_then(|page| page.map_err(|e| report.note(e.to_string())).ok()).unwrap_or_else(|| {
                let page = PreparedPage::placeholder(&name);
                missing.push(name);
                (page, None)
            })
        });
        let (pages, shown) = slots.unzip();
        model.absorb_degradations(report);
        let seed = model.display_name().bytes().fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
        let mut rng = Rng::new(launch_seed(seed));
        let idle = IdleDirector::from_animations(model.animations(), model.default_animation(), rng.next_u64());
        let mut model = model;
        let start_skin = model.current_expression().map(str::to_string);
        let framing = match &start_skin {
            Some(skin) => frame_of_skins(model.as_mut(), skin),
            None => frame_of(model.as_mut()),
        };
        // Not remembered unless the caller says so (see `reopenable`): it may
        // have built this from more than the path.
        LoadedModel {
            package_path: absolute_path(path),
            model,
            inputs: None,
            framing,
            start_skin,
            pages,
            shown,
            missing,
            idle,
            follow: Follow::default(),
            reaction_rng: rng,
            last_reaction: None,
            cyclic_pick: false,
            reopenable: false,
        }
    }

    /// Marks a model as one that the host's opener makes of its path alone, so
    /// that the config may remember it.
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
            // No choice where the model cannot tell which one is on.
            skins: match self.start_skin {
                Some(_) => self.model.expressions().iter().map(|e| e.name.clone()).collect(),
                None => Vec::new(),
            },
            start_skin: self.start_skin.clone(),
            reopenable: self.reopenable,
            failed: false,
        }
    }

    /// Puts on the skin picked in `state` and starts the animation picked there,
    /// without a crossfade.
    pub fn start(&mut self, state: &ViewerState) -> Result<(), ViewerError> {
        let worn = state.skin_name().map_or(Ok(()), |skin| self.wear(skin));
        let played = state.animation_name().map_or(Ok(()), |name| self.play(name, Duration::ZERO));
        worn.and(played)
    }

    /// Puts on the skin called `skin`, in which what plays goes on.
    fn wear(&mut self, skin: &str) -> Result<(), ViewerError> {
        if self.model.current_expression() != Some(skin) {
            self.model.set_expression(skin)?;
        }
        Ok(())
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
            home: standing.clone(),
            standing,
            held: false,
            reacting: start_of(self.model.as_ref(), name).is_some(),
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
    ///
    /// One that leads from here to another resting animation leaves the character
    /// there, and the animation the pick left it in, given while it is away, takes
    /// it home. Neither comes back, so neither looks at `selected`.
    /// Fails without touching playback when a name it needs is unknown.
    pub fn start_idle_variation(
        &mut self,
        variation: &str,
        selected: Option<&str>,
        mix: Duration,
    ) -> Result<(), ViewerError> {
        // A click should not start over what the character does just now.
        self.last_reaction = Some(variation.to_string());
        let home = self.follow.home.as_deref() == Some(variation) && self.follow.standing != self.follow.home;
        // One that starts elsewhere is an ordinary variation: it comes back here.
        let start = start_of(self.model.as_ref(), variation);
        if home || (start.is_some() && start == self.follow.standing) {
            self.follow.queued = play_picked(self.model.as_mut(), variation, mix)?;
            self.follow.standing = resting_place(self.model.as_ref(), variation);
            self.follow.seen = self.model.current_animation().map(str::to_string);
            // On its way, so a click finds no pose its animation could open on.
            self.follow.reacting = true;
            return Ok(());
        }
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
    /// model without any, when the point lies on a visible part of what it
    /// emits now. On such a part beside the hit areas, a model at rest
    /// does with the next update what it would do by itself later: in 271 real
    /// models the areas cover only about an eighth of the character. The
    /// reaction is a random one of
    /// [`reaction_candidates`], never the one played last, played once and then
    /// followed by the resting animation. An animation that hands back to the
    /// resting one by the source's own word goes through that hand-back (its
    /// time and crossfade); any other plays once and has the resting animation
    /// queued behind it, like an idle variation. One that leads from the
    /// resting animation to another leaves the character there. The user's pick is untouched.
    ///
    /// A click while a reaction is still playing is ignored, and so is one
    /// while `paused` (a reaction could not advance, and would play on resume).
    /// A reaction may interrupt an idle variation or a picked one-shot: the
    /// user's pick and the resting animation stay as they were, and the
    /// character returns to the resting one afterwards. It does not interrupt
    /// a variation that leads to another resting animation. Returns the
    /// reaction started, or `None` when nothing was.
    /// Fails without touching playback when an animation cannot be started.
    pub fn react(&mut self, point: Vec2, mix: Duration, paused: bool) -> Result<Option<String>, ViewerError> {
        // A cyclic pick never settles, so a reaction could not hand back to
        // it; the cycle is left to run rather than replaced by the default.
        if paused || self.follow.reacting || self.cyclic_pick {
            return Ok(None);
        }
        let hit = self.model.hit_test(point.x, point.y).map(|h| h.0);
        let areas = self.model.has_hit_areas();
        if !areas || hit.is_none() {
            let mut list = RenderList::new();
            self.model.emit(&mut list);
            let on_character = point_on_character(&list, &self.shown, point);
            if on_character && areas {
                self.idle.hasten();
            }
            if !on_character || areas {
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

        // One that starts here leads on; one that starts elsewhere, played for
        // want of a better, comes back here like any other.
        let here = start_of(self.model.as_ref(), &pick).as_ref() == Some(&standing);
        let standing = if here { resting_place(self.model.as_ref(), &pick).unwrap_or(standing) } else { standing };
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
        // No variation while a picked animation is still playing its pass, for
        // ever in a cycle, or one is under way; the timer starts over when the
        // character is back.
        if self.cyclic_pick || !self.follow.at_rest() {
            self.follow.held = true;
            return Ok(None);
        }
        if self.follow.held {
            self.follow.held = false;
            self.idle.reset();
        }
        Ok(self.idle.update(dt.as_secs_f32(), self.follow.standing.as_deref(), self.follow.home.as_deref()))
    }

    /// Gives up the pixels of the pages once they are uploaded, if it can be read again.
    fn release_pixels(&mut self) {
        if self.reopenable {
            self.pages.iter_mut().for_each(PreparedPage::release);
        }
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Pages that had no usable image. Non-empty means placeholders are shown.
    pub fn missing_pages(&self) -> Vec<&str> {
        self.missing.iter().map(String::as_str).collect()
    }
}

/// Holds on to a model that is not on show, if it cannot be read again.
pub(crate) fn keep(kept: &mut Vec<LoadedModel>, model: LoadedModel) {
    if !model.reopenable {
        kept.push(model);
    }
}

/// Takes the model of `package` out of `kept`, if it is held there.
pub(crate) fn take_kept(kept: &mut Vec<LoadedModel>, package: &Path) -> Option<LoadedModel> {
    kept.iter().position(|m| m.package_path == package).map(|at| kept.remove(at))
}

/// The model of `package`: the one held in `kept`, else opened by the host's
/// opener.
pub(crate) fn take_or_open(
    kept: &mut Vec<LoadedModel>,
    package: &Path,
    open: &dyn Fn(&Path, &mut LoadReport) -> Result<LoadedModel, ViewerError>,
    report: &mut LoadReport,
) -> Result<LoadedModel, ViewerError> {
    match take_kept(kept, package) {
        Some(model) => Ok(model),
        None => open(package, report),
    }
}

/// How many bytes are uploaded between two frames: a fraction of a frame's time,
/// and a page of 4096 pixels is through after 11 frames.
const UPLOAD_PART: usize = 8 << 20;

/// Draws one character at a time.
///
/// It holds only the model on show. The runtime emits `TextureId(page index)`,
/// so two models resident at once would need separate id spaces; showing
/// several characters simultaneously is a spec §13 nice-to-have and would want
/// that work rather than this shortcut.
#[derive(Debug)]
pub struct Viewer {
    gpu: GpuContext,
    renderer: Renderer,
    model: LoadedModel,
    /// What the last frame drew, kept so that the next one reuses its memory.
    list: RenderList,
}

impl Viewer {
    pub fn new(gpu: GpuContext, mut model: LoadedModel) -> Result<Viewer, ViewerError> {
        let mut renderer = Renderer::new(gpu.clone());
        renderer.textures_mut().replace_all(&gpu, &model.pages)?;
        model.release_pixels();
        Ok(Viewer { gpu, renderer, model, list: RenderList::new() })
    }

    /// Makes do with pages of at most `largest` pixels a side from now on. An upload
    /// under way has to begin again.
    pub(crate) fn limit_pages(&mut self, largest: u32) {
        self.gpu.largest_page = largest;
        self.renderer.textures_mut().shrink(&self.gpu);
    }

    /// Begins to upload the pages of `model`, to show it next. The one on show
    /// can be drawn meanwhile.
    pub fn begin_upload(&self, model: &LoadedModel) -> Result<TextureUpload, ViewerError> {
        Ok(self.renderer.textures().begin_upload(&self.gpu, &model.pages)?)
    }

    /// Uploads the next part, small enough to fit between two frames. Returns
    /// whether nothing is left, so that `model` can be shown.
    pub fn go_on_uploading(&self, model: &LoadedModel, upload: &mut TextureUpload) -> bool {
        let done = upload.go_on(&self.gpu, &model.pages, UPLOAD_PART);
        // A minimized window draws nothing, and without a submission the queue
        // would hold every part.
        self.gpu.queue.submit([]);
        done
    }

    /// Shows `model`, whose pages `upload` holds, in place of the one on show,
    /// which `model` is afterwards. One that is `reopenable` has no pixels left,
    /// and is read again to be shown again. On an error nothing changes.
    pub fn show(&mut self, model: &mut LoadedModel, upload: TextureUpload) -> Result<(), ViewerError> {
        self.renderer.textures_mut().finish_upload(&self.gpu, upload)?;
        model.release_pixels();
        std::mem::swap(&mut self.model, model);
        Ok(())
    }

    pub fn gpu(&self) -> &GpuContext {
        &self.gpu
    }

    /// Lets go of the device and keeps the model.
    pub(crate) fn into_model(self) -> LoadedModel {
        self.model
    }

    pub fn renderer(&self) -> &Renderer {
        &self.renderer
    }

    pub fn active(&self) -> &LoadedModel {
        &self.model
    }

    /// Starts an animation on the active model.
    ///
    /// An animation the source hands back from (an emotion, say) plays once and
    /// then hands over as the source says, at its time and with its crossfade;
    /// any other loops. What the character is actually showing afterwards is
    /// [`Viewer::shown_animation`]; the pick stays the user's.
    pub fn play(&mut self, name: &str, mix: Duration) -> Result<(), ViewerError> {
        self.model.play(name, mix)
    }

    /// See [`LoadedModel::start`].
    pub fn start(&mut self, state: &ViewerState) -> Result<(), ViewerError> {
        self.model.start(state)
    }

    /// See [`LoadedModel::wear`].
    pub(crate) fn wear(&mut self, skin: &str) -> Result<(), ViewerError> {
        self.model.wear(skin)
    }

    /// The animation the active model is showing as of the last update, which
    /// differs from the user's pick while a handover is under way or after one.
    pub fn shown_animation(&self) -> Option<&str> {
        self.model.shown_animation()
    }

    /// See [`AnimatedModel::is_still`].
    pub(crate) fn is_still(&self) -> bool {
        self.model.model.is_still()
    }

    /// Plays an idle variation on the active model; see
    /// [`LoadedModel::start_idle_variation`].
    pub fn start_idle_variation(
        &mut self,
        variation: &str,
        selected: Option<&str>,
        mix: Duration,
    ) -> Result<(), ViewerError> {
        self.model.start_idle_variation(variation, selected, mix)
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
        self.model.react(point, mix, paused)
    }

    /// Whether `cursor` (physical pixels from the client origin) is on the character
    /// as last drawn; see [`point_on_character`].
    pub fn is_on_character(&self, camera: &Camera, viewport: Viewport, cursor: Vec2) -> bool {
        cursor_to_model(camera, viewport, Some(cursor))
            .is_some_and(|point| point_on_character(&self.list, &self.model.shown, point))
    }

    /// Restarts the active model's idle timer, so a variation does not fire
    /// right after the user chose an animation.
    pub fn reset_idle(&mut self) {
        self.model.idle.reset();
    }

    /// Advances the active model, and returns an idle variation when one is due.
    ///
    /// The caller decides what to do with it; the viewer does not queue it
    /// itself, because whether an interaction should interrupt an idle is a
    /// policy question for the host.
    pub fn update(&mut self, dt: Duration, paused: bool) -> Result<Option<String>, ViewerError> {
        self.model.update(dt, paused)
    }

    /// Poses the active model at an exact time, without advancing tracks.
    pub fn pose_at(&mut self, animation: &str, time: f32) -> Result<(), ViewerError> {
        self.model.model.pose_at(animation, time)?;
        Ok(())
    }

    /// A camera framing the active model inside `viewport`; see [`frame_camera`].
    pub fn camera(&self, viewport: Viewport, scale: f32, offset: Vec2, flip_x: bool) -> Camera {
        frame_camera(self.active().framing, viewport, scale, offset, flip_x)
    }

    /// Where the active model's frame is in the window, as that `camera` shows it:
    /// left, top, right and bottom in physical pixels, no further than the edges.
    pub(crate) fn frame(&self, camera: &Camera, viewport: Viewport, flip_x: bool) -> [f32; 4] {
        frame_in_window(self.active().framing, camera, viewport, flip_x)
    }

    /// Stores this frame's host inputs for the active model. The next
    /// [`update`](Viewer::update) applies them through [`step_model`], before
    /// evaluating, so the pose agrees with what is drawn.
    pub(crate) fn set_frame_inputs(&mut self, inputs: FrameInputs) {
        self.model.inputs = Some(inputs);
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
        let model = &mut self.model.model;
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

/// A camera showing `framing`, the box of a model that is not mirrored, inside
/// `viewport`.
///
/// `scale` multiplies the fitted zoom and `offset` shifts the character, so
/// the user's remembered placement is applied on top of a sensible default
/// rather than replacing it.
fn frame_camera(framing: Aabb, viewport: Viewport, scale: f32, offset: Vec2, flip_x: bool) -> Camera {
    let mut camera = Camera::fit(framing, viewport, 0.1);
    // A model is mirrored about its own zero line, which need not run through
    // the middle of its box: it has to be looked for on the other side.
    if flip_x {
        camera.center.x = -camera.center.x;
    }
    camera.pixels_per_unit *= scale.max(f32::MIN_POSITIVE);
    // The offset is in logical pixels, so it converts to model units
    // through the zoom — otherwise the character would drift as it scales.
    if camera.pixels_per_unit > 0.0 {
        camera.center -= Vec2::new(offset.x, offset.y) / camera.pixels_per_unit;
    }
    camera
}

/// See [`Viewer::frame`]. The whole window where there is no box.
fn frame_in_window(framing: Aabb, camera: &Camera, viewport: Viewport, flip_x: bool) -> [f32; 4] {
    let (width, height) = (viewport.width as f32, viewport.height as f32);
    if framing.is_empty() {
        return [0.0, 0.0, width, height];
    }
    let (left, right) = if flip_x { (-framing.max.x, -framing.min.x) } else { (framing.min.x, framing.max.x) };
    let low = camera.model_to_ndc(Vec2::new(left, framing.min.y), viewport);
    let high = camera.model_to_ndc(Vec2::new(right, framing.max.y), viewport);
    let x = |ndc: f32| ((ndc + 1.0) / 2.0 * width).clamp(0.0, width);
    let y = |ndc: f32| ((1.0 - ndc) / 2.0 * height).clamp(0.0, height);
    [x(low.x), y(high.y), x(high.x), y(low.y)]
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

/// The resting animation `name` starts in, when it is one that leads from there
/// to another, or back.
fn start_of(model: &dyn AnimatedModel, name: &str) -> Option<String> {
    handover_of(model, name)?.starts_in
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
    model.play_animation(&handover.animation, queued_by(handover, base)).ok()?;
    Some(handover.animation.clone())
}

/// `opts` for what plays after an animation with `handover`: queued, to take
/// over at its time and with its crossfade.
fn queued_by(handover: &Handover, opts: PlayOptions) -> PlayOptions {
    let opts = opts.with_mix(seconds(handover.mix).unwrap_or(Duration::ZERO)).queued();
    match seconds(handover.at) {
        Some(at) => opts.with_handover_at(at),
        None => opts,
    }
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
    /// Where the user's pick left the character. `standing` moves away from it
    /// when an animation leads to another resting one.
    home: Option<String>,
    /// Whether the idle timer is held because something else is playing.
    held: bool,
    /// Whether a click's reaction, or an animation that leads to another resting
    /// one, is still playing: until the character is on `standing`.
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

/// How long another face of a still picture shows.
const FACE: Duration = Duration::from_secs(3);

/// Plays `variation` once, then queues `selected` back, looping.
///
/// A variation with a handover of its own, which would lead elsewhere, still
/// ends when and how the source says; any other plays to its end. Where neither
/// has a length, the variation is another face of a still picture. It shows for
/// [`FACE`] (Spine only), without a crossfade: some pictures change the whole head,
/// which would be seen through half way.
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
    let still = |name: &str| model.animations().iter().any(|a| a.name == name && a.duration <= 0.0);
    let face = still(variation) && selected.is_some_and(still);
    let mix = if face { Duration::ZERO } else { mix };
    model.play_animation(variation, PlayOptions::once().with_mix(mix))?;
    if let Some(name) = selected {
        let back = PlayOptions::looping();
        let back = match handover_of(model, variation) {
            Some(own) => queued_by(&own, back),
            None if face => back.with_mix(mix).queued().with_handover_at(FACE),
            None => back.with_mix(mix).queued(),
        };
        model.play_animation(name, back)?;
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
    struct Probe(Arc<Mutex<InputLog>>);
    impl AnimatedModel for Probe {
        fn update(&mut self, _dt: Duration) -> Result<(), a2d_core::RuntimeError> {
            self.0.lock().unwrap().calls.push("update".into());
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
            self.0.lock().unwrap().calls.push(format!("scale {} {}", scale.x, scale.y));
        }
        fn set_look_target(&mut self, target: Option<Vec2>) {
            let text = match target {
                Some(t) => format!("look {:.3} {:.3}", t.x, t.y),
                None => "look None".to_owned(),
            };
            self.0.lock().unwrap().calls.push(text);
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

    #[test]
    fn a_mirrored_character_stays_in_its_place_in_the_window() {
        // Its box is all on one side of the line it is mirrored about.
        let framing = Aabb::new(Vec2::new(10.0, 0.0), Vec2::new(30.0, 40.0));
        let viewport = Viewport::new(400, 500);
        for offset in [Vec2::ZERO, Vec2::new(25.0, -10.0)] {
            let place = |flip_x: bool| {
                let camera = frame_camera(framing, viewport, 1.5, offset, flip_x);
                let sides = if flip_x { (-framing.max.x, -framing.min.x) } else { (framing.min.x, framing.max.x) };
                let ndc = |x, y| camera.model_to_ndc(Vec2::new(x, y), viewport);
                (ndc(sides.0, framing.min.y), ndc(sides.1, framing.max.y))
            };
            let (plain, mirrored) = (place(false), place(true));
            assert!((plain.0 - mirrored.0).length() < 1e-5, "{plain:?} {mirrored:?}");
            assert!((plain.1 - mirrored.1).length() < 1e-5, "{plain:?} {mirrored:?}");
        }
    }

    #[test]
    fn the_frame_in_the_window_is_what_the_camera_shows() {
        let framing = Aabb::new(Vec2::new(10.0, 0.0), Vec2::new(30.0, 40.0));
        let viewport = Viewport::new(1000, 500);
        let frame = |scale: f32, offset: Vec2, flip_x: bool| {
            let camera = frame_camera(framing, viewport, scale, offset, flip_x);
            frame_in_window(framing, &camera, viewport, flip_x)
        };
        let same =
            |a: [f32; 4], b: [f32; 4]| assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01), "{a:?} {b:?}");
        // 90% of the height, and in the middle of a window much wider than that.
        for flip_x in [false, true] {
            same(frame(1.0, Vec2::ZERO, flip_x), [387.5, 25.0, 612.5, 475.0]);
            same(frame(1.0, Vec2::new(100.0, 0.0), flip_x), [487.5, 25.0, 712.5, 475.0]);
        }
        same(frame(2.0, Vec2::ZERO, false), [275.0, 0.0, 725.0, 500.0]); // cut off at the window's edges
        let whole = frame_in_window(Aabb::EMPTY, &Camera::default(), viewport, false);
        assert_eq!(whole, [0.0, 0.0, 1000.0, 500.0]);
    }

    fn inputs(pointer: Option<Vec2>, follow: bool, flip_x: bool) -> FrameInputs {
        let (camera, viewport) = unit_camera();
        FrameInputs { pointer, follow, flip_x, camera, viewport }
    }

    fn run_step(i: FrameInputs) -> Vec<String> {
        let log = Arc::new(Mutex::new(InputLog::default()));
        let mut model = Probe(Arc::clone(&log));
        step_model(&mut model, Some(&i), Duration::from_millis(16)).unwrap();
        let calls = log.lock().unwrap().calls.clone();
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
    fn another_face_of_a_still_picture_shows_for_a_while() {
        let back = || PlayOptions::looping().queued();
        // The lengths of the variation and of the resting animation.
        for (variation, resting, mix, back) in [
            (0.0, 0.0, Duration::ZERO, back().with_handover_at(FACE)),
            (0.0, 1.0, MIX, back()),
            (1.0, 0.0, MIX, back()),
        ] {
            let mut model = recorder();
            (model.animations[0].duration, model.animations[1].duration) = (variation, resting);
            start_idle_variation(&mut model, "Fidget", Some("Stand"), MIX).unwrap();
            assert_eq!(model.played[0], ("Fidget".to_string(), PlayOptions::once().with_mix(mix)));
            assert_eq!(model.played[1], ("Stand".to_string(), back.with_mix(mix)));
        }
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

    use std::sync::Mutex;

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
        log: Arc<Mutex<Log>>,
        animations: Vec<a2d_core::AnimationInfo>,
        default: Option<String>,
        current: Option<String>,
    }

    fn info(name: &str, then: Option<(&str, f32, f32)>) -> a2d_core::AnimationInfo {
        a2d_core::AnimationInfo {
            name: name.into(),
            duration: 2.0,
            then: then.map(|(animation, at, mix)| Handover { animation: animation.into(), at, mix, starts_in: None }),
        }
    }

    fn scripted(animations: Vec<a2d_core::AnimationInfo>) -> (Scripted, Arc<Mutex<Log>>) {
        let log = Arc::new(Mutex::new(Log::default()));
        let default = animations.iter().find(|a| a.then.is_none()).map(|a| a.name.clone());
        (Scripted { log: log.clone(), animations, default, current: None }, log)
    }

    /// `idle` is the default; `smile` hands back to it; `bow` hands to `smile`.
    fn emotions() -> (Scripted, Arc<Mutex<Log>>) {
        scripted(vec![
            info("idle", None),
            info("idle_b", None),
            info("smile", Some(("idle", 1.75, 0.25))),
            info("bow", Some(("smile", 1.5, 0.5))),
        ])
    }

    impl AnimatedModel for Scripted {
        fn update(&mut self, _dt: Duration) -> Result<(), a2d_core::RuntimeError> {
            if let Some(next) = self.log.lock().unwrap().next.take() {
                self.current = Some(next);
            }
            Ok(())
        }
        fn emit(&self, out: &mut RenderList) {
            if self.log.lock().unwrap().body {
                let (a, b) = if self.log.lock().unwrap().mirrored { (-10.0, 0.0) } else { (0.0, 10.0) };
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
            if self.log.lock().unwrap().fail.as_deref() == Some(n) {
                return Err(a2d_core::RuntimeError::UnknownAnimation(n.to_string()));
            }
            // Like a real model, a call that is not queued starts at once.
            if !o.queued {
                self.current = Some(n.to_string());
            }
            self.log.lock().unwrap().played.push((n.to_string(), o));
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
            self.log.lock().unwrap().hit.clone().map(a2d_core::HitAreaId)
        }
        fn has_hit_areas(&self) -> bool {
            self.log.lock().unwrap().areas
        }
        fn set_scale(&mut self, scale: Vec2) {
            self.log.lock().unwrap().mirrored = scale.x < 0.0;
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
        let played = log.lock().unwrap().played.clone();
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
        assert_eq!(log.lock().unwrap().played, vec![("idle".to_string(), PlayOptions::looping().with_mix(MIX))]);
    }

    #[test]
    fn an_unusable_handover_time_queues_for_the_end_of_the_pass_and_an_unusable_mix_cuts() {
        for bad in [f32::NAN, -1.0, f32::INFINITY, f32::NEG_INFINITY] {
            let (mut model, log) = scripted(vec![info("idle", None), info("smile", Some(("idle", bad, bad)))]);
            play_picked(&mut model, "smile", MIX).unwrap();
            let queued = log.lock().unwrap().played[1].1.clone();
            assert_eq!(queued, PlayOptions::looping().with_mix(Duration::ZERO).queued(), "{bad}");
            assert_eq!(queued.handover_at, None);
        }
        // A usable time with an unusable mix keeps the time.
        let (mut model, log) = scripted(vec![info("idle", None), info("smile", Some(("idle", 1.0, f32::NAN)))]);
        play_picked(&mut model, "smile", MIX).unwrap();
        let queued = log.lock().unwrap().played[1].1.clone();
        assert_eq!(queued.mix_duration, Duration::ZERO);
        assert_eq!(queued.handover_at, Some(Duration::from_secs(1)));
    }

    #[test]
    fn a_short_emotion_keeps_the_handover_time_the_source_gave() {
        // Never clamped: a zero time is a legitimate answer from the importer.
        let (mut model, log) = scripted(vec![info("idle", None), info("smile", Some(("idle", 0.0, 0.25)))]);
        play_picked(&mut model, "smile", MIX).unwrap();
        assert_eq!(log.lock().unwrap().played[1].1.handover_at, Some(Duration::ZERO));
    }

    #[test]
    fn a_handover_to_an_unknown_animation_is_ignored_and_the_pick_loops() {
        let (mut model, log) = scripted(vec![info("idle", None), info("smile", Some(("gone", 1.0, 0.25)))]);
        let queued = play_picked(&mut model, "smile", MIX).unwrap();
        assert_eq!(queued, None);
        assert_eq!(log.lock().unwrap().played, vec![("smile".to_string(), PlayOptions::looping().with_mix(MIX))]);
    }

    #[test]
    fn a_chain_queues_the_next_handover_when_the_previous_target_takes_over() {
        let (mut model, log) = emotions();
        let queued = play_picked(&mut model, "bow", MIX).unwrap();
        // The middle link plays once so that its own handover can happen.
        assert_eq!(queued.as_deref(), Some("smile"));
        assert_eq!(
            log.lock().unwrap().played[1].1,
            PlayOptions::once()
                .with_mix(Duration::from_secs_f32(0.5))
                .with_handover_at(Duration::from_secs_f32(1.5))
                .queued()
        );
        let mut follow =
            Follow { seen: Some("bow".into()), queued, standing: Some("idle".into()), ..Follow::default() };

        assert!(!follow.observe(&mut model), "nothing changed yet");
        assert_eq!(log.lock().unwrap().played.len(), 2);

        log.lock().unwrap().next = Some("smile".into());
        model.update(FRAME).unwrap();
        assert!(follow.observe(&mut model));
        let played = log.lock().unwrap().played.clone();
        assert_eq!(played.len(), 3);
        assert_eq!(played[2].0, "idle");
        assert_eq!(played[2].1.handover_at, Some(Duration::from_secs_f32(1.75)));
        assert!(played[2].1.looping && played[2].1.queued);

        // Arriving at the last link queues nothing more.
        log.lock().unwrap().next = Some("idle".into());
        model.update(FRAME).unwrap();
        assert!(follow.observe(&mut model));
        assert_eq!(log.lock().unwrap().played.len(), 3);
    }

    #[test]
    fn something_other_than_the_queued_handover_taking_over_does_not_continue_a_chain() {
        let (mut model, log) = emotions();
        let queued = play_picked(&mut model, "smile", MIX).unwrap();
        let mut follow =
            Follow { seen: Some("smile".into()), queued, standing: Some("idle".into()), ..Follow::default() };
        // `bow` is not what was queued.
        log.lock().unwrap().next = Some("bow".into());
        model.update(FRAME).unwrap();
        assert!(follow.observe(&mut model));
        assert_eq!(log.lock().unwrap().played.len(), 2);
    }

    #[test]
    fn the_shown_animation_follows_the_model_while_the_pick_stays_put() {
        let (model, log) = emotions();
        let mut m = loaded(model);
        m.play("smile", MIX).unwrap();
        assert_eq!(m.shown_animation(), Some("smile"));
        m.update(FRAME, false).unwrap();
        assert_eq!(m.shown_animation(), Some("smile"));
        log.lock().unwrap().next = Some("idle".into());
        m.update(FRAME, false).unwrap();
        assert_eq!(m.shown_animation(), Some("idle"));
        // Also while paused, which still looks at the model.
        log.lock().unwrap().next = Some("smile".into());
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
        log.lock().unwrap().next = Some("idle".into());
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
    fn a_character_does_not_move_at_the_same_moments_after_every_launch() {
        // In tenths of a second, between 8 and 20 s.
        let first_due = |_| {
            let mut m = loaded(emotions().0);
            (0..=200).find(|_| m.update(Duration::from_millis(100), false).unwrap().is_some()).expect("due by 20 s")
        };
        let due: std::collections::HashSet<_> = (0..8).map(first_due).collect();
        assert!(due.len() > 1, "always after {due:?} tenths");
    }

    #[test]
    fn a_variation_after_an_emotion_hands_back_to_the_default_not_the_emotion() {
        let (model, log) = emotions();
        let mut m = loaded(model);
        m.play("smile", MIX).unwrap();
        log.lock().unwrap().next = Some("idle".into());
        m.update(FRAME, false).unwrap();
        m.start_idle_variation("idle_b", Some("smile"), MIX).unwrap();
        let played = log.lock().unwrap().played.clone();
        let back = played.last().unwrap();
        assert_eq!(back.0, "idle");
        assert_eq!(back.1, PlayOptions::looping().with_mix(MIX).queued());
        assert_eq!(m.shown_animation(), Some("idle_b"));
    }

    #[test]
    fn a_variation_with_a_handover_of_its_own_ends_as_the_source_says_wherever_it_leads() {
        let (mut model, log) = emotions();
        start_idle_variation(&mut model, "smile", Some("idle_b"), MIX).unwrap();
        let played = log.lock().unwrap().played.clone();
        assert_eq!(played[0], ("smile".to_string(), PlayOptions::once().with_mix(MIX)));
        let back = PlayOptions::looping().with_mix(Duration::from_millis(250)).queued();
        assert_eq!(played[1], ("idle_b".to_string(), back.with_handover_at(Duration::from_millis(1750))));
    }

    #[test]
    fn a_variation_after_a_plain_pick_hands_back_to_the_pick_as_before() {
        let (model, log) = emotions();
        let mut m = loaded(model);
        m.play("idle_b", MIX).unwrap();
        for variation in ["idle", "idle_b"] {
            m.start_idle_variation(variation, Some("idle_b"), MIX).unwrap();
            assert_eq!(log.lock().unwrap().played.last().unwrap().0, "idle_b");
            assert!(log.lock().unwrap().played.last().unwrap().1.queued, "played once, then back");
        }
    }

    // ---- self handovers and where a pick settles ----

    #[test]
    fn a_handover_to_itself_loops_instead_of_leaving_the_track_empty() {
        let (mut model, log) = scripted(vec![info("idle", None), info("a", Some(("a", 1.0, 0.25)))]);
        let queued = play_picked(&mut model, "a", MIX).unwrap();
        assert_eq!(queued, None);
        assert_eq!(log.lock().unwrap().played, vec![("a".to_string(), PlayOptions::looping().with_mix(MIX))]);
    }

    #[test]
    fn a_chain_ending_in_a_self_handover_ends_looping_on_the_last_link() {
        let (mut model, log) =
            scripted(vec![info("idle", None), info("a", Some(("b", 1.0, 0.25))), info("b", Some(("b", 1.0, 0.25)))]);
        let queued = play_picked(&mut model, "a", MIX).unwrap();
        assert_eq!(queued.as_deref(), Some("b"));
        let played = log.lock().unwrap().played.clone();
        assert!(played[1].1.looping, "b has no usable handover, so it loops");
        let mut follow = Follow { seen: Some("a".into()), queued, standing: None, ..Follow::default() };
        log.lock().unwrap().next = Some("b".into());
        model.update(FRAME).unwrap();
        assert!(follow.observe(&mut model));
        assert_eq!(log.lock().unwrap().played.len(), 2, "nothing further is queued behind b");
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
        log.lock().unwrap().next = Some("c".into());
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
    /// that swings a weapon past its standing silhouette, but not so far that
    /// [`frame_around`] would leave it out.
    struct Reaching {
        animations: Vec<a2d_core::AnimationInfo>,
        at: f32,
        poses: u32,
        follows: bool,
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
            // Compact at the ends, taller in the middle.
            let reach = if (self.at - 0.5).abs() < 0.01 { 14.0 } else { 10.0 };
            let mut b = Aabb::EMPTY;
            b.extend(Vec2::new(-5.0, 0.0));
            b.extend(Vec2::new(5.0, reach));
            b
        }
        fn bounds_follow_pose(&self) -> bool {
            self.follows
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
            self.poses += 1;
            Ok(())
        }
    }

    fn reaching() -> Reaching {
        Reaching {
            animations: vec![a2d_core::AnimationInfo { name: "Stand".into(), duration: 1.0, then: None }],
            at: 0.0,
            poses: 0,
            follows: true,
        }
    }

    #[test]
    fn a_model_whose_bounds_never_change_is_not_posed_over_and_over() {
        let mut model = Reaching { follows: false, at: 0.3, ..reaching() };
        assert_eq!(frame_of(&mut model).max.y, 10.0);
        assert!(model.poses <= 2, "posed {} times", model.poses);
        assert_eq!(model.at, 0.0, "it still opens on the start of its animation");
    }

    #[test]
    fn the_frame_covers_the_whole_opening_animation() {
        // Fitting whatever pose happens to be current rescales the character
        // every time an animation reaches further than the last. Sampling the
        // opening animation once gives a frame that already contains it.
        let mut model = reaching();
        let framing = frame_of(&mut model);
        assert_eq!(framing.max.y, 14.0, "the frame must contain the animation's furthest reach");
        assert_eq!(framing.min.y, 0.0);
    }

    #[test]
    fn a_short_burst_does_not_make_the_character_small() {
        let usual = Aabb::new(Vec2::new(-5.0, 0.0), Vec2::new(5.0, 10.0));
        // Just over one and a half times as large, on all four sides.
        let burst = Aabb::new(Vec2::new(-8.0, -3.0), Vec2::new(7.1, 12.1));
        let mut boxes = vec![usual; 12];
        boxes.extend([burst; 4]);
        assert_eq!(frame_around(&boxes), usual);
        // Something that shows for longer belongs to the character.
        boxes.extend([burst; 2]);
        assert_eq!(frame_around(&boxes), burst);
        // Below the limit a little less room for the character is better than a
        // cut, and each axis has its own limit.
        let low_and_wide = Aabb::new(Vec2::new(-8.0, -3.0), Vec2::new(7.1, 12.0));
        let expected = Aabb::new(Vec2::new(-5.0, -3.0), Vec2::new(5.0, 12.0));
        assert_eq!(frame_around(&[usual, usual, usual, low_and_wide]), expected);
        // Most moments showing a single point say nothing about the size.
        let point = Aabb::new(Vec2::ZERO, Vec2::ZERO);
        assert_eq!(frame_around(&[point, point, point, point, usual]), usual);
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
        assert_eq!(model.pages.iter().map(PreparedPage::label).collect::<Vec<_>>(), names);
        assert_eq!(model.missing_pages(), names[..2]);
        assert_eq!(model.shown.iter().map(Option::is_some).collect::<Vec<_>>(), [false, false, true]);
        let notes: Vec<_> = report.warnings().iter().map(ToString::to_string).collect();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].starts_with("texture page \"broken.png\" could not be decoded"), "{notes:?}");
        assert_eq!(notes[1], "texture page \"gone.png\" is missing from the package");
    }

    #[test]
    fn a_held_model_is_taken_and_any_other_is_opened() {
        let built = || loaded(scripted(vec![info("idle", None)]).0);
        let path = built().package_path;
        let opens = std::cell::Cell::new(0);
        let open = |_: &Path, _: &mut LoadReport| {
            opens.set(opens.get() + 1);
            Ok(built())
        };
        let mut kept = vec![built()];
        let mut report = LoadReport::new();
        let taken = take_or_open(&mut kept, &path, &open, &mut report).unwrap();
        assert_eq!((opens.get(), kept.len(), taken.entry().reopenable), (0, 0, false));
        let opened = take_or_open(&mut kept, &path, &open, &mut report).unwrap();
        assert_eq!((opens.get(), opened.entry().reopenable), (1, false), "only the opener knows what it read");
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

    /// A model with a page of each width, one pixel high, and one without an image.
    /// They have no smaller copies, so that one can be too large.
    fn paged(widths: &[u32]) -> LoadedModel {
        let sampler = SamplerConfig { min_filter: a2d_core::ir::atlas::TextureFilter::Nearest, ..Default::default() };
        let pages = widths
            .iter()
            .map(|w| Some(Rgba8Image::solid(*w, 1, [255; 4])))
            .chain([None])
            .map(|image| ("page".to_string(), image, false, sampler));
        LoadedModel::from_parts(Path::new("m"), Box::new(recorder()), pages.collect(), &mut LoadReport::new())
    }

    fn headless() -> Option<GpuContext> {
        match GpuContext::headless() {
            Ok(gpu) => Some(gpu),
            Err(e) if std::env::var("A2D_REQUIRE_GPU").is_ok() => panic!("no GPU adapter: {e}"),
            Err(_) => None,
        }
    }

    #[test]
    fn smaller_pages_hold_for_the_character_on_show_and_for_later_ones() {
        let Some(gpu) = headless() else { return };
        let model = || {
            let pages = vec![("page".to_string(), Some(Rgba8Image::solid(17, 9, [255; 4])), false, Default::default())];
            LoadedModel::from_parts(Path::new("m"), Box::new(recorder()), pages, &mut LoadReport::new())
        };
        let width = |viewer: &Viewer| viewer.renderer.textures().get(a2d_core::TextureId(0)).map(|page| page.width);
        let mut viewer = Viewer::new(gpu, model()).unwrap();
        assert_eq!(width(&viewer), Some(17));
        viewer.limit_pages(4);
        assert_eq!(width(&viewer), Some(4));
        show(&mut viewer, &mut model()).unwrap();
        assert_eq!(width(&viewer), Some(4));
    }

    fn show(viewer: &mut Viewer, model: &mut LoadedModel) -> Result<(), ViewerError> {
        let mut upload = viewer.begin_upload(model)?;
        while !viewer.go_on_uploading(model, &mut upload) {}
        viewer.show(model, upload)
    }

    #[test]
    fn a_model_that_fails_to_upload_leaves_the_one_on_show() {
        let Some(gpu) = headless() else { return };
        let too_wide = gpu.device.limits().max_texture_dimension_2d + 1;
        let mut viewer = Viewer::new(gpu, paged(&[1])).unwrap();
        let textures = viewer.renderer.textures_mut().len();
        let next = paged(&[1, 1, too_wide]);
        assert!(viewer.begin_upload(&next).is_err());
        assert_eq!(viewer.renderer.textures_mut().len(), textures);
        assert_eq!(viewer.active().page_count(), 2);
        assert_eq!(next.page_count(), 4);
    }

    #[test]
    fn only_a_model_that_cannot_be_read_again_holds_its_pixels_after_upload() {
        let Some(gpu) = headless() else { return };
        let mut kept = paged(&[2]);
        let mut viewer = Viewer::new(gpu, paged(&[2]).reopenable()).unwrap();
        show(&mut viewer, &mut kept).unwrap();
        assert_eq!(viewer.active().missing_pages().len(), 1);
        let mut first = kept;
        assert!(show(&mut viewer, &mut first).is_err(), "its pixels are gone");
        // The kept one still has them after another takes its place.
        let mut next = paged(&[2]).reopenable();
        show(&mut viewer, &mut next).unwrap();
        assert!(!next.reopenable);
        show(&mut viewer, &mut next).unwrap();
    }

    #[test]
    fn the_pointer_is_on_the_character_only_where_it_was_last_drawn() {
        let Some(gpu) = headless() else { return };
        let (model, log) = emotions();
        let target = a2d_render::OffscreenTarget::new(&gpu, 100, 100).unwrap();
        let viewport = Viewport::new(100, 100);
        // A pixel is a unit here, and the character covers 10 by 10 of them from the middle on.
        let camera = Camera::new(Vec2::ZERO, 1.0);
        let mut viewer = Viewer::new(gpu, resting(model, &log, false, None, true)).unwrap();
        let on = |viewer: &Viewer, x: f32, y: f32| viewer.is_on_character(&camera, viewport, Vec2::new(x, y));
        assert!(!on(&viewer, 55.0, 45.0), "nothing drawn yet");
        viewer.render(target.view(), target.format(), viewport, camera, false).unwrap();
        assert!(on(&viewer, 55.0, 45.0));
        assert!(!on(&viewer, 45.0, 45.0));
        log.lock().unwrap().body = false;
        assert!(on(&viewer, 55.0, 45.0), "still on the screen");
        viewer.render(target.view(), target.format(), viewport, camera, false).unwrap();
        assert!(!on(&viewer, 55.0, 45.0));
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
    fn resting(model: Scripted, log: &Arc<Mutex<Log>>, areas: bool, hit: Option<&str>, body: bool) -> LoadedModel {
        {
            let mut l = log.lock().unwrap();
            l.areas = areas;
            l.hit = hit.map(str::to_string);
            l.body = body;
        }
        let mut lm = loaded(model);
        lm.play("idle", MIX).unwrap();
        log.lock().unwrap().played.clear();
        lm
    }

    /// The model reports `name` after its next update, as a takeover would.
    fn take_over(lm: &mut LoadedModel, log: &Arc<Mutex<Log>>, name: &str) {
        log.lock().unwrap().next = Some(name.to_string());
        lm.update(FRAME, false).unwrap();
    }

    /// `touch_1` leads from `idle` to `idle1`, `touch_2` back; nothing leads out of `idle2`.
    fn rooms() -> (Scripted, Arc<Mutex<Log>>) {
        let way = |name: &str, from: &str, to: &str| {
            let mut info = info(name, Some((to, 2.0, 0.25)));
            info.then.as_mut().unwrap().starts_in = Some(from.into());
            info
        };
        scripted(vec![
            info("idle", None),
            info("idle1", None),
            info("idle2", None),
            way("touch_1", "idle", "idle1"),
            way("touch_2", "idle1", "idle"),
            way("touch_3", "idle1", "idle2"),
        ])
    }

    /// Updates past the idle interval and starts what is due, as the host does.
    fn vary(m: &mut LoadedModel) -> Option<String> {
        m.idle.interval = (0.5, 0.5);
        m.idle.reset();
        let due = (0..60).find_map(|_| m.update(Duration::from_millis(10), false).unwrap())?;
        m.start_idle_variation(&due, Some("idle"), MIX).unwrap();
        Some(due)
    }

    #[test]
    fn a_click_leads_on_to_the_next_resting_animation_and_the_idle_timer_leads_home() {
        let (model, log) = rooms();
        let mut m = resting(model, &log, false, None, true);
        assert_eq!(m.react(Vec2::new(5.0, 5.0), MIX, false).unwrap().as_deref(), Some("touch_1"));
        assert_eq!(m.react(Vec2::new(5.0, 5.0), MIX, false).unwrap(), None, "still on its way");
        take_over(&mut m, &log, "idle1");
        // No `touch_1` from here: only what starts in `idle1` fits. The timer leads home.
        assert_eq!(vary(&mut m).as_deref(), Some("touch_2"));
        assert_eq!(m.react(Vec2::new(5.0, 5.0), MIX, false).unwrap(), None, "still on its way");
        take_over(&mut m, &log, "idle");
        let played: Vec<_> =
            log.lock().unwrap().played.iter().map(|(n, o)| (n.clone(), o.looping, o.queued, o.handover_at)).collect();
        let end = Some(Duration::from_secs(2));
        assert_eq!(
            played,
            [
                ("touch_1".to_string(), false, false, None),
                ("idle1".to_string(), true, true, end),
                ("touch_2".to_string(), false, false, None),
                ("idle".to_string(), true, true, end),
            ]
        );
        assert!(m.react(Vec2::new(5.0, 5.0), MIX, false).unwrap().is_some(), "home again");
    }

    #[test]
    fn a_resting_animation_nothing_leads_out_of_crossfades_home_but_a_picked_one_stays() {
        let (model, log) = rooms();
        let mut m = resting(model, &log, false, None, true);
        m.start_idle_variation("touch_1", Some("idle"), MIX).unwrap();
        take_over(&mut m, &log, "idle1");
        m.start_idle_variation("touch_3", Some("idle"), MIX).unwrap();
        take_over(&mut m, &log, "idle2");
        assert_eq!(vary(&mut m).as_deref(), Some("idle"));
        assert_eq!(log.lock().unwrap().played.last().unwrap(), &("idle".into(), PlayOptions::looping().with_mix(MIX)));
        assert_eq!(vary(&mut m).as_deref(), Some("touch_1"), "home, so it goes out again");
        m.play("idle2", MIX).unwrap();
        assert_eq!(vary(&mut m), None, "the user's own pick");
        m.play("touch_1", MIX).unwrap();
        assert_eq!(m.react(Vec2::new(5.0, 5.0), MIX, false).unwrap(), None, "still on its way");
    }

    #[test]
    fn a_reaction_that_starts_in_another_resting_animation_comes_back_to_the_pick() {
        let mut touch = info("touch_head", Some(("idle", 2.0, 0.25)));
        touch.then.as_mut().unwrap().starts_in = Some("idle".into());
        let (model, log) = scripted(vec![info("idle", None), info("idle1", None), info("login", None), touch]);
        let mut m = resting(model, &log, false, None, true);
        m.play("login", MIX).unwrap();
        assert_eq!(m.react(Vec2::new(5.0, 5.0), MIX, false).unwrap().as_deref(), Some("touch_head"));
        // At the touch motion's own time and with its crossfade, whichever way it goes.
        let back = PlayOptions::looping().with_mix(Duration::from_millis(250)).queued();
        assert_eq!(
            log.lock().unwrap().played.last().unwrap(),
            &("login".into(), back.with_handover_at(Duration::from_secs(2)))
        );
        take_over(&mut m, &log, "login");
        assert!(m.react(Vec2::new(5.0, 5.0), MIX, false).unwrap().is_some(), "at rest again");
        // The idle timer may give it too, by its name, where nothing leads anywhere.
        take_over(&mut m, &log, "login");
        m.start_idle_variation("touch_head", Some("login"), MIX).unwrap();
        assert_eq!(log.lock().unwrap().played.last().unwrap().0, "login");
    }

    #[test]
    fn a_reaction_that_hands_on_elsewhere_without_a_start_comes_back_to_rest() {
        let (model, log) = scripted(vec![info("idle", None), info("nap", None), info("yawn", Some(("nap", 1.0, 0.2)))]);
        let mut m = resting(model, &log, false, None, true);
        assert_eq!(m.react(Vec2::new(5.0, 5.0), MIX, false).unwrap().as_deref(), Some("yawn"));
        assert_eq!(log.lock().unwrap().played.last().unwrap().0, "idle");
    }

    fn tappable() -> (Scripted, Arc<Mutex<Log>>) {
        scripted(vec![info("idle", None), info("tap_a", None), info("tap_b", None), info("tap_c", None)])
    }

    #[test]
    fn a_character_does_something_by_itself_in_the_models_own_default_only() {
        // By its name `stand` would be the default, but the model says otherwise.
        let (mut model, log) = scripted(["stand", "rest", "tap_a", "tap_b"].map(|n| info(n, None)).into());
        model.default = Some("rest".into());
        let mut lm = loaded(model).with_reaction_seed(7);
        log.lock().unwrap().body = true;
        for pick in ["stand", "tap_a"] {
            lm.play(pick, MIX).unwrap();
            assert_eq!(vary(&mut lm), None, "{pick} is the user's own pick");
        }
        lm.play("rest", MIX).unwrap();
        for _ in 0..6 {
            lm.last_reaction = None;
            let own = vary(&mut lm).unwrap();
            assert!(own.starts_with("tap"), "{own}");
            let back = PlayOptions::looping().with_mix(MIX).queued();
            assert_eq!(log.lock().unwrap().played.last().unwrap(), &("rest".into(), back));
            assert_ne!(lm.react(INSIDE, MIX, false).unwrap(), Some(own), "a click does not start it over");
            take_over(&mut lm, &log, "rest");
        }
    }

    #[test]
    fn a_model_with_hit_areas_reacts_only_when_a_click_hits_one() {
        let (model, log) = emotions();
        let mut lm = resting(model, &log, true, None, true);
        // On the body but on no hit area: no reaction, but the idle timer runs out.
        lm.update(FRAME, false).unwrap();
        assert_eq!(lm.react(OUTSIDE, MIX, false).unwrap(), None);
        assert_eq!(lm.update(FRAME, false).unwrap(), None, "beside the character");
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert!(log.lock().unwrap().played.is_empty());
        let due = lm.update(FRAME, false).unwrap().expect("a variation at once");
        lm.start_idle_variation(&due, Some("idle"), MIX).unwrap();
        // Not once more when it is over.
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert_eq!(lm.update(FRAME, false).unwrap(), None);
        log.lock().unwrap().next = Some("idle".into());
        assert_eq!(lm.update(FRAME, false).unwrap(), None, "back at rest");
        assert_eq!(lm.update(FRAME, false).unwrap(), None);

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
        assert!(log.lock().unwrap().played.is_empty(), "off the character nothing starts");
        assert!(lm.react(INSIDE, MIX, false).unwrap().is_some());
        assert!(!log.lock().unwrap().played.is_empty());
    }

    #[test]
    fn no_candidates_means_nothing_happens() {
        let (model, log) = scripted(vec![info("idle", None), info("idle_b", None)]);
        let mut lm = resting(model, &log, false, None, true);
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert!(log.lock().unwrap().played.is_empty());
        assert!(!lm.follow.reacting);
    }

    #[test]
    fn a_click_during_a_reaction_is_ignored() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        assert!(lm.react(INSIDE, MIX, false).unwrap().is_some());
        let started = log.lock().unwrap().played.len();
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        // Still ignored while the reaction is on screen and updates go by.
        lm.update(FRAME, false).unwrap();
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert_eq!(log.lock().unwrap().played.len(), started);
    }

    #[test]
    fn a_click_during_a_picked_one_shot_reacts_and_leaves_the_pick_alone() {
        let (model, log) = emotions();
        let mut lm = resting(model, &log, false, None, true).with_reaction_seed(7);
        // The user picked an emotion: it is still playing its pass.
        lm.play("smile", MIX).unwrap();
        log.lock().unwrap().played.clear();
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
        log.lock().unwrap().played.clear();

        assert_eq!(lm.react(INSIDE, MIX, false).unwrap().as_deref(), Some("tap"));
        let played = log.lock().unwrap().played.clone();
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
        log.lock().unwrap().played.clear();
        assert_eq!(lm.react(INSIDE, MIX, false).unwrap(), None);
        assert!(log.lock().unwrap().played.is_empty(), "the cycle is not replaced");
        assert!(!lm.follow.reacting);
        // Picking something that settles makes clicks work again.
        lm.play("idle", MIX).unwrap();
        assert!(lm.react(INSIDE, MIX, false).unwrap().is_some());
    }

    #[test]
    fn the_idle_timer_leaves_a_cycle_through_the_default_alone() {
        let (mut model, log) = scripted(vec![
            info("idle", Some(("fidget", 1.0, 0.1))),
            info("fidget", Some(("idle", 1.0, 0.1))),
            info("tap", None),
        ]);
        model.default = Some("idle".into());
        assert_eq!(vary(&mut resting(model, &log, false, None, true)), None);
    }

    #[test]
    fn a_click_while_paused_does_nothing() {
        let (model, log) = tappable();
        let mut lm = resting(model, &log, false, None, true);
        assert_eq!(lm.react(INSIDE, MIX, true).unwrap(), None);
        assert!(log.lock().unwrap().played.is_empty());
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
        log.lock().unwrap().fail = Some("tap".into());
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
            let played = log.lock().unwrap().played.clone();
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
        let played = log.lock().unwrap().played.clone();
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
        let played = log.lock().unwrap().played.clone();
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

    /// Three skins: a tall one, a wide one, and one that shows nothing and has a
    /// box far out. Posing it stops what plays, as in the real models.
    struct Dressed {
        skins: Vec<a2d_core::ExpressionInfo>,
        animations: Vec<a2d_core::AnimationInfo>,
        skin: String,
        played: Arc<Mutex<Vec<(String, Duration)>>>,
    }

    impl AnimatedModel for Dressed {
        fn update(&mut self, _dt: Duration) -> Result<(), a2d_core::RuntimeError> {
            Ok(())
        }
        fn emit(&self, out: &mut RenderList) {
            if self.skin != "bare" {
                out.push_mesh(a2d_core::RenderMesh { color: Rgba::WHITE, ..Default::default() });
            }
        }
        fn play_animation(&mut self, n: &str, o: PlayOptions) -> Result<(), a2d_core::RuntimeError> {
            self.played.lock().unwrap().push((n.to_string(), o.mix_duration));
            Ok(())
        }
        fn stop_animation(&mut self, _n: &str) {}
        fn set_expression(&mut self, n: &str) -> Result<(), a2d_core::RuntimeError> {
            self.skin = n.to_string();
            Ok(())
        }
        fn current_expression(&self) -> Option<&str> {
            Some(&self.skin)
        }
        fn animations(&self) -> &[a2d_core::AnimationInfo] {
            &self.animations
        }
        fn expressions(&self) -> &[a2d_core::ExpressionInfo] {
            &self.skins
        }
        fn bounds(&self) -> Aabb {
            let far = [("tall", (10.0, 50.0)), ("wide", (40.0, 10.0)), ("bare", (900.0, 900.0))];
            let (right, top) = far.iter().find(|s| s.0 == self.skin).unwrap().1;
            Aabb::new(Vec2::ZERO, Vec2::new(right, top))
        }
        fn hit_test(&self, _x: f32, _y: f32) -> Option<a2d_core::HitAreaId> {
            None
        }
        fn dispose(&mut self) {}
        fn display_name(&self) -> &str {
            "dressed"
        }
        fn pose_at(&mut self, _animation: &str, _time: f32) -> Result<(), a2d_core::RuntimeError> {
            self.played.lock().unwrap().clear();
            Ok(())
        }
    }

    type Played = Arc<Mutex<Vec<(String, Duration)>>>;

    fn dressed(animations: &[&str], skin: &str) -> (LoadedModel, Played) {
        let played = Played::default();
        let model = Dressed {
            skins: ["tall", "wide", "bare"].map(|n| a2d_core::ExpressionInfo { name: n.into() }).to_vec(),
            animations: animations.iter().map(|n| info(n, None)).collect(),
            skin: skin.into(),
            played: played.clone(),
        };
        let lm = LoadedModel::from_parts(Path::new("m"), Box::new(model), Vec::new(), &mut LoadReport::new());
        (lm, played)
    }

    #[test]
    fn a_start_puts_on_the_picked_skin_and_plays_the_picked_animation() {
        let (mut lm, played) = dressed(&["idle", "wave"], "tall");
        let mut state = ViewerState::from_config(&crate::config::Config::default(), vec![lm.entry()]);
        state.select_animation(1);
        state.select_skin(1);
        lm.start(&state).unwrap();
        assert_eq!(lm.model.current_expression(), Some("wide"));
        assert_eq!(*played.lock().unwrap(), [("wave".to_string(), Duration::ZERO)]);
        let entry = lm.entry();
        assert_eq!(
            (entry.skins, entry.start_skin.as_deref()),
            (vec!["tall".into(), "wide".into(), "bare".into()], Some("tall"))
        );
        lm.start_skin = None;
        assert!(lm.entry().skins.is_empty(), "no choice where the model cannot tell which is on");
    }

    #[test]
    fn a_model_is_framed_for_every_skin_and_keeps_playing_in_another() {
        for animations in [&["idle"][..], &[]] {
            for first in ["tall", "bare"] {
                let (mut lm, played) = dressed(animations, first);
                assert_eq!(lm.model.current_expression(), Some(first), "it opens in the skin it came in");
                lm.model.play_animation("wave", PlayOptions::default()).unwrap();
                for skin in ["wide", "tall", "bare"] {
                    assert_eq!(lm.framing.max, Vec2::new(40.0, 50.0), "{animations:?} {first}, before {skin}");
                    lm.wear(skin).unwrap();
                    assert_eq!(lm.model.current_expression(), Some(skin));
                }
                assert_eq!(lm.framing.max, Vec2::new(40.0, 50.0));
                assert_eq!(played.lock().unwrap().len(), 1, "what plays goes on");
            }
        }
    }
}
