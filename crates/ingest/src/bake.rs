//! `ingest bake`: fit the modelled surfaces to a built package and store
//! them as grids (`surfaces/*.bin`) with their uncertainty, so the app can
//! draw cross-sections by sampling grids instead of solving kriging systems.
//!
//! Works from the package alone (no raw data), so it runs on pruned counties.

use crate::build::{self, write_file};
use crate::util;
use anyhow::{Context, Result, ensure};
use engine::bedrock;
use engine::surface;
use geo_core::county::County;
use geo_core::grid::Grid;
use geo_core::package::*;
use std::fs;
use std::path::Path;

/// Grid spacing of the baked surfaces (spec §7: 50–100 m).
pub const CELL_M: f64 = 100.0;
/// Height precision of the stored grids (mean and sd).
const QUANTUM: f32 = 0.05;

pub fn county(data: &Path, c: County) -> Result<()> {
    let dir = data.join("processed").join(c.slug());
    let read = |name: &str| {
        fs::read(dir.join(name)).with_context(|| format!("{c}: {name} missing; run `ingest build`"))
    };
    let mut meta: Meta = serde_json::from_slice(&read("meta.json")?)?;
    let wells = Wells::decode(&read("wells.bin")?).map_err(|e| anyhow::anyhow!("{e}"))?;
    let picks = Picks::decode(&read("picks.bin")?).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("[{c}] baking surfaces");

    let (tops, _) = bedrock::observations(&wells, &picks);
    ensure!(tops.len() >= 20, "only {} clean bedrock tops", tops.len());
    let method = bedrock::default_method();
    let t = std::time::Instant::now();
    let s = bedrock::fit(&method, &tops);
    let model = s
        .fit
        .model()
        .map_or_else(|| "none".into(), |m| format!("{m:?}"));
    let cv = bedrock::cross_validate(&tops, &method, Some(bedrock::CV_BLOCK_M), bedrock::CV_SEED);

    let ext = meta.extent;
    let o = meta.origin;
    let (x0, y0) = (ext.xmin - o[0], ext.ymin - o[1]);
    let nx = (ext.width() / CELL_M).ceil() as usize;
    let ny = (ext.height() / CELL_M).ceil() as usize;
    let baked = surface::bake(x0, y0, CELL_M, nx, ny, |p| s.depth(p));
    let secs = t.elapsed().as_secs_f64();
    let grid = |v: &[f32]| Grid {
        x0,
        y0,
        cell: CELL_M,
        nx,
        ny,
        data: v.to_vec(),
    };
    let sdir = dir.join("surfaces");
    fs::create_dir_all(&sdir)?;
    let mean = write_file(
        &sdir,
        "bedrock_depth.bin",
        &Dem::from_grids(&[grid(&baked.mean)], QUANTUM).encode(),
    )?;
    let sd = write_file(
        &sdir,
        "bedrock_depth_sd.bin",
        &Dem::from_grids(&[grid(&baked.sd)], QUANTUM).encode(),
    )?;

    // Record the files (paths relative to the package) and the surface.
    for f in [&mean, &sd] {
        let name = format!("surfaces/{}", f.name);
        meta.files.retain(|x| x.name != name);
        meta.files.push(FileInfo {
            name,
            size: f.size,
            sha256: f.sha256.clone(),
        });
    }
    meta.surfaces.retain(|x| x.id != "bedrock");
    meta.surfaces.push(SurfaceInfo {
        id: "bedrock".into(),
        quantity: "depth of the bedrock surface below ground (m); sd is the predictive standard deviation for a new well".into(),
        mean_file: mean.name.clone(),
        sd_file: sd.name.clone(),
        cell: CELL_M,
        method: method.name(),
        variogram: model,
        wells: tops.len(),
        cv_block_m: bedrock::CV_BLOCK_M,
        cv_mae_m: cv.mae,
        cv_rmse_m: cv.rmse,
        cv_cover_95: cv.cover_95.unwrap_or(f64::NAN),
    });
    util::write_atomic(&dir.join("meta.json"), &serde_json::to_vec_pretty(&meta)?)?;
    println!(
        "  bedrock: {} wells, {nx}×{ny} cells at {CELL_M} m in {secs:.2} s; \
         blocked CV RMSE {:.2} m, 95% band covers {:.0}%; {:.1} MB",
        tops.len(),
        cv.rmse,
        cv.cover_95.unwrap_or(f64::NAN) * 100.0,
        (mean.size + sd.size) as f64 / 1e6
    );
    build::write_root_manifest(data)
}
