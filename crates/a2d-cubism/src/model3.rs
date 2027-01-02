//! Reading a `model3.json`: the manifest of a loose Cubism export.
//!
//! It only names things; the paths come back as written, relative to the file,
//! and are untrusted. Opening them is the importer's job.
//!
//! The ids of the `LipSync` group are kept: they say which parameters a motion's
//! mouth curve drives.

use std::collections::BTreeMap;

use a2d_core::{DecodeError, LoadReport, ModelKind};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::Deserialize;
use serde_json::Value;

use crate::json_keys::{Unknown, UnknownKeys};

/// What a `model3.json` lists, as far as it is used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model3 {
    pub moc: String,
    /// Texture pages, in the order drawables index them; `None` keeps the slot
    /// of an entry that is not a path.
    pub textures: Vec<Option<String>>,
    pub physics: Option<String>,
    pub pose: Option<String>,
    /// Every motion entry, in group name order and then list order.
    pub motions: Vec<MotionRef>,
    pub hit_areas: Vec<HitAreaRef>,
    /// The parameters of the `LipSync` group as named, each once, in listed order.
    pub lip_sync: Vec<String>,
    /// The same of the `EyeBlink` group.
    pub eye_blink: Vec<String>,
}

/// One motion entry.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionRef {
    /// The motion group that lists it.
    pub group: String,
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

/// How many mouth and how many eye parameters are read, the limit the native
/// framework has too. Each costs a copy of every motion's mouth or eye curve.
const MAX_TARGETS: usize = 64;

// Only `Version` and `Moc` may fail the file. Everything optional is taken as a
// raw value first and decoded entry by entry, so one bad entry costs only itself.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct File {
    version: u32,
    file_references: References,
    #[serde(default)]
    groups: Value,
    #[serde(default)]
    hit_areas: Value,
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
    #[serde(default)]
    textures: Value,
    #[serde(default)]
    physics: Value,
    #[serde(default)]
    pose: Value,
    #[serde(default)]
    user_data: Value,
    #[serde(default)]
    expressions: Value,
    #[serde(default)]
    motions: Value,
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
    #[serde(default)]
    fade_in_time: Value,
    #[serde(default)]
    fade_out_time: Value,
    #[serde(default)]
    sound: Value,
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
    /// Absent is fine; `null` or a number is reported.
    #[serde(default = "no_name")]
    name: Value,
    #[serde(flatten)]
    other: Unknown,
}

fn no_name() -> Value {
    Value::String(String::new())
}

/// `value` as a `T`, or a note that `what` was ignored.
fn entry<T: DeserializeOwned>(value: Value, what: &str, report: &mut LoadReport) -> Option<T> {
    serde_json::from_value(value).map_err(|e| report.note(format!("model: {what} was ignored: {e}"))).ok()
}

/// [`entry`] for a value that may be left out or `null` without loss.
fn optional<T: DeserializeOwned + Default>(value: Value, what: &str, report: &mut LoadReport) -> T {
    entry::<Option<T>>(value, what, report).flatten().unwrap_or_default()
}

/// Each element of an optional list that decodes, with its place in it.
fn list<T: DeserializeOwned>(value: Value, what: &str, report: &mut LoadReport) -> Vec<(usize, T)> {
    let values: Vec<Value> = optional(value, what, report);
    values.into_iter().enumerate().filter_map(|(i, v)| Some((i, entry(v, &format!("{what}[{i}]"), report)?))).collect()
}

/// A fade override. Negative means "not stated", as in the SDK.
fn fade(value: Value, what: &str, report: &mut LoadReport) -> Option<f32> {
    let seconds = entry::<Option<f32>>(value, what, report).flatten()?;
    if !seconds.is_finite() {
        report.note(format!("model: {what} is not finite ({seconds}); it is unset"));
    }
    (seconds.is_finite() && seconds >= 0.0).then_some(seconds)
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
    let groups: Vec<(usize, Group)> = list(file.groups, "Groups", report);
    let hit_areas: Vec<(usize, HitArea)> = list(file.hit_areas, "HitAreas", report);
    let motion_groups: BTreeMap<String, Value> = optional(refs.motions, "Motions", report);
    let mut motions: Vec<(String, usize, Motion)> = Vec::new();
    for (group, value) in motion_groups {
        let what = format!("Motions {group:?}");
        // A group is an entry too: listed as `null`, it is a loss.
        let values: Vec<Value> = entry(value, &what, report).unwrap_or_default();
        for (i, value) in values.into_iter().enumerate() {
            if let Some(motion) = entry(value, &format!("{what}[{i}]"), report) {
                motions.push((group.clone(), i, motion));
            }
        }
    }

    let mut unknown = UnknownKeys::default();
    unknown.add("", &file.other);
    unknown.add("FileReferences", &refs.other);
    motions.iter().for_each(|(_, _, m)| unknown.add("Motions", &m.other));
    groups.iter().for_each(|(_, g)| unknown.add("Groups", &g.other));
    hit_areas.iter().for_each(|(_, h)| unknown.add("HitAreas", &h.other));
    unknown.report("model", report);

    let expressions = optional::<Vec<IgnoredAny>>(refs.expressions, "Expressions", report).len();
    if expressions > 0 {
        report.note(format!(
            "an expression list is present and not applied (expressions are not supported): {expressions} listed"
        ));
    }
    let pose: String = optional(refs.pose, "Pose", report);
    if !optional::<String>(refs.user_data, "UserData", report).is_empty() {
        report.note("a user data file is listed and not applied (user data is not supported)");
    }
    let (mut lip_sync, mut eye_blink) = (Vec::new(), Vec::new());
    for (_, group) in groups.iter().filter(|(_, g)| !g.ids.is_empty()) {
        match group.name.as_str() {
            "EyeBlink" => take_targets(&mut eye_blink, group, "eye", report),
            "LipSync" => take_targets(&mut lip_sync, group, "mouth", report),
            _ => {}
        }
        let what = match group.name.as_str() {
            // It states targets, not a blink; without motions nothing else could move the eyes.
            "EyeBlink" if !motions.is_empty() => {
                report.info(format!(
                    "the EyeBlink group names {} parameter(s) a host may blink by itself",
                    group.ids.len()
                ));
                continue;
            }
            "EyeBlink" => "eye blink",
            "LipSync" => continue,
            _ => "unknown",
        };
        report.note(format!(
            "{what} parameter group {:?} is present and not applied: {} parameter(s)",
            group.name,
            group.ids.len()
        ));
    }
    let sounds = motions.iter().filter(|(_, _, m)| !matches!(&m.sound, Value::Null) && m.sound != "").count();
    if sounds > 0 {
        report.note(format!("{sounds} motion sound(s) are listed and not played (audio is not supported)"));
    }

    let physics: String = optional(refs.physics, "Physics", report);
    let textures: Vec<Value> = optional(refs.textures, "Textures", report);
    Ok(Model3 {
        moc: refs.moc,
        textures: textures.into_iter().enumerate().map(|(i, v)| entry(v, &format!("Textures[{i}]"), report)).collect(),
        physics: (!physics.is_empty()).then_some(physics),
        pose: (!pose.is_empty()).then_some(pose),
        motions: motions
            .into_iter()
            .map(|(group, i, m)| {
                let what = |time: &str| format!("Motions {group:?}[{i}] {time}");
                let fade_in = fade(m.fade_in_time, &what("FadeInTime"), report);
                let fade_out = fade(m.fade_out_time, &what("FadeOutTime"), report);
                MotionRef { group, file: m.file, fade_in, fade_out }
            })
            .collect(),
        hit_areas: hit_areas
            .into_iter()
            .map(|(i, h)| HitAreaRef {
                drawable_id: h.id,
                name: entry(h.name, &format!("HitAreas[{i}] Name"), report).unwrap_or_default(),
            })
            .collect(),
        lip_sync,
        eye_blink,
    })
}

/// Adds the ids of `group` to `targets`, each once.
fn take_targets(targets: &mut Vec<String>, group: &Group, curve: &str, report: &mut LoadReport) {
    for id in &group.ids {
        if targets.contains(id) {
            continue;
        }
        if targets.len() == MAX_TARGETS {
            report.note(format!(
                "the {} group names more than {MAX_TARGETS} parameters; the rest take no {curve} curve",
                group.name
            ));
            break;
        }
        targets.push(id.clone());
    }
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
        assert_eq!(model.pose.as_deref(), Some("pose.json"));
        assert_eq!(model.textures, [Some("b.png".to_string()), Some("a.png".to_string())]);
        assert_eq!(model.motions.iter().map(|m| m.group.as_str()).collect::<Vec<_>>(), ["a", "z"]);
        let motions: Vec<_> = model.motions.iter().map(|m| (m.file.as_str(), m.fade_in, m.fade_out)).collect();
        assert_eq!(motions, [("a.json", Some(0.25), None), ("z.json", None, None)]);
        assert_eq!(model.hit_areas, [HitAreaRef { drawable_id: "HitHead".into(), name: "Head".into() }]);
        for wanted in [
            "model: ignored unknown key `Odd`",
            "model FileReferences: ignored unknown key `New`",
            "model Motions: ignored unknown key `Extra`",
            "expressions are not supported): 2 listed",
            "a user data file",
            "the EyeBlink group names 2 parameter(s) a host may blink by itself",
            "1 motion sound(s)",
        ] {
            assert!(notes.iter().any(|n| n.contains(wanted)), "{wanted}: {notes:?}");
        }
        assert_eq!((model.lip_sync, model.eye_blink), (vec!["M".into()], vec!["L".into(), "R".into()]));
        assert_eq!(notes.len(), 7, "{notes:?}");
    }

    #[test]
    fn an_eye_blink_group_is_a_loss_only_without_motions() {
        for (motions, lost) in [(r#"{"a":[{"File":"a.json"}]}"#, false), ("{}", true)] {
            let mut report = LoadReport::new();
            let text = format!(
                r#"{{"Version":3,"FileReferences":{{"Moc":"m","Motions":{motions}}},
                    "Groups":[{{"Name":"EyeBlink","Ids":["L","R"]}}]}}"#
            );
            parse(&text, &mut report).expect("parses");
            let [only] = report.warnings() else { panic!("{report}") };
            assert_eq!(matches!(only, a2d_core::Degradation::Note(_)), lost, "{report}");
        }
    }

    #[test]
    fn the_lip_sync_ids_are_listed_once_each_in_order() {
        let (model, notes) = read(
            r#"{"Version":3,"FileReferences":{"Moc":"m"},"Groups":[{"Name":"LipSync","Ids":["B","","A","B"]},
                {"Name":"LipSync","Ids":["A","C"]}]}"#,
        );
        // The empty one is no parameter's, which the importer says.
        assert_eq!(model.lip_sync, ["B", "", "A", "C"]);
        assert!(notes.is_empty(), "{notes:?}");

        for (count, noted) in [(64, 0), (65, 2)] {
            let ids: Vec<String> = (0..count).map(|i| format!("\"P{i}\"")).collect();
            let ids = ids.join(",");
            let (model, notes) = read(&format!(
                r#"{{"Version":3,"FileReferences":{{"Moc":"m"}},
                    "Groups":[{{"Name":"LipSync","Ids":[{ids}]}},{{"Name":"EyeBlink","Ids":[{ids}]}}]}}"#
            ));
            let more = notes.iter().filter(|n| n.contains("names more than 64")).count();
            assert_eq!((model.lip_sync.len(), model.eye_blink.len(), more), (64, 64, noted), "{notes:?}");
        }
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
    fn one_bad_optional_entry_costs_only_itself() {
        let (model, notes) = read(
            r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Textures":["a.png",null,5,"b.png"],"Physics":5,
                  "Pose":{},"UserData":[],"Expressions":{},
                  "Motions":{"dead":null,"a":[{"Sound":"s.wav"},{"File":null},
                    {"File":"ok.json","FadeInTime":1e39,"FadeOutTime":-1},{"File":"ok2.json","FadeInTime":"soon"}]}},
                "Groups":[{"Name":"LipSync","Ids":null},{"Name":"EyeBlink","Ids":["L"]},7],
                "HitAreas":[{"Name":"NoId"},{"Id":"A","Name":null},{"Id":"B"}]}"#,
        );
        assert_eq!(model.textures, [Some("a.png".to_string()), None, None, Some("b.png".to_string())]);
        assert_eq!(model.physics, None);
        let motions: Vec<_> = model.motions.iter().map(|m| (m.file.as_str(), m.fade_in, m.fade_out)).collect();
        assert_eq!(motions, [("ok.json", None, None), ("ok2.json", None, None)]);
        let areas: Vec<_> = model.hit_areas.iter().map(|h| (h.drawable_id.as_str(), h.name.as_str())).collect();
        assert_eq!(areas, [("A", ""), ("B", "")]);
        let ignored = [
            "Textures[1]",
            "Textures[2]",
            "Physics",
            "Pose",
            "UserData",
            "Expressions",
            "Motions \"dead\"",
            "Motions \"a\"[0]",
            "Motions \"a\"[1]",
            "Motions \"a\"[3] FadeInTime",
            "Groups[0]",
            "Groups[2]",
            "HitAreas[0]",
            "HitAreas[1] Name",
        ];
        for what in ignored {
            let wanted = format!("model: {what} was ignored");
            assert!(notes.iter().any(|n| n.starts_with(&wanted)), "{wanted}: {notes:?}");
        }
        assert!(notes.iter().any(|n| n.contains("Motions \"a\"[2] FadeInTime is not finite")), "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("the EyeBlink group names 1")), "{notes:?}");
        // Those, and nothing for the negative fade.
        assert_eq!(notes.len(), ignored.len() + 2, "{notes:?}");
    }

    #[test]
    fn a_manifest_without_a_moc_or_of_another_version_is_refused() {
        let err = |json: &str| parse(json, &mut LoadReport::new()).unwrap_err().to_string();
        assert!(err(r#"{"Version":3,"FileReferences":{}}"#).contains("Moc"));
        assert!(err(r#"{"Version":2,"FileReferences":{"Moc":"m"}}"#).contains("version 2"));
    }
}
