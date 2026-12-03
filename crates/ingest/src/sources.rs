//! Every upstream source, and how to fetch it into `data/raw/`.
//! URLs and the reasoning behind each choice are in docs/DATA_NOTES.md.

use crate::arcgis;
use crate::manifest::Manifest;
use crate::net::{self, Http};
use crate::util;
use crate::zipr;
use anyhow::{Context, Result, anyhow, bail};
use geo_core::Bbox;
use geo_core::county::County;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------ licenses

pub const MGS_LIC: &str = "No restrictions; please reference the Minnesota Geological Survey.";
pub const CGA_LIC: &str = "MGS County Geologic Atlas via UMN Digital Conservancy; cite the atlas.";
pub const DEM_LIC: &str =
    "MnGeo/MnTopo; license not specified ('See Disclaimer'); attribute MnGeo. TODO confirm.";
pub const BDRY_LIC: &str = "MnGeo Geospatial Commons; general reference only; attribute MnGeo.";

// ------------------------------------------------------------------ endpoints

const CWI_FTP_HOST: &str = "mgsftp2.mngs.umn.edu";
const CWI_FTP_DIR: &str = "/pub2/cwi4";
const CWI_FILES: [&str; 4] = [
    "cwidata_nps.zip",
    "cwi_info.zip",
    "NPS_Data.gdb.zip",
    "readme_nps.txt",
];
const CWI_DOC_BASE: &str = "https://mgsweb2.mngs.umn.edu/cwi_doc";
const CWI_DOCS: [&str; 14] = [
    "c5ix.htm",
    "c5st.htm",
    "county.asp",
    "cwiCodeTables.htm",
    "cwiDataTables.htm",
    "cwidoc.htm",
    "elev_mc.asp",
    "gcmcode.asp",
    "loc_mc.asp",
    "lth_code.asp",
    "str_code.asp",
    "str_code.txt",
    "str_meth.asp",
    "str_src.asp",
];
const COMMONS_DL: &str = "https://operations.gis.data.mn.gov/api/publicdownload/download";
const BOUNDARIES: [(u32, &str, &str); 3] = [
    (
        434,
        "bdry_counties_minnesota.gpkg",
        "Minnesota Counties (EPSG:3857)",
    ),
    (
        434,
        "bdry_counties_minnesota.zip",
        "Minnesota Counties (EPSG:3857)",
    ),
    (1382, "bdry_state_of_minnesota.gpkg", "Minnesota Boundary"),
];
const CGA_STATUS: &str = "https://services.arcgis.com/8df8p0NlLFEShl0r/arcgis/rest/services/CGA_Status_WFL1/FeatureServer/4";
const CONSERVANCY: &str = "https://conservancy.umn.edu/server/api";
const LIDAR_VRT: &str = "https://g46prsaddst01.blob.core.windows.net/mntopo/dem_100k/2nd_Generation_Seamless_Lidar_DEM.vrt";
const DEM_SVC: &str =
    "https://enterprise.gisdata.mn.gov/agsimg/rest/services/MnTopo/Gen_2_2M_DEM/ImageServer";
/// First-generation statewide lidar (2008-2012). The 2nd-generation DEM still has
/// gaps (e.g. south-east Dakota County, NoData in the COGs too), which this fills.
const DEM1_SVC: &str = "https://enterprise.gisdata.mn.gov/agsimg/rest/services/MnTopo/1st_Generation_DEM_Data/ImageServer";
const D04_SVC: &str = "https://mgs-gispub.mngs.umn.edu/arcgis/rest/services/mosaics/D_04_Minnesota_Bedrock_Topography_2025/ImageServer";
const D03_SVC: &str = "https://mgs-gispub.mngs.umn.edu/arcgis/rest/services/mosaics/D_03_Depth_to_Bedrock_2025/ImageServer";
const D05_SVC: &str = "https://services.arcgis.com/8df8p0NlLFEShl0r/arcgis/rest/services/D_05_Bedrock_Geology_2025/FeatureServer";
const D05_LAYERS: [u32; 16] = [1, 2, 3, 4, 6, 8, 9, 10, 11, 13, 14, 16, 17, 18, 19, 21];
const D01_LAYER: &str = "https://services.arcgis.com/8df8p0NlLFEShl0r/arcgis/rest/services/D_01_Surficial_Geology_WFL1/FeatureServer/0";
/// National Hydrography Dataset, hosted by the MPCA (federal, public domain).
const NHD_SVC: &str = "https://enterprise.gisdata.mn.gov/aghost/rest/services/us_mn_state_pca/water_national_hydrography_data/FeatureServer";
/// Census TIGERweb roads (federal, public domain).
const TIGER_SVC: &str =
    "https://tigerweb.geo.census.gov/arcgis/rest/services/TIGERweb/Transportation/MapServer";
pub const NHD_LIC: &str =
    "USGS National Hydrography Dataset (via MPCA); public domain; acknowledgment requested.";
pub const TIGER_LIC: &str = "U.S. Census Bureau TIGER/Line; public domain.";

/// Extent of the statewide lidar DEM service (EPSG:26915), used for the 250 m state grids.
pub const STATE_BBOX: Bbox = Bbox::new(188_000.0, 4_814_000.0, 740_000.0, 5_474_000.0);
/// County clips: county polygon extent + this buffer, snapped out to 30 m.
pub const COUNTY_BUFFER_M: f64 = 3000.0;
pub const PILOTS: [&str; 2] = ["Dakota", "Otter Tail"];

// ------------------------------------------------------------------ context

pub struct Ctx {
    pub raw: PathBuf,
    pub http: Http,
    pub man: Manifest,
    pub refresh: bool,
}

impl Ctx {
    pub fn new(data: &Path, refresh: bool) -> Result<Self> {
        Ok(Self {
            raw: data.join("raw"),
            http: Http::new(),
            man: Manifest::load(data)?,
            refresh,
        })
    }

    /// Download `url` to `path` unless it already exists; record it either way.
    fn file(&mut self, url: &str, path: &Path, license: &str, note: &str) -> Result<()> {
        if self.refresh || !path.is_file() {
            let n = self.http.download(url, path)?;
            println!(
                "    {} ({:.1} MB)",
                util::rel(&self.raw, path),
                n as f64 / 1e6
            );
        }
        self.man.record(path, url, license, note)
    }
}

// ------------------------------------------------------------------ statewide

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Statewide {
    Cwi,
    CwiDocs,
    Boundaries,
    AtlasStatus,
    AtlasIndex,
    LidarIndex,
    StateRasters,
    BedrockGeology,
    SurficialGeology,
    /// Rivers, lakes and roads for the base map.
    Basemap,
}

pub fn statewide(ctx: &mut Ctx, which: Statewide) -> Result<()> {
    println!("[{which:?}]");
    match which {
        Statewide::Cwi => cwi(ctx),
        Statewide::CwiDocs => {
            for name in CWI_DOCS {
                let path = ctx.raw.join("cwi/docs").join(name);
                ctx.file(
                    &format!("{CWI_DOC_BASE}/{name}"),
                    &path,
                    MGS_LIC,
                    "CWI data dictionary page",
                )?;
            }
            Ok(())
        }
        Statewide::Boundaries => {
            for (id, name, note) in BOUNDARIES {
                let path = ctx.raw.join("boundaries").join(format!("{id}_{name}"));
                ctx.file(&format!("{COMMONS_DL}/{id}/{name}"), &path, BDRY_LIC, note)?;
            }
            Ok(())
        }
        Statewide::AtlasStatus => atlas_status(ctx),
        Statewide::AtlasIndex => atlas_index(ctx),
        Statewide::LidarIndex => {
            let path = ctx.raw.join("dem/seamless_0p5m.vrt");
            ctx.file(
                LIDAR_VRT,
                &path,
                DEM_LIC,
                "VRT index of the statewide 0.5 m lidar COGs",
            )
        }
        Statewide::StateRasters => {
            for (svc, prefix, note) in [
                (
                    DEM_SVC,
                    "dem/state/dem_250m",
                    "statewide lidar DEM, 250 m nearest-neighbour",
                ),
                (
                    DEM1_SVC,
                    "dem/state/dem1_250m",
                    "1st-generation lidar DEM (2008-2012), 250 m nearest-neighbour; fills 2nd-generation gaps in the state base map",
                ),
                (
                    D04_SVC,
                    "mgs_statewide/state/d04_bedrock_topo_250m",
                    "bedrock topography, values in FEET",
                ),
                (
                    D03_SVC,
                    "mgs_statewide/state/d03_depth_to_bedrock_250m",
                    "depth to bedrock, values in FEET",
                ),
            ] {
                let license = if svc == DEM_SVC || svc == DEM1_SVC {
                    DEM_LIC
                } else {
                    MGS_LIC
                };
                let clip = arcgis::Clip {
                    service: svc,
                    prefix: ctx.raw.join(prefix),
                    bbox: STATE_BBOX,
                    cell: 250.0,
                    license,
                    note,
                };
                arcgis::fetch_clip(&ctx.http, &mut ctx.man, &clip, ctx.refresh)?;
            }
            Ok(())
        }
        Statewide::BedrockGeology => {
            for l in D05_LAYERS {
                println!("  D-05 layer {l}");
                let dir = ctx.raw.join(format!("mgs_statewide/vector/d05_layer{l}"));
                arcgis::fetch_layer(
                    &ctx.http,
                    &mut ctx.man,
                    &format!("{D05_SVC}/{l}"),
                    &dir,
                    ctx.refresh,
                    MGS_LIC,
                    "D-05 bedrock geology 2025, EPSG:26915",
                )?;
            }
            Ok(())
        }
        Statewide::Basemap => {
            let layers: [(&str, String, &str, &str, &str, bool, &str); 5] = [
                (
                    "nhd_rivers",
                    format!("{NHD_SVC}/5"),
                    "gnis_name LIKE '%River%'",
                    "gnis_name",
                    NHD_LIC,
                    false,
                    "NHD flowlines of named rivers, simplified to 10 m",
                ),
                (
                    "nhd_lakes",
                    format!("{NHD_SVC}/14"),
                    "areasqkm > 0.05 AND ftype IN (390, 436)",
                    "gnis_name,areasqkm",
                    NHD_LIC,
                    false,
                    "NHD lakes and reservoirs over 5 ha, simplified to 10 m",
                ),
                (
                    "nhd_river_areas",
                    format!("{NHD_SVC}/16"),
                    "ftype = 460",
                    "gnis_name,areasqkm",
                    NHD_LIC,
                    false,
                    "NHD wide rivers mapped as areas, simplified to 10 m",
                ),
                (
                    "tiger_primary_roads",
                    format!("{TIGER_SVC}/2"),
                    "1=1",
                    "NAME,MTFCC",
                    TIGER_LIC,
                    true,
                    "TIGER primary roads in Minnesota, simplified to 10 m",
                ),
                (
                    "tiger_secondary_roads",
                    format!("{TIGER_SVC}/6"),
                    "1=1",
                    "NAME,MTFCC",
                    TIGER_LIC,
                    true,
                    "TIGER secondary roads in Minnesota, simplified to 10 m",
                ),
            ];
            for (name, url, where_, fields, lic, clip, note) in layers {
                println!("  {name}");
                let q = arcgis::Query {
                    where_: where_.into(),
                    envelope: clip.then_some(STATE_BBOX),
                    max_offset: Some(10.0),
                    out_fields: fields.into(),
                };
                let dir = ctx.raw.join("basemap").join(name);
                arcgis::fetch_layer_query(
                    &ctx.http,
                    &mut ctx.man,
                    &url,
                    &q,
                    &dir,
                    ctx.refresh,
                    lic,
                    note,
                )?;
                ctx.man.save()?;
            }
            Ok(())
        }
        Statewide::SurficialGeology => {
            let dir = ctx.raw.join("mgs_statewide/vector/d01_surficial");
            arcgis::fetch_layer(
                &ctx.http,
                &mut ctx.man,
                D01_LAYER,
                &dir,
                ctx.refresh,
                MGS_LIC,
                "D-01 surficial geology, EPSG:26915",
            )?;
            Ok(())
        }
    }
}

fn cwi(ctx: &mut Ctx) -> Result<()> {
    let dir = ctx.raw.join("cwi");
    for name in CWI_FILES {
        let path = dir.join(name);
        let url = format!("ftp://{CWI_FTP_HOST}{CWI_FTP_DIR}/{name}");
        if ctx.refresh || !path.is_file() {
            let n = net::ftp_download(CWI_FTP_HOST, CWI_FTP_DIR, name, &path)?;
            println!("    {name} ({:.1} MB)", n as f64 / 1e6);
        }
        ctx.man
            .record(&path, &url, MGS_LIC, "CWI v4, non-public-supply wells")?;
    }
    // Unpack the tables we read (CRC-checked; unchanged files are skipped).
    for (zip, root) in [
        ("cwidata_nps.zip", dir.clone()),
        ("cwi_info.zip", dir.join("cwi_info")),
    ] {
        let src = zipr::LocalFile::open(&dir.join(zip))?;
        let arc = zipr::open(&src)?;
        let all: Vec<usize> = (0..arc.members.len()).collect();
        let s = zipr::extract(&src, &arc, &all, &root)?;
        println!(
            "    {zip}: {} extracted, {} already current",
            s.fetched, s.skipped
        );
    }
    Ok(())
}

// ------------------------------------------------------------------ atlases

fn atlas_status(ctx: &mut Ctx) -> Result<()> {
    let dir = ctx.raw.join("atlas");
    let geo = dir.join("cga_status.geojson");
    let attrs = dir.join("cga_status_attrs.json");
    let q = |extra: &str| format!("{CGA_STATUS}/query?where=1%3D1&outFields=*{extra}");
    if ctx.refresh || !geo.is_file() {
        let b = ctx.http.get_bytes(&q("&outSR=26915&f=geojson"))?;
        util::write_atomic(&geo, &b)?;
    }
    ctx.man.record(
        &geo,
        &format!("{CGA_STATUS}/query"),
        MGS_LIC,
        "CGA status polygons, EPSG:26915",
    )?;
    if ctx.refresh || !attrs.is_file() {
        let b = ctx.http.get_bytes(&q("&returnGeometry=false&f=json"))?;
        util::write_atomic(&attrs, &b)?;
    }
    ctx.man.record(
        &attrs,
        &format!("{CGA_STATUS}/query"),
        MGS_LIC,
        "CGA status attributes",
    )?;
    // Convenience table: status, county, title, link.
    let mut tsv = String::new();
    for f in status_features(&ctx.raw)? {
        tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            f.status, f.name, f.title, f.link
        ));
    }
    let t = dir.join("cga_status.tsv");
    util::write_atomic(&t, tsv.as_bytes())?;
    ctx.man.record(
        &t,
        &format!("{CGA_STATUS}/query"),
        MGS_LIC,
        "derived from cga_status_attrs.json",
    )?;
    Ok(())
}

struct StatusFeature {
    name: String,
    status: String,
    title: String,
    link: String,
}

fn status_features(raw: &Path) -> Result<Vec<StatusFeature>> {
    let p = raw.join("atlas/cga_status_attrs.json");
    let v: serde_json::Value = serde_json::from_slice(&fs::read(&p).with_context(|| {
        format!(
            "{} missing; run `ingest fetch statewide --only atlas-status`",
            p.display()
        )
    })?)?;
    let s = |a: &serde_json::Value, k: &str| match a.get(k) {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    Ok(v["features"]
        .as_array()
        .ok_or_else(|| anyhow!("no features in {}", p.display()))?
        .iter()
        .map(|f| &f["attributes"])
        .map(|a| StatusFeature {
            name: s(a, "name"),
            status: s(a, "stat_parta"),
            title: s(a, "proj_name"),
            link: s(a, "udc_link"),
        })
        .collect())
}

#[derive(Serialize, Deserialize)]
pub struct AtlasIndex {
    pub county: String,
    pub status: String,
    pub items: Vec<AtlasItem>,
}

#[derive(Serialize, Deserialize)]
pub struct AtlasItem {
    pub title: String,
    pub handle: String,
    pub uuid: String,
    pub bitstreams: Vec<Bitstream>,
}

#[derive(Serialize, Deserialize)]
pub struct Bitstream {
    pub name: String,
    pub size: u64,
    pub uuid: String,
}

impl Bitstream {
    pub fn url(&self) -> String {
        format!("{CONSERVANCY}/core/bitstreams/{}/content", self.uuid)
    }
}

/// Digital Conservancy handle ("11299/N") from an atlas link. Newer links name
/// the handle directly; older ones use `purl.umn.edu/N`, which redirects to
/// `conservancy.umn.edu/handle/11299/N`.
fn handle_from_link(link: &str) -> Option<String> {
    let num = |s: &str| -> Option<String> {
        let d: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
        (!d.is_empty()).then(|| format!("11299/{d}"))
    };
    if let Some(i) = link.find("11299/") {
        return num(&link[i + 6..]);
    }
    let i = link.find("purl.umn.edu/")?;
    num(&link[i + 13..])
}

fn index_path(raw: &Path, c: County) -> PathBuf {
    raw.join("atlas/index").join(format!("{}.json", c.slug()))
}

/// One small JSON file per county listing its atlas items and files on the
/// Digital Conservancy (DSpace 7 REST API).
fn atlas_index(ctx: &mut Ctx) -> Result<()> {
    let mut by_county: std::collections::BTreeMap<County, AtlasIndex> = Default::default();
    for f in status_features(&ctx.raw)? {
        let Some(c) = County::from_name(&f.name) else {
            continue;
        };
        let e = by_county.entry(c).or_insert_with(|| AtlasIndex {
            county: c.name().into(),
            status: f.status.clone(),
            items: vec![],
        });
        let Some(h) = handle_from_link(&f.link) else {
            continue;
        };
        if !ctx.refresh
            && let Ok(old) = load_index(&ctx.raw, c)
            && let Some(item) = old.items.into_iter().find(|i| i.handle == h)
        {
            e.items.push(item);
            continue;
        }
        let item = ctx
            .http
            .get_json(&format!("{CONSERVANCY}/pid/find?id=hdl:{h}"))?;
        let uuid = item["uuid"]
            .as_str()
            .ok_or_else(|| anyhow!("no uuid for hdl:{h}"))?
            .to_string();
        let bundles = ctx
            .http
            .get_json(&format!("{CONSERVANCY}/core/items/{uuid}/bundles?size=100"))?;
        let mut bitstreams = Vec::new();
        for b in bundles["_embedded"]["bundles"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if b["name"] != "ORIGINAL" {
                continue;
            }
            let bid = b["uuid"].as_str().unwrap_or_default();
            let mut page = 0;
            loop {
                let r = ctx.http.get_json(&format!(
                    "{CONSERVANCY}/core/bundles/{bid}/bitstreams?size=100&page={page}"
                ))?;
                for s in r["_embedded"]["bitstreams"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    bitstreams.push(Bitstream {
                        name: s["name"].as_str().unwrap_or_default().into(),
                        size: s["sizeBytes"].as_u64().unwrap_or(0),
                        uuid: s["uuid"].as_str().unwrap_or_default().into(),
                    });
                }
                page += 1;
                if page >= r["page"]["totalPages"].as_u64().unwrap_or(1) {
                    break;
                }
            }
        }
        e.items.push(AtlasItem {
            title: item["name"].as_str().unwrap_or(&f.title).into(),
            handle: h,
            uuid,
            bitstreams,
        });
    }
    let mut written = 0;
    for (c, idx) in by_county {
        let path = index_path(&ctx.raw, c);
        util::write_atomic(&path, &serde_json::to_vec_pretty(&idx)?)?;
        ctx.man.record(
            &path,
            &format!("{CONSERVANCY}/pid/find"),
            CGA_LIC,
            "atlas item/bitstream index",
        )?;
        written += 1;
    }
    println!("    {written} county index files written");
    Ok(())
}

pub fn load_index(raw: &Path, c: County) -> Result<AtlasIndex> {
    let p = index_path(raw, c);
    serde_json::from_slice(&fs::read(&p).with_context(|| {
        format!(
            "{} missing; run `ingest fetch statewide --only atlas-index`",
            p.display()
        )
    })?)
    .with_context(|| format!("parse {}", p.display()))
}

// ------------------------------------------------------------------ counties

#[derive(Clone, Copy, Debug, Default)]
pub struct CountyOpts {
    /// Every member of every atlas archive (default: model/validation data only).
    pub atlas_all: bool,
    /// Include the large `Quaternary_grids.gdb` unit grids.
    pub quaternary_grids: bool,
    /// Skip the atlas archives altogether (clips only).
    pub no_atlas: bool,
}

/// Which atlas archive members we keep by default: vector and raster GIS data
/// (geodatabases, shapefiles, ArcInfo grids/coverages, e00) and small metadata.
/// Skipped: map documents, display GeoPackages, figure and plate PDFs.
pub fn wanted_member(name: &str, o: CountyOpts) -> bool {
    if o.atlas_all {
        return true;
    }
    let n = name.to_ascii_lowercase();
    if n.ends_with('/') || n.contains("/geopackage/") {
        return false;
    }
    if n.contains("quaternary_grids.gdb/") {
        return o.quaternary_grids;
    }
    if n.contains(".gdb/") || n.contains("/info/") {
        return true;
    }
    let ext = n.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if matches!(
        ext,
        "shp" | "shx" | "dbf" | "prj" | "cpg" | "sbn" | "sbx" | "adf" | "e00"
    ) {
        return true;
    }
    n.contains("/metadata/") && matches!(ext, "pdf" | "txt" | "xml" | "doc" | "htm" | "html")
}

/// County polygon extent (from the atlas status layer) + buffer, snapped to 30 m.
pub fn county_bbox(raw: &Path, c: County) -> Result<Bbox> {
    let p = raw.join("atlas/cga_status.geojson");
    let v: serde_json::Value = serde_json::from_slice(&fs::read(&p)?)?;
    let mut b = Bbox::empty();
    fn walk(v: &serde_json::Value, b: &mut Bbox) {
        if let Some(a) = v.as_array() {
            if a.len() >= 2 && a[0].is_number() {
                b.include(a[0].as_f64().unwrap(), a[1].as_f64().unwrap());
            } else {
                a.iter().for_each(|x| walk(x, b));
            }
        }
    }
    for f in v["features"].as_array().into_iter().flatten() {
        let name = f["properties"]["name"].as_str().unwrap_or_default();
        if County::from_name(name) == Some(c) {
            walk(&f["geometry"]["coordinates"], &mut b);
        }
    }
    if b.is_empty() {
        bail!("no polygon for {c} in {}", p.display());
    }
    Ok(b.buffer(COUNTY_BUFFER_M).snap_out(30.0))
}

pub fn county(ctx: &mut Ctx, c: County, o: CountyOpts) -> Result<()> {
    let slug = c.slug();
    println!("[{c}]");
    let bbox = county_bbox(&ctx.raw, c)?;
    println!(
        "  clip extent (EPSG:26915): {} {} {} {}",
        bbox.xmin, bbox.ymin, bbox.xmax, bbox.ymax
    );
    for (svc, prefix, cell, lic, note) in [
        (
            DEM_SVC,
            format!("dem/{slug}/dem_10m"),
            10.0,
            DEM_LIC,
            "lidar DEM, 10 m nearest-neighbour",
        ),
        (
            DEM1_SVC,
            format!("dem/{slug}/dem1_10m"),
            10.0,
            DEM_LIC,
            "1st-generation lidar DEM (2008-2012), 10 m nearest-neighbour; fills 2nd-generation gaps",
        ),
        (
            D04_SVC,
            format!("mgs_statewide/{slug}/d04_bedrock_topo_30m"),
            30.0,
            MGS_LIC,
            "bedrock topography, values in FEET",
        ),
        (
            D03_SVC,
            format!("mgs_statewide/{slug}/d03_depth_to_bedrock_30m"),
            30.0,
            MGS_LIC,
            "depth to bedrock, values in FEET",
        ),
    ] {
        let clip = arcgis::Clip {
            service: svc,
            prefix: ctx.raw.join(prefix),
            bbox,
            cell,
            license: lic,
            note,
        };
        arcgis::fetch_clip(&ctx.http, &mut ctx.man, &clip, ctx.refresh)?;
    }
    ctx.man.save()?;

    if o.no_atlas {
        println!("  atlas archives skipped (--no-atlas)");
        return Ok(());
    }
    let idx = load_index(&ctx.raw, c)?;
    let zips: Vec<&Bitstream> = idx
        .items
        .iter()
        .flat_map(|i| &i.bitstreams)
        .filter(|b| b.name.to_ascii_lowercase().ends_with(".zip"))
        .collect();
    if zips.is_empty() {
        println!("  no atlas GIS archive (status {:?})", idx.status);
    }
    let dir = ctx.raw.join("atlas").join(&slug);
    for b in zips {
        atlas_zip(ctx, b, &dir, o).with_context(|| format!("{c}: {}", b.name))?;
        ctx.man.save()?;
    }
    Ok(())
}

fn atlas_zip(ctx: &mut Ctx, b: &Bitstream, dir: &Path, o: CountyOpts) -> Result<()> {
    let url = b.url();
    // Prefer a complete local copy of the archive if we already have one.
    let local = dir.join(&b.name);
    let local_ok = fs::metadata(&local)
        .map(|m| m.len() == b.size)
        .unwrap_or(false);
    let remote;
    let localf;
    let src: &dyn zipr::Source = if local_ok {
        localf = zipr::LocalFile::open(&local)?;
        &localf
    } else {
        remote = zipr::Remote::open(&ctx.http, &url)?;
        &remote
    };
    let arc = zipr::open(src)?;
    let stem = b.name.trim_end_matches(".zip").trim_end_matches(".ZIP");
    // Archives that already nest everything under "<stem>/" unpack into the county dir.
    let nested = arc
        .members
        .iter()
        .all(|m| m.name.starts_with(&format!("{stem}/")));
    let root = if nested {
        dir.to_path_buf()
    } else {
        dir.join(stem)
    };
    let keep: Vec<bool> = arc
        .members
        .iter()
        .map(|m| wanted_member(&m.name, o))
        .collect();
    let wanted: Vec<usize> = (0..arc.members.len()).filter(|&i| keep[i]).collect();
    let bytes: u64 = wanted.iter().map(|&i| arc.members[i].size).sum();
    let total: u64 = arc.members.iter().map(|m| m.size).sum();
    println!(
        "  {} ({:.0} MB zip{}): keeping {} of {} members, {:.0} of {:.0} MB",
        b.name,
        b.size as f64 / 1e6,
        if local_ok { ", local copy" } else { ", remote" },
        wanted.len(),
        arc.members.len(),
        bytes as f64 / 1e6,
        total as f64 / 1e6
    );
    let s = zipr::extract(src, &arc, &wanted, &root)?;
    println!(
        "    {} fetched ({:.1} MB), {} already current",
        s.fetched,
        s.fetched_bytes as f64 / 1e6,
        s.skipped
    );
    let listing = dir.join(format!("{}.members.tsv", b.name));
    let tsv = format!(
        "#root\t{}\n{}",
        util::rel(&ctx.raw, &root),
        zipr::listing_tsv(&arc, &keep)
    );
    util::write_atomic(&listing, tsv.as_bytes())?;
    let count = keep.iter().filter(|k| **k).count() as u64;
    let note = format!(
        "{count} of {} members extracted (CRC-32 verified) from {}; filter: {}",
        arc.members.len(),
        b.name,
        if o.atlas_all {
            "all"
        } else if o.quaternary_grids {
            "GIS data incl. Quaternary grids"
        } else {
            "GIS data excl. Quaternary grids"
        }
    );
    ctx.man
        .record_with(&listing, &url, CGA_LIC, &note, Some((count, bytes)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_handles() {
        for (link, want) in [
            ("https://hdl.handle.net/11299/256920", Some("11299/256920")),
            ("http://purl.umn.edu/116119", Some("11299/116119")),
            (
                "https://conservancy.umn.edu/handle/11299/58716/",
                Some("11299/58716"),
            ),
            (" ", None),
            ("https://example.org/atlas", None),
        ] {
            assert_eq!(handle_from_link(link).as_deref(), want, "{link}");
        }
    }

    #[test]
    fn member_filter() {
        let d = CountyOpts::default();
        let q = CountyOpts {
            quaternary_grids: true,
            ..d
        };
        // modern FGDB atlas
        assert!(wanted_member(
            "c55_dvd/spatial/Bedrock_topography.gdb/a00000009.gdbtable",
            d
        ));
        assert!(!wanted_member(
            "c55_dvd/spatial/Quaternary_grids.gdb/a00000009.gdbtable",
            d
        ));
        assert!(wanted_member(
            "c55_dvd/spatial/Quaternary_grids.gdb/a00000009.gdbtable",
            q
        ));
        assert!(wanted_member("c55_dvd/metadata/stratlist.pdf", d));
        assert!(!wanted_member("c55_dvd/metadata/thumbnails/x.png", d));
        assert!(!wanted_member("c55_dvd/plate_pdfs/plate_3.pdf", d));
        assert!(!wanted_member("c55_dvd/figures/pl3_text.pdf", d));
        assert!(!wanted_member("c55_dvd/c55cgaOtterTail10_7.mxd", d));
        assert!(!wanted_member("c57_dvd/spatial/Geopackage/x.gpkg", d));
        assert!(!wanted_member("c55_dvd/spatial/", d));
        // older shapefile / ArcInfo grid / e00 atlases
        assert!(wanted_member("c27/shapes/wells.shp", d));
        assert!(wanted_member("c27/grids/bdrktopo/w001001.adf", d));
        assert!(wanted_member("c27/grids/info/arc0001.dat", d));
        assert!(wanted_member("Goodhue_e00_output/geology.e00", d));
        assert!(wanted_member(
            "anything/at/all.mxd",
            CountyOpts {
                atlas_all: true,
                ..d
            }
        ));
    }
}
