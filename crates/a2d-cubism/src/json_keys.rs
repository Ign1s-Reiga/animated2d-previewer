//! Keys of the loose JSON files that no decoder reads.
//!
//! Each struct flattens its leftovers into an [`Unknown`] map, and the keys are
//! reported in one line per file and place, in the Spine JSON decoder's wording. Keys
//! ignored on purpose are declared as fields, so they never land here.

use std::collections::{BTreeMap, BTreeSet};

use a2d_core::LoadReport;
use serde::de::IgnoredAny;

pub(crate) type Unknown = BTreeMap<String, IgnoredAny>;

/// The distinct keys seen in one file, by place.
#[derive(Default)]
pub(crate) struct UnknownKeys<'a>(BTreeMap<&'static str, BTreeSet<&'a str>>);

impl<'a> UnknownKeys<'a> {
    pub(crate) fn add(&mut self, place: &'static str, keys: &'a Unknown) {
        if !keys.is_empty() {
            self.0.entry(place).or_default().extend(keys.keys().map(String::as_str));
        }
    }

    pub(crate) fn report(self, file: &str, report: &mut LoadReport) {
        for (place, keys) in self.0 {
            let gap = if place.is_empty() { "" } else { " " };
            let plural = if keys.len() == 1 { "" } else { "s" };
            let keys = keys.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ");
            report.note(format!("{file}{gap}{place}: ignored unknown key{plural} {keys}"));
        }
    }
}
