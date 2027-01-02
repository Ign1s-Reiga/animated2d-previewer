//! Viewer state: what is shown, how it is placed, and what the user is doing.
//!
//! Deliberately free of `winit` and of any GPU type. Dragging, scaling,
//! selection and click-through are where the behaviour a user actually notices
//! lives, and keeping them here means they can be tested without opening a
//! window — which on a headless machine is the difference between tested and
//! not.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use a2d_core::Vec2;

use crate::config::{Config, ModelConfig, Place, MAX_SCALE, MIN_SCALE, SPEEDS};

/// A character the viewer knows how to show.
///
/// One that is listed but has not been opened has no `animations` and no
/// `default_animation`: at most its package's manifest has been read.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelEntry {
    pub package: PathBuf,
    pub display_name: String,
    /// Animation names, in the order the selector cycles through them.
    pub animations: Vec<String>,
    /// The animation the model opens on, when it names one. Selected on a
    /// fresh start and on a model switch; absent or unlisted means the first.
    pub default_animation: Option<String>,
    /// Skin names, in the order the selector lists them.
    pub skins: Vec<String>,
    /// The skin the model opens in.
    pub start_skin: Option<String>,
    /// Whether the host can open `package` again from its path alone, so that the
    /// next start can list it.
    ///
    /// False for a model the host made with more than that (an importer the user
    /// chose, say), and until it has been opened for what was dropped on the
    /// window.
    pub reopenable: bool,
    /// Whether the last try to open it, or a window opened for it, failed.
    pub failed: bool,
}

impl ModelEntry {
    /// One that has not been opened. What is `reopenable` can be told only of
    /// what was opened before.
    pub(crate) fn unopened(package: PathBuf, display_name: String, reopenable: bool) -> ModelEntry {
        ModelEntry {
            package,
            display_name,
            animations: Vec::new(),
            default_animation: None,
            skins: Vec::new(),
            start_skin: None,
            reopenable,
            failed: false,
        }
    }

    /// What the tray menu calls it. One that failed can still be picked.
    pub fn label(&self) -> String {
        match self.failed {
            true => format!("{} (could not be opened)", self.display_name),
            false => self.display_name.clone(),
        }
    }
}

/// A drag in progress.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drag {
    /// Cursor position within the window when the press began, in physical
    /// pixels. The window moves so that the cursor stays over this same point.
    grab: Vec2,
    /// How far the cursor must travel from `grab` before the press is a drag
    /// and not a click, in physical pixels.
    slop: f32,
    /// Whether the cursor has travelled past `slop`. Once it has, the press is
    /// a drag for good: coming back inside the slop does not make it a click.
    /// True from the start for a press that can only drag.
    moved: bool,
}

/// How far a press may wander and still be a click, in logical pixels.
pub const CLICK_SLOP: f32 = 4.0;

/// What the viewer should do next, decided by the state and carried out by the
/// platform layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    /// Move the window's outer position by this delta, in physical pixels.
    MoveWindow(Vec2),
    /// Nothing to do.
    None,
}

/// The mutable state of the viewer.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewerState {
    models: Vec<ModelEntry>,
    /// Those taken off the list, by index. They stay in `models`, so that every
    /// index held elsewhere remains right.
    removed: BTreeSet<usize>,
    active: usize,
    /// The model the config had active did not load, so another stands in for
    /// it until the user picks one.
    stand_in: bool,
    /// Each model's own settings by index, apart from the live fields below,
    /// which are the active model's. No key means the defaults.
    settings: BTreeMap<usize, ModelConfig>,
    animation: usize,
    skin: usize,
    /// The animation actually showing when it is not the pick: an emotion that
    /// has handed back to the default. `None` while the pick is what shows.
    shown: Option<usize>,
    paused: bool,
    scale: f32,
    offset: Vec2,
    flip_x: bool,
    always_on_top: bool,
    click_through: bool,
    follow_cursor: bool,
    half_rate: bool,
    speed: f32,
    drag: Option<Drag>,
    /// Where the active model's window last stood before this one showed it.
    place: Option<Place>,
    /// Where this window stands. `None` while that is not known.
    window: Option<Place>,
    /// The config this was built from, with what this run has saved since, to
    /// tell what has changed.
    start: Config,
}

impl Default for ViewerState {
    fn default() -> Self {
        ViewerState {
            models: Vec::new(),
            removed: BTreeSet::new(),
            active: 0,
            stand_in: false,
            settings: BTreeMap::new(),
            animation: 0,
            skin: 0,
            shown: None,
            paused: false,
            scale: 1.0,
            offset: Vec2::ZERO,
            flip_x: false,
            always_on_top: true,
            click_through: false,
            follow_cursor: false,
            half_rate: false,
            speed: 1.0,
            drag: None,
            place: None,
            window: None,
            start: Config::default(),
        }
    }
}

/// Overwrites `saved` with `now` if that is not what it was `before`.
fn keep<T: PartialEq>(saved: &mut T, before: T, now: T) {
    if now != before {
        *saved = now;
    }
}

impl ViewerState {
    /// Builds from a config plus the models that were actually loadable.
    ///
    /// `models` is what could be listed, not what the config listed: a package
    /// that has been deleted since last run should not leave a selector entry that
    /// cannot be selected.
    pub fn from_config(config: &Config, models: Vec<ModelEntry>) -> ViewerState {
        ViewerState::from_config_preferring(config, models, None)
    }

    /// As [`from_config`](ViewerState::from_config), but a model the caller
    /// named (on the command line, say) becomes the active one in preference
    /// to whichever the config remembered. Every model keeps its own remembered
    /// settings. A `preferred` that is not among `models` is ignored.
    pub fn from_config_preferring(
        config: &Config,
        models: Vec<ModelEntry>,
        preferred: Option<&std::path::Path>,
    ) -> ViewerState {
        let mut state = ViewerState {
            always_on_top: config.window.always_on_top,
            click_through: config.window.click_through,
            follow_cursor: config.window.follow_cursor,
            half_rate: config.window.half_rate,
            speed: config.window.speed,
            models,
            start: config.clone(),
            ..ViewerState::default()
        };

        // Re-find the active package by path, since the loadable set may be a
        // subset of what the config listed and indices would not line up.
        let wanted = preferred
            .filter(|p| state.models.iter().any(|m| m.package == *p))
            .map(std::path::Path::to_path_buf)
            .or_else(|| config.active_model().map(|m| m.package.clone()));
        if let Some(wanted) = wanted {
            match state.models.iter().position(|m| m.package == wanted) {
                Some(at) => state.active = at,
                None => state.stand_in = true,
            }
        }
        state.settings = state
            .models
            .iter()
            .enumerate()
            .filter_map(|(i, m)| Some((i, config.models.iter().find(|c| c.package == m.package)?.clone())))
            .collect();
        state.apply_settings();
        state
    }

    /// Has no effect on the active model, which can be seen to be open.
    pub(crate) fn set_failed(&mut self, index: usize, failed: bool) {
        if let Some(model) = self.models.get_mut(index) {
            model.failed = failed && index != self.active;
        }
    }

    /// The index of a model in the list, which it joins at the end if it is new.
    pub(crate) fn list(&mut self, entry: ModelEntry) -> usize {
        if let Some(listed) = self.models.iter().position(|m| m.package == entry.package) {
            self.removed.remove(&listed);
            return listed;
        }
        let index = self.models.len();
        if let Some(saved) = self.start.models.iter().find(|m| m.package == entry.package) {
            self.settings.insert(index, saved.clone());
        }
        self.models.push(entry);
        index
    }

    /// Takes a model off the list and forgets its settings. The active one stays.
    pub(crate) fn remove_model(&mut self, index: usize) -> bool {
        if index == self.active || index >= self.models.len() {
            return false;
        }
        self.settings.remove(&index);
        self.removed.insert(index)
    }

    /// Whether a model is still on the list.
    pub(crate) fn is_listed(&self, index: usize) -> bool {
        index < self.models.len() && !self.removed.contains(&index)
    }

    /// Replaces the active model's entry once it has been opened, which is when
    /// its animation names are known, and applies its settings again.
    pub(crate) fn set_active_entry(&mut self, entry: ModelEntry) {
        if let Some(slot) = self.models.get_mut(self.active) {
            *slot = entry;
            self.apply_settings();
        }
    }

    /// Index of the active model's default animation, or 0 when it names none
    /// or names one the list lacks.
    fn default_animation_index(&self) -> usize {
        self.active_model()
            .and_then(|m| {
                let name = m.default_animation.as_deref()?;
                m.animations.iter().position(|a| a == name)
            })
            .unwrap_or(0)
    }

    /// Where `name` is first among the active model's skins.
    fn skin_position(&self, name: &str) -> Option<usize> {
        self.active_model()?.skins.iter().position(|s| s == name)
    }

    fn start_skin_index(&self) -> usize {
        self.active_model().and_then(|m| self.skin_position(m.start_skin.as_deref()?)).unwrap_or(0)
    }

    /// Makes the live fields the active model's own: its remembered settings,
    /// or the defaults. A remembered animation it no longer has plays the
    /// default.
    fn apply_settings(&mut self) {
        let saved = self.settings.get(&self.active);
        let remembered = saved
            .and_then(|c| c.animation.as_ref())
            .and_then(|name| self.active_model()?.animations.iter().position(|a| a == name));
        let skin = saved.and_then(|c| self.skin_position(c.skin.as_deref()?));
        self.scale = saved.map_or(1.0, |c| c.scale.clamp(MIN_SCALE, MAX_SCALE));
        self.offset = saved.map_or(Vec2::ZERO, |c| Vec2::new(c.offset.0, c.offset.1));
        self.flip_x = saved.is_some_and(|c| c.flip_x);
        self.place = saved.and_then(|c| c.place);
        self.animation = remembered.unwrap_or_else(|| self.default_animation_index());
        self.skin = skin.unwrap_or_else(|| self.start_skin_index());
        self.shown = None;
    }

    /// The live fields as the active model's settings.
    fn snapshot(&self) -> Option<ModelConfig> {
        Some(ModelConfig {
            package: self.active_model()?.package.clone(),
            // Only a choice that differs from the default is remembered, so
            // later improvements to a model's default still reach it.
            animation: self
                .animation_name()
                .filter(|_| self.animation != self.default_animation_index())
                .map(str::to_string),
            skin: self.skin_name().filter(|_| self.skin != self.start_skin_index()).map(str::to_string),
            scale: self.scale,
            offset: (self.offset.x, self.offset.y),
            flip_x: self.flip_x,
            place: self.place,
        })
    }

    /// Hands this to `write` if there is something new to save, or `always`.
    /// Unless that fails, only later changes are new from here on, also one back
    /// to what was set before.
    pub fn save(&mut self, always: bool, write: impl FnOnce(&ViewerState) -> bool) {
        let mut own = self.start.clone();
        self.write_into(&mut own);
        if (always || own != self.start) && write(self) {
            self.start = own;
        }
    }

    /// Folds what changed since the last save into a config for saving, which
    /// may hold what another viewer saved in the meantime.
    ///
    /// A reopenable model the config lacks is added, changed or not, but one that
    /// another viewer took off the list only if it is on show here. Entries for
    /// models that did not load are left as they are. `config.active` moves only
    /// when the active model can be remembered and is not standing in for one
    /// that did not load, which may be back next time.
    pub fn write_into(&self, config: &mut Config) {
        let (start, window) = (&self.start.window, &mut config.window);
        keep(&mut window.always_on_top, start.always_on_top, self.always_on_top);
        keep(&mut window.click_through, start.click_through, self.click_through);
        keep(&mut window.follow_cursor, start.follow_cursor, self.follow_cursor);
        keep(&mut window.half_rate, start.half_rate, self.half_rate);
        keep(&mut window.speed, start.speed, self.speed);
        let saved_before = |package: &Path| self.start.models.iter().find(|m| m.package == package);
        for model in self.removed.iter().filter_map(|i| self.models.get(*i)) {
            if saved_before(&model.package).is_some() && !config.removed.contains(&model.package) {
                config.forget_models(|package| package == model.package);
                config.removed.push(model.package.clone());
            }
        }
        let mut active = config.active;
        // The active model goes last: a package listed under two spellings is
        // loaded twice, and what the user just set must win.
        for i in (0..self.models.len()).filter(|i| *i != self.active && self.is_listed(*i)).chain([self.active]) {
            let Some(model) = self.models.get(i).filter(|m| m.reopenable) else { continue };
            let entry = if i == self.active { self.snapshot() } else { self.settings.get(&i).cloned() };
            let entry = entry.unwrap_or_else(|| ModelConfig::new(&model.package));
            let before = saved_before(&model.package);
            if i != self.active && before.is_some() && config.removed.contains(&model.package) {
                continue;
            }
            let known = config.models.len();
            let at = config.add_or_select(&model.package);
            let saved = &mut config.models[at];
            if at == known {
                *saved = entry;
            } else {
                let before = before.cloned().unwrap_or_else(|| ModelConfig::new(&model.package));
                // By name, so that a field added later cannot be left out.
                let ModelConfig { package: _, animation, skin, scale, offset, flip_x, place } = entry;
                keep(&mut saved.animation, before.animation, animation);
                keep(&mut saved.skin, before.skin, skin);
                keep(&mut saved.scale, before.scale, scale);
                keep(&mut saved.offset, before.offset, offset);
                keep(&mut saved.flip_x, before.flip_x, flip_x);
                // The window's place, saved while this model was on show, is
                // taken back, but not one that another viewer saved since.
                if i != self.active && saved.place == before.place {
                    saved.place = place;
                }
            }
            if i == self.active {
                saved.place = self.window.or(saved.place);
                if !self.stand_in {
                    active = at;
                }
            }
        }
        config.active = active;
    }

    pub fn models(&self) -> &[ModelEntry] {
        &self.models
    }

    /// Whether the active model is shown only because the remembered one did not
    /// load.
    pub fn is_stand_in(&self) -> bool {
        self.stand_in
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn active_model(&self) -> Option<&ModelEntry> {
        self.models.get(self.active)
    }

    /// What the window and the tray icon are called, so that two viewers can be
    /// told apart.
    pub fn title(&self) -> String {
        // Windows shows at most 127 UTF-16 units of a tray tooltip, and a NUL
        // would end the text there and panic in winit on X11.
        let name = self.active_model().map_or("", |m| &m.display_name);
        let name: String = name.chars().filter(|c| !c.is_control()).take(50).collect();
        if name.is_empty() {
            "animated2d".to_string()
        } else {
            format!("{name} - animated2d")
        }
    }

    pub fn animation_index(&self) -> usize {
        self.animation
    }

    pub fn animation_name(&self) -> Option<&str> {
        self.active_model()?.animations.get(self.animation).map(String::as_str)
    }

    pub fn skin_index(&self) -> usize {
        self.skin
    }

    pub fn skin_name(&self) -> Option<&str> {
        self.active_model()?.skins.get(self.skin).map(String::as_str)
    }

    /// Index of the animation actually showing: the pick, until a handover moves it.
    pub fn shown_index(&self) -> usize {
        self.shown.unwrap_or(self.animation)
    }

    /// Name of the animation actually showing.
    pub fn shown_name(&self) -> Option<&str> {
        self.active_model()?.animations.get(self.shown_index()).map(String::as_str)
    }

    /// Records what the model reports it is showing. Returns whether that
    /// changed what [`ViewerState::shown_index`] says, so the tray can follow.
    ///
    /// Called every frame, so the common case -- nothing changed -- compares
    /// strings and allocates nothing. Not a user choice: it does not move the
    /// pick, which is what Tab continues from and what is remembered.
    pub fn note_shown(&mut self, name: Option<&str>) -> bool {
        let Some(name) = name else { return false };
        if self.shown_name() == Some(name) {
            return false;
        }
        let Some(at) = self.active_model().and_then(|m| m.animations.iter().position(|a| a == name)) else {
            return false;
        };
        self.shown = (at != self.animation).then_some(at);
        true
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn offset(&self) -> Vec2 {
        self.offset
    }

    pub fn flip_x(&self) -> bool {
        self.flip_x
    }

    pub fn always_on_top(&self) -> bool {
        self.always_on_top
    }

    pub fn click_through(&self) -> bool {
        self.click_through
    }

    /// Whether the character should look toward the mouse pointer.
    pub fn follow_cursor(&self) -> bool {
        self.follow_cursor
    }

    /// Whether to draw on every second display refresh only.
    pub fn half_rate(&self) -> bool {
        self.half_rate
    }

    /// How fast the character moves, 1 being the speed it was made for.
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Where a viewer that closed on the active model last stood. `None` when
    /// none has.
    pub fn place(&self) -> Option<Place> {
        self.place
    }

    /// Records where the window stands, for the active model. Asked for only
    /// before saving, so passing through a model leaves its place alone.
    pub fn set_window(&mut self, place: Option<Place>) {
        self.window = place;
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    // ------------------------------------------------------------ selection

    /// Selects a model by index. Out-of-range indices are ignored.
    pub fn select_model(&mut self, index: usize) -> bool {
        if index >= self.models.len() || index == self.active {
            return false;
        }
        if let Some(current) = self.snapshot() {
            self.settings.insert(self.active, current);
        }
        self.active = index;
        self.removed.remove(&index); // what is on show is on the list
        self.stand_in = false;
        self.apply_settings();
        true
    }

    /// The listed models beside `index`, in the order the next-model key goes from
    /// there.
    pub(crate) fn others(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        let count = self.models.len();
        (1..count).map(move |step| (index + step) % count).filter(|other| self.is_listed(*other))
    }

    /// Picks a skin by index. Of skins with one name it is the first, which is
    /// the one a model puts on by that name.
    pub fn select_skin(&mut self, index: usize) -> bool {
        let name = self.active_model().and_then(|m| m.skins.get(index));
        let Some(first) = name.and_then(|name| self.skin_position(name)).filter(|first| *first != self.skin) else {
            return false;
        };
        self.skin = first;
        true
    }

    pub fn select_animation(&mut self, index: usize) -> bool {
        let count = self.active_model().map_or(0, |m| m.animations.len());
        // Picking what is already picked does nothing, unless it has since handed
        // back to something else: then it is a request to play it again.
        if index >= count || (index == self.animation && self.shown.is_none_or(|s| s == index)) {
            return false;
        }
        self.animation = index;
        self.shown = None;
        true
    }

    /// Selects an animation by name. Returns false when the model has no such
    /// animation, leaving the current selection alone.
    pub fn select_animation_by_name(&mut self, name: &str) -> bool {
        let Some(at) = self.active_model().and_then(|m| m.animations.iter().position(|a| a == name)) else {
            return false;
        };
        self.animation = at;
        self.shown = None;
        true
    }

    pub fn next_animation(&mut self) -> bool {
        let count = self.active_model().map_or(0, |m| m.animations.len());
        if count < 2 {
            return false;
        }
        self.select_animation((self.animation + 1) % count)
    }

    // ------------------------------------------------------------ playback

    pub fn toggle_pause(&mut self) -> bool {
        self.paused = !self.paused;
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    // ------------------------------------------------------------ placement

    /// Sets the scale, clamped into the usable range.
    pub fn set_scale(&mut self, scale: f32) {
        if scale.is_finite() {
            self.scale = scale.clamp(MIN_SCALE, MAX_SCALE);
        }
    }

    /// Multiplies the scale, as a scroll wheel would.
    pub fn zoom_by(&mut self, factor: f32) {
        if factor.is_finite() && factor > 0.0 {
            self.set_scale(self.scale * factor);
        }
    }

    pub fn set_offset(&mut self, offset: Vec2) {
        if offset.is_finite() {
            self.offset = offset;
        }
    }

    pub fn toggle_flip(&mut self) -> bool {
        self.flip_x = !self.flip_x;
        self.flip_x
    }

    pub fn toggle_follow_cursor(&mut self) -> bool {
        self.follow_cursor = !self.follow_cursor;
        self.follow_cursor
    }

    pub fn toggle_half_rate(&mut self) -> bool {
        self.half_rate = !self.half_rate;
        self.half_rate
    }

    /// Picks one of [`SPEEDS`] by index.
    pub fn select_speed(&mut self, index: usize) {
        if let Some(speed) = SPEEDS.get(index) {
            self.speed = *speed;
        }
    }

    pub fn toggle_always_on_top(&mut self) -> bool {
        self.always_on_top = !self.always_on_top;
        self.always_on_top
    }

    /// Toggles click-through.
    ///
    /// Turning it on cancels any drag in progress: once clicks pass through,
    /// no further mouse events arrive and the drag could never be ended.
    pub fn toggle_click_through(&mut self) -> bool {
        self.click_through = !self.click_through;
        if self.click_through {
            self.drag = None;
        }
        self.click_through
    }

    // ------------------------------------------------------------ dragging

    /// Arms a press at a cursor position inside the window.
    ///
    /// The press becomes a drag only once the cursor has moved more than
    /// [`CLICK_SLOP`] logical pixels (`scale_factor` converts to physical)
    /// from where it began; released before that it is a click, see
    /// [`end_press`](ViewerState::end_press).
    ///
    /// Ignored while click-through is on, since the window receives no clicks.
    /// The caller does not call this for a left press in a resize zone, which is
    /// never a click or a drag of the character.
    pub fn begin_press(&mut self, cursor: Vec2, scale_factor: f32) -> bool {
        if self.click_through || !cursor.is_finite() {
            return false;
        }
        let factor = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
        self.drag = Some(Drag { grab: cursor, slop: CLICK_SLOP * factor, moved: false });
        true
    }

    /// Arms a drag that is never a click, however short: the middle button.
    /// Refused where [`begin_press`](ViewerState::begin_press) is.
    pub fn begin_drag(&mut self, cursor: Vec2) -> bool {
        let armed = self.begin_press(cursor, 1.0);
        if let Some(drag) = self.drag.as_mut().filter(|_| armed) {
            drag.moved = true;
        }
        armed
    }

    /// Continues a press.
    ///
    /// Nothing moves until the cursor is past the slop. From then on the
    /// window moves by the cursor's displacement from where it was pressed (not
    /// from where the slop was crossed). Once the window has moved, the cursor
    /// sits back over the grab point, so the grab does not need updating --
    /// which is what keeps the character from sliding out from under the
    /// pointer, and from jumping when the slop is crossed.
    pub fn drag_to(&mut self, cursor: Vec2) -> Action {
        let Some(drag) = &mut self.drag else { return Action::None };
        if !cursor.is_finite() {
            return Action::None;
        }
        let delta = cursor - drag.grab;
        if !drag.moved {
            if delta.x.hypot(delta.y) <= drag.slop {
                return Action::None;
            }
            drag.moved = true;
        }
        if delta == Vec2::ZERO {
            return Action::None;
        }
        Action::MoveWindow(delta)
    }

    /// Ends a press. Returns where it began when it was a click: the cursor
    /// never went past the slop. `None` for a drag, and for a release with no
    /// press behind it (a resize, click-through, a press that never armed).
    pub fn end_press(&mut self) -> Option<Vec2> {
        let drag = self.drag.take()?;
        (!drag.moved).then_some(drag.grab)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WindowConfig;

    fn entry(name: &str, animations: &[&str]) -> ModelEntry {
        ModelEntry {
            package: PathBuf::from(format!("{name}.a2dpack")),
            display_name: name.to_string(),
            animations: animations.iter().map(|a| a.to_string()).collect(),
            default_animation: None,
            skins: Vec::new(),
            start_skin: None,
            reopenable: true,
            failed: false,
        }
    }

    #[test]
    fn a_dropped_model_is_listed_once_with_the_settings_it_was_left_with() {
        // Remembered, but it could not be listed at the start: its drive was away.
        let config = Config { models: vec![settled("away", "walk", 2.0)], ..Config::default() };
        let mut s = ViewerState::from_config(&config, vec![entry("hero", &["idle"])]);
        let away = ModelEntry::unopened("away.a2dpack".into(), "Away".into(), false);
        let folder = ModelEntry::unopened("models/folder".into(), "folder".into(), false);

        assert_eq!([s.list(away.clone()), s.list(folder), s.list(away)], [1, 2, 1]);
        assert_eq!(s.list(entry("hero", &[])), 0);
        assert_eq!((s.models().len(), s.active_index(), s.models()[0].animations.len()), (3, 0, 1));

        let mut saved = config.clone();
        s.write_into(&mut saved);
        assert_eq!(saved.models[0], config.models[0], "unopened, so nothing about it has changed");
        assert_eq!(
            saved.models.iter().map(|m| m.package.clone()).collect::<Vec<_>>(),
            ["away.a2dpack", "hero.a2dpack"].map(PathBuf::from)
        );

        s.select_model(1);
        assert_eq!(s.scale(), 2.0);
        s.set_active_entry(ModelEntry { package: "away.a2dpack".into(), ..entry("Away", &["idle", "walk"]) });
        s.set_scale(3.0);
        s.write_into(&mut saved);
        assert_eq!((saved.models[0].scale, saved.models.len()), (3.0, 2), "opened now, and the folder is no package");
    }

    #[test]
    fn a_removed_model_leaves_the_list_and_the_config_until_it_is_opened_again() {
        let names = |config: &Config| config.models.iter().map(|m| m.display_name()).collect::<Vec<_>>().join(" ");
        let models = || ["hero", "villain", "rival"].map(|name| entry(name, &["idle", "walk"])).to_vec();
        let start = Config {
            models: ["hero", "villain", "rival"].map(|name| settled(name, "walk", 2.0)).to_vec(),
            active: 2,
            ..Config::default()
        };
        let mut s = ViewerState::from_config(&start, models());
        assert!(!s.remove_model(2), "it is on show");
        assert!(!s.remove_model(3), "there is none");
        assert!(s.remove_model(0));
        assert!(!s.remove_model(0));
        assert_eq!((s.others(2).collect::<Vec<_>>(), s.active_index()), (vec![1], 2));

        let mut file = start.clone();
        s.save(false, |s| {
            s.write_into(&mut file);
            true
        });
        assert_eq!((names(&file), file.active), ("villain rival".to_string(), 1));
        assert_eq!(file.removed, [PathBuf::from("hero.a2dpack")]);
        assert_eq!(Config::from_json(&file.to_json().unwrap()).unwrap().0.removed, file.removed);
        s.save(false, |_| unreachable!("nothing is new"));

        // Another viewer had it on show and wrote it back: that is for good.
        file.add_or_select(Path::new("hero.a2dpack"));
        s.toggle_flip();
        s.write_into(&mut file);
        assert_eq!((names(&file), file.removed.len()), ("villain rival hero".to_string(), 0));

        // Dropped on the window, then shown.
        assert_eq!(s.list(entry("hero", &[])), 0);
        assert!(s.is_listed(0));
        s.remove_model(0);
        assert!(s.select_model(0) && s.is_listed(0));
        assert_eq!(s.scale(), 1.0, "its settings are gone");
        s.write_into(&mut file);
        assert_eq!((names(&file), file.active), ("villain rival hero".to_string(), 2));
    }

    #[test]
    fn a_model_another_viewer_removed_comes_back_only_if_it_is_on_show_here() {
        let start = Config {
            models: ["hero", "villain", "rival"].map(|name| settled(name, "walk", 2.0)).to_vec(),
            ..Config::default()
        };
        let models = || ["hero", "villain", "rival", "new"].map(|name| entry(name, &["idle", "walk"])).to_vec();
        let mut other = ViewerState::from_config(&start, models()[..3].to_vec());
        other.select_model(1);
        other.remove_model(0);
        other.remove_model(2);
        let mut file = start.clone();
        other.write_into(&mut file);
        assert_eq!(file.models.len(), 1);
        let lost = Config { models: file.models.clone(), ..Config::default() };

        let left = |mut file: Config, show: usize| {
            let mut s = ViewerState::from_config(&start, models());
            s.select_model(show);
            s.write_into(&mut file);
            file.models.iter().map(|m| m.display_name()).collect::<Vec<_>>().join(" ")
        };
        let mut twice = file.clone();
        other.write_into(&mut twice);
        assert_eq!(twice, file, "removed in two viewers");
        assert_eq!(left(file.clone(), 0), "villain new hero");
        assert_eq!(left(file, 1), "villain new");
        assert_eq!(left(lost, 1), "villain hero rival new", "nobody removed those");
    }

    #[test]
    fn a_model_that_failed_says_so_until_it_is_on_show() {
        let mut s = state();
        s.set_failed(1, true);
        assert_eq!(s.models()[1].label(), "villain (could not be opened)");
        assert_eq!(s.models()[0].label(), "hero");
        s.select_model(1);
        s.set_active_entry(entry("villain", &["idle"]));
        assert_eq!(s.models()[1].label(), "villain");
        s.set_failed(1, true);
        assert_eq!(s.models()[1].label(), "villain", "it is on show");
        s.set_failed(9, true); // no such model
    }

    /// What the next-model key does when the model opens.
    fn next_model(s: &mut ViewerState) -> bool {
        let next = s.others(s.active_index()).next();
        next.is_some_and(|index| s.select_model(index))
    }

    fn state() -> ViewerState {
        ViewerState {
            models: vec![entry("hero", &["idle", "walk", "wave"]), entry("villain", &["idle", "laugh"])],
            ..ViewerState::default()
        }
    }

    fn with_default(mut e: ModelEntry, name: &str) -> ModelEntry {
        e.default_animation = Some(name.to_string());
        e
    }

    #[test]
    fn a_model_opened_on_selection_gets_its_remembered_animation_or_its_default() {
        let unopened = |name: &str| entry(name, &[]);
        let opened = |name: &str| with_default(entry(name, &["wave", "idle", "walk"]), "idle");
        let remembered = ModelConfig { animation: Some("walk".into()), ..ModelConfig::new("villain.a2dpack") };
        for (models, expected) in [(vec![remembered], "walk"), (Vec::new(), "idle")] {
            let config = Config { models, ..Config::default() };
            let entries = vec![opened("hero"), unopened("villain")];
            let mut s = ViewerState::from_config_preferring(&config, entries, Some("hero.a2dpack".as_ref()));
            assert!(s.select_model(1));
            assert_eq!(s.animation_name(), None);
            s.set_active_entry(opened("villain"));
            assert_eq!(s.animation_name(), Some(expected));
        }
    }

    #[test]
    fn the_other_models_come_in_order_and_wrap() {
        let mut s = ViewerState::default();
        assert_eq!(s.others(0).count(), 0);
        s.models = ["a", "b", "c", "d"].map(|name| entry(name, &[])).into();
        assert_eq!(s.others(1).collect::<Vec<_>>(), [2, 3, 0]);
    }

    #[test]
    fn a_fresh_start_selects_the_models_default_animation() {
        let models = vec![with_default(entry("hero", &["emote", "idle", "walk"]), "idle")];
        let s = ViewerState::from_config(&Config::default(), models);
        assert_eq!(s.animation_name(), Some("idle"));
    }

    #[test]
    fn switching_model_selects_the_new_models_default() {
        let mut s = state();
        s.models[1] = with_default(entry("villain", &["laugh", "idle"]), "idle");
        assert!(s.select_model(1));
        assert_eq!(s.animation_name(), Some("idle"));
        assert_eq!(s.animation_index(), 1);
    }

    #[test]
    fn a_remembered_animation_beats_the_default() {
        let models = vec![with_default(entry("hero", &["emote", "idle", "walk"]), "idle")];
        let mut config = Config::default();
        let mut model = ModelConfig::new(models[0].package.clone());
        model.animation = Some("walk".into());
        config.models.push(model);
        config.active = 0;
        let s = ViewerState::from_config(&config, models);
        assert_eq!(s.animation_name(), Some("walk"));
    }

    #[test]
    fn a_preferred_model_not_first_opens_on_its_default() {
        let models = vec![entry("hero", &["a", "b", "c"]), with_default(entry("villain", &["laugh", "idle"]), "idle")];
        let s = ViewerState::from_config_preferring(
            &Config::default(),
            models,
            Some(std::path::Path::new("villain.a2dpack")),
        );
        assert_eq!(s.active_index(), 1);
        assert_eq!(s.animation_name(), Some("idle"));
    }

    #[test]
    fn a_config_naming_an_unloadable_package_uses_the_first_models_default() {
        let models = vec![with_default(entry("hero", &["emote", "idle"]), "idle")];
        let mut config = Config::default();
        config.models.push(ModelConfig::new("gone.a2dpack"));
        config.active = 0;
        let s = ViewerState::from_config(&config, models);
        assert_eq!(s.active_index(), 0);
        assert_eq!(s.animation_name(), Some("idle"));
    }

    #[test]
    fn only_a_non_default_animation_is_remembered() {
        let mut s = ViewerState::from_config(
            &Config::default(),
            vec![with_default(entry("hero", &["emote", "idle", "walk"]), "idle")],
        );
        let mut config = Config::default();
        s.write_into(&mut config);
        assert_eq!(config.active_model().unwrap().animation, None);
        s.select_animation_by_name("walk");
        s.write_into(&mut config);
        assert_eq!(config.active_model().unwrap().animation.as_deref(), Some("walk"));
    }

    #[test]
    fn an_absent_or_unknown_default_selects_the_first_animation() {
        let none = ViewerState::from_config(&Config::default(), vec![entry("a", &["emote", "idle"])]);
        assert_eq!(none.animation_index(), 0);
        let unknown = vec![with_default(entry("a", &["emote", "idle"]), "gone")];
        let mut s = ViewerState::from_config(&Config::default(), unknown);
        assert_eq!(s.animation_index(), 0);
        s.models.push(with_default(entry("b", &["x", "y"]), "missing"));
        s.select_animation(1);
        s.select_model(1);
        assert_eq!(s.animation_index(), 0);
    }

    #[test]
    fn a_fresh_state_shows_the_first_model_and_animation() {
        let s = state();
        assert_eq!(s.active_model().unwrap().display_name, "hero");
        assert_eq!(s.animation_name(), Some("idle"));
        assert!(!s.is_paused());
    }

    #[test]
    fn an_empty_state_has_nothing_selected() {
        let mut s = ViewerState::default();
        assert!(s.active_model().is_none());
        assert_eq!(s.animation_name(), None);
        assert!(!next_model(&mut s));
        assert!(!s.next_animation());
    }

    #[test]
    fn cycling_models_wraps() {
        let mut s = state();
        assert!(next_model(&mut s));
        assert_eq!(s.active_index(), 1);
        assert!(next_model(&mut s));
        assert_eq!(s.active_index(), 0, "should wrap back to the first");
    }

    #[test]
    fn switching_model_resets_the_animation_selection() {
        // The new character's animation list is unrelated, so keeping the index
        // would land on something arbitrary.
        let mut s = state();
        s.next_animation();
        s.next_animation();
        assert_eq!(s.animation_index(), 2);
        next_model(&mut s);
        assert_eq!(s.animation_index(), 0);
        assert_eq!(s.animation_name(), Some("idle"));
    }

    #[test]
    fn a_single_model_does_not_cycle() {
        let mut s = ViewerState { models: vec![entry("hero", &["idle"])], ..ViewerState::default() };
        assert!(!next_model(&mut s));
        assert_eq!(s.active_index(), 0);
    }

    #[test]
    fn cycling_animations_wraps_within_the_active_model() {
        let mut s = state();
        assert!(s.next_animation());
        assert_eq!(s.animation_name(), Some("walk"));
        s.next_animation();
        assert_eq!(s.animation_name(), Some("wave"));
        s.next_animation();
        assert_eq!(s.animation_name(), Some("idle"), "should wrap");
    }

    #[test]
    fn selecting_an_animation_by_name_finds_it() {
        let mut s = state();
        assert!(s.select_animation_by_name("wave"));
        assert_eq!(s.animation_index(), 2);
    }

    #[test]
    fn selecting_an_unknown_animation_leaves_the_selection_alone() {
        let mut s = state();
        s.select_animation_by_name("wave");
        assert!(!s.select_animation_by_name("backflip"));
        assert_eq!(s.animation_name(), Some("wave"));
    }

    #[test]
    fn out_of_range_selections_are_ignored() {
        let mut s = state();
        assert!(!s.select_model(9));
        assert!(!s.select_model(0), "it is on show already");
        assert!(!s.select_animation(9));
        assert_eq!(s.active_index(), 0);
        assert_eq!(s.animation_index(), 0);
    }

    #[test]
    fn pause_toggles() {
        let mut s = state();
        assert!(s.toggle_pause());
        assert!(s.is_paused());
        assert!(!s.toggle_pause());
        assert!(!s.is_paused());
    }

    #[test]
    fn scale_is_clamped_into_the_usable_range() {
        let mut s = state();
        s.set_scale(1000.0);
        assert_eq!(s.scale(), MAX_SCALE);
        s.set_scale(0.0);
        assert_eq!(s.scale(), MIN_SCALE);
    }

    #[test]
    fn a_non_finite_scale_is_rejected_rather_than_applied() {
        let mut s = state();
        s.set_scale(2.0);
        for bad in [f32::NAN, f32::INFINITY] {
            s.set_scale(bad);
            assert_eq!(s.scale(), 2.0, "for {bad}");
        }
    }

    #[test]
    fn zooming_multiplies_and_stays_in_range() {
        let mut s = state();
        s.zoom_by(2.0);
        assert_eq!(s.scale(), 2.0);
        s.zoom_by(0.5);
        assert_eq!(s.scale(), 1.0);
        // Repeated zoom-in must saturate rather than run away.
        for _ in 0..50 {
            s.zoom_by(2.0);
        }
        assert_eq!(s.scale(), MAX_SCALE);
    }

    #[test]
    fn a_nonsense_zoom_factor_is_ignored() {
        let mut s = state();
        for bad in [0.0, -1.0, f32::NAN] {
            s.zoom_by(bad);
            assert_eq!(s.scale(), 1.0, "for {bad}");
        }
    }

    #[test]
    fn dragging_moves_the_window_by_the_cursor_displacement() {
        let mut s = state();
        assert!(s.begin_press(Vec2::new(100.0, 50.0), 1.0));
        assert!(s.is_dragging());
        assert_eq!(s.drag_to(Vec2::new(110.0, 70.0)), Action::MoveWindow(Vec2::new(10.0, 20.0)));
        assert_eq!(s.end_press(), None, "a drag is not a click");
        assert!(!s.is_dragging());
    }

    #[test]
    fn a_middle_button_drag_moves_at_once_and_is_never_a_click() {
        let mut s = state();
        assert!(s.begin_drag(Vec2::new(100.0, 50.0)));
        assert_eq!(s.drag_to(Vec2::new(101.0, 50.0)), Action::MoveWindow(Vec2::new(1.0, 0.0)));
        assert_eq!(s.end_press(), None);
        s.begin_drag(Vec2::new(100.0, 50.0));
        assert_eq!(s.end_press(), None, "released where it was pressed");
        s.toggle_click_through();
        assert!(!s.begin_drag(Vec2::new(100.0, 50.0)));
    }

    #[test]
    fn the_grab_point_is_not_updated_during_a_drag() {
        // The window moves under the cursor, so the cursor returns to the grab
        // point. Advancing the grab would make the character accelerate away.
        let mut s = state();
        s.begin_press(Vec2::new(100.0, 100.0), 1.0);
        assert_eq!(s.drag_to(Vec2::new(105.0, 100.0)), Action::MoveWindow(Vec2::new(5.0, 0.0)));
        assert_eq!(s.drag_to(Vec2::new(105.0, 100.0)), Action::MoveWindow(Vec2::new(5.0, 0.0)));
    }

    #[test]
    fn a_release_under_the_slop_is_a_click_at_the_press_position() {
        let mut s = state();
        s.begin_press(Vec2::new(100.0, 100.0), 1.0);
        assert_eq!(s.drag_to(Vec2::new(102.0, 101.0)), Action::None, "inside the slop the window stays put");
        assert_eq!(s.end_press(), Some(Vec2::new(100.0, 100.0)));
        assert!(!s.is_dragging());
    }

    #[test]
    fn a_drag_past_the_slop_moves_from_the_press_point_without_a_jump() {
        let mut s = state();
        s.begin_press(Vec2::new(100.0, 100.0), 1.0);
        assert_eq!(s.drag_to(Vec2::new(103.0, 100.0)), Action::None);
        // Crossing the slop moves by the whole displacement from the press, so
        // the character stays under the pointer.
        assert_eq!(s.drag_to(Vec2::new(106.0, 100.0)), Action::MoveWindow(Vec2::new(6.0, 0.0)));
        assert_eq!(s.drag_to(Vec2::new(130.0, 90.0)), Action::MoveWindow(Vec2::new(30.0, -10.0)));
        assert_eq!(s.end_press(), None, "a drag is not a click");
    }

    #[test]
    fn coming_back_inside_the_slop_after_a_drag_is_still_a_drag() {
        let mut s = state();
        s.begin_press(Vec2::new(100.0, 100.0), 1.0);
        s.drag_to(Vec2::new(120.0, 100.0));
        assert_eq!(s.drag_to(Vec2::new(101.0, 100.0)), Action::MoveWindow(Vec2::new(1.0, 0.0)));
        assert_eq!(s.end_press(), None);
    }

    #[test]
    fn the_slop_scales_with_the_scale_factor() {
        let mut s = state();
        s.begin_press(Vec2::new(0.0, 0.0), 1.5);
        // 4 logical px at 1.5 is 6 physical: 5 is still a click, 7 is a drag.
        assert_eq!(s.drag_to(Vec2::new(5.0, 0.0)), Action::None);
        assert_eq!(s.end_press(), Some(Vec2::new(0.0, 0.0)));
        s.begin_press(Vec2::new(0.0, 0.0), 1.5);
        assert_eq!(s.drag_to(Vec2::new(7.0, 0.0)), Action::MoveWindow(Vec2::new(7.0, 0.0)));
        // At 1.0 the same 5 px is already a drag.
        s.begin_press(Vec2::new(0.0, 0.0), 1.0);
        assert_eq!(s.drag_to(Vec2::new(5.0, 0.0)), Action::MoveWindow(Vec2::new(5.0, 0.0)));
    }

    #[test]
    fn a_press_that_never_armed_is_not_a_click() {
        // A press in a resize zone never calls `begin_press`; its release must
        // not read as a click.
        let mut s = state();
        assert_eq!(s.end_press(), None);
    }

    #[test]
    fn click_through_gives_no_click() {
        let mut s = state();
        s.toggle_click_through();
        assert!(!s.begin_press(Vec2::new(10.0, 10.0), 1.0));
        assert_eq!(s.end_press(), None);
        // And turning it on mid-press drops the press, so no click follows.
        let mut s = state();
        s.begin_press(Vec2::new(10.0, 10.0), 1.0);
        s.toggle_click_through();
        assert_eq!(s.end_press(), None);
    }

    #[test]
    fn moving_without_a_drag_does_nothing() {
        let mut s = state();
        assert_eq!(s.drag_to(Vec2::new(10.0, 10.0)), Action::None);
        assert_eq!(s.end_press(), None, "ending a press that never began is a no-op");
    }

    #[test]
    fn a_zero_displacement_produces_no_action() {
        let mut s = state();
        s.begin_press(Vec2::new(10.0, 10.0), 1.0);
        assert_eq!(s.drag_to(Vec2::new(10.0, 10.0)), Action::None);
    }

    #[test]
    fn a_non_finite_cursor_is_ignored() {
        let mut s = state();
        assert!(!s.begin_press(Vec2::new(f32::NAN, 0.0), 1.0));
        s.begin_press(Vec2::new(10.0, 10.0), 1.0);
        assert_eq!(s.drag_to(Vec2::new(f32::NAN, 10.0)), Action::None);
    }

    #[test]
    fn follow_cursor_is_off_by_default_and_round_trips() {
        let mut s = ViewerState::default();
        assert!(!s.follow_cursor());
        assert!(s.toggle_follow_cursor());
        let mut config = Config::default();
        s.write_into(&mut config);
        assert!(config.window.follow_cursor);
        let back = ViewerState::from_config(&config, Vec::new());
        assert!(back.follow_cursor());
    }

    #[test]
    fn half_rate_is_off_by_default_and_round_trips() {
        let mut s = ViewerState::default();
        assert!(!s.half_rate());
        assert!(s.toggle_half_rate());
        let mut config = Config::default();
        s.write_into(&mut config);
        let (config, _) = Config::from_json(&config.to_json().unwrap()).unwrap();
        assert!(ViewerState::from_config(&config, Vec::new()).half_rate());
    }

    #[test]
    fn a_picked_speed_is_remembered_and_an_unknown_one_ignored() {
        let mut s = ViewerState::default();
        assert_eq!(s.speed(), 1.0);
        s.select_speed(SPEEDS.len());
        assert_eq!(s.speed(), 1.0);
        s.select_speed(1);
        assert_eq!(s.speed(), 0.5);
        let mut config = Config::default();
        s.write_into(&mut config);
        let (config, _) = Config::from_json(&config.to_json().unwrap()).unwrap();
        assert_eq!(ViewerState::from_config(&config, Vec::new()).speed(), 0.5);
    }

    #[test]
    fn click_through_prevents_dragging() {
        let mut s = state();
        s.toggle_click_through();
        assert!(!s.begin_press(Vec2::new(10.0, 10.0), 1.0));
        assert!(!s.is_dragging());
    }

    #[test]
    fn enabling_click_through_cancels_a_drag_in_progress() {
        // Otherwise the drag could never end: no further clicks would arrive.
        let mut s = state();
        s.begin_press(Vec2::new(10.0, 10.0), 1.0);
        s.toggle_click_through();
        assert!(!s.is_dragging());
    }

    #[test]
    fn toggles_report_their_new_value() {
        let mut s = state();
        assert!(s.toggle_flip());
        assert!(s.flip_x());
        assert!(!s.toggle_always_on_top(), "the default is on, so toggling turns it off");
        assert!(!s.always_on_top());
    }

    #[test]
    fn state_is_restored_from_a_config() {
        let mut config =
            Config { window: WindowConfig { always_on_top: false, ..Default::default() }, ..Default::default() };
        config.add_or_select(std::path::Path::new("villain.a2dpack"));
        let model = config.active_model_mut().unwrap();
        model.animation = Some("laugh".into());
        model.scale = 2.0;
        model.offset = (5.0, -5.0);
        model.flip_x = true;

        let s = ViewerState::from_config(&config, vec![entry("hero", &["idle"]), entry("villain", &["idle", "laugh"])]);
        assert_eq!(s.active_model().unwrap().display_name, "villain");
        assert_eq!(s.animation_name(), Some("laugh"));
        assert_eq!(s.scale(), 2.0);
        assert_eq!(s.offset(), Vec2::new(5.0, -5.0));
        assert!(s.flip_x());
        assert!(!s.always_on_top());
    }

    #[test]
    fn a_migrated_relative_entry_matches_its_own_model_and_keeps_its_settings() {
        use crate::config::absolute_path;
        let here = absolute_path(std::path::Path::new("hero.a2dpack"));
        let hero = ModelEntry { package: here.clone(), ..entry("hero", &["idle", "walk"]) };
        let villain = ModelEntry {
            package: absolute_path(std::path::Path::new("villain.a2dpack")),
            ..entry("villain", &["idle"])
        };
        let models = vec![villain.clone(), hero.clone()];

        let mut config = Config::default();
        config.add_or_select(std::path::Path::new("hero.a2dpack"));
        let remembered = config.active_model_mut().unwrap();
        remembered.scale = 2.0;
        remembered.animation = Some("walk".into());
        assert!(config.migrate_relative_entries(|p| p == here));
        assert_eq!(config.models.len(), 1, "one entry, not a relative and an absolute twin");

        // No model named: the remembered (formerly relative) one is active.
        let s = ViewerState::from_config(&config, models.clone());
        assert_eq!(s.active_model().unwrap().display_name, "hero");
        assert_eq!((s.scale(), s.animation_name()), (2.0, Some("walk")));

        // Named on the command line: the same entry, same settings.
        let s = ViewerState::from_config_preferring(&config, models, Some(&here));
        assert_eq!((s.active_model().unwrap().display_name.as_str(), s.scale()), ("hero", 2.0));

        // Saving does not create a second entry for it.
        s.write_into(&mut config);
        assert_eq!(config.models.iter().filter(|m| m.package == here).count(), 1);
        assert_eq!(config.models.len(), 2, "the other loaded model is saved too");
    }

    #[test]
    fn a_named_model_is_active_in_preference_to_the_remembered_one() {
        use std::path::Path;
        let mut config = Config::default();
        config.add_or_select(Path::new("hero.a2dpack"));
        config.active_model_mut().unwrap().scale = 2.0;
        let models = vec![entry("hero", &["idle"]), entry("villain", &["idle", "laugh"])];

        let s = ViewerState::from_config_preferring(&config, models.clone(), Some(Path::new("villain.a2dpack")));
        assert_eq!(s.active_model().unwrap().display_name, "villain");
        assert_eq!(s.scale(), 1.0, "the remembered model's scale belongs to the remembered model");

        let s = ViewerState::from_config_preferring(&config, models, Some(Path::new("gone.a2dpack")));
        assert_eq!(s.active_model().unwrap().display_name, "hero", "an unloadable preference is ignored");
        assert_eq!(s.scale(), 2.0);
    }

    #[test]
    fn a_config_naming_a_model_that_no_longer_loads_falls_back_to_the_first() {
        let mut config = Config::default();
        config.add_or_select(std::path::Path::new("deleted.a2dpack"));
        let s = ViewerState::from_config(&config, vec![entry("hero", &["idle"])]);
        assert_eq!(s.active_index(), 0);
        assert_eq!(s.active_model().unwrap().display_name, "hero");
    }

    #[test]
    fn a_config_naming_an_animation_that_no_longer_exists_falls_back() {
        let mut config = Config::default();
        config.add_or_select(std::path::Path::new("hero.a2dpack"));
        config.active_model_mut().unwrap().animation = Some("removed".into());
        let s = ViewerState::from_config(&config, vec![entry("hero", &["idle", "walk"])]);
        assert_eq!(s.animation_name(), Some("idle"));
    }

    #[test]
    fn state_writes_back_into_a_config_for_saving() {
        let mut s = state();
        next_model(&mut s);
        s.select_animation_by_name("laugh");
        s.set_scale(1.5);
        s.set_offset(Vec2::new(3.0, 4.0));
        s.toggle_flip();
        s.toggle_always_on_top();

        let mut config = Config::default();
        s.write_into(&mut config);

        let model = config.active_model().unwrap();
        assert_eq!(model.package, PathBuf::from("villain.a2dpack"));
        assert_eq!(model.animation.as_deref(), Some("laugh"));
        assert_eq!(model.scale, 1.5);
        assert_eq!(model.offset, (3.0, 4.0));
        assert!(model.flip_x);
        assert!(!config.window.always_on_top);
    }

    #[test]
    fn a_config_round_trips_through_state_unchanged() {
        let models = vec![entry("hero", &["idle", "walk", "wave"]), entry("villain", &["idle", "laugh"])];
        let mut config = Config::default();
        config.add_or_select(std::path::Path::new("hero.a2dpack"));
        let model = config.active_model_mut().unwrap();
        model.animation = Some("wave".into());
        model.scale = 1.25;
        model.offset = (2.0, -3.0);

        let state = ViewerState::from_config(&config, models);
        let mut round_tripped = Config::default();
        state.write_into(&mut round_tripped);

        assert_eq!(round_tripped.active_model(), config.active_model());
    }

    #[test]
    fn a_model_that_cannot_be_reopened_from_its_path_is_not_remembered() {
        let mut s = state();
        s.models[0].reopenable = false;
        s.set_scale(2.0);
        s.toggle_click_through();
        let mut config = Config::default();
        config.models.push(settled("elsewhere", "idle", 3.0));
        config.active = 0;
        s.write_into(&mut config);
        let kept: Vec<_> = config.models.iter().map(|m| m.package.clone()).collect();
        assert_eq!(kept, [PathBuf::from("elsewhere.a2dpack"), PathBuf::from("villain.a2dpack")]);
        assert_eq!(config.active, 0, "the active model cannot be remembered, so the pointer stays");
        assert!(config.window.click_through, "window settings are still written");
    }

    /// A remembered entry with every per-character setting off its default.
    fn settled(name: &str, animation: &str, scale: f32) -> ModelConfig {
        ModelConfig {
            animation: Some(animation.to_string()),
            scale,
            offset: (scale * 10.0, -scale),
            flip_x: true,
            ..ModelConfig::new(format!("{name}.a2dpack"))
        }
    }

    fn live(s: &ViewerState) -> (f32, Vec2, bool, Option<&str>) {
        (s.scale(), s.offset(), s.flip_x(), s.animation_name())
    }

    #[test]
    fn settings_of_an_active_model_that_failed_to_load_stay_its_own() {
        let mut config =
            Config { models: vec![settled("gone", "walk", 3.0), settled("hero", "wave", 2.0)], ..Default::default() };
        let before = config.models.clone();
        let s = ViewerState::from_config(&config, vec![entry("hero", &["idle", "walk", "wave"])]);
        assert_eq!(live(&s), (2.0, Vec2::new(20.0, -2.0), true, Some("wave")));
        s.write_into(&mut config);
        assert_eq!(config.models, before);
    }

    #[test]
    fn a_stand_in_does_not_replace_the_remembered_model_until_the_user_switches() {
        let mut config = Config {
            models: ["villain", "hero", "away"].map(|n| settled(n, "idle", 1.0)).to_vec(),
            active: 2,
            ..Default::default()
        };
        let mut s = ViewerState::from_config(&config, state().models);
        assert!(s.is_stand_in());
        s.write_into(&mut config);
        assert_eq!(config.active, 2, "the model that did not load may be back next time");

        next_model(&mut s);
        assert!(!s.is_stand_in());
        s.write_into(&mut config);
        assert_eq!(config.active, 0, "a model the user picked is the one to remember");
    }

    #[test]
    fn the_title_names_the_character_and_fits_a_tray_tooltip() {
        let mut s = state();
        assert_eq!(s.title(), "hero - animated2d");
        next_model(&mut s);
        assert_eq!(s.title(), "villain - animated2d");
        s.models[1].display_name = "\u{1F600}".repeat(200);
        assert!(s.title().encode_utf16().count() < 128);
        s.models[1].display_name = "\0vil\nlain".to_string();
        assert_eq!(s.title(), "villain - animated2d");
        s.models[1].display_name.clear();
        assert_eq!(s.title(), "animated2d");
        assert_eq!(ViewerState::default().title(), "animated2d");
    }

    #[test]
    fn each_character_remembers_where_its_window_stood() {
        let at = |x| Place { position: Some((x, 0)), size: (300, 400) };
        let hero = ModelConfig { place: Some(at(1)), ..ModelConfig::new("hero.a2dpack") };
        let mut config = Config { models: vec![hero], ..Default::default() };

        let mut s = ViewerState::from_config(&config, state().models);
        assert_eq!(s.place(), Some(at(1)));
        next_model(&mut s);
        assert_eq!(s.place(), None, "the hero's place is not the villain's");
        s.set_window(Some(at(2)));
        s.write_into(&mut config);
        let places = |config: &Config| config.models.iter().map(|m| m.place).collect::<Vec<_>>();
        assert_eq!(places(&config), [Some(at(1)), Some(at(2))]);

        // Passing through a character, or closing while minimized, which records
        // no place, changes nothing.
        let mut s = ViewerState::from_config(&config, state().models);
        next_model(&mut s);
        s.write_into(&mut config);
        assert_eq!(places(&config), [Some(at(1)), Some(at(2))]);

        let named = |name: &str| {
            ViewerState::from_config_preferring(&config, state().models, Some(std::path::Path::new(name))).place()
        };
        assert_eq!((named("hero.a2dpack"), named("villain.a2dpack")), (Some(at(1)), Some(at(2))));
        assert_eq!(ViewerState::from_config(&Config::default(), state().models).place(), None);
    }

    #[test]
    fn two_viewers_keep_what_the_other_changed() {
        let start = Config {
            window: WindowConfig { follow_cursor: true, ..Default::default() },
            models: vec![settled("hero", "walk", 1.0), settled("villain", "laugh", 1.0)],
            ..Default::default()
        };
        let mut models = state().models;
        models.push(entry("new", &["idle"]));
        let open = || ViewerState::from_config(&start, models.clone());

        // One resizes the hero and the new character, and changes two options.
        let mut one = open();
        one.set_scale(3.0);
        one.select_model(2);
        one.set_scale(2.0);
        one.toggle_always_on_top();
        one.toggle_follow_cursor();
        // The other moves the hero, mirrors the villain back and changes the
        // other options.
        let mut two = open();
        two.set_offset(Vec2::new(7.0, 8.0));
        next_model(&mut two);
        two.toggle_flip();
        two.toggle_click_through();
        two.toggle_half_rate();
        two.select_speed(5);

        for (first, last, active) in [(&one, &two, 1), (&two, &one, 2)] {
            let mut file = start.clone();
            first.write_into(&mut file);
            last.write_into(&mut file);
            let expected = Config {
                window: WindowConfig {
                    always_on_top: false,
                    click_through: true,
                    follow_cursor: false,
                    half_rate: true,
                    speed: 2.0,
                    ..Default::default()
                },
                models: vec![
                    ModelConfig { scale: 3.0, offset: (7.0, 8.0), ..settled("hero", "walk", 1.0) },
                    ModelConfig { flip_x: false, ..settled("villain", "laugh", 1.0) },
                    ModelConfig { scale: 2.0, ..ModelConfig::new("new.a2dpack") },
                ],
                active,
                ..Default::default()
            };
            assert_eq!(file, expected);
        }
    }

    #[test]
    fn saving_more_than_once_writes_each_change_once_and_also_a_change_back() {
        let at = |x| Place { position: Some((x, 0)), size: (300, 400) };
        let villain = ModelConfig { place: Some(at(9)), ..ModelConfig::new("villain.a2dpack") };
        let mut file = Config { models: vec![ModelConfig::new("hero.a2dpack"), villain], ..Default::default() };
        let mut s = ViewerState::from_config(&file, state().models);
        let save = |s: &mut ViewerState, place, file: &mut Config| {
            s.set_window(place);
            let mut written = false;
            s.save(false, |s| {
                s.write_into(file);
                written = true;
                true
            });
            written
        };
        assert!(save(&mut s, Some(at(1)), &mut file), "the window came up");
        assert!(!save(&mut s, Some(at(1)), &mut file), "nothing changed");
        assert!(!save(&mut s, None, &mut file), "minimized");
        assert_eq!(file.models[0].place, Some(at(1)));

        s.toggle_click_through();
        s.save(false, |_| false);
        assert!(save(&mut s, Some(at(1)), &mut file), "the last try failed");
        assert!(file.window.click_through);
        s.toggle_click_through();
        // Another viewer changed the hero, which this one leaves alone.
        file.models[0].scale = 2.5;
        assert!(save(&mut s, Some(at(1)), &mut file));
        assert!(!file.window.click_through, "changed back");
        assert_eq!(file.models[0].scale, 2.5);

        // The villain's place is this window's only while it is on show.
        next_model(&mut s);
        assert!(save(&mut s, Some(at(1)), &mut file));
        assert_eq!((file.active, file.models[1].place), (1, Some(at(1))));
        next_model(&mut s);
        assert!(save(&mut s, Some(at(1)), &mut file));
        assert_eq!((file.active, file.models[1].place), (0, Some(at(9))));

        // Two viewers with the same character: what the other one saved stays
        // when this one goes on to the next, and closing always counts.
        file.models[0].place = Some(at(5));
        next_model(&mut s);
        assert!(save(&mut s, Some(at(1)), &mut file));
        assert_eq!(file.models[0].place, Some(at(5)));
        file.models[1].place = Some(at(6));
        s.save(true, |s| {
            s.write_into(&mut file);
            true
        });
        assert_eq!(file.models[1].place, Some(at(1)));
    }

    #[test]
    fn a_viewer_with_no_character_of_its_own_to_remember_keeps_the_others_choice() {
        let start = Config {
            models: ["away", "hero", "villain"].map(|n| settled(n, "walk", 1.0)).to_vec(),
            ..Default::default()
        };
        let stand_in = ViewerState::from_config(&start, state().models);
        assert!(stand_in.is_stand_in());
        let mut bundle = ModelEntry { reopenable: false, ..entry("bundle", &["idle"]) };
        bundle.package = PathBuf::from("bundle.bin");
        let raw = ViewerState::from_config_preferring(&start, vec![bundle], Some(std::path::Path::new("bundle.bin")));

        // The other viewer has picked the villain and closed.
        let file = Config { active: 2, ..start };
        for viewer in [stand_in, raw] {
            let mut saved = file.clone();
            viewer.write_into(&mut saved);
            assert_eq!(saved, file);
        }
    }

    #[test]
    fn switching_away_and_back_gives_each_model_its_own_settings() {
        let config = Config { models: vec![settled("villain", "laugh", 0.5)], ..Default::default() };
        let mut s =
            ViewerState::from_config_preferring(&config, state().models, Some(std::path::Path::new("hero.a2dpack")));
        s.select_animation_by_name("wave");
        s.set_scale(2.0);
        s.set_offset(Vec2::new(5.0, 6.0));
        s.toggle_flip();

        assert!(next_model(&mut s));
        assert_eq!(live(&s), (0.5, Vec2::new(5.0, -0.5), true, Some("laugh")));
        s.set_scale(1.5);
        assert!(next_model(&mut s));
        assert_eq!(live(&s), (2.0, Vec2::new(5.0, 6.0), true, Some("wave")));
        assert!(next_model(&mut s));
        assert_eq!(s.scale(), 1.5, "the change made before leaving is kept");
    }

    #[test]
    fn every_models_settings_are_saved_and_the_active_one_is_current() {
        let mut s = state();
        s.set_scale(2.0);
        s.select_animation_by_name("walk");
        next_model(&mut s);
        s.set_scale(0.5);
        s.toggle_flip();
        let mut config = Config::default();
        s.write_into(&mut config);

        let saved: Vec<_> = config.models.iter().map(|m| (m.scale, m.flip_x, m.animation.as_deref())).collect();
        assert_eq!(saved, [(2.0, false, Some("walk")), (0.5, true, None)]);
        assert_eq!(config.active, 1);
    }

    #[test]
    fn a_package_loaded_twice_saves_what_the_active_copy_shows() {
        let hero = entry("hero", &["idle"]);
        let mut config = Config { models: vec![settled("hero", "idle", 2.0)], ..Default::default() };
        let mut s = ViewerState::from_config(&config, vec![hero.clone(), hero]);
        s.set_scale(3.0);
        s.write_into(&mut config);
        assert_eq!(config.models.len(), 1);
        assert_eq!(config.models[0].scale, 3.0);
    }

    #[test]
    fn a_model_with_no_saved_settings_starts_at_the_defaults() {
        let mut s = state();
        s.set_scale(3.0);
        s.set_offset(Vec2::new(8.0, 9.0));
        s.toggle_flip();
        next_model(&mut s);
        assert_eq!(live(&s), (1.0, Vec2::ZERO, false, Some("idle")));
    }

    #[test]
    fn a_vanished_animation_name_is_dropped_only_once_its_model_was_shown() {
        let mut config = Config {
            models: vec![settled("hero", "removed", 1.0), settled("villain", "removed", 1.0)],
            ..Default::default()
        };
        let s = ViewerState::from_config(&config, state().models);
        s.write_into(&mut config);
        assert_eq!(config.models[0].animation, None);
        assert_eq!(config.models[1].animation.as_deref(), Some("removed"));
    }

    #[test]
    fn writing_back_with_no_models_leaves_the_model_list_alone() {
        let s = ViewerState::default();
        let mut config = Config::default();
        s.write_into(&mut config);
        assert!(config.models.is_empty());
    }

    fn emotion_state() -> ViewerState {
        ViewerState {
            models: vec![with_default(entry("hero", &["idle", "smile", "bow"]), "idle")],
            ..ViewerState::default()
        }
    }

    #[test]
    fn the_shown_animation_follows_a_handover_while_the_pick_stays() {
        let mut s = emotion_state();
        s.select_animation_by_name("smile");
        assert_eq!(s.shown_name(), Some("smile"));
        assert!(!s.note_shown(Some("smile")), "nothing changed");
        assert!(s.note_shown(Some("idle")), "the emotion handed back to the default");
        assert_eq!(s.shown_name(), Some("idle"));
        assert_eq!(s.shown_index(), 0);
        assert_eq!(s.animation_name(), Some("smile"), "the pick is the user's");
        assert!(!s.note_shown(Some("idle")));
        assert!(!s.note_shown(Some("no such animation")));
        assert!(!s.note_shown(None));
    }

    #[test]
    fn next_continues_from_the_pick_not_from_what_it_returned_to() {
        let mut s = emotion_state();
        s.select_animation_by_name("smile");
        s.note_shown(Some("idle"));
        assert!(s.next_animation());
        assert_eq!(s.animation_name(), Some("bow"), "smile, not idle, was the last pick");
        assert_eq!(s.shown_name(), Some("bow"), "a new pick shows as itself at once");
    }

    #[test]
    fn the_config_remembers_the_pick_not_the_returned_to_animation() {
        let mut s = emotion_state();
        s.select_animation_by_name("smile");
        s.note_shown(Some("idle"));
        let mut config = Config::default();
        s.write_into(&mut config);
        assert_eq!(config.active_model().unwrap().animation.as_deref(), Some("smile"));
        // A remembered emotion is picked again on the next start.
        let again = ViewerState::from_config(&config, s.models().to_vec());
        assert_eq!(again.animation_name(), Some("smile"));
    }

    #[test]
    fn a_pick_of_the_default_is_still_stored_as_none() {
        let mut s = emotion_state();
        s.select_animation_by_name("smile");
        s.select_animation_by_name("idle");
        let mut config = Config::default();
        s.write_into(&mut config);
        assert_eq!(config.active_model().unwrap().animation, None);
    }

    #[test]
    fn picking_the_same_emotion_again_replays_it_only_after_it_handed_back() {
        let mut s = emotion_state();
        s.select_animation(1);
        assert!(!s.select_animation(1), "still playing: nothing to do");
        s.note_shown(Some("idle"));
        assert!(s.select_animation(1), "it has returned, so this asks for it again");
        assert_eq!(s.shown_name(), Some("smile"));
    }

    #[test]
    fn switching_model_forgets_what_was_shown() {
        let mut s = state();
        s.select_animation_by_name("walk");
        s.note_shown(Some("wave"));
        next_model(&mut s);
        assert_eq!(s.shown_index(), s.animation_index());
    }

    fn skinned(name: &str) -> ModelEntry {
        let skins = ["default", "red", "blue", "red"].map(String::from).to_vec();
        ModelEntry { skins, start_skin: Some("red".into()), ..entry(name, &["idle"]) }
    }

    #[test]
    fn a_picked_skin_is_remembered_by_name_unless_it_is_the_start_skin() {
        let mut s = ViewerState::from_config(&Config::default(), vec![skinned("hero"), entry("villain", &["idle"])]);
        assert_eq!((s.skin_index(), s.skin_name()), (1, Some("red")), "opens in the start skin");
        assert!(!s.select_skin(1), "already on");
        assert!(!s.select_skin(3), "the same name is the same skin");
        assert!(!s.select_skin(4), "there is none");
        assert!(s.select_skin(2));

        let mut config = Config::default();
        s.write_into(&mut config);
        // The active one is written last.
        assert_eq!(config.models[1].skin.as_deref(), Some("blue"));
        assert_eq!(config.models[0].skin, None);

        // Its own, not another character's.
        assert!(s.select_model(1));
        assert_eq!(s.skin_name(), None);
        assert!(s.select_model(0));
        assert_eq!(s.skin_name(), Some("blue"));

        let mut again = ViewerState::from_config(&config, vec![skinned("hero")]);
        assert_eq!(again.skin_name(), Some("blue"));
        assert!(again.select_skin(3));
        assert_eq!(again.skin_index(), 1);
        again.write_into(&mut config);
        assert_eq!(config.models[1].skin, None, "the start skin is not remembered");
        assert!(!config.to_json().unwrap().contains("\"skin\""));
    }

    #[test]
    fn a_remembered_skin_the_model_no_longer_has_falls_back_to_the_start_skin() {
        let gone = ModelConfig { skin: Some("green".into()), ..ModelConfig::new("hero.a2dpack") };
        let config = Config { models: vec![gone], ..Config::default() };
        let s = ViewerState::from_config(&config, vec![skinned("hero")]);
        assert_eq!(s.skin_name(), Some("red"));
    }

    #[test]
    fn a_skin_another_viewer_saved_is_kept_unless_one_is_picked_here() {
        let mut s = ViewerState::from_config(&Config::default(), vec![skinned("hero")]);
        let mut file = Config::default();
        s.write_into(&mut file);
        file.models[0].skin = Some("blue".into());
        s.toggle_flip();
        s.write_into(&mut file);
        assert_eq!(file.models[0].skin.as_deref(), Some("blue"));
        s.select_skin(0);
        s.write_into(&mut file);
        assert_eq!(file.models[0].skin.as_deref(), Some("default"));
    }
}
