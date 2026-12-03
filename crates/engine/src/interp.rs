//! Interpolators for scattered values: nearest neighbour and inverse-distance
//! weighting (the baselines the model has to beat) and local ordinary
//! kriging with a fitted variogram.
//!
//! Kriging treats the nugget as measurement noise: the estimate is of the
//! smooth surface (so a baked grid has no bull's-eyes at wells), and
//! [`Pred::var`] is the variance of a *new observation* at that point
//! (surface error variance + nugget), which is what held-out wells test.

use crate::kdtree::KdTree;
use crate::linalg;
use crate::variogram::{self, FitOptions, Model};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pred {
    pub mean: f64,
    /// Predictive variance of an observation here; NaN if the method has none.
    pub var: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Method {
    /// Value of the nearest observation.
    Nearest,
    /// Inverse-distance weighting over the `k` nearest, weights 1/d^power.
    Idw { power: f64, k: usize },
    /// Local kriging over the `k` nearest (in the variogram's anisotropic
    /// metric), with a variogram fitted to the training data. With `drift`,
    /// universal kriging with a local linear trend (exact on planes; the
    /// variogram is then fitted to residuals from a least-squares plane);
    /// without, ordinary kriging (locally constant mean).
    Kriging {
        k: usize,
        anisotropy: bool,
        drift: bool,
    },
}

impl Method {
    pub fn name(&self) -> String {
        match self {
            Method::Nearest => "nearest well".into(),
            Method::Idw { power, k } => format!("IDW (power {power}, {k} wells)"),
            Method::Kriging {
                k,
                anisotropy,
                drift,
            } => format!(
                "{} kriging ({k} wells{})",
                if *drift { "universal" } else { "ordinary" },
                if *anisotropy { ", anisotropic" } else { "" }
            ),
        }
    }

    pub fn fit(&self, pts: &[[f64; 2]], vals: &[f64]) -> Fitted {
        match self {
            Method::Nearest => Fitted::Idw(Idw::new(pts, vals, 2.0, 1)),
            Method::Idw { power, k } => Fitted::Idw(Idw::new(pts, vals, *power, *k)),
            Method::Kriging {
                k,
                anisotropy,
                drift,
            } => {
                let opt = FitOptions {
                    anisotropy: *anisotropy,
                    ..Default::default()
                };
                let resid: Vec<f64> = match (*drift, crate::surface::fit_plane(pts, vals)) {
                    (true, Some(c)) => pts
                        .iter()
                        .zip(vals)
                        .map(|(p, v)| v - c[0] - c[1] * p[0] - c[2] * p[1])
                        .collect(),
                    _ => vals.to_vec(),
                };
                let f = variogram::fit(pts, &resid, &opt);
                Fitted::Kriging(Kriging::new(pts, vals, f.model, *k, *drift))
            }
        }
    }
}

pub enum Fitted {
    Idw(Idw),
    Kriging(Kriging),
}

impl Fitted {
    pub fn predict(&self, p: [f64; 2]) -> Pred {
        match self {
            Fitted::Idw(m) => m.predict(p),
            Fitted::Kriging(m) => m.predict(p),
        }
    }

    pub fn model(&self) -> Option<&Model> {
        match self {
            Fitted::Kriging(k) => Some(&k.model),
            _ => None,
        }
    }
}

pub struct Idw {
    tree: KdTree,
    vals: Vec<f64>,
    power: f64,
    k: usize,
}

impl Idw {
    pub fn new(pts: &[[f64; 2]], vals: &[f64], power: f64, k: usize) -> Self {
        Self {
            tree: KdTree::new(pts),
            vals: vals.to_vec(),
            power,
            k: k.max(1),
        }
    }

    pub fn predict(&self, p: [f64; 2]) -> Pred {
        let mut nb = Vec::with_capacity(self.k);
        self.tree.nearest(p, self.k, &mut nb);
        if nb.is_empty() {
            return Pred {
                mean: f64::NAN,
                var: f64::NAN,
            };
        }
        if nb[0].1 < 1e-12 || self.k == 1 {
            return Pred {
                mean: self.vals[nb[0].0],
                var: f64::NAN,
            };
        }
        let (mut sw, mut sv) = (0.0, 0.0);
        for &(i, d2) in &nb {
            let w = d2.powf(-self.power / 2.0);
            sw += w;
            sv += w * self.vals[i];
        }
        Pred {
            mean: sv / sw,
            var: f64::NAN,
        }
    }
}

pub struct Kriging {
    pub model: Model,
    /// Tree over the anisotropy-transformed coordinates.
    tree: KdTree,
    vals: Vec<f64>,
    k: usize,
    /// Universal kriging with a local linear drift.
    drift: bool,
    /// Predictions that fell back to the local mean (system unsolvable even
    /// with jitter), for diagnostics.
    pub fallbacks: std::sync::atomic::AtomicUsize,
    /// Per-observation error variance (the nugget unless set by
    /// [`Kriging::with_noise`]).
    noise: Option<Vec<f64>>,
}

impl Kriging {
    pub fn new(pts: &[[f64; 2]], vals: &[f64], model: Model, k: usize, drift: bool) -> Self {
        let tp: Vec<[f64; 2]> = pts.iter().map(|&p| model.aniso.transform(p)).collect();
        let mut model = model;
        if drift && model.psill <= 1e-12 * model.sill().max(1.0) {
            // Residuals from the plane are ~zero (the data *is* a plane). The
            // drift still determines the estimate, and the weights don't depend
            // on the covariance's scale, so any proper model will do.
            model.psill = 1.0;
            model.range = model.range.max(1.0);
        }
        Self {
            model,
            tree: KdTree::new(&tp),
            vals: vals.to_vec(),
            k: k.max(1),
            drift,
            fallbacks: Default::default(),
            noise: None,
        }
    }

    /// Like [`Kriging::new`], but each observation has its own error variance
    /// instead of the model's nugget (e.g. pseudo-observations imputed from
    /// inequality constraints, which are more or less certain than a log).
    pub fn with_noise(
        pts: &[[f64; 2]],
        vals: &[f64],
        noise: Vec<f64>,
        model: Model,
        k: usize,
        drift: bool,
    ) -> Self {
        assert_eq!(noise.len(), pts.len());
        let mut s = Self::new(pts, vals, model, k, drift);
        s.noise = Some(noise);
        s
    }

    pub fn predict(&self, p: [f64; 2]) -> Pred {
        let q = self.model.aniso.transform(p);
        let mut nb = Vec::with_capacity(self.k);
        self.tree.nearest(q, self.k, &mut nb);
        let m = nb.len();
        if m == 0 {
            return Pred {
                mean: f64::NAN,
                var: f64::NAN,
            };
        }
        let local_mean = nb.iter().map(|&(i, _)| self.vals[i]).sum::<f64>() / m as f64;
        let fallback = Pred {
            mean: local_mean,
            var: self.model.sill(),
        };
        // Degenerate model (constant data) or too few neighbours: local mean.
        let nd = if self.drift && m >= 6 { 3 } else { 1 };
        if self.model.psill <= 1e-12 * self.model.sill().max(1.0) || m == 1 {
            return fallback;
        }
        // Drift terms in coordinates centred on the target, scaled by the
        // neighbourhood radius to keep the system well conditioned.
        let scale = nb[m - 1].1.sqrt().max(1.0);
        let n = m + nd;
        let mut a = vec![0.0; n * n];
        let mut b = vec![0.0; n];
        for (r, &(i, d2)) in nb.iter().enumerate() {
            let pi = self.tree.point(i);
            for (c, &(j, _)) in nb.iter().enumerate().skip(r) {
                let v = if r == c {
                    self.model.psill + self.noise.as_ref().map_or(self.model.nugget, |n| n[i])
                } else {
                    let pj = self.tree.point(j);
                    self.model.cov((pi[0] - pj[0]).hypot(pi[1] - pj[1]))
                };
                a[r * n + c] = v;
                a[c * n + r] = v;
            }
            let f = [1.0, (pi[0] - q[0]) / scale, (pi[1] - q[1]) / scale];
            for d in 0..nd {
                a[r * n + m + d] = f[d];
                a[(m + d) * n + r] = f[d];
            }
            b[r] = self.model.cov(d2.sqrt());
        }
        // Drift at the target: (1, 0, 0) in centred coordinates.
        b[m] = 1.0;
        let c0 = b.clone();
        // Smooth, long-range models (Gaussian with no nugget) make the system
        // nearly singular; retry with a little jitter on the diagonal before
        // giving up (it acts like a tiny nugget, so estimates barely change).
        let a0 = a.clone();
        let mut solved = linalg::solve(&mut a, &mut b, n).is_some();
        for jitter in [1e-9, 1e-6, 1e-3] {
            if solved {
                break;
            }
            a.copy_from_slice(&a0);
            b.copy_from_slice(&c0);
            for r in 0..m {
                a[r * n + r] += jitter * self.model.sill();
            }
            solved = linalg::solve(&mut a, &mut b, n).is_some();
        }
        if !solved {
            self.fallbacks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return fallback;
        }
        let mean = (0..m).map(|r| b[r] * self.vals[nb[r].0]).sum::<f64>();
        // σ² = C(0) − λᵀc₀ − μᵀf₀, with f₀ = (1, 0, 0).
        let surface_var =
            (self.model.psill - (0..m).map(|r| b[r] * c0[r]).sum::<f64>() - b[m]).max(0.0);
        Pred {
            mean,
            var: surface_var + self.model.nugget,
        }
    }
}

/// Average observations closer together than `tol` (same well logged twice,
/// wells drilled side by side). Coincident points make kriging singular, and
/// leaving them in would let cross-validation "predict" a well from its twin.
pub fn merge_colocated(pts: &[[f64; 2]], vals: &[f64], tol: f64) -> (Vec<[f64; 2]>, Vec<f64>) {
    use std::collections::HashMap;
    let mut cells: HashMap<(i64, i64), (f64, f64, f64, usize)> = HashMap::new();
    let mut order = Vec::new();
    for (p, &v) in pts.iter().zip(vals) {
        let key = ((p[0] / tol).round() as i64, (p[1] / tol).round() as i64);
        let e = cells.entry(key).or_insert_with(|| {
            order.push(key);
            (0.0, 0.0, 0.0, 0)
        });
        e.0 += p[0];
        e.1 += p[1];
        e.2 += v;
        e.3 += 1;
    }
    order
        .iter()
        .map(|k| {
            let e = cells[k];
            let n = e.3 as f64;
            ([e.0 / n, e.1 / n], e.2 / n)
        })
        .unzip()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variogram::{Anisotropy, Family};

    fn model() -> Model {
        Model {
            family: Family::Exponential,
            nugget: 0.0,
            psill: 4.0,
            range: 300.0,
            aniso: Anisotropy::NONE,
        }
    }

    #[test]
    fn kriging_weights_sum_to_one_and_honour_data_without_nugget() {
        let pts = [
            [0.0, 0.0],
            [100.0, 0.0],
            [0.0, 100.0],
            [100.0, 100.0],
            [50.0, 40.0],
        ];
        let vals = [1.0, 2.0, 3.0, 4.0, 10.0];
        let k = Kriging::new(&pts, &vals, model(), 10, false);
        let at = k.predict([50.0, 40.0]);
        assert!((at.mean - 10.0).abs() < 1e-9 && at.var < 1e-9, "{at:?}");
        // A constant field is reproduced exactly anywhere (weights sum to 1).
        let k = Kriging::new(&pts, &[7.0; 5], model(), 10, false);
        assert!((k.predict([500.0, -300.0]).mean - 7.0).abs() < 1e-9);
        // Far from the data: the sill plus the uncertainty of the local mean
        // (between 0 and one more sill, as the five wells are correlated).
        let k = Kriging::new(&pts, &vals, model(), 10, false);
        let far = k.predict([1e6, 1e6]);
        assert!(far.var > 4.0 && far.var < 8.0, "{far:?}");
    }

    #[test]
    fn nugget_smooths_and_adds_to_the_variance() {
        let mut m = model();
        m.nugget = 1.0;
        let pts = [[0.0, 0.0], [10.0, 0.0]];
        let k = Kriging::new(&pts, &[0.0, 2.0], m, 10, false);
        let at = k.predict([0.0, 0.0]);
        // Filtered: pulled towards the neighbour, variance at least the nugget.
        assert!(at.mean > 0.0 && at.mean < 1.0 && at.var >= 1.0, "{at:?}");
    }

    #[test]
    fn idw_and_nearest() {
        let pts = [[0.0, 0.0], [10.0, 0.0]];
        let idw = Idw::new(&pts, &[0.0, 10.0], 2.0, 2);
        assert!((idw.predict([5.0, 0.0]).mean - 5.0).abs() < 1e-12);
        assert!(
            (idw.predict([2.0, 0.0]).mean - 10.0 * (1.0 / 64.0) / (1.0 / 4.0 + 1.0 / 64.0)).abs()
                < 1e-12
        );
        assert_eq!(idw.predict([0.0, 0.0]).mean, 0.0);
        let nn = Method::Nearest.fit(&pts, &[0.0, 10.0]);
        assert_eq!(nn.predict([7.0, 3.0]).mean, 10.0);
    }

    #[test]
    fn colocated_points_are_averaged() {
        let (p, v) = merge_colocated(
            &[[0.0, 0.0], [0.2, 0.1], [50.0, 0.0]],
            &[1.0, 3.0, 5.0],
            1.0,
        );
        assert_eq!(v, vec![2.0, 5.0]);
        assert!((p[0][0] - 0.1).abs() < 1e-12);
    }
}
