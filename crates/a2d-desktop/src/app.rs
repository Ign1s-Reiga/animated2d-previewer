//! The window, its event loop, and the tray icon.
//!
//! Deliberately thin. Anything that can be decided without a window is decided
//! in [`crate::state`], [`crate::tray`] or [`crate::viewer`]; this module turns
//! platform events into calls on those and carries out the actions they return.
//! That split is what keeps the interesting behaviour testable on a machine
//! with no display.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

use a2d_core::{LoadReport, Vec2};
use a2d_pack::Manifest;
use a2d_render::{GpuContext, RenderError, Viewport};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, ResizeDirection, Window, WindowId, WindowLevel};

use crate::config::{
    absolute_path, has_manifest, is_dead_entry, Config, Place, WindowConfig, CENTER, CONFIG_VERSION, HEIGHTS,
    MAX_WINDOW, MIN_WINDOW, SPOTS,
};
use crate::edge::{self, EdgeZone};
use crate::pacing::{FrameClock, PacingStats};
use crate::state::{Action, ModelEntry, ViewerState};
use crate::switch::{OpenPackage, Step, Switch};
use crate::tray::{self, Tray, TrayCommand};
use crate::viewer::{take_or_open, LoadedModel, Viewer, ViewerError};

/// Crossfade applied when the user switches animation by hand.
const MANUAL_MIX: Duration = Duration::from_millis(150);
/// Crossfade into an idle variation.
const IDLE_MIX: Duration = Duration::from_millis(300);
/// The crossfade into a reaction a click starts.
const REACTION_MIX: Duration = Duration::from_millis(200);
/// Largest step the animation will take in one frame.
///
/// Without a cap, a machine waking from sleep or a blocked event loop would
/// hand over a delta of minutes and teleport the character mid-animation.
const MAX_FRAME_STEP: Duration = Duration::from_millis(100);

/// The animation step for a measured frame delta: smoothed by the clock, then
/// capped, so a long gap (a minimized window, a sleeping machine) is one
/// bounded step. `speed` scales the result: the animation's time, not the
/// clock's.
fn frame_dt(clock: &mut FrameClock, measured: Duration, speed: f32) -> Duration {
    clock.step(measured, MAX_FRAME_STEP).min(MAX_FRAME_STEP).mul_f32(speed)
}

/// The animation step for the first frame after a wait. That time says nothing
/// about the display, so the clock must not learn from it. A `still` character
/// takes it in full; anything else was started or resumed during the wait, or is
/// the first of the run, and goes on from now.
fn dt_after_wait(still: bool, measured: Duration, speed: f32) -> Duration {
    if still {
        frame_dt(&mut FrameClock::default(), measured, speed)
    } else {
        Duration::ZERO
    }
}

/// How frames are handed to the display: the present mode, and how many may wait.
///
/// At full rate two may wait, kept after measuring three on a 60 Hz DX12
/// composition swapchain: 60 s runs of 3592 frames showed 2 late frames at 2
/// and 6 at 3 without smoothing, 1 and 1 with it, which is inside run-to-run
/// noise. A third frame buys no measurable slack and adds a frame (16.7 ms) of
/// lag between a drag and the window following it. Smoothing, not queue depth,
/// is what evens out pacing.
///
/// At half rate only one may, so that asking for the next frame waits until the
/// display has taken the last (some Vulkan drivers insist on more, and then it
/// does not). `AutoVsync` may pick the relaxed mode there, which shows a frame
/// at once when a refresh went by without one: at half rate, every frame.
fn present_pacing(half_rate: bool) -> (wgpu::PresentMode, u32) {
    if half_rate {
        (wgpu::PresentMode::Fifo, 1)
    } else {
        (wgpu::PresentMode::AutoVsync, 2)
    }
}

/// When to draw a frame at half rate. `acquired` is when the display had taken
/// the previous one, at a refresh, and `last` is what this returned for that one.
/// Counted from its present instead, the time to draw would add up.
///
/// Anything between one refresh period and two after `acquired`, drawing
/// included, is shown at the second refresh; just over one leaves the most time
/// to draw. Where the display does not hold up the acquire, the distance from
/// `last` keeps the rate instead. It is a little under two periods, so that it
/// never takes over from the display when the reported rate is up to 2.5% low.
/// An unknown rate is taken as 60 Hz.
fn half_rate_draw_at(acquired: Instant, last: Option<Instant>, refresh_period: Option<Duration>) -> Instant {
    let period = refresh_period.unwrap_or(Duration::from_secs_f64(1.0 / 60.0));
    let at = acquired + period.mul_f64(1.1);
    last.map_or(at, |last| at.max(last + period.mul_f64(1.95)))
}

/// How many frames go by between two looks at the display's refresh rate, which
/// can change without any event reaching the window.
const REFRESH_CHECK: u64 = 128;

/// How often a sleeping viewer wakes to poll the tray, the exit deadline and
/// the window state. On Linux the tray menu gets its events from that poll
/// alone, and opening it takes several.
const IDLE_WAKE: Duration = Duration::from_millis(if cfg!(target_os = "linux") { 50 } else { 250 });

/// How often the share of the graphics memory is looked at. Once it was too small,
/// it took 0.7 s and more until the driver refused to draw.
const MEMORY_CHECK: Duration = Duration::from_millis(200);

/// How often changed settings are saved.
const AUTOSAVE: Duration = Duration::from_secs(5);

/// When to wake next if the viewer should sleep instead of drawing: while the
/// window is minimized, or the picture of a paused character is `still` the
/// right one. A hidden (scripted) run counts as visible; it draws straight from
/// `about_to_wait`.
///
/// Where the mouse `passes` through, no event tells that the pointer has come to the
/// character, so it is looked at more often.
fn idle_wake(minimized: bool, hidden: bool, still: bool, passes: bool, now: Instant) -> Option<Instant> {
    (still || (minimized && !hidden)).then(|| now + if passes && !minimized { STILL_STEP } else { IDLE_WAKE })
}

/// How long a window keeps the mouse after a turn of the wheel. A character that is
/// scaled down shrinks away from the pointer, and the next turns would go to the
/// program behind.
const SCROLL_HOLD: Duration = Duration::from_millis(500);

/// Whether the mouse passes through the window to what is behind it. `inside` says
/// whether the pointer is over the window; while nobody knows, or the window is
/// minimized, it stays as it `was`.
fn passes_mouse(was: bool, inside: Option<bool>, see_through: bool, takes: impl FnOnce() -> bool) -> bool {
    inside.map_or(was, |inside| inside && see_through && !takes())
}

/// The time between two steps of a character that is a still picture for now.
/// Its timers go on, so it cannot sleep, but it need not follow the display.
/// Short enough for the tray on Linux ([`IDLE_WAKE`]), and below [`MAX_FRAME_STEP`]
/// even where the wake is late, so that no time is lost.
const STILL_STEP: Duration = Duration::from_millis(50);

/// When to take the next step, if a `still` character need not take it yet.
fn still_wake(still: bool, last_frame: Instant, now: Instant) -> Option<Instant> {
    still.then(|| last_frame + STILL_STEP).filter(|at| *at > now)
}

/// The longest wait between two tries for a new graphics device.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// How long a viewer tries to go on as before, counted from the first of the losses
/// that came one after another. By then a driver should be installed.
const PATIENCE: Duration = Duration::from_secs(5 * 60);

/// Whether to draw on a new device after `waited` without a lasting one. While a
/// driver is being installed Windows offers `software` drawing instead, which would
/// stay for the rest of the run, so one that did not draw in software `before` waits.
fn good_enough(software: bool, before: bool, waited: Duration) -> bool {
    !software || before || waited >= PATIENCE
}

/// One try for a new graphics device.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Try {
    /// When the first try of the series was made.
    since: Instant,
    at: Instant,
    /// How long to wait after it.
    wait: Duration,
}

/// The try after `last`, where a graphics device was lost or could not be had.
///
/// The first comes at once. Then the wait doubles: a driver being installed is away
/// for a while, and where the memory ran out a new device is soon lost too. A new
/// series begins where a device has lasted for longer than the longest wait, or
/// where the computer was asleep.
fn next_try(last: Option<Try>, now: Instant) -> Try {
    match last {
        Some(Try { since, at, wait }) if now.saturating_duration_since(at) < LONGEST_WAIT => {
            Try { since, at: at + wait, wait: (2 * wait).min(LONGEST_WAIT) }
        }
        _ => Try { since: now, at: now, wait: Duration::from_secs(1) },
    }
}

/// The longest side a page may have where there is too little graphics memory for
/// pages of up to `largest`.
///
/// Windows allots each program a share of it. Once that falls below what the
/// program holds, the driver can soon no longer draw, and neither can a new device
/// with the same pages. A page of 4096 pixels takes 85 MB and its half 21 MB, which
/// looks the same unless the character is shown large. Below 1024 there is little
/// left to save.
/// shortcut: they stay small until the viewer is started again, and a character
/// without larger pages than 2048 gains nothing from the first step. Let them grow
/// back, or begin with what is held, if that is ever missed.
fn smaller_pages(largest: u32) -> u32 {
    if largest > 2048 {
        2048
    } else {
        1024
    }
}

/// The longest side a page may have on the next device, where the last one took
/// `largest` and was lost for the reason `why`.
fn page_limit(why: &str, largest: u32) -> u32 {
    // wgpu tells of it in words only.
    let out_of_memory = why.to_ascii_lowercase().contains("out of memory");
    if out_of_memory {
        smaller_pages(largest)
    } else {
        largest
    }
}

fn smaller_from_now_on(largest_page: u32) -> String {
    format!("graphics memory is short: texture pages have at most {largest_page} pixels a side from now on")
}

/// What a key does. Letters come as capitals while Caps Lock or Shift is on. With
/// any other of the `held` keys it means something else: Ctrl+C is not C, and
/// Ctrl+Shift+Esc opens the Task Manager.
fn shortcut(key: Key<&str>, held: ModifiersState) -> Option<TrayCommand> {
    if !(held - ModifiersState::SHIFT).is_empty() {
        return None;
    }
    Some(match key {
        Key::Named(NamedKey::Escape) => TrayCommand::Quit,
        Key::Named(NamedKey::Space) => TrayCommand::TogglePause,
        Key::Named(NamedKey::Tab) => TrayCommand::NextAnimation,
        Key::Character("m" | "M") => TrayCommand::NextModel,
        Key::Character("t" | "T") => TrayCommand::ToggleAlwaysOnTop,
        Key::Character("c" | "C") => TrayCommand::ToggleClickThrough,
        Key::Character("l" | "L") => TrayCommand::ToggleFollowCursor,
        Key::Character("r" | "R") => TrayCommand::ResetPlacement,
        Key::Character("f" | "F") => TrayCommand::ToggleFlip,
        _ => return None,
    })
}

/// Whether this program has a console window to itself, as it does when started
/// from Explorer. The window closes with the program.
pub fn has_own_console_window() -> bool {
    #[cfg(windows)]
    {
        crate::composition::has_own_console_window()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// How to run the viewer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    /// Packages to list. The first is the one shown and has to load; whatever
    /// else is there joins the model list, and is opened when picked.
    /// Empty, with nothing preloaded, reopens the model that was last active.
    pub packages: Vec<PathBuf>,
    /// Quit automatically after this long.
    ///
    /// For scripted screenshots, smoke tests and CI. It takes exactly the same
    /// shutdown path as quitting by hand, so settings are saved the same way —
    /// which is what makes it usable to *test* that path rather than a
    /// separate one that only tests itself.
    pub exit_after: Option<Duration>,
    /// Create the window invisible and unfocused.
    ///
    /// For scripted runs and tests, so a smoke test does not throw a window
    /// onto the desktop of whoever is running it. The event loop, device,
    /// surface, render, present, quit and save are the real ones, but the draw
    /// trigger is not: a hidden window gets no `RedrawRequested` on Windows, so
    /// hidden mode draws straight from `about_to_wait` instead. The visible
    /// trigger (`request_redraw` and `RedrawRequested`) is therefore not
    /// exercised by a hidden run.
    ///
    /// On Wayland winit cannot hide a window, so this has no effect there.
    pub hidden: bool,
    /// The arguments that make this program show a package, up to its path.
    /// The tray's "Open in new window" starts the program again with them.
    pub relaunch: Vec<String>,
}

/// What a character is called that has no manifest, or has not been read yet.
fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// The command that shows `package` in a viewer of its own.
fn another_viewer(program: &Path, relaunch: &[String], package: &Path) -> Command {
    let mut command = Command::new(program);
    command.args(relaunch).arg(package).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: no console pops up, and closing ours leaves it open.
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    }
    // Its own group: Ctrl+C or a closed terminal ends only the first viewer.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    /// Frames actually presented. Zero means the window never drew, which is a
    /// failure even when nothing errored.
    pub frames: u64,
    pub elapsed: Duration,
    /// The graphics backend that drew, e.g. `Dx12`. `none` if no window came up.
    pub backend: String,
    /// The composite alpha mode the surface was configured with, e.g.
    /// `PreMultiplied`. `Opaque` means the window background is not transparent.
    pub alpha_mode: String,
    /// Display refresh period the run was paced against, if the platform said.
    pub refresh_period: Option<Duration>,
    /// Presented frames that arrived more than half a refresh period late. Zero,
    /// and not measured, when `refresh_period` is `None` (unknown, or a hidden
    /// run with no display behind it).
    pub late_frames: u64,
    /// The longest gap between two presented frames.
    pub worst_interval: Duration,
}

impl RunSummary {
    /// One line describing frame pacing, for the CLI summary.
    pub fn pacing_line(&self) -> String {
        let worst = self.worst_interval.as_secs_f64() * 1000.0;
        match self.refresh_period {
            None => {
                format!("Frame pacing: late frames not measured (refresh rate unknown), worst interval {worst:.1} ms.")
            }
            Some(p) => format!(
                "Frame pacing: {} late {} (more than half a refresh behind at {:.1} Hz), worst interval {worst:.1} ms.",
                self.late_frames,
                if self.late_frames == 1 { "frame" } else { "frames" },
                1.0 / p.as_secs_f64()
            ),
        }
    }
}

/// Runs the viewer until the user quits.
///
/// Only the model on show is loaded. The others are listed by the name in their
/// manifest, or else by their file name.
///
/// The config supplies the remembered window placement and selection. The
/// decoders and importers sit above this crate in the dependency order (spec
/// §3), so the caller supplies `open`, which loads the package to be shown, at
/// start and, on another thread, for every switch. It may also hand over
/// `preloaded` models it built itself. The viewer never learns where a model
/// came from.
pub fn run_with(
    options: RunOptions,
    preloaded: Vec<LoadedModel>,
    open: OpenPackage,
    report: &mut LoadReport,
) -> Result<RunSummary, ViewerError> {
    let (mut config, config_report) = Config::load();
    report.absorb(config_report);

    // Forget what has been deleted, once, and write that down, so the same
    // missing path is not reported on every start.
    // Relative entries first: loaded models carry absolute paths, and an
    // entry that cannot match its own model is shown twice and loses its
    // settings.
    let migrated = config.migrate_relative_entries(has_manifest);
    let forgot = config.forget_dead_models(is_dead_entry, report);
    if migrated || forgot {
        if let Err(e) = config.save() {
            report.note(format!("settings could not be saved: {e}"));
        }
    }

    // Packages named on the command line come first, but remembered ones are
    // kept so the selector still lists everything the user has opened before.
    let mut paths: Vec<_> = options.packages.iter().map(|p| absolute_path(p)).collect();
    // What the caller named is what they want to see, not whichever model
    // the config last had active.
    let preferred = preloaded.first().map(|m| m.package_path.clone()).or_else(|| paths.first().cloned());
    for model in &config.models {
        if !paths.contains(&model.package) {
            paths.push(model.package.clone());
        }
    }

    // A preloaded model already covers its own path. Without this a remembered
    // package would be listed twice.
    paths.retain(|path| !preloaded.iter().any(|m| m.package_path == *path));

    let mut entries: Vec<_> = preloaded.iter().map(LoadedModel::entry).collect();
    for path in paths {
        match Manifest::read_from(&path) {
            Ok(manifest) => entries.push(ModelEntry::unopened(path, manifest.display_name, true)),
            // A model's folder, say, which `open` reads all the same, or tells what is wrong with it.
            Err(_) if path.exists() => entries.push(ModelEntry::unopened(path.clone(), file_name(&path), true)),
            Err(e) => report.note(format!("{} could not be loaded: {e}", path.display())),
        }
    }
    let mut kept = preloaded;

    let shown = loop {
        // Another character in its place would pass for the one asked for.
        if let Some(missing) = preferred.as_ref().filter(|p| !entries.iter().any(|m| m.package == **p)) {
            return Err(if entries.is_empty() {
                ViewerError::NoModels
            } else {
                ViewerError::NotOpened(missing.clone())
            });
        }
        let listed = |p: &PathBuf| entries.iter().any(|m| m.package == *p);
        let wanted = preferred
            .clone()
            .or_else(|| config.active_model().map(|m| m.package.clone()).filter(listed))
            .or_else(|| entries.first().map(|m| m.package.clone()))
            .ok_or(ViewerError::NoModels)?;
        match take_or_open(&mut kept, &wanted, &open, report) {
            Ok(model) => {
                if let Some(entry) = entries.iter_mut().find(|m| m.package == wanted) {
                    *entry = model.entry();
                }
                break model;
            }
            Err(e) => {
                report.note(format!("{} could not be loaded: {e}", wanted.display()));
                entries.retain(|m| m.package != wanted);
            }
        }
    };
    let state = ViewerState::from_config_preferring(&config, entries, preferred.as_deref());
    if let Some(shown) = state.active_model().filter(|_| state.is_stand_in()) {
        report.note(format!("the last character could not be opened; showing {} instead", shown.display_name));
    }

    let event_loop = EventLoop::with_user_event()
        .build()
        .map_err(|e| unsupported(format!("could not create an event loop: {e}")))?;
    // Poll rather than Wait: while the character plays there is always a next
    // frame to draw.
    event_loop.set_control_flow(ControlFlow::Poll);

    let menu_open = Arc::new(AtomicBool::new(false));
    let (click, clicks) = mpsc::channel();
    let (proxy, held_open) = (event_loop.create_proxy(), menu_open.clone());
    // One thread for the whole run: two would fill each other's gaps, and the
    // main loop would never get a turn. Without it the character stands still
    // behind the menu.
    let _ = std::thread::Builder::new()
        .spawn(move || request_menu_frames(&clicks, &held_open, |frame| proxy.send_event(frame).is_ok()));
    let held_open = menu_open.clone();
    tray::on_click(move || {
        held_open.store(true, Ordering::Relaxed);
        let _ = click.send(());
    });

    let started = Instant::now();
    let mut app = App {
        first: Some(shown),
        switch: Switch::new(open, kept),
        state,
        config,
        active: None,
        lost: None,
        next_try: None,
        tray: None,
        menu_open,
        last_frame: Instant::now(),
        clock: FrameClock::default(),
        stats: PacingStats::default(),
        last_present: None,
        half_rate_drawn: None,
        drawn: None,
        asleep: false,
        idle: Duration::ZERO,
        refresh_period: None,
        cursor: None,
        held_keys: ModifiersState::empty(),
        hovered: false,
        passes: false,
        unsynced: false,
        scrolled: None,
        edge_cursor: None,
        resizing: false,
        resize_unsupported: false,
        report: std::mem::take(report),
        exit_after: options.exit_after,
        hidden: options.hidden,
        relaunch: options.relaunch,
        program: std::env::current_exe().unwrap_or_default(),
        opened: Vec::new(),
        deadline: None,
        active_since: None,
        frames: 0,
        saved: false,
        autosave_at: started + AUTOSAVE,
        memory_check_at: started,
        backend: "none".to_string(),
        alpha_mode: "none".to_string(),
        failure: None,
    };
    let result = event_loop.run_app(&mut app);
    app.check_opened();
    *report = std::mem::take(&mut app.report);
    // A run that ended without passing through a quit path — a platform error,
    // say — still gets its settings written.
    app.save_config(report);
    result.map_err(|e| unsupported(format!("the event loop failed: {e}")))?;
    if let Some(failure) = app.failure.take() {
        return Err(failure);
    }
    // Time spent drawing, falling back to the whole run if a window never came
    // up. Counting start-up, or time asleep, would report a
    // frame rate the viewer never had.
    let elapsed = app.active_since.map_or_else(|| started.elapsed(), |at| at.elapsed()).saturating_sub(app.idle);
    Ok(RunSummary {
        frames: app.frames,
        elapsed,
        backend: app.backend,
        alpha_mode: app.alpha_mode,
        refresh_period: app.refresh_period,
        late_frames: app.stats.late_frames,
        worst_interval: app.stats.worst_interval,
    })
}

/// Takes out the viewers that have ended, and returns those that failed.
fn take_failed(opened: &mut Vec<(usize, Child)>) -> Vec<(usize, ExitStatus)> {
    let mut failed = Vec::new();
    opened.retain_mut(|(index, viewer)| {
        let Ok(Some(status)) = viewer.try_wait() else { return true };
        if !status.success() {
            failed.push((*index, status));
        }
        false
    });
    failed
}

/// Asks for one frame while the tray menu is open. Dropping it says the frame is
/// done.
struct MenuFrame(#[allow(dead_code)] mpsc::Sender<()>);

/// Left free between two menu frames. Windows handles sent events before mouse
/// and keyboard input, and the main loop goes on only once no event is waiting,
/// so without a gap the menu would not respond and could not end.
const MENU_FRAME_GAP: Duration = Duration::from_millis(8);

/// After each click, sends one [`MenuFrame`] after another until `open` is
/// cleared. Returns when `send` fails.
///
/// On Windows an open tray menu runs its own message loop. That one never gets
/// to `about_to_wait` and delivers no redraw requests, but it does deliver
/// events sent through the event loop's proxy.
fn request_menu_frames(clicks: &mpsc::Receiver<()>, open: &AtomicBool, send: impl Fn(MenuFrame) -> bool) {
    while clicks.recv().is_ok() {
        while open.load(Ordering::Relaxed) {
            let (frame, done) = mpsc::channel();
            if !send(MenuFrame(frame)) {
                return;
            }
            let _ = done.recv();
            std::thread::sleep(MENU_FRAME_GAP);
        }
    }
}

fn unsupported(message: String) -> ViewerError {
    ViewerError::Render(RenderError::Unsupported(message))
}

/// Everything that only exists once a window does.
///
/// The device is requested *from* the surface rather than before it: an adapter
/// chosen without knowing the surface may not be able to present to it, and a
/// surface made by a different `Instance` than the device cannot be used at all.
///
/// Field order is drop order. The surface goes first, then the composition it
/// was made from, and the window last, which is what DirectComposition needs.
struct Active {
    surface: wgpu::Surface<'static>,
    composition: Option<CompositionGuard>,
    window: Arc<Window>,
    format: wgpu::TextureFormat,
    surface_config: wgpu::SurfaceConfiguration,
    viewer: Viewer,
    loss: Loss,
}

/// What is left of [`Active`] until there is a new graphics device.
struct Lost {
    window: Arc<Window>,
    /// Whether the window was made for a composition, which it then needs again.
    composited: bool,
    /// Whether the lost device was a software one.
    software: bool,
    /// The character on show, if it still has its pixels.
    model: Option<LoadedModel>,
    /// The longest side its pages may have on the next device.
    largest_page: u32,
}

/// Why a graphics device cannot be used any more, once that is so.
type Loss = Arc<OnceLock<String>>;

/// Notes when `device` cannot be used any more: it was lost, because its driver was
/// updated or has crashed, or something went wrong on it that nobody asked about,
/// as where its memory runs out. By default wgpu panics at that, and at nearly every
/// call after a loss, which in the event loop freezes the window for good.
fn watch(device: &wgpu::Device) -> Loss {
    let loss = Loss::default();
    let noted = loss.clone();
    device.set_device_lost_callback(move |_, why| {
        let _ = noted.set(why);
    });
    let noted = loss.clone();
    device.on_uncaptured_error(Box::new(move |e| {
        let _ = noted.set(e.to_string());
    }));
    loss
}

/// Gives the device a little to do, so that its loss is noticed. DirectX tells of
/// it only when something is made, Vulkan when something is submitted.
fn ask_for_loss(gpu: &GpuContext) {
    let usage = wgpu::BufferUsages::COPY_DST;
    let tiny = wgpu::BufferDescriptor { label: None, size: 4, usage, mapped_at_creation: false };
    drop(gpu.device.create_buffer(&tiny));
    gpu.queue.submit([]);
}

fn is_software(gpu: &GpuContext) -> bool {
    gpu.adapter.get_info().device_type == wgpu::DeviceType::Cpu
}

/// A window, the surface presenting into it, and a device that can draw there.
struct Target {
    surface: wgpu::Surface<'static>,
    composition: Option<CompositionGuard>,
    window: Arc<Window>,
    gpu: GpuContext,
    loss: Loss,
}

/// A [`Target`] whose surface has been configured once.
struct Opened {
    target: Target,
    format: wgpu::TextureFormat,
    surface_config: wgpu::SurfaceConfiguration,
}

/// Whether a surface format takes the renderer's colours as they are.
fn is_plain(format: wgpu::TextureFormat) -> bool {
    matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm)
}

/// Picks a format and alpha mode and configures the surface for the first time.
///
/// Errors are captured with error scopes and returned: left alone, they would
/// count as a lost device (see [`watch`]). On the composition path this configure
/// is where the swapchain is really created, so a failure here has to reach the
/// caller as a value for the fallback to run.
fn configure_first(
    target: &Target,
    half_rate: bool,
) -> Result<(wgpu::TextureFormat, wgpu::SurfaceConfiguration), String> {
    let caps = target.surface.get_capabilities(&target.gpu.adapter);
    if caps.formats.is_empty() {
        return Err("the surface offers no usable texture format".into());
    }
    // The renderer writes encoded colours, so an sRGB target would encode them
    // twice, and a floating-point one would be read as linear light.
    let format = caps.formats.iter().copied().find(|f| is_plain(*f)).unwrap_or(caps.formats[0]);

    // The renderer writes premultiplied alpha, so ask the compositor to
    // treat it that way. Falling back to opaque loses transparency but is
    // better than refusing to open at all.
    let alpha_mode = [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::PostMultiplied]
        .into_iter()
        .find(|m| caps.alpha_modes.contains(m))
        .or_else(|| caps.alpha_modes.first().copied())
        .unwrap_or(wgpu::CompositeAlphaMode::Opaque);

    let size = target.window.inner_size();
    let limit = target.gpu.device.limits().max_texture_dimension_2d.max(1);
    let (present_mode, desired_maximum_frame_latency) = present_pacing(half_rate);
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        // Never past what the device can make, which is an error.
        width: size.width.clamp(1, limit),
        height: size.height.clamp(1, limit),
        present_mode,
        desired_maximum_frame_latency,
        alpha_mode,
        view_formats: vec![],
    };

    let device = &target.gpu.device;
    let filters = [wgpu::ErrorFilter::Validation, wgpu::ErrorFilter::OutOfMemory, wgpu::ErrorFilter::Internal];
    for filter in filters {
        device.push_error_scope(filter);
    }
    target.surface.configure(device, &config);
    // One pop per push. Native wgpu resolves these immediately; blocking is how
    // the rest of this crate already waits on wgpu futures.
    let mut failure = None;
    for _ in filters {
        if let Some(e) = pollster::block_on(device.pop_error_scope()) {
            failure.get_or_insert(e.to_string());
        }
    }
    match failure {
        Some(e) => Err(format!("configuring the surface failed: {e}")),
        None => Ok((format, config)),
    }
}

#[cfg(windows)]
type CompositionGuard = crate::composition::Composition;
/// Only Windows has a composition step; elsewhere this is never `Some`.
#[cfg(not(windows))]
type CompositionGuard = std::convert::Infallible;

/// Publishes a DirectComposition tree after a (re)configure. wgpu never does,
/// and without it the first frame, or the new size, does not show.
#[cfg(windows)]
fn commit(composition: &Option<CompositionGuard>, report: &mut LoadReport) {
    if let Some(Err(e)) = composition.as_ref().map(crate::composition::Composition::commit) {
        report.note(e);
    }
}

#[cfg(not(windows))]
fn commit(_composition: &Option<CompositionGuard>, _report: &mut LoadReport) {}

/// The bytes of graphics memory this program may hold at the moment and those it
/// does, where that can be told.
#[cfg(windows)]
fn graphics_memory(adapter: &wgpu::Adapter) -> Option<(u64, u64)> {
    crate::composition::graphics_memory(adapter)
}

#[cfg(not(windows))]
fn graphics_memory(_adapter: &wgpu::Adapter) -> Option<(u64, u64)> {
    None
}

/// The pointer in physical screen pixels. Windows asks the system, since a
/// click-through window gets no pointer events.
#[cfg(windows)]
fn global_cursor() -> Option<(i32, i32)> {
    crate::composition::cursor_position()
}

/// Elsewhere there is no global query: the caller falls back to the last
/// position the window itself saw.
#[cfg(not(windows))]
fn global_cursor() -> Option<(i32, i32)> {
    None
}

/// `at`, or a place beside it if a window of `size` would hide another viewer there, or
/// be hidden by one. A place that is `remembered` is left only for one that stands on
/// that very spot.
#[cfg(windows)]
fn free_place(event_loop: &ActiveEventLoop, at: (i32, i32), size: winit::dpi::Size, remembered: bool) -> (i32, i32) {
    let others = crate::composition::other_viewers();
    if remembered && !others.iter().any(|other| other.0 == at) {
        return at;
    }
    let on = |screen: &winit::monitor::MonitorHandle| {
        let size: (u32, u32) = size.to_physical::<u32>(screen.scale_factor()).into();
        let screen = (screen.position().into(), screen.size().into());
        let middle = (at.0.saturating_add(size.0 as i32 / 2), at.1.saturating_add(size.1 as i32 / 2));
        (edge::overlap((at, size), screen), edge::point_in_rect(middle, screen.0, screen.1), size)
    };
    let screen = event_loop.available_monitors().filter(|screen| on(screen).0).max_by_key(|screen| on(screen).1);
    let area = screen.and_then(|screen| Some((on(&screen).2, crate::composition::work_area(&screen)?)));
    area.map_or(at, |(size, area)| edge::beside((at, size), area, &others))
}

fn resize_direction(zone: EdgeZone) -> ResizeDirection {
    match zone {
        EdgeZone::North => ResizeDirection::North,
        EdgeZone::South => ResizeDirection::South,
        EdgeZone::East => ResizeDirection::East,
        EdgeZone::West => ResizeDirection::West,
        EdgeZone::NorthEast => ResizeDirection::NorthEast,
        EdgeZone::NorthWest => ResizeDirection::NorthWest,
        EdgeZone::SouthEast => ResizeDirection::SouthEast,
        EdgeZone::SouthWest => ResizeDirection::SouthWest,
    }
}

fn cursor_icon(zone: EdgeZone) -> CursorIcon {
    match zone {
        EdgeZone::East | EdgeZone::West => CursorIcon::EwResize,
        EdgeZone::North | EdgeZone::South => CursorIcon::NsResize,
        EdgeZone::NorthEast | EdgeZone::SouthWest => CursorIcon::NeswResize,
        EdgeZone::NorthWest | EdgeZone::SouthEast => CursorIcon::NwseResize,
    }
}

struct App {
    /// The model to show, moved into the viewer once a device exists.
    first: Option<LoadedModel>,
    switch: Switch,
    state: ViewerState,
    config: Config,
    active: Option<Active>,
    /// Set while there is no graphics device for the window.
    lost: Option<Lost>,
    /// The last or next try for a new one; see [`next_try`].
    next_try: Option<Try>,
    tray: Option<Tray>,
    /// Set by a click on the tray icon and cleared by the main loop, which does
    /// not run while the menu is open.
    menu_open: Arc<AtomicBool>,
    last_frame: Instant,
    /// Smooths the measured frame delta against the display refresh period.
    clock: FrameClock,
    stats: PacingStats,
    /// When the last frame was presented, for the late-frame statistics. `None`
    /// after a wait, when the next animation step is [`dt_after_wait`].
    last_present: Option<Instant>,
    /// When the last frame at half rate was meant to be drawn.
    half_rate_drawn: Option<Instant>,
    /// What the last frame was drawn from, if nothing moves; see [`App::picture`].
    drawn: Option<(ViewerState, Viewport, bool)>,
    /// Whether the event loop is waiting without the character's time going on.
    asleep: bool,
    /// Time spent asleep, left out of the run's frame rate.
    idle: Duration,
    /// Refresh period of the monitor the window is on, when known.
    refresh_period: Option<Duration>,
    /// Cursor position in physical pixels. Tracked because a drag needs it and
    /// button events do not carry it.
    cursor: Option<Vec2>,
    /// Which of Shift, Ctrl, Alt and the Windows key are down.
    held_keys: ModifiersState,
    /// Whether the pointer is over the window and the mouse is for it, for the hover
    /// tint.
    hovered: bool,
    /// Whether the pointer is over an empty part of the window, which leaves the mouse
    /// to the program behind it.
    passes: bool,
    /// Whether the window could not be told the current state yet, being minimized.
    unsynced: bool,
    /// When the wheel was last turned over the window.
    scrolled: Option<Instant>,
    /// The resize cursor currently set, so it is only changed on a transition.
    edge_cursor: Option<EdgeZone>,
    /// A native resize is in progress: no `CursorMoved` arrives meanwhile, so
    /// the cursor icon must be left alone.
    resizing: bool,
    /// The platform refused a native resize; zones are off for the run.
    resize_unsupported: bool,
    report: LoadReport,
    /// How long to run for, when a run is time-limited.
    ///
    /// Measured from when the window is up rather than from process start:
    /// creating a device and uploading textures can take seconds on a cold
    /// start, and a deadline ticking through that would quit before the first
    /// frame was ever drawn.
    exit_after: Option<Duration>,
    /// Whether the window is created invisible and unfocused.
    hidden: bool,
    relaunch: Vec<String>,
    /// This program, asked for at the start: Linux loses the path once a newer
    /// build replaces the file.
    program: PathBuf,
    /// The viewers opened from the tray, by the character's index.
    opened: Vec<(usize, Child)>,
    /// The instant that deadline falls due, once there is a window.
    deadline: Option<Instant>,
    /// When the window came up, so the reported frame rate measures drawing
    /// rather than start-up.
    active_since: Option<Instant>,
    /// Frames presented so far.
    frames: u64,
    /// Whether settings have already been written, so the belt-and-braces save
    /// after the loop does not overwrite them with a torn-down state.
    saved: bool,
    /// When to look for changed settings again.
    autosave_at: Instant,
    /// When to look next at the share of the graphics memory.
    memory_check_at: Instant,
    /// Backend and alpha mode of the surface in use, for the run summary.
    backend: String,
    alpha_mode: String,
    /// Why the window could not be brought up, if it could not. Returned from
    /// `run_with` so a failed start is an error and not a run that drew nothing.
    failure: Option<ViewerError>,
}

impl App {
    /// Re-reads the refresh period of the monitor the window is on.
    ///
    /// Smoothing is off for hidden runs: they draw from `about_to_wait` with no
    /// display behind them, so there is no vsync to smooth against.
    fn update_refresh(&mut self) {
        let Some(active) = &self.active else { return };
        let period = active
            .window
            .current_monitor()
            .and_then(|m| m.refresh_rate_millihertz())
            // Windows reports 0 or 1 for "hardware default"; anything outside a
            // plausible range is treated as unknown rather than believed.
            .filter(|mhz| (20_000..=1_000_000).contains(mhz))
            .map(|mhz| Duration::from_secs_f64(1000.0 / f64::from(mhz)));
        // A hidden run draws with no display behind it: nothing to smooth
        // against and no meaningful late-frame count.
        let period = if self.hidden { None } else { period };
        self.refresh_period = period;
        self.clock.set_period(period.map(|p| p * self.refreshes_per_frame()));
    }

    /// Brings the open window in line with a change of the half-rate option.
    fn apply_half_rate(&mut self) {
        let half_rate = self.state.half_rate();
        let Some(active) = &mut self.active else { return };
        let config = &mut active.surface_config;
        (config.present_mode, config.desired_maximum_frame_latency) = present_pacing(half_rate);
        let (w, h) = (config.width, config.height);
        self.resize(w, h);
        // DirectX adds a place to the frame queue when the latency goes up, but
        // leaves taking one away to the program when it goes down. A frame that
        // is asked for and never shown does not give its place back.
        if let Some(active) = self.active.as_ref().filter(|a| half_rate && a.viewer.gpu().backend == "Dx12") {
            drop(active.surface.get_current_texture());
        }
        self.update_refresh();
    }

    fn refreshes_per_frame(&self) -> u32 {
        if self.state.half_rate() {
            2
        } else {
            1
        }
    }

    /// Brings up the window, the device and the viewer, in that order.
    fn open_window(
        &self,
        event_loop: &ActiveEventLoop,
        no_redirection_bitmap: bool,
    ) -> Result<Arc<Window>, ViewerError> {
        // Where this model last stood, else where the last window was.
        let last = &self.config.window;
        let own = self.state.place();
        let Place { position, size: (w, h) } = own.unwrap_or(Place { position: last.position, size: last.size });
        // A version-1 config holds a physical size; later ones a logical one.
        let physical = own.is_none() && last.size_is_physical;
        let inner_size: winit::dpi::Size =
            if physical { PhysicalSize::new(w, h).into() } else { LogicalSize::new(w, h).into() };
        let attributes = Window::default_attributes()
            .with_title(self.state.title())
            // Frameless and transparent: the character *is* the window.
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(true)
            // A drag can then never leave what the config would clamp to.
            .with_min_inner_size(LogicalSize::new(MIN_WINDOW, MIN_WINDOW))
            .with_max_inner_size(LogicalSize::new(MAX_WINDOW, MAX_WINDOW))
            // Neither shown nor focused when hidden: `with_active(false)` alone
            // still shows the window, it just declines to take the focus.
            .with_visible(!self.hidden)
            .with_active(!self.hidden)
            .with_inner_size(inner_size);
        #[cfg(windows)]
        let attributes = {
            use winit::platform::windows::WindowAttributesExtWindows;
            // One that is not seen is in nobody's way.
            let class = if self.hidden { "Animated2D hidden viewer" } else { crate::composition::WINDOW_CLASS };
            let attributes = attributes.with_class_name(class);
            attributes.with_no_redirection_bitmap(no_redirection_bitmap)
        };
        #[cfg(not(windows))]
        let _ = no_redirection_bitmap;

        let window = Arc::new(
            event_loop.create_window(attributes).map_err(|e| unsupported(format!("could not create a window: {e}")))?,
        );
        // A place on a screen that is no longer there would open out of reach.
        let shows = |at: &(i32, i32)| {
            let mut screens = event_loop.available_monitors().peekable();
            screens.peek().is_none()
                || screens.any(|screen| {
                    let size = inner_size.to_physical::<u32>(screen.scale_factor());
                    edge::overlap((*at, size.into()), (screen.position().into(), screen.size().into()))
                })
        };
        let position = position.filter(shows);
        // Characters without a place of their own would open on top of each other: all
        // where the last window was, or where the system puts them, a little apart.
        #[cfg(windows)]
        let position = if self.hidden {
            position
        } else {
            let remembered = own.is_some() && position.is_some();
            let placed = || window.outer_position().ok().map(Into::into);
            position.or_else(placed).map(|at| free_place(event_loop, at, inner_size, remembered))
        };
        if let Some((x, y)) = position {
            window.set_outer_position(PhysicalPosition::new(x, y));
            // The window was created on the primary monitor; moving it to one
            // with another scale factor makes Windows rescale it. A physical
            // size from a version-1 config is asked for again, now it is there.
            if physical {
                let _ = window.request_inner_size(PhysicalSize::new(w, h));
            }
        }
        Ok(window)
    }

    /// The ordinary route: a surface bound to the window handle.
    fn open_plain(&self, window: Arc<Window>) -> Result<Opened, ViewerError> {
        // One instance for both: a surface is only valid with a device from
        // the same instance, and mismatching them fails at the first draw with
        // a bare "surface does not exist" rather than at creation.
        let instance = GpuContext::new_instance();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| unsupported(format!("could not create a window surface: {e}")))?;
        let gpu = GpuContext::for_surface(instance, &surface)?;
        let loss = watch(&gpu.device);
        let target = Target { surface, composition: None, window, gpu, loss };
        let (format, surface_config) = configure_first(&target, self.state.half_rate()).map_err(unsupported)?;
        Ok(Opened { target, format, surface_config })
    }

    /// Windows: a surface presenting through a DirectComposition visual, the
    /// only way to a premultiplied-alpha swapchain there. The window must have no
    /// redirection bitmap. The error says which step failed, for the report; the
    /// caller falls back to [`Self::open_plain`].
    ///
    /// The first configure happens here, not in the caller, because that is
    /// where wgpu actually creates the composition swapchain. Its failure must
    /// come back as an `Err` so the fallback runs.
    #[cfg(windows)]
    fn open_composited(&self, window: Arc<Window>) -> Result<Opened, String> {
        // No other backend can present through DirectComposition.
        let instance = GpuContext::dx12_instance();
        let (surface, composition) = crate::composition::create_surface(&instance, &window)?;
        let gpu = match GpuContext::for_surface(instance, &surface) {
            Ok(gpu) => gpu,
            Err(e) => {
                // Surface, then composition, then the window (dropped last as
                // a parameter): the order DirectComposition needs.
                drop(surface);
                drop(composition);
                return Err(e.to_string());
            }
        };
        // From here the fields of `Target` drop in declaration order on any
        // early return: surface, composition, window.
        let loss = watch(&gpu.device);
        let target = Target { surface, composition: Some(composition), window, gpu, loss };
        let (format, surface_config) = configure_first(&target, self.state.half_rate())?;
        Ok(Opened { target, format, surface_config })
    }

    #[cfg(not(windows))]
    fn open_composited(&self, _window: Arc<Window>) -> Result<Opened, String> {
        Err("only Windows has DirectComposition".into())
    }

    /// Brings up the window, the device and the viewer, in that order.
    fn activate(&mut self, event_loop: &ActiveEventLoop) -> Result<Active, ViewerError> {
        #[cfg(windows)]
        let window = self.open_window(event_loop, true).map_err(|e| e.to_string());
        #[cfg(windows)]
        let (opened, fallback_reason) = match window.and_then(|window| self.open_composited(window)) {
            Ok(opened) => (opened, None),
            // The failed window and composition were dropped inside, so the
            // fallback starts from nothing: a window created *without* the
            // no-redirection-bitmap flag, which an HWND swapchain needs.
            Err(reason) => match self.open_window(event_loop, false).and_then(|window| self.open_plain(window)) {
                Ok(opened) => (opened, Some(reason)),
                Err(e) => {
                    // Do not lose why the better path was abandoned.
                    self.report.note(format!("DirectComposition was unavailable ({reason})"));
                    return Err(e);
                }
            },
        };
        #[cfg(not(windows))]
        let (opened, fallback_reason): (Opened, Option<String>) =
            (self.open_plain(self.open_window(event_loop, false)?)?, None);
        let alpha_mode = opened.surface_config.alpha_mode;

        if !is_plain(opened.format) {
            let format = opened.format;
            self.report.note(format!("this surface offers no plain 8-bit format ({format:?}); colours may be off"));
        }
        if let Some(reason) = &fallback_reason {
            self.report.note(format!("DirectComposition was unavailable ({reason}); using a plain window surface"));
        }
        if alpha_mode == wgpu::CompositeAlphaMode::Opaque {
            let why = match &fallback_reason {
                Some(reason) => format!("DirectComposition unavailable: {reason}"),
                None => "the platform offers nothing else".to_string(),
            };
            self.report.note(format!(
                "this compositor offers no transparent surface mode on {} ({why}); the window background will be opaque",
                opened.target.gpu.backend
            ));
        }
        let model = self.first.take().ok_or(ViewerError::NoModels)?;
        self.show_in(opened, model)
    }

    /// Shows `model` in a window that has just been opened, playing the pick.
    fn show_in(&mut self, opened: Opened, mut model: LoadedModel) -> Result<Active, ViewerError> {
        if let Err(e) = model.start(&self.state) {
            self.report.note(format!("the picked animation or skin could not be started: {e}"));
        }
        let Opened { target, format, surface_config } = opened;
        let alpha_mode = surface_config.alpha_mode;
        self.backend = target.gpu.backend.clone();
        self.alpha_mode = format!("{alpha_mode:?}");
        commit(&target.composition, &mut self.report);

        // `target` is not destructured into locals, because locals drop in
        // reverse order. Only the device moves out (a partial move), into the
        // viewer; the other fields stay in `target` and an early return drops
        // them in declaration order: surface, composition, window.
        // wgpu may panic where it waits for the upload and the device is lost.
        // shortcut: the model goes with it, so one that cannot be opened again is
        // gone. Hand it back if that is ever seen.
        let viewer = catch_unwind(AssertUnwindSafe(|| Viewer::new(target.gpu, model)));
        let viewer = viewer.map_err(|_| unsupported("the character could not be uploaded".into()))??;

        Ok(Active {
            surface: target.surface,
            composition: target.composition,
            window: target.window,
            format,
            surface_config,
            viewer,
            loss: target.loss,
        })
    }

    /// Makes the pages smaller once the viewer holds more graphics memory than its
    /// share, before the driver refuses to draw.
    fn fit_memory(&mut self) {
        let now = Instant::now();
        if now < self.memory_check_at {
            return;
        }
        self.memory_check_at = now + MEMORY_CHECK;
        let Some(active) = &mut self.active else { return };
        let gpu = active.viewer.gpu();
        let largest_page = smaller_pages(gpu.largest_page);
        let too_much = || graphics_memory(&gpu.adapter).is_some_and(|(share, held)| held > share);
        if largest_page < gpu.largest_page && too_much() {
            self.report.note(smaller_from_now_on(largest_page));
            self.switch.start_over();
            active.viewer.limit_pages(largest_page);
        }
    }

    /// Once the graphics device is lost, tries for another for the same window and
    /// shows the character there again. Returns whether there is none for now, or
    /// an error once it is of no use to go on.
    fn recover(&mut self) -> Result<bool, ViewerError> {
        let now = Instant::now();
        if let Some(active) = self.active.take_if(|active| active.loss.get().is_some()) {
            let why = active.loss.get().map_or(Vec::new(), |why| why.split_whitespace().collect()).join(" ");
            self.report.note(format!("the graphics device was lost ({why}); a new one is asked for"));
            let next = next_try(self.next_try, now);
            self.next_try = Some(next);
            let largest_page = page_limit(&why, active.viewer.gpu().largest_page);
            if largest_page < active.viewer.gpu().largest_page {
                self.report.note(smaller_from_now_on(largest_page));
                self.switch.start_over(); // it may fit now
            } else if let Some(index) = self.switch.give_up_upload() {
                // It may be what took the last of the memory.
                self.mark_failed(index, true);
                self.report.note("the character that was being opened then is given up");
            }
            self.drawn = None;
            self.asleep = true; // so that the wait is left out of the animation and the frame rate
            let composited = active.composition.is_some();
            let software = is_software(active.viewer.gpu());
            // The rest of it goes here, in the order of its fields. A window takes
            // no second surface or composition as long as it has the first.
            let Active { surface, composition, window, viewer, .. } = active;
            drop((surface, composition));
            let model = Some(viewer.into_model()).filter(|model| !model.reopenable);
            self.lost = Some(Lost { window, composited, software, model, largest_page });
            // Every device was lost soon after it was opened.
            if now.saturating_duration_since(next.since) >= PATIENCE {
                return Err(unsupported(format!("every new one was soon lost as well ({why})")));
            }
        }
        let due = self.next_try.is_none_or(|next| next.at <= now);
        let Some(mut lost) = self.lost.take_if(|_| due) else { return Ok(self.lost.is_some()) };
        let next = next_try(self.next_try, now);
        let waited = now.saturating_duration_since(next.since);
        match self.open_again(&mut lost, waited) {
            Ok(active) => {
                self.active = Some(active);
                Ok(false)
            }
            Err(e) => {
                self.lost = Some(lost);
                if waited >= PATIENCE {
                    return Err(e);
                }
                self.report.note(format!("could not go on at first: {e}"));
                self.next_try = Some(next);
                Ok(true)
            }
        }
    }

    /// Tries once to go on with what is left, from the start of the picked animation.
    fn open_again(&mut self, lost: &mut Lost, waited: Duration) -> Result<Active, ViewerError> {
        let window = lost.window.clone();
        let mut opened =
            if lost.composited { self.open_composited(window).map_err(unsupported)? } else { self.open_plain(window)? };
        let gpu = &mut opened.target.gpu;
        gpu.largest_page = gpu.largest_page.min(lost.largest_page);
        let software = is_software(&opened.target.gpu);
        if !good_enough(software, lost.software, waited) {
            return Err(unsupported("only software drawing is on offer".into()));
        }
        let model = match (lost.model.take(), self.state.active_model()) {
            (Some(model), _) => model,
            (None, Some(entry)) => self.switch.open_again(&entry.package)?,
            (None, None) => return Err(ViewerError::NoModels),
        };
        let active = self.show_in(opened, model)?;
        if software && !lost.software {
            self.report.note("no graphics card came back; drawing goes on in software, which is slow");
        }
        Ok(active)
    }

    fn viewport(&self) -> Viewport {
        let Some(active) = &self.active else { return Viewport::new(1, 1) };
        Viewport {
            width: active.surface_config.width.max(1),
            height: active.surface_config.height.max(1),
            scale_factor: active.window.scale_factor() as f32,
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let Some(active) = &mut self.active else { return };
        // Never configure past what the device can make: that would count as a loss.
        let limit = active.viewer.gpu().device.limits().max_texture_dimension_2d.max(1);
        active.surface_config.width = width.min(limit);
        active.surface_config.height = height.min(limit);
        active.surface.configure(&active.viewer.gpu().device, &active.surface_config);
        commit(&active.composition, &mut self.report);
        self.drawn = None; // configuring may drop the picture, also at the same size
    }

    /// The pointer in physical pixels from the window's client-area origin.
    /// It may lie outside the window: following the pointer anywhere on the
    /// desktop is intended. `None` when the option is off, the window is
    /// minimized (its coordinates are not a real position), or no position is
    /// known.
    fn pointer_in_window(&self) -> Option<Vec2> {
        if !self.state.follow_cursor() {
            return None;
        }
        let active = self.active.as_ref()?;
        if active.window.is_minimized() == Some(true) {
            return None;
        }
        if let (Some(global), Ok(origin)) = (global_cursor(), active.window.inner_position()) {
            return Some(crate::viewer::client_pointer(global, (origin.x, origin.y)));
        }
        self.cursor
    }

    /// All that decides what is drawn while nothing moves by itself, not even
    /// toward the pointer: the viewer is paused, or the character is a still
    /// picture. `None` while the character plays.
    fn picture(&self) -> Option<(ViewerState, Viewport, bool)> {
        let still = self.state.is_paused() || self.active.as_ref().is_some_and(|a| a.viewer.is_still());
        still.then(|| (self.state.clone(), self.viewport(), self.hovered))
    }

    fn redraw(&mut self) {
        // Without a device nothing can be drawn until the main loop has seen to it.
        if self.active.as_ref().is_none_or(|active| active.loss.get().is_some()) {
            return;
        }
        // Backstop: a redraw requested elsewhere (hover, a move) while the
        // window is minimized must not advance or draw the model either.
        if !self.hidden && self.active.as_ref().is_some_and(|a| a.window.is_minimized() == Some(true)) {
            return;
        }
        self.drawn = None; // until this frame is presented, so that a failed one is tried again
        if self.frames % REFRESH_CHECK == 0 {
            self.update_refresh();
        }
        let now = Instant::now();
        let measured = now.duration_since(self.last_frame);
        let dt = if self.last_present.is_some() {
            frame_dt(&mut self.clock, measured, self.state.speed())
        } else {
            dt_after_wait(self.picture().is_some(), measured, self.state.speed())
        };
        self.last_frame = now;

        let paused = self.state.is_paused();
        let selected = self.state.animation_name().map(str::to_string);
        let viewport = self.viewport();
        let (scale, offset, flip) = (self.state.scale(), self.state.offset(), self.state.flip_x());
        let pointer = self.pointer_in_window();
        let follow = self.state.follow_cursor();
        let (hovered, click_through) = (self.hovered, self.state.click_through());
        let Some(active) = &mut self.active else { return };

        // The viewer applies these in `update` through `viewer::step_model`
        // (scale, look target, update), then `render` emits.
        let camera = active.viewer.camera(viewport, scale, offset, flip);
        active.viewer.set_frame_inputs(crate::viewer::FrameInputs { pointer, follow, flip_x: flip, camera, viewport });

        match active.viewer.update(dt, paused) {
            Ok(Some(variation)) => {
                // Play the variation; the viewer knows what follows it.
                if let Err(e) = active.viewer.start_idle_variation(&variation, selected.as_deref(), IDLE_MIX) {
                    self.report.note(format!("idle variation {variation:?} could not start: {e}"));
                }
            }
            Ok(None) => {}
            Err(e) => self.report.note(format!("update failed: {e}")),
        }
        // Follow a handover: the selector shows what is playing, while the pick
        // (what Tab continues from and the config remembers) stays the user's.
        if self.state.note_shown(active.viewer.shown_animation()) {
            if let Some(tray) = &mut self.tray {
                tray.sync(&self.state);
            }
        }

        let frame = match active.surface.get_current_texture() {
            Ok(frame) => frame,
            // Routine and self-correcting: the compositor was busy this frame.
            Err(wgpu::SurfaceError::Timeout) => return,
            // Anything else means the swapchain no longer matches the window --
            // a resize, a display change, a driver reset, or a cold start where
            // it was not ready yet. Reconfiguring and drawing next frame is the
            // fix; returning alone would leave a recoverable surface stuck for
            // the rest of the run.
            Err(e) => {
                if !matches!(e, wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) {
                    self.report.note(format!("the surface had to be rebuilt: {e}"));
                }
                let (w, h) = (active.surface_config.width, active.surface_config.height);
                self.resize(w, h);
                return;
            }
        };

        if self.state.half_rate() {
            let at = half_rate_draw_at(Instant::now(), self.half_rate_drawn, self.refresh_period);
            self.half_rate_drawn = Some(at);
            std::thread::sleep(at.saturating_duration_since(Instant::now()));
        }

        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let Some(active) = &mut self.active else { return };
        let clear = edge::clear_color(hovered, click_through, self.hidden, active.surface_config.alpha_mode);
        let rendered = active.viewer.render_with_clear(&view, active.format, viewport, camera, flip, clear);
        // Where the device was lost during this frame, wgpu panics both on showing
        // it and on dropping it.
        match catch_unwind(AssertUnwindSafe(|| rendered.map(|_| frame.present()))) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return self.report.note(format!("render failed: {e}")),
            Err(_) => return self.report.note("a frame could not be shown"),
        }
        self.drawn = self.picture();
        self.frames += 1;
        let presented = Instant::now();
        if let Some(previous) = self.last_present.replace(presented) {
            self.stats.record(presented.duration_since(previous), self.refresh_period, self.refreshes_per_frame());
        }
    }

    /// The window, also while there is no graphics device for it.
    fn window(&self) -> Option<&Window> {
        let lost = self.lost.as_ref().map(|lost| &*lost.window);
        self.active.as_ref().map(|active| &*active.window).or(lost)
    }

    /// Applies the current state to the window, once it is not minimized: winit takes
    /// some minimized windows for ordinary ones, and giving those another style leaves
    /// them tiny and out of reach.
    fn sync_window(&mut self) {
        let Some(window) = self.window() else { return };
        if window.is_minimized() == Some(true) {
            self.unsynced = true;
            return;
        }
        // The other way round, winit may still take it for minimized, and then does
        // not change the style.
        #[cfg(windows)]
        window.set_minimized(false);
        window.set_window_level(if self.state.always_on_top() {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });
        // Ignored where the platform cannot do it. The state still records the
        // user's choice, so it persists and can be turned back off.
        let _ = window.set_cursor_hittest(!self.state.click_through() && !self.passes);
        self.unsynced = false;
    }

    /// The pointer in physical pixels from the client area's origin, as fresh
    /// as the platform allows. On Windows it is read from the system now,
    /// because no `CursorMoved` arrives during a native resize, while a stale
    /// position would pick the wrong zone. Elsewhere it is the last event.
    fn window_cursor(&self) -> Option<Vec2> {
        let active = self.active.as_ref()?;
        if let (Some(global), Ok(origin)) = (global_cursor(), active.window.inner_position()) {
            return Some(crate::viewer::client_pointer(global, (origin.x, origin.y)));
        }
        self.cursor
    }

    /// The border zone under the pointer, if any.
    fn zone_at_cursor(&self) -> Option<EdgeZone> {
        let active = self.active.as_ref()?;
        let cursor = self.window_cursor()?;
        let size = active.window.inner_size();
        edge::edge_zone(
            (f64::from(cursor.x), f64::from(cursor.y)),
            (size.width, size.height),
            active.window.scale_factor(),
            self.state.click_through() || self.resize_unsupported,
        )
    }

    /// Applies the size limits: the configured bounds, and a maximum that the
    /// device's largest texture caps (the surface is as big as the window).
    fn apply_size_limits(&self) {
        let Some(active) = &self.active else { return };
        let scale = active.window.scale_factor();
        let texture = active.viewer.gpu().device.limits().max_texture_dimension_2d;
        let max = edge::max_physical_size(MAX_WINDOW, MIN_WINDOW, scale, texture);
        active.window.set_max_inner_size(Some(PhysicalSize::new(max, max)));
    }

    /// Shows the resize cursor for the zone under the pointer, or the default
    /// one. Only touches the window when the zone changes, and not at all during
    /// a native resize, which owns the cursor.
    fn update_cursor_icon(&mut self) {
        if self.resizing {
            return;
        }
        // A middle drag may start in a zone, but it moves the window.
        let zone = self.zone_at_cursor().filter(|_| !self.state.is_dragging());
        if zone == self.edge_cursor {
            return;
        }
        self.edge_cursor = zone;
        if let Some(active) = &self.active {
            active.window.set_cursor(zone.map_or(CursorIcon::Default, cursor_icon));
        }
    }

    /// Whether the mouse is for the viewer where the pointer is: on the character as
    /// last drawn, on the border, during a drag, and while the wheel is being turned.
    fn takes_mouse(&self) -> bool {
        let (Some(active), Some(cursor)) = (&self.active, self.window_cursor()) else { return true };
        let viewport = self.viewport();
        let camera = active.viewer.camera(viewport, self.state.scale(), self.state.offset(), self.state.flip_x());
        self.state.is_dragging()
            || self.resizing
            || self.scrolled.is_some_and(|at| at.elapsed() < SCROLL_HOLD)
            || self.zone_at_cursor().is_some()
            || active.viewer.is_on_character(&camera, viewport, cursor)
    }

    /// Whether the pointer is over the window, requesting a redraw when that
    /// changes so the tint appears and disappears at once. Over an empty part of a
    /// window that shows what is behind it, the mouse is left to that.
    ///
    /// On Windows the pointer is polled with `GetCursorPos` against the
    /// window's client rectangle, the same source follow-cursor uses. The
    /// enter/leave events are not trusted there: `CursorLeft` is not sent while
    /// a native resize or move loop owns the mouse, which would leave the tint
    /// stuck on, and a click-through window gets none at all. Elsewhere the
    /// last `CursorMoved` / `CursorLeft` is all there is.
    fn update_hover(&mut self) {
        let Some(active) = &self.active else { return };
        let minimized = active.window.is_minimized() == Some(true);
        let polled = match (global_cursor(), active.window.inner_position()) {
            (Some(global), Ok(origin)) if !minimized => {
                let size = active.window.inner_size();
                Some(edge::point_in_rect(global, (origin.x, origin.y), (size.width, size.height)))
            }
            _ => None,
        };
        // A window without a composition is opaque; see `open_composited`.
        let see_through = active.composition.is_some() && !self.state.click_through();
        let passes = passes_mouse(self.passes, polled, see_through, || self.takes_mouse());
        if passes != self.passes || (self.unsynced && !minimized) {
            self.passes = passes;
            self.sync_window();
        }
        let hovered = polled.unwrap_or(self.cursor.is_some()) && !passes;
        if hovered != self.hovered {
            self.hovered = hovered;
            if let Some(active) = &self.active {
                active.window.request_redraw();
            }
        }
    }

    /// A click on the character at `at` (physical pixels from the client
    /// origin): plays a reaction when the model has one for it.
    fn click(&mut self, at: Vec2) {
        let viewport = self.viewport();
        let (scale, offset, flip) = (self.state.scale(), self.state.offset(), self.state.flip_x());
        let paused = self.state.is_paused();
        let Some(active) = &mut self.active else { return };
        let camera = active.viewer.camera(viewport, scale, offset, flip);
        match active.viewer.react_to_click(&camera, viewport, at, REACTION_MIX, paused) {
            Ok(_) => {}
            Err(e) => self.report.note(format!("reaction could not start: {e}")),
        }
    }

    fn apply(&mut self, action: Action) {
        let Action::MoveWindow(delta) = action else { return };
        let Some(active) = &self.active else { return };
        if let Ok(position) = active.window.outer_position() {
            active
                .window
                .set_outer_position(PhysicalPosition::new(position.x + delta.x as i32, position.y + delta.y as i32));
        }
    }

    /// Gives the window a share of its screen's height. The character fills the
    /// window, so this is its size too, and it works with click-through on.
    fn select_height(&self, index: usize) {
        // A minimized window has no size to go by.
        let Some(window) = self.window().filter(|_| self.window_place().is_some()) else { return };
        let (Some(percent), Some(screen)) = (HEIGHTS.get(index), window.current_monitor()) else { return };
        let (at, scale) = (window.outer_position(), window.scale_factor());
        let room = at.as_ref().map_or(0, |at| at.y - screen.position().y);
        let limits = (f64::from(MIN_WINDOW) * scale, f64::from(MAX_WINDOW) * scale);
        let ((width, height), (x, y)) =
            edge::standing(window.inner_size().into(), screen.size().height * percent / 100, room, limits);
        let size = PhysicalSize::new(width, height);
        // Windows rescales a window that a step leaves mostly on a neighbouring
        // screen with another scale factor. Near its goal it stays on one screen.
        for _ in 0..4 {
            let _ = window.request_inner_size(size);
            if let Ok(at) = at {
                window.set_outer_position(PhysicalPosition::new(at.x + x, at.y + y));
            }
            if window.inner_size() == size {
                break;
            }
        }
    }

    /// Moves the window for the character in it to stand at `spot` of its screen, or
    /// of the next one, after giving it `size` (logical) if there is one. It works
    /// with click-through on.
    fn move_to(&self, spot: (f32, f32), next_screen: bool, size: Option<(u32, u32)>) {
        let Some(active) = self.active.as_ref().filter(|_| self.window_place().is_some()) else { return };
        let window = &active.window;
        let Some(mut screen) = window.current_monitor() else { return };
        if next_screen {
            let screens: Vec<_> = window.available_monitors().collect();
            let after = screens.iter().position(|s| *s == screen).map_or(0, |i| i + 1);
            screen = screens.into_iter().cycle().nth(after).unwrap_or(screen);
        }
        // Nothing comes back for a screen that is gone, and asking winit for its
        // size would panic.
        #[cfg(windows)]
        let Some(area) = crate::composition::work_area(&screen) else {
            return;
        };
        #[cfg(not(windows))]
        let area = (screen.position().into(), screen.size().into());
        // The screen is chosen by now: a window larger than its screen can be on
        // another one once it has shrunk.
        if let Some((width, height)) = size {
            // A maximized window would get the size back that it had before.
            window.set_maximized(false);
            // shortcut: on X11 the size changes only later, so the character ends off
            // the middle; center it again on `Resized` if that matters.
            let _ = window.request_inner_size(LogicalSize::new(width, height));
        }
        // Windows rescales a window that arrives on a screen with another scale
        // factor, so the first step may not be the last.
        for _ in 0..4 {
            let (Ok(at), Ok(inside)) = (window.outer_position(), window.inner_position()) else { return };
            let size = window.inner_size();
            let viewport =
                Viewport { width: size.width, height: size.height, scale_factor: window.scale_factor() as f32 };
            let flip = self.state.flip_x();
            let camera = active.viewer.camera(viewport, self.state.scale(), self.state.offset(), flip);
            let step = edge::to_spot(inside.into(), active.viewer.frame(&camera, viewport, flip), area, spot);
            if step == (0, 0) {
                break;
            }
            window.set_outer_position(PhysicalPosition::new(at.x + step.0, at.y + step.1));
        }
    }

    fn handle_command(&mut self, command: TrayCommand, event_loop: &ActiveEventLoop) {
        match command {
            TrayCommand::Quit => {
                let mut report = LoadReport::new();
                self.save_config(&mut report);
                self.report.absorb(report);
                event_loop.exit();
                return;
            }
            TrayCommand::TogglePause => {
                self.state.toggle_pause();
            }
            TrayCommand::ToggleAlwaysOnTop => {
                self.state.toggle_always_on_top();
                self.sync_window();
            }
            TrayCommand::ToggleClickThrough => {
                self.state.toggle_click_through();
                self.sync_window();
                if self.state.click_through() {
                    // The pointer position is no longer known to be current.
                    self.cursor = None;
                }
                self.update_cursor_icon();
            }
            TrayCommand::ToggleFollowCursor => {
                self.state.toggle_follow_cursor();
            }
            TrayCommand::ToggleHalfRate => {
                self.state.toggle_half_rate();
                self.apply_half_rate();
            }
            TrayCommand::ToggleFlip => {
                self.state.toggle_flip();
            }
            TrayCommand::SelectSpeed(index) => self.state.select_speed(index),
            TrayCommand::SelectHeight(index) => self.select_height(index),
            TrayCommand::MoveTo(index) => {
                if let Some((_, spot)) = SPOTS.get(index) {
                    self.move_to(*spot, false, None);
                }
            }
            TrayCommand::NextScreen => self.move_to(CENTER, true, None),
            TrayCommand::NextAnimation => self.change_animation(|s| s.next_animation()),
            TrayCommand::SelectAnimation(index) => self.change_animation(move |s| s.select_animation(index)),
            TrayCommand::SelectSkin(index) => self.change_skin(index),
            TrayCommand::NextModel => {
                // From the one being opened, if any, or a second press would do
                // nothing. One that cannot be opened is stepped over, or the key
                // would stay in front of it.
                let from = self.switch.wanted().unwrap_or(self.state.active_index());
                self.switch.want(self.state.others(from));
            }
            TrayCommand::SelectModel(index) => self.switch.want([index]),
            TrayCommand::OpenModel(index) => self.open_model(index),
            TrayCommand::RemoveModel(index) => {
                if self.state.remove_model(index) {
                    self.switch.no_longer_want(index);
                    self.rebuild_tray();
                }
            }
            TrayCommand::ResetPlacement => {
                self.state.set_scale(1.0);
                self.state.set_offset(Vec2::ZERO);
                // A button still held would drag the window back.
                self.state.end_press();
                self.move_to(CENTER, false, Some(WindowConfig::default().size));
            }
        }
        if let Some(tray) = &mut self.tray {
            tray.sync(&self.state);
        }
    }

    fn open_model(&mut self, index: usize) {
        let Some(model) = self.state.models().get(index) else { return };
        let opened = another_viewer(&self.program, &self.relaunch, &model.package).spawn();
        if let Err(e) = &opened {
            self.report.note(format!("{} could not be opened in a new window: {e}", model.display_name));
        }
        self.mark_failed(index, opened.is_err());
        self.opened.extend(opened.ok().map(|viewer| (index, viewer)));
    }

    /// Tells of the viewers that failed since. Their own output goes nowhere.
    fn check_opened(&mut self) {
        for (index, status) in take_failed(&mut self.opened) {
            self.mark_failed(index, true);
            let name = self.state.models().get(index).map_or("", |model| &model.display_name);
            self.report.note(format!("the new window for {name} failed ({status})"));
        }
    }

    /// Says in the tray menu whether the last try to open a model failed. The
    /// report is read after the viewer has closed, if at all.
    fn mark_failed(&mut self, index: usize, failed: bool) {
        self.state.set_failed(index, failed);
        if let (Some(tray), Some(model)) = (&self.tray, self.state.models().get(index)) {
            tray.relabel(index, model);
        }
    }

    /// Shows what was dropped onto the window, and lists it for the rest of the run.
    fn open_dropped(&mut self, path: &Path) {
        let path = absolute_path(path);
        let name = match Manifest::read_from(&path) {
            Ok(manifest) => manifest.display_name,
            Err(_) => file_name(&path),
        };
        let index = self.state.list(ModelEntry::unopened(path, name, false));
        self.switch.want([index]);
        self.rebuild_tray();
    }

    /// Makes the tray menu anew. Its items belong to the models and the active
    /// model's animations it was made for.
    fn rebuild_tray(&mut self) {
        if let Some(old) = self.tray.take() {
            match Tray::new(&self.state, Some(old)) {
                Ok(tray) => self.tray = Some(tray),
                Err(e) => self.report.note(format!("tray could not be rebuilt: {e}")),
            }
        }
    }

    fn change_animation(&mut self, change: impl FnOnce(&mut ViewerState) -> bool) {
        if !change(&mut self.state) {
            return;
        }
        let Some(name) = self.state.animation_name().map(str::to_string) else { return };
        if let Some(active) = &mut self.active {
            let _ = active.viewer.play(&name, MANUAL_MIX);
            active.viewer.reset_idle();
        }
    }

    fn change_skin(&mut self, index: usize) {
        if !self.state.select_skin(index) {
            return;
        }
        // Without a device, `show_in` puts it on once there is one.
        let Some(active) = &mut self.active else { return };
        if let Err(e) = active.viewer.start(&self.state) {
            self.report.note(format!("the picked skin could not be put on: {e}"));
        }
        active.viewer.reset_idle();
    }

    /// Where the window stands now. `None` while it is minimized: it then
    /// reports a parked position and a 0x0 size, which would reopen it
    /// off-screen at the minimum size.
    fn window_place(&self) -> Option<Place> {
        let window = self.window()?;
        let size = window.inner_size();
        let usable = window.is_minimized() != Some(true) && size.width > 0 && size.height > 0;
        usable.then(|| Place {
            position: window.outer_position().ok().map(Into::into),
            // Logical, as `open_window` reads it back: the physical size would
            // grow by the scale factor on every restart.
            size: edge::logical_size((size.width, size.height), window.scale_factor()),
        })
    }

    /// Goes on with showing the wanted character, if there is one.
    fn show_wanted(&mut self) {
        let Some(active) = &mut self.active else { return };
        match self.switch.step(&mut self.state, &mut active.viewer, &mut self.report) {
            None => return,
            Some(Step::Shown) => {}
            Some(Step::Failed(index)) => return self.mark_failed(index, true),
        }
        self.drawn = None;
        active.window.set_title(&self.state.title());
        if let Err(e) = active.viewer.start(&self.state) {
            self.report.note(format!("the picked animation or skin could not be started: {e}"));
        }
        active.viewer.reset_idle();
        self.rebuild_tray();
    }

    /// Saves on the way out, also where nothing changed: the viewer that closed
    /// last is the one to reopen.
    fn save_config(&mut self, report: &mut LoadReport) {
        if !self.saved {
            self.saved = true;
            self.write_config(true, report);
        }
    }

    /// Saves now and then, so that little is lost where the viewer is ended
    /// instead of quit, as when the system shuts down.
    fn autosave(&mut self) {
        let now = Instant::now();
        if now >= self.autosave_at {
            self.autosave_at = now + AUTOSAVE;
            let mut report = LoadReport::new();
            self.write_config(false, &mut report);
            self.report.absorb(report);
        }
    }

    fn write_config(&mut self, quitting: bool, report: &mut LoadReport) {
        // With `keep_file` the user was told at load that nothing is saved.
        if self.config.keep_file {
            return;
        }
        let place = self.window_place();
        self.state.set_window(place);
        let known = &mut self.config;
        self.state.save(quitting, |state| {
            // What another viewer saved since this one last did stays.
            let (mut config, reloaded) = known.reload();
            report.absorb(reloaded);
            if let Some(place) = place.filter(|_| quitting) {
                config.window.position = place.position.or(config.window.position);
                config.window.size = place.size;
                config.window.size_is_physical = false;
                config.version = CONFIG_VERSION;
            }
            state.write_into(&mut config);
            match config.save() {
                Ok(()) => {
                    *known = config;
                    true
                }
                Err(e) => {
                    // Until then it is tried again.
                    if quitting {
                        report.note(format!("settings could not be saved: {e}"));
                    }
                    false
                }
            }
        });
    }
}

impl ApplicationHandler<MenuFrame> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.active.is_some() {
            return;
        }
        match self.activate(event_loop) {
            Ok(active) => {
                self.active = Some(active);
                self.sync_window();
                self.apply_size_limits();
            }
            Err(e) => {
                self.failure = Some(unsupported(format!("could not start the viewer: {e}")));
                event_loop.exit();
                return;
            }
        }

        match Tray::new(&self.state, None) {
            Ok(tray) => self.tray = Some(tray),
            // A missing tray is degraded, not fatal: the window and its
            // keyboard shortcuts still work.
            Err(e) => self.report.note(format!("the tray icon is unavailable: {e}")),
        }
        self.update_refresh();
        let now = Instant::now();
        self.last_frame = now;
        self.clock.reset();
        self.active_since = Some(now);
        self.deadline = self.exit_after.map(|d| now + d);
        // An empty window beside the character, which would end it when closed.
        #[cfg(windows)]
        crate::composition::leave_own_console();
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _frame: MenuFrame) {
        // Once the menu is closed the main loop asks for its own frames.
        if self.menu_open.load(Ordering::Relaxed) {
            self.redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                let mut report = LoadReport::new();
                self.save_config(&mut report);
                self.report.absorb(report);
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                self.resize(size.width, size.height);
                self.update_cursor_icon();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            // The window may now be on a display with another refresh rate.
            WindowEvent::ScaleFactorChanged { .. } => {
                self.update_refresh();
                self.apply_size_limits();
            }
            WindowEvent::Moved(_) => self.update_refresh(),

            WindowEvent::CursorMoved { position, .. } => {
                let at = Vec2::new(position.x as f32, position.y as f32);
                self.cursor = Some(at);
                // Moves arrive again only once the native resize has ended, so
                // this also clears a flag whose release was never seen.
                self.resizing = false;
                let action = self.state.drag_to(at);
                self.apply(action);
                self.update_cursor_icon();
            }
            // Off Windows the last position is the only pointer source, so a
            // position from before the pointer left must not be used forever.
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                self.update_cursor_icon();
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                // A press in a border zone resizes natively and never drags;
                // anywhere else (or in click-through, which has no zones) it
                // is the character drag, as before.
                let mut resized = false;
                if let (Some(zone), Some(active)) = (self.zone_at_cursor(), &self.active) {
                    match active.window.drag_resize_window(resize_direction(zone)) {
                        Ok(()) => resized = true,
                        Err(e) => {
                            // Not supported here (macOS, say): stop offering
                            // zones and let this very press drag instead.
                            self.resize_unsupported = true;
                            self.report.note(format!("resizing by dragging an edge is unavailable: {e}"));
                        }
                    }
                }
                if resized {
                    self.resizing = true;
                    // The resize would swallow the release of a middle drag.
                    self.state.end_press();
                } else {
                    if self.resize_unsupported {
                        self.update_cursor_icon();
                    }
                    // A fresh position, and no drag at all without one: a guess
                    // of the origin would make the window jump by its offset.
                    if let Some(at) = self.window_cursor() {
                        let scale = self.active.as_ref().map_or(1.0, |a| a.window.scale_factor() as f32);
                        self.state.begin_press(at, scale);
                    }
                }
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                // winit posts this when the native resize loop exits.
                if self.resizing {
                    self.resizing = false;
                    self.update_cursor_icon();
                }
                // A press that never went past the slop is a click; a resize
                // press never armed one, so it cannot be.
                if let Some(at) = self.state.end_press() {
                    self.click(at);
                }
            }
            // The middle button only drags, from the border too.
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Middle, .. } => {
                if let Some(at) = self.window_cursor() {
                    self.state.begin_drag(at);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Middle, .. } => {
                self.state.end_press();
            }
            // Switching windows mid-drag (Alt+Tab) can swallow the release.
            WindowEvent::Focused(false) => {
                self.state.end_press();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    // A pixel delta is a trackpad; 120 units is one notch.
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 120.0,
                };
                self.scrolled = Some(Instant::now());
                if steps != 0.0 {
                    // 1.1 per notch: fine enough to tune, quick enough to use.
                    self.state.zoom_by(1.1f32.powf(steps));
                }
            }

            // One for each file or folder. The last one is shown.
            WindowEvent::DroppedFile(path) => self.open_dropped(&path),

            WindowEvent::ModifiersChanged(held) => self.held_keys = held.state(),

            // A synthetic press is a key that was already down when the window got
            // the focus, such as the Esc that closed another program's dialog.
            // shortcut: on X11 winit does not mark the next repeat of such a key, so
            // one held that long still acts once; remember held keys if it matters.
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
            {
                if let Some(command) = shortcut(event.logical_key.as_ref(), self.held_keys) {
                    self.handle_command(command, event_loop);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Getting here means that no menu is blocking the loop.
        self.menu_open.store(false, Ordering::Relaxed);
        // Tray activations arrive on their own channel, not through winit.
        while let Some(command) = self.tray.as_ref().and_then(Tray::poll) {
            self.handle_command(command, event_loop);
        }
        // An elapsed deadline quits through `TrayCommand::Quit`, the same path
        // Esc and the tray take, so a scripted run exercises the real shutdown.
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            self.deadline = None;
            self.handle_command(TrayCommand::Quit, event_loop);
            return;
        }
        // Nothing is drawn while asleep, so nothing would notice that the device is
        // lost.
        if let Some(active) = self.active.as_ref().filter(|_| self.asleep) {
            ask_for_loss(active.viewer.gpu());
        }
        self.autosave();
        match self.recover() {
            Ok(false) => {}
            Ok(true) => {
                event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + IDLE_WAKE));
                return;
            }
            Err(e) => {
                self.failure = Some(unsupported(format!("could not go on after the graphics device was lost: {e}")));
                event_loop.exit();
                return;
            }
        }
        // Not with a lost device, for which `recover` takes a step of its own.
        self.fit_memory();
        self.show_wanted();
        self.check_opened();
        self.update_hover();
        let minimized = self.active.as_ref().is_some_and(|a| a.window.is_minimized() == Some(true));
        // With a character on its way there is something to come back for.
        let still = self.drawn.is_some() && self.drawn == self.picture() && self.switch.wanted().is_none();
        // Nobody can see a minimized window, and Windows still paints it
        // whenever we ask; a paused character needs no second frame. Sleep
        // instead, waking often enough for the tray, the exit deadline and the
        // restore; input wakes the loop at once.
        let paused = still && self.state.is_paused();
        let wake =
            idle_wake(minimized && !self.switch.is_uploading(), self.hidden, paused, self.passes, Instant::now());
        if wake.is_some() || self.asleep {
            // Resetting the frame and present times, on the way out of the sleep
            // too, means the first frame afterwards sees a normal delta and no
            // false stall; the slept time is kept out of the run's frame rate.
            let now = Instant::now();
            self.idle += now.duration_since(self.last_frame);
            self.last_frame = now;
            self.last_present = None;
            self.clock.reset();
        }
        self.asleep = wake.is_some();
        if let Some(wake) = wake.or_else(|| still_wake(still, self.last_frame, Instant::now())) {
            self.last_present = None; // the next gap is ours, not a late frame
            event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
            return;
        }
        event_loop.set_control_flow(ControlFlow::Poll);
        if self.hidden {
            // Windows delivers no `RedrawRequested` to an invisible window
            // (there is nothing to paint), so asking would leave a scripted run
            // at zero frames. Draw directly instead: the surface, device,
            // render and present are the same calls the visible path makes.
            self.redraw();
        } else if let Some(active) = &self.active {
            active.window.request_redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_frames_are_asked_for_one_at_a_time_while_the_menu_is_open() {
        const NEVER: Duration = Duration::from_millis(50);
        const SOON: Duration = Duration::from_secs(20);
        let open = Arc::new(AtomicBool::new(false));
        let ((click, clicks), (tx, frames)) = (mpsc::channel(), mpsc::channel());
        let (asking, (ended, end)) = (open.clone(), mpsc::channel());
        std::thread::spawn(move || {
            request_menu_frames(&clicks, &asking, |frame| tx.send(frame).is_ok());
            ended.send(()).unwrap();
        });
        let click = || {
            open.store(true, Ordering::Relaxed);
            click.send(()).unwrap();
        };

        for _ in 0..2 {
            click();
            let mut frame = frames.recv_timeout(SOON).unwrap();
            for _ in 0..3 {
                // The menu closes and is opened again before the thread sees it.
                open.store(false, Ordering::Relaxed);
                click();
                assert!(frames.recv_timeout(NEVER).is_err(), "asked again before the frame was drawn");
                let drawn = Instant::now();
                drop(frame);
                frame = frames.recv_timeout(SOON).unwrap();
                assert!(drawn.elapsed() >= MENU_FRAME_GAP, "left no gap for input");
            }
            open.store(false, Ordering::Relaxed);
            drop(frame);
            assert!(frames.recv_timeout(NEVER).is_err(), "asked again after the menu closed");
        }

        drop(frames);
        click();
        end.recv_timeout(SOON).expect("a closed event loop should end the thread");
    }

    /// Plays `frames` half-rate frames of `cost` periods each against a display
    /// that takes a waiting frame at each refresh, and returns the refreshes
    /// they were shown at. `queue` is how many may wait before an acquire does.
    fn shown_at_half_rate(queue: usize, reported: f64, cost: f64, frames: usize) -> Vec<u64> {
        let (start, period) = (Instant::now(), 1.0 / 60.0);
        let (mut now, mut last, mut shown) = (start, None, Vec::<u64>::new());
        for _ in 0..frames {
            if let Some(i) = shown.len().checked_sub(queue) {
                now = now.max(start + Duration::from_secs_f64(shown[i] as f64 * period));
            }
            let at = half_rate_draw_at(now, last, Some(Duration::from_secs_f64(reported * period)));
            last = Some(at);
            now = at + Duration::from_secs_f64(cost * period);
            let next = (now.duration_since(start).as_secs_f64() / period).floor() as u64 + 1;
            shown.push(next.max(shown.last().map_or(0, |s| s + 1)));
        }
        shown
    }

    #[test]
    fn half_rate_shows_a_frame_on_every_second_refresh() {
        // A display reported as 59 Hz that runs at 59.94, one that is exact, and
        // one reported slightly fast; quick frames and slow ones.
        for reported in [59.94 / 59.0, 1.0, 0.999] {
            for cost in [0.02, 0.3, 0.8] {
                let shown = shown_at_half_rate(1, reported, cost, 600);
                let steps: Vec<_> = shown.windows(2).map(|w| w[1] - w[0]).collect();
                assert!(steps.iter().all(|s| *s == 2), "reported {reported}, cost {cost}: {steps:?}");
            }
        }
    }

    #[test]
    fn half_rate_holds_without_the_display_holding_up_the_acquire() {
        for queue in [2, 3, 6] {
            let shown = shown_at_half_rate(queue, 1.0, 0.3, 600);
            let mean = (shown[599] - shown[0]) as f64 / 599.0;
            assert!((1.9..=2.1).contains(&mean), "queue of {queue}: a frame every {mean} refreshes");
        }
    }

    #[test]
    fn the_mouse_passes_only_through_an_empty_part_of_a_see_through_window() {
        let never = || -> bool { panic!("asked without need") };
        for was in [false, true] {
            assert!(passes_mouse(was, Some(true), true, || false));
            assert!(!passes_mouse(was, Some(true), true, || true), "on the character");
            assert!(!passes_mouse(was, Some(true), false, never), "opaque, or click-through is on");
            assert!(!passes_mouse(was, Some(false), true, never), "outside");
            assert_eq!(passes_mouse(was, None, true, never), was, "minimized");
        }
    }

    #[test]
    fn a_minimized_window_or_a_paused_picture_sleeps_and_anything_else_draws() {
        let now = Instant::now();
        assert_eq!(idle_wake(true, false, false, false, now), Some(now + IDLE_WAKE));
        assert_eq!(idle_wake(true, false, false, true, now), Some(now + IDLE_WAKE));
        assert_eq!(idle_wake(false, false, false, true, now), None);
        assert_eq!(idle_wake(true, true, false, false, now), None);
        assert_eq!(idle_wake(false, true, false, false, now), None);
        for hidden in [false, true] {
            assert_eq!(idle_wake(false, hidden, true, false, now), Some(now + IDLE_WAKE));
            assert_eq!(idle_wake(false, hidden, true, true, now), Some(now + STILL_STEP));
        }
    }

    #[test]
    fn a_still_character_takes_its_steps_at_its_own_pace() {
        let last = Instant::now();
        let early = last + STILL_STEP / 2;
        assert_eq!(still_wake(true, last, early), Some(last + STILL_STEP));
        assert_eq!(still_wake(false, last, early), None);
        assert_eq!(still_wake(true, last, last + STILL_STEP), None);
        // No time is lost where the system wakes late by a timer tick of 16 ms.
        assert!(STILL_STEP + 2 * Duration::from_millis(16) < MAX_FRAME_STEP);
        assert_eq!(dt_after_wait(true, STILL_STEP, 2.0), 2 * STILL_STEP);
        // Something started during the wait: none of it is in the past.
        assert_eq!(dt_after_wait(false, STILL_STEP, 2.0), Duration::ZERO);
    }

    #[test]
    fn a_lost_device_is_asked_for_at_once_and_then_less_and_less_often() {
        let start = Instant::now();
        let mut last = None;
        for expected in [0, 1, 3, 7, 15, 31, 63, 123, 183, 243, 303] {
            // The try before failed, or its device was lost, as soon as it was made.
            let next = next_try(last, last.map_or(start, |last: Try| last.at));
            assert_eq!((next.at - start).as_secs(), expected);
            // So the end is reached however often a device comes back.
            assert_eq!((next.since, next.at - next.since >= PATIENCE), (start, expected == 303));
            last = Some(next);
        }
        // One that has lasted is a new start, one that has not goes on waiting.
        let Try { at, wait, .. } = last.unwrap();
        let goes_on = Try { since: start, at: at + wait, wait: LONGEST_WAIT };
        assert_eq!(next_try(last, at + LONGEST_WAIT / 2), goes_on);
        let later = at + LONGEST_WAIT;
        assert_eq!(next_try(last, later), Try { since: later, at: later, wait: Duration::from_secs(1) });
    }

    #[test]
    fn only_full_memory_makes_the_pages_smaller() {
        // What a lost device says, and what an error says that nobody asked about.
        let lost = wgpu::hal::DeviceError::OutOfMemory.to_string();
        let source = Box::new(wgpu::hal::DeviceError::OutOfMemory);
        let error = wgpu::Error::OutOfMemory { source }.to_string();
        for (why, largest, next) in [
            (lost.as_str(), 16384, 2048),
            (&error, 2048, 1024),
            (&lost, 1024, 1024),
            ("Parent device is lost", 16384, 16384),
            ("Device destroyed", 2048, 2048),
        ] {
            assert_eq!(page_limit(why, largest), next, "{why} with {largest}");
        }
    }

    /// A device of the test's own to lose. Drawing in software where possible, so
    /// that no driver has to open one more.
    fn own_gpu() -> Option<GpuContext> {
        let instance = GpuContext::new_instance();
        let adapter = [true, false].into_iter().find_map(|force_fallback_adapter| {
            let options = wgpu::RequestAdapterOptions { force_fallback_adapter, ..Default::default() };
            pollster::block_on(instance.request_adapter(&options)).ok()
        });
        if adapter.is_none() && std::env::var("A2D_REQUIRE_GPU").is_ok() {
            panic!("no GPU adapter");
        }
        let adapter = adapter?;
        let required_limits = wgpu::Limits::downlevel_defaults(); // as the renderer
        let wanted = wgpu::DeviceDescriptor { required_limits, ..Default::default() };
        let (device, queue) = pollster::block_on(adapter.request_device(&wanted)).unwrap();
        Some(GpuContext::from_parts(instance, Arc::new(adapter), Arc::new(device), Arc::new(queue)))
    }

    #[test]
    fn a_mistake_and_a_lost_device_are_noted_and_nothing_panics() {
        let Some(gpu) = own_gpu() else { return };
        let mistake = || {
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            drop(encoder.begin_render_pass(&Default::default())); // into nothing
            gpu.queue.submit([encoder.finish()]);
        };
        let loss = watch(&gpu.device);
        ask_for_loss(&gpu);
        assert_eq!(loss.get(), None);
        mistake();
        assert!(loss.get().is_some_and(|why| !why.is_empty()));

        let loss = watch(&gpu.device);
        gpu.device.destroy();
        let _ = gpu.device.poll(wgpu::PollType::Wait);
        assert!(loss.get().is_some());
        mistake();
        ask_for_loss(&gpu);
    }

    #[test]
    fn software_drawing_is_taken_where_it_was_used_before_or_after_a_long_wait() {
        let short = PATIENCE - Duration::from_secs(1);
        assert!(good_enough(false, false, Duration::ZERO));
        assert!(!good_enough(true, false, short));
        assert!(good_enough(true, false, PATIENCE));
        assert!(good_enough(true, true, Duration::ZERO));
    }

    #[test]
    fn a_letter_does_the_same_as_a_capital_and_nothing_with_ctrl_or_alt() {
        let none = ModifiersState::empty();
        let letters = [
            ("m", TrayCommand::NextModel),
            ("t", TrayCommand::ToggleAlwaysOnTop),
            ("c", TrayCommand::ToggleClickThrough),
            ("l", TrayCommand::ToggleFollowCursor),
            ("r", TrayCommand::ResetPlacement),
            ("f", TrayCommand::ToggleFlip),
        ];
        for (letter, command) in letters {
            assert_eq!(shortcut(Key::Character(letter), none), Some(command), "{letter}");
            assert_eq!(shortcut(Key::Character(&letter.to_uppercase()), none), Some(command), "capital {letter}");
        }
        assert_eq!(shortcut(Key::Named(NamedKey::Escape), none), Some(TrayCommand::Quit));
        assert_eq!(shortcut(Key::Named(NamedKey::Space), none), Some(TrayCommand::TogglePause));
        assert_eq!(shortcut(Key::Named(NamedKey::Tab), none), Some(TrayCommand::NextAnimation));
        assert_eq!(shortcut(Key::Character("x"), none), None);
        assert_eq!(shortcut(Key::Character("C"), ModifiersState::SHIFT), Some(TrayCommand::ToggleClickThrough));
        for held in [ModifiersState::CONTROL, ModifiersState::ALT, ModifiersState::SUPER] {
            assert_eq!(shortcut(Key::Character("c"), held), None);
            assert_eq!(shortcut(Key::Named(NamedKey::Escape), held | ModifiersState::SHIFT), None);
        }
    }

    #[test]
    fn a_long_gap_is_one_clamped_step() {
        let mut clock = FrameClock::new(Some(Duration::from_secs_f64(1.0 / 60.0)));
        for _ in 0..30 {
            frame_dt(&mut clock, Duration::from_secs_f64(1.0 / 60.0), 1.0);
        }
        assert_eq!(frame_dt(&mut clock, Duration::from_secs(3600), 1.0), MAX_FRAME_STEP);
    }

    #[test]
    fn the_playback_speed_scales_the_step_and_not_the_clock() {
        let clock = || FrameClock::new(Some(Duration::from_secs_f64(1.0 / 60.0)));
        for (speed, cap) in [(0.25, 0.025), (0.5, 0.05), (2.0, 0.2)] {
            let (mut plain, mut scaled) = (clock(), clock());
            for ms in [16, 17, 16, 33, 15, 3000, 16] {
                let measured = Duration::from_millis(ms);
                let expected = frame_dt(&mut plain, measured, 1.0).as_secs_f64() * f64::from(speed);
                let got = frame_dt(&mut scaled, measured, speed).as_secs_f64();
                assert!((got - expected).abs() < 1e-6, "{speed}x after {ms} ms: {got} is not {expected}");
                assert!(got < cap + 1e-6);
            }
        }
    }

    #[test]
    fn every_zone_resizes_in_its_own_direction() {
        let pairs = [
            (EdgeZone::North, ResizeDirection::North),
            (EdgeZone::South, ResizeDirection::South),
            (EdgeZone::East, ResizeDirection::East),
            (EdgeZone::West, ResizeDirection::West),
            (EdgeZone::NorthEast, ResizeDirection::NorthEast),
            (EdgeZone::NorthWest, ResizeDirection::NorthWest),
            (EdgeZone::SouthEast, ResizeDirection::SouthEast),
            (EdgeZone::SouthWest, ResizeDirection::SouthWest),
        ];
        for (zone, direction) in pairs {
            assert_eq!(resize_direction(zone), direction, "{zone:?}");
        }
    }

    #[test]
    fn every_zone_shows_the_cursor_along_its_axis() {
        let pairs = [
            (EdgeZone::East, CursorIcon::EwResize),
            (EdgeZone::West, CursorIcon::EwResize),
            (EdgeZone::North, CursorIcon::NsResize),
            (EdgeZone::South, CursorIcon::NsResize),
            // NE and SW lie on the "/" diagonal; NW and SE on the "\" one.
            (EdgeZone::NorthEast, CursorIcon::NeswResize),
            (EdgeZone::SouthWest, CursorIcon::NeswResize),
            (EdgeZone::NorthWest, CursorIcon::NwseResize),
            (EdgeZone::SouthEast, CursorIcon::NwseResize),
        ];
        for (zone, icon) in pairs {
            assert_eq!(cursor_icon(zone), icon, "{zone:?}");
        }
    }

    #[test]
    fn a_viewer_that_ended_is_let_go_and_told_of_if_it_failed() {
        // This test program again: it lists its tests, or stumbles over the option.
        let program = std::env::current_exe().unwrap();
        let start = |index, option| (index, another_viewer(&program, &[], Path::new(option)).spawn().unwrap());
        let mut opened = vec![start(3, "--list"), start(5, "--no-such-option")];
        let (mut failed, started) = (Vec::new(), Instant::now());
        while !opened.is_empty() {
            failed.extend(take_failed(&mut opened).into_iter().map(|(index, _)| index));
            assert!(started.elapsed() < Duration::from_secs(20), "still held: {opened:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(failed, [5]);
    }

    #[test]
    fn another_viewer_gets_the_package_after_the_relaunch_arguments() {
        let command = another_viewer(Path::new("viewer"), &["preview".into()], Path::new("a b/hero.a2dpack"));
        assert_eq!(command.get_program(), "viewer");
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["preview", "a b/hero.a2dpack"]);
    }
}
