//! `ingest`: download source data with provenance and build county packages.
//!
//! ```text
//! ingest fetch all                       # statewide sources + pilot counties
//! ingest fetch statewide [--only cwi,surficial-geology]
//! ingest fetch county "Otter Tail" [--quaternary-grids | --atlas-all]
//! ingest verify                          # re-hash everything in data/manifest.json
//! ingest convert Dakota                  # atlas FGDB -> GeoTIFF/GeoJSON (GDAL in Docker)
//! ingest mapping Dakota                  # draft data/mappings/Dakota.toml for review
//! ingest build [Dakota ...]              # data/processed/<County>/ + manifest.json
//! ingest prune Dakota [--statewide] [--dry-run]
//! ```

mod arcgis;
mod bake;
mod basemap;
mod build;
mod convert;
mod cwi;
mod d01;
mod geom;
mod manifest;
mod mapping;
mod net;
mod prune;
mod publish;
mod sources;
mod state;
mod tiff;
mod util;
mod zipr;

use anyhow::{Result, anyhow, bail};
use clap::{Parser, Subcommand};
use geo_core::county::County;
use sources::{CountyOpts, Ctx, Statewide};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "ingest", about = "Fetch and prepare Minnesota subsurface data")]
struct Cli {
    /// Data directory (holds raw/ and manifest.json).
    #[arg(long, default_value = "data", global = true)]
    data: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Download sources into data/raw and record them in data/manifest.json.
    /// Files already present are verified and kept unless --refresh is given.
    Fetch {
        #[command(subcommand)]
        what: Fetch,
        /// Re-download even if a file is already present.
        #[arg(long, global = true)]
        refresh: bool,
    },
    /// Re-hash every manifest entry and report anything missing or changed.
    Verify,
    /// Convert atlas geodatabases to GeoTIFF/GeoJSON with GDAL in Docker (one-time, validation data).
    Convert {
        #[arg(required = true)]
        names: Vec<String>,
        /// Also convert Quaternary_grids.gdb if it is on disk.
        #[arg(long)]
        quaternary_grids: bool,
        /// Re-convert files that already exist.
        #[arg(long)]
        force: bool,
    },
    /// Delete local files and drop their manifest entries (paths relative to the data dir).
    Forget {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Draft data/mappings/<County>.toml (CWI code -> model) from the codes in the county's wells.
    Mapping {
        name: String,
        /// Overwrite an existing mapping file (losing any review edits).
        #[arg(long)]
        force: bool,
    },
    /// Build the statewide base map and the processed county package(s) in
    /// data/processed/, and refresh its manifest.json.
    Build {
        /// County names; default: every county with a mapping in data/mappings.
        names: Vec<String>,
        /// Build only the statewide base map (no county packages).
        #[arg(long)]
        state: bool,
    },
    /// Fit the modelled surfaces to built packages and store them as grids
    /// (data/processed/<County>/surfaces). Needs only the package.
    Bake {
        /// County names; default: every county with a mapping in data/mappings.
        names: Vec<String>,
    },
    /// Rivers, lakes and roads into the state and county packages
    /// (needs `fetch statewide --only basemap`; works on pruned packages).
    Basemap {
        /// County names; default: every county with a mapping in data/mappings.
        names: Vec<String>,
    },
    /// Assemble the data for the web build: what the app downloads, copied to
    /// OUT (default web/data), with download sizes in its manifest.
    Publish {
        #[arg(long, default_value = "web/data")]
        out: PathBuf,
    },
    /// Delete raw and converted data that a verified package has made redundant
    /// (re-fetchable; manifest entries are dropped with the files).
    Prune {
        /// Counties whose clips, atlas files and conversions to delete.
        names: Vec<String>,
        /// Also delete the bulk statewide downloads (CWI tables, MGS vector layers).
        #[arg(long)]
        statewide: bool,
        /// Show what would be deleted without deleting it.
        #[arg(long)]
        dry_run: bool,
    },
}

/// Every county with a mapping file (`data/mappings/<Slug>.toml`), the
/// default set for build, bake and basemap; excluded counties are skipped.
fn mapped(data: &Path) -> Result<Vec<County>> {
    let mut cs = Vec::new();
    for e in std::fs::read_dir(data.join("mappings"))? {
        let p = e?.path();
        if p.extension().is_some_and(|x| x == "toml") {
            if mapping::Mapping::load(&p)?.exclude.is_some() {
                continue;
            }
            let stem = p.file_stem().unwrap().to_string_lossy();
            cs.push(County::from_name(&stem).ok_or_else(|| anyhow!("unknown county {stem:?}"))?);
        }
    }
    cs.sort_by_key(|c| c.slug());
    Ok(cs)
}

fn counties(names: &[String]) -> Result<Vec<County>> {
    names
        .iter()
        .map(|n| County::from_name(n).ok_or_else(|| anyhow!("unknown county {n:?}")))
        .collect()
}

#[derive(Subcommand)]
enum Fetch {
    /// Statewide sources, then the pilot counties.
    All {
        #[command(flatten)]
        opts: AtlasArgs,
    },
    /// Statewide sources (all of them, or a subset with --only).
    Statewide {
        #[arg(long, value_delimiter = ',', value_enum)]
        only: Vec<Statewide>,
    },
    /// Per-county clips (DEM, MGS rasters) and atlas GIS data.
    County {
        /// County names, e.g. Dakota "Otter Tail".
        #[arg(required = true)]
        names: Vec<String>,
        #[command(flatten)]
        opts: AtlasArgs,
    },
}

#[derive(clap::Args)]
struct AtlasArgs {
    /// Also extract Quaternary_grids.gdb (the atlas unit grids; ~3 GB for Otter Tail).
    #[arg(long)]
    quaternary_grids: bool,
    /// Extract every member of the atlas archives, including figures and map documents.
    #[arg(long)]
    atlas_all: bool,
    /// Skip the atlas archives (the package then uses statewide D-01 surficial geology).
    #[arg(long, conflicts_with_all = ["atlas_all", "quaternary_grids"])]
    no_atlas: bool,
}

impl From<&AtlasArgs> for CountyOpts {
    fn from(a: &AtlasArgs) -> Self {
        CountyOpts {
            atlas_all: a.atlas_all,
            quaternary_grids: a.quaternary_grids,
            no_atlas: a.no_atlas,
        }
    }
}

const ALL_STATEWIDE: [Statewide; 10] = [
    Statewide::Cwi,
    Statewide::CwiDocs,
    Statewide::Boundaries,
    Statewide::AtlasStatus,
    Statewide::AtlasIndex,
    Statewide::LidarIndex,
    Statewide::StateRasters,
    Statewide::BedrockGeology,
    Statewide::SurficialGeology,
    Statewide::Basemap,
];

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Verify => verify(&cli.data),
        Cmd::Forget { paths } => forget(&cli.data, &paths),
        Cmd::Mapping { name, force } => {
            build::draft_mapping(&cli.data, counties(&[name])?[0], force)
        }
        Cmd::Build { names, state } => {
            state::build(&cli.data)?;
            if state {
                return Ok(());
            }
            let cs = if names.is_empty() {
                mapped(&cli.data)?
            } else {
                counties(&names)?
            };
            for c in cs {
                build::build(&cli.data, c)?;
                bake::county(&cli.data, c)?;
            }
            Ok(())
        }
        Cmd::Bake { names } => {
            let cs = if names.is_empty() {
                mapped(&cli.data)?
            } else {
                counties(&names)?
            };
            for c in cs {
                bake::county(&cli.data, c)?;
            }
            Ok(())
        }
        Cmd::Basemap { names } => {
            basemap::state(&cli.data)?;
            let cs = if names.is_empty() {
                mapped(&cli.data)?
            } else {
                counties(&names)?
            };
            for c in cs {
                basemap::county(&cli.data, c)?;
            }
            build::write_root_manifest(&cli.data)
        }
        Cmd::Publish { out } => publish::publish(&cli.data, &out),
        Cmd::Prune {
            names,
            statewide,
            dry_run,
        } => {
            if names.is_empty() && !statewide {
                bail!("name counties to prune, and/or pass --statewide");
            }
            for c in counties(&names)? {
                prune::county(&cli.data, c, dry_run)?;
            }
            if statewide {
                prune::statewide(&cli.data, dry_run)?;
            }
            Ok(())
        }
        Cmd::Convert {
            names,
            quaternary_grids,
            force,
        } => {
            for n in &names {
                let c = County::from_name(n).ok_or_else(|| anyhow!("unknown county {n:?}"))?;
                convert::county(&cli.data, c, quaternary_grids, force)?;
            }
            Ok(())
        }
        Cmd::Fetch { what, refresh } => {
            let mut ctx = Ctx::new(&cli.data, refresh)?;
            let result = run_fetch(&mut ctx, &what);
            // Save provenance for whatever completed, even on failure.
            ctx.man.save()?;
            result?;
            println!("manifest: {} entries", ctx.man.entries().count());
            Ok(())
        }
    }
}

fn run_fetch(ctx: &mut Ctx, what: &Fetch) -> Result<()> {
    let (statewide, counties, opts): (Vec<Statewide>, Vec<County>, CountyOpts) = match what {
        Fetch::All { opts } => (
            ALL_STATEWIDE.to_vec(),
            sources::PILOTS
                .iter()
                .map(|n| County::from_name(n).unwrap())
                .collect(),
            opts.into(),
        ),
        Fetch::Statewide { only } => (
            if only.is_empty() {
                ALL_STATEWIDE.to_vec()
            } else {
                only.clone()
            },
            vec![],
            CountyOpts::default(),
        ),
        Fetch::County { names, opts } => {
            let cs = names
                .iter()
                .map(|n| County::from_name(n).ok_or_else(|| anyhow!("unknown county {n:?}")))
                .collect::<Result<Vec<_>>>()?;
            (vec![], cs, opts.into())
        }
    };
    for s in statewide {
        sources::statewide(ctx, s)?;
        ctx.man.save()?;
    }
    for c in counties {
        sources::county(ctx, c, opts)?;
        ctx.man.save()?;
    }
    Ok(())
}

fn verify(data: &Path) -> Result<()> {
    let man = manifest::Manifest::load(data)?;
    let (mut ok, mut bad) = (0u64, Vec::new());
    let mut members_ok = 0u64;
    for e in man.entries() {
        let path = data.join(&e.path);
        match util::sha256_file(&path) {
            Err(_) => {
                bad.push(format!("missing  {}", e.path));
                continue;
            }
            Ok((size, sha)) if sha != e.sha256 || (e.members.is_none() && size != e.size) => {
                bad.push(format!("changed  {}", e.path));
                continue;
            }
            Ok(_) => ok += 1,
        }
        if e.members.is_some() {
            // Listing TSV: check each extracted member against its archive CRC.
            let text = std::fs::read_to_string(&path)?;
            let mut lines = text.lines();
            let root = lines
                .next()
                .and_then(|l| l.strip_prefix("#root\t"))
                .map(|r| data.join("raw").join(r))
                .ok_or_else(|| anyhow!("{}: no #root line", e.path))?;
            for l in lines.skip(1) {
                let f: Vec<&str> = l.split('\t').collect();
                if f.len() < 7 || f[6] != "y" || f[0].ends_with('/') {
                    continue;
                }
                let size: u64 = f[3].parse()?;
                let crc = u32::from_str_radix(f[4], 16)?;
                let Some(p) = zipr::safe_join(&root, f[0]) else {
                    bad.push(format!("unsafe   {}", f[0]));
                    continue;
                };
                match util::crc32_file(&p) {
                    Ok(got) if got == (size, crc) => members_ok += 1,
                    Ok(_) => bad.push(format!("changed  {}", p.display())),
                    Err(_) => bad.push(format!("missing  {}", p.display())),
                }
            }
        }
    }
    println!("{ok} manifest entries verified, {members_ok} archive members CRC-checked");
    for b in &bad {
        println!("  {b}");
    }
    if !bad.is_empty() {
        bail!("{} problems", bad.len());
    }
    Ok(())
}

fn forget(data: &Path, paths: &[String]) -> Result<()> {
    let mut man = manifest::Manifest::load(data)?;
    for p in paths {
        let full = data.join(p);
        if man.get(&full).is_none() {
            bail!("{p} is not in the manifest");
        }
        if full.is_file() {
            let size = std::fs::metadata(&full)?.len();
            std::fs::remove_file(&full)?;
            println!("deleted {p} ({:.0} MB)", size as f64 / 1e6);
        }
        man.remove(&full);
    }
    man.save()?;
    println!("manifest: {} entries", man.entries().count());
    Ok(())
}
