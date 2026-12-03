//! The 3D section view: a handful of triangle meshes (the section curtain,
//! terrain, the bedrock surface, wells) drawn with a perspective orbit
//! camera.
//!
//! The scene is drawn offscreen, into its own colour and depth targets with
//! 4× MSAA, and the resolved image is then copied into the egui panel. egui's
//! own render pass has no depth buffer, and this way the 3D view works the
//! same on WebGPU and WebGL2.
//!
//! Scene units are metres, x east and y north (relative to a centre the app
//! picks), and z up (already vertically exaggerated by the app). Colours are
//! sRGB-encoded with straight alpha, like egui's.

use std::sync::Arc;

/// One vertex. A zero normal means unlit.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex3 {
    pub p: [f32; 3],
    pub n: [f32; 3],
    pub c: [f32; 4],
    pub uv: [f32; 2],
}

#[derive(Clone, Debug, Default)]
pub struct Mesh3 {
    pub vertices: Vec<Vertex3>,
    pub indices: Vec<u32>,
}

/// An RGBA8 image (sRGB-encoded, straight alpha), row 0 at the top.
#[derive(Clone, Debug, Default)]
pub struct Image3 {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Everything the GPU needs to hold for a scene; replaced as a whole when
/// the section changes.
#[derive(Clone, Debug, Default)]
pub struct Scene3 {
    pub meshes: Vec<Mesh3>,
    /// The texture `textured` draws sample.
    pub texture: Option<Image3>,
}

/// One draw: a mesh of the scene and how to draw it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Draw3 {
    pub mesh: usize,
    pub alpha: f32,
    pub textured: bool,
    /// Blended without writing depth (draw these last).
    pub transparent: bool,
}

/// Most draws per frame.
pub const MAX_DRAWS: usize = 8;

/// Per-frame input.
#[derive(Clone, Debug)]
pub struct Frame3 {
    /// Changes whenever `scene` does; the GPU copy is rebuilt then.
    pub generation: u64,
    pub scene: Arc<Scene3>,
    pub view_proj: [[f32; 4]; 4],
    /// Direction towards the light (unit) and the ambient share.
    pub light: [f32; 4],
    /// Physical pixels.
    pub size: [u32; 2],
    /// Background, sRGB-encoded.
    pub clear: [f32; 4],
    pub draws: Vec<Draw3>,
}

// ---------------------------------------------------------------- camera

pub type Mat4 = [[f32; 4]; 4];

/// A camera orbiting a target point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrbitCamera {
    pub target: [f32; 3],
    /// Azimuth of the camera around the target, radians: 0 puts it south of
    /// the target looking north; positive turns it towards the east.
    pub yaw: f32,
    /// Elevation angle above the horizontal, radians.
    pub pitch: f32,
    pub dist: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(a: [f32; 3]) -> [f32; 3] {
    let l = dot(a, a).sqrt().max(1e-12);
    [a[0] / l, a[1] / l, a[2] / l]
}

/// `a · b` for column-major matrices.
pub fn mat_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut r = [[0.0; 4]; 4];
    for (c, col) in r.iter_mut().enumerate() {
        for (row, v) in col.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[k][row] * b[c][k]).sum();
        }
    }
    r
}

/// `m · (p, 1)`, before the perspective divide.
pub fn transform(m: &Mat4, p: [f32; 3]) -> [f32; 4] {
    let mut r = [0.0; 4];
    for (row, v) in r.iter_mut().enumerate() {
        *v = m[0][row] * p[0] + m[1][row] * p[1] + m[2][row] * p[2] + m[3][row];
    }
    r
}

impl OrbitCamera {
    pub fn eye(&self) -> [f32; 3] {
        let (cp, sp) = (self.pitch.cos(), self.pitch.sin());
        let (cy, sy) = (self.yaw.cos(), self.yaw.sin());
        [
            self.target[0] + self.dist * cp * sy,
            self.target[1] - self.dist * cp * cy,
            self.target[2] + self.dist * sp,
        ]
    }

    /// Unit vectors to the right of and up the screen, in scene space.
    pub fn screen_axes(&self) -> ([f32; 3], [f32; 3]) {
        let f = normalize(sub(self.target, self.eye()));
        let s = normalize(cross(f, [0.0, 0.0, 1.0]));
        (s, cross(s, f))
    }

    pub fn view(&self) -> Mat4 {
        let eye = self.eye();
        let f = normalize(sub(self.target, eye));
        let (s, u) = self.screen_axes();
        [
            [s[0], u[0], -f[0], 0.0],
            [s[1], u[1], -f[1], 0.0],
            [s[2], u[2], -f[2], 0.0],
            [-dot(s, eye), -dot(u, eye), dot(f, eye), 1.0],
        ]
    }

    /// Perspective projection with depth 0..1 (wgpu), near and far planes
    /// scaled to the orbit distance.
    pub fn proj(&self, aspect: f32) -> Mat4 {
        let (near, far) = (self.dist * 0.01, self.dist * 20.0);
        let f = 1.0 / (self.fov_y / 2.0).tan();
        [
            [f / aspect.max(1e-6), 0.0, 0.0, 0.0],
            [0.0, f, 0.0, 0.0],
            [0.0, 0.0, far / (near - far), -1.0],
            [0.0, 0.0, near * far / (near - far), 0.0],
        ]
    }

    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        mat_mul(&self.proj(aspect), &self.view())
    }

    /// Turn by a drag of (dx, dy) pixels.
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.yaw -= dx * 0.008;
        self.pitch = (self.pitch + dy * 0.008).clamp(-1.45, 1.55);
    }

    /// Slide the target by a drag of (dx, dy) pixels in a view `height` pixels tall.
    pub fn pan(&mut self, dx: f32, dy: f32, height: f32) {
        let (s, u) = self.screen_axes();
        let k = 2.0 * self.dist * (self.fov_y / 2.0).tan() / height.max(1.0);
        for i in 0..3 {
            self.target[i] += (-dx * s[i] + dy * u[i]) * k;
        }
    }

    /// Zoom by `steps` (positive: closer).
    pub fn zoom(&mut self, steps: f32, min: f32, max: f32) {
        self.dist = (self.dist * (-steps * 0.0015).exp()).clamp(min, max);
    }
}

// ---------------------------------------------------------------- GPU

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct DrawUniform {
    view_proj: Mat4,
    light: [f32; 4],
    params: [f32; 4],
}

/// Uniform slots are this far apart (the dynamic-offset alignment).
const SLOT: u64 = 256;
const SAMPLES: u32 = 4;
const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth24Plus;

struct GpuMesh {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
}

struct Targets {
    size: [u32; 2],
    msaa: wgpu::TextureView,
    depth: wgpu::TextureView,
    resolve: wgpu::TextureView,
    blit_bg: wgpu::BindGroup,
}

pub struct Scene3Gpu {
    opaque: wgpu::RenderPipeline,
    blended: wgpu::RenderPipeline,
    blit: wgpu::RenderPipeline,
    draw_buf: wgpu::Buffer,
    draw_bg: wgpu::BindGroup,
    tex_layout: wgpu::BindGroupLayout,
    blit_layout: wgpu::BindGroupLayout,
    blit_buf: wgpu::Buffer,
    sampler: wgpu::Sampler,
    white_bg: wgpu::BindGroup,
    texture_bg: Option<wgpu::BindGroup>,
    meshes: Vec<Option<GpuMesh>>,
    generation: Option<u64>,
    targets: Option<Targets>,
    srgb: bool,
}

fn blend() -> wgpu::BlendState {
    wgpu::BlendState {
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
    }
}

fn texture_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    queue: &wgpu::Queue,
    img: &Image3,
) -> wgpu::BindGroup {
    let size = wgpu::Extent3d {
        width: img.width.max(1),
        height: img.height.max(1),
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d texture"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: COLOR,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let white = [255u8; 4];
    let data: &[u8] = if img.rgba.len() == (size.width * size.height * 4) as usize {
        &img.rgba
    } else {
        &white
    };
    if data.len() == (size.width * size.height * 4) as usize {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.width * 4),
                rows_per_image: Some(size.height),
            },
            size,
        );
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d texture"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

impl Scene3Gpu {
    /// `format` is the format of the target the view is finally copied into.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d"),
            source: wgpu::ShaderSource::Wgsl(include_str!("scene3d.wgsl").into()),
        });
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d draw"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(
                        std::mem::size_of::<DrawUniform>() as u64
                    ),
                },
                count: None,
            }],
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let samp_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d texture"),
            entries: &[tex_entry(0), samp_entry(1)],
        });
        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d blit"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex_entry(1),
                samp_entry(2),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d"),
            bind_group_layouts: &[Some(&draw_layout), Some(&tex_layout)],
            immediate_size: 0,
        });
        let pipeline = |label, depth_write| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex3>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4, 3 => Float32x2],
                    })],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(depth_write),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: SAMPLES,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: COLOR,
                        blend: Some(blend()),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let opaque = pipeline("scene3d opaque", true);
        let blended = pipeline("scene3d blended", false);
        let blit_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d blit"),
            bind_group_layouts: &[Some(&blit_layout)],
            immediate_size: 0,
        });
        let blit = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene3d blit"),
            layout: Some(&blit_pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_blit"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_blit"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(blend()),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let draw_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d draws"),
            size: SLOT * MAX_DRAWS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let draw_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d draws"),
            layout: &draw_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &draw_buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<DrawUniform>() as u64),
                }),
            }],
        });
        let blit_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d blit"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let srgb = format.is_srgb();
        // Untextured draws bind this (never sampled for colour; wgpu zero-fills it).
        let white_bg = {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene3d white"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: COLOR,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d white"),
                layout: &tex_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                ],
            })
        };
        Self {
            opaque,
            blended,
            blit,
            draw_buf,
            draw_bg,
            tex_layout,
            blit_layout,
            blit_buf,
            sampler,
            white_bg,
            texture_bg: None,
            meshes: Vec::new(),
            generation: None,
            targets: None,
            srgb,
        }
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, scene: &Scene3) {
        use wgpu::util::DeviceExt;
        self.meshes = scene
            .meshes
            .iter()
            .map(|m| {
                (!m.indices.is_empty() && !m.vertices.is_empty()).then(|| GpuMesh {
                    vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("scene3d vertices"),
                        contents: bytemuck::cast_slice(&m.vertices),
                        usage: wgpu::BufferUsages::VERTEX,
                    }),
                    indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("scene3d indices"),
                        contents: bytemuck::cast_slice(&m.indices),
                        usage: wgpu::BufferUsages::INDEX,
                    }),
                    count: m.indices.len() as u32,
                })
            })
            .collect();
        self.texture_bg = scene
            .texture
            .as_ref()
            .map(|img| texture_bind_group(device, &self.tex_layout, &self.sampler, queue, img));
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, size: [u32; 2]) {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let make = |label, format, samples, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size[0],
                        height: size[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let msaa = make(
            "scene3d msaa",
            COLOR,
            SAMPLES,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let depth = make(
            "scene3d depth",
            DEPTH,
            SAMPLES,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let resolve = make(
            "scene3d resolve",
            COLOR,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let blit_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d blit"),
            layout: &self.blit_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.blit_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&resolve),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.targets = Some(Targets {
            size,
            msaa,
            depth,
            resolve,
            blit_bg,
        });
    }

    /// Upload what changed and draw the scene offscreen (recorded into `encoder`).
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Frame3,
    ) {
        if frame.size[0] == 0 || frame.size[1] == 0 {
            return;
        }
        if self.generation != Some(frame.generation) {
            self.upload(device, queue, &frame.scene);
            self.generation = Some(frame.generation);
        }
        let max = device.limits().max_texture_dimension_2d;
        let size = [frame.size[0].min(max), frame.size[1].min(max)];
        self.ensure_targets(device, size);
        let srgb = if self.srgb { 1.0f32 } else { 0.0 };
        queue.write_buffer(
            &self.blit_buf,
            0,
            bytemuck::cast_slice(&[srgb, 0.0, 0.0, 0.0]),
        );
        let draws = &frame.draws[..frame.draws.len().min(MAX_DRAWS)];
        for (i, d) in draws.iter().enumerate() {
            let u = DrawUniform {
                view_proj: frame.view_proj,
                light: frame.light,
                params: [d.alpha, if d.textured { 1.0 } else { 0.0 }, 0.0, 0.0],
            };
            queue.write_buffer(&self.draw_buf, i as u64 * SLOT, bytemuck::bytes_of(&u));
        }
        let t = self.targets.as_ref().expect("targets");
        let c = frame.clear;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene3d"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &t.msaa,
                depth_slice: None,
                resolve_target: Some(&t.resolve),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(c[0] * c[3]),
                        g: f64::from(c[1] * c[3]),
                        b: f64::from(c[2] * c[3]),
                        a: f64::from(c[3]),
                    }),
                    store: wgpu::StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &t.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        for (i, d) in draws.iter().enumerate() {
            let Some(Some(m)) = self.meshes.get(d.mesh) else {
                continue;
            };
            pass.set_pipeline(if d.transparent {
                &self.blended
            } else {
                &self.opaque
            });
            pass.set_bind_group(0, &self.draw_bg, &[(i as u64 * SLOT) as u32]);
            let tex = match (&self.texture_bg, d.textured) {
                (Some(bg), true) => bg,
                _ => &self.white_bg,
            };
            pass.set_bind_group(1, tex, &[]);
            pass.set_vertex_buffer(0, m.vertices.slice(..));
            pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..m.count, 0, 0..1);
        }
    }

    /// Copy the offscreen image into the current pass (its viewport is the panel).
    pub fn paint(&self, pass: &mut wgpu::RenderPass<'static>) {
        if let Some(t) = &self.targets {
            pass.set_pipeline(&self.blit);
            pass.set_bind_group(0, &t.blit_bg, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

struct Scene3Callback(Frame3);

impl egui_wgpu::CallbackTrait for Scene3Callback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &egui_wgpu::ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(gpu) = resources.get_mut::<Scene3Gpu>() {
            gpu.prepare(device, queue, encoder, &self.0);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &egui_wgpu::CallbackResources,
    ) {
        if let Some(gpu) = resources.get::<Scene3Gpu>() {
            gpu.paint(pass);
        }
    }
}

/// Wrap a frame as an egui shape covering `rect`.
pub fn scene3d_callback(rect: egui::Rect, frame: Frame3) -> egui::Shape {
    egui::Shape::Callback(egui_wgpu::Callback::new_paint_callback(
        rect,
        Scene3Callback(frame),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_looks_at_its_target() {
        let cam = OrbitCamera {
            target: [10.0, 20.0, 5.0],
            yaw: 0.7,
            pitch: 0.4,
            dist: 1000.0,
            fov_y: 0.8,
        };
        let vp = cam.view_proj(1.5);
        let c = transform(&vp, cam.target);
        assert!((c[0] / c[3]).abs() < 1e-5 && (c[1] / c[3]).abs() < 1e-5);
        let z = c[2] / c[3];
        assert!((0.0..1.0).contains(&z), "target depth {z}");
        // Up in the scene is up on screen.
        let up = transform(&vp, [10.0, 20.0, 50.0]);
        assert!(up[1] / up[3] > 0.0);
        // Nearer points get smaller depth.
        let eye = cam.eye();
        let near = [
            cam.target[0] + (eye[0] - cam.target[0]) * 0.5,
            cam.target[1] + (eye[1] - cam.target[1]) * 0.5,
            cam.target[2] + (eye[2] - cam.target[2]) * 0.5,
        ];
        let n = transform(&vp, near);
        assert!(n[2] / n[3] < z);
    }

    #[test]
    fn yaw_zero_looks_north() {
        let cam = OrbitCamera {
            target: [0.0; 3],
            yaw: 0.0,
            pitch: 0.0,
            dist: 100.0,
            fov_y: 0.8,
        };
        let e = cam.eye();
        assert!(e[1] < -99.0 && e[0].abs() < 1e-3);
        // East is to the right.
        let vp = cam.view_proj(1.0);
        let p = transform(&vp, [10.0, 0.0, 0.0]);
        assert!(p[0] / p[3] > 0.0);
    }
}
