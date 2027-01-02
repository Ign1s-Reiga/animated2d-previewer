//! Texture pages: decoding, upload, and the cache the renderer looks them up in.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use a2d_core::ir::atlas::{TextureFilter, TextureWrap};
use a2d_core::TextureId;

use crate::gpu::{GpuContext, RenderError};

/// Raw pixels ready for upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba8Image {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, row-major, non-premultiplied unless the
    /// source page said otherwise.
    pub pixels: Vec<u8>,
}

impl Rgba8Image {
    /// A solid single-colour image, for placeholders and tests.
    pub fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Rgba8Image {
        Rgba8Image { width, height, pixels: rgba.repeat((width * height) as usize) }
    }

    /// A stable content hash, for spotting that a rendered frame changed.
    ///
    /// FNV-1a: not cryptographic, but deterministic across platforms and runs,
    /// which is the only property a regression baseline needs.
    pub fn fingerprint(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in self.width.to_le_bytes().iter().chain(&self.height.to_le_bytes()).chain(&self.pixels) {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    /// Compares two images pixel by pixel.
    ///
    /// Returns `None` when the sizes differ, since there is no meaningful
    /// per-pixel comparison to make.
    pub fn diff(&self, other: &Rgba8Image) -> Option<ImageDiff> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let mut max_channel_delta = 0u8;
        let mut differing_pixels = 0usize;
        for (a, b) in self.pixels.chunks_exact(4).zip(other.pixels.chunks_exact(4)) {
            let delta = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
            if delta > 0 {
                differing_pixels += 1;
                max_channel_delta = max_channel_delta.max(delta);
            }
        }
        Some(ImageDiff { max_channel_delta, differing_pixels, total_pixels: (self.width * self.height) as usize })
    }

    fn validate(&self, label: &str) -> Result<(), RenderError> {
        if self.width == 0 || self.height == 0 {
            return Err(RenderError::Texture {
                label: label.to_string(),
                message: format!("zero-sized image ({}x{})", self.width, self.height),
            });
        }
        let expected = self.width as usize * self.height as usize * 4;
        if self.pixels.len() != expected {
            return Err(RenderError::Texture {
                label: label.to_string(),
                message: format!(
                    "{} bytes for a {}x{} RGBA image, expected {expected}",
                    self.pixels.len(),
                    self.width,
                    self.height
                ),
            });
        }
        Ok(())
    }
}

/// The longest side a decoded page may have: the largest texture Direct3D 12
/// takes.
const MAX_PAGE_SIDE: u32 = 16_384;

/// The most pixels the pages of one character may have together: two of the
/// largest size, 2 GB before the copies made for drawing. The most among 1,569 real characters is a tenth of it.
const MAX_PIXELS: u64 = 2 * (MAX_PAGE_SIDE as u64).pow(2);

/// Decodes the pages of one character, several at a time. `page` gives the file
/// of each and a label for it, or nothing where there is none.
///
/// A small file can unpack to a thousand times its size, and a package can list
/// it any number of times, so a page that would take the character over
/// [`MAX_PIXELS`] is refused before it is decoded.
pub fn decode_pages<'a, T>(
    pages: &'a [T],
    page: impl Fn(&'a T) -> Option<(&'a [u8], &'a str)>,
) -> Vec<Option<Result<Rgba8Image, RenderError>>> {
    decode_within(MAX_PIXELS, pages, page)
}

fn decode_within<'a, T>(
    limit: u64,
    pages: &'a [T],
    page: impl Fn(&'a T) -> Option<(&'a [u8], &'a str)>,
) -> Vec<Option<Result<Rgba8Image, RenderError>>> {
    let mut left = limit;
    let pages: Vec<_> = pages
        .iter()
        .map(|p| {
            let (bytes, label) = page(p)?;
            // A file without a readable header fails on its own.
            let size = png::Decoder::new(std::io::Cursor::new(bytes)).read_header_info().map_or((0, 0), |i| i.size());
            let pixels = u64::from(size.0) * u64::from(size.1);
            let fits = pixels <= left;
            if fits {
                left -= pixels;
            }
            Some((bytes, label, fits))
        })
        .collect();
    a2d_core::parallel_map(&pages, |page| {
        let (bytes, label, fits) = (*page)?;
        Some(if fits {
            decode_png(bytes, label)
        } else {
            let message = format!("the pages of this character have more than {limit} pixels together");
            Err(RenderError::ImageDecode { label: label.to_string(), message })
        })
    })
}

/// Decodes a PNG into RGBA8.
///
/// Paletted, greyscale and 16-bit sources are all normalised up to 8-bit RGBA,
/// so the renderer only ever deals with one layout. PNG is the only format
/// handled here on purpose: it is what every target export uses, and a general
/// image library would be far more dependency than one format needs.
pub fn decode_png(bytes: &[u8], label: &str) -> Result<Rgba8Image, RenderError> {
    let fail = |message: String| RenderError::ImageDecode { label: label.to_string(), message };

    // png 0.18 needs `Read + Seek`; a slice supplies only `Read`.
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    // `normalize_to_color8` collapses 16-bit and sub-byte depths; `ALPHA`
    // synthesises an opaque alpha channel when the source has none.
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);

    let mut reader = decoder.read_info().map_err(|e| fail(e.to_string()))?;
    // The header alone sets the buffer's size, so check it before allocating.
    let (width, height) = reader.info().size();
    if width.max(height) > MAX_PAGE_SIDE {
        return Err(fail(format!("{width}x{height} is larger than {MAX_PAGE_SIDE} pixels a side")));
    }
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| fail("image dimensions overflow the addressable buffer size".into()))?;
    let mut buffer = vec![0u8; size];
    let info = reader.next_frame(&mut buffer).map_err(|e| fail(e.to_string()))?;

    buffer.truncate(info.buffer_size());
    // `ALPHA` adds an alpha channel but does not widen grey to RGB, so a
    // greyscale page arrives as two channels and still has to be expanded.
    // Real exports do ship greyscale masks, so this is not a defensive branch.
    let pixels = match info.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::GrayscaleAlpha => buffer.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Rgb => buffer.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => buffer.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        // Paletted images are expanded by `normalize_to_color8`; reaching here
        // means the decoder declined the transformation, and guessing at the
        // layout would produce a mis-sized upload.
        other => return Err(fail(format!("unsupported colour type after normalisation: {other:?}"))),
    };

    let image = Rgba8Image { width: info.width, height: info.height, pixels };
    image.validate(label)?;
    Ok(image)
}

/// Encodes an image as a PNG.
///
/// Used to write rendered frames out, so a failing visual regression can be
/// looked at rather than only reported as a changed number.
pub fn encode_png(image: &Rgba8Image) -> Result<Vec<u8>, RenderError> {
    image.validate("encoded image")?;
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| RenderError::ImageDecode { label: "encoded image".into(), message: e.to_string() })?;
        writer
            .write_image_data(&image.pixels)
            .map_err(|e| RenderError::ImageDecode { label: "encoded image".into(), message: e.to_string() })?;
    }
    Ok(out)
}

/// How two renders of the same frame differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDiff {
    /// Largest absolute difference on any single channel.
    pub max_channel_delta: u8,
    pub differing_pixels: usize,
    pub total_pixels: usize,
}

impl ImageDiff {
    pub fn is_identical(&self) -> bool {
        self.differing_pixels == 0
    }

    /// Whether the difference is within a per-channel tolerance.
    ///
    /// Spec §17.3 asks for a tolerance rather than exact equality because
    /// rasterisation differs by a least significant bit across drivers, and a
    /// test that fails on a driver update tells you nothing useful.
    pub fn within(&self, tolerance: u8) -> bool {
        self.max_channel_delta <= tolerance
    }
}

impl std::fmt::Display for ImageDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} of {} pixels differ, worst channel delta {}",
            self.differing_pixels, self.total_pixels, self.max_channel_delta
        )
    }
}

/// How a page should be sampled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SamplerConfig {
    pub min_filter: TextureFilter,
    pub mag_filter: TextureFilter,
    pub u_wrap: TextureWrap,
    pub v_wrap: TextureWrap,
}

/// For a page whose source names no filter: smooth at any size.
impl Default for SamplerConfig {
    fn default() -> Self {
        SamplerConfig {
            min_filter: TextureFilter::MipMapLinearLinear,
            mag_filter: TextureFilter::Linear,
            u_wrap: TextureWrap::ClampToEdge,
            v_wrap: TextureWrap::ClampToEdge,
        }
    }
}

/// Maps an atlas filter onto the GPU filter within one level.
fn filter_mode(filter: TextureFilter) -> wgpu::FilterMode {
    match filter {
        TextureFilter::Nearest | TextureFilter::MipMapNearestNearest | TextureFilter::MipMapNearestLinear => {
            wgpu::FilterMode::Nearest
        }
        _ => wgpu::FilterMode::Linear,
    }
}

/// The GPU filter between mip levels, or `None` for a filter that uses only the
/// page itself. `Linear` gets levels although it names none: a page drawn small
/// would break into dots.
fn mip_filter(filter: TextureFilter) -> Option<wgpu::FilterMode> {
    match filter {
        TextureFilter::Nearest => None,
        TextureFilter::MipMapNearestNearest | TextureFilter::MipMapLinearNearest => Some(wgpu::FilterMode::Nearest),
        _ => Some(wgpu::FilterMode::Linear),
    }
}

/// `image` with its colours scaled by their alpha. Averaging and sampling mix
/// neighbours, and unscaled, whatever a transparent texel happens to store
/// would tint every edge.
fn premultiply(image: &Rgba8Image) -> Rgba8Image {
    // Whole texels into a new buffer: the compiler turns this form into vector
    // code, which is twice as fast as scaling in place.
    let mut pixels = vec![0; image.pixels.len()];
    for (to, from) in pixels.chunks_exact_mut(4).zip(image.pixels.chunks_exact(4)) {
        let alpha = u32::from(from[3]);
        let scaled = |colour: u8| ((u32::from(colour) * alpha + 127) / 255) as u8;
        to.copy_from_slice(&[scaled(from[0]), scaled(from[1]), scaled(from[2]), from[3]]);
    }
    Rgba8Image { pixels, ..*image }
}

/// The next mip level: `image` at half its size, each pixel the mean of four.
/// An odd side drops its last row or column.
fn half_size(image: &Rgba8Image) -> Rgba8Image {
    let (w, h) = (image.width as usize, image.height as usize);
    let (width, height) = ((w / 2).max(1), (h / 2).max(1));
    let mut pixels = vec![0; width * height * 4];
    // Two texels side by side, or the only one of a page one texel wide.
    let pairs = |y: usize| image.pixels[y.min(h - 1) * w * 4..][..w * 4].chunks_exact(w.min(2) * 4);
    for (y, row) in pixels.chunks_exact_mut(width * 4).enumerate() {
        for ((to, top), bottom) in row.chunks_exact_mut(4).zip(pairs(y * 2)).zip(pairs(y * 2 + 1)) {
            let right = top.len() - 4;
            for channel in 0..4 {
                let four = [top[channel], top[right + channel], bottom[channel], bottom[right + channel]];
                to[channel] = ((four.map(u16::from).iter().sum::<u16>() + 2) / 4) as u8;
            }
        }
    }
    Rgba8Image { width: width as u32, height: height as u32, pixels }
}

/// After this long, an upload of several pages no longer waits for the GPU.
const UPLOAD_WAIT: Duration = Duration::from_secs(1);

/// The colour of a page that is not there: obvious on sight, where a
/// plausible-looking grey would blend in.
const MISSING: [u8; 4] = [255, 0, 255, 255];

/// A page as the GPU gets it: premultiplied, whichever way it came, followed by
/// its smaller copies if its filter uses any. Making one takes most of the work
/// of an upload and no GPU, so it can be done on any thread.
#[derive(Debug)]
pub struct PreparedPage {
    label: String,
    levels: Vec<Rgba8Image>,
    sampler: SamplerConfig,
}

impl PreparedPage {
    pub fn new(
        label: &str,
        image: &Rgba8Image,
        premultiplied_alpha: bool,
        sampler: SamplerConfig,
    ) -> Result<PreparedPage, RenderError> {
        image.validate(label)?;
        let mut levels = vec![if premultiplied_alpha { image.clone() } else { premultiply(image) }];
        if mip_filter(sampler.min_filter).is_some() {
            while let Some(last) = levels.last().filter(|last| last.width.max(last.height) > 1) {
                levels.push(half_size(last));
            }
        }
        Ok(PreparedPage { label: label.to_string(), levels, sampler })
    }

    /// Takes the slot of a page that has no image.
    pub fn placeholder(label: &str) -> PreparedPage {
        let levels = vec![Rgba8Image::solid(2, 2, MISSING)];
        PreparedPage { label: label.to_string(), levels, sampler: SamplerConfig::default() }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// Gives up the pixels, after which the page cannot be uploaded again.
    pub fn release(&mut self) {
        self.levels = Vec::new();
    }

    /// The page and its smaller copies as `gpu` gets them: without those that are
    /// too large for it, unless there is no smaller one.
    fn levels(&self, gpu: &GpuContext) -> &[Rgba8Image] {
        let fits = |level: &Rgba8Image| level.width.max(level.height) <= gpu.largest_page;
        &self.levels[self.levels.iter().position(fits).unwrap_or(0)..]
    }

    /// Whether `gpu` takes the page. The device would panic instead of refusing.
    fn check(&self, gpu: &GpuContext) -> Result<(), RenderError> {
        let max_side = gpu.device.limits().max_texture_dimension_2d;
        let message = match self.levels(gpu).first() {
            None => "its pixels were released".to_string(),
            Some(page) if page.width.max(page.height) > max_side => {
                format!("{}x{} is larger than this GPU's {max_side} pixels a side", page.width, page.height)
            }
            Some(_) => return Ok(()),
        };
        Err(RenderError::Texture { label: self.label.clone(), message })
    }
}

fn address_mode(wrap: TextureWrap) -> wgpu::AddressMode {
    match wrap {
        TextureWrap::Repeat => wgpu::AddressMode::Repeat,
        TextureWrap::MirroredRepeat => wgpu::AddressMode::MirrorRepeat,
        TextureWrap::ClampToEdge => wgpu::AddressMode::ClampToEdge,
    }
}

fn size(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d { width, height, depth_or_array_layers: 1 }
}

fn new_texture(gpu: &GpuContext, label: &str, size: wgpu::Extent3d, levels: u32) -> wgpu::Texture {
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        // Not Srgb: the shader must see the stored values. See shader.wgsl.
        format: wgpu::TextureFormat::Rgba8Unorm,
        // Nothing is ever drawn into a page. But wgpu clears one that is sent
        // in parts, and only on a render target does it do so without
        // copying zeros all over it, which held up a frame for 0.3 s.
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

/// One uploaded page.
#[derive(Debug)]
pub struct GpuTexture {
    pub width: u32,
    pub height: u32,
    texture: wgpu::Texture,
    sampler: SamplerConfig,
    bind_group: wgpu::BindGroup,
}

impl GpuTexture {
    pub(crate) fn bind_group(&self) -> &wgpu::BindGroup {
        &self.bind_group
    }
}

/// Texture pages, indexed by the [`TextureId`] the runtime emits.
///
/// Ids are assigned in upload order, which matches manifest order, so a package
/// uploaded front to back gets exactly the ids its meshes reference.
#[derive(Debug)]
pub struct TextureCache {
    layout: wgpu::BindGroupLayout,
    textures: Vec<GpuTexture>,
    samplers: HashMap<SamplerConfig, wgpu::Sampler>,
    /// Stands in for any page that failed to decode, so one bad file degrades
    /// to a visible placeholder instead of dropping the character.
    fallback: Option<TextureId>,
}

impl TextureCache {
    pub(crate) fn new(gpu: &GpuContext) -> TextureCache {
        let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("a2d texture page"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        TextureCache { layout, textures: Vec::new(), samplers: HashMap::new(), fallback: None }
    }

    pub(crate) fn layout(&self) -> &wgpu::BindGroupLayout {
        &self.layout
    }

    pub fn len(&self) -> usize {
        self.textures.len()
    }

    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }

    pub fn get(&self, id: TextureId) -> Option<&GpuTexture> {
        self.textures.get(id.0 as usize)
    }

    /// Resolves an id, falling back to the placeholder when it is out of range.
    pub(crate) fn resolve(&self, id: TextureId) -> Option<&GpuTexture> {
        self.get(id).or_else(|| self.fallback.and_then(|f| self.get(f)))
    }

    /// Puts `pages` and the placeholder in place of what is held. On an error
    /// the old textures stay.
    pub fn replace_all(&mut self, gpu: &GpuContext, pages: &[PreparedPage]) -> Result<(), RenderError> {
        let mut upload = self.begin_upload(gpu, pages)?;
        // The queue holds a copy of each page until the GPU has read it. Waiting for
        // that kept 220 MB less in use for three pages of 4096 pixels (Direct3D 12).
        // Only memory depends on it, so a GPU that takes long is not waited for, and
        // `PollType::Wait` could block for a minute.
        let deadline = Instant::now() + UPLOAD_WAIT;
        while !upload.go_on(gpu, pages, usize::MAX) {
            gpu.queue.submit([]);
            let read = || gpu.device.poll(wgpu::PollType::Poll).is_ok_and(|status| status.is_queue_empty());
            while !read() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.finish_upload(gpu, upload)
    }

    /// Begins to upload `pages` beside the textures held, which stay in use
    /// until [`TextureCache::finish_upload`].
    pub fn begin_upload(&self, gpu: &GpuContext, pages: &[PreparedPage]) -> Result<TextureUpload, RenderError> {
        pages.iter().try_for_each(|page| page.check(gpu))?;
        let (layout, samplers) = (self.layout.clone(), self.samplers.clone());
        let textures = TextureCache { layout, textures: Vec::new(), samplers, fallback: None };
        Ok(TextureUpload { textures, page: PageUpload::default() })
    }

    /// Puts what was uploaded, and the placeholder, in place of what is held.
    pub fn finish_upload(&mut self, gpu: &GpuContext, upload: TextureUpload) -> Result<(), RenderError> {
        let mut textures = upload.textures;
        // The placeholder goes after the pages, so their slots stay put: a mesh
        // naming a page past the list is drawn like a missing one instead of
        // vanishing.
        textures.install_fallback(gpu)?;
        *self = textures;
        Ok(())
    }

    /// Uploads an image and returns the id assigned to it.
    pub fn upload(
        &mut self,
        gpu: &GpuContext,
        label: &str,
        image: &Rgba8Image,
        premultiplied_alpha: bool,
        sampler: SamplerConfig,
    ) -> Result<TextureId, RenderError> {
        self.upload_page(gpu, &PreparedPage::new(label, image, premultiplied_alpha, sampler)?)
    }

    fn upload_page(&mut self, gpu: &GpuContext, page: &PreparedPage) -> Result<TextureId, RenderError> {
        page.check(gpu)?;
        let id = TextureId(self.textures.len() as u32);
        let mut begun = PageUpload::default();
        while !self.upload_part(gpu, page, &mut begun, usize::MAX) {}
        Ok(id)
    }

    /// Uploads the next rows of `page`, worth `bytes` but one at least. The last
    /// ones make it the next texture, and `begun` is then ready for another page.
    /// Returns whether they were the last.
    fn upload_part(&mut self, gpu: &GpuContext, page: &PreparedPage, begun: &mut PageUpload, bytes: usize) -> bool {
        let levels = page.levels(gpu);
        let Some(image) = levels.first() else { return true };
        let texture = begun
            .texture
            .get_or_insert_with(|| new_texture(gpu, &page.label, size(image.width, image.height), levels.len() as u32));

        let mut left = bytes;
        while let Some(level) = levels.get(begun.level) {
            if left == 0 {
                return false;
            }
            let row_bytes = level.width as usize * 4;
            let rows = (left / row_bytes).clamp(1, level.height as usize - begun.row);
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: begun.level as u32,
                    origin: wgpu::Origin3d { x: 0, y: begun.row as u32, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &level.pixels[begun.row * row_bytes..][..rows * row_bytes],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes as u32),
                    rows_per_image: Some(rows as u32),
                },
                size(level.width, rows as u32),
            );
            left = left.saturating_sub(rows * row_bytes);
            begun.row += rows;
            if begun.row == level.height as usize {
                (begun.level, begun.row) = (begun.level + 1, 0);
            }
        }

        let texture = texture.clone();
        let page = self.bind(gpu, texture, page.sampler);
        self.textures.push(page);
        *begun = PageUpload::default();
        true
    }

    /// Makes `texture` ready to be drawn from.
    fn bind(&mut self, gpu: &GpuContext, texture: wgpu::Texture, config: SamplerConfig) -> GpuTexture {
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = self.sampler(gpu, config);
        let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("a2d texture page"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        GpuTexture { width: texture.width(), height: texture.height(), texture, sampler: config, bind_group }
    }

    /// Puts a smaller copy in place of each page that is larger than
    /// `gpu.largest_page`, if it has any. The GPU holds them already, so the page
    /// need not be read again. The result is the same as uploading it with that limit.
    pub fn shrink(&mut self, gpu: &GpuContext) {
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        for at in 0..self.textures.len() {
            let (from, sampler) = (self.textures[at].texture.clone(), self.textures[at].sampler);
            let levels = from.mip_level_count();
            let level_size = |level| from.size().mip_level_size(level, wgpu::TextureDimension::D2);
            let fits = |level: &u32| level_size(*level).width.max(level_size(*level).height) <= gpu.largest_page;
            let Some(first) = (0..levels).find(fits).filter(|first| *first > 0) else { continue };
            let to = new_texture(gpu, "a2d texture page", level_size(first), levels - first);
            for level in first..levels {
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo { mip_level: level, ..from.as_image_copy() },
                    wgpu::TexelCopyTextureInfo { mip_level: level - first, ..to.as_image_copy() },
                    level_size(level),
                );
            }
            self.textures[at] = self.bind(gpu, to, sampler);
        }
        gpu.queue.submit([encoder.finish()]);
    }

    /// Uploads a page from encoded PNG bytes.
    pub fn upload_png(
        &mut self,
        gpu: &GpuContext,
        label: &str,
        png_bytes: &[u8],
        premultiplied_alpha: bool,
        sampler: SamplerConfig,
    ) -> Result<TextureId, RenderError> {
        let image = decode_png(png_bytes, label)?;
        self.upload(gpu, label, &image, premultiplied_alpha, sampler)
    }

    /// Installs a placeholder used for any page that could not be uploaded.
    pub fn install_fallback(&mut self, gpu: &GpuContext) -> Result<TextureId, RenderError> {
        let id = self.upload_page(gpu, &PreparedPage::placeholder("missing texture placeholder"))?;
        self.fallback = Some(id);
        Ok(id)
    }

    pub fn fallback(&self) -> Option<TextureId> {
        self.fallback
    }

    /// Returns a cached sampler, creating it on first use.
    ///
    /// Cloned rather than borrowed: a `wgpu::Sampler` is a handle, so cloning
    /// is cheap, and returning a borrow tied to `&mut self` would stop the
    /// caller reading `self.layout` in the same expression.
    fn sampler(&mut self, gpu: &GpuContext, config: SamplerConfig) -> wgpu::Sampler {
        self.samplers
            .entry(config)
            .or_insert_with(|| {
                let filters = [filter_mode(config.mag_filter), filter_mode(config.min_filter)];
                let mipmap_filter = mip_filter(config.min_filter).unwrap_or_default();
                // Only a sampler that smooths everywhere may ask for more than 1.
                let smooth = filters == [wgpu::FilterMode::Linear; 2] && mipmap_filter == wgpu::FilterMode::Linear;
                gpu.device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("a2d page sampler"),
                    address_mode_u: address_mode(config.u_wrap),
                    address_mode_v: address_mode(config.v_wrap),
                    address_mode_w: wgpu::AddressMode::ClampToEdge,
                    mag_filter: filters[0],
                    min_filter: filters[1],
                    mipmap_filter,
                    // Keeps a page squashed in one direction from blurring in the other.
                    anisotropy_clamp: if smooth { 4 } else { 1 },
                    ..Default::default()
                })
            })
            .clone()
    }
}

/// How far the upload of one page has come.
#[derive(Debug, Default)]
struct PageUpload {
    texture: Option<wgpu::Texture>,
    level: usize,
    row: usize,
}

/// Pages on their way to the GPU, a part at a time, so that frames can be drawn
/// in between.
#[derive(Debug)]
pub struct TextureUpload {
    textures: TextureCache,
    page: PageUpload,
}

impl TextureUpload {
    /// Uploads the next part of `pages`, which are the ones it began with: about
    /// `bytes`, and never of two pages. Returns whether nothing is left.
    pub fn go_on(&mut self, gpu: &GpuContext, pages: &[PreparedPage], bytes: usize) -> bool {
        if let Some(page) = pages.get(self.textures.len()) {
            self.textures.upload_part(gpu, page, &mut self.page, bytes);
        }
        self.textures.len() >= pages.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a valid PNG so decoding is tested against a real file rather than
    /// a header. Mirrors the fixture builder in the CLI's test support module.
    fn png(width: u32, height: u32, color_type: png::ColorType) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(color_type);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("header should write");
            let channels = match color_type {
                png::ColorType::Grayscale => 1,
                png::ColorType::Rgb => 3,
                png::ColorType::GrayscaleAlpha => 2,
                _ => 4,
            };
            let data: Vec<u8> = (0..(width * height) as usize * channels).map(|i| (i % 251) as u8).collect();
            writer.write_image_data(&data).expect("image data should write");
        }
        out
    }

    #[test]
    fn a_page_larger_than_any_texture_is_refused_before_it_is_decoded() {
        let page = |w, h| decode_png(&png(w, h, png::ColorType::Grayscale), "page");
        assert_eq!(page(MAX_PAGE_SIDE, 1).unwrap().width, MAX_PAGE_SIDE);
        for (w, h) in [(MAX_PAGE_SIDE + 1, 1), (1, MAX_PAGE_SIDE + 1)] {
            let e = page(w, h).unwrap_err().to_string();
            assert!(e.contains(&format!("{w}x{h} is larger than 16384")), "{e}");
        }
        // Only a header: decoding it would first ask for 40 GB.
        let mut huge = Vec::new();
        let mut encoder = png::Encoder::new(&mut huge, 100_000, 100_000);
        encoder.set_color(png::ColorType::Rgba);
        encoder.write_header().unwrap().write_chunk(png::chunk::IDAT, &[]).unwrap();
        let e = decode_png(&huge, "page").unwrap_err().to_string();
        assert!(e.contains("100000x100000 is larger"), "{e}");
    }

    #[test]
    fn a_page_that_takes_all_together_over_the_limit_is_refused() {
        let files = [Some(png(4, 2, png::ColorType::Rgba)), None, Some(b"no image".to_vec())];
        let listed = [0, 1, 2, 0, 0];
        let fits = |limit| -> Vec<Option<bool>> {
            let decoded = decode_within(limit, &listed, |&i| files[i].as_deref().map(|bytes| (bytes, "page")));
            decoded.into_iter().map(|d| d.map(|d| d.is_ok())).collect()
        };
        assert_eq!(fits(24), [Some(true), None, Some(false), Some(true), Some(true)]);
        assert_eq!(fits(23), [Some(true), None, Some(false), Some(true), Some(false)]);
        // A smaller one behind it may still fit.
        let (wide, small) = (png(8, 8, png::ColorType::Rgba), png(1, 1, png::ColorType::Rgba));
        let decoded = decode_within(63, &[&wide, &small], |f| Some((f.as_slice(), "page")));
        let e = decoded[0].as_ref().unwrap().as_ref().unwrap_err().to_string();
        assert!(e.contains("more than 63 pixels together"), "{e}");
        assert!(decoded[1].as_ref().unwrap().is_ok());
    }

    #[test]
    fn an_rgba_png_decodes_to_its_declared_size() {
        let image = decode_png(&png(8, 4, png::ColorType::Rgba), "test.png").unwrap();
        assert_eq!((image.width, image.height), (8, 4));
        assert_eq!(image.pixels.len(), 8 * 4 * 4);
    }

    #[test]
    fn an_rgb_png_gains_an_opaque_alpha_channel() {
        let image = decode_png(&png(4, 4, png::ColorType::Rgb), "test.png").unwrap();
        assert_eq!(image.pixels.len(), 4 * 4 * 4);
        // Every fourth byte is alpha, and a source without alpha is opaque.
        assert!(image.pixels.chunks_exact(4).all(|p| p[3] == 255), "alpha should be opaque");
    }

    #[test]
    fn a_greyscale_png_expands_to_equal_rgb_channels() {
        let image = decode_png(&png(4, 4, png::ColorType::Grayscale), "test.png").unwrap();
        assert_eq!(image.pixels.len(), 4 * 4 * 4);
        for pixel in image.pixels.chunks_exact(4) {
            assert_eq!(pixel[0], pixel[1], "grey must expand to equal channels");
            assert_eq!(pixel[1], pixel[2]);
            assert_eq!(pixel[3], 255, "a source without alpha is opaque");
        }
    }

    #[test]
    fn a_greyscale_alpha_png_keeps_its_alpha_while_expanding_the_grey() {
        let image = decode_png(&png(2, 2, png::ColorType::GrayscaleAlpha), "test.png").unwrap();
        assert_eq!(image.pixels.len(), 2 * 2 * 4);
        for pixel in image.pixels.chunks_exact(4) {
            assert_eq!(pixel[0], pixel[1]);
            assert_eq!(pixel[1], pixel[2]);
        }
        // The generated data alternates, so the alphas are not all opaque.
        assert!(image.pixels.chunks_exact(4).any(|p| p[3] != 255), "alpha should survive expansion");
    }

    #[test]
    fn a_non_png_is_an_image_decode_error_naming_the_file() {
        let err = decode_png(b"this is not a png", "hero.png").unwrap_err();
        assert!(matches!(err, RenderError::ImageDecode { .. }), "{err}");
        assert!(err.to_string().contains("hero.png"), "{err}");
    }

    #[test]
    fn a_truncated_png_is_an_error_and_never_a_panic() {
        let full = png(16, 16, png::ColorType::Rgba);
        for cut in (0..full.len()).step_by(7) {
            let _ = decode_png(&full[..cut], "hero.png");
        }
    }

    #[test]
    fn corrupting_single_bytes_never_panics() {
        let full = png(16, 16, png::ColorType::Rgba);
        for at in (0..full.len()).step_by(11) {
            let mut bytes = full.clone();
            bytes[at] ^= 0xff;
            let _ = decode_png(&bytes, "hero.png");
        }
    }

    #[test]
    fn a_solid_image_has_the_right_length_and_colour() {
        let image = Rgba8Image::solid(3, 2, [1, 2, 3, 4]);
        assert_eq!(image.pixels.len(), 3 * 2 * 4);
        assert_eq!(&image.pixels[..4], &[1, 2, 3, 4]);
        assert!(image.validate("solid").is_ok());
    }

    #[test]
    fn a_mis_sized_image_is_rejected_before_upload() {
        let bad = Rgba8Image { width: 4, height: 4, pixels: vec![0; 10] };
        let err = bad.validate("hero.png").unwrap_err();
        assert!(err.to_string().contains("expected 64"), "{err}");
    }

    #[test]
    fn a_zero_sized_image_is_rejected() {
        let bad = Rgba8Image { width: 0, height: 4, pixels: vec![] };
        assert!(bad.validate("hero.png").unwrap_err().to_string().contains("zero-sized"));
    }

    #[test]
    fn an_encoded_image_decodes_back_to_the_same_pixels() {
        let original = Rgba8Image { width: 4, height: 3, pixels: (0..48).map(|i| i as u8).collect() };
        let encoded = encode_png(&original).unwrap();
        let decoded = decode_png(&encoded, "round-trip").unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn encoding_refuses_a_mis_sized_image() {
        let bad = Rgba8Image { width: 4, height: 4, pixels: vec![0; 3] };
        assert!(encode_png(&bad).is_err());
    }

    #[test]
    fn identical_images_share_a_fingerprint() {
        let a = Rgba8Image::solid(4, 4, [1, 2, 3, 4]);
        let b = Rgba8Image::solid(4, 4, [1, 2, 3, 4]);
        assert_eq!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn a_single_changed_pixel_changes_the_fingerprint() {
        let a = Rgba8Image::solid(4, 4, [1, 2, 3, 4]);
        let mut b = a.clone();
        b.pixels[7] = 9;
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn the_fingerprint_covers_the_dimensions_too() {
        // Same bytes, different shape: these are not the same frame.
        let a = Rgba8Image { width: 4, height: 1, pixels: vec![7; 16] };
        let b = Rgba8Image { width: 1, height: 4, pixels: vec![7; 16] };
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn a_diff_of_identical_images_is_empty() {
        let a = Rgba8Image::solid(4, 4, [10, 20, 30, 40]);
        let diff = a.diff(&a).unwrap();
        assert!(diff.is_identical());
        assert!(diff.within(0));
        assert_eq!(diff.total_pixels, 16);
    }

    #[test]
    fn a_diff_reports_the_worst_channel_and_how_many_pixels_moved() {
        let a = Rgba8Image::solid(2, 2, [10, 10, 10, 255]);
        let mut b = a.clone();
        b.pixels[0] = 15;
        b.pixels[5] = 12;
        let diff = a.diff(&b).unwrap();
        assert_eq!(diff.differing_pixels, 2);
        assert_eq!(diff.max_channel_delta, 5);
        assert!(!diff.within(4));
        assert!(diff.within(5), "a tolerance at the delta should pass");
    }

    #[test]
    fn images_of_different_sizes_have_no_comparable_diff() {
        let a = Rgba8Image::solid(2, 2, [0, 0, 0, 0]);
        let b = Rgba8Image::solid(4, 4, [0, 0, 0, 0]);
        assert!(a.diff(&b).is_none());
    }

    #[test]
    fn a_diff_reads_as_a_sentence() {
        let a = Rgba8Image::solid(2, 1, [0, 0, 0, 0]);
        let mut b = a.clone();
        b.pixels[0] = 3;
        assert_eq!(a.diff(&b).unwrap().to_string(), "1 of 2 pixels differ, worst channel delta 3");
    }

    #[test]
    fn a_filter_names_its_smoothing_within_and_between_levels() {
        use wgpu::FilterMode::{Linear, Nearest};
        for (filter, within, between) in [
            (TextureFilter::Nearest, Nearest, None),
            (TextureFilter::Linear, Linear, Some(Linear)),
            (TextureFilter::MipMap, Linear, Some(Linear)),
            (TextureFilter::MipMapNearestNearest, Nearest, Some(Nearest)),
            (TextureFilter::MipMapLinearNearest, Linear, Some(Nearest)),
            (TextureFilter::MipMapNearestLinear, Nearest, Some(Linear)),
            (TextureFilter::MipMapLinearLinear, Linear, Some(Linear)),
        ] {
            assert_eq!((filter_mode(filter), mip_filter(filter)), (within, between), "{filter:?}");
        }
    }

    #[test]
    fn premultiplying_scales_colour_and_keeps_alpha() {
        let pixels = [[200, 100, 1, 255], [200, 100, 1, 128], [200, 100, 1, 0]].concat();
        let page = premultiply(&Rgba8Image { width: 3, height: 1, pixels });
        assert_eq!(page.pixels, [[200, 100, 1, 255], [100, 50, 1, 128], [0; 4]].concat());
    }

    #[test]
    fn a_smaller_page_is_the_mean_of_four_texels() {
        let pixels = [[100, 60, 20, 100], [0; 4], [0; 4], [100, 60, 20, 100]].concat();
        let page = Rgba8Image { width: 2, height: 2, pixels };
        assert_eq!(half_size(&page).pixels, [50, 30, 10, 50]);
    }

    #[test]
    fn an_odd_side_loses_its_last_texels_and_a_side_of_one_stays() {
        // Each texel holds its place: ten times the row plus the column.
        let page = |width: u32, height: u32| {
            let places = (0..height).flat_map(|y| (0..width).map(move |x| (10 * y + x) as u8));
            Rgba8Image { width, height, pixels: places.flat_map(|v| [v, v + 100, 0, 255]).collect() }
        };
        let red_green = |image: Rgba8Image| image.pixels.chunks_exact(4).map(|p| (p[0], p[1])).collect::<Vec<_>>();
        assert_eq!(red_green(half_size(&page(5, 3))), [(6, 106), (8, 108)]);
        assert_eq!(red_green(half_size(&page(2, 4))), [(6, 106), (26, 126)]);
        assert_eq!(red_green(half_size(&page(1, 5))), [(5, 105), (25, 125)]);
        assert_eq!(red_green(half_size(&page(5, 1))), [(1, 101), (3, 103)]);
    }

    #[test]
    fn halving_ends_at_one_pixel_for_any_shape() {
        let mut page = Rgba8Image::solid(5, 2, [9, 8, 7, 255]);
        for size in [(2, 1), (1, 1)] {
            page = half_size(&page);
            assert_eq!((page.width, page.height), size);
            assert_eq!(page, Rgba8Image::solid(size.0, size.1, [9, 8, 7, 255]));
        }
    }

    #[test]
    fn a_page_gets_every_mip_level_only_if_its_filter_uses_them() {
        let image = Rgba8Image::solid(5, 2, [200, 100, 0, 128]);
        let levels = |premultiplied, min_filter| {
            let sampler = SamplerConfig { min_filter, ..Default::default() };
            PreparedPage::new("page", &image, premultiplied, sampler).unwrap().levels
        };
        let sizes = |levels: &[Rgba8Image]| levels.iter().map(|l| (l.width, l.height)).collect::<Vec<_>>();
        let all = levels(false, TextureFilter::Linear);
        assert_eq!(sizes(&all), [(5, 2), (2, 1), (1, 1)]);
        assert!(all.iter().all(|l| l.pixels[..4] == [100, 50, 0, 128]));
        assert_eq!(levels(true, TextureFilter::Nearest), std::slice::from_ref(&image));
    }

    #[test]
    fn wrap_modes_map_one_to_one() {
        assert_eq!(address_mode(TextureWrap::Repeat), wgpu::AddressMode::Repeat);
        assert_eq!(address_mode(TextureWrap::MirroredRepeat), wgpu::AddressMode::MirrorRepeat);
        assert_eq!(address_mode(TextureWrap::ClampToEdge), wgpu::AddressMode::ClampToEdge);
    }
}
