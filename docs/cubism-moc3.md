# The MOC3 container, as reverse-engineered

MOC3 is Live2D Cubism's compiled model format. It is undocumented, and this
project decodes it with an independent parser rather than the proprietary
Cubism Core (`CLAUDE.md` §13.1).

This document records **what the format is**, separately from the code that
reads it, and — just as importantly — **how each claim was established**. A
reverse-engineered layout is only as trustworthy as its evidence, so every
section below says what would have failed had the reading been wrong.

The implementation is `crates/a2d-cubism/`: `moc3.rs` reads the container,
`eval.rs` poses a model, `emit.rs` turns a pose into renderer-neutral meshes.
The model those work on is `a2d-core`'s `ir::cubism::CubismIr`, which lives
there rather than beside the reader because a package stores it and `a2d-pack`
may not depend on a format crate. `a2d-pack`'s `cubism_io.rs` writes it into
`model.bin`, and `a2d-import`'s `unity_cubism` reconstructs both from a
bundle.

---

## 1. Container

```text
0x00  "MOC3"
0x04  u8   format version
0x05  u8   non-zero if the file is big-endian
0x06  ..   reserved through 0x40
0x40  u32[] section offsets
```

The offset table has no stored length: **the first offset marks where the table
ends**, so the table holds `offsets[0] / 4` entries minus the header words.

Every section is a flat array addressed by its offset. Sections are padded, so
the distance to the next offset is an *upper bound* on the bytes a section uses,
never its exact size. Nothing may be inferred from that distance.

Identifiers are fixed 64-byte slots, NUL-padded.

Format versions seen so far append sections rather than reorder them, so a
version above the highest checked is read on the same layout rather than
refused. Reading is bounds-checked throughout, and every declared count is
validated against the bytes actually present before anything is allocated — an
unvalidated count once turned a single corrupted byte into a 51 GB allocation.

## 2. Section indices

The table is positional, which is what makes the format addressable. Indices
used by the parser:

| # | Contents | | # | Contents |
|---|---|---|---|---|
| 0 | counts | | 50 | parameter ids |
| 1 | canvas | | 51 | parameter maximums |
| 3 | part ids | | 52 | parameter minimums |
| 9 | part parent (`u32`, max at a root) | | 53 | parameter defaults |
| 11 | deformer ids | | 54 | parameter repeat flag (`u32`, 0 or 1) |
| | | | 55 | parameter decimal places (`u32`, not read) |
| 16 | deformer parent | | 56 | parameter binding begin |
| 17 | deformer type (0 warp, 1 rotation) | | 57 | parameter binding count |
| 18 | deformer index within its type | | 59 | warp keyform opacity |
| | | | 60 | warp keyform position offsets |
| 19 | warp keyform binding | | 61 | rotation keyform opacity |
| 20 | warp keyform begin | | 62 | rotation keyform angle |
| 21 | warp keyform count | | 63 | rotation keyform origin x |
| 22 | warp grid points | | 64 | rotation keyform origin y |
| 23 | warp divisions A | | 65 | rotation keyform scale |
| 24 | warp divisions B | | 71 | keyform positions |
| 25 | rotation keyform binding | | 72 | parameter binding refs |
| 26 | rotation keyform begin | | 73 | keyform binding begin |
| 27 | rotation keyform count | | 74 | keyform binding count |
| 28 | rotation **base angle** | | | |
| 33 | drawable ids | | 75 | parameter key begin |
| 34 | drawable keyform binding | | 76 | parameter key count |
| 35 | drawable keyform begin | | 77 | parameter keys |
| 36 | drawable keyform count | | 78 | vertex UVs |
| 40 | drawable parent deformer | | 79 | vertex indices |
| 43 | drawable vertex counts | | 87 | draw-order object list (the tie-break order, §6) |
| 44 | drawable vertex offsets (floats) | | 90 | glue ids |
| 45 | drawable index offsets | | 91-100 | glue, see below |
| 46 | drawable index counts | | | |
| 68 | drawable keyform opacity | | 69 | drawable keyform draw order |
| 39 | drawable part index | | 41 | drawable texture index |
| 42 | drawable flags (**bytes**) | | 47 | drawable mask begin |
| 48 | drawable mask count | | 80 | drawable mask list |
| 70 | drawable keyform position offsets | | 105-151 | keyform colours and blend shapes, see §6a |

Sections 17 and 18 together name every warp and every rotation exactly once. The
declared counts agree with that and all eight real models loaded satisfy it. The
readers refuse a file that breaks it: a grid is worked out per deformer, so a
shared one would let a file ask for far more memory than it stores.

Draw-order groups, sections 81 to 88, sit beside it. Per group (count slot 18):

| # | Contents |
|---|---|
| 81 | group object begin (into the flat object arrays) |
| 82 | group object count |
| 83 | art meshes in the group's subtree (part objects not counted; seen on the grouped model) |
| 84 | group maximum draw order |
| 85 | group minimum draw order |

Per object, across all groups (count slot 19):

| # | Contents |
|---|---|
| 86 | object type: 0 art mesh, 1 part |
| 87 | object index: the drawable (or part) it names |
| 88 | object self index: the group a part object opens, -1 for none |

Only 81, 82, 86, 87 and 88 are read; 83 to 85 are not needed to paint. The reading is
positional, taken from an independent MIT-licensed MOC3 reader's section table,
and its indices agree with every index this document established on its own.
Sections 84 and 85 equal the maximum and minimum of section 69 over the whole
model on all six real models measured, which fits the grouping reading.

A wrong index here fails loudly rather than returning a plausible model: each
section is required to hold exactly the declared number of well-formed entries.

### How the drawable side tables were identified

| # | Width | Contents | How it was established |
|---|---|---|---|
| 39 | u32 | part index per drawable | `u32::MAX` for none; the values group exactly as the part names do — every eye mesh shares the part named `eye`, every front-hair mesh the one named `hair_front` |
| 41 | u32 | texture index per drawable | all zero on the single-page models seen; a later two-page model holds 0 and 1, and each drawable is drawn from the page it names |
| 42 | **byte** | drawable constant flags | one byte per drawable; only two values occur, 4 on 529 meshes and 6 on 39. Bit 2 is double-sided and bit 1 multiply-blend — the meshes carrying 6 include one the model itself names as a shadow |
| 47 | u32 | first clipping mask per drawable | a running offset |
| 48 | u32 | clipping mask count per drawable | begin plus count equals the next drawable's begin for **all 567 adjacent pairs**, and the last lands exactly on count slot 17 — the same closure argument that fixed the drawable tables |
| 80 | u32 | the flat mask list, as drawable indices; `u32::MAX` for a mask that is not in the file (see Clipping masks) | the only section in three models whose length matches count slot 17 and whose every entry is a valid drawable index. Then confirmed by meaning rather than by shape: it clips `eye_r01` and `eye_r02` to `eye_r03`, which is an iris and a highlight clipped to their own eye white |
| 70 | u32 | drawable keyform position offsets | the offsets the padding rule of §3 already predicts, stored explicitly; useful as a cross-check |

Section 42 is a **byte** array, not a word array. A scan that assumes four-byte
entries walks straight past it, which is why it was missed on the first pass.

Sections 4 to 9 are per *part*: 5 is the identity, 4, 6, 7 and 8 are constant on
every model seen, and 9 is the parent part index with `u32::MAX` at a root.
Notably **none of them orders the parts**, which matters for §6. The full part
layout is under "Parts" in §6.

### Glue: sections 91 to 100 and count slots 21 and 22

A glue stitches vertex pairs of two meshes that hang off unrelated deformer
chains. Authoring tools use it where one surface was split into several meshes
(a torso skinned in two pieces, cloth cut along a seam). Section 90 holds the
ids and count slot 20 the number of glues; the rest was located by the same
closure arithmetic as everything else.

| # | Width | Contents | Per |
|---|---|---|---|
| 91 | u32 | keyform binding index | glue |
| 92 | u32 | keyform begin, into section 100 | glue |
| 93 | u32 | keyform count | glue |
| 94 | u32 | mesh A, a drawable index | glue |
| 95 | u32 | mesh B, a drawable index | glue |
| 96 | u32 | pair-list begin, into sections 98 and 99 | glue |
| 97 | u32 | pair-list entry count, always even | glue |
| 98 | f32 | weights | pair-list entry |
| 99 | **u16** | vertex indices | pair-list entry |
| 100 | f32 | glue keyform intensities | glue keyform |

Count slot 21 is the total number of pair-list entries and slot 22 the total
number of glue keyforms. Entries come in twos: entry `2p` is the vertex on mesh
A and its weight, entry `2p + 1` the vertex on mesh B and its weight. Section 99
is `u16`, like the drawable index table in 79, not `u32`.

What established it, on one real model with 122 glues:

* Every section's size fits its declared count, and each glue's begin plus
  count equals the next glue's begin, ending exactly on slot 21 (2008 entries)
  for the pair lists and on slot 22 (122) for the keyforms.
* Every pair-list count is even, and every vertex index lies inside the mesh it
  indexes — all 1004 pairs.
* At the default pose, the two vertices of every one of the 1004 pairs
  **coincide exactly** (gap 0 on all 122 glues). A misread table would not do
  that.
* The two weights of every pair sum to one.
* The section order agrees with the community-published MOC3 layout, which also
  agrees with every index already pinned above.

**The application rule**, verified by rendering rather than by a reference
runtime. With `I` the glue's intensity, blended from its keyforms through its
keyform binding exactly as any other element's keyforms are, and both positions
read before either is written:

```text
A' = A + (B - A) * weight_a * I
B' = B + (A - B) * weight_b * I
```

Applied after every drawable has been carried up its deformer chain, before the
y flip. Without it, posing from parameters alone (no motion) opens a transparent
gap of about 0.011 units between two torso meshes at a single parameter value,
and the worst gap over all five of that model's motions is 0.0126 units. With it
the gap is closed to float noise.

Not yet exercised by any model seen: an intensity other than 1 and a binding
with more than one keyform. The synthetic tests cover both by construction.

**Weights need not sum to 1.** On the first real model every pair did, but on
two of three models measured some pairs sum below 1 (down to 0 for a fully
released pair). The Cubism Editor lets an artist partly or fully "release"
glued vertices (<https://docs.live2d.com/en/cubism-editor-manual/glue>), so
such a pair is meant to stay open: with intensity `I` its gap after glue is
`|1 - I(wa + wb)|` times its gap before, whichever weight belongs to which
mesh. That is a feature of the data, not a decoding error; the real-asset test
checks it as an identity rather than asserting closure.

**A vertex can be in two glues.** One was seen in one model (a vertex of a
chain mesh named by two neighbouring glues). Glues apply in file order, each
seeing the earlier result; no one-pass order closes both glues there (file
order leaves 0.024 canvas units on the first, reverse order 0.062 on the
second, simultaneous reads 0.006 and 0.061). The order is a guess and is pinned
by a synthetic test marked unverified.

**Which weight belongs to which mesh** is supported, not settled. A pair's
share `wa / (wa + wb)` rises along the line from mesh A's rest centroid to
mesh B's in all 282 glues (across the three models) whose weights vary and in
none the other way, and swapping the weights increases triangle flips caused by
glue (from 0 to 43 over motions on one model). That is evidence from seam
geometry, not a reference runtime.

**Hidden partners.** A glue is applied whatever the opacity of either mesh,
and no opacity rule is added to it. The glues that once looked wrong, with a
visible mesh pulled by up to 0.6 canvas units towards a transparent partner,
were pairs of alternate pieces that the artist hides by fading a deformer; see
"Deformer opacity" in section 6. Once that fade reaches the drawables, the
pre-glue gap of every pair whose two meshes are both shown is under 0.1 canvas
units. A glue toward a mesh that is only partly faded still pulls a visible mesh
by more than 0.005 canvas units during a crossfade (largest seen 0.29, at an
opacity of 0.06), which is taken as authored.

## 3. What was confirmed, and against what

Each of these was checked against something independent of the guess itself.

**Counts and identifiers — checked against Unity.** These bundles carry the
Cubism Unity integration's own components beside the MOC3: one `CubismPart`,
`CubismDrawable` or `CubismParameter` object per element, each named for its
identifier. Comparing the two sides matched exactly on both the counts (195
parts, 601 drawables, 849 parameters) and on every identifier string in all
three sets.

**Which array is minimum, maximum, default.** Three unlabelled float arrays.
Only one assignment satisfies `min <= default <= max` for all 849 parameters,
and the result is textbook Cubism: `ParamAngleX` spans ±30, `ParamEyeLOpen`
runs 0 to 1.2 with a default of 1.

**Canvas field order.** Settled by the origin being exactly half the size.

**Drawable tables — checked by arithmetic that has to close.** The per-drawable
offsets are cumulative, so each must equal the previous plus its own size, and
the last must account for exactly the totals the count table declares. On a real
model both close exactly, and all 27756 triangle indices land inside their own
mesh.

**The keyform pool's division — checked by prediction, not by fitting.** Walking
the pool — warp deformers first, each keyform padded to a multiple of eight
points, then drawables under the same rule — reproduces every one of the 9554
stored offsets and ends precisely on the declared total. A wrong padding rule or
a wrong ordering misses on the very first deformer. Blend shapes' keyforms
follow all of these (§6a).

**Warp grid orientation.** Two division counts arrive with nothing to say which
is rows and which is columns, and for a square grid it cannot matter. Reading
every non-square grid across six models both ways settled it: with
`divisions.1 + 1` points to a stored row, 713 of 729 grids are perfectly
monotone lattices and most of the rest are coherently mirrored; the other
reading interleaves rows and leaves not one grid monotone.

**A correction, and a caution about determinants.** These coordinates were once
read the other way round — pairs swapped, angles negated, the lattice
transposed — on the strength of a determinant argument that turned out to be
backwards. The argument was: a drawable's mesh is the same shape in uv space as
in canvas space, so only a mirror flips the sign of the map between them, and
one mirror must be expected because texture rows run down while `y` runs up. The
second half is wrong for this pipeline: `a2d-unity` **flips Unity's bottom-up
rows** when it decodes a `Texture2D`, and that flip is what makes the two axes
agree. A correct model therefore fits *positive*, not negative.

Two lessons are worth keeping. A determinant detects a mirror and **nothing
else** — it is blind to rotation, so it can never confirm that a model is the
right way up. And a convention argued from first principles is worth less than
the same argument checked against the code that actually runs: the row flip was
forty lines away and had been read, and was still forgotten.

What no measurement here settled was whether the character is upright. It is
not: this one is drawn reclining, head to the right, which is why every attempt
to assert that a face should be level produced a wrong answer.

Anything not on this list is left unparsed rather than guessed at. The raw
section table is exposed so later work can extend the parser without
re-deriving the frame.

## 4. There is no resting pose in a MOC3

A drawable's coordinates are not stored. They are produced by blending that
drawable's keyforms according to the current parameter values, and the result
is in the space of whatever deforms the drawable — not in canvas space. A MOC3
therefore cannot be drawn without evaluating it.

### Parameters to keyforms

Each element (warp, rotation, drawable) names a *keyform binding*. A binding
lists one or more axes; each axis is a *parameter binding*, which names a
parameter and a strictly increasing list of keys.

The element's keyforms form a grid with one axis per binding, so the keyform
count equals the product of the axes' key counts — an identity checked on parse
for every element.

Evaluation is a multilinear blend: locate the parameter's value between two
adjacent keys on each axis, then blend the surrounding keyforms. Values outside
the key range clamp rather than extrapolate.

**A deformer or drawable is shown only while every parameter it follows is within
its keys**, and a deformer that is not shown hides everything below it. The keys
need not cover the parameter's range: of 133,947 axes in 271 models, 4,228 do
not, and 2,751 leave the parameter's default outside, so without this rule parts
that belong to other states are all drawn at once.

*What established it:*

* Live2D's editor manual says that an object with one key is displayed only at
  that key's value, and that to keep it displayed over a parameter's whole
  movement it needs keys at both ends. It says nothing more about objects with
  several keys.
* The models are built on it. One arm has eleven hands, each with a single key,
  at 1, 2, ... 11 of the same parameter; frame-by-frame effects key each picture
  at its own number, 30 in one model. Elements with several keys follow the same
  plan: one effect is keyed from 0 to 1, 2 to 3, 3 to 4 and 4 to 5.
* The motions are too. Where a parameter has several such one-key states, its
  curves jump: 74,573 stepped changes against 2,124 smooth ones, over 59 models.
* Drawn by this rule, 94 of the 271 models change in the first second of their
  idle. In the 14 looked at, third legs, stacked hands and effects that covered
  the character are gone, and nothing that belongs there is missing.

It has not been compared with the official runtime. Two points are choices made
here. A value up to 0.0015 beyond the end key still
counts, because keys and motion values are both stored to three decimals and one
real motion holds 1.001 for a key at 1; a few motions hold values 0.003 or 0.004
off a one-key state, which stays hidden. And only drawing stops: a hidden mesh
still clips and still takes part in glue, held at its end key's shape. Glue
intensities, part draw orders and blend shapes also hold their end key.

A crossfade between two motions would lead such a parameter through values where
no state shows. So where one element shows only at the outgoing value, another
only at the incoming one, and somewhere on the way none that changes shows, the
value changes over half way through the fade instead of blending. Pieces of a
limb that hand over to each other still blend. That is this player's rule: the
motions ask for a cut.

A parameter also changes over half way where elements follow it but none in
sight: neither when the fade begins, nor in the incoming motion half way through
it. Such a parameter often plays an effect once from one end to the other and
rests, unseen, at both; blending from one rest to the other would play all of it
within the fade. The look at half way is there because many motions bring a part
in a frame after their start, and its place would otherwise jump while it shows.
Masks and glue partners of what shows, hit areas, and whatever moves physics or
a part's draw order count as in sight. This is this player's rule too.

It was measured on 7,200 crossfades of 0.2 seconds between the resting motion and
every touch motion of 271 real models, both ways, against each motion alone. The
area of parts that neither motion shows, summed over the frames, fell by a third.
In all but two, no part that a motion shows at over a tenth opacity moves in one
frame over twice as far as before, steps below a twentieth of the canvas height
aside; in those two one parameter switches while another that shares the part
still blends. In the eight cases traced, what still flashes hangs on a parameter
that also moves something in sight, often the whole scene.

**Keyform ordering is first-axis-fastest.** With axes `[A, B]`, keyform index is
`i_A + i_B * len(A)`.

*What established it:* an additive fit over each element's keyform values. A
rig's keyform grid is close to additively separable — each parameter
contributes its own offset — so fitting `v[i][j] ~ mu + r_i + c_j` and reading
off the residual says which reshape is the real grid. The comparison is fair in
a way an earlier smoothness argument was not: an `a x b` additive model and a
`b x a` one have the *same* number of free parameters over the *same* number of
samples, while counting neighbour pairs gives unequal axes incomparable totals.

Across the six models, 122 of the 128 decidable two-axis grids and all six
decidable three-axis grids come out first-axis-fastest, by a mean margin of
0.38 against 0.06 for the six exceptions. Grids whose axes are all the same
length decide nothing — the two reshapes are transposes of one another and the
fit is identical — which is why the earlier reading survived: it was checked on
a model where the informative case was never isolated.

One element settles it on its own without any statistics. A root rotation
deformer bound to a four-key axis and a five-key axis carries twenty keyforms
whose origins change with a period of **four**, not five, and whose x sweeps
monotonically within each group of four. The fastest axis has four keys, and
four is the length of the first axis.

### The deformer chain

Deformers form a forest; a drawable names one parent deformer and inherits the
chain above it. There are two kinds.

A drawable need not name a deformer at all: section 40 stores `0xFFFFFFFF` for a
mesh parented straight to the model root, and such a mesh is already in model
space. This is the same "none" sentinel used by a deformer's own parent
(section 16) and by a drawable's part (section 9), so it is the format's general
convention rather than a special case here.

*What established it:* reading the field as a plain index rejected two of the
six real models available, each naming deformer 4294967295 out of 220 and 456
respectively. Both load once the sentinel is honoured, and the meshes concerned
are ones with nothing above them to inherit. The failure is loud rather than
subtle only by luck — the value is far out of range, so it tripped a bounds
check instead of deforming something quietly.

A **warp deformer** is a grid of control points, stored row-major with
`divisions.1 + 1` points to a row. Its children live in the grid's unit square, and
posing a point is a bilinear lookup.

*The older conversion.* Files of version 1, and single warps of later files, do
not look a cell up bilinearly: each cell is two flat triangles, split along the
diagonal from its top right to its bottom left, as the ring cells below are.
With `(s, t)` the position in the cell and `a`, `b`, `c`, `d` its top left, top
right, bottom left and bottom right corners, `s + t <= 1` gives
`a + (b - a)s + (c - a)t`, and the rest `d + (c - d)(1 - s) + (b - d)(1 - t)`.
Section 101 says which warps these are (section 6a).

*What established it:* the artwork at the default pose again: posed points
against an affine image of their texture coordinates, pairs of glued vertices
that should meet, and child grids that should be even. Counted are the cases
that fit exactly one rule to under 0.005 pixels, with the next at least 20 times
worse and over 0.05 pixels:

| warps | bilinear | split top right to bottom left | split top left to bottom right |
|---|---|---|---|
| version 1 | 20 | **56** (in 17 files) | 3 |
| flag 0 | 15 | **9** (in 4 files) | 0 |
| flag 1 | **1,076** | 14 | 22 |

Meshes below warps of both kinds are left out (10 bilinear, 1 split). By file, flag
0 has the split in 4 and the bilinear rule in 2, 13 of its 15 cases in one of them.
In one file that holds both flags, the meshes under flag 1 fit the bilinear rule (5)
and the one under flag 0 fits the split. That flag 0 selects the same rule as
version 1 rests on this and on Live2D's manual, which says there are two
conversions, that 3.3 changed it and that the old one can still be chosen. That
some artwork of version 1 and flag 0 fits the bilinear rule is taken to mean it was
drawn under the newer conversion and switched later; such artwork is now posed up
to about 2 pixels off the picture it was cut from. Not compared with the official
runtime.

*Outside the square* (meshes often overhang their deformer) the rule is another:

- The grid's four corners give an even frame: its middle is their average, its
  two axes the average of the top and bottom side and of the left and right side.
- Two widths of the square away and further, a point goes where that frame puts
  it. The rest of the grid does not matter there.
- In between lies a ring of cells: one for each border cell, with two corners on
  the grid's border and two on the frame at distance 2, and one at each corner of
  the square. Every ring cell is split into two flat triangles along the diagonal
  from its top right to its bottom left (right along the grid's rows, down along
  its columns), also around a warp that is bilinear inside.

*What established it:* the artwork. At the default pose many meshes still are the
flat picture they were cut from, so their posed points are an affine image of
their texture coordinates. In meshes partly outside their warp whose inside
points fit such an image to under 0.003 pixels, that image says where the outside
points belong. Meshes that are even in the grid's own coordinates (to 1e-4) are left
out: they were never fitted to the bent grid, and more than one rule reproduces
them. Over 271 models that leaves 327 points where the candidates below differ by
more than 0.3 pixels:

| rule outside | right to 0.03 pixels |
|---|---|
| edge cells extended (used here before) | 0 |
| ring at distance 2, bilinear | 104 |
| ring at distance 2, split top left to bottom right | 73 |
| **ring at distance 2, split top right to bottom left** | **300** |

Those 300 points are on 49 meshes of 25 models; the old rule was up to 244 pixels
off there. The other 27 points, on 5 meshes, fit none of the rules. The distance
comes from the same points: with 1.9, 1.98, 2, 2.02 and 2.1 instead, 157, 264, 300,
265 and 165 of them are right.

*Where this is thin:* only one of the 300 points lies beyond the ring and none
between distance 1 and 2, and 17 are in the corner cells, none of those at the top
right.

A **rotation deformer** is a rigid frame: origin, angle in degrees, uniform
scale, opacity. It also carries a **base angle** — section 28, one float per
rotation deformer, constant rather than per keyform — and the frame's real
angle is the base plus whatever the keyforms blend to. Posing a point is
`origin + R(base + angle) · (point · scale)`.

*What established the base angle:* rendering. Without it, one model of six
posed its character a quarter turn over and outside her own canvas while the
scenery beside her — parented to the model root rather than to a deformer, and
so untouched by the chain — stayed exactly where it belonged. That split is
what made it findable: two halves of one file disagreeing about where the model
is. Adding section 28 to the blended angle puts her upright, seated at the
furniture the scenery draws, and does the same for the other five: it corrects
poses in all of them, including ones that had looked right.

The section is one float per rotation deformer, padded, in degrees, spanning
±360, and non-zero on 26 to 215 of the deformers in each of the six models — it
is ordinary data, not a rare special case. Reading it is optional: a layout
without it leaves every base at zero, which is exactly how the chain behaved
before the field was identified.

Deformers are resolved parents first, from the root down, and a drawable is then
carried through its resolved parent alone (section 4).

### Which way is up

**A MOC3 stores y running down the canvas**, the way an image's rows do. Every
space in the file agrees on this — keyform points, deformer grids, rotation
origins — so nothing inside the format needs converting; the flip belongs at the
boundary where a posed model leaves `formats/`, and `Moc3::pose` is where it is
applied.

*What established it:* not an argument from conventions, which got this wrong
once already. The Spine path is known to render upright, so the sign it produces
for the map from a mesh's texture coordinates to its posed positions is the
convention the renderer and texture pipeline actually implement. Measured the
same way on both:

| path | meshes | determinant positive | negative |
|---|---|---|---|
| Spine, 8 real rigs | 1276 | 3 | **1273** |
| Cubism, 6 real models | 1797 | **1771** | 26 |

The two disagree, and the Cubism models rendered upside down. Which side was
inverted — the positions or the texture coordinates — was settled the same way:
negating position y renders a coherent upright model, while flipping uv `v`
satisfies the determinant equally but shreds the art across meshes.

The earlier reasoning held that the sign should be positive because `a2d-unity`
flips Unity's bottom-up rows when it reads a `Texture2D`. That flip is real; the
conclusion drawn from it was not.

### How deformers compose

Deformers are resolved into canvas space **parents first**; a drawable is then
carried through its resolved parent only.

- **Warp.** Its grid is carried through its parent, so the lookup lands in
  canvas space. It adds no scale: its total scale is its parent's, one at the
  root.
- **Rotation under a rotation.** Origin through the parent, angles add, scales
  multiply.
- **Rotation under a warp.** Only a *position* and an *angle* come from the
  warp. The origin goes through the warp; the turn is the direction of a short
  probe along the warp's own up axis (`0.1` of its unit square, retried from
  the other side and shorter, up to ten times) against where an unbent warp
  would point it. Total scale is the parent's times the rotation's own. **A
  warp lends no scale**, and everything beneath the rotation stays rigid.
  If the warp is squashed so flat that no probe has a direction, the rotation
  keeps its origin and its own angle and the model keeps posing.

A point in a rotation's frame lands at `origin + R(angle) * (p * total scale)`,
where a rotation's total scale is the product of every rotation scale above it.
The root rotation is the pixels-to-units bridge: its scale is the reciprocal of
the canvas's pixels-per-unit (`0.00026192` against 3792 px/unit, reciprocal
3818, on one model).

**Evidence.**

- The Cubism Editor manual, on a warp parent with a rotation child: moving the
  warp's control points makes the rotation and its children "move and rotate
  rather than deform".
- *Texture proportions.* A rigid mesh -- one keyform, hung off a rotation -- is
  an exact similarity of its texture layout. Posed under this rule it stays
  one to within `1e-5` on three real models, across every sampled frame of
  every motion. Under the previous rule (a per-axis unit taken from the warp's
  bounding box, children pushed through the warp's bilinear lookup) a hem
  panel was 4.2:1 against its texture, and fabric strands pumped between about
  0.5 and 3.4 times their size within one motion.
- *Twin meshes.* Models carry identical local meshes on two independent chains
  (one through several warps and rotations, one under a root warp). Their posed
  sizes agree exactly under this rule and differed by up to 14% under the old.
- Glue closure at rest never got worse (a model's closed glues: 97 -> 98 of
  121; others unchanged).

An earlier version of this section said the exchange rate between a warp and a
rotation under it was the warp's grid extent, and that forcing the rate
isotropic "changes no model measurably". The second claim was false: on one
model it takes a hem panel from 4.2:1 to 1:1. What the earlier reading got right
is the observation it started from -- a rotation sitting at `(0.501, 0.500)`
under a warp, dead centre of the unit square, with its own child back at
pixel-sized coordinates. The origin is a position in the warp; the child lives
in the rotation's own space. What it got wrong was inferring that the warp
rescales that space.

Canvas fit could not have caught this: the old rule landed every drawable
inside its canvas. Only the texture could.

## 5. Stored defaults are not display values

A MOC3's parameter defaults are the values the *rig* rests at, not necessarily
the values a model is shown at.

One model of six ships a zoom parameter running 0 to 10 whose stored default is
8. That drives the root deformer's scale between two keyforms differing sixfold,
so at its own defaults the model comes out about five times too large: geometry
spanning 4.57 by 4.79 against a canvas of 1.00 by 1.35, with an ordinary
canvas-wide backdrop sheet measuring four and a half canvases across.

Wound back to 0, the same model measures 0.91 by 0.96 — a clean fit — and every
drawable is ordinary.

The display values live on the Unity side, one `CubismParameter` component per
parameter (a bundle with 350 parameters, 155 parts and 667 drawables carries
1177 GameObjects). **Recovering them belongs to the importer**, which is the
only layer allowed to know anything source-specific (`CLAUDE.md` §2).

Until that exists, a viewer should frame the **canvas** rather than the posed
geometry. The canvas does not move, so one mis-scaled drawable cannot shrink
everything else to nothing.

## 6. Opacity, draw order, and why a face can come out with no eyes

Two per-keyform tracks sit beside the coordinates and blend by exactly the same
weights.

**Opacity** (section 68) is one float per drawable keyform. On the models it was
identified on every value is inside `[0, 1]`; later ones go beyond it (below),
and a blend shape's keyforms hold differences (section 6a). Cubism hides a part by taking it to zero opacity rather than by
removing it, so a decoder that paints every drawable opaque covers whatever
should have shown through. A fully transparent drawable is not emitted at all.

**Draw order** (section 69) is the artist's per-drawable value and the thing
motions animate. Across six real models it runs 200 to 1000, most values at a
resting 500. It is blended with the same weights as the coordinates, and the
paint order is derived from it:

1. each drawable's blended draw order is rounded to the nearest integer
   (non-finite counts as 500);
2. drawables are painted back to front in ascending order;
3. drawables with an equal value are ordered by position in the draw-order
   object list (section 87): the earlier entry paints first.

Drawables the list does not name go last. Rounding rather than truncating
matters: the weights sum to one only within float error, so a resting 500 can
blend to 499.99997, and truncation would invent a reorder on a model whose draw
orders never vary.

What established it: the Unity renderer component serializes the render order
the official Cubism Core reported when the prefab was built. On four real
models those values form a permutation of `0..n`, and the rule above, evaluated
at the model's default parameters, reproduces them **exactly** — every pair of
drawables agrees (67,528 / 108,345 / 230,181 / 5,151 pairs). The alternatives
fail on the same data: section 87 painted as given differs in 362, 466, 0 and
101 positions; ties reversed in 362, 464, 678 and 90; ties by drawable index in
348, 465, 677 and 92. Ties are not rare — at defaults most adjacent steps along
section 87 are equal draw orders — so the tie direction is heavily exercised.
Two further real models carry renderer values that are not permutations (stale,
from another revision of the model), so the rule is unchecked on them.

Section 58 holds a per-part draw order on the same scale. It takes effect only
for a part that is a draw-order group; see "Draw-order groups" below.

### Draw-order groups

A part can be a group: it and everything in it are painted as one layer. The
rule, as implemented:

1. group 0 is the root; a group holds art meshes and part objects;
2. within a group, objects sort by rounded draw order, lowest first; ties go by
   list position, the earlier one painted first;
3. an art mesh sorts on its own draw order (section 69), a part object on the
   part's (section 58, blended through the part's keyform binding, sections 4 to
   6);
4. a part object is then replaced, in place, by the sorted objects of its group.

A model with one group and only art meshes is the flat list of the rule above.
The groups are used only if every drawable is listed exactly once, every group
but the root is opened exactly once and reached from the root, and every part
has one finite draw order per keyform. Otherwise the model paints flat and the
load note says what was wrong.

*Stated by a source* (the Live2D Editor manual): a grouped part behaves as one
layer and the orders inside it are local; the part's own draw order (default
500, can be keyed) places it; of equal values, the one higher in the Parts
palette is in front.

*Seen in a real file* (one grouped model, MOC3 version 1: 24 groups, 23 part
objects among 252, 229 drawables): each drawable is listed exactly once and the
23 part objects map one-to-one to groups 1 to 23; 16 of those parts have a keyed
draw order; section 83 equals the number of art meshes in the group's subtree,
and sections 84 and 85 the range of the keyform draw orders of its direct
objects (all 24 groups). Rendered, the grouped order differs from the flat one
in most sampled poses, and a hand that the flat order painted behind the body
is in front. The numbers fit too: one leg's part is keyed 238 or 232 by a parameter
whose name ends in `Layer`, the other leg's meshes lie in the root at 234, and
motions switch the value while the legs cross. Only a part placed by its own
order (section 58) among the root's meshes makes that switch do anything; the
leg's own meshes stay at 238 to 254 throughout.

*Inferred*: that list position, ascending, is what the manual's palette order
becomes in the file (it matches the flat case, verified above); that a part's
blended order is rounded like a drawable's. **Unverified**: groups more than one
level below the root (the file has none, so nesting beyond that rests on the
manual and on synthetic tests), the rounding of a fractional part order (every
part keyform in the file is an integer), and any comparison with the official
runtime.

### Deformer opacity: sections 59 and 61

Every deformer keyform carries an opacity as well: section 61 for rotations
(read alongside their angle and origin) and **section 59 for warps**. Section 59
is identified like section 68: exactly one float per warp keyform (count slot 7
equals the number of warp keyforms, and the room before section 60 holds that
many floats after padding), every value inside `[0, 1]` on the models it was
identified on (ordinary keyforms only; section 6a), only two or three distinct values per model, and a few dozen to a
hundred and forty zeros. In a later set of 271 models two hold values outside
that range: -0.088 to 1.091 on four rotation keyforms of one, 1.0000001 on eight
warp keyforms of the other. Drawable keyforms (section 68) range from -0.21 to
2.0 there. So such a value is not damage: only a non-finite one is refused, and a
deformer's blended opacity is clamped to `[0, 1]` before it is multiplied on.

One rotation keyform in those 271 models has no origin (NaN). Its opacity is 0
and nothing hangs off the deformer, so it says nothing about what Cubism does
with one; it is read with the origin of another keyform of the same deformer, and
reported. A missing origin anywhere else is refused.

The rule, as implemented: a deformer's opacity is its blended own opacity times
its parent's, so it is the product of every ancestor's; a drawable shows its own
blended opacity times its parent deformer's. Geometry, glue and masks do not
change, and a drawable whose deformer is transparent still works as a mask, as
a transparent drawable always did.

What established it:

* The Live2D Inspector manual says a deformer's opacity changes the opacity of
  the art meshes that belong to it, and the modeling menu's "apply deformer to
  child elements" folds a deformer's opacity into its children.
* Real models hide alternate pieces this way. At rest, 91, 33 and 280 drawables
  are hidden across the three models measured, against 26, 2 and 52 by their own
  opacity alone. Rendered without the rule, a model shows duplicate hands,
  lanterns and shawl or ribbon variants stacked on the intended ones; with it,
  one of each.
* It explains the glue gaps: the pairs that drifted by up to 0.6 canvas units
  were alternate pieces hidden this way, and with the rule the worst pre-glue
  gap while both meshes of a glue show is 0.042, 0.012 and 0.089.

What is not established: whether ancestors combine by multiplication (rather
than a minimum, or only the direct parent counting), which rests on the manual's
wording and the renders; how a partial opacity between 0 and 1 should look,
which no reference was compared against; and the deformers' visibility and
enabled flags (sections 13 and 14, and 37 and 38 for drawables), which are not
read. A part's opacity multiplies on top; see "Parts" below.

### Parts: sections 2 to 9, 15 and 58

| Section | Type | Per part | Established by |
|---|---|---|---|
| 2 | u32 | runtime space | order of the part block in the open-source `moc3` crate's layout; not read here ("not read") |
| 3 | string | part id | read and used (`part_ids`) |
| 4 | u32 | keyform binding index | the same crate; read for grouped parts. On the six flat models it names a binding with no axes; the grouped model keys it |
| 5 | u32 | keyform begin | the same crate; the identity on all six; read for grouped parts |
| 6 | u32 | keyform count | the same crate; 1 per part on all six, and count slot 6 equals the part count (the grouped model has more keyforms than parts) |
| 7, 8 | u32 | visible, enabled | the same crate; 1 on every part of all six |
| 9 | u32 | parent part, `u32::MAX` at a root | the crate, and independently here: every index is in range and the trees are shallow (depth 0 to 3, up to 33 roots) |
| 15 | u32 | (per deformer) the part it belongs to | the crate (13 and 14 being its visible and enabled flags, as noted under Deformer opacity above); in range wherever set, `u32::MAX` on a handful of deformers per model |
| 58 | f32 | (per part keyform) draw order | see "Draw-order groups" |

**A part keyform holds a draw order and nothing else.** The `moc3` crate's
part-keyform layout has only section 58, and the real models agree (one keyform
per part on the flat ones). As supporting evidence only, section 59 directly
after it is already the warp keyforms' opacity, so nothing sits between them. In
a MOC3 a part's opacity is therefore not stored; it is a value set at run time,
here by a motion's part-opacity curves.

#### Part opacity

The rule, as implemented:

1. a drawable's opacity is its own blended opacity, times its deformer chain's
   (above), times the product of the part opacities from its own part
   (section 39) up the parents of section 9, each clamped to 0..1;
2. the part a deformer belongs to (section 15) plays no role;
3. masks are unaffected: a mesh at zero still masks;
4. a part starts at 1 and returns to 1 when no playing motion keys it; a
   crossfade weighs it as it weighs a parameter;
5. part curves are kept apart from parameter curves, since a part and a
   parameter may share an id. Fade motion data keeps one flat id list, so there
   an id that names both drives both.

A section 9 that is absent, runs past the file, names a parent out of range or
contains a cycle is reported, and the model is then read as having no parents.
The bundles and loose files examined give it in the form described.

*Stated by a source*: opacity on a parent part applies to its children and is
clamped to 0..1 (Cubism Core API reference); masks ignore it (Core API
reference, Editor manual); the Unity components bind a motion's curve directly
to the part's opacity and fade it with the parameters' formula, matching fade
data's ids against parameters and parts (SDK for Unity source). The Native SDK
instead writes a parameter named after the part, which only a pose file turns
into opacity; that route is taken for the parts a pose names ("Poses" below).

*Seen in a real file* (one model with 14 motions that carry part curves, loaded
from `model3.json`): the curves hold only 0 and 1; several switched parts have
no meshes of their own, only child parts, and with inheritance the alternate
arm and prop variants are hidden in the rendered motions.
The motion checked closely swaps its two arm variants at the moments when the
arm's angle parameter holds it behind the body, so neither swap shows.

*Inferred*: that the factors multiply (the file only uses 0 and 1); that the
starting value is 1 (the Unity prefabs of the six bundled models store 1); that
a part returns to 1 after a motion (the Unity SDK can keep the last value, which
would hide for good a part that one motion only ever keys to 0); that a
deformer's part is irrelevant.

*Unverified*: values between 0 and 1, how a crossfade between two variants
looks (both are partly transparent), part curves recovered from a real
`AnimationClip` or fade motion (only synthetic data), and any comparison with
the official runtime. The part visible and enabled flags (sections 7 and 8) are
neither read nor reported; they are 1 for all 49 parts of the one model with
part curves.

On the six bundled models examined, no clip binds a `CubismPart` property (zero
part-opacity bindings in 30 clips), every `CubismPart` component in the prefabs
stores opacity 1, and no pose part component exists. `real_part_opacity.rs` pins
the first.

#### Poses

A loose folder's `pose3.json` is read (package format 25); no pose is recovered
from a Unity bundle. The rule, as implemented:

1. each entry of `Groups` is a list of parts, each with optional `Link` parts;
   `FadeInTime` missing or negative is 0.5 s, and 0 switches at once;
2. each group shows its first part whose wanted value is above 0.001. A motion's
   part curve on a part the pose names sets that value directly, without a
   crossfade weight (scenery first, then the outgoing motion, then the current
   one), and the value stays when no motion has such a curve;
3. the shown part's opacity rises by `dt / fade` to `n`. Every other is capped
   at `a = 1 - n`, or at `a = 1 - 0.15 / (1 - n)` where `(1 - a)(1 - n)` would
   exceed 0.15, and never rises while hidden;
4. linked parts then take their entry's opacity;
5. to begin with the first part of each group is wanted and shown. A still pose
   (`pose_at`) is chosen and settled without a fade;
6. with nothing wanted in a group, the first group shows its first part at once
   and every later group hides all of its parts (the framework falls back to the
   first entry of the whole list).

Parts no pose names keep the rule above. A part named twice is governed by its
first group entry, else by its first link, and the rest is reported (our
choice). An entry whose part the model lacks is left out and reported with its
links, and the next one becomes the group's first. The native framework counts
such a part as shown until a motion chooses another, so it shows none of that
group at first. Hit areas ignore opacity here too.

*Read in source* (native framework, understanding only, nothing copied; the
Web and Java frameworks fall back the same way): 1 to 6, except that the scenery
comes first (it is our own) and that a still pose is settled, which is our choice.
The Unity components use a different algorithm. *Unverified*: any comparison with
the official runtime, any real `pose3.json` in this player, and a linked part that
is also a child of the shown one, whose opacity counts twice here.

### Section 87 is the group's object list, not a paint sequence

On a model with a single draw-order group, section 87 lists its drawables. Painting it
as given is wrong at rest on three of the four models checked (on the fourth
the list alone happens to be exact): it breaks ties and nothing else. Slot `k` is
*not* a per-drawable value saying where each one sits either — that reading is
the inverse permutation, which is what first shipped.

The inverse is dangerously plausible. It is still a permutation, it still paints
every drawable exactly once, and the result still looks broadly like the
character. What it does is scatter the paint order locally: on one model it put
the face's skin (`face_02`) over the eyes, which is why that model rendered with
a blank face, and it ordered one eye's lashes behind its own eye while the other
eye's sat in front — an asymmetry that no coherent order would produce, and the
clue that the reading was wrong rather than the data.

The fixture pins the direction with a *rotation* rather than a reversal,
because a reversal is its own inverse and could not tell the two apart.

The six models above each have exactly one group, count slot 19 equal to the
drawable count, every object of type 0 with self index -1, and every drawable
listed exactly once. That shape reads straight through; other shapes are read as
in "Draw-order groups", and fall back to the art-mesh objects in list order (any
drawable left out appended in model order) when they do not pass its check. A
layout without sections 81 to 88 reads the first `n` entries of section 87 and
says so.

### Why the eyes were invisible

Two problems, both now fixed:

1. the irises were unclipped, drawing their full quads rather than being cut to
   their own eye whites (sections 47, 48 and 80);
2. section 87 was read as a per-drawable key rather than as a list, painting the
   face skin over the eyes.

The second was the one that mattered — the eyes were there the whole time,
behind the face's own skin.

A third suspect was investigated at length and was not a fault: the model looks
turned because **the character is drawn reclining**, head to the right. That was
twice diagnosed as a decoding error, and the second diagnosis was acted on
before being reverted. §3 records the argument and why it was wrong. Nothing in
the format says which way up a character stands; only someone who knows the
character can say.

### Repeating parameters: section 54

Cubism's editor can mark a parameter as repeating: its two ends join, so a value
past the maximum comes round to the minimum. The switch is stored in the MOC3,
one little-endian `u32` per parameter (count slot 5), 0 or 1, in **section 54**.
It is addressed and aligned exactly like sections 51 to 53, 56 and 57: 64-byte
aligned, `4 * n` bytes rounded up to 64, the padding zero. **Section 55** is one
`u32` per parameter of the same shape holding the editor's "decimal places" (3 on
every parameter of every model measured); it is display metadata, is not read,
and exists in the code only as a named constant.

What established it:

- Position. An independent MIT-licensed MOC3 reader lists nine parameter offsets
  in its oldest layout (v3.00): runtime space, ids, maximum, minimum, default,
  *is repeat*, *decimal places*, binding begin, binding count. That is sections
  49 to 57, and 50 to 53, 56 and 57 are the indices this document had already
  established on its own, which pins 54 and 55 by position.
- Values. On all six real models section 54 holds only 0 and 1 as whole `u32`s
  (the first bytes of one read `01 00 00 00 01 00 00 00`, not packed bytes), and
  its distance to section 55 equals the distance between the neighbouring
  parameter sections in the same file.
- Meaning. On the one of the first six models with repeating parameters, twelve are flagged. All
  twelve are rotation controls whose keyform angles cover a full turn over the
  range (-180, 0, 180 at keys -30, 0, 30 on `[-30, 30]`). A second, low-detail
  sibling of that model flags two parameters that have no bindings at all and are
  held at 0 by every motion: an inherited, inert flag. Four other models flag
  nothing, though each has parameters that drive a single-axis rotation over
  360 to 540 degrees and stay in range: the flag is an authored opt-in, not
  something geometry implies. A model from another source flags six; one of them
  drives a pouring stream, and its motion runs it from 0 to 230 on a range of 0
  to 30, which only makes sense if the value wraps (clamped, the stream would
  stand still after a moment).
- The version. A header byte of 2 is the Core's "moc3 file version 3.3.00 -
  3.3.03" and these files carry the flag, so a 3.3 file has it. The Core's getter
  for it is much newer (Core 05.01.0000, 2025) than the data; no new MOC version
  came with it. Which editor version first wrote non-zero values is not known.

Reading (`parameter_repeats` on the IR, `Moc3::parse`): present gives one `bool`
per parameter; a section that runs past the file or holds a value other than 0 or
1 is an error (a wrongly read flag would wrap a parameter that should clamp); an
absent section gives `None` and a note. The package keeps the flags from format
version 6; an older package has none.

`CubismIr::repeating_parameters` returns exactly the flagged parameters when the
flags exist. Only with none (a source without the section, or a package older
than format 6) does it fall back to the inference this crate used before the flag
was found: a parameter repeats when some motion curve driving it has **every** key
on the same side of `[min, max]`, at least half the range beyond that end (a curve
that straddles the range, say -90 to 90, is a deliberate sweep and does not
count). With flags, `repeat_degradations` reports only a parameter that inference
would flag and the source does not (it is clamped, and the note says why); with
none it reports every inferred parameter. Playback folds a repeating parameter's
value into `[min, max)` (the maximum maps to the minimum) instead of clamping it.

How the inference measured against the flag, on all six real models: it finds a
subset of the flagged set every time and never a parameter the source leaves
unflagged. On the one that has them, it found six of the twelve flagged. The
other six climb from 0 by one to three ranges in one motion and return to 0, and
the original rule left them out on purpose: a ramp that visits the range and
comes back is as likely a value the author expected to saturate. They were
repeating parameters all along. Clamped they sit at the maximum for most of that
motion; wrapped they spin one to three turns. A looser rule would also have caught
two parameters on that model that are not flagged (one key just past the maximum,
a Hermite-size overshoot; one `[0, 1]` parameter with a single key at 2), so the
inference stays narrow.

Why wrapping matters, from the same model: clamped, a linear ramp 0 to 180 over
the clip freezes at 30 after a fraction of the clip and snaps back at the loop
wrap (a vertex move of 0.0357 canvas units over eleven drawables and an opacity
pop of 0.70); wrapped, the wrap is closed (0.0002, no opacity change).

Unverified:

- Whether the closed Core uses the flag inside its own update. The data proves the
  field is written; what the Core does with it is not observable here. The public
  Framework applies repeat when a parameter value is *set*, not during evaluation,
  and both official SDKs need an opt-in before they honour the editor's flag, so
  whether the source game's runtime wrapped these values or clamped them is open.
- The boundary. This crate folds into `[min, max)`, so a value exactly on the
  maximum (modulo the span) becomes the minimum, as the editor manual describes:
  with repeat on, the slider jumps to the leftmost point just before reaching the
  rightmost one. The Framework keeps the closed interval `[min, max]`: a value on
  the maximum stays there, and exact multiples land on the minimum above the
  range and on the maximum below it. The two differ only for a value exactly on a
  boundary, and it shows only where the keyforms at the two ends differ. Of 271
  real models, 227 flag 2,518 parameters, and 334 of those pose something visible
  differently at their two ends; at least 82 motions in 16 models hold such a one
  exactly at its maximum. In one of those motions a character fades in and the camera
  closes in on it while the parameter stands at its maximum of 10: with the
  maximum read as the minimum the character is there, with the closed interval
  all of that happens over an empty scene. 38 other motions of the same model
  end at 9.99 instead, as if 10 were known to be the start again. Two more models
  were posed both ways at such moments without any difference in the picture. So
  the evidence for ours is one scene; the official runtime was not compared.
- The editor manual also says that the rightmost key is "no longer recognised",
  and advises a key there anyway for a full rotation. Read as a statement about
  the value (the maximum is the minimum), not as one about the keyforms: the key
  still shapes the way to the maximum. The artwork needs it: at least 96 of those
  334 parameters, in 33 models, have keys at their two ends only and move
  something by a tenth of the canvas height or more between them, streaks of wind
  that cross the scene for instance. Without the last key none of them would move
  at all. A drawable whose keyforms differ between the two ends therefore jumps by
  that difference when a curve crosses the join.
- Crossfading between two motions takes the shortest way round a repeating
  parameter (then wraps). The Framework blends fades linearly in value space for
  repeating and non-repeating parameters alike, with no shortest arc. This is a
  deliberate divergence; with the flag read it now also applies to the six
  parameters the inference missed. See the motions entry in section 8.

### Clipping masks

A drawable's masks (sections 47, 48 and 80) clip it by what they draw, not by
the outline of their meshes. The rule, as implemented:

1. every fragment of a mask mesh covers its pixel by the alpha `a` of its own
   texture there. Several masks in one list, and triangles of one mask that
   overlap, join as `m = 1 - product(1 - a)`. There is no threshold;
2. the clipped drawable's premultiplied colour and alpha are multiplied by `m`,
   or by `1 - m` when bit 3 of the *clipped* drawable's flags (section 42) is
   set. Its blend mode then applies as usual;
3. a mask's own opacity, blend mode, masks and visibility do not matter.

*Read in a source*: all of it in Live2D's open-source Native framework, whose
mask shaders have worked this way since the first Cubism 3 beta; the Web
framework has the same rules 1 and 2 for a mask that is not inverted. The Unity
components added the alphas up to SDK 5 R5 and multiply since R6, which their
changelog calls a fix; the two differ only where translucent masks overlap. The
size of the mask buffer is the renderer's choice, so ours is drawn at the
window's own resolution.

*Measured in real files*: in eight models, up to 40% of a mask's area is nearly
transparent texture (alpha under 2%), and more than 5% in most masks. Filling
the outline, as this project did before, drew the clipped drawable there too.
One model's five-mesh mask also overlaps itself on 11% of its area.

**A mask can be missing from the file.** Its entry in section 80 is then
`u32::MAX`. The entry is left out, the drawable's other masks still clip it, and
a drawable with no other mask is drawn unclipped. *What established it*: 5 of
271 real models hold such entries, 12 in all, in lists that close like any
other; 10 of them are a drawable's only entry, the other 2 stand among valid
ones. The editor manual says that hidden meshes are not exported by default,
that a mask used like that gives incorrect values in the SDK, and that a mesh
whose masks are all hidden shows unclipped; Core's change history (4 SDK R6_2)
lists negative mask indices as a fixed problem, without saying what is returned
instead. *Assumed*: that the remaining masks of a list go on clipping.

*Not verified*: anything against the official runtime. No model examined has bit
3 set. A mask list without a single triangle leaves the drawable unclipped here,
where the frameworks would hide it. The frameworks also cull a mask that is not
double-sided; nothing is culled here, and every mask measured is double-sided.

### Colours are blended as stored

Page colours, tints and blending all work on the stored (sRGB-encoded) values.
Nothing is converted to linear light, for Cubism and Spine alike.

*Stated by the vendors*: Live2D's SDK staff say the editor and the SDK both
assume Gamma, and the Unity SDK manual says multiply and additive drawables can
look wrong in any other colour space. Against that, the same staff once called a
Linear project with sRGB textures "nearly identical". Spine's manual says its
editor blends in gamma space by default and premultiplies pages there.

*Read in a source*: none of the open-source Cubism Native and Web renderers, nor
Spine's WebGL and libGDX ones, uses an sRGB format or converts a colour.

*Measured*: Windows puts a transparent window over the desktop the same way:
a pixel with no red at half alpha, over a magenta window, read back with red at
128, not 188. White at half alpha must therefore be stored as 128. Blending in
linear light, as this project did before, stored 188, which glows at every soft
edge.

A multiply mesh leaves the window's transparency alone, so a shadow reaching past
the character draws nothing there. *Read in a source*: the Cubism Native
framework and Spine's 3.8 WebGL player do so; Spine's 4.1 one adds to it, which
over nothing gives a dark patch, as this project did before.

*Not verified*: anything against an official viewer. A Unity project can be set
to linear light, a bundle does not say whether its own was, and such a game
would show softer blends than its assets' editor does. With HDR on, Windows
combines windows in linear light, where neither way is exact.

### Pages drawn smaller are averaged

A page is often 4096 pixels wide and the window a few hundred. Each page gets
smaller copies (mipmaps), and drawing blends between the two nearest in size.
Without them most texels are skipped, which breaks thin lines into dots.

Colours are scaled by their alpha before that, once. Mixing neighbours first
would let what the page stores under its transparent parts darken every edge.

*Read in a source*: Live2D's OpenGL and Web samples do the same, with the same
filter, where they premultiply. Their Direct3D 11 sample makes no copies then.

*Ours*: up to four reads along the direction a page is squashed in (anisotropic
filtering), which Live2D's OpenGL and Web samples do not use. Without it one
real model's soft frame, a strip shrunk far more one way than the other, spread
its glow visibly wider than before there were smaller copies.

*Ours*: the copies are read half a level sharper than the graphics card would
pick. Real models were drawn 512 and 256 pixels wide and compared with the same
picture drawn 2048 wide and averaged down (mean difference per channel, of 255):

| | no copies | copies | half a level sharper |
|---|---|---|---|
| 13 Cubism models at 512 | 1.24 | 0.90 | 0.52 |
| 13 Cubism models at 256 | 2.33 | 1.42 | 0.82 |
| 20 Spine rigs at 512 | 0.93 | 0.71 | 0.46 |
| 20 Spine rigs at 256 | 2.01 | 1.18 | 0.71 |

A quarter and three quarters of a level were tried too: half was best for Spine
and three quarters slightly better for Cubism. Half also flickered least: over
ten frames in a row of six Cubism models, the change from frame to frame missed
that of the averaged picture by 0.135 at 512, against 0.156 without the shift
and 0.32 without copies.

*Ours*: a Spine page gets copies too when its atlas says `Linear`, which asks for
none. Of 60 real rigs, 59 came closer to the averaged picture at 512 (the last
one stayed the same), and all did at 256 and at 128. The ten spots that got
worst at 512 and 256 were looked at enlarged: softer, with no colour from a
neighbouring region. A page whose atlas says `Nearest` is drawn without copies.

## 6a. Blend shapes and keyform colours (versions 4 and 5)

A blend shape is a stored *difference* from an element's default form, weighted
by one blend-shape parameter and added on top of what the ordinary keyforms
blend to. Versions 4 and 5 also give every keyform a multiply and a screen
colour.

### Layout

Count slots: 23 multiply colours, 24 screen colours, 25 blend-parameter
bindings, 26 blend-shape bindings, 27 blended warps, 28 blended drawables, 29
limit references, 30 limits, 31 limit points; version 5 only: 32 blended parts,
33 blended rotations, 34 blended glues. Before version 4, slots 23 and up are
padding or garbage, and in version 4 slots 32 and up are garbage, so they are
not read there.

| # | Per | Contents |
|---|---|---|
| 101 | warp | `u32`: 1 bilinear cells, 0 the older conversion (exists from version 2); see below |
| 102 | parameter | 8 zero bytes (runtime space) |
| 103, 104 | parameter | key range begin and count, not needed |
| 105, 106, 107 | warp, rotation, drawable | where the element's keyform colours begin |
| 108 to 110 | slot 23 | multiply r, g, b (`f32`) |
| 111 to 113 | slot 24 | screen r, g, b (`f32`) |
| 114 | parameter | `u32` kind: 0 normal, 1 blend shape (not read) |
| 115, 116 | parameter | its blend-parameter bindings: begin, count |
| 117, 118, 119 | slot 25 | keys begin and count (into 77), index of the base key (not read) |
| 120 | slot 26 | the blend-parameter binding it follows |
| 121, 122 | slot 26 | keyforms begin and count, in the tables of the target's kind |
| 123, 124 | slot 26 | limit references begin and count (into 131) |
| 125 to 127 | slot 27 | target warp, blend-shape bindings begin, count |
| 128 to 130 | slot 28 | target drawable, begin, count |
| 131 | slot 29 | index of a limit |
| 132 to 134 | slot 30 | parameter that drives the limit, points begin, count |
| 135, 136 | slot 31 | parameter value, weight |
| 137 to 142 | warp, rotation, drawable keyform | version 5: index of its multiply and screen colour |
| 143 to 151 | slots 32 to 34 | version 5: target part, rotation, glue, each with begin and count |

Section 101 is a flag per warp, present from version 2. Version 1 has no such
section, and all its warps are taken to use the older conversion (section 4). Over 271 files:

| version | files | flag 1 | flag 0 | files with some 0 |
|---|---|---|---|---|
| 1 | 46 | - | - | - |
| 2 | 128 | 30,373 | 2,344 | 49 |
| 3 | 1 | 549 | 0 | 0 |
| 4 | 35 | 12,651 | 1,218 | 11 |
| 5 | 61 | 33,254 | 400 | 11 |

No other value occurs. Here a missing section, or another value, is read as
bilinear and noted.

### What established it

Measured on 271 models, of which 35 are version 4 and 61 version 5. All of the
following held in every one of those 96 unless noted.

* Every section starts at a multiple of 64 and its size, padded to 64, is
  exactly count times width.
* A blend-shape parameter has 0 in both section 56 and section 57, not the
  `u32::MAX` of an unused parameter: a count of 0 drives nothing, whatever the
  begin says. Some models have such parameters and no blend shapes.
* Every blend-parameter binding is owned by exactly one blend-shape parameter and
  every blend-shape binding by exactly one target; targets of a kind are unique
  and sorted. A blend shape's keyform count equals its binding's key count.
* Keys increase strictly, and the base key's value is 0 in every binding (it need
  not be the parameter's default). One model has a key outside its parameter's
  range.
* The keyforms of blend shapes come after all ordinary ones of their kind and
  fill the table to its end, in binding order (count slots 6 to 9 and 22 include
  them).
* They are differences: at the base key everything is exactly 0. Seen: opacity -1
  to 1, draw order -120 to 47 (parts to -412), angle -360 to 360, scale -2.27 to
  7, glue -1 to 0. In version 4 only positions differ.
* The coordinate pool holds the ordinary warp keyforms, the ordinary drawable
  keyforms, then the blend shapes' warp and drawable keyforms. Sections 60 and 70
  state every offset and agree with that walk.
* In version 4, keyform `k` of an element has colour `begin + k`, one per
  ordinary keyform and none for blend shapes. In version 5 the per-keyform
  indices give the same for ordinary keyforms in all 61, the multiply and screen
  index are equal, and none is -1. Blend-shape keyforms hold colour differences
  there (8 keyforms in all, -0.18 to 1.0).
* Ordinary colours lie in 0 to 1. Limit values increase strictly, weights lie in
  0 to 1, a blend shape has at most 3 limits, and a limit is driven by an
  ordinary parameter or a blend-shape one.

The parser checks ownership, the counts, the keyform ranges and both offset
tables, and refuses a file that breaks them.

### Evaluation

From the public editor manual (blend shape, limit settings for blend-shape
weights, multiply and screen colour): a blend shape stores the difference from
the default form; its weight runs from 0 at the base key to 100% at a key; the
effective weight is that times the smallest of its limits; a property that would
leave its range is held at the end of it; a parent deformer's colour is
reflected in its children.

Per element, after its ordinary keyforms are blended and before anything is
carried down the deformer tree:

1. the two difference keyforms either side of the parameter's value are blended
   linearly (outside the keys, the end key);
2. the result is scaled by the smallest of the piecewise-linear limit values,
   each held beyond its ends (1 without limits);
3. it is added to positions, opacity, draw order, colours, angle, origin, scale,
   glue intensity or a part's draw order, and several shapes add up;
4. on elements that have a blend shape, draw order is then held to 0..1000, glue
   intensity to 0..1, scale to 0.0001..100 and angle to -3600..3600 (before the
   base angle). Opacity is clamped where it is used, colours always to 0..1.
   The scale range is in the editor's units. A rotation with no other rotation
   above it stores its scale divided by the canvas's pixels per unit, so there
   both ends are divided by it: the median of stored scale times pixels per unit
   is 1 over 1158 real rotations with no parent, and also over the 66 with only
   warps above them. Rotations nested in another store 1.

A part matters only through the draw-order group it opens; a blend shape on any
other part is reported and dropped.

A colour passes down the deformer chain: multiply colours multiply, screen
colours combine as `p + c - p*c`. Drawing a texel `t` with multiply `M` and
screen `S` is `c = t*M`, then `c + S - c*S`, alpha untouched, which is the
renderer's two-colour tint `t*light + (1-t)*dark` with `dark = S` and
`light = S + M*(1-S)`. Masks ignore colours.

**Not verified.** How a parent's and a child's colours combine is not stated
anywhere read; the rule above is what applying the two one after the other would
give for each kind alone. Where exactly the ranges are enforced is likewise an
assumption, and nothing here has been compared with the official runtime.

## 7. How correctness is judged without a reference runtime

No reference *runtime* has been compared against. What the chain is judged by
now is **drawing the model with its own texture and looking at it**, plus a
handful of properties that must hold for any correct evaluation.

**Draw it and look.** This is the strongest criterion available and the only
one that has ever caught a whole-model rotation. Everything below is an
aggregate, and every aggregate here has at some point passed a pose that was
visibly wrong. Rendering three characters from one source shows each figure
whole, correctly textured, and placed against its own scenery inside its own
canvas.

**It lands in the right frame.** Across six models every drawable poses inside
its own canvas, and the extents sit comfortably within it rather than merely
inside a tolerance. Treat this as a smoke test, *not* as evidence: the base
angle of §4 was missing while this criterion read 1598 of 1805 — and worse, a
candidate rule tried during that investigation brought every model inside its
canvas while visibly wrecking a pose that had been correct. A rule can improve
canvas fit and still be wrong.

**Masks overlap what they clip.** A drawable is clipped to its masks, and
Cubism does not ship masks that clip nothing, so a mask whose posed bounds miss
the drawable's is evidence the two landed wrongly *relative to each other* —
which no per-drawable measure can see. This is the aggregate that came closest
to finding the base angle: with it missing, one model had 31 of 46 mask pairs
disjoint against 1 of 10 and 4 of 35 elsewhere. All six now sit at zero except
for twenty pairs on one model, all of them four hand-detail meshes masked to
parts the hand only reaches part-way through an animation. The rest pose is not
where every mask has to bite, so a non-overlapping pair is a lead rather than a
verdict.

**Two independently authored rigs agree.** A model and its own low-detail
variant — 601 drawables against 101, 849 parameters against 151 — render as the
same scene. A wrong chain would have to distort both identically.

**A warp's child space really is normalised.** Drawables under a warp carry
coordinates near one whether their parent's grid is in `[0, 1]` or in units
running to 64.

**No drawable is mirrored against the texture it samples.** This is the only
criterion that compares the geometry against something *outside* the deformer
chain. A mesh is the same shape in uv space as in canvas space, so the map
between them is a similarity, and only a mirror flips the sign of its
determinant. On the three models measured, 99%, 96% and 97% fit positive.

Positive, not negative: `a2d-unity` flips Unity's bottom-up rows when it decodes
a `Texture2D`, which cancels the usual v-runs-down convention. Getting that
backwards is what produced the reverted change in §3.

Note what this does **not** show. A determinant is invariant under rotation, so
this can never say a model is the right way up — only that it is not mirrored.
Treating it as an orientation check is precisely the mistake that was made.

The *angle* of that same similarity is worth nothing, and was tried. Across all
six models the per-drawable uv-to-position angles have a mean resultant length
of only 0.08 to 0.46, so they are barely concentrated at all: Cubism packs art
meshes into the atlas at whatever rotation fits, and there is no shared
orientation to measure against. A linear median over those angles reads near
zero and means nothing, because the values wrap — which is how the missing base
angle of §4 survived a check that appeared to confirm every subtree was
unrotated.

An earlier version of this document listed a fifth criterion — that sweeping
`ParamEyeBallX` and `ParamEyeBallY` gives two perpendicular, right-handed axes —
and it was wrong twice over. Those parameters are carried through the very chain
under test, so they cannot witness against it; and the wiring is not uniform
across rigs anyway. One model moves its pupils vertically for `ParamEyeBallX`
with its face plainly upright, and the handedness of the pair depends on which
way a rig takes positive to mean. The assertion has been removed rather than
weakened: one that fails on correct data is worse than none.

These are `crates/a2d-cli/tests/cubism_orientation.rs`, gated on
`A2D_FIXTURE_CUBISM` because extracted assets are never committed (§11).

### Drawing one, from the CLI

```bash
animated2d preview <bundle-or-package> -o frames/   # writes frames/pose.png
animated2d import  <bundle> -o character.a2dpack    # bundle -> package
```

`preview` takes a bundle directly *and* a package; both routes render the same
pose through the same code, which is what says a package is a faithful record
of the model rather than a re-interpretation of it. A real-asset test asserts
exactly that: the same bundle, posed from the MOC3 and posed from the package
written to disk, matches vertex for vertex.

`preview` without `-o` opens either in the desktop viewer, and plays the
motions the package carries (a bundle goes through the importer first, so the
motions recovered from its fade motion data come along). With `-o` it writes a
frame per regression timestamp of the default motion; a model with no motions
keeps a single rest-pose frame. Each drawable samples the page section 41
names.

## 8. What is still unverified

- **No reference runtime.** The models now render as coherent scenes, which is
  much stronger than landing in the right frame, but a picture that looks right
  cannot show that a particular warp bends the way Live2D bends it, or that
  blending weights are right *between* keys rather than only on them.
- **Rotation under a warp.** The rule in section 4 is checked against texture
  proportions and the editor manual, not a reference runtime. Three points
  within it are open: the probe length (`0.1` of the unit square, from memory
  of the Cubism 2 SDK, not confirmed for later versions; `0.01` moves a vertex
  by at most `1.1e-3` canvas units on the worst model measured); warp inside
  warp, where the child's grid is carried through the parent rather than each
  point being walked through both (up to `0.02` canvas units apart at rest,
  `0.06` in motion); and glue where a gap exists at rest (the widest is `0.3`
  canvas units on one model), which pulls a mesh towards its partner and can
  still stretch it. Whether Cubism shows the same pull needs a reference. A
  glue with a gap at rest is mostly between alternate pieces that deformer
  opacity hides in that pose (section 6), so the pull is not on screen.
- **Warp conversion.** Which warps use the older one, and its split, are measured
  from artwork (section 4); that flag 0 means the same as version 1 rests on 9
  cases and the manual. No comparison with the official runtime.
- **Blend shapes and colours.** The combination of parent and child colours,
  where the ranges are enforced, and any comparison with the official runtime
  (section 6a).
- **Deformer opacity.** Applied as a product down the deformer chain (section
  6). Unverified: multiplication against a minimum or the direct parent only;
  how a partial opacity should look; the visibility and enabled flags
  (sections 13, 14, 37, 38).
- **Part opacity.** Applied from motion curves (section 6, "Parts"). Unverified:
  values between 0 and 1, crossfades between two variants, and any comparison
  with the official runtime. Pose files are not read.
- **Motions.** The bundles' animations are Unity `AnimationClip`s in the
  compressed muscle-clip form, not `motion3.json`. Their parameter curves are
  recovered and carried in the package as keyed Hermite segments, so a model
  plays its own animations. Authored fades are not applied: the stored fade
  fields are kept, but playback does not ramp a curve, and the bundles examined
  carried no fade data to read. Switching motions crossfades over the host's
  `mix_duration` instead: a sine weight `0.5 - 0.5 cos(pi t)`, each side
  evaluated alone from the defaults and blended per parameter before physics
  (a parameter one side leaves alone fades to or from its default; a repeating
  one takes the shortest arc, where the Framework blends linearly). The outgoing motion keeps playing, a loop wrap
  does not fade, and a second switch mid-fade fades from the pose on show. The
  shape and the 150/300 ms lengths are the Cubism-family convention and the
  host's choice, not read from the assets (their Unity controllers specify 0.25 s
  linear transitions back to a default state); no reference runtime was compared.
- **Mouth curves of `motion3.json` motions.** A `Model`/`LipSync` curve drives
  the parameters of the `model3.json` group `LipSync`: a parameter the motion
  also keys gets the two curves added, any other gets the mouth curve alone,
  and playback clamps the sum. Established by reading the native framework for
  understanding (nothing copied). The official Unity framework's mouth
  controller instead multiplies by default, which would keep a mouth shut that
  the motion keys at 0; loose files follow the native rule here. In the real
  loose files 1,332 of 8,371 motions carry the curve, it moves in 1,175, and in
  799 the mouth parameter itself is keyed at a constant 0. One limit, noted at
  import: the source closes a loop from each curve's own last key, so where both
  curves move and do not end alike the sum closes differently (16 of those real
  motions, for one frame; a file whose curves end far apart would show it
  longer). At most 64 parameters are taken, as in the native framework. Packages
  made before this must be imported again. Nothing was compared with the
  official runtime.
- **Loops of `motion3.json` motions.** A looping pass lasts
  `Duration + 1 / Meta.Fps`, and past its last key each parameter and part curve
  runs linearly to its first key's value at the end of the pass, or holds if its
  final segment is stepped. A motion played once ends at `Duration`. A
  repeating parameter closes the short way round its range, deliberately unlike
  the source, as crossfades do. Established by reading the native framework's
  motion code for understanding (nothing copied). An inverse-stepped final
  segment does not run back: from its last point on, a loop shows the first
  value (the last key's `stepped` says so). A curve that opens with an
  inverse-stepped segment never shows its first point's own value, but a loop
  runs back to it, so it is kept as a key of its own. Of about 2.8 million real
  curves, 65 end and 51 begin that way with a different value, in 109 motions of
  22 models; packages made before this close those loops slightly differently
  and must be imported again. None of this is compared with the official
  runtime. Clips from Unity bundles wrap at their
  own length, as Unity plays them.
- **Pose files and expressions.** Both live outside the MOC3 and are not
  read. (Physics is read: the rig is recovered from the bundle's physics
  controller and simulated during playback.)
- **Hit areas: recovered from the bundle, tested against the posed mesh.** A
  `CubismHitDrawable` on a drawable's own object marks it (bound by the object's
  name equalling the drawable ID, as the SDK does); a `CubismRaycastable` beside
  it gives the precision (0 bounding box, 1 triangles, per the SDK's public
  documentation). Both bodies were read on real bundles: the hit drawable holds
  one empty string (the field name `Name` is a guess), the raycastable one
  `i32`. A bundle with no `CubismHitDrawable` but a drawable whose ID is exactly
  `HitArea` (the editor's automatic collision mesh ID) gets that drawable as a
  bounding-box area, reported as inferred. The model tests the current deformed
  vertices and ignores opacity, since collision meshes are usually transparent.
  Not checked against the SDK's own hit testing. Among the areas under a point
  the one with the smallest box wins (paint order breaks ties). A loose folder
  whose `model3` lists none gets them from its drawables whose names start with
  `touch`, `tap` or `click`, when at least one is also the name of a motion
  (`TouchHead`, `touch_head`). An area has its motion's name; the drawables with
  no such motion are areas under their own id, so that a click there still gets
  a reaction. The naming rule rests on two real models, with three and seven
  such quads, each named like a motion; the overlap rule on the first of them,
  whose body quad covers most of the canvas and lies in front of the head's.
  Both are our inference, not compared with the official runtime.
- **Look-at rig: applied, driven only when the host asks.** Every model seen carries the
  SDK's look-at controller (additive blend, damping 0.15, a target child object)
  and four or five look parameters, each an axis and a factor on a model
  parameter (the angle and eye-ball ones). Established by reading the bundle
  bytes of six models: the script class histogram, and component bodies that fit
  the field layout to the byte (a 32-byte controller, an 8-byte parameter). At
  the target position stored in the prefab the rig adds a constant, tiny offset
  (at most about 0.55 degrees of head angle, 1.8 % of eye-ball range, and exactly
  zero on four of the six); nothing in a bundle moves the target, only game code
  could, which is unverified. Playback applies the rig at that stored target by
  default, so it matches the source at rest (the constant offset is in). The rig starts its smoothed position at zero, as the SDK's controller does, and eases to the rest target in about half a second at damping 0.15; `pose_at` (the deterministic still pose) uses the settled rest position instead. Whether Core clamps a parameter before deforming is not established (our clamp after the add is kept). The host may drive it with a model-space point (`AnimatedModel::set_look_target`): the position follows with Unity's `Vector3.SmoothDamp` (a critically damped spring, from the published Game Programming Gems 4 derivation) over the rig's damping, per component, and is applied after the motion and before physics, so physics sees it. No comparison against the official runtime yet. The import names the rig in a note, with
  the parameters it drives. The same note mechanism covers eye blink, mouth,
  harmonic motion, breath, an expression list and pose parts, which none of the
  six models carries (their blinks, breath and mouth are keyed in the clips).
- **Look-at rig of a loose folder: inferred.** None of its files states one; the
  source application sets the look up in code. The import builds one over the
  standard parameters the MOC3 has, with the native sample's numbers:
  `ParamAngleX` and `ParamAngleY` reach 30, `ParamBodyAngleX` 10,
  `ParamEyeBallX` and `ParamEyeBallY` 1 when the point is half a canvas height
  away (the sample draws a model 2 units high in a view from -1 to 1; that the
  view ends where the window does is inferred), and `ParamAngleZ` takes -30 times
  the product of both axes, a head tilt toward a corner. They are added to what the
  motion wrote, before physics, as the native framework does. Established by
  reading the sample and the framework for understanding (nothing copied). Three
  things differ on purpose. The centre is not the middle of the canvas but the
  mean of the visible vertices, in the default pose, that move with the first of
  eye X, eye Y, head X, head Y, body X and head Z to move any: on both real models
  loaded that is eye X, and it lies 5.8 and 2.4 units from the middle of
  canvases 20 and 21 units high, and within 0.3 units of the eyes at the start
  and the middle of the idle motion. The smoothing is that of the Unity rigs
  (0.15 s), not the framework's limited speed and acceleration. For the tilt,
  each axis counts no further than half a canvas height, because a pointer can be
  anywhere on the desktop: far to one side, the bare product would swing the
  tilt from end to end where the pointer crosses eye level.
  The rig rests at its centre, so nothing moves until the host drives it: both
  models play every motion exactly as before. In one motion read for each of 271
  real models, 264 key `ParamAngleX` and 259 `ParamEyeBallX`; 254 of the 271
  have `ParamAngleZ`. Packages made before this must be imported again (before
  format 18 for the tilt). Nothing was compared with the official
  runtime.
- **Resting motions of a loose folder and the ways between them: inferred.** Of
  271 real models, 114 have more than one resting motion (`idle`, `idle1`,
  `idle2`, ...; 1,583 in all) and touch motions beside them. The numbered ones are
  no variations of `idle`: what shows at the end of `idle` and at the start of a
  numbered one is 0.96 unlike at the median, on a scale from 0 (the same) to 1
  (nothing in common). The touch motions join them. Of 3,086 whose names start with
  `touch`, the median one opens 0.03 unlike the first or last moment of some resting
  motion and closes 0.06 unlike the first of some; nine in ten open within 0.19 and
  close within 0.28. The measure is ours: each drawable in sight counts by its opacity
  and the root of its area on the canvas, and is unlike by what it fades and by how far
  its box moves, wholly from a tenth of the canvas height on. What physics moves is
  left at its default, since physics overwrites the curves that key it (or, for 488 of 11,409 outputs, blends over
  them).
  No file says so. The import takes a touch motion to start in the resting motion it
  opens most like, and to lead to the one it closes most like, else (when that shares
  nothing with any) back where it started. Viewed as steps, 2,048 lead from one resting
  motion to another, and in 107 of the 114 models one leads out of `idle`.
  The names bear it out: in 51 of the models most motions named `touch_idle` and a number
  lead to the resting motion of that number, 647 of 746 (549 when the picture half a
  second before the end, where the mark below sits, is compared instead of the last). Until 2026-12-30 the share of
  parameters that differ decided, which found 547 of those: it counts a turned head as
  much as another scene. In the 24 motions where the two disagree most, one per model,
  the last frame shows the place the new rule finds. Playing the motions in their order,
  instead of crossfading from `idle` to any of them and back, brought the largest
  movement in one frame at a change of motion from 2.4 % to 0.2 % of the canvas
  height at the median (31 models, 90 seconds each, under the older rule). Whether the source application
  joins them the same way is not known; its rules are in its code, which was not
  read.
- **Where a loose folder's motions hand back to the resting one: a mark, its meaning
  inferred.** Of 8,371 `motion3.json` files of 271 real models, 7,044 list user data
  events, nearly all with an empty value (the 94 named ones are cues for sound, by their names).
  Of the 6,403 motions that are neither `idle`, `idle1`, ... nor `effect`, 6,313 have
  their last such event before the end exactly half a second before it. One motion of
  0.45 s has it at -0.05 s, so a tool set it, counting back from the end. In five
  models it comes at the very end, in one 0.7 to 1.3 s before it. No resting motion
  has one half a second before its end; six named `idle` have one at the very end.
  No file says what the event means. The import takes the first one in the last half
  second for the moment the source application leaves the motion. What comes after it is
  often not meant to be seen whole: in 141 motions of 43 models the last frame shows at
  least 3 % more (by area) that the resting pose lacks, or lacks more that it shows,
  than the frame at the mark; in one the character itself is gone.
  So the motion hands back there, to the resting motion (the first of the `model3`'s
  `Idle` group, else `idle`) or to where a touch motion leads (above),
  and the crossfade lasts until the motion ends, or a quarter of a second where that is
  longer. A motion marked sooner than that after its start is seen whole and hands back
  at its end. The length is our reading; the source's is not known. Against playing to the
  end with a crossfade after it (6,392 motions, scenery and physics left out), what
  appears and disappears at the change, summed by area, fell by over a fifth in 1,492
  motions and rose by over a quarter in 92, and more than 3 % of it in a single frame
  went from 153 motions and came to 8.
  A motion that hands back is played once when picked, like an emotion of a Unity
  bundle; it looped before. A greeting hands back as well, so a click looks for touch
  motions first, by where they start and by their names. Nothing was compared with the official runtime. Folders
  must be imported again.
- **Scenery of a loose folder: a motion that plays under the others, inferred.** Of
  271 real models, 228 have a motion named `effect`. It moves 7,687 parameters in
  all (physics outputs aside), such as those of clouds, bubbles, fireworks and
  lamps. `idle` has no curve for 1,925 of them and holds 1,410 at one value. So
  without `effect` that scenery stands still or is missing, and `effect` played
  alone moves little of the character. Laying it under `idle` changed more than
  0.3 % of the picture in 100 models, at the strongest of five moments.
  No file says that it is meant so. The import takes that motion for an underlay:
  it loops at its own pace, and the playing motion's curves write over it.
  Many motions also key those parameters at one unchanging value. Where `idle`
  holds a parameter, the other motions that hold it do so at exactly `idle`'s
  value in 27,952 cases and at another in 1,005 (71 of them nearly the same). A
  repeat of the resting value is therefore taken to say nothing, and the import
  drops that curve (from `idle` too) so that the scenery moves under it; one held
  elsewhere is taken for a state of its own and stays. Motion files round to three
  decimals, and some curves that stand still wobble by the last of them, 0.001 up and
  down. So a value within 0.0025 of a curve's first one, or of the resting one, counts
  as the same, here and for the blinks below: that drops 68 more curves in 8 of the
  models. Where `idle` has no curve,
  the parameter's default counts as the resting value. Where both move a parameter
  the playing motion has it: 2,180 times the two are over 3 % apart, and in some
  models `effect` is nearly a whole motion of its own. Which of the two the source
  application lets win there is not known. Packages made before format 20 must be
  imported again.
- **Eye blink of a loose folder: the motions' own, and one for those without.** The
  `EyeBlink` group of a `model3.json` names parameters, for two uses: a host may
  blink them by itself, and a motion's `EyeBlink` curve scales them. In practice
  the motions carry the blinks: of 270 real models with such a group, 257 have an
  `idle` that moves at least one of its parameters. Many resting
  motions do not: 240 in 60 models hold them all still, and open, from start to end.
  A character resting in one stares.
  The import gives such a motion blinks, also the model's default one under another
  name. Their shape and rhythm are the medians of the 610 blinks in the 257 `idle`
  motions: shutting for 0.15 seconds, shut for 0.05, opening for 0.2, about one in 4
  seconds, and one in each pass of a motion that lasts under 6. The file states
  targets and no blink, so that much is our own choice; whether the source
  application blinks these motions is not known. 170 motions in 49 models get them,
  11 of them `idle`; in four of the 166 looked at something else shuts the eyes now and
  then too.
  Left alone are motions under 2 seconds or over 10 minutes, eyes that physics moves,
  and those where shutting the eyes, at the motion's start, shows nothing (51; the
  eyes are not in sight at seven later moments either) or changes a part that
  covers more than a tenth of the canvas (19): in three models one of the parameters
  is a shutter over the whole picture, 59 % or more, where a real eye's largest part
  covers 3 % at most. Motions that are played once are left as they are. A model
  without motions still reports the group as a problem, since nothing moves its
  eyes. Older packages must be imported again.
- **Eye curves of `motion3.json` motions.** A `Model`/`EyeBlink` curve is a
  factor for the parameters of the group `EyeBlink`: one the motion also keys
  gets the two curves multiplied, and then the mouth curve added if it is in the
  group `LipSync` too; any other gets the eye curve alone, or only the mouth
  curve if it takes that. Established by reading the native framework for
  understanding (nothing copied). A product is exact while one of the two curves
  is constant; where both move, the parameter keeps its own curve and the import
  says so. An id listed twice counts once here; in the source the second listing
  overwrites the product with the eye curve alone. All 179 real ones are constant
  at 1, and two of those motions leave the eye parameters to it. At most 64 parameters are taken,
  as in the native framework. Packages made before this must be imported again.
  Nothing was compared with the official runtime.
- **Draw order: what is unverified.** Painting follows the rule in §6 and
  matches the official runtime's recorded order at rest on four models, but not
  yet anywhere a draw order is fractional or animated. Unchecked: whether Core
  rounds, truncates or floors a fractional blend (rounding is used; every value
  at rest is an exact integer); whether draw order blends linearly with the
  geometry weights (assumed, as the manual says draw-order keyforms behave like
  shape keyforms); and draw-order groups more than one level deep and the
  rounding of a part's draw order (see "Draw-order groups" in section 6). Checked at rest against the render orders stored in the
  prefabs: four of the six models agree exactly; two (the small rigs) could not
  be checked. What established each claim:
  - *Verified (bundle type trees):* the stored integer is the `CubismRenderer`
    field `_renderOrder`, in field order `_localSortingOrder, _color,
    _mainTexture, MeshDirty, _sortingMode, _sortingOrder, _renderOrder,
    _depthOffset, _opacity`. Unity's
    `MeshRenderer.m_SortingOrder` (i16 at byte 130) equals `_renderOrder` on
    every renderer of the four sound models.
  - *Verified (bundle data):* on the two failing models the sorting mode is
    back-to-front, there are no offsets and one group, and
    `CubismDrawable._unmanagedIndex` matches our MOC3 index on every drawable,
    so the pairing is sound. Yet 59 of 91 and 43 of 99 stored values are
    outside `0..n` (all non-negative, up to 282 and 313), with 1 and 8 extra
    copies of repeated values, and only
    22 of 91 and 38 of 99 equal the rule's position.
  - *Inferred:* the stored values are stale, left over from a larger revision of
    the model, and our reading is right. Not proven; the test refuses to pass
    those models unless `A2D_ALLOW_STALE_RENDER_ORDER=1`.
  - *Not done (cross-impl):* the official Core's render orders at default
    parameters for those two models would settle it.
- **Multiple texture pages.** Section 41 gives each drawable a texture index,
  and the emitter passes it on as the page to sample. *Seen* on one two-page
  model (191 drawables on page 0, 38 on page 1), whose rendered pieces show
  their own art this way. Unverified: that a bundle's `texture_NN` names give the
  numbering section 41 uses (the importer sorts by them, and reports the order
  as unconfirmed when the names do not number the pages).
- **Glue.** Decoded and applied (§2). Weights may sum below 1 (partial release,
  seen on two of three models). Unverified: intensities other than 1, which
  weight belongs to which mesh, the order of application when one vertex is in
  several glues, and whether a glue toward a partly faded mesh is weakened (a
  fully faded one is hidden by deformer opacity, see section 6).
