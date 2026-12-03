//! `ingest bake`: fit the modelled surfaces to a built package and store
//! them as grids (`surfaces/*.bin`) with their uncertainty, so the app can
//! draw cross-sections by sampling grids instead of solving kriging systems.
//!
//! Surfaces (each a mean grid and a standard-deviation grid, 100 m):
//! - `bedrock`: depth of the bedrock surface below ground, from bedrock tops.
//! - `bedrock_constrained`: the same, also honouring wells that end in
//!   sediment ("bedrock is deeper than here").
//! - `column_ref`: elevation of the reference unit's top (the layer cake's anchor).
//! - `thickness:<unit>`: each unit's thickness (0 where it pinches out).
//!
//! Works from the package alone (no raw data), so it runs on pruned counties.

use crate::build::{self, write_file};
use crate::util;
use anyhow::{Context, Result, ensure};
use engine::bedrock;
use engine::column::{self, Column};
use engine::surface;
use engine::{Method, Pred};
use geo_core::county::County;
use geo_core::grid::Grid;
use geo_core::package::*;
use std::fs;
use std::path::Path;

/// Grid spacing of the baked surfaces (spec §7: 50–100 m).
pub const CELL_M: f64 = 100.0;
/// Height precision of the stored grids (mean and sd).
const QUANTUM: f32 = 0.05;

struct Baker<'a> {
    dir: &'a Path,
    x0: f64,
    y0: f64,
    nx: usize,
    ny: usize,
    files: Vec<FileInfo>,
    bytes: u64,
}

impl Baker<'_> {
    /// Evaluate `f` on the grid and store mean and sd as `surfaces/<stem>{,_sd}.bin`.
    fn bake(
        &mut self,
        stem: &str,
        f: impl Fn([f64; 2]) -> Pred + Sync + Send,
    ) -> Result<(String, String)> {
        let b = surface::bake(self.x0, self.y0, CELL_M, self.nx, self.ny, f);
        let grid = |v: &[f32]| Grid {
            x0: self.x0,
            y0: self.y0,
            cell: CELL_M,
            nx: self.nx,
            ny: self.ny,
            data: v.to_vec(),
        };
        let sdir = self.dir.join("surfaces");
        fs::create_dir_all(&sdir)?;
        let mut names = Vec::new();
        for (suffix, data) in [("", &b.mean), ("_sd", &b.sd)] {
            let name = format!("{stem}{suffix}.bin");
            let fi = write_file(
                &sdir,
                &name,
                &Dem::from_grids(&[grid(data)], QUANTUM).encode(),
            )?;
            self.bytes += fi.size;
            self.files.push(FileInfo {
                name: format!("surfaces/{name}"),
                size: fi.size,
                sha256: fi.sha256,
            });
            names.push(name);
        }
        Ok((names[0].clone(), names[1].clone()))
    }
}

fn finite(x: f64) -> Option<f64> {
    x.is_finite().then_some(x)
}

fn variogram(m: Option<&engine::variogram::Model>) -> String {
    m.map_or_else(|| "none".into(), |m| format!("{m:?}"))
}

pub fn county(data: &Path, c: County) -> Result<()> {
    let dir = data.join("processed").join(c.slug());
    let read = |name: &str| {
        fs::read(dir.join(name)).with_context(|| format!("{c}: {name} missing; run `ingest build`"))
    };
    let mut meta: Meta = serde_json::from_slice(&read("meta.json")?)?;
    let wells = Wells::decode(&read("wells.bin")?).map_err(|e| anyhow::anyhow!("{e}"))?;
    let picks = Picks::decode(&read("picks.bin")?).map_err(|e| anyhow::anyhow!("{e}"))?;
    let ivs = Intervals::decode(&read("intervals.bin")?).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("[{c}] baking surfaces");
    let t = std::time::Instant::now();

    let (tops, below) = bedrock::observations(&wells, &picks);
    ensure!(tops.len() >= 20, "only {} clean bedrock tops", tops.len());
    let method = bedrock::default_method();
    let ext = meta.extent;
    let o = meta.origin;
    // Old surface files are replaced wholesale.
    let _ = fs::remove_dir_all(dir.join("surfaces"));
    meta.files.retain(|f| !f.name.starts_with("surfaces/"));
    meta.surfaces.clear();
    let mut bk = Baker {
        dir: &dir,
        x0: ext.xmin - o[0],
        y0: ext.ymin - o[1],
        nx: (ext.width() / CELL_M).ceil() as usize,
        ny: (ext.height() / CELL_M).ceil() as usize,
        files: Vec::new(),
        bytes: 0,
    };
    let info = |id: &str,
                quantity: &str,
                files: (String, String),
                method: &Method,
                vg: String,
                wells: usize,
                cv: (f64, f64, f64)| SurfaceInfo {
        // JSON has no NaN: missing scores are None.
        cv_mae_m: finite(cv.0),
        cv_rmse_m: finite(cv.1),
        cv_cover_95: finite(cv.2),
        id: id.into(),
        quantity: quantity.into(),
        mean_file: files.0,
        sd_file: files.1,
        cell: CELL_M,
        method: method.name(),
        variogram: vg,
        wells,
        cv_block_m: bedrock::CV_BLOCK_M,
    };

    // Bedrock, from tops only and with the "deeper than here" constraints.
    for (id, constrained) in [("bedrock", false), ("bedrock_constrained", true)] {
        let (s, used) = if constrained {
            bedrock::fit_censored(&method, &tops, &below)
        } else {
            (bedrock::fit(&method, &tops), Default::default())
        };
        let (cv, viol) = bedrock::cross_validate_with_constraints(
            &tops,
            &below,
            &method,
            constrained,
            bedrock::CV_BLOCK_M,
            bedrock::CV_SEED,
        );
        let files = bk.bake(id, |p| s.depth(p))?;
        let quantity = if constrained {
            format!(
                "depth of the bedrock surface below ground (m), also honouring {} of {} wells that end in sediment; sd is the predictive sd for a new well",
                used.imputed, used.constraints
            )
        } else {
            "depth of the bedrock surface below ground (m), from bedrock tops; sd is the predictive sd for a new well".into()
        };
        meta.surfaces.push(info(
            id,
            &quantity,
            files,
            &method,
            variogram(s.fit.model()),
            tops.len(),
            (cv.mae, cv.rmse, cv.cover_95.unwrap_or(f64::NAN)),
        ));
        println!(
            "  {id}: blocked CV RMSE {:.2} m, 95% band {:.0}%, held-out constraints violated {:.1}%",
            cv.rmse,
            cv.cover_95.unwrap_or(f64::NAN) * 100.0,
            viol * 100.0
        );
    }

    // The column: reference top and unit thicknesses.
    let n = meta.column.len();
    let obs = column::observations(n, &wells, &picks, &ivs);
    let col = Column::fit_calibrated(
        &method,
        &obs,
        |_| true,
        bedrock::CV_BLOCK_M,
        bedrock::CV_FOLDS,
        bedrock::CV_SEED,
    );
    let cv = column::cross_validate(
        &method,
        &obs,
        bedrock::CV_BLOCK_M,
        bedrock::CV_FOLDS,
        bedrock::CV_SEED,
    );
    let unit_cv: Vec<UnitCv> = (0..n)
        .map(|u| UnitCv {
            unit: meta.column[u].id.clone(),
            n: cv[u].n,
            rmse_m: (cv[u].n > 0).then_some(cv[u].rmse),
            cover_95: cv[u].cover_95,
        })
        .collect();
    let cvt = |u: usize| (cv[u].mae, cv[u].rmse, cv[u].cover_95.unwrap_or(f64::NAN));
    let r = obs.reference;
    let files = bk.bake("column_ref", |p| col.ref_surface.predict(p))?;
    meta.surfaces.push(info(
        "column_ref",
        &format!(
            "elevation of the top of the {} (m), the column's reference surface",
            meta.column[r].name
        ),
        files,
        &method,
        variogram(col.ref_surface.model()),
        obs.ref_obs.len(),
        cvt(r),
    ));
    for u in 0..n.saturating_sub(1) {
        if obs.thickness[u].is_empty() {
            continue;
        }
        let id = format!("thickness:{}", meta.column[u].id);
        let files = bk.bake(&id.replace(':', "_"), |p| {
            let t = col.thickness_at(u, p);
            Pred {
                mean: t.mean,
                var: t.var,
            }
        })?;
        meta.surfaces.push(info(
            &id,
            &format!(
                "thickness of the {} (m; 0 where absent){}",
                meta.column[u].name,
                if obs.thickness_eroded[u] {
                    ", partly from eroded (minimum) thicknesses"
                } else {
                    ""
                }
            ),
            files,
            &method,
            String::new(),
            obs.thickness[u].len(),
            cvt(u),
        ));
    }
    meta.column_model = Some(ColumnInfo {
        reference: meta.column[r].id.clone(),
        var_scale: col.var_scale.clone(),
        unit_cv,
    });
    // Sand and gravel in the drift: fit the structure and the calibration
    // here; the app rebuilds the model from the logs with these parameters.
    let samples = engine::texture::samples(&wells, &ivs);
    meta.texture_model = None;
    if samples.len() >= 1000
        && let Some(st) = engine::texture::structure(&samples, bedrock::CV_SEED)
    {
        use engine::texture::{TexMethod, TextureModel};
        let m = TextureModel::fit_calibrated(
            TexMethod::Kriging,
            &samples,
            st,
            bedrock::CV_BLOCK_M,
            bedrock::CV_SEED,
        );
        let cv = engine::texture::cross_validate(
            &samples,
            TexMethod::Kriging,
            true,
            bedrock::CV_BLOCK_M,
            bedrock::CV_FOLDS,
            bedrock::CV_SEED,
        );
        let h = st.horizontal;
        meta.texture_model = Some(TextureInfo {
            ratio: st.ratio,
            vertical_range_m: st.vertical.range,
            family: format!("{:?}", h.family),
            nugget: h.nugget,
            psill: h.psill,
            range_m: h.range,
            shrink: m.shrink,
            samples: samples.len(),
            cv_brier: cv.brier,
            cv_skill: cv.skill,
            cv_accuracy: cv.accuracy,
        });
        println!(
            "  sediment texture: {} samples, 1 m vertical = {:.0} m horizontal, calibration {:.2}; blocked CV Brier {:.3} (skill {:+.1}%)",
            samples.len(),
            st.ratio,
            m.shrink,
            cv.brier,
            cv.skill * 100.0
        );
    }
    meta.files.extend(bk.files);
    let json = serde_json::to_vec_pretty(&meta)?;
    // What we write must read back (the manifest and the app depend on it).
    serde_json::from_slice::<Meta>(&json).context("meta.json does not read back")?;
    util::write_atomic(&dir.join("meta.json"), &json)?;
    println!(
        "  column: reference {} ({} tops), {} thickness surfaces; {} surfaces, {:.1} MB, in {:.1} s",
        meta.column[r].id,
        obs.ref_obs.len(),
        meta.surfaces
            .iter()
            .filter(|s| s.id.starts_with("thickness:"))
            .count(),
        meta.surfaces.len(),
        bk.bytes as f64 / 1e6,
        t.elapsed().as_secs_f64()
    );
    build::write_root_manifest(data)
}
