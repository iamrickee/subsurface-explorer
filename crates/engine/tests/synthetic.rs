//! Synthetic tests with known truth (spec §8): horizontal layers, dipping
//! planes, a buried valley, a pinch-out; ordering invariants on random
//! inputs; and calibration of the kriging variance on a random field whose
//! variogram is known.

use engine::cv;
use engine::interp::{Method, merge_colocated};
use engine::rng::Rng;
use engine::surface::{DepthSurface, Hurdle, ThicknessObs};
use engine::synth;
use engine::variogram::{self, Anisotropy, Family, FitOptions, Model};

const IDW: Method = Method::Idw { power: 2.0, k: 12 };
const KRIG: Method = Method::Kriging {
    k: 24,
    anisotropy: false,
    drift: false,
};
const KRIG_AN: Method = Method::Kriging {
    k: 24,
    anisotropy: true,
    drift: false,
};
const KRIG_UK: Method = Method::Kriging {
    k: 24,
    anisotropy: false,
    drift: true,
};

fn all_methods() -> [Method; 5] {
    [Method::Nearest, IDW, KRIG, KRIG_AN, KRIG_UK]
}

/// Interior test points on a grid (away from the edges of the well field).
fn interior(w: f64, n: usize) -> Vec<[f64; 2]> {
    let mut v = Vec::new();
    for j in 0..n {
        for i in 0..n {
            v.push([
                w * (0.2 + 0.6 * i as f64 / (n - 1) as f64),
                w * (0.2 + 0.6 * j as f64 / (n - 1) as f64),
            ]);
        }
    }
    v
}

#[test]
fn horizontal_layers_are_exact() {
    let pts = synth::points(200, 5000.0, 5000.0, 1);
    let ground = 300.0;
    for m in all_methods() {
        let bed = DepthSurface::fit(&m, &pts, &vec![40.0; pts.len()]);
        let obs: Vec<ThicknessObs> = pts
            .iter()
            .map(|&p| ThicknessObs { p, thickness: 15.0 })
            .collect();
        let unit = Hurdle::fit(&m, &obs);
        for p in interior(5000.0, 9) {
            let b = bed.elev(p, ground);
            assert!((b.mean - 260.0).abs() < 1e-6, "{m:?}: {b:?}");
            let t = unit.predict(p);
            assert!((t.thickness - 15.0).abs() < 1e-6, "{m:?}: {t:?}");
        }
    }
}

#[test]
fn dipping_plane_is_recovered() {
    // Drift thickness rising 2 m/km east and 1 m/km north over a 10 km square.
    let plane = |p: [f64; 2]| 30.0 + 0.002 * p[0] + 0.001 * p[1];
    let pts = synth::points(300, 10_000.0, 10_000.0, 2);
    let d: Vec<f64> = pts.iter().map(|&p| plane(p)).collect();
    let mut mae = Vec::new();
    for m in [IDW, KRIG, KRIG_UK] {
        let s = DepthSurface::fit(&m, &pts, &d);
        let errs: Vec<f64> = interior(10_000.0, 12)
            .iter()
            .map(|&p| (s.depth(p).mean - plane(p)).abs())
            .collect();
        let max = errs.iter().cloned().fold(0.0, f64::max);
        mae.push(errs.iter().sum::<f64>() / errs.len() as f64);
        // Ordinary kriging assumes a locally constant mean, so it is close but
        // not exact on a trend; universal kriging's linear drift is exact.
        if m == KRIG {
            assert!(
                max < 1.0,
                "ordinary kriging max error {max:.3} m on a plane"
            );
        }
        if m == KRIG_UK {
            assert!(
                max < 1e-6,
                "universal kriging max error {max:.2e} m on a plane"
            );
        }
    }
    assert!(
        mae[1] < mae[0] / 2.0,
        "kriging {:.3} m vs IDW {:.3} m",
        mae[1],
        mae[0]
    );
}

#[test]
fn buried_valley_is_found_and_its_trend_detected() {
    // 70 m deep valley, ~600 m half-width, trending N30°E, under 20 m of drift.
    let (axis, az) = ([5000.0, 5000.0], 30.0);
    let truth = |p| synth::valley_depth(p, axis, az, 20.0, 70.0, 600.0);
    let pts = synth::points(1500, 10_000.0, 10_000.0, 3);
    let d: Vec<f64> = pts.iter().map(|&p| truth(p)).collect();

    let fit = variogram::fit(&pts, &d, &FitOptions::default());
    let an = fit.model.aniso;
    assert!(an.ratio < 1.0, "no anisotropy found: {:?}", fit.model);
    let off = ((an.azimuth - az + 90.0).rem_euclid(180.0) - 90.0).abs();
    assert!(
        off <= 20.0,
        "valley trends {az}°, variogram says {}°",
        an.azimuth
    );

    // Along the axis, inside the field, the valley floor is recovered.
    let s = DepthSurface::fit(&KRIG_AN, &pts, &d);
    let t = az.to_radians();
    for k in -3..=3 {
        let p = [
            axis[0] + k as f64 * 800.0 * t.sin(),
            axis[1] + k as f64 * 800.0 * t.cos(),
        ];
        let e = s.depth(p).mean - truth(p);
        assert!(e.abs() < 8.0, "valley floor off by {e:.1} m at {p:?}");
    }
    // Anisotropic kriging is at least as good as isotropic kriging and IDW on the field.
    let grid = interior(10_000.0, 25);
    let rmse = |m: &Method| {
        let s = DepthSurface::fit(m, &pts, &d);
        (grid
            .iter()
            .map(|&p| (s.depth(p).mean - truth(p)).powi(2))
            .sum::<f64>()
            / grid.len() as f64)
            .sqrt()
    };
    let (r_an, r_iso, r_idw) = (rmse(&KRIG_AN), rmse(&KRIG), rmse(&IDW));
    assert!(
        r_an <= r_iso * 1.02 && r_an < r_idw,
        "aniso {r_an:.2}, iso {r_iso:.2}, IDW {r_idw:.2}"
    );
}

#[test]
fn pinch_out_goes_to_zero_and_never_negative() {
    // A unit absent west of x = 4 km, thickening 10 m/km east of it (max 40 m).
    let truth = |p: [f64; 2]| ((p[0] - 4000.0) * 0.01).clamp(0.0, 40.0);
    let pts = synth::points(800, 10_000.0, 10_000.0, 4);
    let obs: Vec<ThicknessObs> = pts
        .iter()
        .map(|&p| ThicknessObs {
            p,
            thickness: truth(p),
        })
        .collect();
    for m in [Method::Nearest, IDW, KRIG] {
        let h = Hurdle::fit(&m, &obs);
        for p in interior(10_000.0, 30) {
            let t = h.predict(p);
            assert!(t.thickness >= 0.0 && t.p_present >= 0.0 && t.p_present <= 1.0);
            if p[0] < 3500.0 {
                assert_eq!(t.thickness, 0.0, "{m:?} at {p:?}: {t:?}");
            }
            if p[0] > 5000.0 {
                assert!(t.thickness > 0.0, "{m:?} at {p:?}: {t:?}");
                assert!(
                    (t.thickness - truth(p)).abs() < 0.25 * truth(p) + 1.0,
                    "{m:?} at {p:?}: {t:?}"
                );
            }
        }
    }
}

#[test]
fn stacked_surfaces_never_cross_on_random_inputs() {
    let mut r = Rng::new(99);
    for case in 0..40 {
        let n = 5 + r.below(150);
        let pts = synth::points(n, 3000.0, 3000.0, 1000 + case);
        let ground: Vec<f64> = pts.iter().map(|_| 250.0 + r.uniform() * 100.0).collect();
        // Depths with outliers, zeros and noise; thicknesses often zero.
        let depth: Vec<f64> = (0..n)
            .map(|_| {
                if r.uniform() < 0.1 {
                    0.0
                } else {
                    (r.normal() * 30.0 + 40.0).max(0.0)
                }
            })
            .collect();
        let thick: Vec<ThicknessObs> = pts
            .iter()
            .map(|&p| ThicknessObs {
                p,
                thickness: if r.uniform() < 0.4 {
                    0.0
                } else {
                    r.uniform() * 50.0
                },
            })
            .collect();
        let m = all_methods()[r.below(5)].clone();
        let bed = DepthSurface::fit(&m, &pts, &depth);
        let unit = Hurdle::fit(&m, &thick);
        for _ in 0..50 {
            let p = [r.uniform() * 4000.0 - 500.0, r.uniform() * 4000.0 - 500.0];
            let g = ground[r.below(n)];
            let top = bed.elev(p, g);
            let t = unit.predict(p);
            let base = top.mean - t.thickness;
            assert!(
                top.mean.is_finite() && t.thickness.is_finite(),
                "case {case}, {m:?}"
            );
            assert!(
                top.mean <= g + 1e-9,
                "bedrock above ground: case {case}, {m:?}"
            );
            assert!(
                base <= top.mean + 1e-9,
                "unit base above its top: case {case}, {m:?}"
            );
        }
    }
}

#[test]
fn kriging_uncertainty_is_calibrated_on_a_known_field() {
    let truth = Model {
        family: Family::Exponential,
        nugget: 4.0,
        psill: 100.0,
        range: 2500.0,
        aniso: Anisotropy::NONE,
    };
    let (mut cov95, mut cov68, mut msse, mut n) = (0.0, 0.0, 0.0, 0.0);
    for seed in 0..4u64 {
        let pts = synth::points(700, 10_000.0, 10_000.0, 50 + seed);
        let z: Vec<f64> = synth::gaussian_field(&pts, &truth, 60 + seed)
            .iter()
            .map(|v| v + 200.0)
            .collect();
        let (pts, z) = merge_colocated(&pts, &z, 1.0);
        // Random folds are right here: the field is stationary by construction.
        let fold = cv::folds(&pts, None, 5, seed);
        let preds = cv::run(
            &fold,
            5,
            |train| {
                let tp: Vec<[f64; 2]> = train.iter().map(|&i| pts[i]).collect();
                let tz: Vec<f64> = train.iter().map(|&i| z[i]).collect();
                KRIG.fit(&tp, &tz)
            },
            |m, i| {
                let p = m.predict(pts[i]);
                (p.mean, p.var)
            },
        );
        let err: Vec<f64> = preds.iter().zip(&z).map(|(p, v)| p.0 - v).collect();
        let var: Vec<f64> = preds.iter().map(|p| p.1).collect();
        let m = cv::metrics(&err, &var);
        cov95 += m.cover_95.unwrap();
        cov68 += m.cover_68.unwrap();
        msse += m.msse.unwrap();
        n += 1.0;
        // The fitted variogram is in the right neighbourhood of the truth.
        let fit = variogram::fit(&pts, &z, &FitOptions::default());
        let total = fit.model.sill();
        assert!(total > 50.0 && total < 200.0, "sill {total:.1} (true 104)");
        assert!(
            fit.model.range > 800.0 && fit.model.range < 8000.0,
            "range {:.0} (true 2500)",
            fit.model.range
        );
    }
    let (cov95, cov68, msse) = (cov95 / n, cov68 / n, msse / n);
    assert!((0.92..=0.98).contains(&cov95), "95% band covers {cov95:.3}");
    assert!((0.62..=0.75).contains(&cov68), "68% band covers {cov68:.3}");
    assert!(
        (0.8..=1.25).contains(&msse),
        "mean squared standardised error {msse:.3}"
    );
}
