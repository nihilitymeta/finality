//! Minimal, self-contained `egui` renderer targeting `wgpu 31.0.1`.
//!
//! Decouples `finality-ui` from `egui-wgpu` major-version lag relative to Horizon.
//! Renders directly into Horizon's non-sRGB swapchain view so vertex `Color32`
//! values (already sRGB-encoded premultiplied RGBA8) match crisp desktop output.

use std::collections::HashMap;
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use egui::{ClippedPrimitive, ImageData, Mesh, TextureId, TexturesDelta, epaint::Primitive};
use wgpu::util::DeviceExt;

const SHADER_SRC: &str = r#"
struct Uniforms {
    screen_size: vec2<f32>,
    hdr_mode: f32,
    _pad: f32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

@group(1) @binding(0)
var tex_sampler: sampler;

@group(1) @binding(1)
var tex: texture_2d<f32>;

struct VertexIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(v: VertexIn) -> VertexOut {
    var out: VertexOut;
    let x = 2.0 * v.pos.x / u.screen_size.x - 1.0;
    let y = 1.0 - 2.0 * v.pos.y / u.screen_size.y;
    out.clip_pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = v.uv;
    out.color = v.color;
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((max(c, vec3<f32>(0.0)) + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

fn bt709_to_bt2020(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        0.6274040 * c.r + 0.3292820 * c.g + 0.0433136 * c.b,
        0.0690970 * c.r + 0.9195400 * c.g + 0.0113612 * c.b,
        0.0163916 * c.r + 0.0880132 * c.g + 0.8955950 * c.b,
    );
}

fn linear_to_pq(c: vec3<f32>) -> vec3<f32> {
    let m1 = 2610.0 / 16384.0;
    let m2 = (2523.0 / 4096.0) * 128.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = (2413.0 / 4096.0) * 32.0;
    let c3 = (2392.0 / 4096.0) * 32.0;
    let y = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let ym1 = pow(y, vec3<f32>(m1));
    return pow((c1 + c2 * ym1) / (1.0 + c3 * ym1), vec3<f32>(m2));
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let premul = textureSample(tex, tex_sampler, in.uv) * in.color;
    if u.hdr_mode < 0.5 {
        return premul;
    }
    let a = premul.a;
    if a <= 0.0001 {
        return vec4<f32>(0.0);
    }
    let straight_srgb = clamp(premul.rgb / a, vec3<f32>(0.0), vec3<f32>(1.0));
    let lin709 = srgb_to_linear(straight_srgb);
    if u.hdr_mode < 1.5 {
        // HDR10 (PQ, BT.2020, 203-nit paper white)
        let pq = linear_to_pq(bt709_to_bt2020(lin709) * (203.0 / 10000.0));
        return vec4<f32>(pq * a, a);
    }
    // scRGB (linear BT.709, 1.0 = 80 nits, paper white = 203 nits)
    return vec4<f32>(lin709 * (203.0 / 80.0) * a, a);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    screen_size: [f32; 2],
    hdr_mode: f32,
    _pad: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [u8; 4],
}

struct GpuTexture {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

struct PreparedMesh {
    texture_id: TextureId,
    clip: [u32; 4],
    vertex_offset: u64,
    vertex_size: u64,
    index_offset: u64,
    index_count: u32,
}

pub struct EguiPainter {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    texture_bind_group_layout: wgpu::BindGroupLayout,
    sampler_linear: wgpu::Sampler,
    sampler_nearest: wgpu::Sampler,
    textures: HashMap<TextureId, GpuTexture>,
    vertex_buffer: Option<wgpu::Buffer>,
    index_buffer: Option<wgpu::Buffer>,
}

impl EguiPainter {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("finality_ui_egui_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SRC.into()),
        });

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("finality_ui_uniform_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(std::mem::size_of::<Uniforms>() as u64),
                },
                count: None,
            }],
        });

        let texture_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("finality_ui_texture_bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        },
                        count: None,
                    },
                ],
            });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("finality_ui_pipeline_layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&texture_bind_group_layout)],
            immediate_size: 0,
        });

        let vertex_attrs = wgpu::vertex_attr_array![
            0 => Float32x2,
            1 => Float32x2,
            2 => Unorm8x4,
        ];

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("finality_ui_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GpuVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &vertex_attrs,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });

        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("finality_ui_uniforms"),
            contents: bytemuck::bytes_of(&Uniforms {
                screen_size: [1.0, 1.0],
                hdr_mode: 0.0,
                _pad: 0.0,
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("finality_ui_uniform_bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

        let sampler_linear = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("finality_ui_sampler_linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let sampler_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("finality_ui_sampler_nearest"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        Self {
            format,
            pipeline,
            uniform_buffer,
            uniform_bind_group,
            texture_bind_group_layout,
            sampler_linear,
            sampler_nearest,
            textures: HashMap::new(),
            vertex_buffer: None,
            index_buffer: None,
        }
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    pub fn apply_textures(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        delta: &TexturesDelta,
    ) {
        for (id, image_deltas) in &delta.set {
          for image_delta in image_deltas {
            let (width, height, pixels): (u32, u32, Vec<u8>) = match &image_delta.image {
                ImageData::Color(image) => {
                    let bytes: Vec<u8> = image
                        .pixels()
                        .iter()
                        .flat_map(|c| c.to_array())
                        .collect();
                    (image.resolution()[0] as u32, image.resolution()[1] as u32, bytes)
                }
            };
            if width == 0 || height == 0 {
                continue;
            }
            let size = wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            };
            if let Some(pos) = image_delta.pos {
                if let Some(existing) = self.textures.get(id) {
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &existing.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d {
                                x: pos[0] as u32,
                                y: pos[1] as u32,
                                z: 0,
                            },
                            aspect: wgpu::TextureAspect::All,
                        },
                        &pixels,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(4 * width),
                            rows_per_image: Some(height),
                        },
                        size,
                    );
                }
            } else {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("finality_ui_texture"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                });
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &pixels,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(4 * width),
                        rows_per_image: Some(height),
                    },
                    size,
                );
                let view = texture.create_view(&Default::default());
                let sampler = if matches!(
                    image_delta.options.magnification,
                    egui::TextureFilter::Nearest
                ) {
                    &self.sampler_nearest
                } else {
                    &self.sampler_linear
                };
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("finality_ui_texture_bg"),
                    layout: &self.texture_bind_group_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::Sampler(sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                    ],
                });
                self.textures.insert(*id, GpuTexture { texture, bind_group });
            }
          }
        }
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        width_px: u32,
        height_px: u32,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
    ) {
        if width_px == 0 || height_px == 0 || primitives.is_empty() {
            return;
        }
        let ppp = pixels_per_point.max(0.1);
        let screen_size = [width_px as f32 / ppp, height_px as f32 / ppp];
        let hdr_mode = match self.format {
            wgpu::TextureFormat::Rgb10a2Unorm => 1.0,
            wgpu::TextureFormat::Rgba16Float => 2.0,
            _ => 0.0,
        };
        queue.write_buffer(
            &self.uniform_buffer,
            0,
            bytemuck::bytes_of(&Uniforms {
                screen_size,
                hdr_mode,
                _pad: 0.0,
            }),
        );

        let mut vertices: Vec<GpuVertex> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut meshes: Vec<PreparedMesh> = Vec::with_capacity(primitives.len());

        for clipped in primitives {
            let Primitive::Mesh(Mesh {
                indices: mesh_indices,
                vertices: mesh_vertices,
                texture_id,
            }) = &clipped.primitive
            else {
                continue;
            };
            if mesh_indices.is_empty() || mesh_vertices.is_empty() {
                continue;
            }
            if !self.textures.contains_key(texture_id) {
                continue;
            }
            let min_x = (clipped.clip_rect.min.x * ppp).floor().max(0.0) as u32;
            let min_y = (clipped.clip_rect.min.y * ppp).floor().max(0.0) as u32;
            let max_x = (clipped.clip_rect.max.x * ppp).ceil().min(width_px as f32).max(0.0) as u32;
            let max_y = (clipped.clip_rect.max.y * ppp).ceil().min(height_px as f32).max(0.0) as u32;
            if max_x <= min_x || max_y <= min_y {
                continue;
            }
            let v_start = (vertices.len() * std::mem::size_of::<GpuVertex>()) as u64;
            let i_start = (indices.len() * std::mem::size_of::<u32>()) as u64;
            vertices.extend(mesh_vertices.iter().map(|v| GpuVertex {
                pos: [v.pos.x, v.pos.y],
                uv: [v.uv.x, v.uv.y],
                color: v.color.to_array(),
            }));
            indices.extend_from_slice(mesh_indices);
            let v_size = (mesh_vertices.len() * std::mem::size_of::<GpuVertex>()) as u64;
            meshes.push(PreparedMesh {
                texture_id: *texture_id,
                clip: [min_x, min_y, max_x - min_x, max_y - min_y],
                vertex_offset: v_start,
                vertex_size: v_size,
                index_offset: i_start,
                index_count: mesh_indices.len() as u32,
            });
        }

        if meshes.is_empty() {
            return;
        }

        let v_bytes = bytemuck::cast_slice(&vertices);
        let i_bytes = bytemuck::cast_slice(&indices);

        let v_needed = v_bytes.len() as u64;
        if self.vertex_buffer.as_ref().is_none_or(|b| b.size() < v_needed) {
            self.vertex_buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("finality_ui_vertices"),
                size: v_needed.max(4096).next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let i_needed = i_bytes.len() as u64;
        if self.index_buffer.as_ref().is_none_or(|b| b.size() < i_needed) {
            self.index_buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("finality_ui_indices"),
                size: i_needed.max(4096).next_power_of_two(),
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }

        let vb = self.vertex_buffer.as_ref().unwrap();
        let ib = self.index_buffer.as_ref().unwrap();
        queue.write_buffer(vb, 0, v_bytes);
        queue.write_buffer(ib, 0, i_bytes);

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("finality_ui_overlay_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.uniform_bind_group, &[]);
        for mesh in &meshes {
            let Some(tex) = self.textures.get(&mesh.texture_id) else {
                continue;
            };
            pass.set_bind_group(1, &tex.bind_group, &[]);
            pass.set_scissor_rect(mesh.clip[0], mesh.clip[1], mesh.clip[2], mesh.clip[3]);
            pass.set_vertex_buffer(0, vb.slice(mesh.vertex_offset..mesh.vertex_offset + mesh.vertex_size));
            let i_end = mesh.index_offset + (mesh.index_count as u64) * 4;
            pass.set_index_buffer(ib.slice(mesh.index_offset..i_end), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..mesh.index_count, 0, 0..1);
        }
    }
}
