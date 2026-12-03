//! Shared types for Minnesota Subsurface Explorer: projected bounding boxes,
//! the working CRS, the Minnesota county table, raster grids and the county
//! package formats.

pub mod county;
pub mod grid;
pub mod pack;
pub mod package;

use serde::{Deserialize, Serialize};

/// Working CRS for everything we store: NAD83 / UTM zone 15N, metres.
pub const EPSG_UTM15N: u32 = 26915;

/// Axis-aligned box in projected metres (EPSG:26915 unless stated otherwise).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bbox {
    pub xmin: f64,
    pub ymin: f64,
    pub xmax: f64,
    pub ymax: f64,
}

impl Bbox {
    pub const fn new(xmin: f64, ymin: f64, xmax: f64, ymax: f64) -> Self {
        Self {
            xmin,
            ymin,
            xmax,
            ymax,
        }
    }

    /// An "inverted" box that any `include` call will replace.
    pub const fn empty() -> Self {
        Self::new(
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        )
    }

    pub fn is_empty(&self) -> bool {
        !(self.xmin <= self.xmax && self.ymin <= self.ymax)
    }

    pub fn include(&mut self, x: f64, y: f64) {
        self.xmin = self.xmin.min(x);
        self.ymin = self.ymin.min(y);
        self.xmax = self.xmax.max(x);
        self.ymax = self.ymax.max(y);
    }

    pub fn width(&self) -> f64 {
        self.xmax - self.xmin
    }

    pub fn height(&self) -> f64 {
        self.ymax - self.ymin
    }

    /// Grow the box by `d` on every side.
    pub fn buffer(&self, d: f64) -> Self {
        Self::new(self.xmin - d, self.ymin - d, self.xmax + d, self.ymax + d)
    }

    /// Smallest box with edges on multiples of `cell` that contains `self`.
    pub fn snap_out(&self, cell: f64) -> Self {
        Self::new(
            (self.xmin / cell).floor() * cell,
            (self.ymin / cell).floor() * cell,
            (self.xmax / cell).ceil() * cell,
            (self.ymax / cell).ceil() * cell,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_out_contains_and_aligns() {
        let b = Bbox::new(471_012.4, 4_921_229.9, 524_370.1, 4_976_970.0).snap_out(30.0);
        assert_eq!(b, Bbox::new(471_000.0, 4_921_200.0, 524_400.0, 4_976_970.0));
        // already aligned edges stay put
        assert_eq!(b.snap_out(30.0), b);
        // negative coordinates round away from the box centre too
        assert_eq!(
            Bbox::new(-1.0, -31.0, 1.0, 1.0).snap_out(30.0),
            Bbox::new(-30.0, -60.0, 30.0, 30.0)
        );
    }

    #[test]
    fn include_and_buffer() {
        let mut b = Bbox::empty();
        assert!(b.is_empty());
        b.include(10.0, 20.0);
        b.include(-5.0, 40.0);
        assert!(!b.is_empty());
        assert_eq!(b, Bbox::new(-5.0, 20.0, 10.0, 40.0));
        assert_eq!(b.buffer(1.0), Bbox::new(-6.0, 19.0, 11.0, 41.0));
        assert_eq!((b.width(), b.height()), (15.0, 20.0));
    }
}
