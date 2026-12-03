//! The well inspector: everything known about one well, and how the model
//! compares with it. Opened by clicking a well on the map or in a section.
//!
//! The model's column at the well comes from the same baked grids the
//! sections use. The well's own data was used to fit those grids, so this is
//! a consistency check, not an independent test (that's docs/VALIDATION.md).

use crate::data::CountyData;
use crate::section_ui::{material_colour, unit_colour};
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use engine::Pred;
use geo_core::grid::Grid;
use geo_core::package::{Material, well_flag};

/// The model at one point: bedrock depth (mean, sd), every unit's cake top
/// (elevations), and P(sand and gravel) down the drift.
pub struct ModelColumn {
    pub ground: f64,
    pub bedrock_depth: Option<Pred>,
    pub tops: Vec<Pred>,
    /// (depth below ground, P(coarse)) every 2 m through the modelled drift.
    pub texture: Vec<(f64, f64)>,
}

fn sample(g: &(Grid, Grid), p: [f64; 2]) -> Pred {
    Pred {
        mean: f64::from(g.0.sample_bilinear(p[0], p[1])),
        var: f64::from(g.1.sample_bilinear(p[0], p[1])).powi(2),
    }
}

/// The bedrock depth (clamped at 0) and the layer-cake tops at `p` (package
/// coordinates), from the baked grids.
pub fn column_at(c: &CountyData, p: [f64; 2], constrained: bool) -> (Option<Pred>, Vec<Pred>) {
    let grids = if constrained {
        c.bedrock_constrained.as_ref().or(c.bedrock.as_ref())
    } else {
        c.bedrock.as_ref()
    };
    let bedrock_depth = grids.map(|g| {
        let d = sample(g, p);
        Pred {
            mean: d.mean.max(0.0),
            var: d.var,
        }
    });
    let tops = match &c.column {
        Some(k) => {
            let r = sample(&k.reference_top, p);
            let th: Vec<engine::column::Thick> = k
                .thickness
                .iter()
                .map(|t| {
                    t.as_ref().map_or(engine::column::Thick::default(), |g| {
                        let q = sample(g, p);
                        engine::column::Thick {
                            mean: q.mean.max(0.0),
                            var: q.var,
                        }
                    })
                })
                .collect();
            let mut tops = engine::column::stack(k.reference, r, &th);
            for (t, s) in tops.iter_mut().zip(&k.var_scale) {
                t.var *= s;
            }
            tops
        }
        None => Vec::new(),
    };
    (bedrock_depth, tops)
}

pub fn model_at(c: &CountyData, p: [f64; 2], ground: f64, constrained: bool) -> ModelColumn {
    let (bedrock_depth, tops) = column_at(c, p, constrained);
    let mut texture = Vec::new();
    if let (Some(m), Some(b)) = (&c.texture, bedrock_depth) {
        let mut d = 1.0;
        while d < b.mean {
            texture.push((d, m.p_coarse([p[0], p[1], ground - d])));
            d += 2.0;
        }
    }
    ModelColumn {
        ground,
        bedrock_depth,
        tops,
        texture,
    }
}

fn texture_colour(p: f64) -> Color32 {
    let t = p.clamp(0.0, 1.0) as f32;
    let (a, b) = ([150.0, 166.0, 140.0], [240.0, 206.0, 104.0]);
    Color32::from_rgb(
        (a[0] + (b[0] - a[0]) * t) as u8,
        (a[1] + (b[1] - a[1]) * t) as u8,
        (a[2] + (b[2] - a[2]) * t) as u8,
    )
}

/// Show the inspector window for well `row`; `open` is cleared when closed.
pub fn window(ctx: &egui::Context, open: &mut Option<usize>, c: &CountyData, constrained: bool) {
    let Some(row) = *open else { return };
    let w = &c.wells;
    let mut still_open = true;
    egui::Window::new(format!("Well {} (CWI)", w.id[row]))
        .id(egui::Id::unique("well_inspector"))
        .open(&mut still_open)
        .default_width(560.0)
        .default_height(620.0)
        .resizable(true)
        .show(ctx, |ui| contents(ui, c, row, constrained));
    if !still_open {
        *open = None;
    }
}

fn contents(ui: &mut egui::Ui, c: &CountyData, row: usize, constrained: bool) {
    let w = &c.wells;
    let iv = &c.intervals;
    let p = [f64::from(w.x[row]), f64::from(w.y[row])];
    let o = c.meta.origin;
    let collar = f64::from(w.collar[row]);
    let depth = w
        .intervals(row)
        .map(|k| iv.bot[k])
        .fold(w.depth[row].max(0.0), f32::max);
    let flags = w.flags[row];
    let yes = |f: u16| flags & f != 0;

    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "E {:.0}, N {:.0} (UTM 15N)",
            p[0] + o[0],
            p[1] + o[1]
        ));
        ui.label("·");
        ui.label(format!(
            "location method: {} (CWI code)",
            or_unknown(w.loc_method.get(row))
        ));
        if yes(well_flag::LOC_POOR) {
            ui.colored_label(Color32::from_rgb(200, 120, 40), "(not verified to ~25 m)");
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "Ground {:.1} m{} · CWI elevation {} · logged to {:.0} m · use: {} (CWI code)",
            collar,
            if yes(well_flag::COLLAR_FROM_CWI) {
                " (from CWI: no lidar here)"
            } else {
                " (lidar)"
            },
            if w.cwi_elev[row].is_finite() {
                format!("{:.1} m", w.cwi_elev[row])
            } else {
                "not recorded".into()
            },
            depth,
            or_unknown(w.use_code.get(row)),
        ));
    });
    ui.label(if yes(well_flag::STRAT_GEOLOGIST) {
        "Stratigraphy interpreted by a geologist."
    } else {
        "Stratigraphy from the driller's log only."
    });

    let m = model_at(c, p, collar, constrained);
    // Bedrock: the log against the model.
    let logged_rock = w
        .intervals(row)
        .find(|&k| iv.material[k] == Material::Bedrock as u8)
        .map(|k| f64::from(iv.top[k]));
    if let Some(b) = m.bedrock_depth {
        let sd = b.var.sqrt();
        let model = format!(
            "model {:.0} m (95%: {:.0}–{:.0} m)",
            b.mean,
            (b.mean - 1.96 * sd).max(0.0),
            b.mean + 1.96 * sd
        );
        ui.strong(match logged_rock {
            Some(d) => format!("Bedrock: logged at {d:.0} m; {model}"),
            None => format!("Bedrock: not reached by this well (logged to {depth:.0} m); {model}"),
        });
    }
    // Formations: how often the model's column agrees with the logged units.
    if !m.tops.is_empty()
        && let Some(b) = m.bedrock_depth
    {
        let (mut n, mut right) = (0, 0);
        for k in w.intervals(row) {
            let u = iv.unit[k] as usize;
            if iv.material[k] != Material::Bedrock as u8 || u >= c.meta.column.len() {
                continue;
            }
            let z = collar - f64::from(iv.top[k] + iv.bot[k]) / 2.0;
            n += 1;
            right += usize::from(engine::column::unit_at(&m.tops, collar - b.mean, z) == Some(u));
        }
        if n > 0 {
            ui.label(format!(
                "Formations: the model's column matches {right} of the {n} logged bedrock intervals."
            ));
        }
    }
    ui.small(
        "This well helped fit the model, so this is a consistency check, not an independent test.",
    );
    ui.separator();

    ui.horizontal_top(|ui| {
        column_figure(ui, c, row, &m, depth as f64);
        ui.vertical(|ui| interval_table(ui, c, row));
    });
}

fn or_unknown(s: &str) -> &str {
    if s.is_empty() { "unknown" } else { s }
}

/// The logged column next to the model's column, depth down.
fn column_figure(ui: &mut egui::Ui, c: &CountyData, row: usize, m: &ModelColumn, depth: f64) {
    let w = &c.wells;
    let iv = &c.intervals;
    let bottom = m
        .bedrock_depth
        .map_or(depth, |b| b.mean + 1.96 * b.var.sqrt())
        .max(depth)
        .max(10.0)
        * 1.08;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(170.0, 440.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, Color32::WHITE);
    let top = rect.top() + 22.0;
    let h = rect.height() - 30.0;
    let y = |d: f64| top + (d / bottom) as f32 * h;
    let (log_x, mod_x, colw) = (rect.left() + 36.0, rect.left() + 100.0, 50.0);
    let text = |pos: Pos2, s: &str, a: Align2| {
        painter.text(
            pos,
            a,
            s,
            FontId::proportional(11.0),
            Color32::from_gray(30),
        );
    };
    text(
        Pos2::new(log_x + colw / 2.0, rect.top() + 4.0),
        "Log",
        Align2::CENTER_TOP,
    );
    text(
        Pos2::new(mod_x + colw / 2.0, rect.top() + 4.0),
        "Model",
        Align2::CENTER_TOP,
    );
    // Depth ticks.
    let step = render::camera::nice_step(bottom / 8.0);
    let mut d = 0.0;
    while d <= bottom {
        painter.line_segment(
            [Pos2::new(log_x - 4.0, y(d)), Pos2::new(log_x, y(d))],
            Stroke::new(1.0, Color32::GRAY),
        );
        text(
            Pos2::new(log_x - 6.0, y(d)),
            &format!("{d:.0}"),
            Align2::RIGHT_CENTER,
        );
        d += step;
    }
    text(
        Pos2::new(rect.left() + 4.0, rect.bottom() - 4.0),
        "m below ground",
        Align2::LEFT_BOTTOM,
    );
    // The log.
    for k in w.intervals(row) {
        let (t, b) = (f64::from(iv.top[k]), f64::from(iv.bot[k]));
        if b <= t {
            continue;
        }
        let mat = Material::from_u8(iv.material[k]);
        let u = iv.unit[k] as usize;
        let col = if mat == Some(Material::Bedrock) && u < c.meta.column.len() {
            unit_colour(&c.meta.column[u].id)
        } else {
            material_colour(mat)
        };
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(log_x, y(t)), Pos2::new(log_x + colw, y(b))),
            0.0,
            col,
        );
    }
    // The model: sand/clay probability in the drift, formations below.
    if let Some(bd) = m.bedrock_depth {
        for &(d, pc) in &m.texture {
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(mod_x, y((d - 1.0).max(0.0))),
                    Pos2::new(mod_x + colw, y((d + 1.0).min(bd.mean))),
                ),
                0.0,
                texture_colour(pc),
            );
        }
        let n = m.tops.len();
        let rock = m.ground - bd.mean;
        for u in 0..n {
            let t = if u == 0 {
                rock
            } else {
                m.tops[u].mean.min(rock)
            };
            let base = if u + 1 < n {
                m.tops[u + 1].mean.min(t)
            } else {
                m.ground - bottom
            };
            if t > base {
                painter.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(mod_x, y(m.ground - t)),
                        Pos2::new(mod_x + colw, y(m.ground - base)),
                    ),
                    0.0,
                    unit_colour(&c.meta.column[u].id),
                );
            }
        }
        if n == 0 {
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(mod_x, y(bd.mean)),
                    Pos2::new(mod_x + colw, y(bottom)),
                ),
                0.0,
                Color32::from_rgb(214, 178, 166),
            );
        }
        // Bedrock surface and its 95% band, across both columns.
        let sd = bd.var.sqrt();
        let (y0, y1) = (y((bd.mean - 1.96 * sd).max(0.0)), y(bd.mean + 1.96 * sd));
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(log_x, y0), Pos2::new(mod_x + colw, y1)),
            0.0,
            Color32::from_rgba_unmultiplied(90, 40, 30, 40),
        );
        painter.line_segment(
            [
                Pos2::new(log_x, y(bd.mean)),
                Pos2::new(mod_x + colw, y(bd.mean)),
            ],
            Stroke::new(2.0, Color32::from_rgb(130, 50, 42)),
        );
    }
    painter.rect_stroke(
        Rect::from_min_max(Pos2::new(log_x, top), Pos2::new(log_x + colw, top + h)),
        0.0,
        Stroke::new(1.0, Color32::GRAY),
        egui::StrokeKind::Outside,
    );
    painter.rect_stroke(
        Rect::from_min_max(Pos2::new(mod_x, top), Pos2::new(mod_x + colw, top + h)),
        0.0,
        Stroke::new(1.0, Color32::GRAY),
        egui::StrokeKind::Outside,
    );
}

fn interval_table(ui: &mut egui::Ui, c: &CountyData, row: usize) {
    let iv = &c.intervals;
    egui::ScrollArea::vertical()
        .max_height(440.0)
        .show(ui, |ui| {
            egui::Grid::new("intervals")
                .striped(true)
                .num_columns(3)
                .show(ui, |ui| {
                    ui.strong("Depth (m)");
                    ui.strong("Interpreted");
                    ui.strong("Driller's description");
                    ui.end_row();
                    for k in c.wells.intervals(row) {
                        let mat = Material::from_u8(iv.material[k]);
                        let u = iv.unit[k] as usize;
                        ui.monospace(format!("{:.1}–{:.1}", iv.top[k], iv.bot[k]));
                        let what = if mat == Some(Material::Bedrock) && u < c.meta.column.len() {
                            c.meta.column[u].name.clone()
                        } else {
                            match mat {
                                Some(Material::Coarse) => "sand and gravel".into(),
                                Some(Material::Fine) => "clay, silt, till".into(),
                                Some(Material::Organic) => "peat, muck".into(),
                                Some(Material::Fill) => "fill".into(),
                                Some(Material::Sediment) => "sediment".into(),
                                Some(Material::Bedrock) => "bedrock".into(),
                                _ => "not interpreted".into(),
                            }
                        };
                        ui.label(format!("{what} ({})", or_unknown(iv.strat.get(k))));
                        ui.label(iv.desc.get(k));
                        ui.end_row();
                    }
                });
        });
}

/// The logged well nearest a screen point, within `px` pixels.
pub fn pick(
    c: &CountyData,
    cam: &render::Camera,
    centre: Pos2,
    at: Pos2,
    px: f32,
) -> Option<usize> {
    let o = c.meta.origin;
    let mut best: Option<(usize, f32)> = None;
    for (k, q) in c.logged_xy.iter().enumerate() {
        let s = cam.screen_of([q[0] + o[0], q[1] + o[1]]);
        let d = Pos2::new(centre.x + s[0], centre.y + s[1]).distance(at);
        if d <= px && best.is_none_or(|b| d < b.1) {
            best = Some((k, d));
        }
    }
    best.map(|b| c.logged_row[b.0])
}
