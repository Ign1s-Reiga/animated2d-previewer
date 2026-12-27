// Character shading.
//
// Colours are the values the page stores, tinted and blended as they are, never
// converted to linear light: the Cubism and Spine editors and their runtimes do
// the same, and so does Windows when it puts the window over the desktop. Tints
// are straight alpha; a page is straight or premultiplied, and each kind has its own fragment
// entry points. Not an `override`: wgpu 26's OpenGL backend reuses a compiled
// program without comparing override values. The fragment output is always
// premultiplied, so the blend factors never depend on the page.
//
// One fragment shader serves both tinting modes. Spine's two-colour tint
// formula degenerates exactly to a plain multiply when the dark colour is
// (0, 0, 0, 0), so a mesh without a dark tint needs no separate pipeline and
// no branch — it just carries zeroes.

struct Camera {
    // xy = scale, zw = translation. Model space maps to clip space as
    // `position * scale + translation`, which is all an orthographic 2D
    // camera needs.
    transform: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;

@group(1) @binding(0) var page: texture_2d<f32>;
@group(1) @binding(1) var page_sampler: sampler;

// Coverage of the textured mask in force, one linear channel, target-sized.
@group(2) @binding(0) var mask_coverage: texture_2d<f32>;

struct VertexIn {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) light: vec4<f32>,
    @location(3) dark: vec4<f32>,
};

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) light: vec4<f32>,
    @location(2) dark: vec4<f32>,
};

@vertex
fn vs_main(in: VertexIn) -> VertexOut {
    var out: VertexOut;
    out.clip = vec4<f32>(in.position * camera.transform.xy + camera.transform.zw, 0.0, 1.0);
    out.uv = in.uv;
    // A colour curve can overshoot 1, which would brighten instead of tint.
    out.light = saturate(in.light);
    out.dark = saturate(in.dark);
    return out;
}

fn straight(in: VertexOut) -> vec4<f32> {
    let tex = textureSample(page, page_sampler, in.uv);
    return shade(in, vec4<f32>(tex.rgb * tex.a, tex.a));
}

fn premultiplied(in: VertexOut) -> vec4<f32> {
    return shade(in, textureSample(page, page_sampler, in.uv));
}

// Tints a premultiplied texel.
fn shade(in: VertexOut, tex: vec4<f32>) -> vec4<f32> {
    // With dark = 0 this is `tex.rgb * light.rgb`; with a dark colour it lifts
    // the shadowed end of the ramp towards `dark.rgb`.
    let rgb = ((tex.a - 1.0) * in.dark.a + 1.0 - tex.rgb) * in.dark.rgb + tex.rgb * in.light.rgb;
    // The tint's alpha fades colour and coverage alike.
    return vec4<f32>(rgb, tex.a) * in.light.a;
}

@fragment
fn fs_straight(in: VertexOut) -> @location(0) vec4<f32> {
    return straight(in);
}

@fragment
fn fs_premultiplied(in: VertexOut) -> @location(0) vec4<f32> {
    return premultiplied(in);
}

// Clipping by a textured mask, or by the rest of it. The whole premultiplied
// output is scaled, so every blend mode fades correctly.
fn covered(in: VertexOut) -> f32 {
    return textureLoad(mask_coverage, vec2<i32>(in.clip.xy), 0).r;
}

@fragment
fn fs_straight_covered(in: VertexOut) -> @location(0) vec4<f32> {
    return straight(in) * covered(in);
}

@fragment
fn fs_premultiplied_covered(in: VertexOut) -> @location(0) vec4<f32> {
    return premultiplied(in) * covered(in);
}

@fragment
fn fs_straight_uncovered(in: VertexOut) -> @location(0) vec4<f32> {
    return straight(in) * (1.0 - covered(in));
}

@fragment
fn fs_premultiplied_uncovered(in: VertexOut) -> @location(0) vec4<f32> {
    return premultiplied(in) * (1.0 - covered(in));
}

// Textured mask layers. Writes the page's alpha (linear; the same whether the
// page is straight or premultiplied) into a single-channel linear target, where
// `One, OneMinusSrc` blending builds the union. Tints do not count.
@fragment
fn fs_coverage(in: VertexOut) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSample(page, page_sampler, in.uv).a);
}

// Outline masks. Shares the vertex format so masks and meshes can live in one
// buffer; everything but the position is ignored. The pipeline writes no colour
// (so no colour or alpha convention applies) and only inverts stencil, which
// fills the polygon by the even-odd rule and so handles concave outlines without
// triangulating them.
@vertex
fn vs_mask(in: VertexIn) -> @builtin(position) vec4<f32> {
    return vec4<f32>(in.position * camera.transform.xy + camera.transform.zw, 0.0, 1.0);
}

@fragment
fn fs_mask() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}
