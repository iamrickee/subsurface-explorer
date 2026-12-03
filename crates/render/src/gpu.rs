//! GPU side: pipelines, tile texture arrays and overlay meshes, and the
//! per-frame data that drives them. `MapGpu` lives in egui_wgpu's callback
//! resources; each frame the app builds a `MapFrame` and hands it to egui as
//! a paint callback (see [`map_callback`]). The same `prepare`/`paint` pair is
//! used directly by the offscreen tests.

use crate::terrain::{Instance, SLOT, Upload};
use std::ops::Range;
use std::sync::Arc;

/// Colours per overlay mesh (matches `overlay.wgsl`).
pub const OVERLAY_GROUPS: usize = 256;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ViewUniform {
    pub half: [f32; 2],
    pub px_m: f32,
    pub z_factor: f32,
    pub light: [f32; 4],
    pub contour: [f32; 4],
    pub ramp: [f32; 4],
}

/// Shading options the UI controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shading {
    /// Hillshade strength 0..1 (0 = flat colour ramp).
    pub hillshade: f32,
    /// Extra vertical exaggeration on top of the automatic one.
    pub exaggeration: f32,
    pub contours: bool,
    /// Minor contour interval in metres; `None` picks one from the zoom.
    pub contour_interval: Option<f32>,
    pub contour_opacity: f32,
    /// Light azimuth (degrees clockwise from north) and altitude (degrees).
    pub sun_azimuth: f32,
    pub sun_altitude: f32,
    /// Elevation range of the colour ramp (metres).
    pub ramp: [f32; 2],
}

impl Default for Shading {
    fn default() -> Self {
        Self {
            hillshade: 0.85,
            exaggeration: 1.0,
            contours: true,
            contour_interval: None,
            contour_opacity: 0.8,
            sun_azimuth: 315.0,
            sun_altitude: 45.0,
            ramp: [200.0, 600.0],
        }
    }
}

impl Shading {
    /// Minor contour interval for a view where one physical pixel is `px_m`
    /// metres: lines at least ~8 px apart on a 5 % slope, rounded to 1-2-5,
    /// between 1 m (the 10 m DEM's micro-relief is ±0.3–0.5 m) and 50 m
    /// (Minnesota's relief is only ~500 m; the shader fades lines that crowd).
    pub fn interval_for(&self, px_m: f64) -> f32 {
        self.contour_interval.unwrap_or_else(|| {
            crate::camera::nice_step((px_m * 8.0 * 0.05).clamp(1.0, 50.0)) as f32
        })
    }

    /// Slope exaggeration: Minnesota is flat, and coarse views flatten it
    /// further, so exaggerate more the further out the view is.
    pub fn z_factor(&self, px_m: f64) -> f32 {
        self.exaggeration * (px_m / 2.0).sqrt().clamp(1.0, 12.0) as f32
    }

    pub fn uniform(&self, half: [f32; 2], px_m: f64, srgb: bool) -> ViewUniform {
        let (az, alt) = (
            self.sun_azimuth.to_radians(),
            self.sun_altitude.to_radians(),
        );
        ViewUniform {
            half,
            px_m: px_m as f32,
            z_factor: self.z_factor(px_m),
            light: [az.sin() * alt.cos(), az.cos() * alt.cos(), alt.sin(), 0.25],
            contour: [
                self.interval_for(px_m),
                5.0,
                self.contour_opacity,
                if self.contours { 1.0 } else { 0.0 },
            ],
            ramp: [
                self.ramp[0],
                self.ramp[1],
                self.hillshade,
                if srgb { 1.0 } else { 0.0 },
            ],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct OverlayVertex {
    pub p: [f32; 2],
    pub group: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct OverlayUniform {
    pub offset: [f32; 2],
    pub half: [f32; 2],
    pub flags: [f32; 4],
    pub colors: [[f32; 4]; OVERLAY_GROUPS],
}

/// Everything one frame of the map needs on the GPU.
#[derive(Clone, Default)]
pub struct MapFrame {
    pub view: Option<ViewUniform>,
    pub uploads: Vec<Upload>,
    pub instances: Vec<Instance>,
    /// Draw order: (terrain layer, instance range).
    pub layers: Vec<(usize, Range<u32>)>,
    /// Overlay meshes to draw before the terrain (e.g. water under lakes the
    /// DEM has no data for): (mesh id, uniforms).
    pub underlays: Vec<(usize, Arc<OverlayUniform>)>,
    /// Overlay meshes to draw after the terrain: (mesh id, uniforms).
    pub overlays: Vec<(usize, Arc<OverlayUniform>)>,
    /// Line meshes (rivers, roads) to draw last: (mesh id, uniforms).
    pub lines: Vec<(usize, Arc<LineUniform>)>,
}

/// One polyline segment for the line pipeline (mesh-origin metres).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineInstance {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub class: u32,
    pub _pad: u32,
}

/// Line classes per mesh (matches `lines.wgsl`).
pub const LINE_CLASSES: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineUniform {
    pub offset: [f32; 2],
    pub half: [f32; 2],
    /// x: metres per physical pixel; y: 1 if the target is sRGB.
    pub params: [f32; 4],
    /// Camera-relative box (xmin, ymin, xmax, ymax) not to draw in.
    pub exclude: [f32; 4],
    /// Premultiplied colour per class.
    pub colors: [[f32; 4]; LINE_CLASSES],
    /// Width in pixels per class, packed 4 to a vec4 (0 hides a class).
    pub widths: [[f32; 4]; LINE_CLASSES / 4],
}

struct LineMesh {
    segments: wgpu::Buffer,
    count: u32,
    uniform: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

struct LayerTex {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

struct OverlayMesh {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
    uniform: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

pub struct MapGpu {
    terrain: wgpu::RenderPipeline,
    overlay: wgpu::RenderPipeline,
    view_buf: wgpu::Buffer,
    view_bg: wgpu::BindGroup,
    ov_layout: wgpu::BindGroupLayout,
    layers: Vec<LayerTex>,
    capacities: Vec<u32>,
    instances: wgpu::Buffer,
    instance_cap: usize,
    overlays: Vec<Option<OverlayMesh>>,
    line_pipeline: wgpu::RenderPipeline,
    line_meshes: Vec<Option<LineMesh>>,
    srgb: bool,
}

fn premultiplied() -> wgpu::BlendState {
    wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
    }
}

impl MapGpu {
    /// Create pipelines and one tile texture array per requested capacity
    /// (clamped to the device's array-layer limit; see [`MapGpu::capacity`]).
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        samples: u32,
        capacities: &[u32],
    ) -> Self {
        let max_layers = device.limits().max_texture_array_layers;
        let capacities: Vec<u32> = capacities
            .iter()
            .map(|&c| gl_safe_layers(c, max_layers))
            .collect();
        let uniform_entry = |vis| wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: vis,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("map view"),
            entries: &[uniform_entry(
                wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            )],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("terrain tiles"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                    count: None,
                },
            ],
        });
        let nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("terrain heights (nearest)"),
            ..Default::default()
        });
        let ov_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("overlay"),
            entries: &[uniform_entry(
                wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            )],
        });
        let multisample = wgpu::MultisampleState {
            count: samples.max(1),
            ..Default::default()
        };

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("terrain.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("terrain.wgsl").into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("terrain"),
            bind_group_layouts: &[Some(&view_layout), Some(&tex_layout)],
            immediate_size: 0,
        });
        let terrain = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("terrain"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x4, 1 => Float32x2, 2 => Float32, 3 => Uint32, 4 => Uint32x2
                    ],
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample,
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let ov_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("overlay.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("overlay.wgsl").into()),
        });
        let ov_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("overlay"),
            bind_group_layouts: &[Some(&ov_layout)],
            immediate_size: 0,
        });
        let overlay = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("overlay"),
            layout: Some(&ov_pl),
            vertex: wgpu::VertexState {
                module: &ov_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<OverlayVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Uint32],
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample,
            fragment: Some(wgpu::FragmentState {
                module: &ov_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(premultiplied()),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let view_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("map view"),
            size: std::mem::size_of::<ViewUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("map view"),
            layout: &view_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: view_buf.as_entire_binding(),
            }],
        });
        let layers = capacities
            .iter()
            .enumerate()
            .map(|(i, &cap)| {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(&format!("terrain tiles {i}")),
                    size: wgpu::Extent3d {
                        width: SLOT,
                        height: SLOT,
                        depth_or_array_layers: cap,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R32Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2Array),
                    ..Default::default()
                });
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("terrain tiles"),
                    layout: &tex_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&nearest),
                        },
                    ],
                });
                LayerTex {
                    texture,
                    bind_group,
                }
            })
            .collect();
        let ln_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lines.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("lines.wgsl").into()),
        });
        let ln_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lines"),
            bind_group_layouts: &[Some(&ov_layout)],
            immediate_size: 0,
        });
        let line_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lines"),
            layout: Some(&ln_pl),
            vertex: wgpu::VertexState {
                module: &ln_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<LineInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Uint32],
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample,
            fragment: Some(wgpu::FragmentState {
                module: &ln_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(premultiplied()),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let instance_cap = 1024;
        Self {
            line_pipeline,
            line_meshes: Vec::new(),
            terrain,
            overlay,
            view_buf,
            view_bg,
            ov_layout,
            layers,
            capacities,
            instances: Self::instance_buffer(device, instance_cap),
            instance_cap,
            overlays: Vec::new(),
            srgb: format.is_srgb(),
        }
    }

    fn instance_buffer(device: &wgpu::Device, n: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terrain instances"),
            size: (n * std::mem::size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Texture slots available to terrain layer `layer`.
    pub fn capacity(&self, layer: usize) -> u32 {
        self.capacities[layer]
    }

    /// Whether colours must be written linear (the target is an sRGB format).
    pub fn srgb(&self) -> bool {
        self.srgb
    }

    /// Install (or replace) overlay mesh `id`.
    pub fn set_overlay(
        &mut self,
        device: &wgpu::Device,
        id: usize,
        vertices: &[OverlayVertex],
        indices: &[u32],
    ) {
        use wgpu::util::DeviceExt;
        if self.overlays.len() <= id {
            self.overlays.resize_with(id + 1, || None);
        }
        let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("overlay vertices"),
            contents: bytemuck::cast_slice(vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("overlay indices"),
            contents: bytemuck::cast_slice(indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("overlay uniform"),
            size: std::mem::size_of::<OverlayUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("overlay"),
            layout: &self.ov_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        self.overlays[id] = Some(OverlayMesh {
            vertices: vb,
            indices: ib,
            count: indices.len() as u32,
            uniform,
            bind_group,
        });
    }

    /// Upload tiles and per-frame buffers.
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, f: &MapFrame) {
        for u in &f.uploads {
            let Some(layer) = self.layers.get(u.layer) else {
                continue;
            };
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &layer.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: u.slot,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&u.data),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some((u.w + 2) * 4),
                    rows_per_image: Some(u.h + 2),
                },
                wgpu::Extent3d {
                    width: u.w + 2,
                    height: u.h + 2,
                    depth_or_array_layers: 1,
                },
            );
            u.done.store(true, std::sync::atomic::Ordering::Release);
        }
        if let Some(v) = &f.view {
            queue.write_buffer(&self.view_buf, 0, bytemuck::bytes_of(v));
        }
        if f.instances.len() > self.instance_cap {
            self.instance_cap = f.instances.len().next_power_of_two();
            self.instances = Self::instance_buffer(device, self.instance_cap);
        }
        if !f.instances.is_empty() {
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(&f.instances));
        }
        for (id, u) in f.underlays.iter().chain(&f.overlays) {
            if let Some(Some(m)) = self.overlays.get(*id) {
                queue.write_buffer(&m.uniform, 0, bytemuck::bytes_of(&**u));
            }
        }
        for (id, u) in &f.lines {
            if let Some(Some(m)) = self.line_meshes.get(*id) {
                queue.write_buffer(&m.uniform, 0, bytemuck::bytes_of(&**u));
            }
        }
    }

    pub fn paint(&self, pass: &mut wgpu::RenderPass<'_>, f: &MapFrame) {
        self.draw_overlays(pass, &f.underlays);
        if f.view.is_some() && !f.instances.is_empty() {
            pass.set_pipeline(&self.terrain);
            pass.set_bind_group(0, &self.view_bg, &[]);
            let stride = std::mem::size_of::<Instance>() as u64;
            for (layer, range) in &f.layers {
                if range.is_empty() {
                    continue;
                }
                if let Some(l) = self.layers.get(*layer) {
                    pass.set_bind_group(1, &l.bind_group, &[]);
                    // Bind this layer's slice and draw from instance 0: WebGL2 has no
                    // base-instance support, so `draw(.., n0..n1)` with n0 > 0 fails there.
                    let (a, b) = (
                        u64::from(range.start) * stride,
                        u64::from(range.end) * stride,
                    );
                    pass.set_vertex_buffer(0, self.instances.slice(a..b));
                    pass.draw(0..6, 0..range.end - range.start);
                }
            }
        }
        self.draw_overlays(pass, &f.overlays);
        for (id, _) in &f.lines {
            if let Some(Some(m)) = self.line_meshes.get(*id)
                && m.count > 0
            {
                pass.set_pipeline(&self.line_pipeline);
                pass.set_bind_group(0, &m.bind_group, &[]);
                pass.set_vertex_buffer(0, m.segments.slice(..));
                pass.draw(0..6, 0..m.count);
            }
        }
    }

    fn draw_overlays(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        list: &[(usize, Arc<OverlayUniform>)],
    ) {
        for (id, _) in list {
            if let Some(Some(m)) = self.overlays.get(*id) {
                pass.set_pipeline(&self.overlay);
                pass.set_bind_group(0, &m.bind_group, &[]);
                pass.set_vertex_buffer(0, m.vertices.slice(..));
                pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..m.count, 0, 0..1);
            }
        }
    }
}

/// egui paint callback that draws one `MapFrame` with the `MapGpu` stored in
/// the renderer's callback resources.
pub struct MapCallback(pub MapFrame);

impl egui_wgpu::CallbackTrait for MapCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &egui_wgpu::ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(gpu) = resources.get_mut::<MapGpu>() {
            gpu.prepare(device, queue, &self.0);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &egui_wgpu::CallbackResources,
    ) {
        if let Some(gpu) = resources.get::<MapGpu>() {
            gpu.paint(pass, &self.0);
        }
    }
}

/// Wrap a frame as an egui shape covering `rect`.
pub fn map_callback(rect: egui::Rect, frame: MapFrame) -> egui::Shape {
    egui::Shape::Callback(egui_wgpu::Callback::new_paint_callback(
        rect,
        MapCallback(frame),
    ))
}

/// A texture-array layer count that OpenGL / WebGL2 will treat as a 2D array.
/// GL fixes a texture's type when it is created, and wgpu's GL backend infers
/// it from the size: one layer is a plain 2D texture, and a multiple of six
/// is a cube-map array (unsupported on WebGL2; every upload then fails and the
/// terrain reads as zero). So avoid both.
pub fn gl_safe_layers(want: u32, max: u32) -> u32 {
    let mut n = want.clamp(2, max.max(2));
    while n.is_multiple_of(6) && n > 2 {
        n -= 1;
    }
    n
}

impl MapGpu {
    /// Install (or replace) line mesh `id`.
    pub fn set_lines(&mut self, device: &wgpu::Device, id: usize, segments: &[LineInstance]) {
        use wgpu::util::DeviceExt;
        if self.line_meshes.len() <= id {
            self.line_meshes.resize_with(id + 1, || None);
        }
        // A zero-size buffer is invalid: keep one dummy segment.
        let data: &[LineInstance] = if segments.is_empty() {
            &[LineInstance {
                a: [0.0; 2],
                b: [0.0; 2],
                class: 0,
                _pad: 0,
            }]
        } else {
            segments
        };
        let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("line segments"),
            contents: bytemuck::cast_slice(data),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("line uniform"),
            size: std::mem::size_of::<LineUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lines"),
            layout: &self.ov_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        self.line_meshes[id] = Some(LineMesh {
            segments: buf,
            count: segments.len() as u32,
            uniform,
            bind_group,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::gl_safe_layers;

    #[test]
    fn layer_counts_avoid_gl_cube_arrays_and_plain_2d() {
        assert_eq!(gl_safe_layers(192, 256), 191);
        assert_eq!(gl_safe_layers(256, 256), 256);
        assert_eq!(gl_safe_layers(1, 256), 2);
        assert_eq!(gl_safe_layers(6, 256), 5);
        assert_eq!(gl_safe_layers(300, 256), 256);
        for n in 1..600 {
            let k = gl_safe_layers(n, 2048);
            assert!(k >= 2 && !k.is_multiple_of(6));
        }
    }
}
