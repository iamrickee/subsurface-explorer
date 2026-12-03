//! A top-down orthographic map camera in projected metres (EPSG:26915).
//! World coordinates stay f64 on the CPU; the GPU only ever sees offsets from
//! the camera centre, so f32 precision is never an issue however far the
//! view is from the data origin.

use geo_core::Bbox;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// World point at the centre of the viewport.
    pub center: [f64; 2],
    /// Metres per logical point (egui "point"; physical pixels = points × ppp).
    pub mpp: f64,
}

/// Zoom limits: about 0.25 m per point (well past the 10 m DEM) out to the whole state twice over.
pub const MIN_MPP: f64 = 0.25;
pub const MAX_MPP: f64 = 4000.0;

impl Camera {
    /// Fit `b` inside a viewport of `size` points, with a margin fraction on each side.
    pub fn fit(b: &Bbox, size: [f32; 2], margin: f64) -> Self {
        let w = f64::from(size[0].max(1.0)) * (1.0 - 2.0 * margin);
        let h = f64::from(size[1].max(1.0)) * (1.0 - 2.0 * margin);
        Self {
            center: [(b.xmin + b.xmax) / 2.0, (b.ymin + b.ymax) / 2.0],
            mpp: (b.width() / w).max(b.height() / h).clamp(MIN_MPP, MAX_MPP),
        }
    }

    /// World point under a viewport position given relative to the viewport centre
    /// (points, y down as on screen).
    pub fn world_at(&self, rel: [f32; 2]) -> [f64; 2] {
        [
            self.center[0] + f64::from(rel[0]) * self.mpp,
            self.center[1] - f64::from(rel[1]) * self.mpp,
        ]
    }

    /// Viewport position (relative to the centre, points, y down) of a world point.
    pub fn screen_of(&self, p: [f64; 2]) -> [f32; 2] {
        [
            ((p[0] - self.center[0]) / self.mpp) as f32,
            ((self.center[1] - p[1]) / self.mpp) as f32,
        ]
    }

    /// Move by a drag of `delta` points (the world follows the cursor).
    pub fn pan(&mut self, delta: [f32; 2]) {
        self.center[0] -= f64::from(delta[0]) * self.mpp;
        self.center[1] += f64::from(delta[1]) * self.mpp;
    }

    /// Zoom by `factor` (>1 zooms in) keeping the world point under `rel` fixed.
    pub fn zoom_at(&mut self, rel: [f32; 2], factor: f64) {
        let before = self.world_at(rel);
        self.mpp = (self.mpp / factor).clamp(MIN_MPP, MAX_MPP);
        let after = self.world_at(rel);
        self.center[0] += before[0] - after[0];
        self.center[1] += before[1] - after[1];
    }

    /// World box covered by a viewport of `size` points.
    pub fn visible(&self, size: [f32; 2]) -> Bbox {
        let hw = f64::from(size[0]) / 2.0 * self.mpp;
        let hh = f64::from(size[1]) / 2.0 * self.mpp;
        Bbox::new(
            self.center[0] - hw,
            self.center[1] - hh,
            self.center[0] + hw,
            self.center[1] + hh,
        )
    }

    /// Interpolate towards `to` (t in 0..1): position linearly, scale geometrically.
    pub fn lerp(&self, to: &Camera, t: f64) -> Camera {
        let t = t.clamp(0.0, 1.0);
        Camera {
            center: [
                self.center[0] + (to.center[0] - self.center[0]) * t,
                self.center[1] + (to.center[1] - self.center[1]) * t,
            ],
            mpp: self.mpp * (to.mpp / self.mpp).powf(t),
        }
    }
}

/// A "nice" step (1, 2 or 5 × 10^k) of at least `min`.
pub fn nice_step(min: f64) -> f64 {
    if min.is_nan() || min <= 0.0 {
        return 1.0;
    }
    let p = 10f64.powf(min.log10().floor());
    for m in [1.0, 2.0, 5.0, 10.0] {
        if m * p >= min * (1.0 - 1e-9) {
            return m * p;
        }
    }
    10.0 * p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_and_world_are_inverse() {
        let c = Camera {
            center: [480_000.0, 4_950_000.0],
            mpp: 12.5,
        };
        let p = [480_250.0, 4_949_500.0];
        let s = c.screen_of(p);
        assert_eq!(s, [20.0, 40.0]);
        assert_eq!(c.world_at(s), p);
    }

    #[test]
    fn zoom_keeps_point_under_cursor() {
        let mut c = Camera {
            center: [500_000.0, 5_000_000.0],
            mpp: 100.0,
        };
        let rel = [130.0, -55.0];
        let w = c.world_at(rel);
        c.zoom_at(rel, 1.7);
        let w2 = c.world_at(rel);
        assert!((w[0] - w2[0]).abs() < 1e-6 && (w[1] - w2[1]).abs() < 1e-6);
        assert!((c.mpp - 100.0 / 1.7).abs() < 1e-9);
        c.zoom_at(rel, 1e9);
        assert_eq!(c.mpp, MIN_MPP);
    }

    #[test]
    fn pan_follows_the_cursor() {
        let mut c = Camera {
            center: [0.0, 0.0],
            mpp: 2.0,
        };
        let w = c.world_at([10.0, 10.0]);
        c.pan([5.0, -3.0]);
        assert_eq!(c.world_at([15.0, 7.0]), w);
    }

    #[test]
    fn fit_contains_the_box() {
        let b = Bbox::new(100.0, 200.0, 1100.0, 700.0);
        let c = Camera::fit(&b, [200.0, 200.0], 0.0);
        let v = c.visible([200.0, 200.0]);
        assert!(v.xmin <= b.xmin && v.xmax >= b.xmax && v.ymin <= b.ymin && v.ymax >= b.ymax);
        assert_eq!(c.mpp, 5.0);
    }

    #[test]
    fn nice_steps() {
        assert_eq!(nice_step(0.7), 1.0);
        assert_eq!(nice_step(1.0), 1.0);
        assert_eq!(nice_step(1.3), 2.0);
        assert_eq!(nice_step(3.0), 5.0);
        assert_eq!(nice_step(7.0), 10.0);
        assert_eq!(nice_step(420.0), 500.0);
    }

    #[test]
    fn lerp_is_geometric_in_scale() {
        let a = Camera {
            center: [0.0, 0.0],
            mpp: 1.0,
        };
        let b = Camera {
            center: [10.0, 20.0],
            mpp: 100.0,
        };
        let m = a.lerp(&b, 0.5);
        assert_eq!(m.center, [5.0, 10.0]);
        assert!((m.mpp - 10.0).abs() < 1e-9);
    }
}
