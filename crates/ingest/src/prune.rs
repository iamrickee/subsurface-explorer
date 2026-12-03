//! `ingest prune`: delete raw and converted data once it lives on in a
//! processed package. Everything deleted is re-fetchable: the manifest
//! entries are dropped with the files, so `ingest fetch` brings them back
//! (atlas archives via selective range reads) and `ingest verify` stays clean.

use crate::build;
use crate::manifest::Manifest;
use crate::mapping::Mapping;
use anyhow::{Result, bail};
use geo_core::county::County;
use std::fs;
use std::path::{Path, PathBuf};

fn size_of(p: &Path) -> u64 {
    if p.is_file() {
        return fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    }
    fs::read_dir(p)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| size_of(&e.path())).sum())
        .unwrap_or(0)
}

struct Target {
    path: PathBuf,
    /// Manifest prefix (relative to the data dir) to drop with it.
    prefix: String,
}

fn delete(data: &Path, targets: &[Target], dry_run: bool) -> Result<u64> {
    let mut man = Manifest::load(data)?;
    let mut total = 0;
    for t in targets {
        if !t.path.exists() {
            continue;
        }
        let n = size_of(&t.path);
        total += n;
        println!(
            "  {} {} ({:.0} MB)",
            if dry_run { "would delete" } else { "deleted" },
            t.prefix,
            n as f64 / 1e6
        );
        if !dry_run {
            if t.path.is_dir() {
                fs::remove_dir_all(&t.path)?;
            } else {
                fs::remove_file(&t.path)?;
            }
            man.remove_prefix(&t.prefix);
        }
    }
    if !dry_run {
        man.save()?;
    }
    Ok(total)
}

/// Delete a county's clips, atlas extraction and GDAL conversions, after
/// checking its package re-verifies and was built from a reviewed mapping.
pub fn county(data: &Path, c: County, dry_run: bool) -> Result<()> {
    let slug = c.slug();
    let t = |rel: String| Target {
        path: data.join(&rel),
        prefix: rel,
    };
    let map_path = data.join("mappings").join(format!("{slug}.toml"));
    if let Ok(m) = Mapping::load(&map_path)
        && let Some(why) = m.exclude
    {
        // Excluded: nothing to keep, including any package built before the decision.
        println!("[{c}] excluded ({why})");
        let targets = [
            t(format!("raw/dem/{slug}")),
            t(format!("raw/mgs_statewide/{slug}")),
            t(format!("raw/atlas/{slug}")),
            t(format!("derived/atlas/{slug}")),
            t(format!("processed/{slug}")),
        ];
        let n = delete(data, &targets, dry_run)?;
        println!(
            "  {:.0} MB {}",
            n as f64 / 1e6,
            if dry_run { "would be freed" } else { "freed" }
        );
        if !dry_run {
            build::write_root_manifest(data)?;
        }
        return Ok(());
    }
    let meta = build::verify_package(data, c)?;
    if !meta.mapping_reviewed {
        bail!(
            "{c}: the package was built from an unreviewed mapping; review data/mappings/{}.toml, \
             rebuild, then prune (raw data is needed to rebuild)",
            meta.slug
        );
    }
    println!(
        "[{c}] package verified ({} files, {} reference grids)",
        meta.files.len(),
        meta.references.len()
    );
    let targets = [
        t(format!("raw/dem/{slug}")),
        t(format!("raw/mgs_statewide/{slug}")),
        t(format!("raw/atlas/{slug}")),
        t(format!("derived/atlas/{slug}")),
    ];
    let n = delete(data, &targets, dry_run)?;
    println!(
        "  {:.0} MB {}",
        n as f64 / 1e6,
        if dry_run { "would be freed" } else { "freed" }
    );
    Ok(())
}

/// Delete the bulk statewide downloads (CWI tables, statewide MGS vector
/// layers). Keeps the small indexes, code lists and docs. Building another
/// county afterwards needs `ingest fetch statewide --only cwi` first.
pub fn statewide(data: &Path, dry_run: bool) -> Result<()> {
    println!("[statewide]");
    let t = |rel: &str| Target {
        path: data.join(rel),
        prefix: rel.to_string(),
    };
    let targets = [
        t("raw/cwi/cwidata_nps"),
        t("raw/cwi/cwidata_nps.zip"),
        t("raw/cwi/NPS_Data.gdb.zip"),
        t("raw/mgs_statewide/vector"),
    ];
    let n = delete(data, &targets, dry_run)?;
    println!(
        "  {:.0} MB {}",
        n as f64 / 1e6,
        if dry_run { "would be freed" } else { "freed" }
    );
    Ok(())
}
