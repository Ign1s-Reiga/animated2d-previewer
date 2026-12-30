//! Idle behaviour: picking which animation a resting character plays next.
//!
//! Spec §12 asks for a default idle and random idle selection. Randomness here
//! is a seeded xorshift rather than the system RNG so that a recorded seed
//! replays exactly — visual regression tests and bug reports both need that.

use a2d_core::AnimationInfo;

/// A small deterministic PRNG.
///
/// xorshift64* — good enough for choosing between a handful of animations, and
/// reproducible across platforms, which `rand`'s thread RNG is not.
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        // A zero state is a fixed point for xorshift, so nudge it away.
        Rng { state: if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed } }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform value in `0..n`. Returns 0 when `n` is 0.
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    /// Uniform float in `0.0..1.0`.
    pub fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Uniform float in `low..=high`.
    pub fn range(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.unit()
    }
}

/// An animation that leads from one resting animation to another.
#[derive(Debug, Clone)]
struct Way {
    name: String,
    from: String,
    to: String,
}

/// Picks idle animations for a resting character.
#[derive(Debug, Clone)]
pub struct IdleDirector {
    /// The animation played when nothing else is happening.
    default_idle: Option<String>,
    /// Occasional variations, played once before returning to the default.
    /// Empty when there are `ways`.
    variations: Vec<String>,
    /// The animations that lead from one resting animation to another.
    ways: Vec<Way>,
    /// Seconds between variation attempts.
    pub interval: (f32, f32),
    elapsed: f32,
    next_at: f32,
    rng: Rng,
}

impl IdleDirector {
    /// Chooses a default idle and variations from an animation list.
    ///
    /// The default is [`a2d_core::preferred_animation`], so the director, the
    /// viewer's opening animation and the package manifest always agree.
    /// Variations are only animations whose name contains `idle`, other than
    /// the default (`idle`, `idle_02`, `idle_blink`). A rig with no idle has
    /// none, and does not rotate through its other motions.
    ///
    /// Where animations lead from one resting animation to another
    /// ([`a2d_core::Handover::starts_in`]), those take the variations' place:
    /// the other idles are then resting poses of their own, which none of them
    /// fits without the animation that leads there. A resting animation that
    /// none leads out of has no variations then.
    pub fn from_animations(animations: &[AnimationInfo], seed: u64) -> Self {
        let default_idle = a2d_core::preferred_animation(animations).map(str::to_string);
        let ways: Vec<Way> = animations
            .iter()
            .filter_map(|a| {
                let then = a.then.as_ref()?;
                let from = then.starts_in.clone()?;
                (from != then.animation).then(|| Way { name: a.name.clone(), from, to: then.animation.clone() })
            })
            .collect();
        let mut variations: Vec<String> = animations
            .iter()
            .filter(|a| {
                ways.is_empty()
                    && a.name.to_ascii_lowercase().contains("idle")
                    && Some(&a.name) != default_idle.as_ref()
            })
            .map(|a| a.name.clone())
            .collect();
        variations.sort();

        let mut director = IdleDirector {
            default_idle,
            variations,
            ways,
            interval: (8.0, 20.0),
            elapsed: 0.0,
            next_at: 0.0,
            rng: Rng::new(seed),
        };
        director.schedule_next();
        director
    }

    pub fn default_idle(&self) -> Option<&str> {
        self.default_idle.as_deref()
    }

    pub fn variations(&self) -> &[String] {
        &self.variations
    }

    fn schedule_next(&mut self) {
        self.elapsed = 0.0;
        self.next_at = self.rng.range(self.interval.0, self.interval.1);
    }

    /// Advances the idle timer. Returns a variation to play when one is due.
    ///
    /// The character rests in `resting`, and `home` is where the user's choice
    /// put it. The caller is expected to play a variation once and then return
    /// to `resting`; one that leads to another resting animation leaves the
    /// character there, and the next ones due lead it home by as few animations
    /// as it takes, or at once by `home` itself when none lead there. This type
    /// only decides *what* and *when*.
    pub fn update(&mut self, dt: f32, resting: Option<&str>, home: Option<&str>) -> Option<String> {
        if self.variations.is_empty() && self.ways.is_empty() {
            return None;
        }
        self.elapsed += dt;
        if self.elapsed < self.next_at {
            return None;
        }
        let mut pool: Vec<&str> = self.variations.iter().map(String::as_str).collect();
        let starts_here = |w: &&Way| Some(w.from.as_str()) == resting;
        if resting == home {
            pool.extend(self.ways.iter().filter(starts_here).map(|w| w.name.as_str()));
        }
        // Backwards from home, one animation further each time, until one starts here.
        let mut near: Vec<&str> = home.into_iter().collect();
        while pool.is_empty() && resting != home {
            let next = |w: &&Way| near.contains(&w.to.as_str()) && !near.contains(&w.from.as_str());
            let further: Vec<&Way> = self.ways.iter().filter(next).collect();
            if further.is_empty() {
                pool.extend(home);
                break;
            }
            pool.extend(further.iter().copied().filter(starts_here).map(|w| w.name.as_str()));
            near.extend(further.iter().map(|w| w.from.as_str()));
        }
        let pick = self.rng.below(pool.len());
        let chosen = pool.get(pick).map(|name| name.to_string());
        self.schedule_next();
        chosen
    }

    /// Restarts the timer, e.g. after the user interacts with the character.
    pub fn reset(&mut self) {
        self.schedule_next();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn animations(names: &[&str]) -> Vec<AnimationInfo> {
        names.iter().map(|n| AnimationInfo { name: (*n).to_string(), duration: 1.0, then: None }).collect()
    }

    #[test]
    fn the_same_seed_produces_the_same_sequence() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn different_seeds_diverge() {
        let mut a = Rng::new(1);
        let mut b = Rng::new(2);
        assert_ne!(a.next_u64(), b.next_u64());
    }

    #[test]
    fn a_zero_seed_does_not_get_stuck() {
        let mut rng = Rng::new(0);
        let first = rng.next_u64();
        assert_ne!(first, 0);
        assert_ne!(rng.next_u64(), first);
    }

    #[test]
    fn below_stays_in_range_and_handles_zero() {
        let mut rng = Rng::new(7);
        assert_eq!(rng.below(0), 0);
        for _ in 0..500 {
            assert!(rng.below(5) < 5);
        }
    }

    #[test]
    fn unit_stays_in_the_unit_interval() {
        let mut rng = Rng::new(9);
        for _ in 0..1000 {
            let v = rng.unit();
            assert!((0.0..1.0).contains(&v), "{v}");
        }
    }

    #[test]
    fn range_stays_within_its_bounds() {
        let mut rng = Rng::new(3);
        for _ in 0..1000 {
            let v = rng.range(5.0, 9.0);
            assert!((5.0..=9.0).contains(&v), "{v}");
        }
    }

    #[test]
    fn an_exact_idle_is_the_default_and_other_idles_are_variations() {
        let d = IdleDirector::from_animations(&animations(&["idle_02", "idle", "walk", "idle_blink"]), 1);
        assert_eq!(d.default_idle(), Some("idle"));
        let mut vars = d.variations().to_vec();
        vars.sort();
        assert_eq!(vars, vec!["idle_02".to_string(), "idle_blink".to_string()]);
    }

    #[test]
    fn without_an_exact_idle_the_first_idle_named_animation_is_the_default() {
        let d = IdleDirector::from_animations(&animations(&["idle_long_name", "idle_b"]), 1);
        assert_eq!(d.default_idle(), Some("idle_long_name"));
        assert_eq!(d.variations(), ["idle_b".to_string()]);
    }

    #[test]
    fn a_rig_with_no_idle_falls_back_to_the_first_animation() {
        let d = IdleDirector::from_animations(&animations(&["stand", "walk"]), 1);
        assert_eq!(d.default_idle(), Some("stand"));
        assert!(d.variations().is_empty());
    }

    #[test]
    fn the_default_matches_preferred_animation() {
        for names in [
            &["pose_happy", "pose_normal", "pose_shy"][..],
            &["pose_happy", "pose_wait"],
            &["pose_happy", "pose_shy"],
            &["pose_normal", "stand", "idle_b"],
            &["idle_long_name", "idle_b"],
        ] {
            let list = animations(names);
            let d = IdleDirector::from_animations(&list, 1);
            assert_eq!(d.default_idle(), a2d_core::preferred_animation(&list), "{names:?}");
        }
    }

    #[test]
    fn a_rig_without_idle_has_no_variations_however_many_motions_it_has() {
        let d = IdleDirector::from_animations(&animations(&["pose_happy", "pose_normal", "pose_shy"]), 1);
        assert_eq!(d.default_idle(), Some("pose_normal"));
        assert!(d.variations().is_empty());
    }

    #[test]
    fn a_rig_with_no_animations_has_no_default() {
        let d = IdleDirector::from_animations(&[], 1);
        assert_eq!(d.default_idle(), None);
    }

    #[test]
    fn no_variation_fires_before_the_interval_elapses() {
        let mut d = IdleDirector::from_animations(&animations(&["idle", "idle_02"]), 1);
        d.interval = (5.0, 5.0);
        d.reset();
        for _ in 0..49 {
            assert_eq!(d.update(0.1, None, None), None);
        }
    }

    #[test]
    fn a_variation_fires_once_the_interval_elapses() {
        let mut d = IdleDirector::from_animations(&animations(&["idle", "idle_02"]), 1);
        d.interval = (1.0, 1.0);
        d.reset();
        let mut fired = None;
        for _ in 0..20 {
            if let Some(name) = d.update(0.1, None, None) {
                fired = Some(name);
                break;
            }
        }
        assert_eq!(fired.as_deref(), Some("idle_02"));
    }

    #[test]
    fn a_rig_with_only_one_idle_never_fires_a_variation() {
        let mut d = IdleDirector::from_animations(&animations(&["idle"]), 1);
        d.interval = (0.1, 0.1);
        d.reset();
        for _ in 0..100 {
            assert_eq!(d.update(1.0, None, None), None);
        }
    }

    #[test]
    fn only_animations_that_lead_elsewhere_vary_beside_others_that_start_in_a_resting_one() {
        let mut all = animations(&["idle", "idle1", "touch_head", "touch_1"]);
        for (at, to) in [(2, "idle"), (3, "idle1")] {
            let starts_in = Some("idle".to_string());
            all[at].then = Some(a2d_core::Handover { animation: to.into(), at: 1.0, mix: 0.2, starts_in });
        }
        let mut d = IdleDirector::from_animations(&all, 1);
        d.interval = (0.1, 0.1);
        d.reset();
        for _ in 0..20 {
            assert_eq!(d.update(1.0, Some("idle"), Some("idle")).as_deref(), Some("touch_1"));
            // Nothing leads out of this one, and it is where the user put it.
            assert_eq!(d.update(1.0, Some("idle1"), Some("idle1")), None);
        }
        // Without one that leads elsewhere, the names decide as before.
        all.pop();
        assert_eq!(IdleDirector::from_animations(&all, 1).variations(), ["idle1"]);
    }

    #[test]
    fn the_character_goes_home_by_as_few_animations_as_it_takes() {
        let leads = [
            ("out", "idle", "idle3"),
            ("a", "idle3", "idle2"),
            ("b", "idle2", "idle1"),
            ("c", "idle1", "idle"),
            // Longer, or round and round.
            ("detour", "idle2", "idle3"),
            ("back", "idle1", "idle2"),
            ("d", "idle4", "idle5"),
            ("e", "idle5", "idle4"),
        ];
        let mut all = animations(&["idle", "idle1", "idle2", "idle3", "idle4", "idle5"]);
        for (name, from, to) in leads {
            let starts_in = Some(from.to_string());
            let then = Some(a2d_core::Handover { animation: to.into(), at: 1.0, mix: 0.2, starts_in });
            all.push(AnimationInfo { then, ..animations(&[name]).remove(0) });
        }
        let mut d = IdleDirector::from_animations(&all, 1);
        d.interval = (0.1, 0.1);
        d.reset();
        let mut next = |resting: &str, home: &str| d.update(1.0, Some(resting), Some(home)).unwrap_or_default();
        for _ in 0..20 {
            assert_eq!(["idle", "idle3", "idle2", "idle1"].map(|r| next(r, "idle")), ["out", "a", "b", "c"]);
            // Home is where the user put it.
            assert_eq!([next("idle1", "idle2"), next("idle", "idle2")], ["back", "out"]);
            // Nothing leads home from `idle4` or `idle5`, nor to `idle4` from outside.
            assert_eq!([next("idle4", "idle"), next("idle", "idle4")], ["idle", "idle4"]);
        }
    }

    #[test]
    fn variation_choice_is_reproducible_for_a_seed() {
        let run = || {
            let mut d = IdleDirector::from_animations(&animations(&["idle", "idle_a", "idle_b", "idle_c"]), 99);
            d.interval = (1.0, 2.0);
            d.reset();
            let mut picks = Vec::new();
            for _ in 0..300 {
                if let Some(name) = d.update(0.1, None, None) {
                    picks.push(name);
                }
            }
            picks
        };
        let first = run();
        assert!(!first.is_empty(), "some variations should have fired");
        assert_eq!(first, run());
    }
}
