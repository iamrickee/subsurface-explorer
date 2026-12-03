//! The bedrock surface: which picks it is fitted to, the default model, and
//! its cross-validation. Shared by `validate`, `ingest bake` and the app so
//! they all use the same definitions.

use crate::cv::{self, Metrics};
use crate::interp::{Method, merge_colocated};
use crate::surface::DepthSurface;
use geo_core::package::{BEDROCK_TOP, PickKind, Picks, Wells, pick_flag};

/// A bedrock observation at a (merged) well location, package coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Obs {
    pub p: [f64; 2],
    /// Depth below the collar, metres (for `Below`: the bottom of the hole).
    pub depth: f64,
    /// Collar (ground) elevation, metres.
    pub ground: f64,
}

impl Obs {
    pub fn elev(&self) -> f64 {
        self.ground - self.depth
    }
}

/// Wells whose location or collar elevation is suspect don't constrain anything.
const QUALITY: u8 = pick_flag::LOC_POOR | pick_flag::ELEV_SUSPECT;

/// Clean bedrock tops (no quality flag at all), merged within 1 m, and
/// "bedrock is deeper than here" constraints from good-location wells.
pub fn observations(wells: &Wells, picks: &Picks) -> (Vec<Obs>, Vec<Obs>) {
    let (mut tops, mut below) = (Vec::new(), Vec::new());
    for k in 0..picks.len() {
        if picks.unit[k] != BEDROCK_TOP {
            continue;
        }
        let w = picks.well[k] as usize;
        let o = Obs {
            p: [f64::from(wells.x[w]), f64::from(wells.y[w])],
            depth: f64::from(picks.depth[k]),
            ground: f64::from(wells.collar[w]),
        };
        if picks.kind[k] == PickKind::Top as u8 && picks.flags[k] == 0 {
            tops.push(o);
        } else if picks.kind[k] == PickKind::Below as u8 && picks.flags[k] & QUALITY == 0 {
            below.push(o);
        }
    }
    (merge(&tops), below)
}

pub fn merge(obs: &[Obs]) -> Vec<Obs> {
    let pts: Vec<[f64; 2]> = obs.iter().map(|o| o.p).collect();
    let d: Vec<f64> = obs.iter().map(|o| o.depth).collect();
    let g: Vec<f64> = obs.iter().map(|o| o.ground).collect();
    let (p, d) = merge_colocated(&pts, &d, 1.0);
    let (_, g) = merge_colocated(&pts, &g, 1.0);
    p.into_iter()
        .zip(d)
        .zip(g)
        .map(|((p, depth), ground)| Obs { p, depth, ground })
        .collect()
}

/// The default model: ordinary kriging of depth below ground over the 24
/// nearest wells. Universal kriging's drift extrapolates badly into gaps,
/// and anisotropy didn't help on Dakota (docs/VALIDATION.md).
pub fn default_method() -> Method {
    Method::Kriging {
        k: 24,
        anisotropy: false,
        drift: false,
    }
}

/// Block size and folds used for the headline cross-validation.
pub const CV_BLOCK_M: f64 = 5000.0;
pub const CV_FOLDS: usize = 5;
pub const CV_SEED: u64 = 20261203;

/// Fit the depth-below-ground surface to observations.
pub fn fit(method: &Method, obs: &[Obs]) -> DepthSurface {
    let p: Vec<[f64; 2]> = obs.iter().map(|o| o.p).collect();
    let d: Vec<f64> = obs.iter().map(|o| o.depth).collect();
    DepthSurface::fit(method, &p, &d)
}

/// Blocked cross-validation of bedrock elevation for the depth formulation.
pub fn cross_validate(obs: &[Obs], method: &Method, block: Option<f64>, seed: u64) -> Metrics {
    let pts: Vec<[f64; 2]> = obs.iter().map(|o| o.p).collect();
    let fold = cv::folds(&pts, block, CV_FOLDS, seed);
    let preds = cv::run(
        &fold,
        CV_FOLDS,
        |train| {
            let t: Vec<Obs> = train.iter().map(|&i| obs[i]).collect();
            fit(method, &t)
        },
        |s, i| {
            let p = s.elev(obs[i].p, obs[i].ground);
            (p.mean, p.var)
        },
    );
    let err: Vec<f64> = preds.iter().zip(obs).map(|(p, o)| p.0 - o.elev()).collect();
    let var: Vec<f64> = preds.iter().map(|p| p.1).collect();
    cv::metrics(&err, &var)
}
