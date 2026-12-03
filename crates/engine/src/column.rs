//! The bedrock column (spec §7, Approach A): every formation as a surface,
//! ordered by construction, cut by the bedrock surface.
//!
//! **Layer cake.** One well-sampled formation top is the *reference
//! surface* (Dakota: the Jordan Sandstone), interpolated as an elevation.
//! Every other formation top hangs from it by unit thicknesses: units below
//! subtract thicknesses going down, units above add them going up. A
//! thickness can be zero (a hurdle model for pinch-outs), never negative, so
//! tops can touch but never cross.
//!
//! **Erosion.** The cake describes the rock before the buried valleys were
//! cut. The kriged bedrock surface then removes everything above it: a unit is
//! present at a point where the bedrock surface is above its base, and its
//! visible top is the lower of its cake top and the bedrock surface. The
//! topmost remaining unit always reaches the bedrock surface.
//!
//! **Which picks are used.** A formation top is "covered" if another bedrock
//! unit lies above it in the well: that is the undisturbed cake top. The
//! first unit under the drift has an eroded top, so its thickness there is
//! only a lower bound; those are used only for units with too few complete
//! thicknesses (e.g. Galena and Cretaceous remnants in Dakota).

use crate::interp::{Fitted, Method, Pred};
use crate::surface::{Hurdle, MIN_THICKNESS_M, ThicknessObs};
use geo_core::package::{Intervals, Material, PickKind, Picks, Wells, pick_flag, well_flag};
use std::collections::BTreeMap;

/// Fewer complete thicknesses than this and eroded ones are added.
pub const MIN_FULL_THICKNESS: usize = 20;
/// Fewer covered reference tops than this and eroded ones are added.
pub const MIN_REFERENCE: usize = 30;

/// A formation top at a well (package coordinates, elevation in m).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TopObs {
    pub p: [f64; 2],
    pub elev: f64,
}

/// A logged bedrock interval with a single known unit, for checking which
/// unit the model puts at that depth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnitSample {
    pub p: [f64; 2],
    /// Ground (collar) elevation of the well.
    pub ground: f64,
    /// Elevation of the interval's midpoint.
    pub z: f64,
    pub unit: u8,
}

/// Everything the column is fitted to and checked against.
#[derive(Clone, Debug, Default)]
pub struct ColumnObs {
    pub units: usize,
    pub reference: usize,
    /// Reference-surface observations.
    pub ref_obs: Vec<TopObs>,
    /// Thickness observations per unit (empty for the bottom unit).
    pub thickness: Vec<Vec<ThicknessObs>>,
    /// True where a unit's thicknesses include eroded (lower-bound) ones.
    pub thickness_eroded: Vec<bool>,
    /// Covered (cake) tops per unit, for validation.
    pub covered_tops: Vec<Vec<TopObs>>,
    /// Logged bedrock intervals, for unit classification.
    pub samples: Vec<UnitSample>,
}

const BAD_WELL: u8 = pick_flag::OUT_OF_ORDER | pick_flag::LOC_POOR | pick_flag::ELEV_SUSPECT;

/// Gather the column's observations from a package (`units` = column length).
pub fn observations(units: usize, wells: &Wells, picks: &Picks, ivs: &Intervals) -> ColumnObs {
    let mut by_well: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (k, &w) in picks.well.iter().enumerate() {
        if picks.kind[k] == PickKind::Top as u8 && (picks.unit[k] as usize) < units {
            by_well.entry(w).or_default().push(k);
        }
    }
    let mut full: Vec<Vec<ThicknessObs>> = vec![Vec::new(); units];
    let mut eroded: Vec<Vec<ThicknessObs>> = vec![Vec::new(); units];
    let mut covered: Vec<Vec<TopObs>> = vec![Vec::new(); units];
    let mut surface: Vec<Vec<TopObs>> = vec![Vec::new(); units];
    for (&w, ks) in &by_well {
        if ks.iter().any(|&k| picks.flags[k] & BAD_WELL != 0) {
            continue;
        }
        let mut ks = ks.clone();
        ks.sort_by(|&a, &b| picks.depth[a].total_cmp(&picks.depth[b]));
        let w = w as usize;
        let p = [f64::from(wells.x[w]), f64::from(wells.y[w])];
        for (i, &k) in ks.iter().enumerate() {
            let u = picks.unit[k] as usize;
            let clean = picks.flags[k] == 0;
            let top = TopObs {
                p,
                elev: f64::from(picks.elev[k]),
            };
            if clean {
                if i == 0 {
                    surface[u].push(top);
                } else {
                    covered[u].push(top);
                }
            }
            let Some(&k2) = ks.get(i + 1) else { continue };
            let u2 = picks.unit[k2] as usize;
            if u2 <= u || !clean || picks.flags[k2] != 0 {
                continue;
            }
            let t = f64::from(picks.elev[k] - picks.elev[k2]);
            if t < 0.0 {
                continue;
            }
            let o = ThicknessObs { p, thickness: t };
            if i == 0 {
                eroded[u].push(o);
            } else {
                full[u].push(o);
            }
            // Units missing between two consecutive tops are absent here.
            for f in &mut full[u + 1..u2] {
                f.push(ThicknessObs { p, thickness: 0.0 });
            }
        }
    }
    let reference = (0..units).max_by_key(|&u| covered[u].len()).unwrap_or(0);
    let mut ref_obs = covered[reference].clone();
    if ref_obs.len() < MIN_REFERENCE {
        ref_obs.extend(surface[reference].iter().copied());
    }
    let mut thickness_eroded = vec![false; units];
    for u in 0..units {
        if full[u].len() < MIN_FULL_THICKNESS && !eroded[u].is_empty() {
            let e = std::mem::take(&mut eroded[u]);
            full[u].extend(e);
            thickness_eroded[u] = true;
        }
    }
    if let Some(last) = full.last_mut() {
        last.clear(); // the bottom unit has no base
    }

    // Logged bedrock intervals with one known unit, from wells we trust.
    let mut samples = Vec::new();
    let bad = well_flag::LOC_POOR | well_flag::ELEV_DISAGREE | well_flag::COLLAR_FROM_CWI;
    for w in 0..wells.len() {
        if wells.flags[w] & bad != 0 || wells.flags[w] & well_flag::STRAT_GEOLOGIST == 0 {
            continue;
        }
        let p = [f64::from(wells.x[w]), f64::from(wells.y[w])];
        for k in wells.intervals(w) {
            let u = ivs.unit[k];
            if ivs.material[k] != Material::Bedrock as u8
                || (u as usize) >= units
                || ivs.unit_lower[k] != u
                || ivs.bot[k].is_nan()
                || ivs.top[k].is_nan()
                || ivs.bot[k] <= ivs.top[k]
            {
                continue;
            }
            let mid = f64::from(ivs.top[k] + ivs.bot[k]) / 2.0;
            samples.push(UnitSample {
                p,
                ground: f64::from(wells.collar[w]),
                z: f64::from(wells.collar[w]) - mid,
                unit: u,
            });
        }
    }
    ColumnObs {
        units,
        reference,
        ref_obs,
        thickness: full,
        thickness_eroded,
        covered_tops: covered,
        samples,
    }
}

/// The fitted layer cake.
pub struct Column {
    pub units: usize,
    pub reference: usize,
    pub ref_surface: Fitted,
    /// Thickness model per unit (None for the bottom unit, or no data).
    pub thickness: Vec<Option<Hurdle>>,
    /// Per-unit factor applied to each top's variance (1 until calibrated).
    pub var_scale: Vec<f64>,
}

/// Mean and variance of a unit's thickness at a point.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Thick {
    pub mean: f64,
    pub var: f64,
}

impl Column {
    /// Fit to the observations whose locations pass `keep` (for cross-validation).
    pub fn fit(method: &Method, obs: &ColumnObs, keep: impl Fn([f64; 2]) -> bool) -> Self {
        let rp: Vec<[f64; 2]> = obs
            .ref_obs
            .iter()
            .filter(|o| keep(o.p))
            .map(|o| o.p)
            .collect();
        let rv: Vec<f64> = obs
            .ref_obs
            .iter()
            .filter(|o| keep(o.p))
            .map(|o| o.elev)
            .collect();
        let thickness = obs
            .thickness
            .iter()
            .map(|t| {
                let t: Vec<ThicknessObs> = t.iter().filter(|o| keep(o.p)).copied().collect();
                (!t.is_empty()).then(|| Hurdle::fit(method, &t))
            })
            .collect();
        Self {
            units: obs.units,
            reference: obs.reference,
            ref_surface: method.fit(&rp, &rv),
            thickness,
            var_scale: vec![1.0; obs.units],
        }
    }

    pub fn thickness_at(&self, u: usize, p: [f64; 2]) -> Thick {
        let Some(h) = self.thickness.get(u).and_then(|h| h.as_ref()) else {
            return Thick::default();
        };
        let t = h.predict(p);
        Thick {
            mean: t.thickness,
            var: t.var,
        }
    }

    /// Cake tops (mean, variance) of every unit at a point.
    pub fn tops(&self, p: [f64; 2]) -> Vec<Pred> {
        let r = self.ref_surface.predict(p);
        let th: Vec<Thick> = (0..self.units).map(|u| self.thickness_at(u, p)).collect();
        let mut tops = stack(self.reference, r, &th);
        for (t, s) in tops.iter_mut().zip(&self.var_scale) {
            t.var *= s;
        }
        tops
    }

    /// Fit and calibrate: each unit's top variance is scaled by the mean
    /// squared standardised error of its covered tops in an inner blocked
    /// cross-validation on the same (kept) data. The raw variances assume
    /// the reference and thickness errors are independent; they aren't (a
    /// mis-logged contact shifts a top and the thickness above it in
    /// opposite directions), so the raw bands are too wide above the
    /// reference and too narrow below it.
    pub fn fit_calibrated(
        method: &Method,
        obs: &ColumnObs,
        keep: impl Fn([f64; 2]) -> bool + Sync,
        block: f64,
        folds: usize,
        seed: u64,
    ) -> Self {
        let mut sse = vec![0.0; obs.units];
        let mut cnt = vec![0usize; obs.units];
        let inner = |p: [f64; 2]| crate::cv::block_fold(p, block, folds, seed ^ 0x5EED);
        for g in 0..folds {
            let c = Column::fit(method, obs, |p| keep(p) && inner(p) != g);
            for (u, tops) in obs.covered_tops.iter().enumerate() {
                let test: Vec<&TopObs> = tops
                    .iter()
                    .filter(|o| keep(o.p) && inner(o.p) == g)
                    .collect();
                let z: Vec<f64> = crate::cv::par_map(test.len(), |i| {
                    let t = c.tops(test[i].p)[u];
                    (t.mean - test[i].elev).powi(2) / t.var.max(1e-6)
                });
                sse[u] += z.iter().filter(|v| v.is_finite()).sum::<f64>();
                cnt[u] += z.iter().filter(|v| v.is_finite()).count();
            }
        }
        let mut c = Column::fit(method, obs, &keep);
        for u in 0..obs.units {
            // Too few checks to trust: leave the variance alone.
            if cnt[u] >= 10 {
                c.var_scale[u] = (sse[u] / cnt[u] as f64).clamp(0.02, 50.0);
            }
        }
        c
    }
}

/// Hang every unit's top from the reference top by thicknesses. Variances
/// add along the chain (thickness errors treated as independent).
pub fn stack(reference: usize, r: Pred, th: &[Thick]) -> Vec<Pred> {
    let n = th.len();
    let var = |v: f64| if v.is_finite() { v } else { 0.0 };
    let mut tops = vec![
        Pred {
            mean: f64::NAN,
            var: f64::NAN
        };
        n
    ];
    tops[reference] = Pred {
        mean: r.mean,
        var: var(r.var),
    };
    for u in reference + 1..n {
        let a = tops[u - 1];
        tops[u] = Pred {
            mean: a.mean - th[u - 1].mean,
            var: a.var + var(th[u - 1].var),
        };
    }
    for u in (0..reference).rev() {
        let b = tops[u + 1];
        tops[u] = Pred {
            mean: b.mean + th[u].mean,
            var: b.var + var(th[u].var),
        };
    }
    tops
}

/// The unit at elevation `z` below a bedrock surface at `bedrock`, given the
/// cake tops; None above the bedrock surface (in the drift).
pub fn unit_at(tops: &[Pred], bedrock: f64, z: f64) -> Option<usize> {
    if z > bedrock {
        return None;
    }
    // The deepest unit whose cake top is at or above z; the top unit extends
    // up to the bedrock surface.
    let mut u = 0;
    for (k, t) in tops.iter().enumerate() {
        if t.mean >= z {
            u = k;
        } else {
            break;
        }
    }
    Some(u)
}

/// Visible (eroded) top and base of unit `u` under a bedrock surface:
/// None where the unit has been eroded away entirely.
pub fn visible(tops: &[Pred], bedrock: f64, u: usize) -> Option<(f64, f64)> {
    let top = if u == 0 {
        bedrock
    } else {
        tops[u].mean.min(bedrock)
    };
    let base = tops.get(u + 1).map_or(f64::NEG_INFINITY, |t| t.mean);
    (top > base && base < bedrock).then_some((top, base.min(top)))
}

/// Blocked cross-validation of every unit's buried (cake) top with the
/// calibrated column: per unit, the metrics of predicted minus observed top.
pub fn cross_validate(
    method: &Method,
    obs: &ColumnObs,
    block: f64,
    folds: usize,
    seed: u64,
) -> Vec<crate::cv::Metrics> {
    let fold = |p: [f64; 2]| crate::cv::block_fold(p, block, folds, seed);
    let mut err: Vec<(Vec<f64>, Vec<f64>)> = vec![(Vec::new(), Vec::new()); obs.units];
    for f in 0..folds {
        let c = Column::fit_calibrated(method, obs, |p| fold(p) != f, block, folds, seed);
        for (u, tops) in obs.covered_tops.iter().enumerate() {
            let test: Vec<&TopObs> = tops.iter().filter(|o| fold(o.p) == f).collect();
            let preds = crate::cv::par_map(test.len(), |i| c.tops(test[i].p)[u]);
            for (o, p) in test.iter().zip(preds) {
                err[u].0.push(p.mean - o.elev);
                err[u].1.push(p.var);
            }
        }
    }
    err.iter().map(|(e, v)| crate::cv::metrics(e, v)).collect()
}

/// Presence threshold, re-exported for callers that classify thickness.
pub const PRESENT_M: f64 = MIN_THICKNESS_M;

#[cfg(test)]
mod tests {
    use super::*;

    fn p(mean: f64) -> Pred {
        Pred { mean, var: 1.0 }
    }

    #[test]
    fn stacking_orders_tops_both_ways_from_the_reference() {
        let th = [
            Thick {
                mean: 10.0,
                var: 4.0,
            },
            Thick {
                mean: 0.0,
                var: 0.0,
            },
            Thick {
                mean: 25.0,
                var: 9.0,
            },
            Thick::default(),
        ];
        let tops = stack(
            2,
            Pred {
                mean: 100.0,
                var: 1.0,
            },
            &th,
        );
        let m: Vec<f64> = tops.iter().map(|t| t.mean).collect();
        assert_eq!(m, vec![110.0, 100.0, 100.0, 75.0]);
        let v: Vec<f64> = tops.iter().map(|t| t.var).collect();
        assert_eq!(v, vec![5.0, 1.0, 1.0, 10.0]);
        assert!(m.windows(2).all(|w| w[0] >= w[1]));
    }

    #[test]
    fn erosion_and_unit_lookup() {
        // Cake tops: A 200, B 180, C 150, D 120 (bottom unit, no base).
        let tops = vec![p(200.0), p(180.0), p(150.0), p(120.0)];
        // Bedrock surface at 170 m: A is eroded away, B's top is cut to 170.
        assert_eq!(unit_at(&tops, 170.0, 175.0), None);
        assert_eq!(unit_at(&tops, 170.0, 165.0), Some(1));
        assert_eq!(unit_at(&tops, 170.0, 130.0), Some(2));
        assert_eq!(unit_at(&tops, 170.0, -50.0), Some(3));
        assert_eq!(visible(&tops, 170.0, 1), Some((170.0, 150.0)));
        assert_eq!(visible(&tops, 170.0, 3), Some((120.0, f64::NEG_INFINITY)));
        // A survives only as the topmost unit up to a higher bedrock surface.
        assert_eq!(visible(&tops, 190.0, 0), Some((190.0, 180.0)));
        // A buried valley down to 140 m removes A and B and part of C.
        assert_eq!(visible(&tops, 140.0, 1), None);
        assert_eq!(visible(&tops, 140.0, 2), Some((140.0, 120.0)));
        // The top unit reaches the bedrock surface even above its cake top.
        assert_eq!(unit_at(&tops, 230.0, 220.0), Some(0));
    }
}
