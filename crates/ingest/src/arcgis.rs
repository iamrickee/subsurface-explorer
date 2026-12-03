//! ArcGIS REST services: paged FeatureServer queries and tiled ImageServer clips.
//!
//! Lessons baked in (docs/DATA_NOTES.md §1, §4):
//! - Feature paging advances by the number of features actually returned and
//!   stops only on an empty page; the total is checked against `returnCountOnly`.
//!   (Servers cap page size below what we ask for, so "short page = last page"
//!   silently truncates.)
//! - Image exports use nearest-neighbour (bilinear smears NoData into edge
//!   cells), and tiles of at most 1800 px per side (bigger requests fail with 500).

use crate::manifest::Manifest;
use crate::net::Http;
use crate::{tiff, util};
use anyhow::{Context, Result, anyhow, bail, ensure};
use geo_core::{Bbox, EPSG_UTM15N};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- features

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct LayerRecord {
    url: String,
    count: u64,
    pages: Vec<String>,
}

const PAGE: u64 = 2000;

fn feature_count(v: &serde_json::Value) -> Result<u64> {
    Ok(v.get("features")
        .and_then(|f| f.as_array())
        .ok_or_else(|| anyhow!("no features array"))?
        .len() as u64)
}

fn page_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with('p') && n.ends_with(".geojson")
            })
            .collect(),
        Err(_) => vec![],
    };
    v.sort();
    Ok(v)
}

/// Download every feature of `layer_url` (…/FeatureServer/N) as GeoJSON pages in
/// EPSG:26915 under `dir`, and record each page in the manifest.
/// Which features to fetch from a layer, and how.
#[derive(Clone, Debug)]
pub struct Query {
    /// SQL where clause (unencoded).
    pub where_: String,
    /// Only features intersecting this box (EPSG:26915).
    pub envelope: Option<Bbox>,
    /// Server-side simplification tolerance, metres.
    pub max_offset: Option<f64>,
    pub out_fields: String,
}

impl Query {
    pub fn all() -> Self {
        Self {
            where_: "1=1".into(),
            envelope: None,
            max_offset: None,
            out_fields: "*".into(),
        }
    }

    /// The filter part of a query string (where + geometry), URL-encoded.
    fn filter(&self) -> String {
        let mut s = format!("where={}", encode(&self.where_));
        if let Some(b) = self.envelope {
            s.push_str(&format!(
                "&geometry={},{},{},{}&geometryType=esriGeometryEnvelope&inSR={EPSG_UTM15N}&spatialRel=esriSpatialRelIntersects",
                b.xmin, b.ymin, b.xmax, b.ymax
            ));
        }
        s
    }
}

/// Percent-encode a query value.
fn encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                o.push(b as char)
            }
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

pub fn fetch_layer(
    http: &Http,
    man: &mut Manifest,
    layer_url: &str,
    dir: &Path,
    refresh: bool,
    license: &str,
    note: &str,
) -> Result<u64> {
    fetch_layer_query(
        http,
        man,
        layer_url,
        &Query::all(),
        dir,
        refresh,
        license,
        note,
    )
}

/// Page a layer's matching features into `dir` as GeoJSON in EPSG:26915.
#[allow(clippy::too_many_arguments)]
pub fn fetch_layer_query(
    http: &Http,
    man: &mut Manifest,
    layer_url: &str,
    q: &Query,
    dir: &Path,
    refresh: bool,
    license: &str,
    note: &str,
) -> Result<u64> {
    // The record's url names the query too, so changing a filter refetches.
    let key = if q.where_ == "1=1"
        && q.envelope.is_none()
        && q.max_offset.is_none()
        && q.out_fields == "*"
    {
        layer_url.to_string()
    } else {
        format!(
            "{layer_url}?{}&maxAllowableOffset={:?}&outFields={}",
            q.filter(),
            q.max_offset,
            q.out_fields
        )
    };
    let count = http
        .get_json(&format!(
            "{layer_url}/query?{}&returnCountOnly=true&f=json",
            q.filter()
        ))?
        .get("count")
        .and_then(|c| c.as_u64())
        .ok_or_else(|| anyhow!("no count from {layer_url}"))?;
    let record_path = dir.join("layer.json");
    let mut have: Option<LayerRecord> = fs::read(&record_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());

    // Adopt pages from an earlier download if they add up to the server's count.
    if have.is_none() && !refresh {
        let pages = page_files(dir)?;
        if !pages.is_empty() {
            let mut n = 0;
            for p in &pages {
                n += feature_count(&serde_json::from_slice(&fs::read(p)?)?)?;
            }
            if n == count {
                have = Some(LayerRecord {
                    url: key.clone(),
                    count,
                    pages: pages
                        .iter()
                        .map(|p| p.file_name().unwrap().to_string_lossy().into())
                        .collect(),
                });
            } else {
                eprintln!("    existing pages hold {n} of {count} features; re-downloading");
            }
        }
    }
    if let Some(h) = &have
        && !refresh
        && h.count == count
        && h.url == key
        && h.pages.iter().all(|p| dir.join(p).is_file())
    {
        for p in &h.pages {
            if man.get(&dir.join(p)).is_none() {
                man.record(&dir.join(p), layer_url, license, note)?;
            }
        }
        util::write_atomic(&record_path, &serde_json::to_vec_pretty(h)?)?;
        println!("    {count} features (up to date)");
        return Ok(count);
    }

    // Fresh download: clear our old pages first.
    for p in page_files(dir)? {
        fs::remove_file(&p)?;
    }
    man.remove_prefix(&format!("{}/p", util::rel(man.base(), dir)));
    let info = http.get_json(&format!("{layer_url}?f=json"))?;
    let oid = info
        .get("objectIdField")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            info.get("fields")?.as_array()?.iter().find_map(|f| {
                (f.get("type")?.as_str()? == "esriFieldTypeOID")
                    .then(|| f.get("name")?.as_str().map(str::to_string))?
            })
        })
        .unwrap_or_else(|| "OBJECTID".into());

    let mut offset = 0u64;
    let mut pages = Vec::new();
    loop {
        let mut url = format!(
            "{layer_url}/query?{}&outFields={}&outSR={EPSG_UTM15N}&f=geojson\
             &orderByFields={oid}&resultOffset={offset}&resultRecordCount={PAGE}",
            q.filter(),
            encode(&q.out_fields)
        );
        if let Some(m) = q.max_offset {
            url.push_str(&format!("&maxAllowableOffset={m}"));
        }
        let body = http.get_bytes(&url)?;
        let v: serde_json::Value =
            serde_json::from_slice(&body).with_context(|| format!("page at {offset}"))?;
        if let Some(e) = v.get("error") {
            bail!("service error at offset {offset}: {e}");
        }
        let n = feature_count(&v)?;
        if n == 0 {
            break;
        }
        let name = format!("p{offset:06}.geojson");
        let path = dir.join(&name);
        util::write_atomic(&path, &body)?;
        man.record(&path, layer_url, license, note)?;
        pages.push(name);
        offset += n;
        eprint!("\r    {offset}/{count} features");
    }
    eprintln!();
    ensure!(
        offset == count,
        "{layer_url}: paged {offset} features but the server reports {count}"
    );
    util::write_atomic(
        &record_path,
        &serde_json::to_vec_pretty(&LayerRecord {
            url: key,
            count,
            pages,
        })?,
    )?;
    Ok(count)
}

// ---------------------------------------------------------------- images

pub const TILE_PX: i64 = 1800;
pub const NODATA: f32 = -9999.0;

#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct TileSet {
    pub service: String,
    pub crs: u32,
    pub bbox: Bbox,
    pub cell: f64,
    pub nodata: f32,
    pub pixel_type: String,
    pub interpolation: String,
    /// Row 0 is the southernmost row of tiles.
    pub tiles: Vec<Tile>,
}

#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct Tile {
    pub file: String,
    pub row: u32,
    pub col: u32,
    pub bbox: Bbox,
    pub width: u32,
    pub height: u32,
}

/// Split `bbox` into ≤1800-px tiles named `<prefix>_r{row}c{col}.tif`.
pub fn plan_tiles(service: &str, prefix: &str, bbox: Bbox, cell: f64) -> Result<TileSet> {
    let (c, x0, y0, x1, y1) = (
        cell as i64,
        bbox.xmin as i64,
        bbox.ymin as i64,
        bbox.xmax as i64,
        bbox.ymax as i64,
    );
    ensure!(
        c > 0
            && c as f64 == cell
            && [x0, y0, x1, y1]
                .iter()
                .zip([bbox.xmin, bbox.ymin, bbox.xmax, bbox.ymax])
                .all(|(i, f)| *i as f64 == f),
        "bbox and cell must be whole metres"
    );
    ensure!(
        (x1 - x0) % c == 0 && (y1 - y0) % c == 0,
        "bbox not aligned to the {c} m cell"
    );
    let step = TILE_PX * c;
    let mut tiles = Vec::new();
    for (row, y) in (y0..y1).step_by(step as usize).enumerate() {
        for (col, x) in (x0..x1).step_by(step as usize).enumerate() {
            let (xe, ye) = ((x + step).min(x1), (y + step).min(y1));
            tiles.push(Tile {
                file: format!("{prefix}_r{row}c{col}.tif"),
                row: row as u32,
                col: col as u32,
                bbox: Bbox::new(x as f64, y as f64, xe as f64, ye as f64),
                width: ((xe - x) / c) as u32,
                height: ((ye - y) / c) as u32,
            });
        }
    }
    Ok(TileSet {
        service: service.into(),
        crs: EPSG_UTM15N,
        bbox,
        cell,
        nodata: NODATA,
        pixel_type: "F32".into(),
        interpolation: "RSP_NearestNeighbor".into(),
        tiles,
    })
}

fn tile_ok(bytes: &[u8], t: &Tile, cell: f64) -> Result<()> {
    ensure!(
        tiff::is_tiff(bytes),
        "not a TIFF: {}",
        String::from_utf8_lossy(&bytes[..bytes.len().min(200)])
    );
    let g = tiff::georef(bytes)?;
    let close = |a: f64, b: f64| (a - b).abs() < 1e-6 * cell.max(1.0);
    ensure!(
        g.width == t.width
            && g.height == t.height
            && close(g.x0, t.bbox.xmin)
            && close(g.y0, t.bbox.ymax)
            && close(g.sx, cell)
            && close(g.sy, cell),
        "georeferencing mismatch: got {g:?}, expected {}x{} at ({}, {}) cell {cell}",
        t.width,
        t.height,
        t.bbox.xmin,
        t.bbox.ymax
    );
    Ok(())
}

/// One raster product clipped to an extent.
pub struct Clip<'a> {
    pub service: &'a str,
    /// e.g. `data/raw/dem/Otter_Tail/dem_10m`; tiles become `<prefix>_r{row}c{col}.tif`.
    pub prefix: PathBuf,
    pub bbox: Bbox,
    pub cell: f64,
    pub license: &'a str,
    pub note: &'a str,
}

/// Fetch (or verify) a tiled clip.
pub fn fetch_clip(http: &Http, man: &mut Manifest, clip: &Clip, refresh: bool) -> Result<()> {
    let Clip {
        service,
        ref prefix,
        bbox,
        cell,
        license,
        note,
    } = *clip;
    let dir = prefix.parent().unwrap();
    let stem = prefix.file_name().unwrap().to_string_lossy().to_string();
    let plan = plan_tiles(service, &stem, bbox, cell)?;
    fs::create_dir_all(dir)?;

    // Remove tiles from a different tiling of the same product (e.g. an older bbox).
    let wanted: std::collections::HashSet<&str> =
        plan.tiles.iter().map(|t| t.file.as_str()).collect();
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        let n = p.file_name().unwrap().to_string_lossy().to_string();
        if n.starts_with(&format!("{stem}_r"))
            && n.ends_with(".tif")
            && !wanted.contains(n.as_str())
        {
            fs::remove_file(&p)?;
            man.remove_prefix(&util::rel(man.base(), &p));
        }
    }

    let (mut kept, mut fetched) = (0, 0);
    for t in &plan.tiles {
        let path = dir.join(&t.file);
        if !refresh
            && let Ok(b) = fs::read(&path)
            && tile_ok(&b, t, cell).is_ok()
        {
            if man.get(&path).is_none() {
                man.record(&path, &format!("{service}/exportImage"), license, note)?;
            }
            kept += 1;
            continue;
        }
        let b = &t.bbox;
        let url = format!(
            "{service}/exportImage?bbox={},{},{},{}&bboxSR={EPSG_UTM15N}&imageSR={EPSG_UTM15N}&size={},{}\
             &format=tiff&pixelType=F32&noData={NODATA}&interpolation=RSP_NearestNeighbor&f=image",
            b.xmin, b.ymin, b.xmax, b.ymax, t.width, t.height
        );
        let mut last = None;
        for attempt in 0..4 {
            if attempt > 0 {
                std::thread::sleep(util::backoff(attempt));
            }
            match http
                .get_bytes(&url)
                .and_then(|bytes| tile_ok(&bytes, t, cell).map(|_| bytes))
            {
                Ok(bytes) => {
                    util::write_atomic(&path, &bytes)?;
                    last = None;
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        if let Some(e) = last {
            return Err(e.context(format!("tile {}", t.file)));
        }
        man.record(&path, &format!("{service}/exportImage"), license, note)?;
        fetched += 1;
    }
    util::write_atomic(
        &dir.join(format!("{stem}.tiles.json")),
        &serde_json::to_vec_pretty(&plan)?,
    )?;
    println!(
        "    {stem}: {} tiles ({fetched} fetched, {kept} verified on disk)",
        plan.tiles.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_bbox_exactly() {
        // Statewide 250 m: 2208 x 2640 px -> 2 x 2 tiles.
        let p = plan_tiles(
            "svc",
            "dem_250m",
            Bbox::new(188_000.0, 4_814_000.0, 740_000.0, 5_474_000.0),
            250.0,
        )
        .unwrap();
        assert_eq!(p.tiles.len(), 4);
        let t = &p.tiles[0];
        assert_eq!(
            (t.file.as_str(), t.width, t.height),
            ("dem_250m_r0c0.tif", 1800, 1800)
        );
        assert_eq!(
            t.bbox,
            Bbox::new(188_000.0, 4_814_000.0, 638_000.0, 5_264_000.0)
        );
        let last = p.tiles.last().unwrap();
        assert_eq!(
            (last.row, last.col, last.width, last.height),
            (1, 1, 408, 840)
        );
        assert_eq!(last.bbox.xmax, 740_000.0);
        assert_eq!(last.bbox.ymax, 5_474_000.0);
        let px: u64 = p
            .tiles
            .iter()
            .map(|t| u64::from(t.width) * u64::from(t.height))
            .sum();
        assert_eq!(px, 2208 * 2640);
    }

    #[test]
    fn rejects_misaligned_bbox() {
        assert!(plan_tiles("s", "x", Bbox::new(0.0, 0.0, 95.0, 90.0), 30.0).is_err());
        assert!(plan_tiles("s", "x", Bbox::new(0.5, 0.0, 90.0, 90.0), 30.0).is_err());
    }
}
