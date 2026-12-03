//! Reading the County Well Index CSV tables (`c5ix` wells, `c5st` logs).
//! Field meanings are in docs/DATA_NOTES.md §2.

use anyhow::{Context, Result, anyhow};
use geo_core::Bbox;
use std::collections::HashMap;
use std::path::Path;

pub const FT: f64 = 0.3048;

/// One well from `c5ix`, units as in CWI (feet).
#[derive(Clone, Debug)]
pub struct Well {
    pub relateid: u32,
    pub county_c: u8,
    pub x: f64,
    pub y: f64,
    /// Feet; NaN if missing or zero.
    pub elevation_ft: f64,
    pub elev_mc: String,
    pub gcm_code: String,
    pub strat_mc: String,
    pub use_c: String,
    /// Feet; the deeper of drilled and completed depth (logs run to the drilled
    /// depth even when the well was backfilled).
    pub depth_ft: f64,
    pub depth2bdrk_ft: f64,
}

/// One logged interval from `c5st`, depths in feet below the surface.
#[derive(Clone, Debug)]
pub struct Interval {
    pub top_ft: f64,
    pub bot_ft: f64,
    pub strat: String,
    pub lith: String,
    pub desc: String,
}

fn reader(path: &Path) -> Result<csv::Reader<std::fs::File>> {
    csv::ReaderBuilder::new()
        .flexible(false)
        .from_path(path)
        .with_context(|| format!("opening {}", path.display()))
}

/// Column positions by header name (the first header carries a UTF-8 BOM).
fn columns(rdr: &mut csv::Reader<std::fs::File>, want: &[&str]) -> Result<Vec<usize>> {
    let h = rdr.headers()?.clone();
    want.iter()
        .map(|w| {
            h.iter()
                .position(|c| c.trim_start_matches('\u{feff}') == *w)
                .ok_or_else(|| anyhow!("column {w} not found"))
        })
        .collect()
}

fn num(s: &str) -> f64 {
    s.trim().parse::<f64>().unwrap_or(f64::NAN)
}

/// Wells whose coordinates fall in `bbox`.
pub fn wells_in(dir: &Path, bbox: &Bbox) -> Result<Vec<Well>> {
    let path = dir.join("c5ix.csv");
    let mut rdr = reader(&path)?;
    let c = columns(
        &mut rdr,
        &[
            "relateid",
            "county_c",
            "utme",
            "utmn",
            "elevation",
            "elev_mc",
            "gcm_code",
            "strat_mc",
            "use_c",
            "depth_drll",
            "depth_comp",
            "depth2bdrk",
        ],
    )?;
    let mut out = Vec::new();
    for (line, rec) in rdr.records().enumerate() {
        let r = rec.with_context(|| format!("{} record {}", path.display(), line + 2))?;
        let (x, y) = (num(&r[c[2]]), num(&r[c[3]]));
        if !(x >= bbox.xmin && x < bbox.xmax && y >= bbox.ymin && y < bbox.ymax) {
            continue;
        }
        let relateid = r[c[0]]
            .trim()
            .parse::<u32>()
            .with_context(|| format!("relateid {:?}", &r[c[0]]))?;
        let elev = num(&r[c[4]]);
        let (drll, comp) = (num(&r[c[9]]), num(&r[c[10]]));
        out.push(Well {
            relateid,
            county_c: r[c[1]].trim().parse().unwrap_or(0),
            x,
            y,
            elevation_ft: if elev > 0.0 { elev } else { f64::NAN },
            elev_mc: r[c[5]].trim().to_string(),
            gcm_code: r[c[6]].trim().to_string(),
            strat_mc: r[c[7]].trim().to_string(),
            use_c: r[c[8]].trim().to_string(),
            depth_ft: if drll.max(comp) > 0.0 {
                drll.max(comp)
            } else {
                f64::NAN
            },
            depth2bdrk_ft: num(&r[c[11]]),
        });
    }
    Ok(out)
}

/// Logged intervals for the given wells, in file order.
pub fn intervals_for(dir: &Path, ids: &HashMap<u32, usize>) -> Result<Vec<(usize, Interval)>> {
    let path = dir.join("c5st.csv");
    let mut rdr = reader(&path)?;
    let c = columns(
        &mut rdr,
        &[
            "relateid",
            "depth_top",
            "depth_bot",
            "drllr_desc",
            "strat",
            "lith_prim",
        ],
    )?;
    let mut out = Vec::new();
    for (line, rec) in rdr.records().enumerate() {
        let r = rec.with_context(|| format!("{} record {}", path.display(), line + 2))?;
        let Ok(id) = r[c[0]].trim().parse::<u32>() else {
            continue;
        };
        let Some(&k) = ids.get(&id) else {
            continue;
        };
        out.push((
            k,
            Interval {
                top_ft: num(&r[c[1]]),
                bot_ft: num(&r[c[2]]),
                desc: r[c[3]].trim().to_string(),
                strat: r[c[4]].trim().to_string(),
                lith: r[c[5]].trim().to_string(),
            },
        ));
    }
    Ok(out)
}

/// Collar elevation tolerance (metres) for flagging DEM disagreement, by
/// CWI elevation method: lidar and survey should agree closely; topographic
/// map and coarse-DEM elevations carry ±5 ft or worse (DATA_NOTES §2).
pub fn elev_tolerance_m(elev_mc: &str) -> f64 {
    match elev_mc {
        "L1" | "L2" | "L3" | "S" => 1.0,
        "T3" => 2.0,
        _ => 3.0,
    }
}

/// Location good to roughly 25 m or better: GPS (not the 100 m SA-on
/// averages) or map digitizing at 1:24k or larger. Everything else (G6A,
/// SPL "capture method unknown", PQ6 section centroids, UNK, blank) is
/// flagged (DATA_NOTES §2).
pub fn location_good(gcm_code: &str) -> bool {
    matches!(gcm_code, "DS1" | "DS2" | "G6O" | "G3" | "G" | "I" | "A")
}

/// Stratigraphy interpreted by a geologist rather than copied from the
/// driller's log alone (`strat_mc` "D" or blank).
pub fn geologist_strat(strat_mc: &str) -> bool {
    !matches!(strat_mc, "" | "D")
}
