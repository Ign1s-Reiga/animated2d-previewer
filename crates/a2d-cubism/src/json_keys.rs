//! Keys of the loose JSON files that no decoder reads.
//!
//! Each struct flattens its leftovers into an [`Unknown`] map, and the keys are
//! reported once per file and place, in the Spine JSON decoder's wording. Keys
//! ignored on purpose are declared as fields, so they never land here.

use std::collections::{BTreeMap, BTreeSet};

use a2d_core::LoadReport;
use serde::de::IgnoredAny;

pub(crate) type Unknown = BTreeMap<String, IgnoredAny>;

/// The distinct `(place, key)` pairs seen in one file.
#[derive(Default)]
pub(crate) struct UnknownKeys<'a>(BTreeSet<(&'static str, &'a str)>);

impl<'a> UnknownKeys<'a> {
    pub(crate) fn add(&mut self, place: &'static str, keys: &'a Unknown) {
        self.0.extend(keys.keys().map(|k| (place, k.as_str())));
    }

    pub(crate) fn report(self, file: &str, report: &mut LoadReport) {
        for (place, key) in self.0 {
            let gap = if place.is_empty() { "" } else { " " };
            report.note(format!("{file}{gap}{place}: ignored unknown key `{key}`"));
        }
    }
}
