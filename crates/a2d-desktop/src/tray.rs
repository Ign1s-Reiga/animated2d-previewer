//! System tray icon and menu.
//!
//! The tray is the only always-available control surface: a frameless window
//! has no title bar to right-click and, in click-through mode, receives no
//! mouse events at all. Everything the keyboard shortcuts do is reachable here
//! too, so turning click-through on can always be undone.

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::config::{HEIGHTS, SPEEDS, SPOTS};
use crate::state::{ModelEntry, ViewerState};

/// Why the tray could not be created.
///
/// The underlying crates each have their own error type, and a tray that
/// fails is not fatal — the window and its shortcuts still work — so the caller
/// needs one type it can report and move on from.
#[derive(Debug, thiserror::Error)]
pub enum TrayError {
    #[error("tray icon: {0}")]
    Icon(#[from] tray_icon::Error),
    #[error("tray menu: {0}")]
    Menu(#[from] tray_icon::menu::Error),
    #[error("tray icon image: {0}")]
    Image(#[from] tray_icon::BadIcon),
    #[cfg(target_os = "linux")]
    #[error("GTK, which draws the tray menu, could not start: {0}")]
    Gtk(#[from] gtk::glib::BoolError),
    #[cfg(target_os = "linux")]
    #[error("tray icon (needs libayatana-appindicator3 or libappindicator3): {0}")]
    Indicator(String),
}

/// Something the user asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Quit,
    TogglePause,
    ToggleAlwaysOnTop,
    ToggleClickThrough,
    ToggleFollowCursor,
    ToggleHalfRate,
    ToggleFlip,
    /// An index into [`SPEEDS`].
    SelectSpeed(usize),
    /// An index into [`HEIGHTS`].
    SelectHeight(usize),
    /// An index into [`SPOTS`].
    MoveTo(usize),
    /// To the middle of the next screen.
    NextScreen,
    NextAnimation,
    SelectAnimation(usize),
    SelectSkin(usize),
    NextModel,
    SelectModel(usize),
    /// Shows this model in a second viewer.
    OpenModel(usize),
    /// Takes a model off the list.
    RemoveModel(usize),
    ResetPlacement,
}

/// Fixed menu ids. Per-item ids for models and animations are generated.
const ID_QUIT: &str = "quit";
const ID_PAUSE: &str = "pause";
const ID_TOP: &str = "always-on-top";
const ID_CLICK: &str = "click-through";
const ID_FOLLOW: &str = "follow-cursor";
const ID_HALF_RATE: &str = "half-rate";
const ID_FLIP: &str = "mirror";
const ID_RESET: &str = "reset-placement";
const ID_SCREEN: &str = "next-screen";

/// Maps a menu id back to the command it stands for.
///
/// Kept as a pure function so the id scheme is testable without building a
/// tray, which needs a platform event loop.
pub fn command_for(id: &str) -> Option<TrayCommand> {
    match id {
        ID_QUIT => return Some(TrayCommand::Quit),
        ID_PAUSE => return Some(TrayCommand::TogglePause),
        ID_TOP => return Some(TrayCommand::ToggleAlwaysOnTop),
        ID_CLICK => return Some(TrayCommand::ToggleClickThrough),
        ID_FOLLOW => return Some(TrayCommand::ToggleFollowCursor),
        ID_HALF_RATE => return Some(TrayCommand::ToggleHalfRate),
        ID_FLIP => return Some(TrayCommand::ToggleFlip),
        ID_RESET => return Some(TrayCommand::ResetPlacement),
        ID_SCREEN => return Some(TrayCommand::NextScreen),
        _ => {}
    }
    if let Some(rest) = id.strip_prefix("model:") {
        return rest.parse().ok().map(TrayCommand::SelectModel);
    }
    if let Some(rest) = id.strip_prefix("open:") {
        return rest.parse().ok().map(TrayCommand::OpenModel);
    }
    if let Some(rest) = id.strip_prefix("remove:") {
        return rest.parse().ok().map(TrayCommand::RemoveModel);
    }
    if let Some(rest) = id.strip_prefix("animation:") {
        return rest.parse().ok().map(TrayCommand::SelectAnimation);
    }
    if let Some(rest) = id.strip_prefix("skin:") {
        return rest.parse().ok().map(TrayCommand::SelectSkin);
    }
    if let Some(rest) = id.strip_prefix("speed:") {
        return rest.parse().ok().map(TrayCommand::SelectSpeed);
    }
    if let Some(rest) = id.strip_prefix("height:") {
        return rest.parse().ok().map(TrayCommand::SelectHeight);
    }
    if let Some(rest) = id.strip_prefix("spot:") {
        return rest.parse().ok().map(TrayCommand::MoveTo);
    }
    None
}

pub fn model_id(index: usize) -> String {
    format!("model:{index}")
}

pub fn open_id(index: usize) -> String {
    format!("open:{index}")
}

fn remove_id(index: usize) -> String {
    format!("remove:{index}")
}

pub fn animation_id(index: usize) -> String {
    format!("animation:{index}")
}

fn skin_id(index: usize) -> String {
    format!("skin:{index}")
}

fn speed_id(index: usize) -> String {
    format!("speed:{index}")
}

fn height_id(index: usize) -> String {
    format!("height:{index}")
}

fn spot_id(index: usize) -> String {
    format!("spot:{index}")
}

/// Which of [`SPEEDS`] is in use. A config edited by hand may hold another.
fn speed_index(state: &ViewerState) -> usize {
    SPEEDS.iter().position(|s| *s == state.speed()).unwrap_or(usize::MAX)
}

/// The tray icon and the check items that need updating when state changes.
pub struct Tray {
    icon: TrayIcon,
    pause: CheckMenuItem,
    always_on_top: CheckMenuItem,
    click_through: CheckMenuItem,
    follow_cursor: CheckMenuItem,
    half_rate: CheckMenuItem,
    flip: CheckMenuItem,
    speeds: Vec<CheckMenuItem>,
    /// One per model, or none when there is no choice to make.
    models: Vec<CheckMenuItem>,
    /// The items to open one in a new window or to take it off the list, by
    /// model index.
    others: Vec<(usize, MenuItem)>,
    /// One per animation of the model the tray was built for, so the check mark
    /// can follow what is showing rather than only what was picked.
    animations: Vec<CheckMenuItem>,
    /// One per skin of that model, or none when there is no choice to make.
    skins: Vec<CheckMenuItem>,
}

impl std::fmt::Debug for Tray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tray").finish_non_exhaustive()
    }
}

impl Tray {
    /// Builds the tray from the current state. With `old`, its icon stays if it
    /// can and gets the new menu: on Linux a dropped icon leaves an entry behind.
    pub fn new(state: &ViewerState, old: Option<Tray>) -> Result<Tray, TrayError> {
        // The tray icon panics without this. Doing it twice does nothing.
        #[cfg(target_os = "linux")]
        gtk::init()?;
        let menu = Menu::new();

        // Models, when there is a choice to make.
        let mut model_items = Vec::new();
        let mut other_items = Vec::new();
        if state.others(state.active_index()).next().is_some() {
            let models = Submenu::new("Model", true);
            let open = Submenu::new("Open in new window", true);
            let remove = Submenu::new("Remove from list", true);
            for (i, entry) in state.models().iter().enumerate() {
                let active = i == state.active_index();
                let item = CheckMenuItem::with_id(model_id(i), entry.label(), true, active, None);
                model_items.push(item.clone());
                if !state.is_listed(i) {
                    continue;
                }
                models.append(&item)?;
                if entry.reopenable && !active {
                    for (menu, id) in [(&open, open_id(i)), (&remove, remove_id(i))] {
                        let item = MenuItem::with_id(id, entry.label(), true, None);
                        menu.append(&item)?;
                        other_items.push((i, item));
                    }
                }
            }
            menu.append(&models)?;
            if !other_items.is_empty() {
                menu.append(&open)?;
                menu.append(&remove)?;
            }
        }

        let mut animation_items = Vec::new();
        if let Some(model) = state.active_model() {
            if !model.animations.is_empty() {
                let animations = Submenu::new("Animation", true);
                for (i, name) in model.animations.iter().enumerate() {
                    let item = CheckMenuItem::with_id(animation_id(i), name, true, i == state.shown_index(), None);
                    animations.append(&item)?;
                    animation_items.push(item);
                }
                menu.append(&animations)?;
            }
        }
        let mut skin_items = Vec::new();
        if let Some(model) = state.active_model().filter(|m| m.skins.len() > 1) {
            let skins = Submenu::new("Skin", true);
            for (i, name) in model.skins.iter().enumerate() {
                let item = CheckMenuItem::with_id(skin_id(i), name, true, i == state.skin_index(), None);
                skins.append(&item)?;
                skin_items.push(item);
            }
            menu.append(&skins)?;
        }
        menu.append(&PredefinedMenuItem::separator())?;

        let pause = CheckMenuItem::with_id(ID_PAUSE, "Pause", true, state.is_paused(), None);
        let always_on_top = CheckMenuItem::with_id(ID_TOP, "Always on top", true, state.always_on_top(), None);
        let click_through = CheckMenuItem::with_id(ID_CLICK, "Click through", true, state.click_through(), None);
        menu.append(&pause)?;
        let speed_menu = Submenu::new("Speed", true);
        let mut speeds = Vec::new();
        for (i, speed) in SPEEDS.iter().enumerate() {
            let ticked = i == speed_index(state);
            let item = CheckMenuItem::with_id(speed_id(i), format!("{speed}x"), true, ticked, None);
            speed_menu.append(&item)?;
            speeds.push(item);
        }
        menu.append(&speed_menu)?;
        let size_menu = Submenu::new("Size", true);
        for (i, height) in HEIGHTS.iter().enumerate() {
            size_menu.append(&MenuItem::with_id(height_id(i), format!("{height}% of screen height"), true, None))?;
        }
        menu.append(&size_menu)?;
        let position_menu = Submenu::new("Position", true);
        for (i, (name, _)) in SPOTS.iter().enumerate() {
            position_menu.append(&MenuItem::with_id(spot_id(i), name, true, None))?;
        }
        position_menu.append(&MenuItem::with_id(ID_SCREEN, "Next screen", true, None))?;
        menu.append(&position_menu)?;
        menu.append(&always_on_top)?;
        menu.append(&click_through)?;
        let follow_cursor = CheckMenuItem::with_id(ID_FOLLOW, "Follow cursor", true, state.follow_cursor(), None);
        menu.append(&follow_cursor)?;
        let half_rate = CheckMenuItem::with_id(ID_HALF_RATE, "Half frame rate", true, state.half_rate(), None);
        menu.append(&half_rate)?;
        let flip = CheckMenuItem::with_id(ID_FLIP, "Mirror", true, state.flip_x(), None);
        menu.append(&flip)?;
        menu.append(&MenuItem::with_id(ID_RESET, "Reset size and position", true, None))?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&MenuItem::with_id(ID_QUIT, "Quit", true, None))?;

        // The tooltip fails when Explorer has lost the icon: make a new one then.
        let kept = old.map(|old| old.icon).filter(|icon| icon.set_tooltip(Some(state.title())).is_ok());
        let icon = match kept {
            Some(icon) => {
                icon.set_menu(Some(Box::new(menu)));
                icon
            }
            None => new_icon(menu, state.title())?,
        };

        Ok(Tray {
            icon,
            pause,
            always_on_top,
            click_through,
            follow_cursor,
            half_rate,
            flip,
            speeds,
            models: model_items,
            others: other_items,
            animations: animation_items,
            skins: skin_items,
        })
    }

    /// Takes the next pending menu activation, if any.
    pub fn poll(&self) -> Option<TrayCommand> {
        // Nothing else runs GTK's event loop, and without it the icon does not
        // show and the menu does not open.
        #[cfg(target_os = "linux")]
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
        // Non-blocking: this is called once per frame from the event loop.
        MenuEvent::receiver().try_recv().ok().and_then(|event| command_for(event.id.as_ref()))
    }

    /// Brings the check marks back in line with the state.
    pub fn sync(&mut self, state: &ViewerState) {
        self.pause.set_checked(state.is_paused());
        self.always_on_top.set_checked(state.always_on_top());
        self.click_through.set_checked(state.click_through());
        self.follow_cursor.set_checked(state.follow_cursor());
        self.half_rate.set_checked(state.half_rate());
        self.flip.set_checked(state.flip_x());
        check_only(&self.speeds, speed_index(state));
        check_only(&self.models, state.active_index());
        check_only(&self.animations, state.shown_index());
        check_only(&self.skins, state.skin_index());
    }

    /// Writes the label of model `index` anew.
    pub fn relabel(&self, index: usize, model: &ModelEntry) {
        if let Some(item) = self.models.get(index) {
            item.set_text(model.label());
        }
        for (_, item) in self.others.iter().filter(|(i, _)| *i == index) {
            item.set_text(model.label());
        }
    }
}

fn new_icon(menu: Menu, title: String) -> Result<TrayIcon, TrayError> {
    let builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(title)
        .with_icon(tray_icon::Icon::from_rgba(icon_rgba(32), 32, 32)?);
    #[cfg(not(target_os = "linux"))]
    let icon = builder.build()?;
    // The indicator library is loaded here, by a crate that panics when it
    // is not installed. The viewer works without a tray.
    #[cfg(target_os = "linux")]
    let icon = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| builder.build())).map_err(|panic| {
        let text = panic.downcast_ref::<String>().cloned();
        let text = text.or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()));
        TrayError::Indicator(text.unwrap_or_default())
    })??;
    Ok(icon)
}

/// Calls `f` when a click on the tray icon is released, which on Windows is just
/// before the menu opens. Only the first call in a process has an effect, and it
/// has to come before the first [`Tray`]. Linux reports no clicks.
pub(crate) fn on_click(f: impl Fn() + Send + Sync + 'static) {
    TrayIconEvent::set_event_handler(Some(move |event| {
        if matches!(event, TrayIconEvent::Click { button_state: MouseButtonState::Up, .. }) {
            f();
        }
    }));
}

/// Ticks one item of a list. The menu flips an item's tick on every click, so
/// clicking the ticked one would otherwise leave the list without any.
fn check_only(items: &[CheckMenuItem], chosen: usize) {
    for (i, item) in items.iter().enumerate() {
        item.set_checked(i == chosen);
    }
}

/// Builds the tray icon as RGBA pixels.
///
/// Drawn rather than embedded so no binary asset has to be committed, and so
/// the icon scales to whatever size a platform asks for. A filled circle with a
/// transparent surround reads clearly at 16px, which is where it will mostly be
/// seen.
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    let center = (size as f32 - 1.0) / 2.0;
    let radius = size as f32 * 0.42;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let distance = (dx * dx + dy * dy).sqrt();
            // One pixel of feathering, so the edge is not jagged.
            let coverage = ((radius - distance) + 0.5).clamp(0.0, 1.0);
            let alpha = (coverage * 255.0).round() as u8;
            // A vertical gradient, so the icon is not a flat disc.
            let shade = 90 + (140.0 * (1.0 - y as f32 / size as f32)) as u8;
            pixels.extend_from_slice(&[shade, shade / 2, 200, alpha]);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_ids_map_to_their_commands() {
        assert_eq!(command_for(ID_QUIT), Some(TrayCommand::Quit));
        assert_eq!(command_for(ID_PAUSE), Some(TrayCommand::TogglePause));
        assert_eq!(command_for(ID_TOP), Some(TrayCommand::ToggleAlwaysOnTop));
        assert_eq!(command_for(ID_CLICK), Some(TrayCommand::ToggleClickThrough));
        assert_eq!(command_for(ID_FOLLOW), Some(TrayCommand::ToggleFollowCursor));
        assert_eq!(command_for(ID_HALF_RATE), Some(TrayCommand::ToggleHalfRate));
        assert_eq!(command_for(ID_FLIP), Some(TrayCommand::ToggleFlip));
        assert_eq!(command_for(ID_RESET), Some(TrayCommand::ResetPlacement));
        assert_eq!(command_for(ID_SCREEN), Some(TrayCommand::NextScreen));
    }

    #[test]
    #[cfg(not(target_os = "macos"))] // menus need the main thread there
    fn exactly_the_chosen_item_is_ticked_after_a_click() {
        let items: Vec<_> = (0..3).map(|i| CheckMenuItem::with_id(model_id(i), "m", true, i == 1, None)).collect();
        // On Windows an item reports its tick only once it is in a menu.
        let menu = Submenu::new("Model", true);
        items.iter().for_each(|item| menu.append(item).unwrap());
        // What the menu does on a click: on the ticked item, then on another.
        for (clicked, tick, expected) in [(1, false, [false, true, false]), (2, true, [false, false, true])] {
            items[clicked].set_checked(tick);
            check_only(&items, clicked);
            assert_eq!(items.iter().map(CheckMenuItem::is_checked).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn generated_ids_round_trip_through_their_command() {
        for i in [0usize, 1, 7, 1000] {
            assert_eq!(command_for(&model_id(i)), Some(TrayCommand::SelectModel(i)));
            assert_eq!(command_for(&open_id(i)), Some(TrayCommand::OpenModel(i)));
            assert_eq!(command_for(&remove_id(i)), Some(TrayCommand::RemoveModel(i)));
            assert_eq!(command_for(&animation_id(i)), Some(TrayCommand::SelectAnimation(i)));
            assert_eq!(command_for(&skin_id(i)), Some(TrayCommand::SelectSkin(i)));
            assert_eq!(command_for(&speed_id(i)), Some(TrayCommand::SelectSpeed(i)));
            assert_eq!(command_for(&height_id(i)), Some(TrayCommand::SelectHeight(i)));
            assert_eq!(command_for(&spot_id(i)), Some(TrayCommand::MoveTo(i)));
        }
    }

    #[test]
    fn model_and_animation_ids_do_not_collide() {
        assert_ne!(model_id(3), animation_id(3));
        assert_eq!(command_for(&model_id(3)), Some(TrayCommand::SelectModel(3)));
        assert_eq!(command_for(&animation_id(3)), Some(TrayCommand::SelectAnimation(3)));
    }

    #[test]
    fn an_unknown_id_is_ignored_rather_than_guessed_at() {
        for id in ["", "nonsense", "model:", "model:abc", "animation:-1", "quit2"] {
            assert_eq!(command_for(id), None, "for {id:?}");
        }
    }

    #[test]
    fn the_icon_has_the_expected_size_and_layout() {
        let pixels = icon_rgba(32);
        assert_eq!(pixels.len(), 32 * 32 * 4);
    }

    #[test]
    fn the_icon_is_opaque_in_the_middle_and_transparent_at_the_corners() {
        let size = 32u32;
        let pixels = icon_rgba(size);
        let alpha_at = |x: u32, y: u32| pixels[((y * size + x) * 4 + 3) as usize];

        assert_eq!(alpha_at(size / 2, size / 2), 255, "the centre should be solid");
        assert_eq!(alpha_at(0, 0), 0, "the corners should be clear");
        assert_eq!(alpha_at(size - 1, size - 1), 0);
    }

    #[test]
    fn the_icon_renders_at_every_size_a_platform_might_ask_for() {
        for size in [16u32, 24, 32, 48, 64, 256] {
            let pixels = icon_rgba(size);
            assert_eq!(pixels.len(), (size * size * 4) as usize, "size {size}");
            let centre = ((size / 2 * size + size / 2) * 4 + 3) as usize;
            assert_eq!(pixels[centre], 255, "size {size} should have a solid centre");
        }
    }

    #[test]
    fn a_one_pixel_icon_does_not_panic() {
        // Not a size anyone asks for, but the arithmetic divides by `size`.
        assert_eq!(icon_rgba(1).len(), 4);
    }
}
