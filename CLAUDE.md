# CLAUDE.md

Guidance for Claude Code working in this repository.
The authoritative product spec is `docs/requirements.md`. This file is the *operational* contract.

---

## 1. What this project is

A reusable desktop 2D character viewer/runtime that plays animated character assets extracted
from multiple games **without** depending on each game's original runtime.

Source ecosystems: **Live2D Cubism** and **Spine** (multiple historical versions), including
Unity-packaged variants.

**Importers are named for the asset shape they reconstruct, never for a title.** The three
initial targets are: Cubism models inside Unity AssetBundles (`unity_cubism`), Spine skeletons
shipped as `.skel.bytes` / `.atlas.txt` pairs (`spine_bytes`), and Spine rigs inside Unity
AssetBundles (`unity_spine`). A fourth, `cubism_files`, reads loose `.model3.json` folders. Keep it that way: do not reintroduce title names anywhere in this
repository, including comments, tests, fixture names and commit messages.

Primary objective: **correct character playback for desktop viewing.** Nothing else.

**Current phase:** Phase 1 complete for the Spine path and now confirmed against a real
export; Phases 3 and 4 working for Cubism — real `unity_cubism` bundles import into loadable
packages and their motions play in the shared viewer; Phase 5 discovery done; Phase 6
implemented. Phase 2's goal — idle playing correctly across several characters — was
confirmed by eye for Spine on 2026-12-24.

Implemented: `a2d-core`, `a2d-spine` (atlas, detection, JSON 3.5 to 4.2 and older ones in part, binary 3.8 and
4.0 to 4.2), `a2d-runtime` (transforms, timelines, skinning, deform, IK, transform constraints in
all four modes, path constraints, physics constraints, mixing, idle), `a2d-pack`, `a2d-import` (generic + spine_bytes + unity_spine + cubism_files; `import` turns a Unity-packaged Spine bundle into a package), `a2d-render` (wgpu, batching, blend
modes, stencil clipping, offscreen render + read-back), `a2d-desktop` (transparent frameless
window — on Windows through a DirectComposition surface — drag, scale, click-through,
always-on-top, tray, config persistence, frame pacing, click-to-react, playback speed, a second
character in its own window from the tray, a choice of skins), `a2d-cli`.

**The Spine binary 3.8 decoder is now validated against real exports.** 24 Unity-packaged
rigs from one source decode without a single failure, and the rigs come out coherent — one
has 189 bones, 86 slots and animations of sensible duration.

The Cubism path is implemented end to end: `a2d-unity` (UnityFS container, serialized
files, object inventory, MonoBehaviour bodies, `AnimationClip` decoding with CRC-32
bindings), `a2d-import`'s `unity_cubism` (bundle → `.a2dpack`, motions recovered from
`AnimationClip`s and fade motion data, and the physics rig recovered from the bundle) and `cubism_files` (a loose `.model3.json` folder → `.a2dpack`, with its `motion3.json`, `physics3.json` and `pose3.json` files), and `a2d-cubism` (MOC3 versions 1 to 5 decode, keyform binding
and blending, warp and rotation deformers, glue, drawable, deformer and part opacity, draw-order
groups, every texture page, motion
playback, physics simulated during playback, and the look-at rig applied (at its rest target; it follows a pointer only when the host drives it) — checked
against the SDK's described algorithm and hand-computed steps, **not yet against the official
runtime**). **A MOC3 holds no resting pose** — coordinates come from blending keyforms by
parameter value. The layout and the evaluation rules were reverse-engineered and are pinned
by hand-computed tests and by checks against three real models (`docs/cubism-moc3.md`
records what established each claim and what is still unverified); there is no comparison
against the official runtime yet (§11 cross-impl).

Spine image sequences (4.1 and later) play from package format 23 (import again to get them). The rules
are those read in the reference runtimes (`crates/a2d-spine/docs/versions.md`), not compared with them.

Cubism hit areas are recovered from `CubismHitDrawable` / `CubismRaycastable` components (or, with
none in the bundle, from a drawable whose ID is exactly `HitArea`, reported as inferred), stored in the
package from format 11, and answered by the model's `hit_test` against the posed mesh; not checked
against the SDK's own hit testing. Where areas overlap, the one with the smallest box wins. A loose folder uses
the areas its `model3.json` lists, or, when it lists none, infers them from drawables named like a touch motion
(`TouchHead`, `touch_head`); import the model again to get them.

Known gaps, all reported rather than silently ignored: Spine binaries from before 3.8, Spine JSON
from before 3.5 in part (its weighted meshes and bounding boxes may be refused, its mesh deforms and flips
ignored), Spine 4.3 and later;
for Cubism, expressions (not applied; none of the target bundles carries any), pose files from Unity bundles (none of the target bundles carries any), authored motion fades (crossfades use the host's mix duration, except hand-backs between motions that the source's animator controller states: the desktop viewer plays such an emotion once and crossfades to the default at the source's time and duration, and except the hand-backs of loose folders below),
and the model-level curves (opacity, and for Unity bundles eye blink and lip sync) that motions may carry.
Part opacity follows a motion's part curves (package format 13) and draw-order groups are painted as
one layer (format 12); packages made before those formats must be imported again to get them. Both
were checked on one real model, neither against the official runtime.
Physics steps at the rate a `physics3.json` states (format 14), and a looping `motion3.json` motion
closes back to its first keys over one extra authored frame (format 15). Both rules come from reading
the native framework's source and are not compared with the official runtime; older packages must be
imported again to get them. Unity bundles state neither: their rigs take 60 steps a second (our choice,
the rate a game ran at is not known) and their clips loop as before.
Blend shapes with their limits, and multiply and screen colours per keyform (MOC3 versions 4 and 5), are
decoded and applied (format 16; import again to get them). Checked by loading 271 real models and by eye
on some, not against the official runtime; that parent and child colours multiply and screen is an assumption.
A deformer or drawable shows only while every parameter it follows is within its own keys, and a hidden
deformer hides what is below it. A crossfade blends a parameter except between separate states (something
shows only at each end and nothing that changes shows somewhere on the way), or where elements follow it but
none in sight, where it changes over half way.
The first rule comes from Live2D's editor manual and the models' structure, the second is this player's own.
Warps use the older (3.2) conversion, each grid cell split into two flat triangles, in files without MOC3
section 101 and where a warp's flag there is 0 (format 17; import again to get it). Points outside a warp's
grid run through a ring of cells to an even frame two grid widths out. Both rules come from how the artwork
of 271 real models lines up, not from the official runtime; the evidence for flag 0 is thin.
A `motion3.json` lip-sync curve is added into the parameters of the model's `LipSync` group at import, the native
framework's rule read in its source, not compared with the official runtime; import the model again to get it.
Looping (repeat) parameters are read from the per-parameter repeat flag (MOC3 section 54) and
stored in the package from format 6; those parameters are wrapped instead of clamped. Inference from motions
that key a parameter wholly beyond one end of its range is only the fallback for older packages, or sources
without the section, and it is reported where the motions suggest a repeat the source does not mark. The editor's "rightmost key
ignored" rule is read as "the maximum is the minimum", which rests on one real scene, while the key still shapes the
way there, which the artwork of 33 real models needs. Neither was compared with the official runtime.
A loose folder's inferred look-at rig also tilts the head (format 18; import again to get it).
A loose folder's resting motion (`idle`, `idle1`, ...) that holds the eyes open from start to end is given blinks at import
(import again to get it): the parameters are those of the model's `EyeBlink` group, which a host may blink by itself; when
and how fast is the median of 610 blinks in 257 real `idle` motions, not a rule of the source application.
Where a loose folder has several resting motions (`idle`, `idle1`, ...), its touch motions are taken to lead from the
one they open most like to the one they close most like (format 19; import again to get it, also
where the package was made before 2026-12-31). A click then plays
one that starts in the present pose and leaves the character where it ends; where none does, any other is played once and
comes back. The idle timer goes out along such a motion and comes home to the picked animation by as few of them as it
takes, one each time it is due, or by a crossfade where none lead there. In a model with such motions, a pick other than
the default that none leads out of has no idle variations. No file states this: it is
inferred from what shows in a motion's first and last frame, not checked against the source application.
A character whose idle timer has nothing of that kind and no other `idle` to play does something by itself while in its
default animation: one with the word `main` in its name (all 271 loose models have some, and nearly all open like the
resting pose), else one that a click could play. The names and that comparison are the only evidence.
A Spine rig that rests in an animation without length is a still picture, and its other animations without length are
other faces (347 of 1,298 real rigs have some): a click or the idle timer shows one for three seconds, our choice.
A loose folder's motion that carries a user data event with no value in its last half second hands back there to the
resting motion (the model3's `Idle` motion, else `idle`, or where a touch motion leads), fading until it ends, and is played
once when picked (import again to get it). Of the 6,403 motions of 271 real models that are neither resting ones nor
`effect`, 6,313 have one exactly half a second before the end, and no resting motion has, but no file says what it means. Touch motions without one blend over a quarter of a second of our choosing.
Where a loose folder has a resting motion (`idle`), its motion named `effect` is taken for scenery (clouds, lamps) and
loops under whichever other motion plays (format 20; import again to get it): the playing motion's curves win, but a curve
that only holds the resting value of a parameter the scenery moves is dropped at import. This too is inferred, from 228
real models, and stated by no file.

**All Spine decoders from 3.8 to 4.2 agree with the editor's own exports.** The official example
projects hold 86 skeletons as both `.skel` and `.json`: every `.skel` decodes to its
last byte, and both files of a pair draw the same while played, with no visible vertex more than 5.6
units apart, which is the rounding of the JSON (`real_spine_examples` in a2d-cli, opt-in). That does not cover a mistake both
decoders share, nor what those files lack (inherit keys, a reference scale other than 100). The
4.x binary decoder still validates hard (counts against remaining bytes, string references against the
table, an exact end-of-file check), so a wrong layout fails loudly. 4.2 beta binaries below 4.2.48
are refused: the layout changed during the beta.

The Spine constraint set is complete: IK, transform in all four modes, path, and the physics of 4.2.
They are pinned by property tests and hand-computed numbers, and physics by eye on four official
examples, not by comparison against the official runtime. The §11 cross-implementation check is still
outstanding. Physics is stepped only while a model plays; a pose that is only looked at (a scrub, the
frames of `preview -o`) shows it at rest. A bone or constraint that belongs to a skin acts only while
that skin is on (package format 24; import again to get it). A model opens in its default skin, unless that
shows less than half as many parts as the fullest one; then in the fullest. This is our rule, stated by no file. In Spine 4.x a bone placed by one constraint keeps that place
when a later constraint moves something above it (package format 22; import again to get it); 3.8 does not.
Window dragging does not push physics.

A loose folder's `pose3.json` is applied (package format 25; import again to get it): of each group one part shows,
chosen by the motions' part curves and faded in over the file's own time, and linked parts follow it. The rule was read in
the native framework's source and is not compared with the official runtime.

The Cubism Core decision in §13.1 is settled (independent MOC3 parser), and §12's first task —
the bundle inspector — is done (`animated2d inspect`).

---

## 2. The one rule that outranks everything

```
Game Asset Bundle / Extracted Files
        ↓  importers/     (asset discovery + reconstruction ONLY)
Source Format Detector
        ↓  formats/       (version-specific decoding → IR)
Spine Decoder | Cubism Decoder
        ↓
Normalized Animated2D Model (IR)
        ↓  runtime/       (deterministic evaluation)
Runtime / Animator
        ↓  renderer/      (source-format-neutral primitives)
Renderer
        ↓  desktop/
Desktop Host
```

**Game-specific knowledge must never leak downstream of `importers/`.**
**Source-version-specific knowledge must never leak downstream of `formats/`.**

If a change requires the renderer to know the string `"unity_spine"`, or requires the runtime to know
`"spine 3.8.99"`, the design is wrong. Stop and fix the layer above instead.

---

## 3. Stack & workspace layout

Rust, cargo workspace. Rendering via `wgpu`. Desktop shell via `winit` + `tray-icon`.
(Rationale and alternatives: §13 Open Decisions.)

| Crate | Spec module | Responsibility | May depend on |
|---|---|---|---|
| `a2d-core` | `core/` | IR types, math, animation data model, io traits, error types | — |
| `a2d-spine` | `formats/spine/` | version detect, v2/v3/v4 decoders, normalize → Generic Spine IR | core |
| `a2d-cubism` | `formats/cubism/` | moc3/motion3/physics decode, normalize → Generic Cubism model | core |
| `a2d-unity` | (support) | Unity serialized file / AssetBundle object graph reading | core |
| `a2d-import` | `importers/` | generic + unity_cubism + spine_bytes + unity_spine + cubism_files importers | core, unity, spine, cubism, pack |
| `a2d-pack` | (support) | `.a2dpack` read/write, manifest, deterministic serialization | core |
| `a2d-runtime` | `runtime/` | skeleton/param evaluation, timelines, constraints, mixing | core |
| `a2d-render` | `renderer/` | wgpu device, texture cache, batching, clipping/masks | core |
| `a2d-desktop` | `desktop/` | window, transparency, drag, click-through, tray, config | core, runtime, render, pack |
| `a2d-cli` | `tools/` | `animated2d` binary: inspect / import / validate / preview | everything |

**Dependency direction is one-way and enforced by review.**
`a2d-render` must not depend on `a2d-import`, `a2d-spine`, `a2d-cubism`, or `a2d-unity`.
`a2d-runtime` must not depend on `a2d-import` or `a2d-unity`.
If you need something from the wrong direction, move the type into `a2d-core`.

---

## 4. Non-negotiable implementation rules

From the spec (§19), plus repo-specific additions:

1. Do **not** tightly couple game importers to rendering.
2. Do **not** add a new renderer per game. One renderer, zero game branches.
3. Do **not** convert Spine assets to Cubism assets, or vice versa.
4. Normalize source data **before** runtime playback. The runtime consumes IR only.
5. Keep source-version-specific logic inside decoders (`a2d-spine/src/v3/`, etc.).
6. Prefer explicit typed data models over loosely typed maps.
   `HashMap<String, serde_json::Value>` must not appear in any public runtime or renderer API.
7. Add tests with **every** parser/runtime feature, in the same commit.
8. Preserve unknown fields when practical (`raw_extras`), but never let them reach runtime APIs.
9. Fail loudly on ambiguous format/version detection. Never guess between two candidates.
10. Avoid speculative abstraction until **two** concrete implementations require it.
11. Optimize only after correctness and visual parity are established.
12. Never treat source-game behavior as the canonical runtime model.
13. No `unwrap()` / `expect()` / `panic!()` in library crates on data-dependent paths.
    Parsers return `Result`; invariant violations that cannot come from input may `debug_assert!`.
14. Do not commit game assets. See §11.

**Explicit non-goals — do not build these:** Spine Editor or Cubism Editor compatibility,
model editing/authoring, export back to proprietary project formats, battle behavior,
server emulation, 3D rendering, exhaustive source-engine feature parity before basic viewing works.

---

## 5. Core interface

Every model implementation exposes the shared trait (`a2d-core`):

```rust
pub trait AnimatedModel {
    fn update(&mut self, dt: Duration) -> Result<(), RuntimeError>;
    fn emit(&self, out: &mut RenderList);          // instead of render(): no GPU in core
    fn play_animation(&mut self, name: &str, opts: PlayOptions) -> Result<(), RuntimeError>;
    fn stop_animation(&mut self, name: &str);
    fn set_expression(&mut self, name: &str) -> Result<(), RuntimeError>;
    fn current_expression(&self) -> Option<&str> { None }   // Spine: the name of its skin
    fn animations(&self) -> &[AnimationInfo];
    fn expressions(&self) -> &[ExpressionInfo];
    fn bounds(&self) -> Aabb;
    fn bounds_follow_pose(&self) -> bool { true }   // false when bounds is the same in every pose
    fn is_still(&self) -> bool { false }   // true when time alone does not change the pose
    fn hit_test(&self, x: f32, y: f32) -> Option<HitAreaId>;
    fn has_hit_areas(&self) -> bool { false }   // true when hit_test can return named areas
    fn dispose(&mut self);
}
```

Concrete impls: `GenericSpineModel`, `GenericCubismModel`.

`load()` from the spec is a constructor (`GenericSpineModel::load(pkg) -> Result<Self>`), not a
trait method — a trait method would force partially-initialized state.

`render()` from the spec is split: models **emit renderer-neutral primitives**, the renderer draws
them. This is what keeps the renderer source-format-neutral.

```rust
pub struct RenderMesh {
    pub vertices: Vec<Vec2>, pub uvs: Vec<Vec2>, pub indices: Vec<u16>,
    pub texture: TextureId, pub color: Rgba, pub dark_color: Option<Rgb>,
    pub blend_mode: BlendMode, pub clipping_mask: Option<MaskId>, pub z_order: u32,
}
```

**Do not force Spine and Cubism into a single low-level deformation model.**
They share `AnimatedModel` and `RenderMesh`. They share nothing below that.

---

## 6. Generic Spine IR

Source-version-independent. The runtime must never learn whether the source was 2.1, 3.8.99 or 4.1.

```
GenericSpineModel
├─ metadata      ├─ bones[]      ├─ slots[]     ├─ skins[]
├─ attachments[] ├─ constraints { ik[], transform[], path[], physics[] }
├─ animations[]  ├─ events[]     ├─ draw_order  └─ texture_atlases[]
```

- **Bone**: name, parent, local translation, rotation, scale, shear, transform/inherit mode.
- **Slot**: target bone, attachment ref, color, dark color, blend mode, draw order.
- **Attachments (priority order)**: Region → Mesh → Weighted/skinned mesh → Clipping → BoundingBox.
  Later: Point, Path.
- **Timelines (minimum)**: bone translate/rotate/scale/shear, slot color+alpha, attachment switch,
  draw order, mesh deform, events.
- **Interpolation**: linear, stepped, Bezier.
- **Constraints, in this order**: IK → Transform → Path → Physics.

Version decoders own all historical quirks. Each decoder translates *up* to the **latest** IR shape.
Prioritize only versions actually found in target assets. **Do not implement unused versions
speculatively** — but a version a target is known to ship counts as used.

A model must still load when unsupported constraint data exists — report, degrade, never corrupt.

---

## 7. Generic Cubism model

Separate normalized runtime model. **Cubism 3+ first** (the `unity_cubism` target uses a modern
Cubism Unity integration). Cubism 2 only later, behind its own decoder/runtime adapter.

```
GenericCubismModel
├─ moc data / runtime model  ├─ parameters[]  ├─ parts[]     ├─ drawables[]
├─ textures[]                ├─ motions[]     ├─ expressions[]
├─ physics                   ├─ pose          └─ hit_areas[]
```

Note: Unity-imported Cubism animations often no longer exist as raw `motion3.json`. The importer
must recover parameter curves from Unity `AnimationClip` objects, plus fade motion assets.

---

## 8. Importers

Importers do **asset discovery and reconstruction only**. No rendering logic, no runtime logic.
Output = a generic source-format package, or a normalized `.a2dpack`.

- **unity_cubism** — decrypted Unity AssetBundles / serialized assets. Detect Cubism assets under
  a `Live2D`-style resource path; extract MOC3 payload from `CubismMoc`/TextAsset-like data;
  extract `Texture2D`; find `AnimationClip`s originating from `*.motion3.json`; inspect fade
  motions; reconstruct model metadata.
- **cubism_files** — a loose folder with a `.model3.json`, its `.moc3`, textures, `motion3.json`,
  `physics3.json` and `pose3.json` files. Only the files the `.model3.json` names are read, and each must stay inside the folder.
- **spine_bytes** — `*.skel.bytes`, `*.atlas.txt`, `*.png`. Pair skeleton/atlas/textures, normalize
  suffixes internally (`.skel.bytes` → `.skel`, `.atlas.txt` → `.atlas`), detect Spine version,
  hand off to the right decoder.
- **unity_spine** — **standing / idle character models only.** Explicitly out of scope: shooting
  poses, battle rigs, weapons, aiming, combat VFX, cutscenes.

Normalized Cubism output shape:

```
character/
├─ model.json | internal manifest
├─ character.moc3
├─ textures/texture_00.png
├─ motions/
└─ metadata.json
```

---

## 9. `.a2dpack` — internal package format

The viewer loads packages, never raw game assets.

```
character.a2dpack/
├─ manifest.json   ├─ model.bin   ├─ textures/   ├─ animations/   └─ metadata/
```

```json
{
  "formatVersion": 25,
  "modelType": "spine",
  "sourceGame": "spine_bytes",
  "sourceFormat": "spine-3.8",
  "displayName": "CharacterName",
  "defaultAnimation": "idle",
  "textures": [],
  "animations": []
}
```

`model.bin` contains the **normalized IR**, never a raw source-game object graph.
Serialization must be **deterministic** (stable field order, sorted maps, fixed float formatting) —
golden tests depend on it. Bump `formatVersion` on any layout change and handle it in the loader.

---

## 10. Detection & error handling

**Detection never relies on file extensions alone.** Inspect content: MOC3 magic, Spine binary
version header, Spine JSON skeleton shape, atlas grammar, Unity serialized type metadata.
Importer-level detection may use path patterns, object names, Unity type names, neighboring assets,
bundle naming conventions. **Ambiguity is an error, not a coin flip.**

Errors must distinguish: unsupported format · unsupported source version · corrupt asset ·
missing texture · missing atlas · missing skeleton · unsupported runtime feature ·
game-specific reconstruction failure.

Never silently discard unsupported data. Prefer partial load + explicit degradation report:

```
Loaded with warnings:
- TransformConstraint timeline unsupported
- Event timeline ignored
- Missing expression: smile_02
```

Implement this as `LoadReport { warnings: Vec<Degradation> }` returned alongside the model, and
surface it in `animated2d inspect` and `validate`. A warning that no CLI surface prints is a bug.

---

## 11. Testing (mandatory)

| Kind | Covers |
|---|---|
| Unit | binary parsers, version detection, bone transforms, weighted skinning, interpolation, Bezier evaluation, draw order, clipping, atlas parsing, game-specific name normalization |
| Golden | `source asset → importer → IR → deterministic serialize` vs committed fixture |
| Visual regression | render fixed timestamps `0.0s / 0.25s / 0.5s / 1.0s`, compare framebuffer hash or image with tolerance |
| Cross-impl | compare geometry/appearance against official Spine / Cubism runtimes or known viewers |

Visual regression is the only thing that catches subtle deformation regressions. Treat a failing
image diff as a real failure until proven otherwise.

**Asset policy:** never commit extracted game assets or proprietary SDK binaries.
`tests/fixtures/` real assets live in a gitignored `tests/fixtures/local/`; committed fixtures are
synthetic or hand-authored minimal models plus serialized IR snapshots. If a test needs a real
asset, gate it behind `#[ignore]` + an env var and document it in `tests/README.md`.

---

## 12. Development order & first task

| Phase | Deliverable | Goal |
|---|---|---|
| 1 | atlas parser, skeleton decoder for one real target version, bones, slots, region + mesh + weighted mesh, basic timelines, GPU rendering | display one `spine_bytes` character correctly |
| 2 | deform, draw order, color, clipping, IK, transform constraints, mixing | idle animations play correctly across multiple characters |
| 3 | Unity bundle inspection, MOC3 extraction, Texture2D extraction, AnimationClip reconstruction, normalized Cubism package | display the sample Cubism bundle, play its idle |
| 4 | `GenericCubismModel : AnimatedModel` integrated into the shared viewer | one viewer, two runtimes |
| 5 | `unity_spine` importer (standing only) | one Unity-packaged Spine idle model via the Generic Spine runtime |
| 6 | transparent window, drag, click-through, tray, idle logic, config persistence | desktop mascot |

**First concrete task — do this before anything else:**

> Build an inspector for a decrypted Unity AssetBundle containing a Cubism model and output a
> structured inventory of all Cubism-related assets inside it.

Must identify: Unity version · Cubism MOC object / MOC3 payload · `Texture2D` assets ·
Prefab/GameObject hierarchy · `AnimationClip` names · Cubism fade motion data ·
`AnimatorController` references · original asset paths if retained.

Then implement an exporter reconstructing the minimum data needed to render the model outside Unity.

**Do not begin by implementing the desktop UI.** First milestone = successful model reconstruction
and preview.

**MVP is done when:** a `spine_bytes` Spine character imports and displays · a `unity_cubism` model imports
and displays · idle works for both · both open in the same viewer UI · renderer has zero
game-specific branches · viewer loads `.a2dpack`, not raw assets · parser/runtime tests pass ·
at least one visual regression test exists per runtime family.

---

## 13. Open decisions — ask the user, do not decide silently

1. **Cubism Core — DECIDED (2026-08-24): independent MOC3 parser.**
   `a2d-cubism` decodes MOC3 in Rust and does **not** link Live2D's proprietary Cubism Core.
   This keeps the project redistributable and free of proprietary binaries (§11, §16), at the
   cost of reverse-engineering an undocumented binary format. Consequences to hold to:
   parameter and deformer evaluation must be derived and tested, not assumed; every
   unrecognised MOC3 section is reported as a `Degradation`, never skipped silently; and
   visual parity against a known-good viewer is the acceptance bar, per §11 cross-impl.
   Do not add Cubism Core as a fallback without asking again.
2. **Desktop shell.** Default plan is `winit` + `wgpu` + `tray-icon` (transparent, click-through,
   always-on-top all work, and the wgpu surface is owned directly). Tauri v2 is the alternative if
   a Next.js control panel is wanted — but compositing wgpu under a WebView adds real friction.
   Current plan: native window for the character, optional separate control panel later.
3. **Unity deserialization — DECIDED (2026-08-25): purpose-built reader.**
   `a2d-unity` reads UnityFS containers and serialized files itself. The Rust options are young,
   the surface actually needed is small, and the importer boundary contains the cost. One
   dependency is taken — `lz4_flex`, decode-only — because a hand-rolled LZ4 bug would corrupt
   everything downstream silently. Validated against a real 2022.3 bundle: the object count and
   class histogram match UnityPy's exactly on the same file.
4. **Language.** If Rust is rejected, the module boundaries in §3 are the part that must survive;
   the crate names are not.

---

## 14. Commands

```bash
cargo build --workspace
cargo test  --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all

cargo run -p a2d-cli -- inspect  <input>
cargo run -p a2d-cli -- import   <input> -o <output.a2dpack>
cargo run -p a2d-cli -- validate <package>
cargo run -p a2d-cli -- preview  <package>

UPDATE_GOLDEN=1 cargo test -p a2d-spine   # regenerate golden fixtures (review the diff!)
```

### Build output

- Never set `CARGO_TARGET_DIR`. Every build (main tree, worktrees, subagents) uses the shared
  target dir from `.cargo/config.toml` (`C:/Development/.cargo-target/animated2d-previewer`).
- Do not create cargo target dirs in the scratchpad.
- If two builds must run at the same time, the second one may use
  `C:/Development/.cargo-target/animated2d-previewer-2` (no other slots).

`validate` must check: missing textures · unresolved attachments · unsupported timeline types ·
invalid bone parents · invalid slot references · malformed atlas references · unsupported constraints.

---

## 15. Subagents

Delegate to the agent that owns the layer. Agents are in `.claude/agents/`.

**Model policy:** investigation runs on Opus 5.5; escalate to Fable 5.2 (pass `model: fable` on
the Agent call) only for hard research — reverse-engineering an undocumented layout (e.g. Unity
`AnimationClip` curve data, unknown MOC3 sections), or a question Opus already failed to settle.
Fable costs about twice Opus. Coding runs on Sonnet 5.5, review runs on Opus 5.5. The `model:`
frontmatter of each agent encodes the defaults — keep it that way when adding agents.

| Agent | Role | Model | Owns |
|---|---|---|---|
| `researcher` | investigate | opus (fable when hard) | read-only codebase/format research → a plan with owners per step |
| `format-detective` | investigate | opus | detection heuristics, magic numbers, version sniffing, `inspect`/`validate` |
| `spine-decoder` | code | sonnet | `a2d-spine` — version decoders → Generic Spine IR |
| `cubism-decoder` | code | sonnet | `a2d-cubism` — moc3/motion3/physics/pose → Generic Cubism model |
| `unity-importer` | code | sonnet | `a2d-unity`, `a2d-import` — bundle spelunking, asset reconstruction |
| `animation-runtime` | code | sonnet | `a2d-runtime` — timelines, curves, skinning, constraints, mixing |
| `renderer-engineer` | code | sonnet | `a2d-render` — wgpu, blending, masks, batching, high-DPI |
| `desktop-host` | code | sonnet | `a2d-desktop` — transparent window, drag, click-through, tray, config |
| `test-engineer` | code | sonnet | unit/golden/visual-regression harnesses, fixture hygiene |
| `code-reviewer` | review | opus | correctness, robustness, test quality of a diff |
| `architecture-guardian` | review | opus | layering/dependency review — run before any merge that touches ≥2 crates |

Standard flow: `researcher` → owning coding agent(s), layer by layer → `code-reviewer` →
`architecture-guardian` last when ≥2 crates are touched. Skip the research step for changes
whose location and approach are already known.

---

## 16. Legal / ethical boundary

This project is for **academic and personal use**: studying how these undocumented formats work
and recording the findings, and viewing assets the user has extracted from software they own,
offline and privately. Both halves matter — where a format is reverse-engineered, write down what
established each claim, not only the layout (see `docs/cubism-moc3.md`).

Do not add DRM circumvention, license-check bypass, game-server communication, or account
automation. Do not commit or redistribute game assets or proprietary SDK binaries, and do not add
anything that distributes extracted assets to third parties.
If a task drifts toward those, stop and say so.

This is the project's intended scope, not a licence term: the code stays MIT / Apache-2.0, and
nothing here narrows what that grants.
