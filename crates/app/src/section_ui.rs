//! The cross-section tool: drawing and editing the line on the map, and the
//! section panel (sediment, bedrock with its 95 % band, projected wells,
//! distance to the nearest well, hover readout, SVG/PNG export).
//!
//! The section is built as a small scene of primitives (filled strips,
//! polylines, rectangles, text) in panel coordinates; the same scene is
//! painted with egui and written out as SVG.

use crate::data::CountyData;
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use engine::section::{self, DemSampler, Section, Sources};
use geo_core::package::Material;
use render::Camera;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use web_time::Instant;

/// Pixels within which a vertex can be grabbed.
const GRAB_PX: f32 = 9.0;

/// A PNG export waiting for its screenshot: (image slot, plot rect, path).
type PendingPng = (Arc<Mutex<Option<Arc<egui::ColorImage>>>>, Rect, String);

pub struct SectionTool {
    /// Waiting for clicks (polyline) or a drag (straight line) on the map.
    pub drawing: bool,
    /// Vertices, absolute coordinates.
    pub line: Vec<[f64; 2]>,
    drag_vertex: Option<usize>,
    drag_new: bool,
    pub buffer_m: f64,
    pub ve_auto: bool,
    pub ve: f32,
    dirty: bool,
    pub section: Option<Section>,
    /// Time to sample the last section, ms.
    pub compute_ms: f64,
    /// Sections computed so far (lets the benchmark see each new one).
    pub computes: u64,
    sampler: Option<DemSampler>,
    /// The last section used coarser terrain while tiles downloaded (web):
    /// recompute it when more arrive (`dem_gen` is the DEM generation it saw).
    partial: bool,
    dem_gen: u64,
    hover_s: Option<f64>,
    message: Option<String>,
    shot: Option<PendingPng>,
    plot_rect: Option<Rect>,
    /// The vertical exaggeration last drawn (auto or manual).
    pub ve_used: f32,
    /// Use the bedrock surface that also honours wells ending in sediment.
    pub honour_constraints: bool,
    /// A well clicked in the section this frame (row in `wells`), for the inspector.
    pub clicked_well: Option<usize>,
    /// P(sand and gravel) over the current section, once computed.
    texture: Option<TexGrid>,
    /// (section generation, result) of a texture computation in flight.
    tex_job: Option<(u64, std::sync::mpsc::Receiver<TexGrid>)>,
    frames_unchanged: u32,
    /// Show the section in 3D instead of the 2D figure.
    pub mode3d: bool,
    pub view3d: crate::view3d::View3d,
}

impl Default for SectionTool {
    fn default() -> Self {
        Self {
            drawing: false,
            line: Vec::new(),
            drag_vertex: None,
            drag_new: false,
            buffer_m: 300.0,
            ve_auto: true,
            ve: 20.0,
            dirty: false,
            section: None,
            compute_ms: 0.0,
            computes: 0,
            partial: false,
            dem_gen: 0,
            sampler: None,
            hover_s: None,
            message: None,
            shot: None,
            plot_rect: None,
            ve_used: 1.0,
            honour_constraints: false,
            clicked_well: None,
            texture: None,
            tex_job: None,
            frames_unchanged: 0,
            mode3d: false,
            view3d: Default::default(),
        }
    }
}

pub(crate) fn material_colour(m: Option<Material>) -> Color32 {
    match m {
        Some(Material::Coarse) => Color32::from_rgb(232, 196, 72),
        Some(Material::Fine) => Color32::from_rgb(120, 146, 116),
        Some(Material::Organic) => Color32::from_rgb(88, 66, 46),
        Some(Material::Fill) => Color32::from_rgb(176, 120, 176),
        Some(Material::Sediment) => Color32::from_rgb(196, 176, 146),
        Some(Material::Bedrock) => Color32::from_rgb(178, 92, 82),
        Some(Material::None) | None => Color32::from_rgb(200, 200, 200),
    }
}

pub(crate) const SEDIMENT: Color32 = Color32::from_rgb(236, 224, 196);
pub(crate) const BEDROCK: Color32 = Color32::from_rgb(214, 178, 166);
pub(crate) const GROUND: Color32 = Color32::from_rgb(70, 52, 34);
pub(crate) const BEDROCK_LINE: Color32 = Color32::from_rgb(130, 50, 42);

impl SectionTool {
    /// A tool with start-up settings (from a shared link).
    pub fn with_settings(
        ve: Option<f32>,
        buffer: Option<f64>,
        constrained: bool,
        view3d: bool,
    ) -> Self {
        let mut s = Self {
            mode3d: view3d,
            ..Self::default()
        };
        if let Some(v) = ve {
            s.ve_auto = false;
            s.ve = v.clamp(1.0, 200.0);
        }
        if let Some(b) = buffer {
            s.buffer_m = b.clamp(50.0, 2000.0);
        }
        s.honour_constraints = constrained;
        s
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn has_line(&self) -> bool {
        self.line.len() >= 2
    }

    pub fn clear(&mut self) {
        self.line.clear();
        self.section = None;
        self.drawing = false;
        self.hover_s = None;
    }

    /// New county: drop the line and the terrain sampler.
    pub fn reset(&mut self) {
        self.clear();
        self.sampler = None;
    }

    pub fn set_line(&mut self, line: Vec<[f64; 2]>) {
        self.line = line;
        self.dirty = true;
    }

    // ------------------------------------------------------------ map side

    /// Handle pointer input on the map. Returns true if it used the drag or
    /// click (so the map shouldn't pan or zoom).
    pub fn map_input(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        cam: &Camera,
        centre: Pos2,
    ) -> bool {
        let world = |p: Pos2| cam.world_at([p.x - centre.x, p.y - centre.y]);
        let screen = |w: [f64; 2]| {
            let s = cam.screen_of(w);
            Pos2::new(centre.x + s[0], centre.y + s[1])
        };
        let hit = |line: &[[f64; 2]], p: Pos2| {
            line.iter()
                .enumerate()
                .map(|(i, &v)| (i, screen(v).distance(p)))
                .filter(|e| e.1 <= GRAB_PX)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|e| e.0)
        };
        let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
        let mut used = false;

        if resp.drag_started()
            && let Some(origin) = ui.input(|i| i.pointer.press_origin())
        {
            if let Some(i) = hit(&self.line, origin) {
                self.drag_vertex = Some(i);
                used = true;
            } else if self.drawing {
                self.line = vec![world(origin), world(origin)];
                self.drag_new = true;
                used = true;
            }
        }
        if resp.dragged()
            && let Some(p) = pointer
        {
            if let Some(i) = self.drag_vertex {
                if i < self.line.len() {
                    self.line[i] = world(p);
                    self.dirty = true;
                }
                used = true;
            } else if self.drag_new {
                if let Some(last) = self.line.last_mut() {
                    *last = world(p);
                }
                self.dirty = true;
                used = true;
            }
        }
        if resp.drag_stopped() {
            if self.drag_new {
                self.drag_new = false;
                self.drawing = false;
                used = true;
            }
            if self.drag_vertex.take().is_some() {
                used = true;
            }
        }
        if self.drawing && resp.double_clicked() {
            // The double-click's second click added a duplicate vertex.
            if self.line.len() >= 2 {
                let n = self.line.len();
                if screen(self.line[n - 1]).distance(screen(self.line[n - 2])) < 4.0 {
                    self.line.pop();
                }
            }
            self.drawing = false;
            self.dirty = true;
            return true;
        }
        if self.drawing
            && resp.clicked()
            && let Some(p) = pointer
        {
            self.line.push(world(p));
            self.dirty = true;
            used = true;
        }
        // Right-click a vertex to delete it.
        if resp.secondary_clicked()
            && let Some(p) = pointer
            && let Some(i) = hit(&self.line, p)
        {
            self.line.remove(i);
            if self.line.len() < 2 {
                self.section = None;
            }
            self.dirty = true;
            used = true;
        }
        used || self.drag_vertex.is_some() || self.drag_new
    }

    /// Is the pointer over a vertex (for the cursor)?
    pub fn over_vertex(&self, cam: &Camera, centre: Pos2, p: Pos2) -> bool {
        self.line.iter().any(|&v| {
            let s = cam.screen_of(v);
            Pos2::new(centre.x + s[0], centre.y + s[1]).distance(p) <= GRAB_PX
        })
    }

    /// Recompute the section if the line changed.
    pub fn update(&mut self, c: &CountyData) {
        let dem_gen = c.dem.generation();
        let refined = self.partial && dem_gen != self.dem_gen;
        if !self.dirty && !refined {
            self.frames_unchanged = self.frames_unchanged.saturating_add(1);
            return;
        }
        self.dirty = false;
        self.frames_unchanged = 0;
        self.texture = None;
        if self.line.len() < 2 {
            self.section = None;
            return;
        }
        let o = c.meta.origin;
        let line: Vec<[f64; 2]> = self
            .line
            .iter()
            .map(|p| [p[0] - o[0], p[1] - o[1]])
            .collect();
        let sampler = self
            .sampler
            .get_or_insert_with(|| DemSampler::new(c.dem.clone()));
        let t = Instant::now();
        self.dem_gen = dem_gen;
        sampler.take_missed();
        let sec = section::sample(
            &line,
            self.buffer_m,
            Sources {
                dem: sampler,
                bedrock: if self.honour_constraints {
                    c.bedrock_constrained.as_ref().or(c.bedrock.as_ref())
                } else {
                    c.bedrock.as_ref()
                }
                .map(|(m, s)| (m, s)),
                fitted_wells: Some(&c.bedrock_wells),
                wells: &c.logged_xy,
                column: c.column.as_ref().map(|k| section::ColumnGrids {
                    reference: k.reference,
                    reference_top: (&k.reference_top.0, &k.reference_top.1),
                    thickness: k
                        .thickness
                        .iter()
                        .map(|t| t.as_ref().map(|(m, s)| (m, s)))
                        .collect(),
                    var_scale: &k.var_scale,
                }),
            },
        );
        self.compute_ms = t.elapsed().as_secs_f64() * 1000.0;
        self.computes += 1;
        self.partial = self.sampler.as_mut().is_some_and(|s| s.take_missed());
        self.section = Some(sec);
    }

    pub fn draw_map(
        &self,
        painter: &egui::Painter,
        cam: &Camera,
        centre: Pos2,
        c: &CountyData,
        pointer: Option<Pos2>,
    ) {
        let screen = |w: [f64; 2]| {
            let s = cam.screen_of(w);
            Pos2::new(centre.x + s[0], centre.y + s[1])
        };
        let o = c.meta.origin;
        // Buffer corridor.
        let b = self.buffer_m;
        for w in self.line.windows(2) {
            let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
            let l = dx.hypot(dy);
            if l <= 0.0 {
                continue;
            }
            let (nx, ny) = (-dy / l * b, dx / l * b);
            let pts = vec![
                screen([w[0][0] + nx, w[0][1] + ny]),
                screen([w[1][0] + nx, w[1][1] + ny]),
                screen([w[1][0] - nx, w[1][1] - ny]),
                screen([w[0][0] - nx, w[0][1] - ny]),
            ];
            painter.add(egui::Shape::convex_polygon(
                pts,
                Color32::from_white_alpha(46),
                Stroke::NONE,
            ));
        }
        // Wells projected onto the section.
        if let Some(sec) = &self.section {
            for w in &sec.wells {
                let p = c.logged_xy[w.well];
                painter.circle_filled(
                    screen([p[0] + o[0], p[1] + o[1]]),
                    2.5,
                    Color32::from_rgb(30, 30, 40),
                );
            }
        }
        let pts: Vec<Pos2> = self.line.iter().map(|&v| screen(v)).collect();
        if pts.len() >= 2 {
            painter.add(egui::Shape::line(
                pts.clone(),
                Stroke::new(4.0, Color32::from_rgb(25, 25, 30)),
            ));
            painter.add(egui::Shape::line(
                pts.clone(),
                Stroke::new(2.0, Color32::WHITE),
            ));
        }
        if self.drawing
            && let (Some(&last), Some(p)) = (pts.last(), pointer)
            && !self.drag_new
        {
            painter.add(egui::Shape::dashed_line(
                &[last, p],
                Stroke::new(1.5, Color32::from_rgb(25, 25, 30)),
                6.0,
                4.0,
            ));
        }
        for (i, p) in pts.iter().enumerate() {
            let fill = if i == 0 {
                Color32::from_rgb(40, 110, 200)
            } else {
                Color32::WHITE
            };
            painter.circle(
                *p,
                5.0,
                fill,
                Stroke::new(1.5, Color32::from_rgb(25, 25, 30)),
            );
        }
        if let Some(sec) = &self.section
            && let Some(s) = self.hover_s
        {
            let k = station_at(sec, s);
            let st = sec.stations[k];
            painter.circle(
                screen([st.p[0] + o[0], st.p[1] + o[1]]),
                6.0,
                Color32::from_rgb(220, 40, 40),
                Stroke::new(1.5, Color32::WHITE),
            );
        }
    }

    // ------------------------------------------------------------ the panel

    pub fn panel(&mut self, ui: &mut egui::Ui, c: &CountyData, county: &str) {
        self.poll_png(ui.ctx());
        let ctx = ui.ctx().clone();
        self.poll_texture(c, &ctx);
        ui.horizontal_wrapped(|ui| {
            ui.strong("Cross-section");
            if let Some(sec) = &self.section {
                ui.label(format!(
                    "{:.1} km · {} wells within {:.0} m · sampled in {:.1} ms",
                    sec.length / 1000.0,
                    sec.wells.len(),
                    self.buffer_m,
                    self.compute_ms
                ));
            }
            ui.separator();
            ui.label("Wells within");
            if ui
                .add(
                    egui::Slider::new(&mut self.buffer_m, 50.0..=2000.0)
                        .logarithmic(true)
                        .suffix(" m"),
                )
                .changed()
            {
                self.dirty = true;
            }
            ui.separator();
            if c.bedrock_constrained.is_some()
                && ui
                    .checkbox(&mut self.honour_constraints, "Honour wells that stop in sediment")
                    .on_hover_text("Use the bedrock surface that also respects wells that ended in glacial sediment (bedrock must be deeper there). Fewer contradictions with those wells; slightly deeper on average. See docs/VALIDATION.md.")
                    .changed()
            {
                self.dirty = true;
            }
            ui.separator();
            ui.checkbox(&mut self.ve_auto, "Fit height");
            ui.add_enabled(
                !self.ve_auto,
                egui::Slider::new(&mut self.ve, 1.0..=200.0)
                    .logarithmic(true)
                    .text("× vertical"),
            );
            ui.separator();
            ui.selectable_value(&mut self.mode3d, false, "2D");
            ui.selectable_value(&mut self.mode3d, true, "3D")
                .on_hover_text("The section standing in a block of terrain, with the bedrock surface and the wells. Drag to turn it.");
            ui.separator();
            let can_export = self.section.is_some();
            if ui
                .add_enabled(can_export && !self.mode3d, egui::Button::new("Export SVG"))
                .clicked()
            {
                self.message = Some(self.export_svg(c, county));
            }
            if ui
                .add_enabled(can_export, egui::Button::new("Export PNG"))
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.request_png(&ctx, export_path(county, "png"));
            }
            if ui.button("Clear").clicked() {
                self.clear();
            }
            if let Some(m) = &self.message {
                ui.small(m);
            }
        });
        if self.mode3d && self.section.is_some() {
            use crate::view3d::Ground;
            let v = &mut self.view3d;
            ui.horizontal_wrapped(|ui| {
                ui.label("Ground");
                ui.selectable_value(&mut v.ground, Ground::Solid, "Solid");
                ui.selectable_value(&mut v.ground, Ground::SeeThrough, "See-through");
                ui.selectable_value(&mut v.ground, Ground::Hidden, "Hidden");
                ui.separator();
                ui.checkbox(&mut v.show_bedrock, "Bedrock surface")
                    .on_hover_text("The modelled bedrock surface beside the section, coloured by the formation it cuts and paler where the model is less sure. Make the ground see-through or hide it to see it.");
                ui.checkbox(&mut v.show_wells, "Wells");
                ui.separator();
                if ui.button("Terrain to the other side").clicked() {
                    v.flip = !v.flip;
                }
                if ui.button("Reset view").clicked() {
                    v.reset_camera();
                }
                ui.small(format!("scene built in {:.0} ms", v.build_ms));
            });
        }
        let Some(sec) = self.section.clone() else {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(if self.drawing {
                    "Drag on the map for a straight line, or click points and double-click to finish."
                } else {
                    "Turn on \"Draw section\" and draw a line on the map."
                });
            });
            return;
        };
        // Size from the panel's own edges: a wide toolbar can grow the
        // available width past the panel (under the side panel).
        let clip = ui.clip_rect();
        let size = Vec2::new(
            (clip.right() - ui.cursor().left())
                .min(ui.available_width())
                .max(10.0),
            (clip.bottom() - ui.cursor().top())
                .min(ui.available_height())
                .max(10.0),
        );
        let (rect, resp) = ui.allocate_exact_size(
            size,
            if self.mode3d {
                Sense::hover()
            } else {
                Sense::click()
            },
        );
        self.plot_rect = Some(rect);
        if self.mode3d {
            self.hover_s = None;
            let ve = if self.ve_auto {
                crate::view3d::auto_ve(&sec, c)
            } else {
                self.ve
            };
            self.ve_used = ve;
            let o = c.meta.origin;
            let line: Vec<[f64; 2]> = self
                .line
                .iter()
                .map(|p| [p[0] - o[0], p[1] - o[1]])
                .collect();
            let sampler = self
                .sampler
                .get_or_insert_with(|| DemSampler::new(c.dem.clone()));
            self.view3d.exporting = self.shot.is_some();
            self.view3d.show(
                ui,
                rect,
                &sec,
                &line,
                self.computes,
                c,
                sampler,
                self.texture.as_ref(),
                ve,
                self.honour_constraints,
            );
            return;
        }
        let layout = Layout::new(
            &sec,
            c,
            rect.size(),
            if self.ve_auto { None } else { Some(self.ve) },
        );
        self.ve_used = layout.ve;
        let scene = build_scene(
            &sec,
            c,
            &layout,
            county,
            self.honour_constraints,
            self.texture.as_ref(),
        );
        let painter = ui.painter_at(rect);
        paint(&painter, rect.min, &scene);

        // Hover readout and map marker.
        self.hover_s = None;
        if let Some(p) = resp.hover_pos() {
            let local = p - rect.min;
            if local.x >= layout.left && local.x <= layout.left + layout.w {
                let s = layout.s_of(local.x);
                self.hover_s = Some(s);
                let ks = station_at(&sec, s);
                let z = layout.z_of(local.y);
                painter.line_segment(
                    [
                        Pos2::new(p.x, rect.top() + layout.top),
                        Pos2::new(p.x, rect.top() + layout.top + layout.h),
                    ],
                    Stroke::new(1.0, Color32::from_black_alpha(90)),
                );
                let well = hit_well(&sec, c, &layout, local);
                if resp.clicked()
                    && let Some(w) = well
                {
                    self.clicked_well = Some(c.logged_row[sec.wells[w].well]);
                }
                resp.on_hover_ui_at_pointer(|ui| match well {
                    Some(w) => well_tooltip(ui, c, &sec.wells[w]),
                    None => point_tooltip(ui, &sec, ks, c, self.texture.as_ref(), z),
                });
            }
        }
    }

    fn export_svg(&self, c: &CountyData, county: &str) -> String {
        let path = export_path(county, "svg");
        match self.write_svg(c, county, &path) {
            Ok(()) => format!("Saved {path}"),
            Err(e) => format!("Couldn't save {path}: {e}"),
        }
    }

    /// Write the section as SVG (1400 × 520) to `path`.
    pub fn write_svg(&self, c: &CountyData, county: &str, path: &str) -> Result<(), String> {
        let Some(sec) = &self.section else {
            return Err("no section to export".into());
        };
        let size = Vec2::new(1400.0, 520.0);
        let layout = Layout::new(
            sec,
            c,
            size,
            if self.ve_auto { None } else { Some(self.ve) },
        );
        let scene = build_scene(
            sec,
            c,
            &layout,
            county,
            self.honour_constraints,
            self.texture.as_ref(),
        );
        let svg = to_svg(&scene, size);
        write_export(path, svg.as_bytes())
    }

    /// Grab the plot as PNG on the next frame (needs the panel drawn once).
    pub fn request_png(&mut self, ctx: &egui::Context, path: String) -> bool {
        let Some(r) = self.plot_rect else {
            return false;
        };
        let slot = Arc::new(Mutex::new(None));
        let s2 = slot.clone();
        let ctx2 = ctx.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
            egui::ScreenshotCallback::new(move |img| {
                *s2.lock().unwrap() = Some(img);
                ctx2.request_repaint();
            }),
        ));
        self.shot = Some((slot, r, path));
        true
    }

    /// The last export's status line, if any.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// A sediment texture is expected but not computed yet.
    pub fn texture_pending(&self, c: &CountyData) -> bool {
        c.texture.is_some() && self.section.is_some() && self.texture.is_none()
    }

    pub fn png_pending(&self) -> bool {
        self.shot.is_some()
    }

    fn poll_png(&mut self, ctx: &egui::Context) {
        let Some((slot, rect, path)) = &self.shot else {
            return;
        };
        let Some(img) = slot.lock().unwrap().take() else {
            return;
        };
        let ppp = ctx.pixels_per_point();
        let (x0, y0) = ((rect.left() * ppp) as usize, (rect.top() * ppp) as usize);
        let (w, h) = (
            (rect.width() * ppp) as usize,
            (rect.height() * ppp) as usize,
        );
        let w = w.min(img.size[0].saturating_sub(x0));
        let h = h.min(img.size[1].saturating_sub(y0));
        let mut pixels = Vec::with_capacity(w * h);
        for j in 0..h {
            let row = (y0 + j) * img.size[0];
            pixels.extend_from_slice(&img.pixels[row + x0..row + x0 + w]);
        }
        let crop = egui::ColorImage::new([w, h], pixels);
        let res = crate::png::encode(&crop).and_then(|b| write_export(path, &b));
        self.message = Some(match res {
            Ok(()) => format!("Saved {path}"),
            Err(e) => format!("Couldn't save {path}: {e}"),
        });
        self.shot = None;
    }
}

fn export_path(county: &str, ext: &str) -> String {
    let secs = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("exports/{}-section-{secs}.{ext}", county.replace(' ', "_"))
}

/// Save an export: a file natively, a browser download on the web.
fn write_export(path: &str, bytes: &[u8]) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(d) = std::path::Path::new(path).parent()
            && !d.as_os_str().is_empty()
        {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let name = path.rsplit('/').next().unwrap_or(path);
        let mime = if name.ends_with(".svg") {
            "image/svg+xml"
        } else {
            "image/png"
        };
        crate::web::download(name, bytes, mime)
    }
}

fn station_at(sec: &Section, s: f64) -> usize {
    let n = sec.stations.len();
    ((s / sec.length.max(1e-9)) * (n - 1) as f64)
        .round()
        .clamp(0.0, (n - 1) as f64) as usize
}

// ---------------------------------------------------------------- layout

/// Panel-local mapping between (distance along, elevation) and pixels.
struct Layout {
    left: f32,
    top: f32,
    w: f32,
    h: f32,
    length: f64,
    z_top: f64,
    z_bot: f64,
    ve: f32,
}

const MARGIN_L: f32 = 58.0;
const MARGIN_R: f32 = 14.0;
const MARGIN_T: f32 = 24.0;
/// Below the plot: distance axis, then the nearest-well strip.
const MARGIN_B: f32 = 52.0;

impl Layout {
    fn new(sec: &Section, c: &CountyData, size: Vec2, ve: Option<f32>) -> Self {
        let w = (size.x - MARGIN_L - MARGIN_R).max(10.0);
        let h = (size.y - MARGIN_T - MARGIN_B).max(10.0);
        let (mut hi, mut lo) = (f64::MIN, f64::MAX);
        for st in &sec.stations {
            if st.ground.is_finite() {
                hi = hi.max(f64::from(st.ground));
                lo = lo.min(f64::from(st.ground));
                if st.depth.is_finite() {
                    lo = lo.min(f64::from(st.bedrock() - 1.96 * st.sd.max(0.0)));
                }
            }
        }
        for pw in &sec.wells {
            let row = c.logged_row[pw.well];
            let collar = f64::from(c.wells.collar[row]);
            let r = c.wells.intervals(row);
            let bot = r.clone().map(|k| c.intervals.bot[k]).fold(0.0f32, f32::max);
            hi = hi.max(collar);
            lo = lo.min(collar - f64::from(bot));
        }
        if hi < lo {
            (hi, lo) = (1.0, 0.0);
        }
        let pad = ((hi - lo) * 0.06).max(2.0);
        let (top, bot) = (hi + pad, lo - pad);
        let hs = f64::from(w) / sec.length; // px per metre along
        let (z_top, z_bot, ve) = match ve {
            None => {
                let ve = (f64::from(h) / ((top - bot) * hs)) as f32;
                (top, bot, ve)
            }
            Some(ve) => {
                let vs = f64::from(ve) * hs;
                (top, top - f64::from(h) / vs, ve)
            }
        };
        Self {
            left: MARGIN_L,
            top: MARGIN_T,
            w,
            h,
            length: sec.length,
            z_top,
            z_bot,
            ve,
        }
    }

    fn x(&self, s: f64) -> f32 {
        self.left + (s / self.length) as f32 * self.w
    }

    fn y(&self, z: f64) -> f32 {
        self.top + ((self.z_top - z) / (self.z_top - self.z_bot)) as f32 * self.h
    }

    fn s_of(&self, x: f32) -> f64 {
        f64::from((x - self.left) / self.w) * self.length
    }

    fn z_of(&self, y: f32) -> f64 {
        self.z_top - f64::from((y - self.top) / self.h) * (self.z_top - self.z_bot)
    }

    fn clamp_y(&self, y: f32) -> f32 {
        y.clamp(self.top, self.top + self.h)
    }
}

// ---------------------------------------------------------------- scene

enum Prim {
    /// Filled band between two polylines over the same x positions.
    Strip {
        xs: Vec<f32>,
        top: Vec<f32>,
        bot: Vec<f32>,
        fill: Color32,
    },
    Line {
        pts: Vec<Pos2>,
        width: f32,
        color: Color32,
        dash: bool,
    },
    Rect {
        rect: Rect,
        fill: Color32,
        stroke: Option<(f32, Color32)>,
    },
    Text {
        pos: Pos2,
        text: String,
        size: f32,
        color: Color32,
        anchor: Align2,
    },
}

/// Runs of consecutive stations where `ok` holds.
fn runs(n: usize, ok: impl Fn(usize) -> bool) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = None;
    for k in 0..=n {
        let good = k < n && ok(k);
        match (good, start) {
            (true, None) => start = Some(k),
            (false, Some(s)) => {
                if k - s >= 2 {
                    out.push(s..k);
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

fn build_scene(
    sec: &Section,
    c: &CountyData,
    l: &Layout,
    county: &str,
    constrained: bool,
    tex: Option<&TexGrid>,
) -> Vec<Prim> {
    // Drawn once, in the first run of stations (sections rarely have gaps).
    let mut tex = tex;
    let mut sc = Vec::new();
    let st = &sec.stations;
    let n = st.len();
    let bottom = l.top + l.h;
    // The figure is light on any theme (and matches the SVG export).
    sc.push(Prim::Rect {
        rect: Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(l.left + l.w + MARGIN_R, l.top + l.h + MARGIN_B),
        ),
        fill: Color32::WHITE,
        stroke: None,
    });
    // Plot background.
    sc.push(Prim::Rect {
        rect: Rect::from_min_size(Pos2::new(l.left, l.top), Vec2::new(l.w, l.h)),
        fill: Color32::from_rgb(248, 250, 252),
        stroke: None,
    });
    let has_bedrock = st.iter().any(|s| s.depth.is_finite());
    let mut labels: Vec<Rect> = Vec::new();
    for r in runs(n, |k| st[k].ground.is_finite()) {
        let xs: Vec<f32> = r.clone().map(|k| l.x(st[k].s)).collect();
        let ground: Vec<f32> = r
            .clone()
            .map(|k| l.clamp_y(l.y(f64::from(st[k].ground))))
            .collect();
        if has_bedrock {
            let rock: Vec<f32> = r
                .clone()
                .map(|k| l.clamp_y(l.y(f64::from(st[k].bedrock()))))
                .collect();
            sc.push(Prim::Strip {
                xs: xs.clone(),
                top: ground.clone(),
                bot: rock.clone(),
                fill: SEDIMENT,
            });
            if let Some(t) = tex.take() {
                texture_prims(&mut sc, t, l);
            }
            sc.push(Prim::Strip {
                xs: xs.clone(),
                top: rock.clone(),
                bot: vec![bottom; xs.len()],
                fill: BEDROCK,
            });
            if sec.units > 0 {
                column_bands(&mut sc, &mut labels, sec, c, l, r.clone(), &xs);
            }
            // 95 % band of the bedrock surface (never above the ground).
            let up: Vec<f32> = r
                .clone()
                .map(|k| {
                    let z = (st[k].bedrock() + 1.96 * st[k].sd).min(st[k].ground);
                    l.clamp_y(l.y(f64::from(z)))
                })
                .collect();
            let dn: Vec<f32> = r
                .clone()
                .map(|k| l.clamp_y(l.y(f64::from(st[k].bedrock() - 1.96 * st[k].sd))))
                .collect();
            sc.push(Prim::Strip {
                xs: xs.clone(),
                top: up.clone(),
                bot: dn.clone(),
                fill: Color32::from_rgba_unmultiplied(90, 40, 30, 48),
            });
            for v in [&up, &dn] {
                sc.push(Prim::Line {
                    pts: xs
                        .iter()
                        .zip(v.iter())
                        .map(|(&x, &y)| Pos2::new(x, y))
                        .collect(),
                    width: 1.0,
                    color: Color32::from_rgba_unmultiplied(110, 40, 30, 150),
                    dash: true,
                });
            }
            sc.push(Prim::Line {
                pts: xs
                    .iter()
                    .zip(&rock)
                    .map(|(&x, &y)| Pos2::new(x, y))
                    .collect(),
                width: 2.0,
                color: BEDROCK_LINE,
                dash: false,
            });
        } else {
            sc.push(Prim::Strip {
                xs: xs.clone(),
                top: ground.clone(),
                bot: vec![bottom; xs.len()],
                fill: SEDIMENT,
            });
        }
        sc.push(Prim::Line {
            pts: xs
                .iter()
                .zip(&ground)
                .map(|(&x, &y)| Pos2::new(x, y))
                .collect(),
            width: 2.0,
            color: GROUND,
            dash: false,
        });
    }

    // Bends in the line.
    for &s in &sec.vertex_s[1..sec.vertex_s.len() - 1] {
        let x = l.x(s);
        sc.push(Prim::Line {
            pts: vec![Pos2::new(x, l.top), Pos2::new(x, bottom)],
            width: 1.0,
            color: Color32::from_black_alpha(70),
            dash: true,
        });
    }

    // Wells, farthest first so the nearest sit on top.
    let mut wells: Vec<&section::ProjectedWell> = sec.wells.iter().collect();
    wells.sort_by(|a, b| b.offset.abs().total_cmp(&a.offset.abs()));
    let buffer = wells.first().map_or(1.0, |w| w.offset.abs().max(1.0));
    for pw in wells {
        let row = c.logged_row[pw.well];
        let collar = f64::from(c.wells.collar[row]);
        let x = l.x(pw.s);
        let alpha = (255.0 * (1.0 - 0.55 * pw.offset.abs() / buffer)) as u8;
        for k in c.wells.intervals(row) {
            let (t, b) = (f64::from(c.intervals.top[k]), f64::from(c.intervals.bot[k]));
            if b.is_nan() || t.is_nan() || b <= t {
                continue;
            }
            let (y0, y1) = (l.clamp_y(l.y(collar - t)), l.clamp_y(l.y(collar - b)));
            if y1 - y0 < 0.3 {
                continue;
            }
            let m = Material::from_u8(c.intervals.material[k]);
            let u = c.intervals.unit[k] as usize;
            // Bedrock intervals in the formation's colour, so logs can be read
            // against the modelled bands.
            let col = if m == Some(Material::Bedrock) && u < c.meta.column.len() {
                unit_colour(&c.meta.column[u].id)
            } else {
                material_colour(m)
            };
            sc.push(Prim::Rect {
                rect: Rect::from_min_max(Pos2::new(x - 2.5, y0), Pos2::new(x + 2.5, y1)),
                fill: Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), alpha),
                stroke: None,
            });
        }
    }

    // Axes: elevation on the left, distance below.
    let vs = l.h / (l.z_top - l.z_bot) as f32;
    let zstep = render::camera::nice_step(f64::from(36.0 / vs));
    let mut z = (l.z_bot / zstep).ceil() * zstep;
    while z <= l.z_top {
        let y = l.y(z);
        sc.push(Prim::Line {
            pts: vec![Pos2::new(l.left - 4.0, y), Pos2::new(l.left, y)],
            width: 1.0,
            color: Color32::from_gray(60),
            dash: false,
        });
        sc.push(Prim::Text {
            pos: Pos2::new(l.left - 6.0, y),
            text: format!("{z:.0}"),
            size: 11.0,
            color: Color32::from_gray(40),
            anchor: Align2::RIGHT_CENTER,
        });
        z += zstep;
    }
    sc.push(Prim::Text {
        pos: Pos2::new(l.left - 6.0, l.top - 3.0),
        text: "m NAVD88".into(),
        size: 10.0,
        color: Color32::from_gray(40),
        anchor: Align2::RIGHT_BOTTOM,
    });
    let hs = l.w as f64 / l.length;
    let sstep = render::camera::nice_step(110.0 / hs);
    let mut s = 0.0;
    while s <= l.length + 1e-6 {
        let x = l.x(s);
        sc.push(Prim::Line {
            pts: vec![Pos2::new(x, bottom), Pos2::new(x, bottom + 4.0)],
            width: 1.0,
            color: Color32::from_gray(60),
            dash: false,
        });
        sc.push(Prim::Text {
            pos: Pos2::new(x, bottom + 5.0),
            text: if sstep >= 1000.0 {
                format!("{} km", s / 1000.0)
            } else {
                format!("{s:.0} m")
            },
            size: 11.0,
            color: Color32::from_gray(40),
            anchor: Align2::CENTER_TOP,
        });
        s += sstep;
    }
    sc.push(Prim::Rect {
        rect: Rect::from_min_size(Pos2::new(l.left, l.top), Vec2::new(l.w, l.h)),
        fill: Color32::TRANSPARENT,
        stroke: Some((1.0, Color32::from_gray(90))),
    });

    // Distance to the nearest well the bedrock surface was fitted to.
    let sy = bottom + 24.0;
    for k in 0..n.saturating_sub(1) {
        let d = st[k].nearest_well;
        if !d.is_finite() {
            continue;
        }
        sc.push(Prim::Rect {
            rect: Rect::from_min_max(
                Pos2::new(l.x(st[k].s), sy),
                Pos2::new(l.x(st[k + 1].s) + 0.5, sy + 9.0),
            ),
            fill: distance_colour(d),
            stroke: None,
        });
    }
    sc.push(Prim::Text {
        pos: Pos2::new(l.left - 6.0, sy + 4.5),
        text: "nearest".into(),
        size: 10.0,
        color: Color32::from_gray(40),
        anchor: Align2::RIGHT_CENTER,
    });
    sc.push(Prim::Text {
        pos: Pos2::new(l.left, sy + 11.0),
        text: "Distance to the nearest bedrock well: green under 250 m, yellow about 1 km, red over 3 km".into(),
        size: 10.0,
        color: Color32::from_gray(60),
        anchor: Align2::LEFT_TOP,
    });

    // Title.
    sc.push(Prim::Text {
        pos: Pos2::new(l.left, 4.0),
        text: format!(
            "{county} County · {:.1} km · vertical exaggeration {:.0}× · bedrock: ordinary kriging, 95% band{}",
            l.length / 1000.0,
            l.ve,
            if constrained { ", honouring wells that stop in sediment" } else { "" }
        ),
        size: 12.0,
        color: Color32::from_gray(20),
        anchor: Align2::LEFT_TOP,
    });
    sc.push(Prim::Text {
        pos: Pos2::new(l.left + l.w, 4.0),
        text: "Interpolated model — not a substitute for site investigation".into(),
        size: 10.0,
        color: Color32::from_gray(80),
        anchor: Align2::RIGHT_TOP,
    });
    sc
}

fn distance_colour(d: f32) -> Color32 {
    // green (≤250 m) → yellow (1 km) → red (≥3 km), log-scaled.
    let t = ((d.max(250.0) / 250.0).ln() / (12.0f32).ln()).clamp(0.0, 1.0);
    let (g, y, r) = (
        [60.0, 170.0, 90.0],
        [235.0, 200.0, 60.0],
        [210.0, 60.0, 50.0],
    );
    let lerp = |a: [f32; 3], b: [f32; 3], u: f32| {
        Color32::from_rgb(
            (a[0] + (b[0] - a[0]) * u) as u8,
            (a[1] + (b[1] - a[1]) * u) as u8,
            (a[2] + (b[2] - a[2]) * u) as u8,
        )
    };
    let mid = (4.0f32).ln() / (12.0f32).ln();
    if t < mid {
        lerp(g, y, t / mid)
    } else {
        lerp(y, r, (t - mid) / (1.0 - mid))
    }
}

fn paint(painter: &egui::Painter, origin: Pos2, scene: &[Prim]) {
    let o = origin.to_vec2();
    for p in scene {
        match p {
            Prim::Strip { xs, top, bot, fill } => {
                let mut mesh = egui::Mesh::default();
                for k in 0..xs.len() {
                    mesh.colored_vertex(Pos2::new(xs[k], top[k]) + o, *fill);
                    mesh.colored_vertex(Pos2::new(xs[k], bot[k]) + o, *fill);
                }
                for k in 0..xs.len().saturating_sub(1) {
                    let i = (2 * k) as u32;
                    mesh.add_triangle(i, i + 1, i + 2);
                    mesh.add_triangle(i + 1, i + 3, i + 2);
                }
                painter.add(egui::Shape::mesh(mesh));
            }
            Prim::Line {
                pts,
                width,
                color,
                dash,
            } => {
                let pts: Vec<Pos2> = pts.iter().map(|p| *p + o).collect();
                let stroke = Stroke::new(*width, *color);
                if *dash {
                    painter.extend(egui::Shape::dashed_line(&pts, stroke, 5.0, 4.0));
                } else {
                    painter.add(egui::Shape::line(pts, stroke));
                }
            }
            Prim::Rect { rect, fill, stroke } => {
                let r = rect.translate(o);
                painter.rect_filled(r, 0.0, *fill);
                if let Some((w, c)) = stroke {
                    painter.rect_stroke(r, 0.0, Stroke::new(*w, *c), egui::StrokeKind::Inside);
                }
            }
            Prim::Text {
                pos,
                text,
                size,
                color,
                anchor,
            } => {
                painter.text(*pos + o, *anchor, text, FontId::proportional(*size), *color);
            }
        }
    }
}

fn svg_colour(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if a == 255 {
        format!("rgb({r},{g},{b})")
    } else {
        format!("rgba({r},{g},{b},{:.3})", f32::from(a) / 255.0)
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn to_svg(scene: &[Prim], size: Vec2) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}" font-family="sans-serif">"#,
        size.x, size.y, size.x, size.y
    );
    let _ = writeln!(s, r#"<rect width="100%" height="100%" fill="white"/>"#);
    for p in scene {
        match p {
            Prim::Strip { xs, top, bot, fill } => {
                let mut d = String::new();
                for k in 0..xs.len() {
                    let _ = write!(
                        d,
                        "{}{:.1},{:.1}",
                        if k == 0 { "M" } else { " L" },
                        xs[k],
                        top[k]
                    );
                }
                for k in (0..xs.len()).rev() {
                    let _ = write!(d, " L{:.1},{:.1}", xs[k], bot[k]);
                }
                let _ = writeln!(s, r#"<path d="{d} Z" fill="{}"/>"#, svg_colour(*fill));
            }
            Prim::Line {
                pts,
                width,
                color,
                dash,
            } => {
                let pts: Vec<String> = pts
                    .iter()
                    .map(|p| format!("{:.1},{:.1}", p.x, p.y))
                    .collect();
                let _ = writeln!(
                    s,
                    r#"<polyline points="{}" fill="none" stroke="{}" stroke-width="{width}"{}/>"#,
                    pts.join(" "),
                    svg_colour(*color),
                    if *dash {
                        r#" stroke-dasharray="5 4""#
                    } else {
                        ""
                    }
                );
            }
            Prim::Rect { rect, fill, stroke } => {
                let st = stroke.map_or(String::new(), |(w, c)| {
                    format!(r#" stroke="{}" stroke-width="{w}""#, svg_colour(c))
                });
                let _ = writeln!(
                    s,
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{}"{st}/>"#,
                    rect.min.x,
                    rect.min.y,
                    rect.width(),
                    rect.height(),
                    if fill.a() == 0 {
                        "none".into()
                    } else {
                        svg_colour(*fill)
                    }
                );
            }
            Prim::Text {
                pos,
                text,
                size,
                color,
                anchor,
            } => {
                let ta = match anchor.x() {
                    egui::Align::Min => "start",
                    egui::Align::Center => "middle",
                    egui::Align::Max => "end",
                };
                let db = match anchor.y() {
                    egui::Align::Min => "hanging",
                    egui::Align::Center => "central",
                    egui::Align::Max => "alphabetic",
                };
                let _ = writeln!(
                    s,
                    r#"<text x="{:.1}" y="{:.1}" font-size="{size}" fill="{}" text-anchor="{ta}" dominant-baseline="{db}">{}</text>"#,
                    pos.x,
                    pos.y,
                    svg_colour(*color),
                    esc(text)
                );
            }
        }
    }
    s.push_str("</svg>\n");
    s
}

// ---------------------------------------------------------------- hover

fn hit_well(sec: &Section, c: &CountyData, l: &Layout, p: Vec2) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (i, pw) in sec.wells.iter().enumerate() {
        let dx = (l.x(pw.s) - p.x).abs();
        if dx > 4.0 {
            continue;
        }
        let row = c.logged_row[pw.well];
        let collar = f64::from(c.wells.collar[row]);
        let depth = c
            .wells
            .intervals(row)
            .map(|k| c.intervals.bot[k])
            .fold(0.0f32, f32::max);
        let (y0, y1) = (l.y(collar), l.y(collar - f64::from(depth)));
        if p.y >= y0 - 3.0 && p.y <= y1 + 3.0 {
            // Prefer the well nearest the line among overlapping sticks.
            let score = dx + pw.offset.abs() as f32 / 100.0;
            if best.is_none_or(|b| score < b.1) {
                best = Some((i, score));
            }
        }
    }
    best.map(|b| b.0)
}

fn point_tooltip(
    ui: &mut egui::Ui,
    sec: &Section,
    k: usize,
    c: &CountyData,
    tex: Option<&TexGrid>,
    z: f64,
) {
    let st = &sec.stations[k];
    // Which formation, if the column is modelled.
    let unit = (sec.units > 0 && st.depth.is_finite())
        .then(|| engine::column::unit_at(&sec.tops_at(k), f64::from(st.bedrock()), z))
        .flatten();
    ui.label(format!(
        "{:.2} km along the line · elevation {z:.0} m",
        st.s / 1000.0
    ));
    if !st.ground.is_finite() {
        ui.label("Outside the terrain data");
        return;
    }
    let g = f64::from(st.ground);
    let what = if z > g {
        "Above ground".to_string()
    } else if st.depth.is_finite() && z > f64::from(st.bedrock()) {
        match tex.and_then(|t| t.at(st.s, z)) {
            Some(p) => format!(
                "Glacial sediment, {:.0} m below ground: {:.0}% chance of sand and gravel",
                g - z,
                p * 100.0
            ),
            None => format!("Glacial sediment (modelled), {:.0} m below ground", g - z),
        }
    } else if let Some(u) = unit {
        format!("{}, {:.0} m below ground", c.meta.column[u].name, g - z)
    } else if st.depth.is_finite() {
        format!("Bedrock, {:.0} m below ground", g - z)
    } else {
        format!("{:.0} m below ground", g - z)
    };
    ui.strong(what);
    ui.label(format!("Ground {:.1} m", st.ground));
    if st.depth.is_finite() {
        ui.label(format!(
            "Bedrock top {:.0} m ({:.0} m deep), 95% range {:.0}–{:.0} m",
            st.bedrock(),
            st.depth,
            st.bedrock() - 1.96 * st.sd,
            (st.bedrock() + 1.96 * st.sd).min(st.ground)
        ));
    }
    if let Some(u) = unit {
        let tops = sec.tops_at(k);
        let t = tops[u];
        let b = f64::from(st.bedrock());
        if u > 0 && t.mean < b {
            ui.label(format!(
                "Top of the {} {:.0} m, 95% range {:.0}–{:.0} m",
                c.meta.column[u].name,
                t.mean,
                t.mean - 1.96 * t.var.sqrt(),
                (t.mean + 1.96 * t.var.sqrt()).min(b)
            ));
        } else {
            ui.label(format!(
                "The {} reaches the bedrock surface here",
                c.meta.column[u].name
            ));
        }
    }
    if st.nearest_well.is_finite() {
        ui.label(format!(
            "Nearest bedrock well {:.0} m away",
            st.nearest_well
        ));
    }
}

fn well_tooltip(ui: &mut egui::Ui, c: &CountyData, pw: &section::ProjectedWell) {
    let row = c.logged_row[pw.well];
    let w = &c.wells;
    ui.strong(format!("Well {} (CWI)", w.id[row]));
    ui.label(format!(
        "{:.0} m {} of the line · collar {:.1} m · logged to {:.0} m",
        pw.offset.abs(),
        if pw.offset >= 0.0 { "right" } else { "left" },
        w.collar[row],
        w.intervals(row)
            .map(|k| c.intervals.bot[k])
            .fold(0.0f32, f32::max)
    ));
    let iv = &c.intervals;
    let r = w.intervals(row);
    let n = r.len();
    for k in r.take(14) {
        let m = Material::from_u8(iv.material[k]);
        let desc = iv.desc.get(k);
        let desc: String = desc.chars().take(48).collect();
        ui.horizontal(|ui| {
            let (sw, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
            ui.painter().rect_filled(sw, 1.0, material_colour(m));
            ui.small(format!(
                "{:.0}–{:.0} m  {}  {}",
                iv.top[k],
                iv.bot[k],
                iv.strat.get(k),
                desc
            ));
        });
    }
    if n > 14 {
        ui.small(format!("… {} more intervals", n - 14));
    }
}

/// Legend for the side panel.
pub fn legend(ui: &mut egui::Ui, c: Option<&CountyData>) {
    let item = |ui: &mut egui::Ui, c: Color32, t: &str| {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(14.0, 10.0), Sense::hover());
            ui.painter().rect_filled(r, 1.0, c);
            // Truncated: a long name must not widen the fixed-width side panel.
            ui.add(egui::Label::new(egui::RichText::new(t).small()).truncate());
        });
    };
    ui.strong("Cross-section");
    if c.is_some_and(|c| c.texture.is_some()) {
        ui.small("Glacial sediment: chance of sand and gravel");
        let (r, _) = ui.allocate_exact_size(Vec2::new(150.0, 9.0), Sense::hover());
        for k in 0..30 {
            let t = k as f32 / 30.0;
            let x0 = r.left() + r.width() * t;
            ui.painter().rect_filled(
                Rect::from_min_max(
                    Pos2::new(x0, r.top()),
                    Pos2::new(x0 + r.width() / 30.0 + 0.5, r.bottom()),
                ),
                0.0,
                texture_colour(t + 1.0 / 60.0),
            );
        }
        ui.horizontal(|ui| {
            ui.small("clay, till");
            ui.add_space(70.0);
            ui.small("sand, gravel");
        });
    } else {
        item(ui, SEDIMENT, "Glacial sediment (modelled)");
    }
    item(
        ui,
        BEDROCK,
        if c.is_some_and(|c| c.column.is_some()) {
            "Bedrock surface (modelled, with its 95% band)"
        } else {
            "Bedrock (modelled top, 95% band)"
        },
    );
    ui.small("Well logs:");
    item(
        ui,
        material_colour(Some(Material::Coarse)),
        "Sand and gravel",
    );
    item(
        ui,
        material_colour(Some(Material::Fine)),
        "Clay, silt, till",
    );
    item(
        ui,
        material_colour(Some(Material::Sediment)),
        "Sediment, texture unknown",
    );
    item(ui, material_colour(Some(Material::Organic)), "Peat, muck");
    item(ui, material_colour(Some(Material::Fill)), "Fill");
    item(ui, material_colour(Some(Material::Bedrock)), "Bedrock");
    item(ui, material_colour(None), "Not interpreted");
    if let Some(c) = c
        && c.column.is_some()
    {
        ui.small("Bedrock formations (bands and log colours):");
        for u in &c.meta.column {
            item(ui, unit_colour(&u.id), &u.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_split_on_gaps_and_drop_single_stations() {
        let ok = [true, true, false, true, false, true, true, true];
        assert_eq!(runs(ok.len(), |k| ok[k]), vec![0..2, 5..8]);
        assert!(runs(0, |_| true).is_empty());
    }

    #[test]
    fn layout_maps_both_ways_and_honours_exaggeration() {
        let l = Layout {
            left: 50.0,
            top: 20.0,
            w: 1000.0,
            h: 400.0,
            length: 10_000.0,
            z_top: 300.0,
            z_bot: 200.0,
            ve: 0.0,
        };
        assert_eq!(l.x(0.0), 50.0);
        assert_eq!(l.x(10_000.0), 1050.0);
        assert_eq!(l.y(300.0), 20.0);
        assert_eq!(l.y(200.0), 420.0);
        assert!((l.s_of(l.x(1234.0)) - 1234.0).abs() < 1e-3);
        assert!((l.z_of(l.y(256.0)) - 256.0).abs() < 1e-3);
        // 1000 px for 10 km horizontally (0.1 px/m), 400 px for 100 m
        // vertically (4 px/m): 40× exaggeration.
        let hs = f64::from(l.w) / l.length;
        let vs = f64::from(l.h) / (l.z_top - l.z_bot);
        assert!((vs / hs - 40.0).abs() < 1e-9);
    }

    #[test]
    fn svg_is_well_formed_and_escaped() {
        let scene = vec![
            Prim::Strip {
                xs: vec![0.0, 10.0],
                top: vec![1.0, 2.0],
                bot: vec![5.0, 6.0],
                fill: Color32::from_rgba_unmultiplied(10, 20, 30, 128),
            },
            Prim::Text {
                pos: Pos2::new(1.0, 2.0),
                text: "Sand & gravel <coarse>".into(),
                size: 11.0,
                color: Color32::BLACK,
                anchor: Align2::CENTER_TOP,
            },
        ];
        let s = to_svg(&scene, Vec2::new(100.0, 50.0));
        assert!(s.starts_with("<svg") && s.trim_end().ends_with("</svg>"));
        assert!(s.contains(r#"<path d="M0.0,1.0 L10.0,2.0 L10.0,6.0 L0.0,5.0 Z""#));
        assert!(s.contains("rgba(10,20,30,0.502)"));
        assert!(s.contains("Sand &amp; gravel &lt;coarse&gt;"));
        assert!(s.contains(r#"text-anchor="middle" dominant-baseline="hanging""#));
    }

    #[test]
    fn distance_colours_run_green_to_red() {
        let g = distance_colour(100.0);
        let r = distance_colour(10_000.0);
        assert!(g.g() > g.r() && r.r() > r.g());
        assert_eq!(distance_colour(250.0), distance_colour(50.0));
    }
}

/// Colours for the column units, loosely after geological-map conventions
/// (sandstones yellow-orange, carbonates blue, shales grey-green).
pub fn unit_colour(id: &str) -> Color32 {
    match id {
        "kret" => Color32::from_rgb(150, 196, 120),
        "jura" => Color32::from_rgb(120, 190, 210),
        "devo" => Color32::from_rgb(170, 150, 110),
        "omaq" => Color32::from_rgb(150, 190, 170),
        "ogal" => Color32::from_rgb(140, 176, 222),
        "odcr" => Color32::from_rgb(132, 150, 150),
        "opgw" => Color32::from_rgb(160, 184, 232),
        "ostp" => Color32::from_rgb(246, 228, 150),
        "opdc" => Color32::from_rgb(118, 158, 206),
        "cjdn" => Color32::from_rgb(244, 196, 120),
        "cstl" => Color32::from_rgb(204, 184, 160),
        "ctcg" => Color32::from_rgb(160, 186, 130),
        "cwoc" => Color32::from_rgb(240, 210, 160),
        "cecr" => Color32::from_rgb(190, 168, 150),
        "cmts" => Color32::from_rgb(232, 182, 132),
        "pc" => Color32::from_rgb(212, 136, 146),
        _ => Color32::from_rgb(200, 180, 170),
    }
}

/// The bedrock column under the bedrock surface: one band per unit between
/// its visible (eroded) top and its base, labelled where it is tall enough.
fn column_bands(
    sc: &mut Vec<Prim>,
    labels: &mut Vec<Rect>,
    sec: &Section,
    c: &CountyData,
    l: &Layout,
    r: std::ops::Range<usize>,
    xs: &[f32],
) {
    let n = sec.units;
    let st = &sec.stations;
    let bottom = l.top + l.h;
    for u in 0..n {
        let (mut top, mut bot) = (Vec::with_capacity(xs.len()), Vec::with_capacity(xs.len()));
        let mut best: Option<(f32, usize)> = None;
        for (i, k) in r.clone().enumerate() {
            let b = f64::from(st[k].bedrock());
            let cake_top = f64::from(sec.tops[k * n + u]);
            let t = if u == 0 { b } else { cake_top.min(b) };
            let base = if u + 1 < n {
                f64::from(sec.tops[k * n + u + 1]).min(t)
            } else {
                f64::NEG_INFINITY
            };
            let yt = l.clamp_y(l.y(t));
            let yb = if base.is_finite() {
                l.clamp_y(l.y(base))
            } else {
                bottom
            };
            top.push(yt);
            bot.push(yb.max(yt));
            let h = yb - yt;
            if h > best.map_or(0.0, |b| b.0) {
                best = Some((h, i));
            }
        }
        sc.push(Prim::Strip {
            xs: xs.to_vec(),
            top: top.clone(),
            bot: bot.clone(),
            fill: unit_colour(&c.meta.column[u].id),
        });
        // Label where the band is tallest, unless it would overlap another label.
        let name = &c.meta.column[u].name;
        let half_w = 2.9 * name.len() as f32;
        let pos = best.filter(|b| b.0 >= 13.0).map(|(_, i)| {
            // Kept inside the plot so edge labels aren't clipped.
            Pos2::new(
                xs[i].clamp(
                    l.left + half_w + 2.0,
                    (l.left + l.w - half_w - 2.0).max(l.left + half_w + 2.0),
                ),
                ((top[i] + bot[i]) / 2.0).clamp(l.top + 8.0, l.top + l.h - 8.0),
            )
        });
        let rect = pos.map(|p| Rect::from_center_size(p, Vec2::new(2.0 * half_w, 13.0)));
        if let (Some(p), Some(rect)) = (pos, rect)
            && !labels.iter().any(|r| r.intersects(rect))
        {
            labels.push(rect);
            sc.push(Prim::Text {
                pos: p,
                text: c.meta.column[u].name.clone(),
                size: 10.5,
                color: Color32::from_rgb(40, 30, 25),
                anchor: Align2::CENTER_CENTER,
            });
        }
    }
}

// ---------------------------------------------------------------- sediment texture

/// P(sand and gravel) on a grid over the section's glacial sediment.
#[derive(Clone, Debug)]
pub struct TexGrid {
    /// Distance along the line of each column's centre, and half a column's width.
    cols: Vec<f64>,
    half_ds: f64,
    z0: f64,
    dz: f64,
    rows: usize,
    /// `cols × rows`, column-major; NaN outside the sediment.
    p: Vec<f32>,
}

impl TexGrid {
    /// The column nearest distance `s` along the line.
    pub(crate) fn col_of(&self, s: f64) -> Option<usize> {
        self.cols
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1 - s).abs().total_cmp(&(b.1 - s).abs()))
            .map(|c| c.0)
    }

    /// P(sand and gravel) in column `c` at elevation `z` (None outside the sediment).
    pub(crate) fn value(&self, c: usize, z: f64) -> Option<f32> {
        let r = ((z - self.z0) / self.dz).floor();
        if r < 0.0 || r as usize >= self.rows {
            return None;
        }
        let v = self.p[c * self.rows + r as usize];
        (!v.is_nan()).then_some(v)
    }

    fn at(&self, s: f64, z: f64) -> Option<f32> {
        self.value(self.col_of(s)?, z)
    }
}

/// Texture grid size; smaller on the web, where it is computed on the main
/// thread (one short pause after the line stops moving).
#[cfg(not(target_arch = "wasm32"))]
const COLS: usize = 220;
#[cfg(not(target_arch = "wasm32"))]
const ROWS: usize = 140;
#[cfg(target_arch = "wasm32")]
const COLS: usize = 120;
#[cfg(target_arch = "wasm32")]
const ROWS: usize = 80;

/// Evaluate the texture model over the sediment of a section (parallel).
fn texture_grid(sec: &Section, m: &engine::texture::TextureModel) -> TexGrid {
    let st = &sec.stations;
    let n = st.len();
    let (mut lo, mut hi) = (f64::MAX, f64::MIN);
    for s in st {
        if s.ground.is_finite() && s.depth.is_finite() {
            hi = hi.max(f64::from(s.ground));
            lo = lo.min(f64::from(s.bedrock()));
        }
    }
    if n < 2 || hi <= lo {
        return TexGrid {
            cols: vec![],
            half_ds: 0.0,
            z0: 0.0,
            dz: 1.0,
            rows: 0,
            p: vec![],
        };
    }
    let cols = COLS.min(n);
    let dz = ((hi - lo) / ROWS as f64).max(1.0);
    let rows = ((hi - lo) / dz).ceil() as usize;
    let idx: Vec<usize> = (0..cols).map(|c| c * (n - 1) / (cols - 1).max(1)).collect();
    let p = engine::cv::par_map(cols, |c| {
        let s = st[idx[c]];
        (0..rows)
            .map(|r| {
                let z = lo + (r as f64 + 0.5) * dz;
                if s.ground.is_finite()
                    && s.depth.is_finite()
                    && z < f64::from(s.ground)
                    && z > f64::from(s.bedrock())
                {
                    m.p_coarse([s.p[0], s.p[1], z]) as f32
                } else {
                    f32::NAN
                }
            })
            .collect::<Vec<f32>>()
    });
    TexGrid {
        cols: idx.iter().map(|&k| st[k].s).collect(),
        half_ds: sec.length / cols as f64 / 2.0,
        z0: lo,
        dz,
        rows,
        p: p.into_iter().flatten().collect(),
    }
}

/// Clay-and-till green-grey to sand-and-gravel yellow.
pub(crate) fn texture_colour(p: f32) -> Color32 {
    let t = p.clamp(0.0, 1.0);
    let (a, b) = ([150.0, 166.0, 140.0], [240.0, 206.0, 104.0]);
    Color32::from_rgb(
        (a[0] + (b[0] - a[0]) * t) as u8,
        (a[1] + (b[1] - a[1]) * t) as u8,
        (a[2] + (b[2] - a[2]) * t) as u8,
    )
}

/// Texture cells as rectangles, merging vertical runs of similar probability.
fn texture_prims(sc: &mut Vec<Prim>, g: &TexGrid, l: &Layout) {
    for (c, &s) in g.cols.iter().enumerate() {
        let (x0, x1) = (l.x(s - g.half_ds), l.x(s + g.half_ds) + 0.5);
        let mut r = 0;
        while r < g.rows {
            let v = g.p[c * g.rows + r];
            if v.is_nan() {
                r += 1;
                continue;
            }
            let q = (v * 20.0).round();
            let mut e = r + 1;
            while e < g.rows {
                let w = g.p[c * g.rows + e];
                if w.is_nan() || (w * 20.0).round() != q {
                    break;
                }
                e += 1;
            }
            let (zt, zb) = (g.z0 + e as f64 * g.dz, g.z0 + r as f64 * g.dz);
            sc.push(Prim::Rect {
                rect: Rect::from_min_max(
                    Pos2::new(x0, l.clamp_y(l.y(zt))),
                    Pos2::new(x1, l.clamp_y(l.y(zb)) + 0.5),
                ),
                fill: texture_colour(q / 20.0),
                stroke: None,
            });
            r = e;
        }
    }
}

impl SectionTool {
    /// Start or collect the sediment-texture computation for the current
    /// section. It runs on a background thread once the line has stopped
    /// changing, so dragging stays smooth.
    fn poll_texture(&mut self, c: &CountyData, ctx: &egui::Context) {
        if let Some((g, rx)) = &self.tex_job
            && let Ok(grid) = rx.try_recv()
        {
            if *g == self.computes {
                self.texture = Some(grid);
            }
            self.tex_job = None;
        }
        let dragging = self.drag_vertex.is_some() || self.drag_new;
        if self.texture.is_none()
            && self.tex_job.is_none()
            && !dragging
            && self.frames_unchanged >= 3
            && let (Some(sec), Some(model)) = (&self.section, &c.texture)
        {
            let (tx, rx) = std::sync::mpsc::channel();
            // A background thread natively; on the web (no threads) it runs
            // here, once, after the line has settled.
            #[cfg(not(target_arch = "wasm32"))]
            {
                let (sec, model, ctx) = (sec.clone(), model.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(texture_grid(&sec, &model));
                    ctx.request_repaint();
                });
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = tx.send(texture_grid(sec, model));
            }
            self.tex_job = Some((self.computes, rx));
        }
        if self.tex_job.is_some()
            || (self.texture.is_none() && c.texture.is_some() && self.section.is_some())
        {
            ctx.request_repaint();
        }
    }
}
