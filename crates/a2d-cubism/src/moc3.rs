//! The MOC3 container.
//!
//! # How this was worked out
//!
//! MOC3 is undocumented and this is an independent parser (CLAUDE.md §13.1: no
//! Cubism Core). Everything below was derived from a real model and then
//! *checked against an independent source* rather than assumed:
//!
//! * The counts, and which count means what, were confirmed by comparing them
//!   with the same model's Unity components — 195 parts, 601 drawables, 849
//!   parameters, matching exactly.
//! * The identifier tables were confirmed by comparing every id against the
//!   `CubismPart` / `CubismDrawable` / `CubismParameter` object names on the
//!   Unity side. All three sets matched exactly.
//! * Which array holds parameter minimums, maximums and defaults was settled by
//!   the only assignment under which `min <= default <= max` holds for all 849,
//!   and the result is textbook Cubism (`ParamAngleX` spans ±30,
//!   `ParamEyeLOpen` runs 0 to 1.2 with a default of 1).
//! * The canvas fields were settled by the origin being exactly half the size,
//!   which fixes the field order.
//! * The drawable tables were settled by arithmetic that only closes if they
//!   are read right: the per-drawable offsets are cumulative, so each must
//!   equal the previous plus its own size, and the last must account for
//!   exactly the totals the count table declares. On a real model both close
//!   exactly, and all 27756 triangle indices land inside their own mesh.
//!
//! Anything *not* on that list is left unparsed rather than guessed at. The
//! section table is exposed raw so later work can extend this without having to
//! re-derive the frame.
//!
//! * The keyform pool's division was settled by prediction rather than by
//!   fitting. Walking it — warp deformers first, each keyform padded to a
//!   multiple of eight points, then drawables by the same rule — reproduces
//!   every one of the 9554 stored offsets exactly and ends precisely on the
//!   declared total. A wrong padding rule or a wrong ordering would miss on the
//!   very first deformer.
//! * The warp grid orientation — which division count is columns — was settled
//!   by reading every non-square grid in six models both ways: with
//!   `divisions.1 + 1` points to a row, 713 of 729 grids are perfectly
//!   monotone lattices; the other reading interleaves rows and makes not one
//!   of them monotone. See [`WarpDeformer::divisions`].
//!
//! These coordinates were once read the other way round — pairs swapped, angles
//! negated, the lattice transposed — on a determinant argument that was
//! backwards. See [`crate::eval`] for what it was and why it failed.
//!
//! # What is missing
//!
//! **There is no resting pose in a MOC3.** A drawable's coordinates are not
//! stored as such; they are produced by blending that drawable's keyforms
//! according to the current parameter values. Which element owns which keyforms
//! is now known, and each element's keyforms are addressable — but the
//! coordinates in them are in the space of whatever deforms the element, not in
//! world space, so they still cannot be drawn as they stand.
//!
//! What remains is the evaluation: which parameters drive which keyforms and
//! with what weights, and then walking the deformer chain — warp grids and
//! rotation deformers — to carry a drawable's vertices out to the canvas. That
//! is the part with no independent source to check against. Everything read so
//! far could be confirmed against the model's Unity components or against
//! arithmetic that had to close; deformation can only be confirmed by looking
//! at the result, which is what spec §11 means by visual parity.
//!
//! # Layout
//!
//! ```text
//! 0x00  "MOC3"
//! 0x04  u8   format version
//! 0x05  u8   non-zero if the file is big-endian
//! 0x06  ..   reserved to 0x40
//! 0x40  u32[] section offsets; the first one marks where the table ends
//! ```
//!
//! Every section is an array addressed by offset, and sections are padded, so a
//! section's size is only an upper bound on the bytes it uses.

use a2d_core::{DecodeError, Rgb};

// The model's own types live in `a2d-core`, because a package stores them and
// `a2d-pack` may not depend on a format crate. Re-exported rather than moved
// out of reach: `a2d_cubism::Drawable` is where a reader of this crate expects
// to find them.
pub use a2d_core::ir::cubism::{BlendLimit, BlendShape, BlendTarget, KeyformColor};
pub use a2d_core::ir::cubism::{
    Canvas, Counts, CubismIr, Deformer, DeformerKind, Drawable, KeyformBinding, Keyforms, Parameter, ParameterBinding,
    RotationDeformer, RotationKeyform, WarpDeformer,
};
pub use a2d_core::ir::cubism::{CurveKey, Motion, MotionCurve};
pub use a2d_core::ir::cubism::{DrawOrderGroup, DrawOrderObject};
pub use a2d_core::ir::cubism::{Glue, GluePair};

/// One 64-byte fixed-width identifier slot.
const ID_LEN: usize = 64;

/// Section indices, as positions in the offset table.
///
/// The table is positional by design — that is what makes the format
/// addressable — so these are constants rather than something to search for.
/// Every one is checked on parse: a section that does not hold exactly the
/// declared number of well-formed entries is an error, so a wrong index here
/// fails loudly instead of returning a plausible model.
mod section {
    pub const COUNTS: usize = 0;
    pub const CANVAS: usize = 1;
    pub const PART_IDS: usize = 3;
    /// One `u32` per part: the part it sits in, `u32::MAX` at a root.
    pub const PART_PARENTS: usize = 9;
    pub const DEFORMER_IDS: usize = 11;
    pub const DRAWABLE_IDS: usize = 33;
    pub const PARAMETER_IDS: usize = 50;
    pub const PARAMETER_MAXIMUMS: usize = 51;
    pub const PARAMETER_MINIMUMS: usize = 52;
    pub const PARAMETER_DEFAULTS: usize = 53;
    /// One little-endian `u32` per parameter, 0 or 1: the editor's "repeat"
    /// switch. Addressed and aligned like sections 51 to 53.
    pub const PARAMETER_REPEATS: usize = 54;
    /// One `u32` per parameter holding the editor's display precision (3 on
    /// every parameter of every model examined). Not read: it affects how the
    /// editor prints a value and nothing about how the model moves.
    #[allow(dead_code)]
    pub const PARAMETER_DECIMAL_PLACES: usize = 55;
    pub const GLUE_IDS: usize = 90;
    // Glue, sections 91 to 100. Each is per glue except the last three, which
    // are per pair-list entry and per glue keyform.
    /// Which keyform binding drives each glue's intensity.
    pub const GLUE_KEYFORM_BINDING: usize = 91;
    pub const GLUE_KEYFORM_BEGIN: usize = 92;
    pub const GLUE_KEYFORM_COUNT: usize = 93;
    /// The two meshes each glue joins, as drawable indices.
    pub const GLUE_MESH_A: usize = 94;
    pub const GLUE_MESH_B: usize = 95;
    /// Each glue's range in the pair-entry lists below.
    pub const GLUE_PAIR_BEGIN: usize = 96;
    pub const GLUE_PAIR_COUNT: usize = 97;
    /// One weight per pair-list entry. Entries come in twos: weight A, then B.
    pub const GLUE_WEIGHTS: usize = 98;
    /// One **u16** vertex index per pair-list entry: vertex in A, then in B.
    pub const GLUE_VERTICES: usize = 99;
    /// One intensity per glue keyform.
    pub const GLUE_INTENSITIES: usize = 100;

    pub const DRAWABLE_PARENT_DEFORMERS: usize = 40;
    /// Which part each drawable belongs to. `u32::MAX` for none.
    pub const DRAWABLE_PART: usize = 39;
    /// Texture page each drawable samples.
    pub const DRAWABLE_TEXTURE: usize = 41;
    /// One **byte** per drawable of constant flags -- not a word array, which
    /// is why a scan assuming four-byte entries walks straight past it.
    ///
    /// Bit 0 additive blend, bit 1 multiply blend, bit 2 double sided, bit 3
    /// inverted mask.
    pub const DRAWABLE_FLAGS: usize = 42;
    /// Where this drawable's clipping masks begin, in [`DRAWABLE_MASKS`].
    ///
    /// Begin plus count equals the next drawable's begin, exactly, for every
    /// adjacent pair in a real model -- which is what identified the pair.
    pub const DRAWABLE_MASK_BEGIN: usize = 47;
    pub const DRAWABLE_MASK_COUNT: usize = 48;
    /// Every drawable's mask list, end to end, as drawable indices;
    /// `u32::MAX` for a mask that is not in the file.
    ///
    /// Located by elimination: it is the only section in all three models
    /// checked whose length matches the count table's mask total and whose
    /// every entry is a valid drawable index.
    pub const DRAWABLE_MASKS: usize = 80;
    pub const DRAWABLE_VERTEX_COUNTS: usize = 43;
    /// Offsets into the shared coordinate arrays, counted in *floats*.
    pub const DRAWABLE_VERTEX_OFFSETS: usize = 44;
    pub const DRAWABLE_INDEX_OFFSETS: usize = 45;
    pub const DRAWABLE_INDEX_COUNTS: usize = 46;

    /// Texture coordinates for every vertex of every drawable, end to end.
    pub const VERTEX_UVS: usize = 78;
    /// Triangle indices for every drawable, end to end, local to each drawable.
    pub const VERTEX_INDICES: usize = 79;

    pub const DEFORMER_PARENT: usize = 16;
    /// 0 for a warp deformer, 1 for a rotation deformer.
    pub const DEFORMER_TYPE: usize = 17;
    /// Index within the warp or rotation list, whichever this deformer is.
    pub const DEFORMER_INDEX_IN_TYPE: usize = 18;

    pub const WARP_KEYFORM_BINDING: usize = 19;
    pub const WARP_KEYFORM_BEGIN: usize = 20;
    pub const WARP_KEYFORM_COUNT: usize = 21;
    pub const WARP_GRID_POINTS: usize = 22;
    pub const WARP_DIVISIONS_A: usize = 23;
    pub const WARP_DIVISIONS_B: usize = 24;

    pub const ROTATION_KEYFORM_BINDING: usize = 25;
    pub const ROTATION_KEYFORM_BEGIN: usize = 26;
    pub const ROTATION_KEYFORM_COUNT: usize = 27;
    /// One constant angle per rotation deformer, in degrees, added to whatever
    /// its keyforms blend to. See [`RotationDeformer::base_angle`].
    pub const ROTATION_BASE_ANGLE: usize = 28;

    /// Draw-order groups, sections 81 to 85, one entry per group (count slot
    /// 18): where the group's object list begins in the flat object arrays,
    /// how many objects it holds directly, how many it holds counting nested
    /// groups, and the largest and smallest draw order among its drawables.
    pub const DRAW_GROUP_OBJECT_BEGIN: usize = 81;
    pub const DRAW_GROUP_OBJECT_COUNT: usize = 82;
    /// Not read: the art meshes in the group's subtree, part objects excluded.
    #[allow(dead_code)]
    pub const DRAW_GROUP_TOTAL_OBJECT_COUNT: usize = 83;
    /// Not read; recorded because on every real model they equal the maximum
    /// and minimum of [`DRAWABLE_KEYFORM_DRAW_ORDER`], which is what makes the
    /// grouping reading of these sections credible.
    #[allow(dead_code)]
    pub const DRAW_GROUP_MAX_DRAW_ORDER: usize = 84;
    #[allow(dead_code)]
    pub const DRAW_GROUP_MIN_DRAW_ORDER: usize = 85;
    /// Per part: its keyform binding, and where its keyforms begin and how
    /// many, indexing [`PART_DRAW_ORDER`].
    pub const PART_KEYFORM_BINDING: usize = 4;
    pub const PART_KEYFORM_BEGIN: usize = 5;
    pub const PART_KEYFORM_COUNT: usize = 6;
    /// The draw order of each part keyform.
    pub const PART_DRAW_ORDER: usize = 58;
    /// Draw-order group objects, sections 86 to 88, one entry per object (count
    /// slot 19): the kind (0 art mesh, 1 part), the drawable or part it names,
    /// and the group it opens when it is a part (-1 for none).
    pub const DRAW_OBJECT_TYPE: usize = 86;
    /// The object list of a draw-order group, as drawable indices when the
    /// type is 0.
    ///
    /// This is **not** a paint sequence: drawing it as given is wrong at rest on
    /// three of the four models checked (on the fourth the list alone is
    /// exact). It orders drawables only among those with an equal draw order
    /// -- the earlier entry paints first. Reading it as a per-drawable key
    /// instead gives the inverse permutation, which draws the face skin over
    /// the eyes.
    pub const DRAW_OBJECT_INDEX: usize = 87;
    pub const DRAW_OBJECT_SELF_INDEX: usize = 88;
    pub const DRAWABLE_KEYFORM_BINDING: usize = 34;
    pub const DRAWABLE_KEYFORM_BEGIN: usize = 35;
    pub const DRAWABLE_KEYFORM_COUNT: usize = 36;

    /// Per parameter, the range of parameter bindings it drives. A begin of
    /// `u32::MAX` means the parameter drives nothing.
    pub const PARAMETER_BINDING_BEGIN: usize = 56;
    pub const PARAMETER_BINDING_COUNT: usize = 57;

    /// Opacity carried by each rotation keyform.
    pub const ROTATION_KEYFORM_OPACITY: usize = 61;
    pub const ROTATION_KEYFORM_ANGLE: usize = 62;
    pub const ROTATION_KEYFORM_ORIGIN_X: usize = 63;
    pub const ROTATION_KEYFORM_ORIGIN_Y: usize = 64;
    pub const ROTATION_KEYFORM_SCALE: usize = 65;

    /// The parameter binding each keyform-binding entry points at.
    pub const PARAMETER_BINDING_REFS: usize = 72;
    pub const KEYFORM_BINDING_BEGIN: usize = 73;
    pub const KEYFORM_BINDING_COUNT: usize = 74;
    pub const PARAMETER_KEY_BEGIN: usize = 75;
    pub const PARAMETER_KEY_COUNT: usize = 76;
    pub const PARAMETER_KEYS: usize = 77;

    /// Opacity carried by each *drawable* keyform.
    ///
    /// Identified by shape: one float per drawable keyform, every value inside
    /// `[0, 1]`, and only a handful of distinct values across a whole model --
    /// which is what an opacity track looks like and what none of the
    /// neighbouring sections do.
    pub const DRAWABLE_KEYFORM_OPACITY: usize = 68;
    /// Draw order carried by each *drawable* keyform.
    ///
    /// Identified the same way: one float per drawable keyform, spanning 200 to
    /// 1000 across the real models measured, most values at 500. Cubism's draw
    /// order runs 0 to 1000 about a default of 500, so this is the animated
    /// order that decides the painting, with the
    /// tie-break list in [`DRAW_OBJECT_INDEX`].
    pub const DRAWABLE_KEYFORM_DRAW_ORDER: usize = 69;
    /// Opacity carried by each *warp* deformer keyform.
    ///
    /// Identified like [`DRAWABLE_KEYFORM_OPACITY`]: one float per warp
    /// keyform (the count is the number of warp keyforms, and the room before
    /// the next section holds exactly that many after padding), in the models it
    /// was identified on every value inside `[0, 1]` (other real files hold a
    /// few strays outside it), two or three distinct values per model with a few
    /// hundred zeros. It is the warp counterpart of
    /// [`ROTATION_KEYFORM_OPACITY`].
    pub const WARP_KEYFORM_OPACITY: usize = 59;

    /// Where each *warp* keyform's coordinates begin, in floats. The drawable
    /// ones, listed by section 70, follow the same rule after the warps.
    pub const KEYFORM_POSITION_OFFSETS: usize = 60;
    /// Every keyform's vertex coordinates, end to end.
    pub const KEYFORM_POSITIONS: usize = 71;
    /// Where each *drawable* keyform's coordinates begin, in floats.
    pub const DRAWABLE_KEYFORM_POSITION_OFFSETS: usize = 70;

    /// From version 2, per warp: 1 for bilinear cells, 0 for split ones.
    /// Version 1 has no such section and splits them all.
    pub const WARP_BILINEAR: usize = 101;

    // Keyform colours and blend shapes, from version 4. Sections 102 to 104
    // (eight zero bytes per parameter and each parameter's key range), 114
    // (parameter kind) and 119 (index of the base key) are not needed to pose a
    // model.
    /// Version 4: per warp, rotation and drawable, the colour of its first
    /// keyform; the rest follow one by one.
    pub const WARP_COLOR_BEGIN: usize = 105;
    pub const ROTATION_COLOR_BEGIN: usize = 106;
    pub const DRAWABLE_COLOR_BEGIN: usize = 107;
    /// The colour tables, one section per channel: red, green, blue.
    pub const MULTIPLY_COLORS: usize = 108;
    pub const SCREEN_COLORS: usize = 111;
    /// Per parameter, the range of blend-parameter bindings it owns.
    pub const PARAMETER_BLEND_BEGIN: usize = 115;
    pub const PARAMETER_BLEND_COUNT: usize = 116;
    /// Per blend-parameter binding, its range in [`PARAMETER_KEYS`].
    pub const BLEND_KEY_BEGIN: usize = 117;
    pub const BLEND_KEY_COUNT: usize = 118;
    /// Per blend-shape binding: the blend-parameter binding it follows, its
    /// keyforms in the target kind's tables, and its range of limit references.
    pub const BLEND_SHAPE_PARAMETER_BINDING: usize = 120;
    pub const BLEND_SHAPE_KEYFORM_BEGIN: usize = 121;
    pub const BLEND_SHAPE_KEYFORM_COUNT: usize = 122;
    pub const BLEND_SHAPE_LIMIT_BEGIN: usize = 123;
    pub const BLEND_SHAPE_LIMIT_COUNT: usize = 124;
    /// The first of three sections per kind of target: the target, and its
    /// range of blend-shape bindings (begin, count).
    pub const BLEND_WARPS: usize = 125;
    pub const BLEND_DRAWABLES: usize = 128;
    /// Indices of limits.
    pub const BLEND_LIMIT_REFS: usize = 131;
    /// Per limit: the parameter that drives it and its range of points.
    pub const LIMIT_PARAMETER: usize = 132;
    pub const LIMIT_POINT_BEGIN: usize = 133;
    pub const LIMIT_POINT_COUNT: usize = 134;
    pub const LIMIT_POINT_VALUES: usize = 135;
    pub const LIMIT_POINT_WEIGHTS: usize = 136;
    /// Version 5: per keyform, the index of its multiply colour, followed by
    /// the section of screen colour indices.
    pub const WARP_COLOR_INDICES: usize = 137;
    pub const ROTATION_COLOR_INDICES: usize = 139;
    pub const DRAWABLE_COLOR_INDICES: usize = 141;
    /// Version 5 targets, laid out like [`BLEND_WARPS`].
    pub const BLEND_PARTS: usize = 143;
    pub const BLEND_ROTATIONS: usize = 146;
    pub const BLEND_GLUES: usize = 149;
}

/// Index into the count table.
mod count {
    pub const PARTS: usize = 0;
    pub const DEFORMERS: usize = 1;
    pub const WARP_DEFORMERS: usize = 2;
    pub const ROTATION_DEFORMERS: usize = 3;
    pub const DRAWABLES: usize = 4;
    pub const PARAMETERS: usize = 5;
    /// Draw-order groups.
    pub const DRAW_GROUPS: usize = 18;
    /// Objects across every draw-order group.
    pub const DRAW_OBJECTS: usize = 19;
    pub const GLUES: usize = 20;
    /// Total entries across every glue's pair list.
    pub const GLUE_PAIR_ENTRIES: usize = 21;
    /// Total glue keyforms.
    pub const GLUE_KEYFORMS: usize = 22;
    /// Total part keyforms.
    pub const PART_KEYFORMS: usize = 6;
    pub const ROTATION_KEYFORMS: usize = 8;
    pub const PARAMETER_BINDING_REFS: usize = 11;
    pub const KEYFORM_BINDINGS: usize = 12;
    pub const PARAMETER_BINDINGS: usize = 13;
    pub const PARAMETER_KEYS: usize = 14;
    pub const WARP_KEYFORMS: usize = 7;
    pub const DRAWABLE_KEYFORMS: usize = 9;
    pub const KEYFORM_POSITION_FLOATS: usize = 10;
    /// Total entries in the flat clipping-mask list.
    pub const DRAWABLE_MASKS: usize = 17;
    pub const UV_FLOATS: usize = 15;
    pub const INDICES: usize = 16;
    // Version 4 and later; earlier files hold padding or garbage here.
    pub const MULTIPLY_COLORS: usize = 23;
    pub const SCREEN_COLORS: usize = 24;
    pub const BLEND_PARAMETER_BINDINGS: usize = 25;
    pub const BLEND_SHAPE_BINDINGS: usize = 26;
    pub const BLEND_WARPS: usize = 27;
    pub const BLEND_DRAWABLES: usize = 28;
    pub const BLEND_LIMIT_REFS: usize = 29;
    pub const LIMITS: usize = 30;
    pub const LIMIT_POINTS: usize = 31;
    // Version 5 and later.
    pub const BLEND_PARTS: usize = 32;
    pub const BLEND_ROTATIONS: usize = 33;
    pub const BLEND_GLUES: usize = 34;
}

/// Coordinates are stored padded to a multiple of eight points.
///
/// Every one of the model's keyform offsets is reproduced exactly by this rule,
/// which is what identified it: the padding is for vectorised evaluation, and
/// it has to be stepped over rather than read.
fn padded_points(points: u32) -> u64 {
    u64::from(points).div_ceil(8) * 8
}

/// A parsed MOC3 file: the normalized model, plus the container it arrived in.
///
/// The model itself is [`CubismIr`], which lives in `a2d-core` because a
/// package stores it. What stays here is what is specific to MOC3 -- the
/// format version and the section table -- so that loading a package needs no
/// MOC3 decoder at all.
///
/// [`Deref`](std::ops::Deref) reaches the model, so `moc.drawables` and
/// `moc.pose(..)` read as they always did.
#[derive(Debug, Clone)]
pub struct Moc3 {
    pub version: u8,
    pub counts: Counts,
    /// Every section offset, so later work can reach data this does not decode.
    pub sections: Vec<u32>,
    /// The model, in the shape everything downstream of `formats/` uses.
    pub model: CubismIr,
    /// What the file did not carry that the model would have used, for the
    /// caller to report. Empty for a complete file.
    pub notes: Vec<String>,
}

impl std::ops::Deref for Moc3 {
    type Target = CubismIr;

    fn deref(&self) -> &CubismIr {
        &self.model
    }
}

impl std::ops::DerefMut for Moc3 {
    fn deref_mut(&mut self) -> &mut CubismIr {
        &mut self.model
    }
}

impl From<Moc3> for CubismIr {
    fn from(moc: Moc3) -> CubismIr {
        moc.model
    }
}

impl Moc3 {
    /// Highest format version whose section layout has been checked.
    ///
    /// Later versions append sections rather than reorder them, so they are
    /// attempted; the per-section validation below is what catches it if that
    /// assumption ever fails.
    pub const VERIFIED_VERSION: u8 = 5;

    pub fn parse(bytes: &[u8]) -> Result<Moc3, DecodeError> {
        if bytes.len() < 0x40 {
            return Err(DecodeError::corrupt(format!("a MOC3 file is at least 64 bytes; this one is {}", bytes.len())));
        }
        if &bytes[..4] != b"MOC3" {
            return Err(DecodeError::UnsupportedFormat(format!(
                "not a MOC3 file: it starts with {:02x?}",
                &bytes[..4]
            )));
        }
        let version = bytes[4];
        if version == 0 {
            return Err(DecodeError::corrupt("the MOC3 header declares version 0".to_string()));
        }
        if bytes[5] != 0 {
            // Every model seen is little-endian, and a big-endian one would need
            // every read below to flip. Refusing beats reading it backwards.
            return Err(DecodeError::UnsupportedFormat("this MOC3 is big-endian, which is not read here".to_string()));
        }

        let sections = read_section_table(bytes)?;
        let counts = read_counts(bytes, &sections)?;
        let canvas = read_canvas(bytes, &sections)?;

        let part_ids = read_ids(bytes, &sections, section::PART_IDS, counts.parts, "part")?;
        let deformer_ids = read_ids(bytes, &sections, section::DEFORMER_IDS, counts.deformers, "deformer")?;
        let drawable_ids = read_ids(bytes, &sections, section::DRAWABLE_IDS, counts.drawables, "drawable")?;
        let glue_ids = read_ids(bytes, &sections, section::GLUE_IDS, counts.glues, "glue")?;

        let parameter_ids = read_ids(bytes, &sections, section::PARAMETER_IDS, counts.parameters, "parameter")?;
        let maximums = read_floats(bytes, &sections, section::PARAMETER_MAXIMUMS, counts.parameters, "maximum")?;
        let minimums = read_floats(bytes, &sections, section::PARAMETER_MINIMUMS, counts.parameters, "minimum")?;
        let defaults = read_floats(bytes, &sections, section::PARAMETER_DEFAULTS, counts.parameters, "default")?;

        let mut notes = Vec::new();
        let mut parameters = Vec::with_capacity(parameter_ids.len());
        for (i, id) in parameter_ids.into_iter().enumerate() {
            let (minimum, maximum, mut default) = (minimums[i], maximums[i], defaults[i]);
            if !(minimum.is_finite() && maximum.is_finite() && default.is_finite()) {
                return Err(DecodeError::corrupt(format!(
                    "parameter {id:?} has a non-finite range ({minimum}..{maximum}, default {default})"
                )));
            }
            if minimum > maximum {
                // The ordering of these three arrays was derived from this
                // relation holding, so a violation means the layout is wrong.
                return Err(DecodeError::corrupt(format!(
                    "parameter {id:?} has minimum {minimum} above maximum {maximum}: \
                     the parameter arrays are not where this version puts them"
                )));
            }
            // A package with a default outside the range is refused, and playback
            // would hold or wrap the value into it anyway.
            let held = default.clamp(minimum, maximum);
            if held != default {
                notes.push(format!(
                    "parameter {id:?} defaults to {default} outside {minimum}..{maximum}; {held} is used"
                ));
                default = held;
            }
            parameters.push(Parameter { id, minimum, maximum, default });
        }

        let part_parents = read_part_parents(bytes, &sections, part_ids.len(), &mut notes);
        let parameter_repeats = read_parameter_repeats(bytes, &sections, counts.parameters, &mut notes)?;

        let parameter_bindings = read_parameter_bindings(bytes, &sections, &counts)?;
        let keyform_bindings = read_keyform_bindings(bytes, &sections, &parameter_bindings)?;
        let drawables = read_drawables(bytes, &sections, &counts, &drawable_ids, &mut notes)?;
        let warp_deformers = read_warp_deformers(bytes, &sections, &counts, &deformer_ids, version, &mut notes)?;
        let (mut rotation_deformers, rotation_keyforms) =
            read_rotation_deformers(bytes, &sections, &counts, &mut notes)?;
        let deformers = read_deformers(bytes, &sections, &counts, &deformer_ids)?;
        for d in &deformers {
            if let DeformerKind::Rotation(i) = d.kind {
                if let Some(r) = rotation_deformers.get_mut(i as usize) {
                    r.id = d.id.clone();
                }
            }
        }
        check_keyform_grids(&keyform_bindings, &parameter_bindings, &warp_deformers, &rotation_deformers, &drawables)?;
        let (mut blend_shapes, blend_limits) =
            if version >= 4 { read_blend_shapes(bytes, &sections, &counts, version)? } else { Default::default() };
        // Each element's own keyforms come first in its kind's tables; those of
        // blend shapes fill the rest.
        let warp_ranges: Vec<_> = warp_deformers.iter().map(|w| (w.keyform_begin, w.keyform_count)).collect();
        let rotation_ranges: Vec<_> = rotation_deformers.iter().map(|r| (r.keyform_begin, r.keyform_count)).collect();
        let drawable_ranges: Vec<_> = drawables.iter().map(|d| (d.keyform_begin, d.keyform_count)).collect();
        let (warp_kind, rotation_kind, drawable_kind) =
            (BlendTarget::Warp(0), BlendTarget::Rotation(0), BlendTarget::Drawable(0));
        for (what, kind, ranges, slot) in [
            ("warp deformers", &warp_kind, &warp_ranges, count::WARP_KEYFORMS),
            ("rotation deformers", &rotation_kind, &rotation_ranges, count::ROTATION_KEYFORMS),
            ("drawables", &drawable_kind, &drawable_ranges, count::DRAWABLE_KEYFORMS),
        ] {
            if !ranges.is_empty() {
                check_keyform_total(bytes, &sections, what, slot, ranges, &blend_shapes, kind)?;
            }
        }
        let keyforms = read_keyforms(bytes, &sections, &warp_deformers, &drawables, &blend_shapes)?;
        let (glues, glue_intensities) =
            read_glues(bytes, &sections, &counts, &drawables, &keyform_bindings, &parameter_bindings, &blend_shapes)?;
        let [warp_keyform_colors, rotation_keyform_colors, drawable_keyform_colors] = if version >= 4 {
            read_keyform_colors(
                bytes,
                &sections,
                version,
                [
                    (&warp_ranges, keyforms.warp_offsets.len()),
                    (&rotation_ranges, rotation_keyforms.len()),
                    (&drawable_ranges, keyforms.drawable_offsets.len()),
                ],
            )?
        } else {
            Default::default()
        };
        let (draw_order, draw_groups, part_groups) =
            read_draw_order(bytes, &sections, &counts, drawables.len(), &mut notes)?;

        // A model that predates these sections, or one whose layout moved them,
        // is read without them rather than refused: a drawn model missing its
        // opacity track is worth more than no model at all, and the absence is
        // visible as an empty vector rather than as silently opaque data.
        let drawable_keyform_count = keyforms.drawable_offsets.len() as u32;
        let optional = |index: usize, what: &str| -> Vec<f32> {
            read_floats(bytes, &sections, index, drawable_keyform_count, what).unwrap_or_default()
        };
        let drawable_keyform_opacities = optional(section::DRAWABLE_KEYFORM_OPACITY, "drawable opacity");
        // The draw-order track decides paint order, so it is held to the warp
        // opacity standard below rather than the lenient one above: only a
        // section the file does not have is tolerated, and that is reported.
        let drawable_keyform_draw_orders = if drawable_keyform_count == 0 {
            Vec::new()
        } else if section_offset(&sections, section::DRAWABLE_KEYFORM_DRAW_ORDER, "drawable draw order").is_err() {
            notes.push("no drawable draw-order track; every drawable takes the default draw order 500".to_string());
            Vec::new()
        } else {
            let values = read_floats(
                bytes,
                &sections,
                section::DRAWABLE_KEYFORM_DRAW_ORDER,
                drawable_keyform_count,
                "drawable draw order",
            )?;
            if let Some(bad) = values.iter().find(|v| !v.is_finite()) {
                return Err(DecodeError::corrupt(format!("a drawable keyform draw order of {bad} is not finite")));
            }
            values
        };
        // Warp opacity is held to a stricter standard than the two above: it
        // hides whole subtrees, so a section that is present but runs past the
        // data, or holds a value that is not a number, is an error. Only a
        // section the file does not have at all is tolerated, and reported.
        // Real files stray outside [0, 1]; posing clamps the blended value.
        let warp_keyform_count = keyforms.warp_offsets.len() as u32;
        let warp_keyform_opacities = if warp_keyform_count == 0 {
            Vec::new()
        } else if section_offset(&sections, section::WARP_KEYFORM_OPACITY, "warp opacity").is_err() {
            notes.push("the source has no warp opacity track; warps are drawn opaque".to_string());
            Vec::new()
        } else {
            let values =
                read_floats(bytes, &sections, section::WARP_KEYFORM_OPACITY, warp_keyform_count, "warp opacity")?;
            if let Some(bad) = values.iter().find(|v| !v.is_finite()) {
                return Err(DecodeError::corrupt(format!("a warp keyform opacity of {bad} is not finite")));
            }
            values
        };

        let mut moc = Moc3 {
            version,
            counts,
            sections,
            notes,
            model: CubismIr {
                canvas,
                parameters,
                parameter_repeats,
                part_ids,
                part_parents,
                deformer_ids,
                drawable_ids,
                glue_ids,
                glues,
                glue_intensities,
                drawables,
                warp_deformers,
                rotation_deformers,
                rotation_keyforms,
                deformers,
                parameter_bindings,
                keyform_bindings,
                keyforms,
                draw_order,
                draw_groups: Vec::new(),
                drawable_keyform_opacities,
                warp_keyform_opacities,
                drawable_keyform_draw_orders,
                blend_shapes: Vec::new(),
                blend_limits,
                warp_keyform_colors,
                rotation_keyform_colors,
                drawable_keyform_colors,
                // A MOC3 holds no motions; they live in separate files.
                motions: Vec::new(),
                // Nor physics, which is a separate file in the editor's export.
                physics: None,
                default_motion: None,
                handovers: Vec::new(),
                underlay: None,
                look: None,
                hit_areas: Vec::new(),
                part_pose: None,
            },
        };
        // Checked against the assembled model, so the package reader and this
        // share one rule.
        if let Some(problem) = moc.model.mask_problem() {
            return Err(DecodeError::corrupt(problem));
        }
        if let Some(problem) = moc.model.part_parent_problem() {
            moc.model.part_parents.clear();
            moc.notes.push(format!("{NO_PART_PARENTS}: {problem}"));
        }
        let problem = match draw_groups {
            Ok(groups) => {
                moc.model.draw_groups = groups;
                moc.model.draw_group_problem()
            }
            Err(problem) => Some(problem),
        };
        if let Some(problem) = problem {
            moc.model.draw_groups.clear();
            moc.notes.push(format!(
                "draw-order groups of an unsupported shape ({problem}); parts are ignored and drawables are painted \
                 by their own draw order, ties broken by their order in the object list"
            ));
        }
        // A part matters only through the draw-order group it opens; until here
        // a part's blend shape names the part where its group goes.
        let opened = !moc.model.draw_groups.is_empty();
        let mut ungrouped = 0usize;
        let mut group_of = std::collections::BTreeMap::new();
        for (part, group) in &part_groups {
            group_of.entry(*part).or_insert(*group);
        }
        blend_shapes.retain_mut(|shape| {
            let BlendTarget::Group { group, .. } = &mut shape.target else { return true };
            match group_of.get(group).filter(|_| opened) {
                Some(g) => *group = *g,
                None => {
                    ungrouped += 1;
                    return false;
                }
            }
            true
        });
        if ungrouped > 0 {
            moc.notes.push(format!(
                "{ungrouped} blend shape(s) on parts that open no draw-order group are ignored; they would change nothing"
            ));
        }
        moc.model.blend_shapes = blend_shapes;
        if let Some(problem) = moc.model.blend_shape_problem() {
            return Err(DecodeError::corrupt(problem));
        }
        Ok(moc)
    }

    /// Whether this file's layout has actually been checked against a model.
    pub fn is_verified_version(&self) -> bool {
        self.version <= Self::VERIFIED_VERSION
    }

    /// A parameter by identifier.
    pub fn parameter(&self, id: &str) -> Option<&Parameter> {
        self.parameters.iter().find(|p| p.id == id)
    }
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, DecodeError> {
    let slice = bytes.get(at..at + 4).ok_or_else(|| {
        DecodeError::corrupt_at(format!("wanted four bytes, the file holds {}", bytes.len()), at as u64)
    })?;
    Ok(u32::from_le_bytes(slice.try_into().unwrap_or([0; 4])))
}

fn f32_at(bytes: &[u8], at: usize) -> Result<f32, DecodeError> {
    Ok(f32::from_bits(u32_at(bytes, at)?))
}

/// The offset table, whose first entry marks where it ends.
fn read_section_table(bytes: &[u8]) -> Result<Vec<u32>, DecodeError> {
    let first = u32_at(bytes, 0x40)? as usize;
    if first <= 0x40 || first > bytes.len() {
        return Err(DecodeError::corrupt(format!(
            "the first section offset is {first}, which cannot be where the table ends in a {}-byte file",
            bytes.len()
        )));
    }
    if (first - 0x40) % 4 != 0 {
        return Err(DecodeError::corrupt(format!(
            "the section table spans {} bytes, not a multiple of four",
            first - 0x40
        )));
    }
    let entries = (first - 0x40) / 4;
    let mut out = Vec::with_capacity(entries.min(4096));
    for i in 0..entries {
        let value = u32_at(bytes, 0x40 + i * 4)?;
        if value as usize > bytes.len() {
            return Err(DecodeError::corrupt(format!(
                "section {i} points at {value}, past the end of a {}-byte file",
                bytes.len()
            )));
        }
        out.push(value);
    }
    Ok(out)
}

fn section_offset(sections: &[u32], index: usize, what: &str) -> Result<usize, DecodeError> {
    let offset = sections.get(index).copied().ok_or_else(|| {
        DecodeError::corrupt(format!(
            "this MOC3 has {} sections, too few to hold the {what} table at index {index}",
            sections.len()
        ))
    })?;
    if offset == 0 {
        return Err(DecodeError::corrupt(format!("the {what} section is absent from this MOC3")));
    }
    Ok(offset as usize)
}

fn read_counts(bytes: &[u8], sections: &[u32]) -> Result<Counts, DecodeError> {
    let at = section_offset(sections, section::COUNTS, "count")?;
    let get = |i: usize| u32_at(bytes, at + i * 4);
    // Every count is used to size a run of at least four bytes per item, so a
    // count the file could not hold is refused before anything reserves for it.
    let bound = |n: u32, what: &str| checked_count(n, 4, bytes, what).map(|v| v as u32);
    let counts = Counts {
        parts: bound(get(count::PARTS)?, "part")?,
        deformers: bound(get(count::DEFORMERS)?, "deformer")?,
        warp_deformers: bound(get(count::WARP_DEFORMERS)?, "warp deformer")?,
        rotation_deformers: bound(get(count::ROTATION_DEFORMERS)?, "rotation deformer")?,
        drawables: bound(get(count::DRAWABLES)?, "drawable")?,
        parameters: bound(get(count::PARAMETERS)?, "parameter")?,
        glues: bound(get(count::GLUES)?, "glue")?,
    };
    // Warp and rotation deformers are the two kinds there are, so they must
    // account for the total. This is the cheapest check that the count table is
    // where it is believed to be.
    let split = counts.warp_deformers as u64 + counts.rotation_deformers as u64;
    if split != counts.deformers as u64 {
        return Err(DecodeError::corrupt(format!(
            "the count table says {} deformers but {} warp plus {} rotation; \
             the counts are not where this version puts them",
            counts.deformers, counts.warp_deformers, counts.rotation_deformers
        )));
    }
    Ok(counts)
}

fn read_canvas(bytes: &[u8], sections: &[u32]) -> Result<Canvas, DecodeError> {
    let at = section_offset(sections, section::CANVAS, "canvas")?;
    let canvas = Canvas {
        pixels_per_unit: f32_at(bytes, at)?,
        origin: (f32_at(bytes, at + 4)?, f32_at(bytes, at + 8)?),
        size: (f32_at(bytes, at + 12)?, f32_at(bytes, at + 16)?),
    };
    if !(canvas.pixels_per_unit.is_finite() && canvas.pixels_per_unit > 0.0) {
        return Err(DecodeError::corrupt(format!("the canvas declares {} pixels per unit", canvas.pixels_per_unit)));
    }
    if !(canvas.size.0.is_finite() && canvas.size.1.is_finite() && canvas.size.0 > 0.0 && canvas.size.1 > 0.0) {
        return Err(DecodeError::corrupt(format!("the canvas declares a size of {:?}", canvas.size)));
    }
    Ok(canvas)
}

/// How the note for an unusable part parent table starts.
const NO_PART_PARENTS: &str = "part parents could not be read, so a part's opacity does not reach the parts inside it";

/// How the note for an unusable drawable part table starts.
const NO_DRAWABLE_PARTS: &str = "drawable parts could not be read, so no part's opacity reaches a mesh";

/// Reads section 9. An absent or short table is reported and reads as none.
fn read_part_parents(bytes: &[u8], sections: &[u32], parts: usize, notes: &mut Vec<String>) -> Vec<Option<u32>> {
    if parts == 0 {
        return Vec::new();
    }
    let table = section_offset(sections, section::PART_PARENTS, "part parent")
        .and_then(|at| (0..parts).map(|i| u32_at(bytes, at + i * 4).map(|p| (p != u32::MAX).then_some(p))).collect());
    table.unwrap_or_else(|e: DecodeError| {
        notes.push(format!("{NO_PART_PARENTS}: {e}"));
        Vec::new()
    })
}

/// Reads `count` fixed-width identifiers.
///
/// Each slot is 64 bytes: printable ASCII, then NUL padding. Anything else
/// means the section is not the identifier table it was taken for, which is the
/// check that makes the hard-coded section indices safe.
fn read_ids(bytes: &[u8], sections: &[u32], index: usize, count: u32, what: &str) -> Result<Vec<String>, DecodeError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let at = section_offset(sections, index, what)?;
    let needed = (count as usize)
        .checked_mul(ID_LEN)
        .ok_or_else(|| DecodeError::corrupt(format!("{count} {what} identifiers would overflow")))?;
    let end = at.checked_add(needed).filter(|e| *e <= bytes.len()).ok_or_else(|| {
        DecodeError::corrupt(format!(
            "the {what} table needs {needed} bytes at {at}, past the end of a {}-byte file",
            bytes.len()
        ))
    })?;

    let mut out = Vec::with_capacity(count as usize);
    for (i, slot) in bytes[at..end].chunks_exact(ID_LEN).enumerate() {
        let text_len = slot.iter().position(|b| *b == 0).ok_or_else(|| {
            DecodeError::corrupt(format!("{what} identifier {i} fills all {ID_LEN} bytes with no terminator"))
        })?;
        if text_len == 0 {
            return Err(DecodeError::corrupt(format!("{what} identifier {i} is empty")));
        }
        let body = &slot[..text_len];
        if !body.iter().all(|b| (0x20..0x7F).contains(b)) {
            return Err(DecodeError::corrupt(format!(
                "{what} identifier {i} is not printable ASCII: {body:02x?}; \
                 the {what} table is not where this version puts it"
            )));
        }
        if slot[text_len..].iter().any(|b| *b != 0) {
            return Err(DecodeError::corrupt(format!("{what} identifier {i} has bytes after its terminator")));
        }
        out.push(String::from_utf8_lossy(body).into_owned());
    }
    Ok(out)
}

/// Reads every drawable's mesh.
///
/// The per-drawable offsets are cumulative, so each one must equal the previous
/// plus its size — and the last must account for exactly the totals the count
/// table declares. Those two relations, plus every index landing inside its own
/// drawable, are what make this readable-by-inspection rather than a guess.
fn read_drawables(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
    ids: &[String],
    notes: &mut Vec<String>,
) -> Result<Vec<Drawable>, DecodeError> {
    let n = counts.drawables as usize;
    if n == 0 {
        return Ok(Vec::new());
    }
    let u32s = |index: usize, what: &str| -> Result<Vec<u32>, DecodeError> {
        let at = section_offset(sections, index, what)?;
        (0..n).map(|i| u32_at(bytes, at + i * 4)).collect()
    };

    let parents = u32s(section::DRAWABLE_PARENT_DEFORMERS, "drawable parent")?;
    let keyform_binding = u32s(section::DRAWABLE_KEYFORM_BINDING, "drawable keyform binding")?;
    let keyform_begin = u32s(section::DRAWABLE_KEYFORM_BEGIN, "drawable keyform begin")?;
    let keyform_count = u32s(section::DRAWABLE_KEYFORM_COUNT, "drawable keyform count")?;
    let vertex_counts = u32s(section::DRAWABLE_VERTEX_COUNTS, "drawable vertex count")?;
    let vertex_offsets = u32s(section::DRAWABLE_VERTEX_OFFSETS, "drawable vertex offset")?;
    let index_offsets = u32s(section::DRAWABLE_INDEX_OFFSETS, "drawable index offset")?;
    let index_counts = u32s(section::DRAWABLE_INDEX_COUNTS, "drawable index count")?;

    // The only link from a part's opacity to a mesh, so losing it is reported.
    let mut part: Vec<Option<u32>> = Vec::new();
    if counts.parts > 0 {
        match u32s(section::DRAWABLE_PART, "drawable part") {
            Ok(owners) => {
                let mut outside = 0usize;
                part = owners
                    .into_iter()
                    .map(|p| {
                        outside += usize::from(p != u32::MAX && p >= counts.parts);
                        (p < counts.parts).then_some(p)
                    })
                    .collect();
                if outside > 0 {
                    notes.push(format!(
                        "{outside} drawable(s) name a part outside the {} there are, so no part's opacity reaches them",
                        counts.parts
                    ));
                }
            }
            Err(e) => notes.push(format!("{NO_DRAWABLE_PARTS}: {e}")),
        }
    }

    // Sections a model may predate: read where present, absent otherwise. A
    // missing one leaves every drawable unmasked, normally blended and on page
    // zero -- which is exactly how they were treated before these were read.
    let optional = |index: usize, what: &str| -> Vec<u32> { u32s(index, what).unwrap_or_default() };
    let texture = optional(section::DRAWABLE_TEXTURE, "drawable texture");
    let mask_begin = optional(section::DRAWABLE_MASK_BEGIN, "drawable mask begin");
    let mask_count = optional(section::DRAWABLE_MASK_COUNT, "drawable mask count");
    let flags: Vec<u8> = match section_offset(sections, section::DRAWABLE_FLAGS, "drawable flags") {
        Ok(at) => bytes.get(at..at + n).map(<[u8]>::to_vec).unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    // The mask list is only believed when it closes: begin plus count must
    // reach the next drawable's begin all the way along, and the last must land
    // exactly on the total the count table declares. That is what identified
    // the three sections in the first place, so checking it here means a model
    // laid out differently degrades to unmasked rather than clipping to the
    // wrong shapes.
    let declared_masks = counts_at(bytes, sections, count::DRAWABLE_MASKS).unwrap_or(0);
    let mask_list = {
        let closes = mask_begin.len() == n
            && mask_count.len() == n
            && (0..n).all(|i| {
                let next = mask_begin.get(i + 1).copied().unwrap_or(declared_masks);
                mask_begin[i].checked_add(mask_count[i]) == Some(next)
            });
        if !closes {
            Vec::new()
        } else {
            let total = declared_masks as usize;
            match section_offset(sections, section::DRAWABLE_MASKS, "drawable masks") {
                Ok(at) => {
                    let list: Result<Vec<u32>, _> = (0..total).map(|i| u32_at(bytes, at + i * 4)).collect();
                    match list {
                        Ok(v) if v.iter().all(|m| (*m as usize) < n || *m == u32::MAX) => v,
                        _ => Vec::new(),
                    }
                }
                Err(_) => Vec::new(),
            }
        }
    };

    if declared_masks > 0 && mask_list.is_empty() {
        notes.push("the clipping masks cannot be read, so nothing is clipped".to_string());
    }
    let missing_masks = mask_list.iter().filter(|m| **m == u32::MAX).count();
    if missing_masks > 0 {
        notes.push(format!(
            "clipping mask entries that point at no mesh are ignored ({missing_masks}); \
             a drawable with no other mask is drawn unclipped"
        ));
    }

    // Coordinates are `x, y` pairs, so a vertex costs two floats.
    let mut expect_vertex = 0u64;
    let mut expect_index = 0u64;
    for i in 0..n {
        if vertex_offsets[i] as u64 != expect_vertex {
            return Err(DecodeError::corrupt(format!(
                "drawable {i} starts at float {} where {expect_vertex} was expected;                  the drawable tables are not where this version puts them",
                vertex_offsets[i]
            )));
        }
        if index_offsets[i] as u64 != expect_index {
            return Err(DecodeError::corrupt(format!(
                "drawable {i} indices start at {} where {expect_index} was expected",
                index_offsets[i]
            )));
        }
        expect_vertex += vertex_counts[i] as u64 * 2;
        expect_index += index_counts[i] as u64;
    }
    let declared_uv = checked_count(counts_at(bytes, sections, count::UV_FLOATS)?, 4, bytes, "uv")? as u64;
    let declared_idx = checked_count(counts_at(bytes, sections, count::INDICES)?, 2, bytes, "vertex index")? as u64;
    if expect_vertex != declared_uv || expect_index != declared_idx {
        return Err(DecodeError::corrupt(format!(
            "the drawables account for {expect_vertex} coordinate floats and {expect_index} indices,              but the count table declares {declared_uv} and {declared_idx}"
        )));
    }

    let uv_at = section_offset(sections, section::VERTEX_UVS, "uv")?;
    let idx_at = section_offset(sections, section::VERTEX_INDICES, "index")?;

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let count = vertex_counts[i] as usize;
        let base = vertex_offsets[i] as usize;
        let mut uvs = Vec::with_capacity(count);
        for v in 0..count {
            let u = f32_at(bytes, uv_at + (base + v * 2) * 4)?;
            let w = f32_at(bytes, uv_at + (base + v * 2 + 1) * 4)?;
            if !(u.is_finite() && w.is_finite()) {
                return Err(DecodeError::corrupt(format!("drawable {i} vertex {v} has a non-finite uv")));
            }
            uvs.push((u, w));
        }

        let index_base = index_offsets[i] as usize;
        let mut indices = Vec::with_capacity(index_counts[i] as usize);
        for k in 0..index_counts[i] as usize {
            let at = idx_at + (index_base + k) * 2;
            let slice = bytes
                .get(at..at + 2)
                .ok_or_else(|| DecodeError::corrupt_at(format!("drawable {i} index {k} is past the end"), at as u64))?;
            let value = u16::from_le_bytes(slice.try_into().unwrap_or([0; 2]));
            if value as usize >= count {
                // An index outside its own drawable is the loudest possible
                // sign that these tables were misread.
                return Err(DecodeError::corrupt(format!(
                    "drawable {i} index {k} is {value}, outside its own {count} vertices"
                )));
            }
            indices.push(value);
        }
        if indices.len() % 3 != 0 {
            return Err(DecodeError::corrupt(format!(
                "drawable {i} has {} indices, which is not a whole number of triangles",
                indices.len()
            )));
        }
        // `0xFFFFFFFF` means "no deformer", exactly as it does for a
        // deformer's own parent; anything else has to be a real index.
        let parent_deformer = if parents[i] == u32::MAX {
            None
        } else if (parents[i] as u64) < counts.deformers as u64 {
            Some(parents[i])
        } else {
            return Err(DecodeError::corrupt(format!(
                "drawable {i} names deformer {} of {}",
                parents[i], counts.deformers
            )));
        };

        out.push(Drawable {
            id: ids.get(i).cloned().unwrap_or_default(),
            parent_deformer,
            uvs,
            indices,
            keyform_begin: keyform_begin[i],
            keyform_count: keyform_count[i],
            keyform_binding: keyform_binding[i],
            masks: if mask_list.is_empty() {
                Vec::new()
            } else {
                let begin = mask_begin[i] as usize;
                let list = mask_list.get(begin..begin + mask_count[i] as usize).unwrap_or_default();
                list.iter().copied().filter(|m| *m != u32::MAX).collect()
            },
            flags: flags.get(i).copied().unwrap_or(0),
            part: part.get(i).copied().flatten(),
            texture: texture.get(i).copied().unwrap_or(0),
        });
    }

    let mut expect = 0u64;
    for (i, d) in out.iter().enumerate() {
        if d.keyform_begin as u64 != expect {
            return Err(DecodeError::corrupt(format!(
                "drawable {i} claims keyforms from {} where {expect} was expected",
                d.keyform_begin
            )));
        }
        expect += d.keyform_count as u64;
    }
    Ok(out)
}

/// Reads every parameter binding: a parameter and the keys it is keyed at.
///
/// The bindings are listed per parameter, so the owner of each is recovered by
/// walking that list. A begin of `u32::MAX` marks a parameter that drives
/// nothing, which 133 of this model's 849 do.
fn read_parameter_bindings(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
) -> Result<Vec<ParameterBinding>, DecodeError> {
    let binding_count =
        checked_count(counts_at(bytes, sections, count::PARAMETER_BINDINGS)?, 4, bytes, "parameter binding")?;
    let key_count = checked_count(counts_at(bytes, sections, count::PARAMETER_KEYS)?, 4, bytes, "parameter key")?;
    if binding_count == 0 {
        return Ok(Vec::new());
    }
    let parameters = counts.parameters as usize;

    let at = |index: usize, what: &str| section_offset(sections, index, what);
    let owner_begin_at = at(section::PARAMETER_BINDING_BEGIN, "parameter binding begin")?;
    let owner_count_at = at(section::PARAMETER_BINDING_COUNT, "parameter binding count")?;
    let key_begin_at = at(section::PARAMETER_KEY_BEGIN, "parameter key begin")?;
    let key_count_at = at(section::PARAMETER_KEY_COUNT, "parameter key count")?;
    let keys_at = at(section::PARAMETER_KEYS, "parameter key")?;

    // Which parameter owns each binding.
    let mut owner = vec![u32::MAX; binding_count];
    let mut expect = 0u64;
    for p in 0..parameters {
        let begin = u32_at(bytes, owner_begin_at + p * 4)?;
        let n = u32_at(bytes, owner_count_at + p * 4)?;
        // A blend-shape parameter has no binding here and states a begin of 0.
        if n == 0 {
            continue;
        }
        if begin == u32::MAX {
            return Err(DecodeError::corrupt(format!("parameter {p} drives nothing but declares {n} bindings")));
        }
        if begin as u64 != expect {
            return Err(DecodeError::corrupt(format!(
                "parameter {p} claims bindings from {begin} where {expect} was expected"
            )));
        }
        for k in 0..n as usize {
            let index = begin as usize + k;
            if index >= binding_count {
                return Err(DecodeError::corrupt(format!("parameter {p} names binding {index} of {binding_count}")));
            }
            owner[index] = p as u32;
        }
        expect += n as u64;
    }
    if expect != binding_count as u64 {
        return Err(DecodeError::corrupt(format!(
            "the parameters account for {expect} bindings, but the count table declares {binding_count}"
        )));
    }

    let mut out = Vec::with_capacity(binding_count);
    let mut expect_key = 0u64;
    for (b, owner) in owner.iter().enumerate() {
        let begin = u32_at(bytes, key_begin_at + b * 4)? as usize;
        let n = checked_count(u32_at(bytes, key_count_at + b * 4)?, 4, bytes, "key")?;
        if begin as u64 != expect_key {
            return Err(DecodeError::corrupt(format!(
                "parameter binding {b} claims keys from {begin} where {expect_key} was expected"
            )));
        }
        if n == 0 {
            return Err(DecodeError::corrupt(format!("parameter binding {b} has no keys")));
        }
        expect_key += n as u64;

        let mut keys = Vec::with_capacity(n);
        let mut previous = f32::NEG_INFINITY;
        for k in 0..n {
            let value = f32_at(bytes, keys_at + (begin + k) * 4)?;
            // Keys are a lookup axis, so they must be usable as one.
            if !value.is_finite() || value <= previous {
                return Err(DecodeError::corrupt(format!(
                    "parameter binding {b} key {k} is {value}, not greater than the one before it"
                )));
            }
            previous = value;
            keys.push(value);
        }
        out.push(ParameterBinding { parameter: *owner, keys });
    }
    // The key pool can be larger than the bindings consume: on two of the six
    // models checked they use only about half of it, so something not decoded
    // here owns the rest. What must hold is that no binding reaches past the
    // end, which is the part that would corrupt a read.
    if expect_key > key_count as u64 {
        return Err(DecodeError::corrupt(format!(
            "the bindings reach key {expect_key}, past the {key_count} the count table declares"
        )));
    }
    Ok(out)
}

/// Reads which parameter bindings drive each element group.
fn read_keyform_bindings(
    bytes: &[u8],
    sections: &[u32],
    parameter_bindings: &[ParameterBinding],
) -> Result<Vec<KeyformBinding>, DecodeError> {
    let n = checked_count(counts_at(bytes, sections, count::KEYFORM_BINDINGS)?, 4, bytes, "keyform binding")?;
    let refs =
        checked_count(counts_at(bytes, sections, count::PARAMETER_BINDING_REFS)?, 4, bytes, "binding reference")?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let begin_at = section_offset(sections, section::KEYFORM_BINDING_BEGIN, "keyform binding begin")?;
    let count_at = section_offset(sections, section::KEYFORM_BINDING_COUNT, "keyform binding count")?;
    let refs_at = section_offset(sections, section::PARAMETER_BINDING_REFS, "parameter binding reference")?;

    let mut out = Vec::with_capacity(n);
    let mut expect = 0u64;
    for b in 0..n {
        let begin = u32_at(bytes, begin_at + b * 4)? as usize;
        let count = checked_count(u32_at(bytes, count_at + b * 4)?, 4, bytes, "binding axis")?;
        if begin as u64 != expect {
            return Err(DecodeError::corrupt(format!(
                "keyform binding {b} claims axes from {begin} where {expect} was expected"
            )));
        }
        expect += count as u64;
        let mut axes = Vec::with_capacity(count);
        for k in 0..count {
            let value = u32_at(bytes, refs_at + (begin + k) * 4)?;
            if value as usize >= parameter_bindings.len() {
                return Err(DecodeError::corrupt(format!(
                    "keyform binding {b} names parameter binding {value} of {}",
                    parameter_bindings.len()
                )));
            }
            axes.push(value);
        }
        out.push(KeyformBinding { axes });
    }
    if expect != refs as u64 {
        return Err(DecodeError::corrupt(format!(
            "the keyform bindings account for {expect} axes, but the count table declares {refs}"
        )));
    }
    Ok(out)
}

/// Reads the rotation deformers and their keyforms.
fn read_rotation_deformers(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
    notes: &mut Vec<String>,
) -> Result<(Vec<RotationDeformer>, Vec<RotationKeyform>), DecodeError> {
    let n = counts.rotation_deformers as usize;
    let keyform_count =
        checked_count(counts_at(bytes, sections, count::ROTATION_KEYFORMS)?, 4, bytes, "rotation keyform")?;
    if n == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let u32s = |index: usize, what: &str| -> Result<Vec<u32>, DecodeError> {
        let at = section_offset(sections, index, what)?;
        (0..n).map(|i| u32_at(bytes, at + i * 4)).collect()
    };
    let binding = u32s(section::ROTATION_KEYFORM_BINDING, "rotation keyform binding")?;
    let begin = u32s(section::ROTATION_KEYFORM_BEGIN, "rotation keyform begin")?;
    let count_of = u32s(section::ROTATION_KEYFORM_COUNT, "rotation keyform count")?;
    // A model whose layout predates this section is read without it, which
    // leaves every base angle at zero -- exactly how the chain behaved before
    // the field was identified. A non-finite entry is treated the same way
    // rather than turning the whole frame into a NaN.
    let base_angle =
        read_floats(bytes, sections, section::ROTATION_BASE_ANGLE, n as u32, "rotation base angle").unwrap_or_default();

    let mut deformers = Vec::with_capacity(n);
    let mut expect = 0u64;
    for i in 0..n {
        if begin[i] as u64 != expect {
            return Err(DecodeError::corrupt(format!(
                "rotation deformer {i} claims keyforms from {} where {expect} was expected",
                begin[i]
            )));
        }
        expect += count_of[i] as u64;
        deformers.push(RotationDeformer {
            id: String::new(),
            keyform_binding: binding[i],
            keyform_begin: begin[i],
            keyform_count: count_of[i],
            base_angle: base_angle.get(i).copied().filter(|a| a.is_finite()).unwrap_or(0.0),
        });
    }

    let floats = |index: usize, what: &str| -> Result<Vec<f32>, DecodeError> {
        let at = section_offset(sections, index, what)?;
        (0..keyform_count).map(|i| f32_at(bytes, at + i * 4)).collect()
    };
    let opacity = floats(section::ROTATION_KEYFORM_OPACITY, "rotation opacity")?;
    let angle = floats(section::ROTATION_KEYFORM_ANGLE, "rotation angle")?;
    let origin_x = floats(section::ROTATION_KEYFORM_ORIGIN_X, "rotation origin")?;
    let origin_y = floats(section::ROTATION_KEYFORM_ORIGIN_Y, "rotation origin")?;
    let scale = floats(section::ROTATION_KEYFORM_SCALE, "rotation scale")?;

    let mut keyforms: Vec<RotationKeyform> = (0..keyform_count)
        .map(|i| RotationKeyform {
            origin: (origin_x[i], origin_y[i]),
            angle: angle[i],
            scale: scale[i],
            opacity: opacity[i],
        })
        .collect();
    // One real file has no origin on a keyform nothing is drawn at. It takes
    // the first one the same deformer has, rather than (0, 0), so a piece fading
    // towards it stays near where it is drawn. Only ordinary keyforms: a blend
    // shape's hold differences, where an opacity of 0 does not mean transparent.
    let placed = |k: &RotationKeyform| k.origin.0.is_finite() && k.origin.1.is_finite();
    let mut replaced = 0usize;
    for d in &deformers {
        let begin = d.keyform_begin as usize;
        let Some(own) = keyforms.get_mut(begin..begin.saturating_add(d.keyform_count as usize)) else { continue };
        let Some(origin) = own.iter().find(|k| placed(k)).map(|k| k.origin) else { continue };
        for k in own.iter_mut().filter(|k| k.opacity == 0.0 && !placed(k)) {
            k.origin = origin;
            replaced += 1;
        }
    }
    if replaced > 0 {
        notes.push(format!(
            "{replaced} transparent rotation keyform(s) have no usable origin; another keyform's is used"
        ));
    }
    let finite =
        |k: &RotationKeyform| [k.origin.0, k.origin.1, k.angle, k.scale, k.opacity].iter().all(|v| v.is_finite());
    if let Some(i) = keyforms.iter().position(|k| !finite(k)) {
        return Err(DecodeError::corrupt(format!("rotation keyform {i} holds a non-finite value")));
    }
    Ok((deformers, keyforms))
}

/// Reads the deformation tree: what each deformer is and what it hangs off.
fn read_deformers(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
    ids: &[String],
) -> Result<Vec<Deformer>, DecodeError> {
    let n = counts.deformers as usize;
    if n == 0 {
        return Ok(Vec::new());
    }
    let u32s = |index: usize, what: &str| -> Result<Vec<u32>, DecodeError> {
        let at = section_offset(sections, index, what)?;
        (0..n).map(|i| u32_at(bytes, at + i * 4)).collect()
    };
    let parent = u32s(section::DEFORMER_PARENT, "deformer parent")?;
    let kind = u32s(section::DEFORMER_TYPE, "deformer type")?;
    let index_in_type = u32s(section::DEFORMER_INDEX_IN_TYPE, "deformer index")?;

    let mut out = Vec::with_capacity(n);
    let (mut warps, mut rotations) = (0usize, 0usize);
    for i in 0..n {
        let kind = match kind[i] {
            0 => {
                warps += 1;
                if index_in_type[i] >= counts.warp_deformers {
                    return Err(DecodeError::corrupt(format!(
                        "deformer {i} is warp {} of {}",
                        index_in_type[i], counts.warp_deformers
                    )));
                }
                DeformerKind::Warp(index_in_type[i])
            }
            1 => {
                rotations += 1;
                if index_in_type[i] >= counts.rotation_deformers {
                    return Err(DecodeError::corrupt(format!(
                        "deformer {i} is rotation {} of {}",
                        index_in_type[i], counts.rotation_deformers
                    )));
                }
                DeformerKind::Rotation(index_in_type[i])
            }
            other => return Err(DecodeError::corrupt(format!("deformer {i} declares type {other}"))),
        };
        let parent = (parent[i] != u32::MAX).then_some(parent[i]);
        out.push(Deformer { id: ids.get(i).cloned().unwrap_or_default(), parent, kind });
    }
    if warps != counts.warp_deformers as usize || rotations != counts.rotation_deformers as usize {
        return Err(DecodeError::corrupt(format!(
            "the tree holds {warps} warp and {rotations} rotation deformers, but the counts declare {} and {}",
            counts.warp_deformers, counts.rotation_deformers
        )));
    }

    if let Some(problem) = Deformer::tree_problem(&out) {
        return Err(DecodeError::corrupt(problem));
    }
    Ok(out)
}

/// Every element's keyform count must equal the product of its axes' key counts.
///
/// A keyform set is a grid with one axis per parameter, so this identity has to
/// hold. It is the check that ties the binding chain together: element to
/// keyform binding to parameter bindings to keys. On a real model it holds for
/// all 567 warp deformers, all 473 rotation deformers and all 601 drawables.
fn check_keyform_grids(
    bindings: &[KeyformBinding],
    parameters: &[ParameterBinding],
    warps: &[WarpDeformer],
    rotations: &[RotationDeformer],
    drawables: &[Drawable],
) -> Result<(), DecodeError> {
    let product = |binding: u32| -> Result<u64, DecodeError> {
        let b = bindings
            .get(binding as usize)
            .ok_or_else(|| DecodeError::corrupt(format!("keyform binding {binding} of {}", bindings.len())))?;
        let mut n = 1u64;
        for axis in &b.axes {
            let p = parameters
                .get(*axis as usize)
                .ok_or_else(|| DecodeError::corrupt(format!("parameter binding {axis} of {}", parameters.len())))?;
            n = n.saturating_mul(p.keys.len() as u64);
        }
        Ok(n)
    };
    let check = |what: &str, i: usize, binding: u32, keyforms: u32| -> Result<(), DecodeError> {
        let n = product(binding)?;
        if n != keyforms as u64 {
            return Err(DecodeError::corrupt(format!(
                "{what} {i} has {keyforms} keyforms but its parameters imply {n};                  the binding tables are not where this version puts them"
            )));
        }
        Ok(())
    };
    for (i, w) in warps.iter().enumerate() {
        check("warp deformer", i, w.keyform_binding, w.keyform_count)?;
    }
    for (i, r) in rotations.iter().enumerate() {
        check("rotation deformer", i, r.keyform_binding, r.keyform_count)?;
    }
    for (i, d) in drawables.iter().enumerate() {
        check("drawable", i, d.keyform_binding, d.keyform_count)?;
    }
    Ok(())
}

/// Reads the warp deformers: their grids and which keyforms are theirs.
fn read_warp_deformers(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
    deformer_ids: &[String],
    version: u8,
    notes: &mut Vec<String>,
) -> Result<Vec<WarpDeformer>, DecodeError> {
    let n = counts.warp_deformers as usize;
    if n == 0 {
        return Ok(Vec::new());
    }
    let u32s = |index: usize, what: &str| -> Result<Vec<u32>, DecodeError> {
        let at = section_offset(sections, index, what)?;
        (0..n).map(|i| u32_at(bytes, at + i * 4)).collect()
    };
    let binding = u32s(section::WARP_KEYFORM_BINDING, "warp keyform binding")?;
    let begin = u32s(section::WARP_KEYFORM_BEGIN, "warp keyform begin")?;
    let count_of = u32s(section::WARP_KEYFORM_COUNT, "warp keyform count")?;
    let points = u32s(section::WARP_GRID_POINTS, "warp grid point")?;
    let div_a = u32s(section::WARP_DIVISIONS_A, "warp division")?;
    let div_b = u32s(section::WARP_DIVISIONS_B, "warp division")?;
    let split_cells = read_split_cells(bytes, sections, n, version, notes)?;

    let mut expect = 0u64;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        // A grid is a lattice, so its point count follows from its divisions.
        // This is the check that these three arrays belong together.
        let expected_points = (div_a[i] as u64 + 1).saturating_mul(div_b[i] as u64 + 1);
        if points[i] as u64 != expected_points {
            return Err(DecodeError::corrupt(format!(
                "warp deformer {i} declares {} grid points but {}x{} divisions imply {expected_points}",
                points[i], div_a[i], div_b[i]
            )));
        }
        if begin[i] as u64 != expect {
            return Err(DecodeError::corrupt(format!(
                "warp deformer {i} claims keyforms from {} where {expect} was expected",
                begin[i]
            )));
        }
        expect += count_of[i] as u64;
        out.push(WarpDeformer {
            id: deformer_ids.get(i).cloned().unwrap_or_default(),
            divisions: (div_a[i], div_b[i]),
            split_cells: split_cells[i],
            point_count: points[i],
            keyform_begin: begin[i],
            keyform_count: count_of[i],
            keyform_binding: binding[i],
        });
    }
    Ok(out)
}

/// Which warps split their cells: see [`section::WARP_BILINEAR`]. Where a file
/// does not say, a warp is read as bilinear, and a note says so.
fn read_split_cells(
    bytes: &[u8],
    sections: &[u32],
    n: usize,
    version: u8,
    notes: &mut Vec<String>,
) -> Result<Vec<bool>, DecodeError> {
    if version < 2 {
        return Ok(vec![true; n]);
    }
    if section_offset(sections, section::WARP_BILINEAR, "warp conversion").is_err() {
        notes.push("no warp conversion flags; every warp is read as bilinear".to_string());
        return Ok(vec![false; n]);
    }
    let flags = read_u32s(bytes, sections, section::WARP_BILINEAR, n, "warp conversion")?;
    if let Some(bad) = flags.iter().find(|f| **f > 1) {
        notes.push(format!("a warp conversion flag is {bad}, not 0 or 1; such warps are read as bilinear"));
    }
    Ok(flags.iter().map(|f| *f == 0).collect())
}

/// Reads the keyform pool and divides it between warps and drawables.
///
/// The pool holds the warps' own keyforms, then the drawables', then those of
/// blend shapes on warps and on drawables. Section 60 states every warp offset
/// and section 70 every drawable one. That they are reproduced exactly by
/// walking `padded_points * 2` per keyform is what establishes both the padding
/// rule and the ordering, and the walk must end precisely on the declared total.
/// Nothing here is fitted; either every offset agrees or the read is wrong and
/// says so.
fn read_keyforms(
    bytes: &[u8],
    sections: &[u32],
    warps: &[WarpDeformer],
    drawables: &[Drawable],
    blend_shapes: &[BlendShape],
) -> Result<Keyforms, DecodeError> {
    let float_count =
        checked_count(counts_at(bytes, sections, count::KEYFORM_POSITION_FLOATS)?, 4, bytes, "keyform coordinate")?;
    let warp_keyforms = checked_count(counts_at(bytes, sections, count::WARP_KEYFORMS)?, 4, bytes, "warp keyform")?;
    let drawable_keyforms =
        checked_count(counts_at(bytes, sections, count::DRAWABLE_KEYFORMS)?, 4, bytes, "drawable keyform")?;
    // Only a model with no keyforms may state no coordinates: posing allocates
    // whatever grid a warp declares.
    if float_count == 0 && warp_keyforms == 0 && drawable_keyforms == 0 {
        return Ok(Keyforms::default());
    }

    let offsets_at = section_offset(sections, section::KEYFORM_POSITION_OFFSETS, "keyform offset")?;
    // Every real file has it; only fixtures lack it, and the walk alone places
    // their drawables.
    let drawable_offsets_at =
        section_offset(sections, section::DRAWABLE_KEYFORM_POSITION_OFFSETS, "drawable keyform offset").ok();
    let place = |out: &mut Vec<u32>,
                 stored_at: Option<usize>,
                 what: &str,
                 points: usize,
                 keyforms: usize,
                 at: &mut u64|
     -> Result<(), DecodeError> {
        let stride = padded_points(points as u32) * 2;
        for _ in 0..keyforms {
            let index = out.len();
            if let Some(stored_at) = stored_at {
                let stored = u32_at(bytes, stored_at + index * 4)? as u64;
                if stored != *at {
                    return Err(DecodeError::corrupt(format!(
                        "{what} keyform {index} is stored at float {stored} but the layout puts it at {at};                          the keyform pool is not arranged the way this version arranges it"
                    )));
                }
            }
            out.push(*at as u32);
            *at += stride;
        }
        Ok(())
    };
    // Blend shapes on one kind of target, in the order of their keyforms.
    let blended = |pick: fn(&BlendTarget) -> Option<u32>| {
        let mut out: Vec<(u32, usize, usize)> = blend_shapes
            .iter()
            .filter_map(|s| pick(&s.target).map(|t| (s.keyform_begin, t as usize, s.keys.len())))
            .collect();
        out.sort_unstable();
        out
    };
    let blended_warps = blended(|t| match t {
        BlendTarget::Warp(i) => Some(*i),
        _ => None,
    });
    let blended_drawables = blended(|t| match t {
        BlendTarget::Drawable(i) => Some(*i),
        _ => None,
    });

    let mut warp_offsets = Vec::with_capacity(warp_keyforms);
    let mut drawable_offsets = Vec::with_capacity(drawable_keyforms);
    let mut at = 0u64;
    for warp in warps {
        let points = warp.point_count as usize;
        place(&mut warp_offsets, Some(offsets_at), "warp", points, warp.keyform_count as usize, &mut at)?;
    }
    for drawable in drawables {
        let (points, keyforms) = (drawable.vertex_count(), drawable.keyform_count as usize);
        place(&mut drawable_offsets, drawable_offsets_at, "drawable", points, keyforms, &mut at)?;
    }
    for (_, target, keyforms) in blended_warps {
        let points = warps.get(target).map_or(0, |w| w.point_count as usize);
        place(&mut warp_offsets, Some(offsets_at), "warp", points, keyforms, &mut at)?;
    }
    for (_, target, keyforms) in blended_drawables {
        let points = drawables.get(target).map_or(0, Drawable::vertex_count);
        place(&mut drawable_offsets, drawable_offsets_at, "drawable", points, keyforms, &mut at)?;
    }
    if warp_offsets.len() != warp_keyforms {
        return Err(DecodeError::corrupt(format!(
            "the warp deformers own {} keyforms but the count table declares {warp_keyforms}",
            warp_offsets.len()
        )));
    }
    if drawable_offsets.len() != drawable_keyforms {
        return Err(DecodeError::corrupt(format!(
            "the drawables own {} keyforms but the count table declares {drawable_keyforms}",
            drawable_offsets.len()
        )));
    }
    if at != float_count as u64 {
        return Err(DecodeError::corrupt(format!(
            "the keyforms account for {at} coordinates, but the count table declares {float_count}"
        )));
    }

    let positions_at = section_offset(sections, section::KEYFORM_POSITIONS, "keyform position")?;
    let mut positions = Vec::with_capacity(float_count);
    for i in 0..float_count {
        positions.push(f32_at(bytes, positions_at + i * 4)?);
    }
    Ok(Keyforms { positions, warp_offsets, drawable_offsets })
}

/// The elements' own keyform ranges (which each start where the one before
/// ends), followed by those of the blend shapes on that kind of target, must
/// cover exactly what the count table declares.
fn check_keyform_total(
    bytes: &[u8],
    sections: &[u32],
    what: &str,
    slot: usize,
    elements: &[(u32, u32)],
    blend_shapes: &[BlendShape],
    kind: &BlendTarget,
) -> Result<(), DecodeError> {
    let total = u64::from(counts_at(bytes, sections, slot)?);
    let mut blended: Vec<(u64, u64)> = blend_shapes
        .iter()
        .filter(|s| std::mem::discriminant(&s.target) == std::mem::discriminant(kind))
        .map(|s| (u64::from(s.keyform_begin), s.keys.len() as u64))
        .collect();
    blended.sort_unstable();
    let mut at: u64 = elements.iter().map(|e| u64::from(e.1)).sum();
    for (begin, keyforms) in blended {
        if begin != at {
            return Err(DecodeError::corrupt(format!(
                "a blend shape of the {what} claims keyforms from {begin} where {at} was expected"
            )));
        }
        at += keyforms;
    }
    if at != total {
        return Err(DecodeError::corrupt(format!(
            "the {what} account for {at} keyforms, but the count table declares {total}"
        )));
    }
    Ok(())
}

fn read_u32s(bytes: &[u8], sections: &[u32], index: usize, n: usize, what: &str) -> Result<Vec<u32>, DecodeError> {
    if n == 0 {
        return Ok(Vec::new());
    }
    let at = section_offset(sections, index, what)?;
    (0..n).map(|i| u32_at(bytes, at + i * 4)).collect()
}

/// `begin..begin + n` as indices, when all of it lies below `len`.
fn range_in(begin: u32, n: u32, len: usize, what: &str) -> Result<std::ops::Range<usize>, DecodeError> {
    let end = u64::from(begin) + u64::from(n);
    if end > len as u64 {
        return Err(DecodeError::corrupt(format!("{what} {begin}+{n} reaches past the {len} there are")));
    }
    Ok(begin as usize..end as usize)
}

/// Reads the blend shapes and their limits of a version 4 or later file.
///
/// A shape on a part comes back as [`BlendTarget::Group`] naming the *part*;
/// the caller turns that into the group the part opens.
fn read_blend_shapes(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
    version: u8,
) -> Result<(Vec<BlendShape>, Vec<BlendLimit>), DecodeError> {
    let total = |slot: usize, what: &str| checked_count(counts_at(bytes, sections, slot)?, 4, bytes, what);
    let column = |index: usize, n: usize, what: &str| read_u32s(bytes, sections, index, n, what);
    let parameters = counts.parameters as usize;

    // Which parameter owns each blend-parameter binding, and its keys.
    let bindings = total(count::BLEND_PARAMETER_BINDINGS, "blend parameter binding")?;
    let begin = column(section::PARAMETER_BLEND_BEGIN, parameters, "parameter blend binding")?;
    let size = column(section::PARAMETER_BLEND_COUNT, parameters, "parameter blend binding")?;
    let mut owner: Vec<Option<u32>> = vec![None; bindings];
    for (p, (begin, size)) in begin.into_iter().zip(size).enumerate() {
        if size == 0 {
            continue;
        }
        for b in range_in(begin, size, bindings, "a parameter's blend bindings")? {
            if owner[b].replace(p as u32).is_some() {
                return Err(DecodeError::corrupt(format!("blend parameter binding {b} has two owners")));
            }
        }
    }
    let key_total = total(count::PARAMETER_KEYS, "parameter key")?;
    let key_begin = column(section::BLEND_KEY_BEGIN, bindings, "blend key")?;
    let key_count = column(section::BLEND_KEY_COUNT, bindings, "blend key")?;

    // Ranges may overlap, so what they copy is bounded as a whole.
    let mut copied = 0usize;
    let mut charge = |n: usize| {
        copied = copied.saturating_add(n);
        if copied > bytes.len() / 4 {
            return Err(DecodeError::corrupt("the blend shape tables name more entries than the file holds"));
        }
        Ok(())
    };
    let floats = |index: usize, range: std::ops::Range<usize>, what: &str| -> Result<Vec<f32>, DecodeError> {
        if range.is_empty() {
            return Ok(Vec::new());
        }
        let at = section_offset(sections, index, what)?;
        range.map(|i| f32_at(bytes, at + i * 4)).collect()
    };

    let limit_count = total(count::LIMITS, "blend limit")?;
    let point_total = total(count::LIMIT_POINTS, "blend limit point")?;
    let limit_parameter = column(section::LIMIT_PARAMETER, limit_count, "blend limit parameter")?;
    let point_begin = column(section::LIMIT_POINT_BEGIN, limit_count, "blend limit point")?;
    let point_count = column(section::LIMIT_POINT_COUNT, limit_count, "blend limit point")?;
    let mut limits = Vec::with_capacity(limit_count);
    for i in 0..limit_count {
        let points = range_in(point_begin[i], point_count[i], point_total, "a blend limit's points")?;
        charge(points.len())?;
        let values = floats(section::LIMIT_POINT_VALUES, points.clone(), "blend limit value")?;
        let weights = floats(section::LIMIT_POINT_WEIGHTS, points, "blend limit weight")?;
        limits.push(BlendLimit { parameter: limit_parameter[i], points: values.into_iter().zip(weights).collect() });
    }

    let shapes = total(count::BLEND_SHAPE_BINDINGS, "blend shape binding")?;
    let binding = column(section::BLEND_SHAPE_PARAMETER_BINDING, shapes, "blend shape binding")?;
    let keyform_begin = column(section::BLEND_SHAPE_KEYFORM_BEGIN, shapes, "blend shape keyform")?;
    let keyform_count = column(section::BLEND_SHAPE_KEYFORM_COUNT, shapes, "blend shape keyform")?;
    let limit_begin = column(section::BLEND_SHAPE_LIMIT_BEGIN, shapes, "blend shape limit")?;
    let limit_size = column(section::BLEND_SHAPE_LIMIT_COUNT, shapes, "blend shape limit")?;
    let ref_total = total(count::BLEND_LIMIT_REFS, "blend limit reference")?;
    let refs = column(section::BLEND_LIMIT_REFS, ref_total, "blend limit reference")?;

    type Target = fn(u32) -> BlendTarget;
    let mut kinds: Vec<(&str, usize, usize, u32, Target)> = vec![
        ("warp", count::BLEND_WARPS, section::BLEND_WARPS, counts.warp_deformers, BlendTarget::Warp),
        ("drawable", count::BLEND_DRAWABLES, section::BLEND_DRAWABLES, counts.drawables, BlendTarget::Drawable),
    ];
    if version >= 5 {
        let part: Target = |group| BlendTarget::Group { group, draw_orders: Vec::new() };
        kinds.extend([
            ("part", count::BLEND_PARTS, section::BLEND_PARTS, counts.parts, part),
            (
                "rotation",
                count::BLEND_ROTATIONS,
                section::BLEND_ROTATIONS,
                counts.rotation_deformers,
                BlendTarget::Rotation as Target,
            ),
            ("glue", count::BLEND_GLUES, section::BLEND_GLUES, counts.glues, BlendTarget::Glue as Target),
        ]);
    }

    let mut claimed = vec![false; shapes];
    let mut out = Vec::new();
    for (what, slot, first, elements, make) in kinds {
        let n = total(slot, "blended element")?;
        let target = column(first, n, "blend shape target")?;
        let begin = column(first + 1, n, "blend shape target")?;
        let size = column(first + 2, n, "blend shape target")?;
        for i in 0..n {
            if target[i] >= elements {
                return Err(DecodeError::corrupt(format!("a blend shape names {what} {} of {elements}", target[i])));
            }
            for s in range_in(begin[i], size[i], shapes, "a target's blend shapes")? {
                if std::mem::replace(&mut claimed[s], true) {
                    return Err(DecodeError::corrupt(format!("blend shape binding {s} has two targets")));
                }
                let b = binding[s] as usize;
                let Some(&Some(parameter)) = owner.get(b) else {
                    return Err(DecodeError::corrupt(format!("blend shape binding {s} follows no parameter")));
                };
                let range = range_in(key_begin[b], key_count[b], key_total, "a blend binding's keys")?;
                if range.len() != keyform_count[s] as usize {
                    return Err(DecodeError::corrupt(format!(
                        "blend shape binding {s} has {} keyforms for {} keys",
                        keyform_count[s],
                        range.len()
                    )));
                }
                charge(range.len())?;
                let keys = floats(section::PARAMETER_KEYS, range, "blend key")?;
                let named = range_in(limit_begin[s], limit_size[s], refs.len(), "a blend shape's limits")?;
                charge(named.len())?;
                let mut target = make(target[i]);
                let mut keyform_begin = keyform_begin[s];
                if let BlendTarget::Group { draw_orders, .. } = &mut target {
                    let parts = total(count::PART_KEYFORMS, "part keyform")?;
                    let range = range_in(keyform_begin, keyform_count[s], parts, "a blended part's keyforms")?;
                    *draw_orders = floats(section::PART_DRAW_ORDER, range, "part draw order")?;
                    keyform_begin = 0;
                }
                out.push(BlendShape { target, parameter, keys, keyform_begin, limits: refs[named].to_vec() });
            }
        }
    }
    if let Some(s) = claimed.iter().position(|c| !c) {
        return Err(DecodeError::corrupt(format!("blend shape binding {s} has no target")));
    }
    Ok((out, limits))
}

/// Reads the colours of the warp, rotation and drawable keyforms of a version 4
/// or later file, in that order. `kinds` holds each kind's own keyform ranges
/// and how many keyforms it has in all.
fn read_keyform_colors(
    bytes: &[u8],
    sections: &[u32],
    version: u8,
    kinds: [(&[(u32, u32)], usize); 3],
) -> Result<[Vec<KeyformColor>; 3], DecodeError> {
    let palette = |slot: usize, first: usize, what: &str| -> Result<Vec<Rgb>, DecodeError> {
        let n = checked_count(counts_at(bytes, sections, slot)?, 4, bytes, what)? as u32;
        let channel = |i: usize| read_floats(bytes, sections, first + i, n, what);
        let (r, g, b) = (channel(0)?, channel(1)?, channel(2)?);
        Ok((0..n as usize).map(|i| Rgb::new(r[i], g[i], b[i])).collect())
    };
    let multiply = palette(count::MULTIPLY_COLORS, section::MULTIPLY_COLORS, "multiply colour")?;
    let screen = palette(count::SCREEN_COLORS, section::SCREEN_COLORS, "screen colour")?;
    let pick = |table: &[Rgb], index: u32| {
        table
            .get(index as usize)
            .copied()
            .ok_or_else(|| DecodeError::corrupt(format!("a keyform names colour {index} of {}", table.len())))
    };

    let sections_of = [
        (section::WARP_COLOR_BEGIN, section::WARP_COLOR_INDICES),
        (section::ROTATION_COLOR_BEGIN, section::ROTATION_COLOR_INDICES),
        (section::DRAWABLE_COLOR_BEGIN, section::DRAWABLE_COLOR_INDICES),
    ];
    let mut out: [Vec<KeyformColor>; 3] = Default::default();
    for ((out, (elements, total)), (begins, indices)) in out.iter_mut().zip(kinds).zip(sections_of) {
        let own: usize = elements.iter().map(|e| e.1 as usize).sum();
        let mut colors = vec![KeyformColor::NEUTRAL; own];
        colors.resize(total, KeyformColor::default());
        if version >= 5 {
            let m = read_u32s(bytes, sections, indices, total, "keyform colour index")?;
            let s = read_u32s(bytes, sections, indices + 1, total, "keyform colour index")?;
            for ((color, m), s) in colors.iter_mut().zip(m).zip(s) {
                *color = KeyformColor { multiply: pick(&multiply, m)?, screen: pick(&screen, s)? };
            }
        } else {
            // Blend-shape keyforms have none here; their colours never differ.
            let begin = read_u32s(bytes, sections, begins, elements.len(), "keyform colour begin")?;
            for (&(keyform, n), begin) in elements.iter().zip(begin) {
                for k in 0..n {
                    let index = begin.saturating_add(k);
                    if let Some(color) = colors.get_mut(keyform as usize + k as usize) {
                        *color = KeyformColor { multiply: pick(&multiply, index)?, screen: pick(&screen, index)? };
                    }
                }
            }
        }
        let plain = |(k, c): (usize, &KeyformColor)| {
            *c == if k < own { KeyformColor::NEUTRAL } else { KeyformColor::default() }
        };
        if !colors.iter().enumerate().all(plain) {
            *out = colors;
        }
    }
    Ok(out)
}

/// Reads every glue: the vertex pairs it stitches and the keyforms of its
/// intensity.
///
/// Sections 91 to 100 and count slots 21 and 22 were located by the same
/// closure arithmetic as the rest, and each is checked here rather than
/// trusted: the pair lists must tile the declared entry total exactly with
/// every list an even length (entries come in A/B twos), the keyform ranges
/// must tile the declared keyform total, every vertex must lie inside the mesh
/// it indexes, and each glue's keyform count must be the product of its
/// binding's axes. A model that does not satisfy all of it has a different
/// layout and is refused rather than stitched wrongly.
fn read_glues(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
    drawables: &[Drawable],
    keyform_bindings: &[KeyformBinding],
    parameter_bindings: &[ParameterBinding],
    blend_shapes: &[BlendShape],
) -> Result<(Vec<Glue>, Vec<f32>), DecodeError> {
    let n = counts.glues as usize;
    if n == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let entries = checked_count(counts_at(bytes, sections, count::GLUE_PAIR_ENTRIES)?, 2, bytes, "glue pair entry")?;
    let keyform_total = checked_count(counts_at(bytes, sections, count::GLUE_KEYFORMS)?, 4, bytes, "glue keyform")?;

    let u32s = |index: usize, what: &str| -> Result<Vec<u32>, DecodeError> {
        let at = section_offset(sections, index, what)?;
        (0..n).map(|i| u32_at(bytes, at + i * 4)).collect()
    };
    let binding = u32s(section::GLUE_KEYFORM_BINDING, "glue keyform binding")?;
    let keyform_begin = u32s(section::GLUE_KEYFORM_BEGIN, "glue keyform begin")?;
    let keyform_count = u32s(section::GLUE_KEYFORM_COUNT, "glue keyform count")?;
    let mesh_a = u32s(section::GLUE_MESH_A, "glue mesh A")?;
    let mesh_b = u32s(section::GLUE_MESH_B, "glue mesh B")?;
    let pair_begin = u32s(section::GLUE_PAIR_BEGIN, "glue pair begin")?;
    let pair_count = u32s(section::GLUE_PAIR_COUNT, "glue pair count")?;

    let weights_at = section_offset(sections, section::GLUE_WEIGHTS, "glue weight")?;
    let vertices_at = section_offset(sections, section::GLUE_VERTICES, "glue vertex")?;
    let intensities_at = section_offset(sections, section::GLUE_INTENSITIES, "glue intensity")?;

    let mut glues = Vec::with_capacity(n);
    let (mut expect_entry, mut expect_keyform) = (0u64, 0u64);
    for g in 0..n {
        if pair_begin[g] as u64 != expect_entry {
            return Err(DecodeError::corrupt(format!(
                "glue {g} claims pair entries from {} where {expect_entry} was expected",
                pair_begin[g]
            )));
        }
        if pair_count[g] % 2 != 0 {
            return Err(DecodeError::corrupt(format!(
                "glue {g} has {} pair entries, which cannot be whole pairs",
                pair_count[g]
            )));
        }
        expect_entry += pair_count[g] as u64;
        if expect_entry > entries as u64 {
            return Err(DecodeError::corrupt(format!(
                "glue {g} reaches pair entry {expect_entry}, past the {entries} the count table declares"
            )));
        }
        if keyform_begin[g] as u64 != expect_keyform {
            return Err(DecodeError::corrupt(format!(
                "glue {g} claims keyforms from {} where {expect_keyform} was expected",
                keyform_begin[g]
            )));
        }
        expect_keyform += keyform_count[g] as u64;
        if expect_keyform > keyform_total as u64 {
            return Err(DecodeError::corrupt(format!(
                "glue {g} reaches keyform {expect_keyform}, past the {keyform_total} the count table declares"
            )));
        }

        let mesh = |what: &str, index: u32| -> Result<usize, DecodeError> {
            drawables.get(index as usize).map(Drawable::vertex_count).ok_or_else(|| {
                DecodeError::corrupt(format!("glue {g} {what} is drawable {index} of {}", drawables.len()))
            })
        };
        let vertices_in_a = mesh("mesh A", mesh_a[g])?;
        let vertices_in_b = mesh("mesh B", mesh_b[g])?;

        let grid = keyform_bindings
            .get(binding[g] as usize)
            .ok_or_else(|| {
                DecodeError::corrupt(format!("glue {g} keyform binding {} of {}", binding[g], keyform_bindings.len()))
            })?
            .axes
            .iter()
            .try_fold(1u64, |n, axis| {
                parameter_bindings.get(*axis as usize).map(|p| n.saturating_mul(p.keys.len() as u64))
            })
            .ok_or_else(|| DecodeError::corrupt(format!("glue {g} binding names a missing parameter binding")))?;
        if grid != keyform_count[g] as u64 {
            return Err(DecodeError::corrupt(format!(
                "glue {g} has {} keyforms but its parameters imply {grid}",
                keyform_count[g]
            )));
        }

        let mut pairs = Vec::with_capacity(pair_count[g] as usize / 2);
        for p in 0..pair_count[g] as usize / 2 {
            let entry = pair_begin[g] as usize + p * 2;
            let vertex = |e: usize| -> Result<u32, DecodeError> {
                let at = vertices_at + e * 2;
                let slice = bytes.get(at..at + 2).ok_or_else(|| {
                    DecodeError::corrupt_at(format!("glue {g} vertex entry {e} is past the end"), at as u64)
                })?;
                Ok(u16::from_le_bytes(slice.try_into().unwrap_or([0; 2])) as u32)
            };
            let (vertex_a, vertex_b) = (vertex(entry)?, vertex(entry + 1)?);
            if vertex_a as usize >= vertices_in_a || vertex_b as usize >= vertices_in_b {
                return Err(DecodeError::corrupt(format!(
                    "glue {g} pair {p} names vertices {vertex_a} and {vertex_b} of meshes with \
                     {vertices_in_a} and {vertices_in_b}"
                )));
            }
            let (weight_a, weight_b) =
                (f32_at(bytes, weights_at + entry * 4)?, f32_at(bytes, weights_at + (entry + 1) * 4)?);
            if !(weight_a.is_finite() && weight_b.is_finite()) {
                return Err(DecodeError::corrupt(format!("glue {g} pair {p} has a non-finite weight")));
            }
            pairs.push(GluePair { vertex_a, vertex_b, weight_a, weight_b });
        }
        glues.push(Glue {
            mesh_a: mesh_a[g],
            mesh_b: mesh_b[g],
            keyform_binding: binding[g],
            keyform_begin: keyform_begin[g],
            keyform_count: keyform_count[g],
            pairs,
        });
    }
    // Ranges that tile the lists are not enough on their own: they must also
    // account for all of them, or something not decoded here owns the rest.
    if expect_entry != entries as u64 {
        return Err(DecodeError::corrupt(format!(
            "the glues account for {expect_entry} pair entries, but the count table declares {entries}"
        )));
    }
    let ranges: Vec<_> = glues.iter().map(|g| (g.keyform_begin, g.keyform_count)).collect();
    let kind = BlendTarget::Glue(0);
    check_keyform_total(bytes, sections, "glues", count::GLUE_KEYFORMS, &ranges, blend_shapes, &kind)?;

    let mut intensities = Vec::with_capacity(keyform_total);
    for k in 0..keyform_total {
        let value = f32_at(bytes, intensities_at + k * 4)?;
        if !value.is_finite() {
            return Err(DecodeError::corrupt(format!("glue keyform {k} has a non-finite intensity")));
        }
        intensities.push(value);
    }
    Ok((glues, intensities))
}

/// Refuses a count larger than the file could hold.
///
/// Counts come out of the file, so a corrupted one would otherwise be believed
/// and reserved for. A run of `n` items of `elem` bytes cannot exceed the file
/// itself, which is a loose bound but a cheap and sufficient one: it turns a
/// wild allocation into an error.
fn checked_count(n: u32, elem: usize, bytes: &[u8], what: &str) -> Result<usize, DecodeError> {
    let n = n as usize;
    if n.saturating_mul(elem) > bytes.len() {
        return Err(DecodeError::corrupt(format!(
            "the file declares {n} {what} entries, more than its {} bytes could hold",
            bytes.len()
        )));
    }
    Ok(n)
}

/// One entry of the count table, by index.
fn counts_at(bytes: &[u8], sections: &[u32], index: usize) -> Result<u32, DecodeError> {
    let at = section_offset(sections, section::COUNTS, "count")?;
    u32_at(bytes, at + index * 4)
}

/// Reads the draw-order groups.
///
/// Returns the flat tie-break order (the art-mesh objects in list order, with
/// whatever they leave out appended, every drawable exactly once) and the
/// groups: empty for the common shape of one group holding each drawable once,
/// otherwise the group tree, or why it could not be built. The tree still has
/// to pass [`CubismIr::draw_group_problem`]; the caller reports and falls back
/// to the flat order when either fails.
fn read_draw_order(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
    drawables: usize,
    notes: &mut Vec<String>,
) -> Result<(Vec<u32>, DrawGroups, PartGroups), DecodeError> {
    let list_at = section_offset(sections, section::DRAW_OBJECT_INDEX, "draw-order object list")?;
    if drawables == 0 {
        return Ok((Vec::new(), Ok(Vec::new()), Vec::new()));
    }
    let group_sections = [
        section::DRAW_GROUP_OBJECT_BEGIN,
        section::DRAW_GROUP_OBJECT_COUNT,
        section::DRAW_OBJECT_TYPE,
        section::DRAW_OBJECT_SELF_INDEX,
    ];
    let present = group_sections.iter().filter(|i| section_offset(sections, **i, "draw-order group").is_ok()).count();
    // All or none: a file with only some of the group sections is not a layout
    // this decoder knows, and reading the flat list from it would guess.
    if present != 0 && present != group_sections.len() {
        return Err(DecodeError::corrupt(format!(
            "only {present} of the {} draw-order group sections are present; they come all together or not at all",
            group_sections.len()
        )));
    }
    let located = present == group_sections.len();

    // (kind, index, self index) per object, plus (begin, count) per group.
    let mut objects: Vec<(u32, u32, u32)> = Vec::new();
    let mut groups: Vec<(u32, u32)> = Vec::new();
    if located {
        let group_count = checked_count(counts_at(bytes, sections, count::DRAW_GROUPS)?, 8, bytes, "draw-order group")?;
        let object_count =
            checked_count(counts_at(bytes, sections, count::DRAW_OBJECTS)?, 12, bytes, "draw-order object")?;
        let at = |index: usize, what: &str| section_offset(sections, index, what);
        let begin_at = at(section::DRAW_GROUP_OBJECT_BEGIN, "draw-order group")?;
        let size_at = at(section::DRAW_GROUP_OBJECT_COUNT, "draw-order group")?;
        for g in 0..group_count {
            groups.push((u32_at(bytes, begin_at + g * 4)?, u32_at(bytes, size_at + g * 4)?));
        }
        let kind_at = at(section::DRAW_OBJECT_TYPE, "draw-order object")?;
        let self_at = at(section::DRAW_OBJECT_SELF_INDEX, "draw-order object")?;
        for o in 0..object_count {
            objects.push((
                u32_at(bytes, kind_at + o * 4)?,
                u32_at(bytes, list_at + o * 4)?,
                u32_at(bytes, self_at + o * 4)?,
            ));
        }
    } else {
        // A layout without the group sections still carries the list, one
        // entry per drawable, which is how it was read before they were known.
        for o in 0..drawables {
            objects.push((0, u32_at(bytes, list_at + o * 4)?, u32::MAX));
        }
        groups.push((0, drawables as u32));
        notes
            .push("the source has no draw-order group sections; its object list is read as one flat group".to_string());
    }

    let mut seen = vec![false; drawables];
    let mut order: Vec<u32> = Vec::with_capacity(drawables);
    for (kind, index, _) in &objects {
        if let Some(slot) = seen.get_mut(*index as usize).filter(|s| *kind == 0 && !**s) {
            *slot = true;
            order.push(*index);
        }
    }
    // A duplicate or a stray entry leaves this short of a plain permutation.
    let flat = groups.len() == 1
        && groups[0] == (0, objects.len() as u32)
        && objects.len() == drawables
        && order.len() == drawables
        && objects.iter().all(|(kind, _, self_index)| *kind == 0 && *self_index == u32::MAX);
    // Drawables the list left out go last, in model order.
    order.extend((0..drawables as u32).filter(|i| !seen[*i as usize]));
    let tree = if flat { Ok(Vec::new()) } else { read_draw_groups(bytes, sections, counts, &groups, &objects) };
    let part_groups = objects.iter().filter(|o| o.0 == 1).map(|o| (o.1, o.2)).collect();
    Ok((order, tree, part_groups))
}

/// `(part, group)` for each part that opens a draw-order group.
type PartGroups = Vec<(u32, u32)>;

/// The draw-order groups of a model that is not flat, or why they cannot be read.
type DrawGroups = Result<Vec<DrawOrderGroup>, String>;

/// Builds the group tree from the raw (begin, count) ranges and (kind, index,
/// self index) objects, reading each grouped part's keyed draw order.
fn read_draw_groups(
    bytes: &[u8],
    sections: &[u32],
    counts: &Counts,
    groups: &[(u32, u32)],
    objects: &[(u32, u32, u32)],
) -> DrawGroups {
    // Ranges that add up to the table bound what is built below; overlaps and
    // gaps that cancel out show up as repeated or missing entries.
    let held: u64 = groups.iter().map(|g| u64::from(g.1)).sum();
    if groups.is_empty() {
        return Err("there are no groups".to_string());
    }
    if held != objects.len() as u64 {
        return Err(format!("{} groups hold {held} objects, the table has {}", groups.len(), objects.len()));
    }
    let word = |section: usize, at: usize| -> Result<u32, String> {
        let base = section_offset(sections, section, "part draw order").map_err(|e| e.to_string())?;
        u32_at(bytes, base + at * 4).map_err(|e| e.to_string())
    };
    // Parts may share keyforms, but the copies together may not exceed the
    // declared total, which bounds what is allocated.
    let mut copied = 0u64;
    let mut part_orders = |part: u32| -> Result<(u32, Vec<f32>), String> {
        if part >= counts.parts {
            return Err(format!("an entry names part {part} of {}", counts.parts));
        }
        let total = counts_at(bytes, sections, count::PART_KEYFORMS).map_err(|e| e.to_string())?;
        let part = part as usize;
        let begin = word(section::PART_KEYFORM_BEGIN, part)?;
        let size = word(section::PART_KEYFORM_COUNT, part)?;
        copied += u64::from(size);
        if total as usize > bytes.len() / 4 {
            return Err(format!("the count table declares {total} part keyforms, more than the file could hold"));
        }
        if u64::from(begin) + u64::from(size) > u64::from(total) {
            return Err(format!("part {part} keyforms reach past the {total} the count table declares"));
        }
        if copied > u64::from(total) {
            return Err(format!(
                "parts share keyforms: {copied} are used by part {part}, more than the {total} the count table \
                 declares"
            ));
        }
        let values = (begin..begin + size)
            .map(|k| word(section::PART_DRAW_ORDER, k as usize).map(f32::from_bits))
            .collect::<Result<_, _>>()?;
        Ok((word(section::PART_KEYFORM_BINDING, part)?, values))
    };

    let mut tree = Vec::with_capacity(groups.len());
    for (g, (begin, size)) in groups.iter().enumerate() {
        let members = objects
            .get(*begin as usize..)
            .and_then(|rest| rest.get(..*size as usize))
            .ok_or_else(|| format!("group {g} spans past the object list"))?;
        let mut built = Vec::with_capacity(members.len());
        for &(kind, index, self_index) in members {
            built.push(match (kind, self_index) {
                (0, u32::MAX) => DrawOrderObject::Drawable(index),
                (0, _) => return Err(format!("art mesh {index} has a self index")),
                (1, u32::MAX) => return Err(format!("part {index} opens no group")),
                (1, group) => {
                    let (binding, draw_orders) = part_orders(index)?;
                    DrawOrderObject::Group { group, binding, draw_orders }
                }
                (other, _) => return Err(format!("an object of type {other}")),
            });
        }
        tree.push(DrawOrderGroup { objects: built });
    }
    Ok(tree)
}

/// The per-parameter repeat flags, one `u32` each.
///
/// Strict where it is present: a section that runs past the file or holds a
/// value other than 0 or 1 means the layout is not what this reader thinks, and
/// a wrongly read flag would wrap a parameter that should clamp. A section the
/// file does not have gives `None`, and a note, so repeating parameters fall
/// back to being inferred from motions.
fn read_parameter_repeats(
    bytes: &[u8],
    sections: &[u32],
    count: u32,
    notes: &mut Vec<String>,
) -> Result<Option<Vec<bool>>, DecodeError> {
    if count == 0 {
        return Ok(Some(Vec::new()));
    }
    let Ok(at) = section_offset(sections, section::PARAMETER_REPEATS, "parameter repeat") else {
        notes.push("no parameter repeat flags; repeating parameters are inferred from motions".to_string());
        return Ok(None);
    };
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        match u32_at(bytes, at + i * 4)? {
            0 => out.push(false),
            1 => out.push(true),
            other => {
                return Err(DecodeError::corrupt_at(
                    format!("parameter {i} repeat flag is {other}, not 0 or 1"),
                    (at + i * 4) as u64,
                ))
            }
        }
    }
    Ok(Some(out))
}

fn read_floats(bytes: &[u8], sections: &[u32], index: usize, count: u32, what: &str) -> Result<Vec<f32>, DecodeError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let at = section_offset(sections, index, what)?;
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        out.push(f32_at(bytes, at + i * 4)?);
    }
    Ok(out)
}

/// A synthetic MOC3, for this crate's tests and the importers' (`testing` feature).
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    /// A blend shape for [`Builder::blend`]. A part is named by
    /// `BlendTarget::Group { group: part, .. }`, as the reader first sees it.
    #[derive(Clone, Debug)]
    pub struct Shape {
        pub target: BlendTarget,
        pub parameter: u32,
        pub keys: Vec<f32>,
        /// One per key.
        pub deltas: Vec<Delta>,
        pub limits: Vec<u32>,
    }

    /// What one blend-shape keyform adds; each kind of target reads its own.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Delta {
        /// Added to every point of a warp or a drawable.
        pub shift: (f32, f32),
        pub opacity: f32,
        pub draw_order: f32,
        pub angle: f32,
        pub origin: (f32, f32),
        pub scale: f32,
        pub intensity: f32,
        pub color: KeyformColor,
    }

    /// Builds a MOC3 with the section layout this parser expects.
    ///
    /// Laid out by hand from the module docs, so a disagreement between the two
    /// shows up as a parse failure. It proves internal consistency only — the
    /// layout itself is validated by the real-asset test.
    pub struct Builder {
        parts: Vec<&'static str>,
        pub(super) drawables: Vec<&'static str>,
        pub(super) parameters: Vec<(&'static str, f32, f32, f32)>,
        deformers: Vec<&'static str>,
        warp_divisions: (u32, u32),
        /// The warp's conversion flag, written from version 2; none omits it.
        warp_flag: Option<u32>,
        version: u8,
        /// Opacity of each drawable keyform, or none to omit the section the
        /// way an older model does.
        opacities: Option<Vec<f32>>,
        masked: bool,
        /// Parent deformer of each drawable; `u32::MAX` means the model root.
        drawable_parents: Option<Vec<u32>>,
        /// Constant angle of the rotation deformer, which its keyforms are
        /// measured from.
        rotation_base_angle: f32,
        /// Drives every element from two parameters rather than one, so the
        /// keyform grid has an axis order to get right.
        two_axis: bool,
        /// Whether one glue joins the first two drawables.
        glue: bool,
        /// Intensity of each glue keyform, in keyform order.
        glue_intensities: Vec<f32>,
        /// Angle of each rotation keyform, or none for all zero.
        rotation_angles: Option<Vec<f32>>,
        /// Opacity of each warp keyform, or none for all one.
        warp_opacities: Option<Vec<f32>>,
        /// Leaves the warp opacity section out, as a layout without it would.
        omit_warp_opacity: bool,
        /// Opacity of each rotation keyform, or none for all one.
        rotation_opacities: Option<Vec<f32>>,
        /// Vertex count of each drawable, or none for three each. A count of
        /// zero gives an empty placeholder mesh with no indices.
        vertex_counts: Option<Vec<usize>>,
        /// Draw order of each drawable keyform, in keyform order, or none for
        /// the resting value of 510.
        draw_orders: Option<Vec<f32>>,
        /// The draw-order group objects as (kind, index, self index), or none
        /// for one art mesh per drawable in the rotated default sequence.
        objects: Option<Vec<(u32, u32, u32)>>,
        /// The draw-order groups as (begin, count), or none for one group
        /// spanning every object.
        groups: Option<Vec<(u32, u32)>>,
        /// Draw order of each part keyform, parts in order, or none for 500.
        part_draw_orders: Option<Vec<f32>>,
        /// Parent of each part, or none for all at the root.
        part_parents: Option<Vec<u32>>,
        /// Leaves the part parent section out.
        omit_part_parents: bool,
        omit_drawable_parts: bool,
        /// Part of each drawable, or none to leave the section out.
        drawable_parts: Option<Vec<u32>>,
        /// Leaves the group sections 81 to 86 and 88 out.
        omit_groups: bool,
        /// Leaves the drawable draw-order section out.
        omit_draw_order_track: bool,
        /// Parameters whose repeat flag is written as non-zero.
        repeating: Vec<usize>,
        /// Leaves the parameter repeat section out.
        omit_repeats: bool,
        /// What a flagged slot holds; 1 unless a test wants it refused.
        repeat_value: u32,
        /// Blend shapes and their limits, written from version 4.
        shapes: Vec<Shape>,
        limits: Vec<BlendLimit>,
        /// Colours of the warp, rotation and drawable keyforms, in keyform
        /// order; a keyform not listed is neutral.
        colors: [Vec<KeyformColor>; 3],
    }

    impl Default for Builder {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Builder {
        pub fn new() -> Self {
            Builder {
                parts: vec!["Part01", "Part02"],
                drawables: vec!["ArtMesh1"],
                parameters: vec![("ParamAngleX", -30.0, 30.0, 0.0), ("ParamEyeLOpen", 0.0, 1.2, 1.0)],
                deformers: vec!["Rotation1", "Warp1"],
                warp_divisions: (1, 1),
                warp_flag: Some(1),
                version: 2,
                opacities: None,
                masked: false,
                drawable_parents: None,
                rotation_base_angle: 0.0,
                two_axis: false,
                glue: false,
                glue_intensities: vec![1.0; 3],
                rotation_angles: None,
                warp_opacities: None,
                omit_warp_opacity: false,
                rotation_opacities: None,
                vertex_counts: None,
                draw_orders: None,
                objects: None,
                groups: None,
                part_draw_orders: None,
                part_parents: None,
                omit_part_parents: false,
                omit_drawable_parts: false,
                drawable_parts: None,
                omit_groups: false,
                omit_draw_order_track: false,
                repeating: Vec::new(),
                omit_repeats: false,
                repeat_value: 1,
                shapes: Vec::new(),
                limits: Vec::new(),
                colors: Default::default(),
            }
        }

        /// The format version in the header; 4 and 5 add the blend shape and
        /// colour sections.
        pub fn version(mut self, version: u8) -> Self {
            self.version = version;
            self
        }

        /// Adds a parameter that drives no ordinary keyform.
        pub fn parameter(mut self, id: &'static str, minimum: f32, maximum: f32, default: f32) -> Self {
            self.parameters.push((id, minimum, maximum, default));
            self
        }

        pub fn blend(mut self, shape: Shape) -> Self {
            self.shapes.push(shape);
            self
        }

        /// Adds a limit; shapes name limits by the order they were added.
        pub fn limit(mut self, parameter: u32, points: &[(f32, f32)]) -> Self {
            self.limits.push(BlendLimit { parameter, points: points.to_vec() });
            self
        }

        pub fn warp_colors(mut self, values: &[KeyformColor]) -> Self {
            self.colors[0] = values.to_vec();
            self
        }

        pub fn rotation_colors(mut self, values: &[KeyformColor]) -> Self {
            self.colors[1] = values.to_vec();
            self
        }

        pub fn drawable_colors(mut self, values: &[KeyformColor]) -> Self {
            self.colors[2] = values.to_vec();
            self
        }

        /// Flags these parameters (by index) as repeating in section 54.
        pub fn repeating(mut self, parameters: &[usize]) -> Self {
            self.repeating = parameters.to_vec();
            self
        }

        /// Writes `value` instead of 1 into the flagged slots, to test refusal.
        pub fn repeat_flag_value(mut self, value: u32) -> Self {
            self.repeat_value = value;
            self
        }

        /// Writes no parameter repeat section at all.
        pub fn without_repeat_flags(mut self) -> Self {
            self.omit_repeats = true;
            self
        }

        /// Sets the draw order of every drawable keyform, in keyform order.
        /// Each drawable has three keyforms, keyed at -30, 0 and 30 on the
        /// first parameter (six with `two_axis`).
        pub fn draw_orders(mut self, values: &[f32]) -> Self {
            self.draw_orders = Some(values.to_vec());
            self
        }

        /// Sets the draw-order object list as drawable indices, every object an
        /// art mesh with no self index, in one group spanning all of them.
        pub fn tie_order(mut self, list: &[u32]) -> Self {
            self.objects = Some(list.iter().map(|i| (0, *i, u32::MAX)).collect());
            self
        }

        /// Sets the draw-order objects and groups outright.
        pub fn group_shape(mut self, objects: &[(u32, u32, u32)], groups: &[(u32, u32)]) -> Self {
            self.objects = Some(objects.to_vec());
            self.groups = Some(groups.to_vec());
            self
        }

        /// Sets the draw order of every part keyform: two parts, each with
        /// the same keyform grid as a drawable.
        pub fn part_draw_orders(mut self, values: &[f32]) -> Self {
            self.part_draw_orders = Some(values.to_vec());
            self
        }

        /// Sets each of the two parts' parent, `u32::MAX` meaning none.
        pub fn part_parents(mut self, parents: &[u32]) -> Self {
            self.part_parents = Some(parents.to_vec());
            self
        }

        /// Writes no part parent section at all.
        pub fn without_part_parents(mut self) -> Self {
            self.omit_part_parents = true;
            self
        }

        /// Sets each drawable's part, `u32::MAX` meaning none.
        pub fn drawable_parts(mut self, parts: &[u32]) -> Self {
            self.drawable_parts = Some(parts.to_vec());
            self
        }

        /// Writes no drawable part section at all.
        pub fn without_drawable_parts(mut self) -> Self {
            self.omit_drawable_parts = true;
            self
        }

        /// Writes only the object list, as a layout without the group sections.
        pub fn without_groups(mut self) -> Self {
            self.omit_groups = true;
            self
        }

        /// Sets each drawable's vertex count; zero makes it an empty mesh.
        pub fn vertex_counts(mut self, counts: &[usize]) -> Self {
            self.vertex_counts = Some(counts.to_vec());
            self
        }

        /// Gives every warp keyform an opacity, in keyform order. Without it
        /// the section is written with every value one.
        pub fn warp_opacities(mut self, values: &[f32]) -> Self {
            self.warp_opacities = Some(values.to_vec());
            self
        }

        /// Writes no drawable draw-order section at all.
        pub fn without_draw_order_track(mut self) -> Self {
            self.omit_draw_order_track = true;
            self
        }

        /// Writes no warp opacity section at all.
        pub fn without_warp_opacity(mut self) -> Self {
            self.omit_warp_opacity = true;
            self
        }

        /// Gives every rotation keyform an opacity, in keyform order.
        pub fn rotation_opacities(mut self, values: &[f32]) -> Self {
            self.rotation_opacities = Some(values.to_vec());
            self
        }

        /// Adds one glue joining the first two drawables, with the given
        /// intensity per keyform of the three-key axis.
        ///
        /// It stitches vertex 1 of the first drawable to vertex 1 of the
        /// second with weights 0.25 and 0.75, and vertex 2 to vertex 2 with
        /// 0.5 and 0.5.
        pub fn glued(mut self, intensities: &[f32]) -> Self {
            self.glue = true;
            self.glue_intensities = intensities.to_vec();
            self.drawables = ["ArtMesh1", "ArtMesh2"].to_vec();
            self
        }

        /// Sets each rotation keyform's angle, in degrees, in keyform order.
        pub fn rotation_angles(mut self, angles: &[f32]) -> Self {
            self.rotation_angles = Some(angles.to_vec());
            self
        }

        /// Gives the rotation deformer a constant angle to measure from.
        pub fn rotation_base_angle(mut self, degrees: f32) -> Self {
            self.rotation_base_angle = degrees;
            self
        }

        /// Drives every element from a two-key axis and a three-key one, in
        /// that order, so a wrong stride lands on a different keyform.
        pub fn two_axis(mut self) -> Self {
            self.two_axis = true;
            self
        }

        /// Clips every drawable after the first to the first, and gives them
        /// multiply blending, so the mask and flag tables are exercised.
        pub fn masked(mut self) -> Self {
            self.masked = true;
            self.drawables = vec!["ArtMesh1", "ArtMesh2"];
            self
        }

        /// Several drawables, for tests about the order they are painted in.
        pub fn drawables(mut self, count: usize) -> Self {
            self.drawables = ["ArtMesh1", "ArtMesh2", "ArtMesh3", "ArtMesh4"][..count.min(4)].to_vec();
            self
        }

        /// Drawables with these ids, for tests about what a name means.
        pub fn drawable_ids(mut self, ids: &[&'static str]) -> Self {
            self.drawables = ids.to_vec();
            self
        }

        /// Gives every drawable keyform an opacity, in keyform order.
        pub fn opacities(mut self, values: &[f32]) -> Self {
            self.opacities = Some(values.to_vec());
            self
        }

        /// Sets each drawable's parent deformer, `u32::MAX` meaning none.
        pub fn drawable_parents(mut self, parents: &[u32]) -> Self {
            self.drawable_parents = Some(parents.to_vec());
            self
        }

        pub fn warp_flag(mut self, flag: Option<u32>) -> Self {
            self.warp_flag = flag;
            self
        }

        /// A non-square grid, for tests where rows and columns must differ.
        pub fn warp_divisions(mut self, rows: u32, columns: u32) -> Self {
            self.warp_divisions = (rows, columns);
            self
        }

        pub fn build(&self) -> Vec<u8> {
            const SECTIONS: usize = 152;
            let table_bytes = SECTIONS * 4;
            let mut body: Vec<u8> = Vec::new();
            let base = 0x40 + table_bytes;
            let mut offsets = vec![0u32; SECTIONS];

            let place = |body: &mut Vec<u8>, data: &[u8]| -> u32 {
                let at = base + body.len();
                body.extend_from_slice(data);
                at as u32
            };

            // Counts.
            let mut counts = [0u32; 35];
            counts[count::PARTS] = self.parts.len() as u32;
            counts[count::DRAWABLES] = self.drawables.len() as u32;
            counts[count::PARAMETERS] = self.parameters.len() as u32;
            counts[count::GLUES] = u32::from(self.glue);
            // Reserved now, filled in at the end: the geometry below decides
            // several of these.
            let counts_at = body.len();
            offsets[section::COUNTS] = place(&mut body, &[0u8; 140]);

            // Canvas: origin at the centre, as a real model has it.
            let canvas: Vec<u8> = [3792.0f32, 1784.0, 3138.5, 3568.0, 6277.0]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .chain(std::iter::repeat_n(0u8, 44))
                .collect();
            offsets[section::CANVAS] = place(&mut body, &canvas);

            let ids = |names: &[&str]| -> Vec<u8> {
                let mut out = Vec::with_capacity(names.len() * ID_LEN);
                for name in names {
                    let mut slot = [0u8; ID_LEN];
                    slot[..name.len()].copy_from_slice(name.as_bytes());
                    out.extend_from_slice(&slot);
                }
                out
            };
            offsets[section::PART_IDS] = place(&mut body, &ids(&self.parts));
            offsets[section::DEFORMER_IDS] = place(&mut body, &ids(&self.deformers));
            offsets[section::DRAWABLE_IDS] = place(&mut body, &ids(&self.drawables));

            let names: Vec<&str> = self.parameters.iter().map(|p| p.0).collect();
            offsets[section::PARAMETER_IDS] = place(&mut body, &ids(&names));
            let floats = |pick: fn(&(&'static str, f32, f32, f32)) -> f32, p: &[(&'static str, f32, f32, f32)]| {
                p.iter().flat_map(|e| pick(e).to_le_bytes()).collect::<Vec<u8>>()
            };
            offsets[section::PARAMETER_MINIMUMS] = place(&mut body, &floats(|e| e.1, &self.parameters));
            offsets[section::PARAMETER_MAXIMUMS] = place(&mut body, &floats(|e| e.2, &self.parameters));
            offsets[section::PARAMETER_DEFAULTS] = place(&mut body, &floats(|e| e.3, &self.parameters));

            if let Some(flag) = self.warp_flag.filter(|_| self.version >= 2) {
                offsets[section::WARP_BILINEAR] = place(&mut body, &flag.to_le_bytes());
            }

            if !self.omit_repeats {
                let flags: Vec<u8> = (0..self.parameters.len())
                    .flat_map(|i| if self.repeating.contains(&i) { self.repeat_value } else { 0 }.to_le_bytes())
                    .collect();
                offsets[section::PARAMETER_REPEATS] = place(&mut body, &flags);
            }

            // Geometry: one triangle per drawable, so the offsets and totals
            // have something to be checked against.
            let d = self.drawables.len();
            let verts: Vec<usize> = self.vertex_counts.clone().unwrap_or_else(|| vec![3; d]);
            assert_eq!(verts.len(), d, "one vertex count per drawable");
            // A mesh with vertices is one triangle (its first three); one
            // without has nothing to index.
            let idxs: Vec<usize> = verts.iter().map(|v| if *v >= 3 { 3 } else { 0 }).collect();
            let u32_array = |values: &[u32]| -> Vec<u8> { values.iter().flat_map(|v| v.to_le_bytes()).collect() };
            offsets[section::DRAWABLE_VERTEX_COUNTS] =
                place(&mut body, &u32_array(&verts.iter().map(|v| *v as u32).collect::<Vec<_>>()));
            let mut voff = Vec::new();
            let mut ioff = Vec::new();
            let (mut vat, mut iat) = (0u32, 0u32);
            for i in 0..d {
                voff.push(vat);
                ioff.push(iat);
                vat += verts[i] as u32 * 2;
                iat += idxs[i] as u32;
            }
            offsets[section::DRAWABLE_VERTEX_OFFSETS] = place(&mut body, &u32_array(&voff));
            offsets[section::DRAWABLE_INDEX_OFFSETS] = place(&mut body, &u32_array(&ioff));
            offsets[section::DRAWABLE_INDEX_COUNTS] =
                place(&mut body, &u32_array(&idxs.iter().map(|v| *v as u32).collect::<Vec<_>>()));

            // Each drawable is given its own `u`, so a mesh that comes out of
            // the emitter says which drawable it came from -- which is what
            // lets a test pin the paint *order* rather than only the count.
            // Vertices past the third repeat the last corner.
            let uvs: Vec<u8> = (0..d)
                .flat_map(|i| {
                    let tag = i as f32 * 0.125;
                    let corners = [(tag, 0.0), (tag + 1.0, 0.0), (tag, 1.0)];
                    (0..verts[i]).flat_map(move |v| {
                        let (u, w) = corners[v.min(2)];
                        [u, w]
                    })
                })
                .flat_map(|v| v.to_le_bytes())
                .collect();
            offsets[section::VERTEX_UVS] = place(&mut body, &uvs);
            let indices: Vec<u8> =
                (0..d).flat_map(|i| (0..idxs[i] as u16).collect::<Vec<_>>()).flat_map(|v| v.to_le_bytes()).collect();
            offsets[section::VERTEX_INDICES] = place(&mut body, &indices);

            // --- bindings -------------------------------------------------
            // One parameter binding on the first parameter, keyed at three
            // values, so every element has a three-keyform grid to blend over.
            //
            // The two-axis fixture puts a *two*-key axis first and a
            // three-key one second. The lengths differ on purpose: with equal
            // axes the two stride rules are transposes of each other and no
            // test could tell them apart.
            let axes: Vec<Vec<f32>> =
                if self.two_axis { vec![vec![-30.0, 30.0], vec![0.0, 0.6, 1.2]] } else { vec![vec![-30.0, 0.0, 30.0]] };
            let param_bindings = axes.len();
            let all_keys: Vec<f32> = axes.iter().flatten().copied().collect();
            // Per parameter: the range of bindings it drives. Parameter `i`
            // drives axis `i`; any parameter past that is marked absent.
            let mut owner_begin = vec![u32::MAX; self.parameters.len()];
            let mut owner_count = vec![0u32; self.parameters.len()];
            for (i, slot) in owner_begin.iter_mut().enumerate().take(param_bindings) {
                *slot = i as u32;
                owner_count[i] = 1;
            }
            for slot in owner_begin.iter_mut().skip(2) {
                *slot = 0;
            }
            offsets[section::PARAMETER_BINDING_BEGIN] = place(&mut body, &u32_array(&owner_begin));
            offsets[section::PARAMETER_BINDING_COUNT] = place(&mut body, &u32_array(&owner_count));

            let mut key_begin = Vec::with_capacity(param_bindings);
            let mut at_key = 0u32;
            for axis in &axes {
                key_begin.push(at_key);
                at_key += axis.len() as u32;
            }
            offsets[section::PARAMETER_KEY_BEGIN] = place(&mut body, &u32_array(&key_begin));
            let key_count: Vec<u32> = axes.iter().map(|a| a.len() as u32).collect();
            offsets[section::PARAMETER_KEY_COUNT] = place(&mut body, &u32_array(&key_count));

            // One keyform binding naming those parameter bindings, in order.
            // Binding 1 has no axes, for a part to be bound to.
            offsets[section::KEYFORM_BINDING_BEGIN] = place(&mut body, &u32_array(&[0, param_bindings as u32]));
            offsets[section::KEYFORM_BINDING_COUNT] = place(&mut body, &u32_array(&[param_bindings as u32, 0]));
            let refs: Vec<u32> = (0..param_bindings as u32).collect();
            offsets[section::PARAMETER_BINDING_REFS] = place(&mut body, &u32_array(&refs));

            let per_element: usize = axes.iter().map(|a| a.len()).product();

            // --- blend shapes ---------------------------------------------
            let kind_of = |target: &BlendTarget| match target {
                BlendTarget::Warp(i) => (0, *i),
                BlendTarget::Drawable(i) => (1, *i),
                BlendTarget::Group { group, .. } => (2, *group),
                BlendTarget::Rotation(i) => (3, *i),
                BlendTarget::Glue(i) => (4, *i),
            };
            // The bindings of one target sit together.
            let mut shapes = if self.version >= 4 { self.shapes.clone() } else { Vec::new() };
            shapes.sort_by_key(|s| kind_of(&s.target));
            let of = |kind: u32| shapes.iter().filter(|s| kind_of(&s.target).0 == kind).collect::<Vec<_>>();
            let deltas = |kind: u32| of(kind).iter().flat_map(|s| s.deltas.clone()).collect::<Vec<Delta>>();
            let (warp_deltas, drawable_deltas, part_deltas) = (deltas(0), deltas(1), deltas(2));
            let (rotation_deltas, glue_deltas) = (deltas(3), deltas(4));
            let f_array = |values: &[f32]| -> Vec<u8> { values.iter().flat_map(|v| v.to_le_bytes()).collect() };

            // --- drawables ------------------------------------------------
            let d_begin: Vec<u32> = (0..d).map(|i| (i * per_element) as u32).collect();
            // A rotation rather than a reversal: a reversal is its own
            // inverse, so reading this table the wrong way round would be
            // invisible against one.
            let sequence: Vec<u32> = (0..d as u32).map(|k| (k + 1) % d as u32).collect();
            let objects: Vec<(u32, u32, u32)> =
                self.objects.clone().unwrap_or_else(|| sequence.iter().map(|i| (0, *i, u32::MAX)).collect());
            let groups: Vec<(u32, u32)> = self.groups.clone().unwrap_or_else(|| vec![(0, objects.len() as u32)]);
            counts[count::DRAW_GROUPS] = groups.len() as u32;
            counts[count::DRAW_OBJECTS] = objects.len() as u32;
            // Written even when empty, so the section is located either way.
            let list: Vec<u32> = objects.iter().map(|o| o.1).collect();
            offsets[section::DRAW_OBJECT_INDEX] = place(&mut body, &u32_array(&list));
            if !self.omit_groups {
                let begins: Vec<u32> = groups.iter().map(|g| g.0).collect();
                let sizes: Vec<u32> = groups.iter().map(|g| g.1).collect();
                offsets[section::DRAW_GROUP_OBJECT_BEGIN] = place(&mut body, &u32_array(&begins));
                offsets[section::DRAW_GROUP_OBJECT_COUNT] = place(&mut body, &u32_array(&sizes));
                offsets[section::DRAW_GROUP_TOTAL_OBJECT_COUNT] = place(&mut body, &u32_array(&sizes));
                offsets[section::DRAW_GROUP_MAX_DRAW_ORDER] = place(&mut body, &u32_array(&vec![1000; groups.len()]));
                offsets[section::DRAW_GROUP_MIN_DRAW_ORDER] = place(&mut body, &u32_array(&vec![0; groups.len()]));
                let kinds: Vec<u32> = objects.iter().map(|o| o.0).collect();
                let selves: Vec<u32> = objects.iter().map(|o| o.2).collect();
                offsets[section::DRAW_OBJECT_TYPE] = place(&mut body, &u32_array(&kinds));
                offsets[section::DRAW_OBJECT_SELF_INDEX] = place(&mut body, &u32_array(&selves));
            }
            let parts = self.parts.len();
            if !self.omit_part_parents {
                let parents = self.part_parents.clone().unwrap_or_else(|| vec![u32::MAX; parts]);
                offsets[section::PART_PARENTS] = place(&mut body, &u32_array(&parents));
            }
            if !self.omit_drawable_parts {
                let owners = self.drawable_parts.clone().unwrap_or_else(|| vec![u32::MAX; self.drawables.len()]);
                offsets[section::DRAWABLE_PART] = place(&mut body, &u32_array(&owners));
            }
            counts[count::PART_KEYFORMS] = (parts * per_element + part_deltas.len()) as u32;
            let part_begin: Vec<u32> = (0..parts).map(|i| (i * per_element) as u32).collect();
            offsets[section::PART_KEYFORM_BINDING] = place(&mut body, &u32_array(&vec![0; parts]));
            offsets[section::PART_KEYFORM_BEGIN] = place(&mut body, &u32_array(&part_begin));
            offsets[section::PART_KEYFORM_COUNT] = place(&mut body, &u32_array(&vec![per_element as u32; parts]));
            let mut part_orders = vec![500.0f32; parts * per_element];
            for (slot, v) in part_orders.iter_mut().zip(self.part_draw_orders.iter().flatten()) {
                *slot = *v;
            }
            part_orders.extend(part_deltas.iter().map(|d| d.draw_order));
            let part_orders: Vec<u8> = part_orders.iter().flat_map(|v| v.to_le_bytes()).collect();
            offsets[section::PART_DRAW_ORDER] = place(&mut body, &part_orders);
            offsets[section::DRAWABLE_KEYFORM_BINDING] = place(&mut body, &u32_array(&vec![0u32; d]));
            offsets[section::DRAWABLE_KEYFORM_BEGIN] = place(&mut body, &u32_array(&d_begin));
            offsets[section::DRAWABLE_KEYFORM_COUNT] = place(&mut body, &u32_array(&vec![per_element as u32; d]));

            if self.masked {
                // Drawable 0 masks every later one, so begin/count close: the
                // first contributes nothing, each of the rest one entry.
                let begin: Vec<u32> = (0..d).map(|i| i.saturating_sub(1) as u32).collect();
                let count: Vec<u32> = (0..d).map(|i| u32::from(i > 0)).collect();
                offsets[section::DRAWABLE_MASK_BEGIN] = place(&mut body, &u32_array(&begin));
                offsets[section::DRAWABLE_MASK_COUNT] = place(&mut body, &u32_array(&count));
                offsets[section::DRAWABLE_MASKS] = place(&mut body, &u32_array(&vec![0u32; d - 1]));
                counts[count::DRAWABLE_MASKS] = d as u32 - 1;
                // Multiply blending plus double sided, as a real model writes it.
                let mut flags = vec![6u8; d];
                flags.resize(d.max(1), 6);
                offsets[section::DRAWABLE_FLAGS] = place(&mut body, &flags);
            }

            // --- deformers ------------------------------------------------
            // A rotation deformer at the root with a warp hanging off it, and
            // the drawables hanging off the warp.
            let warps = 1usize;
            let rotations = 1usize;
            let (div_a, div_b) = self.warp_divisions;
            let grid_points = (div_a + 1) * (div_b + 1);

            offsets[section::WARP_KEYFORM_BINDING] = place(&mut body, &u32_array(&[0]));
            offsets[section::WARP_KEYFORM_BEGIN] = place(&mut body, &u32_array(&[0]));
            offsets[section::WARP_KEYFORM_COUNT] = place(&mut body, &u32_array(&[per_element as u32]));
            offsets[section::WARP_GRID_POINTS] = place(&mut body, &u32_array(&[grid_points]));
            offsets[section::WARP_DIVISIONS_A] = place(&mut body, &u32_array(&[div_a]));
            offsets[section::WARP_DIVISIONS_B] = place(&mut body, &u32_array(&[div_b]));

            offsets[section::ROTATION_KEYFORM_BINDING] = place(&mut body, &u32_array(&[0]));
            offsets[section::ROTATION_KEYFORM_BEGIN] = place(&mut body, &u32_array(&[0]));
            offsets[section::ROTATION_KEYFORM_COUNT] = place(&mut body, &u32_array(&[per_element as u32]));
            let mut rotation_opacity = vec![1.0f32; per_element];
            for (slot, v) in rotation_opacity.iter_mut().zip(self.rotation_opacities.iter().flatten()) {
                *slot = *v;
            }
            rotation_opacity.extend(rotation_deltas.iter().map(|d| d.opacity));
            offsets[section::ROTATION_KEYFORM_OPACITY] = place(&mut body, &f_array(&rotation_opacity));
            let mut warp_opacity = vec![1.0f32; warps * per_element];
            for (slot, v) in warp_opacity.iter_mut().zip(self.warp_opacities.iter().flatten()) {
                *slot = *v;
            }
            warp_opacity.extend(warp_deltas.iter().map(|d| d.opacity));
            if !self.omit_warp_opacity {
                offsets[section::WARP_KEYFORM_OPACITY] = place(&mut body, &f_array(&warp_opacity));
            }
            // A track of the rotation keyforms: the ordinary ones, then the
            // blend shapes'.
            let track = |own: Vec<f32>, delta: fn(&Delta) -> f32| -> Vec<u8> {
                let all: Vec<f32> = own.into_iter().chain(rotation_deltas.iter().map(delta)).collect();
                f_array(&all)
            };
            let angles = self.rotation_angles.clone().unwrap_or_else(|| vec![0.0; per_element]);
            offsets[section::ROTATION_KEYFORM_ANGLE] = place(&mut body, &track(angles, |d| d.angle));
            let x = track(vec![0.0; per_element], |d| d.origin.0);
            offsets[section::ROTATION_KEYFORM_ORIGIN_X] = place(&mut body, &x);
            let y = track(vec![0.0; per_element], |d| d.origin.1);
            offsets[section::ROTATION_KEYFORM_ORIGIN_Y] = place(&mut body, &y);
            let scale = track(vec![1.0; per_element], |d| d.scale);
            offsets[section::ROTATION_KEYFORM_SCALE] = place(&mut body, &scale);
            // One base angle per rotation deformer, which its keyforms are
            // measured from.
            offsets[section::ROTATION_BASE_ANGLE] = place(&mut body, &f_array(&[self.rotation_base_angle]));

            // Deformer 0 is the rotation at the root, deformer 1 the warp.
            offsets[section::DEFORMER_PARENT] = place(&mut body, &u32_array(&[u32::MAX, 0]));
            offsets[section::DEFORMER_TYPE] = place(&mut body, &u32_array(&[1, 0]));
            offsets[section::DEFORMER_INDEX_IN_TYPE] = place(&mut body, &u32_array(&[0, 0]));
            // Drawables hang off the warp, which is deformer 1.
            let parents = self.drawable_parents.clone().unwrap_or_else(|| vec![1u32; d]);
            offsets[section::DRAWABLE_PARENT_DEFORMERS] = place(&mut body, &u32_array(&parents));

            // --- the keyform pool ------------------------------------------
            let warp_stride = padded_points(grid_points) as usize * 2;
            let warp_keyforms = warps * per_element;
            let draw_keyforms = d * per_element;
            let warp_floats = warp_stride * warp_keyforms;
            let draw_floats: usize = verts.iter().map(|v| padded_points(*v as u32) as usize * 2 * per_element).sum();

            let mut warp_kf_offsets: Vec<u32> = (0..warp_keyforms).map(|k| (k * warp_stride) as u32).collect();
            let mut drawable_kf_offsets = Vec::new();

            let mut pool = vec![0.0f32; warp_floats + draw_floats];
            // The grid is a regular lattice spanning 10 across by 20 down that
            // doubles across the three keys, so a blend between them is visible
            // in the result. With the default 1x1 divisions it is the quad
            // (0,0)-(10,0)-(0,20)-(10,20).
            //
            // Stored row-major with `div_b + 1` points to a row, the
            // orientation established in the module docs.
            for k in 0..warp_keyforms {
                let scale = [0.5f32, 1.0, 2.0][k % 3];
                for pt in 0..grid_points as usize {
                    let column = (pt % (div_b as usize + 1)) as f32;
                    let row = (pt / (div_b as usize + 1)) as f32;
                    pool[k * warp_stride + pt * 2] = column * 10.0 / div_b as f32 * scale;
                    pool[k * warp_stride + pt * 2 + 1] = row * 20.0 / div_a as f32 * scale;
                }
            }
            // Drawable vertices sit in the warp's unit square. In the two-axis
            // fixture each keyform of a drawable is a different size, so a
            // test can name which one a pose selected -- which is the whole
            // point of that fixture.
            let mut at = warp_floats;
            for &count in &verts {
                let stride = padded_points(count as u32) as usize * 2;
                for k in 0..per_element {
                    drawable_kf_offsets.push(at as u32);
                    let reach = if self.two_axis { k as f32 + 1.0 } else { 1.0 };
                    let corners = [0.0, 0.0, reach, 0.0, 0.0, reach];
                    for v in 0..count {
                        let c = v.min(2);
                        pool[at + v * 2] = corners[c * 2];
                        pool[at + v * 2 + 1] = corners[c * 2 + 1];
                    }
                    at += stride;
                }
            }
            // Blend-shape keyforms follow: the warps', then the drawables'.
            for (kind, points, offsets_of) in
                [(0, vec![grid_points as usize], &mut warp_kf_offsets), (1, verts.clone(), &mut drawable_kf_offsets)]
            {
                for shape in of(kind) {
                    let count = points[kind_of(&shape.target).1 as usize];
                    for delta in &shape.deltas {
                        offsets_of.push(pool.len() as u32);
                        let start = pool.len();
                        pool.resize(start + padded_points(count as u32) as usize * 2, 0.0);
                        for v in 0..count {
                            pool[start + v * 2] = delta.shift.0;
                            pool[start + v * 2 + 1] = delta.shift.1;
                        }
                    }
                }
            }
            offsets[section::KEYFORM_POSITION_OFFSETS] = place(&mut body, &u32_array(&warp_kf_offsets));
            if self.version >= 4 {
                let section = section::DRAWABLE_KEYFORM_POSITION_OFFSETS;
                offsets[section] = place(&mut body, &u32_array(&drawable_kf_offsets));
            }
            let pool_bytes: Vec<u8> = pool.iter().flat_map(|v| v.to_le_bytes()).collect();
            offsets[section::KEYFORM_POSITIONS] = place(&mut body, &pool_bytes);

            if self.opacities.is_some() || self.draw_orders.is_some() || self.version >= 4 {
                let mut opacity = vec![1.0f32; d * per_element];
                for (slot, v) in opacity.iter_mut().zip(self.opacities.iter().flatten()) {
                    *slot = *v;
                }
                opacity.extend(drawable_deltas.iter().map(|d| d.opacity));
                let bytes: Vec<u8> = opacity.iter().flat_map(|v| v.to_le_bytes()).collect();
                offsets[section::DRAWABLE_KEYFORM_OPACITY] = place(&mut body, &bytes);
            }
            if !self.omit_draw_order_track {
                let mut order = vec![510.0f32; d * per_element];
                for (slot, v) in order.iter_mut().zip(self.draw_orders.iter().flatten()) {
                    *slot = *v;
                }
                order.extend(drawable_deltas.iter().map(|d| d.draw_order));
                let orders: Vec<u8> = order.iter().flat_map(|v| v.to_le_bytes()).collect();
                offsets[section::DRAWABLE_KEYFORM_DRAW_ORDER] = place(&mut body, &orders);
            }

            if self.glue {
                offsets[section::GLUE_IDS] = place(&mut body, &ids(&["Glue1"]));
                offsets[section::GLUE_KEYFORM_BINDING] = place(&mut body, &u32_array(&[0]));
                offsets[section::GLUE_KEYFORM_BEGIN] = place(&mut body, &u32_array(&[0]));
                offsets[section::GLUE_KEYFORM_COUNT] = place(&mut body, &u32_array(&[per_element as u32]));
                offsets[section::GLUE_MESH_A] = place(&mut body, &u32_array(&[0]));
                offsets[section::GLUE_MESH_B] = place(&mut body, &u32_array(&[1]));
                offsets[section::GLUE_PAIR_BEGIN] = place(&mut body, &u32_array(&[0]));
                // Two pairs, so four entries: A then B for each.
                offsets[section::GLUE_PAIR_COUNT] = place(&mut body, &u32_array(&[4]));
                offsets[section::GLUE_WEIGHTS] = place(&mut body, &f_array(&[0.25, 0.75, 0.5, 0.5]));
                let vertices: Vec<u8> = [1u16, 1, 2, 2].iter().flat_map(|v| v.to_le_bytes()).collect();
                offsets[section::GLUE_VERTICES] = place(&mut body, &vertices);
                let intensities: Vec<f32> =
                    self.glue_intensities.iter().copied().chain(glue_deltas.iter().map(|d| d.intensity)).collect();
                offsets[section::GLUE_INTENSITIES] = place(&mut body, &f_array(&intensities));
                counts[count::GLUE_PAIR_ENTRIES] = 4;
                counts[count::GLUE_KEYFORMS] = intensities.len() as u32;
            }

            // --- blend shape tables, keys and colours -----------------------
            let mut all_keys = all_keys;
            if self.version >= 4 {
                // Blend-parameter bindings, one per shape, grouped by parameter.
                let mut owned: Vec<usize> = (0..shapes.len()).collect();
                owned.sort_by_key(|i| shapes[*i].parameter);
                let mut binding_of = vec![0u32; shapes.len()];
                let (mut blend_begin, mut blend_count) =
                    (vec![0u32; self.parameters.len()], vec![0u32; self.parameters.len()]);
                let (mut key_begin, mut key_count) = (Vec::new(), Vec::new());
                for (binding, &shape) in owned.iter().enumerate() {
                    let s = &shapes[shape];
                    binding_of[shape] = binding as u32;
                    let p = s.parameter as usize;
                    if blend_count[p] == 0 {
                        blend_begin[p] = binding as u32;
                    }
                    blend_count[p] += 1;
                    key_begin.push(all_keys.len() as u32);
                    key_count.push(s.keys.len() as u32);
                    all_keys.extend(&s.keys);
                }
                offsets[section::PARAMETER_BLEND_BEGIN] = place(&mut body, &u32_array(&blend_begin));
                offsets[section::PARAMETER_BLEND_COUNT] = place(&mut body, &u32_array(&blend_count));
                offsets[section::BLEND_KEY_BEGIN] = place(&mut body, &u32_array(&key_begin));
                offsets[section::BLEND_KEY_COUNT] = place(&mut body, &u32_array(&key_count));
                counts[count::BLEND_PARAMETER_BINDINGS] = shapes.len() as u32;

                let mut next = [
                    per_element,
                    d * per_element,
                    parts * per_element,
                    per_element,
                    if self.glue { self.glue_intensities.len() } else { 0 },
                ];
                let (mut kf_begin, mut kf_count) = (Vec::new(), Vec::new());
                let (mut limit_begin, mut limit_count, mut refs) = (Vec::new(), Vec::new(), Vec::new());
                for s in &shapes {
                    let kind = kind_of(&s.target).0 as usize;
                    kf_begin.push(next[kind] as u32);
                    kf_count.push(s.deltas.len() as u32);
                    next[kind] += s.deltas.len();
                    limit_begin.push(refs.len() as u32);
                    limit_count.push(s.limits.len() as u32);
                    refs.extend(&s.limits);
                }
                offsets[section::BLEND_SHAPE_PARAMETER_BINDING] = place(&mut body, &u32_array(&binding_of));
                offsets[section::BLEND_SHAPE_KEYFORM_BEGIN] = place(&mut body, &u32_array(&kf_begin));
                offsets[section::BLEND_SHAPE_KEYFORM_COUNT] = place(&mut body, &u32_array(&kf_count));
                offsets[section::BLEND_SHAPE_LIMIT_BEGIN] = place(&mut body, &u32_array(&limit_begin));
                offsets[section::BLEND_SHAPE_LIMIT_COUNT] = place(&mut body, &u32_array(&limit_count));
                offsets[section::BLEND_LIMIT_REFS] = place(&mut body, &u32_array(&refs));
                counts[count::BLEND_SHAPE_BINDINGS] = shapes.len() as u32;
                counts[count::BLEND_LIMIT_REFS] = refs.len() as u32;

                let limit_parameters: Vec<u32> = self.limits.iter().map(|l| l.parameter).collect();
                let points: Vec<(f32, f32)> = self.limits.iter().flat_map(|l| l.points.clone()).collect();
                let sizes: Vec<u32> = self.limits.iter().map(|l| l.points.len() as u32).collect();
                let begins: Vec<u32> = sizes.iter().scan(0, |at, n| Some(std::mem::replace(at, *at + n))).collect();
                offsets[section::LIMIT_PARAMETER] = place(&mut body, &u32_array(&limit_parameters));
                offsets[section::LIMIT_POINT_BEGIN] = place(&mut body, &u32_array(&begins));
                offsets[section::LIMIT_POINT_COUNT] = place(&mut body, &u32_array(&sizes));
                let values: Vec<f32> = points.iter().map(|p| p.0).collect();
                let weights: Vec<f32> = points.iter().map(|p| p.1).collect();
                offsets[section::LIMIT_POINT_VALUES] = place(&mut body, &f_array(&values));
                offsets[section::LIMIT_POINT_WEIGHTS] = place(&mut body, &f_array(&weights));
                counts[count::LIMITS] = self.limits.len() as u32;
                counts[count::LIMIT_POINTS] = points.len() as u32;

                let targets = [
                    (0, count::BLEND_WARPS, section::BLEND_WARPS),
                    (1, count::BLEND_DRAWABLES, section::BLEND_DRAWABLES),
                    (2, count::BLEND_PARTS, section::BLEND_PARTS),
                    (3, count::BLEND_ROTATIONS, section::BLEND_ROTATIONS),
                    (4, count::BLEND_GLUES, section::BLEND_GLUES),
                ];
                for (kind, slot, first) in targets {
                    let (mut target, mut begin, mut size) = (Vec::new(), Vec::new(), Vec::new());
                    for (i, s) in shapes.iter().enumerate() {
                        let (k, t) = kind_of(&s.target);
                        if k != kind {
                            continue;
                        }
                        match size.last_mut() {
                            Some(n) if target.last() == Some(&t) => *n += 1,
                            _ => {
                                target.push(t);
                                begin.push(i as u32);
                                size.push(1);
                            }
                        }
                    }
                    if kind >= 2 && self.version < 5 {
                        assert!(target.is_empty(), "version 4 blends warps and drawables only");
                        continue;
                    }
                    counts[slot] = target.len() as u32;
                    offsets[first] = place(&mut body, &u32_array(&target));
                    offsets[first + 1] = place(&mut body, &u32_array(&begin));
                    offsets[first + 2] = place(&mut body, &u32_array(&size));
                }

                // The palette holds the ordinary keyforms' colours, kind after
                // kind, then in version 5 the blend shapes'.
                let own = [per_element, per_element, d * per_element];
                let blended = [&warp_deltas, &rotation_deltas, &drawable_deltas];
                let mut palette: Vec<KeyformColor> = Vec::new();
                let mut index: [Vec<u32>; 3] = Default::default();
                for kind in 0..3 {
                    for k in 0..own[kind] {
                        index[kind].push(palette.len() as u32);
                        palette.push(self.colors[kind].get(k).copied().unwrap_or(KeyformColor::NEUTRAL));
                    }
                }
                if self.version >= 5 {
                    for kind in 0..3 {
                        for delta in blended[kind] {
                            index[kind].push(palette.len() as u32);
                            palette.push(delta.color);
                        }
                    }
                    let firsts =
                        [section::WARP_COLOR_INDICES, section::ROTATION_COLOR_INDICES, section::DRAWABLE_COLOR_INDICES];
                    for (first, index) in firsts.into_iter().zip(&index) {
                        offsets[first] = place(&mut body, &u32_array(index));
                        offsets[first + 1] = place(&mut body, &u32_array(index));
                    }
                } else {
                    let draw_begin: Vec<u32> = (0..d).map(|i| index[2][i * per_element]).collect();
                    offsets[section::WARP_COLOR_BEGIN] = place(&mut body, &u32_array(&[index[0][0]]));
                    offsets[section::ROTATION_COLOR_BEGIN] = place(&mut body, &u32_array(&[index[1][0]]));
                    offsets[section::DRAWABLE_COLOR_BEGIN] = place(&mut body, &u32_array(&draw_begin));
                }
                for (first, pick) in [
                    (section::MULTIPLY_COLORS, (|c| c.multiply) as fn(&KeyformColor) -> Rgb),
                    (section::SCREEN_COLORS, |c| c.screen),
                ] {
                    let colors: Vec<Rgb> = palette.iter().map(pick).collect();
                    offsets[first] = place(&mut body, &f_array(&colors.iter().map(|c| c.r).collect::<Vec<_>>()));
                    offsets[first + 1] = place(&mut body, &f_array(&colors.iter().map(|c| c.g).collect::<Vec<_>>()));
                    offsets[first + 2] = place(&mut body, &f_array(&colors.iter().map(|c| c.b).collect::<Vec<_>>()));
                }
                counts[count::MULTIPLY_COLORS] = palette.len() as u32;
                counts[count::SCREEN_COLORS] = palette.len() as u32;
            }
            let key_bytes: Vec<u8> = all_keys.iter().flat_map(|v| v.to_le_bytes()).collect();
            offsets[section::PARAMETER_KEYS] = place(&mut body, &key_bytes);

            counts[count::DEFORMERS] = (warps + rotations) as u32;
            counts[count::WARP_DEFORMERS] = warps as u32;
            counts[count::ROTATION_DEFORMERS] = rotations as u32;
            counts[count::WARP_KEYFORMS] = (warp_keyforms + warp_deltas.len()) as u32;
            counts[count::ROTATION_KEYFORMS] = (rotations * per_element + rotation_deltas.len()) as u32;
            counts[count::DRAWABLE_KEYFORMS] = (draw_keyforms + drawable_deltas.len()) as u32;
            counts[count::KEYFORM_POSITION_FLOATS] = pool.len() as u32;
            counts[count::PARAMETER_BINDINGS] = param_bindings as u32;
            counts[count::PARAMETER_KEYS] = all_keys.len() as u32;
            counts[count::KEYFORM_BINDINGS] = 2;
            counts[count::PARAMETER_BINDING_REFS] = param_bindings as u32;
            counts[count::UV_FLOATS] = (verts.iter().sum::<usize>() * 2) as u32;
            counts[count::INDICES] = idxs.iter().sum::<usize>() as u32;

            let counts_bytes: Vec<u8> = counts.iter().flat_map(|v| v.to_le_bytes()).collect();
            body[counts_at..counts_at + counts_bytes.len()].copy_from_slice(&counts_bytes);

            let mut out = Vec::new();
            out.extend_from_slice(b"MOC3");
            out.push(self.version);
            out.push(0); // little-endian
            out.extend_from_slice(&[0u8; 58]);
            // The first entry marks where the table ends, so it must lead.
            offsets[0] = offsets[section::COUNTS];
            debug_assert_eq!(offsets[0] as usize, base);
            for value in &offsets {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&body);
            out
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::testing::{Delta, Shape};
    use super::*;
    use crate::CubismEval;

    #[test]
    fn part_parents_are_read_and_a_damaged_table_reads_as_none() {
        let moc = Moc3::parse(&Builder::new().part_parents(&[u32::MAX, 0]).build()).expect("fixture");
        assert_eq!(moc.part_parents, [None, Some(0)]);
        assert!(moc.notes.iter().all(|n| !n.contains("part parents")), "{:?}", moc.notes);

        for (bad, why) in [
            (Builder::new().part_parents(&[1, 0]), "its own ancestor"),
            (Builder::new().part_parents(&[0, u32::MAX]), "its own ancestor"),
            (Builder::new().part_parents(&[u32::MAX, 2]), "parent 2 of 2"),
            (Builder::new().without_part_parents(), "part parent"),
        ] {
            let moc = Moc3::parse(&bad.build()).expect("still loads");
            assert!(moc.part_parents.is_empty(), "{why}");
            assert!(moc.notes.iter().any(|n| n.starts_with(NO_PART_PARENTS) && n.contains(why)), "{:?}", moc.notes);
        }
    }

    #[test]
    fn drawable_parts_are_read_and_an_unusable_table_or_index_is_reported_once() {
        let owned = Builder::new().drawables(3).drawable_parts(&[1, u32::MAX, 0]).build();
        let moc = Moc3::parse(&owned).expect("fixture");
        assert_eq!(moc.drawables.iter().map(|d| d.part).collect::<Vec<_>>(), [Some(1), None, Some(0)]);
        assert!(moc.notes.is_empty(), "{:?}", moc.notes);

        let outside = Builder::new().drawables(3).drawable_parts(&[9, 2, 1]).build();
        let moc = Moc3::parse(&outside).expect("still loads");
        assert_eq!(moc.drawables.iter().map(|d| d.part).collect::<Vec<_>>(), [None, None, Some(1)]);
        assert_eq!(moc.notes.len(), 1, "{:?}", moc.notes);
        assert!(moc.notes[0].starts_with("2 drawable(s) name a part outside the 2"), "{:?}", moc.notes);

        // Absent, then a table that starts too near the end of the file.
        let absent = Builder::new().drawables(3).without_drawable_parts().build();
        let mut short = owned.clone();
        let at = (short.len() as u32 - 4).to_le_bytes();
        short[0x40 + 39 * 4..0x40 + 39 * 4 + 4].copy_from_slice(&at);
        for bytes in [absent, short] {
            let moc = Moc3::parse(&bytes).expect("still loads");
            assert!(moc.drawables.iter().all(|d| d.part.is_none()));
            assert_eq!(moc.notes.len(), 1, "{:?}", moc.notes);
            assert!(moc.notes[0].starts_with(NO_DRAWABLE_PARTS), "{:?}", moc.notes);
        }
    }

    // The fixture builder writes through these constants, so only a literal can
    // catch one of them moving.
    #[test]
    fn the_part_sections_are_where_the_format_puts_them() {
        assert_eq!((section::PART_PARENTS, section::DRAWABLE_PART), (9, 39));
    }

    #[test]
    fn warp_keyform_opacities_are_read_in_keyform_order() {
        // One warp over a two-key and a three-key axis: six keyforms, each a
        // different value so a wrong stride or offset cannot pass.
        let wanted = [1.0, 0.0, 0.5, 0.25, 0.75, 0.125];
        let bytes = Builder::new().two_axis().warp_opacities(&wanted).build();
        let moc = Moc3::parse(&bytes).expect("fixture");
        assert_eq!(moc.warp_keyform_opacities, wanted);
        assert_eq!(moc.warp_keyform_opacities.len(), moc.keyforms.warp_offsets.len());
    }

    #[test]
    fn a_layout_without_the_warp_opacity_section_reads_an_empty_track_and_says_so() {
        let bytes = Builder::new().without_warp_opacity().build();
        let moc = Moc3::parse(&bytes).expect("a model without the section still loads");
        assert!(moc.warp_keyform_opacities.is_empty());
        assert_eq!(moc.notes.len(), 1, "{:?}", moc.notes);
        assert!(moc.notes[0].contains("warp opacity"), "{:?}", moc.notes);
        let complete = Moc3::parse(&Builder::new().build()).expect("fixture");
        assert!(complete.notes.is_empty(), "{:?}", complete.notes);
    }

    #[test]
    fn a_warp_flag_of_zero_and_a_version_1_file_split_their_cells() {
        let split = |b: Builder| {
            let moc = Moc3::parse(&b.build()).expect("fixture");
            (moc.warp_deformers[0].split_cells, moc.notes.clone())
        };
        assert_eq!(split(Builder::new()), (false, vec![]));
        assert_eq!(split(Builder::new().warp_flag(Some(0))), (true, vec![]));
        assert_eq!(split(Builder::new().version(1)), (true, vec![]));
        for (flag, why) in [(None, "no warp conversion flags"), (Some(2), "flag is 2")] {
            let (split, notes) = split(Builder::new().warp_flag(flag));
            assert!(!split);
            assert!(notes.len() == 1 && notes[0].contains(why), "{flag:?}: {notes:?}");
        }
    }

    #[test]
    fn a_warp_flag_section_that_runs_past_the_file_is_an_error() {
        let mut bad = Builder::new().build();
        let slot = 0x40 + section::WARP_BILINEAR * 4;
        let at = bad.len() as u32;
        bad[slot..slot + 4].copy_from_slice(&at.to_le_bytes());
        let err = Moc3::parse(&bad).expect_err("no room for the flag");
        assert!(err.to_string().contains("wanted four bytes"), "{err}");
    }

    #[test]
    fn parameter_repeat_flags_are_read_in_parameter_order() {
        let moc = Moc3::parse(&Builder::new().repeating(&[1]).build()).expect("fixture");
        assert_eq!(moc.parameter_repeats, Some(vec![false, true]));
        let moc = Moc3::parse(&Builder::new().repeating(&[0]).build()).expect("fixture");
        assert_eq!(moc.parameter_repeats, Some(vec![true, false]));
        let plain = Moc3::parse(&Builder::new().build()).expect("fixture");
        assert_eq!(plain.parameter_repeats, Some(vec![false, false]));
        assert!(plain.notes.is_empty(), "{:?}", plain.notes);
    }

    #[test]
    fn a_repeat_flag_other_than_zero_or_one_is_refused() {
        let err = Moc3::parse(&Builder::new().repeating(&[1]).repeat_flag_value(2).build())
            .expect_err("a flag of 2 is not a flag");
        assert!(err.to_string().contains("repeat flag is 2"), "{err}");
    }

    #[test]
    fn a_layout_without_the_repeat_section_reads_no_flags_and_says_so() {
        let moc = Moc3::parse(&Builder::new().without_repeat_flags().build()).expect("still loads");
        assert_eq!(moc.parameter_repeats, None);
        assert_eq!(moc.notes.len(), 1, "{:?}", moc.notes);
        assert!(moc.notes[0].contains("repeat flags") && moc.notes[0].contains("inferred"), "{:?}", moc.notes);
    }

    #[test]
    fn a_repeat_section_that_runs_past_the_file_is_an_error() {
        // Four zero bytes at the end of the file, with section 54 pointing at
        // them: the first flag (0) reads fine and the second runs past the end,
        // so it is the bounds check that refuses it, not the 0-or-1 check.
        let mut bad = Builder::new().build();
        bad.extend_from_slice(&[0u8; 4]);
        let slot = 0x40 + section::PARAMETER_REPEATS * 4;
        let at = (bad.len() - 4) as u32;
        bad[slot..slot + 4].copy_from_slice(&at.to_le_bytes());
        let err = Moc3::parse(&bad).expect_err("two flags cannot fit in four bytes");
        assert!(err.to_string().contains("wanted four bytes"), "{err}");
    }

    #[test]
    fn a_warp_opacity_section_that_runs_past_the_data_is_an_error() {
        let bytes = Builder::new().build();
        let moc = Moc3::parse(&bytes).expect("fixture");
        let mut bad = bytes.clone();
        // Point section 59 at the last four bytes: three floats cannot fit.
        let slot = 0x40 + section::WARP_KEYFORM_OPACITY * 4;
        bad[slot..slot + 4].copy_from_slice(&((bytes.len() - 4) as u32).to_le_bytes());
        let err = Moc3::parse(&bad).expect_err("a section past the end must not read as empty");
        assert!(!err.to_string().is_empty());
        assert!(moc.notes.is_empty());
    }

    #[test]
    fn a_missing_rotation_origin_is_replaced_only_where_nothing_is_drawn() {
        // The fixture's rotation has keyforms 0 to 2; its blend shape's follow.
        let parse = |opacities: &[f32], places: &[(usize, usize)]| {
            let shape = Shape {
                target: BlendTarget::Rotation(0),
                parameter: 2,
                keys: vec![0.0, 1.0],
                deltas: vec![Delta::default(); 2],
                limits: Vec::new(),
            };
            let blended = Builder::new().version(5).parameter("ParamBlend", 0.0, 1.0, 0.0).blend(shape);
            let mut bytes = blended.rotation_opacities(opacities).build();
            patch_u32(&mut bytes, section::ROTATION_KEYFORM_ORIGIN_X, 0, 7.0f32.to_bits());
            for (section, keyform) in places {
                patch_u32(&mut bytes, *section, *keyform, f32::NAN.to_bits());
            }
            Moc3::parse(&bytes)
        };
        const X: usize = section::ROTATION_KEYFORM_ORIGIN_X;
        const Y: usize = section::ROTATION_KEYFORM_ORIGIN_Y;
        let moc = parse(&[1.0, 0.0, 0.0], &[(X, 1), (Y, 2)]).expect("a transparent keyform needs no origin");
        assert_eq!([1, 2].map(|k| moc.rotation_keyforms[k].origin), [(7.0, 0.0); 2]);
        let notes: Vec<_> = moc.notes.iter().filter(|n| n.contains("no usable origin")).collect();
        assert_eq!(notes.len(), 1, "one note for both: {notes:?}");
        assert!(notes[0].starts_with("2 "), "{notes:?}");

        let clear = [0.0; 3];
        for (opacities, places, why) in [
            (&[1.0, 0.5, 1.0], &[(X, 1)][..], "a visible keyform"),
            (&clear, &[(X, 0), (X, 1), (Y, 2)], "no keyform to take one from"),
            (&clear, &[(X, 3)], "a blend shape's keyform, transparent or not"),
        ] {
            let err = parse(opacities, places).expect_err(why);
            assert!(err.to_string().contains("non-finite"), "{why}: {err}");
        }
    }

    #[test]
    fn only_a_non_finite_deformer_opacity_is_refused() {
        // Real files hold values such as 1.0000001 and -0.0625.
        let strays = Builder::new().warp_opacities(&[1.0, 1.5, 0.0]).rotation_opacities(&[1.0, -0.5, 0.0]).build();
        let moc = Moc3::parse(&strays).expect("a value outside [0, 1] is not damage");
        assert_eq!(moc.warp_keyform_opacities, [1.0, 1.5, 0.0]);
        assert_eq!(moc.rotation_keyforms[1].opacity, -0.5);
        for (builder, what) in [
            (Builder::new().warp_opacities(&[1.0, f32::NAN, 0.0]), "warp keyform opacity"),
            (Builder::new().rotation_opacities(&[1.0, f32::INFINITY, 0.0]), "rotation keyform"),
        ] {
            let err = Moc3::parse(&builder.build()).expect_err(what);
            assert!(err.to_string().contains(what), "{what}: {err}");
        }
    }

    #[test]
    fn posing_turns_the_file_s_downward_y_into_the_upward_y_used_downstream() {
        // A drawable with no parent deformer is posed from its keyforms alone,
        // so the only thing between the stored numbers and the result is the
        // coordinate conversion -- which makes the sign readable directly.
        let bytes = Builder::new().drawable_parents(&[u32::MAX]).build();
        let moc = Moc3::parse(&bytes).expect("fixture");
        let d = &moc.drawables[0];
        let count = d.uvs.len();

        // The premise: every stored y in this fixture's keyforms is non-negative.
        // A blend of them is a weighted average, so it stays non-negative too.
        let mut stored_max: f32 = 0.0;
        for k in 0..d.keyform_count as usize {
            let points = moc.keyforms.drawable(d.keyform_begin as usize + k, count).expect("keyform");
            for y in points.iter().skip(1).step_by(2) {
                assert!(*y >= 0.0, "the premise of this test is that stored y is non-negative, found {y}");
                stored_max = stored_max.max(*y);
            }
        }
        assert!(stored_max > 0.0, "a fixture with every y at zero could not show a sign change");

        let pose = moc.pose(&[]);
        let posed = &pose.drawables[0];
        assert!(posed.iter().all(|(_, y)| *y <= 0.0), "posed y should come out negated: {posed:?}");
        assert!(posed.iter().any(|(_, y)| *y < 0.0), "at least one point has to have moved off the axis");
    }

    #[test]
    fn a_drawable_may_hang_off_the_model_root_rather_than_a_deformer() {
        // `0xFFFFFFFF` is the format's "none", the same sentinel a deformer's
        // own parent uses. Read as an index it is four billion, so getting
        // this wrong rejects the whole model rather than misplacing one mesh --
        // which is how it was found: two of the six real models available
        // would not load at all.
        let bytes = Builder::new().drawables(2).drawable_parents(&[u32::MAX, 1]).build();
        let moc = Moc3::parse(&bytes).expect("a root-parented drawable is valid");
        assert_eq!(moc.drawables[0].parent_deformer, None);
        assert_eq!(moc.drawables[1].parent_deformer, Some(1));

        // A parent that is neither the sentinel nor a real deformer is still
        // an error, so the sentinel is not being used to wave through nonsense.
        let bad = Builder::new().drawables(2).drawable_parents(&[9999, 1]).build();
        assert!(Moc3::parse(&bad).is_err(), "an out-of-range parent must still be rejected");
    }

    #[test]
    fn flags_choose_the_blend_mode() {
        let mut d = Drawable {
            id: String::new(),
            parent_deformer: Some(0),
            uvs: Vec::new(),
            indices: Vec::new(),
            keyform_begin: 0,
            keyform_count: 0,
            keyform_binding: 0,
            masks: Vec::new(),
            flags: 0,
            part: None,
            texture: 0,
        };
        assert_eq!(d.blend_mode(), a2d_core::BlendMode::Normal);
        d.flags = 0b100; // double sided only
        assert_eq!(d.blend_mode(), a2d_core::BlendMode::Normal);
        d.flags = 0b110; // double sided and multiply, as real models write it
        assert_eq!(d.blend_mode(), a2d_core::BlendMode::Multiply);
        d.flags = 0b101;
        assert_eq!(d.blend_mode(), a2d_core::BlendMode::Additive);
    }

    #[test]
    fn a_model_without_the_mask_tables_reads_as_unmasked() {
        let moc = Moc3::parse(&Builder::new().build()).expect("should parse");
        assert!(moc.drawables.iter().all(|d| d.masks.is_empty() && d.flags == 0));
    }

    #[test]
    fn the_mask_tables_resolve_to_drawable_indices() {
        let moc = Moc3::parse(&Builder::new().masked().build()).expect("should parse");
        assert_eq!(moc.drawables.len(), 2);
        assert!(moc.drawables[0].masks.is_empty(), "the mask itself is not masked");
        assert_eq!(moc.drawables[1].masks, [0], "the second drawable clips to the first");
        assert_eq!(moc.drawables[1].blend_mode(), a2d_core::BlendMode::Multiply);
    }

    #[test]
    fn a_mask_that_is_not_in_the_file_is_left_out_and_the_others_still_clip() {
        // Drawables 1 to 3 each have one mask, drawable 0. Drawable 1 gets both
        // first entries, one missing; drawable 2 keeps none but a missing one.
        let mut bytes = Builder::new().masked().drawables(4).build();
        for (i, begin, count) in [(1, 0, 2), (2, 2, 1), (3, 3, 0)] {
            patch_u32(&mut bytes, section::DRAWABLE_MASK_BEGIN, i, begin);
            patch_u32(&mut bytes, section::DRAWABLE_MASK_COUNT, i, count);
        }
        patch_u32(&mut bytes, section::DRAWABLE_MASKS, 0, u32::MAX);
        patch_u32(&mut bytes, section::DRAWABLE_MASKS, 2, u32::MAX);
        let moc = Moc3::parse(&bytes).expect("should parse");
        let masks: Vec<_> = moc.drawables.iter().map(|d| d.masks.as_slice()).collect();
        assert_eq!(masks, [&[][..], &[0], &[], &[]]);
        assert!(moc.notes.iter().any(|n| n.contains("point at no mesh are ignored (2)")), "{:?}", moc.notes);
        assert!(!moc.notes.iter().any(|n| n.contains("cannot be read")), "{:?}", moc.notes);
    }

    #[test]
    fn a_mask_index_past_the_drawables_is_still_not_believed() {
        let mut bytes = Builder::new().masked().drawables(3).build();
        patch_u32(&mut bytes, section::DRAWABLE_MASKS, 0, 3);
        let moc = Moc3::parse(&bytes).expect("should parse");
        assert!(moc.drawables.iter().all(|d| d.masks.is_empty()));
        assert!(moc.notes.iter().any(|n| n.contains("cannot be read")), "{:?}", moc.notes);
    }

    #[test]
    fn mask_ranges_that_close_only_by_overflowing_are_reported_and_not_believed() {
        // The second range runs from 2 past 32 bits to the third's 0. The other
        // two would each take the whole list.
        let mut bytes = Builder::new().masked().drawables(3).build();
        for (i, (begin, count)) in [(0, 2), (2, u32::MAX - 1), (0, 2)].into_iter().enumerate() {
            patch_u32(&mut bytes, section::DRAWABLE_MASK_BEGIN, i, begin);
            patch_u32(&mut bytes, section::DRAWABLE_MASK_COUNT, i, count);
        }
        let moc = Moc3::parse(&bytes).expect("should parse");
        assert!(moc.drawables.iter().all(|d| d.masks.is_empty()));
        assert!(moc.notes.iter().any(|n| n.contains("clipping masks")), "{:?}", moc.notes);
    }

    #[test]
    fn clipping_masks_far_larger_than_the_file_are_refused() {
        // The second drawable names the first one's mesh, six vertices and
        // indices, over and over.
        let mut bytes = Builder::new().masked().build();
        let times = (a2d_core::ir::cubism::MAX_MASK_GEOMETRY / 6 + 1) as u32;
        patch_u32(&mut bytes, section::DRAWABLE_MASK_COUNT, 1, times);
        patch_u32(&mut bytes, section::COUNTS, count::DRAWABLE_MASKS, times);
        let at = bytes.len() as u32;
        bytes.resize(bytes.len() + times as usize * 4, 0);
        bytes[0x40 + section::DRAWABLE_MASKS * 4..][..4].copy_from_slice(&at.to_le_bytes());
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("the clipping masks hold"), "{err}");
    }

    /// Parses a three-drawable model with the given group shape.
    fn with_shape(objects: &[(u32, u32, u32)], groups: &[(u32, u32)]) -> Moc3 {
        Moc3::parse(&Builder::new().drawables(3).group_shape(objects, groups).build()).expect("fixture")
    }

    const NONE: u32 = u32::MAX;

    #[test]
    fn the_simple_draw_order_group_decodes_without_a_note() {
        // One group, every object an art mesh, no self index, each drawable
        // once: the list is read as it stands.
        let moc = with_shape(&[(0, 2, NONE), (0, 0, NONE), (0, 1, NONE)], &[(0, 3)]);
        assert_eq!(moc.draw_order, [2, 0, 1]);
        assert!(moc.notes.is_empty(), "{:?}", moc.notes);
        // The builder's own default shape is the same thing.
        let default = Moc3::parse(&Builder::new().drawables(3).build()).expect("fixture");
        assert_eq!(default.draw_order, [1, 2, 0]);
        assert!(default.notes.is_empty(), "{:?}", default.notes);
    }

    #[test]
    fn an_unsupported_group_shape_is_reported_and_falls_back_to_the_drawable_objects() {
        type Case = (&'static str, Vec<(u32, u32, u32)>, Vec<(u32, u32)>, [u32; 3], &'static str);
        let cases: [Case; 6] = [
            // A part object is dropped; the drawables keep list order.
            (
                "part",
                vec![(0, 2, NONE), (1, 0, NONE), (0, 0, NONE), (0, 1, NONE)],
                vec![(0, 4)],
                [2, 0, 1],
                "opens no group",
            ),
            // A self index means the object opens a nested group.
            ("self", vec![(0, 1, NONE), (0, 0, 0), (0, 2, NONE)], vec![(0, 3)], [1, 0, 2], "self index"),
            // Two groups: the objects are still read in list order.
            (
                "two groups",
                vec![(0, 2, NONE), (0, 1, NONE), (0, 0, NONE)],
                vec![(0, 2), (2, 1)],
                [2, 1, 0],
                "not reached from the root",
            ),
            // A repeat keeps its first place; the one left out goes last.
            ("duplicate", vec![(0, 1, NONE), (0, 1, NONE), (0, 0, NONE)], vec![(0, 3)], [1, 0, 2], "more than once"),
            // An index past the drawables is ignored; the missing one is appended.
            (
                "out of range",
                vec![(0, 2, NONE), (0, 7, NONE), (0, 0, NONE)],
                vec![(0, 3)],
                [2, 0, 1],
                "names drawable 7",
            ),
            // Fewer objects than drawables.
            ("short", vec![(0, 2, NONE)], vec![(0, 1)], [2, 0, 1], "in no group"),
        ];
        for (name, objects, groups, expected, text) in cases {
            let moc = with_shape(&objects, &groups);
            assert_eq!(moc.draw_order, expected, "{name}");
            assert_eq!(moc.notes.len(), 1, "{name}: {:?}", moc.notes);
            assert!(moc.notes[0].contains("draw-order groups"), "{name}: {:?}", moc.notes);
            assert!(moc.notes[0].contains(text), "{name}: {:?}", moc.notes);
            // Whatever the shape, every drawable is named exactly once.
            let mut sorted = moc.draw_order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, [0, 1, 2], "{name}");
        }
    }

    #[test]
    fn a_group_that_does_not_span_its_objects_is_reported() {
        let moc = with_shape(&[(0, 0, NONE), (0, 1, NONE), (0, 2, NONE)], &[(1, 2)]);
        assert_eq!(moc.draw_order, [0, 1, 2]);
        assert_eq!(moc.notes.len(), 1, "{:?}", moc.notes);
        assert!(moc.notes[0].contains("hold 2 objects"), "{:?}", moc.notes);
    }

    #[test]
    fn a_group_tree_that_fails_the_check_falls_back_and_says_why() {
        // Part objects are (1, part, group opened); groups are (begin, count).
        type Case = (&'static str, Vec<(u32, u32, u32)>, Vec<(u32, u32)>, &'static str);
        let art = |i: u32| (0, i, NONE);
        let cases: [Case; 10] = [
            (
                "cycle cut off from the root",
                vec![art(0), art(1), art(2), (1, 0, 2), (1, 1, 1)],
                vec![(0, 3), (3, 1), (4, 1)],
                "not reached from the root",
            ),
            ("root nested", vec![art(0), art(1), art(2), (1, 0, 0)], vec![(0, 4)], "opens the root"),
            ("group twice", vec![(1, 0, 1), (1, 1, 1), art(0), art(1), art(2)], vec![(0, 4), (4, 1)], "more than once"),
            ("duplicate", vec![(1, 0, 1), art(0), art(1), art(1)], vec![(0, 3), (3, 1)], "listed more than once"),
            ("missing", vec![(1, 0, 1), art(0), art(1)], vec![(0, 2), (2, 1)], "drawable 2 is in no group"),
            ("drawable", vec![(1, 0, 1), art(0), art(1), art(7)], vec![(0, 3), (3, 1)], "names drawable 7"),
            ("group", vec![(1, 0, 9), art(0), art(1), art(2)], vec![(0, 3), (3, 1)], "names group 9"),
            ("part", vec![(1, 5, 1), art(0), art(1), art(2)], vec![(0, 3), (3, 1)], "names part 5"),
            ("range", vec![(1, 0, 1), art(0), art(1), art(2)], vec![(0, 3), (9, 1)], "spans past"),
            ("nothing", vec![], vec![], "there are no groups"),
        ];
        for (name, objects, groups, text) in cases {
            let moc = with_shape(&objects, &groups);
            assert!(moc.draw_groups.is_empty(), "{name}");
            assert_eq!(moc.notes.len(), 1, "{name}: {:?}", moc.notes);
            assert!(moc.notes[0].contains("draw-order groups"), "{name}: {:?}", moc.notes);
            assert!(moc.notes[0].contains(text), "{name}: {:?}", moc.notes);
            let mut sorted = moc.draw_order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, [0, 1, 2], "{name}");
        }
    }

    #[test]
    fn broken_part_keyform_tables_fall_back_and_say_why() {
        let grouped = || {
            Builder::new().drawables(2).group_shape(&[(1, 0, 1), (0, 0, NONE), (0, 1, NONE)], &[(0, 2), (2, 1)]).build()
        };
        let good = Moc3::parse(&grouped()).expect("fixture");
        assert!(good.notes.is_empty(), "{:?}", good.notes);
        assert_eq!(good.draw_groups.len(), 2);
        assert_eq!(
            good.draw_groups[0].objects[0],
            DrawOrderObject::Group { group: 1, binding: 0, draw_orders: vec![500.0; 3] }
        );

        type Damage = fn(&mut [u8]);
        let cases: [(&str, Damage, &str); 4] = [
            ("absent section", |b| b[0x40 + section::PART_DRAW_ORDER * 4..][..4].copy_from_slice(&[0; 4]), "absent"),
            ("too many", |b| patch_u32(b, section::PART_KEYFORM_COUNT, 0, u32::MAX), "reach past"),
            ("wrong grid", |b| patch_u32(b, section::PART_KEYFORM_COUNT, 0, 2), "imply 3"),
            ("not finite", |b| patch_u32(b, section::PART_DRAW_ORDER, 1, f32::NAN.to_bits()), "not finite"),
        ];
        for (name, damage, text) in cases {
            let mut bytes = grouped();
            damage(&mut bytes);
            let moc = Moc3::parse(&bytes).expect("a bad part table is not fatal");
            assert!(moc.draw_groups.is_empty(), "{name}");
            assert!(moc.notes.iter().any(|n| n.contains(text)), "{name}: {:?}", moc.notes);
        }
    }

    #[test]
    fn each_part_is_read_and_posed_from_its_own_keyforms_and_binding() {
        let mut bytes = Builder::new()
            .drawables(3)
            .group_shape(&[(1, 0, 1), (0, 0, NONE), (1, 1, 2), (0, 1, NONE), (0, 2, NONE)], &[(0, 3), (3, 1), (4, 1)])
            .draw_orders(&[500.0; 9])
            .part_draw_orders(&[400.0, 500.0, 700.0, 650.0])
            .build();
        // Part 1 has one keyform, on the binding with no axes.
        patch_u32(&mut bytes, section::PART_KEYFORM_BINDING, 1, 1);
        patch_u32(&mut bytes, section::PART_KEYFORM_COUNT, 1, 1);
        let moc = Moc3::parse(&bytes).expect("fixture");
        assert!(moc.notes.is_empty(), "{:?}", moc.notes);
        let part = |at: usize| moc.draw_groups[0].objects[at].clone();
        assert_eq!(part(0), DrawOrderObject::Group { group: 1, binding: 0, draw_orders: vec![400.0, 500.0, 700.0] });
        assert_eq!(part(2), DrawOrderObject::Group { group: 2, binding: 1, draw_orders: vec![650.0] });

        // Halfway between the keys 0 and 30: 600, not either neighbour.
        let pose = moc.pose(&[15.0]);
        assert_eq!(pose.group_draw_orders[1..], [600.0, 650.0]);
        assert_eq!(crate::emit::paint_order(&moc, &pose), [0, 1, 2]);
    }

    #[test]
    fn parts_may_share_keyforms_only_within_the_declared_total() {
        let grouped = |total: u32| {
            let mut bytes = Builder::new()
                .drawables(2)
                .group_shape(&[(1, 0, 1), (1, 1, 2), (0, 0, NONE), (0, 1, NONE)], &[(0, 2), (2, 1), (3, 1)])
                .build();
            patch_u32(&mut bytes, section::PART_KEYFORM_BEGIN, 1, 0);
            patch_u32(&mut bytes, section::COUNTS, count::PART_KEYFORMS, total);
            Moc3::parse(&bytes).expect("a bad part table is not fatal")
        };
        let shared = grouped(6);
        assert!(shared.notes.is_empty(), "{:?}", shared.notes);
        assert_eq!(shared.draw_groups.len(), 3);
        for (total, text) in [(3, "parts share keyforms"), (u32::MAX, "more than the file could hold")] {
            let moc = grouped(total);
            assert!(moc.draw_groups.is_empty(), "{total}");
            assert!(moc.notes.iter().any(|n| n.contains(text)), "{total}: {:?}", moc.notes);
        }
    }

    #[test]
    fn a_layout_without_the_group_sections_reads_the_flat_list_and_says_so() {
        let moc = Moc3::parse(&Builder::new().drawables(3).without_groups().build()).expect("fixture");
        assert_eq!(moc.draw_order, [1, 2, 0]);
        assert_eq!(moc.notes.len(), 1, "{:?}", moc.notes);
        assert!(moc.notes[0].contains("no draw-order group sections"), "{:?}", moc.notes);
    }

    #[test]
    fn a_draw_order_object_count_the_file_cannot_hold_is_refused() {
        let mut bytes = Builder::new().drawables(3).build();
        patch_u32(&mut bytes, section::COUNTS, count::DRAW_OBJECTS, u32::MAX);
        let err = Moc3::parse(&bytes).expect_err("an absurd count must not allocate");
        assert!(err.to_string().contains("draw-order object"), "{err}");
    }

    #[test]
    fn a_draw_order_section_that_runs_past_the_file_is_refused() {
        let bytes = Builder::new().drawables(3).build();
        let mut bad = bytes.clone();
        // Point the object list at the last two bytes: three words cannot fit.
        let slot = 0x40 + section::DRAW_OBJECT_INDEX * 4;
        bad[slot..slot + 4].copy_from_slice(&((bytes.len() - 2) as u32).to_le_bytes());
        assert!(Moc3::parse(&bad).is_err());
    }

    #[test]
    fn an_absent_draw_order_track_is_noted() {
        let moc = Moc3::parse(&Builder::new().without_draw_order_track().build()).expect("still loads");
        assert!(moc.drawable_keyform_draw_orders.is_empty());
        assert_eq!(moc.notes.len(), 1, "{:?}", moc.notes);
        assert!(moc.notes[0].contains("no drawable draw-order track"), "{:?}", moc.notes);
        let complete = Moc3::parse(&Builder::new().build()).expect("fixture");
        assert_eq!(complete.drawable_keyform_draw_orders.len(), 3);
        assert!(complete.notes.is_empty(), "{:?}", complete.notes);
    }

    #[test]
    fn a_truncated_draw_order_track_is_an_error() {
        let bytes = Builder::new().build();
        let mut bad = bytes.clone();
        // Point section 69 at the last four bytes: three floats cannot fit.
        let slot = 0x40 + section::DRAWABLE_KEYFORM_DRAW_ORDER * 4;
        bad[slot..slot + 4].copy_from_slice(&((bytes.len() - 4) as u32).to_le_bytes());
        let err = Moc3::parse(&bad).expect_err("a track past the data must not read as empty");
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn a_non_finite_draw_order_is_refused() {
        let err = Moc3::parse(&Builder::new().draw_orders(&[500.0, f32::NAN, 500.0]).build())
            .expect_err("a NaN draw order must be refused");
        assert!(err.to_string().contains("not finite"), "{err}");
    }

    #[test]
    fn some_but_not_all_group_sections_is_corrupt() {
        for index in [
            section::DRAW_GROUP_OBJECT_BEGIN,
            section::DRAW_GROUP_OBJECT_COUNT,
            section::DRAW_OBJECT_TYPE,
            section::DRAW_OBJECT_SELF_INDEX,
        ] {
            let mut bytes = Builder::new().drawables(3).build();
            let slot = 0x40 + index * 4;
            bytes[slot..slot + 4].copy_from_slice(&0u32.to_le_bytes());
            let err = Moc3::parse(&bytes).expect_err("a partial layout must not be guessed at");
            assert!(err.to_string().contains("draw-order group sections"), "section {index}: {err}");
        }
        // None at all is the legacy flat list, covered above.
        assert!(Moc3::parse(&Builder::new().drawables(3).without_groups().build()).is_ok());
    }

    /// Overwrites one u32 of a built file: entry `at` of section `index`.
    fn patch_u32(bytes: &mut [u8], index: usize, at: usize, value: u32) {
        let table = 0x40 + index * 4;
        let base = u32::from_le_bytes(bytes[table..table + 4].try_into().unwrap()) as usize;
        bytes[base + at * 4..base + at * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn a_model_without_glue_reads_with_none() {
        let moc = Moc3::parse(&Builder::new().build()).expect("should parse");
        assert!(moc.glue_ids.is_empty() && moc.glues.is_empty() && moc.glue_intensities.is_empty());
    }

    #[test]
    fn glue_reads_its_meshes_pairs_weights_and_intensities() {
        let moc = Moc3::parse(&Builder::new().glued(&[1.0, 0.5, 0.25]).build()).expect("should parse");
        assert_eq!(moc.counts.glues, 1);
        assert_eq!(moc.glue_ids, ["Glue1"]);
        assert_eq!(moc.glues.len(), 1);
        let g = &moc.glues[0];
        assert_eq!((g.mesh_a, g.mesh_b), (0, 1));
        assert_eq!((g.keyform_binding, g.keyform_begin, g.keyform_count), (0, 0, 3));
        assert_eq!(
            g.pairs,
            [
                GluePair { vertex_a: 1, vertex_b: 1, weight_a: 0.25, weight_b: 0.75 },
                GluePair { vertex_a: 2, vertex_b: 2, weight_a: 0.5, weight_b: 0.5 },
            ]
        );
        assert_eq!(moc.glue_intensities, [1.0, 0.5, 0.25]);
    }

    #[test]
    fn an_odd_number_of_pair_entries_is_refused() {
        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::GLUE_PAIR_COUNT, 0, 3);
        patch_u32(&mut bytes, section::COUNTS, count::GLUE_PAIR_ENTRIES, 3);
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("whole pairs"), "{err}");
    }

    #[test]
    fn a_glue_vertex_outside_its_mesh_is_refused() {
        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        // The vertex table is u16s; point the first entry past the 3-vertex mesh.
        let table = 0x40 + section::GLUE_VERTICES * 4;
        let base = u32::from_le_bytes(bytes[table..table + 4].try_into().unwrap()) as usize;
        bytes[base..base + 2].copy_from_slice(&3u16.to_le_bytes());
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("names vertices"), "{err}");
    }

    #[test]
    fn pair_lists_that_do_not_close_on_the_declared_total_are_refused() {
        // The total is wrong: the one glue's four entries no longer account for it.
        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::COUNTS, count::GLUE_PAIR_ENTRIES, 6);
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("pair entries"), "{err}");

        // The start is wrong: the list does not begin where the last ended.
        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::GLUE_PAIR_BEGIN, 0, 2);
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("pair entries from"), "{err}");
    }

    #[test]
    fn glue_keyforms_that_contradict_their_binding_or_total_are_refused() {
        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::COUNTS, count::GLUE_KEYFORMS, 5);
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("keyforms"), "{err}");

        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::GLUE_KEYFORM_COUNT, 0, 2);
        patch_u32(&mut bytes, section::COUNTS, count::GLUE_KEYFORMS, 2);
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("its parameters imply"), "{err}");
    }

    #[test]
    fn a_glue_naming_a_missing_mesh_or_binding_is_refused() {
        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::GLUE_MESH_B, 0, 9);
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("mesh B"), "{err}");

        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::GLUE_KEYFORM_BINDING, 0, 9);
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("keyform binding"), "{err}");
    }

    #[test]
    fn a_non_finite_glue_weight_or_intensity_is_refused() {
        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::GLUE_WEIGHTS, 1, f32::NAN.to_bits());
        assert!(Moc3::parse(&bytes).unwrap_err().to_string().contains("weight"));

        let mut bytes = Builder::new().glued(&[1.0; 3]).build();
        patch_u32(&mut bytes, section::GLUE_INTENSITIES, 2, f32::INFINITY.to_bits());
        assert!(Moc3::parse(&bytes).unwrap_err().to_string().contains("intensity"));
    }

    #[test]
    fn corrupting_a_glued_model_anywhere_is_an_error_and_never_a_panic() {
        let full = Builder::new().glued(&[1.0; 3]).build();
        for cut in 0..full.len() {
            let _ = Moc3::parse(&full[..cut]);
        }
        for i in 0..full.len() {
            for bit in [0x01u8, 0x80] {
                let mut bytes = full.clone();
                bytes[i] ^= bit;
                let _ = Moc3::parse(&bytes);
            }
        }
    }

    pub(crate) use super::testing::Builder;

    #[test]
    fn a_model_round_trips_its_identifiers_and_ranges() {
        let moc = Moc3::parse(&Builder::new().build()).expect("should parse");
        assert_eq!(moc.version, 2);
        assert!(moc.is_verified_version());
        assert_eq!(moc.counts.parts, 2);
        assert_eq!(moc.counts.parameters, 2);
        assert_eq!(moc.part_ids, ["Part01", "Part02"]);
        assert_eq!(moc.drawable_ids, ["ArtMesh1"]);
        assert_eq!(moc.deformer_ids, ["Rotation1", "Warp1"]);

        let eye = moc.parameter("ParamEyeLOpen").expect("the eye parameter should be found");
        assert_eq!(eye.minimum, 0.0);
        assert_eq!(eye.maximum, 1.2);
        assert_eq!(eye.default, 1.0);
        assert_eq!(eye.clamp(5.0), 1.2);
        assert_eq!(eye.clamp(-1.0), 0.0);
    }

    #[test]
    fn the_canvas_origin_is_read_as_the_centre_it_is() {
        let moc = Moc3::parse(&Builder::new().build()).expect("should parse");
        assert_eq!(moc.canvas.pixels_per_unit, 3792.0);
        assert_eq!(moc.canvas.size, (3568.0, 6277.0));
        // The field order was settled by this relation; keep it honest.
        assert_eq!(moc.canvas.origin.0 * 2.0, moc.canvas.size.0);
        assert_eq!(moc.canvas.origin.1 * 2.0, moc.canvas.size.1);
    }

    #[test]
    fn drawable_meshes_read_with_their_uvs_and_triangles() {
        let moc = Moc3::parse(&Builder::new().build()).expect("should parse");
        assert_eq!(moc.drawables.len(), 1);
        let d = &moc.drawables[0];
        assert_eq!(d.id, "ArtMesh1");
        assert_eq!(d.vertex_count(), 3);
        assert_eq!(d.triangle_count(), 1);
        assert_eq!(d.uvs, [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)]);
        assert_eq!(d.indices, [0, 1, 2]);
    }

    #[test]
    fn an_empty_drawable_parses_and_leaves_its_neighbours_intact() {
        // Real models carry placeholder art meshes with no vertices. Parsing
        // one exercises zero-count offset bookkeeping and a zero-size keyform
        // stride (`padded_points(0) == 0`): the drawable after it must still
        // find its own uvs, triangles and keyforms.
        let bytes = Builder::new().drawables(3).vertex_counts(&[3, 0, 3]).build();
        let moc = Moc3::parse(&bytes).expect("an empty drawable is not corrupt");
        assert_eq!(moc.drawables.len(), 3);

        let empty = &moc.drawables[1];
        assert_eq!(empty.id, "ArtMesh2");
        assert!(empty.uvs.is_empty() && empty.indices.is_empty());
        assert_eq!(empty.keyform_count, 3, "it still owns its keyforms, they are just zero-sized");

        let after = &moc.drawables[2];
        assert_eq!(after.uvs, [(0.25, 0.0), (1.25, 0.0), (0.25, 1.0)], "the uvs after the gap are its own");
        assert_eq!(after.indices, [0, 1, 2]);
        let verts = moc.keyforms.drawable(after.keyform_begin as usize, 3).expect("reachable");
        assert_eq!(verts, [0.0, 0.0, 1.0, 0.0, 0.0, 1.0], "its keyforms were not displaced by the empty one");
        assert_eq!(moc.keyforms.drawable(empty.keyform_begin as usize, 0).expect("reachable"), &[] as &[f32]);
    }

    #[test]
    fn a_mesh_the_file_cannot_hold_is_refused_before_it_is_reserved() {
        for (own, total, each, text) in [
            (section::DRAWABLE_VERTEX_COUNTS, count::UV_FLOATS, 2, "uv entries"),
            (section::DRAWABLE_INDEX_COUNTS, count::INDICES, 1, "vertex index entries"),
        ] {
            let mut bytes = Builder::new().drawables(1).build();
            patch_u32(&mut bytes, own, 0, 1_000_000);
            patch_u32(&mut bytes, section::COUNTS, total, 1_000_000 * each);
            let err = Moc3::parse(&bytes).unwrap_err();
            assert!(err.to_string().contains(text), "{err}");
        }
    }

    #[test]
    fn an_index_outside_its_own_drawable_is_refused() {
        // The loudest possible sign the drawable tables were misread, so it is
        // checked rather than trusted.
        let mut bytes = Builder::new().build();
        let at = u32::from_le_bytes(
            bytes[0x40 + section::VERTEX_INDICES * 4..0x40 + section::VERTEX_INDICES * 4 + 4].try_into().unwrap(),
        ) as usize;
        bytes[at..at + 2].copy_from_slice(&9u16.to_le_bytes());
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("outside its own"), "{err}");
    }

    #[test]
    fn a_vertex_offset_that_does_not_follow_the_counts_is_refused() {
        let mut b = Builder::new();
        b.drawables = vec!["ArtMesh1", "ArtMesh2"];
        let mut bytes = b.build();
        let at = u32::from_le_bytes(
            bytes[0x40 + section::DRAWABLE_VERTEX_OFFSETS * 4..0x40 + section::DRAWABLE_VERTEX_OFFSETS * 4 + 4]
                .try_into()
                .unwrap(),
        ) as usize;
        // Second drawable now starts somewhere the first does not end.
        bytes[at + 4..at + 8].copy_from_slice(&99u32.to_le_bytes());
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("where"), "{err}");
    }

    #[test]
    fn each_element_addresses_its_own_keyforms() {
        let moc = Moc3::parse(&Builder::new().build()).expect("should parse");
        // Three keyforms for the warp and three for the one drawable.
        assert_eq!(moc.keyforms.len(), 6);
        assert_eq!(moc.warp_deformers.len(), 1);
        assert_eq!(moc.rotation_deformers.len(), 1);

        let warp = &moc.warp_deformers[0];
        assert_eq!(warp.divisions, (1, 1));
        assert_eq!(warp.point_count, 4);
        assert_eq!(warp.keyform_count, 3);
        // The quad doubles across the three keys.
        assert_eq!(moc.keyforms.warp(0, 4).expect("first"), [0.0, 0.0, 5.0, 0.0, 0.0, 10.0, 5.0, 10.0]);
        // The second keyform starts after the first one's padding, not after
        // its four points -- reading it proves the padding is stepped over.
        assert_eq!(moc.keyforms.warp(1, 4).expect("second"), [0.0, 0.0, 10.0, 0.0, 0.0, 20.0, 10.0, 20.0]);

        let d = &moc.drawables[0];
        assert_eq!(d.keyform_count, 3);
        let verts = moc.keyforms.drawable(d.keyform_begin as usize, d.vertex_count()).expect("reachable");
        assert_eq!(verts, [0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);

        // Asking for more than an element holds yields nothing rather than
        // reading into whatever follows.
        assert!(moc.keyforms.drawable(0, 9999).is_none());
    }

    #[test]
    fn the_binding_chain_reaches_from_an_element_to_its_parameter() {
        let moc = Moc3::parse(&Builder::new().build()).expect("should parse");
        assert_eq!(moc.parameter_bindings.len(), 1);
        assert_eq!(moc.parameter_bindings[0].parameter, 0);
        assert_eq!(moc.parameter_bindings[0].keys, [-30.0, 0.0, 30.0]);

        assert_eq!(moc.keyform_bindings.len(), 2);
        assert_eq!(moc.keyform_bindings[0].axes, [0]);

        // The tree: a rotation at the root with the warp hanging off it.
        assert_eq!(moc.deformers.len(), 2);
        assert_eq!(moc.deformers[0].parent, None);
        assert!(matches!(moc.deformers[0].kind, DeformerKind::Rotation(0)));
        assert_eq!(moc.deformers[1].parent, Some(0));
        assert!(matches!(moc.deformers[1].kind, DeformerKind::Warp(0)));
    }

    #[test]
    fn a_keyform_grid_that_contradicts_its_parameters_is_refused() {
        // The identity that ties the whole binding chain together: a grid has
        // one axis per parameter, so its size is the product of the key counts.
        let mut bytes = Builder::new().build();
        let section_at = |index: usize| -> usize {
            u32::from_le_bytes(bytes[0x40 + index * 4..0x40 + index * 4 + 4].try_into().unwrap()) as usize
        };
        // Shrink the drawable's grid to two keyforms *and* say so in the count
        // table, so the cumulative checks still pass and only the identity with
        // the parameters is left to catch it.
        let counts_at = section_at(section::COUNTS);
        let keyform_count_at = section_at(section::DRAWABLE_KEYFORM_COUNT);
        bytes[keyform_count_at..keyform_count_at + 4].copy_from_slice(&2u32.to_le_bytes());
        let entry = counts_at + count::DRAWABLE_KEYFORMS * 4;
        bytes[entry..entry + 4].copy_from_slice(&2u32.to_le_bytes());
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("its parameters imply"), "{err}");
    }

    #[test]
    fn a_grid_whose_points_contradict_its_divisions_is_refused() {
        let mut bytes = Builder::new().build();
        let at = u32::from_le_bytes(
            bytes[0x40 + section::WARP_GRID_POINTS * 4..0x40 + section::WARP_GRID_POINTS * 4 + 4].try_into().unwrap(),
        ) as usize;
        bytes[at..at + 4].copy_from_slice(&7u32.to_le_bytes());
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("divisions imply"), "{err}");
    }

    #[test]
    fn a_grid_the_stored_coordinates_do_not_hold_is_refused() {
        // The first states no coordinates at all. The others state the drawable's
        // alone, which fits once a size overflows to 0: the second's when it is
        // padded, the third's when its divisions are multiplied.
        let drawable_floats = padded_points(3) as u32 * 2 * 3;
        for (div_a, div_b, points, floats) in [
            (65_534, 65_534, 65_535 * 65_535, 0),
            (65_534, 65_536, u32::MAX, drawable_floats),
            (u32::MAX, u32::MAX, 0, drawable_floats),
        ] {
            let mut bytes = Builder::new().build();
            patch_u32(&mut bytes, section::WARP_DIVISIONS_A, 0, div_a);
            patch_u32(&mut bytes, section::WARP_DIVISIONS_B, 0, div_b);
            patch_u32(&mut bytes, section::WARP_GRID_POINTS, 0, points);
            patch_u32(&mut bytes, section::COUNTS, count::KEYFORM_POSITION_FLOATS, floats);
            (0..3).for_each(|k| patch_u32(&mut bytes, section::KEYFORM_POSITION_OFFSETS, k, 0));
            assert!(Moc3::parse(&bytes).is_err(), "{div_a}x{div_b} divisions");
        }
    }

    #[test]
    fn a_keyform_offset_that_disagrees_with_the_layout_is_refused() {
        // The pool layout is derived, not read, so a stored offset that does
        // not match it means the derivation is wrong -- which must be loud.
        let mut bytes = Builder::new().build();
        let at = u32::from_le_bytes(
            bytes[0x40 + section::KEYFORM_POSITION_OFFSETS * 4..0x40 + section::KEYFORM_POSITION_OFFSETS * 4 + 4]
                .try_into()
                .unwrap(),
        ) as usize;
        bytes[at + 4..at + 8].copy_from_slice(&999u32.to_le_bytes());
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("the layout puts it at"), "{err}");
    }

    #[test]
    fn a_file_that_is_not_moc3_is_refused_by_name() {
        let err = Moc3::parse(b"NOPE............................................................").unwrap_err();
        assert!(err.to_string().contains("not a MOC3"), "{err}");
    }

    #[test]
    fn a_big_endian_model_is_refused_rather_than_read_backwards() {
        let mut bytes = Builder::new().build();
        bytes[5] = 1;
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("big-endian"), "{err}");
    }

    #[test]
    fn deformer_counts_that_do_not_add_up_are_refused() {
        // The cheapest check that the count table is where it is believed to be.
        let mut bytes = Builder::new().build();
        let counts_at = u32::from_le_bytes(bytes[0x40..0x44].try_into().unwrap()) as usize;
        bytes[counts_at + count::WARP_DEFORMERS * 4] = 9;
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("deformers"), "{err}");
    }

    #[test]
    fn a_warp_two_deformers_share_is_refused() {
        // Two warps and no rotation, so that the counts add up, with both
        // deformers naming the first.
        let mut bytes = Builder::new().build();
        patch_u32(&mut bytes, section::COUNTS, count::WARP_DEFORMERS, 2);
        patch_u32(&mut bytes, section::COUNTS, count::ROTATION_DEFORMERS, 0);
        for (table, values) in [
            (section::WARP_KEYFORM_BEGIN, [0u32, 3]),
            (section::WARP_KEYFORM_COUNT, [3, 0]),
            (section::WARP_GRID_POINTS, [4, 4]),
            (section::WARP_DIVISIONS_A, [1, 1]),
            (section::WARP_DIVISIONS_B, [1, 1]),
            (section::DEFORMER_TYPE, [0, 0]),
        ] {
            let at = bytes.len() as u32;
            bytes.extend(values.map(u32::to_le_bytes).concat());
            bytes[0x40 + table * 4..][..4].copy_from_slice(&at.to_le_bytes());
        }
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("more than one deformer is Warp(0)"), "{err}");
    }

    #[test]
    fn an_identifier_table_of_the_wrong_shape_is_refused() {
        // Point the part table at the canvas, which is floats rather than ids.
        let mut bytes = Builder::new().build();
        let canvas = bytes[0x40 + section::CANVAS * 4..0x40 + section::CANVAS * 4 + 4].to_vec();
        let at = 0x40 + section::PART_IDS * 4;
        bytes[at..at + 4].copy_from_slice(&canvas);
        let err = Moc3::parse(&bytes).unwrap_err();
        assert!(err.to_string().contains("part"), "{err}");
    }

    #[test]
    fn a_default_outside_its_range_is_moved_to_the_nearest_end_and_noted() {
        for (default, held) in [(-3.0, -1.0), (0.5, 0.5), (7.0, 2.0)] {
            let moc = Moc3::parse(&Builder::new().parameter("ParamFar", -1.0, 2.0, default).build()).expect("fixture");
            assert_eq!(moc.parameter("ParamFar").map(|p| p.default), Some(held));
            let noted = moc.notes.iter().any(|n| n.contains("ParamFar") && n.contains(&format!("{held} is used")));
            assert_eq!(noted, held != default, "{:?}", moc.notes);
        }
    }

    #[test]
    fn a_minimum_above_its_maximum_is_refused() {
        let mut b = Builder::new();
        b.parameters = vec![("ParamBroken", 10.0, -10.0, 0.0)];
        let err = Moc3::parse(&b.build()).unwrap_err();
        assert!(err.to_string().contains("above maximum"), "{err}");
    }

    #[test]
    fn truncation_anywhere_is_an_error_and_never_a_panic() {
        let full = Builder::new().build();
        for cut in 0..full.len() {
            let _ = Moc3::parse(&full[..cut]);
        }
    }

    #[test]
    fn every_single_byte_corruption_is_an_error_and_never_a_panic() {
        let full = Builder::new().build();
        for i in 0..full.len() {
            for bit in [0x01u8, 0x80] {
                let mut bytes = full.clone();
                bytes[i] ^= bit;
                let _ = Moc3::parse(&bytes);
            }
        }
    }

    #[test]
    fn corruption_sweep_moc3_never_panics() {
        let variants = [
            ("plain", Builder::new().build()),
            ("two axis", Builder::new().two_axis().build()),
            ("glued", Builder::new().glued(&[1.0; 3]).build()),
            ("repeating", Builder::new().repeating(&[1]).build()),
            ("masked", Builder::new().masked().build()),
        ];
        for (name, bytes) in variants {
            assert!(Moc3::parse(&bytes).is_ok(), "{name}: baseline must parse");
            a2d_core::sweep::sweep(&format!("moc3 {name}"), &bytes, |b| {
                let _ = Moc3::parse(b).map(|moc| {
                    let pose = crate::CubismEval::pose(&*moc, &[]);
                    crate::CubismEmit::emit(&*moc, &pose, &mut a2d_core::RenderList::new());
                });
            });
        }
    }

    // ---- Blend shapes and keyform colours (versions 4 and 5) ----

    fn shape(target: BlendTarget, keys: &[f32], deltas: &[Delta]) -> Shape {
        Shape { target, parameter: 2, keys: keys.to_vec(), deltas: deltas.to_vec(), limits: Vec::new() }
    }

    /// One blend shape on the warp and one, limited, on the drawable, both on a
    /// blend-shape parameter.
    fn blended(version: u8) -> Builder {
        let delta = Delta { shift: (1.0, 2.0), ..Delta::default() };
        let mut drawable = shape(BlendTarget::Drawable(0), &[0.0, 1.0], &[Delta::default(), delta]);
        drawable.limits = vec![0];
        Builder::new()
            .version(version)
            .parameter("ParamBlend", -1.0, 1.0, 0.0)
            .limit(0, &[(-30.0, 0.0), (30.0, 1.0)])
            .blend(shape(BlendTarget::Warp(0), &[0.0, 1.0], &[Delta::default(), delta]))
            .blend(drawable)
    }

    #[test]
    fn blend_shapes_are_read_with_their_keys_limits_and_keyforms_after_the_ordinary_ones() {
        for version in [4, 5] {
            let moc = Moc3::parse(&blended(version).build()).expect("fixture");
            assert!(moc.notes.is_empty(), "{:?}", moc.notes);
            assert!(moc.is_verified_version());
            assert_eq!(moc.blend_shapes.len(), 2);
            let warp = &moc.blend_shapes[0];
            assert_eq!((&warp.target, warp.parameter, warp.keyform_begin), (&BlendTarget::Warp(0), 2, 3));
            assert_eq!(warp.keys, [0.0, 1.0]);
            let drawable = &moc.blend_shapes[1];
            assert_eq!((&drawable.target, drawable.keyform_begin), (&BlendTarget::Drawable(0), 3));
            assert_eq!(drawable.limits, [0]);
            assert_eq!(moc.blend_limits, [BlendLimit { parameter: 0, points: vec![(-30.0, 0.0), (30.0, 1.0)] }]);
            // Three warp keyforms of 16 floats, three drawable ones, then the
            // blend shapes' two and two.
            assert_eq!(moc.keyforms.warp_offsets, [0, 16, 32, 96, 112]);
            assert_eq!(moc.keyforms.drawable_offsets, [48, 64, 80, 128, 144]);
            assert!(moc.warp_keyform_colors.is_empty() && moc.drawable_keyform_colors.is_empty(), "all neutral");
        }
    }

    #[test]
    fn a_parameter_with_no_bindings_drives_nothing_wherever_its_begin_points() {
        for version in [2, 5] {
            let bytes = Builder::new().version(version).parameter("ParamBlend", -1.0, 1.0, 0.0).build();
            let moc = Moc3::parse(&bytes).expect("a begin of 0 with no bindings");
            assert_eq!(moc.parameters.len(), 3);
            assert!(moc.blend_shapes.is_empty());
        }
    }

    #[test]
    fn older_versions_do_not_read_the_counts_that_are_garbage_there() {
        for (version, first) in [(3, 23), (4, 32)] {
            let mut bytes = Builder::new().version(version).build();
            for slot in first..35 {
                patch_u32(&mut bytes, section::COUNTS, slot, u32::MAX);
            }
            Moc3::parse(&bytes).unwrap_or_else(|e| panic!("v{version}: {e}"));
        }
    }

    #[test]
    fn only_a_version_newer_than_five_is_noted_as_unchecked() {
        for (version, verified) in [(4, true), (5, true), (6, false)] {
            let moc = Moc3::parse(&blended(version).build()).expect("fixture");
            assert_eq!(moc.is_verified_version(), verified, "v{version}");
        }
    }

    #[test]
    fn damaged_blend_shape_and_colour_tables_are_refused_by_name() {
        let cases: [(usize, usize, u32, &str); 13] = [
            (section::PARAMETER_BLEND_COUNT, 2, 9, "reaches past"),
            (section::BLEND_KEY_BEGIN, 0, 99, "reaches past"),
            (section::PARAMETER_KEYS, 4, (-1.0f32).to_bits(), "increasing keys"),
            (section::BLEND_SHAPE_PARAMETER_BINDING, 0, 7, "follows no parameter"),
            (section::BLEND_SHAPE_KEYFORM_COUNT, 0, 1, "keyforms for"),
            (section::BLEND_SHAPE_KEYFORM_BEGIN, 0, 2, "claims keyforms from"),
            (section::BLEND_WARPS, 0, 1, "names warp 1 of 1"),
            (section::BLEND_DRAWABLES + 1, 0, 0, "two targets"),
            (section::BLEND_LIMIT_REFS, 0, 3, "names limit 3 of 1"),
            (section::LIMIT_PARAMETER, 0, 9, "names parameter 9 of 3"),
            (section::LIMIT_POINT_COUNT, 0, 3, "reaches past"),
            (section::DRAWABLE_KEYFORM_POSITION_OFFSETS, 3, 0, "is stored at float"),
            (section::WARP_COLOR_INDICES, 0, 99, "names colour 99"),
        ];
        for (section, at, value, what) in cases {
            let mut bytes = blended(5).build();
            patch_u32(&mut bytes, section, at, value);
            let err = Moc3::parse(&bytes).expect_err(what);
            assert!(err.to_string().contains(what), "{what}: {err}");
        }
    }

    #[test]
    fn a_blend_shape_that_no_target_claims_is_refused() {
        let part = BlendTarget::Group { group: 0, draw_orders: Vec::new() };
        let mut bytes = blended(5).blend(shape(part, &[0.0, 1.0], &[Delta::default(), Delta::default()])).build();
        patch_u32(&mut bytes, section::COUNTS, count::BLEND_PARTS, 0);
        let err = Moc3::parse(&bytes).expect_err("the part's shape is left over");
        assert!(err.to_string().contains("has no target"), "{err}");
    }

    #[test]
    fn blend_counts_the_file_cannot_hold_are_refused_before_allocating() {
        for slot in count::MULTIPLY_COLORS..=count::BLEND_GLUES {
            let mut bytes = blended(5).build();
            patch_u32(&mut bytes, section::COUNTS, slot, u32::MAX);
            let err = Moc3::parse(&bytes).expect_err("a count of four billion");
            assert!(err.to_string().contains("more than its"), "slot {slot}: {err}");
        }
    }

    #[test]
    fn a_part_that_opens_no_group_has_its_blend_shape_reported_and_dropped() {
        let part = BlendTarget::Group { group: 1, draw_orders: Vec::new() };
        let bytes = Builder::new()
            .version(5)
            .parameter("ParamBlend", -1.0, 1.0, 0.0)
            .blend(shape(part, &[0.0, 1.0], &[Delta::default(), Delta::default()]))
            .build();
        let moc = Moc3::parse(&bytes).expect("still loads");
        assert!(moc.blend_shapes.is_empty());
        assert!(moc.notes.iter().any(|n| n.starts_with("1 blend shape(s) on parts")), "{:?}", moc.notes);
    }

    #[test]
    fn corrupting_a_blended_model_anywhere_never_panics() {
        for version in [4, 5] {
            let bytes = blended(version).build();
            a2d_core::sweep::sweep(&format!("moc3 v{version} with blend shapes"), &bytes, |b| {
                if let Ok(moc) = Moc3::parse(b) {
                    let _ = moc.pose(&[0.0, 1.0, 0.5]);
                }
            });
        }
    }
}
