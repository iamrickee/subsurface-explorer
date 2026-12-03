//! `ingest publish <out>`: assemble the data for the web build, a static
//! directory the app fetches from (`trunk` copies it next to the page as
//! `data/`). Only what the app loads is copied; the manifest's package sizes
//! are rewritten to the download sizes; and the size budget is printed.

use anyhow::{Context, Result};
use geo_core::package::{CountyStatus, Manifest, Meta};
use std::fs;
use std::path::Path;

/// Files of a county package the app downloads (must match the app's
/// `data::county_files`): everything but the reference grids and geology.
fn county_files(meta: &Meta) -> Vec<String> {
    let mut v: Vec<String> = [
        "meta.json",
        "dem.bin",
        "wells.bin",
        "intervals.bin",
        "picks.bin",
    ]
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
        let mut dem = 0;
        for f in county_files(&meta) {
            let n = copy(&dir.join(&f), &out.join(&c.slug).join(&f))?;
            total += n;
            if f == "dem.bin" {
                dem = n;
            }
        }
        c.package_bytes = Some(total);
        rows.push((c.name.clone(), total, dem));
    }
    let mjson = serde_json::to_vec_pretty(&manifest)?;
    // Size budget: what a visitor downloads before seeing the state map, and
    // per county (docs/WEB.md).
    const STATE_BUDGET: u64 = 8_000_000;
    const COUNTY_BUDGET: u64 = 100_000_000;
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
    for (name, total, _) in &rows {
        if *total > COUNTY_BUDGET {
            over.push(format!("{name} {} > {}", mb(*total), mb(COUNTY_BUDGET)));
        }
    }
    println!("Web data in {}:", out.display());
    println!("| Download | Size |");
    println!("|---|---|");
    println!(
        "| State view (manifest, 250 m terrain, county outlines) | {} |",
        mb(state_total)
    );
    for (name, total, dem) in &rows {
        println!(
            "| {name} County package (terrain {}, wells, logs, model surfaces {}) | {} |",
            mb(*dem),
            mb(total - dem),
            mb(*total)
        );
    }
    if over.is_empty() {
        println!(
            "Within the size budget (state view {}, each county {}).",
            mb(STATE_BUDGET),
            mb(COUNTY_BUDGET)
        );
    } else {
        println!("OVER the size budget: {}", over.join("; "));
    }
    Ok(())
}
