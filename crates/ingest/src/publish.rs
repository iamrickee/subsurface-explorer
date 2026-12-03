//! `ingest publish <out>`: assemble the data for the web build, a static
//! directory the app fetches from (`trunk` copies it next to the page as
//! `data/`). Only what the app loads is copied. Each county's terrain is
//! split into an index (coarse levels inline) and chunk files the app fetches
//! as the view needs them. The manifest's package sizes are rewritten to what
//! opening a county downloads, and the size budget is printed.

use anyhow::{Context, Result};
use geo_core::package::{CountyStatus, Dem, Manifest, Meta};
use std::fs;
use std::path::Path;

/// Files of a county package the app downloads (must match the app's
/// `data::county_files`): everything but the reference grids and geology.
/// The terrain is handled separately (split, see [`INLINE_DEM_BYTES`]).
fn county_files(meta: &Meta) -> Vec<String> {
    let mut v: Vec<String> = ["meta.json", "wells.bin", "intervals.bin", "picks.bin"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for s in &meta.surfaces {
        v.push(format!("surfaces/{}", s.mean_file));
        v.push(format!("surfaces/{}", s.sd_file));
    }
    for f in &meta.files {
        if f.name.starts_with("basemap/") {
            v.push(f.name.clone());
        }
    }
    v
}

/// Terrain levels go in the index, coarsest first, while they fit in this;
/// finer levels become chunk files fetched on demand.
const INLINE_DEM_BYTES: usize = 4_000_000;

fn copy(src: &Path, dst: &Path) -> Result<u64> {
    if let Some(d) = dst.parent() {
        fs::create_dir_all(d)?;
    }
    fs::copy(src, dst).with_context(|| format!("copying {}", src.display()))
}

fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1e6)
}

pub fn publish(data: &Path, out: &Path) -> Result<()> {
    let src = data.join("processed");
    // Start clean so removed files don't linger on the host.
    if out.exists() {
        fs::remove_dir_all(out).with_context(|| format!("clearing {}", out.display()))?;
    }
    fs::create_dir_all(out)?;
    let mut state = 0;
    for f in ["state/meta.json", "state/dem.bin", "state/counties.bin"] {
        state += copy(&src.join(f), &out.join(f))?;
    }
    for f in ["state/basemap/lines.bin", "state/basemap/water.bin"] {
        if src.join(f).is_file() {
            state += copy(&src.join(f), &out.join(f))?;
        }
    }
    let mut manifest: Manifest = serde_json::from_slice(&fs::read(src.join("manifest.json"))?)?;
    let mut rows = Vec::new();
    for c in &mut manifest.counties {
        if c.status != CountyStatus::Ready {
            continue;
        }
        let dir = src.join(&c.slug);
        let meta: Meta = serde_json::from_slice(&fs::read(dir.join("meta.json"))?)?;
        let mut total = 0;
        for f in county_files(&meta) {
            total += copy(&dir.join(&f), &out.join(&c.slug).join(&f))?;
        }
        let dem = Dem::decode(&fs::read(dir.join("dem.bin"))?)
            .with_context(|| format!("{}/dem.bin", c.slug))?;
        let (index, chunks) = dem.split(INLINE_DEM_BYTES);
        let dem_dir = out.join(&c.slug).join("dem");
        fs::create_dir_all(&dem_dir)?;
        fs::write(dem_dir.join("index.bin"), &index)?;
        let mut chunk_bytes = 0;
        for (k, b) in &chunks {
            fs::write(out.join(&c.slug).join(k.file()), b)?;
            chunk_bytes += b.len() as u64;
        }
        let first = total + index.len() as u64;
        c.package_bytes = Some(first);
        rows.push((c.name.clone(), first, index.len() as u64, chunk_bytes));
    }
    let mjson = serde_json::to_vec_pretty(&manifest)?;
    // Size budget: what a visitor downloads before seeing the state map, and
    // per county (docs/WEB.md).
    const STATE_BUDGET: u64 = 8_000_000;
    const COUNTY_BUDGET: u64 = 25_000_000;
    fs::write(out.join("manifest.json"), &mjson)?;
    let state_total = state + mjson.len() as u64;

    let mut over = Vec::new();
    if state_total > STATE_BUDGET {
        over.push(format!(
            "state view {} > {}",
            mb(state_total),
            mb(STATE_BUDGET)
        ));
    }
    for (name, total, _, _) in &rows {
        if *total > COUNTY_BUDGET {
            over.push(format!("{name} {} > {}", mb(*total), mb(COUNTY_BUDGET)));
        }
    }
    println!("Web data in {}:", out.display());
    println!("| Download | On opening | Terrain detail, fetched as needed |");
    println!("|---|---|---|");
    println!(
        "| State view (manifest, 250 m terrain, county outlines) | {} | |",
        mb(state_total)
    );
    for (name, total, index, chunks) in &rows {
        println!(
            "| {name} County (coarse terrain {}, wells, logs, model surfaces {}) | {} | {} |",
            mb(*index),
            mb(total - index),
            mb(*total),
            mb(*chunks)
        );
    }
    if over.is_empty() {
        println!(
            "Within the size budget (state view {}, opening each county {}).",
            mb(STATE_BUDGET),
            mb(COUNTY_BUDGET)
        );
    } else {
        println!("OVER the size budget: {}", over.join("; "));
    }
    Ok(())
}
