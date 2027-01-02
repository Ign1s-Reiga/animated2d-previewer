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
  lerp, as do the values of physics constraints (a mass as a mass, not as its inverse). Deform lerps with a missing value counting as 0; if the two sides show different
  attachments the outgoing deform counts as zeros.
- **Attachments, draw order, inherit modes and IK flags** do not interpolate. They follow the incoming side from
  the first faded frame, or what the tracks below left (setup on the lowest track) if it does not key
  them.
- **A fade that starts while another is running** (a switch with a mix, or a queued takeover)
  fades out of the pose the track last showed, held still, to the new animation, so nothing jumps.
  That pose is the track's mix as local values before constraints ran (constraints run again on
  the new mix), and it includes what lower tracks showed when it was taken: on a higher track, a
  bone only a lower track keys is held at its last shown value and eases to the live lower track
  over the new fade. If the running fade was never shown (two switches with no frame between),
  the new fade fades out of what the earlier one was fading out of, still playing, with its clock
  starting now. Directions start fresh, attachments, draw order, inherit modes and IK flags follow
  the incoming side, and the deform rule uses the held pose's attachment. A third interruption works the same
  way. A fade that has already completed leaves the live entry as the outgoing side. This is the
  Cubism model's rule for a switch by hand, not checked against the official Spine runtime. At a
  queued takeover Cubism freezes the mix at the takeover moment, where this holds the last frame
  shown, so the pose during the new fade depends on when that frame was drawn (everything else
  here is independent of frame boundaries); with two switches and no frame between, Cubism freezes
  the first animation where this keeps it playing.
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
- A one-shot that ends inside its own fade with nothing queued behind it leaves the track empty, so
  the pose drops to the lower tracks (setup on the lowest) at once rather than finishing the fade.
- An incoming entry with a delay contributes nothing while the delay runs, so the track shows what
  the tracks below left (setup on the lowest) although the fade clock is already running.
  Interrupting again during the delay starts from the pose shown before the delay.
- Stopping the interrupted entry, or the held first entry, during the new fade ends that fade at
  once (the pose drops to the incoming animation alone); in the second case the interrupted
  entry's later events do not fire.
- Rotation is mixed along the short way, so the result can sit a multiple of 360 degrees away from
  the incoming value. Transform constraints in relative-local mode, and absolute-local ones
  from 4.2, scale the raw target angle, so
  the constrained bone can jump when such a fade ends (a target going 0 to 360 with a rotate mix of
  0.5 shows no turn during the fade and then 180).
  The constraints are unchanged.

## JSON files before 3.5

Read in part. The reference runtimes of 3.5 and 3.6 use the attachment types and animation keys this
decoder reads. What came before is known from memory only, since neither a file nor the source was at
hand: 2.x has `skinnedmesh` for a weighted mesh and bounding boxes without `vertexCount`, and both
are refused, as is the `weightedmesh` of early 3.x. Mesh deforms under `ffd`, flips and
`inheritScale` / `inheritRotation` are reported as unknown keys and ignored.

## Binary files before 3.8

Refused. From reading the reference runtimes of 3.6, 3.7 and 3.8: the version only stands in the
header's text, and 3.8 changed the layout from the header on. It added the origin, a table of shared
strings that most names refer to, the skin switch of bones and constraints, the softness of IK, and
the lists of bones and constraints per skin. Read as 3.8, an older file would be shifted from its
first number. The 3.8 changelog asks for exports from 3.8.20 or later without saying what was
different before. Such a file is read as 3.8 and most likely fails as corrupt; none was at hand.

## 4.0 and 4.1 binary layouts

- **4.1** added sequences. Region, mesh and linked mesh attachments carry a sequence flag (and, if
  set, four varints): after the colour in a region, after the hull length (before the editor-only
  edges and size) in a mesh, after the inherit flag (before the editor-only size) in a linked mesh.
  Every attachment timeline has a type byte after its attachment name (deform or sequence).
- **4.0** has neither: no flag, and every attachment timeline is a deform timeline with no type byte.
- **Both** write a timeline count before each animation's timelines.
- **Both** order a deform timeline differently from every other one: after each key but the last come
  the next key's time, the curve, then that key's value count, offset and values. 3.x writes the
  curve after the values.
- **IR:** no difference between 4.0 and 4.1. For sequences see the next section.
- **Basis:** reading the 4.0 and 4.1 runtimes' readers. The official 4.0 and 4.1 example exports
  decode to their last byte and give the same skeleton as the JSON beside each, as far as its
  rounded numbers go.

## Image sequences (4.1 and 4.2), as the IR holds them

From reading the 4.1 and 4.2 runtimes.

- **Names:** frame `i` is the attachment's path, then `start + i` in decimal, padded with zeros to
  `digits` characters, no separator; a longer number is not cut.
- **Attachment:** `Sequence::frames` holds the region of each frame and the attachment's `region` is
  the setup frame's (`setup_index`, the last frame where it is past the end). Where no numbered
  region exists but the bare path does, `frames` is empty and the bare region is the image. A linked
  mesh has a sequence of its own.
- **JSON:** `sequence: { count, start (1), digits (0), setup (0) }` on the attachment; keys under
  `attachments.<skin>.<slot>.<attachment>.sequence`, each `time` (0), `mode` ("hold"), `index` (0),
  `delay` (that of the key before, 0 at first).
- **Binary:** time, a big-endian i32 with the mode in the low four bits and the index above, delay.
  Modes by number: hold, once, loop, pingpong, onceReverse, loopReverse, pingpongReverse.
- **Playing:** a timeline acts only while its slot shows the named attachment (or a linked mesh
  following its timelines, as for deform) and that attachment has a sequence; the frame count is the
  shown one's. Frames are never blended. Before the first key nothing is picked; changing a slot's
  attachment drops the pick. With `n = trunc(index + (t - key) / delay + eps)`, 4.1 uses an `eps` of
  0.00001 and 4.2 of 0.0001; the IR has one rule, 4.2's.
- **Damaged delay:** one that is 0, negative or NaN holds the key's frame (this player's own rule).
- **3.x and 4.0** have no sequences.

## What 4.2 added, as the IR holds it

From reading the reference runtimes. Both the JSON and the binary decoder read what 4.2 added.
The official 4.2.22 example exports (26 skeletons in both formats) decode from both: each `.skel`
to its last byte, giving the skeleton its JSON gives within the rounding of the JSON numbers.
Played, both files of a pair also draw the same (`real_spine_examples` in a2d-cli). Nothing is
compared with the official runtime.

- **Absolute local transform constraints:** up to 4.1 rotation and shear turn the short way
  round to the target, 4.2 does not. `TransformConstraint::shortest_turn` says which; it
  defaults to set.
- **Constraint key curves:** 4.x has a curve per value (IK 2, transform 6, path mix 3), 3.x one.
  The IR holds one per value, and each value is played along its own. A package of a 4.x source
  made before the decoders kept them has the first one for all; import again to get them.
- **Curves that come back to their value:** a 4.x curve between two equal values can swing out
  and return. The IR states a curve in steps from one value to the next, so the decoders put a
  key in front of the second one, at the same time and about a millionth away. A package made
  before that holds such a value still; import again to get it.
- **Constrained bones below another constraint:** up to 3.8 a bone that one constraint placed
  goes back to its animated pose when a later constraint moves a bone above it. From 4.0 it
  keeps its placement and moves along. Where a constraint places a list of bones in the world, 4.x
  works out each local transform at once and 3.8 after the whole list, which shows where a child
  is listed before its parent. `SpineIr::keeps_constrained` says which, for both (package format
  22; an older package of a 4.x source does not keep it, import again to get it).
- **Path constraints:** in 3.7 and 3.8 a fixed position on a path of constant speed grows with the
  path (times its present length over its authored one), and a bone without length leaves no gap.
  From 4.0 the position is used as it is and such a bone leaves the plain spacing. Percent spacing
  leaves its share of the path in both, except in 3.7 and 3.8 at a bone without length where the
  bones are scaled along the chain. The same flag says which. Before 3.7 the position did not grow
  either: the JSON decoder leaves out the authored length there. Fixed spacing was then the plain
  spacing for every bone, whatever its length or scale, unless the bones are scaled along the chain,
  and percent spacing with such scaling was multiplied by each bone's scale. Neither is done here;
  loading reports both.
- **New in 4.2:** physics constraints, keys that change a bone's inherit mode, and the
  skeleton's reference scale (100 where none is stated).
- **In JSON:** physics constraints are the root `physics` array, and `mass` is stored as its
  inverse. An animation's `physics` object is keyed by constraint name, `""` meaning all that
  have the value's global flag (`reset`: all). A value key without `value` is 0. Inherit keys
  are the bone timeline `inherit`. Skins may list `physics`.
- **Constraints of a skin:** 3.8 to 4.1 give a skin one list each for `ik`, `transform` and
  `path` (names in JSON, indices in binary), 4.2 also one for `physics`. The IR holds them as one
  list of kind and index per skin (`Skin::constraints`).
- **In binary** constraints and attachments pack their switches into flag bytes and leave out
  values at their default (an absent IK or transform mix is 0, unlike in JSON, where it is 1).
  A mesh states no triangle count (it is `2 * vertices - hull - 2` triangles) and writes its
  indices as varints, not 2-byte values. A linked mesh names its parent's skin by index, which
  the IR turns into the name. Event keys may leave out the string. An IK key's flag byte says
  how the span that ends at it is curved.
- **Binary against JSON, as the editor writes them** (harmless, in all 4.x versions): JSON leaves
  out `bendPositive` on one-bone IK, where the binary clears it and no solver reads it; `stepped`
  between two equal keys may be in one and not the other; skin bone lists may be ordered
  differently.
- **Betas:** the binary layout changed during the 4.2 beta, so a `-beta` file below 4.2.48 is
  refused. `4.2-from-4.3.39-beta` is taken for 4.2 written by a newer editor, which only the
  name says; no such file was at hand. Binary files of 4.3 and later are refused too.
- **Values that cannot be used** are reported, and both decoders replace them: a finite number
  outside the range of its setting by the nearest end of the range (a negative strength by 0, a
  rate of 300 by 255); a number that is not finite, a mass or reference scale of 0 or less, and a
  rate below 1 or not whole by the setting's default. A mass key without a value is one of them.
- **4.3** puts all constraints in one root `constraints` array. A file of 4.3 or later, or with
  that array, is refused as an unsupported version.

## Physics

From reading the 4.2 runtimes; the tests hold the numbers that follow by hand from the
formulas. Four official examples with physics were looked at by eye; nothing is compared with the
official runtime.

- **What is simulated:** the time the host passes to `update`, in steps of the constraint's own
  rate. The time left over waits for the next update. The speed of an animation does not
  change it. While paused the swing holds, and a move of the bone then causes none. A turn
  does, as in the official runtime.
- **At rest:** scrubbing to a time, the bounds of a new model and the sides of a crossfade show
  the bone where the animation puts it, without swing, wind or gravity. Exported frames of
  `preview` are scrubs too.
- **Our own choices:** at most one second is simulated per update; a changed skeleton scale (a
  mirrored character) starts the swing over; a constraint whose values stop being finite or
  pass 1e9 starts over and leaves the bone alone; settings out of range in a package are held to
  the nearest usable value (the decoders do the same with a source file, see above), except that
  an unusable reference scale counts as 100 and a rate of 0 as 60. `validate` reports all of
  them.

## Two-bone IK: stretch and uniform

From reading the reference runtimes, not compared with a real file.

- **Child y:** 4.0, 4.1 and 4.2 put the child at local y 0 whenever `stretch` is on; 3.8 only
  when the parent's x and y scale differ. `IkConstraint::stretch_zeroes_child_y` is set by the
  4.x decoders and clear for 3.x, 2.x and packages below format 21.
- **`uniform`:** in 4.x it also scales the parent's y; the 3.8 two-bone solver does not know it.
  The decoders before 4.x, and the package reader below format 21, clear it on two-bone
  constraints, so the IR's `uniform` means one thing. An older package of a 4.x source loses it
  too until imported again.
