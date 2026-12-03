//! Offscreen rendering checks for the terrain shader: draw a synthetic ridge
//! through the real pipeline (tile decode → padding → upload → shader) and
//! read the pixels back. Skipped (with a message) when no GPU adapter exists.

use geo_core::grid::Grid;
use geo_core::package::Dem;
use render::{Camera, MapFrame, MapGpu, Shading, TerrainLayer};
use std::sync::Arc;

const PX: u32 = 128;
/// Metres per pixel: the 256 m tile fills the 128 px target.
const MPP: f64 = 2.0;

/// A north-south ridge on a 1 m grid: h = 120 - 0.2·|x| (x from the centre),
/// so the west face looks west and the east face east. A NoData block sits in
/// the north-east corner.
fn ridge(x: f64) -> f64 {
    120.0 - 0.2 * x.abs()
}

fn dem() -> Dem {
    let mut g = Grid::new(-128.0, -128.0, 1.0, 256, 256);
    for j in 0..256 {
        for i in 0..256 {
            let nodata = i >= 224 && j >= 224;
            let x = i as f64 + 0.5 - 128.0;
            g.set(i, j, if nodata { f32::NAN } else { ridge(x) as f32 });
        }
    }
    Dem::from_grids(&[g], 0.01)
}

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    device_on(wgpu::Backends::all())
}

/// A device on specific backends, with WebGL2-like limits for GL (the web
/// fallback's rules: e.g. float textures read without a nearest sampler
/// come back as zeros).
fn device_on(backends: wgpu::Backends) -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
        ..Default::default()
    }))
    .ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
}

/// Render the ridge and return RGBA8 pixels, row 0 = north.
fn render(device: &wgpu::Device, queue: &wgpu::Queue, shading: &Shading) -> Vec<[u8; 4]> {
    let (mut gpu, frame) = ridge_frame(device, queue, shading);
    draw(device, queue, &mut gpu, &frame)
}

fn ridge_frame(
    device: &wgpu::Device,
    _queue: &wgpu::Queue,
    shading: &Shading,
) -> (MapGpu, MapFrame) {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let gpu = MapGpu::new(device, format, 1, &[8]);
    let mut layer = TerrainLayer::new(0, Arc::new(dem()), [0.0, 0.0, 0.0], gpu.capacity(0));
    let cam = Camera {
        center: [0.0, 0.0],
        mpp: MPP,
    };
    let size = [PX as f32, PX as f32];
    let mut frame = MapFrame::default();
    for _ in 0..2000 {
        let (mut up, mut inst) = (Vec::new(), Vec::new());
        layer.frame(&cam, size, 1.0, 16, &mut up, &mut inst);
        frame.uploads.extend(up);
        frame.instances = inst;
        if layer.stats.loading == 0 && layer.stats.fallbacks == 0 && !frame.instances.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(frame.instances.len(), 1, "{:?}", layer.stats);
    frame.layers = vec![(0, 0..1)];
    let half = (f64::from(PX) / 2.0 * MPP) as f32;
    frame.view = Some(shading.uniform([half, half], MPP, false));
    (gpu, frame)
}

/// Draw a frame into a fresh PX × PX target and read it back.
fn draw(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    gpu: &mut MapGpu,
    frame: &MapFrame,
) -> Vec<[u8; 4]> {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    gpu.prepare(device, queue, frame);

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: PX,
            height: PX,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(PX * PX * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        gpu.paint(&mut pass, frame);
    }
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(PX * 4),
                rows_per_image: Some(PX),
            },
        },
        wgpu::Extent3d {
            width: PX,
            height: PX,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([enc.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    slice
        .get_mapped_range()
        .unwrap()
        .as_chunks::<4>()
        .0
        .to_vec()
}

fn lum(p: [u8; 4]) -> f64 {
    0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
}

/// World x (metres from the centre) of pixel column `c`, and y of row `r`.
fn x_of(c: u32) -> f64 {
    (f64::from(c) + 0.5) * MPP - f64::from(PX) / 2.0 * MPP
}
fn y_of(r: u32) -> f64 {
    f64::from(PX) / 2.0 * MPP - (f64::from(r) + 0.5) * MPP
}

#[test]
fn hillshade_contours_and_nodata() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let base = Shading {
        hillshade: 1.0,
        contours: false,
        contour_interval: Some(5.0),
        ramp: [90.0, 125.0],
        ..Default::default()
    };
    let plain = render(&device, &queue, &base);
    let lined = render(
        &device,
        &queue,
        &Shading {
            contours: true,
            contour_opacity: 1.0,
            ..base
        },
    );
    let at = |img: &[[u8; 4]], c: u32, r: u32| img[(r * PX + c) as usize];

    // NoData (north-east corner) is left transparent; everything else is opaque.
    for r in 0..PX {
        for c in 0..PX {
            let (x, y) = (x_of(c), y_of(r));
            let p = at(&plain, c, r);
            if x > 97.0 && y > 97.0 {
                assert_eq!(p[3], 0, "pixel ({c}, {r}) should be NoData");
            } else if x < 94.0 || y < 94.0 {
                assert_eq!(p[3], 255, "pixel ({c}, {r}) should be drawn");
            }
        }
    }

    // Light from the north-west: the west-facing slope is brighter than the
    // east-facing one at the same elevation (same ramp colour).
    let row = PX / 4 * 3;
    for d in [20.0, 40.0, 60.0] {
        let cw = ((-d + 128.0) / MPP) as u32;
        let ce = ((d + 128.0) / MPP) as u32;
        let (w, e) = (lum(at(&plain, cw, row)), lum(at(&plain, ce, row)));
        assert!(w > e + 20.0, "west {w:.0} vs east {e:.0} at |x| = {d}");
    }

    // Contours: pixels the lines darkened sit on multiples of 5 m, and every
    // multiple of 5 m crossing the row gets a line.
    let mut hits = Vec::new();
    for c in 0..PX {
        let d = lum(at(&plain, c, row)) - lum(at(&lined, c, row));
        if d > 8.0 {
            let h = ridge(x_of(c));
            let off = (h / 5.0 - (h / 5.0).round()).abs() * 5.0;
            // A pixel spans 0.4 m of height; lines are about 2 px wide.
            assert!(
                off < 0.65,
                "line at column {c}: h = {h:.2} is {off:.2} m from a contour"
            );
            hits.push((h / 5.0).round() as i32 * 5);
        }
    }
    hits.dedup();
    // Every multiple of 5 m the row climbs through, then descends through.
    let lo = (ridge(x_of(0)) / 5.0).ceil() as i32 * 5;
    let mut expect: Vec<i32> = (lo..=120).step_by(5).collect();
    expect.extend((lo..120).step_by(5).rev());
    assert_eq!(hits, expect);
    assert!(hits.len() >= 9, "{hits:?}");
}

/// Two layers: a coarse base (layer 0) under a finer, smaller one (layer 1).
/// Outside layer 1's extent the base must show; inside, layer 1.
#[test]
fn layers_stack() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut gpu = MapGpu::new(&device, format, 1, &[8, 8]);
    // Base: 512 m square at 4 m, constant 100 m. Top: 128 m square at 1 m, constant 120 m.
    let flat = |x0: f64, cell: f64, n: usize, h: f32| {
        let mut g = Grid::new(x0, x0, cell, n, n);
        g.data.iter_mut().for_each(|v| *v = h);
        Arc::new(Dem::from_grids(&[g], 0.01))
    };
    let mut base = TerrainLayer::new(0, flat(-256.0, 4.0, 128, 100.0), [0.0; 3], gpu.capacity(0));
    let mut top = TerrainLayer::new(1, flat(-64.0, 1.0, 128, 120.0), [0.0; 3], gpu.capacity(1));
    let cam = Camera {
        center: [0.0, 0.0],
        mpp: 4.0,
    };
    let size = [PX as f32, PX as f32];
    let mut frame = MapFrame::default();
    for _ in 0..2000 {
        let (mut up, mut inst) = (Vec::new(), Vec::new());
        base.frame(&cam, size, 1.0, 16, &mut up, &mut inst);
        let n0 = inst.len() as u32;
        top.frame(&cam, size, 1.0, 16, &mut up, &mut inst);
        frame.uploads.extend(up);
        frame.layers = vec![(0, 0..n0), (1, n0..inst.len() as u32)];
        frame.instances = inst;
        if base.stats.loading + top.stats.loading == 0
            && base.stats.tiles > 0
            && top.stats.tiles > 0
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let shading = Shading {
        hillshade: 0.0,
        contours: false,
        ramp: [100.0, 120.0],
        ..Default::default()
    };
    let half = (f64::from(PX) / 2.0 * 4.0) as f32;
    frame.view = Some(shading.uniform([half, half], 4.0, false));
    let px = draw(&device, &queue, &mut gpu, &frame);
    let centre = px[(PX / 2 * PX + PX / 2) as usize];
    let corner = px[(4 * PX + 4) as usize];
    assert_eq!(centre[3], 255);
    assert_eq!(corner[3], 255, "base layer missing outside the top layer");
    assert_ne!(centre, corner, "top layer should differ from the base");
}

/// The same ridge on wgpu's OpenGL backend, which follows the same texture
/// rules as the browser's WebGL2 fallback. Skipped where no GL adapter exists.
#[test]
fn renders_on_opengl_like_webgl2() {
    let Some((device, queue)) = device_on(wgpu::Backends::GL) else {
        eprintln!("no OpenGL adapter; skipping");
        return;
    };
    let shading = Shading {
        hillshade: 1.0,
        contours: false,
        ramp: [90.0, 125.0],
        ..Default::default()
    };
    let px = render(&device, &queue, &shading);
    // Opaque terrain, and not the flat colour a zero height gives: the west
    // and east slopes must differ and the ridge must not be uniform.
    let row = PX / 4 * 3;
    let at = |c: u32| px[(row * PX + c) as usize];
    assert_eq!(at(10)[3], 255);
    let (w, e) = (
        lum(at(((-40.0 + 128.0) / MPP) as u32)),
        lum(at(((40.0 + 128.0) / MPP) as u32)),
    );
    assert!(w > e + 20.0, "GL: west {w:.0} vs east {e:.0}");
}

/// Lines: a horizontal segment is drawn the requested width, in its class
/// colour; nothing is drawn inside the exclusion box or for a hidden class.
#[test]
fn lines_have_width_colour_and_exclusion() {
    use render::{LineInstance, LineUniform};
    let Some((device, queue)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut gpu = MapGpu::new(&device, wgpu::TextureFormat::Rgba8Unorm, 1, &[4]);
    // Target covers ±128 m at 2 m per pixel; the line runs along y = 0.
    let segs = [
        LineInstance {
            a: [-100.0, 0.0],
            b: [100.0, 0.0],
            class: 0,
            _pad: 0,
        },
        LineInstance {
            a: [-100.0, 60.0],
            b: [100.0, 60.0],
            class: 1,
            _pad: 0,
        },
    ];
    gpu.set_lines(&device, 0, &segs);
    let mut colors = [[0.0f32; 4]; 8];
    colors[0] = [1.0, 0.0, 0.0, 1.0];
    colors[1] = [0.0, 0.0, 1.0, 1.0];
    let mut widths = [[0.0f32; 4]; 2];
    widths[0][0] = 6.0; // class 0: 6 px
    widths[0][1] = 0.0; // class 1: hidden
    let half = (f64::from(PX) / 2.0 * MPP) as f32;
    let u = LineUniform {
        offset: [0.0, 0.0],
        half: [half, half],
        params: [MPP as f32, 0.0, 0.0, 0.0],
        exclude: [40.0, -20.0, 80.0, 20.0],
        colors,
        widths,
    };
    let frame = MapFrame {
        lines: vec![(0, Arc::new(u))],
        ..Default::default()
    };
    let px = draw(&device, &queue, &mut gpu, &frame);
    let at = |x: f64, y: f64| {
        let c = ((x + f64::from(half)) / MPP) as u32;
        let r = ((f64::from(half) - y) / MPP) as u32;
        px[(r * PX + c) as usize]
    };
    // On the line: red and opaque; 3 px (6 m) half-width.
    assert_eq!(at(0.0, 0.0), [255, 0, 0, 255]);
    assert_eq!(at(0.0, 4.0)[0], 255);
    assert_eq!(at(0.0, 12.0)[3], 0, "line too wide");
    // Inside the exclusion box: nothing.
    assert_eq!(at(60.0, 0.0)[3], 0);
    // Hidden class: nothing.
    assert_eq!(at(0.0, 60.0)[3], 0);
}

/// The 3D view: depth decides what's in front (not draw order), textured
/// draws take their colour from the texture, transparent draws blend, and the
/// offscreen image is copied into the target.
#[test]
fn scene3d_depth_texture_and_blit() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    scene3d_checks(&device, &queue);
}

/// The same on OpenGL (the WebGL2 fallback's rules).
#[test]
fn scene3d_on_opengl() {
    let Some((device, queue)) = device_on(wgpu::Backends::GL) else {
        eprintln!("no OpenGL adapter; skipping");
        return;
    };
    scene3d_checks(&device, &queue);
}

fn scene3d_checks(device: &wgpu::Device, queue: &wgpu::Queue) {
    use render::scene3d::{Draw3, Frame3, Image3, Mesh3, OrbitCamera, Scene3, Scene3Gpu, Vertex3};
    // A vertical square in the x–z plane at depth y, facing the camera
    // (which sits south, looking north).
    let quad = |y: f32, half: f32, c: [f32; 4], lit: bool| {
        let n = if lit { [0.0, -1.0, 0.0] } else { [0.0; 3] };
        let v = |x: f32, z: f32, u: f32, w: f32| Vertex3 {
            p: [x, y, z],
            n,
            c,
            uv: [u, w],
        };
        Mesh3 {
            vertices: vec![
                v(-half, -half, 0.0, 1.0),
                v(half, -half, 1.0, 1.0),
                v(half, half, 1.0, 0.0),
                v(-half, half, 0.0, 0.0),
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
        }
    };
    let scene = Scene3 {
        meshes: vec![
            quad(0.0, 40.0, [1.0, 0.0, 0.0, 1.0], true), // 0: red, near
            quad(30.0, 80.0, [0.0, 0.0, 1.0, 1.0], false), // 1: blue, far, bigger
            quad(-10.0, 15.0, [1.0, 1.0, 1.0, 1.0], false), // 2: textured, nearest
            quad(-20.0, 80.0, [1.0, 1.0, 1.0, 1.0], false), // 3: white veil
        ],
        // Left half green, right half yellow.
        texture: Some(Image3 {
            width: 2,
            height: 1,
            rgba: vec![0, 255, 0, 255, 255, 255, 0, 255],
        }),
    };
    let cam = OrbitCamera {
        target: [0.0; 3],
        yaw: 0.0,
        pitch: 0.0,
        dist: 200.0,
        fov_y: 0.9,
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut gpu = Scene3Gpu::new(device, format);
    let render = |draws: Vec<Draw3>, gpu: &mut Scene3Gpu| {
        let frame = Frame3 {
            generation: 1,
            scene: std::sync::Arc::new(scene.clone()),
            view_proj: cam.view_proj(1.0),
            light: [0.0, -1.0, 0.0, 0.3],
            size: [PX, PX],
            clear: [0.0, 0.0, 0.0, 1.0],
            draws,
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: PX,
                height: PX,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(PX * PX * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&Default::default());
        gpu.prepare(device, queue, &mut enc, &frame);
        {
            let mut pass = enc
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            gpu.paint(&mut pass);
        }
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(PX * 4),
                    rows_per_image: Some(PX),
                },
            },
            wgpu::Extent3d {
                width: PX,
                height: PX,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let px: Vec<[u8; 4]> = slice
            .get_mapped_range()
            .unwrap()
            .as_chunks::<4>()
            .0
            .to_vec();
        px
    };
    let opaque = |mesh, textured| Draw3 {
        mesh,
        alpha: 1.0,
        textured,
        transparent: false,
    };
    // Far quad drawn last: the near red one must still win in the middle.
    let px = render(vec![opaque(0, false), opaque(1, false)], &mut gpu);
    let at = |px: &[[u8; 4]], x: u32, y: u32| px[(y * PX + x) as usize];
    let mid = at(&px, PX / 2, PX / 2);
    assert!(
        mid[0] > 240 && mid[2] < 10,
        "centre should be red (lit head-on): {mid:?}"
    );
    // Outside the red quad, the bigger blue one shows; outside both, the clear colour.
    let side = at(&px, PX / 2 + 30, PX / 2);
    assert!(side[2] > 240 && side[0] < 10, "blue expected: {side:?}");
    assert_eq!(at(&px, 2, 2), [0, 0, 0, 255]);

    // Textured quad in front: green on its left, yellow on its right.
    let px = render(vec![opaque(1, false), opaque(2, true)], &mut gpu);
    let l = at(&px, PX / 2 - 5, PX / 2);
    let r = at(&px, PX / 2 + 5, PX / 2);
    assert!(l[1] > 200 && l[0] < 80, "left should be green: {l:?}");
    assert!(
        r[0] > 200 && r[1] > 200 && r[2] < 60,
        "right should be yellow: {r:?}"
    );

    // A half-transparent white veil over the blue: a 50/50 mix.
    let veil = Draw3 {
        mesh: 3,
        alpha: 0.5,
        textured: false,
        transparent: true,
    };
    let px = render(vec![opaque(1, false), veil], &mut gpu);
    let m = at(&px, PX / 2, PX / 2);
    assert!(
        (120..=136).contains(&m[0]) && m[2] > 250,
        "veiled blue: {m:?}"
    );
}
