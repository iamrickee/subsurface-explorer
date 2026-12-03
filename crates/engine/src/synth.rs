//! Synthetic data with known truth, for tests: random well locations,
//! Gaussian random fields with a given variogram, and simple geological
//! geometries (dipping planes, a buried valley, a pinch-out).

use crate::linalg;
use crate::rng::Rng;
use crate::variogram::Model;

/// `n` uniformly random points in `[0, w] × [0, h]`.
pub fn points(n: usize, w: f64, h: f64, seed: u64) -> Vec<[f64; 2]> {
    let mut r = Rng::new(seed);
    (0..n).map(|_| [r.uniform() * w, r.uniform() * h]).collect()
}

/// One realisation of a zero-mean Gaussian random field with variogram
/// `model` at `pts` (the nugget as independent noise), via Cholesky.
pub fn gaussian_field(pts: &[[f64; 2]], model: &Model, seed: u64) -> Vec<f64> {
    let n = pts.len();
    let tp: Vec<[f64; 2]> = pts.iter().map(|&p| model.aniso.transform(p)).collect();
    let mut c = vec![0.0; n * n];
    for i in 0..n {
        for j in 0..=i {
            let v = if i == j {
                model.sill() + 1e-9 * model.sill()
            } else {
                model.cov((tp[i][0] - tp[j][0]).hypot(tp[i][1] - tp[j][1]))
            };
            c[i * n + j] = v;
            c[j * n + i] = v;
        }
    }
    let l = linalg::cholesky(&c, n).expect("covariance not positive definite");
    let mut r = Rng::new(seed);
    let z: Vec<f64> = (0..n).map(|_| r.normal()).collect();
    (0..n)
        .map(|i| (0..=i).map(|k| l[i * n + k] * z[k]).sum())
        .collect()
}

/// Distance from `p` to the line through `a` in direction `azimuth` (degrees
/// clockwise from north).
pub fn dist_to_line(p: [f64; 2], a: [f64; 2], azimuth: f64) -> f64 {
    let t = azimuth.to_radians();
    let (ux, uy) = (t.sin(), t.cos());
    let (dx, dy) = (p[0] - a[0], p[1] - a[1]);
    (dx * uy - dy * ux).abs()
}

/// Depth to bedrock over a buried valley: `base` m of drift, deepening by
/// `depth` m along a Gaussian-profile valley of half-width `width` m.
pub fn valley_depth(
    p: [f64; 2],
    axis: [f64; 2],
    azimuth: f64,
    base: f64,
    depth: f64,
    width: f64,
) -> f64 {
    let d = dist_to_line(p, axis, azimuth);
    base + depth * (-(d / width).powi(2)).exp()
}
