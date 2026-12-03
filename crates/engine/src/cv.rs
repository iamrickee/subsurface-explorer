//! Spatially blocked cross-validation.
//!
//! Wells are grouped into square blocks and whole blocks are held out
//! together, so a held-out well's close neighbours are held out with it.
//! Random (per-well) folds let a model "predict" a well from the well next
//! door and overstate accuracy; the report includes them only to show by how
//! much.

use crate::rng::Rng;
use serde::Serialize;
use std::collections::HashMap;

/// Fold index for each point. `block` = None gives random per-point folds.
pub fn folds(pts: &[[f64; 2]], block: Option<f64>, k: usize, seed: u64) -> Vec<usize> {
    let mut rng = Rng::new(seed);
    match block {
        None => {
            let mut idx: Vec<usize> = (0..pts.len()).collect();
            rng.shuffle(&mut idx);
            let mut f = vec![0; pts.len()];
            for (n, &i) in idx.iter().enumerate() {
                f[i] = n % k;
            }
            f
        }
        Some(b) => {
            let key = |p: &[f64; 2]| ((p[0] / b).floor() as i64, (p[1] / b).floor() as i64);
            let mut blocks: Vec<(i64, i64)> = pts.iter().map(key).collect();
            blocks.sort_unstable();
            blocks.dedup();
            rng.shuffle(&mut blocks);
            let fold_of: HashMap<(i64, i64), usize> = blocks
                .iter()
                .enumerate()
                .map(|(n, &b)| (b, n % k))
                .collect();
            pts.iter().map(|p| fold_of[&key(p)]).collect()
        }
    }
}

/// Prediction errors (predicted − observed) summarised.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Metrics {
    pub n: usize,
    pub mae: f64,
    pub rmse: f64,
    /// Mean error (positive = predicted too high).
    pub bias: f64,
    pub median_abs: f64,
    pub p90_abs: f64,
    /// Fraction of observations inside the ±1σ, ±1.645σ and ±1.96σ bands
    /// (ideal 0.683, 0.90, 0.95); None for methods without a variance.
    pub cover_68: Option<f64>,
    pub cover_90: Option<f64>,
    pub cover_95: Option<f64>,
    /// Mean of (error/σ)² (ideal 1).
    pub msse: Option<f64>,
}

pub fn metrics(err: &[f64], var: &[f64]) -> Metrics {
    let n = err.len();
    if n == 0 {
        return Metrics::default();
    }
    let mut abs: Vec<f64> = err.iter().map(|e| e.abs()).collect();
    abs.sort_by(f64::total_cmp);
    let q = |p: f64| abs[((n - 1) as f64 * p).round() as usize];
    let has_var = var.len() == n && var.iter().all(|v| v.is_finite() && *v > 0.0);
    let cover = |z: f64| {
        has_var.then(|| {
            err.iter()
                .zip(var)
                .filter(|(e, v)| e.abs() <= z * v.sqrt())
                .count() as f64
                / n as f64
        })
    };
    Metrics {
        n,
        mae: abs.iter().sum::<f64>() / n as f64,
        rmse: (err.iter().map(|e| e * e).sum::<f64>() / n as f64).sqrt(),
        bias: err.iter().sum::<f64>() / n as f64,
        median_abs: q(0.5),
        p90_abs: q(0.9),
        cover_68: cover(1.0),
        cover_90: cover(1.645),
        cover_95: cover(1.96),
        msse: has_var.then(|| err.iter().zip(var).map(|(e, v)| e * e / v).sum::<f64>() / n as f64),
    }
}

/// Map `f` over `0..n`, in parallel when the `parallel` feature is on.
pub fn par_map<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync + Send) -> Vec<T> {
    #[cfg(feature = "parallel")]
    {
        use rayon::prelude::*;
        (0..n).into_par_iter().map(f).collect()
    }
    #[cfg(not(feature = "parallel"))]
    {
        (0..n).map(f).collect()
    }
}

/// Generic K-fold driver: for each fold, `fit` on the other folds' indices
/// and `predict` the fold's points. Returns predictions in point order.
pub fn run<M: Sync, P: Send + Clone + Default>(
    fold: &[usize],
    k: usize,
    fit: impl Fn(&[usize]) -> M,
    predict: impl Fn(&M, usize) -> P + Sync + Send,
) -> Vec<P> {
    let mut out = vec![P::default(); fold.len()];
    for f in 0..k {
        let train: Vec<usize> = (0..fold.len()).filter(|&i| fold[i] != f).collect();
        let test: Vec<usize> = (0..fold.len()).filter(|&i| fold[i] == f).collect();
        if train.is_empty() || test.is_empty() {
            continue;
        }
        let m = fit(&train);
        let preds = par_map(test.len(), |j| predict(&m, test[j]));
        for (j, p) in preds.into_iter().enumerate() {
            out[test[j]] = p;
        }
    }
    out
}

/// Fold of the block containing `p`: the same for every dataset, so wells
/// held out in one list (e.g. formation tops) are held out in all the others
/// (thicknesses, bedrock tops, logged intervals) too.
pub fn block_fold(p: [f64; 2], block: f64, k: usize, seed: u64) -> usize {
    let (bx, by) = ((p[0] / block).floor() as i64, (p[1] / block).floor() as i64);
    let mut r = Rng::new(
        seed ^ (bx as u64).wrapping_mul(0x9E37_79B9)
            ^ (by as u64).wrapping_mul(0x85EB_CA6B).rotate_left(17),
    );
    r.next_u64();
    (r.next_u64() % k as u64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_stay_together_and_folds_balance() {
        let mut r = Rng::new(3);
        let pts: Vec<[f64; 2]> = (0..5000)
            .map(|_| [r.uniform() * 20_000.0, r.uniform() * 20_000.0])
            .collect();
        let f = folds(&pts, Some(2000.0), 5, 9);
        for i in 0..pts.len() {
            for j in i + 1..(i + 50).min(pts.len()) {
                let same = (pts[i][0] / 2000.0).floor() == (pts[j][0] / 2000.0).floor()
                    && (pts[i][1] / 2000.0).floor() == (pts[j][1] / 2000.0).floor();
                if same {
                    assert_eq!(f[i], f[j]);
                }
            }
        }
        let counts: Vec<usize> = (0..5)
            .map(|k| f.iter().filter(|&&x| x == k).count())
            .collect();
        assert!(counts.iter().all(|&c| c > 700 && c < 1300), "{counts:?}");
        let rf = folds(&pts, None, 5, 9);
        assert!((0..5).all(|k| rf.iter().filter(|&&x| x == k).count() == 1000));
    }

    #[test]
    fn metrics_and_calibration() {
        let m = metrics(&[1.0, -1.0, 2.0, -2.0], &[1.0, 1.0, 1.0, 1.0]);
        assert_eq!(m.mae, 1.5);
        assert!((m.rmse - 2.5f64.sqrt()).abs() < 1e-12);
        assert_eq!(m.bias, 0.0);
        assert_eq!(m.cover_68, Some(0.5));
        assert_eq!(m.cover_95, Some(0.5));
        assert_eq!(m.msse, Some(2.5));
        assert_eq!(metrics(&[1.0], &[f64::NAN]).cover_95, None);
    }
}
