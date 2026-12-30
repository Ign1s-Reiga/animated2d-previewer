//! Corruption-sweep harness for decoder tests.
//!
//! Decoders must answer malformed input with `Err`, never a panic (CLAUDE.md
//! §4 rule 13). [`sweep`] feeds one known-good fixture through a decoder
//! truncated at many lengths and with seeded byte corruptions, and fails with
//! the seed, offset and value of the first offender. Deterministic: same
//! fixture, same cases.
//!
//! Test support only; nothing in the runtime path uses it.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

/// Number of seeded corruption cases per fixture.
pub const MUTATIONS: usize = 2000;
/// Slow-case check: a single decode slower than this is reported after it returns.
/// It cannot catch a real infinite loop (the call never returns), and an abort
/// (allocation failure, stack overflow) bypasses `catch_unwind`; CI's job timeout
/// is the backstop for both.
const SLOW: Duration = Duration::from_secs(2);

/// Seeded xorshift, public so callers can build structural mutations.
#[derive(Debug)]
pub struct Xorshift(pub u64);

impl Xorshift {
    /// Uniform in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

/// Which lengths to try: every length in the first and last 512, strided in
/// between so a large fixture stays quick.
fn cut_points(len: usize) -> Vec<usize> {
    let mut cuts: Vec<usize> = (0..len.min(512)).collect();
    cuts.extend((512..len.saturating_sub(512)).step_by(len / 1024 + 1));
    cuts.extend(len.saturating_sub(512).max(512.min(len))..len);
    cuts
}

fn run(decode: &dyn Fn(&[u8]), bytes: &[u8], what: &dyn Fn() -> String, failures: &mut Vec<String>) {
    let start = Instant::now();
    if let Err(p) = catch_unwind(AssertUnwindSafe(|| decode(bytes))) {
        let msg = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_string()))
            .unwrap_or_else(|| "non-string panic".into());
        failures.push(format!("{}: panicked: {msg}", what()));
    } else if start.elapsed() > SLOW {
        failures.push(format!("{}: took {:?} (slow case)", what(), start.elapsed()));
    }
}

/// Runs the truncation and mutation sweeps. Returns the number of cases run.
///
/// `decode` should call the entry point and discard `Ok`/`Err`. Panics, with
/// every offending case listed, if any call panicked.
pub fn sweep(name: &str, fixture: &[u8], decode: impl Fn(&[u8])) -> usize {
    sweep_with(name, fixture, false, decode)
}

/// Like [`sweep`] for text formats: every mutated byte stays printable ASCII
/// and favours JSON/atlas-relevant characters, so cases get past UTF-8 checks
/// and reach the parser's value handling instead of failing at byte 0x80.
pub fn sweep_text(name: &str, fixture: &[u8], decode: impl Fn(&[u8])) -> usize {
    sweep_with(name, fixture, true, decode)
}

/// Runs prebuilt `(label, bytes)` cases (for example structural mutations of a
/// parsed document) and fails with every label whose decode panicked.
pub fn check_cases(name: &str, cases: impl IntoIterator<Item = (String, Vec<u8>)>, decode: impl Fn(&[u8])) -> usize {
    let mut failures = Vec::new();
    let mut n = 0;
    for (label, bytes) in cases {
        n += 1;
        run(&decode, &bytes, &|| format!("{name}: {label}"), &mut failures);
    }
    assert!(failures.is_empty(), "{} of {n} cases failed:\n{}", failures.len(), failures.join("\n"));
    n
}

fn sweep_with(name: &str, fixture: &[u8], text: bool, decode: impl Fn(&[u8])) -> usize {
    let mut failures = Vec::new();
    let mut cases = 0;
    for n in cut_points(fixture.len()) {
        cases += 1;
        run(&decode, &fixture[..n], &|| format!("{name}: truncated to {n} of {}", fixture.len()), &mut failures);
    }
    assert!(!fixture.is_empty(), "{name}: empty fixture");
    const SPECIAL: [u8; 6] = [0x00, 0xFF, 0x80, 0x7F, 0x01, 0xFE];
    let seed = 0x9E37_79B9_7F4A_7C15u64 ^ fixture.len() as u64;
    let mut rng = Xorshift(seed);
    for case in 0..MUTATIONS {
        let mut bytes = fixture.to_vec();
        let mut edits = Vec::new();
        for _ in 0..1 + rng.next_u64() % 4 {
            let at = (rng.next_u64() % bytes.len() as u64) as usize;
            if !text && rng.below(4) == 0 {
                // A whole number, which single bytes hardly ever make: NaN, the
                // infinities, the largest float, and lengths that are far too large.
                const WORDS: [u32; 8] = [
                    0x7FC0_0000,
                    0x7F80_0000,
                    0xFF80_0000,
                    0x7F7F_FFFF,
                    u32::MAX,
                    0x7FFF_FFFF,
                    0x8000_0000,
                    0x0001_0000,
                ];
                let word = WORDS[rng.below(WORDS.len())];
                let word = if rng.below(2) == 0 { word.to_le_bytes() } else { word.to_be_bytes() };
                bytes[at..].iter_mut().zip(word).for_each(|(b, v)| *b = v);
                edits.push(format!("[{at}..]={word:02x?}"));
                continue;
            }
            let old = bytes[at];
            let v = if text {
                const JSONISH: &[u8] = b"0123456789-.e+\"[]{},: tfnl\\";
                if rng.next_u64() % 4 != 0 {
                    JSONISH[rng.below(JSONISH.len())]
                } else {
                    0x20 + rng.below(0x5f) as u8
                }
            } else {
                match rng.next_u64() % 4 {
                    0 => SPECIAL[(rng.next_u64() % SPECIAL.len() as u64) as usize],
                    1 => old ^ (1 << (rng.next_u64() % 8)),
                    2 => old ^ (rng.next_u64() as u8 | 1),
                    _ => rng.next_u64() as u8,
                }
            };
            bytes[at] = v;
            edits.push(format!("[{at}]={v:#04x}"));
        }
        cases += 1;
        run(
            &decode,
            &bytes,
            &|| format!("{name}: seed {seed:#x} case {case} edits {}", edits.join(" ")),
            &mut failures,
        );
    }
    assert!(failures.is_empty(), "{} of {cases} cases failed:\n{}", failures.len(), failures.join("\n"));
    cases
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decoder_that_never_panics_runs_every_case() {
        let fixture = vec![1u8; 3000];
        let cases = sweep("quiet", &fixture, |_| {});
        // 512 + strided middle + 512 truncations, then the mutations.
        assert!(cases > MUTATIONS + 1024, "{cases}");
    }

    #[test]
    #[should_panic(expected = "panicked: boom")]
    fn a_panicking_decoder_is_reported_with_its_case() {
        sweep("loud", &[0u8; 8], |b| assert!(b.len() != 3, "boom"));
    }
}
