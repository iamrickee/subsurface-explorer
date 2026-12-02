//! One-time conversion of atlas File Geodatabases to open formats, using GDAL
//! in a throwaway Docker container (`docker run --rm`; nothing else on the
//! Docker host is touched). Rasters become DEFLATE-compressed tiled GeoTIFF,
//! vector layers become GeoJSON in EPSG:26915. Results go to
//! `data/derived/atlas/<County>/<gdb>/` with a `conversion.json` provenance file.
//!
//! The app and pipeline never link GDAL; this only turns Esri formats into
//! files the pure-Rust code can read.

use crate::util;
use anyhow::{Context, Result, bail};
use geo_core::county::County;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Pinned GDAL image (OpenFileGDB raster read support needs GDAL ≥ 3.7).
pub const GDAL_IMAGE: &str = "ghcr.io/osgeo/gdal:ubuntu-small-3.13.2";

#[derive(Serialize)]
struct Output {
    path: String,
    source: String,
    layer: String,
    kind: &'static str,
    crs: &'static str,
    size: u64,
    sha256: String,
}

#[derive(Serialize)]
struct Record {
    gdal_image: String,
    converted: String,
    raster_options: Vec<&'static str>,
    vector_options: Vec<&'static str>,
    outputs: Vec<Output>,
}

const RASTER_OPTS: [&str; 8] = [
    "-of",
    "GTiff",
    "-co",
    "COMPRESS=DEFLATE",
    "-co",
    "TILED=YES",
    "-co",
    "BIGTIFF=IF_SAFER",
];
const VECTOR_OPTS: [&str; 8] = [
    "-f",
    "GeoJSON",
    "-t_srs",
    "EPSG:26915",
    "-lco",
    "RFC7946=NO",
    "-lco",
    "COORDINATE_PRECISION=3",
];

struct Docker {
    raw: PathBuf,
    out: PathBuf,
}

impl Docker {
    /// Run a GDAL command with data/raw mounted read-only at /raw and the
    /// output directory at /out. Returns stdout.
    fn run(&self, args: &[&str]) -> Result<String> {
        let o = Command::new("docker")
            .args(["run", "--rm", "-v"])
            .arg(format!("{}:/raw:ro", self.raw.display()))
            .arg("-v")
            .arg(format!("{}:/out", self.out.display()))
            .arg(GDAL_IMAGE)
            .args(args)
            .output()
            .context("could not run `docker` (is Docker Desktop running?)")?;
        if !o.status.success() {
            bail!(
                "{} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }
}

/// All `*.gdb` directories under `dir`.
fn find_gdbs(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gdb")) {
                out.push(p);
            } else {
                find_gdbs(&p, out)?;
            }
        }
    }
    Ok(())
}

/// Parse `gdalinfo` subdataset names into raster dataset names.
fn raster_names(gdalinfo: &str) -> Vec<String> {
    gdalinfo
        .lines()
        .filter_map(|l| l.trim().split_once("_NAME="))
        .filter_map(|(_, v)| v.rsplit_once("\":").map(|(_, n)| n.to_string()))
        .collect()
}

/// Parse `ogrinfo -q` output ("Layer: name (type)") into layer names,
/// skipping annotation layers (map labels, not data).
fn vector_names(ogrinfo: &str) -> Vec<String> {
    ogrinfo
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Layer: "))
        .map(|l| l.rsplit_once(" (").map_or(l, |(n, _)| n).trim().to_string())
        .filter(|n| !n.to_ascii_lowercase().contains("anno"))
        .collect()
}

pub fn county(data: &Path, c: County, quaternary_grids: bool, force: bool) -> Result<()> {
    let raw = std::path::absolute(data.join("raw"))?;
    let src_dir = raw.join("atlas").join(c.slug());
    let out_dir = std::path::absolute(data.join("derived/atlas").join(c.slug()))?;
    fs::create_dir_all(&out_dir)?;
    let docker = Docker {
        raw: raw.clone(),
        out: out_dir.clone(),
    };
    let mut gdbs = Vec::new();
    find_gdbs(&src_dir, &mut gdbs)
        .with_context(|| format!("no atlas data for {c}; run `ingest fetch county`"))?;
    gdbs.sort();
    println!("[{c}] {} geodatabases", gdbs.len());

    let mut outputs = Vec::new();
    for gdb in gdbs {
        let stem = gdb.file_stem().unwrap().to_string_lossy().to_string();
        if stem.eq_ignore_ascii_case("Quaternary_grids") && !quaternary_grids {
            println!("  {stem}: skipped (use --quaternary-grids)");
            continue;
        }
        let src = format!("/raw/{}", util::rel(&raw, &gdb));
        // gdalinfo fails on vector-only geodatabases and ogrinfo on raster-only
        // ones; either alone just means "none of that kind".
        let rasters = docker.run(&["gdalinfo", &src]).map(|s| raster_names(&s));
        let vectors = docker
            .run(&["ogrinfo", "-ro", "-q", &src])
            .map(|s| vector_names(&s));
        let (rasters, vectors) = match (rasters, vectors) {
            (Err(e), Err(_)) => return Err(e.context(format!("GDAL cannot read {src}"))),
            (r, v) => (r.unwrap_or_default(), v.unwrap_or_default()),
        };
        println!(
            "  {stem}: {} rasters, {} vector layers",
            rasters.len(),
            vectors.len()
        );
        fs::create_dir_all(out_dir.join(&stem))?;
        for (names, kind, ext) in [(&rasters, "raster", "tif"), (&vectors, "vector", "geojson")] {
            for name in names {
                let rel_out = format!("{stem}/{name}.{ext}");
                let host_out = out_dir.join(&rel_out);
                let crs_file = out_dir.join(format!("{rel_out}.local-crs"));
                if force || !host_out.is_file() {
                    let _ = fs::remove_file(&crs_file);
                    let part = format!("/out/{rel_out}.part");
                    let _ = fs::remove_file(out_dir.join(format!("{rel_out}.part")));
                    if kind == "raster" {
                        let sub = format!("OpenFileGDB:\"{src}\":{name}");
                        let mut a: Vec<&str> = vec!["gdal_translate", "-q"];
                        a.extend(RASTER_OPTS);
                        a.extend([sub.as_str(), part.as_str()]);
                        docker.run(&a)?;
                    } else {
                        let mut a: Vec<&str> = vec!["ogr2ogr"];
                        a.extend(VECTOR_OPTS);
                        a.extend([part.as_str(), src.as_str(), name.as_str()]);
                        if let Err(e) = docker.run(&a) {
                            // Cross-section layers are drawn in local (distance, elevation)
                            // coordinates with no CRS; copy those without reprojecting.
                            if !format!("{e:#}").contains("source layer has no") {
                                return Err(e);
                            }
                            a.retain(|s| *s != "-t_srs" && *s != "EPSG:26915");
                            let _ = fs::remove_file(out_dir.join(format!("{rel_out}.part")));
                            docker.run(&a)?;
                            fs::write(&crs_file, b"no CRS: local section coordinates\n")?;
                        }
                    }
                    fs::rename(out_dir.join(format!("{rel_out}.part")), &host_out)?;
                }
                let (size, sha256) = util::sha256_file(&host_out)?;
                outputs.push(Output {
                    path: rel_out,
                    source: util::rel(&raw, &gdb),
                    layer: name.clone(),
                    kind,
                    crs: if crs_file.is_file() {
                        "none (local section coordinates)"
                    } else {
                        "EPSG:26915"
                    },
                    size,
                    sha256,
                });
            }
        }
    }
    let rec = Record {
        gdal_image: GDAL_IMAGE.into(),
        converted: util::today(),
        raster_options: RASTER_OPTS.to_vec(),
        vector_options: VECTOR_OPTS.to_vec(),
        outputs,
    };
    util::write_atomic(
        &out_dir.join("conversion.json"),
        &serde_json::to_vec_pretty(&rec)?,
    )?;
    let total: u64 = rec.outputs.iter().map(|o| o.size).sum();
    println!(
        "  {} files ({} rasters), {:.0} MB -> {}",
        rec.outputs.len(),
        rec.outputs.iter().filter(|o| o.kind == "raster").count(),
        total as f64 / 1e6,
        out_dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gdal_listings() {
        let gi = "Driver: OpenFileGDB/ESRI FileGeodatabase (using OpenFileGDB)\n\
                  Subdatasets:\n  SUBDATASET_1_NAME=OpenFileGDB:\"/raw/a b.gdb\":Bedrock_topography_raster\n  \
                  SUBDATASET_1_DESC=Raster Bedrock_topography_raster\n  \
                  SUBDATASET_2_NAME=OpenFileGDB:\"/raw/a b.gdb\":Depth_to_bedrock_raster\n";
        assert_eq!(
            raster_names(gi),
            ["Bedrock_topography_raster", "Depth_to_bedrock_raster"]
        );
        let oi = "Layer: Field_sites (Point)\nLayer: Well_stratigraphy_CWI (None)\nLayer: Intro_Anno (Multi Polygon)\n\
                  Group County_basemap:\n  Layer: Roads (Measured Multi Line String)\n  Layer: DNRLakesAnno (Multi Polygon)\n";
        assert_eq!(
            vector_names(oi),
            ["Field_sites", "Well_stratigraphy_CWI", "Roads"]
        );
    }
}
