# Cross-version divergences

Each entry: the versions affected, and how the IR resolves it so the runtime never learns the
source version.

## Rotate timelines: shortest-arc interpolation

- **3.x** interpolates a rotate timeline along the shortest arc. The difference between
  consecutive key angles is wrapped into [-180, 180) before the curve percent is applied; an exact
  +180 difference maps to -180. The wrap and its tie rule come from reading the 3.8 runtime's
  formula, not from a real export; that real 3.8 rigs contain key pairs that only make sense under
  a shortest-arc rule was observed. Unverified: earlier 3.x runtimes may have used a while-loop
  wrap that keeps +180 (this affects only exact +/-180 differences).
- **4.0 and later** removed the wrap and use key values as written.
- **2.x** is believed to wrap as well, but that is unverified, so the 2.x JSON family is left
  unchanged rather than guessed at.
- **IR:** follows 4.x, interpolating key values directly. The 3.x decoders (binary and JSON)
  unwrap the keys (`normalize::unwrap_rotate_keys`, crate-private): key 0 is kept, every later key becomes the
  previous unwrapped value plus the wrapped raw difference. This is exact for linear and Bezier
  spans, because 3.x applies the curve percent to the wrapped difference, which equals a lerp
  between the unwrapped keys. Stepped spans are unaffected. Other 3.x timelines are not wrapped
  (shear and transform-constraint mixes are plain values) and are not touched.
- Packages written before format 10 keep the raw angles; `validate` notes them when a key pair
  steps by `>= 180` or `< -180` degrees (mirroring the wrap interval).

## Crossfade mixing in the runtime

While a track crossfades, `a2d-runtime` poses the outgoing and the incoming animation each at full
weight on its own copy of the pose beneath the track, then mixes the two poses by the fade weight
`w` (linear, 0 to 1):

- **Rotation** takes the shorter way round. The turn from outgoing to incoming is chosen on the
  fade's first evaluated frame, wrapped into [-180, 180), and then held for the whole fade even if
  the two poses drift more than 180 degrees apart; it is chosen afresh for every fade. This also
  applies when only one side keys the bone (the other end is what the tracks below left, which is
  the setup pose on the lowest track), so an unwrapped 365 on the incoming side turns 5 degrees,
  not 365.
- **Scale**: the incoming sign is taken at once, so a flip never shrinks through zero.
- **Translate, shear, slot colour, alpha and dark colour (none counts as black, and stays none if
  neither side has one), IK mix and softness, transform mixes, path position, spacing and mixes**
  lerp. Deform lerps with a missing value counting as 0; if the two sides show different
  attachments the outgoing deform counts as zeros.
- **Attachments, draw order and IK flags** do not interpolate. They follow the incoming side from
  the first faded frame, or what the tracks below left (setup on the lowest track) if it does not key
  them.
- Events fire from both sides, outgoing first, except in the outgoing side's final step (see the
  limits below).

Anything only the outgoing animation keys therefore fades back to what the tracks below left (setup
on the lowest track) over the fade, and with the limits below nothing drops in one frame when the
fade ends.

What established this: the official Spine API documentation for animation state mixing, and reading
the 3.8 and 4.1 runtimes' behaviour. It was not checked against a real export or a side-by-side run
with the official runtime; the tests are hand-computed.

Known limits, none of them checked against the official runtime:

- The outgoing animation's events in the final step of a fade (the fade completes, its one-shot
  ends, or another entry takes over) do not fire. This predates the crossfade mixing.
- A fade interrupted by another still drops the older fade (the pose then snaps to the new one)
  instead of fading from the blended pose; see the note on `GenericSpineModel`.
- A one-shot that ends inside its own fade with nothing queued behind it leaves the track empty, so
  the pose drops to the lower tracks (setup on the lowest) at once rather than finishing the fade.
- An incoming entry with a delay contributes nothing while the delay runs, so the track shows what
  the tracks below left (setup on the lowest) although the fade clock is already running.
- Rotation is mixed along the short way, so the result can sit a multiple of 360 degrees away from
  the incoming value. Transform constraints in relative-local mode scale the raw target angle, so
  the constrained bone can jump when such a fade ends (a target going 0 to 360 with a rotate mix of
  0.5 shows no turn during the fade and then 180). The constraint is unchanged.
