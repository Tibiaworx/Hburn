//! Drawing placed images on the canvas.
//!
//! A second wgpu pipeline alongside the line renderer, because a textured quad
//! and a line list want different vertex layouts and different bind groups.
//! Images draw first so the bed grid, cut outlines and selection handles all
//! land on top of them.
//!
//! # What is shown
//!
//! The **adjusted greyscale**, not the dithered result. Adjustment is a
//! 256-entry lookup and re-runs instantly when a slider moves; error-diffusion
//! dithering over a multi-megapixel photo is sequential and far too slow to sit
//! behind a drag. Dithering would also alias badly — a one-pixel dot pattern
//! displayed at 30% zoom is moiré, not information.
//!
//! The authoritative view of what will actually burn is the toolpath preview,
//! which renders the real scan lines.

use crate::CameraUniform;
use hburn_geom::Rect;
use std::collections::HashMap;
use std::sync::Arc;
use wgpu::util::DeviceExt;

/// One image to draw this frame.
#[derive(Debug, Clone)]
pub struct ImageDraw {
    /// Stable identity, used as the texture cache key.
    pub key: u64,
    /// Changes whenever `pixels` changes, so the GPU copy can be reused across
    /// frames and re-uploaded only when the adjustments actually moved.
    pub version: u64,
    /// Where the image sits on the bed, in millimetres.
    pub area: Rect,
    pub width: u32,
    pub height: u32,
    /// Adjusted greyscale, row-major, `width * height` bytes.
    ///
    /// Shared rather than copied: this is handed over every frame and a photo
    /// is megabytes.
    pub pixels: Arc<Vec<u8>>,
}

/// A vertex of a textured quad.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ImageVertex {
    position: [f32; 2],
    uv: [f32; 2],
}

impl ImageVertex {
    const ATTRIBUTES: [wgpu::VertexAttribute; 2] =
        wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2];

    const fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBUTES,
        }
    }
}

/// A texture held on the GPU between frames.
struct CachedTexture {
    bind_group: wgpu::BindGroup,
    version: u64,
    width: u32,
    height: u32,
    /// Frame counter when this was last drawn, for eviction.
    last_used: u64,
}

/// Draws placed images.
pub struct ImageRenderer {
    pipeline: wgpu::RenderPipeline,
    camera_bind_group: wgpu::BindGroup,
    camera_buffer: wgpu::Buffer,
    texture_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    textures: HashMap<u64, CachedTexture>,
    vertex_buffer: wgpu::Buffer,
    capacity: usize,
    /// Quads to draw this frame, in the order they were prepared.
    draws: Vec<(u64, u32)>,
    frame: u64,
}

/// Vertices per quad: two triangles.
const VERTICES_PER_QUAD: usize = 6;

/// Frames a texture may go undrawn before it is dropped.
///
/// Deleting an image should release several megabytes of VRAM, but not so
/// eagerly that toggling a layer's visibility causes a re-upload every frame.
const EVICT_AFTER_FRAMES: u64 = 120;

impl ImageRenderer {
    /// Build the pipeline for a given surface format and MSAA level.
    #[must_use]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, msaa_samples: u32) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hburn image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("image_shader.wgsl").into()),
        });

        let camera_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("hburn image camera"),
            contents: bytemuck::bytes_of(&CameraUniform {
                scale: [1.0, 1.0],
                offset: [0.0, 0.0],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let camera_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hburn image camera layout"),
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

        let camera_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hburn image camera bind group"),
            layout: &camera_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            }],
        });

        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hburn image texture layout"),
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

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hburn image pipeline layout"),
            bind_group_layouts: &[Some(&camera_layout), Some(&texture_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hburn image pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[ImageVertex::layout()],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                // Quads are built in world space where Y is up, which flips
                // winding relative to the default; simpler to not cull at all
                // than to depend on which way a rect happened to be built.
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState {
                count: msaa_samples,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hburn image sampler"),
            // Clamp: sampling past an edge should repeat the edge pixel, not
            // wrap the picture around.
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hburn image vertices"),
            size: (VERTICES_PER_QUAD * 8 * std::mem::size_of::<ImageVertex>())
                as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            camera_bind_group,
            camera_buffer,
            texture_layout,
            sampler,
            textures: HashMap::new(),
            vertex_buffer,
            capacity: 8 * VERTICES_PER_QUAD,
            draws: Vec::new(),
            frame: 0,
        }
    }

    /// Upload textures and quad geometry for this frame.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &[ImageDraw],
        camera: CameraUniform,
    ) {
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&camera));
        self.frame = self.frame.wrapping_add(1);
        self.draws.clear();

        if images.is_empty() {
            self.evict_stale();
            return;
        }

        let mut vertices: Vec<ImageVertex> = Vec::with_capacity(images.len() * VERTICES_PER_QUAD);

        for image in images {
            if image.width == 0 || image.height == 0 {
                continue;
            }
            self.ensure_texture(device, queue, image);

            let r = image.area;
            #[allow(clippy::cast_possible_truncation)]
            let (x0, y0, x1, y1) = (r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32);

            // Image row 0 is the top of the picture, and world Y grows upward,
            // so v=0 belongs at the *high* Y edge. Getting this backwards
            // silently flips every photo vertically.
            let corners = [
                ([x0, y1], [0.0, 0.0]),
                ([x1, y1], [1.0, 0.0]),
                ([x1, y0], [1.0, 1.0]),
                ([x0, y1], [0.0, 0.0]),
                ([x1, y0], [1.0, 1.0]),
                ([x0, y0], [0.0, 1.0]),
            ];
            for (position, uv) in corners {
                vertices.push(ImageVertex { position, uv });
            }
            self.draws.push((image.key, VERTICES_PER_QUAD as u32));
        }

        if vertices.len() > self.capacity {
            let capacity = vertices.len().next_power_of_two();
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hburn image vertices"),
                size: (capacity * std::mem::size_of::<ImageVertex>()) as wgpu::BufferAddress,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.capacity = capacity;
        }
        if !vertices.is_empty() {
            queue.write_buffer(&self.vertex_buffer, 0, bytemuck::cast_slice(&vertices));
        }

        self.evict_stale();
    }

    /// Upload the image if it is new or its adjustments changed.
    fn ensure_texture(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, image: &ImageDraw) {
        if let Some(cached) = self.textures.get_mut(&image.key)
            && cached.version == image.version
            && cached.width == image.width
            && cached.height == image.height
        {
            cached.last_used = self.frame;
            return;
        }

        let size = wgpu::Extent3d {
            width: image.width,
            height: image.height,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hburn image"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // Greyscale is all a laser can use, so one byte per pixel rather
            // than four.
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        queue.write_texture(
            texture.as_image_copy(),
            &image.pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(image.width),
                rows_per_image: Some(image.height),
            },
            size,
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hburn image bind group"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        log::debug!(
            "uploaded image {} ({}x{})",
            image.key,
            image.width,
            image.height
        );
        self.textures.insert(
            image.key,
            CachedTexture {
                bind_group,
                version: image.version,
                width: image.width,
                height: image.height,
                last_used: self.frame,
            },
        );
    }

    /// Drop textures that have not been drawn for a while.
    fn evict_stale(&mut self) {
        let frame = self.frame;
        self.textures
            .retain(|_, t| frame.saturating_sub(t.last_used) < EVICT_AFTER_FRAMES);
    }

    /// Draw this frame's images.
    pub fn paint(&self, pass: &mut wgpu::RenderPass<'static>) {
        if self.draws.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.camera_bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));

        let mut first = 0u32;
        for (key, count) in &self.draws {
            if let Some(cached) = self.textures.get(key) {
                pass.set_bind_group(1, &cached.bind_group, &[]);
                pass.draw(first..first + count, 0..1);
            }
            first += count;
        }
    }

    /// Number of textures currently resident, for diagnostics.
    #[must_use]
    pub fn cached_textures(&self) -> usize {
        self.textures.len()
    }
}
