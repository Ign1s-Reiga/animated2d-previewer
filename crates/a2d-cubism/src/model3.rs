//! Reading a `model3.json`: the manifest of a loose Cubism export.
//!
//! It only names things; the paths come back as written, relative to the file,
//! and are untrusted. Opening them is the importer's job.

use std::collections::BTreeMap;

use a2d_core::{DecodeError, LoadReport, ModelKind};
use serde::de::IgnoredAny;
use serde::Deserialize;

use crate::json_keys::{Unknown, UnknownKeys};

/// What a `model3.json` lists, as far as it is used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model3 {
    pub moc: String,
    /// Texture pages, in the order drawables index them.
    pub textures: Vec<String>,
    pub physics: Option<String>,
    /// Every motion entry, in group name order and then list order.
    pub motions: Vec<MotionRef>,
    pub hit_areas: Vec<HitAreaRef>,
}

/// One motion entry.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionRef {
    pub file: String,
    /// Replaces the motion file's own fade; `None` when not stated.
    pub fade_in: Option<f32>,
    pub fade_out: Option<f32>,
}

/// One `HitAreas` entry: a drawable ID and the name given to it.
#[derive(Debug, Clone, PartialEq)]
pub struct HitAreaRef {
    pub drawable_id: String,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct File {
    version: u32,
    file_references: References,
    groups: Option<Vec<Group>>,
    hit_areas: Option<Vec<HitArea>>,
    /// The character's name, which some exporters add; nothing needs it.
    #[serde(rename = "Name")]
    _name: Option<IgnoredAny>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct References {
    moc: String,
    textures: Option<Vec<String>>,
    physics: Option<String>,
    pose: Option<String>,
    user_data: Option<String>,
    expressions: Option<Vec<IgnoredAny>>,
    motions: Option<BTreeMap<String, Vec<Motion>>>,
    /// Names for the editor's own lists; nothing is lost without them.
    #[serde(rename = "DisplayInfo")]
    _display_info: Option<IgnoredAny>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Motion {
    file: String,
    fade_in_time: Option<f32>,
    fade_out_time: Option<f32>,
    sound: Option<String>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Group {
    #[serde(default)]
    name: String,
    #[serde(default)]
    ids: Vec<String>,
    #[serde(rename = "Target")]
    _target: Option<IgnoredAny>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HitArea {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(flatten)]
    other: Unknown,
}

/// Decodes `text`, reporting what it lists that nothing here supports.
pub fn parse(text: &str, report: &mut LoadReport) -> Result<Model3, DecodeError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let file: File = serde_json::from_str(text).map_err(|e| DecodeError::corrupt(format!("model3: {e}")))?;
    if file.version != 3 {
        return Err(DecodeError::unsupported_version(
            ModelKind::Cubism,
            file.version.to_string(),
            "only model3.json version 3 is read",
        ));
    }
    let refs = file.file_references;
    let groups = file.groups.unwrap_or_default();
    let hit_areas = file.hit_areas.unwrap_or_default();
    let motions: Vec<Motion> = refs.motions.unwrap_or_default().into_values().flatten().collect();

    let mut unknown = UnknownKeys::default();
    unknown.add("", &file.other);
    unknown.add("FileReferences", &refs.other);
    motions.iter().for_each(|m| unknown.add("Motions", &m.other));
    groups.iter().for_each(|g| unknown.add("Groups", &g.other));
    hit_areas.iter().for_each(|h| unknown.add("HitAreas", &h.other));
    unknown.report("model", report);

    let named = |v: Option<String>| v.filter(|s| !s.is_empty());
    let expressions = refs.expressions.map_or(0, |e| e.len());
    if expressions > 0 {
        report.note(format!(
            "an expression list is present and not applied (expressions are not supported): {expressions} listed"
        ));
    }
    if named(refs.pose).is_some() {
        report.note("a pose file is listed and not applied (poses are not supported)");
    }
    if named(refs.user_data).is_some() {
        report.note("a user data file is listed and not applied (user data is not supported)");
    }
    for group in groups.iter().filter(|g| !g.ids.is_empty()) {
        let what = match group.name.as_str() {
            "EyeBlink" => "eye blink",
            "LipSync" => "mouth",
            _ => "unknown",
        };
        report.note(format!(
            "{what} parameter group {:?} is present and not applied: {} parameter(s)",
            group.name,
            group.ids.len()
        ));
    }
    let sounds = motions.iter().filter(|m| m.sound.as_deref().is_some_and(|s| !s.is_empty())).count();
    if sounds > 0 {
        report.note(format!("{sounds} motion sound(s) are listed and not played (audio is not supported)"));
    }

    let fade = |v: Option<f32>| v.filter(|v| v.is_finite() && *v >= 0.0);
    Ok(Model3 {
        moc: refs.moc,
        textures: refs.textures.unwrap_or_default(),
        physics: named(refs.physics),
        motions: motions
            .into_iter()
            .map(|m| MotionRef { file: m.file, fade_in: fade(m.fade_in_time), fade_out: fade(m.fade_out_time) })
            .collect(),
        hit_areas: hit_areas.into_iter().map(|h| HitAreaRef { drawable_id: h.id, name: h.name }).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> (Model3, Vec<String>) {
        let mut report = LoadReport::new();
        let model = parse(json, &mut report).expect("parses");
        (model, report.warnings().iter().map(ToString::to_string).collect())
    }

    #[test]
    fn a_full_manifest_reads_in_order_and_names_what_it_cannot_use() {
        let (model, notes) = read(
            "\u{feff}{\"Version\":3,\"Name\":\"x\",\"Odd\":1,
            \"FileReferences\":{\"Moc\":\"m.moc3\",\"Textures\":[\"b.png\",\"a.png\"],\"Physics\":\"p.json\",
              \"Pose\":\"pose.json\",\"UserData\":\"u.json\",\"DisplayInfo\":\"d.json\",\"Expressions\":[{},{}],\"New\":0,
              \"Motions\":{\"z\":[{\"File\":\"z.json\",\"Sound\":\"s.wav\",\"Extra\":0}],
                          \"a\":[{\"File\":\"a.json\",\"FadeInTime\":0.25,\"FadeOutTime\":-1}]}},
            \"Groups\":[{\"Target\":\"Parameter\",\"Name\":\"EyeBlink\",\"Ids\":[\"L\",\"R\"]},
                       {\"Name\":\"LipSync\",\"Ids\":[\"M\"]},{\"Name\":\"Empty\",\"Ids\":[]}],
            \"HitAreas\":[{\"Id\":\"HitHead\",\"Name\":\"Head\"}]}",
        );
        assert_eq!((model.moc.as_str(), model.physics.as_deref()), ("m.moc3", Some("p.json")));
        assert_eq!(model.textures, ["b.png", "a.png"]);
        let motions: Vec<_> = model.motions.iter().map(|m| (m.file.as_str(), m.fade_in, m.fade_out)).collect();
        assert_eq!(motions, [("a.json", Some(0.25), None), ("z.json", None, None)]);
        assert_eq!(model.hit_areas, [HitAreaRef { drawable_id: "HitHead".into(), name: "Head".into() }]);
        for wanted in [
            "model: ignored unknown key `Odd`",
            "model FileReferences: ignored unknown key `New`",
            "model Motions: ignored unknown key `Extra`",
            "expressions are not supported): 2 listed",
            "a pose file",
            "a user data file",
            "eye blink parameter group \"EyeBlink\" is present and not applied: 2",
            "mouth parameter group \"LipSync\"",
            "1 motion sound(s)",
        ] {
            assert!(notes.iter().any(|n| n.contains(wanted)), "{wanted}: {notes:?}");
        }
        assert_eq!(notes.len(), 9, "{notes:?}");
    }

    #[test]
    fn empty_and_null_entries_are_not_losses() {
        let (model, notes) = read(
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Physics":"","Pose":null,"DisplayInfo":null,
                "Expressions":[],"Motions":{}},"Groups":[],"HitAreas":null}"#,
        );
        assert_eq!(model.physics, None);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn a_manifest_without_a_moc_or_of_another_version_is_refused() {
        let err = |json: &str| parse(json, &mut LoadReport::new()).unwrap_err().to_string();
        assert!(err(r#"{"Version":3,"FileReferences":{}}"#).contains("Moc"));
        assert!(err(r#"{"Version":2,"FileReferences":{"Moc":"m"}}"#).contains("version 2"));
    }
}
