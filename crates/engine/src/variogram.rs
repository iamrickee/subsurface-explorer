//! Variograms: the empirical semivariance of the data and a fitted model.
//!
//! Model: γ(h) = nugget + psill · (1 − ρ(h′)), where h′ is the separation
//! after the geometric-anisotropy transform (distance along the major axis,
//! with the minor axis stretched by 1/ratio), and ρ is a spherical,
//! exponential or Gaussian correlation with *practical* range `range` (where
//! the correlation has dropped to ~5 %, or exactly 0 for spherical).
//!
//! Fitting is weighted least squares on binned semivariances with weights
//! N(h)/γ̂(h)² (pairs per bin over the squared estimate, so short, well-populated
//! lags dominate). For a fixed family, range and anisotropy the nugget and
//! partial sill enter linearly, so they are solved in closed form (with
//! non-negativity) while the range and anisotropy are searched on a grid.

use crate::rng::Rng;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Family {
    Spherical,
    Exponential,
    Gaussian,
}

impl Family {
    pub const ALL: [Family; 3] = [Family::Spherical, Family::Exponential, Family::Gaussian];

    /// Parse the `Debug` name ("Spherical", "Exponential", "Gaussian").
    pub fn from_name(s: &str) -> Option<Family> {
        Family::ALL.into_iter().find(|f| format!("{f:?}") == s)
    }

    /// Correlation at distance `h` for practical range `a`.
    pub fn rho(self, h: f64, a: f64) -> f64 {
        let r = h / a.max(1e-12);
        match self {
            Family::Spherical => {
                if r >= 1.0 {
                    0.0
                } else {
                    1.0 - 1.5 * r + 0.5 * r * r * r
                }
            }
            Family::Exponential => (-3.0 * r).exp(),
            Family::Gaussian => (-3.0 * r * r).exp(),
        }
    }
}

/// Geometric anisotropy: the direction of greatest continuity and how much
/// shorter the range is across it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Anisotropy {
    /// Azimuth of the major axis, degrees clockwise from north (0–180).
    pub azimuth: f64,
    /// Minor range / major range, in (0, 1].
    pub ratio: f64,
}

impl Anisotropy {
    pub const NONE: Anisotropy = Anisotropy {
        azimuth: 0.0,
        ratio: 1.0,
    };

    /// Coordinates in which the model is isotropic (x along the major axis,
    /// y across it stretched by 1/ratio).
    pub fn transform(&self, p: [f64; 2]) -> [f64; 2] {
        if self.ratio >= 1.0 {
            return p;
        }
        let t = self.azimuth.to_radians();
        let (s, c) = t.sin_cos();
        // Major axis unit vector (east, north) = (sin t, cos t).
        [p[0] * s + p[1] * c, (p[0] * c - p[1] * s) / self.ratio]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Model {
    pub family: Family,
    pub nugget: f64,
    pub psill: f64,
    /// Practical range along the major axis, metres.
    pub range: f64,
    pub aniso: Anisotropy,
}

impl Model {
    pub fn sill(&self) -> f64 {
        self.nugget + self.psill
    }

    /// Semivariance at transformed distance `h` (> 0).
    pub fn gamma(&self, h: f64) -> f64 {
        if h <= 0.0 {
            0.0
        } else {
            self.nugget + self.psill * (1.0 - self.family.rho(h, self.range))
        }
    }

    /// Covariance of the *signal* (nugget excluded) at transformed distance `h`.
    pub fn cov(&self, h: f64) -> f64 {
        self.psill * self.family.rho(h, self.range)
    }
}

/// Binned semivariances, optionally for one direction.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Empirical {
    /// Mean separation of the pairs in each bin, metres.
    pub lag: Vec<f64>,
    pub gamma: Vec<f64>,
    pub pairs: Vec<u64>,
    /// Azimuth of the direction (degrees from north), for directional variograms.
    pub azimuth: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct FitOptions {
    /// Largest separation considered; default a third of the data's diagonal.
    pub max_lag: Option<f64>,
    pub bins: usize,
    /// Subsample to at most this many points for the pair loop.
    pub max_points: usize,
    pub anisotropy: bool,
    /// Only consider anisotropy with at least this many points: directional
    /// variograms from fewer are too noisy (with Otter Tail's 69 bedrock
    /// wells they produced badly calibrated fits; docs/VALIDATION.md).
    pub min_points_anisotropy: usize,
    pub seed: u64,
}

impl Default for FitOptions {
    fn default() -> Self {
        Self {
            max_lag: None,
            bins: 15,
            max_points: 2500,
            anisotropy: true,
            min_points_anisotropy: 300,
            seed: 1,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Fit {
    pub model: Model,
    pub omni: Empirical,
    /// Directional variograms at 0°, 45°, 90° and 135° (±22.5°).
    pub directional: Vec<Empirical>,
    /// Weighted misfit of the chosen model (on the bins it was fitted to).
    pub misfit: f64,
}

const DIRECTIONS: [f64; 4] = [0.0, 45.0, 90.0, 135.0];

/// Binned semivariances: omnidirectional and four directional fans.
pub fn empirical(
    pts: &[[f64; 2]],
    vals: &[f64],
    max_lag: f64,
    bins: usize,
) -> (Empirical, Vec<Empirical>) {
    let w = max_lag / bins as f64;
    let new = |az: Option<f64>| (vec![0.0; bins], vec![0.0; bins], vec![0u64; bins], az);
    let mut omni = new(None);
    let mut dirs: Vec<_> = DIRECTIONS.iter().map(|&d| new(Some(d))).collect();
    let max2 = max_lag * max_lag;
    for i in 0..pts.len() {
        for j in i + 1..pts.len() {
            let (dx, dy) = (pts[j][0] - pts[i][0], pts[j][1] - pts[i][1]);
            let h2 = dx * dx + dy * dy;
            if h2 >= max2 || h2 <= 0.0 {
                continue;
            }
            let h = h2.sqrt();
            let b = ((h / w) as usize).min(bins - 1);
            let g = 0.5 * (vals[i] - vals[j]).powi(2);
            omni.0[b] += h;
            omni.1[b] += g;
            omni.2[b] += 1;
            // Azimuth of the pair (clockwise from north), folded into [0, 180).
            let az = dx.atan2(dy).to_degrees().rem_euclid(180.0);
            let k = ((az + 22.5) / 45.0) as usize % 4;
            dirs[k].0[b] += h;
            dirs[k].1[b] += g;
            dirs[k].2[b] += 1;
        }
    }
    let finish = |(sh, sg, n, az): (Vec<f64>, Vec<f64>, Vec<u64>, Option<f64>)| {
        let mut e = Empirical {
            azimuth: az,
            ..Default::default()
        };
        for b in 0..bins {
            if n[b] >= 10 {
                e.lag.push(sh[b] / n[b] as f64);
                e.gamma.push(sg[b] / n[b] as f64);
                e.pairs.push(n[b]);
            }
        }
        e
    };
    (finish(omni), dirs.into_iter().map(finish).collect())
}

/// Weighted LS for nugget and partial sill given the model shape `f` at each
/// bin (f = 1 − ρ). Returns (nugget, psill, weighted SSE).
fn linear_fit(f: &[f64], g: &[f64], w: &[f64]) -> (f64, f64, f64) {
    let (mut sw, mut sf, mut sg, mut sff, mut sfg) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for i in 0..f.len() {
        sw += w[i];
        sf += w[i] * f[i];
        sg += w[i] * g[i];
        sff += w[i] * f[i] * f[i];
        sfg += w[i] * f[i] * g[i];
    }
    let det = sw * sff - sf * sf;
    let (mut c0, mut c1) = if det.abs() > 1e-300 {
        ((sg * sff - sf * sfg) / det, (sw * sfg - sf * sg) / det)
    } else {
        (sg / sw.max(1e-300), 0.0)
    };
    if c0 < 0.0 {
        c0 = 0.0;
        c1 = if sff > 0.0 { (sfg / sff).max(0.0) } else { 0.0 };
    }
    if c1 < 0.0 {
        c1 = 0.0;
        c0 = (sg / sw.max(1e-300)).max(0.0);
    }
    let sse = (0..f.len())
        .map(|i| w[i] * (g[i] - c0 - c1 * f[i]).powi(2))
        .sum();
    (c0, c1, sse)
}

fn weights(e: &Empirical) -> Vec<f64> {
    let gmax = e.gamma.iter().cloned().fold(0.0, f64::max).max(1e-12);
    e.gamma
        .iter()
        .zip(&e.pairs)
        .map(|(&g, &n)| n as f64 / g.max(gmax * 1e-3).powi(2))
        .collect()
}

/// Fit a variogram model to scattered data.
pub fn fit(pts: &[[f64; 2]], vals: &[f64], opt: &FitOptions) -> Fit {
    assert_eq!(pts.len(), vals.len());
    // Subsample for the O(n²) pair loop.
    let (sp, sv): (Vec<[f64; 2]>, Vec<f64>) = if pts.len() > opt.max_points {
        let mut idx: Vec<usize> = (0..pts.len()).collect();
        Rng::new(opt.seed).shuffle(&mut idx);
        idx.truncate(opt.max_points);
        (
            idx.iter().map(|&i| pts[i]).collect(),
            idx.iter().map(|&i| vals[i]).collect(),
        )
    } else {
        (pts.to_vec(), vals.to_vec())
    };
    let mean = sv.iter().sum::<f64>() / sv.len().max(1) as f64;
    let var = sv.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / sv.len().max(1) as f64;
    let max_lag = opt.max_lag.unwrap_or_else(|| {
        let (mut b0, mut b1) = ([f64::MAX; 2], [f64::MIN; 2]);
        for p in &sp {
            for k in 0..2 {
                b0[k] = b0[k].min(p[k]);
                b1[k] = b1[k].max(p[k]);
            }
        }
        ((b1[0] - b0[0]).hypot(b1[1] - b0[1]) / 3.0).max(1.0)
    });
    let (omni, directional) = empirical(&sp, &sv, max_lag, opt.bins.max(3));
    let fallback = Model {
        family: Family::Exponential,
        nugget: 0.0,
        psill: var,
        range: max_lag / 2.0,
        aniso: Anisotropy::NONE,
    };
    if omni.lag.len() < 3 || var <= 0.0 {
        return Fit {
            model: fallback,
            omni,
            directional,
            misfit: f64::NAN,
        };
    }
    let ranges: Vec<f64> = (0..48)
        .map(|i| max_lag / 40.0 * (120.0f64).powf(i as f64 / 47.0))
        .collect();

    // Isotropic fit on the omnidirectional bins.
    let w = weights(&omni);
    let mut best = (f64::INFINITY, fallback);
    for fam in Family::ALL {
        for &a in &ranges {
            let f: Vec<f64> = omni.lag.iter().map(|&h| 1.0 - fam.rho(h, a)).collect();
            let (c0, c1, sse) = linear_fit(&f, &omni.gamma, &w);
            if sse < best.0 {
                best = (
                    sse,
                    Model {
                        family: fam,
                        nugget: c0,
                        psill: c1,
                        range: a,
                        aniso: Anisotropy::NONE,
                    },
                );
            }
        }
    }
    let (mut misfit, mut model) = best;

    // Anisotropy: refit the family's range on the directional bins over a grid
    // of azimuths and ratios; keep it only if it fits clearly better than the
    // isotropic model on those same bins.
    if opt.anisotropy
        && pts.len() >= opt.min_points_anisotropy
        && directional.iter().all(|d| d.lag.len() >= 3)
    {
        let (mut f_all, mut g_all, mut w_all, mut dir_all) = (vec![], vec![], vec![], vec![]);
        for d in &directional {
            let w = weights(d);
            for i in 0..d.lag.len() {
                g_all.push(d.gamma[i]);
                w_all.push(w[i]);
                f_all.push(d.lag[i]);
                dir_all.push(d.azimuth.unwrap());
            }
        }
        let eval = |fam: Family, a: f64, an: Anisotropy| {
            let f: Vec<f64> = f_all
                .iter()
                .zip(&dir_all)
                .map(|(&h, &az)| {
                    let t = az.to_radians();
                    let p = an.transform([h * t.sin(), h * t.cos()]);
                    1.0 - fam.rho(p[0].hypot(p[1]), a)
                })
                .collect();
            linear_fit(&f, &g_all, &w_all)
        };
        let iso = ranges
            .iter()
            .map(|&a| (eval(model.family, a, Anisotropy::NONE), a))
            .min_by(|x, y| x.0.2.total_cmp(&y.0.2))
            .unwrap();
        let mut best_an = (iso.0.2, None);
        for az in (0..180).step_by(15) {
            for ratio in [0.8, 0.65, 0.5, 0.4, 0.3] {
                let an = Anisotropy {
                    azimuth: az as f64,
                    ratio,
                };
                for &a in &ranges {
                    let (c0, c1, sse) = eval(model.family, a, an);
                    if sse < best_an.0 {
                        best_an = (sse, Some((c0, c1, a, an)));
                    }
                }
            }
        }
        if let Some((c0, c1, a, an)) = best_an.1
            && best_an.0 < 0.85 * iso.0.2
        {
            model = Model {
                family: model.family,
                nugget: c0,
                psill: c1,
                range: a,
                aniso: an,
            };
            misfit = best_an.0;
        }
    }
    Fit {
        model,
        omni,
        directional,
        misfit,
    }
}

/// Fit nugget, partial sill, range and family to one binned semivariance
/// curve (e.g. a down-hole or a same-elevation variogram), by the same
/// weighted least squares as [`fit`]. None with fewer than three bins.
pub fn fit_curve(e: &Empirical) -> Option<Model> {
    if e.lag.len() < 3 {
        return None;
    }
    let max_lag = e.lag.iter().cloned().fold(0.0, f64::max).max(1e-9);
    let w = weights(e);
    let mut best: Option<(f64, Model)> = None;
    for fam in Family::ALL {
        for i in 0..48 {
            let a = max_lag / 40.0 * (120.0f64).powf(f64::from(i) / 47.0);
            let f: Vec<f64> = e.lag.iter().map(|&h| 1.0 - fam.rho(h, a)).collect();
            let (c0, c1, sse) = linear_fit(&f, &e.gamma, &w);
            if best.as_ref().is_none_or(|b| sse < b.0) {
                best = Some((
                    sse,
                    Model {
                        family: fam,
                        nugget: c0,
                        psill: c1,
                        range: a,
                        aniso: Anisotropy::NONE,
                    },
                ));
            }
        }
    }
    best.map(|b| b.1)
}

/// Binned semivariance from (lag, squared-difference / 2) pairs.
pub fn bin_pairs(pairs: impl Iterator<Item = (f64, f64)>, max_lag: f64, bins: usize) -> Empirical {
    let w = max_lag / bins as f64;
    let (mut sh, mut sg, mut n) = (vec![0.0; bins], vec![0.0; bins], vec![0u64; bins]);
    for (h, g) in pairs {
        if h <= 0.0 || h >= max_lag {
            continue;
        }
        let b = ((h / w) as usize).min(bins - 1);
        sh[b] += h;
        sg[b] += g;
        n[b] += 1;
    }
    let mut e = Empirical::default();
    for b in 0..bins {
        if n[b] >= 10 {
            e.lag.push(sh[b] / n[b] as f64);
            e.gamma.push(sg[b] / n[b] as f64);
            e.pairs.push(n[b]);
        }
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_have_their_practical_ranges() {
        for f in Family::ALL {
            assert_eq!(f.rho(0.0, 100.0), 1.0);
            assert!(f.rho(100.0, 100.0) < 0.06, "{f:?}");
            assert!(f.rho(50.0, 100.0) > f.rho(80.0, 100.0));
        }
        assert_eq!(Family::Spherical.rho(150.0, 100.0), 0.0);
    }

    #[test]
    fn anisotropy_transform_stretches_the_minor_axis() {
        // Major axis pointing north-east.
        let an = Anisotropy {
            azimuth: 45.0,
            ratio: 0.5,
        };
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let along = an.transform([s * 100.0, s * 100.0]);
        let across = an.transform([s * 100.0, -s * 100.0]);
        assert!((along[0].hypot(along[1]) - 100.0).abs() < 1e-9);
        assert!((across[0].hypot(across[1]) - 200.0).abs() < 1e-9);
    }

    #[test]
    fn fits_a_known_model() {
        // Values on a dense line with an exactly exponential variogram are
        // hard to make; instead check the WLS core: an exact model curve.
        let fam = Family::Exponential;
        let lag: Vec<f64> = (1..20).map(|i| i as f64 * 50.0).collect();
        let g: Vec<f64> = lag
            .iter()
            .map(|&h| 2.0 + 10.0 * (1.0 - fam.rho(h, 600.0)))
            .collect();
        let f: Vec<f64> = lag.iter().map(|&h| 1.0 - fam.rho(h, 600.0)).collect();
        let w = vec![1.0; lag.len()];
        let (c0, c1, sse) = linear_fit(&f, &g, &w);
        assert!((c0 - 2.0).abs() < 1e-9 && (c1 - 10.0).abs() < 1e-9 && sse < 1e-12);
    }
}
