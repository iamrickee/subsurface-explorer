//! `ingest basemap`: rivers, lakes and roads for the map, from the NHD and
//! TIGER downloads (`fetch statewide --only basemap`).
//!
//! Each package gets `basemap/lines.bin` (rivers, primary and secondary
//! roads as polylines) and `basemap/water.bin` (lakes and wide rivers as
//! triangulated polygons). The state package holds a coarse version
//! (simplified to 50–150 m, lakes over 1 km²) so it stays within its size
//! budget; each county package holds everything inside its extent at full
//! (10 m) detail. Like `bake`, this needs only the packages and the base-map
//! downloads, so it runs on pruned counties.

use crate::build::write_file;
use crate::geom::{self, GeologyBuilder, Polygon};
use crate::manifest::Manifest;
use crate::util;
use anyhow::{Context, Result};
use geo_core::Bbox;
use geo_core::county::County;
use geo_core::package::*;
use std::fs;
use std::path::{Path, PathBuf};

const CLASSES: [&str; 3] = ["river", "primary road", "secondary road"];

/// How much detail a package gets.
struct Detail {
    /// Douglas–Peucker tolerance per line class, metres.
    line_tol: [f64; 3],
    poly_tol: f64,
    min_lake_km2: f64,
    min_river_area_km2: f64,
    /// Rivers whose named segments add up to less than this are left out.
    min_river_km: f64,
    /// Keep islands (polygon holes).
    holes: bool,
}

const STATE: Detail = Detail {
    line_tol: [100.0, 100.0, 150.0],
    poly_tol: 100.0,
    min_lake_km2: 10.0,
    min_river_area_km2: 2.0,
    min_river_km: 40.0,
    holes: false,
};

const COUNTY: Detail = Detail {
    line_tol: [5.0, 5.0, 5.0],
    poly_tol: 5.0,
    min_lake_km2: 0.0,
    min_river_area_km2: 0.0,
    min_river_km: 0.0,
    holes: true,
};

fn pages(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| {
            format!(
                "{} missing; run `ingest fetch statewide --only basemap`",
                dir.display()
            )
        })?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "geojson"))
        .collect();
    v.sort();
    Ok(v)
}

fn prop_str(p: &serde_json::Map<String, serde_json::Value>, k: &str) -> String {
    p.get(k)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn prop_f64(p: &serde_json::Map<String, serde_json::Value>, k: &str) -> f64 {
    p.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0)
}

fn touches(ext: &Bbox, pts: &[[f64; 2]]) -> bool {
    let mut b = Bbox::empty();
    for p in pts {
        b.include(p[0], p[1]);
    }
    !(b.xmax < ext.xmin || b.xmin > ext.xmax || b.ymax < ext.ymin || b.ymin > ext.ymax)
}

struct Built {
    lines: Lines,
    water: Option<Geology>,
}

/// Is a point inside one of these rings (absolute coordinates)?
struct Inside {
    rings: Vec<(Bbox, Vec<[f64; 2]>)>,
}

impl Inside {
    /// Minnesota, from the state package's county polygons.
    fn minnesota(state_dir: &Path, origin: [f64; 2]) -> Result<Self> {
        let g = Geology::decode(&fs::read(state_dir.join("counties.bin"))?)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut rings = Vec::new();
        for p in 0..g.polygons() {
            let r = g.poly_ring[p] as usize;
            let ring: Vec<[f64; 2]> = (g.ring_start[r]..g.ring_start[r + 1])
                .map(|v| {
                    [
                        f64::from(g.x[v as usize]) + origin[0],
                        f64::from(g.y[v as usize]) + origin[1],
                    ]
                })
                .collect();
            let mut b = Bbox::empty();
            for q in &ring {
                b.include(q[0], q[1]);
            }
            rings.push((b, ring));
        }
        Ok(Self { rings })
    }

    fn any(&self, pts: &[[f64; 2]]) -> bool {
        pts.iter().any(|q| {
            self.rings.iter().any(|(b, r)| {
                q[0] >= b.xmin
                    && q[0] <= b.xmax
                    && q[1] >= b.ymin
                    && q[1] <= b.ymax
                    && crate::build::in_ring(r, q[0], q[1])
            })
        })
    }
}

fn build_one(
    raw: &Path,
    origin: [f64; 2],
    ext: &Bbox,
    d: &Detail,
    inside: Option<&Inside>,
) -> Result<Built> {
    let bm = raw.join("basemap");
    let mut lines = Lines {
        classes: CLASSES.iter().map(|s| s.to_string()).collect(),
        line_start: vec![0],
        ..Default::default()
    };
    // Total length of each named river (to keep only major ones at state scale).
    let mut river_km: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    if d.min_river_km > 0.0 {
        for page in pages(&bm.join("nhd_rivers"))? {
            for (props, l) in geom::read_lines(&page)? {
                let len: f64 = l
                    .windows(2)
                    .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
                    .sum();
                *river_km.entry(prop_str(&props, "gnis_name")).or_default() += len / 1000.0;
            }
        }
    }
    for (class, layer, name_field) in [
        (0u8, "nhd_rivers", "gnis_name"),
        (1, "tiger_primary_roads", "NAME"),
        (2, "tiger_secondary_roads", "NAME"),
    ] {
        for page in pages(&bm.join(layer))? {
            for (props, l) in geom::read_lines(&page)? {
                if l.len() < 2 || !touches(ext, &l) || inside.is_some_and(|m| !m.any(&l)) {
                    continue;
                }
                if class == 0
                    && d.min_river_km > 0.0
                    && river_km
                        .get(&prop_str(&props, name_field))
                        .copied()
                        .unwrap_or(0.0)
                        < d.min_river_km
                {
                    continue;
                }
                let s = geom::simplify_line(&l, d.line_tol[class as usize]);
                for p in &s {
                    lines.x.push((p[0] - origin[0]) as f32);
                    lines.y.push((p[1] - origin[1]) as f32);
                }
                lines.line_start.push(lines.x.len() as u32);
                lines.line_class.push(class);
                lines.name.push(&prop_str(&props, name_field));
            }
        }
    }
    let mut gb = GeologyBuilder::new(origin);
    let lake = gb.unit("lake", "Lake or reservoir", "");
    let river = gb.unit("river", "River (mapped as an area)", "");
    let mut n = 0;
    for (unit, layer, min) in [
        (lake, "nhd_lakes", d.min_lake_km2),
        (river, "nhd_river_areas", d.min_river_area_km2),
    ] {
        for page in pages(&bm.join(layer))? {
            for (props, poly) in geom::read_polygons(&page)? {
                let mut poly: Polygon = poly;
                if !d.holes {
                    poly.truncate(1);
                }
                if poly.is_empty()
                    || prop_f64(&props, "areasqkm") < min
                    || !touches(ext, &poly[0])
                    || inside.is_some_and(|m| !m.any(&poly[0]))
                {
                    continue;
                }
                if gb.polygon(unit, &poly, d.poly_tol)? {
                    n += 1;
                }
            }
        }
    }
    let water = if n > 0 { Some(gb.finish()?) } else { None };
    Ok(Built { lines, water })
}

fn sources(data: &Path) -> Result<Vec<SourceRef>> {
    let man = Manifest::load(data)?;
    Ok(man
        .entries()
        .filter(|e| e.path.starts_with("raw/basemap/"))
        .map(|e| SourceRef {
            path: e.path.clone(),
            url: e.url.clone(),
            downloaded: e.downloaded.clone(),
            sha256: e.sha256.clone(),
            license: e.license.clone(),
        })
        .collect())
}

const ATTRIBUTION: [&str; 2] = [
    "Rivers and lakes: U.S. Geological Survey, National Hydrography Dataset (via the Minnesota Pollution Control Agency).",
    "Roads: U.S. Census Bureau, TIGER/Line.",
];

/// Write the files into `dir/basemap/`; returns their FileInfos (named basemap/...).
fn write(dir: &Path, b: &Built) -> Result<Vec<FileInfo>> {
    let bdir = dir.join("basemap");
    let _ = fs::remove_dir_all(&bdir);
    fs::create_dir_all(&bdir)?;
    let mut files = vec![write_file(&bdir, "lines.bin", &b.lines.encode())?];
    if let Some(w) = &b.water {
        files.push(write_file(&bdir, "water.bin", &w.encode())?);
    }
    Ok(files
        .into_iter()
        .map(|f| FileInfo {
            name: format!("basemap/{}", f.name),
            ..f
        })
        .collect())
}

fn report(what: &str, b: &Built, files: &[FileInfo]) {
    let count = |c: u8| b.lines.line_class.iter().filter(|&&k| k == c).count();
    println!(
        "  {what}: {} river lines, {} primary and {} secondary road lines, {} water polygons; {:.1} MB",
        count(0),
        count(1),
        count(2),
        b.water.as_ref().map_or(0, |w| w.polygons()),
        files.iter().map(|f| f.size).sum::<u64>() as f64 / 1e6
    );
}

pub fn state(data: &Path) -> Result<()> {
    let dir = data.join("processed/state");
    let mut meta: StateMeta = serde_json::from_slice(&fs::read(dir.join("meta.json"))?)?;
    // Statewide, only what touches Minnesota (the terrain is clipped to it too).
    let mn = Inside::minnesota(&dir, [meta.origin[0], meta.origin[1]])?;
    let b = build_one(
        &data.join("raw"),
        [meta.origin[0], meta.origin[1]],
        &meta.extent,
        &STATE,
        Some(&mn),
    )?;
    let files = write(&dir, &b)?;
    report("state", &b, &files);
    meta.files.retain(|f| !f.name.starts_with("basemap/"));
    meta.files.extend(files);
    meta.sources.retain(|s| !s.path.starts_with("raw/basemap/"));
    meta.sources.extend(sources(data)?);
    for a in ATTRIBUTION {
        if !meta.attribution.iter().any(|x| x == a) {
            meta.attribution.push(a.into());
        }
    }
    let json = serde_json::to_vec_pretty(&meta)?;
    serde_json::from_slice::<StateMeta>(&json).context("state meta.json does not read back")?;
    util::write_atomic(&dir.join("meta.json"), &json)
}

pub fn county(data: &Path, c: County) -> Result<()> {
    let dir = data.join("processed").join(c.slug());
    let mut meta: Meta = serde_json::from_slice(
        &fs::read(dir.join("meta.json"))
            .with_context(|| format!("{c}: no package; run `ingest build`"))?,
    )?;
    let b = build_one(
        &data.join("raw"),
        [meta.origin[0], meta.origin[1]],
        &meta.extent,
        &COUNTY,
        None,
    )?;
    let files = write(&dir, &b)?;
    report(c.name(), &b, &files);
    meta.files.retain(|f| !f.name.starts_with("basemap/"));
    meta.files.extend(files);
    meta.sources.retain(|s| !s.path.starts_with("raw/basemap/"));
    meta.sources.extend(sources(data)?);
    for a in ATTRIBUTION {
        if !meta.attribution.iter().any(|x| x == a) {
            meta.attribution.push(a.into());
        }
    }
    let json = serde_json::to_vec_pretty(&meta)?;
    serde_json::from_slice::<Meta>(&json).context("meta.json does not read back")?;
    util::write_atomic(&dir.join("meta.json"), &json)
}
