//! The map application: a state view of all 87 counties over a shaded-relief
//! base, and a county view that streams the county's 10 m terrain.

use crate::about;
use crate::bench::{self, Bench};
use crate::data::{CountyData, Pending, StateData};
use crate::inspector;
use crate::section_ui::{self, SectionTool};
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use geo_core::Bbox;
use geo_core::package::{CountyStatus, well_flag};
use render::{Camera, MapFrame, MapGpu, OverlayUniform, Shading, TerrainLayer, map_callback};
use std::sync::Arc;

const STATE_LAYER: usize = 0;
const COUNTY_LAYER: usize = 1;
const COUNTIES_MESH: usize = 0;
/// The same county polygons, drawn in water blue under the terrain: inside
/// Minnesota the DEM only lacks data over large lakes.
const COUNTIES_WATER: usize = 1;
const WATER: [f32; 3] = [0.64, 0.76, 0.86];
/// Mapped lakes and wide rivers (drawn over the terrain).
const LAKE: [f32; 3] = [0.55, 0.70, 0.86];
const STATE_WATER: usize = 2;
const COUNTY_WATER: usize = 3;
const STATE_LINES: usize = 0;
const COUNTY_LINES: usize = 1;
/// Texture slots (tiles) per terrain layer. The state pyramid has ~140 tiles in
/// all; a county view needs at most ~100 at once on a 4K screen.
const STATE_SLOTS: u32 = 192;
const COUNTY_SLOTS: u32 = 256;
/// Tiles copied to the GPU per frame at most (each is ~260 KB).
const UPLOADS_PER_FRAME: usize = 12;
const FLY_SECS: f64 = 0.8;

struct OpenCounty {
    idx: usize,
    data: CountyData,
    layer: TerrainLayer,
}

struct Flight {
    from: Camera,
    to: Camera,
    t0: f64,
}

/// Recent frame times for the status bar.
#[derive(Default)]
struct Perf {
    dts: std::collections::VecDeque<f32>,
    cpu: f32,
}

impl Perf {
    fn push(&mut self, dt: f32, cpu: Option<f32>) {
        self.dts.push_back(dt);
        while self.dts.len() > 90 {
            self.dts.pop_front();
        }
        if let Some(c) = cpu {
            self.cpu = c;
        }
    }

    /// Median frame interval over the window, if frames are being drawn continuously.
    fn frame_ms(&self) -> Option<f32> {
        if self.dts.len() < 10 || self.dts.iter().rev().take(5).any(|&d| d > 0.25) {
            return None;
        }
        let mut v: Vec<f32> = self.dts.iter().copied().collect();
        v.sort_by(f32::total_cmp);
        Some(v[v.len() / 2] * 1000.0)
    }
}

pub struct App {
    state: StateData,
    minnesota: Bbox,
    state_layer: TerrainLayer,
    county_slots: u32,
    open: Option<OpenCounty>,
    pending: Option<Pending>,
    /// The county the view is in (set on click, before its package has loaded).
    focus: Option<usize>,
    cam: Camera,
    cam_ready: bool,
    flight: Option<Flight>,
    shading: Shading,
    hovered: Option<usize>,
    pointer: Option<[f64; 2]>,
    error: Option<String>,
    srgb: bool,
    perf: Perf,
    bench: Option<Bench>,
    open_on_start: Option<usize>,
    start_camera: Option<Camera>,
    shot: Option<Shot>,
    map_size: [f32; 2],
    ppp: f32,
    section: SectionTool,
    show_wells: bool,
    show_water: bool,
    show_roads: bool,
    /// For installing a county's base-map meshes when it opens.
    render_state: eframe::egui_wgpu::RenderState,
    /// The well open in the inspector (row in the county's wells).
    inspect: Option<usize>,
    /// Well to open once the county has loaded (from the URL or command line).
    start_well: Option<u32>,
    /// The view as a URL query (kept in the address bar on the web).
    url: String,
    /// The "Data and model" panel is open.
    show_about: bool,
    /// Graphics backend in use (e.g. "WebGPU", "WebGL2", "Vulkan").
    backend: String,
    start_section: Option<Vec<[f64; 2]>>,
    /// `--export`: (path, PNG requested).
    export: Option<(String, bool)>,
}

/// Start-up options from the command line.
pub struct Options {
    pub county: Option<String>,
    pub bench: bool,
    /// Save a PNG of the window once everything has loaded, then exit.
    pub screenshot: Option<std::path::PathBuf>,
    /// Start at this camera (centre E, N and metres per point).
    pub camera: Option<Camera>,
    /// Draw this section line (absolute E, N vertices) once the county opens.
    pub section: Option<Vec<[f64; 2]>>,
    /// Export that section (.svg or .png) once it is drawn, then exit.
    pub export: Option<String>,
    /// Section settings: vertical exaggeration (None = fit), well buffer (m),
    /// and whether to honour wells that stop in sediment.
    pub ve: Option<f32>,
    pub buffer: Option<f64>,
    pub constrained: bool,
    /// Open this well (CWI id) in the inspector once the county loads.
    pub well: Option<u32>,
    /// Show the section in 3D.
    pub view3d: bool,
}

impl Options {
    pub fn none() -> Self {
        Self {
            county: None,
            bench: false,
            screenshot: None,
            camera: None,
            section: None,
            export: None,
            ve: None,
            buffer: None,
            constrained: false,
            well: None,
            view3d: false,
        }
    }
}

/// A pending `--screenshot`.
struct Shot {
    path: std::path::PathBuf,
    settled: u32,
    requested: bool,
    done: Arc<std::sync::Mutex<Option<Result<(), String>>>>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        state: StateData,
        opts: Options,
    ) -> Result<Self, String> {
        let (open, bench) = (opts.county, opts.bench);
        let rs = cc
            .wgpu_render_state
            .as_ref()
            .ok_or("the map needs the wgpu renderer")?;
        let mut gpu = MapGpu::new(
            &rs.device,
            rs.target_format,
            1,
            &[STATE_SLOTS, COUNTY_SLOTS],
        );
        let (verts, idx) = render::overlay_mesh(&state.counties_mesh);
        gpu.set_overlay(&rs.device, COUNTIES_MESH, &verts, &idx);
        gpu.set_overlay(&rs.device, COUNTIES_WATER, &verts, &idx);
        let (state_slots, county_slots, srgb) = (gpu.capacity(0), gpu.capacity(1), gpu.srgb());
        if let Some(l) = &state.basemap.lines {
            gpu.set_lines(&rs.device, STATE_LINES, &render::line_instances(l));
        }
        if let Some(w) = &state.basemap.water {
            let (v, i) = render::overlay_mesh(w);
            gpu.set_overlay(&rs.device, STATE_WATER, &v, &i);
        }
        rs.renderer.write().callback_resources.insert(gpu);
        rs.renderer
            .write()
            .callback_resources
            .insert(render::scene3d::Scene3Gpu::new(
                &rs.device,
                rs.target_format,
            ));
        let render_state = rs.clone();

        let mut minnesota = Bbox::empty();
        for c in &state.counties {
            minnesota.include(c.bbox.xmin, c.bbox.ymin);
            minnesota.include(c.bbox.xmax, c.bbox.ymax);
        }
        let open_on_start = match open {
            Some(name) => Some(
                state
                    .counties
                    .iter()
                    .position(|c| {
                        c.name.eq_ignore_ascii_case(&name) || c.slug.eq_ignore_ascii_case(&name)
                    })
                    .ok_or_else(|| format!("no county called {name:?}"))?,
            ),
            None => None,
        };
        let state_layer = TerrainLayer::new(
            STATE_LAYER,
            state.dem.clone(),
            state.meta.origin,
            state_slots,
        );
        let shading = Shading {
            ramp: state.meta.elevation_range,
            ..Default::default()
        };
        let backend = match rs.adapter.get_info().backend {
            eframe::wgpu::Backend::BrowserWebGpu => "WebGPU".to_string(),
            eframe::wgpu::Backend::Gl if cfg!(target_arch = "wasm32") => "WebGL2".to_string(),
            b => format!("{b:?}"),
        };
        if bench {
            let info = rs.adapter.get_info();
            println!(
                "adapter: {} ({:?}, {:?})",
                info.name, info.backend, info.device_type
            );
        }
        Ok(Self {
            state,
            minnesota,
            state_layer,
            county_slots,
            open: None,
            pending: None,
            focus: None,
            cam: Camera {
                center: [0.0, 0.0],
                mpp: 1000.0,
            },
            cam_ready: false,
            flight: None,
            shading,
            hovered: None,
            pointer: None,
            error: None,
            srgb,
            perf: Perf::default(),
            bench: bench.then(Bench::default),
            open_on_start,
            start_camera: opts.camera,
            start_section: opts.section,
            start_well: opts.well,
            url: String::new(),
            show_about: false,
            export: opts.export.map(|p| (p, false)),
            shot: opts.screenshot.map(|path| Shot {
                path,
                settled: 0,
                requested: false,
                done: Arc::default(),
            }),
            map_size: [1.0, 1.0],
            ppp: 1.0,
            section: SectionTool::with_settings(
                opts.ve,
                opts.buffer,
                opts.constrained,
                opts.view3d,
            ),
            show_wells: true,
            show_water: true,
            show_roads: true,
            render_state,
            inspect: None,
            backend,
        })
    }

    fn state_camera(&self) -> Camera {
        Camera::fit(&self.minnesota, self.map_size, 0.03)
    }

    fn county_camera(&self, idx: usize) -> Camera {
        Camera::fit(&self.state.counties[idx].bbox, self.map_size, 0.06)
    }

    fn fly(&mut self, to: Camera, now: f64) {
        self.flight = Some(Flight {
            from: self.cam,
            to,
            t0: now,
        });
    }

    fn open_county(&mut self, idx: usize, ctx: &egui::Context, now: f64) {
        self.focus = Some(idx);
        let to = self.county_camera(idx);
        self.fly(to, now);
        if self.open.as_ref().is_some_and(|o| o.idx == idx)
            || self.pending.as_ref().is_some_and(|p| p.county == idx)
        {
            return;
        }
        self.open = None;
        self.section.reset();
        let c = &self.state.counties[idx];
        self.pending = Some(Pending::start(&self.state.base, idx, &c.slug, ctx.clone()));
    }

    fn back_to_state(&mut self, now: f64) {
        self.section.reset();
        self.inspect = None;
        self.open = None;
        self.pending = None;
        self.focus = None;
        let to = self.state_camera();
        self.fly(to, now);
    }

    fn poll_pending(&mut self) {
        let Some(p) = &self.pending else {
            return;
        };
        let Some(r) = p.poll() else {
            return;
        };
        let idx = p.county;
        self.pending = None;
        match r {
            Ok(d) => {
                self.section.reset();
                self.inspect = None;
                {
                    let rs = &self.render_state;
                    let mut r = rs.renderer.write();
                    if let Some(gpu) = r.callback_resources.get_mut::<MapGpu>() {
                        let segs = d
                            .basemap
                            .lines
                            .as_ref()
                            .map(render::line_instances)
                            .unwrap_or_default();
                        gpu.set_lines(&rs.device, COUNTY_LINES, &segs);
                        let (v, i) = d
                            .basemap
                            .water
                            .as_ref()
                            .map(render::overlay_mesh)
                            .unwrap_or_default();
                        gpu.set_overlay(&rs.device, COUNTY_WATER, &v, &i);
                    }
                }
                self.open = Some(OpenCounty {
                    idx,
                    layer: TerrainLayer::new(
                        COUNTY_LAYER,
                        d.dem.clone(),
                        d.meta.origin,
                        self.county_slots,
                    ),
                    data: d,
                });
            }
            Err(e) => {
                self.error = Some(format!(
                    "Couldn't open {}: {e}",
                    self.state.counties[idx].name
                ));
                self.focus = None;
            }
        }
    }

    fn loading(&self) -> bool {
        self.pending.is_some()
            || self.state_layer.stats.loading > 0
            || self
                .open
                .as_ref()
                .is_some_and(|o| o.layer.stats.loading > 0)
    }

    fn elevation_at(&self, p: [f64; 2]) -> Option<f32> {
        self.open
            .as_ref()
            .and_then(|o| o.layer.height_at(p[0], p[1]))
            .or_else(|| self.state_layer.height_at(p[0], p[1]))
    }
}

// ---------------------------------------------------------------- colours

/// Map tint and legend swatch per status. Ready counties are outlined, not
/// filled, so they are the only ones that show the terrain as is. The others
/// differ by lightness (the terrain ramp already uses greens, yellows and
/// browns, so hues would blend in), plus orange for the one actionable case.
fn status_colour(s: CountyStatus) -> Color32 {
    match s {
        CountyStatus::Ready => Color32::from_rgb(38, 110, 190),
        CountyStatus::Available => Color32::from_rgb(175, 175, 175),
        CountyStatus::TooFewWells => Color32::from_rgb(244, 114, 48),
        CountyStatus::InProgress => Color32::from_rgb(240, 240, 240),
        CountyStatus::NoDigitalData | CountyStatus::NoAtlas => Color32::from_rgb(70, 72, 78),
    }
}

/// How strongly each status veils the terrain.
fn status_alpha(s: CountyStatus) -> f32 {
    match s {
        CountyStatus::Ready => 0.0,
        CountyStatus::InProgress => 0.62,
        _ => 0.55,
    }
}

fn status_label(s: CountyStatus) -> &'static str {
    match s {
        CountyStatus::Ready => "Ready to explore",
        CountyStatus::Available => "Atlas available, not processed yet",
        CountyStatus::TooFewWells => "Too few wells reach bedrock",
        CountyStatus::InProgress => "Atlas in progress",
        CountyStatus::NoDigitalData => "Atlas has no digital data",
        CountyStatus::NoAtlas => "No county atlas",
    }
}

/// The terrain shader's colour ramp, for the legend (keep in step with terrain.wgsl).
fn ramp_colour(t: f32) -> Color32 {
    let stops = [
        [0.42, 0.58, 0.40],
        [0.64, 0.72, 0.47],
        [0.86, 0.83, 0.60],
        [0.78, 0.65, 0.47],
        [0.66, 0.53, 0.42],
    ];
    let t = t.clamp(0.0, 1.0) * 4.0;
    let i = (t.floor() as usize).min(3);
    let f = t - i as f32;
    let c: Vec<u8> = (0..3)
        .map(|k| ((stops[i][k] + (stops[i + 1][k] - stops[i][k]) * f) * 255.0).round() as u8)
        .collect();
    Color32::from_rgb(c[0], c[1], c[2])
}

fn premul(c: [f32; 3], a: f32) -> [f32; 4] {
    [c[0] * a, c[1] * a, c[2] * a, a]
}

fn fmt_m(m: f64) -> String {
    if m >= 1000.0 {
        format!("{} km", m / 1000.0)
    } else {
        format!("{m} m")
    }
}

fn fmt_int(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

// ---------------------------------------------------------------- UI

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let (now, dt) = ctx.input(|i| (i.time, i.unstable_dt));
        self.perf.push(dt, frame.info().cpu_usage);
        self.poll_pending();
        // Download the terrain chunks last frame's drawing and sampling asked for.
        #[cfg(target_arch = "wasm32")]
        if let Some(o) = &self.open {
            crate::web::fetch_dem_chunks(
                &self.state.base,
                &self.state.counties[o.idx].slug,
                &o.data.dem,
                &ctx,
            );
        }

        if self.bench.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.section.drawing {
                self.section.drawing = false;
            } else if self.focus.is_some() {
                self.back_to_state(now);
            }
        }
        if let Some(o) = &self.open {
            if let Some(l) = self.start_section.take() {
                self.section.set_line(l);
            }
            if let Some(id) = self.start_well.take() {
                self.inspect = o.data.wells.id.iter().position(|&w| w == id);
            }
            self.section.update(&o.data);
        }

        self.top_bar(ui, now);
        self.status_bar(ui);
        self.side_panel(ui, now);
        if let Some(o) = &self.open
            && (self.section.has_line() || self.section.drawing)
        {
            let name = self.state.counties[o.idx].name.clone();
            // 3D gets its own (taller) panel size.
            let (id, h) = if self.section.mode3d {
                ("section3d", 520.0)
            } else {
                ("section", 360.0)
            };
            egui::Panel::bottom(id)
                .resizable(true)
                .default_size(h)
                .min_size(200.0)
                .show(ui, |ui| self.section.panel(ui, &o.data, &name));
        }
        if let Some(r) = self.section.clicked_well.take() {
            self.inspect = Some(r);
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.map(ui, now));
        if let Some(o) = &self.open {
            inspector::window(
                &ctx,
                &mut self.inspect,
                &o.data,
                self.section.honour_constraints,
            );
        }
        about::window(
            &ctx,
            &mut self.show_about,
            &self.state,
            self.open.as_ref().map(|o| &o.data),
        );

        if let Some(b) = &mut self.bench {
            match b.after_frame(
                &self.state_layer.stats,
                self.open.as_ref().map(|o| &o.layer.stats),
                (self.section.computes, self.section.compute_ms),
            ) {
                bench::Action::Continue => {}
                bench::Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
        }
        self.screenshot_step(&ctx);
        self.export_step(&ctx);
        self.sync_url();
        if self.flight.is_some()
            || self.loading()
            || self.bench.is_some()
            || self.shot.is_some()
            || self.section.is_dirty()
            || self.export.is_some()
        {
            ctx.request_repaint();
        }
    }
}

impl App {
    fn top_bar(&mut self, ui: &mut egui::Ui, now: f64) {
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Minnesota Subsurface Explorer");
                ui.separator();
                if let Some(f) = self.focus {
                    if ui.link("Minnesota").clicked() {
                        self.back_to_state(now);
                    }
                    ui.label("›");
                    ui.strong(format!("{} County", self.state.counties[f].name));
                    if self.pending.is_some() {
                        ui.spinner();
                    }
                    if self.open.is_some() {
                        ui.separator();
                        let was = self.section.drawing;
                        let mut on = was;
                        ui.toggle_value(&mut on, "Draw section")
                            .on_hover_text("Drag for a straight line, or click points and double-click to finish. Drag a vertex to move it, right-click it to delete it.");
                        if on && !was {
                            // A new line each time drawing starts.
                            self.section.clear();
                        }
                        self.section.drawing = on;
                        if self.section.has_line() && ui.button("Clear section").clicked() {
                            self.section.clear();
                        }
                    }
                } else {
                    ui.strong("Minnesota");
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.menu_button("Display", |ui| self.display_menu(ui));
                    ui.toggle_value(&mut self.show_about, "Data and model");
                    if cfg!(target_arch = "wasm32")
                        && ui
                            .button("Copy link")
                            .on_hover_text("A link to this view: county, section line and inspected well")
                            .clicked()
                    {
                        ui.ctx().copy_text(self.view_link());
                    }
                    if let Some(e) = self.error.clone() {
                        if ui.small_button("✕").clicked() {
                            self.error = None;
                        }
                        ui.colored_label(Color32::from_rgb(200, 60, 50), e);
                    }
                });
            });
        });
    }

    fn display_menu(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.show_wells, "Wells (county view, zoomed in)");
        ui.checkbox(&mut self.show_water, "Rivers and lakes");
        ui.checkbox(&mut self.show_roads, "Roads");
        ui.separator();
        let s = &mut self.shading;
        ui.add(egui::Slider::new(&mut s.hillshade, 0.0..=1.0).text("Hillshade"));
        ui.add(
            egui::Slider::new(&mut s.exaggeration, 0.25..=4.0)
                .logarithmic(true)
                .text("Relief exaggeration"),
        );
        ui.add(egui::Slider::new(&mut s.sun_azimuth, 0.0..=360.0).text("Sun direction (°)"));
        ui.separator();
        ui.checkbox(&mut s.contours, "Contours");
        ui.add_enabled_ui(s.contours, |ui| {
            let mut auto = s.contour_interval.is_none();
            if ui.checkbox(&mut auto, "Interval from zoom").changed() {
                s.contour_interval = if auto { None } else { Some(10.0) };
            }
            if let Some(iv) = &mut s.contour_interval {
                ui.add(
                    egui::Slider::new(iv, 1.0..=100.0)
                        .logarithmic(true)
                        .text("Interval (m)"),
                );
            }
            ui.add(egui::Slider::new(&mut s.contour_opacity, 0.0..=1.0).text("Contour opacity"));
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                match self.pointer {
                    Some(p) => {
                        ui.monospace(format!("E {:.0}  N {:.0}  (UTM 15N)", p[0], p[1]));
                        match self.elevation_at(p) {
                            Some(z) => ui.monospace(format!("ground {z:.1} m")),
                            None => ui.monospace("ground –"),
                        };
                    }
                    None => {
                        ui.monospace("E –  N –");
                    }
                }
                ui.separator();
                let px_m = self.cam.mpp / f64::from(ui.ctx().pixels_per_point());
                let st = self
                    .open
                    .as_ref()
                    .map_or(self.state_layer.stats, |o| o.layer.stats);
                ui.monospace(format!(
                    "terrain {} m cells · {:.1} m/px · contours {} m",
                    st.cell,
                    px_m,
                    self.shading.interval_for(px_m)
                ));
                if self.loading() {
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    match self.perf.frame_ms() {
                        Some(ms) => ui.monospace(format!(
                            "{} · {:.0} fps · {ms:.1} ms (CPU {:.1} ms)",
                            self.backend,
                            1000.0 / ms,
                            self.perf.cpu * 1000.0
                        )),
                        None => ui.monospace(format!(
                            "{} · idle (CPU {:.1} ms)",
                            self.backend,
                            self.perf.cpu * 1000.0
                        )),
                    };
                });
            });
            ui.small(
                "Interpolated model — not a substitute for site investigation. \
                 Terrain: MnGeo lidar. Counties and atlas status: Minnesota Geological Survey.",
            );
        });
    }

    fn side_panel(&mut self, ui: &mut egui::Ui, now: f64) {
        egui::Panel::right("side")
            .resizable(false)
            .exact_size(270.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        match self.focus {
                            None => self.state_info(ui, now),
                            Some(f) => self.county_info(ui, f),
                        }
                        ui.add_space(12.0);
                        self.legend(ui);
                    });
            });
    }

    fn state_info(&mut self, ui: &mut egui::Ui, now: f64) {
        ui.heading("Counties");
        ui.label("Click a blue-outlined county to open it. Shaded counties can't be opened; hover one to see why.");
        ui.add_space(6.0);
        let rows: [(&[CountyStatus], &str); 5] = [
            (&[CountyStatus::Ready], status_label(CountyStatus::Ready)),
            (
                &[CountyStatus::TooFewWells],
                status_label(CountyStatus::TooFewWells),
            ),
            (
                &[CountyStatus::InProgress],
                status_label(CountyStatus::InProgress),
            ),
            (
                &[CountyStatus::Available],
                status_label(CountyStatus::Available),
            ),
            (
                &[CountyStatus::NoDigitalData, CountyStatus::NoAtlas],
                "No digital atlas",
            ),
        ];
        for (group, label) in rows {
            let s = group[0];
            let n = self
                .state
                .counties
                .iter()
                .filter(|c| group.contains(&c.status))
                .count();
            if n == 0 && s != CountyStatus::Ready {
                continue;
            }
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                if s == CountyStatus::Ready {
                    let k = Stroke::new(2.0, status_colour(s));
                    ui.painter()
                        .rect_stroke(r.shrink(1.0), 2.0, k, egui::StrokeKind::Inside);
                } else {
                    ui.painter().rect_filled(r, 2.0, status_colour(s));
                    let edge = Stroke::new(1.0, Color32::from_gray(120));
                    ui.painter()
                        .rect_stroke(r, 2.0, edge, egui::StrokeKind::Inside);
                }
                ui.label(format!("{label} ({n})"));
            });
        }
        ui.add_space(8.0);
        let ready: Vec<usize> = (0..self.state.counties.len())
            .filter(|&i| self.state.counties[i].ready())
            .collect();
        for i in ready {
            let c = &self.state.counties[i];
            let size = c
                .package_bytes
                .map_or(String::new(), |b| format!(" ({:.0} MB)", b as f64 / 1e6));
            if ui.button(format!("Open {} County{size}", c.name)).clicked() {
                let ctx = ui.ctx().clone();
                self.open_county(i, &ctx, now);
            }
        }
    }

    fn county_info(&self, ui: &mut egui::Ui, f: usize) {
        let c = &self.state.counties[f];
        ui.heading(format!("{} County", c.name));
        let Some(o) = self.open.as_ref().filter(|o| o.idx == f) else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(match c.package_bytes {
                    Some(b) => format!("Loading the county package ({:.0} MB)…", b as f64 / 1e6),
                    None => "Loading the county package…".into(),
                });
            });
            if let Some(p) = &self.pending {
                let (done, all) = p.progress();
                if all > 0 {
                    ui.add(
                        egui::ProgressBar::new(done as f32 / all as f32)
                            .text(format!("{done} of {all} files")),
                    );
                }
            }
            return;
        };
        let m = &o.data.meta;
        // Plain wrapping rows (a Grid sizes itself over two passes, and its
        // long cells overflowed the fixed-width panel).
        let row = |ui: &mut egui::Ui, k: &str, v: String| {
            ui.horizontal_wrapped(|ui| {
                ui.strong(k);
                ui.label(v);
            });
        };
        row(
            ui,
            "Wells:",
            format!(
                "{} in the county, {} including the 3 km buffer",
                fmt_int(m.counts.wells_in_county),
                fmt_int(m.counts.wells)
            ),
        );
        row(
            ui,
            "Reaching bedrock:",
            fmt_int(m.counts.wells_reaching_bedrock),
        );
        row(ui, "Log intervals:", fmt_int(m.counts.intervals));
        row(ui, "Bedrock units:", m.column.len().to_string());
        row(
            ui,
            "Terrain:",
            format!(
                "{} m lidar, {} levels",
                m.dem.cells.first().copied().unwrap_or(0.0),
                m.dem.cells.len()
            ),
        );
        row(
            ui,
            "Package:",
            c.package_bytes.map_or("–".into(), |b| {
                format!("{:.0} MB, built {}", b as f64 / 1e6, m.built)
            }),
        );
        ui.add_space(6.0);
        ui.collapsing("Sources", |ui| {
            for a in &m.attribution {
                ui.small(a);
            }
        });
        if let Some(s) = m.surfaces.iter().find(|s| s.id == "bedrock") {
            ui.add_space(6.0);
            ui.small(format!(
                "Bedrock surface: {} from {} wells. Checked on held-out {:.0} km blocks: typical error {:.0} m (RMSE {:.0} m); {:.0}% of held-out wells inside the 95% band.",
                s.method,
                fmt_int(s.wells),
                s.cv_block_m / 1000.0,
                s.cv_mae_m.unwrap_or(f64::NAN),
                s.cv_rmse_m.unwrap_or(f64::NAN),
                s.cv_cover_95.unwrap_or(f64::NAN) * 100.0
            ));
        }
        ui.add_space(8.0);
        section_ui::legend(ui, Some(&o.data));
    }

    fn legend(&self, ui: &mut egui::Ui) {
        ui.strong("Ground elevation");
        let w = ui.available_width().min(230.0);
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, 12.0), Sense::hover());
        let n = 48;
        for k in 0..n {
            let t0 = k as f32 / n as f32;
            let x0 = r.left() + r.width() * t0;
            let x1 = r.left() + r.width() * (k + 1) as f32 / n as f32;
            ui.painter().rect_filled(
                Rect::from_min_max(Pos2::new(x0, r.top()), Pos2::new(x1 + 0.5, r.bottom())),
                0.0,
                ramp_colour(t0 + 0.5 / n as f32),
            );
        }
        ui.horizontal(|ui| {
            let [lo, hi] = self.shading.ramp;
            ui.small(format!("{lo:.0} m"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.small(format!("{hi:.0} m (NAVD88)"));
            });
        });
        if self.shading.contours {
            ui.small(format!(
                "Contours every {} m; heavier every {} m.",
                self.shading
                    .interval_for(self.cam.mpp / f64::from(ui.ctx().pixels_per_point())),
                self.shading
                    .interval_for(self.cam.mpp / f64::from(ui.ctx().pixels_per_point()))
                    * 5.0
            ));
        }
    }

    // ------------------------------------------------------------ the map

    fn map(&mut self, ui: &mut egui::Ui, now: f64) {
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        self.map_size = [rect.width().max(1.0), rect.height().max(1.0)];
        self.ppp = ui.ctx().pixels_per_point();
        let size = self.map_size;
        if !self.cam_ready {
            self.cam = self.state_camera();
            self.cam_ready = true;
            if let Some(i) = self.open_on_start.take() {
                let ctx = ui.ctx().clone();
                self.open_county(i, &ctx, now);
                self.flight = None;
                self.cam = self.county_camera(i);
            }
            if let Some(c) = self.start_camera.take() {
                self.cam = c;
            }
        }
        let centre = rect.center();
        let rel_of = |p: Pos2| [p.x - centre.x, p.y - centre.y];
        let mut section_used = false;

        if let Some(mut b) = self.bench.take() {
            let step = b.camera(now, self);
            self.bench = Some(b);
            if let Some(i) = step.open {
                let ctx = ui.ctx().clone();
                self.open_county(i, &ctx, now);
                self.flight = None;
            }
            if let Some(c) = step.camera {
                self.cam = c;
            }
            if let Some(l) = step.section {
                self.bench_set_section(l);
            }
            self.pointer = None;
        } else {
            // The section tool gets first pick of drags (vertices) and clicks (drawing).
            if self.open.is_some() {
                section_used = self.section.map_input(ui, &resp, &self.cam, centre);
                if let Some(p) = resp.hover_pos() {
                    if self.section.over_vertex(&self.cam, centre, p) {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                    } else if self.section.drawing {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                    }
                }
            }
            if resp.dragged() && !section_used {
                let d = resp.drag_delta();
                self.cam.pan([d.x, d.y]);
                self.flight = None;
            }
            self.pointer = resp.hover_pos().map(|p| self.cam.world_at(rel_of(p)));
            if let Some(p) = resp.hover_pos() {
                let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
                let f = f64::from(zoom) * (f64::from(scroll) * 0.003).exp();
                if (f - 1.0).abs() > 1e-6 {
                    self.cam.zoom_at(rel_of(p), f);
                    self.flight = None;
                }
                if resp.double_clicked() && !section_used && !self.section.drawing {
                    let mut to = self.cam;
                    to.zoom_at(rel_of(p), 2.5);
                    self.fly(to, now);
                }
            }
        }
        if let Some(f) = &self.flight {
            let t = ((now - f.t0) / FLY_SECS).clamp(0.0, 1.0);
            let e = t * t * (3.0 - 2.0 * t);
            self.cam = f.from.lerp(&f.to, e);
            if t >= 1.0 {
                self.flight = None;
            }
        }

        self.hovered = self.pointer.and_then(|w| {
            self.state
                .counties
                .iter()
                .position(|c| c.contains(w[0], w[1]))
        });
        // A click on a well (when they're shown) opens the inspector.
        if resp.clicked()
            && !section_used
            && !self.section.drawing
            && self.show_wells
            && self.cam.mpp <= 40.0
            && let (Some(o), Some(p)) = (&self.open, resp.interact_pointer_pos())
            && let Some(row) = inspector::pick(&o.data, &self.cam, centre, p, 7.0)
        {
            self.inspect = Some(row);
        } else if resp.clicked()
            && !section_used
            && !self.section.drawing
            && let Some(h) = self.hovered
            && self.state.counties[h].ready()
            && self.focus != Some(h)
        {
            let ctx = ui.ctx().clone();
            self.open_county(h, &ctx, now);
        }

        // Terrain and county fills on the GPU.
        let ppp = ui.ctx().pixels_per_point();
        let mut fr = MapFrame::default();
        self.state_layer.frame(
            &self.cam,
            size,
            ppp,
            UPLOADS_PER_FRAME,
            &mut fr.uploads,
            &mut fr.instances,
        );
        let n0 = fr.instances.len() as u32;
        fr.layers.push((STATE_LAYER, 0..n0));
        if let Some(o) = &mut self.open {
            o.layer.frame(
                &self.cam,
                size,
                ppp,
                UPLOADS_PER_FRAME,
                &mut fr.uploads,
                &mut fr.instances,
            );
            fr.layers
                .push((COUNTY_LAYER, n0..fr.instances.len() as u32));
        }
        for l in std::iter::once(&self.state_layer).chain(self.open.as_ref().map(|o| &o.layer)) {
            for e in l.take_errors() {
                self.error = Some(e);
            }
        }
        let half = [
            (f64::from(size[0]) / 2.0 * self.cam.mpp) as f32,
            (f64::from(size[1]) / 2.0 * self.cam.mpp) as f32,
        ];
        let px_m = self.cam.mpp / f64::from(ppp);
        fr.view = Some(self.shading.uniform(half, px_m, self.srgb));
        let fills = self.county_fills(half);
        let mut water = fills;
        water.colors = [premul(WATER, 1.0); render::gpu::OVERLAY_GROUPS];
        fr.underlays.push((COUNTIES_WATER, Arc::new(water)));
        if self.show_water {
            let water = |origin: [f64; 3]| {
                let mut u = fills;
                u.offset = [
                    (origin[0] - self.cam.center[0]) as f32,
                    (origin[1] - self.cam.center[1]) as f32,
                ];
                u.colors = [premul(LAKE, 1.0); render::gpu::OVERLAY_GROUPS];
                Arc::new(u)
            };
            if self.state.basemap.water.is_some() {
                fr.overlays
                    .push((STATE_WATER, water(self.state.meta.origin)));
            }
            if let Some(o) = &self.open
                && o.data.basemap.water.is_some()
            {
                fr.overlays.push((COUNTY_WATER, water(o.data.meta.origin)));
            }
        }
        fr.overlays.push((COUNTIES_MESH, Arc::new(fills)));
        self.push_lines(&mut fr, half, px_m);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::from_rgb(222, 226, 230));
        painter.add(map_callback(rect, fr));

        self.draw_outlines(&painter, rect);
        if let Some(o) = &self.open {
            if self.show_wells {
                draw_wells(&painter, &self.cam, centre, rect, &o.data);
            }
            if let Some(r) = self.inspect {
                let q = [
                    f64::from(o.data.wells.x[r]) + o.data.meta.origin[0],
                    f64::from(o.data.wells.y[r]) + o.data.meta.origin[1],
                ];
                let s = self.cam.screen_of(q);
                let pos = Pos2::new(centre.x + s[0], centre.y + s[1]);
                painter.circle_stroke(pos, 8.0, Stroke::new(2.5, Color32::WHITE));
                painter.circle_stroke(pos, 8.0, Stroke::new(1.0, Color32::from_rgb(220, 40, 40)));
            }
            self.section
                .draw_map(&painter, &self.cam, centre, &o.data, resp.hover_pos());
        }
        self.draw_scale_bar(&painter, rect);

        if self.bench.is_none()
            && let Some(h) = self.hovered
            && !resp.dragged()
            && !self.section.drawing
            && self.focus != Some(h)
        {
            let c = &self.state.counties[h];
            let open = self.focus == Some(h);
            resp.on_hover_ui_at_pointer(|ui| {
                ui.strong(format!("{} County", c.name));
                if c.ready() {
                    if !open {
                        ui.label("Click to open");
                    }
                } else {
                    ui.label(if c.reason.is_empty() {
                        status_label(c.status)
                    } else {
                        &c.reason
                    });
                }
            });
        }
    }

    /// Fill colours per county for this frame (premultiplied).
    fn county_fills(&self, half: [f32; 2]) -> OverlayUniform {
        let o = self.state.meta.origin;
        // Behind an open county: a neutral veil.
        let grey = [0.55, 0.56, 0.58];
        let mut u = OverlayUniform {
            offset: [
                (o[0] - self.cam.center[0]) as f32,
                (o[1] - self.cam.center[1]) as f32,
            ],
            half,
            flags: [if self.srgb { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
            colors: [[0.0; 4]; render::gpu::OVERLAY_GROUPS],
        };
        for (i, c) in self.state.counties.iter().enumerate() {
            let hovered = self.hovered == Some(i);
            let colour = match self.focus {
                Some(f) if f == i => [0.0; 4],
                Some(_) => premul(grey, if c.ready() { 0.3 } else { 0.42 }),
                None if c.ready() => {
                    if hovered {
                        premul([1.0, 1.0, 1.0], 0.22)
                    } else {
                        [0.0; 4]
                    }
                }
                None => {
                    let k = status_colour(c.status);
                    let rgb = [k.r(), k.g(), k.b()].map(|v| f32::from(v) / 255.0);
                    premul(
                        rgb,
                        status_alpha(c.status) + if hovered { 0.15 } else { 0.0 },
                    )
                }
            };
            u.colors[c.group as usize] = colour;
        }
        u
    }

    fn draw_outlines(&self, painter: &egui::Painter, rect: Rect) {
        let vis = self.cam.visible(self.map_size);
        let centre = rect.center();
        let to_screen = |p: &[f64; 2]| {
            let s = self.cam.screen_of(*p);
            Pos2::new(centre.x + s[0], centre.y + s[1])
        };
        let draw = |i: usize, stroke: Stroke| {
            let c = &self.state.counties[i];
            if c.bbox.xmax < vis.xmin
                || c.bbox.xmin > vis.xmax
                || c.bbox.ymax < vis.ymin
                || c.bbox.ymin > vis.ymax
            {
                return;
            }
            for r in &c.rings {
                let pts: Vec<Pos2> = r.iter().map(to_screen).collect();
                painter.add(egui::Shape::closed_line(pts, stroke));
            }
        };
        let plain = Stroke::new(0.8, Color32::from_black_alpha(110));
        let ready = Stroke::new(1.8, status_colour(CountyStatus::Ready));
        for (i, c) in self.state.counties.iter().enumerate() {
            if !c.ready() {
                draw(i, plain);
            }
        }
        for (i, c) in self.state.counties.iter().enumerate() {
            if c.ready() && self.focus != Some(i) {
                draw(i, ready);
            }
        }
        if let Some(f) = self.focus {
            draw(f, Stroke::new(2.2, Color32::from_rgb(25, 25, 30)));
        }
        if let Some(h) = self.hovered
            && self.focus != Some(h)
        {
            draw(h, Stroke::new(2.2, Color32::WHITE));
        }

        // Names: ready counties always, the rest once there's room.
        let room = self.cam.mpp < 450.0;
        for (i, c) in self.state.counties.iter().enumerate() {
            let show = c.ready() || room || self.hovered == Some(i);
            if !show || self.focus == Some(i) && self.cam.mpp < 40.0 {
                continue;
            }
            let p = to_screen(&c.label_at);
            if !rect.shrink(20.0).contains(p) {
                continue;
            }
            let (size, colour) = if c.ready() {
                (14.0, Color32::from_rgb(20, 45, 90))
            } else {
                (11.0, Color32::from_black_alpha(170))
            };
            let font = FontId::proportional(size);
            // A soft halo keeps labels readable over any terrain.
            for d in [
                Vec2::new(1.0, 0.0),
                Vec2::new(-1.0, 0.0),
                Vec2::new(0.0, 1.0),
                Vec2::new(0.0, -1.0),
            ] {
                painter.text(
                    p + d,
                    Align2::CENTER_CENTER,
                    &c.name,
                    font.clone(),
                    Color32::from_white_alpha(150),
                );
            }
            painter.text(p, Align2::CENTER_CENTER, &c.name, font, colour);
        }
    }

    fn draw_scale_bar(&self, painter: &egui::Painter, rect: Rect) {
        let len_m = render::camera::nice_step(self.cam.mpp * 90.0);
        let len_px = (len_m / self.cam.mpp) as f32;
        let x0 = rect.left() + 16.0;
        let y = rect.bottom() - 18.0;
        let bg = Rect::from_min_max(
            Pos2::new(x0 - 6.0, y - 20.0),
            Pos2::new(x0 + len_px + 6.0, y + 8.0),
        );
        painter.rect_filled(bg, 3.0, Color32::from_white_alpha(190));
        let s = Stroke::new(2.0, Color32::from_gray(30));
        painter.line_segment([Pos2::new(x0, y), Pos2::new(x0 + len_px, y)], s);
        for x in [x0, x0 + len_px] {
            painter.line_segment([Pos2::new(x, y - 5.0), Pos2::new(x, y + 3.0)], s);
        }
        painter.text(
            Pos2::new(x0 + len_px / 2.0, y - 4.0),
            Align2::CENTER_BOTTOM,
            fmt_m(len_m),
            FontId::proportional(12.0),
            Color32::from_gray(20),
        );
    }

    // ------------------------------------------------------------ for the benchmark

    pub(crate) fn bench_state_camera(&self) -> Camera {
        self.state_camera()
    }

    pub(crate) fn bench_county(&self, slug: &str) -> Option<(usize, Bbox)> {
        self.state
            .counties
            .iter()
            .position(|c| c.slug == slug)
            .map(|i| (i, self.state.counties[i].bbox))
    }

    pub(crate) fn bench_county_ready(&self, idx: usize) -> bool {
        self.open
            .as_ref()
            .is_some_and(|o| o.idx == idx && o.layer.resident() > 0)
    }

    pub(crate) fn bench_set_section(&mut self, line: Vec<[f64; 2]>) {
        self.section.set_line(line);
    }

    pub(crate) fn bench_viewport(&self) -> [f32; 2] {
        self.map_size
    }

    /// Map size in physical pixels.
    pub(crate) fn bench_pixels(&self) -> [f32; 2] {
        [self.map_size[0] * self.ppp, self.map_size[1] * self.ppp]
    }
}

impl App {
    /// `--screenshot`: once nothing has been loading or moving for a while,
    /// grab the window, save it and close.
    fn screenshot_step(&mut self, ctx: &egui::Context) {
        if self.section.is_dirty()
            || self
                .open
                .as_ref()
                .is_some_and(|o| self.section.texture_pending(&o.data))
        {
            return;
        }
        let busy = self.loading() || self.flight.is_some();
        let Some(s) = &mut self.shot else {
            return;
        };
        if let Some(r) = s.done.lock().unwrap().take() {
            match r {
                Ok(()) => println!(
                    "saved {} (state layer {:?}; county layer {:?})",
                    s.path.display(),
                    self.state_layer.stats,
                    self.open.as_ref().map(|o| o.layer.stats)
                ),
                Err(e) => eprintln!("screenshot failed: {e}"),
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        s.settled = if busy { 0 } else { s.settled + 1 };
        if s.settled >= 30 && !s.requested {
            s.requested = true;
            let (path, done) = (s.path.clone(), s.done.clone());
            let repaint = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                egui::ScreenshotCallback::new(move |img| {
                    *done.lock().unwrap() = Some(crate::png::save(&path, &img));
                    repaint.request_repaint();
                }),
            ));
        }
    }
}

/// Logged wells as dots once zoomed in far enough to tell them apart:
/// dark blue if the well reaches bedrock, grey otherwise.
fn draw_wells(painter: &egui::Painter, cam: &Camera, centre: Pos2, rect: Rect, c: &CountyData) {
    if cam.mpp > 40.0 {
        return;
    }
    let o = c.meta.origin;
    let r = if cam.mpp < 8.0 { 2.6 } else { 1.8 };
    for (k, p) in c.logged_xy.iter().enumerate() {
        let s = cam.screen_of([p[0] + o[0], p[1] + o[1]]);
        let q = Pos2::new(centre.x + s[0], centre.y + s[1]);
        if !rect.contains(q) {
            continue;
        }
        let rock = c.wells.flags[c.logged_row[k]] & well_flag::REACHES_BEDROCK != 0;
        let col = if rock {
            Color32::from_rgb(25, 55, 120)
        } else {
            Color32::from_rgba_unmultiplied(60, 60, 60, 170)
        };
        painter.circle_filled(q, r, col);
    }
}

impl App {
    /// `--export`: write the start-up section as SVG or PNG, then close.
    fn export_step(&mut self, ctx: &egui::Context) {
        let Some((path, requested)) = self.export.clone() else {
            return;
        };
        let Some(o) = &self.open else {
            return;
        };
        if self.section.is_dirty()
            || self.section.section.is_none()
            || self.section.texture_pending(&o.data)
        {
            return;
        }
        let name = self.state.counties[o.idx].name.clone();
        if path.ends_with(".svg") {
            match self.section.write_svg(&o.data, &name, &path) {
                Ok(()) => println!("saved {path}"),
                Err(e) => eprintln!("export failed: {e}"),
            }
        } else if !requested {
            if self.section.request_png(ctx, path.clone()) {
                self.export = Some((path, true));
            }
            return;
        } else if self.section.png_pending() {
            return;
        } else {
            println!("{}", self.section.message().unwrap_or("export finished"));
        }
        self.export = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

impl App {
    /// Rivers and roads: the coarse statewide lines everywhere except inside
    /// an open county's package, where its detailed lines are drawn instead.
    fn push_lines(&self, fr: &mut MapFrame, half: [f32; 2], px_m: f64) {
        let mut colors = [[0.0f32; 4]; render::gpu::LINE_CLASSES];
        let mut widths = [[0.0f32; 4]; render::gpu::LINE_CLASSES / 4];
        let zoomed_out = self.cam.mpp > 250.0;
        if self.show_water {
            colors[0] = premul([0.24, 0.45, 0.72], if zoomed_out { 0.75 } else { 1.0 });
            widths[0][0] = if zoomed_out { 0.9 } else { 1.8 };
        }
        if self.show_roads {
            colors[1] = premul([0.50, 0.26, 0.20], 0.9);
            colors[2] = premul([0.36, 0.32, 0.30], 0.75);
            widths[0][1] = if zoomed_out { 1.0 } else { 2.0 };
            widths[0][2] = if zoomed_out { 0.0 } else { 1.1 };
        }
        let rel = |o: [f64; 3]| {
            [
                (o[0] - self.cam.center[0]) as f32,
                (o[1] - self.cam.center[1]) as f32,
            ]
        };
        let make = |origin: [f64; 3], exclude: [f32; 4]| {
            Arc::new(render::LineUniform {
                offset: rel(origin),
                half,
                params: [px_m as f32, if self.srgb { 1.0 } else { 0.0 }, 0.0, 0.0],
                exclude,
                colors,
                widths,
            })
        };
        // An empty box (xmin > xmax) excludes nothing.
        let mut exclude = [1.0, 1.0, 0.0, 0.0];
        if let Some(o) = &self.open
            && o.data.basemap.lines.is_some()
        {
            let e = o.data.meta.extent;
            exclude = [
                (e.xmin - self.cam.center[0]) as f32,
                (e.ymin - self.cam.center[1]) as f32,
                (e.xmax - self.cam.center[0]) as f32,
                (e.ymax - self.cam.center[1]) as f32,
            ];
            fr.lines
                .push((COUNTY_LINES, make(o.data.meta.origin, [1.0, 1.0, 0.0, 0.0])));
        }
        if self.state.basemap.lines.is_some() {
            fr.lines
                .insert(0, (STATE_LINES, make(self.state.meta.origin, exclude)));
        }
    }
}

impl App {
    /// The current view as a URL query: county, section line, section
    /// settings and the inspected well. Parsed back by `parse_query`.
    fn view_query(&self) -> String {
        let mut q = Vec::new();
        if let Some(f) = self.focus {
            q.push(format!("county={}", self.state.counties[f].slug));
        }
        if self.section.line.len() >= 2 {
            let pts: Vec<String> = self
                .section
                .line
                .iter()
                .map(|p| format!("{:.0},{:.0}", p[0], p[1]))
                .collect();
            q.push(format!("line={}", pts.join(";")));
            if !self.section.ve_auto {
                q.push(format!("ve={:.0}", self.section.ve));
            }
            if (self.section.buffer_m - 300.0).abs() > 0.5 {
                q.push(format!("buf={:.0}", self.section.buffer_m));
            }
            if self.section.honour_constraints {
                q.push("constrained=1".into());
            }
            if self.section.mode3d {
                q.push("view=3d".into());
            }
        }
        if let (Some(r), Some(o)) = (self.inspect, &self.open) {
            q.push(format!("well={}", o.data.wells.id[r]));
        }
        q.join("&")
    }

    /// Keep the address bar in step with the view (web), so it can be shared.
    fn sync_url(&mut self) {
        let q = self.view_query();
        if q == self.url {
            return;
        }
        self.url = q;
        #[cfg(target_arch = "wasm32")]
        if let Some(w) = web_sys::window()
            && let Ok(h) = w.history()
        {
            let path = w.location().pathname().unwrap_or_default();
            let url = if self.url.is_empty() {
                path
            } else {
                format!("{path}?{}", self.url)
            };
            let _ = h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&url));
        }
    }

    /// A shareable link to the current view (web: this page's address).
    fn view_link(&self) -> String {
        #[cfg(target_arch = "wasm32")]
        {
            let w = web_sys::window();
            let base = w
                .as_ref()
                .and_then(|w| {
                    let l = w.location();
                    Some(format!("{}{}", l.origin().ok()?, l.pathname().ok()?))
                })
                .unwrap_or_default();
            if self.url.is_empty() {
                base
            } else {
                format!("{base}?{}", self.url)
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            format!("?{}", self.url)
        }
    }
}

/// Parse a view query (`county=…&line=e,n;e,n&ve=…&buf=…&constrained=1&well=…`).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn parse_query(q: &str) -> Options {
    let mut o = Options::none();
    for kv in q.trim_start_matches('?').split('&') {
        let Some((k, v)) = kv.split_once('=') else {
            continue;
        };
        let v = v
            .replace("%20", " ")
            .replace('+', " ")
            .replace("%3B", ";")
            .replace("%2C", ",");
        match k {
            "county" => o.county = Some(v),
            "line" => {
                let pts: Vec<[f64; 2]> = v
                    .split(';')
                    .filter_map(|p| {
                        let (a, b) = p.split_once(',')?;
                        Some([a.trim().parse().ok()?, b.trim().parse().ok()?])
                    })
                    .collect();
                if pts.len() >= 2 {
                    o.section = Some(pts);
                }
            }
            "ve" => o.ve = v.parse().ok(),
            "buf" => o.buffer = v.parse().ok(),
            "constrained" => o.constrained = v == "1",
            "well" => o.well = v.parse().ok(),
            "view" => o.view3d = v == "3d",
            _ => {}
        }
    }
    o
}

#[cfg(test)]
mod query_tests {
    use super::*;

    #[test]
    fn queries_parse_back() {
        let o = parse_query(
            "?county=Otter_Tail&line=480000,4966000;516000,4936000&ve=25&buf=500&constrained=1&well=408180&view=3d",
        );
        assert!(o.view3d);
        assert_eq!(o.county.as_deref(), Some("Otter_Tail"));
        assert_eq!(
            o.section,
            Some(vec![[480000.0, 4966000.0], [516000.0, 4936000.0]])
        );
        assert_eq!(
            (o.ve, o.buffer, o.constrained, o.well),
            (Some(25.0), Some(500.0), true, Some(408180))
        );
        let o = parse_query("county=Dakota&line=1,2");
        assert_eq!(o.section, None);
        assert_eq!(parse_query("").county, None);
    }
}
