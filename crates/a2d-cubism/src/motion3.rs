//! Decoding a `motion3.json` file into a [`Motion`].
//!
//! # Segments
//!
//! A curve's `Segments` is a flat array: the first point `(time, value)`, then
//! segments each tagged 0 linear, 1 cubic Bezier (two control points and the
//! end), 2 stepped, 3 inverse stepped. What each means was read from the
//! official SDKs' motion evaluator and JSON importer (nothing copied):
//!
//! * With `AreBeziersRestricted`, the SDK evaluates a Bezier at
//!   `t = (time - t0) / (t1 - t0)` and **ignores the control points' times**.
//!   That is exactly a Hermite segment whose end slopes are
//!   `3 * (control value - end value) / (t1 - t0)`.
//! * Without it, the SDK solves the time cubic. The same slopes are right only
//!   when the control times sit at one and two thirds of the segment. Anything
//!   else is converted with those slopes all the same, as the Unity SDK's
//!   importer does with a warning, and reported: the easing is approximate.
//!   Every real file examined is restricted, so this path is untried on real
//!   data.
//! * Stepped holds the start value up to the end time. Inverse stepped holds the
//!   **end** value from the start time on, which takes a second key at the start
//!   time: the first closes the segment before, the second opens the held one.
//!   A curve that opens with one shows that end value before its first point too,
//!   so both keys go to time 0; the first is then only what a loop runs back to.
//!
//! # Fades
//!
//! As the SDK reads them: a motion's missing or negative fade is 1 second, a
//! curve's missing or negative fade means "use the motion's".
//!
//! # Mouth opening
//!
//! A `Model`/`LipSync` curve is combined into the curves of the mouth parameters
//! (the `LipSync` group of the `model3.json`), as the native framework does: a
//! parameter the motion keys gets its own curve plus this one, any other gets
//! this one alone. Playback clamps the sum. A constant side leaves the other
//! curve's keys as they are; otherwise the sum is exact on the merged key times.
//! One limit, for loops, noted when a motion has it: the source runs each curve
//! back to its start from its own last key. Where both move and do not end
//! alike, the sum closes differently, from the earlier last key to the end of
//! the pass.
//!
//! # Eye opening
//!
//! A `Model`/`EyeBlink` curve is a factor for the curves of the eye parameters
//! (the `EyeBlink` group), as in the native framework: a parameter the motion
//! keys gets its own curve times this one, and then the mouth curve if it is a
//! mouth parameter too; any other gets this one alone, or only the mouth curve
//! if it takes that. A product is exact while one side is constant. Of two
//! moving curves it is no curve of this kind, so there the parameter keeps its
//! own and the loss is noted.
//!
//! # Looping
//!
//! As in the native framework, a looping pass lasts `Duration + 1 / Fps` and
//! each curve runs from its last point back to its first across the extra
//! frame ([`Motion::loop_gap`]). A stepped final segment holds instead, and an
//! inverse-stepped one takes the first value at once, which the last key's
//! `stepped` says.
//! A missing `Meta.Fps` gives no extra frame, as does a rate below 1 or one
//! that is not a finite number, which is noted.
//!
//! `Meta.Loop: false` is a note. The native SDK leaves looping to the host, but
//! the Unity SDK's importer copies the flag onto the clip, and the model stores
//! no such flag.

use a2d_core::ir::cubism::{CurveKey, Motion, MotionCurve};
use a2d_core::{DecodeError, LoadReport, ModelKind};
use serde::de::IgnoredAny;
use serde::Deserialize;
use std::collections::HashMap;

use crate::json_keys::{Unknown, UnknownKeys};
use crate::motion::sample_closing;

/// The SDK's fade time when the file gives none.
const DEFAULT_FADE: f32 = 1.0;
/// How far a control point's time may sit from a third of its segment and still
/// count as on it, in seconds: exports round times to three decimals.
const THIRD_TOLERANCE: f32 = 0.0015;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct File {
    version: u32,
    meta: Meta,
    curves: Vec<Curve>,
    #[serde(default)]
    user_data: Vec<UserData>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserData {
    /// Text in every file seen, but never used, so any other value is accepted.
    #[serde(default)]
    value: serde_json::Value,
    #[serde(default)]
    time: serde_json::Value,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Meta {
    duration: f32,
    #[serde(rename = "Loop")]
    looping: Option<bool>,
    #[serde(default)]
    are_beziers_restricted: bool,
    fade_in_time: Option<f32>,
    fade_out_time: Option<f32>,
    curve_count: Option<u64>,
    total_segment_count: Option<u64>,
    total_point_count: Option<u64>,
    user_data_count: Option<u64>,
    /// Any JSON value, so that a rate of the wrong type or sign costs the closing
    /// frame, not the motion.
    fps: Option<serde_json::Value>,
    #[serde(rename = "TotalUserDataSize")]
    _total_user_data_size: Option<IgnoredAny>,
    #[serde(flatten)]
    other: Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Curve {
    target: String,
    id: String,
    fade_in_time: Option<f32>,
    fade_out_time: Option<f32>,
    segments: Vec<f32>,
    #[serde(flatten)]
    other: Unknown,
}

/// The keys of one curve, with how many segments and points the file spent on it.
struct Keys {
    keys: Vec<CurveKey>,
    segments: u64,
    points: u64,
    /// Unrestricted Beziers whose control times are off the thirds.
    approximate: u64,
}

fn key(time: f32, value: f32) -> CurveKey {
    CurveKey { time, value, in_slope: 0.0, out_slope: 0.0, stepped: false }
}

fn keys(raw: &[f32], restricted: bool) -> Result<Keys, String> {
    if raw.iter().any(|v| !v.is_finite()) {
        return Err("a segment number is not finite".into());
    }
    let [t, v, rest @ ..] = raw else { return Err("the segment array lacks a first point".into()) };
    let mut out = Keys { keys: vec![key(*t, *v)], segments: 0, points: 1, approximate: 0 };
    let mut last_tag = 0.0;
    let (mut t0, mut v0) = (*t, *v);
    let mut rest = rest;
    while let [tag, tail @ ..] = rest {
        let size = match *tag {
            1.0 => 6,
            0.0 | 2.0 | 3.0 => 2,
            other => return Err(format!("unknown segment type {other}")),
        };
        if tail.len() < size {
            return Err("the segment array ends inside a segment".into());
        }
        let (body, after) = tail.split_at(size);
        rest = after;
        let (t1, v1) = (body[size - 2], body[size - 1]);
        if t1 < t0 {
            return Err(format!("time goes backwards, from {t0} to {t1}"));
        }
        let dt = t1 - t0;
        let last = out.keys.len() - 1;
        let mut end = key(t1, v1);
        if *tag == 0.0 {
            let slope = if dt > 0.0 { (v1 - v0) / dt } else { 0.0 };
            out.keys[last].out_slope = slope;
            end.in_slope = slope;
        } else if *tag == 1.0 {
            let (x1, y1, x2, y2) = (body[0], body[1], body[2], body[3]);
            let off = (x1 - (t0 + dt / 3.0)).abs().max((x2 - (t1 - dt / 3.0)).abs());
            out.approximate += u64::from(!restricted && off > THIRD_TOLERANCE);
            if dt > 0.0 {
                out.keys[last].out_slope = 3.0 * (y1 - v0) / dt;
                end.in_slope = 3.0 * (v1 - y2) / dt;
            }
        } else if *tag == 2.0 {
            out.keys[last].stepped = true;
        } else {
            if out.segments == 0 {
                // The end value shows before the first point too, as in the SDK.
                out.keys[0].time = t0.min(0.0);
            }
            out.keys.push(CurveKey { stepped: true, ..key(out.keys[last].time, v1) });
        }
        if !(out.keys.iter().skip(last).all(|k| k.out_slope.is_finite()) && end.in_slope.is_finite()) {
            return Err(format!("the slope of the segment at {t0} overflows"));
        }
        out.keys.push(end);
        out.segments += 1;
        out.points += if size == 6 { 3 } else { 1 };
        (t0, v0) = (t1, v1);
        last_tag = *tag;
    }
    // Only where it shows, so that a sum with this curve keeps the other one's closing.
    if let Some(end) = out.keys.last_mut() {
        end.stepped = last_tag == 3.0 && v0 != *v;
    }
    Ok(out)
}

/// The value of a curve that never changes.
pub fn constant(keys: &[CurveKey]) -> Option<f32> {
    let value = keys.first()?.value;
    keys.iter().all(|k| k.value == value && k.in_slope == 0.0 && k.out_slope == 0.0).then_some(value)
}

/// The keys of the curve that [`sample`](crate::motion::sample)s as `a` plus `b` at every time. Both
/// have at least one key. `None` if the sum overflows.
fn add(a: &[CurveKey], b: &[CurveKey]) -> Option<Vec<CurveKey>> {
    // A constant side adds no key times, so the loop closes as the other one does.
    let shifted =
        |keys: &[CurveKey], by: f32| keys.iter().map(|k| CurveKey { value: k.value + by, ..*k }).collect::<Vec<_>>();
    let sum = match (constant(a), constant(b)) {
        (Some(value), _) => shifted(b, value),
        (None, Some(value)) => shifted(a, value),
        (None, None) => merge(a, b),
    };
    sum.iter().all(finite).then_some(sum)
}

fn finite(key: &CurveKey) -> bool {
    key.value.is_finite() && key.in_slope.is_finite() && key.out_slope.is_finite()
}

/// The keys of `a` times `b`, both with at least one key. `None` if both move.
fn scale(a: &[CurveKey], b: &[CurveKey]) -> Option<Vec<CurveKey>> {
    let (keys, by) = match (constant(a), constant(b)) {
        (_, Some(value)) => (a, value),
        (Some(value), None) => (b, value),
        (None, None) => return None,
    };
    let scaled =
        |k: &CurveKey| CurveKey { value: k.value * by, in_slope: k.in_slope * by, out_slope: k.out_slope * by, ..*k };
    Some(keys.iter().map(scaled).collect())
}

/// One curve between two neighbouring key times of a sum: value and slope at
/// both ends.
struct Span {
    start: (f64, f64),
    end: (f64, f64),
    stepped: bool,
}

impl Span {
    fn held(value: f32, stepped: bool) -> Span {
        Span { start: (value.into(), 0.0), end: (value.into(), 0.0), stepped }
    }

    /// `keys` over `[t0, t1]`, which has none of them inside.
    fn of(keys: &[CurveKey], t0: f32, t1: f32) -> Span {
        let next = keys.partition_point(|k| k.time <= t0);
        if next == 0 {
            return Span::held(keys[0].value, false);
        }
        let k0 = keys[next - 1];
        let Some(&k1) = keys.get(next) else { return Span::held(k0.value, false) };
        if k0.stepped {
            return Span::held(k0.value, true);
        }
        let at = |t: f32| {
            // The key's own numbers at its time, so that no rounding makes a jump.
            if t == k0.time {
                return (k0.value.into(), k0.out_slope.into());
            }
            if t == k1.time {
                return (k1.value.into(), k1.in_slope.into());
            }
            let span = f64::from(k1.time) - f64::from(k0.time);
            let s = (f64::from(t) - f64::from(k0.time)) / span;
            let (v0, v1) = (f64::from(k0.value), f64::from(k1.value));
            let (m0, m1) = (f64::from(k0.out_slope) * span, f64::from(k1.in_slope) * span);
            // The segment as a polynomial in `s`, which is exact for a flat one.
            let c2 = 3.0 * (v1 - v0) - 2.0 * m0 - m1;
            let c3 = 2.0 * (v0 - v1) + m0 + m1;
            (v0 + s * (m0 + s * (c2 + s * c3)), (m0 + s * (2.0 * c2 + s * 3.0 * c3)) / span)
        };
        Span { start: at(t0), end: at(t1), stepped: false }
    }

    fn flat(&self) -> bool {
        self.start == self.end && self.start.1 == 0.0
    }
}

/// [`add`] for two curves that both move: a cubic cut at any time is still a
/// cubic, so one segment between each two neighbouring key times is exact.
fn merge(a: &[CurveKey], b: &[CurveKey]) -> Vec<CurveKey> {
    let mut times: Vec<f32> = a.iter().chain(b).map(|k| k.time).collect();
    times.sort_by(f32::total_cmp);
    times.dedup();
    let mut out = Vec::with_capacity(times.len());
    // Value and slope as the sum arrives at the next time; `None` after a
    // stepped key, which jumps by itself.
    let mut arriving = Some((a[0].value + b[0].value, 0.0));
    for (i, &time) in times.iter().enumerate() {
        let next = times.get(i + 1).copied().unwrap_or(time);
        let (x, y) = (Span::of(a, time, next), Span::of(b, time, next));
        let mut key = CurveKey {
            time,
            value: (x.start.0 + y.start.0) as f32,
            in_slope: arriving.map_or(0.0, |(_, slope)| slope),
            out_slope: (x.start.1 + y.start.1) as f32,
            stepped: false,
        };
        if let Some((left, _)) = arriving.filter(|(left, _)| *left != key.value) {
            out.push(CurveKey { value: left, out_slope: 0.0, ..key });
            key.in_slope = 0.0;
        }
        // Stepped, so that a loop holds here as the source does.
        key.stepped = (x.stepped || y.stepped) && x.flat() && y.flat();
        out.push(key);
        arriving = (!key.stepped).then_some(((x.end.0 + y.end.0) as f32, (x.end.1 + y.end.1) as f32));
    }
    if let Some(end) = out.last_mut() {
        end.stepped = [a, b].iter().any(|keys| keys.last().is_some_and(|k| k.stepped && k.time == end.time));
    }
    out
}

/// Whether a loop that ends at `end` closes `sum` as the source closes its parts
/// `a` and `b`. What the two differ by is straight between the parts' last keys
/// and from the later one to `end`, with at most a jump at that key, so the
/// middle of each stretch decides.
fn closes_alike(sum: &[CurveKey], a: &[CurveKey], b: &[CurveKey], end: f32) -> bool {
    let last_of = |keys: &[CurveKey]| keys.last().map_or(end, |k| k.time).min(end);
    let last = last_of(sum);
    let early = last_of(a).min(last_of(b)).min(last);
    [early + (last - early) / 2.0, last + (end - last) / 2.0].into_iter().all(|t| {
        let at = |keys: &[CurveKey]| sample_closing(keys, t, end, None).unwrap_or(0.0);
        let (x, y) = (at(a), at(b));
        (at(sum) - (x + y)).abs() <= 1e-4 * (1.0 + x.abs() + y.abs())
    })
}

/// What could not be stored, counted so each kind is one line per motion.
#[derive(Default)]
struct Ignored {
    opacity_at_default: usize,
    opacity: usize,
    eye_blink: usize,
    lip_sync: usize,
    other: usize,
    duplicates: usize,
    unnamed: usize,
}

/// Decodes `text` as the motion called `name`.
///
/// Only `Parameter` and `PartOpacity` curves have a place in the IR. The eye
/// curve scales the parameters in `eye_blink` and the mouth curve is added to
/// those in `lip_sync` (each named once per list); every other curve, and the
/// user data events, are reported. A structurally wrong curve fails the whole
/// motion, whatever it targets.
///
/// Beside the motion come its marks: the times in seconds, in file order, of the
/// user data events that have no value.
pub fn parse(
    text: &str,
    name: &str,
    eye_blink: &[String],
    lip_sync: &[String],
    report: &mut LoadReport,
) -> Result<(Motion, Vec<f32>), DecodeError> {
    let corrupt = |what: String| DecodeError::corrupt(format!("motion {name:?}: {what}"));
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let file: File = serde_json::from_str(text).map_err(|e| corrupt(e.to_string()))?;
    if file.version != 3 {
        return Err(DecodeError::unsupported_version(
            ModelKind::Cubism,
            file.version.to_string(),
            "only motion3.json version 3 is read",
        ));
    }
    let meta = file.meta;
    if !(meta.duration.is_finite() && meta.duration >= 0.0) {
        return Err(corrupt(format!("duration {} is not a finite non-negative length", meta.duration)));
    }

    let loop_gap = match &meta.fps {
        None => 0.0,
        Some(stated) => match stated.as_f64().map(|v| v as f32).filter(|v| v.is_finite() && *v >= 1.0) {
            Some(fps) => fps.recip(),
            None => {
                report.note(format!(
                    "motion {name:?}: Meta.Fps is {stated}, not a usable frame rate; a loop wraps at the duration"
                ));
                0.0
            }
        },
    };

    let mut curves: Vec<MotionCurve> = Vec::new();
    let mut part_curves: Vec<MotionCurve> = Vec::new();
    // Where each stored curve sits and its approximate segments, keyed by whether
    // it is a part's: a part and a parameter may share an id.
    let mut index: HashMap<(bool, &str), (usize, u64)> = HashMap::new();
    let mut ignored = Ignored::default();
    let (mut segments, mut points) = (0u64, 0u64);
    let mut mouth: Option<Keys> = None;
    let mut eyes: Option<Keys> = None;
    for curve in &file.curves {
        let read = keys(&curve.segments, meta.are_beziers_restricted)
            .map_err(|e| corrupt(format!("curve {:?}: {e}", curve.id)))?;
        segments += read.segments;
        points += read.points;
        match (curve.target.as_str(), curve.id.as_str()) {
            ("Parameter" | "PartOpacity", "") => ignored.unnamed += 1,
            (target @ ("Parameter" | "PartOpacity"), id) => {
                let mut fade = |v: Option<f32>, what: &str| {
                    if let Some(bad) = v.filter(|v| !v.is_finite()) {
                        report.note(format!(
                            "motion {name:?}: curve {id:?} has a non-finite {what} time ({bad}); it is unset"
                        ));
                    }
                    v.filter(|v| v.is_finite() && *v >= 0.0)
                };
                let (fade_in, fade_out) = (fade(curve.fade_in_time, "fade-in"), fade(curve.fade_out_time, "fade-out"));
                let stored = MotionCurve { target: id.to_string(), fade_in, fade_out, keys: read.keys };
                let part = target == "PartOpacity";
                let list = if part { &mut part_curves } else { &mut curves };
                // The SDK writes each curve in turn, so the last one wins.
                if let Some(slot) = index.get_mut(&(part, id)) {
                    ignored.duplicates += 1;
                    list[slot.0] = stored;
                    slot.1 = read.approximate;
                } else {
                    index.insert((part, id), (list.len(), read.approximate));
                    list.push(stored);
                }
            }
            ("Model", "Opacity") => {
                let one = |k: &CurveKey| k.value == 1.0 && k.in_slope == 0.0 && k.out_slope == 0.0;
                if read.keys.iter().all(one) {
                    ignored.opacity_at_default += 1;
                } else {
                    ignored.opacity += 1;
                }
            }
            ("Model", "EyeBlink") => ignored.duplicates += usize::from(eyes.replace(read).is_some()),
            ("Model", "LipSync") => ignored.duplicates += usize::from(mouth.replace(read).is_some()),
            _ => ignored.other += 1,
        }
    }

    // Of the eye and mouth curves themselves, counted once however many parameters take them.
    let mut eyes_approximate = 0;
    let mut unscaled = 0;
    match eyes {
        Some(eyes) if eye_blink.is_empty() => {
            if constant(&eyes.keys) == Some(1.0) {
                report.info(format!("motion {name:?}: the eye-blink curve is constant at 1, no effect"));
            } else {
                ignored.eye_blink += 1;
            }
        }
        Some(eyes) => {
            eyes_approximate = eyes.approximate;
            for id in eye_blink {
                if let Some(&(at, _)) = index.get(&(false, id.as_str())) {
                    match scale(&curves[at].keys, &eyes.keys) {
                        Some(product) if product.iter().all(finite) => curves[at].keys = product,
                        Some(_) => {
                            return Err(corrupt(format!("curve {id:?}: scaling by the eye-blink curve overflows")))
                        }
                        None => unscaled += 1,
                    }
                } else if mouth.is_none() || !lip_sync.contains(id) {
                    // On a parameter in both groups the mouth curve is written last.
                    curves.push(MotionCurve { target: id.clone(), keys: eyes.keys.clone(), ..MotionCurve::default() });
                }
            }
        }
        None => {}
    }
    let mut mouth_approximate = 0;
    let mut unlike_sums = 0;
    match mouth {
        Some(mouth) if lip_sync.is_empty() => {
            if constant(&mouth.keys) == Some(0.0) {
                report.info(format!("motion {name:?}: the lip-sync curve is constant at 0, no effect"));
            } else {
                ignored.lip_sync += 1;
            }
        }
        Some(mouth) => {
            mouth_approximate = mouth.approximate;
            for id in lip_sync {
                if let Some(&(at, _)) = index.get(&(false, id.as_str())) {
                    let own = &mut curves[at].keys;
                    let sum = add(own, &mouth.keys)
                        .ok_or_else(|| corrupt(format!("curve {id:?}: adding the lip-sync curve overflows")))?;
                    unlike_sums += usize::from(!closes_alike(&sum, own, &mouth.keys, meta.duration + loop_gap));
                    *own = sum;
                } else {
                    curves.push(MotionCurve { target: id.clone(), keys: mouth.keys.clone(), ..MotionCurve::default() });
                }
            }
        }
        None => {}
    }

    for (what, declared, read) in [
        ("CurveCount", meta.curve_count, file.curves.len() as u64),
        ("TotalSegmentCount", meta.total_segment_count, segments),
        ("TotalPointCount", meta.total_point_count, points),
        ("UserDataCount", meta.user_data_count, file.user_data.len() as u64),
    ] {
        if let Some(declared) = declared.filter(|d| *d != read) {
            report.note(format!("motion {name:?}: Meta.{what} says {declared} but the file holds {read}"));
        }
    }

    let mut unknown = UnknownKeys::default();
    unknown.add("", &file.other);
    unknown.add("Meta", &meta.other);
    for c in &file.curves {
        unknown.add("Curves", &c.other);
    }
    for u in &file.user_data {
        unknown.add("UserData", &u.other);
    }
    unknown.report(&format!("motion {name:?}"), report);

    let approximate = eyes_approximate + mouth_approximate + index.values().map(|slot| slot.1).sum::<u64>();
    if approximate > 0 {
        report.note(format!(
            "motion {name:?}: {approximate} unrestricted Bezier segment(s) have control times off their thirds; \
             their easing is approximate"
        ));
    }
    if loop_gap > 0.0 && unlike_sums > 0 {
        report.note(format!(
            "motion {name:?}: the lip-sync curve and the motion's own curve on {unlike_sums} mouth parameter(s) do not \
             end alike; a loop closes differently from the source"
        ));
    }

    let mut lost = |n: usize, text: &str| {
        if n > 0 {
            report.note(format!("motion {name:?}: {n} {text}"));
        }
    };
    lost(ignored.eye_blink, "eye-blink curve(s) ignored (the model names no usable eye parameter)");
    lost(
        unscaled,
        "eye parameter(s) keep their own curve (the eye-blink curve moves as well; their product is not kept)",
    );
    lost(ignored.lip_sync, "lip-sync curve(s) ignored (the model names no usable mouth parameter)");
    lost(ignored.opacity, "model-opacity curve(s) ignored (no counterpart in the model)");
    lost(ignored.other, "curve(s) with an unknown target ignored");
    lost(ignored.duplicates, "curve(s) were replaced by a later one with the same target");
    lost(ignored.unnamed, "parameter or part curve(s) with no id were dropped");
    let (marks, events): (Vec<_>, Vec<_>) = file.user_data.iter().partition(|u| u.value.is_null() || u.value == "");
    lost(events.len(), "user data event(s) ignored (motion events are not supported)");
    if !marks.is_empty() {
        report.info(format!("motion {name:?}: {} user data event(s) with no value", marks.len()));
    }
    let marks = marks.iter().filter_map(|u| Some(u.time.as_f64()? as f32)).filter(|t| t.is_finite()).collect();
    if ignored.opacity_at_default > 0 {
        report.info(format!(
            "motion {name:?}: {} model-opacity curve(s) constant at 1, no effect",
            ignored.opacity_at_default
        ));
    }
    if meta.looping == Some(false) {
        report.note(format!("motion {name:?}: marked as not looping; the model stores no loop flag"));
    }
    if curves.is_empty() && part_curves.is_empty() {
        report.note(format!("motion {name:?}: no curve drives a parameter"));
    }

    let mut motion_fade = |v: Option<f32>, what: &str| {
        if let Some(bad) = v.filter(|v| !v.is_finite()) {
            report.note(format!("motion {name:?}: non-finite {what} time ({bad}); the default {DEFAULT_FADE} is used"));
        }
        v.filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(DEFAULT_FADE)
    };
    let (fade_in, fade_out) = (motion_fade(meta.fade_in_time, "fade-in"), motion_fade(meta.fade_out_time, "fade-out"));

    let motion =
        Motion { name: name.to_string(), duration: meta.duration, loop_gap, fade_in, fade_out, curves, part_curves };
    Ok((motion, marks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::{sample, MotionPlayer};
    use a2d_core::ir::cubism::{CubismIr, Parameter};
    use a2d_core::sweep::sweep_text;
    use a2d_core::Degradation;

    /// [`super::parse`] for a model without eye parameters.
    fn parse(text: &str, name: &str, lip_sync: &[String], report: &mut LoadReport) -> Result<Motion, DecodeError> {
        super::parse(text, name, &[], lip_sync, report).map(|(motion, _)| motion)
    }

    fn curve(target: &str, id: &str, segments: &str) -> String {
        format!(r#"{{"Target":"{target}","Id":"{id}","Segments":[{segments}]}}"#)
    }

    /// A file with no `Meta` counts, so only the tests about counts carry them.
    fn file(meta: &str, curves: &[String]) -> String {
        format!(r#"{{"Version":3,"Meta":{{"Duration":8,{meta}}},"Curves":[{}]}}"#, curves.join(","))
    }

    const RESTRICTED: &str = r#""AreBeziersRestricted":true"#;

    fn motion(segments: &str) -> Vec<CurveKey> {
        let text = file(RESTRICTED, &[curve("Parameter", "P", segments)]);
        parse(&text, "m", &[], &mut LoadReport::new()).unwrap().curves.remove(0).keys
    }

    fn check(keys: &[CurveKey], expected: &[(f32, f32)]) {
        for &(t, v) in expected {
            let got = sample(keys, t).unwrap();
            assert!((got - v).abs() < 1e-5, "at {t}: {got}, expected {v}");
        }
    }

    #[test]
    fn a_linear_segment_runs_along_its_chord() {
        check(&motion("0,1, 0,2,5"), &[(0.0, 1.0), (0.5, 2.0), (1.0, 3.0), (1.5, 4.0), (2.0, 5.0)]);
    }

    #[test]
    fn a_bezier_segment_matches_the_bernstein_form() {
        // Values 1, 4, -2, 3 over [1, 4]: at t = 0.25, 0.5, 0.75 the Bernstein
        // sum is 1.875, 1.25, 1.0.
        let keys = motion("1,1, 1,2,4,3,-2,4,3");
        check(&keys, &[(1.0, 1.0), (1.75, 1.875), (2.5, 1.25), (3.25, 1.0), (4.0, 3.0)]);
        assert_eq!((keys[0].out_slope, keys[1].in_slope), (3.0, 5.0));
    }

    #[test]
    fn a_stepped_segment_holds_the_start_value() {
        check(&motion("0,1, 2,2,5"), &[(0.0, 1.0), (1.0, 1.0), (1.999, 1.0), (2.0, 5.0)]);
    }

    #[test]
    fn an_inverse_stepped_segment_holds_the_end_value_from_its_start() {
        // Linear 0 -> 2 over [0, 1], inverse stepped to 7 at 3, linear to 9 at 4.
        let keys = motion("0,0, 0,1,2, 3,3,7, 0,4,9");
        check(&keys, &[(0.5, 1.0), (0.999_999, 1.999_998), (1.0, 7.0), (2.0, 7.0), (3.0, 7.0), (3.5, 8.0)]);
        // As the first segment, both ends.
        check(&motion("0,1, 3,2,5"), &[(0.0, 5.0), (1.0, 5.0), (2.0, 5.0)]);
    }

    #[test]
    fn unrestricted_beziers_off_their_thirds_are_converted_and_reported_once() {
        // Thirds of [0, 3] are 1 and 2; the tolerance is 0.0015.
        let notes = |meta: &str, segments: &str| {
            let mut report = LoadReport::new();
            let text = file(meta, &[curve("Parameter", "P", segments)]);
            let keys = parse(&text, "m", &[], &mut report).unwrap().curves.remove(0).keys;
            assert_eq!((keys[0].out_slope, keys[1].in_slope), (1.0, 2.0));
            report.to_string()
        };
        let unrestricted = r#""AreBeziersRestricted":false"#;
        for meta in [unrestricted, r#""Loop":true"#] {
            for near in ["0,0, 1,1.0014,1,2,1,3,3", "0,0, 1,1,1,1.9986,1,3,3"] {
                assert_eq!(notes(meta, near), "Loaded cleanly.", "{near}");
            }
            for off in ["0,0, 1,1.0016,1,2,1,3,3", "0,0, 1,1,1,1.9984,1,3,3"] {
                let report = notes(meta, off);
                assert!(report.contains("1 unrestricted Bezier"), "{off}: {report}");
            }
        }
        // Restricted, the SDK ignores the control times.
        assert_eq!(notes(RESTRICTED, "0,0, 1,0.5,1,2.5,1,3,3"), "Loaded cleanly.");

        // One line per motion, counting stored curves only: the replaced
        // curve on B is out, the part curve is in.
        let off = "0,0, 1,0.5,1,2,1,3,3, 1,3.5,1,5,1,6,3";
        let curves = [
            curve("Parameter", "A", off),
            curve("Parameter", "B", off),
            curve("Parameter", "B", "0,1"),
            curve("PartOpacity", "C", off),
        ];
        let mut report = LoadReport::new();
        parse(&file(unrestricted, &curves), "m", &[], &mut report).unwrap();
        let all = report.to_string();
        assert!(all.contains("4 unrestricted Bezier"), "{all}");
    }

    #[test]
    fn an_inverse_stepped_first_segment_holds_its_end_value_before_it_starts() {
        let keys = motion("1,0, 3,2,5");
        check(&keys, &[(0.0, 5.0), (0.5, 5.0), (1.0, 5.0), (1.5, 5.0), (2.0, 5.0)]);
        // The other kinds show the start value there.
        for segments in ["1,0, 0,2,5", "1,0, 2,2,5", "1,0, 1,1.3,1,1.6,2,2,5"] {
            check(&motion(segments), &[(0.5, 0.0)]);
        }
    }

    #[test]
    fn zero_length_segments_of_every_type_jump() {
        for jump in ["0,1,2", "1,1,1,1,2,1,2", "2,1,2", "3,1,2"] {
            let keys = motion(&format!("0,1, 0,1,1, {jump}, 0,2,3"));
            check(&keys, &[(0.999, 1.0), (1.0, 2.0), (1.5, 2.5), (2.0, 3.0)]);
        }
    }

    #[test]
    fn a_later_curve_on_a_parameter_replaces_the_earlier_one() {
        let curves = [curve("Parameter", "A", "0,1"), curve("Parameter", "B", "0,9"), curve("Parameter", "A", "0,2")];
        let mut report = LoadReport::new();
        let m = parse(&file(RESTRICTED, &curves), "m", &[], &mut report).unwrap();
        let got: Vec<(&str, f32)> = m.curves.iter().map(|c| (c.target.as_str(), c.keys[0].value)).collect();
        assert_eq!(got, [("A", 2.0), ("B", 9.0)]);
        assert!(report.to_string().contains("1 curve(s) were replaced by a later one"), "{report}");
    }

    #[test]
    fn a_part_curve_is_kept_apart_from_a_parameter_of_the_same_id() {
        let curves = [curve("Parameter", "A", "0,5"), curve("PartOpacity", "A", "0,1, 2,1,0")];
        let mut report = LoadReport::new();
        let m = parse(&file(RESTRICTED, &curves), "m", &[], &mut report).unwrap();
        assert_eq!((m.curves.len(), m.part_curves.len()), (1, 1));
        assert_eq!((m.curves[0].keys[0].value, m.part_curves[0].target.as_str()), (5.0, "A"));
        assert!(m.part_curves[0].keys[0].stepped);
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn user_data_without_a_value_is_only_information() {
        let text = r#"{"Version":3,"Meta":{"Duration":1},"Curves":[{"Target":"Parameter","Id":"A","Segments":[0,1]}],
            "UserData":[{"Time":0.5,"Value":""},{"Time":0.25},{"Time":2,"Value":null},{"Value":""},{"Time":"1"}]}"#;
        let mut report = LoadReport::new();
        let (_, marks) = super::parse(text, "m", &[], &[], &mut report).unwrap();
        assert_eq!(report.warnings(), [Degradation::Info("motion \"m\": 5 user data event(s) with no value".into())]);
        assert_eq!(marks, [0.5, 0.25, 2.0]);
    }

    #[test]
    fn an_event_value_that_is_not_text_does_not_cost_the_motion() {
        let text = r#"{"Version":3,"Meta":{"Duration":1},"Curves":[{"Target":"Parameter","Id":"A","Segments":[0,1]}],
            "UserData":[{"Time":0,"Value":5}]}"#;
        let mut report = LoadReport::new();
        let (motion, marks) = super::parse(text, "m", &[], &[], &mut report).unwrap();
        assert_eq!((motion.curves.len(), marks), (1, vec![]));
        let line = "motion \"m\": 1 user data event(s) ignored (motion events are not supported)";
        assert_eq!(report.warnings(), [Degradation::Note(line.into())]);
    }

    #[test]
    fn opacity_that_dips_between_keys_at_one_is_not_without_effect() {
        let curves = [curve("Parameter", "A", "0,1"), curve("Model", "Opacity", "0,1, 1,1,0.2,2,0.2,3,1")];
        let mut report = LoadReport::new();
        parse(&file(RESTRICTED, &curves), "m", &[], &mut report).unwrap();
        let line = "motion \"m\": 1 model-opacity curve(s) ignored (no counterpart in the model)";
        assert_eq!(report.warnings(), [Degradation::Note(line.into())]);
    }

    #[test]
    fn a_motion_that_drives_nothing_is_noted() {
        let mut report = LoadReport::new();
        parse(&file(RESTRICTED, &[]), "m", &[], &mut report).unwrap();
        assert_eq!(report.warnings(), [Degradation::Note("motion \"m\": no curve drives a parameter".into())]);
    }

    #[test]
    fn unknown_keys_are_reported_once_per_place_and_known_ones_stay_quiet() {
        let curve = |id: &str| format!(r#"{{"Target":"Parameter","Id":"{id}","Segments":[0,1],"Odd":1}}"#);
        let text = format!(
            r#"{{"Version":3,"Extra":{{}},"More":0,"Meta":{{"Duration":1,"Fps":30,"TotalUserDataSize":0,"Odd":[1]}},
            "Curves":[{},{}],"UserData":[{{"Time":0,"Value":"","Odd":null}}]}}"#,
            curve("A"),
            curve("B")
        );
        let mut report = LoadReport::new();
        parse(&text, "m", &[], &mut report).unwrap();
        let notes: Vec<String> =
            report.warnings().iter().filter(|w| matches!(w, Degradation::Note(_))).map(|w| w.to_string()).collect();
        assert_eq!(
            notes,
            [
                "motion \"m\": ignored unknown keys `Extra`, `More`",
                "motion \"m\" Curves: ignored unknown key `Odd`",
                "motion \"m\" Meta: ignored unknown key `Odd`",
                "motion \"m\" UserData: ignored unknown key `Odd`",
            ]
        );
    }

    #[test]
    fn both_fade_levels_follow_the_sdk_rules() {
        let text = r#"{"Version":3,"Meta":{"Duration":2.5,"FadeInTime":0.25,"FadeOutTime":-1},"Curves":[
            {"Target":"Parameter","Id":"A","FadeInTime":0.5,"FadeOutTime":0,"Segments":[0,1]},
            {"Target":"Parameter","Id":"B","FadeInTime":-1,"Segments":[0,1]}]}"#;
        let m = parse(text, "idle", &[], &mut LoadReport::new()).unwrap();
        assert_eq!((m.name.as_str(), m.duration, m.fade_in, m.fade_out), ("idle", 2.5, 0.25, 1.0));
        assert_eq!((m.curves[0].fade_in, m.curves[0].fade_out), (Some(0.5), Some(0.0)));
        assert_eq!((m.curves[1].fade_in, m.curves[1].fade_out), (None, None));
        let m = parse(&file(r#""FadeOutTime":0"#, &[]), "m", &[], &mut LoadReport::new()).unwrap();
        assert_eq!((m.fade_in, m.fade_out), (1.0, 0.0));
    }

    #[test]
    fn the_frame_rate_gives_the_loop_gap() {
        for (meta, gap, noted) in [
            (r#""Fps":30"#, 1.0 / 30.0, false),
            (r#""Fps":60.0"#, 1.0 / 60.0, false),
            (r#""Fps":1"#, 1.0, false),
            (r#""Fps":1e30"#, 1e-30, false),
            (RESTRICTED, 0.0, false),
            (r#""Fps":null"#, 0.0, false),
            (r#""Fps":0"#, 0.0, true),
            (r#""Fps":0.5"#, 0.0, true),
            (r#""Fps":-30"#, 0.0, true),
            (r#""Fps":1e39"#, 0.0, true),
            (r#""Fps":"30""#, 0.0, true),
        ] {
            let mut report = LoadReport::new();
            let m = parse(&file(meta, &[curve("Parameter", "A", "0,1")]), "m", &[], &mut report).unwrap();
            assert_eq!(m.loop_gap, gap, "{meta}");
            assert_eq!(report.to_string().contains("Meta.Fps is"), noted, "{meta}: {report}");
            assert_eq!(report.len(), usize::from(noted), "{meta}: {report}");
        }
    }

    #[test]
    fn a_loop_closes_on_inverse_stepped_ends_as_the_source_does() {
        // Passes of 8 s and a closing second: (time, looping, played once).
        for (segments, wanted) in [
            // Ends on one: back at the first value from its last point on.
            ("0,1, 0,1,2, 3,8,5", &[(0.0, 1.0, 1.0), (7.9, 5.0, 5.0), (8.0, 1.0, 5.0), (8.5, 1.0, 5.0)][..]),
            // The same well before the end of the pass.
            ("0,1, 0,1,2, 3,2,5", &[(1.5, 5.0, 5.0), (2.0, 1.0, 5.0), (7.0, 1.0, 5.0), (8.5, 1.0, 5.0)]),
            // Opens with one: runs back to the first point's own value, which never shows else.
            ("0,2, 3,4,8, 0,8,4", &[(0.0, 8.0, 8.0), (4.0, 8.0, 8.0), (8.0, 4.0, 4.0), (8.5, 3.0, 4.0)]),
            // The same from a first point after 0.
            ("1,0, 3,2,5, 0,8,4", &[(0.0, 5.0, 5.0), (1.0, 5.0, 5.0), (8.5, 2.0, 4.0)]),
            ("-2,0, 3,-1,5, 2,8,4", &[(0.0, 5.0, 5.0), (8.0, 4.0, 4.0), (8.5, 4.0, 4.0)]),
            // Nothing but one, and one that ends where the curve began.
            ("0,1, 3,8,5", &[(0.0, 5.0, 5.0), (7.9, 5.0, 5.0), (8.0, 1.0, 5.0), (8.5, 1.0, 5.0)]),
            ("0,1, 0,1,2, 3,8,1", &[(0.5, 1.5, 1.5), (7.9, 1.0, 1.0), (8.5, 1.0, 1.0)]),
        ] {
            let mut report = LoadReport::new();
            let m = parse(&file(r#""Fps":1"#, &[curve("Parameter", "A", segments)]), "m", &[], &mut report).unwrap();
            assert!(report.is_empty(), "{segments}: {report}");
            assert!(m.curves[0].keys.is_sorted_by(|a, b| a.time <= b.time), "{segments}: {m:?}");
            let parameter = Parameter { id: "A".into(), minimum: -30.0, maximum: 30.0, default: 0.0 };
            let ir = CubismIr { parameters: vec![parameter], motions: vec![m], ..CubismIr::default() };
            for &(t, looping, once) in wanted {
                for (repeat, want) in [(true, looping), (false, once)] {
                    let mut player = MotionPlayer::new(&ir, 0, repeat, 1.0).unwrap();
                    let mut values = [0.0];
                    player.advance(&ir, t);
                    player.apply(&ir, &mut values);
                    assert!((values[0] - want).abs() < 1e-5, "{segments} at {t}, looping {repeat}: {values:?}");
                }
            }
        }
    }

    #[test]
    fn non_finite_fades_are_reported_and_unset() {
        let text = file(
            r#""FadeInTime":1e39"#,
            &[r#"{"Target":"Parameter","Id":"A","FadeOutTime":1e39,"Segments":[0,1]}"#.into()],
        );
        let mut report = LoadReport::new();
        let m = parse(&text, "m", &[], &mut report).unwrap();
        assert_eq!((m.fade_in, m.curves[0].fade_out), (1.0, None));
        assert_eq!(report.to_string().matches("non-finite").count(), 2, "{report}");
    }

    #[test]
    fn everything_without_a_place_is_reported_once_per_kind() {
        let curves = [
            curve("Parameter", "A", "0,1"),
            curve("Parameter", "A", "0,2"),
            curve("Parameter", "", "0,2"),
            curve("PartOpacity", "PartL", "0,1"),
            curve("PartOpacity", "PartR", "0,1"),
            curve("Model", "Opacity", "0,0.5"),
            curve("Model", "Opacity", "0,1, 0,1,1"),
            curve("Model", "EyeBlink", "0,0.5"),
            curve("Model", "LipSync", "0,1"),
            curve("Model", "Other", "0,1"),
        ];
        let text = format!(
            r#"{{"Version":3,"Meta":{{"Duration":1,"Loop":false}},"Curves":[{}],"UserData":[{{"Time":0,"Value":"y"}},{{"Time":1,"Value":"x"}}]}}"#,
            curves.join(",")
        );
        let mut report = LoadReport::new();
        let m = parse(&text, "m", &[], &mut report).unwrap();
        assert_eq!(m.curves.len(), 1);
        assert_eq!(m.curves[0].keys[0].value, 2.0, "the last curve on a parameter wins");
        let parts: Vec<&str> = m.part_curves.iter().map(|c| c.target.as_str()).collect();
        assert_eq!(parts, ["PartL", "PartR"]);
        let all = report.to_string();
        for line in [
            "1 eye-blink",
            "1 lip-sync",
            "1 model-opacity curve(s) ignored",
            "1 model-opacity curve(s) constant at 1",
            "1 curve(s) with an unknown target",
            "1 curve(s) were replaced by a later one",
            "1 parameter or part curve(s) with no id",
            "2 user data event(s)",
            "not looping",
        ] {
            assert!(all.contains(line), "missing {line:?} in {all}");
        }
        assert_eq!(report.len(), 9, "{all}");
        let note = "motion \"m\": marked as not looping; the model stores no loop flag";
        assert!(report.warnings().contains(&Degradation::Note(note.into())), "{all}");
    }

    #[test]
    fn meta_counts_are_checked_against_what_was_read() {
        let curves = [curve("Parameter", "A", "0,0, 1,1,0,2,0,3,0, 2,4,1")];
        let good = r#""CurveCount":1,"TotalSegmentCount":2,"TotalPointCount":5,"UserDataCount":0"#;
        let mut report = LoadReport::new();
        parse(&file(&format!("{RESTRICTED},{good}"), &curves), "m", &[], &mut report).unwrap();
        assert!(report.is_empty(), "{report}");
        let bad = r#""CurveCount":9,"TotalSegmentCount":9,"TotalPointCount":9,"UserDataCount":9"#;
        parse(&file(&format!("{RESTRICTED},{bad}"), &curves), "m", &[], &mut report).unwrap();
        let all = report.to_string();
        for what in ["CurveCount says 9", "TotalSegmentCount says 9", "TotalPointCount says 9", "UserDataCount says 9"]
        {
            assert!(all.contains(what), "missing {what:?} in {all}");
        }
        assert!(report.warnings().iter().all(|w| matches!(w, Degradation::Note(_))));
    }

    #[test]
    fn bad_input_is_an_error() {
        for (segments, why) in [
            ("", "first point"),
            ("0", "first point"),
            ("0,1, 0,2", "inside a segment"),
            ("0,1, 1,1,1,2,2,3", "inside a segment"),
            ("0,1, 4,1,2", "unknown segment type"),
            ("0,1, 0.5,1,2", "unknown segment type"),
            ("1,1, 0,0.5,2", "backwards"),
            ("0,1, 0,1,1e39", "not finite"),
            ("0,-3e38, 0,1e-30,3e38", "overflows"),
            ("0,-3e38, 1,0,3e38,0,0,1,0", "overflows"),
        ] {
            let text = file(RESTRICTED, &[curve("Parameter", "P", segments)]);
            let error = parse(&text, "m", &[], &mut LoadReport::new()).unwrap_err().to_string();
            assert!(error.contains(why), "{segments:?}: {error}");
            // Curves with nowhere to go are checked just the same.
            let text = file(RESTRICTED, &[curve("PartOpacity", "P", segments)]);
            assert!(parse(&text, "m", &[], &mut LoadReport::new()).is_err(), "{segments:?}");
        }
        for text in [
            r#"{"Version":3,"Meta":{"Duration":-1},"Curves":[]}"#,
            r#"{"Version":3,"Meta":{"Duration":1e39},"Curves":[]}"#,
            r#"{"Version":2,"Meta":{"Duration":1},"Curves":[]}"#,
            r#"{"Version":3,"Meta":{"Duration":1,"Duration":2},"Curves":[]}"#,
            r#"{"Version":3,"Meta":{"Duration":1}}"#,
            "not json",
        ] {
            assert!(parse(text, "m", &[], &mut LoadReport::new()).is_err(), "{text}");
        }
    }

    #[test]
    fn a_byte_order_mark_and_unknown_fields_are_accepted() {
        let text = "\u{feff}{\"Version\":3,\"New\":[1],\"Meta\":{\"Duration\":1,\"Extra\":{}},\"Curves\":[]}";
        assert!(parse(text, "m", &[], &mut LoadReport::new()).is_ok());
    }

    #[test]
    fn corrupted_text_never_panics() {
        let text = file(
            &format!(r#"{RESTRICTED},"CurveCount":1,"TotalSegmentCount":4"#),
            &[curve("Parameter", "P", "0,0, 0,1,2, 1,2,3,3,4,4,5, 2,5,1, 3,6,0")],
        );
        sweep_text("motion3", text.as_bytes(), |b| {
            if let Ok(text) = std::str::from_utf8(b) {
                let _ = parse(text, "m", &[], &mut LoadReport::new());
            }
        });
    }

    fn mouth_ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    /// The curves of a motion holding parameter `M` (if given) and the mouth
    /// curve, combined into `M`.
    fn mouthed(parameter: Option<&str>, lip: &str) -> Vec<CurveKey> {
        let mut curves = vec![curve("Model", "LipSync", lip)];
        curves.extend(parameter.map(|segments| curve("Parameter", "M", segments)));
        let mut report = LoadReport::new();
        let mut m = parse(&file(RESTRICTED, &curves), "m", &mouth_ids(&["M"]), &mut report).unwrap();
        assert!(report.is_empty(), "{report}");
        assert_eq!(m.curves.len(), 1);
        assert_eq!(m.curves[0].target, "M");
        m.curves.remove(0).keys
    }

    /// [`mouthed`], compared with the sum of the two sources all along.
    fn summed(parameter: &str, lip: &str) -> Vec<CurveKey> {
        let (a, b, sum) = (motion(parameter), motion(lip), mouthed(Some(parameter), lip));
        let grid = (-32..=320).map(|i| i as f32 / 64.0);
        let near = a.iter().chain(&b).flat_map(|k| [k.time - 1e-4, k.time, k.time + 1e-4]);
        for t in grid.chain(near) {
            let want = sample(&a, t).unwrap() + sample(&b, t).unwrap();
            let got = sample(&sum, t).unwrap();
            // Wide enough for the slope over the 1e-4 s neighbours' rounding.
            assert!((got - want).abs() < 2e-5, "{parameter} + {lip} at {t}: {got}, expected {want}");
        }
        sum
    }

    #[test]
    fn a_mouth_parameter_keyed_at_zero_takes_the_mouth_curve() {
        let lip = "0,0, 0,1,1, 0,2,0";
        for keyed in ["0,0", "0,0, 0,8,0", "0,0, 2,8,0"] {
            // The other curve's keys, untouched: nothing of the constant's own.
            assert_eq!(mouthed(Some(keyed), lip), motion(lip), "{keyed}");
        }
        check(&summed("0,0.25", lip), &[(0.5, 0.75), (1.0, 1.25), (1.5, 0.75), (9.0, 0.25)]);
        // And the other way round.
        assert_eq!(mouthed(Some(lip), "0,0"), motion(lip));
    }

    #[test]
    fn two_moving_curves_add_on_the_merged_key_times() {
        let sum = summed("0,0, 0,2,4", "0,1, 0,1,2, 0,4,-1");
        check(&sum, &[(0.0, 1.0), (0.5, 2.5), (1.0, 4.0), (2.0, 5.0), (3.0, 4.0), (4.0, 3.0)]);
        assert_eq!(sum.iter().map(|k| k.time).collect::<Vec<_>>(), [0.0, 1.0, 2.0, 4.0]);
        // Smoothstep over [0, 1], cut at 0.5 by a ramp.
        let sum = summed("0,0, 1,0.333,0,0.667,1,1,1", "0,0, 0,0.5,1");
        check(&sum, &[(0.25, 0.65625), (0.5, 1.5), (0.75, 1.84375), (1.0, 2.0)]);
        // Two eased curves, cut at each other's times.
        summed("0,0, 1,1,3,2,-1,3,2", "0.5,1, 1,1,0,1.5,4,2,1, 1,2.5,-2,3,0,4,1");
    }

    #[test]
    fn a_sum_with_a_stepped_side_or_a_jump_keeps_them() {
        for (a, b) in [("0,1, 2,1,5, 0,2,7", "0,0, 0,2,4"), ("0,0, 0,2,4", "0,1, 2,1,5, 0,2,7")] {
            check(&summed(a, b), &[(0.5, 2.0), (0.999, 2.998), (1.0, 7.0), (1.5, 9.0), (2.0, 11.0)]);
        }
        check(&summed("0,0, 0,1,1, 0,1,5, 0,2,6", "0,0, 0,2,4"), &[(0.5, 1.5), (1.0, 7.0), (1.5, 8.5)]);
        // Inverse stepped, and a jump before the first key time.
        summed("0,0, 3,1,3, 0,2,0", "0,0, 0,2,4");
        summed("0,9, 0,0,1, 0,2,4", "0,0, 0,3,3");
        // Both stepped: stepped keys, and no key just for a jump.
        let sum = summed("0,1, 2,1,5, 2,3,0", "0,0, 2,2,1, 2,3,2");
        assert_eq!(
            sum.iter().map(|k| (k.time, k.stepped)).collect::<Vec<_>>(),
            [(0.0, true), (1.0, true), (2.0, true), (3.0, false)]
        );
    }

    #[test]
    fn a_curve_starting_late_or_ending_early_is_held() {
        let sum = summed("1,2, 0,2,4", "0,0, 0,3,3");
        check(&sum, &[(0.5, 2.5), (1.5, 4.5), (2.5, 6.5), (3.0, 7.0)]);
    }

    #[test]
    fn a_loop_of_a_sum_closes_as_the_two_curves_did() {
        for (a, b) in [
            // Constant, shorter and longer than the mouth curve.
            ("0,1", "0,0, 0,2,4"),
            ("0,1, 0,8,1", "0,0, 0,2,4"),
            ("0,1, 2,8,1", "0,0, 0,2,4"),
            // Constant beside a stepped end, which holds.
            ("0,1", "0,0, 2,2,4"),
            ("0,1, 0,8,1", "0,0, 2,2,4"),
            ("0,0, 2,2,4", "0,1"),
            // Stepped beside one that moved before, but is flat and back at its start.
            ("0,0, 0,1,3, 0,2,0, 0,3,0", "0,1, 0,2,2, 2,3,5"),
            ("0,1, 0,2,2, 2,3,5", "0,0, 0,1,3, 0,2,0, 0,3,0"),
            // One ending early, but where it began.
            ("0,0, 0,1,3, 0,2,0", "0,1, 0,8,3"),
            // An inverse-stepped end beside a constant, one back at its start, and another.
            ("0,1, 0,8,1", "0,0, 0,1,2, 3,2,4"),
            ("0,0, 0,1,3, 0,2,0, 0,3,0", "0,1, 0,1,2, 3,3,5"),
            ("0,1, 0,1,2, 3,2,5", "0,0, 0,1,3, 3,2,4"),
            // One already back at its start leaves the other's closing alone.
            ("0,1, 0,1,2, 3,2,1", "0,0, 0,2,4"),
            // An inverse-stepped start.
            ("0,1, 3,1,5, 0,2,7", "0,0, 0,2,4"),
            ("0,0, 0,2,4", "1,1, 3,1.5,5, 0,2,7"),
            // Both moving, ending together.
            ("0,0, 0,2,4", "0,1, 0,1,3, 0,2,0"),
            ("0,0, 2,2,4", "0,1, 2,2,0"),
        ] {
            let curves = [
                curve("Parameter", "A", a),
                curve("Parameter", "B", b),
                curve("Parameter", "S", a),
                curve("Model", "LipSync", b),
            ];
            let mut report = LoadReport::new();
            let m = parse(&file(r#""Fps":1"#, &curves), "m", &mouth_ids(&["S"]), &mut report).unwrap();
            assert!(!report.to_string().contains("end alike"), "{a} + {b}: {report}");
            let parameter = |id: &str| Parameter { id: id.into(), minimum: -30.0, maximum: 30.0, default: 0.0 };
            let ir = CubismIr {
                parameters: ["A", "B", "S"].map(parameter).to_vec(),
                motions: vec![m],
                ..CubismIr::default()
            };
            let mut player = MotionPlayer::new(&ir, 0, true, 1.0).unwrap();
            let mut values = [0.0; 3];
            // One pass of 8 s and the closing second.
            for _ in 0..36 {
                player.advance(&ir, 0.25);
                player.apply(&ir, &mut values);
                let [a_value, b_value, sum] = values;
                assert!((sum - (a_value + b_value)).abs() < 1e-4, "{a} + {b}: {values:?}");
            }
        }
    }

    #[test]
    fn a_sum_whose_loop_closes_differently_is_noted() {
        let noted = |fps: &str, own: &str, lip: &str| {
            let curves = [curve("Parameter", "M", own), curve("Model", "LipSync", lip)];
            let mut report = LoadReport::new();
            parse(&file(fps, &curves), "m", &mouth_ids(&["M"]), &mut report).unwrap();
            report.to_string().contains("on 1 mouth parameter(s) do not end alike")
        };
        for (a, b) in [
            // One ends early; one holds while the other runs back.
            ("0,0, 0,1,0.4", "0,0, 0,4,0.5, 0,8,0"),
            ("0,0, 2,8,0.5", "0,0, 0,4,0.5, 0,8,0"),
            ("0,0, 2,8,0.5", "0,0, 0,8,0.5"),
            ("0,0, 2,1,1", "0,0, 0,8,1"),
            // One jumps back while the other runs back, or long before the other ends.
            ("0,0, 0,1,0.4, 3,8,0.5", "0,0, 0,8,0.5"),
            ("0,0, 0,1,0.4, 3,2,0.5", "0,0, 0,4,0.5, 0,8,0"),
            // One ends early, and where the other ends both are back at their start.
            ("0,0, 0,1,0.4, 3,2,0.5", "0,0, 0,1,0.4, 3,4,0.5"),
            ("0,0, 0,2,0.5", "0,0, 0,1,0.4, 3,8,0.5"),
        ] {
            assert!(noted(r#""Fps":30"#, a, b) && noted(r#""Fps":30"#, b, a), "{a} + {b}");
            assert!(!noted(RESTRICTED, a, b), "no gap, so nothing closes: {a} + {b}");
        }
        // Keys at and past the end of the pass, 9 s: neither closes within it.
        assert!(!noted(r#""Fps":1"#, "0,0, 0,9,1", "0,0, 0,10,1"));
    }

    #[test]
    fn every_mouth_parameter_gets_the_curve_keyed_or_not() {
        let curves = [
            curve("Parameter", "A", "0,1"),
            // The later mouth curve wins.
            curve("Model", "LipSync", "0,9"),
            curve("Model", "LipSync", "0,0.5"),
            r#"{"Target":"Parameter","Id":"M","FadeInTime":0.5,"Segments":[0,0.25]}"#.into(),
        ];
        let mut report = LoadReport::new();
        let m = parse(&file(RESTRICTED, &curves), "m", &mouth_ids(&["M", "N"]), &mut report).unwrap();
        let got: Vec<_> = m.curves.iter().map(|c| (c.target.as_str(), c.keys[0].value, c.fade_in)).collect();
        assert_eq!(got, [("A", 1.0, None), ("M", 0.75, Some(0.5)), ("N", 0.5, None)]);
        assert_eq!(report.len(), 1, "{report}");
        assert!(report.to_string().contains("1 curve(s) were replaced by a later one"), "{report}");

        // A motion with nothing but the mouth curve drives something.
        let mut report = LoadReport::new();
        parse(&file(RESTRICTED, &[curve("Model", "LipSync", "0,1")]), "m", &mouth_ids(&["M"]), &mut report).unwrap();
        assert!(report.is_empty(), "{report}");
    }

    #[test]
    fn without_mouth_parameters_only_a_curve_that_does_something_is_noted() {
        for (segments, noted) in [("0,0", false), ("0,0, 0,1,0", false), ("0,1", true), ("0,0, 0,1,1", true)] {
            let curves = [curve("Parameter", "A", "0,1"), curve("Model", "LipSync", segments)];
            let mut report = LoadReport::new();
            let m = parse(&file(RESTRICTED, &curves), "m", &[], &mut report).unwrap();
            assert_eq!(m.curves.len(), 1);
            assert_eq!(report.to_string().contains("1 lip-sync"), noted, "{segments}: {report}");
            assert_eq!(matches!(report.warnings(), [Degradation::Info(_)]), !noted, "{segments}: {report}");
            assert_eq!(report.len(), 1, "{segments}: {report}");
        }
    }

    #[test]
    fn a_note_about_the_mouth_curve_counts_it_once_however_many_parameters_take_it() {
        let off = "0,0, 1,0.5,1,2,1,3,3";
        let mut report = LoadReport::new();
        let curves = [curve("Model", "LipSync", off)];
        parse(&file(r#""Loop":true"#, &curves), "m", &mouth_ids(&["M", "N"]), &mut report).unwrap();
        assert!(report.to_string().contains("1 unrestricted Bezier"), "{report}");
    }

    /// The curves of a motion with these, for a model whose eye parameters are
    /// `M` and `N` and whose mouth is `lip`, and the report.
    fn blinked(curves: &[(&str, &str, &str)], lip: &[&str]) -> (Vec<(String, Vec<CurveKey>)>, String) {
        let curves: Vec<String> = curves.iter().map(|(target, id, segments)| curve(target, id, segments)).collect();
        let mut report = LoadReport::new();
        let eyes = mouth_ids(&["M", "N"]);
        let m = super::parse(&file(RESTRICTED, &curves), "m", &eyes, &mouth_ids(lip), &mut report).unwrap().0;
        (m.curves.into_iter().map(|c| (c.target, c.keys)).collect(), report.to_string())
    }

    #[test]
    fn an_eye_curve_scales_keyed_eye_parameters_and_drives_the_others() {
        let own = "0,1, 0,1,0.5, 1,1.333,0,1.667,1,2,1, 2,3,0.25";
        let eyes = ("Model", "EyeBlink", "0,0.5");
        let (curves, report) = blinked(&[("Parameter", "A", own), ("Parameter", "M", own), eyes], &[]);
        assert_eq!(report, LoadReport::new().to_string());
        let [(a, a_keys), (m, m_keys), (n, n_keys)] = &curves[..] else { panic!("{curves:?}") };
        assert_eq!((a.as_str(), m.as_str(), n.as_str()), ("A", "M", "N"));
        assert_eq!((a_keys, n_keys), (&motion(own), &motion("0,0.5")));
        for t in (-32..=256).map(|i| i as f32 / 64.0) {
            let (whole, half) = (sample(a_keys, t).unwrap(), sample(m_keys, t).unwrap());
            assert!((half - whole / 2.0).abs() < 1e-6, "{t}: {half} is not half of {whole}");
        }

        // The other way round: a moving eye curve on a parameter held still.
        let (curves, _) = blinked(&[("Parameter", "M", "0,2"), ("Model", "EyeBlink", "0,1, 0,1,0")], &[]);
        check(&curves[0].1, &[(0.0, 2.0), (0.5, 1.0), (1.0, 0.0)]);
        check(&curves[1].1, &[(0.0, 1.0), (0.5, 0.5), (1.0, 0.0)]);
    }

    #[test]
    fn an_eye_parameter_that_moves_under_a_moving_eye_curve_is_noted() {
        let own = "0,0, 0,1,1";
        let (curves, report) = blinked(&[("Parameter", "M", own), ("Model", "EyeBlink", "0,1, 0,1,0")], &[]);
        assert_eq!(curves[0].1, motion(own));
        assert_eq!(curves[1].1, motion("0,1, 0,1,0"));
        assert!(report.contains("1 eye parameter(s) keep their own curve"), "{report}");
    }

    #[test]
    fn a_mouth_curve_comes_after_the_eye_curve() {
        let curves = [("Parameter", "M", "0,2"), ("Model", "LipSync", "0,0.25"), ("Model", "EyeBlink", "0,0.5")];
        let (curves, _) = blinked(&curves, &["M", "N"]);
        let got: Vec<_> = curves.iter().map(|(id, keys)| (id.as_str(), keys[0].value)).collect();
        assert_eq!(got, [("M", 1.25), ("N", 0.25)]);

        // A mouth curve on another parameter, and a mouth parameter without a mouth curve.
        let eyes = ("Model", "EyeBlink", "0,0.5");
        for (curves, lip) in [(&[("Model", "LipSync", "0,0.25"), eyes][..], ["X"]), (&[eyes], ["N"])] {
            let (curves, _) = blinked(curves, &lip);
            let n = curves.iter().find(|(id, _)| id == "N").expect("N is driven");
            assert_eq!(n.1[0].value, 0.5, "{lip:?}");
        }
    }

    #[test]
    fn the_later_eye_curve_wins_and_counts_its_beziers_once() {
        let off = "0,0, 1,0.5,1,2,1,3,3";
        let curves = [
            r#"{"Target":"Parameter","Id":"M","FadeInTime":0.5,"Segments":[0,2]}"#.into(),
            curve("Model", "EyeBlink", "0,9"),
            curve("Model", "EyeBlink", off),
        ];
        let mut report = LoadReport::new();
        let m =
            super::parse(&file(r#""Loop":true"#, &curves), "m", &mouth_ids(&["M", "N"]), &[], &mut report).unwrap().0;
        let got: Vec<_> = m.curves.iter().map(|c| (c.fade_in, c.keys.last().unwrap().value)).collect();
        assert_eq!(got, [(Some(0.5), 6.0), (None, 3.0)]);
        let report = report.to_string();
        assert!(report.contains("1 unrestricted Bezier") && report.contains("1 curve(s) were replaced"), "{report}");
    }

    #[test]
    fn without_eye_parameters_only_a_curve_that_does_something_is_noted() {
        for (segments, noted) in [("0,1", false), ("0,1, 0,1,1", false), ("0,0", true), ("0,1, 0,1,0", true)] {
            let curves = [curve("Parameter", "A", "0,1"), curve("Model", "EyeBlink", segments)];
            let mut report = LoadReport::new();
            parse(&file(RESTRICTED, &curves), "m", &[], &mut report).unwrap();
            let [only] = report.warnings() else { panic!("{segments}: {report}") };
            assert_eq!(matches!(only, Degradation::Note(_)), noted, "{segments}: {report}");
        }
    }

    #[test]
    fn a_product_that_overflows_is_corrupt() {
        let curves = [curve("Parameter", "M", "0,3e38"), curve("Model", "EyeBlink", "0,2")];
        let error = super::parse(&file(RESTRICTED, &curves), "m", &mouth_ids(&["M"]), &[], &mut LoadReport::new());
        assert!(error.unwrap_err().to_string().contains("overflows"));
    }

    #[test]
    fn a_sum_that_overflows_is_corrupt() {
        for (a, b) in [("0,3e38", "0,3e38"), ("0,3e38", "0,0, 0,1,3e38"), ("0,0, 0,1,3e38", "0,0, 0,1,3e38")] {
            let curves = [curve("Parameter", "M", a), curve("Model", "LipSync", b)];
            let error = parse(&file(RESTRICTED, &curves), "m", &mouth_ids(&["M"]), &mut LoadReport::new());
            let error = error.unwrap_err().to_string();
            assert!(error.contains("overflows"), "{a} + {b}: {error}");
        }
    }
}
