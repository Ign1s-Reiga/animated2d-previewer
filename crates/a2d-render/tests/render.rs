//! Rendering tests that run on a real GPU.
//!
//! These render into an offscreen target and read the pixels back, which is the
//! same path a visual regression test takes (spec §17.3). Where no adapter is
//! available they skip with a note rather than failing, so the suite still
//! passes on a headless box — set `A2D_REQUIRE_GPU=1` to turn that skip into a
//! failure, which is what CI on a machine that *should* have a GPU wants.

use a2d_core::ir::atlas::TextureFilter;
use a2d_core::{BlendMode, MaskId, RenderList, RenderMesh, Rgb, Rgba, TextureId, Vec2};
use a2d_render::{
    Camera, FrameSettings, GpuContext, OffscreenTarget, PreparedPage, Renderer, Rgba8Image, SamplerConfig, Viewport,
};

const SIZE: u32 = 64;

/// Acquires a GPU, or returns `None` after explaining why.
fn gpu() -> Option<GpuContext> {
    match GpuContext::headless() {
        Ok(gpu) => Some(gpu),
        Err(e) => {
            if std::env::var("A2D_REQUIRE_GPU").is_ok() {
                panic!("A2D_REQUIRE_GPU is set, but no GPU adapter is available: {e}");
            }
            eprintln!("skipping GPU test: {e}");
            None
        }
    }
}

/// A renderer with one opaque white 1x1 page uploaded as texture 0.
///
/// White is the identity for tinting, so anything the tests observe comes from
/// the colour and blend path rather than from the texture.
fn setup(gpu: &GpuContext) -> (Renderer, OffscreenTarget) {
    let mut renderer = Renderer::new(gpu.clone());
    let white = Rgba8Image::solid(1, 1, [255, 255, 255, 255]);
    renderer
        .textures_mut()
        .upload(gpu, "white", &white, false, SamplerConfig::default())
        .expect("a 1x1 white page should upload");
    let target = OffscreenTarget::new(gpu, SIZE, SIZE).expect("target should be creatable");
    (renderer, target)
}

/// A camera mapping model units 1:1 onto pixels, origin at the bottom-left.
fn settings() -> FrameSettings {
    let viewport = Viewport::new(SIZE, SIZE);
    let camera = Camera::new(Vec2::new(SIZE as f32 / 2.0, SIZE as f32 / 2.0), 1.0);
    FrameSettings::new(viewport, camera)
}

/// An axis-aligned quad in model space, sampling the whole of its page.
fn quad(min: Vec2, max: Vec2, color: Rgba, blend: BlendMode) -> RenderMesh {
    RenderMesh {
        vertices: vec![min, Vec2::new(max.x, min.y), max, Vec2::new(min.x, max.y)],
        uvs: vec![Vec2::ZERO, Vec2::new(1.0, 0.0), Vec2::ONE, Vec2::new(0.0, 1.0)],
        indices: vec![0, 1, 2, 2, 3, 0],
        texture: TextureId(0),
        color,
        blend_mode: blend,
        ..Default::default()
    }
}

/// Reads a pixel. `x` and `y` are in image space, with y growing downwards.
fn pixel(image: &Rgba8Image, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * image.width + x) * 4) as usize;
    [image.pixels[at], image.pixels[at + 1], image.pixels[at + 2], image.pixels[at + 3]]
}

/// Renders a list and reads the result back.
fn render(gpu: &GpuContext, renderer: &mut Renderer, target: &OffscreenTarget, list: &RenderList) -> Rgba8Image {
    renderer.render(target.view(), target.format(), settings(), list).expect("render should succeed");
    target.read_pixels(gpu).expect("read-back should succeed")
}

#[test]
fn a_page_larger_than_the_device_takes_gives_a_smaller_copy_or_an_error_and_no_panic() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, _) = setup(&gpu);
    let most = gpu.device.limits().max_texture_dimension_2d;
    let mut upload = |w, h, min_filter| {
        let page = Rgba8Image::solid(w, h, [255; 4]);
        let sampler = SamplerConfig { min_filter, ..Default::default() };
        let id = renderer.textures_mut().upload(&gpu, "page", &page, false, sampler)?;
        let page = renderer.textures().get(id).expect("it was uploaded");
        Ok::<_, a2d_render::RenderError>((id.0, page.width, page.height))
    };
    for (w, h) in [(most + 1, 1), (1, most + 1)] {
        let e = upload(w, h, TextureFilter::Nearest).unwrap_err().to_string();
        assert!(e.contains("larger than this GPU"), "{e}");
    }
    let fits = upload(most, 1, TextureFilter::Nearest).expect("the largest side still fits");
    assert_eq!(fits, (1, most, 1), "a refused page takes no slot");
    assert_eq!(upload(most + 1, 1, TextureFilter::Linear).expect("has copies"), (2, most / 2, 1));
}

/// Full graphics memory leaves only the smaller copies of the pages.
#[test]
fn smaller_pages_draw_the_same_picture_until_it_is_large() {
    let Some(mut gpu) = gpu() else { return };
    let target = OffscreenTarget::new(&gpu, SIZE, SIZE).expect("target should be creatable");
    let side = 128;
    let blotches =
        |x: u32, y: u32| [(x * 2) as u8, (y * 2) as u8, if (x / 32 + y / 32) % 2 == 0 { 255 } else { 0 }, 255];
    let pixels = (0..side * side).flat_map(|i| blotches(i % side, i / side)).collect();
    let image = Rgba8Image { width: side, height: side, pixels };
    let pages = [TextureFilter::Linear, TextureFilter::Nearest].map(|min_filter| {
        let sampler = SamplerConfig { min_filter, ..Default::default() };
        PreparedPage::new("page", &image, false, sampler).expect("the page is sound")
    });
    // An eighth of its size.
    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::new(-8.0, -8.0), Vec2::new(8.0, 8.0), Rgba::WHITE, BlendMode::Normal));

    // Uploaded with one limit and made smaller afterwards, for each further one.
    let mut draw = |limits: &[u32]| {
        gpu.largest_page = limits[0];
        let mut renderer = Renderer::new(gpu.clone());
        let mut upload = renderer.textures().begin_upload(&gpu, &pages).expect("the upload begins");
        while !upload.go_on(&gpu, &pages, 5000) {}
        renderer.textures_mut().finish_upload(&gpu, upload).expect("uploads");
        for limit in &limits[1..] {
            gpu.largest_page = *limit;
            renderer.textures_mut().shrink(&gpu);
        }
        let sides = [0, 1].map(|id| renderer.textures().get(TextureId(id)).map(|page| (page.width, page.height)));
        (sides, render(&gpu, &mut renderer, &target, &list))
    };
    let whole = Some((side, side));
    let (sides, full) = draw(&[side]);
    assert_eq!(sides, [whole; 2]);
    for largest_page in [64, 32] {
        let (sides, small) = draw(&[largest_page]);
        assert_eq!(sides, [Some((largest_page, largest_page)), whole], "only the first has copies");
        let diff = full.diff(&small).expect("same size");
        assert!(diff.within(1), "{largest_page}: {diff}");
    }
    let (_, blurred) = draw(&[4]);
    assert!(!full.diff(&blurred).expect("same size").within(40), "the page is not what is drawn");

    for (limits, uploaded) in [(&[side, 32][..], 32), (&[side, 64, 4], 4), (&[32, 32], 32), (&[32, side], 32)] {
        assert_eq!(draw(limits), draw(&[uploaded]), "{limits:?}");
    }
}

#[test]
fn headless_contexts_share_one_device() {
    let (Some(a), Some(b)) = (gpu(), gpu()) else { return };
    assert!(std::sync::Arc::ptr_eq(&a.device, &b.device));
}

#[test]
fn a_transparent_clear_leaves_every_pixel_transparent() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);
    let image = render(&gpu, &mut renderer, &target, &RenderList::new());

    assert_eq!(image.width, SIZE);
    assert_eq!(image.height, SIZE);
    assert!(image.pixels.chunks_exact(4).all(|p| p[3] == 0), "a transparent clear must leave alpha at zero");
}

#[test]
fn an_opaque_clear_fills_the_target() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);
    let list = RenderList::new();
    renderer
        .render(target.view(), target.format(), settings().with_clear_color(Rgba::WHITE), &list)
        .expect("render should succeed");
    let image = target.read_pixels(&gpu).expect("read-back should succeed");

    assert!(image.pixels.chunks_exact(4).all(|p| p == [255, 255, 255, 255]), "clear should fill with white");
}

#[test]
fn an_opaque_quad_covers_exactly_where_it_was_placed() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    // Left half of the viewport, in model units.
    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(32.0, 64.0), Rgba::WHITE, BlendMode::Normal));
    let image = render(&gpu, &mut renderer, &target, &list);

    assert_eq!(pixel(&image, 8, 32), [255, 255, 255, 255], "inside the quad");
    assert_eq!(pixel(&image, 56, 32), [0, 0, 0, 0], "outside the quad stays transparent");
}

#[test]
fn model_space_is_y_up_on_screen() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    // The top half in model space (high Y) must land in the top rows of the
    // image, where y is low.
    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::new(0.0, 32.0), Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal));
    let image = render(&gpu, &mut renderer, &target, &list);

    assert_eq!(pixel(&image, 32, 8)[3], 255, "high model Y should be near the top of the image");
    assert_eq!(pixel(&image, 32, 56)[3], 0, "low model Y should be empty");
}

#[test]
fn a_tint_multiplies_the_texture() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::new(1.0, 0.0, 0.0, 1.0), BlendMode::Normal));
    let image = render(&gpu, &mut renderer, &target, &list);

    let p = pixel(&image, 32, 32);
    assert_eq!(p, [255, 0, 0, 255], "a red tint on a white page should be red");
}

#[test]
fn half_alpha_over_nothing_keeps_its_colour_and_halves_its_alpha() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::new(1.0, 1.0, 1.0, 0.5), BlendMode::Normal));
    let image = render(&gpu, &mut renderer, &target, &list);

    let p = pixel(&image, 32, 32);
    // Read-back raises alpha to the brightest colour, so this also says that the
    // frame held no colour above its alpha, which would glow over the desktop.
    assert!((127..=128).contains(&p[3]), "alpha should be half, got {}", p[3]);
    // Read-back is straight alpha, so the colour is the one that was drawn --
    // white -- rather than the halved value the frame holds premultiplied.
    assert!(p[0] >= 250, "colour should come back white, got {}", p[0]);
}

#[test]
fn half_alpha_blends_towards_the_background() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    // Over an opaque background there is something to blend *with*, so the
    // result is a genuine mid-tone rather than a partly transparent white.
    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::new(1.0, 1.0, 1.0, 0.5), BlendMode::Normal));
    renderer
        .render(target.view(), target.format(), settings().with_clear_color(Rgba::new(0.0, 0.0, 0.0, 1.0)), &list)
        .expect("render should succeed");
    let image = target.read_pixels(&gpu).expect("read-back should succeed");

    let p = pixel(&image, 32, 32);
    assert_eq!(p[3], 255, "an opaque background stays opaque");
    // Half of the stored value, not of the light, which would be 188.
    assert!((127..=128).contains(&p[0]), "colour should be halfway, got {}", p[0]);
}

#[test]
fn additive_blending_accumulates_and_leaves_the_background_transparent() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    // Two overlapping half-brightness additive quads should reach full white
    // where they overlap.
    let dim = Rgba::new(0.5, 0.5, 0.5, 1.0);
    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(64.0, 64.0), dim, BlendMode::Additive));
    let mut second = quad(Vec2::ZERO, Vec2::new(32.0, 64.0), dim, BlendMode::Additive);
    second.z_order = 1;
    list.push_mesh(second);
    let image = render(&gpu, &mut renderer, &target, &list);

    // Additive adds no coverage of its own, so read-back carries the light it
    // contributed in the alpha channel -- the colour is already saturated where
    // it lands at all. Twice the light, twice the alpha.
    let once = pixel(&image, 48, 32);
    let twice = pixel(&image, 8, 32);
    assert!(twice[3] > once[3], "the overlap should be brighter: {twice:?} vs {once:?}");
    assert!(once[3] > 0, "a single additive draw must still be visible, got {once:?}");
}

/// A rig can be nothing but additive slots — a glow or an effect layer the
/// source composited over something else. Additive deliberately writes no
/// destination alpha, so such a rig fills the frame with colour the alpha
/// channel says is not there. Read-back has to resolve that, or the whole model
/// exports as a blank image.
#[test]
fn a_wholly_additive_model_does_not_read_back_blank() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(32.0, 64.0), Rgba::WHITE, BlendMode::Additive));
    let image = render(&gpu, &mut renderer, &target, &list);

    assert_eq!(pixel(&image, 8, 32), [255, 255, 255, 255], "inside the glow");
    assert_eq!(pixel(&image, 56, 32), [0, 0, 0, 0], "outside it stays transparent");
}

/// Black contributes nothing to an additive draw however opaque the source is,
/// so it must not turn into an occluder. An effect texture whose alpha channel
/// is a solid silhouette would otherwise export a dark halo around its glow.
#[test]
fn additive_black_does_not_become_an_occluder() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    let black = Rgba::new(0.0, 0.0, 0.0, 1.0);
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(32.0, 64.0), black, BlendMode::Additive));
    let image = render(&gpu, &mut renderer, &target, &list);

    assert_eq!(pixel(&image, 8, 32), [0, 0, 0, 0], "black light must leave the frame clear");
}

/// Drawn at an eighth of its size, a page with one white line in eight is dark
/// grey all over. Reading only the nearest texels gives 128 instead, the mean
/// of the white one and its neighbour.
#[test]
fn a_page_drawn_much_smaller_is_averaged() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = Renderer::new(gpu.clone());
    let side = 64;
    let pixels = (0..side * side).flat_map(|i| if i % side % 8 == 3 { [255; 4] } else { [0, 0, 0, 255] }).collect();
    let page = Rgba8Image { width: side, height: side, pixels };
    let target = OffscreenTarget::new(&gpu, SIZE, SIZE).expect("target should be creatable");
    for min_filter in [TextureFilter::MipMapLinearLinear, TextureFilter::Linear] {
        let config = SamplerConfig { min_filter, ..Default::default() };
        let id = renderer.textures_mut().upload(&gpu, "lines", &page, false, config).expect("the page uploads");
        let mut mesh = quad(Vec2::ZERO, Vec2::new(8.0, 8.0), Rgba::WHITE, BlendMode::Normal);
        mesh.texture = id;
        let mut list = RenderList::new();
        list.push_mesh(mesh);
        let image = render(&gpu, &mut renderer, &target, &list);
        for x in 1..7 {
            let p = pixel(&image, x, SIZE - 4);
            assert!((28..=36).contains(&p[0]), "{min_filter:?}: one white line in eight is 32, got {p:?} at {x}");
        }
    }
}

/// Drawn at a quarter of its size and half a pixel off, a black and white page
/// has 64 next to its edge from the level of that size, and 0 from the one
/// before. Halfway between them is 32.
#[test]
fn a_shrunken_page_is_drawn_half_a_level_sharper() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = Renderer::new(gpu.clone());
    let pixels = (0..64 * 64).flat_map(|i| if i % 64 < 34 { [0, 0, 0, 255] } else { [255; 4] }).collect();
    let page = Rgba8Image { width: 64, height: 64, pixels };
    // Not `Linear` both ways, which would add anisotropic filtering.
    let config = SamplerConfig { mag_filter: TextureFilter::Nearest, ..Default::default() };
    renderer.textures_mut().upload(&gpu, "halves", &page, true, config).expect("the page uploads");
    let target = OffscreenTarget::new(&gpu, SIZE, SIZE).expect("target should be creatable");
    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::new(0.5, 0.0), Vec2::new(16.5, 16.0), Rgba::WHITE, BlendMode::Normal));
    let image = render(&gpu, &mut renderer, &target, &list);
    let p = pixel(&image, 8, SIZE - 8);
    assert!((20..=44).contains(&p[0]), "got {p:?}");
}

/// Squashed to a quarter of its height, a page is still as sharp across.
#[test]
fn a_page_squashed_one_way_stays_sharp_the_other_way() {
    let Some(gpu) = gpu() else { return };
    if !gpu.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::ANISOTROPIC_FILTERING) {
        return;
    }
    let mut renderer = Renderer::new(gpu.clone());
    let pixels = (0..64 * 64).flat_map(|i| if i % 64 < 32 { [0, 0, 0, 255] } else { [255; 4] }).collect();
    let page = Rgba8Image { width: 64, height: 64, pixels };
    renderer.textures_mut().upload(&gpu, "halves", &page, true, SamplerConfig::default()).expect("the page uploads");
    let target = OffscreenTarget::new(&gpu, SIZE, SIZE).expect("target should be creatable");
    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(64.0, 16.0), Rgba::WHITE, BlendMode::Normal));
    let image = render(&gpu, &mut renderer, &target, &list);
    let row: Vec<u8> = image.pixels.chunks_exact(4).filter(|p| p[3] == 255).take(64).map(|p| p[0]).collect();
    // Blurred both ways, these two are 96 and 159. Drivers differ in how sharp
    // they get.
    assert!(row[31] < 75 && row[32] > 180, "a sharp edge at 32, got {row:?}");
}

/// Some pairs may not be combined with every sampler setting, and the device
/// panics on one it refuses.
#[test]
fn every_pair_of_filters_makes_a_sampler() {
    use TextureFilter::*;
    let Some(gpu) = gpu() else { return };
    let mut renderer = Renderer::new(gpu.clone());
    let all =
        [Nearest, Linear, MipMap, MipMapNearestNearest, MipMapLinearNearest, MipMapNearestLinear, MipMapLinearLinear];
    for (min_filter, mag_filter) in all.iter().flat_map(|min| all.map(|mag| (*min, mag))) {
        let config = SamplerConfig { min_filter, mag_filter, ..Default::default() };
        renderer
            .textures_mut()
            .upload(&gpu, "page", &Rgba8Image::solid(4, 4, [255; 4]), true, config)
            .expect("uploads");
    }
}

#[test]
fn replacing_the_pages_keeps_the_old_ones_when_one_will_not_upload() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, _) = setup(&gpu);
    let too_wide = gpu.device.limits().max_texture_dimension_2d + 1;
    let no_copies = SamplerConfig { min_filter: TextureFilter::Nearest, ..Default::default() };
    let page = |width| PreparedPage::new("page", &Rgba8Image::solid(width, 1, [255; 4]), false, no_copies).unwrap();
    let pages = [2, 4, too_wide].map(page);
    let textures = renderer.textures_mut();

    textures.replace_all(&gpu, &pages).expect_err("the last page is too wide");
    assert_eq!((textures.len(), textures.get(TextureId(0)).map(|t| t.width)), (1, Some(1)));
    assert_eq!(textures.fallback(), None);

    textures.replace_all(&gpu, &pages[..2]).expect("uploads");
    assert_eq!((textures.len(), textures.get(TextureId(0)).map(|t| t.width)), (3, Some(2)));
    assert_eq!(textures.fallback(), Some(TextureId(2)));
}

/// A page sent in parts has to look like one sent whole, whatever the parts are,
/// and the pages in use stay until the last part is there.
#[test]
fn pages_uploaded_in_parts_look_like_whole_ones() {
    let Some(gpu) = gpu() else { return };
    let target = OffscreenTarget::new(&gpu, SIZE, SIZE).expect("target should be creatable");
    let mut list = RenderList::new();
    for (id, x) in [(0, 0.0), (1, 24.0)] {
        // One page at its full size and one drawn small, from its lower levels.
        let mut mesh = quad(Vec2::new(x, 0.0), Vec2::new(x + 20.0, 20.0), Rgba::WHITE, BlendMode::Normal);
        mesh.texture = TextureId(id);
        list.push_mesh(mesh);
    }
    let speckled = |side: u32| Rgba8Image {
        width: side,
        height: side,
        pixels: (0..side * side).flat_map(|i| [(i * 7) as u8, (i / side * 11) as u8, (i * 3) as u8, 255]).collect(),
    };
    let pages =
        [20, 77].map(|side| PreparedPage::new("page", &speckled(side), false, SamplerConfig::default()).unwrap());

    let mut renderer = Renderer::new(gpu.clone());
    renderer.textures_mut().replace_all(&gpu, &pages).expect("uploads");
    let whole = render(&gpu, &mut renderer, &target, &list);
    for bytes in [1, 1000, 77 * 4 * 30, usize::MAX] {
        let mut renderer = Renderer::new(gpu.clone());
        let mut upload = renderer.textures().begin_upload(&gpu, &pages).expect("begins");
        let mut parts = 1;
        while !upload.go_on(&gpu, &pages, bytes) {
            assert!(renderer.textures().is_empty());
            parts += 1;
        }
        renderer.textures_mut().finish_upload(&gpu, upload).expect("finishes");
        assert_eq!(renderer.textures().len(), 3, "both pages and the placeholder");
        assert_eq!(render(&gpu, &mut renderer, &target, &list), whole, "in {parts} parts");
        // Every row of every level by itself, and never two pages in one.
        assert!(parts >= 2);
        assert!(bytes > 1 || parts == 20 + 10 + 5 + 2 + 1 + 77 + 38 + 19 + 9 + 4 + 2 + 1, "{parts} parts");
    }
}

#[test]
fn a_released_page_is_refused() {
    let Some(gpu) = gpu() else { return };
    let mut page = PreparedPage::placeholder("page");
    page.release();
    let mut renderer = Renderer::new(gpu.clone());
    assert!(renderer.textures_mut().replace_all(&gpu, &[page]).is_err());
}

/// A straight page may store black where it is transparent. A white shape on it
/// has to stay white to its very edge, at any size.
#[test]
fn a_shrunken_straight_page_gets_no_dark_edge() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = Renderer::new(gpu.clone());
    let side = 64;
    let inside = |i: u32| (13..47).contains(&(i % side)) && (13..47).contains(&(i / side));
    let pixels = (0..side * side).flat_map(|i| if inside(i) { [255; 4] } else { [0; 4] }).collect();
    let page = Rgba8Image { width: side, height: side, pixels };
    renderer.textures_mut().upload(&gpu, "shape", &page, false, SamplerConfig::default()).expect("the page uploads");
    let target = OffscreenTarget::new(&gpu, SIZE, SIZE).expect("target should be creatable");
    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(11.0, 11.0), Rgba::WHITE, BlendMode::Normal));
    let image = render(&gpu, &mut renderer, &target, &list);
    let shown: Vec<_> = image.pixels.chunks_exact(4).filter(|p| p[3] > 0).collect();
    assert!(shown.iter().any(|p| p[3] < 255), "the edge should be soft");
    assert!(shown.iter().all(|p| p[0] >= 250), "white throughout, got {shown:?}");
}

/// A shadow darkens what is drawn behind it and nothing else: where it reaches
/// past the character it must not darken the desktop.
#[test]
fn multiply_over_nothing_draws_nothing() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    let half = Rgba::new(1.0, 1.0, 1.0, 0.5);
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(32.0, 64.0), half, BlendMode::Normal));
    let grey = Rgba::new(0.5, 0.5, 0.5, 1.0);
    let mut shadow = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), grey, BlendMode::Multiply);
    shadow.z_order = 1;
    list.push_mesh(shadow);
    let image = render(&gpu, &mut renderer, &target, &list);

    assert_eq!(pixel(&image, 48, 32), [0, 0, 0, 0], "past the character");
    let on = pixel(&image, 8, 32);
    assert!((127..=128).contains(&on[3]), "the character keeps its own alpha, got {on:?}");
    assert!((126..=129).contains(&on[0]), "and is darkened by half, got {on:?}");
}

#[test]
fn draw_order_decides_what_ends_up_on_top() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    let mut under = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::new(1.0, 0.0, 0.0, 1.0), BlendMode::Normal);
    under.z_order = 0;
    let mut over = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::new(0.0, 1.0, 0.0, 1.0), BlendMode::Normal);
    over.z_order = 1;
    // Pushed out of order on purpose: z_order, not push order, must decide.
    list.push_mesh(over);
    list.push_mesh(under);
    let image = render(&gpu, &mut renderer, &target, &list);

    assert_eq!(pixel(&image, 32, 32), [0, 255, 0, 255], "the higher z_order should win");
}

#[test]
fn a_clipping_mask_limits_where_a_mesh_draws() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    // Mask covering the left quarter.
    let mask =
        list.push_mask(vec![Vec2::new(0.0, 0.0), Vec2::new(16.0, 0.0), Vec2::new(16.0, 64.0), Vec2::new(0.0, 64.0)]);
    let mut masked = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal);
    masked.clipping_mask = Some(mask);
    list.push_mesh(masked);
    let image = render(&gpu, &mut renderer, &target, &list);

    assert_eq!(pixel(&image, 8, 32)[3], 255, "inside the mask should draw");
    assert_eq!(pixel(&image, 40, 32)[3], 0, "outside the mask should be clipped away");
}

#[test]
fn an_unmasked_mesh_after_a_masked_one_is_not_clipped() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    let mask =
        list.push_mask(vec![Vec2::new(0.0, 0.0), Vec2::new(16.0, 0.0), Vec2::new(16.0, 64.0), Vec2::new(0.0, 64.0)]);
    let mut masked = quad(Vec2::ZERO, Vec2::new(64.0, 32.0), Rgba::WHITE, BlendMode::Normal);
    masked.clipping_mask = Some(mask);
    masked.z_order = 0;
    list.push_mesh(masked);

    // A later mesh with no mask must be unaffected by the earlier stencil.
    let mut free = quad(Vec2::new(0.0, 32.0), Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal);
    free.z_order = 1;
    list.push_mesh(free);

    let image = render(&gpu, &mut renderer, &target, &list);
    // Model y 32..64 is the *top* half of the image, so the unmasked mesh
    // occupies image rows 0..32.
    assert_eq!(pixel(&image, 40, 16)[3], 255, "the unmasked mesh should draw everywhere");
    assert_eq!(pixel(&image, 40, 48)[3], 0, "the masked mesh should still be clipped");
    assert_eq!(pixel(&image, 8, 48)[3], 255, "the masked mesh should draw inside its mask");
}

#[test]
fn a_concave_mask_fills_by_the_even_odd_rule() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    // A C shape: the notch on the right must stay unfilled even though a naive
    // triangle fan would cover it.
    let mut list = RenderList::new();
    let mask = list.push_mask(vec![
        Vec2::new(8.0, 8.0),
        Vec2::new(56.0, 8.0),
        Vec2::new(56.0, 20.0),
        Vec2::new(20.0, 20.0),
        Vec2::new(20.0, 44.0),
        Vec2::new(56.0, 44.0),
        Vec2::new(56.0, 56.0),
        Vec2::new(8.0, 56.0),
    ]);
    let mut masked = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal);
    masked.clipping_mask = Some(mask);
    list.push_mesh(masked);
    let image = render(&gpu, &mut renderer, &target, &list);

    // Inside the C's spine (model x≈12, y≈32 -> image y≈32).
    assert_eq!(pixel(&image, 12, 32)[3], 255, "the spine of the C should be filled");
    // Inside the notch (model x≈40, y≈32).
    assert_eq!(pixel(&image, 40, 32)[3], 0, "the notch must stay unfilled");
    // Inside the top arm (model y≈50 -> image y≈14).
    assert_eq!(pixel(&image, 40, 14)[3], 255, "the arms of the C should be filled");
}

#[test]
fn rendering_the_same_list_twice_produces_identical_pixels() {
    // Determinism is what makes a framebuffer hash a usable regression signal.
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::new(4.0, 4.0), Vec2::new(60.0, 44.0), Rgba::new(0.2, 0.6, 0.9, 0.8), BlendMode::Normal));

    let first = render(&gpu, &mut renderer, &target, &list);
    let second = render(&gpu, &mut renderer, &target, &list);
    assert_eq!(first.pixels, second.pixels);
}

#[test]
fn frame_stats_report_what_was_drawn() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut list = RenderList::new();
    let mask = list.push_mask(vec![Vec2::ZERO, Vec2::new(32.0, 0.0), Vec2::new(0.0, 32.0)]);
    let mut masked = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal);
    masked.clipping_mask = Some(mask);
    list.push_mesh(masked);
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal));

    let stats = renderer.render(target.view(), target.format(), settings(), &list).expect("render should succeed");
    assert_eq!(stats.masks, 1);
    assert_eq!(stats.triangles, 2 + 2 + 1, "two quads plus the mask's single triangle");
    // Mask draw + masked batch + unmasked batch.
    assert_eq!(stats.draw_calls, 3);
    assert_eq!(stats.missing_textures, 0);
    assert_eq!(stats.skipped_meshes, 0);
}

#[test]
fn a_mesh_referencing_a_page_that_was_never_uploaded_is_counted_not_drawn() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = Renderer::new(gpu.clone());
    // No pages uploaded at all, and no fallback installed.
    let target = OffscreenTarget::new(&gpu, SIZE, SIZE).expect("target should be creatable");

    let mut list = RenderList::new();
    list.push_mesh(quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal));
    let stats = renderer
        .render(target.view(), target.format(), settings(), &list)
        .expect("a missing page must not fail the frame");

    assert_eq!(stats.missing_textures, 1);
    assert_eq!(stats.draw_calls, 0);
}

#[test]
fn a_fallback_page_stands_in_for_a_missing_one() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = Renderer::new(gpu.clone());
    renderer.textures_mut().install_fallback(&gpu).expect("fallback should upload");
    let target = OffscreenTarget::new(&gpu, SIZE, SIZE).expect("target should be creatable");

    let mut list = RenderList::new();
    // Page 7 was never uploaded.
    let mut mesh = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal);
    mesh.texture = TextureId(7);
    list.push_mesh(mesh);

    let stats = renderer.render(target.view(), target.format(), settings(), &list).expect("render should succeed");
    assert_eq!(stats.missing_textures, 0, "the fallback should stand in");
    assert_eq!(stats.draw_calls, 1);

    let image = target.read_pixels(&gpu).expect("read-back should succeed");
    let p = pixel(&image, 32, 32);
    assert!(p[0] > 200 && p[1] < 60 && p[2] > 200, "the placeholder should be obviously magenta, got {p:?}");
}

#[test]
fn a_degenerate_viewport_is_refused_rather_than_dividing_by_zero() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);
    let mut settings = settings();
    settings.viewport = Viewport::new(0, 0);

    let err = renderer
        .render(target.view(), target.format(), settings, &RenderList::new())
        .expect_err("a zero-area viewport should be refused");
    assert!(err.to_string().contains("no area"), "{err}");
}

#[test]
fn resizing_the_target_between_frames_works() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, _) = setup(&gpu);

    for size in [16u32, 128, 64] {
        let target = OffscreenTarget::new(&gpu, size, size).expect("target should be creatable");
        let viewport = Viewport::new(size, size);
        let camera = Camera::new(Vec2::new(size as f32 / 2.0, size as f32 / 2.0), 1.0);
        let mut list = RenderList::new();
        list.push_mesh(quad(Vec2::ZERO, Vec2::new(size as f32, size as f32), Rgba::WHITE, BlendMode::Normal));

        renderer
            .render(target.view(), target.format(), FrameSettings::new(viewport, camera), &list)
            .expect("render should succeed");
        let image = target.read_pixels(&gpu).expect("read-back should succeed");
        assert_eq!(image.width, size);
        assert_eq!(pixel(&image, size / 2, size / 2)[3], 255, "size {size}");
    }
}

#[test]
fn a_growing_mesh_count_reallocates_buffers_without_corruption() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    // Start small, then jump past the initial buffer capacity.
    for count in [1usize, 4, 400, 2] {
        let mut list = RenderList::new();
        for i in 0..count {
            let x = (i % 8) as f32 * 8.0;
            let mut mesh = quad(Vec2::new(x, 0.0), Vec2::new(x + 8.0, 64.0), Rgba::WHITE, BlendMode::Normal);
            mesh.z_order = i as u32;
            list.push_mesh(mesh);
        }
        let image = render(&gpu, &mut renderer, &target, &list);
        assert_eq!(pixel(&image, 4, 32)[3], 255, "count {count}");
    }
}

#[test]
fn masks_do_not_leak_between_frames() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    let mut masked_list = RenderList::new();
    let mask = masked_list.push_mask(vec![
        Vec2::new(0.0, 0.0),
        Vec2::new(16.0, 0.0),
        Vec2::new(16.0, 64.0),
        Vec2::new(0.0, 64.0),
    ]);
    let mut masked = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal);
    masked.clipping_mask = Some(mask);
    masked_list.push_mesh(masked);
    render(&gpu, &mut renderer, &target, &masked_list);

    // The next frame has no mask at all; the stencil from before must not
    // still be clipping it.
    let mut plain = RenderList::new();
    plain.push_mesh(quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal));
    let image = render(&gpu, &mut renderer, &target, &plain);
    assert_eq!(pixel(&image, 40, 32)[3], 255, "last frame's mask must not persist");
}

#[test]
fn a_mask_id_that_does_not_exist_draws_nothing_rather_than_everything() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup(&gpu);

    for clip_inverted in [false, true] {
        let mut list = RenderList::new();
        let mut mesh = quad(Vec2::ZERO, Vec2::new(64.0, 64.0), Rgba::WHITE, BlendMode::Normal);
        // No masks were registered, so this handle is dangling.
        mesh.clipping_mask = Some(MaskId(3));
        mesh.clip_inverted = clip_inverted;
        list.push_mesh(mesh);
        let image = render(&gpu, &mut renderer, &target, &list);

        // With no mask drawn the stencil stays zero, and the NotEqual test rejects
        // everything. Clipping to nothing is the safe reading of a broken handle.
        assert_eq!(pixel(&image, 32, 32)[3], 0, "a dangling mask should clip everything away");
    }
}

/// Draws `mesh` over an opaque grey, sampling a 1x1 page of `texel`, and
/// returns the centre pixel.
fn over_grey(gpu: &GpuContext, texel: [u8; 4], premultiplied: bool, grey: f32, mesh: RenderMesh) -> [u8; 4] {
    let mut renderer = Renderer::new(gpu.clone());
    let page = Rgba8Image::solid(1, 1, texel);
    renderer
        .textures_mut()
        .upload(gpu, "page", &page, premultiplied, SamplerConfig::default())
        .expect("a 1x1 page should upload");
    let target = OffscreenTarget::new(gpu, SIZE, SIZE).expect("target should be creatable");
    let mut list = RenderList::new();
    list.push_mesh(mesh);
    renderer
        .render(target.view(), target.format(), settings().with_clear_color(Rgba::new(grey, grey, grey, 1.0)), &list)
        .expect("render should succeed");
    pixel(&target.read_pixels(gpu).expect("read-back should succeed"), 32, 32)
}

fn full_quad(color: Rgba, blend: BlendMode) -> RenderMesh {
    quad(Vec2::ZERO, Vec2::new(64.0, 64.0), color, blend)
}

#[track_caller]
fn assert_near(got: [u8; 4], want: [u8; 4], what: &str) {
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1), "{what}: got {got:?}, want {want:?}");
}

#[test]
fn a_faded_white_multiply_leaves_the_background_as_it_is() {
    let Some(gpu) = gpu() else { return };
    let mesh = full_quad(Rgba::new(1.0, 1.0, 1.0, 0.5), BlendMode::Multiply);
    // src 0.5, a 0.5: 0.5*0.25 + 0.25*(1-0.5) = 0.25 = 64.
    assert_near(over_grey(&gpu, [255; 4], false, 0.25, mesh), [64, 64, 64, 255], "multiply");
}

#[test]
fn a_fully_transparent_texel_does_not_brighten_multiply_or_screen() {
    let Some(gpu) = gpu() else { return };
    for blend in [BlendMode::Multiply, BlendMode::Screen] {
        // src 0, a 0: the background, 0.25 = 64.
        let got = over_grey(&gpu, [255, 255, 255, 0], false, 0.25, full_quad(Rgba::WHITE, blend));
        assert_near(got, [64, 64, 64, 255], &format!("{blend:?}"));
    }
}

#[test]
fn a_tint_alpha_fades_the_colour_of_a_premultiplied_page() {
    let Some(gpu) = gpu() else { return };
    let mesh = full_quad(Rgba::new(1.0, 1.0, 1.0, 0.5), BlendMode::Normal);
    // 1.0*0.5 over black = 0.5 = 128.
    assert_near(over_grey(&gpu, [255; 4], true, 0.0, mesh), [128, 128, 128, 255], "faded");
}

#[test]
fn a_dark_tint_on_a_straight_page_is_scaled_by_the_texel_alpha() {
    let Some(gpu) = gpu() else { return };
    let mut mesh = full_quad(Rgba::WHITE, BlendMode::Normal);
    mesh.dark_color = Some(Rgb::new(0.0, 1.0, 0.5));
    // c = (1,0,0), a = 128/255: a * ((1-c)*dark + c) = (0.502, 0.502, 0.251) = (128, 128, 64).
    assert_near(over_grey(&gpu, [255, 0, 0, 128], false, 0.0, mesh), [128, 128, 64, 255], "dark tint");
}

#[test]
fn a_tint_alpha_fades_the_dark_tint_too() {
    let Some(gpu) = gpu() else { return };
    let mut mesh = full_quad(Rgba::new(1.0, 1.0, 1.0, 0.5), BlendMode::Normal);
    mesh.dark_color = Some(Rgb::new(0.0, 1.0, 0.5));
    // c*a = (0.5,0,0), a = 0.5: ((a - c*a)*dark + c*a) * 0.5 = (0.25, 0.25, 0.125) = (64, 64, 32).
    assert_near(over_grey(&gpu, [128, 0, 0, 128], true, 0.0, mesh), [64, 64, 32, 255], "faded dark tint");
}

#[test]
fn a_tint_that_overshoots_one_does_not_brighten() {
    let Some(gpu) = gpu() else { return };
    let mesh = full_quad(Rgba::new(1.2, 1.2, 1.2, 1.2), BlendMode::Normal);
    // The page's own 128; unclamped, 128*1.2*1.2 = 184.
    assert_near(over_grey(&gpu, [128, 128, 128, 255], false, 0.0, mesh), [128, 128, 128, 255], "overshoot");
}

#[test]
fn a_tint_scales_the_stored_value_of_a_page() {
    let Some(gpu) = gpu() else { return };
    let mesh = full_quad(Rgba::new(0.5, 0.25, 1.0, 1.0), BlendMode::Normal);
    // 200*0.5, 200*0.25 and 200. Tinting the light instead would give 146 for the first.
    assert_near(over_grey(&gpu, [200, 200, 200, 255], false, 0.0, mesh), [100, 50, 200, 255], "tint");
}

#[test]
fn straight_and_premultiplied_pages_of_one_colour_draw_the_same_pixel() {
    let Some(gpu) = gpu() else { return };
    // c = (1, 0.502, 0), a = 0.502. The premultiplied page stores c*a, which is
    // (0.502, 0.252, 0) or (128, 64, 0). Over d = 0.25:
    for (blend, want) in [
        (BlendMode::Normal, [160, 96, 32, 255]),    // c*a + d*(1-a)
        (BlendMode::Additive, [192, 128, 64, 255]), // c*a + d
        (BlendMode::Multiply, [64, 48, 32, 255]),   // d*(c*a + 1-a)
        (BlendMode::Screen, [160, 112, 64, 255]),   // c*a + d*(1 - c*a)
    ] {
        let mesh = || full_quad(Rgba::WHITE, blend);
        assert_near(over_grey(&gpu, [255, 128, 0, 128], false, 0.25, mesh()), want, &format!("{blend:?} straight"));
        assert_near(over_grey(&gpu, [128, 64, 0, 128], true, 0.25, mesh()), want, &format!("{blend:?} premultiplied"));
    }
}

#[test]
fn one_renderer_draws_every_page_kind_under_every_clip() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    // The same half-transparent colour, stored both ways.
    let pages = [([255, 128, 0, 128], false), ([128, 64, 0, 128], true)].map(|(texel, premultiplied)| {
        let page = Rgba8Image::solid(1, 1, texel);
        renderer
            .textures_mut()
            .upload(&gpu, "page", &page, premultiplied, SamplerConfig::default())
            .expect("a 1x1 page should upload")
    });
    let mut list = RenderList::new();
    let mask = textured(&mut list, &[(Vec2::ZERO, FULL, QUARTER)]);
    // No clip, the mask, and the rest of the mask: 0.502 of 1, 0.251 and 0.749.
    let clips = [(None, false, 128), (Some(mask), false, 32), (Some(mask), true, 96)];
    let mut columns = Vec::new();
    for (clipping_mask, clip_inverted, alpha) in clips {
        for page in pages {
            let x = columns.len() as f32 * 10.0;
            let mut mesh = quad(Vec2::new(x, 0.0), Vec2::new(x + 10.0, 64.0), Rgba::WHITE, BlendMode::Normal);
            (mesh.texture, mesh.clipping_mask, mesh.clip_inverted) = (page, clipping_mask, clip_inverted);
            list.push_mesh(mesh);
            columns.push(alpha);
        }
    }
    renderer.render(target.view(), target.format(), settings(), &list).expect("render should succeed");
    let image = target.read_pixels(&gpu).expect("read-back should succeed");
    for (i, alpha) in columns.into_iter().enumerate() {
        let got = pixel(&image, i as u32 * 10 + 5, 32);
        // At alpha 32 one step of the frame's 8 bits is 8 steps of colour.
        let near = got.iter().zip([255, 128, 0, alpha]).all(|(g, w)| g.abs_diff(w) <= 8) && got[3].abs_diff(alpha) <= 1;
        assert!(near, "column {i}: got {got:?}, want alpha {alpha}");
    }
}

/// Pages for the textured-mask tests: 0 is opaque white, then by alpha.
const HALF: TextureId = TextureId(1);
const CLEAR: TextureId = TextureId(2);
const QUARTER: TextureId = TextureId(3);
const OPAQUE: TextureId = TextureId(0);

fn setup_masks(gpu: &GpuContext) -> (Renderer, OffscreenTarget) {
    let (mut renderer, target) = setup(gpu);
    for alpha in [128, 0, 64] {
        let page = Rgba8Image::solid(1, 1, [255, 255, 255, alpha]);
        renderer
            .textures_mut()
            .upload(gpu, "mask", &page, false, SamplerConfig::default())
            .expect("a 1x1 page should upload");
    }
    (renderer, target)
}

/// A textured mask made of one quad per `(min, max, page)`.
fn textured(list: &mut RenderList, quads: &[(Vec2, Vec2, TextureId)]) -> MaskId {
    let mut mask = list.take_mask();
    for &(min, max, page) in quads {
        let q = quad(min, max, Rgba::WHITE, BlendMode::Normal);
        mask.push_layer(&q.vertices, &q.uvs, &q.indices, page);
    }
    list.push_mask_shape(mask)
}

fn clipped(mask: MaskId, min: Vec2, max: Vec2, inverted: bool) -> RenderMesh {
    let mut mesh = quad(min, max, Rgba::WHITE, BlendMode::Normal);
    mesh.clipping_mask = Some(mask);
    mesh.clip_inverted = inverted;
    mesh
}

const FULL: Vec2 = Vec2::new(64.0, 64.0);
const LEFT: Vec2 = Vec2::new(32.0, 64.0);

#[track_caller]
fn assert_alpha(image: &Rgba8Image, x: u32, y: u32, want: u8) {
    let got = pixel(image, x, y)[3];
    assert!(got.abs_diff(want) <= 1, "alpha at ({x},{y}): got {got}, want {want}");
}

#[test]
fn a_textured_mask_clips_by_the_union_of_its_alpha() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    let all = |page| (Vec2::ZERO, FULL, page);
    for (mask, inverted, want) in [
        (vec![all(HALF)], false, 128),                // a
        (vec![all(HALF), all(HALF)], false, 192),     // 1 - (127/255)^2
        (vec![all(OPAQUE), all(OPAQUE)], false, 255), // union, not even-odd
        (vec![all(CLEAR)], false, 0),
        (vec![all(HALF)], true, 127), // 1 - m
        (vec![all(HALF), all(HALF)], true, 63),
    ] {
        let mut list = RenderList::new();
        let id = textured(&mut list, &mask);
        list.push_mesh(clipped(id, Vec2::ZERO, FULL, inverted));
        assert_alpha(&render(&gpu, &mut renderer, &target, &list), 32, 32, want);
    }
}

#[test]
fn overlapping_triangles_in_one_mask_mesh_unite() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    let mut list = RenderList::new();
    let q = quad(Vec2::ZERO, FULL, Rgba::WHITE, BlendMode::Normal);
    let mut mask = list.take_mask();
    mask.push_layer(&q.vertices, &q.uvs, &[0, 1, 2, 2, 3, 0, 0, 1, 2, 2, 3, 0], HALF);
    let id = list.push_mask_shape(mask);
    list.push_mesh(clipped(id, Vec2::ZERO, FULL, false));
    assert_alpha(&render(&gpu, &mut renderer, &target, &list), 32, 32, 192);
}

#[test]
fn one_mask_serves_normal_and_inverted_meshes() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    let mut list = RenderList::new();
    let id = textured(&mut list, &[(Vec2::ZERO, LEFT, HALF)]);
    list.push_mesh(clipped(id, Vec2::ZERO, Vec2::new(64.0, 32.0), false));
    list.push_mesh(clipped(id, Vec2::new(0.0, 32.0), FULL, true));
    let stats = renderer.render(target.view(), target.format(), settings(), &list).expect("render should succeed");
    assert_eq!(stats.draw_calls, 3, "one coverage draw and two clipped batches");
    let image = target.read_pixels(&gpu).expect("read-back should succeed");
    // Image rows 48 are the bottom (normal) mesh, rows 16 the inverted one.
    assert_alpha(&image, 8, 48, 128);
    assert_alpha(&image, 48, 48, 0);
    assert_alpha(&image, 8, 16, 127);
    assert_alpha(&image, 48, 16, 255); // inverted, outside the mask
}

#[test]
fn a_textured_mask_fades_each_blend_mode_before_it_blends() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    for (blend, grey, want) in [
        // white*m*d + d*(1-m) = d: 0.25 = 64.
        (BlendMode::Multiply, 0.25, [64, 64, 64, 255]),
        // m = 0.502 = 128 over black; alpha untouched.
        (BlendMode::Additive, 0.0, [128, 128, 128, 255]),
    ] {
        let mut list = RenderList::new();
        let id = textured(&mut list, &[(Vec2::ZERO, FULL, HALF)]);
        let mut mesh = clipped(id, Vec2::ZERO, FULL, false);
        mesh.blend_mode = blend;
        list.push_mesh(mesh);
        renderer
            .render(
                target.view(),
                target.format(),
                settings().with_clear_color(Rgba::new(grey, grey, grey, 1.0)),
                &list,
            )
            .expect("render should succeed");
        let image = target.read_pixels(&gpu).expect("read-back should succeed");
        assert_near(pixel(&image, 32, 32), want, &format!("{blend:?}"));
    }
}

#[test]
fn two_textured_masks_do_not_leak_into_each_other_or_the_next_frame() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    let mut list = RenderList::new();
    let left = textured(&mut list, &[(Vec2::ZERO, LEFT, HALF)]);
    let right = textured(&mut list, &[(Vec2::new(32.0, 0.0), FULL, OPAQUE)]);
    list.push_mesh(clipped(left, Vec2::ZERO, Vec2::new(64.0, 32.0), false));
    list.push_mesh(clipped(right, Vec2::new(0.0, 32.0), FULL, false));
    let image = render(&gpu, &mut renderer, &target, &list);
    assert_alpha(&image, 8, 48, 128);
    assert_alpha(&image, 48, 48, 0);
    assert_alpha(&image, 8, 16, 0);
    assert_alpha(&image, 48, 16, 255);

    // The last coverage drawn was the right half; the next frame must not see it.
    let mut next = RenderList::new();
    let id = textured(&mut next, &[(Vec2::ZERO, LEFT, HALF)]);
    next.push_mesh(clipped(id, Vec2::ZERO, FULL, false));
    let image = render(&gpu, &mut renderer, &target, &next);
    assert_alpha(&image, 8, 32, 128);
    assert_alpha(&image, 48, 32, 0);
}

#[test]
fn masks_sharing_a_coverage_target_draw_as_each_does_alone() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    // Five masks of the full height, each with its own spread across the width.
    // A second layer over the upper half blends into what the channel holds.
    let spans =
        [(0.0, 24.0, OPAQUE), (8.0, 40.0, HALF), (16.0, 48.0, QUARTER), (32.0, 64.0, OPAQUE), (4.0, 60.0, HALF)];
    // One strip per mesh, so no mesh hides another. Masks 0 and 3 do not meet and share a
    // channel, as do 1 and 4, whose strips are apart, and mask 0 is used again.
    let strips = [(0, false), (1, true), (2, false), (3, false), (0, false), (4, false)];
    let frame = |renderer: &mut Renderer, only: Option<usize>| {
        let mut list = RenderList::new();
        let masks = spans.map(|(left, right, page)| {
            let (from, to) = (Vec2::new(left, 0.0), Vec2::new(right, 64.0));
            textured(&mut list, &[(from, to, page), (from, Vec2::new(right, 35.0), HALF)])
        });
        for (i, &(mask, inverted)) in strips.iter().enumerate() {
            if only.is_none_or(|only| only == i) {
                let y = i as f32 * 10.0;
                list.push_mesh(clipped(masks[mask], Vec2::new(0.0, y), Vec2::new(64.0, y + 10.0), inverted));
            }
        }
        render(&gpu, renderer, &target, &list)
    };
    let together = frame(&mut renderer, None);
    let mut alone = vec![0u8; together.pixels.len()];
    for i in 0..strips.len() {
        let image = frame(&mut renderer, Some(i));
        assert!(image.pixels.iter().any(|&v| v != 0), "strip {i} draws something");
        alone.iter_mut().zip(&image.pixels).for_each(|(a, &v)| *a = (*a).max(v));
    }
    let differs = together.pixels.iter().zip(&alone).position(|(a, b)| a != b);
    assert_eq!(differs.map(|at| (at / 4 % 64, at / 4 / 64)), None, "first pixel that differs");
}

#[test]
fn more_masks_on_one_spot_than_there_are_channels_take_turns() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    // Each mask is narrower than the one before, and all of them lie on the middle. The
    // fifth needs the target anew, and so does the first when it is used again after it.
    let mut list = RenderList::new();
    let ids: Vec<_> = (0..5)
        .map(|i| {
            let edge = i as f32 * 4.0;
            textured(&mut list, &[(Vec2::new(edge, 0.0), Vec2::new(64.0 - edge, 64.0), OPAQUE)])
        })
        .collect();
    let draws = [0, 1, 2, 3, 4, 0];
    for (bit, &mask) in draws.iter().enumerate() {
        // Every mesh adds a bit of its own.
        let grey = (1 << bit) as f32 / 255.0;
        let mut mesh = clipped(ids[mask], Vec2::ZERO, FULL, false);
        (mesh.color, mesh.blend_mode) = (Rgba::new(grey, grey, grey, 1.0), BlendMode::Additive);
        list.push_mesh(mesh);
    }
    let black = settings().with_clear_color(Rgba::new(0.0, 0.0, 0.0, 1.0));
    let stats = renderer.render(target.view(), target.format(), black, &list).expect("render should succeed");
    assert_eq!(stats.draw_calls, 12, "six meshes, five masks and the first of them again");
    let image = target.read_pixels(&gpu).expect("read-back should succeed");
    for x in 0..64 {
        let inside = |mask: u32| (mask * 4..64 - mask * 4).contains(&x);
        let want: u8 = draws.iter().zip(0..).filter(|(&mask, _)| inside(mask as u32)).map(|(_, bit)| 1 << bit).sum();
        assert_eq!(pixel(&image, x, 32)[0], want, "column {x}");
    }
}

#[test]
fn masks_beside_each_other_share_a_channel_without_showing_each_other() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    // Eight columns of 8 pixels, each a mask of its own, and every mesh as wide as the
    // target. Row by row each mesh shows its own column only, and the last one all but.
    for (masks, inverted) in [(8, false), (4, true)] {
        let mut list = RenderList::new();
        let ids: Vec<_> = (0..masks)
            .map(|i| {
                let x = i as f32 * 8.0;
                textured(&mut list, &[(Vec2::new(x, 0.0), Vec2::new(x + 8.0, 64.0), OPAQUE)])
            })
            .collect();
        for (i, &id) in ids.iter().enumerate() {
            let y = i as f32 * 8.0;
            let last = i + 1 == ids.len();
            list.push_mesh(clipped(id, Vec2::new(0.0, y), Vec2::new(64.0, y + 8.0), inverted && last));
        }
        list.push_mesh(quad(Vec2::new(0.0, 0.0), Vec2::new(1.0, 64.0), Rgba::WHITE, BlendMode::Normal));
        let image = render(&gpu, &mut renderer, &target, &list);
        for row in 0..masks {
            for x in 0..64 {
                let own = x / 8 == row;
                let shows = x == 0 || if inverted && row + 1 == masks { !own } else { own };
                assert_alpha(&image, x, 63 - row * 8 - 4, if shows { 255 } else { 0 });
            }
        }
    }
}

#[test]
fn mask_layers_can_sample_different_pages() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    let mut list = RenderList::new();
    let id = textured(&mut list, &[(Vec2::ZERO, LEFT, HALF), (Vec2::new(16.0, 0.0), FULL, QUARTER)]);
    list.push_mesh(clipped(id, Vec2::ZERO, FULL, false));
    let image = render(&gpu, &mut renderer, &target, &list);
    assert_alpha(&image, 8, 32, 128);
    assert_alpha(&image, 24, 32, 160); // 1 - (127/255)(191/255)
    assert_alpha(&image, 48, 32, 64);
}

#[test]
fn an_outline_mask_and_a_textured_mask_share_a_frame() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    let mut list = RenderList::new();
    let outline = list.push_mask(vec![Vec2::ZERO, Vec2::new(32.0, 0.0), LEFT, Vec2::new(0.0, 64.0)]);
    let soft = textured(&mut list, &[(Vec2::new(32.0, 0.0), FULL, HALF)]);
    list.push_mesh(clipped(outline, Vec2::ZERO, Vec2::new(64.0, 16.0), false));
    list.push_mesh(clipped(soft, Vec2::new(0.0, 32.0), FULL, false));
    list.push_mesh(clipped(outline, Vec2::new(0.0, 16.0), Vec2::new(64.0, 32.0), false));
    let image = render(&gpu, &mut renderer, &target, &list);
    for y in [40, 56] {
        assert_alpha(&image, 8, y, 255);
        assert_alpha(&image, 48, y, 0);
    }
    assert_alpha(&image, 8, 16, 0);
    assert_alpha(&image, 48, 16, 128);
}

#[test]
fn only_a_textured_mask_builds_the_coverage_pipeline_and_its_target_follows_a_resize() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    let mut outline = RenderList::new();
    let id = outline.push_mask(vec![Vec2::ZERO, Vec2::new(64.0, 0.0), FULL]);
    outline.push_mesh(clipped(id, Vec2::ZERO, FULL, false));
    render(&gpu, &mut renderer, &target, &outline);
    assert_eq!(renderer.pipelines().compiled_count(), 2, "stencil and clipped mesh only");

    for (w, h) in [(64u32, 32u32), (128, 64), (16, 48)] {
        let target = OffscreenTarget::new(&gpu, w, h).expect("target should be creatable");
        let (full, half) = (Vec2::new(w as f32, h as f32), Vec2::new(w as f32 / 2.0, h as f32 / 2.0));
        let settings = FrameSettings::new(Viewport::new(w, h), Camera::new(half, 1.0));
        let mut list = RenderList::new();
        // The lower left quarter.
        let id = textured(&mut list, &[(Vec2::ZERO, half, HALF)]);
        list.push_mesh(clipped(id, Vec2::ZERO, full, false));
        renderer.render(target.view(), target.format(), settings, &list).expect("render should succeed");
        let image = target.read_pixels(&gpu).expect("read-back should succeed");
        assert_alpha(&image, w / 4, h * 3 / 4, 128);
        assert_alpha(&image, w / 4, h / 4, 0);
        assert_alpha(&image, w * 3 / 4, h * 3 / 4, 0);
    }
}

#[test]
fn unmasked_meshes_and_repeats_share_the_pass_of_a_mask() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    // An outline drawn twice in one pass would cancel itself.
    for (outline, inside) in [(false, 128), (true, 255)] {
        let mut list = RenderList::new();
        let id = if outline {
            list.push_mask(quad(Vec2::ZERO, FULL, Rgba::WHITE, BlendMode::Normal).vertices)
        } else {
            textured(&mut list, &[(Vec2::ZERO, FULL, HALF)])
        };
        for i in 0..4 {
            let x = i as f32 * 16.0;
            let mut mesh = clipped(id, Vec2::new(x, 0.0), Vec2::new(x + 16.0, 64.0), false);
            mesh.clipping_mask = (i % 2 == 1).then_some(id);
            mesh.z_order = i;
            list.push_mesh(mesh);
        }
        let stats = renderer.render(target.view(), target.format(), settings(), &list).expect("render should succeed");
        assert_eq!(stats.draw_calls, 5, "the mask once, and four meshes");
        let image = target.read_pixels(&gpu).expect("read-back should succeed");
        for (x, want) in [(8, 255), (24, inside), (40, 255), (56, inside)] {
            assert_alpha(&image, x, 32, want);
        }
    }
}

#[test]
fn a_mask_page_that_was_never_uploaded_is_counted() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    let mut list = RenderList::new();
    let id = textured(&mut list, &[(Vec2::ZERO, FULL, TextureId(9))]);
    list.push_mesh(clipped(id, Vec2::ZERO, FULL, false));
    let stats = renderer.render(target.view(), target.format(), settings(), &list).expect("render should succeed");
    assert_eq!(stats.missing_textures, 1);
    assert_alpha(&target.read_pixels(&gpu).expect("read-back should succeed"), 32, 32, 0);
}

#[test]
fn a_textured_mask_with_no_triangles_covers_nothing() {
    let Some(gpu) = gpu() else { return };
    let (mut renderer, target) = setup_masks(&gpu);
    // m = 0: a normal mesh vanishes, an inverted one is whole.
    for (inverted, want) in [(false, 0), (true, 255)] {
        let mut list = RenderList::new();
        let mut mask = list.take_mask();
        mask.push_layer(&[], &[], &[], HALF);
        let id = list.push_mask_shape(mask);
        list.push_mesh(clipped(id, Vec2::ZERO, FULL, inverted));
        assert_alpha(&render(&gpu, &mut renderer, &target, &list), 32, 32, want);
    }
}
