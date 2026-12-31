//! The renderer.
//!
//! Takes a [`RenderList`] and draws it. It has no idea what produced the list:
//! no source format, no game, no importer. That is the whole point of the
//! [`RenderMesh`](a2d_core::RenderMesh) contract, and an architecture test
//! enforces that this crate cannot even depend on the layers that would let it
//! find out.

use a2d_core::{MaskId, RenderList, Rgba};

use crate::batch::{self, FrameGeometry, Vertex};
use crate::camera::{Camera, Viewport};
use crate::gpu::{GpuContext, RenderError};
use crate::pipeline::{Clip, Pipelines, STENCIL_REFERENCE};
use crate::target::{Coverage, DepthStencil};
use crate::texture::TextureCache;

/// What one frame should look like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameSettings {
    pub viewport: Viewport,
    pub camera: Camera,
    /// Cleared before drawing. Alpha 0 gives the transparent background a
    /// desktop mascot window needs. Written to the target as it is, so unlike
    /// other colours it must be premultiplied.
    pub clear_color: Rgba,
}

impl FrameSettings {
    pub fn new(viewport: Viewport, camera: Camera) -> FrameSettings {
        FrameSettings { viewport, camera, clear_color: Rgba::TRANSPARENT }
    }

    pub fn with_clear_color(mut self, clear_color: Rgba) -> FrameSettings {
        self.clear_color = clear_color;
        self
    }
}

/// What a frame actually did. Returned so a caller can assert on it and a
/// diagnostic surface can report it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub draw_calls: usize,
    pub triangles: usize,
    pub masks: usize,
    /// Batches whose texture id resolved to nothing at all. Non-zero means the
    /// caller uploaded fewer pages than the model references.
    pub missing_textures: usize,
    /// Meshes the batcher refused as malformed.
    pub skipped_meshes: usize,
}

/// Draws render lists.
#[derive(Debug)]
pub struct Renderer {
    gpu: GpuContext,
    pipelines: Pipelines,
    textures: TextureCache,
    geometry: FrameGeometry,

    camera_buffer: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,

    vertices: wgpu::Buffer,
    vertex_capacity: usize,
    indices: wgpu::Buffer,
    index_capacity: usize,

    depth: Option<DepthStencil>,
    coverage_layout: wgpu::BindGroupLayout,
    /// Created by the first textured mask drawn.
    coverage: Option<Coverage>,
}

impl Renderer {
    pub fn new(gpu: GpuContext) -> Renderer {
        let camera_layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("a2d camera"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let camera_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("a2d camera"),
            size: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let camera_bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("a2d camera"),
            layout: &camera_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: camera_buffer.as_entire_binding() }],
        });

        let textures = TextureCache::new(&gpu);
        let coverage_layout = Coverage::layout(&gpu);
        let pipelines = Pipelines::new(&gpu, &camera_layout, textures.layout(), &coverage_layout);

        let vertices = new_vertex_buffer(&gpu, 1024);
        let indices = new_index_buffer(&gpu, 2048);

        Renderer {
            coverage_layout,
            coverage: None,
            gpu,
            pipelines,
            textures,
            geometry: FrameGeometry::default(),
            camera_buffer,
            camera_bind_group,
            vertices,
            vertex_capacity: 1024,
            indices,
            index_capacity: 2048,
            depth: None,
        }
    }

    pub fn gpu(&self) -> &GpuContext {
        &self.gpu
    }

    pub fn textures(&self) -> &TextureCache {
        &self.textures
    }

    pub fn textures_mut(&mut self) -> &mut TextureCache {
        &mut self.textures
    }

    pub fn pipelines(&self) -> &Pipelines {
        &self.pipelines
    }

    /// The geometry built for the most recent frame. Exposed for tests and for
    /// diagnostics; the renderer does not read it back.
    pub fn last_geometry(&self) -> &FrameGeometry {
        &self.geometry
    }

    /// Draws `list` into `view`.
    ///
    /// `format` must match the view's texture format, which the caller knows
    /// and the view does not expose. The colours written are premultiplied and
    /// already encoded, so an sRGB format would encode them twice.
    pub fn render(
        &mut self,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        settings: FrameSettings,
        list: &RenderList,
    ) -> Result<FrameStats, RenderError> {
        let viewport = settings.viewport;
        if viewport.is_degenerate() {
            return Err(RenderError::Unsupported(format!(
                "viewport has no area: {}x{} at scale {}",
                viewport.width, viewport.height, viewport.scale_factor
            )));
        }

        batch::build(list, &mut self.geometry);
        let mut stats = FrameStats {
            triangles: self.geometry.triangle_count(),
            masks: self.geometry.masks.len(),
            skipped_meshes: self.geometry.skipped_meshes,
            ..Default::default()
        };

        self.upload_geometry()?;
        // Only once the frame is sure to be submitted: a write waits for that.
        let transform = settings.camera.transform(viewport);
        self.gpu.queue.write_buffer(&self.camera_buffer, 0, bytemuck::cast_slice(&transform));
        self.ensure_depth(viewport);

        let depth_view = match &self.depth {
            Some(depth) => depth.view(),
            // `ensure_depth` always populates it; this keeps the borrow honest.
            None => return Err(RenderError::Unsupported("depth attachment missing".into())),
        };

        let mut encoder =
            self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("a2d frame") });

        // Each run of batches whose masks fit together becomes one pass, so the
        // stencil can be cleared between outline masks. Textured masks add a
        // pass before it that rebuilds the coverage target. A model with no
        // clipping — the common case — is a single pass.
        let runs = mask_runs(&self.geometry, &mask_areas(&self.geometry, transform, viewport));
        let mut first_pass = true;

        if runs.is_empty() {
            // Nothing to draw, but the target still has to be cleared.
            self.clear_only(&mut encoder, view, depth_view, settings.clear_color);
        }

        for run in &runs {
            let shape = run.outline.and_then(|id| self.geometry.mask(id));
            if !run.textured.is_empty() {
                if self.coverage.as_ref().map(Coverage::size) != Some((viewport.width, viewport.height)) {
                    self.coverage =
                        Some(Coverage::new(&self.gpu, &self.coverage_layout, viewport.width, viewport.height));
                }
                let Some(coverage) = &self.coverage else { continue };
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("a2d coverage pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: coverage.view(),
                        depth_slice: None,
                        resolve_target: None,
                        // Clearing per run is what isolates its masks from the last run's.
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_bind_group(0, &self.camera_bind_group, &[]);
                pass.set_vertex_buffer(0, self.vertices.slice(..));
                pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.set_pipeline(self.pipelines.coverage(&self.gpu));
                // The first instance names the channel the mask is drawn into.
                for &Held { mask, channel, area } in run.textured.iter().filter(|held| !is_empty(held.area)) {
                    let Some(shape) = self.geometry.mask(mask) else { continue };
                    set_scissor(&mut pass, area);
                    for layer in &shape.layers {
                        let Some(texture) = self.textures.resolve(layer.texture) else {
                            stats.missing_textures += 1;
                            continue;
                        };
                        pass.set_bind_group(1, texture.bind_group(), &[]);
                        pass.draw_indexed(layer.indices.clone(), 0, channel..channel + 1);
                        stats.draw_calls += 1;
                    }
                }
            }

            let load =
                if first_pass { wgpu::LoadOp::Clear(clear_color(settings.clear_color)) } else { wgpu::LoadOp::Load };
            first_pass = false;

            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("a2d pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        // Depth is never read; discarding saves the write-back.
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: Some(wgpu::Operations {
                        // Clearing per pass isolates one mask from the next, so nothing reads it afterwards.
                        load: wgpu::LoadOp::Clear(0),
                        store: wgpu::StoreOp::Discard,
                    }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            pass.set_bind_group(0, &self.camera_bind_group, &[]);
            pass.set_vertex_buffer(0, self.vertices.slice(..));
            pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.set_stencil_reference(STENCIL_REFERENCE);

            if let Some(coverage) = self.coverage.as_ref().filter(|_| !run.textured.is_empty()) {
                pass.set_bind_group(2, coverage.bind_group(), &[]);
            }
            if let Some(shape) = shape {
                pass.set_pipeline(self.pipelines.mask(&self.gpu, format));
                pass.draw_indexed(shape.indices.clone(), 0, 0..1);
                stats.draw_calls += 1;
            }

            let whole = [0, 0, viewport.width, viewport.height];
            let mut scissor = whole;
            for batch in &self.geometry.batches[run.range.clone()] {
                let Some(texture) = self.textures.resolve(batch.texture) else {
                    stats.missing_textures += 1;
                    continue;
                };
                let held = batch.mask.and_then(|id| run.textured.iter().find(|held| held.mask == id));
                // Beside its area the channel may hold another mask.
                let area = held.map_or(whole, |held| held.area);
                if is_empty(area) {
                    continue;
                }
                if area != scissor {
                    set_scissor(&mut pass, area);
                    scissor = area;
                }
                let clip = if batch.mask.is_none() {
                    Clip::None
                } else if held.is_some() {
                    Clip::Coverage { inverted: batch.clip_inverted }
                } else {
                    // A dangling id has no shape: the stencil test then rejects everything.
                    debug_assert!(shape.is_none() || !batch.clip_inverted, "an outline mask cannot be inverted");
                    Clip::Outline
                };
                let pipeline = self.pipelines.mesh(&self.gpu, format, batch.blend_mode, clip);
                pass.set_pipeline(pipeline);
                pass.set_bind_group(1, texture.bind_group(), &[]);
                let channel = held.map_or(0, |held| held.channel);
                pass.draw_indexed(batch.indices.clone(), 0, channel..channel + 1);
                stats.draw_calls += 1;
            }
        }

        self.gpu.queue.submit(Some(encoder.finish()));
        Ok(stats)
    }

    fn clear_only(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
        color: Rgba,
    ) {
        let _ = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("a2d clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear_color(color)), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0), store: wgpu::StoreOp::Discard }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
    }

    fn ensure_depth(&mut self, viewport: Viewport) {
        let needs_new = match &self.depth {
            Some(depth) => !depth.matches(viewport.width, viewport.height),
            None => true,
        };
        if needs_new {
            self.depth = Some(DepthStencil::new(&self.gpu, viewport.width, viewport.height));
        }
    }

    fn upload_geometry(&mut self) -> Result<(), RenderError> {
        let max_bytes = self.gpu.device.limits().max_buffer_size;
        if self.geometry.vertices.len() > self.vertex_capacity {
            self.vertex_capacity = grown(self.geometry.vertices.len(), std::mem::size_of::<Vertex>(), max_bytes)?;
            self.vertices = new_vertex_buffer(&self.gpu, self.vertex_capacity);
        }
        if self.geometry.indices.len() > self.index_capacity {
            self.index_capacity = grown(self.geometry.indices.len(), std::mem::size_of::<u32>(), max_bytes)?;
            self.indices = new_index_buffer(&self.gpu, self.index_capacity);
        }
        if !self.geometry.vertices.is_empty() {
            self.gpu.queue.write_buffer(&self.vertices, 0, bytemuck::cast_slice(&self.geometry.vertices));
        }
        if !self.geometry.indices.is_empty() {
            self.gpu.queue.write_buffer(&self.indices, 0, bytemuck::cast_slice(&self.geometry.indices));
        }
        Ok(())
    }
}

/// The capacity to give a buffer that must hold `len` items. Doubling keeps
/// reallocation amortised as a model's mesh count settles, rather than growing
/// once per frame. Asking the device for more than it allows would panic.
fn grown(len: usize, item_bytes: usize, max_bytes: u64) -> Result<usize, RenderError> {
    let most = usize::try_from(max_bytes).unwrap_or(usize::MAX) / item_bytes;
    if len > most {
        return Err(RenderError::Unsupported(format!(
            "a frame's geometry needs a larger buffer than the GPU's {max_bytes} bytes"
        )));
    }
    Ok(len.next_power_of_two().min(most))
}

/// Left, top, right and bottom in pixels of the target.
type Area = [u32; 4];

const NOWHERE: Area = [u32::MAX, u32::MAX, 0, 0];

fn is_empty([left, top, right, bottom]: Area) -> bool {
    left >= right || top >= bottom
}

fn set_scissor(pass: &mut wgpu::RenderPass<'_>, [left, top, right, bottom]: Area) {
    pass.set_scissor_rect(left, top, right - left, bottom - top);
}

/// A textured mask in the coverage target.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    mask: MaskId,
    channel: u32,
    area: Area,
}

/// A contiguous span of batches whose masks fit together: one outline (the
/// stencil holds one) and as many textured ones as the coverage target has room
/// for. Masks share a channel where their areas do not meet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MaskRun {
    outline: Option<MaskId>,
    textured: Vec<Held>,
    range: std::ops::Range<usize>,
}

/// Channels of the coverage target.
const CHANNELS: u32 = 4;

impl MaskRun {
    /// Makes room for `mask`, or says there is none. A textured one comes with its area.
    fn fit(&mut self, mask: MaskId, area: Option<Area>) -> bool {
        let Some(area) = area else {
            return *self.outline.get_or_insert(mask) == mask;
        };
        if self.textured.iter().any(|held| held.mask == mask) {
            return true;
        }
        let meets = |held: &Held| (0..2).all(|i| held.area[i] < area[i + 2] && area[i] < held.area[i + 2]);
        let free = (0..CHANNELS).find(|&c| !self.textured.iter().any(|held| held.channel == c && meets(held)));
        self.textured.extend(free.map(|channel| Held { mask, channel, area }));
        free.is_some()
    }
}

/// Where each of the masks matters, in the order of the geometry's: where a mesh it
/// clips can show, which is not beside the mask unless the clipping is inverted.
/// Nowhere for an outline, which has no channel.
fn mask_areas(geometry: &FrameGeometry, transform: [f32; 4], viewport: Viewport) -> Vec<Area> {
    let [scale_x, scale_y, move_x, move_y] = transform;
    let size = [viewport.width, viewport.height];
    let around = |indices: &std::ops::Range<u32>| -> Area {
        let (mut from, mut to, mut finite) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2], true);
        for &index in &geometry.indices[indices.start as usize..indices.end as usize] {
            // A vertex that is not there could be anywhere too.
            let [x, y] = geometry.vertices.get(index as usize).map_or([f32::NAN; 2], |vertex| vertex.position);
            let at = [
                (x * scale_x + move_x + 1.0) / 2.0 * size[0] as f32,
                (1.0 - y * scale_y - move_y) / 2.0 * size[1] as f32,
            ];
            for i in 0..2 {
                (from[i], to[i]) = (from[i].min(at[i]), to[i].max(at[i]));
                finite &= at[i].is_finite();
            }
        }
        if !finite {
            return [0, 0, size[0], size[1]];
        }
        // One pixel more on each side, for rounding on the GPU. A cast stops at 0, and
        // without triangles the start comes out behind the end.
        let start = |i: usize| ((from[i].floor() - 1.0) as u32).min(size[i]);
        let end = |i: usize| ((to[i].ceil() + 1.0) as u32).min(size[i]);
        [start(0), start(1), end(0), end(1)]
    };
    let masks: Vec<_> = geometry.masks.iter().map(|s| (!s.layers.is_empty()).then(|| around(&s.indices))).collect();
    let mut areas = vec![NOWHERE; masks.len()];
    for batch in &geometry.batches {
        let Some(at) = batch.mask.and_then(|id| geometry.masks.binary_search_by_key(&id, |s| s.id).ok()) else {
            continue;
        };
        let Some(mask) = masks[at] else { continue };
        let mut shows = around(&batch.indices);
        if !batch.clip_inverted {
            shows = [shows[0].max(mask[0]), shows[1].max(mask[1]), shows[2].min(mask[2]), shows[3].min(mask[3])];
        }
        if !is_empty(shows) {
            let area = areas[at];
            areas[at] = [area[0].min(shows[0]), area[1].min(shows[1]), area[2].max(shows[2]), area[3].max(shows[3])];
        }
    }
    areas
}

/// Splits batches into runs where a mask no longer fits. An unmasked batch
/// fits in any run, because it reads neither the stencil nor the coverage.
/// `areas` has one for each of the geometry's masks.
fn mask_runs(geometry: &FrameGeometry, areas: &[Area]) -> Vec<MaskRun> {
    let mut runs: Vec<MaskRun> = Vec::new();
    for (i, batch) in geometry.batches.iter().enumerate() {
        // A dangling id counts as an outline, whose stencil test rejects it.
        let mask = batch.mask.map(|id| {
            let at = geometry.masks.binary_search_by_key(&id, |s| s.id).ok();
            (id, at.filter(|&at| !geometry.masks[at].layers.is_empty()).map(|at| areas[at]))
        });
        let fits = |run: &mut MaskRun| mask.is_none_or(|(id, area)| run.fit(id, area));
        if !runs.last_mut().is_some_and(fits) {
            let mut run = MaskRun { range: i..i, ..Default::default() };
            fits(&mut run);
            runs.push(run);
        }
        if let Some(run) = runs.last_mut() {
            run.range.end = i + 1;
        }
    }
    runs
}

fn clear_color(color: Rgba) -> wgpu::Color {
    wgpu::Color { r: color.r as f64, g: color.g as f64, b: color.b as f64, a: color.a as f64 }
}

fn new_vertex_buffer(gpu: &GpuContext, capacity: usize) -> wgpu::Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("a2d vertices"),
        size: (capacity * std::mem::size_of::<Vertex>()) as wgpu::BufferAddress,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn new_index_buffer(gpu: &GpuContext, capacity: usize) -> wgpu::Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("a2d indices"),
        size: (capacity * std::mem::size_of::<u32>()) as wgpu::BufferAddress,
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::{BlendMode, RenderMesh, TextureId, Vec2};

    /// Masks with an id below `textured` are textured, the rest are outlines.
    fn geometry_of(textured: u32, masks: &[Option<u32>]) -> FrameGeometry {
        let mut list = RenderList::new();
        // One mask per distinct id, so the ids the batches reference exist.
        let highest = masks.iter().flatten().copied().max();
        let triangle = [Vec2::ZERO, Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)];
        for id in 0..=highest.unwrap_or(0) {
            if id < textured {
                let mut mask = list.take_mask();
                mask.push_layer(&triangle, &[Vec2::ZERO; 3], &[0, 1, 2], TextureId(0));
                list.push_mask_shape(mask);
            } else {
                list.push_mask(triangle.to_vec());
            }
        }
        for (z, mask) in masks.iter().enumerate() {
            list.push_mesh(RenderMesh {
                vertices: vec![Vec2::ZERO, Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)],
                uvs: vec![Vec2::ZERO; 3],
                indices: vec![0, 1, 2],
                // A differing texture per mesh keeps every mesh its own batch.
                texture: TextureId(z as u32),
                blend_mode: BlendMode::Normal,
                clipping_mask: mask.map(MaskId),
                z_order: z as u32,
                ..Default::default()
            });
        }
        let mut geometry = FrameGeometry::default();
        batch::build(&list, &mut geometry);
        geometry
    }

    fn geometry_with(masks: &[Option<u32>]) -> FrameGeometry {
        geometry_of(0, masks)
    }

    /// All masks of `geometry_of` lie on each other.
    const SAME: Area = [0, 0, 9, 9];

    fn run(outline: Option<u32>, textured: &[u32], range: std::ops::Range<usize>) -> MaskRun {
        let held = |(channel, &id)| Held { mask: MaskId(id), channel, area: SAME };
        MaskRun { outline: outline.map(MaskId), textured: (0..).zip(textured).map(held).collect(), range }
    }

    fn mask_runs(geometry: &FrameGeometry) -> Vec<MaskRun> {
        super::mask_runs(geometry, &vec![SAME; geometry.masks.len()])
    }

    #[test]
    fn a_buffer_grows_by_doubling_up_to_what_the_device_allows() {
        assert_eq!(grown(1025, 48, 1 << 28).unwrap(), 2048);
        // Doubling 2^22 vertices would pass 256 MiB; as many as fit still do.
        assert_eq!(grown((1 << 22) + 1, 48, 1 << 28).unwrap(), 5_592_405);
        assert!(grown(5_592_406, 48, 1 << 28).is_err());
    }

    #[test]
    fn an_unmasked_frame_is_a_single_pass() {
        assert_eq!(mask_runs(&geometry_with(&[None, None, None])), [run(None, &[], 0..3)]);
    }

    #[test]
    fn only_a_different_outline_starts_a_new_pass() {
        let runs = mask_runs(&geometry_with(&[None, Some(0), None, Some(0), Some(1), None, Some(0)]));
        assert_eq!(runs, [run(Some(0), &[], 0..4), run(Some(1), &[], 4..6), run(Some(0), &[], 6..7)]);
    }

    #[test]
    fn consecutive_batches_under_one_mask_share_a_pass() {
        assert_eq!(mask_runs(&geometry_with(&[Some(0), Some(0), Some(0)])), [run(Some(0), &[], 0..3)]);
    }

    #[test]
    fn two_different_outlines_get_their_own_passes_so_the_stencil_is_isolated() {
        let runs = mask_runs(&geometry_with(&[Some(0), Some(1)]));
        assert_eq!(runs, [run(Some(0), &[], 0..1), run(Some(1), &[], 1..2)]);
    }

    #[test]
    fn four_textured_masks_share_a_pass_and_a_fifth_starts_a_new_one() {
        let runs = mask_runs(&geometry_of(5, &[Some(0), Some(1), None, Some(2), Some(3), Some(4), Some(0)]));
        assert_eq!(runs, [run(None, &[0, 1, 2, 3], 0..5), run(None, &[4, 0], 5..7)]);
    }

    #[test]
    fn masks_that_do_not_meet_share_a_channel() {
        // 1 touches 0 without a pixel in common, 3 is above 2, and 4 meets them all.
        let areas = [[0, 0, 4, 9], [4, 0, 9, 9], [2, 0, 6, 5], [2, 5, 6, 9], [3, 4, 5, 6], NOWHERE];
        let geometry = geometry_of(6, &[Some(0), Some(1), Some(2), Some(3), Some(4), Some(5), Some(0)]);
        let runs = super::mask_runs(&geometry, &areas);
        assert_eq!(runs.len(), 1, "{runs:?}");
        let channels: Vec<_> = runs[0].textured.iter().map(|held| (held.mask.0, held.channel, held.area)).collect();
        let expected =
            [0, 0, 1, 1, 2, 0].into_iter().zip(areas).zip(0..).map(|((channel, area), id)| (id, channel, area));
        assert_eq!(channels, expected.collect::<Vec<_>>());
    }

    #[test]
    fn a_mask_matters_only_where_the_meshes_it_clips_can_show() {
        // A target of 200 by 100 pixels, 10 to a unit, with the origin in the middle.
        let viewport = Viewport::new(200, 100);
        // The vertices: three for each mask, then three for each mesh.
        let areas = |change: &dyn Fn(&mut FrameGeometry)| {
            let mut geometry = geometry_of(2, &[Some(0), Some(1)]);
            change(&mut geometry);
            mask_areas(&geometry, Camera::new(Vec2::ZERO, 10.0).transform(viewport), viewport)
        };
        let own = [99, 39, 111, 51];
        assert_eq!(areas(&|_| {}), [own, own]);
        // A larger mask or a larger mesh changes nothing, unless the mesh shows beside the mask.
        assert_eq!(areas(&|g| g.vertices[1].position[0] = 5.0), [own, own]);
        assert_eq!(areas(&|g| g.vertices[10].position[0] = 5.0), [own, own]);
        let beside = |g: &mut FrameGeometry| {
            g.vertices[10].position[0] = 5.0;
            g.batches[1].clip_inverted = true;
        };
        assert_eq!(areas(&beside), [own, [99, 39, 151, 51]]);
        // Two meshes under one mask.
        assert_eq!(areas(&|g| (beside(g), g.batches[0].mask = Some(MaskId(1))).1), [NOWHERE, [99, 39, 151, 51]]);
        // Coordinates that are no numbers could be anywhere, and huge ones end at the edge.
        assert_eq!(areas(&|g| g.vertices[1].position[0] = f32::NAN), [own, own]);
        assert_eq!(areas(&|g| (beside(g), g.vertices[10].position[0] = f32::NAN).1), [own, [0, 0, 200, 100]]);
        assert_eq!(areas(&|g| (beside(g), g.vertices[10].position[0] = 1e9).1), [own, [99, 39, 200, 51]]);
        assert_eq!(areas(&|g| (beside(g), g.vertices.truncate(11)).1), [own, [0, 0, 200, 100]]);
        // A mesh out of sight on each side, one beside its mask, and a mask without triangles.
        for (axis, by) in [(0, 50.0), (0, -50.0), (1, 50.0), (1, -50.0), (0, 2.0), (1, -2.0)] {
            assert_eq!(areas(&|g| g.vertices[6..9].iter_mut().for_each(|v| v.position[axis] += by)), [NOWHERE, own]);
        }
        assert_eq!(areas(&|g| g.masks[0].indices = 0..0), [NOWHERE, own]);
        // An outline has none.
        assert_eq!(areas(&|g| g.masks[0].layers.clear()), [NOWHERE, own]);
    }

    #[test]
    fn a_repeated_textured_mask_keeps_its_channel() {
        let runs = mask_runs(&geometry_of(4, &[Some(2), Some(0), Some(2), Some(1), Some(3), Some(0)]));
        assert_eq!(runs, [run(None, &[2, 0, 1, 3], 0..6)]);
    }

    #[test]
    fn one_outline_fits_beside_textured_masks_but_a_second_does_not() {
        // 0..4 are textured; 4 and 5 are outlines.
        let runs = mask_runs(&geometry_of(4, &[Some(0), Some(4), Some(1), Some(2), Some(3), Some(5), Some(0)]));
        assert_eq!(runs, [run(Some(4), &[0, 1, 2, 3], 0..5), run(Some(5), &[0], 5..7)]);
    }

    #[test]
    fn a_mask_without_a_shape_takes_the_outline_place() {
        let mut geometry = geometry_of(1, &[Some(0), Some(1), Some(2)]);
        geometry.masks.retain(|s| s.id != MaskId(1));
        assert_eq!(mask_runs(&geometry), [run(Some(1), &[0], 0..2), run(Some(2), &[], 2..3)]);
    }

    #[test]
    fn an_empty_frame_has_no_runs_so_the_caller_only_clears() {
        assert!(mask_runs(&FrameGeometry::default()).is_empty());
    }

    #[test]
    fn every_batch_belongs_to_exactly_one_run() {
        let geometry = geometry_with(&[None, Some(0), Some(0), None, Some(1)]);
        let runs = mask_runs(&geometry);
        let covered: usize = runs.iter().map(|r| r.range.len()).sum();
        assert_eq!(covered, geometry.batches.len());
        for pair in runs.windows(2) {
            assert_eq!(pair[0].range.end, pair[1].range.start, "runs must be contiguous");
        }
    }

    #[test]
    fn a_transparent_clear_stays_transparent() {
        let c = clear_color(Rgba::TRANSPARENT);
        assert_eq!(c.a, 0.0);
    }

    #[test]
    fn frame_settings_default_to_a_transparent_background() {
        let settings = FrameSettings::new(Viewport::new(100, 100), Camera::default());
        assert_eq!(settings.clear_color, Rgba::TRANSPARENT);
        assert_eq!(settings.with_clear_color(Rgba::WHITE).clear_color, Rgba::WHITE);
    }
}
