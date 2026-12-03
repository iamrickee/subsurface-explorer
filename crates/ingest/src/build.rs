//! `ingest build <County>`: turn raw and converted data into the permanent
//! county package in `data/processed/<Slug>/` (format: geo_core::package),
//! and refresh `data/processed/manifest.json` for all 87 counties.
//!
//! Also `ingest mapping <County>`, which drafts the reviewable code mapping
//! the build depends on.

use crate::arcgis::TileSet;
use crate::cwi;
use crate::d01;
use crate::geom::{self, GeologyBuilder, Polygon};
use crate::manifest::Manifest;
use crate::mapping::{self, Assign, Mapping};
use crate::sources;
use crate::tiff;
use crate::util;
use anyhow::{Context, Result, bail, ensure};
use geo_core::Bbox;
use geo_core::county::County;
use geo_core::grid::Grid;
use geo_core::package::*;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

/// DEM height precision in the package (max error half this). Lidar vertical
/// accuracy is ~5-10 cm and 10 m nearest-neighbour samples carry ±0.3-0.5 m of
/// micro-relief, so finer steps only spend bits on noise (DATA_NOTES §10).
const DEM_QUANTUM: f32 = 0.05;
/// Stop adding pyramid levels once the whole grid fits in this many cells a side.
const PYRAMID_TOP: usize = 512;
/// Douglas–Peucker tolerance for geology polygons and the county outline.
const GEOLOGY_TOL_M: f64 = 2.0;
const OUTLINE_TOL_M: f64 = 5.0;
/// Reference grids are resampled to this cell size, aligned with the extent.
const REF_CELL: f64 = 30.0;
/// Intervals whose ends disagree by more than this are overlaps or gaps.
const LOG_SLOP_M: f32 = 0.3;
/// Our bedrock top vs CWI `depth2bdrk`.
const BEDROCK_CHECK_M: f32 = 0.5;

struct Paths {
    raw: PathBuf,
    derived: PathBuf,
    out: PathBuf,
    mapping: PathBuf,
}

impl Paths {
    fn new(data: &Path, c: County) -> Self {
        let slug = c.slug();
        Self {
            raw: data.join("raw"),
            derived: data.join("derived/atlas").join(&slug),
            out: data.join("processed").join(&slug),
            mapping: data.join("mappings").join(format!("{slug}.toml")),
        }
    }
}

// ---------------------------------------------------------------- county shape

pub(crate) struct CountyShape {
    outline: Polygon,
    bbox: Bbox,
    /// Package extent: bbox + buffer, snapped to 30 m (same rule as the fetch).
    pub(crate) extent: Bbox,
}

pub(crate) fn prop_str(p: &serde_json::Map<String, serde_json::Value>, k: &str) -> String {
    match p.get(k) {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Even-odd point-in-polygon test against one ring.
pub(crate) fn in_ring(r: &[[f64; 2]], x: f64, y: f64) -> bool {
    let mut inside = false;
    let n = r.len();
    for i in 0..n {
        let (a, b) = (r[i], r[(i + 1) % n]);
        if (a[1] > y) != (b[1] > y) && x < a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) {
            inside = !inside;
        }
    }
    inside
}

fn ring_area(r: &[[f64; 2]]) -> f64 {
    let n = r.len();
    (0..n)
        .map(|i| r[i][0] * r[(i + 1) % n][1] - r[(i + 1) % n][0] * r[i][1])
        .sum::<f64>()
        .abs()
        / 2.0
}

/// County polygons from the atlas status layer (EPSG:26915), with their attributes.
type StatusRows = Vec<(serde_json::Map<String, serde_json::Value>, Polygon)>;

pub(crate) fn status_rows(raw: &Path) -> Result<StatusRows> {
    geom::read_polygons(&raw.join("atlas/cga_status.geojson"))
        .context("run `ingest fetch statewide --only atlas-status`")
}

pub(crate) fn county_shape(rows: &StatusRows, c: County) -> Result<CountyShape> {
    let mut bbox = Bbox::empty();
    let mut best: Option<&Polygon> = None;
    for (p, poly) in rows {
        if County::from_name(&prop_str(p, "name")) != Some(c) {
            continue;
        }
        for v in &poly[0] {
            bbox.include(v[0], v[1]);
        }
        if best.is_none_or(|b| ring_area(&poly[0]) > ring_area(&b[0])) {
            best = Some(poly);
        }
    }
    let Some(outline) = best else {
        bail!("no polygon for {c} in the atlas status layer");
    };
    Ok(CountyShape {
        outline: outline.clone(),
        bbox,
        extent: bbox.buffer(sources::COUNTY_BUFFER_M).snap_out(30.0),
    })
}

// ---------------------------------------------------------------- rasters

/// Mosaic a fetched tile set into one south-up grid in package coordinates.
/// Values pass through `f` (e.g. feet to metres); NoData becomes NaN.
pub(crate) fn mosaic(
    dir: &Path,
    ts: &TileSet,
    origin: [f64; 2],
    f: impl Fn(f32) -> f32,
) -> Result<Grid> {
    let cell = ts.cell;
    let nx = (ts.bbox.width() / cell).round() as usize;
    let ny = (ts.bbox.height() / cell).round() as usize;
    let mut g = Grid::new(
        ts.bbox.xmin - origin[0],
        ts.bbox.ymin - origin[1],
        cell,
        nx,
        ny,
    );
    for t in &ts.tiles {
        let path = dir.join(&t.file);
        let r = tiff::read_f32(
            &fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
        )
        .with_context(|| format!("decoding {}", path.display()))?;
        let gr = r.georef;
        ensure!(
            (gr.x0 - t.bbox.xmin).abs() < 1e-3
                && (gr.y0 - t.bbox.ymax).abs() < 1e-3
                && (gr.sx - cell).abs() < 1e-9
                && (gr.sy - cell).abs() < 1e-9
                && gr.width == t.width
                && gr.height == t.height,
            "{} is not where its tile set says",
            path.display()
        );
        let i0 = ((t.bbox.xmin - ts.bbox.xmin) / cell).round() as usize;
        let top = ((t.bbox.ymax - ts.bbox.ymin) / cell).round() as usize;
        let (w, h) = (t.width as usize, t.height as usize);
        for row in 0..h {
            let j = top - 1 - row;
            for col in 0..w {
                let v = r.data[row * w + col];
                let v = if v.is_nan() || v <= ts.nodata + 0.5 {
                    f32::NAN
                } else {
                    f(v)
                };
                g.set(i0 + col, j, v);
            }
        }
    }
    Ok(g)
}

pub(crate) fn load_tileset(dir: &Path, prefix: &str) -> Result<TileSet> {
    let p = dir.join(format!("{prefix}.tiles.json"));
    serde_json::from_slice(
        &fs::read(&p)
            .with_context(|| format!("{} missing; run `ingest fetch county`", p.display()))?,
    )
    .with_context(|| format!("parsing {}", p.display()))
}

/// Resample a (possibly irregular-celled) raster onto `target` by bilinear
/// interpolation at cell centres, nearest-cell where neighbours are missing.
fn resample(r: &tiff::Raster, target: &mut Grid, origin: [f64; 2], f: impl Fn(f32) -> f32) {
    let g = r.georef;
    let (w, h) = (g.width as usize, g.height as usize);
    let at = |i: usize, j: usize| r.data[j * w + i];
    for tj in 0..target.ny {
        for ti in 0..target.nx {
            let x = origin[0] + target.x0 + (ti as f64 + 0.5) * target.cell;
            let y = origin[1] + target.y0 + (tj as f64 + 0.5) * target.cell;
            let u = (x - g.x0) / g.sx - 0.5;
            let v = (g.y0 - y) / g.sy - 0.5;
            let (fu, fv) = (u.floor(), v.floor());
            let nearest = || {
                let (ni, nj) = ((u + 0.5).floor(), (v + 0.5).floor());
                if ni >= 0.0 && nj >= 0.0 && (ni as usize) < w && (nj as usize) < h {
                    at(ni as usize, nj as usize)
                } else {
                    f32::NAN
                }
            };
            let val = if fu >= 0.0 && fv >= 0.0 && (fu as usize) + 1 < w && (fv as usize) + 1 < h {
                let (i, j) = (fu as usize, fv as usize);
                let q = [at(i, j), at(i + 1, j), at(i, j + 1), at(i + 1, j + 1)];
                if q.iter().any(|x| x.is_nan()) {
                    nearest()
                } else {
                    let (a, b) = ((u - fu) as f32, (v - fv) as f32);
                    let top = q[0] + (q[1] - q[0]) * a;
                    let bot = q[2] + (q[3] - q[2]) * a;
                    top + (bot - top) * b
                }
            } else {
                nearest()
            };
            target.set(ti, tj, if val.is_nan() { val } else { f(val) });
        }
    }
}

fn ft_to_m(v: f32) -> f32 {
    (f64::from(v) * cwi::FT) as f32
}

// ---------------------------------------------------------------- derived files

#[derive(serde::Deserialize)]
struct Conversion {
    gdal_image: String,
    converted: String,
    outputs: Vec<ConvOutput>,
}

#[derive(serde::Deserialize)]
struct ConvOutput {
    path: String,
    source: String,
    sha256: String,
}

struct Derived {
    dir: PathBuf,
    conv: Option<Conversion>,
}

impl Derived {
    fn load(dir: &Path) -> Result<Self> {
        let p = dir.join("conversion.json");
        let conv = if p.is_file() {
            Some(
                serde_json::from_slice(&fs::read(&p)?)
                    .with_context(|| format!("parsing {}", p.display()))?,
            )
        } else {
            None
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            conv,
        })
    }

    /// Path of a converted file, after checking it still matches its
    /// conversion record; also returns a provenance reference.
    fn file(&self, rel: &str) -> Result<Option<(PathBuf, SourceRef)>> {
        let path = self.dir.join(rel);
        if !path.is_file() {
            return Ok(None);
        }
        let Some(conv) = &self.conv else {
            bail!(
                "{} has no conversion.json; re-run `ingest convert`",
                self.dir.display()
            );
        };
        let Some(o) = conv.outputs.iter().find(|o| o.path == rel) else {
            bail!("{rel} is not in {}/conversion.json", self.dir.display());
        };
        let (_, sha) = util::sha256_file(&path)?;
        ensure!(
            sha == o.sha256,
            "{} changed since conversion; re-run `ingest convert --force`",
            path.display()
        );
        Ok(Some((
            path,
            SourceRef {
                path: format!(
                    "derived/atlas/{}/{rel}",
                    self.dir.file_name().unwrap().to_string_lossy()
                ),
                url: format!("ingest convert ({}) from raw/{}", conv.gdal_image, o.source),
                downloaded: conv.converted.clone(),
                sha256: o.sha256.clone(),
                license: sources::CGA_LIC.to_string(),
            },
        )))
    }
}

/// Atlas `Bedrock_surfaces` grid prefix → column unit id. `opsh` is the top of
/// the Prairie du Chien (Shakopee over Oneota); `opod` and `cp` are kept as
/// references without a unit (internal contact / unit not yet identified).
fn atlas_surface_unit(prefix: &str) -> &'static str {
    match prefix {
        "ogcm" => "ogal",
        "odcr" => "odcr",
        "opgw" => "opgw",
        "ostp" => "ostp",
        "opsh" => "opdc",
        "cjdn" => "cjdn",
        "cstl" => "cstl",
        "ctcg" => "ctcg",
        "cwoc" => "cwoc",
        "cecr" => "cecr",
        "cmts" => "cmts",
        _ => "",
    }
}

// ---------------------------------------------------------------- wells

struct WellRows {
    wells: Wells,
    intervals: Intervals,
    picks: Picks,
    unmapped: BTreeMap<String, usize>,
    qa: BTreeMap<String, usize>,
}

/// Classified interval (metres below collar).
#[derive(Clone, Copy)]
struct Iv {
    top: f32,
    bot: f32,
    a: Assign,
}

fn none_assign() -> Assign {
    Assign {
        material: Material::None,
        unit: NO_UNIT,
        unit_lower: NO_UNIT,
    }
}

fn bump(qa: &mut BTreeMap<String, usize>, k: &str) {
    *qa.entry(k.to_string()).or_default() += 1;
}

/// Unit-top picks for one well. See docs/DATA_NOTES.md §10 for the rules.
fn well_picks(
    ivs: &[Iv],
    collar: f32,
    well: u32,
    base_flags: u8,
    ncol: usize,
    picks: &mut Picks,
    qa: &mut BTreeMap<String, usize>,
) {
    let mut push = |unit: u8, kind: PickKind, depth: f32, flags: u8| {
        picks.well.push(well);
        picks.unit.push(unit);
        picks.kind.push(kind as u8);
        picks.depth.push(depth);
        picks.elev.push(collar - depth);
        picks.flags.push(base_flags | flags);
    };
    let gap_above = |k: usize| -> bool {
        if k == 0 {
            ivs[0].top > LOG_SLOP_M
        } else {
            ivs[k].top - ivs[k - 1].bot > LOG_SLOP_M || ivs[k - 1].a.material == Material::None
        }
    };

    let Some(first_rock) = ivs.iter().position(|v| v.a.material == Material::Bedrock) else {
        // Bedrock not reached: its top lies below the deepest known sediment.
        if let Some(d) = ivs
            .iter()
            .filter(|v| v.a.material.is_unconsolidated())
            .map(|v| v.bot)
            .reduce(f32::max)
        {
            push(BEDROCK_TOP, PickKind::Below, d, 0);
        }
        return;
    };
    let uncertain = if gap_above(first_rock) {
        pick_flag::CONTACT_UNCERTAIN
    } else {
        0
    };
    push(BEDROCK_TOP, PickKind::Top, ivs[first_rock].top, uncertain);
    if ivs[first_rock + 1..]
        .iter()
        .any(|v| v.a.material.is_unconsolidated())
    {
        bump(qa, "sediment_below_bedrock");
    }

    // Formation tops: each change of known unit going down.
    let mut prev_lower: Option<u8> = None;
    let mut prev_unknown = false;
    for (k, v) in ivs.iter().enumerate().skip(first_rock) {
        if v.a.material != Material::Bedrock || v.a.unit == NO_UNIT {
            prev_unknown = true;
            continue;
        }
        if prev_lower != Some(v.a.unit) {
            let mut f = 0;
            if prev_unknown || gap_above(k) {
                f |= pick_flag::CONTACT_UNCERTAIN;
            }
            if prev_lower.is_some_and(|p| v.a.unit < p) {
                f |= pick_flag::OUT_OF_ORDER;
            }
            push(v.a.unit, PickKind::Top, v.top, f);
        }
        prev_lower = Some(v.a.unit_lower);
        prev_unknown = false;
    }
    // The well ends in a known unit: the next unit's top is deeper than the bottom.
    let last = ivs.last().unwrap();
    if last.a.material == Material::Bedrock && last.a.unit != NO_UNIT {
        let next = usize::from(last.a.unit_lower) + 1;
        if next < ncol {
            push(next as u8, PickKind::Below, last.bot, 0);
        }
    }
}

fn wells_and_picks(
    cwi_dir: &Path,
    extent: &Bbox,
    county_code: u8,
    origin: [f64; 3],
    dem: &Grid,
    map: &Mapping,
) -> Result<WellRows> {
    let raw_wells = cwi::wells_in(cwi_dir, extent)?;
    let index: HashMap<u32, usize> = raw_wells
        .iter()
        .enumerate()
        .map(|(k, w)| (w.relateid, k))
        .collect();
    ensure!(index.len() == raw_wells.len(), "duplicate relateid in c5ix");
    let mut per_well: Vec<Vec<cwi::Interval>> = vec![Vec::new(); raw_wells.len()];
    for (k, iv) in cwi::intervals_for(cwi_dir, &index)? {
        per_well[k].push(iv);
    }

    let mut out = WellRows {
        wells: Wells::default(),
        intervals: Intervals::default(),
        picks: Picks::default(),
        unmapped: BTreeMap::new(),
        qa: BTreeMap::new(),
    };
    let (w, iv, qa) = (&mut out.wells, &mut out.intervals, &mut out.qa);
    let ncol = map.units.len();
    let m = |ft: f64| (ft * cwi::FT) as f32;

    for (k, rw) in raw_wells.iter().enumerate() {
        let lx = rw.x - origin[0];
        let ly = rw.y - origin[1];
        let dem_z = dem.sample_bilinear(lx, ly);
        let cwi_z = m(rw.elevation_ft);
        let mut flags = 0u16;
        if rw.county_c == county_code {
            flags |= well_flag::IN_COUNTY;
        }
        let collar = if dem_z.is_nan() {
            if !cwi_z.is_nan() {
                flags |= well_flag::COLLAR_FROM_CWI;
                if rw.county_c == county_code {
                    bump(qa, "in_county_collars_from_cwi");
                }
            }
            cwi_z
        } else {
            if !cwi_z.is_nan()
                && f64::from((dem_z - cwi_z).abs()) > cwi::elev_tolerance_m(&rw.elev_mc)
            {
                flags |= well_flag::ELEV_DISAGREE;
            }
            dem_z
        };
        if !cwi::location_good(&rw.gcm_code) {
            flags |= well_flag::LOC_POOR;
        }
        if cwi::geologist_strat(&rw.strat_mc) {
            flags |= well_flag::STRAT_GEOLOGIST;
        }
        let depth = m(rw.depth_ft);

        // Clean and classify the log.
        let mut logs = std::mem::take(&mut per_well[k]);
        logs.sort_by(|a, b| {
            a.top_ft
                .total_cmp(&b.top_ft)
                .then(a.bot_ft.total_cmp(&b.bot_ft))
        });
        let mut ivs: Vec<Iv> = Vec::with_capacity(logs.len());
        let first = iv.len() as u32;
        for l in &logs {
            if !(l.top_ft >= 0.0 && l.bot_ft > l.top_ft) {
                bump(qa, "intervals_dropped_invalid_depths");
                flags |= well_flag::LOG_IRREGULAR;
                continue;
            }
            let (top, bot) = (m(l.top_ft), m(l.bot_ft));
            if let Some(p) = ivs.last() {
                if top < p.bot - LOG_SLOP_M {
                    flags |= well_flag::LOG_IRREGULAR;
                    bump(qa, "intervals_overlapping");
                } else if top > p.bot + LOG_SLOP_M {
                    bump(qa, "log_gaps");
                }
            }
            if !depth.is_nan() && bot > depth + LOG_SLOP_M {
                flags |= well_flag::LOG_IRREGULAR;
                bump(qa, "intervals_below_total_depth");
            }
            let a = match map.codes.get(&l.strat) {
                Some(a) => *a,
                None => {
                    *out.unmapped.entry(l.strat.clone()).or_default() += 1;
                    none_assign()
                }
            };
            if a.material == Material::Bedrock {
                flags |= well_flag::REACHES_BEDROCK;
            }
            ivs.push(Iv { top, bot, a });
            iv.top.push(top);
            iv.bot.push(bot);
            iv.strat.push(&l.strat);
            iv.lith.push(&l.lith);
            iv.desc.push(&l.desc);
            iv.material.push(a.material as u8);
            iv.unit.push(a.unit);
            iv.unit_lower.push(a.unit_lower);
        }
        ensure!(
            ivs.len() <= usize::from(u16::MAX),
            "well {} has too many intervals",
            rw.relateid
        );

        // Picks need an elevation and an interpreted log.
        let interpreted = ivs.iter().any(|v| v.a.material != Material::None);
        if collar.is_nan() {
            bump(qa, "wells_without_collar_elevation");
        } else if interpreted {
            let mut pf = 0u8;
            if flags & well_flag::LOC_POOR != 0 {
                pf |= pick_flag::LOC_POOR;
            }
            if flags & (well_flag::ELEV_DISAGREE | well_flag::COLLAR_FROM_CWI) != 0 {
                pf |= pick_flag::ELEV_SUSPECT;
            }
            if flags & well_flag::STRAT_GEOLOGIST == 0 {
                pf |= pick_flag::DRILLER_ONLY;
            }
            let before = out.picks.len();
            well_picks(&ivs, collar, k as u32, pf, ncol, &mut out.picks, qa);
            // Cross-check our bedrock top with CWI's own depth-to-bedrock field.
            if let Some(p) = (before..out.picks.len()).find(|&p| {
                out.picks.unit[p] == BEDROCK_TOP && out.picks.kind[p] == PickKind::Top as u8
            }) {
                let d2b = m(rw.depth2bdrk_ft);
                if !d2b.is_nan() && (d2b - out.picks.depth[p]).abs() > BEDROCK_CHECK_M {
                    bump(qa, "bedrock_depth_mismatch_vs_cwi");
                }
            }
        }

        w.id.push(rw.relateid);
        w.x.push(lx as f32);
        w.y.push(ly as f32);
        w.collar.push(collar);
        w.cwi_elev.push(cwi_z);
        w.depth.push(depth);
        w.bedrock_depth.push(m(rw.depth2bdrk_ft));
        w.loc_method.push(&rw.gcm_code);
        w.elev_method.push(&rw.elev_mc);
        w.strat_method.push(&rw.strat_mc);
        w.use_code.push(&rw.use_c);
        w.flags.push(flags);
        w.first_interval.push(first);
        w.n_intervals.push(ivs.len() as u16);
    }
    Ok(out)
}

/// Strat code → interval count for the wells in the extent (for `ingest mapping`).
fn code_counts(cwi_dir: &Path, extent: &Bbox) -> Result<BTreeMap<String, usize>> {
    let wells = cwi::wells_in(cwi_dir, extent)?;
    let index: HashMap<u32, usize> = wells
        .iter()
        .enumerate()
        .map(|(k, w)| (w.relateid, k))
        .collect();
    let mut counts = BTreeMap::new();
    for (_, iv) in cwi::intervals_for(cwi_dir, &index)? {
        *counts.entry(iv.strat).or_default() += 1;
    }
    Ok(counts)
}

// ---------------------------------------------------------------- mapping draft

pub fn draft_mapping(data: &Path, c: County, force: bool) -> Result<()> {
    let p = Paths::new(data, c);
    ensure!(
        force || !p.mapping.exists(),
        "{} exists; edit it, or pass --force to overwrite",
        p.mapping.display()
    );
    let shape = county_shape(&status_rows(&p.raw)?, c)?;
    let counts = code_counts(&p.raw.join("cwi/cwidata_nps"), &shape.extent)?;
    let atlas_layer = "Surficial_geology/Surficial_geology_polygons";
    let atlas_path = p.derived.join(format!("{atlas_layer}.geojson"));
    let (layer, path) = if atlas_path.is_file() {
        (atlas_layer, atlas_path)
    } else {
        // No converted atlas layer: the statewide D-01 layer, clipped.
        (d01::LAYER, d01::source(data, c)?.0)
    };
    let polys = geom::read_polygons(&path)?;
    let props = &polys.first().context("no surficial polygons")?.0;
    let pick = |cands: &[&str]| {
        cands
            .iter()
            .find(|k| props.contains_key(**k))
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    let surf = mapping::Surficial {
        layer: layer.into(),
        unit_field: pick(&["unit", "map_label", "UNIT", "MAP_LABEL", d01::UNIT_FIELD]),
        desc_field: pick(&["Descriptn", "Description", "DESCRIPTN"]),
        lith_field: pick(&["Lithology", "LITHOLOGY", d01::LITH_FIELD]),
    };
    ensure!(
        !surf.unit_field.is_empty(),
        "no unit field in {}",
        path.display()
    );
    let text = mapping::draft(c.name(), &counts, &surf, 5, &util::today());
    Mapping::parse(&text).context("draft does not parse (bug)")?;
    fs::create_dir_all(p.mapping.parent().unwrap())?;
    util::write_atomic(&p.mapping, text.as_bytes())?;
    println!(
        "[{c}] {} codes in {} intervals -> {}",
        counts.len(),
        counts.values().sum::<usize>(),
        p.mapping.display()
    );
    println!("  review it, then set `reviewed = true`");
    Ok(())
}

// ---------------------------------------------------------------- build

pub(crate) fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> Result<FileInfo> {
    let path = dir.join(name);
    util::write_atomic(&path, bytes)?;
    Ok(FileInfo {
        name: name.to_string(),
        size: bytes.len() as u64,
        sha256: util::sha256_bytes(bytes),
    })
}

fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1e6)
}

pub fn build(data: &Path, c: County) -> Result<()> {
    let p = Paths::new(data, c);
    let slug = c.slug();
    let map = Mapping::load(&p.mapping)?;
    ensure!(
        County::from_name(&map.county) == Some(c),
        "{} is for {}, not {c}",
        p.mapping.display(),
        map.county
    );
    if let Some(why) = &map.exclude {
        bail!("{c} is excluded in {}: {why}", p.mapping.display());
    }
    println!("[{c}]");
    if !map.reviewed {
        println!("  note: {} is not marked reviewed", p.mapping.display());
    }
    let rows = status_rows(&p.raw)?;
    let shape = county_shape(&rows, c)?;
    let ext = shape.extent;
    let man = Manifest::load(data)?;
    let mut notes = Vec::new();

    // DEM
    let dem_dir = p.raw.join("dem").join(&slug);
    let ts = load_tileset(&dem_dir, "dem_10m")?;
    ensure!(
        ts.bbox == ext,
        "DEM tiles cover {:?}, package extent is {:?}; re-run `ingest fetch county`",
        ts.bbox,
        ext
    );
    let centre = [
        ((ext.xmin + ext.xmax) / 2.0 / 10.0).round() * 10.0,
        ((ext.ymin + ext.ymax) / 2.0 / 10.0).round() * 10.0,
    ];
    let mut dem = mosaic(&dem_dir, &ts, centre, |v| v)?;
    // Fill 2nd-generation gaps from the 1st-generation lidar DEM (same grid).
    let mut dem_source = String::from(
        "MnTopo 2nd-generation lidar DEM via ImageServer, 10 m nearest-neighbour; coarser levels are 2×2 means",
    );
    if dem_dir.join("dem1_10m.tiles.json").is_file() {
        let ts1 = load_tileset(&dem_dir, "dem1_10m")?;
        ensure!(
            ts1.bbox == ts.bbox && ts1.cell == ts.cell,
            "dem1_10m tiles do not match dem_10m"
        );
        let gen1 = mosaic(&dem_dir, &ts1, centre, |v| v)?;
        let mut filled = 0usize;
        let mut diffs = Vec::new();
        for (k, v) in dem.data.iter_mut().enumerate() {
            let g1 = gen1.data[k];
            if v.is_nan() {
                if !g1.is_nan() {
                    *v = g1;
                    filled += 1;
                }
            } else if !g1.is_nan() && k % 97 == 0 {
                diffs.push((*v - g1).abs());
            }
        }
        diffs.sort_by(f32::total_cmp);
        let med = diffs.get(diffs.len() / 2).copied().unwrap_or(f32::NAN);
        let p95 = diffs
            .get(diffs.len() * 95 / 100)
            .copied()
            .unwrap_or(f32::NAN);
        println!(
            "  DEM: {filled} cells ({:.2}%) filled from 1st-generation lidar; |gen2 - gen1| median {med:.2} m, p95 {p95:.2} m",
            filled as f64 / dem.data.len() as f64 * 100.0
        );
        if filled > 0 {
            dem_source.push_str(&format!(
                "; {filled} NoData cells filled from the 1st-generation lidar DEM (2008–2012), \
                 which differs from 2nd-generation by median {med:.2} m (p95 {p95:.2} m) where both exist"
            ));
        }
    }
    let dem = dem;
    let mut sample: Vec<f32> = dem
        .data
        .iter()
        .step_by(7)
        .copied()
        .filter(|v| !v.is_nan())
        .collect();
    ensure!(!sample.is_empty(), "DEM has no data");
    let mid = sample.len() / 2;
    let origin = [
        centre[0],
        centre[1],
        f64::from(*sample.select_nth_unstable_by(mid, f32::total_cmp).1).round(),
    ];
    let coverage = dem.valid_count() as f64 / dem.data.len() as f64;
    let mut levels = vec![dem];
    while levels.last().unwrap().nx.max(levels.last().unwrap().ny) > PYRAMID_TOP {
        let next = levels.last().unwrap().downsample2();
        levels.push(next);
    }
    let dem_pack = Dem::from_grids(&levels, DEM_QUANTUM);
    println!(
        "  DEM: {}x{} at 10 m, {:.2}% covered, {} levels",
        levels[0].nx,
        levels[0].ny,
        coverage * 100.0,
        levels.len()
    );
    // Coverage inside the county itself (the buffer can reach outside Minnesota's lidar).
    let probe = &levels[levels.len().min(3) - 1];
    let (mut inside, mut inside_valid) = (0usize, 0usize);
    for j in 0..probe.ny {
        for i in 0..probe.nx {
            let x = origin[0] + probe.x0 + (i as f64 + 0.5) * probe.cell;
            let y = origin[1] + probe.y0 + (j as f64 + 0.5) * probe.cell;
            if in_ring(&shape.outline[0], x, y) {
                inside += 1;
                inside_valid += usize::from(!probe.get(i, j).is_nan());
            }
        }
    }
    let county_coverage = inside_valid as f64 / inside.max(1) as f64;
    println!(
        "  DEM coverage inside the county: {:.2}%",
        county_coverage * 100.0
    );
    if coverage < 0.999 {
        notes.push(format!(
            "DEM covers {:.2}% of the extent and {:.2}% of the county (at {} m); wells on NoData cells use the CWI elevation.",
            coverage * 100.0,
            county_coverage * 100.0,
            probe.cell
        ));
    }

    // Wells, intervals, picks
    let cwi_dir = p.raw.join("cwi/cwidata_nps");
    let mut wr = wells_and_picks(&cwi_dir, &ext, c.cwi_code(), origin, &levels[0], &map)?;
    drop(levels);

    // Geology
    let derived = Derived::load(&p.derived)?;
    let (geo_path, geo_src) = if map.surficial.layer == d01::LAYER {
        d01::source(data, c)?
    } else {
        let layer_rel = format!("{}.geojson", map.surficial.layer);
        derived
            .file(&layer_rel)?
            .with_context(|| format!("{layer_rel} not converted; run `ingest convert {c}`"))?
    };
    let mut gb = GeologyBuilder::new([origin[0], origin[1]]);
    let s = &map.surficial;
    for (props, poly) in geom::read_polygons(&geo_path)? {
        let code = prop_str(&props, &s.unit_field);
        let u = gb.unit(
            &code,
            &prop_str(&props, &s.desc_field),
            &prop_str(&props, &s.lith_field),
        );
        gb.polygon(u, &poly, GEOLOGY_TOL_M)?;
    }
    gb.outline(&shape.outline, OUTLINE_TOL_M);
    let dropped = gb.dropped_rings;
    let geology = gb.finish()?;
    // Earcut can silently produce a partial triangulation when simplified
    // rings self-intersect; count polygons whose triangles miss >1% of the area.
    let bad_tri = (0..geology.polygons())
        .filter(|&k| {
            let (tri, area) = geom::coverage(&geology, k);
            (tri - area).abs() > 0.01 * area + 1.0
        })
        .count();
    if bad_tri > 0 {
        wr.qa
            .insert("geology_polygons_partly_triangulated".into(), bad_tri);
    }
    if dropped > 0 {
        notes.push(format!(
            "{dropped} geology rings collapsed under {GEOLOGY_TOL_M} m simplification and were dropped."
        ));
    }

    // Write the core files.
    fs::create_dir_all(&p.out)?;
    let files = vec![
        write_file(&p.out, "dem.bin", &dem_pack.encode())?,
        write_file(&p.out, "wells.bin", &wr.wells.encode())?,
        write_file(&p.out, "intervals.bin", &wr.intervals.encode())?,
        write_file(&p.out, "picks.bin", &wr.picks.encode())?,
        write_file(&p.out, "geology.bin", &geology.encode())?,
    ];

    // Reference grids (validation only), on a 30 m grid aligned with the extent.
    let ref_dir = p.out.join("reference");
    if ref_dir.exists() {
        fs::remove_dir_all(&ref_dir)?;
    }
    fs::create_dir_all(&ref_dir)?;
    let mut references = Vec::new();
    let mut sources_used: Vec<SourceRef> = vec![geo_src];
    let mut checked: Vec<(String, String, Grid)> = Vec::new();
    let mut add_ref =
        |name: &str, grid: Grid, quantity: &str, unit: &str, source: String| -> Result<()> {
            if grid.valid_count() == 0 {
                return Ok(());
            }
            let fi = write_file(
                &ref_dir,
                &format!("{name}.bin"),
                &Dem::from_grids(std::slice::from_ref(&grid), DEM_QUANTUM).encode(),
            )?;
            if quantity.contains("elevation") {
                checked.push((name.to_string(), unit.to_string(), grid));
            }
            references.push(Reference {
                file: fi.name,
                quantity: quantity.into(),
                unit: unit.into(),
                source,
                size: fi.size,
                sha256: fi.sha256,
            });
            Ok(())
        };
    let ref_grid = || {
        Grid::new(
            ext.xmin - origin[0],
            ext.ymin - origin[1],
            REF_CELL,
            (ext.width() / REF_CELL).round() as usize,
            (ext.height() / REF_CELL).round() as usize,
        )
    };
    let mgs_dir = p.raw.join("mgs_statewide").join(&slug);
    if mgs_dir.join("d04_bedrock_topo_30m.tiles.json").is_file() {
        let ts = load_tileset(&mgs_dir, "d04_bedrock_topo_30m")?;
        let g = mosaic(&mgs_dir, &ts, [origin[0], origin[1]], ft_to_m)?;
        add_ref(
            "d04_bedrock_topography",
            g,
            "bedrock surface elevation (m)",
            "",
            "MGS D-04 Bedrock Topography 2025 (statewide model), 30 m clip".into(),
        )?;
    }
    let mut atlas_grids: Vec<(String, String, String)> = vec![
        (
            "Bedrock_topography/Bedrock_topography_raster.tif".into(),
            "atlas_bedrock_topography".into(),
            "bedrock surface elevation (m)".into(),
        ),
        (
            "Bedrock_topography/Depth_to_bedrock_raster.tif".into(),
            "atlas_depth_to_bedrock".into(),
            "depth to bedrock (m)".into(),
        ),
    ];
    if let Ok(rd) = fs::read_dir(p.derived.join("Bedrock_surfaces")) {
        let mut tops: Vec<String> = rd
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.ends_with("_top.tif"))
            .collect();
        tops.sort();
        for t in tops {
            let prefix = t.trim_end_matches("_top.tif").to_string();
            atlas_grids.push((
                format!("Bedrock_surfaces/{t}"),
                format!("atlas_{prefix}_top"),
                format!("{prefix} top elevation (m)"),
            ));
        }
    }
    for (rel, name, quantity) in atlas_grids {
        let Some((path, src)) = derived.file(&rel)? else {
            continue;
        };
        let r = tiff::read_f32(&fs::read(&path)?)
            .with_context(|| format!("decoding {}", path.display()))?;
        let mut g = ref_grid();
        resample(&r, &mut g, [origin[0], origin[1]], ft_to_m);
        let unit = name
            .strip_prefix("atlas_")
            .and_then(|n| n.strip_suffix("_top"))
            .map(atlas_surface_unit)
            .unwrap_or("");
        let unit = if map.units.iter().any(|u| u.id == unit) {
            unit
        } else {
            ""
        };
        add_ref(
            &name,
            g,
            &quantity,
            unit,
            format!("MGS County Geologic Atlas: {rel}"),
        )?;
        sources_used.push(src);
    }

    // Sanity check of the whole chain (well coordinates, DEM collars, feet to
    // metres, resampling): our clean picks against each published surface.
    // The atlas surfaces were drawn from largely the same wells, so agreement
    // should be close; this is not the model validation (M3/M5).
    let reference_checks: Vec<RefCheck> = checked
        .iter()
        .filter_map(|(name, unit, g)| {
            let u = if unit.is_empty() {
                name.contains("bedrock_topography").then_some(BEDROCK_TOP)?
            } else {
                map.units.iter().position(|x| &x.id == unit)? as u8
            };
            let pk = &wr.picks;
            let mut d: Vec<f32> = (0..pk.len())
                .filter(|&k| {
                    pk.unit[k] == u && pk.kind[k] == PickKind::Top as u8 && pk.flags[k] == 0
                })
                .filter_map(|k| {
                    let w = pk.well[k] as usize;
                    let r = g.sample_bilinear(f64::from(wr.wells.x[w]), f64::from(wr.wells.y[w]));
                    (!r.is_nan()).then(|| pk.elev[k] - r)
                })
                .collect();
            if d.len() < 5 {
                return None;
            }
            d.sort_by(f32::total_cmp);
            let median = d[d.len() / 2];
            let mut abs: Vec<f32> = d.iter().map(|v| (v - median).abs()).collect();
            abs.sort_by(f32::total_cmp);
            let mut abs0: Vec<f32> = d.iter().map(|v| v.abs()).collect();
            abs0.sort_by(f32::total_cmp);
            Some(RefCheck {
                reference: name.clone(),
                unit: if u == BEDROCK_TOP {
                    "bedrock_top".into()
                } else {
                    unit.clone()
                },
                n: d.len(),
                median_m: median,
                mad_m: abs[abs.len() / 2],
                p90_abs_m: abs0[abs0.len() * 9 / 10],
            })
        })
        .collect();

    // Provenance
    let prefixes = [
        "raw/cwi/cwidata_nps.zip".to_string(),
        "raw/atlas/cga_status.geojson".to_string(),
        format!("raw/dem/{slug}/"),
        format!("raw/mgs_statewide/{slug}/d04"),
        format!("raw/atlas/{slug}/"),
    ];
    let mut sources: Vec<SourceRef> = man
        .entries()
        .filter(|e| prefixes.iter().any(|p| e.path.starts_with(p.as_str())))
        .map(|e| SourceRef {
            path: e.path.clone(),
            url: e.url.clone(),
            downloaded: e.downloaded.clone(),
            sha256: e.sha256.clone(),
            license: e.license.clone(),
        })
        .collect();
    sources.extend(sources_used);
    let cwi_date = fs::metadata(cwi_dir.join("c5ix.csv"))
        .and_then(|m| m.modified())
        .map(util::date_of)
        .unwrap_or_default();
    let atlas_title = rows
        .iter()
        .filter(|(pr, _)| County::from_name(&prop_str(pr, "name")) == Some(c))
        .map(|(pr, _)| prop_str(pr, "proj_name"))
        .filter(|t| !t.is_empty())
        .max()
        .unwrap_or_default();
    let attribution = vec![
        format!(
            "Minnesota Geological Survey, County Well Index (CWI), {cwi_date} release. Public supply wells are excluded."
        ),
        format!("Minnesota Geological Survey, County Geologic Atlas: {atlas_title}."),
        "Minnesota Geological Survey, D-04 Bedrock Topography of Minnesota (2025).".into(),
        "Minnesota IT Services / MnGeo, Statewide Seamless Lidar DEM (2nd generation, 2021–2024)."
            .into(),
    ];

    // Counts
    let mut counts = Counts {
        wells: wr.wells.len(),
        intervals: wr.intervals.len(),
        geology_polygons: geology.polygons(),
        geology_units: geology.unit_code.len(),
        unmapped_intervals: wr.unmapped.values().sum(),
        qa: wr.qa.clone(),
        ..Default::default()
    };
    for k in 0..wr.wells.len() {
        let f = wr.wells.flags[k];
        let has = |b: u16| f & b != 0;
        counts.wells_in_county += usize::from(has(well_flag::IN_COUNTY));
        counts.wells_reaching_bedrock += usize::from(has(well_flag::REACHES_BEDROCK));
        counts.collar_from_cwi += usize::from(has(well_flag::COLLAR_FROM_CWI));
        counts.elev_disagree += usize::from(has(well_flag::ELEV_DISAGREE));
        let r = wr.wells.intervals(k);
        counts.wells_with_strat += usize::from(
            r.clone()
                .any(|i| wr.intervals.material(i) != Material::None),
        );
    }
    for i in 0..wr.intervals.len() {
        let name = serde_json::to_value(wr.intervals.material(i))?
            .as_str()
            .unwrap()
            .to_string();
        *counts.materials.entry(name).or_default() += 1;
    }
    let column: Vec<Unit> = map
        .units
        .iter()
        .map(|u| Unit {
            id: u.id.clone(),
            name: u.name.clone(),
        })
        .collect();
    let unit_id = |u: u8| -> String {
        if u == BEDROCK_TOP {
            "bedrock_top".into()
        } else {
            column[u as usize].id.clone()
        }
    };
    for k in 0..wr.picks.len() {
        let e = counts.picks.entry(unit_id(wr.picks.unit[k])).or_default();
        if wr.picks.kind[k] == PickKind::Top as u8 {
            e.top += 1;
            e.clean_tops += usize::from(wr.picks.flags[k] == 0);
        } else {
            e.below += 1;
        }
    }
    if !wr.unmapped.is_empty() {
        notes.push(format!(
            "{} intervals have codes missing from the mapping file: {}",
            counts.unmapped_intervals,
            wr.unmapped
                .iter()
                .map(|(k, v)| format!("{k:?}×{v}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let mapping_bytes = fs::read(&p.mapping)?;
    let meta = Meta {
        format: FORMAT,
        county: c.name().into(),
        slug: slug.clone(),
        cwi_code: c.cwi_code(),
        crs: geo_core::EPSG_UTM15N,
        vertical: "NAVD88 metres".into(),
        origin,
        extent: ext,
        county_bbox: shape.bbox,
        built: util::today(),
        builder: format!("ingest {}", env!("CARGO_PKG_VERSION")),
        column,
        dem: DemInfo {
            cells: dem_pack.levels.iter().map(|l| l.cell).collect(),
            tile: DEM_TILE,
            quantum: DEM_QUANTUM,
            source: dem_source,
            coverage,
        },
        counts,
        mapping: FileInfo {
            name: format!("mappings/{slug}.toml"),
            size: mapping_bytes.len() as u64,
            sha256: util::sha256_bytes(&mapping_bytes),
        },
        mapping_reviewed: map.reviewed,
        files,
        sources,
        attribution,
        references,
        reference_checks,
        notes,
        surfaces: vec![],
        column_model: None,
        texture_model: None,
    };
    util::write_atomic(&p.out.join("meta.json"), &serde_json::to_vec_pretty(&meta)?)?;
    report(&meta);
    write_root_manifest(data)?;
    Ok(())
}

fn report(m: &Meta) {
    let c = &m.counts;
    let core: u64 = m.files.iter().map(|f| f.size).sum();
    let refs: u64 = m.references.iter().map(|r| r.size).sum();
    println!(
        "  wells: {} in extent ({} in county), {} with interpreted logs, {} reaching bedrock",
        c.wells, c.wells_in_county, c.wells_with_strat, c.wells_reaching_bedrock
    );
    println!(
        "  collars: {} from CWI (DEM NoData), {} disagree with the DEM",
        c.collar_from_cwi, c.elev_disagree
    );
    println!(
        "  intervals: {} ({} with unmapped codes)",
        c.intervals, c.unmapped_intervals
    );
    println!(
        "  materials: {}",
        c.materials
            .iter()
            .map(|(k, v)| format!("{k} {v}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("  picks (tops / clean tops / below):");
    let mut order: Vec<&str> = vec!["bedrock_top"];
    order.extend(m.column.iter().map(|u| u.id.as_str()));
    for id in order {
        if let Some(p) = c.picks.get(id) {
            println!(
                "    {id:<12} {:>6} / {:>6} / {:>6}",
                p.top, p.clean_tops, p.below
            );
        }
    }
    if !c.qa.is_empty() {
        println!(
            "  QA: {}",
            c.qa.iter()
                .map(|(k, v)| format!("{k} {v}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !m.reference_checks.is_empty() {
        println!("  picks vs published surfaces (pick - reference, m):");
        for r in &m.reference_checks {
            println!(
                "    {:<12} vs {:<28} n {:>5}  median {:>6.2}  MAD {:>5.2}  p90 abs {:>6.2}",
                r.unit, r.reference, r.n, r.median_m, r.mad_m, r.p90_abs_m
            );
        }
    }
    println!(
        "  geology: {} polygons, {} units",
        c.geology_polygons, c.geology_units
    );
    for f in &m.files {
        println!("    {:<14} {:>9}", f.name, mb(f.size));
    }
    println!(
        "  package {} + {} reference grids {}",
        mb(core),
        m.references.len(),
        mb(refs)
    );
    for n in &m.notes {
        println!("  note: {n}");
    }
}

// ---------------------------------------------------------------- root manifest

fn status_of(code: &str) -> (u8, CountyStatus, &'static str) {
    // Rank so that a county with several atlas rows takes its best one.
    match code {
        "7" | "4" => (
            5,
            CountyStatus::Available,
            "Atlas GIS available; package not built yet",
        ),
        "6" => (
            4,
            CountyStatus::NoDigitalData,
            "Atlas published as PDF only (no digital data)",
        ),
        "2" => (3, CountyStatus::InProgress, "Atlas being updated"),
        "3" => (2, CountyStatus::InProgress, "Atlas in progress"),
        _ => (1, CountyStatus::NoAtlas, "No county geologic atlas"),
    }
}

/// Sum of a package's file sizes from its meta.json, if it exists and parses.
pub fn package_size(dir: &Path) -> Option<(Meta, u64)> {
    let bytes = fs::read(dir.join("meta.json")).ok()?;
    let meta: Meta = serde_json::from_slice(&bytes).ok()?;
    let size = bytes.len() as u64 + meta.files.iter().map(|f| f.size).sum::<u64>();
    Some((meta, size))
}

pub fn write_root_manifest(data: &Path) -> Result<()> {
    let rows = status_rows(&data.join("raw"))?;
    let mut counties = Vec::new();
    for c in County::all() {
        let mut reason_owned: Option<String> = None;
        let mut best = (0u8, CountyStatus::NoAtlas, "No county geologic atlas");
        let mut bbox = Bbox::empty();
        for (p, poly) in &rows {
            if County::from_name(&prop_str(p, "name")) != Some(c) {
                continue;
            }
            for v in &poly[0] {
                bbox.include(v[0], v[1]);
            }
            let s = status_of(&prop_str(p, "stat_parta"));
            if s.0 > best.0 {
                best = s;
            }
        }
        ensure!(!bbox.is_empty(), "{c} missing from the atlas status layer");
        let ready = package_size(&data.join("processed").join(c.slug()));
        let excluded = Mapping::load(&data.join("mappings").join(format!("{}.toml", c.slug())))
            .ok()
            .and_then(|m| m.exclude);
        if let Some(why) = excluded {
            best = (0, CountyStatus::TooFewWells, "");
            reason_owned = Some(why);
        }
        counties.push(CountyEntry {
            name: c.name().into(),
            slug: c.slug(),
            cwi_code: c.cwi_code(),
            status: if ready.is_some() {
                CountyStatus::Ready
            } else {
                best.1
            },
            reason: if ready.is_some() {
                String::new()
            } else {
                reason_owned.unwrap_or_else(|| best.2.into())
            },
            bbox,
            package_bytes: ready.map(|r| r.1),
        });
    }
    let m = geo_core::package::Manifest {
        format: FORMAT,
        built: util::today(),
        counties,
    };
    let path = data.join("processed/manifest.json");
    fs::create_dir_all(path.parent().unwrap())?;
    util::write_atomic(&path, &serde_json::to_vec_pretty(&m)?)?;
    let ready = m
        .counties
        .iter()
        .filter(|c| c.status == CountyStatus::Ready)
        .count();
    println!(
        "{}: {ready} of {} counties ready",
        util::rel(data, &path),
        m.counties.len()
    );
    Ok(())
}

/// Re-hash a built package against its meta.json.
pub fn verify_package(data: &Path, c: County) -> Result<Meta> {
    let dir = data.join("processed").join(c.slug());
    let (meta, _) =
        package_size(&dir).with_context(|| format!("no package for {c}; run `ingest build`"))?;
    let check = |path: PathBuf, size: u64, sha: &str| -> Result<()> {
        let (n, s) =
            util::sha256_file(&path).with_context(|| format!("{} missing", path.display()))?;
        ensure!(
            n == size && s == sha,
            "{} does not match meta.json",
            path.display()
        );
        Ok(())
    };
    for f in &meta.files {
        check(dir.join(&f.name), f.size, &f.sha256)?;
    }
    for r in &meta.references {
        check(dir.join("reference").join(&r.file), r.size, &r.sha256)?;
    }
    // Decode everything too: a hash match only proves we wrote these bytes.
    let rd = |n: &str| fs::read(dir.join(n));
    let err = |e: geo_core::pack::Error| anyhow::anyhow!("{e}");
    let dem = Dem::decode(&rd("dem.bin")?).map_err(err)?;
    let wells = Wells::decode(&rd("wells.bin")?).map_err(err)?;
    let iv = Intervals::decode(&rd("intervals.bin")?).map_err(err)?;
    let picks = Picks::decode(&rd("picks.bin")?).map_err(err)?;
    let geo = Geology::decode(&rd("geology.bin")?).map_err(err)?;
    ensure!(
        dem.levels.len() == meta.dem.cells.len(),
        "DEM level count differs from meta.json"
    );
    ensure!(
        wells.len() == meta.counts.wells && iv.len() == meta.counts.intervals,
        "row counts differ from meta.json"
    );
    ensure!(
        geo.polygons() == meta.counts.geology_polygons,
        "polygon count differs from meta.json"
    );
    let last = wells
        .len()
        .checked_sub(1)
        .map_or(0, |k| wells.intervals(k).end);
    ensure!(last == iv.len(), "wells do not cover the interval table");
    ensure!(
        picks.well.iter().all(|&w| (w as usize) < wells.len()),
        "pick refers to a missing well"
    );
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(material: Material, unit: u8, lower: u8) -> Assign {
        Assign {
            material,
            unit,
            unit_lower: lower,
        }
    }

    fn iv(top: f32, bot: f32, a: Assign) -> Iv {
        Iv { top, bot, a }
    }

    /// (unit, kind, depth, flags) per pick, plus the QA counters.
    type Got = (Vec<(u8, u8, f32, u8)>, BTreeMap<String, usize>);

    fn picks_of(ivs: &[Iv]) -> Got {
        let mut p = Picks::default();
        let mut qa = BTreeMap::new();
        well_picks(ivs, 300.0, 0, 0, 4, &mut p, &mut qa);
        (
            (0..p.len())
                .map(|k| (p.unit[k], p.kind[k], p.depth[k], p.flags[k]))
                .collect(),
            qa,
        )
    }

    const T: u8 = PickKind::Top as u8;
    const B: u8 = PickKind::Below as u8;

    #[test]
    fn layer_cake_well() {
        // Sand over clay over unit 0, then a combined 1/2 code, then unit 3.
        let ivs = [
            iv(0.0, 10.0, a(Material::Coarse, NO_UNIT, NO_UNIT)),
            iv(10.0, 20.0, a(Material::Fine, NO_UNIT, NO_UNIT)),
            iv(20.0, 30.0, a(Material::Bedrock, 0, 0)),
            iv(30.0, 50.0, a(Material::Bedrock, 1, 2)),
            iv(50.0, 60.0, a(Material::Bedrock, 3, 3)),
        ];
        let (p, qa) = picks_of(&ivs);
        assert_eq!(
            p,
            vec![
                (BEDROCK_TOP, T, 20.0, 0),
                (0, T, 20.0, 0),
                (1, T, 30.0, 0),
                (3, T, 50.0, 0)
            ]
        );
        assert!(qa.is_empty());
    }

    #[test]
    fn bedrock_not_reached_gives_censored_pick() {
        let ivs = [
            iv(0.0, 10.0, a(Material::Fine, NO_UNIT, NO_UNIT)),
            iv(10.0, 25.0, a(Material::Coarse, NO_UNIT, NO_UNIT)),
            iv(25.0, 30.0, none_assign()),
        ];
        let (p, _) = picks_of(&ivs);
        assert_eq!(p, vec![(BEDROCK_TOP, B, 25.0, 0)]);
    }

    #[test]
    fn ends_in_unit_gives_below_pick_for_next_unit() {
        let ivs = [
            iv(0.0, 5.0, a(Material::Fine, NO_UNIT, NO_UNIT)),
            iv(5.0, 40.0, a(Material::Bedrock, 1, 1)),
        ];
        let (p, _) = picks_of(&ivs);
        assert_eq!(
            p,
            vec![(BEDROCK_TOP, T, 5.0, 0), (1, T, 5.0, 0), (2, B, 40.0, 0)]
        );
        // Ending in the last unit of the column: nothing below it to constrain.
        let ivs = [iv(0.0, 9.0, a(Material::Bedrock, 3, 3))];
        assert_eq!(
            picks_of(&ivs).0,
            vec![(BEDROCK_TOP, T, 0.0, 0), (3, T, 0.0, 0)]
        );
    }

    #[test]
    fn uncertain_and_out_of_order_contacts_are_flagged() {
        let u = pick_flag::CONTACT_UNCERTAIN;
        let ivs = [
            iv(0.0, 10.0, a(Material::Fine, NO_UNIT, NO_UNIT)),
            iv(10.0, 12.0, none_assign()), // no record right above the rock
            iv(12.0, 20.0, a(Material::Bedrock, 2, 2)),
            iv(20.0, 25.0, a(Material::Bedrock, NO_UNIT, NO_UNIT)), // unknown formation
            iv(25.0, 30.0, a(Material::Bedrock, 3, 3)),
            iv(30.0, 35.0, a(Material::Bedrock, 1, 1)), // older unit above younger: out of order
            iv(35.0, 36.0, a(Material::Coarse, NO_UNIT, NO_UNIT)),
        ];
        let (p, qa) = picks_of(&ivs);
        assert_eq!(
            p,
            vec![
                (BEDROCK_TOP, T, 12.0, u),
                (2, T, 12.0, u),
                (3, T, 25.0, u),
                (1, T, 30.0, pick_flag::OUT_OF_ORDER),
            ]
        );
        assert_eq!(qa["sediment_below_bedrock"], 1);
    }

    #[test]
    fn gap_in_log_makes_contact_uncertain() {
        let ivs = [
            iv(0.0, 10.0, a(Material::Fine, NO_UNIT, NO_UNIT)),
            iv(15.0, 20.0, a(Material::Bedrock, 0, 0)),
        ];
        let (p, _) = picks_of(&ivs);
        assert_eq!(p[0], (BEDROCK_TOP, T, 15.0, pick_flag::CONTACT_UNCERTAIN));
    }

    #[test]
    fn resample_handles_offset_and_irregular_cells() {
        // 4x4 source, 29.985 x 29.995 m cells, value = column index (a plane in x).
        let gr = tiff::Georef {
            width: 4,
            height: 4,
            x0: 1000.0,
            y0: 2120.0,
            sx: 29.985,
            sy: 29.995,
        };
        let data: Vec<f32> = (0..16).map(|k| (k % 4) as f32).collect();
        let r = tiff::Raster { georef: gr, data };
        let mut g = Grid::new(0.0, 0.0, 30.0, 4, 4);
        resample(&r, &mut g, [1000.0, 2000.0], |v| v * 2.0);
        // Cell (1, 1) centre is x = 1045: u = 45/29.985 - 0.5 ≈ 1.0008 -> value ≈ 2.0016.
        assert!((g.get(1, 1) - 2.0 * (45.0 / 29.985 - 0.5) as f32).abs() < 1e-4);
        // A target cell entirely west of the source -> NaN.
        let mut west = Grid::new(-60.0, 0.0, 30.0, 1, 1);
        resample(&r, &mut west, [1000.0, 2000.0], |v| v);
        assert!(west.get(0, 0).is_nan());
    }
}

#[cfg(test)]
mod shape_tests {
    use super::*;

    #[test]
    fn point_in_ring_handles_concave_outline() {
        // An L-shaped county: the notch at the top right is outside.
        let l = [
            [0.0, 0.0],
            [20.0, 0.0],
            [20.0, 10.0],
            [10.0, 10.0],
            [10.0, 20.0],
            [0.0, 20.0],
        ];
        assert!(in_ring(&l, 5.0, 15.0));
        assert!(in_ring(&l, 15.0, 5.0));
        assert!(!in_ring(&l, 15.0, 15.0));
        assert!(!in_ring(&l, -1.0, 5.0));
        assert!((ring_area(&l) - 300.0).abs() < 1e-9);
    }
}
