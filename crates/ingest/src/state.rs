//! The statewide base map (`data/processed/state/`): a coarse terrain pyramid
//! and the 87 county polygons, which the app's state view draws before any
//! county package is loaded. Built by `ingest build` alongside the counties.

use crate::build::{self, load_tileset, mosaic, write_file};
use crate::geom::GeologyBuilder;
use crate::manifest::Manifest;
use crate::sources;
use crate::util;
use anyhow::{Result, ensure};
use geo_core::county::County;
use geo_core::grid::Grid;
use geo_core::package::*;
use std::collections::HashSet;
use std::path::Path;

/// County polygons are simplified to this tolerance (state view zoom levels).
const COUNTY_TOL_M: f64 = 30.0;
const DEM_QUANTUM: f32 = 0.25;
const PYRAMID_TOP: usize = 512;
/// A cell this far below the median of its 8 neighbours is a spike, not terrain.
/// At 250 m the deepest real step (river gorges) is well under this.
const SPIKE_M: f32 = 100.0;
/// Terrain kept beyond the state line, in cells.
const MASK_MARGIN: usize = 2;

pub fn build(data: &Path) -> Result<()> {
    println!("[state]");
    let raw = data.join("raw");
    let out = data.join("processed/state");
    std::fs::create_dir_all(&out)?;
    let ext = sources::STATE_BBOX;
    let origin_xy = [
        ((ext.xmin + ext.xmax) / 2.0 / 1000.0).round() * 1000.0,
        ((ext.ymin + ext.ymax) / 2.0 / 1000.0).round() * 1000.0,
    ];

    // Terrain: 2nd-generation lidar, gaps filled from the 1st generation.
    let dir = raw.join("dem/state");
    let ts = load_tileset(&dir, "dem_250m")?;
    let mut dem = mosaic(&dir, &ts, origin_xy, |v| v)?;
    let spikes2 = despike(&mut dem, SPIKE_M);
    let mut filled = 0usize;
    let mut source =
        String::from("MnTopo 2nd-generation lidar DEM via ImageServer, 250 m nearest-neighbour");
    if dir.join("dem1_250m.tiles.json").is_file() {
        let ts1 = load_tileset(&dir, "dem1_250m")?;
        ensure!(
            ts1.bbox == ts.bbox && ts1.cell == ts.cell,
            "dem1_250m tiles do not match dem_250m"
        );
        let mut g1 = mosaic(&dir, &ts1, origin_xy, |v| v)?;
        let spikes1 = despike(&mut g1, SPIKE_M);
        println!("  despiked: {spikes2} cells in 2nd generation, {spikes1} in 1st generation");
        let (mut raised, mut low2, mut low1) = (0usize, 0usize, 0usize);
        for (v, &w) in dem.data.iter_mut().zip(&g1.data) {
            if v.is_nan() && !w.is_nan() {
                *v = w;
                filled += 1;
            } else if !v.is_nan() && !w.is_nan() && (*v - w).abs() > SPIKE_M {
                if *v < w {
                    low2 += 1;
                } else {
                    low1 += 1;
                }
                raised += 1;
                *v = v.max(w);
            }
        }
        println!(
            "  generations disagree by > {SPIKE_M} m at {raised} cells (2nd lower: {low2}, 1st lower: {low1}); kept the higher"
        );
        source.push_str(&format!(
            "; {filled} NoData cells filled from the 1st-generation lidar DEM (2008–2012)"
        ));
    }
    let mut sample: Vec<f32> = dem.data.iter().copied().filter(|v| !v.is_nan()).collect();
    let mid = sample.len() / 2;
    let z0 = f64::from(*sample.select_nth_unstable_by(mid, f32::total_cmp).1).round();
    let origin = [origin_xy[0], origin_xy[1], z0];

    // Counties (several atlas-status rows can repeat one county's geometry).
    let rows = build::status_rows(&raw)?;
    let mut gb = GeologyBuilder::new(origin_xy);
    let mut seen = HashSet::new();
    let mut parts = 0;
    for c in County::all() {
        let unit = gb.unit(&c.slug(), c.name(), "");
        for (p, poly) in &rows {
            if County::from_name(&build::prop_str(p, "name")) != Some(c) {
                continue;
            }
            let key = (
                c.cwi_code(),
                poly[0].len(),
                poly[0][0][0].to_bits(),
                poly[0][0][1].to_bits(),
            );
            if seen.insert(key) && gb.polygon(unit, poly, COUNTY_TOL_M)? {
                parts += 1;
            }
        }
    }
    let counties = gb.finish()?;
    let missing: Vec<&str> = County::all()
        .filter(|c| {
            let u = counties
                .unit_code
                .iter()
                .position(|s| *s == c.slug())
                .unwrap() as u16;
            !counties.poly_unit.contains(&u)
        })
        .map(|c| c.name())
        .collect();
    ensure!(
        missing.is_empty(),
        "counties without a polygon: {missing:?}"
    );

    // Coverage of the DEM inside Minnesota (cell centres inside any county).
    let mask = inside_mask(&dem, &counties, origin_xy);
    let inside = mask.iter().filter(|&&m| m).count();
    let mut vals: Vec<f32> = dem
        .data
        .iter()
        .zip(&mask)
        .filter(|(v, m)| **m && !v.is_nan())
        .map(|(v, _)| *v)
        .collect();
    ensure!(!vals.is_empty(), "state DEM has no data inside Minnesota");
    let coverage = vals.len() as f64 / inside.max(1) as f64;
    // Colour-ramp range: Minnesota cells only, trimmed 0.1% each end (a few
    // shoreline cells carry Lake Superior bathymetry).
    vals.sort_by(f32::total_cmp);
    let (lo, hi) = (
        vals[vals.len() / 1000],
        vals[vals.len() - 1 - vals.len() / 1000],
    );

    // Drop terrain beyond Minnesota (scattered clips of neighbouring states),
    // keeping a small margin so the state edge has no gap under its outline.
    let keep = dilate(&mask, dem.nx, dem.ny, MASK_MARGIN);
    let mut masked = 0usize;
    for (v, k) in dem.data.iter_mut().zip(&keep) {
        if !k && !v.is_nan() {
            *v = f32::NAN;
            masked += 1;
        }
    }
    println!("  masked {masked} cells outside Minnesota (+{MASK_MARGIN} cells)");
    let mut levels = vec![dem];
    while levels.last().unwrap().nx.max(levels.last().unwrap().ny) > PYRAMID_TOP {
        let next = levels.last().unwrap().downsample2();
        levels.push(next);
    }
    let cells: Vec<f64> = levels.iter().map(|g| g.cell).collect();
    let files = vec![
        write_file(
            &out,
            "dem.bin",
            &Dem::from_grids(&levels, DEM_QUANTUM).encode(),
        )?,
        write_file(&out, "counties.bin", &counties.encode())?,
    ];

    let man = Manifest::load(data)?;
    let sources: Vec<SourceRef> = man
        .entries()
        .filter(|e| {
            e.path.starts_with("raw/dem/state/dem")
                || e.path.starts_with("raw/atlas/cga_status.geojson")
        })
        .map(|e| SourceRef {
            path: e.path.clone(),
            url: e.url.clone(),
            downloaded: e.downloaded.clone(),
            sha256: e.sha256.clone(),
            license: e.license.clone(),
        })
        .collect();
    let meta = StateMeta {
        format: FORMAT,
        crs: geo_core::EPSG_UTM15N,
        vertical: "NAVD88 metres".into(),
        origin,
        extent: ext,
        built: util::today(),
        builder: format!("ingest {}", env!("CARGO_PKG_VERSION")),
        dem: DemInfo {
            cells,
            tile: DEM_TILE,
            quantum: DEM_QUANTUM,
            source,
            coverage,
        },
        elevation_range: [lo, hi],
        files,
        sources,
        attribution: vec![
            "Minnesota IT Services / MnGeo, Statewide Seamless Lidar DEM (2nd generation, 2021–2024) and 1st-generation lidar DEM (2008–2012).".into(),
            "County boundaries and atlas status: Minnesota Geological Survey, County Geologic Atlas status map.".into(),
        ],
        notes: vec![format!(
            "County polygons simplified with Douglas–Peucker at {COUNTY_TOL_M} m."
        )],
    };
    util::write_atomic(&out.join("meta.json"), &serde_json::to_vec_pretty(&meta)?)?;
    let size: u64 = meta.files.iter().map(|f| f.size).sum();
    println!(
        "  DEM: {}x{} at {} m, {} levels, {filled} cells filled from 1st generation, {:.2}% of Minnesota covered, {lo:.0}–{hi:.0} m",
        levels[0].nx,
        levels[0].ny,
        levels[0].cell,
        levels.len(),
        coverage * 100.0
    );
    println!(
        "  counties: 87 ({parts} polygons, {} vertices)",
        counties.x.len()
    );
    println!("  package {:.1} MB", size as f64 / 1e6);
    Ok(())
}

/// Cells whose centre is inside a county.
fn inside_mask(g: &Grid, counties: &Geology, origin: [f64; 2]) -> Vec<bool> {
    let rings: Vec<Vec<[f64; 2]>> = (0..counties.polygons())
        .map(|p| {
            let r = counties.poly_ring[p] as usize;
            (counties.ring_start[r]..counties.ring_start[r + 1])
                .map(|v| {
                    [
                        f64::from(counties.x[v as usize]) + origin[0],
                        f64::from(counties.y[v as usize]) + origin[1],
                    ]
                })
                .collect()
        })
        .collect();
    let bbs: Vec<geo_core::Bbox> = rings
        .iter()
        .map(|r| {
            let mut b = geo_core::Bbox::empty();
            for p in r {
                b.include(p[0], p[1]);
            }
            b
        })
        .collect();
    let mut mask = vec![false; g.nx * g.ny];
    for j in 0..g.ny {
        let y = origin[1] + g.y0 + (j as f64 + 0.5) * g.cell;
        for i in 0..g.nx {
            let x = origin[0] + g.x0 + (i as f64 + 0.5) * g.cell;
            let hit = rings.iter().zip(&bbs).any(|(r, b)| {
                x >= b.xmin && x <= b.xmax && y >= b.ymin && y <= b.ymax && build::in_ring(r, x, y)
            });
            mask[j * g.nx + i] = hit;
        }
    }
    mask
}

/// Grow a mask by `r` cells (square neighbourhood).
fn dilate(m: &[bool], nx: usize, ny: usize, r: usize) -> Vec<bool> {
    let mut out = m.to_vec();
    for j in 0..ny {
        for i in 0..nx {
            if !m[j * nx + i] {
                continue;
            }
            for jj in j.saturating_sub(r)..(j + r + 1).min(ny) {
                for ii in i.saturating_sub(r)..(i + r + 1).min(nx) {
                    out[jj * nx + ii] = true;
                }
            }
        }
    }
    out
}

/// Replace isolated pits (a cell more than `drop` below the median of its
/// valid 8-neighbours) with that median. A 250 m nearest-neighbour sample
/// can land on a single bad lidar pixel; this removes those. Returns the
/// number of cells replaced.
fn despike(g: &mut Grid, drop: f32) -> usize {
    let src = g.data.clone();
    let mut n = 0;
    let mut nb = Vec::with_capacity(8);
    for j in 0..g.ny {
        for i in 0..g.nx {
            let v = src[j * g.nx + i];
            if v.is_nan() {
                continue;
            }
            nb.clear();
            for dj in -1i64..=1 {
                for di in -1i64..=1 {
                    let (ii, jj) = (i as i64 + di, j as i64 + dj);
                    if (di, dj) == (0, 0)
                        || ii < 0
                        || jj < 0
                        || ii >= g.nx as i64
                        || jj >= g.ny as i64
                    {
                        continue;
                    }
                    let w = src[jj as usize * g.nx + ii as usize];
                    if !w.is_nan() {
                        nb.push(w);
                    }
                }
            }
            if nb.len() < 3 {
                continue;
            }
            nb.sort_by(f32::total_cmp);
            let med = nb[nb.len() / 2];
            if med - v > drop {
                g.data[j * g.nx + i] = med;
                n += 1;
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn despike_removes_pits_but_keeps_valleys() {
        let mut g = Grid::new(0.0, 0.0, 250.0, 7, 7);
        for j in 0..7 {
            for i in 0..7 {
                // A 60 m deep, one-cell-wide valley along column 3.
                g.set(i, j, if i == 3 { 240.0 } else { 300.0 });
            }
        }
        g.set(5, 5, 20.0); // spike
        g.set(0, 0, f32::NAN);
        assert_eq!(despike(&mut g, SPIKE_M), 1);
        assert_eq!(g.get(5, 5), 300.0);
        assert_eq!(g.get(3, 2), 240.0);
        assert!(g.get(0, 0).is_nan());
    }
}
