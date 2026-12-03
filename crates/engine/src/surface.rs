//! Thickness-based surfaces (spec §7, Approach A).
//!
//! Surfaces are modelled as thicknesses hung below the ground, never as
//! independent elevations, so the stack is ordered by construction: a
//! surface can touch the one above it but never cross it.
//!
//! - **Depth below ground** (e.g. bedrock): `elev = ground − max(D̂, 0)`.
//! - **Unit thickness with pinch-outs**, a hurdle model: an indicator surface
//!   for "the unit is present" and, where present, log-thickness. The
//!   thickness is `exp(log T̂)` where P̂(present) ≥ 0.5, otherwise 0.

use crate::interp::{Fitted, Method, Pred};
use crate::linalg;
use serde::Serialize;

/// Depth of a surface below the ground, from depths observed at wells.
pub struct DepthSurface {
    pub fit: Fitted,
}

impl DepthSurface {
    pub fn fit(method: &Method, pts: &[[f64; 2]], depth: &[f64]) -> Self {
        Self {
            fit: method.fit(pts, depth),
        }
    }

    /// Depth (≥ 0) and its predictive variance.
    pub fn depth(&self, p: [f64; 2]) -> Pred {
        let d = self.fit.predict(p);
        Pred {
            mean: d.mean.max(0.0),
            var: d.var,
        }
    }

    /// Surface elevation under ground elevation `ground`.
    pub fn elev(&self, p: [f64; 2], ground: f64) -> Pred {
        let d = self.depth(p);
        Pred {
            mean: ground - d.mean,
            var: d.var,
        }
    }
}

/// Observed thickness of a unit at a well (0 where it is absent).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThicknessObs {
    pub p: [f64; 2],
    pub thickness: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct ThicknessPred {
    /// Probability the unit is present (indicator estimate, clamped to 0..1).
    pub p_present: f64,
    /// Thickness if present (back-transformed median), metres.
    pub if_present: f64,
    /// The model's thickness: `if_present` where `p_present ≥ 0.5`, else 0.
    pub thickness: f64,
    /// Variance of the thickness where present (lognormal, from the
    /// log-thickness kriging variance); 0 where absent; NaN for methods
    /// without a variance.
    pub var: f64,
}

/// Hurdle model for a unit that pinches out.
pub struct Hurdle {
    presence: Fitted,
    /// None when no training well has the unit.
    log_thickness: Option<Fitted>,
}

/// Thicknesses below this count as absent (log-thickness needs T > 0; a
/// unit thinner than a typical log interval isn't resolved anyway).
pub const MIN_THICKNESS_M: f64 = 0.3;

impl Hurdle {
    pub fn fit(method: &Method, obs: &[ThicknessObs]) -> Self {
        let pts: Vec<[f64; 2]> = obs.iter().map(|o| o.p).collect();
        let ind: Vec<f64> = obs
            .iter()
            .map(|o| f64::from(u8::from(o.thickness >= MIN_THICKNESS_M)))
            .collect();
        let present: Vec<&ThicknessObs> = obs
            .iter()
            .filter(|o| o.thickness >= MIN_THICKNESS_M)
            .collect();
        let log_thickness = (!present.is_empty()).then(|| {
            let pp: Vec<[f64; 2]> = present.iter().map(|o| o.p).collect();
            let lt: Vec<f64> = present.iter().map(|o| o.thickness.ln()).collect();
            method.fit(&pp, &lt)
        });
        Self {
            presence: method.fit(&pts, &ind),
            log_thickness,
        }
    }

    pub fn predict(&self, p: [f64; 2]) -> ThicknessPred {
        let pp = self.presence.predict(p).mean.clamp(0.0, 1.0);
        let lp = self.log_thickness.as_ref().map(|f| f.predict(p));
        let t = lp.map_or(0.0, |l| l.mean.exp());
        let present = pp >= 0.5;
        let var = match lp {
            Some(l) if present => {
                // Lognormal with log-mean l.mean and log-variance l.var.
                (l.var.exp() - 1.0) * (2.0 * l.mean + l.var).exp()
            }
            _ => 0.0,
        };
        ThicknessPred {
            p_present: pp,
            if_present: t,
            thickness: if present { t } else { 0.0 },
            var,
        }
    }
}

/// A regular grid of predictions (south row first), like `geo_core::grid::Grid`.
#[derive(Clone, Debug)]
pub struct Baked {
    pub x0: f64,
    pub y0: f64,
    pub cell: f64,
    pub nx: usize,
    pub ny: usize,
    pub mean: Vec<f32>,
    /// Predictive standard deviation (NaN where the method has none).
    pub sd: Vec<f32>,
}

/// Evaluate `f` at every cell centre of a grid (in parallel natively).
pub fn bake(
    x0: f64,
    y0: f64,
    cell: f64,
    nx: usize,
    ny: usize,
    f: impl Fn([f64; 2]) -> Pred + Sync + Send,
) -> Baked {
    let rows = crate::cv::par_map(ny, |j| {
        let y = y0 + (j as f64 + 0.5) * cell;
        (0..nx)
            .map(|i| f([x0 + (i as f64 + 0.5) * cell, y]))
            .collect::<Vec<Pred>>()
    });
    let mut b = Baked {
        x0,
        y0,
        cell,
        nx,
        ny,
        mean: Vec::with_capacity(nx * ny),
        sd: Vec::with_capacity(nx * ny),
    };
    for r in rows {
        for p in r {
            b.mean.push(p.mean as f32);
            b.sd.push(p.var.sqrt() as f32);
        }
    }
    b
}

/// Ordinary least-squares plane z = a + b·x + c·y (for detrending checks
/// and the synthetic tests).
pub fn fit_plane(pts: &[[f64; 2]], z: &[f64]) -> Option<[f64; 3]> {
    let mut a = [0.0; 9];
    let mut r = [0.0; 3];
    for (p, &v) in pts.iter().zip(z) {
        let row = [1.0, p[0], p[1]];
        for i in 0..3 {
            for j in 0..3 {
                a[i * 3 + j] += row[i] * row[j];
            }
            r[i] += row[i] * v;
        }
    }
    linalg::solve(&mut a, &mut r, 3)?;
    Some(r)
}
