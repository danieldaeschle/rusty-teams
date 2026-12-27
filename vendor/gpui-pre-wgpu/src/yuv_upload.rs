use bytemuck::{Pod, Zeroable};
use gpui::{Bounds, DevicePixels, YuvColorSpace, YuvFormat, YuvImage};

/// Environment killswitch: `CALLING_GPU_VIDEO=0` disables GPU YUV->BGRA atlas uploads and falls
/// back to the existing CPU conversion path.
pub const GPU_VIDEO_ENV: &str = "CALLING_GPU_VIDEO";

const MAX_RETAINED_SLOTS: usize = 12;

pub fn gpu_video_enabled_by_env() -> bool {
    std::env::var(GPU_VIDEO_ENV).as_deref() != Ok("0")
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct YuvParams {
    uv_scale_y: [f32; 2],
    uv_min_y: [f32; 2],
    uv_max_y: [f32; 2],
    uv_scale_c: [f32; 2],
    uv_min_c: [f32; 2],
    uv_max_c: [f32; 2],
    is_nv12: u32,
    color_space: u32,
    flip_x: u32,
    _pad: u32,
}

const YUV_TO_BGRA_WGSL: &str = r#"
struct YuvParams {
    uv_scale_y: vec2<f32>,
    uv_min_y: vec2<f32>,
    uv_max_y: vec2<f32>,
    uv_scale_c: vec2<f32>,
    uv_min_c: vec2<f32>,
    uv_max_c: vec2<f32>,
    is_nv12: u32,
    color_space: u32,
    flip_x: u32,
    _pad: u32,
}

@group(0) @binding(0) var<uniform> params: YuvParams;
@group(0) @binding(1) var y_tex: texture_2d<f32>;
@group(0) @binding(2) var u_tex: texture_2d<f32>;
@group(0) @binding(3) var v_tex: texture_2d<f32>;
@group(0) @binding(4) var uv_tex: texture_2d<f32>;
@group(0) @binding(5) var lin_sampler: sampler;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VertexOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VertexOut;
    out.position = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

@fragment
fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
    let u_coord = select(input.uv.x, 1.0 - input.uv.x, params.flip_x != 0u);
    let base_uv = vec2<f32>(u_coord, input.uv.y);
    let uv_y = clamp(base_uv * params.uv_scale_y, params.uv_min_y, params.uv_max_y);
    let uv_c = clamp(base_uv * params.uv_scale_c, params.uv_min_c, params.uv_max_c);

    let y_sample = textureSampleLevel(y_tex, lin_sampler, uv_y, 0.0).r;
    var u_sample: f32;
    var v_sample: f32;
    if (params.is_nv12 != 0u) {
        let cbcr = textureSampleLevel(uv_tex, lin_sampler, uv_c, 0.0).rg;
        u_sample = cbcr.r;
        v_sample = cbcr.g;
    } else {
        u_sample = textureSampleLevel(u_tex, lin_sampler, uv_c, 0.0).r;
        v_sample = textureSampleLevel(v_tex, lin_sampler, uv_c, 0.0).r;
    }

    var rgb: vec3<f32>;
    if (params.color_space == 0u) {
        // BT.601 limited range (matches libyuv::I420ToARGB / NV12ToARGB)
        let y = (y_sample - 16.0 / 255.0) * (255.0 / 219.0);
        let u = (u_sample - 128.0 / 255.0) * (255.0 / 224.0);
        let v = (v_sample - 128.0 / 255.0) * (255.0 / 224.0);
        rgb = vec3<f32>(
            y + 1.402 * v,
            y - 0.3441363 * u - 0.7141363 * v,
            y + 1.772 * u,
        );
    } else if (params.color_space == 1u) {
        // BT.709 limited range
        let y = (y_sample - 16.0 / 255.0) * (255.0 / 219.0);
        let u = (u_sample - 128.0 / 255.0) * (255.0 / 224.0);
        let v = (v_sample - 128.0 / 255.0) * (255.0 / 224.0);
        rgb = vec3<f32>(
            y + 1.5748 * v,
            y - 0.187324 * u - 0.468124 * v,
            y + 1.8556 * u,
        );
    } else if (params.color_space == 2u) {
        // BT.601 full range
        let u = u_sample - 128.0 / 255.0;
        let v = v_sample - 128.0 / 255.0;
        rgb = vec3<f32>(
            y_sample + 1.402 * v,
            y_sample - 0.3441363 * u - 0.7141363 * v,
            y_sample + 1.772 * u,
        );
    } else {
        // BT.709 full range
        let u = u_sample - 128.0 / 255.0;
        let v = v_sample - 128.0 / 255.0;
        rgb = vec3<f32>(
            y_sample + 1.5748 * v,
            y_sample - 0.187324 * u - 0.468124 * v,
            y_sample + 1.8556 * u,
        );
    }

    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

struct YuvScratchSlot {
    y_size: (u32, u32),
    c_size: (u32, u32),
    y_tex: wgpu::Texture,
    u_tex: wgpu::Texture,
    v_tex: wgpu::Texture,
    uv_tex: wgpu::Texture,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

impl YuvScratchSlot {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        y_size: (u32, u32),
        c_size: (u32, u32),
    ) -> Self {
        let make_tex = |label: &str, (w, h): (u32, u32), format: wgpu::TextureFormat| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w.max(1),
                    height: h.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let y_tex = make_tex("yuv_y", y_size, wgpu::TextureFormat::R8Unorm);
        let u_tex = make_tex("yuv_u", c_size, wgpu::TextureFormat::R8Unorm);
        let v_tex = make_tex("yuv_v", c_size, wgpu::TextureFormat::R8Unorm);
        let uv_tex = make_tex("yuv_uv", c_size, wgpu::TextureFormat::Rg8Unorm);
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("yuv_params"),
            size: std::mem::size_of::<YuvParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let u_view = u_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let v_view = v_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let uv_view = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("yuv_upload_bind_group"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&u_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&v_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&uv_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        });
        Self {
            y_size,
            c_size,
            y_tex,
            u_tex,
            v_tex,
            uv_tex,
            uniform_buf,
            bind_group,
        }
    }

    fn ensure_capacity(
        &mut self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        src_w: u32,
        src_h: u32,
    ) {
        let cw = src_w.div_ceil(2);
        let ch = src_h.div_ceil(2);
        if self.y_size.0 >= src_w
            && self.y_size.1 >= src_h
            && self.c_size.0 >= cw
            && self.c_size.1 >= ch
        {
            return;
        }
        let next_y = (self.y_size.0.max(src_w), self.y_size.1.max(src_h));
        let next_c = (self.c_size.0.max(cw), self.c_size.1.max(ch));
        *self = Self::new(device, layout, sampler, next_y, next_c);
    }
}

pub(crate) struct YuvConverter {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    slots: Vec<YuvScratchSlot>,
}

impl YuvConverter {
    pub(crate) fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("yuv_to_bgra_shader"),
            source: wgpu::ShaderSource::Wgsl(YUV_TO_BGRA_WGSL.into()),
        });
        let tex_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("yuv_upload_bind_group_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(
                            std::mem::size_of::<YuvParams>() as u64,
                        ),
                    },
                    count: None,
                },
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                tex_entry(4),
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("yuv_upload_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("yuv_upload_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("yuv_linear_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        Self {
            pipeline,
            bind_group_layout,
            sampler,
            slots: Vec::new(),
        }
    }

    /// Uploads raw YUV planes into `slots[slot_index]` and encodes a single render pass that
    /// converts YUV->RGB and bilinearly scales into `target_bounds` of `target_view`.
    pub(crate) fn encode_upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        slot_index: usize,
        target_view: &wgpu::TextureView,
        target_bounds: Bounds<DevicePixels>,
        yuv: &YuvImage,
    ) {
        let p = &yuv.0;
        if !yuv.is_valid() {
            return;
        }
        let cw = p.src_width.div_ceil(2);
        let ch = p.src_height.div_ceil(2);
        if slot_index >= self.slots.len() {
            self.slots.push(YuvScratchSlot::new(
                device,
                &self.bind_group_layout,
                &self.sampler,
                (p.src_width, p.src_height),
                (cw, ch),
            ));
        }
        let slot = &mut self.slots[slot_index];
        slot.ensure_capacity(
            device,
            &self.bind_group_layout,
            &self.sampler,
            p.src_width,
            p.src_height,
        );

        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &slot.y_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &p.y_plane,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(p.y_stride),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: p.src_width,
                height: p.src_height,
                depth_or_array_layers: 1,
            },
        );
        match p.format {
            YuvFormat::I420 => {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &slot.u_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &p.u_or_uv_plane,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(p.uv_stride),
                        rows_per_image: None,
                    },
                    wgpu::Extent3d {
                        width: cw,
                        height: ch,
                        depth_or_array_layers: 1,
                    },
                );
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &slot.v_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &p.v_plane,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(p.v_stride),
                        rows_per_image: None,
                    },
                    wgpu::Extent3d {
                        width: cw,
                        height: ch,
                        depth_or_array_layers: 1,
                    },
                );
            }
            YuvFormat::Nv12 => {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &slot.uv_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &p.u_or_uv_plane,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(p.uv_stride),
                        rows_per_image: None,
                    },
                    wgpu::Extent3d {
                        width: cw,
                        height: ch,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }

        let (ty_w, ty_h) = (slot.y_size.0 as f32, slot.y_size.1 as f32);
        let (tc_w, tc_h) = (slot.c_size.0 as f32, slot.c_size.1 as f32);
        let params = YuvParams {
            uv_scale_y: [p.src_width as f32 / ty_w, p.src_height as f32 / ty_h],
            uv_min_y: [0.5 / ty_w, 0.5 / ty_h],
            uv_max_y: [(p.src_width as f32 - 0.5) / ty_w, (p.src_height as f32 - 0.5) / ty_h],
            uv_scale_c: [cw as f32 / tc_w, ch as f32 / tc_h],
            uv_min_c: [0.5 / tc_w, 0.5 / tc_h],
            uv_max_c: [(cw as f32 - 0.5) / tc_w, (ch as f32 - 0.5) / tc_h],
            is_nv12: u32::from(p.format == YuvFormat::Nv12),
            color_space: match p.color_space {
                YuvColorSpace::Bt601Limited => 0,
                YuvColorSpace::Bt709Limited => 1,
                YuvColorSpace::Bt601Full => 2,
                YuvColorSpace::Bt709Full => 3,
            },
            flip_x: u32::from(p.flip_horizontal),
            _pad: 0,
        };
        queue.write_buffer(&slot.uniform_buf, 0, bytemuck::bytes_of(&params));

        let x = target_bounds.origin.x.0 as u32;
        let y = target_bounds.origin.y.0 as u32;
        let w = target_bounds.size.width.0 as u32;
        let h = target_bounds.size.height.0 as u32;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("yuv_to_atlas_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            ..Default::default()
        });
        pass.set_viewport(x as f32, y as f32, w as f32, h as f32, 0.0, 1.0);
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &slot.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    pub(crate) fn trim_excess_slots(&mut self) {
        if self.slots.len() > MAX_RETAINED_SLOTS {
            self.slots.truncate(MAX_RETAINED_SLOTS);
        }
    }
}
