//! Decoding a `physics3.json` file into a [`Physics`] rig.
//!
//! The mapping is the one the official Unity SDK's JSON importer uses to build
//! the components a bundle serializes (read, nothing copied), so this yields
//! what is recovered from a Unity bundle, plus the frame rate `Meta.Fps` states,
//! which the bundles seen do not carry. See `docs/cubism-physics.md`.

use a2d_core::ir::cubism::{
    NormRange, Physics, PhysicsComponent, PhysicsGroup, PhysicsInput, PhysicsNormalization, PhysicsOutput,
    PhysicsParticle,
};
use a2d_core::{DecodeError, LoadReport, ModelKind};
use serde::de::IgnoredAny;
use serde::Deserialize;

use crate::json_keys::{Unknown, UnknownKeys};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct File {
    version: u32,
    meta: Meta,
    physics_settings: Vec<Setting>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Meta {
    effective_forces: Forces,
    fps: Option<f32>,
    physics_setting_count: Option<u64>,
    total_input_count: Option<u64>,
    total_output_count: Option<u64>,
    vertex_count: Option<u64>,
    #[serde(rename = "PhysicsDictionary")]
    _physics_dictionary: Option<IgnoredAny>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Forces {
    gravity: Vector,
    wind: Vector,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Vector {
    x: f32,
    y: f32,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Setting {
    #[serde(rename = "Id")]
    _id: Option<IgnoredAny>,
    input: Vec<Input>,
    output: Vec<Output>,
    vertices: Vec<Vertex>,
    normalization: Normalization,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reference {
    target: String,
    id: String,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Input {
    source: Reference,
    weight: f32,
    #[serde(rename = "Type")]
    kind: String,
    reflect: bool,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Output {
    destination: Reference,
    vertex_index: i64,
    scale: f32,
    weight: f32,
    #[serde(rename = "Type")]
    kind: String,
    reflect: bool,
    #[serde(flatten)]
    other: Unknown,
}

/// `Position` is not read: every SDK recomputes it from the radii at start.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Vertex {
    mobility: f32,
    delay: f32,
    acceleration: f32,
    radius: f32,
    #[serde(rename = "Position")]
    _position: Option<IgnoredAny>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Normalization {
    position: Range,
    angle: Range,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Range {
    minimum: f32,
    default: f32,
    maximum: f32,
    #[serde(flatten)]
    other: Unknown,
}

fn unknown_keys(file: &File, report: &mut LoadReport) {
    let mut unknown = UnknownKeys::default();
    let forces = &file.meta.effective_forces;
    unknown.add("", &file.other);
    unknown.add("Meta", &file.meta.other);
    unknown.add("EffectiveForces", &forces.other);
    unknown.add("Gravity", &forces.gravity.other);
    unknown.add("Wind", &forces.wind.other);
    for s in &file.physics_settings {
        unknown.add("PhysicsSettings", &s.other);
        for i in &s.input {
            unknown.add("Input", &i.other);
            unknown.add("Source", &i.source.other);
        }
        for o in &s.output {
            unknown.add("Output", &o.other);
            unknown.add("Destination", &o.destination.other);
        }
        for v in &s.vertices {
            unknown.add("Vertices", &v.other);
        }
        unknown.add("Normalization", &s.normalization.other);
        unknown.add("Normalization.Position", &s.normalization.position.other);
        unknown.add("Normalization.Angle", &s.normalization.angle.other);
    }
    unknown.report("physics", report);
}

fn component(kind: &str) -> Option<PhysicsComponent> {
    match kind {
        "X" => Some(PhysicsComponent::X),
        "Y" => Some(PhysicsComponent::Y),
        "Angle" => Some(PhysicsComponent::Angle),
        _ => None,
    }
}

/// Decodes `text`. A group that cannot be used is dropped and reported, naming
/// it by its place in the file; `None` when nothing usable is left.
pub fn parse(text: &str, report: &mut LoadReport) -> Result<Option<Physics>, DecodeError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let file: File = serde_json::from_str(text).map_err(|e| DecodeError::corrupt(format!("physics: {e}")))?;
    if file.version != 3 {
        return Err(DecodeError::unsupported_version(
            ModelKind::Cubism,
            file.version.to_string(),
            "only physics3.json version 3 is read",
        ));
    }
    unknown_keys(&file, report);
    let meta = file.meta;
    let settings = &file.physics_settings;
    let total = |count: fn(&Setting) -> usize| settings.iter().map(|s| count(s) as u64).sum::<u64>();
    for (what, declared, read) in [
        ("PhysicsSettingCount", meta.physics_setting_count, settings.len() as u64),
        ("TotalInputCount", meta.total_input_count, total(|s| s.input.len())),
        ("TotalOutputCount", meta.total_output_count, total(|s| s.output.len())),
        ("VertexCount", meta.vertex_count, total(|s| s.vertices.len())),
    ] {
        if let Some(declared) = declared.filter(|d| *d != read) {
            report.note(format!("physics: Meta.{what} says {declared} but the file holds {read}"));
        }
    }

    let forces = meta.effective_forces;
    let mut physics = Physics {
        gravity: (forces.gravity.x, forces.gravity.y),
        wind: (forces.wind.x, forces.wind.y),
        fps: None,
        groups: Vec::new(),
    };
    if !physics.forces_finite() {
        report.note(format!(
            "physics: gravity {:?} or wind {:?} is not finite; physics is not recovered",
            physics.gravity, physics.wind
        ));
        return Ok(None);
    }
    physics.fps = meta.fps.filter(|f| Physics::fps_in_range(*f));
    // The SDK reads zero or less as no rate too, so nothing is lost there.
    if let Some(fps) = meta.fps.filter(|f| *f > 0.0 && !Physics::fps_in_range(*f)) {
        report
            .note(format!("physics: a frame rate of {fps} is outside 1..=1000; one step per displayed frame is used"));
    }

    physics.groups = settings.iter().enumerate().filter_map(|(g, s)| group(g, s, report)).collect();
    if physics.groups.is_empty() {
        if settings.is_empty() {
            report.info("physics: the file has no settings, so there is nothing to simulate");
        } else {
            report.note(format!("physics: no usable group among the {} in the file", settings.len()));
        }
        return Ok(None);
    }
    Ok(Some(physics))
}

fn group(g: usize, raw: &Setting, report: &mut LoadReport) -> Option<PhysicsGroup> {
    let mut dropped = |why: String| {
        report.note(format!("physics group {g}: {why}; the group is dropped"));
        None
    };
    let mut inputs = Vec::with_capacity(raw.input.len());
    for i in &raw.input {
        let (Some(component), "Parameter") = (component(&i.kind), i.source.target.as_str()) else {
            return dropped(format!("input {:?} is a {:?} of a {:?}", i.source.id, i.kind, i.source.target));
        };
        inputs.push(PhysicsInput { source: i.source.id.clone(), component, weight: i.weight, reflect: i.reflect });
    }

    let mut outputs = Vec::with_capacity(raw.output.len());
    let mut unusable = Vec::new();
    let mut translating = Vec::new();
    for o in &raw.output {
        let (Some(component), "Parameter") = (component(&o.kind), o.destination.target.as_str()) else {
            return dropped(format!("output {:?} is a {:?} of a {:?}", o.destination.id, o.kind, o.destination.target));
        };
        // The SDK's importer gives `Scale` to the angle scale and zeroes the
        // translation scale, so an X or Y output is scaled by nothing.
        let scale = if component == PhysicsComponent::Angle { o.scale } else { 0.0 };
        let output = PhysicsOutput {
            destination: o.destination.id.clone(),
            particle: u32::try_from(o.vertex_index).unwrap_or(0),
            component,
            scale,
            weight: o.weight,
            reflect: o.reflect,
        };
        // Skip this output and keep the rest, as current SDKs do. They run
        // nothing for it either, so nothing is lost.
        if !output.reads_particle_in(raw.vertices.len()) {
            unusable.push(format!("{:?} reads particle {}", o.destination.id, o.vertex_index));
            continue;
        }
        if component != PhysicsComponent::Angle {
            translating.push(o.destination.id.clone());
        }
        outputs.push(output);
    }

    let n = &raw.normalization;
    // `NormRange::new` would swallow a NaN, so finiteness comes first.
    let ranges = [&n.position, &n.angle];
    if ranges.iter().any(|r| ![r.minimum, r.default, r.maximum].iter().all(|v| v.is_finite())) {
        return dropped("a normalization value is not finite".into());
    }
    let range = |r: &Range| NormRange::new(r.minimum, r.maximum, r.default);
    let group = PhysicsGroup {
        inputs,
        outputs,
        particles: raw
            .vertices
            .iter()
            .map(|v| PhysicsParticle {
                mobility: v.mobility,
                delay: v.delay,
                acceleration: v.acceleration,
                radius: v.radius,
            })
            .collect(),
        normalization: PhysicsNormalization { position: range(&n.position), angle: range(&n.angle) },
    };
    if let Some(problem) = group.problem() {
        return dropped(problem);
    }
    if !unusable.is_empty() {
        report.info(format!(
            "physics group {g}: output(s) dropped, out of a chain of {}: {}",
            raw.vertices.len(),
            unusable.join(", ")
        ));
    }
    if !translating.is_empty() {
        report.note(format!(
            "physics group {g}: X or Y output(s) get a scale of 0, as the SDK's importer gives them: {}",
            translating.join(", ")
        ));
    }
    Some(group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::sweep::sweep_text;
    use a2d_core::Degradation;

    /// Every number differs, so a swapped field shows.
    const FILE: &str = r#"{"Version":3,
      "Meta":{"PhysicsSettingCount":1,"TotalInputCount":2,"TotalOutputCount":1,"VertexCount":2,
        "EffectiveForces":{"Gravity":{"X":0.1,"Y":-0.9},"Wind":{"X":0.2,"Y":0.3}},
        "PhysicsDictionary":[{"Id":"S1","Name":"n"}]},
      "PhysicsSettings":[{"Id":"S1",
        "Input":[
          {"Source":{"Target":"Parameter","Id":"InA"},"Weight":60,"Type":"X","Reflect":false},
          {"Source":{"Target":"Parameter","Id":"InB"},"Weight":40,"Type":"Angle","Reflect":true}],
        "Output":[
          {"Destination":{"Target":"Parameter","Id":"Out"},"VertexIndex":1,"Scale":1.5,"Weight":75,"Type":"Angle","Reflect":true}],
        "Vertices":[
          {"Position":{"X":0,"Y":0},"Mobility":0.11,"Delay":0.12,"Acceleration":0.13,"Radius":0},
          {"Position":{"X":0,"Y":7},"Mobility":0.21,"Delay":0.22,"Acceleration":0.23,"Radius":7}],
        "Normalization":{"Position":{"Minimum":-11,"Default":1,"Maximum":12},
          "Angle":{"Minimum":-21,"Default":2,"Maximum":22}}}]}"#;

    #[test]
    fn every_field_lands_where_it_belongs() {
        let mut report = LoadReport::new();
        let physics = parse(FILE, &mut report).unwrap().unwrap();
        assert!(report.is_empty(), "{report}");
        let input = |source: &str, component, weight, reflect| PhysicsInput {
            source: source.into(),
            component,
            weight,
            reflect,
        };
        let particle =
            |mobility, delay, acceleration, radius| PhysicsParticle { mobility, delay, acceleration, radius };
        assert_eq!(
            physics,
            Physics {
                gravity: (0.1, -0.9),
                wind: (0.2, 0.3),
                fps: None,
                groups: vec![PhysicsGroup {
                    inputs: vec![
                        input("InA", PhysicsComponent::X, 60.0, false),
                        input("InB", PhysicsComponent::Angle, 40.0, true),
                    ],
                    outputs: vec![PhysicsOutput {
                        destination: "Out".into(),
                        particle: 1,
                        component: PhysicsComponent::Angle,
                        scale: 1.5,
                        weight: 75.0,
                        reflect: true,
                    }],
                    particles: vec![particle(0.11, 0.12, 0.13, 0.0), particle(0.21, 0.22, 0.23, 7.0)],
                    normalization: PhysicsNormalization {
                        position: NormRange { minimum: -11.0, maximum: 12.0, default: 1.0 },
                        angle: NormRange { minimum: -21.0, maximum: 22.0, default: 2.0 },
                    },
                }],
            }
        );
    }

    fn parsed(text: &str) -> (Option<Physics>, LoadReport) {
        let mut report = LoadReport::new();
        let physics = parse(text, &mut report).unwrap();
        (physics, report)
    }

    fn edited(from: &str, to: &str) -> (Option<Physics>, String) {
        assert!(FILE.contains(from), "{from}");
        let (physics, report) = parsed(&FILE.replacen(from, to, 1));
        (physics, report.to_string())
    }

    #[test]
    fn what_cannot_be_used_is_reported() {
        for (from, to, why) in [
            (r#""Weight":60"#, r#""Weight":101"#, "outside 0..=100"),
            (r#""Type":"X""#, r#""Type":"Z""#, "is a \"Z\""),
            (r#""Target":"Parameter","Id":"InA""#, r#""Target":"PartOpacity","Id":"InA""#, "PartOpacity"),
            (r#""Target":"Parameter","Id":"Out""#, r#""Target":"PartOpacity","Id":"Out""#, "PartOpacity"),
            (r#""Weight":75,"Type":"Angle""#, r#""Weight":75,"Type":"Z""#, "is a \"Z\""),
            (r#""Maximum":22"#, r#""Maximum":1e39"#, "normalization value is not finite"),
            (r#""Radius":7"#, r#""Radius":-7"#, "negative"),
            (r#""X":0.2"#, r#""X":1e39"#, "gravity"),
        ] {
            let (physics, report) = edited(from, to);
            assert!(physics.is_none() && report.contains(why), "{to}: {report}");
        }
        for (from, to, why) in [
            (r#""PhysicsSettingCount":1"#, r#""PhysicsSettingCount":9"#, "PhysicsSettingCount says 9"),
            (r#""TotalInputCount":2"#, r#""TotalInputCount":9"#, "TotalInputCount says 9"),
            (r#""TotalOutputCount":1"#, r#""TotalOutputCount":9"#, "TotalOutputCount says 9"),
            (r#""VertexCount":2"#, r#""VertexCount":9"#, "VertexCount says 9"),
        ] {
            let (physics, report) = edited(from, to);
            assert!(physics.is_some() && report.contains(why), "{to}: {report}");
        }
    }

    #[test]
    fn the_stated_frame_rate_is_kept_when_usable_and_reported_when_not() {
        let with = |fps: &str| edited(r#""VertexCount":2"#, &format!(r#""VertexCount":2,"Fps":{fps}"#));
        for (fps, rate) in [("1", 1.0), ("30", 30.0), ("120", 120.0), ("1000", 1000.0)] {
            let (physics, report) = with(fps);
            assert_eq!(physics.unwrap().fps, Some(rate));
            assert!(!report.contains("frame rate"), "{report}");
        }
        for fps in ["0", "-30", "null"] {
            let (physics, report) = with(fps);
            assert_eq!(physics.unwrap().fps, None, "{fps}");
            assert!(!report.contains("frame rate"), "{report}");
        }
        for fps in ["0.5", "1001", "1e39"] {
            let (physics, report) = with(fps);
            assert_eq!(physics.unwrap().fps, None, "{fps}");
            assert!(report.contains("outside 1..=1000; one step per displayed frame is used"), "{report}");
        }
        assert!(with("1001").1.contains("frame rate of 1001 is"));
    }

    #[test]
    fn only_the_output_with_a_bad_particle_is_dropped() {
        for bad in ["0", "2", "-1"] {
            let extra = format!(
                r#""Output":[{{"Destination":{{"Target":"Parameter","Id":"Bad"}},"VertexIndex":{bad},"Scale":1,"Weight":1,"Type":"Angle","Reflect":false}},"#
            );
            let (physics, report) = parsed(&FILE.replacen(r#""Output":["#, &extra, 1));
            let info = |w: &&Degradation| matches!(w, Degradation::Info(t) if t.contains("reads particle"));
            assert_eq!(report.warnings().iter().filter(info).count(), 1, "{report}");
            let report = report.to_string();
            let outputs = &physics.unwrap().groups[0].outputs;
            assert_eq!(outputs.len(), 1);
            assert_eq!(outputs[0].destination, "Out");
            assert!(report.contains(&format!("\"Bad\" reads particle {bad}")), "{report}");
        }
    }

    #[test]
    fn a_y_component_is_y() {
        let (physics, _) = edited(r#""Type":"X""#, r#""Type":"Y""#);
        assert_eq!(physics.unwrap().groups[0].inputs[0].component, PhysicsComponent::Y);
        let (physics, _) = edited(r#""Weight":75,"Type":"Angle""#, r#""Weight":75,"Type":"Y""#);
        assert_eq!(physics.unwrap().groups[0].outputs[0].component, PhysicsComponent::Y);
    }

    #[test]
    fn a_rig_with_nothing_usable_is_noted_but_an_empty_one_is_information() {
        let (physics, report) = parsed(&FILE.replacen(r#""Weight":60"#, r#""Weight":101"#, 1));
        assert!(physics.is_none());
        let none = "physics: no usable group among the 1 in the file";
        assert!(report.warnings().contains(&Degradation::Note(none.into())), "{report}");

        let text = r#"{"Version":3,"Meta":{"EffectiveForces":{"Gravity":{"X":0,"Y":-1},"Wind":{"X":0,"Y":0}}},
            "PhysicsSettings":[]}"#;
        let (physics, report) = parsed(text);
        assert!(physics.is_none());
        assert!(matches!(report.warnings(), [Degradation::Info(_)]), "{report}");
    }

    #[test]
    fn unknown_keys_are_reported_once_per_place() {
        // One in every object; those of `PhysicsDictionary` and a vertex's
        // `Position` are ignored whole, so theirs stay quiet.
        let (_, report) = parsed(&FILE.replace("{\"", "{\"Odd\":1,\""));
        let lines: Vec<String> = report.warnings().iter().map(|w| w.to_string()).collect();
        let places = [
            "",
            " Destination",
            " EffectiveForces",
            " Gravity",
            " Input",
            " Meta",
            " Normalization",
            " Normalization.Angle",
            " Normalization.Position",
            " Output",
            " PhysicsSettings",
            " Source",
            " Vertices",
            " Wind",
        ];
        assert_eq!(lines, places.map(|p| format!("physics{p}: ignored unknown key `Odd`")));
    }

    #[test]
    fn a_translating_output_is_unscaled_and_reported() {
        for kind in ["X", "Y"] {
            let (physics, report) = edited(r#""Weight":75,"Type":"Angle""#, &format!(r#""Weight":75,"Type":"{kind}""#));
            assert_eq!(physics.unwrap().groups[0].outputs[0].scale, 0.0);
            assert!(report.contains("scale of 0"), "{report}");
        }
    }

    #[test]
    fn bad_files_are_errors() {
        for text in [
            "not json".to_string(),
            FILE.replacen(r#""Version":3"#, r#""Version":4"#, 1),
            FILE.replacen(r#""Radius":7"#, r#""Radius":7,"Radius":8"#, 1),
            FILE.replacen(r#""Normalization""#, r#""Other""#, 1),
        ] {
            assert!(parse(&text, &mut LoadReport::new()).is_err(), "{text}");
        }
        assert!(parse(&format!("\u{feff}{FILE}"), &mut LoadReport::new()).is_ok());
    }

    #[test]
    fn corrupted_text_never_panics() {
        sweep_text("physics3", FILE.as_bytes(), |b| {
            if let Ok(text) = std::str::from_utf8(b) {
                let _ = parse(text, &mut LoadReport::new());
            }
        });
    }
}
