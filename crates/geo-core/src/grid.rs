//! Regular raster grids. Row 0 is the **southern** edge (y grows with the row
//! index), so cell (i, j) covers x in [x0 + i·cell, x0 + (i+1)·cell) and
//! y in [y0 + j·cell, y0 + (j+1)·cell). Missing values are NaN.

#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    /// South-west corner of cell (0, 0).
    pub x0: f64,
    pub y0: f64,
    pub cell: f64,
    pub nx: usize,
    pub ny: usize,
    /// Row-major from the south: index = j * nx + i.
    pub data: Vec<f32>,
}

impl Grid {
    pub fn new(x0: f64, y0: f64, cell: f64, nx: usize, ny: usize) -> Self {
        Self {
            x0,
            y0,
            cell,
            nx,
            ny,
            data: vec![f32::NAN; nx * ny],
        }
    }

    pub fn get(&self, i: usize, j: usize) -> f32 {
        self.data[j * self.nx + i]
    }

    pub fn set(&mut self, i: usize, j: usize, v: f32) {
        self.data[j * self.nx + i] = v;
    }

    pub fn xmax(&self) -> f64 {
        self.x0 + self.nx as f64 * self.cell
    }

    pub fn ymax(&self) -> f64 {
        self.y0 + self.ny as f64 * self.cell
    }

    /// Cell containing (x, y), if inside the grid.
    pub fn cell_of(&self, x: f64, y: f64) -> Option<(usize, usize)> {
        let fi = ((x - self.x0) / self.cell).floor();
        let fj = ((y - self.y0) / self.cell).floor();
        (fi >= 0.0 && fj >= 0.0 && fi < self.nx as f64 && fj < self.ny as f64)
            .then_some((fi as usize, fj as usize))
    }

    /// Value of the cell containing (x, y); NaN outside or on missing data.
    pub fn sample_nearest(&self, x: f64, y: f64) -> f32 {
        self.cell_of(x, y).map_or(f32::NAN, |(i, j)| self.get(i, j))
    }

    /// Bilinear interpolation between cell centres. Falls back to the nearest
    /// cell when any of the four neighbours is missing, so a value right next
    /// to a NoData hole is still returned rather than lost.
    pub fn sample_bilinear(&self, x: f64, y: f64) -> f32 {
        let u = (x - self.x0) / self.cell - 0.5;
        let v = (y - self.y0) / self.cell - 0.5;
        let (i0, j0) = (u.floor(), v.floor());
        if i0 < 0.0 || j0 < 0.0 || i0 + 1.0 >= self.nx as f64 || j0 + 1.0 >= self.ny as f64 {
            return self.sample_nearest(x, y);
        }
        let (i, j) = (i0 as usize, j0 as usize);
        let q = [
            self.get(i, j),
            self.get(i + 1, j),
            self.get(i, j + 1),
            self.get(i + 1, j + 1),
        ];
        if q.iter().any(|v| v.is_nan()) {
            return self.sample_nearest(x, y);
        }
        let (fx, fy) = ((u - i0) as f32, (v - j0) as f32);
        let bottom = q[0] + (q[1] - q[0]) * fx;
        let top = q[2] + (q[3] - q[2]) * fx;
        bottom + (top - bottom) * fy
    }

    /// Half-resolution grid: each output cell is the mean of the valid cells
    /// in its 2×2 block (NaN only if all four are missing). Odd edges keep
    /// their partial blocks.
    pub fn downsample2(&self) -> Grid {
        let (nx, ny) = (self.nx.div_ceil(2), self.ny.div_ceil(2));
        let mut out = Grid::new(self.x0, self.y0, self.cell * 2.0, nx, ny);
        for j in 0..ny {
            for i in 0..nx {
                let (mut sum, mut n) = (0.0f64, 0u32);
                for (di, dj) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (si, sj) = (2 * i + di, 2 * j + dj);
                    if si < self.nx && sj < self.ny {
                        let v = self.get(si, sj);
                        if !v.is_nan() {
                            sum += f64::from(v);
                            n += 1;
                        }
                    }
                }
                if n > 0 {
                    out.set(i, j, (sum / f64::from(n)) as f32);
                }
            }
        }
        out
    }

    /// (min, max) over valid cells, or None if every cell is missing.
    pub fn range(&self) -> Option<(f32, f32)> {
        self.data
            .iter()
            .filter(|v| !v.is_nan())
            .fold(None, |acc, &v| match acc {
                None => Some((v, v)),
                Some((lo, hi)) => Some((lo.min(v), hi.max(v))),
            })
    }

    pub fn valid_count(&self) -> usize {
        self.data.iter().filter(|v| !v.is_nan()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp() -> Grid {
        // 3 x 2 grid, value = 10*j + i, 10 m cells, SW corner at (100, 200).
        let mut g = Grid::new(100.0, 200.0, 10.0, 3, 2);
        for j in 0..2 {
            for i in 0..3 {
                g.set(i, j, (10 * j + i) as f32);
            }
        }
        g
    }

    #[test]
    fn indexing_is_south_up() {
        let g = ramp();
        assert_eq!(g.sample_nearest(101.0, 201.0), 0.0); // SW cell
        assert_eq!(g.sample_nearest(125.0, 215.0), 12.0); // NE cell
        assert!(g.sample_nearest(99.9, 201.0).is_nan());
        assert!(g.sample_nearest(130.0, 201.0).is_nan()); // east edge is exclusive
        assert_eq!((g.xmax(), g.ymax()), (130.0, 220.0));
    }

    #[test]
    fn bilinear_matches_plane_and_handles_holes() {
        let mut g = ramp();
        // Halfway between the centres of (0,0)=0 and (1,1)=11.
        assert!((g.sample_bilinear(110.0, 210.0) - 5.5).abs() < 1e-6);
        g.set(1, 1, f32::NAN);
        // Neighbour missing: nearest cell, (0, 0) here.
        assert_eq!(g.sample_bilinear(109.0, 209.0), 0.0);
    }

    #[test]
    fn downsample_ignores_nan_and_keeps_partial_edges() {
        let mut g = ramp();
        g.set(0, 0, f32::NAN);
        let d = g.downsample2();
        assert_eq!((d.nx, d.ny, d.cell), (2, 1, 20.0));
        assert_eq!(d.get(0, 0), (1.0 + 10.0 + 11.0) / 3.0);
        assert_eq!(d.get(1, 0), (2.0 + 12.0) / 2.0);
        assert_eq!(g.range(), Some((1.0, 12.0)));
        assert_eq!(g.valid_count(), 5);
    }
}
