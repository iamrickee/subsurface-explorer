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

/// Standard normal density and distribution function.
pub fn norm_pdf(x: f64) -> f64 {
    (-0.5 * x * x).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

pub fn norm_cdf(x: f64) -> f64 {
    0.5 * erfc(-x / std::f64::consts::SQRT_2)
}

/// Complementary error function (Numerical Recipes' Chebyshev fit, |error| < 1.2e-7).
fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let r = t
        * (-z * z - 1.265_512_23
            + t * (1.000_023_68
                + t * (0.374_091_96
                    + t * (0.096_784_18
                        + t * (-0.186_288_06
                            + t * (0.278_868_07
                                + t * (-1.135_203_98
                                    + t * (1.488_515_87
                                        + t * (-0.822_152_23 + t * 0.170_872_77)))))))))
            .exp();
    if x >= 0.0 { r } else { 2.0 - r }
}

/// A constraint is used when the tops-only model gives at least this chance
/// that bedrock is shallower than the bottom of the hole.
pub const CENSORED_MIN_P: f64 = 0.05;

/// How the "bedrock is deeper than here" wells were used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CensoredUse {
    pub constraints: usize,
    /// Constraints the tops-only model found informative (imputed).
    pub imputed: usize,
}

/// Bedrock depth from tops *and* "deeper than here" constraints.
///
/// The variogram is fitted to the tops only. Kriging the tops gives a mean
/// μ and predictive sd σ at each constraint (depth > d). Where
/// P(D < d) ≥ 5 %, the constraint becomes a pseudo-observation at the mean
/// of the truncated normal, E[D | D > d] = μ + σ·φ(α)/(1 − Φ(α)) with
/// α = (d − μ)/σ. The surface is then kriged from tops and pseudo-observations
/// together. Only ordinary or universal kriging supply σ; other methods
/// ignore the constraints.
pub fn fit_censored(method: &Method, tops: &[Obs], below: &[Obs]) -> (DepthSurface, CensoredUse) {
    fit_censored_p(method, tops, below, CENSORED_MIN_P)
}

/// [`fit_censored`] with the threshold as a parameter (for sensitivity checks).
pub fn fit_censored_p(
    method: &Method,
    tops: &[Obs],
    below: &[Obs],
    min_p: f64,
) -> (DepthSurface, CensoredUse) {
    use crate::interp::{Fitted, Kriging};
    let base = fit(method, tops);
    let mut usage = CensoredUse {
        constraints: below.len(),
        imputed: 0,
    };
    let (Method::Kriging { k, drift, .. }, Some(model)) = (method, base.fit.model().copied())
    else {
        return (base, usage);
    };
    let pseudo: Vec<Option<([f64; 2], f64, f64)>> = crate::cv::par_map(below.len(), |i| {
        let o = below[i];
        let p = base.fit.predict(o.p);
        let sd = p.var.sqrt();
        if sd.is_nan() || sd <= 0.0 {
            return None;
        }
        let a = (o.depth - p.mean) / sd;
        let tail = 1.0 - norm_cdf(a);
        if 1.0 - tail < min_p {
            return None;
        }
        // Mills ratio; for large α the tail is ~0 and E[D | D > d] → d.
        let lam = if tail > 1e-12 { norm_pdf(a) / tail } else { a };
        // Mean and variance of the truncated normal: the pseudo-observation
        // and how sure it is.
        let mean = (p.mean + sd * lam).max(o.depth);
        let var = (sd * sd * (1.0 + a * lam - lam * lam)).max(1e-4 * sd * sd);
        Some((o.p, mean, var))
    });
    // Tops keep the nugget; pseudo-observations carry their own variance.
    // A pseudo-observation within 1 m of a top (or another one) is dropped.
    let tree = crate::kdtree::KdTree::new(&tops.iter().map(|o| o.p).collect::<Vec<_>>());
    let (mut pts, mut d, mut noise): (Vec<[f64; 2]>, Vec<f64>, Vec<f64>) = (
        tops.iter().map(|o| o.p).collect(),
        tops.iter().map(|o| o.depth).collect(),
        vec![model.nugget; tops.len()],
    );
    let mut seen = std::collections::HashSet::new();
    let mut nb = Vec::new();
    for (p, mean, var) in pseudo.into_iter().flatten() {
        tree.nearest(p, 1, &mut nb);
        let key = (p[0].round() as i64, p[1].round() as i64);
        if nb.first().is_some_and(|e| e.1 < 1.0) || !seen.insert(key) {
            continue;
        }
        pts.push(p);
        d.push(mean);
        noise.push(var);
        usage.imputed += 1;
    }
    let s = DepthSurface {
        fit: Fitted::Kriging(Kriging::with_noise(&pts, &d, noise, model, *k, *drift)),
    };
    (s, usage)
}

/// Blocked cross-validation of the bedrock surface with consistent block
/// folds for tops and constraints. Returns held-out-top metrics and the share
/// of held-out constraints the surface violates.
pub fn cross_validate_with_constraints(
    tops: &[Obs],
    below: &[Obs],
    method: &Method,
    use_constraints: bool,
    block: f64,
    seed: u64,
) -> (Metrics, f64) {
    let fold = |p: [f64; 2]| cv::block_fold(p, block, CV_FOLDS, seed);
    let (mut err, mut var, mut viol, mut n) = (Vec::new(), Vec::new(), 0usize, 0usize);
    for f in 0..CV_FOLDS {
        let tr_t: Vec<Obs> = tops.iter().filter(|o| fold(o.p) != f).copied().collect();
        let tr_b: Vec<Obs> = below.iter().filter(|o| fold(o.p) != f).copied().collect();
        let s = if use_constraints {
            fit_censored(method, &tr_t, &tr_b).0
        } else {
            fit(method, &tr_t)
        };
        let te: Vec<&Obs> = tops.iter().filter(|o| fold(o.p) == f).collect();
        for (o, p) in te
            .iter()
            .zip(cv::par_map(te.len(), |i| s.elev(te[i].p, te[i].ground)))
        {
            err.push(p.mean - o.elev());
            var.push(p.var);
        }
        let tb: Vec<&Obs> = below.iter().filter(|o| fold(o.p) == f).collect();
        for (o, d) in tb
            .iter()
            .zip(cv::par_map(tb.len(), |i| s.depth(tb[i].p).mean))
        {
            n += 1;
            viol += usize::from(d < o.depth);
        }
    }
    (cv::metrics(&err, &var), viol as f64 / n.max(1) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_functions() {
        assert!((norm_cdf(0.0) - 0.5).abs() < 1e-7);
        assert!((norm_cdf(1.959_964) - 0.975).abs() < 1e-6);
        assert!((norm_cdf(-1.644_854) - 0.05).abs() < 1e-6);
        assert!((norm_pdf(0.0) - 0.398_942_28).abs() < 1e-8);
    }

    #[test]
    fn constraints_push_the_surface_down_where_it_violates_them() {
        // A smooth, spatially structured bedrock depth (20 ± 8 m) sampled on
        // a grid of tops with a 2 km gap; in the gap, ten holes never reached
        // bedrock at 40 m.
        let truth = |p: [f64; 2]| 20.0 + 8.0 * (p[0] / 1500.0).sin() * (p[1] / 1800.0).cos();
        let mut tops = Vec::new();
        for i in 0..40 {
            for j in 0..12 {
                let p = [i as f64 * 250.0, j as f64 * 250.0 - 1500.0];
                if (p[0] - 4450.0).abs() < 1000.0 && p[1].abs() < 1000.0 {
                    continue;
                }
                tops.push(Obs {
                    p,
                    depth: truth(p),
                    ground: 300.0,
                });
            }
        }
        let below: Vec<Obs> = (0..10)
            .map(|i| Obs {
                p: [4000.0 + i as f64 * 100.0, 0.0],
                depth: 40.0,
                ground: 300.0,
            })
            .collect();
        let m = default_method();
        let plain = fit(&m, &tops);
        let (cens, used) = fit_censored(&m, &tops, &below);
        assert_eq!(used.constraints, 10);
        assert!(used.imputed >= 8, "{used:?}");
        let q = [4450.0, 0.0];
        assert!(plain.depth(q).mean < 32.0, "{}", plain.depth(q).mean);
        assert!(cens.depth(q).mean > 38.0, "{}", cens.depth(q).mean);
        // Far from the constraints nothing changes much.
        let far = [500.0, 1250.0];
        assert!((cens.depth(far).mean - plain.depth(far).mean).abs() < 1.0);
    }
}
