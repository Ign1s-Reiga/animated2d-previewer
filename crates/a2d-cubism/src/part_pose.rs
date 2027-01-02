//! Showing one part of each pose group at a time.
//!
//! The rule is the one the native framework's source applies (read, nothing
//! copied; not compared with the official runtime).

use a2d_core::ir::cubism::{CubismIr, PartPose};

use crate::model::default_values;
use crate::motion::MotionPlayer;

/// A part is asked for when its value is above this.
const CHOSEN: f32 = 0.001;
/// The most of what lies behind two parts that may show through while one takes
/// over from the other.
const SHOW_THROUGH: f32 = 0.15;

/// The parameter defaults followed by the part opacities a model starts with:
/// what [`CubismEval::pose`](crate::CubismEval::pose) needs to show it at rest.
pub fn start_values(ir: &CubismIr) -> Vec<f32> {
    let mut values = default_values(ir);
    if let (Some(pose), Some(parts)) = (PartPoseState::new(ir), values.get_mut(ir.parameters.len()..)) {
        pose.write(parts);
    }
    values
}

/// What a pose keeps between frames. The vectors hold one entry per part.
#[derive(Debug, Clone)]
pub(crate) struct PartPoseState {
    pose: PartPose,
    /// Whether a group or a link names the part.
    named: Vec<bool>,
    /// What motions last asked of the part.
    wanted: Vec<f32>,
    opacity: Vec<f32>,
}

impl PartPoseState {
    /// The start state of the model's pose, if it has one.
    pub(crate) fn new(ir: &CubismIr) -> Option<PartPoseState> {
        let pose = ir.part_pose.clone()?;
        let count = ir.part_ids.len();
        let mut named = vec![false; count];
        for entry in pose.groups.iter().flatten() {
            for &part in std::iter::once(&entry.part).chain(&entry.links) {
                if let Some(slot) = named.get_mut(part as usize) {
                    *slot = true;
                }
            }
        }
        let mut state = PartPoseState { pose, named, wanted: vec![0.0; count], opacity: vec![0.0; count] };
        state.reset();
        Some(state)
    }

    /// The first part of each group shown, no other.
    pub(crate) fn reset(&mut self) {
        self.wanted.fill(0.0);
        self.opacity.fill(0.0);
        for first in self.pose.groups.iter().filter_map(|g| g.first()) {
            let part = first.part as usize;
            if let (Some(wanted), Some(opacity)) = (self.wanted.get_mut(part), self.opacity.get_mut(part)) {
                (*wanted, *opacity) = (1.0, 1.0);
            }
        }
        self.link();
    }

    /// Takes what `player`'s part curves ask for, as they are: no crossfade weight.
    pub(crate) fn follow(&mut self, ir: &CubismIr, player: &MotionPlayer) {
        for (part, value) in player.part_values(ir) {
            if let Some(wanted) = self.wanted.get_mut(part) {
                *wanted = value;
            }
        }
    }

    /// Fades towards the chosen parts by `dt` seconds; an infinite `dt` settles.
    pub(crate) fn step(&mut self, dt: f32) {
        let fade = self.pose.fade;
        for (g, group) in self.pose.groups.iter().enumerate() {
            let asked = |part: u32| self.wanted.get(part as usize).is_some_and(|v| *v > CHOSEN);
            let (shown, n) = match group.iter().position(|e| asked(e.part)) {
                Some(at) => {
                    let now = group.get(at).and_then(|e| self.opacity.get(e.part as usize)).copied().unwrap_or(0.0);
                    (Some(at), if fade > 0.0 { (now + dt / fade).min(1.0) } else { 1.0 })
                }
                // With nothing asked for, the framework falls back to the first entry
                // of the whole list, at once: only the first group shows anything.
                None => ((g == 0).then_some(0), 1.0),
            };
            let mut cap = 1.0 - n;
            if n * (1.0 - n) > SHOW_THROUGH {
                cap = 1.0 - SHOW_THROUGH / (1.0 - n);
            }
            for (at, entry) in group.iter().enumerate() {
                if let Some(opacity) = self.opacity.get_mut(entry.part as usize) {
                    // The others never rise while hidden.
                    *opacity = if shown == Some(at) { n } else { opacity.min(cap) };
                }
            }
        }
        self.link();
    }

    /// Gives every linked part its entry's opacity.
    fn link(&mut self) {
        for entry in self.pose.groups.iter().flatten() {
            let Some(&value) = self.opacity.get(entry.part as usize) else { continue };
            for &link in &entry.links {
                if let Some(opacity) = self.opacity.get_mut(link as usize) {
                    *opacity = value;
                }
            }
        }
    }

    /// Writes the opacity of every named part into `parts`, one slot per part.
    pub(crate) fn write(&self, parts: &mut [f32]) {
        for ((slot, &opacity), &named) in parts.iter_mut().zip(&self.opacity).zip(&self.named) {
            if named {
                *slot = opacity;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::ir::cubism::PosePart;

    /// A pose over `parts` parts, each group entry given as (part, links).
    fn state(parts: usize, fade: f32, groups: &[&[(u32, &[u32])]]) -> PartPoseState {
        let groups = groups
            .iter()
            .map(|g| g.iter().map(|&(part, links)| PosePart { part, links: links.to_vec() }).collect())
            .collect();
        let ir = CubismIr {
            part_ids: (0..parts).map(|i| format!("P{i}")).collect(),
            part_pose: Some(PartPose { fade, groups }),
            ..CubismIr::default()
        };
        PartPoseState::new(&ir).expect("a pose")
    }

    fn near(got: &[f32], want: &[f32]) -> bool {
        got.len() == want.len() && got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-5)
    }

    fn two(fade: f32) -> PartPoseState {
        state(2, fade, &[&[(0, &[]), (1, &[])]])
    }

    fn choose_second(pose: &mut PartPoseState) {
        pose.wanted = vec![0.0, 1.0];
    }

    #[test]
    fn a_switch_follows_the_hand_computed_curve() {
        let mut pose = two(0.5);
        assert_eq!(pose.opacity, [1.0, 0.0]);
        choose_second(&mut pose);
        // The chosen part rises by 0.1 a step, and the other is capped below it.
        let expected = [
            (0.1, 0.9),
            (0.2, 0.8125),
            (0.3, 0.785714),
            (0.4, 0.75),
            (0.5, 0.7),
            (0.6, 0.625),
            (0.7, 0.5),
            (0.8, 0.25),
            (0.9, 0.1),
            (1.0, 0.0),
        ];
        for (b, a) in expected {
            pose.step(0.05);
            assert!(near(&pose.opacity, &[a, b]), "{:?}, expected {a} / {b}", pose.opacity);
        }
        let mut pose = two(0.5);
        choose_second(&mut pose);
        pose.step(0.25);
        assert!(near(&pose.opacity, &[0.7, 0.5]), "{:?}", pose.opacity);
        // A hidden part does not come back up with the cap.
        pose.opacity[0] = 0.2;
        pose.step(0.0);
        assert!(near(&pose.opacity, &[0.2, 0.5]), "{:?}", pose.opacity);
    }

    #[test]
    fn a_fade_of_zero_switches_at_once_and_an_infinite_step_settles() {
        for (fade, dt) in [(0.0, 0.0), (0.5, f32::INFINITY)] {
            let mut pose = two(fade);
            choose_second(&mut pose);
            pose.step(dt);
            assert_eq!(pose.opacity, [0.0, 1.0]);
        }
    }

    #[test]
    fn the_first_part_above_the_threshold_is_the_chosen_one() {
        let mut pose = state(3, 0.0, &[&[(0, &[]), (1, &[]), (2, &[])]]);
        pose.wanted = vec![0.001, 0.0011, 1.0];
        pose.step(0.1);
        assert_eq!(pose.opacity, [0.0, 1.0, 0.0]);
    }

    #[test]
    fn with_nothing_chosen_only_the_first_group_shows_its_first_part() {
        let mut pose = state(4, 0.5, &[&[(0, &[]), (1, &[])], &[(2, &[]), (3, &[])]]);
        assert_eq!(pose.opacity, [1.0, 0.0, 1.0, 0.0]);
        pose.wanted = vec![0.0, 1.0, 0.0, 1.0];
        pose.step(f32::INFINITY);
        pose.wanted.fill(0.0);
        pose.step(0.05);
        // At once, as the framework has it.
        assert_eq!(pose.opacity, [1.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn a_linked_part_takes_its_entrys_opacity() {
        let mut pose = state(4, 0.5, &[&[(0, &[2]), (1, &[3])]]);
        assert_eq!(pose.opacity, [1.0, 0.0, 1.0, 0.0]);
        choose_second(&mut pose);
        pose.wanted.resize(4, 0.0);
        pose.step(0.25);
        assert!(near(&pose.opacity, &[0.7, 0.5, 0.7, 0.5]), "{:?}", pose.opacity);
    }

    #[test]
    fn the_start_values_are_the_defaults_and_the_first_part_of_each_group() {
        use a2d_core::ir::cubism::Parameter;
        let mut ir = CubismIr {
            parameters: vec![Parameter { id: "P".into(), minimum: 0.0, maximum: 5.0, default: 3.0 }],
            part_ids: vec!["A".into(), "B".into()],
            ..CubismIr::default()
        };
        assert_eq!(start_values(&ir), [3.0, 1.0, 1.0]);
        let groups = vec![vec![PosePart { part: 0, links: vec![] }, PosePart { part: 1, links: vec![] }]];
        ir.part_pose = Some(PartPose { fade: 0.5, groups });
        assert_eq!(start_values(&ir), [3.0, 1.0, 0.0]);
    }

    #[test]
    fn only_named_parts_are_written() {
        let pose = state(4, 0.5, &[&[(0, &[]), (1, &[2])]]);
        let mut parts = [0.25; 4];
        pose.write(&mut parts);
        assert_eq!(parts, [1.0, 0.0, 0.0, 0.25]);
    }
}
