//! End-to-end pipeline test: source assets → inspect → import → validate → preview.
//!
//! The fixture is synthetic and generated at test time. Spec §11 forbids
//! committing extracted game assets, and a hand-authored minimal model exercises
//! the same code paths. Tests that need a real asset belong behind `#[ignore]`
//! and an env var — see `tests/README.md`.

use std::sync::atomic::{AtomicU32, Ordering};

#[path = "support/mod.rs"]
mod support;

use support::{png_chunks_are_valid, Fixture, TempDir};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp_dir(label: &str) -> TempDir {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("a2d-{}-{}-{}", label, std::process::id(), n));
    TempDir::new(path)
}

/// Runs a command and returns what it printed.
fn capture(f: impl FnOnce(&mut Vec<u8>) -> Result<(), String>) -> String {
    let mut out = Vec::new();
    match f(&mut out) {
        Ok(()) => String::from_utf8(out).expect("output should be UTF-8"),
        Err(e) => panic!("command failed: {e}\npartial output:\n{}", String::from_utf8_lossy(&out)),
    }
}

#[test]
fn inspect_identifies_every_file_and_the_character() {
    let dir = temp_dir("inspect");
    Fixture::spine_json().write_to(dir.path());

    let text = capture(|out| a2d_cli::inspect(out, dir.path(), None).map_err(|e| e.to_string()));

    // Every file is classified by content.
    assert!(text.contains("hero.json  —  spine skeleton 3.8.99 (json)"), "{text}");
    assert!(text.contains("hero.atlas  —  spine atlas"), "{text}");
    assert!(text.contains("hero.png  —  texture (png)"), "{text}");

    // The character is described.
    assert!(text.contains("Character: hero"), "{text}");
    assert!(text.contains("version:  spine 3.8.99"), "{text}");
    assert!(text.contains("bones:    3"), "{text}");
    assert!(text.contains("slots:    2"), "{text}");
    assert!(text.contains("hero.png (64x64)"), "{text}");
    assert!(text.contains("idle"), "{text}");
    assert!(text.contains("walk"), "{text}");
    assert!(text.contains("bounds:"), "{text}");
    assert!(text.contains("Loaded cleanly."), "{text}");
}

#[test]
fn inspect_accepts_a_single_file_and_finds_its_siblings() {
    let dir = temp_dir("inspect-file");
    Fixture::spine_json().write_to(dir.path());
    let text = capture(|out| a2d_cli::inspect(out, &dir.path().join("hero.json"), None).map_err(|e| e.to_string()));
    assert!(text.contains("Character: hero"), "{text}");
    assert!(text.contains("hero.atlas"), "{text}");
}

#[test]
fn import_writes_a_package_that_validates_cleanly() {
    let dir = temp_dir("import");
    Fixture::spine_json().write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");

    let text = capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));
    assert!(text.contains("Imported hero"), "{text}");
    assert!(text.contains("source format: spine-3.8"), "{text}");
    assert!(text.contains("default:       idle"), "{text}");
    assert!(text.contains("Loaded cleanly."), "{text}");

    // The documented package layout is on disk.
    assert!(package_dir.join("manifest.json").is_file(), "manifest.json should exist");
    assert!(package_dir.join("model.bin").is_file(), "model.bin should exist");
    assert!(package_dir.join("textures").join("hero.png").is_file(), "the texture page should be copied");

    let text = capture(|out| a2d_cli::validate(out, &package_dir).map(|_| ()).map_err(|e| e.to_string()));
    assert!(text.contains("textures:      1/1"), "{text}");
    assert!(text.contains("No problems found."), "{text}");
    assert!(!text.contains("Recorded at import"), "a clean import has no notes to list: {text}");
}

#[test]
fn the_manifest_matches_its_committed_golden() {
    let dir = temp_dir("golden-manifest");
    Fixture::spine_json().write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));

    let actual = std::fs::read_to_string(package_dir.join("manifest.json")).unwrap();
    let expected = "\
{
  \"formatVersion\": 24,
  \"modelType\": \"spine\",
  \"sourceGame\": \"generic\",
  \"sourceFormat\": \"spine-3.8\",
  \"displayName\": \"hero\",
  \"defaultAnimation\": \"idle\",
  \"textures\": [
    {
      \"file\": \"hero.png\",
      \"size\": [
        64,
        64
      ],
      \"premultipliedAlpha\": false
    }
  ],
  \"animations\": [
    {
      \"name\": \"idle\",
      \"duration\": 1.0
    },
    {
      \"name\": \"walk\",
      \"duration\": 0.5
    }
  ]
}
";
    assert_eq!(actual, expected, "manifest golden mismatch");
}

#[test]
fn importing_twice_produces_byte_identical_output() {
    // Deterministic serialisation is what golden tests depend on (spec §10).
    let dir = temp_dir("determinism");
    Fixture::spine_json().write_to(dir.path());

    let first = dir.path().join("a.a2dpack");
    let second = dir.path().join("b.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &first, None).map_err(|e| e.to_string()));
    capture(|out| a2d_cli::import(out, dir.path(), &second, None).map_err(|e| e.to_string()));

    for file in ["manifest.json", "model.bin"] {
        let a = std::fs::read(first.join(file)).unwrap();
        let b = std::fs::read(second.join(file)).unwrap();
        assert_eq!(a, b, "{file} differs between runs");
    }
}

#[test]
fn a_reimported_package_reproduces_the_same_model_bytes() {
    // source → IR → model.bin → IR → model.bin must be a fixed point.
    let dir = temp_dir("fixed-point");
    Fixture::spine_json().write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));

    let first = std::fs::read(package_dir.join("model.bin")).unwrap();
    let package = a2d_pack::Package::read_from(&package_dir).unwrap();
    let second = package.encode_model().unwrap();
    assert_eq!(first, second);
}

#[test]
fn preview_exports_the_regression_timestamps() {
    let dir = temp_dir("preview");
    Fixture::spine_json().write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));

    // With an output directory `preview` renders offscreen. Without one it
    // opens a window, which an event loop on a test thread cannot do — that
    // path is exercised by running the binary, not from here.
    let frames = dir.path().join("frames");
    let mut out = Vec::new();
    match a2d_cli::preview(&mut out, &package_dir, Some(&frames), a2d_cli::ViewerFlags::default()) {
        Ok(()) => {}
        Err(e) if e.to_string().contains("no suitable GPU adapter") => {
            eprintln!("skipping: {e}");
            return;
        }
        Err(e) => panic!("preview failed: {e}\n{}", String::from_utf8_lossy(&out)),
    }
    let text = String::from_utf8(out).expect("output should be UTF-8");

    assert!(text.contains("Model:     hero"), "{text}");
    assert!(text.contains("Animation: idle"), "{text}");
    for time in ["t=0", "t=0.25", "t=0.5", "t=1"] {
        assert!(text.contains(time), "expected {time} in:\n{text}");
    }
    assert!(text.contains("fingerprint"), "{text}");
    assert_eq!(std::fs::read_dir(&frames).unwrap().count(), 4, "one PNG per timestamp");
}

#[test]
fn preview_refuses_game_for_a_package() {
    let dir = temp_dir("preview-game");
    Fixture::spine_json().write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));

    // --game picks an importer; on a package it would be silently ignored.
    let flags =
        a2d_cli::ViewerFlags { game: a2d_cli::parse_game(Some("spine_bytes")).expect("name"), ..Default::default() };
    let err = a2d_cli::preview(&mut Vec::new(), &package_dir, Some(&dir.path().join("frames")), flags).unwrap_err();
    assert!(err.to_string().contains("is already a package"), "{err}");

    // A mistyped path is reported as missing, not blamed on the flag.
    let missing = dir.path().join("typo.a2dpack");
    let err = a2d_cli::preview(&mut Vec::new(), &missing, Some(&dir.path().join("frames")), flags).unwrap_err();
    assert!(!err.to_string().contains("--game"), "{err}");
}

#[test]
fn a_missing_texture_is_reported_rather_than_failing_the_import() {
    let dir = temp_dir("missing-texture");
    let mut fixture = Fixture::spine_json();
    fixture.texture = None;
    fixture.write_to(dir.path());

    let package_dir = dir.path().join("hero.a2dpack");
    let text = capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));
    assert!(text.contains("Loaded with warnings:"), "{text}");
    assert!(text.contains("hero.png"), "{text}");

    // And the package still validates — reporting the gap, not hiding it.
    let text = capture(|out| a2d_cli::validate(out, &package_dir).map(|_| ()).map_err(|e| e.to_string()));
    assert!(text.contains("texture page"), "{text}");
}

#[test]
fn validate_prints_the_default_motion_and_the_handovers_of_a_cubism_package() {
    use a2d_core::ir::cubism::{Motion, MotionHandover};
    let mut package = support::cubism_package(true);
    let a2d_pack::PackageModel::Cubism(ir) = &mut package.model else { panic!("a Cubism package") };
    ir.motions.push(Motion { name: "wave".into(), duration: 3.0, ..Motion::default() });
    ir.default_motion = Some("idle".into());
    ir.handovers.push(MotionHandover {
        from: "wave".into(),
        handover: a2d_core::Handover { animation: "idle".into(), at: 2.75, mix: 0.25, starts_in: None },
    });
    ir.motions.push(Motion { name: "touch".into(), duration: 1.0, ..Motion::default() });
    ir.handovers.push(MotionHandover {
        from: "touch".into(),
        handover: a2d_core::Handover { animation: "wave".into(), at: 1.0, mix: 0.25, starts_in: Some("idle".into()) },
    });
    let dir = temp_dir("validate-handovers");
    let package_dir = dir.path().join("model.a2dpack");
    package.write_to(&package_dir).expect("the package should write");

    let text = capture(|out| a2d_cli::validate(out, &package_dir).map(|_| ()).map_err(|e| e.to_string()));
    assert!(text.contains("default motion: idle"), "{text}");
    assert!(text.contains("wave -> idle  at 2.750 s, mix 0.250 s\n"), "{text}");
    assert!(text.contains("touch -> wave  at 1.000 s, mix 0.250 s, starts in idle\n"), "{text}");
    assert!(
        !text.contains("does not apply them yet"),
        "handovers are applied now, so validate must not say otherwise: {text}"
    );
}

#[test]
fn validate_reports_a_package_with_warnings_via_its_return_value() {
    let dir = temp_dir("validate-status");
    let mut fixture = Fixture::spine_json();
    fixture.texture = None;
    fixture.write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));

    let mut out = Vec::new();
    let clean = a2d_cli::validate(&mut out, &package_dir).unwrap();
    assert!(!clean, "a package with a missing texture should not report clean");
}

const IMPORT_NOTE_A: &str = "motions were recovered from clips without fade data";
const IMPORT_NOTE_B: &str = "look-at rig recovered from the prefab";
/// A degradation that is not a note and that leaves no trace in the model.
const IMPORT_WARNING: &str = "sequence timeline unsupported in animation \"idle\"";

/// What to record in the manifest of an imported fixture package.
struct Recorded {
    notes: Vec<&'static str>,
    warnings: Vec<&'static str>,
    with_texture: bool,
    format_version: Option<u32>,
}

/// Imports the synthetic Spine fixture and rewrites the package with the given
/// entries recorded in its manifest.
fn package_with_recorded(label: &str, recorded: Recorded) -> (TempDir, std::path::PathBuf) {
    let dir = temp_dir(label);
    let mut fixture = Fixture::spine_json();
    if !recorded.with_texture {
        fixture.texture = None;
    }
    fixture.write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));

    let mut package = a2d_pack::Package::read_from(&package_dir).expect("the package should read");
    package.manifest.import_notes = recorded.notes.iter().map(|s| s.to_string()).collect();
    package.manifest.import_warnings = recorded.warnings.iter().map(|s| s.to_string()).collect();
    if let Some(version) = recorded.format_version {
        package.manifest.format_version = version;
    }
    std::fs::remove_dir_all(&package_dir).expect("the old package should be removable");
    package.write_to(&package_dir).expect("the package should write");
    (dir, package_dir)
}

#[test]
fn import_notes_are_information_and_do_not_fail_validate() {
    let recorded = Recorded {
        notes: vec![IMPORT_NOTE_A, IMPORT_NOTE_B],
        warnings: vec![],
        with_texture: true,
        format_version: None,
    };
    let (_dir, package_dir) = package_with_recorded("validate-notes", recorded);

    let mut out = Vec::new();
    let clean = a2d_cli::validate(&mut out, &package_dir).expect("validate should run");
    let text = String::from_utf8(out).expect("UTF-8");
    assert!(clean, "{text}");
    assert!(text.contains("Recorded at import (information, does not fail validation):"), "{text}");
    assert!(text.contains(&format!("- {IMPORT_NOTE_A}")), "{text}");
    assert!(text.contains(&format!("- {IMPORT_NOTE_B}")), "{text}");
    assert!(text.contains("No problems found."), "{text}");
    assert!(!text.contains("Problems:"), "{text}");

    let (code, text) = validate_exit_code(&package_dir);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains(IMPORT_NOTE_A) && text.contains(IMPORT_NOTE_B), "{text}");
}

#[test]
fn an_import_warning_with_no_trace_in_the_model_still_fails_validate() {
    let recorded = Recorded { notes: vec![], warnings: vec![IMPORT_WARNING], with_texture: true, format_version: None };
    let (_dir, package_dir) = package_with_recorded("validate-warning", recorded);

    let (code, text) = validate_exit_code(&package_dir);
    assert_eq!(code, Some(1), "{text}");
    let problems = text.split("Problems:").nth(1).expect("a Problems section");
    assert!(problems.contains(&format!("recorded at import: {IMPORT_WARNING}")), "{text}");
    assert!(!text.contains("Recorded at import (information"), "no notes were recorded: {text}");
}

#[test]
fn import_notes_do_not_hide_a_real_problem_and_stay_out_of_the_problems() {
    let recorded = Recorded { notes: vec![IMPORT_NOTE_A], warnings: vec![], with_texture: false, format_version: None };
    let (_dir, package_dir) = package_with_recorded("validate-notes-problem", recorded);

    let (code, text) = validate_exit_code(&package_dir);
    assert_eq!(code, Some(1), "{text}");
    let (info, problems) = text.split_once("Problems:").expect("a Problems section");
    assert!(info.contains("Recorded at import (information, does not fail validation):"), "{text}");
    assert!(info.contains(&format!("- {IMPORT_NOTE_A}")), "{text}");
    assert!(problems.contains("texture page"), "{text}");
    assert!(!problems.contains(IMPORT_NOTE_A), "a note is not a problem: {text}");
    assert!(!text.contains("No problems found."), "{text}");
}

#[test]
fn data_dropped_by_a_real_decoder_is_a_failing_import_warning_not_information() {
    // A top-level key the decoder does not know (a newer exporter's section,
    // say) is dropped, and the dropped data leaves nothing in the
    // model for `validate` to find. It must still fail validation.
    let dir = temp_dir("validate-unknown-key");
    let mut fixture = Fixture::spine_json();
    assert!(fixture.skeleton.trim_start().starts_with('{'));
    fixture.skeleton = fixture.skeleton.replacen('{', "{ \"sliders\": [],", 1);
    fixture.write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    let text = capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));
    assert!(text.contains("ignored unknown key `sliders`"), "{text}");

    let package = a2d_pack::Package::read_from(&package_dir).expect("the package should read");
    assert!(package.manifest.import_notes.is_empty(), "nothing here is information: {:?}", package.manifest);
    assert!(
        package.manifest.import_warnings.iter().any(|w| w.contains("sliders")),
        "{:?}",
        package.manifest.import_warnings
    );

    let (code, text) = validate_exit_code(&package_dir);
    assert_eq!(code, Some(1), "{text}");
    let problems = text.split("Problems:").nth(1).expect("a Problems section");
    assert!(problems.contains("recorded at import:") && problems.contains("sliders"), "{text}");
}

#[test]
fn a_defect_recorded_at_import_and_found_again_is_listed_once() {
    // The importer records the missing page, and `validate` finds it too.
    let dir = temp_dir("validate-dedup");
    let mut fixture = Fixture::spine_json();
    fixture.texture = None;
    fixture.write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));
    let package = a2d_pack::Package::read_from(&package_dir).expect("the package should read");
    assert!(!package.manifest.import_warnings.is_empty(), "the import should have recorded the missing page");

    let (code, text) = validate_exit_code(&package_dir);
    assert_eq!(code, Some(1), "{text}");
    assert_eq!(text.matches("hero.png").count(), 1, "the missing page is listed once: {text}");
}

#[test]
fn a_package_older_than_format_9_with_import_warnings_gets_a_hint() {
    let recorded =
        Recorded { notes: vec![], warnings: vec![IMPORT_NOTE_A], with_texture: true, format_version: Some(8) };
    let (_dir, package_dir) = package_with_recorded("validate-old-format", recorded);

    let (code, text) = validate_exit_code(&package_dir);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains(&format!("recorded at import: {IMPORT_NOTE_A}")), "{text}");
    assert!(text.contains("predates classified import notes"), "{text}");
}

/// A Spine 3.8 skeleton using what the runtime evaluates but `validate` once
/// called unsupported: a path constraint with all three path timelines,
/// transform constraints in local and relative mode, and an empty animation.
const CONSTRAINED_SKELETON_JSON: &str = r#"{
  "skeleton": { "spine": "3.8.99", "x": -60, "y": 0, "width": 120, "height": 48 },
  "bones": [
    { "name": "root" },
    { "name": "torso", "parent": "root", "y": 8, "length": 20 },
    { "name": "head", "parent": "torso", "y": 20, "length": 10 }
  ],
  "slots": [
    { "name": "body", "bone": "torso", "attachment": "body" },
    { "name": "head", "bone": "head", "attachment": "head" },
    { "name": "rail", "bone": "root", "attachment": "rail" }
  ],
  "transform": [
    { "name": "local-follow", "order": 0, "bones": [ "head" ], "target": "torso", "local": true },
    { "name": "relative-follow", "order": 1, "bones": [ "head" ], "target": "torso", "relative": true }
  ],
  "path": [
    { "name": "ride", "order": 2, "bones": [ "head" ], "target": "rail",
      "spacingMode": "fixed", "rotateMode": "chain", "position": 0.5 }
  ],
  "skins": [
    { "name": "default", "attachments": {
        "body": { "body": { "width": 32, "height": 32 } },
        "head": { "head": { "width": 16, "height": 16 } },
        "rail": { "rail": { "type": "path", "lengths": [ 100 ], "vertexCount": 6,
                            "vertices": [ -60, 0, -50, 0, -40, 0, 40, 0, 50, 0, 60, 0 ] } }
    } }
  ],
  "animations": {
    "idle": {
      "bones": { "torso": { "rotate": [ { "time": 0, "angle": 0 }, { "time": 1, "angle": 5 } ] } },
      "path": { "ride": {
        "position": [ { "time": 0, "position": 0 }, { "time": 1, "position": 1 } ],
        "spacing": [ { "time": 0, "spacing": 0 }, { "time": 1, "spacing": 4 } ],
        "mix": [ { "time": 0, "rotateMix": 1, "translateMix": 1 }, { "time": 1, "rotateMix": 0.5, "translateMix": 0.5 } ]
      } }
    },
    "stop": {}
  }
}
"#;

/// Runs the real binary's `validate` and returns its exit code with its output.
fn validate_exit_code(package_dir: &std::path::Path) -> (Option<i32>, String) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_animated2d"))
        .arg("validate")
        .arg(package_dir)
        .output()
        .expect("the animated2d binary should be runnable");
    (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned())
}

#[test]
fn supported_constraints_and_an_empty_animation_validate_with_exit_code_zero() {
    let dir = temp_dir("validate-supported");
    let mut fixture = Fixture::spine_json();
    fixture.skeleton = CONSTRAINED_SKELETON_JSON.into();
    fixture.write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");

    // `inspect` builds the runtime model and says it loaded cleanly; `validate`
    // must agree rather than call those features unsupported.
    let text = capture(|out| a2d_cli::inspect(out, dir.path(), None).map_err(|e| e.to_string()));
    assert!(text.contains("Loaded cleanly."), "{text}");

    let text = capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));
    assert!(text.contains("Loaded cleanly."), "the import itself should be clean: {text}");

    // The package really holds what is being tested, so a fixture typo cannot
    // turn this into a test of an empty skeleton.
    let package = a2d_pack::Package::read_from(&package_dir).expect("the package should read");
    let ir = package.model.as_spine().expect("a Spine package");
    assert_eq!(ir.path_constraints.len(), 1);
    assert_eq!(ir.transform_constraints.iter().filter(|c| c.local).count(), 1);
    assert_eq!(ir.transform_constraints.iter().filter(|c| c.relative).count(), 1);
    let idle = ir.animations.iter().find(|a| a.name == "idle").expect("idle");
    for kind in ["path position", "path spacing", "path mix"] {
        assert!(idle.timelines.iter().any(|t| t.type_name() == kind), "idle should key {kind}");
    }

    let text = capture(|out| a2d_cli::validate(out, &package_dir).map(|_| ()).map_err(|e| e.to_string()));
    assert!(text.contains("No problems found."), "{text}");
    assert!(!text.contains("unsupported"), "{text}");
    assert!(!text.contains("clamped"), "an empty animation clamps nothing: {text}");
    // The empty animation is still mentioned, as information.
    assert!(text.contains("\"stop\" (no timelines"), "{text}");

    let (code, text) = validate_exit_code(&package_dir);
    assert_eq!(code, Some(0), "{text}");
}

#[test]
fn a_genuinely_unsupported_constraint_still_fails_validate_with_exit_code_one() {
    // A three-bone IK chain: the runtime solves only the first two bones.
    let dir = temp_dir("validate-long-ik");
    let mut fixture = Fixture::spine_json();
    fixture.skeleton = CONSTRAINED_SKELETON_JSON.replace(
        r#""transform": ["#,
        r#""ik": [ { "name": "reach", "bones": [ "root", "torso", "head" ], "target": "head" } ],
  "transform": ["#,
    );
    fixture.write_to(dir.path());
    let package_dir = dir.path().join("hero.a2dpack");
    capture(|out| a2d_cli::import(out, dir.path(), &package_dir, None).map_err(|e| e.to_string()));

    let text = capture(|out| a2d_cli::validate(out, &package_dir).map(|_| ()).map_err(|e| e.to_string()));
    assert!(text.contains("ik with a 3-bone chain constraint \"reach\" unsupported"), "{text}");

    let (code, text) = validate_exit_code(&package_dir);
    assert_eq!(code, Some(1), "{text}");
}

#[test]
fn a_directory_with_no_skeleton_is_a_missing_skeleton_error() {
    let dir = temp_dir("empty");
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.path().join("readme.txt"), "nothing to see").unwrap();

    let mut out = Vec::new();
    let err = a2d_cli::inspect(&mut out, dir.path(), None).unwrap_err();
    assert!(err.to_string().contains("missing skeleton"), "{err}");
}

#[test]
fn two_atlases_with_no_stem_match_are_ambiguous_rather_than_guessed() {
    let dir = temp_dir("ambiguous");
    let mut fixture = Fixture::spine_json();
    fixture.skeleton_name = "skeleton.json".into();
    fixture.write_to(dir.path());
    // A second, unrelated atlas.
    std::fs::write(dir.path().join("other.atlas"), Fixture::atlas_text("other.png")).unwrap();

    let mut out = Vec::new();
    let err = a2d_cli::inspect(&mut out, dir.path(), None).unwrap_err();
    assert!(err.to_string().contains("ambiguous"), "{err}");
}

/// As the editor exports it: one character as both `.json` and `.skel`.
#[test]
fn a_folder_with_both_files_of_a_character_names_them_and_either_can_be_given() {
    let dir = temp_dir("both-files");
    Fixture::spine_json().write_to(dir.path());
    std::fs::copy(dir.path().join("hero.json"), dir.path().join("hero.skel")).unwrap();

    let output = dir.path().join("out.a2dpack");
    let err = a2d_cli::import(&mut Vec::new(), dir.path(), &output, None).unwrap_err().to_string();
    assert!(err.contains("hero.json, hero.skel"), "{err}");
    capture(|out| a2d_cli::import(out, &dir.path().join("hero.skel"), &output, None).map_err(|e| e.to_string()));
}

#[test]
fn an_unknown_importer_name_is_refused() {
    let dir = temp_dir("bad-game");
    Fixture::spine_json().write_to(dir.path());
    let mut out = Vec::new();
    let err = a2d_cli::inspect(&mut out, dir.path(), Some("not_a_known_shape")).unwrap_err();
    assert!(err.to_string().contains("not_a_known_shape"), "{err}");
}

#[test]
fn doubled_suffixes_are_handled() {
    // `.skel.bytes` / `.atlas.txt`, one of the shapes in the wild (spec §9.2).
    let dir = temp_dir("suffixes");
    let mut fixture = Fixture::spine_json();
    fixture.skeleton_name = "hero.skel.bytes".into();
    fixture.atlas_name = "hero.atlas.txt".into();
    fixture.write_to(dir.path());

    let text = capture(|out| a2d_cli::inspect(out, dir.path(), Some("spine_bytes")).map_err(|e| e.to_string()));
    assert!(text.contains("Importer: spine_bytes"), "{text}");
    assert!(text.contains("Character: hero"), "{text}");
    assert!(text.contains("Loaded cleanly."), "{text}");
}

#[test]
fn bundle_importers_pointed_at_a_loose_directory_explain_themselves() {
    let dir = temp_dir("stubs");
    Fixture::spine_json().write_to(dir.path());
    for (game, expected) in
        [("unity_spine", "holds objects, not loose files"), ("unity_cubism", "holds objects, not loose files")]
    {
        let mut out = Vec::new();
        let err = a2d_cli::inspect(&mut out, dir.path(), Some(game)).unwrap_err();
        assert!(err.to_string().contains(expected), "for {game}: {err}");
    }
}

/// Sanity check that the fixture's PNG is a real one, not just a header.
#[test]
fn the_fixture_png_is_a_valid_png() {
    let bytes = Fixture::png(64, 64);
    assert_eq!(a2d_import::classify(&bytes), a2d_import::AssetKind::Texture("png"));
    assert_eq!(a2d_import::generic::png_size(&bytes), Some((64, 64)));
    // Every chunk's CRC must check out.
    assert!(png_chunks_are_valid(&bytes), "fixture PNG has a bad chunk CRC");
}
