//! The "Data and model" panel: where every dataset came from (dates,
//! licences, links), the attribution the licences ask for, and how well each
//! model did on held-out wells (spec §10, §12).

use crate::data::{CountyData, StateData};
use geo_core::package::SourceRef;
use std::collections::BTreeMap;

/// A readable name for a source file's dataset, from its path.
fn dataset(path: &str) -> &'static str {
    let p = path.trim_start_matches("raw/");
    if p.starts_with("cwi") {
        "County Well Index (Minnesota Geological Survey)"
    } else if p.starts_with("atlas/cga_status") {
        "County Geologic Atlas status map (MGS)"
    } else if p.starts_with("atlas") {
        "County Geologic Atlas (MGS, via the UMN Digital Conservancy)"
    } else if p.contains("dem1") {
        "Lidar DEM, 1st generation (MnGeo)"
    } else if p.starts_with("dem") {
        "Lidar DEM, 2nd generation (MnGeo)"
    } else if p.contains("d04") {
        "D-04 Bedrock Topography (MGS)"
    } else if p.contains("d03") {
        "D-03 Depth to Bedrock (MGS)"
    } else if p.starts_with("basemap/nhd") {
        "National Hydrography Dataset (USGS, via MPCA)"
    } else if p.starts_with("basemap/tiger") {
        "TIGER/Line roads (U.S. Census Bureau)"
    } else if p.starts_with("boundaries") {
        "County boundaries (MnGeo)"
    } else {
        "Other"
    }
}

struct Group<'a> {
    files: usize,
    latest: &'a str,
    licence: &'a str,
    url: &'a str,
}

fn sources_table(ui: &mut egui::Ui, id: &str, sources: &[SourceRef]) {
    let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
    for s in sources {
        let g = groups.entry(dataset(&s.path)).or_insert(Group {
            files: 0,
            latest: "",
            licence: &s.license,
            url: &s.url,
        });
        g.files += 1;
        if s.downloaded.as_str() > g.latest {
            g.latest = &s.downloaded;
        }
    }
    egui::Grid::new(id)
        .striped(true)
        .num_columns(4)
        .show(ui, |ui| {
            ui.strong("Dataset");
            ui.strong("Downloaded");
            ui.strong("Terms");
            ui.strong("Files");
            ui.end_row();
            for (name, g) in &groups {
                ui.hyperlink_to(*name, g.url);
                ui.label(g.latest);
                ui.add(egui::Label::new(g.licence).wrap());
                ui.label(g.files.to_string());
                ui.end_row();
            }
        });
}

fn opt(v: Option<f64>, f: impl Fn(f64) -> String) -> String {
    v.map_or("–".into(), f)
}

/// Show the panel; `open` is cleared when the window is closed.
pub fn window(
    ctx: &egui::Context,
    open: &mut bool,
    state: &StateData,
    county: Option<&CountyData>,
) {
    egui::Window::new("Data and model")
        .open(open)
        .default_width(720.0)
        .default_height(560.0)
        .resizable(true)
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.strong("Interpolated model — not a substitute for site investigation.");
                ui.label(
                    "Surfaces between wells are estimates. Every estimate comes with an uncertainty band, \
                     and the scores below say how well each model did on wells it was not fitted to \
                     (whole 5 km blocks of wells held out at a time).",
                );
                ui.add_space(8.0);
                if let Some(c) = county {
                    county_section(ui, c);
                } else {
                    ui.label("Open a county to see its data and model.");
                }
                ui.add_space(10.0);
                ui.collapsing("Statewide map data", |ui| {
                    for a in &state.meta.attribution {
                        ui.label(a);
                    }
                    ui.add_space(4.0);
                    sources_table(ui, "state_sources", &state.meta.sources);
                });
                ui.add_space(6.0);
                ui.small(
                    "Methods and the full validation report: docs/METHOD.md and docs/VALIDATION.md in the \
                     source repository. The data keep their original terms; the code is MIT or Apache-2.0.",
                );
            });
        });
}

fn county_section(ui: &mut egui::Ui, c: &CountyData) {
    let m = &c.meta;
    ui.heading(format!("{} County", m.county));
    ui.label(format!("Package built {} by {}.", m.built, m.builder));
    ui.add_space(6.0);

    ui.strong("Model checks (held-out wells)");
    egui::Grid::new("model_cv")
        .striped(true)
        .num_columns(5)
        .show(ui, |ui| {
            ui.strong("Surface");
            ui.strong("Method");
            ui.strong("Wells");
            ui.strong("Typical error (RMSE)");
            ui.strong("Inside the 95% band");
            ui.end_row();
            for s in m.surfaces.iter().filter(|s| s.id.starts_with("bedrock")) {
                ui.label(if s.id == "bedrock" {
                    "Bedrock surface"
                } else {
                    "Bedrock surface, honouring wells that stop in sediment"
                });
                ui.label(&s.method);
                ui.label(s.wells.to_string());
                ui.label(opt(s.cv_rmse_m, |v| format!("{v:.1} m")));
                ui.label(opt(s.cv_cover_95, |v| format!("{:.0}%", v * 100.0)));
                ui.end_row();
            }
        });
    if let Some(cm) = &m.column_model {
        ui.add_space(6.0);
        ui.collapsing("Formation tops (where buried under other bedrock)", |ui| {
            egui::Grid::new("unit_cv").striped(true).num_columns(4).show(ui, |ui| {
                ui.strong("Formation");
                ui.strong("Held-out tops");
                ui.strong("RMSE");
                ui.strong("Inside the 95% band");
                ui.end_row();
                for (u, cv) in m.column.iter().zip(&cm.unit_cv) {
                    if cv.n == 0 {
                        continue;
                    }
                    ui.label(&u.name);
                    ui.label(cv.n.to_string());
                    ui.label(opt(cv.rmse_m, |v| format!("{v:.1} m")));
                    ui.label(opt(cv.cover_95, |v| format!("{:.0}%", v * 100.0)));
                    ui.end_row();
                }
            });
            ui.small(format!(
                "Tops hang from the {} by unit thicknesses; deep units with few wells are the least certain.",
                m.column.iter().find(|u| u.id == cm.reference).map_or("reference unit", |u| u.name.as_str())
            ));
        });
    }
    if let Some(t) = &m.texture_model {
        ui.add_space(6.0);
        ui.label(format!(
            "Sand and gravel in the glacial sediment: 3D indicator kriging of {} log samples \
             (1 m vertically counts as {:.0} m horizontally). On held-out wells: Brier score {:.3}, \
             {:+.0}% better than the overall proportion, {:.0}% classified right.",
            t.samples,
            t.ratio,
            t.cv_brier,
            t.cv_skill * 100.0,
            t.cv_accuracy * 100.0
        ));
    }
    ui.add_space(8.0);
    ui.strong("Attribution");
    for a in &m.attribution {
        ui.label(a);
    }
    ui.add_space(6.0);
    ui.collapsing("Sources (downloaded files, by dataset)", |ui| {
        sources_table(ui, "county_sources", &m.sources);
    });
}
