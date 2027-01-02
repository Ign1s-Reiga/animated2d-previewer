//! Decoding a `pose3.json` file into a [`PartPose`].
//!
//! The defaults are those of the native framework's source (read, nothing
//! copied).

use std::collections::{HashMap, HashSet};

use a2d_core::ir::cubism::{PartPose, PosePart};
use a2d_core::{DecodeError, Degradation, LoadReport};
use serde::de::IgnoredAny;
use serde::Deserialize;

use crate::json_keys::{Unknown, UnknownKeys};

/// The fade of a file that states none, or a negative one.
const DEFAULT_FADE: f32 = 0.5;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct File {
    #[serde(rename = "Type")]
    _kind: Option<IgnoredAny>,
    fade_in_time: Option<f32>,
    groups: Vec<Vec<Entry>>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Entry {
    id: String,
    link: Option<Vec<String>>,
    #[serde(flatten)]
    other: Unknown,
}

/// Decodes `text` against the model's parts. `None` when no group is left.
///
/// A part is governed once: by the first group entry that names it, else by the
/// first link. Entries come before links, so that a link never takes the choice
/// away from a group.
pub fn parse(text: &str, part_ids: &[String], report: &mut LoadReport) -> Result<Option<PartPose>, DecodeError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let file: File = serde_json::from_str(text).map_err(|e| DecodeError::corrupt(format!("pose: {e}")))?;
    let mut unknown = UnknownKeys::default();
    unknown.add("", &file.other);
    file.groups.iter().flatten().for_each(|e| unknown.add("Groups", &e.other));
    unknown.report("pose", report);

    let fade = match file.fade_in_time {
        Some(seconds) if !seconds.is_finite() => {
            report.note(format!("pose: FadeInTime is not finite ({seconds}); {DEFAULT_FADE} s is used"));
            DEFAULT_FADE
        }
        Some(seconds) if seconds >= 0.0 => seconds,
        _ => DEFAULT_FADE,
    };

    // The first of a shared id, as everywhere a part is named.
    let mut parts = HashMap::new();
    for (index, id) in part_ids.iter().enumerate() {
        parts.entry(id.as_str()).or_insert(index as u32);
    }
    let (mut claimed, mut twice) = (HashSet::new(), Vec::new());
    let mut claim = |id: &str, report: &mut LoadReport| {
        let Some(&part) = parts.get(id) else {
            report.warn(Degradation::MissingReference { kind: "pose part".into(), name: id.into() });
            return None;
        };
        if claimed.insert(part) {
            Some(part)
        } else {
            twice.push(format!("{id:?}"));
            None
        }
    };
    let mut unlinked = Vec::new();
    let mut entries: Vec<Vec<(u32, &Entry)>> = Vec::new();
    for group in &file.groups {
        let mut kept = Vec::new();
        for entry in group {
            match claim(&entry.id, report) {
                Some(part) => kept.push((part, entry)),
                None => unlinked.extend(entry.link.iter().flatten().map(|l| format!("{l:?}"))),
            }
        }
        entries.push(kept);
    }
    let groups: Vec<Vec<PosePart>> = entries
        .into_iter()
        .map(|group| {
            group
                .into_iter()
                .map(|(part, e)| PosePart {
                    part,
                    links: e.link.iter().flatten().filter_map(|l| claim(l, report)).collect(),
                })
                .collect::<Vec<_>>()
        })
        .filter(|group| !group.is_empty())
        .collect();
    if !twice.is_empty() {
        report.note(format!(
            "pose: part(s) named more than once: {}; the first group entry, else the first link, is kept",
            twice.join(", ")
        ));
    }
    if !unlinked.is_empty() {
        report.note(format!("pose: link(s) dropped with the entry that holds them: {}", unlinked.join(", ")));
    }
    if groups.is_empty() {
        match file.groups.iter().all(Vec::is_empty) {
            true => report.info("pose: the file lists no part, so there is nothing to switch"),
            false => report.note("pose: no group names a part of the model; the pose is not applied"),
        }
        return Ok(None);
    }
    Ok(Some(PartPose { fade, groups }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> Vec<String> {
        ["A", "B", "C", "D", "E"].map(String::from).to_vec()
    }

    fn parsed(text: &str) -> (Option<PartPose>, String) {
        let mut report = LoadReport::new();
        let pose = parse(text, &ids(), &mut report).expect("parses");
        (pose, report.to_string())
    }

    fn part(part: u32, links: &[u32]) -> PosePart {
        PosePart { part, links: links.to_vec() }
    }

    #[test]
    fn every_field_lands_where_it_belongs() {
        let text = "\u{feff}{\"Type\":\"Live2D Pose\",\"FadeInTime\":0.25,\"Groups\":[
            [{\"Id\":\"B\",\"Link\":[\"D\",\"E\"]},{\"Id\":\"A\"}],[{\"Id\":\"C\",\"Link\":[]}]]}";
        let (pose, report) = parsed(text);
        assert_eq!(report, LoadReport::new().to_string());
        let groups = vec![vec![part(1, &[3, 4]), part(0, &[])], vec![part(2, &[])]];
        assert_eq!(pose, Some(PartPose { fade: 0.25, groups }));
    }

    #[test]
    fn a_fade_that_is_missing_or_unusable_is_half_a_second() {
        for (fade, want) in [
            ("", 0.5),
            ("\"FadeInTime\":null,", 0.5),
            ("\"FadeInTime\":-1,", 0.5),
            ("\"FadeInTime\":1e39,", 0.5),
            ("\"FadeInTime\":0,", 0.0),
        ] {
            let (pose, report) = parsed(&format!("{{{fade}\"Groups\":[[{{\"Id\":\"A\"}}]]}}"));
            assert_eq!(pose.map(|p| p.fade), Some(want), "{fade}");
            assert_eq!(report.contains("not finite"), fade.contains("1e39"), "{report}");
        }
    }

    #[test]
    fn a_part_the_model_lacks_is_left_out_and_empty_groups_are_dropped() {
        let (pose, report) = parsed(r#"{"Groups":[[{"Id":"Gone"}],[],[{"Id":"A","Link":["Lost","B"]}]],"New":1}"#);
        assert_eq!(pose.map(|p| p.groups), Some(vec![vec![part(0, &[1])]]));
        assert!(report.contains("Gone") && report.contains("Lost") && report.contains("`New`"), "{report}");
        let (pose, report) = parsed(r#"{"Groups":[[{"Id":"Gone","Link":["B"]},{"Id":"A","Link":null}]]}"#);
        assert_eq!(pose.map(|p| p.groups), Some(vec![vec![part(0, &[])]]));
        assert!(report.contains("holds them: \"B\""), "{report}");
        let (pose, report) = parsed(r#"{"Groups":[[{"Id":"Gone"}]]}"#);
        assert!(pose.is_none() && report.contains("no group names a part"), "{report}");
        let (pose, report) = parsed(r#"{"Groups":[[]]}"#);
        assert!(pose.is_none() && report.contains("lists no part"), "{report}");
    }

    #[test]
    fn a_part_is_governed_once_and_a_group_entry_comes_before_a_link() {
        // B is a link before it is an entry, A an entry twice, C a link twice.
        let (pose, report) =
            parsed(r#"{"Groups":[[{"Id":"A","Link":["B","C","A"]}],[{"Id":"A"},{"Id":"B","Link":["C","D"]}]]}"#);
        assert_eq!(pose.map(|p| p.groups), Some(vec![vec![part(0, &[2])], vec![part(1, &[3])]]));
        assert!(report.contains("more than once"), "{report}");
        for id in ["\"A\"", "\"B\"", "\"C\""] {
            assert!(report.contains(id), "{id}: {report}");
        }
    }

    #[test]
    fn a_file_that_is_not_a_pose_is_an_error() {
        for text in ["", "{}", r#"{"Groups":[{"Id":"A"}]}"#, r#"{"Groups":[[{}]]}"#] {
            assert!(parse(text, &ids(), &mut LoadReport::new()).is_err(), "{text}");
        }
        a2d_core::sweep::sweep_text("pose3", br#"{"FadeInTime":1,"Groups":[[{"Id":"A","Link":["B"]}]]}"#, |b| {
            if let Ok(s) = std::str::from_utf8(b) {
                let _ = parse(s, &ids(), &mut LoadReport::new());
            }
        });
    }
}
