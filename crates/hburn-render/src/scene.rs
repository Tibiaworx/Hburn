//! The wgpu line-rendering pipeline.

use crate::{CameraUniform, LineBatch, Vertex};
use wgpu::util::DeviceExt;

/// Owns the GPU pipeline and buffers for canvas line geometry.
///
/// Lives in egui's `CallbackResources` type map, created once at startup and
/// borrowed by each paint callback.
pub struct SceneRenderer {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    camera_buffer: wgpu::Buffer,
    vertex_buffer: wgpu::Buffer,
    /// Vertices the current buffer can hold, so uploads only reallocate on growth.
    capacity: usize,
    /// Vertices actually uploaded for this frame.
    vertex_count: u32,
}

/// Initial vertex buffer size. A typical bed grid is a few thousand vertices;
/// starting here avoids several reallocations during the first frames.
const INITIAL_CAPACITY: usize = 8192;

impl SceneRenderer {
    /// Build the pipeline for a given surface format and MSAA level.
    ///
    /// `msaa_samples` must match the render pass egui will hand us, otherwise
    /// the pipeline is incompatible and drawing panics at submit time.
    #[must_use]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, msaa_samples: u32) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hburn line shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let camera_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("hburn camera uniform"),
            contents: bytemuck::bytes_of(&CameraUniform {
                scale: [1.0, 1.0],
                offset: [0.0, 0.0],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hburn camera bind group layout"),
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

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hburn camera bind group"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hburn pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hburn line pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Vertex::layout()],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(if format.is_srgb() {
                    "fs_main_linear"
                } else {
                    "fs_main_gamma"
                }),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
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

        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hburn vertex buffer"),
            size: (INITIAL_CAPACITY * std::mem::size_of::<Vertex>()) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            bind_group,
            camera_buffer,
            vertex_buffer,
            capacity: INITIAL_CAPACITY,
            vertex_count: 0,
        }
    }

    /// Upload this frame's geometry and camera.
    ///
    /// Called from the callback's `prepare` phase. The vertex buffer grows
    /// geometrically and never shrinks, so steady-state frames do no allocation
    /// at all — only a `write_buffer`.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        batch: &LineBatch,
        camera: CameraUniform,
    ) {
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&camera));

        self.vertex_count = u32::try_from(batch.len()).unwrap_or(u32::MAX);
        if batch.is_empty() {
            return;
        }

        if batch.len() > self.capacity {
            let new_capacity = batch.len().next_power_of_two();
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hburn vertex buffer"),
                size: (new_capacity * std::mem::size_of::<Vertex>()) as wgpu::BufferAddress,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.capacity = new_capacity;
            log::debug!("vertex buffer grown to {new_capacity} vertices");
        }

        queue.write_buffer(&self.vertex_buffer, 0, batch.as_bytes());
    }

    /// Issue the draw call into egui's render pass.
    pub fn paint(&self, pass: &mut wgpu::RenderPass<'static>) {
        if self.vertex_count == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        let bytes = u64::from(self.vertex_count) * std::mem::size_of::<Vertex>() as u64;
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..bytes));
        pass.draw(0..self.vertex_count, 0..1);
    }

    /// Vertices drawn in the last prepared frame, for the status bar.
    #[must_use]
    pub fn vertex_count(&self) -> u32 {
        self.vertex_count
    }
}
