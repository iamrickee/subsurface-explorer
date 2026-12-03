//! Glacial sediment texture: the probability that the sediment at a point is
//! sand and gravel (aquifer material) rather than clay, silt or till.
//!
//! Driller logs say "sand", "clay", "till"… interval by interval. Those
//! intervals are sampled every 2 m as 0/1 indicators (coarse = 1) at
//! (x, y, elevation), and P(coarse) is interpolated in 3D. Glacial layers are
//! far more continuous sideways than up and down, so distances use an
//! anisotropy measured from the data: the range of the down-hole indicator
//! variogram against the range between wells at the same elevation. One metre
//! vertically then counts as `ratio` metres horizontally.
//!
//! This is a probability, not a layer: lenses of sand in till are real but
//! rarely traceable from well to well, so the model presents its uncertainty
//! (spec §13) instead of drawing confident sand bodies.

use crate::cv::{self, par_map};
use crate::kdtree::KdTree;
use crate::linalg;
use crate::rng::Rng;
use crate::variogram::{self, Model};
use geo_core::package::{Intervals, Material, Wells, well_flag};
use serde::Serialize;

/// Sampling interval down each log, metres.
pub const STEP_M: f64 = 2.0;
/// Neighbours per prediction.
pub const K: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// x, y (package coordinates) and elevation.
    pub p: [f64; 3],
    pub coarse: bool,
}

/// Coarse/fine samples every `STEP_M` down the logs of wells with good
/// locations and elevations. Intervals of unknown texture, organic or fill
/// are left out.
pub fn samples(wells: &Wells, ivs: &Intervals) -> Vec<Sample> {
    let bad = well_flag::LOC_POOR | well_flag::ELEV_DISAGREE | well_flag::COLLAR_FROM_CWI;
    let mut out = Vec::new();
    for w in 0..wells.len() {
        if wells.flags[w] & bad != 0 {
            continue;
        }
        let (x, y, g) = (
            f64::from(wells.x[w]),
            f64::from(wells.y[w]),
            f64::from(wells.collar[w]),
        );
        for k in wells.intervals(w) {
            let coarse = match Material::from_u8(ivs.material[k]) {
                Some(Material::Coarse) => true,
                Some(Material::Fine) => false,
                _ => continue,
            };
            let (t, b) = (f64::from(ivs.top[k]), f64::from(ivs.bot[k]));
            if b.is_nan() || t.is_nan() || b <= t {
                continue;
            }
            // Midpoints of STEP_M slices; at least one sample per interval.
            let n = ((b - t) / STEP_M).round().max(1.0) as usize;
            for i in 0..n {
                let d = t + (b - t) * (i as f64 + 0.5) / n as f64;
                out.push(Sample {
                    p: [x, y, g - d],
                    coarse,
                });
            }
        }
    }
    out
}

/// The fitted 3D structure.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Structure {
    /// Down-hole indicator variogram.
    pub vertical: Model,
    /// Same-elevation (±1 m) indicator variogram between wells.
    pub horizontal: Model,
    /// Horizontal metres equivalent to one vertical metre.
    pub ratio: f64,
}

/// Measure vertical and horizontal continuity from the samples.
pub fn structure(s: &[Sample], seed: u64) -> Option<Structure> {
    let ind = |a: &Sample| f64::from(u8::from(a.coarse));
    // Down-hole: consecutive runs of samples share x, y.
    let mut vpairs = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let mut j = i;
        while j < s.len() && s[j].p[0] == s[i].p[0] && s[j].p[1] == s[i].p[1] {
            j += 1;
        }
        for a in i..j {
            for b in a + 1..j.min(a + 40) {
                vpairs.push((
                    (s[a].p[2] - s[b].p[2]).abs(),
                    0.5 * (ind(&s[a]) - ind(&s[b])).powi(2),
                ));
            }
        }
        i = j;
    }
    let vertical = variogram::fit_curve(&variogram::bin_pairs(vpairs.into_iter(), 40.0, 20))?;
    // Between wells at about the same elevation, from a seeded subsample.
    let mut idx: Vec<usize> = (0..s.len()).collect();
    Rng::new(seed).shuffle(&mut idx);
    idx.truncate(6000);
    let mut hpairs = Vec::new();
    for (n, &a) in idx.iter().enumerate() {
        for &b in &idx[n + 1..] {
            let (pa, pb) = (s[a].p, s[b].p);
            if (pa[2] - pb[2]).abs() > 1.0 || (pa[0] == pb[0] && pa[1] == pb[1]) {
                continue;
            }
            let h = (pa[0] - pb[0]).hypot(pa[1] - pb[1]);
            hpairs.push((h, 0.5 * (ind(&s[a]) - ind(&s[b])).powi(2)));
        }
    }
    let horizontal = variogram::fit_curve(&variogram::bin_pairs(hpairs.into_iter(), 6000.0, 20))?;
    let ratio = (horizontal.range / vertical.range.max(0.5)).clamp(10.0, 2000.0);
    Some(Structure {
        vertical,
        horizontal,
        ratio,
    })
}

fn transform(p: [f64; 3], ratio: f64) -> [f64; 3] {
    [p[0], p[1], p[2] * ratio]
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub enum TexMethod {
    /// The training share of coarse samples everywhere.
    Proportion,
    /// The nearest sample (anisotropic distance).
    Nearest,
    /// Inverse-distance weighting of the `K` nearest (anisotropic distance).
    Idw,
    /// Local ordinary indicator kriging in the anisotropic metric.
    Kriging,
}

impl TexMethod {
    pub fn name(self) -> &'static str {
        match self {
            TexMethod::Proportion => "overall proportion",
            TexMethod::Nearest => "nearest sample",
            TexMethod::Idw => "IDW (24 samples, 3D)",
            TexMethod::Kriging => "indicator kriging (24 samples, 3D)",
        }
    }
}

/// A fitted texture model: P(coarse) anywhere in the drift.
pub struct TextureModel {
    pub method: TexMethod,
    pub structure: Structure,
    tree: KdTree<3>,
    vals: Vec<f64>,
    pub proportion: f64,
    /// Calibration: predictions are pulled towards `proportion` by this
    /// factor (1 = as interpolated).
    pub shrink: f64,
}

impl TextureModel {
    pub fn fit(method: TexMethod, s: &[Sample], structure: Structure) -> Self {
        let pts: Vec<[f64; 3]> = s.iter().map(|x| transform(x.p, structure.ratio)).collect();
        let vals: Vec<f64> = s.iter().map(|x| f64::from(u8::from(x.coarse))).collect();
        let proportion = vals.iter().sum::<f64>() / vals.len().max(1) as f64;
        Self {
            method,
            structure,
            tree: KdTree::new(&pts),
            vals,
            proportion,
            shrink: 1.0,
        }
    }

    /// Fit, then calibrate: an inner blocked cross-validation on the same
    /// samples finds the factor `λ` that best maps the interpolated
    /// probability onto the observed shares, P' = q + λ (P − q) with q the
    /// overall proportion (least squares, so it minimises the Brier score).
    /// Interpolated indicators are overconfident: samples from the same well
    /// agree with each other more than with the next well.
    pub fn fit_calibrated(
        method: TexMethod,
        s: &[Sample],
        st: Structure,
        block: f64,
        seed: u64,
    ) -> Self {
        const INNER: usize = 3;
        let fold = |p: [f64; 3]| cv::block_fold([p[0], p[1]], block, INNER, seed ^ 0xCA1B);
        let (mut num, mut den) = (0.0, 0.0);
        for f in 0..INNER {
            let train: Vec<Sample> = s.iter().filter(|x| fold(x.p) != f).copied().collect();
            let test: Vec<&Sample> = s.iter().filter(|x| fold(x.p) == f).step_by(4).collect();
            if train.is_empty() || test.is_empty() {
                continue;
            }
            let m = TextureModel::fit(method, &train, st);
            let q = m.proportion;
            let preds = par_map(test.len(), |i| m.p_coarse(test[i].p));
            for (x, p) in test.iter().zip(preds) {
                let y = f64::from(u8::from(x.coarse));
                num += (p - q) * (y - q);
                den += (p - q).powi(2);
            }
        }
        let mut m = TextureModel::fit(method, s, st);
        if den > 0.0 {
            m.shrink = (num / den).clamp(0.0, 1.0);
        }
        m
    }

    /// Probability of sand and gravel at x, y (package coordinates), elevation z.
    pub fn p_coarse(&self, p: [f64; 3]) -> f64 {
        let raw = self.p_raw(p);
        self.proportion + self.shrink * (raw - self.proportion)
    }

    fn p_raw(&self, p: [f64; 3]) -> f64 {
        let q = transform(p, self.structure.ratio);
        match self.method {
            TexMethod::Proportion => self.proportion,
            TexMethod::Nearest => {
                let mut nb = Vec::with_capacity(1);
                self.tree.nearest(q, 1, &mut nb);
                nb.first().map_or(self.proportion, |e| self.vals[e.0])
            }
            TexMethod::Idw => {
                let mut nb = Vec::with_capacity(K);
                self.tree.nearest(q, K, &mut nb);
                if nb.is_empty() {
                    return self.proportion;
                }
                if nb[0].1 < 1e-9 {
                    return self.vals[nb[0].0];
                }
                let (mut sw, mut sv) = (0.0, 0.0);
                for &(i, d2) in &nb {
                    sw += 1.0 / d2;
                    sv += self.vals[i] / d2;
                }
                sv / sw
            }
            TexMethod::Kriging => self.krige(q),
        }
    }

    fn krige(&self, q: [f64; 3]) -> f64 {
        let m = &self.structure.horizontal;
        let mut nb = Vec::with_capacity(K);
        self.tree.nearest(q, K, &mut nb);
        let k = nb.len();
        if k < 2 || m.psill <= 0.0 {
            return self.proportion;
        }
        let n = k + 1;
        let mut a = vec![0.0; n * n];
        let mut b = vec![0.0; n];
        for (r, &(i, d2)) in nb.iter().enumerate() {
            let pi = self.tree.point(i);
            for (c, &(j, _)) in nb.iter().enumerate().skip(r) {
                let v = if r == c {
                    m.sill()
                } else {
                    let pj = self.tree.point(j);
                    let d = ((pi[0] - pj[0]).powi(2)
                        + (pi[1] - pj[1]).powi(2)
                        + (pi[2] - pj[2]).powi(2))
                    .sqrt();
                    m.cov(d)
                };
                a[r * n + c] = v;
                a[c * n + r] = v;
            }
            a[r * n + k] = 1.0;
            a[k * n + r] = 1.0;
            b[r] = m.cov(d2.sqrt());
        }
        b[k] = 1.0;
        if linalg::solve(&mut a, &mut b, n).is_none() {
            return nb.iter().map(|e| self.vals[e.0]).sum::<f64>() / k as f64;
        }
        let est: f64 = (0..k).map(|r| b[r] * self.vals[nb[r].0]).sum();
        est.clamp(0.0, 1.0)
    }
}

/// Reliability: per tenth of predicted probability, the mean prediction and
/// the observed share of coarse samples.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Reliability {
    pub predicted: Vec<f64>,
    pub observed: Vec<f64>,
    pub count: Vec<usize>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TexScore {
    pub n: usize,
    /// Mean squared error of the probability (lower is better).
    pub brier: f64,
    /// 1 − brier / brier of the training proportion (higher is better).
    pub skill: f64,
    /// Share classified right at P ≥ 0.5.
    pub accuracy: f64,
    /// Mean calibration factor over the folds (1 if uncalibrated).
    pub shrink: f64,
    pub reliability: Reliability,
}

/// Blocked cross-validation (whole wells held out in blocks of `block` m).
/// The structure is re-measured on each training set.
pub fn cross_validate(
    s: &[Sample],
    method: TexMethod,
    calibrate: bool,
    block: f64,
    folds: usize,
    seed: u64,
) -> TexScore {
    let fold = |p: [f64; 3]| cv::block_fold([p[0], p[1]], block, folds, seed);
    let (mut se, mut se0, mut right, mut n) = (0.0, 0.0, 0usize, 0usize);
    let mut rel = (vec![0.0; 10], vec![0.0; 10], vec![0usize; 10]);
    let mut shrink_sum = 0.0;
    for f in 0..folds {
        let train: Vec<Sample> = s.iter().filter(|x| fold(x.p) != f).copied().collect();
        let test: Vec<&Sample> = s.iter().filter(|x| fold(x.p) == f).collect();
        if train.is_empty() || test.is_empty() {
            continue;
        }
        let Some(st) = structure(&train, seed) else {
            continue;
        };
        let m = if calibrate {
            TextureModel::fit_calibrated(method, &train, st, block, seed)
        } else {
            TextureModel::fit(method, &train, st)
        };
        shrink_sum += m.shrink;
        let prop = m.proportion;
        let preds = par_map(test.len(), |i| m.p_coarse(test[i].p));
        for (x, p) in test.iter().zip(preds) {
            let y = f64::from(u8::from(x.coarse));
            se += (p - y).powi(2);
            se0 += (prop - y).powi(2);
            right += usize::from((p >= 0.5) == x.coarse);
            n += 1;
            let b = ((p * 10.0) as usize).min(9);
            rel.0[b] += p;
            rel.1[b] += y;
            rel.2[b] += 1;
        }
    }
    let nn = n.max(1) as f64;
    TexScore {
        n,
        brier: se / nn,
        skill: 1.0 - se / se0.max(1e-12),
        accuracy: right as f64 / nn,
        shrink: shrink_sum / folds as f64,
        reliability: Reliability {
            predicted: (0..10).map(|b| rel.0[b] / rel.2[b].max(1) as f64).collect(),
            observed: (0..10).map(|b| rel.1[b] / rel.2[b].max(1) as f64).collect(),
            count: rel.2,
        },
    }
}

impl TextureModel {
    /// Rebuild a model from stored parameters (no refitting): what the app
    /// does with a package's `texture_model`.
    pub fn with_parameters(method: TexMethod, s: &[Sample], st: Structure, shrink: f64) -> Self {
        let mut m = TextureModel::fit(method, s, st);
        m.shrink = shrink;
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variogram::{Anisotropy, Family};

    /// Gently undulating layers: 6 m sand over 6 m clay, repeating, whose
    /// boundaries rise and fall by 4 m over a few km.
    fn truth(p: [f64; 3]) -> bool {
        let shift = 4.0 * (p[0] / 1500.0).sin() * (p[1] / 2100.0).cos();
        (((p[2] + shift) / 6.0).floor() as i64).rem_euclid(2) == 0
    }

    /// Wells on a 300 m grid logging those layers, with 5 % of the calls wrong.
    fn layered() -> Vec<Sample> {
        let mut r = Rng::new(11);
        let mut s = Vec::new();
        for i in 0..20 {
            for j in 0..20 {
                let (x, y) = (i as f64 * 300.0, j as f64 * 300.0);
                for d in 0..30 {
                    let p = [x, y, 300.0 - (d as f64 + 0.5) * 2.0];
                    s.push(Sample {
                        p,
                        coarse: truth(p) ^ (r.uniform() < 0.05),
                    });
                }
            }
        }
        s
    }

    #[test]
    fn layers_are_found_long_sideways_and_short_vertically() {
        let s = layered();
        let st = structure(&s, 1).unwrap();
        assert!(st.vertical.range < 20.0, "{st:?}");
        assert!(st.ratio > 50.0, "{st:?}");
        // Between wells, kriging calls the true layer far better than chance,
        // and better than the nearest sample.
        let mut r = Rng::new(3);
        let pts: Vec<[f64; 3]> = (0..2000)
            .map(|_| {
                [
                    600.0 + r.uniform() * 4500.0,
                    600.0 + r.uniform() * 4500.0,
                    245.0 + r.uniform() * 50.0,
                ]
            })
            .collect();
        let score = |meth| {
            let m = TextureModel::fit(meth, &s, st);
            pts.iter()
                .filter(|&&p| (m.p_coarse(p) >= 0.5) == truth(p))
                .count() as f64
                / pts.len() as f64
        };
        let (k, nn) = (score(TexMethod::Kriging), score(TexMethod::Nearest));
        assert!(k > 0.85 && k >= nn, "kriging {k:.3}, nearest {nn:.3}");
    }

    #[test]
    fn probabilities_stay_in_range() {
        let st = Structure {
            vertical: Model {
                family: Family::Exponential,
                nugget: 0.05,
                psill: 0.2,
                range: 10.0,
                aniso: Anisotropy::NONE,
            },
            horizontal: Model {
                family: Family::Exponential,
                nugget: 0.05,
                psill: 0.2,
                range: 2000.0,
                aniso: Anisotropy::NONE,
            },
            ratio: 200.0,
        };
        let mut r = Rng::new(5);
        let s: Vec<Sample> = (0..3000)
            .map(|_| Sample {
                p: [
                    r.uniform() * 5000.0,
                    r.uniform() * 5000.0,
                    250.0 + r.uniform() * 50.0,
                ],
                coarse: r.uniform() < 0.4,
            })
            .collect();
        for meth in [
            TexMethod::Proportion,
            TexMethod::Nearest,
            TexMethod::Idw,
            TexMethod::Kriging,
        ] {
            let m = TextureModel::fit(meth, &s, st);
            for _ in 0..200 {
                let p = m.p_coarse([
                    r.uniform() * 6000.0,
                    r.uniform() * 6000.0,
                    240.0 + r.uniform() * 70.0,
                ]);
                assert!((0.0..=1.0).contains(&p), "{meth:?}: {p}");
            }
        }
    }
}
