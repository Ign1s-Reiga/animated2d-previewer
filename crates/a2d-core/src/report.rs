//! Degradation reporting.
//!
//! Spec §16: never silently discard unsupported data. Every loader returns a
//! [`LoadReport`] alongside the model, and every CLI surface prints it. A
//! warning that no surface prints is a bug.

use std::collections::HashSet;
use std::fmt;

/// One thing that was dropped, approximated, or could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Degradation {
    /// A timeline type the decoder recognised but does not translate.
    UnsupportedTimeline { animation: String, kind: String },
    /// A constraint present in the source that the runtime will not evaluate.
    UnsupportedConstraint { name: String, kind: String },
    /// An attachment type that is parsed but not rendered.
    UnsupportedAttachment { slot: String, name: String, kind: String },
    /// A blend mode with no renderer equivalent; the fallback is named.
    UnsupportedBlendMode { slot: String, requested: String, fallback: String },
    /// A named asset the source referenced but the package does not contain.
    MissingReference { kind: String, name: String },
    /// A field was present but held a value outside the range the format allows.
    ClampedValue { context: String, field: String, detail: String },
    /// Anything else worth telling the user, with no dedicated variant yet.
    /// A `Note` may describe real loss, so it fails `validate` like the rest;
    /// only [`Degradation::Info`] is exempt.
    Note(String),
    /// The package plays as the source would: nothing was dropped or
    /// approximated relative to the source. Recorded so the user knows how it
    /// was reconstructed. The only variant that does not fail `validate`.
    Info(String),
}

impl fmt::Display for Degradation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Degradation::UnsupportedTimeline { animation, kind } => {
                write!(f, "{kind} timeline unsupported in animation {animation:?}")
            }
            Degradation::UnsupportedConstraint { name, kind } => {
                write!(f, "{kind} constraint {name:?} unsupported")
            }
            Degradation::UnsupportedAttachment { slot, name, kind } => {
                write!(f, "{kind} attachment {name:?} on slot {slot:?} unsupported")
            }
            Degradation::UnsupportedBlendMode { slot, requested, fallback } => {
                write!(f, "blend mode {requested:?} on slot {slot:?} unsupported, using {fallback:?}")
            }
            Degradation::MissingReference { kind, name } => write!(f, "missing {kind}: {name}"),
            Degradation::ClampedValue { context, field, detail } => {
                write!(f, "clamped {field} in {context}: {detail}")
            }
            Degradation::Note(msg) | Degradation::Info(msg) => f.write_str(msg),
        }
    }
}

/// The most bytes of text a report lists. Real assets give a few kilobytes; a
/// small broken file can repeat one long name in thousands of entries.
const MAX_TEXT: usize = 16 * 1024 * 1024;

/// Collected degradations from one load.
#[derive(Debug, Clone, Default)]
pub struct LoadReport {
    warnings: Vec<Degradation>,
    /// The same entries, to find a repeated one quickly.
    seen: HashSet<Degradation>,
    /// Bytes of text in `seen`.
    text: usize,
}

impl LoadReport {
    pub fn new() -> Self {
        LoadReport::default()
    }

    /// Adds an entry unless the report already has it. One that no longer fits is
    /// replaced by a single line that says so.
    pub fn warn(&mut self, d: Degradation) {
        // Decoders hit the same unsupported feature once per keyframe; collapsing
        // here keeps the report readable without callers having to deduplicate.
        if self.seen.contains(&d) {
            return;
        }
        let text = self.text + d.to_string().len();
        if text <= MAX_TEXT {
            self.text = text;
            self.seen.insert(d.clone());
            self.warnings.push(d);
            return;
        }
        // Left-out information must not fail `validate`, and a left-out problem must.
        let rest = match d {
            Degradation::Info(_) => Degradation::Info("some information is not listed: there was too much text".into()),
            _ => Degradation::Note("some problems are not listed: there was too much text".into()),
        };
        if self.seen.insert(rest.clone()) {
            self.warnings.push(rest);
        }
    }

    pub fn note(&mut self, message: impl Into<String>) {
        self.warn(Degradation::Note(message.into()));
    }

    /// Records something that loses nothing; see [`Degradation::Info`].
    pub fn info(&mut self, message: impl Into<String>) {
        self.warn(Degradation::Info(message.into()));
    }

    /// Folds another report into this one, preserving order and deduplicating.
    pub fn absorb(&mut self, other: LoadReport) {
        for d in other.warnings {
            self.warn(d);
        }
    }

    pub fn warnings(&self) -> &[Degradation] {
        &self.warnings
    }

    pub fn is_empty(&self) -> bool {
        self.warnings.is_empty()
    }

    pub fn len(&self) -> usize {
        self.warnings.len()
    }
}

impl fmt::Display for LoadReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.warnings.is_empty() {
            return f.write_str("Loaded cleanly.");
        }
        writeln!(f, "Loaded with warnings:")?;
        for (i, w) in self.warnings.iter().enumerate() {
            if i + 1 == self.warnings.len() {
                write!(f, "- {w}")?;
            } else {
                writeln!(f, "- {w}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_report_says_so() {
        assert!(LoadReport::new().is_empty());
        assert_eq!(LoadReport::new().to_string(), "Loaded cleanly.");
    }

    #[test]
    fn identical_warnings_are_collapsed() {
        let mut r = LoadReport::new();
        for _ in 0..5 {
            r.warn(Degradation::UnsupportedTimeline { animation: "idle".into(), kind: "path".into() });
        }
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn distinct_warnings_are_all_kept_in_order() {
        let mut r = LoadReport::new();
        r.warn(Degradation::UnsupportedTimeline { animation: "idle".into(), kind: "transform".into() });
        r.warn(Degradation::MissingReference { kind: "expression".into(), name: "smile_02".into() });
        assert_eq!(r.len(), 2);
        assert_eq!(
            r.to_string(),
            "Loaded with warnings:\n\
             - transform timeline unsupported in animation \"idle\"\n\
             - missing expression: smile_02"
        );
    }

    #[test]
    fn absorb_merges_and_deduplicates() {
        let mut a = LoadReport::new();
        a.note("one");
        let mut b = LoadReport::new();
        b.note("one");
        b.note("two");
        a.absorb(b);
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn many_short_entries_do_not_hide_a_later_one() {
        let mut r = LoadReport::new();
        for i in 0..20_000 {
            r.note(format!("animations.idle.bones.arm.rotate[{i}]: ignored unknown key `icon`"));
        }
        let missing = Degradation::MissingReference { kind: "texture page".into(), name: "hero.png".into() };
        r.warn(missing.clone());
        assert_eq!((r.len(), r.warnings().last()), (20_001, Some(&missing)));
    }

    /// `validate` passes a package whose entries are all `Info`, so the lines that
    /// stand in for the rest have to keep that distinction.
    #[test]
    fn text_that_does_not_fit_is_left_out_once_per_severity() {
        let long = |c: &str| c.repeat(MAX_TEXT / 2);
        let mut r = LoadReport::new();
        r.note(long("a"));
        r.note(long("b"));
        r.note(long("a"));
        r.info("i");
        r.info("j");
        assert!(matches!(r.warnings()[2..], [Degradation::Info(_)]), "{:?}", &r.warnings()[2..]);
        r.warn(Degradation::MissingReference { kind: "slot".into(), name: "arm".into() });
        r.note("n");
        assert!(matches!(r.warnings()[2..], [Degradation::Info(_), Degradation::Note(_)]), "{:?}", &r.warnings()[2..]);

        // Folding a full report into another keeps those lines, once.
        let mut all = LoadReport::new();
        all.absorb(r.clone());
        all.absorb(r.clone());
        assert!(all.warnings() == r.warnings());
    }

    #[test]
    fn info_displays_as_plain_text_and_deduplicates() {
        let mut r = LoadReport::new();
        r.info("recovered from clips");
        r.info("recovered from clips");
        r.note("recovered from clips");
        // Same text, different meaning: a Note is not an Info.
        assert_eq!(r.len(), 2);
        assert_eq!(r.warnings()[0].to_string(), "recovered from clips");
        assert_eq!(r.warnings()[0], Degradation::Info("recovered from clips".into()));
        assert_ne!(r.warnings()[0], r.warnings()[1]);
        assert_eq!(
            r.to_string(),
            "Loaded with warnings:
- recovered from clips
- recovered from clips"
        );
    }
}
