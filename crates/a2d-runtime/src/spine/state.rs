//! Animation state: tracks, queueing and crossfading.
//!
//! Evaluation is delta-time based and independent of rendering frame rate
//! (spec §12): the same sequence of `dt` values always produces the same pose,
//! whatever wall-clock rate they arrive at. One exception: after a queued
//! takeover inside a running fade, the new fade starts from the last frame
//! shown, so the pose during it depends on when that frame was drawn.

use std::collections::VecDeque;

use a2d_core::ir::spine::{SpineIr, Timeline};

use crate::spine::apply::{apply_animation, collect_animation_events, FiredEvent, MixBlend};
use crate::spine::physics::PhysicsState;
use crate::spine::pose::SkeletonPose;

/// One animation playing on a track.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackEntry {
    /// Index into [`SpineIr::animations`].
    pub animation: usize,
    /// Seconds elapsed since the animation started, before looping is applied.
    pub time: f32,
    /// The previous frame's time, for event windows. Negative before the first
    /// evaluation, which is what suppresses events on the very first frame.
    pub last_time: f32,
    pub looping: bool,
    pub speed: f32,
    /// Seconds still to wait before this entry starts playing.
    pub delay: f32,
    /// Crossfade length when this entry replaces another.
    pub mix_duration: f32,
    /// For a queued entry: the takeover happens when the entry ahead of it
    /// reaches this time within its current pass. `None` is the end of the pass.
    pub handover_at: Option<f32>,
    /// The raw time up to which physics reset keys have fired; negative before
    /// any, so that a key at 0 counts.
    reset_from: f32,
    /// Whether the entry has been advanced yet. A backwards entry starts at the
    /// end of its animation, which is only known on its first step.
    started: bool,
}

impl TrackEntry {
    fn new(animation: usize) -> Self {
        TrackEntry {
            animation,
            time: 0.0,
            last_time: -1.0,
            looping: true,
            speed: 1.0,
            delay: 0.0,
            mix_duration: 0.0,
            handover_at: None,
            reset_from: -1.0,
            started: false,
        }
    }

    /// Playback position within one pass, honouring looping.
    pub fn animation_time(&self, duration: f32) -> f32 {
        if duration.is_nan() || duration <= 0.0 {
            return 0.0;
        }
        if !self.looping {
            return self.time.clamp(0.0, duration);
        }
        let t = self.time % duration;
        if t < 0.0 {
            t + duration
        } else {
            t
        }
    }

    /// Where a queued entry takes over from this one, given that this entry
    /// just moved from raw time `before` to `self.time`.
    ///
    /// Returns the raw time at which the current pass started (zero for a
    /// one-shot) and how much wall time (before the entry's own speed) lies past
    /// the takeover moment inside this step. The moment is `handover_at` into
    /// the pass when that is a forward-playing, in-range time the playhead
    /// crossed during the step, and otherwise the end of the pass. A
    /// `handover_at` the playhead is already beyond therefore waits for the end
    /// of the pass.
    ///
    /// The end of the pass is direction-aware: forwards it is `duration` (a
    /// one-shot finishing, a loop wrapping); backwards it is time 0, where a
    /// one-shot finishes and a loop wraps. A speed of zero never ends a pass, so
    /// nothing queued behind it takes over. A zero-length animation is held
    /// until `handover_at`; without one it hands over at once, carrying the
    /// whole step.
    ///
    /// If the takeover happens while the track is still crossfading out an
    /// older entry, the new crossfade fades out of the pose last shown, held
    /// still, as Cubism does (see `Track::begin_fade`).
    fn takeover(&self, before: f32, duration: f32, handover_at: Option<f32>) -> Option<(f32, f32)> {
        if duration.is_nan() || duration <= 0.0 {
            // Nothing to play out: hold it as long as asked, but never stall the queue.
            if self.speed.is_nan() || self.speed <= 0.0 {
                return Some((0.0, 0.0));
            }
            let from = handover_at.filter(|at| at.is_finite()).map_or(before, |at| at.max(before));
            return (self.time >= from).then_some((0.0, (self.time - from) / self.speed));
        }
        if self.speed.is_nan() || self.speed == 0.0 {
            return None;
        }
        let forward = self.speed > 0.0;
        let start = match (self.looping, forward) {
            (false, _) => 0.0,
            (true, true) => (before / duration).floor() * duration,
            // A backwards pass covers (start, start + duration].
            (true, false) => ((before / duration).ceil() - 1.0) * duration,
        };
        let (b, a) = (before - start, self.time - start);
        if let Some(at) = handover_at {
            if forward && at.is_finite() && at >= 0.0 && at < duration && b <= at && a >= at {
                return Some((start, (a - at) / self.speed));
            }
        }
        if forward {
            (a >= duration).then_some((start, (a - duration) / self.speed))
        } else {
            (a <= 0.0).then_some((start, a / self.speed))
        }
    }

    /// Whether a one-shot has played out, in the direction it plays.
    fn has_ended(&self, duration: f32) -> bool {
        if self.speed < 0.0 {
            self.time <= 0.0
        } else {
            self.time >= duration
        }
    }
}

/// Where the outgoing pose of a fade that interrupted an earlier fade comes
/// from. Without one, the outgoing side is `mixing_from` posed live.
#[derive(Debug, Clone)]
// One per track at most, and a box would allocate at every switch.
#[allow(clippy::large_enum_variant)]
enum Frozen {
    /// The pose the track's mix showed on the last applied frame, held still.
    Pose(SkeletonPose),
    /// The earlier fade had never been applied, so nothing but its outgoing
    /// entry was ever shown: that entry, still playing live.
    Entry(TrackEntry),
}

/// One animation track. Higher-numbered tracks compose over lower ones.
///
/// While the track crossfades, the outgoing and incoming animations are each
/// posed at full strength on their own copy of the pose beneath this track, and
/// the two copies are mixed by the fade weight (see [`AnimationState::apply`]).
/// Continuous values blend; attachments, draw order, inherit modes and IK flags are
/// discrete and take the incoming side from the first faded frame. A fade that starts
/// while another is running fades out of the pose last shown instead.
#[derive(Debug, Clone, Default)]
pub struct Track {
    current: Option<TrackEntry>,
    /// The entry being crossfaded out, if any.
    mixing_from: Option<TrackEntry>,
    mix_time: f32,
    mix_duration: f32,
    /// An entry that just left the track without a crossfade to carry it: its
    /// last event window, as (animation, previous time, time). Fired by the
    /// next [`AnimationState::apply`] so a large step cannot swallow events.
    final_window: Option<(usize, f32, f32)>,
    /// The same entry, for the reset keys of its last step.
    final_entry: Option<TrackEntry>,
    queue: VecDeque<TrackEntry>,
    /// Per-bone rotation turn chosen for the running fade (see
    /// `SkeletonPose::mix_from`). Only holds values while `mixing_from` is set,
    /// and every way a fade ends or starts (`end_fade`, `set_animation`,
    /// takeover) clears it, so each fade chooses its directions afresh.
    mix_dirs: Vec<f32>,
    /// What this track's fade fades out from, when it interrupted an earlier
    /// fade (see [`Track::begin_fade`]). `mixing_from` then only supplies the
    /// outgoing entry's events. Dropped with the fade.
    frozen: Option<Frozen>,
    /// The pose after this track's mix on the last applied frame, before
    /// constraints ran: what a fade that interrupts this one fades out from.
    /// Only kept while the track is fading.
    shown: Option<SkeletonPose>,
}

impl Track {
    pub fn current(&self) -> Option<&TrackEntry> {
        self.current.as_ref()
    }

    pub fn is_empty(&self) -> bool {
        self.current.is_none() && self.queue.is_empty()
    }

    /// Drops the fade in flight, if any, and the per-fade state with it.
    fn end_fade(&mut self) {
        self.mixing_from = None;
        self.mix_time = 0.0;
        self.mix_duration = 0.0;
        self.mix_dirs.clear();
        self.frozen = None;
        self.shown = None;
    }

    /// Starts a fade out of `outgoing`, which is the entry that was playing.
    ///
    /// If an earlier fade is still running, the new one does not fade out of
    /// `outgoing` but out of the pose last shown, held still; the earlier
    /// fade's own outgoing entry is dropped. If that fade was never applied
    /// there is no such pose, and the new fade fades out of what the earlier
    /// one was fading out of, still playing. `outgoing` stays in `mixing_from`
    /// either way, for its events. The caller sets the fade's clock.
    fn begin_fade(&mut self, outgoing: TrackEntry) {
        let running = self.mixing_from.is_some() && self.mix_alpha() < 1.0;
        let frozen = if !running {
            None
        } else if let Some(shown) = self.shown.take() {
            Some(Frozen::Pose(shown))
        } else if self.frozen.is_some() {
            self.frozen.take()
        } else {
            self.mixing_from.take().map(Frozen::Entry)
        };
        self.frozen = frozen;
        self.shown = None;
        self.mixing_from = Some(outgoing);
        self.mix_dirs.clear();
    }

    /// Crossfade progress in `0..=1`. Reaches 1 when no mix is in flight.
    fn mix_alpha(&self) -> f32 {
        if self.mixing_from.is_none() || self.mix_duration <= 0.0 {
            1.0
        } else {
            (self.mix_time / self.mix_duration).clamp(0.0, 1.0)
        }
    }
}

/// What one track contributes to a frame: which animation to sample, at what
/// time, and at what crossfade weight.
///
/// Collected before the pose is touched, so `self.tracks` is not borrowed while
/// the pose is being mutated.
struct TrackPlan {
    /// Animation index, playback time, and previous time.
    current: Option<(usize, f32, f32)>,
    /// The animation being crossfaded out, in the same shape.
    from: Option<(usize, f32, f32)>,
    mix_alpha: f32,
    /// Index into `AnimationState::tracks`.
    track: usize,
}

/// The playing state of one skeleton.
#[derive(Debug, Clone, Default)]
pub struct AnimationState {
    tracks: Vec<Track>,
    pub paused: bool,
    /// Global playback rate, multiplied with each entry's own speed.
    pub time_scale: f32,
    /// Events fired by the most recent [`AnimationState::update`].
    pub events: Vec<FiredEvent>,
}

impl AnimationState {
    pub fn new() -> Self {
        AnimationState { tracks: Vec::new(), paused: false, time_scale: 1.0, events: Vec::new() }
    }

    pub fn track(&self, index: usize) -> Option<&Track> {
        self.tracks.get(index)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Whether every track shows an animation without length, or none, and no
    /// crossfade runs: the pose stays until another entry, or a delayed one, starts.
    pub fn is_still(&self, ir: &SpineIr) -> bool {
        // Physics goes on swinging whatever plays.
        ir.physics_constraints.is_empty()
            && self.tracks.iter().all(|track| {
                let playing = track.current.as_ref().and_then(|e| ir.animations.get(e.animation));
                track.mixing_from.is_none() && playing.is_none_or(|a| a.duration <= 0.0)
            })
    }

    fn track_mut(&mut self, index: usize) -> &mut Track {
        if index >= self.tracks.len() {
            self.tracks.resize_with(index + 1, Track::default);
        }
        &mut self.tracks[index]
    }

    /// Starts `animation` on `track`, replacing whatever is there.
    ///
    /// A non-zero `mix_duration` crossfades from the outgoing animation.
    pub fn set_animation(
        &mut self,
        track: usize,
        animation: usize,
        looping: bool,
        speed: f32,
        delay: f32,
        mix_duration: f32,
    ) {
        let entry = TrackEntry { looping, speed, delay, mix_duration, ..TrackEntry::new(animation) };
        let t = self.track_mut(track);
        t.queue.clear();
        if mix_duration > 0.0 {
            if let Some(outgoing) = t.current.take() {
                t.begin_fade(outgoing);
                t.mix_time = 0.0;
                t.mix_duration = mix_duration;
            }
        } else {
            t.end_fade();
        }
        t.current = Some(entry);
    }

    /// Appends `animation` after whatever is already queued on `track`.
    pub fn add_animation(
        &mut self,
        track: usize,
        animation: usize,
        looping: bool,
        speed: f32,
        delay: f32,
        mix_duration: f32,
    ) {
        self.add_animation_at(track, animation, looping, speed, delay, mix_duration, None);
    }

    /// [`AnimationState::add_animation`] with a handover time: the entry takes
    /// over when the entry ahead of it reaches `handover_at` seconds into its
    /// current pass, instead of at the end of that pass.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_animation_at(
        &mut self,
        track: usize,
        animation: usize,
        looping: bool,
        speed: f32,
        delay: f32,
        mix_duration: f32,
        handover_at: Option<f32>,
    ) {
        let entry = TrackEntry { looping, speed, delay, mix_duration, handover_at, ..TrackEntry::new(animation) };
        let t = self.track_mut(track);
        if t.current.is_none() {
            t.current = Some(entry);
        } else {
            t.queue.push_back(entry);
        }
    }

    /// Clears a track immediately.
    pub fn clear_track(&mut self, track: usize) {
        if let Some(t) = self.tracks.get_mut(track) {
            *t = Track::default();
        }
    }

    pub fn clear_all(&mut self) {
        for t in &mut self.tracks {
            *t = Track::default();
        }
    }

    /// Stops every entry playing `animation`, on any track.
    pub fn stop_animation(&mut self, animation: usize) {
        for t in &mut self.tracks {
            if t.current.as_ref().is_some_and(|e| e.animation == animation) {
                t.current = t.queue.pop_front();
                t.end_fade();
            }
            let fading_out = |e: &TrackEntry| e.animation == animation;
            if t.mixing_from.as_ref().is_some_and(fading_out)
                || matches!(&t.frozen, Some(Frozen::Entry(e)) if fading_out(e))
            {
                t.end_fade();
            }
            t.queue.retain(|e| e.animation != animation);
        }
    }

    /// Sets a track's playback time directly.
    ///
    /// Unlike [`AnimationState::update`] this performs no completion handling,
    /// so scrubbing a non-looping animation to exactly its duration poses the
    /// final frame instead of ending the track. Events are suppressed, because
    /// a scrub is not playback.
    pub fn seek(&mut self, track: usize, time: f32) {
        let Some(t) = self.tracks.get_mut(track) else { return };
        if let Some(entry) = &mut t.current {
            entry.time = time;
            entry.started = true;
            entry.last_time = -1.0;
            entry.delay = 0.0;
        }
        t.end_fade();
    }

    pub fn is_playing(&self, animation: usize) -> bool {
        self.tracks.iter().any(|t| t.current.as_ref().is_some_and(|e| e.animation == animation))
    }

    /// Advances every track by `dt` seconds.
    pub fn update(&mut self, ir: &SpineIr, dt: f32) {
        if self.paused || dt == 0.0 {
            return;
        }
        let scale = self.time_scale;
        for track in &mut self.tracks {
            // Advance the outgoing side of a crossfade so it keeps animating
            // while it fades, rather than freezing on its last frame.
            if let Some(from) = &mut track.mixing_from {
                advance(from, ir, dt * scale);
            }
            if let Some(Frozen::Entry(held)) = &mut track.frozen {
                advance(held, ir, dt * scale);
            }
            if track.mixing_from.is_some() {
                track.mix_time += dt * scale;
                if track.mix_duration <= 0.0 || track.mix_time >= track.mix_duration {
                    track.end_fade();
                }
            }

            let Some(entry) = &mut track.current else { continue };
            let duration = ir.animations.get(entry.animation).map_or(0.0, |a| a.duration);
            let before;
            if entry.delay > 0.0 {
                entry.delay -= dt * scale;
                if entry.delay > 0.0 {
                    continue;
                }
                // Roll the leftover time into playback so a delay never costs a
                // fraction of a frame.
                let leftover = -entry.delay;
                entry.delay = 0.0;
                begin(entry, duration);
                before = entry.time;
                advance(entry, ir, leftover);
            } else {
                begin(entry, duration);
                before = entry.time;
                advance(entry, ir, dt * scale);
            }

            let Some(next_at) = track.queue.front().map(|n| n.handover_at) else {
                if !entry.looping && entry.has_ended(duration) {
                    track.final_window =
                        Some((entry.animation, entry.last_time_in(duration), entry.animation_time(duration)));
                    track.final_entry = Some(entry.clone());
                    // A fade out of an older entry has nothing left to fade into.
                    // Its own last window is not fired, as before.
                    track.current = None;
                    track.end_fade();
                }
                continue;
            };
            let Some((start, over)) = entry.takeover(before, duration, next_at) else { continue };
            let Some(mut next) = track.queue.pop_front() else { continue };

            // The outgoing entry plays on, without looping, so the crossfade runs
            // under the rest of its pass and a looping entry holds its last frame
            // rather than snapping back to its first. Its event window ends at
            // the end of the step, so nothing it crossed is lost.
            let mut outgoing = entry.clone();
            outgoing.looping = false;
            outgoing.time -= start;
            outgoing.last_time = before - start;
            outgoing.reset_from -= start;

            // Time past the takeover moment belongs to the incoming entry, and to
            // its crossfade, so the result does not depend on where step
            // boundaries fell. A delay on the incoming entry absorbs it first.
            let over = over.max(0.0);
            let mut carried = over;
            if next.delay > 0.0 {
                let remaining = next.delay - carried;
                carried = (-remaining).max(0.0);
                next.delay = remaining.max(0.0);
            }
            if next.delay <= 0.0 {
                // A backwards entry starts at the end of its animation, so the
                // carried span is measured from there, not from 0.
                let next_duration = ir.animations.get(next.animation).map_or(0.0, |a| a.duration);
                begin(&mut next, next_duration);
                if carried > 0.0 {
                    let start_time = next.time;
                    next.time = start_time + carried * next.speed;
                    // Events inside the carried span fire; `-1` would suppress
                    // them. Backwards the window is empty, as in `advance`.
                    next.last_time = if next.speed < 0.0 { start_time } else { 0.0 };
                }
            }
            // A takeover during a running crossfade fades out of the pose last
            // shown (see `Track::begin_fade`). The outgoing entry stays in
            // `mixing_from` even when the overshoot already covers the whole fade
            // (or the mix is zero), so its last event window fires on this
            // frame; `update` clears it on the next step, and a full-weight mix
            // shows only the incoming pose. The held pose is the last frame
            // shown, so the pose during the new fade depends on when that frame
            // was drawn, unlike everything else here.
            track.begin_fade(outgoing);
            track.mix_time = over;
            track.mix_duration = next.mix_duration;
            track.current = Some(next);
        }
    }

    /// Rebuilds the pose from the setup pose plus every active track, with
    /// physics at rest. Reset keys it passes stay due for the next `play`.
    pub fn apply(&mut self, pose: &mut SkeletonPose) {
        self.rebuild(pose);
        pose.update_world_transforms();
    }

    /// [`AnimationState::apply`] for playback: fires the reset keys crossed
    /// since the last call and advances the simulations by `dt` real seconds.
    pub(crate) fn play(&mut self, pose: &mut SkeletonPose, physics: &mut [PhysicsState], dt: f32) {
        let ir = pose.ir().clone();
        let scanned = if physics.is_empty() { 0 } else { self.tracks.len() };
        for track in &mut self.tracks[..scanned] {
            if let Some(mut entry) = track.final_entry.take() {
                fire_resets(&mut entry, &ir, physics);
            }
            let started = track.current.as_mut().filter(|e| e.delay <= 0.0);
            for entry in track.mixing_from.iter_mut().chain(started) {
                fire_resets(entry, &ir, physics);
            }
        }
        self.rebuild(pose);
        pose.update_world_transforms_with(Some((physics, dt)));
    }

    /// Everything of [`AnimationState::apply`] before the world transforms.
    fn rebuild(&mut self, pose: &mut SkeletonPose) {
        self.events.clear();
        pose.reset_to_setup();

        let ir = pose.ir().clone();
        for track in &mut self.tracks {
            if let Some((animation, last_time, time)) = track.final_window.take() {
                if let Some(a) = ir.animations.get(animation) {
                    collect_animation_events(pose, a, last_time, time, &mut self.events);
                }
            }
        }
        let mut first = true;
        // Collected first so `pose` is not borrowed while tracks are read.
        let plan: Vec<TrackPlan> = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(index, track)| {
                let entry = track.current.as_ref()?;
                if entry.delay > 0.0 {
                    return None;
                }
                let duration = ir.animations.get(entry.animation)?.duration;
                let from = track.mixing_from.as_ref().and_then(|f| {
                    let d = ir.animations.get(f.animation)?.duration;
                    Some((f.animation, f.animation_time(d), f.last_time_in(d)))
                });
                Some(TrackPlan {
                    current: Some((entry.animation, entry.animation_time(duration), entry.last_time_in(duration))),
                    from,
                    mix_alpha: track.mix_alpha(),
                    track: index,
                })
            })
            .collect();

        for TrackPlan { current, from, mix_alpha, track } in plan {
            let blend = if first { MixBlend::Setup } else { MixBlend::Replace };
            first = false;

            // An outgoing entry whose fade is already complete (a takeover whose
            // overshoot covered the whole mix) contributes only its last events.
            let faded = from.is_some() && mix_alpha < 1.0;
            if !faded {
                let t = &mut self.tracks[track];
                t.mix_dirs.clear();
                t.frozen = None;
                t.shown = None;
                if let Some((animation, time, last_time)) = from {
                    if let Some(a) = ir.animations.get(animation) {
                        collect_animation_events(pose, a, last_time, time, &mut self.events);
                    }
                }
                if let Some((animation, time, last_time)) = current {
                    if let Some(a) = ir.animations.get(animation) {
                        apply_animation(pose, a, last_time, time, 1.0, blend, &mut self.events);
                    }
                }
                continue;
            }

            // Fading: pose each side alone at full strength on its own copy of
            // what lower tracks left, then mix the copies by the fade weight.
            // Attachments, draw order, inherit modes and IK flags do not interpolate: they take
            // the incoming side from the first faded frame, so the outgoing
            // side's switches never show. Events are not mixed either: both
            // sides fire their own, outgoing first (but see `final_window`).
            // The copies are never world-updated, so nothing they could report
            // is lost or repeated. A fade that interrupted another fades out of
            // a held pose instead of a live outgoing animation; the interrupted
            // entry still fires its events.
            let frozen = self.tracks[track].frozen.take();
            let live;
            let outgoing: &SkeletonPose = match &frozen {
                Some(Frozen::Pose(held_pose)) => {
                    fire_events(pose, &ir, from, &mut self.events);
                    held_pose
                }
                Some(Frozen::Entry(held)) => {
                    let mut copy = pose.clone();
                    if let Some(a) = ir.animations.get(held.animation) {
                        let time = held.animation_time(a.duration);
                        apply_animation(&mut copy, a, -1.0, time, 1.0, blend, &mut self.events);
                    }
                    fire_events(pose, &ir, from, &mut self.events);
                    live = copy;
                    &live
                }
                None => {
                    let mut copy = pose.clone();
                    if let Some((animation, time, last_time)) = from {
                        if let Some(a) = ir.animations.get(animation) {
                            apply_animation(&mut copy, a, last_time, time, 1.0, blend, &mut self.events);
                        }
                    }
                    live = copy;
                    &live
                }
            };
            let mut incoming = pose.clone();
            if let Some((animation, time, last_time)) = current {
                if let Some(a) = ir.animations.get(animation) {
                    apply_animation(&mut incoming, a, last_time, time, 1.0, blend, &mut self.events);
                }
            }
            pose.mix_from(outgoing, &incoming, mix_alpha, &mut self.tracks[track].mix_dirs);
            let t = &mut self.tracks[track];
            t.frozen = frozen;
            t.shown = Some(pose.clone());
        }
    }
}

/// Resets the simulations named by the reset keys `entry` crossed since the
/// last call, in any pass of a loop. Like events, a backwards entry fires none.
fn fire_resets(entry: &mut TrackEntry, ir: &SpineIr, physics: &mut [PhysicsState]) {
    let (from, to) = (entry.reset_from, entry.time);
    entry.reset_from = to;
    if entry.speed < 0.0 {
        return;
    }
    let Some(animation) = ir.animations.get(entry.animation) else { return };
    let duration = animation.duration;
    for timeline in &animation.timelines {
        let Timeline::PhysicsReset { constraint, times } = timeline else { continue };
        // Counted in passes, and in f64: in f32 the division reaches the next
        // whole pass a frame before the pose does once a loop has run for long.
        let crossed = times.iter().any(|&key| {
            let passes = |t: f32| {
                if entry.looping && duration > 0.0 {
                    ((f64::from(t) - f64::from(key)) / f64::from(duration)).floor().max(-1.0)
                } else if t >= key {
                    0.0
                } else {
                    -1.0
                }
            };
            passes(to) > passes(from)
        });
        if !crossed {
            continue;
        }
        match constraint {
            Some(id) => {
                if let Some(state) = physics.get_mut(id.index()) {
                    *state = PhysicsState::default();
                }
            }
            None => physics.fill(PhysicsState::default()),
        }
    }
}

/// Fires only the events of an outgoing entry's last window.
fn fire_events(pose: &SkeletonPose, ir: &SpineIr, from: Option<(usize, f32, f32)>, events: &mut Vec<FiredEvent>) {
    if let Some((animation, time, last_time)) = from {
        if let Some(a) = ir.animations.get(animation) {
            collect_animation_events(pose, a, last_time, time, events);
        }
    }
}

impl TrackEntry {
    /// Previous evaluation time mapped into the animation's own span.
    fn last_time_in(&self, duration: f32) -> f32 {
        if self.last_time < 0.0 {
            return -1.0;
        }
        if duration <= 0.0 || !self.looping {
            return self.last_time;
        }
        if self.speed < 0.0 {
            // Event windows only run forwards: a backwards entry fires nothing,
            // so the window is empty rather than wrapped into a bogus span.
            return self.animation_time(duration);
        }
        let t = self.last_time % duration;
        if t < 0.0 {
            t + duration
        } else {
            t
        }
    }
}

/// Places a backwards entry at the end of its animation on its first step.
fn begin(entry: &mut TrackEntry, duration: f32) {
    if !entry.started {
        entry.started = true;
        if entry.speed < 0.0 && !duration.is_nan() {
            entry.time = duration;
        }
    }
}

fn advance(entry: &mut TrackEntry, ir: &SpineIr, dt: f32) {
    let duration = ir.animations.get(entry.animation).map_or(0.0, |a| a.duration);
    entry.last_time = entry.time;
    entry.time += dt * entry.speed;
    if entry.looping && duration > 0.0 && entry.time >= duration {
        // Keep `last_time` comparable with `time` after a wrap so the event
        // window does not span the loop point twice.
        entry.last_time -= duration * (entry.time / duration).floor();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::ir::ids::BoneId;
    use a2d_core::ir::spine::{Animation, Bone, ScalarKey, Timeline};
    use a2d_core::Interpolation;
    use std::sync::Arc;

    fn ir_with(animations: Vec<Animation>) -> Arc<SpineIr> {
        let mut ir = SpineIr { bones: vec![Bone::new("root", None)], animations, ..Default::default() };
        ir.rebuild_derived();
        Arc::new(ir)
    }

    fn rotate_anim(name: &str, duration: f32, to: f32) -> Animation {
        Animation {
            name: name.into(),
            duration,
            timelines: vec![Timeline::BoneRotate {
                bone: BoneId(0),
                keys: vec![
                    ScalarKey { time: 0.0, value: 0.0, interp: Interpolation::Linear },
                    ScalarKey { time: duration, value: to, interp: Interpolation::Linear },
                ],
            }],
        }
    }

    /// Index of an animation after the IR's name sort.
    fn index_of(ir: &SpineIr, name: &str) -> usize {
        ir.animations.iter().position(|a| a.name == name).expect("animation should exist")
    }

    #[test]
    fn a_reset_key_fires_on_the_frame_the_pose_passes_it_even_after_a_day() {
        let duration = 0.466_7;
        for (start, key) in [(0.0, 0.0), (0.0, 0.1), (0.0, duration), (80_000.0, 0.0), (80_000.0, 0.1)] {
            let ir = ir_with(vec![Animation {
                duration,
                timelines: vec![Timeline::PhysicsReset { constraint: None, times: vec![key] }],
                ..Animation::new("idle")
            }]);
            let mut entry = TrackEntry::new(0);
            entry.looping = true;
            (entry.time, entry.reset_from) = (start, start);
            let mut physics = [PhysicsState::default()];
            let mut fired = 0;
            for i in 0..216_000u32 {
                let before = entry.animation_time(duration);
                // Up to 5% either side of a frame.
                entry.time += (1.0 / 60.0) * (1.0 + 0.1 * ((i * 7919 % 101) as f32 / 101.0 - 0.5));
                let now = entry.animation_time(duration);
                // The pose wraps exactly, so it says when the key is passed.
                let wrapped = now < before;
                let passed =
                    if key == 0.0 || key == duration { wrapped } else { (wrapped || before < key) && now >= key };
                physics[0] = PhysicsState::dirty();
                fire_resets(&mut entry, &ir, &mut physics);
                let reset = physics[0] == PhysicsState::default();
                assert_eq!(reset, passed, "start {start}, key {key}, step {i}: {before} to {now}");
                fired += u32::from(reset);
            }
            assert!(fired > 7000, "{fired}");
        }
    }

    #[test]
    fn a_looping_animation_wraps_its_time() {
        let ir = ir_with(vec![rotate_anim("idle", 1.0, 90.0)]);
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
        for _ in 0..15 {
            state.update(&ir, 0.1);
        }
        let entry = state.track(0).unwrap().current().unwrap();
        assert!((entry.animation_time(1.0) - 0.5).abs() < 1e-4, "got {}", entry.animation_time(1.0));
    }

    #[test]
    fn a_one_shot_animation_clears_its_track_when_it_ends() {
        let ir = ir_with(vec![rotate_anim("hit", 0.5, 90.0)]);
        let mut state = AnimationState::new();
        state.set_animation(0, 0, false, 1.0, 0.0, 0.0);
        for _ in 0..4 {
            state.update(&ir, 0.1);
        }
        assert!(state.track(0).unwrap().current().is_some());
        state.update(&ir, 0.2);
        assert!(state.track(0).unwrap().current().is_none());
    }

    #[test]
    fn a_queued_animation_starts_when_the_previous_one_finishes() {
        let ir = ir_with(vec![rotate_anim("a", 0.5, 90.0), rotate_anim("b", 1.0, 45.0)]);
        let (a, b) = (index_of(&ir, "a"), index_of(&ir, "b"));
        let mut state = AnimationState::new();
        state.set_animation(0, a, false, 1.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.0);
        for _ in 0..6 {
            state.update(&ir, 0.1);
        }
        assert_eq!(state.track(0).unwrap().current().unwrap().animation, b);
    }

    #[test]
    fn a_once_entry_hands_back_to_a_queued_loop_with_a_crossfade() {
        let ir = ir_with(vec![rotate_anim("stand", 1.0, 10.0), rotate_anim("fidget", 0.5, 90.0)]);
        let (stand, fidget) = (index_of(&ir, "stand"), index_of(&ir, "fidget"));
        let mut state = AnimationState::new();
        state.set_animation(0, stand, true, 1.0, 0.0, 0.0);
        state.set_animation(0, fidget, false, 1.0, 0.0, 0.3);
        state.add_animation(0, stand, true, 1.0, 0.0, 0.3);
        for _ in 0..6 {
            state.update(&ir, 0.1);
        }
        let track = state.track(0).unwrap();
        assert_eq!(track.current().unwrap().animation, stand);
        let from = track.mixing_from.as_ref().expect("the variation is crossfading out");
        assert_eq!(from.animation, fidget);
        assert!((from.animation_time(0.5) - 0.5).abs() < 1e-5, "held at its end");

        let mut pose = SkeletonPose::new(ir.clone());
        state.apply(&mut pose);
        let rotation = pose.bones[0].local.rotation;
        assert!(rotation > 0.0 && rotation < 90.0, "blended between the two poses, got {rotation}");

        for _ in 0..3 {
            state.update(&ir, 0.1);
        }
        assert!(state.track(0).unwrap().mixing_from.is_none());
    }

    #[test]
    fn a_length_that_is_no_number_does_not_panic() {
        let mut broken = rotate_anim("a", 1.0, 90.0);
        broken.duration = f32::NAN;
        let ir = ir_with(vec![broken, rotate_anim("b", 1.0, 45.0)]);
        let mut pose = SkeletonPose::new(ir.clone());
        for looping in [false, true] {
            let mut state = AnimationState::new();
            state.set_animation(0, index_of(&ir, "a"), looping, 1.0, 0.0, 0.0);
            state.add_animation(0, index_of(&ir, "b"), true, 1.0, 0.0, 0.1);
            state.update(&ir, 0.1);
            state.apply(&mut pose);
        }
    }

    #[test]
    fn playback_speed_scales_time() {
        let ir = ir_with(vec![rotate_anim("idle", 10.0, 90.0)]);
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 2.0, 0.0, 0.0);
        state.update(&ir, 1.0);
        assert!((state.track(0).unwrap().current().unwrap().time - 2.0).abs() < 1e-5);
    }

    #[test]
    fn the_global_time_scale_multiplies_entry_speed() {
        let ir = ir_with(vec![rotate_anim("idle", 10.0, 90.0)]);
        let mut state = AnimationState::new();
        state.time_scale = 0.5;
        state.set_animation(0, 0, true, 2.0, 0.0, 0.0);
        state.update(&ir, 1.0);
        assert!((state.track(0).unwrap().current().unwrap().time - 1.0).abs() < 1e-5);
    }

    #[test]
    fn pausing_freezes_time() {
        let ir = ir_with(vec![rotate_anim("idle", 10.0, 90.0)]);
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
        state.update(&ir, 1.0);
        state.paused = true;
        state.update(&ir, 5.0);
        assert!((state.track(0).unwrap().current().unwrap().time - 1.0).abs() < 1e-5);
    }

    #[test]
    fn a_delayed_entry_waits_then_rolls_the_leftover_into_playback() {
        let ir = ir_with(vec![rotate_anim("idle", 10.0, 90.0)]);
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 1.0, 0.5, 0.0);
        state.update(&ir, 0.2);
        assert_eq!(state.track(0).unwrap().current().unwrap().time, 0.0);
        state.update(&ir, 0.5);
        // 0.7 elapsed, 0.5 of it delay, so 0.2 of playback.
        assert!((state.track(0).unwrap().current().unwrap().time - 0.2).abs() < 1e-5);
    }

    #[test]
    fn stopping_an_animation_promotes_the_queue() {
        let ir = ir_with(vec![rotate_anim("a", 1.0, 90.0), rotate_anim("b", 1.0, 45.0)]);
        let (a, b) = (index_of(&ir, "a"), index_of(&ir, "b"));
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.0);
        assert!(state.is_playing(a));
        state.stop_animation(a);
        assert_eq!(state.track(0).unwrap().current().unwrap().animation, b);
        assert!(!state.is_playing(a));
    }

    #[test]
    fn stopping_an_animation_that_is_not_playing_is_a_no_op() {
        let ir = ir_with(vec![rotate_anim("a", 1.0, 90.0)]);
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
        state.stop_animation(99);
        assert!(state.is_playing(0));
        // And playback continues undisturbed.
        state.update(&ir, 0.25);
        assert!(state.is_playing(0));
    }

    #[test]
    fn tracks_compose_with_higher_tracks_winning() {
        let ir = ir_with(vec![rotate_anim("a", 2.0, 90.0), rotate_anim("b", 2.0, 45.0)]);
        let (a, b) = (index_of(&ir, "a"), index_of(&ir, "b"));
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.set_animation(1, b, true, 1.0, 0.0, 0.0);
        // Half way through a 2s pass, so neither animation is at a loop wrap.
        state.update(&ir, 1.0);
        state.apply(&mut pose);
        // Track 1 replaces track 0 outright at full alpha: 45/2, not 90/2.
        assert!((pose.bones[0].local.rotation - 22.5).abs() < 1e-3, "got {}", pose.bones[0].local.rotation);
    }

    #[test]
    fn a_looping_animation_wraps_to_zero_at_exactly_its_duration() {
        let ir = ir_with(vec![rotate_anim("idle", 1.0, 90.0)]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
        state.update(&ir, 1.0);
        state.apply(&mut pose);
        assert_eq!(pose.bones[0].local.rotation, 0.0, "one full pass returns to the first frame");
    }

    #[test]
    fn a_crossfade_blends_from_one_animation_to_the_other() {
        // `a` ramps 0 -> 100 over 2s; `b` holds 0 throughout.
        let ir = ir_with(vec![rotate_anim("a", 2.0, 100.0), rotate_anim("b", 2.0, 0.0)]);
        let (a, b) = (index_of(&ir, "a"), index_of(&ir, "b"));
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();

        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.update(&ir, 1.0);
        state.apply(&mut pose);
        let before = pose.bones[0].local.rotation;
        assert!((before - 50.0).abs() < 1e-3, "got {before}");

        // Start `b` with a 1s crossfade, then step half way through it.
        state.set_animation(0, b, true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        let during = pose.bones[0].local.rotation;
        assert!(during > 1.0 && during < 74.0, "expected a blended value, got {during}");
    }

    #[test]
    fn a_crossfade_completes_and_releases_the_outgoing_entry() {
        let ir = ir_with(vec![rotate_anim("a", 1.0, 100.0), rotate_anim("b", 1.0, 0.0)]);
        let (a, b) = (index_of(&ir, "a"), index_of(&ir, "b"));
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.set_animation(0, b, true, 1.0, 0.0, 0.5);
        state.update(&ir, 0.6);
        assert!(state.track(0).unwrap().mixing_from.is_none());
        assert_eq!(state.track(0).unwrap().current().unwrap().animation, b);
    }

    #[test]
    fn evaluation_is_deterministic_for_the_same_delta_sequence() {
        let ir = ir_with(vec![rotate_anim("idle", 1.0, 90.0)]);
        let run = |steps: &[f32]| {
            let mut pose = SkeletonPose::new(ir.clone());
            let mut state = AnimationState::new();
            state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
            for dt in steps {
                state.update(&ir, *dt);
            }
            state.apply(&mut pose);
            pose.bones[0].local.rotation
        };
        let steps = [0.016, 0.033, 0.007, 0.5, 0.12];
        assert_eq!(run(&steps), run(&steps));
    }

    #[test]
    fn different_step_sizes_reaching_the_same_total_agree() {
        let ir = ir_with(vec![rotate_anim("idle", 4.0, 90.0)]);
        let run = |steps: &[f32]| {
            let mut pose = SkeletonPose::new(ir.clone());
            let mut state = AnimationState::new();
            state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
            for dt in steps {
                state.update(&ir, *dt);
            }
            state.apply(&mut pose);
            pose.bones[0].local.rotation
        };
        let coarse = run(&[1.0, 1.0]);
        let fine = run(&[0.25; 8]);
        assert!((coarse - fine).abs() < 1e-3, "{coarse} vs {fine}");
    }

    #[test]
    fn clearing_a_track_empties_it() {
        let ir = ir_with(vec![rotate_anim("a", 1.0, 90.0)]);
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
        state.clear_track(0);
        state.update(&ir, 1.0);
        assert!(state.track(0).unwrap().is_empty());
        state.update(&ir, 1.0);
        assert!(state.track(0).unwrap().current().is_none());
    }

    #[test]
    fn seeking_poses_the_final_frame_of_a_non_looping_animation() {
        let ir = ir_with(vec![rotate_anim("hit", 1.0, 90.0)]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, 0, false, 1.0, 0.0, 0.0);
        state.seek(0, 1.0);
        state.apply(&mut pose);
        // `update` would have retired the track here; `seek` must not.
        assert!(state.track(0).unwrap().current().is_some());
        assert!((pose.bones[0].local.rotation - 90.0).abs() < 1e-3, "got {}", pose.bones[0].local.rotation);
    }

    #[test]
    fn seeking_fires_no_events() {
        let ir = ir_with(vec![rotate_anim("idle", 1.0, 90.0)]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
        state.seek(0, 0.5);
        state.apply(&mut pose);
        assert!(state.events.is_empty());
    }

    #[test]
    fn a_zero_duration_animation_does_not_divide_by_zero() {
        let ir = ir_with(vec![Animation::new("empty")]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, 0, true, 1.0, 0.0, 0.0);
        state.update(&ir, 1.0);
        state.apply(&mut pose);
        assert!(pose.bones[0].local.rotation.is_finite());
    }

    // ---- takeover at a loop wrap and at a handover time ----

    /// `a` (1s) and `b` (1s) with distinct slopes so the playing one is evident.
    fn two() -> (Arc<SpineIr>, usize, usize) {
        let ir = ir_with(vec![rotate_anim("a", 1.0, 90.0), rotate_anim("b", 1.0, 45.0)]);
        let (a, b) = (index_of(&ir, "a"), index_of(&ir, "b"));
        (ir, a, b)
    }

    fn playing(state: &AnimationState) -> Option<usize> {
        state.track(0).and_then(|t| t.current()).map(|e| e.animation)
    }

    #[test]
    fn a_queued_entry_takes_over_a_looping_one_at_its_wrap() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.0);
        for _ in 0..3 {
            state.update(&ir, 0.25);
        }
        assert_eq!(playing(&state), Some(a), "0.75 s in, not yet");
        state.update(&ir, 0.25);
        assert_eq!(playing(&state), Some(b), "the wrap is the takeover");
        for _ in 0..20 {
            state.update(&ir, 0.25);
        }
        assert_eq!(playing(&state), Some(b), "and it does not take over again");
    }

    #[test]
    fn a_looping_entry_with_nothing_queued_keeps_looping() {
        let (ir, a, _) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        for _ in 0..10 {
            state.update(&ir, 0.3);
        }
        assert_eq!(playing(&state), Some(a));
    }

    #[test]
    fn the_overshoot_at_a_wrap_reaches_the_incoming_entry_and_its_fade() {
        let (ir, a, b) = two();
        let run = |steps: &[f32]| {
            let mut state = AnimationState::new();
            state.set_animation(0, a, true, 1.0, 0.0, 0.0);
            state.add_animation(0, b, true, 1.0, 0.0, 0.5);
            for dt in steps {
                state.update(&ir, *dt);
            }
            let t = state.track(0).unwrap();
            (t.current().unwrap().time, t.mix_time)
        };
        let (big_time, big_mix) = run(&[1.25]);
        assert!((big_time - 0.25).abs() < 1e-5 && (big_mix - 0.25).abs() < 1e-5, "{big_time} {big_mix}");
        let (small_time, small_mix) = run(&[0.25; 5]);
        assert!((small_time - big_time).abs() < 1e-5 && (small_mix - big_mix).abs() < 1e-5);
    }

    #[test]
    fn a_looping_outgoing_entry_holds_its_last_frame_under_the_fade() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.5);
        state.update(&ir, 1.1);
        let from = state.track(0).unwrap().mixing_from.as_ref().expect("fading out");
        assert_eq!(from.animation, a);
        assert!((from.animation_time(1.0) - 1.0).abs() < 1e-5, "held at its end, got {}", from.animation_time(1.0));
    }

    #[test]
    fn a_handover_time_starts_the_takeover_exactly_there() {
        let (ir, a, b) = two();
        let run = |steps: &[f32]| {
            let mut state = AnimationState::new();
            state.set_animation(0, a, false, 1.0, 0.0, 0.0);
            state.add_animation_at(0, b, true, 1.0, 0.0, 0.5, Some(0.5));
            for dt in steps {
                state.update(&ir, *dt);
            }
            state
        };
        assert_eq!(playing(&run(&[0.25])), Some(a), "before");
        let at = run(&[0.5]);
        assert_eq!(playing(&at), Some(b), "exactly at");
        assert_eq!(at.track(0).unwrap().current().unwrap().time, 0.0);
        let after = run(&[0.75]);
        assert_eq!(playing(&after), Some(b), "after");
        assert!((after.track(0).unwrap().current().unwrap().time - 0.25).abs() < 1e-5, "overshoot carried");
        assert!((after.track(0).unwrap().mix_time - 0.25).abs() < 1e-5);
        let small = run(&[0.25; 3]);
        assert!((small.track(0).unwrap().current().unwrap().time - 0.25).abs() < 1e-5);
        // The outgoing entry plays on under the fade, past the handover time.
        let from = after.track(0).unwrap().mixing_from.as_ref().unwrap();
        assert!((from.animation_time(1.0) - 0.75).abs() < 1e-5);
    }

    #[test]
    fn a_handover_time_works_behind_a_looping_entry_in_its_current_pass() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.add_animation_at(0, b, true, 1.0, 0.0, 0.0, Some(0.5));
        state.update(&ir, 0.4);
        assert_eq!(playing(&state), Some(a));
        state.update(&ir, 0.2);
        assert_eq!(playing(&state), Some(b));
    }

    #[test]
    fn a_handover_time_already_passed_waits_for_the_end_of_the_pass() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.update(&ir, 0.75);
        state.add_animation_at(0, b, true, 1.0, 0.0, 0.0, Some(0.5));
        state.update(&ir, 0.2);
        assert_eq!(playing(&state), Some(a), "0.95 s: the 0.5 s moment is behind");
        state.update(&ir, 0.1);
        assert_eq!(playing(&state), Some(b), "the wrap");
    }

    #[test]
    fn an_unusable_handover_time_falls_back_to_the_end_of_the_pass() {
        let (ir, a, b) = two();
        for at in [1.0, 5.0, -0.5, f32::NAN] {
            let mut state = AnimationState::new();
            state.set_animation(0, a, true, 1.0, 0.0, 0.0);
            state.add_animation_at(0, b, true, 1.0, 0.0, 0.0, Some(at));
            state.update(&ir, 0.9);
            assert_eq!(playing(&state), Some(a), "at {at}");
            state.update(&ir, 0.2);
            assert_eq!(playing(&state), Some(b), "at {at}");
        }
        // A backwards once entry cannot cross a time, and falls back to its end.
        let mut state = AnimationState::new();
        state.set_animation(0, a, false, -1.0, 0.0, 0.0);
        state.add_animation_at(0, b, true, 1.0, 0.0, 0.0, Some(0.5));
        state.update(&ir, 0.25);
        assert_eq!(playing(&state), Some(a));
        state.update(&ir, 0.85);
        assert_eq!(playing(&state), Some(b));
    }

    #[test]
    fn a_backwards_once_entry_ends_at_time_zero_and_carries_the_overshoot() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, false, -1.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.5);
        state.update(&ir, 0.5);
        assert_eq!(playing(&state), Some(a));
        assert!((state.track(0).unwrap().current().unwrap().time - 0.5).abs() < 1e-5, "starts at the end");
        state.update(&ir, 0.75);
        assert_eq!(playing(&state), Some(b));
        let t = state.track(0).unwrap();
        assert!((t.current().unwrap().time - 0.25).abs() < 1e-5);
        assert!((t.mix_time - 0.25).abs() < 1e-5);
        assert!((t.mixing_from.as_ref().unwrap().animation_time(1.0)).abs() < 1e-5, "held at 0");
    }

    #[test]
    fn a_backwards_once_entry_with_nothing_queued_clears_the_track() {
        let (ir, a, _) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, false, -1.0, 0.0, 0.0);
        state.update(&ir, 0.5);
        assert!(playing(&state).is_some());
        state.update(&ir, 0.6);
        assert!(playing(&state).is_none());
    }

    #[test]
    fn a_backwards_loop_wraps_at_zero_and_hands_over() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, -1.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.0);
        state.update(&ir, 0.9);
        assert_eq!(playing(&state), Some(a), "0.1 s from the wrap");
        state.update(&ir, 0.35);
        assert_eq!(playing(&state), Some(b));
        assert!((state.track(0).unwrap().current().unwrap().time - 0.25).abs() < 1e-5);
    }

    #[test]
    fn a_backwards_loop_hands_over_on_its_second_wrap_too() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, -1.0, 0.0, 0.0);
        state.update(&ir, 1.5);
        state.add_animation(0, b, true, 1.0, 0.0, 0.0);
        state.update(&ir, 0.4);
        assert_eq!(playing(&state), Some(a), "0.9 s into the second pass");
        state.update(&ir, 0.2);
        assert_eq!(playing(&state), Some(b));
    }

    #[test]
    fn nothing_takes_over_behind_a_stationary_entry() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 0.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.0);
        for _ in 0..10 {
            state.update(&ir, 1.0);
        }
        assert_eq!(playing(&state), Some(a));
    }

    #[test]
    fn a_zero_length_entry_carries_the_whole_step() {
        let ir = ir_with(vec![Animation::new("empty"), rotate_anim("b", 1.0, 45.0)]);
        let (e, b) = (index_of(&ir, "empty"), index_of(&ir, "b"));
        let mut state = AnimationState::new();
        state.set_animation(0, e, true, 2.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.0);
        state.update(&ir, 0.4);
        assert!((state.track(0).unwrap().current().unwrap().time - 0.4).abs() < 1e-5);
    }

    #[test]
    fn the_outgoing_events_fire_when_a_large_step_covers_the_whole_mix() {
        use a2d_core::ir::ids::EventId;
        use a2d_core::ir::spine::{EventData, EventKey};
        let mut ir = SpineIr {
            bones: vec![Bone::new("root", None)],
            animations: vec![
                Animation {
                    name: "a".into(),
                    duration: 1.0,
                    timelines: vec![Timeline::Event {
                        keys: vec![EventKey {
                            time: 0.95,
                            event: EventId(0),
                            int_value: 0,
                            float_value: 0.0,
                            string_value: None,
                            volume: 1.0,
                            balance: 0.0,
                        }],
                    }],
                },
                rotate_anim("b", 1.0, 45.0),
            ],
            events: vec![EventData {
                name: "step".into(),
                int_value: 0,
                float_value: 0.0,
                string_value: String::new(),
                audio_path: None,
                volume: 1.0,
                balance: 0.0,
            }],
            ..Default::default()
        };
        ir.rebuild_derived();
        let ir = Arc::new(ir);
        let (a, b) = (index_of(&ir, "a"), index_of(&ir, "b"));
        for mix in [0.1_f32, 0.0] {
            let mut pose = SkeletonPose::new(ir.clone());
            let mut state = AnimationState::new();
            state.set_animation(0, a, false, 1.0, 0.0, 0.0);
            state.add_animation(0, b, true, 1.0, 0.0, mix);
            state.update(&ir, 0.9);
            state.apply(&mut pose);
            assert!(state.events.is_empty());
            state.update(&ir, 0.3);
            state.apply(&mut pose);
            assert_eq!(playing(&state), Some(b));
            let names: Vec<_> = state.events.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, vec!["step"], "mix {mix}");
            state.update(&ir, 0.1);
            state.apply(&mut pose);
            assert!(state.events.is_empty(), "and only once");
        }
    }

    /// `a` (1s, forward) then a backwards `b` (1s) carrying an event at 0.5.
    fn eventful_backwards() -> (Arc<SpineIr>, usize, usize) {
        use a2d_core::ir::ids::EventId;
        use a2d_core::ir::spine::{EventData, EventKey};
        let mut ir = SpineIr {
            bones: vec![Bone::new("root", None)],
            animations: vec![
                rotate_anim("a", 1.0, 90.0),
                Animation {
                    name: "b".into(),
                    duration: 1.0,
                    timelines: vec![
                        Timeline::BoneRotate {
                            bone: BoneId(0),
                            keys: vec![
                                ScalarKey { time: 0.0, value: 0.0, interp: Interpolation::Linear },
                                ScalarKey { time: 1.0, value: 100.0, interp: Interpolation::Linear },
                            ],
                        },
                        Timeline::Event {
                            keys: vec![EventKey {
                                time: 0.5,
                                event: EventId(0),
                                int_value: 0,
                                float_value: 0.0,
                                string_value: None,
                                volume: 1.0,
                                balance: 0.0,
                            }],
                        },
                    ],
                },
            ],
            events: vec![EventData {
                name: "step".into(),
                int_value: 0,
                float_value: 0.0,
                string_value: String::new(),
                audio_path: None,
                volume: 1.0,
                balance: 0.0,
            }],
            ..Default::default()
        };
        ir.rebuild_derived();
        let ir = Arc::new(ir);
        let (a, b) = (index_of(&ir, "a"), index_of(&ir, "b"));
        (ir, a, b)
    }

    #[test]
    fn a_backwards_entry_takes_over_from_its_end_with_the_overshoot() {
        let (ir, a, b) = eventful_backwards();
        for looping in [false, true] {
            let mut pose = SkeletonPose::new(ir.clone());
            let mut state = AnimationState::new();
            state.set_animation(0, a, false, 1.0, 0.0, 0.0);
            state.add_animation(0, b, looping, -1.0, 0.0, 0.0);
            state.update(&ir, 0.8);
            state.apply(&mut pose);
            // 0.2 s past the end of `a`: the backwards entry is 0.2 in from its end.
            state.update(&ir, 0.4);
            state.apply(&mut pose);
            assert_eq!(playing(&state), Some(b));
            assert!((state.track(0).unwrap().current().unwrap().time - 0.8).abs() < 1e-5, "loop {looping}");
            assert!(
                (pose.bones[0].local.rotation - 80.0).abs() < 1e-3,
                "loop {looping}: {}",
                pose.bones[0].local.rotation
            );
            assert!(state.events.is_empty(), "no events on the takeover frame, loop {looping}");
            // Playing on, the event at 0.5 fires only when a forward window
            // contains it, which a backwards one never does.
            state.update(&ir, 0.2);
            state.apply(&mut pose);
            assert!(state.events.is_empty(), "loop {looping}");
            assert!((pose.bones[0].local.rotation - 60.0).abs() < 1e-3);
        }
    }

    #[test]
    fn a_once_entrys_last_events_fire_once_when_a_large_step_ends_it() {
        use a2d_core::ir::ids::EventId;
        use a2d_core::ir::spine::{EventData, EventKey};
        let mut ir = SpineIr {
            bones: vec![Bone::new("root", None)],
            animations: vec![Animation {
                name: "a".into(),
                duration: 1.0,
                timelines: vec![Timeline::Event {
                    keys: vec![EventKey {
                        time: 0.95,
                        event: EventId(0),
                        int_value: 0,
                        float_value: 0.0,
                        string_value: None,
                        volume: 1.0,
                        balance: 0.0,
                    }],
                }],
            }],
            events: vec![EventData {
                name: "end".into(),
                int_value: 0,
                float_value: 0.0,
                string_value: String::new(),
                audio_path: None,
                volume: 1.0,
                balance: 0.0,
            }],
            ..Default::default()
        };
        ir.rebuild_derived();
        let ir = Arc::new(ir);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, 0, false, 1.0, 0.0, 0.0);
        state.update(&ir, 0.9);
        state.apply(&mut pose);
        assert!(state.events.is_empty());
        state.update(&ir, 0.3);
        state.apply(&mut pose);
        assert!(playing(&state).is_none());
        assert_eq!(state.events.len(), 1);
        state.update(&ir, 0.1);
        state.apply(&mut pose);
        assert!(state.events.is_empty(), "and only once");
    }

    #[test]
    fn a_handover_crossing_scales_the_overshoot_by_the_outgoing_speed() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, false, 2.0, 0.0, 0.0);
        state.add_animation_at(0, b, true, 1.0, 0.0, 0.5, Some(0.5));
        // 0.3 s at twice the speed is 0.6 of the animation: 0.1 past the 0.5
        // moment, which took 0.05 s of wall time.
        state.update(&ir, 0.3);
        let t = state.track(0).unwrap();
        assert_eq!(t.current().unwrap().animation, b);
        assert!((t.current().unwrap().time - 0.05).abs() < 1e-5, "got {}", t.current().unwrap().time);
        assert!((t.mix_time - 0.05).abs() < 1e-5);
        assert!((t.mixing_from.as_ref().unwrap().animation_time(1.0) - 0.6).abs() < 1e-5);
    }

    #[test]
    fn a_handover_at_zero_takes_over_on_the_first_step() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, true, 1.0, 0.0, 0.0);
        state.add_animation_at(0, b, true, 1.0, 0.0, 0.0, Some(0.0));
        state.update(&ir, 0.1);
        assert_eq!(playing(&state), Some(b));
    }

    #[test]
    fn a_still_pose_is_held_until_the_handover_and_no_longer() {
        let ir = ir_with(vec![Animation::new("face"), rotate_anim("b", 1.0, 45.0)]);
        let (face, b) = (index_of(&ir, "face"), index_of(&ir, "b"));
        for looping in [false, true] {
            let mut state = AnimationState::new();
            state.set_animation(0, face, looping, 2.0, 0.0, 0.0);
            state.add_animation_at(0, b, true, 1.0, 0.0, 0.0, Some(3.0));
            state.update(&ir, 1.0);
            assert_eq!(playing(&state), Some(face), "2 s in at twice the speed");
            state.update(&ir, 0.75);
            assert_eq!(playing(&state), Some(b));
            let time = state.track(0).unwrap().current().unwrap().time;
            assert!((time - 0.25).abs() < 1e-5, "what is left of the step, got {time}");
        }
        // Nothing stalls the queue: a time already past, one that is none, or a
        // playhead that never gets there.
        for (at, speed) in [(1.0, 1.0), (f32::NAN, 1.0), (f32::INFINITY, 1.0), (3.0, 0.0), (3.0, -1.0)] {
            let mut state = AnimationState::new();
            state.set_animation(0, face, true, speed, 0.0, 0.0);
            state.update(&ir, 2.0);
            state.add_animation_at(0, b, true, 1.0, 0.0, 0.0, Some(at));
            state.update(&ir, 0.1);
            assert_eq!(playing(&state), Some(b), "{at} at speed {speed}");
            let time = state.track(0).unwrap().current().unwrap().time;
            assert!(time <= 0.1 + 1e-5, "no more than the step is carried, got {time}");
        }
    }

    #[test]
    fn only_a_pose_that_time_does_not_change_is_still() {
        let ir = ir_with(vec![Animation::new("face"), Animation::new("smile"), rotate_anim("b", 1.0, 45.0)]);
        let [face, smile, b] = ["face", "smile", "b"].map(|name| index_of(&ir, name));
        let mut state = AnimationState::new();
        assert!(state.is_still(&ir), "nothing plays");
        state.set_animation(0, face, true, 1.0, 0.0, 0.0);
        assert!(state.is_still(&ir));

        state.set_animation(0, smile, true, 1.0, 0.0, 0.5);
        state.update(&ir, 0.25);
        assert!(!state.is_still(&ir), "a crossfade between two still poses moves");
        state.update(&ir, 0.25);
        assert!(state.is_still(&ir), "the crossfade is over");

        state.add_animation_at(0, b, true, 1.0, 0.0, 0.0, Some(1.0));
        assert!(state.is_still(&ir), "still until it takes over");
        state.update(&ir, 1.0);
        state.update(&ir, 0.25);
        assert_eq!(playing(&state), Some(b));
        assert!(!state.is_still(&ir));
        state.set_animation(1, face, true, 1.0, 0.0, 0.0);
        assert!(!state.is_still(&ir), "one track of two moves");

        state.set_animation(0, b, false, 1.0, 0.0, 0.0);
        state.update(&ir, 2.0);
        assert_eq!(playing(&state), None);
        assert!(state.is_still(&ir), "played once, with nothing behind it");
    }

    #[test]
    fn a_once_entrys_overshoot_is_carried_into_the_queued_entry() {
        let (ir, a, b) = two();
        let mut state = AnimationState::new();
        state.set_animation(0, a, false, 1.0, 0.0, 0.0);
        state.add_animation(0, b, true, 2.0, 0.0, 0.0);
        state.update(&ir, 1.25);
        let e = state.track(0).unwrap().current().unwrap();
        assert_eq!(e.animation, b);
        assert!((e.time - 0.5).abs() < 1e-5, "0.25 s past the end at twice the speed, got {}", e.time);
    }

    #[test]
    fn a_takeover_behind_a_looping_entry_is_the_same_whatever_the_step_size() {
        let (ir, a, b) = two();
        let run = |steps: &[f32]| {
            let mut pose = SkeletonPose::new(ir.clone());
            let mut state = AnimationState::new();
            state.set_animation(0, a, true, 1.0, 0.0, 0.0);
            state.add_animation_at(0, b, true, 1.0, 0.0, 0.4, Some(0.7));
            for dt in steps {
                state.update(&ir, *dt);
            }
            state.apply(&mut pose);
            pose.bones[0].local.rotation
        };
        let coarse = run(&[1.0]);
        let fine = run(&[0.125; 8]);
        assert!((coarse - fine).abs() < 1e-3, "{coarse} vs {fine}");
    }

    #[test]
    fn a_queued_entry_does_not_wait_forever_behind_a_zero_length_loop() {
        let ir = ir_with(vec![Animation::new("empty"), rotate_anim("b", 1.0, 45.0)]);
        let (e, b) = (index_of(&ir, "empty"), index_of(&ir, "b"));
        let mut state = AnimationState::new();
        state.set_animation(0, e, true, 1.0, 0.0, 0.0);
        state.add_animation(0, b, true, 1.0, 0.0, 0.0);
        state.update(&ir, 0.1);
        assert_eq!(playing(&state), Some(b));
    }
}

/// Crossfade mixing: both sides are posed at full weight and mixed, with every
/// expected value worked out by hand. The fade is 1 s, so `w` is the time.
#[cfg(test)]
mod fade_tests {
    use super::*;
    use a2d_core::ir::ids::{
        AttachmentId, BoneId, EventId, IkConstraintId, PathConstraintId, SlotId, TransformConstraintId,
    };
    use a2d_core::ir::spine::{
        Animation, Attachment, AttachmentKey, AttachmentKind, Axes, Bone, ColorChannels, DeformKey, DrawOrderKey,
        EventData, EventKey, IkConstraint, IkKey, InheritKey, MeshAttachment, PathConstraint, PathMixKey, ScalarKey,
        Skin, SkinEntry, Slot, Timeline, TransformConstraint, TransformInherit, TransformKey, TwoColorKey, Vec2Key,
        VertexData,
    };
    use a2d_core::{Interpolation, Rgb, Rgba, Vec2};
    use std::sync::Arc;

    fn key(time: f32, value: f32) -> ScalarKey {
        ScalarKey { time, value, interp: Interpolation::Linear }
    }

    fn mesh() -> AttachmentKind {
        AttachmentKind::Mesh(MeshAttachment {
            path: "m".into(),
            region: None,
            uvs: vec![Vec2::ZERO; 2],
            triangles: vec![],
            vertices: VertexData::Rigid(vec![Vec2::ZERO, Vec2::ONE]),
            hull_length: 0,
            edges: vec![],
            size: Vec2::ZERO,
            color: Rgba::WHITE,
            linked_to: None,
            sequence: None,
        })
    }

    /// Three bones (bone 2 is the one the constraints drive, so bone 0 shows only
    /// what the animations wrote), two slots (attachments "a" shown in setup and "b" on slot 0),
    /// one constraint of each kind, all mixes at 0 in the setup pose, and a
    /// 4 s animation per entry of `animations`.
    fn rig(animations: Vec<(&str, Vec<Timeline>)>) -> Arc<SpineIr> {
        let mut ir = SpineIr {
            bones: vec![
                Bone::new("root", None),
                Bone::new("target", Some(BoneId(0))),
                Bone::new("constrained", Some(BoneId(0))),
            ],
            slots: vec![
                Slot { setup_attachment: Some("a".into()), ..Slot::new("s0", BoneId(0)) },
                Slot::new("s1", BoneId(0)),
            ],
            skins: vec![Skin::new("default")],
            attachments: vec![
                Attachment { name: "a".into(), kind: mesh() },
                Attachment { name: "b".into(), kind: mesh() },
            ],
            ik_constraints: vec![IkConstraint {
                name: "ik".into(),
                order: 0,
                skin_required: false,
                bones: vec![BoneId(2)],
                target: BoneId(1),
                mix: 0.0,
                softness: 0.0,
                bend_positive: true,
                compress: false,
                stretch: false,
                uniform: false,
                stretch_zeroes_child_y: false,
            }],
            transform_constraints: vec![TransformConstraint {
                name: "tc".into(),
                order: 1,
                skin_required: false,
                bones: vec![BoneId(2)],
                target: BoneId(1),
                offset_rotation: 0.0,
                offset_x: 0.0,
                offset_y: 0.0,
                offset_scale_x: 0.0,
                offset_scale_y: 0.0,
                offset_shear_y: 0.0,
                mix_rotate: 0.0,
                mix_x: 0.0,
                mix_y: 0.0,
                mix_scale_x: 0.0,
                mix_scale_y: 0.0,
                mix_shear_y: 0.0,
                relative: false,
                local: false,
                shortest_turn: true,
            }],
            path_constraints: vec![PathConstraint {
                name: "pc".into(),
                order: 2,
                skin_required: false,
                bones: vec![BoneId(2)],
                target_slot: SlotId(1),
                position_mode: Default::default(),
                spacing_mode: Default::default(),
                rotate_mode: Default::default(),
                offset_rotation: 0.0,
                position: 0.0,
                spacing: 0.0,
                mix_rotate: 0.0,
                mix_x: 0.0,
                mix_y: 0.0,
            }],
            events: ["out", "in"]
                .iter()
                .map(|n| EventData {
                    name: (*n).into(),
                    int_value: 0,
                    float_value: 0.0,
                    string_value: String::new(),
                    audio_path: None,
                    volume: 1.0,
                    balance: 0.0,
                })
                .collect(),
            animations: animations
                .into_iter()
                .map(|(name, timelines)| Animation { name: name.into(), duration: 4.0, timelines })
                .collect(),
            ..Default::default()
        };
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "a".into(), attachment: AttachmentId(0) });
        ir.skins[0].entries.push(SkinEntry { slot: SlotId(0), name: "b".into(), attachment: AttachmentId(1) });
        ir.rebuild_derived();
        Arc::new(ir)
    }

    fn index(ir: &SpineIr, name: &str) -> usize {
        ir.animations.iter().position(|a| a.name == name).expect("animation should exist")
    }

    fn ev(event: u16, time: f32) -> Timeline {
        Timeline::Event {
            keys: vec![EventKey {
                time,
                event: EventId(event),
                int_value: 0,
                float_value: 0.0,
                string_value: None,
                volume: 1.0,
                balance: 0.0,
            }],
        }
    }

    fn rot(bone: u16, keys: Vec<ScalarKey>) -> Timeline {
        Timeline::BoneRotate { bone: BoneId(bone), keys }
    }

    /// `from` on track 0, then `to` crossfaded in over 1 s, advanced by `t`.
    fn fade(from: Vec<Timeline>, to: Vec<Timeline>, t: f32) -> (Arc<SpineIr>, AnimationState, SkeletonPose) {
        let ir = rig(vec![("from", from), ("to", to)]);
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "from"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "to"), true, 1.0, 0.0, 1.0);
        let mut pose = SkeletonPose::new(ir.clone());
        if t > 0.0 {
            state.update(&ir, t);
        }
        state.apply(&mut pose);
        (ir, state, pose)
    }

    fn near(got: f32, want: f32) {
        assert!((got - want).abs() < 1e-4, "got {got}, want {want}");
    }

    /// Whether two angles are the same direction.
    fn same_angle(got: f32, want: f32) {
        let d = (got - want).rem_euclid(360.0);
        assert!(d < 1e-3 || 360.0 - d < 1e-3, "got {got}, want {want} (mod 360)");
    }

    #[test]
    fn rotation_takes_the_short_way_round() {
        // 170 -> -170 is a 20 degree turn: halfway is 180, not 0.
        let (_, _, pose) = fade(vec![rot(0, vec![key(0.0, 170.0)])], vec![rot(0, vec![key(0.0, -170.0)])], 0.5);
        same_angle(pose.bones[0].local.rotation, 180.0);
        // An incoming bone at an unwrapped 365 is 5 away from the setup 0.
        let (_, _, pose) = fade(vec![], vec![rot(0, vec![key(0.0, 365.0)])], 0.5);
        near(pose.bones[0].local.rotation, 2.5);
        // An exact half turn goes the -180 way (the interval is [-180, 180)).
        let (_, _, pose) = fade(vec![rot(0, vec![key(0.0, 0.0)])], vec![rot(0, vec![key(0.0, 180.0)])], 0.5);
        near(pose.bones[0].local.rotation, -90.0);
    }

    #[test]
    fn rotation_keeps_its_direction_when_the_poses_drift_past_half_a_turn() {
        // Outgoing rises 10 deg/s from 85, incoming holds -90: 175 apart at the
        // start, 185 at the end. The turn stays the same way (d = -175 .. -185).
        let ir = rig(vec![
            ("from", vec![rot(0, vec![key(0.0, 85.0), key(4.0, 125.0)])]),
            ("to", vec![rot(0, vec![key(0.0, -90.0)])]),
        ]);
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "from"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "to"), true, 1.0, 0.0, 1.0);
        let mut pose = SkeletonPose::new(ir.clone());
        state.apply(&mut pose);
        let mut last = pose.bones[0].local.rotation;
        near(last, 85.0);
        let mut worst = 0.0f32;
        for step in 1..=64 {
            state.update(&ir, 1.0 / 64.0);
            state.apply(&mut pose);
            let now = pose.bones[0].local.rotation;
            worst = worst.max((now - last).abs());
            last = now;
            match step {
                32 => near(now, 0.0),
                48 => near(now, -44.375),
                64 => near(now, -90.0),
                _ => {}
            }
        }
        assert!(worst <= 3.2, "largest step {worst}");
    }

    /// The channels only the outgoing animation keys, all with a setup value
    /// the outgoing value differs from.
    fn outgoing_only() -> Vec<Timeline> {
        let both = |x: f32, y: f32| vec![Vec2Key::shared(0.0, Vec2::new(x, y), Interpolation::Linear)];
        vec![
            rot(0, vec![key(0.0, 40.0)]),
            Timeline::BoneTranslate { bone: BoneId(0), axes: Axes::Both, keys: both(20.0, 30.0) },
            Timeline::BoneShear { bone: BoneId(0), axes: Axes::Both, keys: both(6.0, 9.0) },
            Timeline::BoneScale { bone: BoneId(0), axes: Axes::Both, keys: both(1.5, 2.0) },
            Timeline::SlotAlpha { slot: SlotId(0), keys: vec![key(0.0, 0.0)] },
            Timeline::SlotTwoColor {
                slot: SlotId(1),
                channels: ColorChannels::Rgba,
                keys: vec![TwoColorKey::shared(
                    0.0,
                    Rgba::new(0.0, 0.0, 0.0, 1.0),
                    Rgb::new(1.0, 1.0, 1.0),
                    Interpolation::Linear,
                )],
            },
            Timeline::Deform {
                slot: SlotId(0),
                skin: a2d_core::ir::ids::SkinId(0),
                attachment: AttachmentId(0),
                keys: vec![DeformKey { time: 0.0, offset: 0, values: vec![8.0; 4], interp: Interpolation::Linear }],
            },
            Timeline::IkConstraint {
                constraint: IkConstraintId(0),
                keys: vec![IkKey {
                    time: 0.0,
                    mix: 1.0,
                    softness: 3.0,
                    bend_positive: true,
                    compress: false,
                    stretch: false,
                    interp: [Interpolation::Linear; 2],
                }],
            },
            Timeline::TransformConstraint {
                constraint: TransformConstraintId(0),
                keys: vec![TransformKey {
                    time: 0.0,
                    mix_rotate: 1.0,
                    mix_x: 0.9,
                    mix_y: 0.8,
                    mix_scale_x: 0.7,
                    mix_scale_y: 0.6,
                    mix_shear_y: 0.5,
                    interp: [Interpolation::Linear; 6],
                }],
            },
            Timeline::PathPosition { constraint: PathConstraintId(0), keys: vec![key(0.0, 10.0)] },
            Timeline::PathSpacing { constraint: PathConstraintId(0), keys: vec![key(0.0, 10.0)] },
            Timeline::PathMix {
                constraint: PathConstraintId(0),
                keys: vec![PathMixKey {
                    time: 0.0,
                    mix_rotate: 0.4,
                    mix_x: 0.3,
                    mix_y: 0.2,
                    interp: [Interpolation::Linear; 3],
                }],
            },
        ]
    }

    /// The outgoing-only values at fade weight `f` of the outgoing side (1 - w).
    fn check_outgoing_only(pose: &SkeletonPose, f: f32) {
        let b = &pose.bones[0].local;
        near(b.rotation, 40.0 * f);
        near(b.position.x, 20.0 * f);
        near(b.position.y, 30.0 * f);
        near(b.shear.x, 6.0 * f);
        near(b.shear.y, 9.0 * f);
        near(b.scale.x, 1.0 + 0.5 * f);
        near(b.scale.y, 1.0 + 1.0 * f);
        near(pose.slots[0].color.a, 1.0 - f);
        // Dark colour: none in setup, so black; the light colour fades to white.
        near(pose.slots[1].color.r, 1.0 - f);
        let dark = pose.slots[1].dark_color.unwrap_or(Rgb::BLACK);
        near(dark.g, f);
        // Empty once nothing keys it; otherwise one value per vertex component.
        assert!(pose.slots[0].deform.len() == 4 || (f == 0.0 && pose.slots[0].deform.is_empty()));
        near(pose.slots[0].deform.get(3).copied().unwrap_or(0.0), 8.0 * f);
        near(pose.ik[0].mix, f);
        near(pose.ik[0].softness, 3.0 * f);
        let t = &pose.transform[0];
        for (got, want) in [
            (t.mix_rotate, 1.0),
            (t.mix_x, 0.9),
            (t.mix_y, 0.8),
            (t.mix_scale_x, 0.7),
            (t.mix_scale_y, 0.6),
            (t.mix_shear_y, 0.5),
        ] {
            near(got, want * f);
        }
        let p = &pose.path[0];
        near(p.position, 10.0 * f);
        near(p.spacing, 10.0 * f);
        near(p.mix_rotate, 0.4 * f);
        near(p.mix_x, 0.3 * f);
        near(p.mix_y, 0.2 * f);
    }

    #[test]
    fn what_only_the_outgoing_animation_keys_fades_out_with_no_jump() {
        let (_, _, pose) = fade(outgoing_only(), vec![], 0.0);
        check_outgoing_only(&pose, 1.0);
        let (_, _, pose) = fade(outgoing_only(), vec![], 0.5);
        check_outgoing_only(&pose, 0.5);
        let (_, _, pose) = fade(outgoing_only(), vec![], 0.99);
        check_outgoing_only(&pose, 0.01);
        // The first frame after the fade is the setup pose: no jump.
        let (_, _, pose) = fade(outgoing_only(), vec![], 1.0);
        check_outgoing_only(&pose, 0.0);
        assert!(pose.slots[1].dark_color.is_none(), "the incoming side invents no dark colour");
    }

    #[test]
    fn what_only_the_incoming_animation_keys_fades_in_as_before() {
        let (_, _, pose) = fade(vec![], outgoing_only(), 0.0);
        check_outgoing_only(&pose, 0.0);
        let (_, _, pose) = fade(vec![], outgoing_only(), 0.5);
        check_outgoing_only(&pose, 0.5);
        let (_, _, pose) = fade(vec![], outgoing_only(), 0.99);
        check_outgoing_only(&pose, 0.99);
    }

    #[test]
    fn an_incoming_first_key_after_the_fade_blends_toward_setup() {
        let (_, _, pose) = fade(vec![rot(0, vec![key(0.0, 40.0)])], vec![rot(0, vec![key(2.0, 99.0)])], 0.5);
        near(pose.bones[0].local.rotation, 20.0);
    }

    #[test]
    fn attachment_and_draw_order_follow_the_incoming_side_from_the_first_frame() {
        let switch = |name: &str| Timeline::SlotAttachment {
            slot: SlotId(0),
            keys: vec![AttachmentKey { time: 0.0, name: Some(name.into()) }],
        };
        let order =
            Timeline::DrawOrder { keys: vec![DrawOrderKey { time: 0.0, order: Some(vec![SlotId(1), SlotId(0)]) }] };
        let setup_order = vec![SlotId(0), SlotId(1)];
        // Outgoing-only switches never show: setup attachment and order.
        let (_, _, pose) = fade(vec![switch("b"), order.clone()], vec![], 0.0);
        assert_eq!(pose.slots[0].attachment, Some(AttachmentId(0)));
        assert_eq!(pose.draw_order, setup_order);
        // Incoming switches show at once, even at the tiniest weight.
        let (_, _, pose) = fade(vec![], vec![switch("b"), order], 0.01);
        assert_eq!(pose.slots[0].attachment, Some(AttachmentId(1)));
        assert_eq!(pose.draw_order, vec![SlotId(1), SlotId(0)]);
    }

    #[test]
    fn a_deform_on_an_attachment_the_incoming_side_does_not_show_counts_as_zero() {
        let on_b = Timeline::Deform {
            slot: SlotId(0),
            skin: a2d_core::ir::ids::SkinId(0),
            attachment: AttachmentId(1),
            keys: vec![DeformKey { time: 0.0, offset: 0, values: vec![8.0; 4], interp: Interpolation::Linear }],
        };
        let switch_b = Timeline::SlotAttachment {
            slot: SlotId(0),
            keys: vec![AttachmentKey { time: 0.0, name: Some("b".into()) }],
        };
        // Outgoing shows "b" deformed, incoming shows "a" undeformed.
        let (_, _, pose) = fade(vec![switch_b.clone(), on_b.clone()], vec![], 0.5);
        assert_eq!(pose.slots[0].attachment, Some(AttachmentId(0)));
        assert!(pose.slots[0].deform.iter().all(|v| *v == 0.0), "{:?}", pose.slots[0].deform);
        // Incoming shows "b" deformed, outgoing shows "a": the deform grows from zero.
        let (_, _, pose) = fade(vec![], vec![switch_b, on_b], 0.5);
        assert_eq!(pose.slots[0].deform.len(), 4);
        near(pose.slots[0].deform[0], 4.0);
        // Outgoing "b" deformed by 8, incoming "a" deformed by 2: the 8 does not
        // count, so halfway is 1 (a lerp of 8 and 2 would give 5).
        let on_a = Timeline::Deform {
            slot: SlotId(0),
            skin: a2d_core::ir::ids::SkinId(0),
            attachment: AttachmentId(0),
            keys: vec![DeformKey { time: 0.0, offset: 0, values: vec![2.0; 4], interp: Interpolation::Linear }],
        };
        let on_b = Timeline::Deform {
            slot: SlotId(0),
            skin: a2d_core::ir::ids::SkinId(0),
            attachment: AttachmentId(1),
            keys: vec![DeformKey { time: 0.0, offset: 0, values: vec![8.0; 4], interp: Interpolation::Linear }],
        };
        let switch_b = Timeline::SlotAttachment {
            slot: SlotId(0),
            keys: vec![AttachmentKey { time: 0.0, name: Some("b".into()) }],
        };
        let (_, _, pose) = fade(vec![switch_b, on_b], vec![on_a], 0.5);
        assert_eq!(pose.slots[0].attachment, Some(AttachmentId(0)));
        assert_eq!(pose.slots[0].deform.len(), 4);
        near(pose.slots[0].deform[0], 1.0);
    }

    #[test]
    fn ik_flags_follow_the_incoming_side_from_the_first_frame() {
        let flags = |bend, compress, stretch| Timeline::IkConstraint {
            constraint: IkConstraintId(0),
            keys: vec![IkKey {
                time: 0.0,
                mix: 1.0,
                softness: 0.0,
                bend_positive: bend,
                compress,
                stretch,
                interp: [Interpolation::Linear; 2],
            }],
        };
        let got = |pose: &SkeletonPose| (pose.ik[0].bend_positive, pose.ik[0].compress, pose.ik[0].stretch);
        // Setup is (true, false, false). Outgoing keeps it, incoming flips every flag.
        let (_, _, pose) = fade(vec![flags(true, false, false)], vec![flags(false, true, true)], 0.0);
        assert_eq!(got(&pose), (false, true, true));
        // Outgoing flips every flag, incoming does not key them: setup.
        let (_, _, pose) = fade(vec![flags(false, true, true)], vec![], 0.0);
        assert_eq!(got(&pose), (true, false, false));
    }

    /// Bone 2 takes on `OnlyTranslation` at `time`; its setup mode is `Normal`.
    fn only_translation_at(time: f32) -> Timeline {
        let keys = vec![InheritKey { time, inherit: TransformInherit::OnlyTranslation }];
        Timeline::BoneInherit { bone: BoneId(2), keys }
    }

    /// The posed mode of bone 2 and the angle of its x axis under a root turned 90.
    fn mode_and_angle(pose: &SkeletonPose) -> (TransformInherit, f32) {
        (pose.bones[2].inherit, pose.bones[2].world.rotation_x_rad().to_degrees().round())
    }

    #[test]
    fn an_inherit_key_holds_from_its_time_and_only_in_its_animation() {
        let turned = || rot(0, vec![key(0.0, 90.0)]);
        let ir = rig(vec![("keyed", vec![turned(), only_translation_at(1.0)]), ("plain", vec![turned()])]);
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "keyed"), true, 1.0, 0.0, 0.0);
        let mut pose = SkeletonPose::new(ir.clone());
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        assert_eq!(mode_and_angle(&pose), (TransformInherit::Normal, 90.0));
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        assert_eq!(mode_and_angle(&pose), (TransformInherit::OnlyTranslation, 0.0));
        state.set_animation(0, index(&ir, "plain"), true, 1.0, 0.0, 0.0);
        state.apply(&mut pose);
        assert_eq!(mode_and_angle(&pose), (TransformInherit::Normal, 90.0));
    }

    #[test]
    fn inherit_modes_follow_the_incoming_side_from_the_first_frame() {
        let turned = || rot(0, vec![key(0.0, 90.0)]);
        let (_, _, pose) = fade(vec![turned()], vec![turned(), only_translation_at(0.0)], 0.0);
        assert_eq!(mode_and_angle(&pose), (TransformInherit::OnlyTranslation, 0.0));
        let (_, _, pose) = fade(vec![turned(), only_translation_at(0.0)], vec![turned()], 0.0);
        assert_eq!(mode_and_angle(&pose), (TransformInherit::Normal, 90.0));
    }

    #[test]
    fn a_scale_flip_takes_the_incoming_sign_at_once() {
        let scale = |v: f32| Timeline::BoneScale {
            bone: BoneId(0),
            axes: Axes::Both,
            keys: vec![Vec2Key::shared(0.0, Vec2::new(v, v), Interpolation::Linear)],
        };
        let (_, _, pose) = fade(vec![scale(1.5)], vec![scale(-0.5)], 0.0);
        near(pose.bones[0].local.scale.x, -1.5);
        let (_, _, pose) = fade(vec![scale(1.5)], vec![scale(-0.5)], 0.5);
        near(pose.bones[0].local.scale.x, -1.0);
        near(pose.bones[0].local.scale.y, -1.0);
    }

    #[test]
    fn a_fade_on_a_higher_track_mixes_over_what_the_lower_track_left() {
        let ir = rig(vec![
            ("base", vec![rot(0, vec![key(0.0, 90.0)])]),
            ("from", vec![rot(0, vec![key(0.0, 10.0)])]),
            ("empty", vec![]),
        ]);
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "base"), true, 1.0, 0.0, 0.0);
        state.set_animation(1, index(&ir, "from"), true, 1.0, 0.0, 0.0);
        state.set_animation(1, index(&ir, "empty"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        let mut pose = SkeletonPose::new(ir.clone());
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 50.0);

        // Outgoing side that keys nothing: it shows what the lower track left (90),
        // not the setup pose (0), so the mix is 90 -> 10.
        let ir = rig(vec![
            ("base", vec![rot(0, vec![key(0.0, 90.0)])]),
            ("to", vec![rot(0, vec![key(0.0, 10.0)])]),
            ("empty", vec![]),
        ]);
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "base"), true, 1.0, 0.0, 0.0);
        state.set_animation(1, index(&ir, "empty"), true, 1.0, 0.0, 0.0);
        state.set_animation(1, index(&ir, "to"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        let mut pose = SkeletonPose::new(ir.clone());
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 50.0);
    }

    #[test]
    fn a_new_fade_chooses_its_direction_afresh_and_dt_zero_changes_nothing() {
        let ir = rig(vec![
            ("x", vec![rot(0, vec![key(0.0, 0.0)])]),
            ("y", vec![rot(0, vec![key(0.0, 179.0)])]),
            ("z", vec![rot(0, vec![key(0.0, 79.0)])]),
        ]);
        let mut state = AnimationState::new();
        let mut pose = SkeletonPose::new(ir.clone());
        state.set_animation(0, index(&ir, "x"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "y"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 89.5);
        // Interrupt: the new fade leaves the held 89.5 for z (79), a 10.5 degree
        // turn back, 84.25 halfway. Had the 179 turn of the first fade been
        // kept, the bone would swing the long way round.
        state.set_animation(0, index(&ir, "z"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 84.25);
        // Re-applying, with or without a zero step, changes nothing.
        state.update(&ir, 0.0);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 84.25);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 84.25);
    }

    #[test]
    fn a_one_shot_that_ends_inside_its_fade_leaves_no_fade_behind() {
        let mut ir = rig(vec![
            ("a", vec![rot(0, vec![key(0.0, 0.0)]), ev(0, 0.3)]),
            ("b", vec![rot(0, vec![key(0.0, 179.0)]), ev(1, 0.2)]),
            ("c", vec![rot(0, vec![key(0.0, -100.0)])]),
        ]);
        let b = index(&ir, "b");
        if let Some(ir) = Arc::get_mut(&mut ir) {
            ir.animations[b].duration = 0.25;
        }
        let mut state = AnimationState::new();
        let mut pose = SkeletonPose::new(ir.clone());
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, b, false, 1.0, 0.0, 1.0);
        state.update(&ir, 0.1);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 17.9);
        // b ends at 0.25, inside its 1 s fade.
        state.update(&ir, 0.4);
        state.apply(&mut pose);
        // Only the ending entry's last event window fires, once; the outgoing
        // entry's last step does not (as before).
        let names: Vec<_> = state.events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["in"]);
        state.apply(&mut pose);
        assert!(state.events.is_empty());
        assert!(state.track(0).unwrap().current().is_none());
        assert!(state.track(0).unwrap().mixing_from.is_none());
        assert!(state.track(0).unwrap().mix_dirs.is_empty());
        // The next entry plays alone: no fade from a, no inherited direction.
        state.add_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.1);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, -100.0);
    }

    #[test]
    fn a_non_finite_rotation_sample_does_not_poison_the_held_direction() {
        let ir = rig(vec![]);
        let base = SkeletonPose::new(ir);
        let (mut a, mut b) = (base.clone(), base.clone());
        let mut pose = base.clone();
        let mut dirs = Vec::new();
        a.bones[0].local.rotation = 0.0;
        b.bones[0].local.rotation = f32::NAN;
        pose.mix_from(&a, &b, 0.5, &mut dirs);
        assert_eq!(dirs[0], 0.0);
        b.bones[0].local.rotation = 100.0;
        pose.mix_from(&a, &b, 0.5, &mut dirs);
        near(pose.bones[0].local.rotation, 50.0);
        near(dirs[0], 100.0);
    }

    #[test]
    fn a_takeover_during_a_fade_starts_its_own_fade_with_fresh_directions() {
        let mut ir = rig(vec![
            ("a", vec![rot(0, vec![key(0.0, 0.0)])]),
            ("b", vec![rot(0, vec![key(0.0, 179.0)])]),
            ("c", vec![rot(0, vec![key(0.0, -80.0)])]),
        ]);
        for name in ["a", "b"] {
            let i = index(&ir, name);
            if let Some(ir) = Arc::get_mut(&mut ir) {
                ir.animations[i].duration = 0.5;
            }
        }
        let mut state = AnimationState::new();
        let mut pose = SkeletonPose::new(ir.clone());
        state.set_animation(0, index(&ir, "a"), false, 1.0, 0.0, 0.0);
        state.add_animation(0, index(&ir, "b"), false, 1.0, 0.0, 1.0);
        state.add_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        // a hands over to b at 0.5; at 0.6 the a -> b fade holds a 179 turn.
        state.update(&ir, 0.6);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 17.9);
        // b ends at 1.0, in the middle of that fade, and c takes over from it.
        state.update(&ir, 0.5);
        state.update(&ir, 0.4);
        state.apply(&mut pose);
        // The fade leaves the held 17.9 for c (-80): a 97.9 degree turn back, so
        // -31.05 halfway. The old 179 turn would have gone 262.1 the other way.
        near(pose.bones[0].local.rotation, -31.05);
    }

    #[test]
    fn each_track_keeps_its_own_directions_when_a_lower_track_is_missing_or_delayed() {
        let ir = rig(vec![
            ("hold0", vec![rot(0, vec![key(0.0, 0.0)])]),
            ("hold1", vec![rot(1, vec![key(0.0, 0.0)])]),
            ("hi0", vec![rot(0, vec![key(0.0, 179.0)])]),
            ("lo0", vec![rot(0, vec![key(0.0, 79.0)])]),
            ("hi1", vec![rot(1, vec![key(0.0, -179.0)])]),
            ("lo1", vec![rot(1, vec![key(0.0, -79.0)])]),
            ("hi0n", vec![rot(0, vec![key(0.0, -179.0)])]),
        ]);
        let mut pose = SkeletonPose::new(ir.clone());
        // Two tracks turning the same bone opposite ways at once: the top track
        // (-179, a turn of -179) must not read the 179 turn of the track below.
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "hold0"), true, 1.0, 0.0, 0.0);
        state.set_animation(1, index(&ir, "hold0"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "hi0"), true, 1.0, 0.0, 1.0);
        state.set_animation(1, index(&ir, "hi0n"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, -89.5);

        let mut state = AnimationState::new();
        // Track 0 is delayed and contributes nothing, so the fading tracks are
        // the second and third in the plan but tracks 1 and 2.
        state.set_animation(0, index(&ir, "hold0"), true, 1.0, 100.0, 0.0);
        state.set_animation(1, index(&ir, "hold0"), true, 1.0, 0.0, 0.0);
        state.set_animation(2, index(&ir, "hold1"), true, 1.0, 0.0, 0.0);
        state.set_animation(1, index(&ir, "hi0"), true, 1.0, 0.0, 1.0);
        state.set_animation(2, index(&ir, "hi1"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 89.5);
        near(pose.bones[1].local.rotation, -89.5);
        // Both tracks start a new fade out of their held 89.5 and -89.5: each turns
        // the short way (10.5 back) from scratch, one opposite to the other.
        state.set_animation(1, index(&ir, "lo0"), true, 1.0, 0.0, 1.0);
        state.set_animation(2, index(&ir, "lo1"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        // Track 1 alone would show 84.25 on bone 0, but track 2's held pose also
        // holds bone 0 at the 89.5 it was last shown at, and eases to track 1's
        // live value over its own fade: (89.5 + 84.25) / 2.
        near(pose.bones[0].local.rotation, 86.875);
        near(pose.bones[1].local.rotation, -84.25);
    }

    #[test]
    fn ending_a_fade_early_really_ends_it() {
        let ir = rig(vec![
            ("a", vec![rot(0, vec![key(0.0, 0.0)])]),
            ("b", vec![rot(0, vec![key(0.0, 10.0)])]),
            ("c", vec![rot(0, vec![key(0.0, 20.0)])]),
        ]);
        let (a, b, c) = (index(&ir, "a"), index(&ir, "b"), index(&ir, "c"));
        // Halfway through a -> b (5), with c queued behind b.
        let halfway = || {
            let mut state = AnimationState::new();
            state.set_animation(0, a, true, 1.0, 0.0, 0.0);
            state.set_animation(0, b, true, 1.0, 0.0, 1.0);
            state.add_animation(0, c, true, 1.0, 0.0, 0.0);
            state.update(&ir, 0.5);
            state
        };
        let rotation = |state: &mut AnimationState| {
            let mut pose = SkeletonPose::new(ir.clone());
            state.apply(&mut pose);
            pose.bones[0].local.rotation
        };
        near(rotation(&mut halfway()), 5.0);
        let mut state = halfway();
        state.seek(0, 0.0);
        near(rotation(&mut state), 10.0);
        let mut state = halfway();
        state.stop_animation(a);
        near(rotation(&mut state), 10.0);
        let mut state = halfway();
        state.stop_animation(b);
        near(rotation(&mut state), 20.0);
        let mut state = halfway();
        state.set_animation(0, c, true, 1.0, 0.0, 0.0);
        near(rotation(&mut state), 20.0);
    }

    #[test]
    fn known_limits_one_shot_shorter_than_its_fade_and_a_delayed_incoming_entry() {
        let mut ir = rig(vec![("a", vec![rot(0, vec![key(0.0, 40.0)])]), ("b", vec![rot(0, vec![key(0.0, 90.0)])])]);
        let b = index(&ir, "b");
        if let Some(ir) = Arc::get_mut(&mut ir) {
            ir.animations[b].duration = 0.25;
        }
        let mut pose = SkeletonPose::new(ir.clone());
        // A one-shot that ends inside its fade with nothing queued: the track
        // empties and the pose drops to setup at once.
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, b, false, 1.0, 0.0, 1.0);
        state.update(&ir, 0.2);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 40.0 + 50.0 * 0.2);
        state.update(&ir, 0.1);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 0.0);
        // An incoming entry with a delay shows the setup pose while the delay
        // runs, although the fade clock is already running.
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.5, 1.0);
        state.update(&ir, 0.25);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 0.0);
    }

    #[test]
    fn known_limit_a_relative_local_transform_constraint_sees_the_wrapped_turn() {
        // The target goes 0 -> 360 over the fade; the short way is no turn at all,
        // so the target reads 0 during the fade and 360 after it, and the
        // constraint scales that raw angle (0.5 * 360 = 180) when the fade ends.
        let ir = rig(vec![("a", vec![rot(1, vec![key(0.0, 0.0)])]), ("b", vec![rot(1, vec![key(0.0, 360.0)])])]);
        let mut ir = ir;
        if let Some(ir) = Arc::get_mut(&mut ir) {
            let c = &mut ir.transform_constraints[0];
            (c.relative, c.local, c.mix_rotate) = (true, true, 0.5);
        }
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.99);
        state.apply(&mut pose);
        same_angle(pose.bones[2].local.rotation, 0.0);
        state.update(&ir, 0.02);
        state.apply(&mut pose);
        near(pose.bones[2].local.rotation, 180.0);
    }

    #[test]
    fn events_fire_from_both_sides_outgoing_first() {
        let ir = rig(vec![("from", vec![ev(0, 0.25)]), ("to", vec![ev(1, 0.4)])]);
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "from"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "to"), true, 1.0, 0.0, 1.0);
        let mut pose = SkeletonPose::new(ir.clone());
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        let names: Vec<_> = state.events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["out", "in"]);
        state.update(&ir, 0.25);
        state.apply(&mut pose);
        assert!(state.events.is_empty());
    }

    // ---- a fade interrupted by another

    fn hold(name: &str, bone: u16, v: f32) -> (&str, Vec<Timeline>) {
        (name, vec![rot(bone, vec![key(0.0, v)])])
    }

    fn rotation(state: &mut AnimationState, pose: &mut SkeletonPose, bone: usize) -> f32 {
        state.apply(pose);
        pose.bones[bone].local.rotation
    }

    #[test]
    fn a_fade_interrupted_by_another_continues_from_the_pose_last_shown() {
        let ir = rig(vec![hold("a", 0, 60.0), hold("b", 0, 0.0), hold("c", 0, 0.0)]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        // Two frames of the running fade before the interruption: the held pose
        // is the last one shown, not the first.
        state.update(&ir, 0.25);
        near(rotation(&mut state, &mut pose, 0), 45.0);
        state.update(&ir, 0.25);
        near(rotation(&mut state, &mut pose, 0), 30.0);
        state.set_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        // The interrupting frame (dt 0) still shows 30, and shows it again.
        near(rotation(&mut state, &mut pose, 0), 30.0);
        near(rotation(&mut state, &mut pose, 0), 30.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 15.0);
        near(rotation(&mut state, &mut pose, 0), 15.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 0.0);
        let track = state.track(0).unwrap();
        assert!(track.mixing_from.is_none() && track.frozen.is_none() && track.shown.is_none());
    }

    /// a (60) fades into the one-shot b (0, 0.5 s long, an event at 0.4) over 1 s,
    /// with c (10) queued behind b; the last frame shown is at 0.25 s: 45.
    fn queued_takeover(then: f32) -> (AnimationState, SkeletonPose, Arc<SpineIr>) {
        let mut ir =
            rig(vec![hold("a", 0, 60.0), ("b", vec![rot(0, vec![key(0.0, 0.0)]), ev(1, 0.4)]), hold("c", 0, 10.0)]);
        let b = index(&ir, "b");
        if let Some(ir) = Arc::get_mut(&mut ir) {
            ir.animations[b].duration = 0.5;
        }
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, b, false, 1.0, 0.0, 1.0);
        state.add_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.25);
        near(rotation(&mut state, &mut pose, 0), 45.0);
        // b ends at 0.5, in the middle of the a -> b fade, and c takes over.
        state.update(&ir, then);
        (state, pose, ir)
    }

    #[test]
    fn a_queued_takeover_during_a_fade_fades_out_of_the_pose_last_shown() {
        // No overshoot: the takeover lands exactly on the end of the step. The
        // first frame after it shows 45, the pose last shown (at 0.25 s), held
        // still: not 30, which a live a -> b mix would give at 0.5 s, and not
        // b's 0.
        let (mut state, mut pose, ir) = queued_takeover(0.25);
        near(rotation(&mut state, &mut pose, 0), 45.0);
        // The interrupted entry's last window fires once, on that frame only.
        let names: Vec<_> = state.events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["in"]);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 27.5);
        assert!(state.events.is_empty());
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 10.0);

        // With 0.125 s of overshoot the new fade is already 0.125 along: the
        // held 45 toward c's 10 is 40.625.
        let (mut state, mut pose, ir) = queued_takeover(0.375);
        near(rotation(&mut state, &mut pose, 0), 40.625);
        let names: Vec<_> = state.events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["in"]);
        state.update(&ir, 0.875);
        near(rotation(&mut state, &mut pose, 0), 10.0);
    }

    #[test]
    fn two_switches_with_no_frame_between_fade_out_of_the_first_animation_live() {
        // a turns 10 deg/s. b was never shown, so c fades out of a, which keeps
        // playing: a is at 1.5 s (15) halfway, and c (0) gives 7.5, where fading
        // out of b (100) would give 50.
        let ir = rig(vec![
            ("a", vec![rot(0, vec![key(0.0, 0.0), key(4.0, 40.0)]), ev(0, 1.2)]),
            ("b", vec![rot(0, vec![key(0.0, 100.0)]), ev(1, 0.3)]),
            hold("c", 0, 0.0),
            hold("d", 0, 0.0),
        ]);
        let build = || {
            let mut pose = SkeletonPose::new(ir.clone());
            let mut state = AnimationState::new();
            state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
            state.update(&ir, 1.0);
            near(rotation(&mut state, &mut pose, 0), 10.0);
            state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
            state.set_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
            (state, pose)
        };
        let (mut state, mut pose) = build();
        near(rotation(&mut state, &mut pose, 0), 10.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 7.5);
        // A third switch with still no frame between keeps fading out of a.
        let (mut state, mut pose) = build();
        state.set_animation(0, index(&ir, "d"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 7.5);
        let (mut state, mut pose) = build();
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 7.5);
        // The held side fires nothing (a's 1.2 s event is inside its window); the
        // interrupted entry b still fires its own.
        let names: Vec<_> = state.events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["in"]);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 0.0);
        // Stopping the entry that is being faded out of ends the fade.
        let (mut state, mut pose) = build();
        state.update(&ir, 0.25);
        state.stop_animation(index(&ir, "a"));
        near(rotation(&mut state, &mut pose, 0), 0.0);
    }

    #[test]
    fn a_switch_after_a_queued_cut_leaves_from_the_cut_animation() {
        // b (a one-shot, 0.5 s) ends inside the a -> b fade and the queued c (20)
        // takes over with no mix. Picking d (100) before the next update fades
        // out of c, not out of the 45 last shown of the older fade.
        let mut ir = rig(vec![hold("a", 0, 60.0), hold("b", 0, 0.0), hold("c", 0, 20.0), hold("d", 0, 100.0)]);
        let b = index(&ir, "b");
        if let Some(ir) = Arc::get_mut(&mut ir) {
            ir.animations[b].duration = 0.5;
        }
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, b, false, 1.0, 0.0, 1.0);
        state.add_animation(0, index(&ir, "c"), true, 1.0, 0.0, 0.0);
        state.update(&ir, 0.25);
        near(rotation(&mut state, &mut pose, 0), 45.0);
        state.update(&ir, 0.25);
        state.set_animation(0, index(&ir, "d"), true, 1.0, 0.0, 1.0);
        near(rotation(&mut state, &mut pose, 0), 20.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 60.0);
    }

    #[test]
    fn a_held_entry_with_an_unknown_animation_contributes_nothing_but_the_track_still_plays() {
        let ir = rig(vec![hold("b", 0, 0.0), hold("c", 0, 40.0)]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        // The first entry names no animation; it ends up as the held entry.
        state.set_animation(0, 99, true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        state.set_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 20.0);
    }

    #[test]
    fn a_third_interruption_continues_from_the_second_fades_pose() {
        let ir = rig(vec![hold("a", 0, 60.0), hold("b", 0, 0.0), hold("c", 0, 90.0), hold("d", 0, 0.0)]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 30.0);
        state.set_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 60.0);
        state.set_animation(0, index(&ir, "d"), true, 1.0, 0.0, 1.0);
        near(rotation(&mut state, &mut pose, 0), 60.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 30.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 0.0);
    }

    #[test]
    fn the_held_pose_turns_the_short_way_to_the_new_animation() {
        let ir = rig(vec![hold("a", 0, 160.0), hold("b", 0, 180.0), hold("c", 0, -170.0)]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 0), 170.0);
        state.set_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        // 170 -> -170 is a 20 degree turn: 180 halfway.
        same_angle(rotation(&mut state, &mut pose, 0), 180.0);
    }

    #[test]
    fn deform_colour_and_constraint_mixes_come_from_the_held_pose() {
        let ir = rig(vec![("a", outgoing_only()), ("b", vec![]), ("c", vec![])]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        check_outgoing_only(&pose, 0.5);
        state.set_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        state.apply(&mut pose);
        check_outgoing_only(&pose, 0.5);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        check_outgoing_only(&pose, 0.25);
    }

    #[test]
    fn the_deform_rule_uses_the_held_poses_attachment() {
        let deform = |attachment: u32, v: f32| Timeline::Deform {
            slot: SlotId(0),
            skin: a2d_core::ir::ids::SkinId(0),
            attachment: AttachmentId(attachment),
            keys: vec![DeformKey { time: 0.0, offset: 0, values: vec![v; 4], interp: Interpolation::Linear }],
        };
        let switch_b = Timeline::SlotAttachment {
            slot: SlotId(0),
            keys: vec![AttachmentKey { time: 0.0, name: Some("b".into()) }],
        };
        // Held: "a" shown with a deform of 1 (2 halfway to b, which is empty).
        let ir = rig(vec![("a", vec![deform(0, 2.0)]), ("b", vec![]), ("c", vec![switch_b, deform(1, 8.0)])]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        near(pose.slots[0].deform[0], 1.0);
        // c shows "b": the held deform on "a" counts as zero, so halfway is 4.
        state.set_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        assert_eq!(pose.slots[0].attachment, Some(AttachmentId(1)));
        near(pose.slots[0].deform[0], 4.0);
    }

    #[test]
    fn a_constrained_bone_is_not_constrained_twice() {
        // The transform constraint adds half of the target's 40 degrees to bone 2.
        let mut ir = rig(vec![hold("a", 1, 40.0), hold("b", 1, 40.0), hold("c", 1, 40.0)]);
        if let Some(ir) = Arc::get_mut(&mut ir) {
            let c = &mut ir.transform_constraints[0];
            (c.relative, c.local, c.mix_rotate) = (true, true, 0.5);
        }
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(0, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 2), 20.0);
        state.set_animation(0, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        near(rotation(&mut state, &mut pose, 2), 20.0);
        state.update(&ir, 0.5);
        near(rotation(&mut state, &mut pose, 2), 20.0);
    }

    #[test]
    fn an_interrupted_fade_on_a_higher_track_holds_what_the_lower_track_showed() {
        // Track 0 turns bone 1 at 10 deg/s and nothing above keys it. The held
        // pose of track 1 holds bone 1 at the 5 it showed when interrupted, and
        // eases to the live lower track over the new fade: 7.5 halfway (live
        // would be 10), 15 once the fade is over. Bone 0 is track 1's own: 15.
        let ir = rig(vec![
            ("low", vec![rot(1, vec![key(0.0, 0.0), key(4.0, 40.0)])]),
            hold("a", 0, 60.0),
            hold("b", 0, 0.0),
            hold("c", 0, 0.0),
        ]);
        let mut pose = SkeletonPose::new(ir.clone());
        let mut state = AnimationState::new();
        state.set_animation(0, index(&ir, "low"), true, 1.0, 0.0, 0.0);
        state.set_animation(1, index(&ir, "a"), true, 1.0, 0.0, 0.0);
        state.set_animation(1, index(&ir, "b"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 30.0);
        near(pose.bones[1].local.rotation, 5.0);
        state.set_animation(1, index(&ir, "c"), true, 1.0, 0.0, 1.0);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 15.0);
        near(pose.bones[1].local.rotation, 7.5);
        state.update(&ir, 0.5);
        state.apply(&mut pose);
        near(pose.bones[0].local.rotation, 0.0);
        near(pose.bones[1].local.rotation, 15.0);
    }

    #[test]
    fn ending_an_interrupting_fade_early_leaves_nothing_behind() {
        let ir = rig(vec![hold("a", 0, 60.0), hold("b", 0, 0.0), hold("c", 0, 20.0), hold("d", 0, 40.0)]);
        let (a, b, c, d) = (index(&ir, "a"), index(&ir, "b"), index(&ir, "c"), index(&ir, "d"));
        // Halfway through c's fade out of the held 30 (a -> b at 0.5): 25.
        let halfway = || {
            let mut pose = SkeletonPose::new(ir.clone());
            let mut state = AnimationState::new();
            state.set_animation(0, a, true, 1.0, 0.0, 0.0);
            state.set_animation(0, b, true, 1.0, 0.0, 1.0);
            state.add_animation(0, d, true, 1.0, 0.0, 0.0);
            state.update(&ir, 0.5);
            state.apply(&mut pose);
            state.set_animation(0, c, true, 1.0, 0.0, 1.0);
            state.add_animation(0, d, true, 1.0, 0.0, 0.0);
            state.update(&ir, 0.5);
            (state, pose)
        };
        let (mut state, mut pose) = halfway();
        near(rotation(&mut state, &mut pose, 0), 25.0);
        let (mut state, mut pose) = halfway();
        state.seek(0, 0.0);
        near(rotation(&mut state, &mut pose, 0), 20.0);
        let (mut state, mut pose) = halfway();
        state.stop_animation(b);
        near(rotation(&mut state, &mut pose, 0), 20.0);
        let (mut state, mut pose) = halfway();
        state.stop_animation(c);
        near(rotation(&mut state, &mut pose, 0), 40.0);
        let (mut state, mut pose) = halfway();
        state.set_animation(0, d, true, 1.0, 0.0, 0.0);
        near(rotation(&mut state, &mut pose, 0), 40.0);
    }
}
