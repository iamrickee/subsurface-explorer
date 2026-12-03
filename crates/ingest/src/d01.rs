//! Surficial geology from the statewide MGS D-01 layer, clipped to a
//! county's package extent. Counties added after the pilots use this rather
//! than their atlas's own surficial layer: one schema for every county, and
//! no need to download and convert ~50 differently laid-out atlases.
//!
//! The clip lives at `data/derived/d01/<Slug>.geojson`, with a small
//! `<Slug>.json` provenance record, so it outlives `prune --statewide`.

use crate::build::{county_shape, status_rows};
use crate::sources;
use crate::util;
use anyhow::{Context, Result, ensure};
use geo_core::Bbox;
use geo_core::county::County;
use geo_core::package::SourceRef;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// The mapping's `[surficial] layer` value that selects this source.
pub const LAYER: &str = "statewide/d01_surficial";
pub const UNIT_FIELD: &str = "MapUnit";
pub const DESC_FIELD: &str = "Description";
pub const LITH_FIELD: &str = "lithology";
const KEEP: [&str; 3] = [UNIT_FIELD, DESC_FIELD, LITH_FIELD];
const RAW_DIR: &str = "raw/mgs_statewide/vector/d01_surficial";

#[derive(Serialize, Deserialize)]
struct Record {
    clipped: String,
    source: String,
    features: usize,
    sha256: String,
}

fn paths(data: &Path, c: County) -> (PathBuf, PathBuf) {
    let d = data.join("derived/d01");
    let s = c.slug();
    (d.join(format!("{s}.geojson")), d.join(format!("{s}.json")))
}

#[derive(Deserialize)]
struct Page {
    features: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct LayerJson {
    url: String,
    pages: Vec<String>,
}

fn bbox_of(v: &serde_json::Value, b: &mut Bbox) {
    if let Some(a) = v.as_array() {
        if a.len() >= 2 && a[0].is_number() {
            b.include(a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0));
        } else {
            a.iter().for_each(|x| bbox_of(x, b));
        }
    }
}

fn overlaps(a: &Bbox, b: &Bbox) -> bool {
    a.xmin <= b.xmax && b.xmin <= a.xmax && a.ymin <= b.ymax && b.ymin <= a.ymax
}

/// Clip D-01 for every county in `cs` that has no clip yet, in one pass over
/// the statewide pages. Keeps whole polygons that touch the package extent.
pub fn ensure_clips(data: &Path, cs: &[County]) -> Result<()> {
    let todo: Vec<County> = cs
        .iter()
        .copied()
        .filter(|&c| !paths(data, c).0.is_file())
        .collect();
    if todo.is_empty() {
        return Ok(());
    }
    let raw = data.join(RAW_DIR);
    let layer: LayerJson = serde_json::from_slice(
        &fs::read(raw.join("layer.json"))
            .context("run `ingest fetch statewide --only surficial-geology`")?,
    )?;
    let rows = status_rows(&data.join("raw"))?;
    let extents: Vec<Bbox> = todo
        .iter()
        .map(|&c| county_shape(&rows, c).map(|s| s.extent))
        .collect::<Result<_>>()?;
    let mut kept: Vec<Vec<serde_json::Value>> = vec![Vec::new(); todo.len()];
    println!(
        "D-01: clipping {} counties from {} pages",
        todo.len(),
        layer.pages.len()
    );
    for name in &layer.pages {
        let page: Page = serde_json::from_slice(&fs::read(raw.join(name))?)
            .with_context(|| format!("parsing {RAW_DIR}/{name}"))?;
        for f in page.features {
            let Some(geom) = f.get("geometry").filter(|g| !g.is_null()) else {
                continue;
            };
            let mut b = Bbox::empty();
            bbox_of(&geom["coordinates"], &mut b);
            if b.is_empty() {
                continue;
            }
            for (k, ext) in extents.iter().enumerate() {
                if overlaps(&b, ext) {
                    let mut props = serde_json::Map::new();
                    for key in KEEP {
                        props.insert(key.into(), f["properties"][key].clone());
                    }
                    kept[k].push(serde_json::json!({
                        "type": "Feature",
                        "properties": props,
                        "geometry": geom,
                    }));
                }
            }
        }
    }
    for (c, feats) in todo.into_iter().zip(kept) {
        ensure!(!feats.is_empty(), "{c}: no D-01 polygons in its extent");
        let (gj, rec) = paths(data, c);
        let n = feats.len();
        let bytes = serde_json::to_vec(&serde_json::json!({
            "type": "FeatureCollection",
            "features": feats,
        }))?;
        fs::create_dir_all(gj.parent().unwrap())?;
        util::write_atomic(&gj, &bytes)?;
        let r = Record {
            clipped: util::today(),
            source: layer.url.clone(),
            features: n,
            sha256: util::sha256_bytes(&bytes),
        };
        util::write_atomic(&rec, &serde_json::to_vec_pretty(&r)?)?;
        println!("  {c}: {n} polygons ({:.1} MB)", bytes.len() as f64 / 1e6);
    }
    Ok(())
}

/// A county's D-01 clip, checked against its record, with provenance.
pub fn source(data: &Path, c: County) -> Result<(PathBuf, SourceRef)> {
    ensure_clips(data, &[c])?;
    let (gj, rec) = paths(data, c);
    let r: Record = serde_json::from_slice(&fs::read(&rec)?)
        .with_context(|| format!("parsing {}", rec.display()))?;
    let (_, sha) = util::sha256_file(&gj)?;
    ensure!(
        sha == r.sha256,
        "{} changed since it was clipped; delete it to re-clip",
        gj.display()
    );
    Ok((
        gj.clone(),
        SourceRef {
            path: util::rel(data, &gj),
            url: format!(
                "ingest: polygons of {} touching the package extent",
                r.source
            ),
            downloaded: r.clipped,
            sha256: r.sha256,
            license: sources::MGS_LIC.to_string(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_keeps_polygons_touching_the_extent() {
        let ext = Bbox::new(100.0, 100.0, 200.0, 200.0);
        let poly = |x0: f64| {
            let mut b = Bbox::empty();
            // A MultiPolygon-shaped coordinate array: nesting must not matter.
            bbox_of(
                &serde_json::json!([[[[x0, 150.0], [x0 + 20.0, 150.0], [x0 + 20.0, 170.0]]]]),
                &mut b,
            );
            b
        };
        assert!(overlaps(&poly(150.0), &ext)); // inside
        assert!(overlaps(&poly(190.0), &ext)); // straddles the edge
        assert!(!overlaps(&poly(210.0), &ext)); // outside
    }
}
