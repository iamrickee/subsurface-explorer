//! Cross-sections along a polyline (spec §7, "Section sampling").
//!
//! Terrain is sampled at the DEM's resolution, the baked surfaces at the same
//! stations (finer than their 100 m cells, by bilinear interpolation), and
//! wells within a buffer are projected onto the line with their signed
//! offset. Everything reads precomputed grids, so a section is cheap enough
//! to recompute every frame while the user drags a vertex.

use crate::kdtree::KdTree;
use geo_core::grid::Grid;
use geo_core::package::{DEM_TILE, Dem};
use std::collections::HashMap;
use std::sync::Arc;

/// Bilinear sampling of a tiled DEM level, decoding tiles on demand and
/// keeping the most recent ones.
pub struct DemSampler {
    dem: Arc<Dem>,
    /// Set when an answer came from a coarser level (split DEM still downloading).
    missed: bool,
    cache: HashMap<(usize, usize, usize), (Arc<Grid>, u64)>,
    tick: u64,
    capacity: usize,
}

impl DemSampler {
    pub fn new(dem: Arc<Dem>) -> Self {
        Self {
            dem,
            cache: HashMap::new(),
            missed: false,
            tick: 0,
            capacity: 96,
        }
    }

    pub fn levels(&self) -> usize {
        self.dem.levels.len()
    }

    pub fn cell(&self, level: usize) -> f64 {
        self.dem.levels[level].cell
    }

    /// Whether any height since the last call came from a coarser level
    /// because the right tiles were still downloading; clears the flag.
    pub fn take_missed(&mut self) -> bool {
        std::mem::take(&mut self.missed)
    }

    /// Changes whenever more of a split DEM has arrived (see `Dem::generation`).
    pub fn generation(&self) -> u64 {
        self.dem.generation()
    }

    fn cell_value(&mut self, level: usize, i: usize, j: usize) -> f32 {
        let (tx, ty) = (i / DEM_TILE, j / DEM_TILE);
        self.tick += 1;
        let key = (level, tx, ty);
        if let Some(e) = self.cache.get_mut(&key) {
            e.1 = self.tick;
            return e.0.get(i % DEM_TILE, j % DEM_TILE);
        }
        let Ok(g) = self.dem.levels[level].tile(tx, ty) else {
            return f32::NAN;
        };
        if self.cache.len() >= self.capacity
            && let Some(old) = self.cache.iter().min_by_key(|e| e.1.1).map(|e| *e.0)
        {
            self.cache.remove(&old);
        }
        let g = Arc::new(g);
        let v = g.get(i % DEM_TILE, j % DEM_TILE);
        self.cache.insert(key, (g, self.tick));
        v
    }

    /// Height at a point (package coordinates) on `level`, NaN outside the data.
    pub fn height(&mut self, level: usize, p: [f64; 2]) -> f32 {
        let l = &self.dem.levels[level];
        let (cell, nx, ny) = (l.cell, l.nx, l.ny);
        let u = (p[0] - l.x0) / cell - 0.5;
        let v = (p[1] - l.y0) / cell - 0.5;
        let (fu, fv) = (u.floor(), v.floor());
        let (a, b) = ((u - fu) as f32, (v - fv) as f32);
        // A split DEM may still be downloading these tiles: ask for them and
        // answer from the next coarser level meanwhile.
        if u >= -0.5 && v >= -0.5 && u <= nx as f64 - 0.5 && v <= ny as f64 - 0.5 {
            let i0 = (fu.max(0.0) as usize).min(nx - 1) / DEM_TILE;
            let j0 = (fv.max(0.0) as usize).min(ny - 1) / DEM_TILE;
            let i1 = ((fu + 1.0).max(0.0) as usize).min(nx - 1) / DEM_TILE;
            let j1 = ((fv + 1.0).max(0.0) as usize).min(ny - 1) / DEM_TILE;
            let mut missing = false;
            for (ti, tj) in [(i0, j0), (i1, j0), (i0, j1), (i1, j1)] {
                if !l.ready(ti, tj) {
                    self.dem.request(level, ti, tj);
                    missing = true;
                }
            }
            if missing {
                self.missed = true;
                return if level + 1 < self.dem.levels.len() {
                    self.height(level + 1, p)
                } else {
                    f32::NAN
                };
            }
        }
        let mut q = [0.0f32; 4];
        for (k, (di, dj)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
            let i = (fu as i64 + di).clamp(0, nx as i64 - 1) as usize;
            let j = (fv as i64 + dj).clamp(0, ny as i64 - 1) as usize;
            if u < -0.5 || v < -0.5 || u > nx as f64 - 0.5 || v > ny as f64 - 0.5 {
                return f32::NAN;
            }
            q[k] = self.cell_value(level, i, j);
        }
        if q.iter().any(|x| x.is_nan()) {
            // Nearest cell at NoData edges.
            let i = (u + 0.5).floor().clamp(0.0, nx as f64 - 1.0) as usize;
            let j = (v + 0.5).floor().clamp(0.0, ny as f64 - 1.0) as usize;
            return self.cell_value(level, i, j);
        }
        let top = q[0] + (q[1] - q[0]) * a;
        let bot = q[2] + (q[3] - q[2]) * a;
        top + (bot - top) * b
    }
}

/// One sample along the section.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Station {
    /// Distance along the line from its start, metres.
    pub s: f64,
    pub p: [f64; 2],
    /// Ground elevation (NaN outside the DEM).
    pub ground: f32,
    /// Modelled bedrock depth below ground (≥ 0) and its predictive sd.
    pub depth: f32,
    pub sd: f32,
    /// Distance to the nearest well the bedrock surface was fitted to, metres.
    pub nearest_well: f32,
}

impl Station {
    pub fn bedrock(&self) -> f32 {
        self.ground - self.depth
    }
}

/// A well projected onto the section.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectedWell {
    /// Index into the caller's well list.
    pub well: usize,
    /// Distance along the line of the closest point, metres.
    pub s: f64,
    /// Perpendicular distance from the line, metres; positive to the right
    /// of the direction of travel.
    pub offset: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub length: f64,
    /// Distance along the line of each vertex (first is 0, last is `length`).
    pub vertex_s: Vec<f64>,
    pub stations: Vec<Station>,
    /// Sorted by `s`.
    pub wells: Vec<ProjectedWell>,
    /// DEM level and cell size the terrain was sampled from.
    pub dem_cell: f64,
    /// Column units sampled (0 without a column).
    pub units: usize,
    /// Layer-cake top of each unit at each station, `[station * units + unit]`,
    /// and its (calibrated) standard deviation.
    pub tops: Vec<f32>,
    pub top_sd: Vec<f32>,
}

impl Section {
    /// Layer-cake tops at station `k` as predictions (for `column::unit_at`).
    pub fn tops_at(&self, k: usize) -> Vec<crate::Pred> {
        (0..self.units)
            .map(|u| crate::Pred {
                mean: f64::from(self.tops[k * self.units + u]),
                var: f64::from(self.top_sd[k * self.units + u]).powi(2),
            })
            .collect()
    }
}

/// Baked column grids: the reference top (elevation) and each unit's thickness.
pub struct ColumnGrids<'a> {
    pub reference: usize,
    pub reference_top: (&'a Grid, &'a Grid),
    /// Per unit (None for the bottom unit or a unit without data).
    pub thickness: Vec<Option<(&'a Grid, &'a Grid)>>,
    /// Per unit factor on the variance of its top.
    pub var_scale: &'a [f64],
}

/// What a section is sampled from.
pub struct Sources<'a> {
    pub dem: &'a mut DemSampler,
    /// Baked bedrock depth (mean, sd), package coordinates.
    pub bedrock: Option<(&'a Grid, &'a Grid)>,
    /// Wells the bedrock surface was fitted to (for distance-to-nearest-well).
    pub fitted_wells: Option<&'a KdTree>,
    /// Candidate wells to project (package coordinates).
    pub wells: &'a [[f64; 2]],
    pub column: Option<ColumnGrids<'a>>,
}

/// Most stations a section gets; long lines are sampled from coarser DEM levels.
pub const MAX_STATIONS: usize = 4000;

pub fn sample(line: &[[f64; 2]], buffer: f64, src: Sources<'_>) -> Section {
    let mut sec = Section::default();
    if line.len() < 2 {
        return sec;
    }
    sec.vertex_s.push(0.0);
    for w in line.windows(2) {
        let d = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        sec.vertex_s.push(sec.vertex_s.last().unwrap() + d);
    }
    sec.length = *sec.vertex_s.last().unwrap();
    if sec.length <= 0.0 {
        return sec;
    }
    // The finest DEM level that keeps the station count bounded.
    let level = (0..src.dem.levels())
        .find(|&l| sec.length / src.dem.cell(l) <= MAX_STATIONS as f64)
        .unwrap_or(src.dem.levels() - 1);
    sec.dem_cell = src.dem.cell(level);
    let n = ((sec.length / sec.dem_cell).ceil() as usize).max(2);
    let mut seg = 0;
    let mut nb = Vec::with_capacity(1);
    for k in 0..=n {
        let s = sec.length * k as f64 / n as f64;
        while seg + 1 < line.len() - 1 && s > sec.vertex_s[seg + 1] {
            seg += 1;
        }
        let (a, b) = (line[seg], line[seg + 1]);
        let seg_len = sec.vertex_s[seg + 1] - sec.vertex_s[seg];
        let t = if seg_len > 0.0 {
            ((s - sec.vertex_s[seg]) / seg_len).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let ground = src.dem.height(level, p);
        let (depth, sd) = match src.bedrock {
            Some((m, d)) => (
                m.sample_bilinear(p[0], p[1]).max(0.0),
                d.sample_bilinear(p[0], p[1]),
            ),
            None => (f32::NAN, f32::NAN),
        };
        let nearest_well = match src.fitted_wells {
            Some(t) => {
                t.nearest(p, 1, &mut nb);
                nb.first().map_or(f32::NAN, |e| e.1.sqrt() as f32)
            }
            None => f32::NAN,
        };
        sec.stations.push(Station {
            s,
            p,
            ground,
            depth,
            sd,
            nearest_well,
        });
        if let Some(c) = &src.column {
            let g = |(m, s): (&Grid, &Grid)| crate::Pred {
                mean: f64::from(m.sample_bilinear(p[0], p[1])),
                var: f64::from(s.sample_bilinear(p[0], p[1])).powi(2),
            };
            let r = g(c.reference_top);
            let th: Vec<crate::column::Thick> = c
                .thickness
                .iter()
                .map(|t| {
                    t.map_or(crate::column::Thick::default(), |t| {
                        let q = g(t);
                        crate::column::Thick {
                            mean: q.mean.max(0.0),
                            var: q.var,
                        }
                    })
                })
                .collect();
            let tops = crate::column::stack(c.reference, r, &th);
            for (u, t) in tops.iter().enumerate() {
                sec.tops.push(t.mean as f32);
                let scale = c.var_scale.get(u).copied().unwrap_or(1.0);
                sec.top_sd.push((t.var * scale).sqrt() as f32);
            }
        }
    }
    sec.units = src.column.as_ref().map_or(0, |c| c.thickness.len());

    // Project wells within the buffer onto the nearest segment.
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for p in line {
        for k in 0..2 {
            lo[k] = lo[k].min(p[k] - buffer);
            hi[k] = hi[k].max(p[k] + buffer);
        }
    }
    for (w, q) in src.wells.iter().enumerate() {
        if q[0] < lo[0] || q[0] > hi[0] || q[1] < lo[1] || q[1] > hi[1] {
            continue;
        }
        let mut best: Option<(f64, f64, f64)> = None; // (|d|, s, signed offset)
        for (i, w2) in line.windows(2).enumerate() {
            let (a, b) = (w2[0], w2[1]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let l2 = dx * dx + dy * dy;
            let t = if l2 > 0.0 {
                (((q[0] - a[0]) * dx + (q[1] - a[1]) * dy) / l2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let (cx, cy) = (a[0] + dx * t, a[1] + dy * t);
            let d = (q[0] - cx).hypot(q[1] - cy);
            if best.is_none_or(|b| d < b.0) {
                // Right of travel: the cross product (direction × to-point) is negative.
                let side = if dx * (q[1] - a[1]) - dy * (q[0] - a[0]) > 0.0 {
                    -1.0
                } else {
                    1.0
                };
                best = Some((d, sec.vertex_s[i] + t * l2.sqrt(), side * d));
            }
        }
        if let Some((d, s, offset)) = best
            && d <= buffer
        {
            sec.wells.push(ProjectedWell { well: w, s, offset });
        }
    }
    sec.wells.sort_by(|a, b| a.s.total_cmp(&b.s));
    sec
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2 × 2 tile DEM sloping east: h = 200 + 0.01 x (10 m cells).
    fn dem() -> Arc<Dem> {
        let mut g = Grid::new(0.0, 0.0, 10.0, 400, 300);
        for j in 0..300 {
            for i in 0..400 {
                g.set(i, j, 200.0 + 0.01 * (i as f32 * 10.0 + 5.0));
            }
        }
        let mut levels = vec![g];
        levels.push(levels[0].downsample2());
        Arc::new(Dem::from_grids(&levels, 0.001))
    }

    #[test]
    fn split_dem_falls_back_to_coarser_level_until_chunks_arrive() {
        let full = dem();
        let (index, chunks) = full.split(0);
        let lazy = Arc::new(Dem::decode_index(&index).unwrap());
        let mut ds = DemSampler::new(lazy.clone());
        let p = [1234.0, 567.0];
        let exact = DemSampler::new(full).height(0, p);
        // Level 0 is not here yet: the answer comes from level 1 and asks for the chunk.
        let coarse = ds.height(0, p);
        assert!((coarse - exact).abs() < 0.1, "{coarse} vs {exact}");
        assert!(ds.take_missed());
        assert!(!ds.take_missed(), "the flag clears");
        let want = lazy.take_requests();
        assert_eq!(want.len(), 1);
        let gen0 = ds.generation();
        let bytes = &chunks.iter().find(|c| c.0 == want[0]).unwrap().1;
        lazy.add_chunk(want[0], bytes).unwrap();
        assert!(ds.generation() > gen0);
        assert_eq!(ds.height(0, p), exact);
        assert!(!ds.take_missed());
    }

    #[test]
    fn samples_terrain_surfaces_and_wells() {
        let mut ds = DemSampler::new(dem());
        let mut mean = Grid::new(0.0, 0.0, 100.0, 40, 30);
        mean.data.iter_mut().for_each(|v| *v = 25.0);
        let mut sd = mean.clone();
        sd.data.iter_mut().for_each(|v| *v = 4.0);
        let fitted = KdTree::new(&[[1000.0, 1500.0]]);
        // An L-shaped line: east 2 km, then north 1 km.
        let line = [[500.0, 500.0], [2500.0, 500.0], [2500.0, 1500.0]];
        let wells = [
            [1000.0, 700.0],  // 200 m left of the first leg
            [1500.0, 400.0],  // 100 m right of it
            [2600.0, 1000.0], // 100 m right of the second leg
            [1000.0, 2000.0], // far away
        ];
        let sec = sample(
            &line,
            250.0,
            Sources {
                dem: &mut ds,
                bedrock: Some((&mean, &sd)),
                fitted_wells: Some(&fitted),
                wells: &wells,
                column: None,
            },
        );
        assert_eq!(sec.length, 3000.0);
        assert_eq!(sec.vertex_s, vec![0.0, 2000.0, 3000.0]);
        assert_eq!(sec.dem_cell, 10.0);
        assert_eq!(sec.stations.len(), 301);
        for st in &sec.stations {
            assert!(
                (st.ground - (200.0 + 0.01 * st.p[0] as f32)).abs() < 0.01,
                "{st:?}"
            );
            assert_eq!((st.depth, st.sd), (25.0, 4.0));
            assert_eq!(st.bedrock(), st.ground - 25.0);
        }
        // The station at the start is (500, 500): 1118 m from the fitted well.
        assert!((sec.stations[0].nearest_well - 1118.03).abs() < 0.1);
        let w: Vec<(usize, f64, f64)> = sec.wells.iter().map(|w| (w.well, w.s, w.offset)).collect();
        assert_eq!(
            w,
            vec![(0, 500.0, -200.0), (1, 1000.0, 100.0), (2, 2500.0, 100.0)]
        );
    }

    #[test]
    fn column_tops_are_stacked_at_every_station() {
        let flat = |v: f32| {
            let mut g = Grid::new(0.0, 0.0, 100.0, 40, 30);
            g.data.iter_mut().for_each(|x| *x = v);
            g
        };
        let (rm, rs) = (flat(100.0), flat(3.0));
        let (t0, t0s, t1, t1s) = (flat(10.0), flat(4.0), flat(20.0), flat(0.0));
        let mut ds = DemSampler::new(dem());
        let scale = [2.0, 1.0, 1.0];
        let sec = sample(
            &[[500.0, 500.0], [1500.0, 500.0]],
            100.0,
            Sources {
                dem: &mut ds,
                bedrock: None,
                fitted_wells: None,
                wells: &[],
                column: Some(ColumnGrids {
                    reference: 1,
                    reference_top: (&rm, &rs),
                    thickness: vec![Some((&t0, &t0s)), Some((&t1, &t1s)), None],
                    var_scale: &scale,
                }),
            },
        );
        assert_eq!(sec.units, 3);
        for k in 0..sec.stations.len() {
            let t = sec.tops_at(k);
            let m: Vec<f64> = t.iter().map(|p| p.mean).collect();
            assert_eq!(m, vec![110.0, 100.0, 80.0]);
            // Unit 0: (9 + 16) × 2; unit 1: 9; unit 2: 9 + 0.
            assert!(
                (t[0].var - 50.0).abs() < 1e-3
                    && (t[1].var - 9.0).abs() < 1e-3
                    && (t[2].var - 9.0).abs() < 1e-3
            );
        }
    }

    #[test]
    fn long_lines_use_coarser_levels_and_outside_is_nan() {
        let mut ds = DemSampler::new(dem());
        let sec = sample(
            &[[0.0, 1000.0], [80_000.0, 1000.0]],
            100.0,
            Sources {
                dem: &mut ds,
                bedrock: None,
                fitted_wells: None,
                wells: &[],
                column: None,
            },
        );
        assert_eq!(sec.dem_cell, 20.0);
        assert!(sec.stations.len() <= MAX_STATIONS + 1);
        assert!(!sec.stations[1].ground.is_nan());
        assert!(sec.stations.last().unwrap().ground.is_nan());
    }
}
