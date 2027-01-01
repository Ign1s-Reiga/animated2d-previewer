//! Smoke tests that drive the real `animated2d` binary as a subprocess.
//!
//! Two things cannot be reached from an in-process test: a `winit` event loop
//! refuses to be created off the main thread, and the settings-on-quit path
//! only runs when the viewer actually shuts down. Both are covered here by
//! launching the built binary with `--exit-after`, which takes exactly the same
//! shutdown path as quitting by hand.
//!
//! The window is created with `--hidden`, so running the suite does not throw
//! windows onto the developer's desktop or steal their focus. The event loop,
//! the wgpu surface, rendering, presenting and the save-on-quit path are the
//! real ones, and the frame-count assertions prove frames are rendered and
//! presented. What a hidden run does *not* cover is the visible draw trigger:
//! hidden mode draws from `about_to_wait` instead of via `RedrawRequested`.
//! One opt-in test, `a_visible_window_redraws_on_request`, covers that and
//! opens a real window; see `tests/README.md`.
//!
//! `A2D_CONFIG_DIR` points the viewer at a scratch directory, so these never
//! touch the real configuration.
//!
//! Each launch costs a few seconds of device creation, so the assertions are
//! deliberately gathered into as few runs as possible rather than spread one
//! per test.
//!
//! They skip when there is no GPU or no desktop session, unless
//! `A2D_REQUIRE_GPU` is set, which turns the skip into a failure. CI sets it on
//! every system, on Linux with a virtual screen.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use a2d_desktop::{Config, Place, CONFIG_DIR_ENV};

#[path = "support/mod.rs"]
mod support;

use support::{Fixture, TempDir};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Only one viewer runs at a time.
///
/// The harness would otherwise start these at once, and several windows
/// competing for the GPU and the focus makes every one of them slower.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// How long each launch spends drawing.
///
/// The deadline starts once the window is up, so this is real drawing time, not
/// a budget that start-up has to fit inside.
const DRAW_FOR: &str = "1";

fn temp_dir(label: &str) -> TempDir {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    TempDir::new(std::env::temp_dir().join(format!("a2d-proc-{}-{}-{}", label, std::process::id(), n)))
}

/// Reasons a machine legitimately cannot run the viewer.
///
/// Distinguished from a real failure so a headless box skips rather than
/// reporting a bug that is not there.
fn is_environmental(text: &str) -> bool {
    [
        "no suitable GPU adapter",
        "could not create an event loop",
        "could not create a window",
        "could not create a window surface",
        "the surface offers no usable texture format",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Builds a fixture package and returns its directory, the package and the
/// scratch config directory.
fn prepare(label: &str) -> (TempDir, PathBuf, PathBuf) {
    let dir = temp_dir(label);
    Fixture::spine_json().write_to(dir.path());
    let package = dir.path().join("hero.a2dpack");

    let mut sink = Vec::new();
    a2d_cli::import(&mut sink, dir.path(), &package, None).expect("fixture should import");

    let config_dir = dir.path().join("config");
    (dir, package, config_dir)
}

/// Runs the viewer for [`DRAW_FOR`] with settings isolated to `config_dir`,
/// on `package` or, without one, on whatever it showed last.
fn run_viewer(package: Option<&Path>, config_dir: &Path, hidden: bool) -> Output {
    // A poisoned lock means another test panicked, not that the guard is
    // unusable; taking it anyway keeps the real failure visible instead of
    // burying it under lock errors.
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut command = Command::new(env!("CARGO_BIN_EXE_animated2d"));
    command.arg("preview").args(package).args(["--exit-after", DRAW_FOR]);
    if hidden {
        command.arg("--hidden");
    }
    command.env(CONFIG_DIR_ENV, config_dir).output().expect("the animated2d binary should be runnable")
}

/// Runs the viewer and returns its stdout, or `None` when the machine cannot
/// open a window at all.
fn run_or_skip(package: &Path, config_dir: &Path) -> Option<String> {
    run_or_skip_with(Some(package), config_dir, true)
}

fn run_or_skip_with(package: Option<&Path>, config_dir: &Path, hidden: bool) -> Option<String> {
    let output = run_viewer(package, config_dir, hidden);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    let required = std::env::var("A2D_REQUIRE_GPU").is_ok();
    if !output.status.success() {
        if is_environmental(&format!("{stdout}{stderr}")) && !required {
            eprintln!("skipping: this machine cannot open a viewer window\n{stderr}");
            return None;
        }
        panic!("the viewer exited with {:?}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}", output.status);
    }
    // After a mistake in what it asks of the GPU the viewer goes on, on a new device.
    assert!(!stdout.contains("the graphics device was lost"), "{stdout}\n{stderr}");
    // Nor is there too little memory for such a small picture.
    assert!(!stdout.contains("graphics memory is short"), "{stdout}\n{stderr}");
    // It goes on without a tray as well, so its exit status does not tell.
    assert!(!required || !stdout.contains("the tray icon is unavailable"), "no tray icon:\n{stdout}\n{stderr}");
    Some(stdout)
}

/// Reads the `Presented N frames` line the viewer prints on the way out.
fn presented_frames(stdout: &str) -> u64 {
    let line = stdout
        .lines()
        .find(|l| l.starts_with("Presented "))
        .unwrap_or_else(|| panic!("expected a frame count in:\n{stdout}"));
    line.split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("could not read a frame count from {line:?}"))
}

#[test]
fn the_viewer_draws_a_window_and_saves_its_settings_on_the_way_out() {
    // Both gaps an in-process test cannot reach, in one launch: that a window
    // was created and frames actually reached the screen, and that quitting
    // wrote settings that load again cleanly.
    let (_dir, package, config_dir) = prepare("draw");
    let config_file = config_dir.join("config.json");
    assert!(!config_file.exists(), "the scratch config should start empty");

    let Some(stdout) = run_or_skip(&package, &config_dir) else { return };

    assert!(stdout.contains("Opening"), "{stdout}");
    let frames = presented_frames(&stdout);
    assert!(frames > 0, "the viewer ran but never rendered and presented a frame:\n{stdout}");

    assert!(config_file.is_file(), "quitting should have written {}", config_file.display());
    let (config, report) = Config::load_from(&config_file);
    assert!(report.is_empty(), "the written config should reload cleanly: {report}");

    let model = config.active_model().unwrap_or_else(|| panic!("no model was recorded in {config:?}"));
    assert_eq!(model.package, package, "the opened package should be remembered");
    // The default animation is not stored: only a choice that differs from it is.
    assert_eq!(model.animation, None, "the default animation should not be pinned in the config");
    assert!(config.window.size.0 > 0 && config.window.size.1 > 0, "a window size should be recorded");
    assert!(config.window.position.is_some(), "a window position should be recorded");
}

#[test]
fn a_cubism_package_opens_in_the_viewer_and_presents_frames() {
    // Cubism models are built in the CLI and handed to the viewer behind the
    // shared interface; this proves the whole route runs in a real (hidden)
    // window, motion included.
    let dir = temp_dir("cubism");
    let package = dir.path().join("synthetic.a2dpack");
    support::cubism_package(true).write_to(&package).expect("the package should write");
    let config_dir = dir.path().join("config");

    let Some(stdout) = run_or_skip(&package, &config_dir) else { return };

    assert!(
        stdout.contains("Animation: idle"),
        "the motion should be found:
{stdout}"
    );
    assert!(stdout.contains("Opening"), "{stdout}");
    assert!(
        presented_frames(&stdout) > 0,
        "the Cubism viewer never presented a frame:
{stdout}"
    );
}

#[test]
fn packages_of_both_families_are_remembered_and_reopened() {
    // The opener is supplied by the CLI, so only a real run proves a remembered
    // Cubism package is loaded beside a Spine one, and the other way round.
    let (dir, spine, config_dir) = prepare("families");
    let cubism = dir.path().join("synthetic.a2dpack");
    let mut package = support::cubism_package(true);
    package.manifest.import_warnings.push("a curve was dropped".into());
    package.write_to(&cubism).expect("the package should write");
    let mut package = a2d_pack::Package::read_from(&spine).expect("the package should read");
    package.manifest.import_warnings.push("a bone was dropped".into());
    package.write_to(&spine).expect("the package should write");
    let config_file = config_dir.join("config.json");

    // The third run names nothing, so it reopens the one shown last, which is
    // not the first in the list.
    let runs = [(true, &cubism), (true, &spine), (false, &spine), (true, &cubism)];
    for (run, (named, opened)) in runs.into_iter().enumerate() {
        let package = named.then_some(opened.as_path());
        let Some(stdout) = run_or_skip_with(package, &config_dir, true) else { return };
        assert!(presented_frames(&stdout) > 0, "run {run}:\n{stdout}");
        assert!(!stdout.contains("could not be loaded"), "run {run}:\n{stdout}");
        assert!(!stdout.contains("forgot"), "run {run}:\n{stdout}");
        // What a package recorded at import is shown when it is the one
        // opened, and nothing is said about one that is merely remembered.
        for (other, warning) in [(&cubism, "a curve was dropped"), (&spine, "a bone was dropped")] {
            let in_full = stdout.contains(&format!("recorded at import: {warning}"));
            assert_eq!(in_full, opened == other, "run {run}:\n{stdout}");
            let name = format!("{}: ", other.file_name().unwrap().to_string_lossy());
            assert!(!stdout.contains(&name), "run {run}:\n{stdout}");
        }

        let (config, _) = Config::load_from(&config_file);
        let listed: Vec<_> = config.models.iter().map(|m| &m.package).collect();
        let expected = if run == 0 { vec![&cubism] } else { vec![&cubism, &spine] };
        assert_eq!(listed, expected, "run {run}");
        assert_eq!(config.active_model().map(|m| &m.package), Some(opened), "run {run}");
    }

    // The last character cannot be opened this once: another stands in, the
    // user is told, and it is still the one to reopen next time.
    std::fs::rename(cubism.join("model.bin"), cubism.join("away")).expect("the model should move");
    let Some(stdout) = run_or_skip_with(None, &config_dir, true) else { return };
    assert!(stdout.contains("the last character could not be opened; showing"), "{stdout}");
    let (config, _) = Config::load_from(&config_file);
    assert_eq!(config.active_model().map(|m| &m.package), Some(&cubism));

    // One that is not on show is not opened, so its missing model goes unnoticed.
    let Some(stdout) = run_or_skip_with(Some(&spine), &config_dir, true) else { return };
    assert!(!stdout.contains("could not be loaded"), "{stdout}");
    let (config, _) = Config::load_from(&config_file);
    assert_eq!(config.models.iter().map(|m| &m.package).collect::<Vec<_>>(), [&cubism, &spine]);
}

#[test]
fn a_folder_that_is_no_package_is_remembered_and_reopened() {
    let (dir, package, config_dir) = prepare("folder");
    let Some(_) = run_or_skip(&package, &config_dir) else { return };
    std::fs::remove_file(dir.path().join("hero.png")).expect("the page should go");

    let Some(stdout) = run_or_skip(dir.path(), &config_dir) else { return };
    assert!(presented_frames(&stdout) > 0, "{stdout}");
    assert_eq!(stdout.matches("missing texture page: hero.png").count(), 1, "the import's own note:\n{stdout}");
    assert!(!stdout.contains("recorded at import"), "{stdout}");
    let (config, _) = Config::load_from(&config_dir.join("config.json"));
    let remembered: Vec<_> = config.models.iter().map(|m| &m.package).collect();
    let folder = dir.path().to_path_buf();
    assert_eq!(remembered, [&package, &folder]);
    assert_eq!(config.active_model().map(|m| &m.package), Some(&folder), "the one to reopen");

    // With nothing named it is imported once more; then a package is opened beside it.
    for named in [None, Some(package.as_path())] {
        let Some(stdout) = run_or_skip_with(named, &config_dir, true) else { return };
        assert!(presented_frames(&stdout) > 0, "{stdout}");
        assert_eq!(stdout.matches("missing texture page").count(), named.is_none() as usize, "{stdout}");
        assert!(!stdout.contains("forgot") && !stdout.contains("could not be"), "{stdout}");
        let (after, _) = Config::load_from(&config_dir.join("config.json"));
        assert_eq!(after.models.iter().map(|m| &m.package).collect::<Vec<_>>(), remembered);
        assert_eq!(after.active_model().map(|m| m.package.as_path()), Some(named.unwrap_or(&folder)));
    }

    // The next start would not know the importer that was asked for here.
    let chosen = dir.path().join("chosen");
    let guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let output = Command::new(env!("CARGO_BIN_EXE_animated2d"))
        .args(["preview", "--game", "generic", "--hidden", "--exit-after", DRAW_FOR])
        .arg(&folder)
        .env(CONFIG_DIR_ENV, &chosen)
        .output()
        .expect("the animated2d binary should be runnable");
    drop(guard);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let (config, _) = Config::load_from(&chosen.join("config.json"));
    assert_eq!(config.models, []);

    let output = run_viewer(Some(&dir.path().join("config")), &config_dir, true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && stderr.contains("no Spine skeleton found"), "{stderr}");
}

#[test]
fn a_second_run_restores_what_the_first_one_saved() {
    // Persistence is only worth anything if it survives a restart, which needs
    // two real processes sharing one config directory.
    let (_dir, package, config_dir) = prepare("restore");
    let config_file = config_dir.join("config.json");

    let Some(_) = run_or_skip(&package, &config_dir) else { return };
    let (first, _) = Config::load_from(&config_file);

    let Some(stdout) = run_or_skip(&package, &config_dir) else { return };
    let (second, _) = Config::load_from(&config_file);

    assert!(presented_frames(&stdout) > 0, "the restored run should draw too:\n{stdout}");
    assert_eq!(second.models.len(), 1, "a second run must not duplicate the package");
    assert_eq!(second.active_model().map(|m| &m.package), first.active_model().map(|m| &m.package));
    assert_eq!(second.active_model().map(|m| m.scale), first.active_model().map(|m| m.scale));
    assert_eq!(second.window.size, first.window.size);
}

/// The names of the programs that `id` started and that still run.
#[cfg(windows)]
fn children_of(id: u32) -> String {
    let query = format!("(Get-CimInstance Win32_Process -Filter 'ParentProcessId={id}').Name");
    let output = Command::new("powershell")
        .args(["-NoProfile", "-Command", &query])
        .stdin(Stdio::null())
        .output()
        .expect("PowerShell should be runnable");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_viewer_that_is_ended_instead_of_quit_has_saved_its_settings() {
    let (_dir, package, config_dir) = prepare("ended");
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // It quits by itself only in case this test cannot end it.
    let mut command = Command::new(env!("CARGO_BIN_EXE_animated2d"));
    command
        .arg("preview")
        .arg(&package)
        .args(["--hidden", "--exit-after", "300"])
        .env(CONFIG_DIR_ENV, &config_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // CREATE_NO_WINDOW: a console of its own, as from Explorer, but out of sight.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let mut viewer = command.spawn().expect("the animated2d binary should be runnable");
    let started = Instant::now();
    let (mut saved, mut exited, mut closed_at) = (false, None, None);
    while !saved && exited.is_none() && started.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(50));
        let (config, _) = Config::load_from(&config_dir.join("config.json"));
        saved = config.active_model().is_some_and(|m| m.package == package && m.place.is_some());
        closed_at = config.window.position;
        exited = viewer.try_wait().expect("the viewer should be there to ask");
    }
    #[cfg(windows)]
    let children = children_of(viewer.id());
    let _ = viewer.kill();
    let _ = viewer.wait();
    if exited.is_some() && std::env::var("A2D_REQUIRE_GPU").is_err() {
        return eprintln!("skipping: this machine cannot open a viewer window");
    }
    assert!(saved && exited.is_none(), "saved: {saved}, exited: {exited:?}");
    assert_eq!(closed_at, None, "a new viewer would open on top of the running one");
    #[cfg(windows)]
    assert!(!children.contains("conhost"), "an empty console window would stay open beside the character");
}

#[test]
fn quitting_keeps_what_another_viewer_saved_meanwhile() {
    let (dir, package, config_dir) = prepare("shared");
    let config_file = config_dir.join("config.json");
    let other = dir.path().join("other.a2dpack");
    // The viewer forgets a deleted package once it has read the settings, and
    // writes that down: the sign that it will not read them again before it
    // quits.
    let gone = dir.path().join("gone.a2dpack");
    let mut config = Config::default();
    config.add_or_select(&gone);
    config.add_or_select(&package);
    config.save_to(&config_file).expect("the config should be writable");

    let quit = Arc::new(AtomicBool::new(false));
    let meanwhile = std::thread::spawn({
        let (config_file, other, quit) = (config_file.clone(), other.clone(), quit.clone());
        move || {
            while std::fs::read_to_string(&config_file).map_or(true, |text| text.contains("gone.a2dpack")) {
                assert!(!quit.load(Ordering::Relaxed), "the viewer never forgot the deleted package");
                std::thread::sleep(Duration::from_millis(5));
            }
            let (mut config, _) = Config::load_from(&config_file);
            config.models[0].scale = 2.5;
            config.add_or_select(&other);
            config.save_to(&config_file).expect("the config should be writable");
        }
    });
    let ran = run_or_skip(&package, &config_dir);
    quit.store(true, Ordering::Relaxed);
    meanwhile.join().expect("the other viewer's save should work");
    let Some(stdout) = ran else { return };

    assert!(presented_frames(&stdout) > 0, "{stdout}");
    let (config, _) = Config::load_from(&config_file);
    let saved: Vec<_> = config.models.iter().map(|m| (&m.package, m.scale)).collect();
    assert_eq!(saved, [(&package, 2.5), (&other, 1.0)]);
    assert_eq!(config.active, 0, "the viewer that closed last is the one to reopen");
}

#[test]
fn a_character_opens_where_its_window_last_stood() {
    let (_dir, package, config_dir) = prepare("place");
    let config_file = config_dir.join("config.json");
    let mut config = Config::default();
    config.window.position = Some((40, 50));
    config.add_or_select(&package);
    // The second place is on no screen, so the platform picks one instead.
    let own = Place { position: Some((210, 120)), size: (300, 400) };
    let away = Place { position: Some((-30_000, -30_000)), ..own };
    for (place, kept) in [(own, true), (away, false)] {
        config.models[0].place = Some(place);
        config.save_to(&config_file).expect("the config should be writable");
        let Some(stdout) = run_or_skip(&package, &config_dir) else { return };
        assert!(presented_frames(&stdout) > 0, "{stdout}");
        let (saved, _) = Config::load_from(&config_file);
        // Wayland does not tell where a window is.
        if matches!(saved.models[0].place, Some(Place { position: None, .. })) {
            return;
        }
        assert_eq!(saved.models[0].place == Some(place), kept, "{saved:?}");
        assert_eq!(saved.window.position, saved.models[0].place.and_then(|p| p.position), "the last window's place");
        assert_eq!(saved.window.size, own.size);
    }
}

#[test]
fn an_out_of_range_config_is_repaired_rather_than_refused() {
    // A stale or hand-edited file must not stop the viewer opening: it is
    // clamped, the repair is reported, and the run proceeds. `Config` unit
    // tests cover the clamping itself; what only a real run proves is that the
    // repaired values are ones a window can actually be built from.
    let (_dir, package, config_dir) = prepare("repair");
    std::fs::create_dir_all(&config_dir).expect("config dir should be creatable");
    let config_file = config_dir.join("config.json");
    std::fs::write(
        &config_file,
        r#"{"version":1,"window":{"size":[1,999999],"alwaysOnTop":true,"clickThrough":false},
            "models":[{"package":"hero.a2dpack","scale":9999.0,"offset":[0.0,0.0]}],"active":42}"#,
    )
    .expect("config should be writable");

    let Some(stdout) = run_or_skip(&package, &config_dir) else { return };
    assert!(stdout.contains("clamped"), "the repair should be reported:\n{stdout}");
    assert!(stdout.contains("hero.a2dpack could not be loaded"), "{stdout}");
    assert!(presented_frames(&stdout) > 0, "the repaired config should still draw:\n{stdout}");

    let (config, _) = Config::load_from(&config_file);
    assert!(config.window.size.0 >= 64 && config.window.size.1 <= 8192, "{:?}", config.window.size);
    assert!(config.active < config.models.len(), "the active index should be in range");
    // A relative legacy entry depends on the start directory, so it is not
    // provably dead and must survive with its settings.
    assert!(
        config.models.iter().any(|m| m.package == Path::new("hero.a2dpack")),
        "the remembered entry should not be forgotten: {:?}",
        config.models
    );
}

#[test]
fn a_package_that_does_not_exist_fails_with_a_clear_message() {
    let dir = temp_dir("missing");
    let output = run_viewer(Some(&dir.path().join("nope.a2dpack")), &dir.path().join("config"), true);
    assert!(!output.status.success(), "opening a missing package should fail");

    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(text.contains("no models were loaded"), "{text}");
}

#[test]
fn a_broken_package_fails_instead_of_showing_a_remembered_character() {
    let (dir, good, config_dir) = prepare("instead");
    let Some(_) = run_or_skip(&good, &config_dir) else { return };
    let config_file = config_dir.join("config.json");
    let before = std::fs::read(&config_file).expect("the first run saves its settings");

    let broken = dir.path().join("broken.a2dpack");
    a2d_pack::Package::read_from(&good).expect("read").write_to(&broken).expect("write");
    std::fs::remove_file(broken.join("model.bin")).expect("the model should go");
    let output = run_viewer(Some(&broken), &config_dir, true);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stdout}");
    assert!(stdout.contains("could not be loaded"), "the cause is missing:\n{stdout}");
    assert!(stderr.contains("broken.a2dpack could not be opened"), "{stderr}");
    assert_eq!(std::fs::read(&config_file).expect("still there"), before, "the settings should stay");
}

#[test]
fn reopening_with_nothing_remembered_says_how_to_open_a_character() {
    let dir = temp_dir("nothing");
    let output = run_viewer(None, &dir.path().join("config"), true);
    assert!(!output.status.success(), "there is nothing to reopen");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("animated2d preview <input>"), "{stdout}");
}

/// Explorer gives the program a console window of its own, which closes with it.
#[cfg(windows)]
#[test]
fn only_a_failed_start_from_explorer_waits_until_it_is_read() {
    let empty = temp_dir("explorer");
    // Both have a console of their own, whose window is hidden here, and nobody
    // who presses Enter. The second one's output goes to files.
    let script = r#"
        $folder = '"' + $env:A2D_TEST_FOLDER + '"'
        $viewer = Start-Process $env:A2D_TEST_VIEWER $folder -WindowStyle Hidden -PassThru
        $waits = -not $viewer.WaitForExit(5000)
        if ($waits) { $viewer.Kill() }
        $files = @{ RedirectStandardOutput = "$env:A2D_TEST_FOLDER\out"; RedirectStandardError = "$env:A2D_TEST_FOLDER\err" }
        $viewer = Start-Process $env:A2D_TEST_VIEWER $folder -WindowStyle Hidden -PassThru @files
        $ends = $viewer.WaitForExit(30000)
        if (-not $ends) { $viewer.Kill() }
        "input $(-not [Console]::IsInputRedirected), waits $waits, ends $ends" |
            Set-Content "$env:A2D_TEST_FOLDER\result"
    "#;
    // The script needs a console it could type into, to hand it on. This test may
    // have none.
    let in_a_console =
        "Start-Process powershell '-NoProfile -Command iex $env:A2D_TEST_SCRIPT' -WindowStyle Hidden -Wait";
    let output = Command::new("powershell")
        .args(["-NoProfile", "-Command", in_a_console])
        .env("A2D_TEST_SCRIPT", script)
        .env("A2D_TEST_VIEWER", env!("CARGO_BIN_EXE_animated2d"))
        .env("A2D_TEST_FOLDER", empty.path())
        .env(CONFIG_DIR_ENV, empty.path())
        .output()
        .expect("PowerShell should be runnable");
    let result = std::fs::read_to_string(empty.path().join("result")).unwrap_or_default();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(result.trim(), "input True, waits True, ends True", "{stderr}");
    let said = std::fs::read_to_string(empty.path().join("err")).unwrap_or_default();
    assert!(said.contains("error:") && !said.contains("Press Enter"), "{said}");
}

#[test]
fn a_nonsense_exit_deadline_is_refused_before_anything_opens() {
    let dir = temp_dir("bad-flag");
    let output = Command::new(env!("CARGO_BIN_EXE_animated2d"))
        .args(["preview", "whatever.a2dpack", "--exit-after", "-5"])
        .env(CONFIG_DIR_ENV, dir.path())
        .output()
        .expect("the animated2d binary should be runnable");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("positive number of seconds"), "{stderr}");
}

#[cfg(windows)]
#[test]
fn the_windows_viewer_presents_through_directcomposition_with_premultiplied_alpha() {
    // The bug this guards: a swapchain bound to a window handle is opaque on
    // Windows, so the "transparent" window was a black rectangle and the viewer
    // logged "no transparent surface mode". Presenting through a
    // DirectComposition visual on DX12 is what makes PreMultiplied available.
    // A hidden window is enough to prove the surface and its alpha mode; that
    // the pixels really are see-through needs a visible window and a backdrop
    // (see `tests/README.md`).
    let (_dir, package, config_dir) = prepare("dcomp");
    let Some(stdout) = run_or_skip(&package, &config_dir) else { return };

    assert!(presented_frames(&stdout) > 0, "{stdout}");
    assert!(!stdout.contains("no transparent surface mode"), "the window fell back to an opaque surface:\n{stdout}");
    assert!(
        stdout.contains("on Dx12 with PreMultiplied alpha"),
        "expected the DX12 composition path with premultiplied alpha:\n{stdout}"
    );
    assert!(!stdout.contains("no plain 8-bit format"), "the surface would change the colours:\n{stdout}");
}

#[test]
#[ignore = "opens a visible window; set A2D_VISIBLE_VIEWER_TESTS=1 and run with --ignored"]
fn a_visible_window_redraws_on_request() {
    // Every other run here is hidden and draws from `about_to_wait`, so none of
    // them touches the visible trigger: `request_redraw` and the
    // `RedrawRequested` handler. Delete either and they all still pass while the
    // real viewer freezes. This is the one test that launches a visible window.
    if std::env::var("A2D_VISIBLE_VIEWER_TESTS").is_err() {
        return;
    }
    let (_dir, package, config_dir) = prepare("visible");
    let Some(stdout) = run_or_skip_with(Some(&package), &config_dir, false) else { return };
    assert!(
        presented_frames(&stdout) > 0,
        "the visible window never redrew:
{stdout}"
    );
}

#[test]
fn an_activation_failure_is_classified_as_environmental() {
    // `App::activate` failing surfaces as `error: could not start the viewer:
    // <cause>`. The cause decides: a missing adapter or window is the machine,
    // while a viewer or runtime failure is our bug and must fail the suite.
    assert!(is_environmental("error: could not start the viewer: no suitable GPU adapter: none"));
    assert!(is_environmental("error: could not start the viewer: could not create a window: denied"));
    assert!(!is_environmental("error: could not start the viewer: no animation named idle"));
    assert!(!is_environmental("error: the package is corrupt"));
}
