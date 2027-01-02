//! Core types for the Animated2D viewer.
//!
//! This crate is the bottom of the dependency graph. It owns the normalized IR,
//! the math primitives, the shared model trait, the renderer-neutral draw
//! primitives, and the error taxonomy. It knows nothing about any game, any
//! source format version, or any GPU API — anything that would require such
//! knowledge belongs in a layer above.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod error;
pub mod ir;
pub mod math;
pub mod model;
pub mod parallel;
pub mod render;
pub mod report;
/// Test-only corruption sweep, for the decoders' tests (`testing` feature).
#[cfg(any(test, feature = "testing"))]
pub mod sweep;

pub use error::{DecodeError, ModelKind, RuntimeError};
pub use math::{Aabb, Affine2, Bezier, Interpolation, Rgb, Rgba, Vec2};
pub use model::{preferred_animation, AnimatedModel, AnimationInfo, ExpressionInfo, Handover, PlayOptions};
pub use parallel::parallel_map;
pub use render::{
    BlendMode, HitAreaId, MaskId, MaskLayer, RenderList, RenderMask, RenderMesh, TextureId, MAX_PAGE_PIXELS,
};
pub use report::{Degradation, LoadReport};
