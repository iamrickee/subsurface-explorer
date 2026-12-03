//! CPU side of the terrain renderer: which DEM tiles to draw, at which level,
//! and getting them decoded and into GPU texture slots.
//!
//! The view is a top-down orthographic map, so every visible tile has the
//! same screen scale: one pyramid level is right for the whole view (the
//! finest whose cells are at least a screen pixel). Tiles of that level that
//! aren't loaded yet are drawn from their nearest loaded ancestor, cropped to
//! the child's footprint, so panning and zooming never show holes; the
//! sharper tile replaces it a frame or two later. A fixed pool of texture
//! slots is recycled least-recently-used first.
//!
//! Each slot holds a tile plus a one-cell border copied from its neighbours,
//! so the shader's bilinear heights and slope differences are seamless across
//! tile edges.

use crate::camera::Camera;
use geo_core::grid::Grid;
use geo_core::package::{DEM_TILE, Dem};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Slot edge in texels: a tile plus a one-cell border.
pub const SLOT: u32 = DEM_TILE as u32 + 2;
/// Height written for NoData cells (the shader treats anything below -9000 as missing).
pub const NODATA: f32 = -1.0e4;
/// Use a level once its cells are at least this many physical pixels.
const LOD_BIAS: f64 = 1.0;
/// Decoded (unpadded) tiles kept for borders and height readouts.
const RAW_CACHE: usize = 192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    pub level: u8,
    pub tx: u16,
    pub ty: u16,
}

/// Geometry of one pyramid level, in package coordinates (metres from the origin).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LevelInfo {
    pub x0: f64,
    pub y0: f64,
    pub cell: f64,
    pub nx: usize,
    pub ny: usize,
}

impl LevelInfo {
    pub fn of(dem: &Dem) -> Vec<LevelInfo> {
        dem.levels
            .iter()
            .map(|l| LevelInfo {
                x0: l.x0,
                y0: l.y0,
                cell: l.cell,
                nx: l.nx,
                ny: l.ny,
            })
            .collect()
    }

    pub fn tiles_x(&self) -> usize {
        self.nx.div_ceil(DEM_TILE)
    }

    pub fn tiles_y(&self) -> usize {
        self.ny.div_ceil(DEM_TILE)
    }

    /// Cells in tile (tx, ty) (edge tiles are smaller).
    pub fn tile_size(&self, tx: usize, ty: usize) -> (usize, usize) {
        (
            DEM_TILE.min(self.nx - tx * DEM_TILE),
            DEM_TILE.min(self.ny - ty * DEM_TILE),
        )
    }

    /// South-west corner of the tile's first cell.
    pub fn tile_origin(&self, tx: usize, ty: usize) -> [f64; 2] {
        let s = DEM_TILE as f64 * self.cell;
        [self.x0 + tx as f64 * s, self.y0 + ty as f64 * s]
    }

    /// Tile footprint `[xmin, ymin, xmax, ymax]`.
    pub fn tile_rect(&self, tx: usize, ty: usize) -> [f64; 4] {
        let o = self.tile_origin(tx, ty);
        let (w, h) = self.tile_size(tx, ty);
        [
            o[0],
            o[1],
            o[0] + w as f64 * self.cell,
            o[1] + h as f64 * self.cell,
        ]
    }

    /// Tiles intersecting `[xmin, ymin, xmax, ymax]`, as inclusive index ranges.
    fn tiles_in(&self, r: [f64; 4]) -> Option<(usize, usize, usize, usize)> {
        let s = DEM_TILE as f64 * self.cell;
        let (tx, ty) = (self.tiles_x() as f64, self.tiles_y() as f64);
        let i0 = ((r[0] - self.x0) / s).floor().max(0.0);
        let j0 = ((r[1] - self.y0) / s).floor().max(0.0);
        let i1 = ((r[2] - self.x0) / s).floor().min(tx - 1.0);
        let j1 = ((r[3] - self.y0) / s).floor().min(ty - 1.0);
        (i0 <= i1 && j0 <= j1).then_some((i0 as usize, j0 as usize, i1 as usize, j1 as usize))
    }
}

/// The finest level whose cells are at least `LOD_BIAS` physical pixels
/// (`px_m` = metres per physical pixel); the coarsest if none are.
pub fn choose_level(levels: &[LevelInfo], px_m: f64) -> usize {
    levels
        .iter()
        .position(|l| l.cell >= px_m * LOD_BIAS)
        .unwrap_or(levels.len() - 1)
}

/// One textured rectangle for the GPU, in metres relative to the camera centre.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Instance {
    /// Footprint to draw `[xmin, ymin, xmax, ymax]`.
    pub rect: [f32; 4],
    /// South-west corner of the slot's tile (its cell (0, 0)).
    pub origin: [f32; 2],
    /// Cell size of the slot's tile, metres.
    pub cell: f32,
    pub slot: u32,
    /// Tile size in cells (the slot holds `w + 2` × `h + 2` with the border).
    pub size: [u32; 2],
    pub _pad: [u32; 2],
}

/// A tile to copy into a texture slot: `(w + 2) × (h + 2)` heights, south row
/// first, with a one-cell border (`NODATA` for missing cells). The GPU side
/// sets `done` once it has written it; a layer re-sends uploads that were
/// never confirmed (egui can discard a whole UI pass, and with it the paint
/// callback that carried them).
#[derive(Clone, Debug)]
pub struct Upload {
    pub layer: usize,
    pub slot: u32,
    pub w: u32,
    pub h: u32,
    pub data: Arc<Vec<f32>>,
    pub done: Arc<AtomicBool>,
}

// ---------------------------------------------------------------- decoding

/// Decoded tiles shared by the workers (for neighbour borders) and the UI (height readout).
struct RawCache {
    map: HashMap<TileKey, Arc<Grid>>,
    order: VecDeque<TileKey>,
}

impl RawCache {
    fn get(&self, k: &TileKey) -> Option<Arc<Grid>> {
        self.map.get(k).cloned()
    }

    fn put(&mut self, k: TileKey, g: Arc<Grid>) {
        if self.map.insert(k, g).is_none() {
            self.order.push_back(k);
            while self.order.len() > RAW_CACHE {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                }
            }
        }
    }
}

struct Queue {
    wanted: VecDeque<TileKey>,
    in_flight: HashSet<TileKey>,
    stop: bool,
}

struct Shared {
    dem: Arc<Dem>,
    queue: std::sync::Mutex<Queue>,
    cv: std::sync::Condvar,
    raw: std::sync::Mutex<RawCache>,
    errors: std::sync::Mutex<Vec<String>>,
}

impl Shared {
    fn raw_tile(&self, k: TileKey) -> Option<Arc<Grid>> {
        if let Some(g) = self.raw.lock().unwrap().get(&k) {
            return Some(g);
        }
        match self.dem.levels[k.level as usize].tile(k.tx as usize, k.ty as usize) {
            Ok(g) => {
                let g = Arc::new(g);
                self.raw.lock().unwrap().put(k, g.clone());
                Some(g)
            }
            Err(e) => {
                self.errors.lock().unwrap().push(format!("tile {k:?}: {e}"));
                None
            }
        }
    }

    /// Decode a tile and copy in its border from the neighbouring tiles.
    fn padded(&self, k: TileKey) -> Option<(TileKey, u32, u32, Vec<f32>)> {
        let l = &self.dem.levels[k.level as usize];
        let (tx, ty) = (k.tx as usize, k.ty as usize);
        // A split DEM may not have this tile or its neighbours yet: ask for
        // them and try again on a later frame (decoding now would leave seams).
        let mut missing = false;
        for ny in ty.saturating_sub(1)..=(ty + 1).min(l.tiles_y() - 1) {
            for nx in tx.saturating_sub(1)..=(tx + 1).min(l.tiles_x() - 1) {
                if !l.ready(nx, ny) {
                    self.dem.request(k.level as usize, nx, ny);
                    missing = true;
                }
            }
        }
        if missing {
            return None;
        }
        let centre = self.raw_tile(k)?;
        let (w, h) = (centre.nx, centre.ny);
        let (pw, ph) = (w + 2, h + 2);
        let mut out = vec![NODATA; pw * ph];
        let mut neighbours: HashMap<(usize, usize), Option<Arc<Grid>>> = HashMap::new();
        neighbours.insert((tx, ty), Some(centre));
        for pj in 0..ph {
            for pi in 0..pw {
                // Global cell, clamped to the level (the edge replicates outwards).
                let gi = (tx * DEM_TILE + pi).saturating_sub(1).min(l.nx - 1);
                let gj = (ty * DEM_TILE + pj).saturating_sub(1).min(l.ny - 1);
                let (ntx, nty) = (gi / DEM_TILE, gj / DEM_TILE);
                let g = neighbours.entry((ntx, nty)).or_insert_with(|| {
                    self.raw_tile(TileKey {
                        level: k.level,
                        tx: ntx as u16,
                        ty: nty as u16,
                    })
                });
                if let Some(g) = g {
                    let v = g.get(gi - ntx * DEM_TILE, gj - nty * DEM_TILE);
                    if !v.is_nan() {
                        out[pj * pw + pi] = v;
                    }
                }
            }
        }
        Some((k, w as u32, h as u32, out))
    }

    fn next(&self, block: bool) -> Option<TileKey> {
        let mut q = self.queue.lock().unwrap();
        loop {
            if q.stop {
                return None;
            }
            if let Some(k) = q.wanted.pop_front() {
                q.in_flight.insert(k);
                return Some(k);
            }
            if !block {
                return None;
            }
            q = self.cv.wait(q).unwrap();
        }
    }

    fn done(&self, k: TileKey) {
        self.queue.lock().unwrap().in_flight.remove(&k);
    }
}

type Decoded = (TileKey, u32, u32, Vec<f32>);

/// Decodes tiles in priority order: on worker threads natively, a few per
/// frame on the web (no threads there without extra setup).
struct Loader {
    shared: Arc<Shared>,
    #[cfg(not(target_arch = "wasm32"))]
    rx: std::sync::mpsc::Receiver<Decoded>,
    #[cfg(not(target_arch = "wasm32"))]
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Loader {
    fn new(dem: Arc<Dem>) -> Self {
        let shared = Arc::new(Shared {
            dem,
            queue: std::sync::Mutex::new(Queue {
                wanted: VecDeque::new(),
                in_flight: HashSet::new(),
                stop: false,
            }),
            cv: std::sync::Condvar::new(),
            raw: std::sync::Mutex::new(RawCache {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
            errors: std::sync::Mutex::new(Vec::new()),
        });
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let n = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(2)
                .clamp(1, 4);
            let threads = (0..n)
                .map(|i| {
                    let s = shared.clone();
                    let tx = tx.clone();
                    std::thread::Builder::new()
                        .name(format!("dem-tiles-{i}"))
                        .spawn(move || {
                            while let Some(k) = s.next(true) {
                                let r = s.padded(k);
                                s.done(k);
                                if let Some(r) = r
                                    && tx.send(r).is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .expect("spawning a tile decoder thread")
                })
                .collect();
            Self {
                shared,
                rx,
                threads,
            }
        }
        #[cfg(target_arch = "wasm32")]
        Self { shared }
    }

    /// Replace the request queue (highest priority first).
    fn want(&self, keys: Vec<TileKey>) {
        let mut q = self.shared.queue.lock().unwrap();
        q.wanted = keys
            .into_iter()
            .filter(|k| !q.in_flight.contains(k))
            .collect();
        drop(q);
        self.shared.cv.notify_all();
    }

    fn poll(&self) -> Vec<Decoded> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.rx.try_iter().collect()
        }
        #[cfg(target_arch = "wasm32")]
        {
            // Up to 4 decodes a frame; tiles still downloading are skipped cheaply.
            let mut out = Vec::new();
            for _ in 0..64 {
                if out.len() >= 4 {
                    break;
                }
                let Some(k) = self.shared.next(false) else {
                    break;
                };
                if let Some(r) = self.shared.padded(k) {
                    out.push(r);
                }
                self.shared.done(k);
            }
            out
        }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap().stop = true;
        self.shared.cv.notify_all();
        #[cfg(not(target_arch = "wasm32"))]
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------- layer

struct Resident {
    slot: u32,
    last_used: u64,
    /// Until the GPU confirms the upload: what to send again if it doesn't.
    unconfirmed: Option<Upload>,
}

/// What a layer drew this frame (for the status bar and tests).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayerStats {
    pub level: usize,
    pub cell: f64,
    pub tiles: usize,
    /// Tiles drawn from a coarser ancestor while their own level loads.
    pub fallbacks: usize,
    /// Tiles still being decoded or uploaded.
    pub loading: usize,
    pub uploads: usize,
}

/// One DEM pyramid on the map (the state base map, or a county).
pub struct TerrainLayer {
    /// GPU layer index (which texture array the slots live in).
    pub id: usize,
    /// Package origin (easting, northing, elevation).
    pub origin: [f64; 3],
    pub levels: Vec<LevelInfo>,
    capacity: u32,
    loader: Loader,
    resident: HashMap<TileKey, Resident>,
    free: Vec<u32>,
    pending: HashMap<TileKey, Decoded>,
    frame: u64,
    pub stats: LayerStats,
}

impl TerrainLayer {
    pub fn new(id: usize, dem: Arc<Dem>, origin: [f64; 3], capacity: u32) -> Self {
        let levels = LevelInfo::of(&dem);
        assert!(!levels.is_empty(), "DEM has no levels");
        Self {
            id,
            origin,
            levels,
            capacity,
            loader: Loader::new(dem),
            resident: HashMap::new(),
            free: (0..capacity).rev().collect(),
            pending: HashMap::new(),
            frame: 0,
            stats: LayerStats::default(),
        }
    }

    /// Package extent in absolute coordinates (finest level).
    pub fn extent(&self) -> geo_core::Bbox {
        let l = &self.levels[0];
        geo_core::Bbox::new(
            self.origin[0] + l.x0,
            self.origin[1] + l.y0,
            self.origin[0] + l.x0 + l.nx as f64 * l.cell,
            self.origin[1] + l.y0 + l.ny as f64 * l.cell,
        )
    }

    /// Plan this frame: collect finished decodes, queue uploads (at most
    /// `budget`), emit instances, and re-prioritise the decode queue.
    /// `size` is the viewport in points, `ppp` physical pixels per point.
    pub fn frame(
        &mut self,
        cam: &Camera,
        size: [f32; 2],
        ppp: f32,
        budget: usize,
        uploads: &mut Vec<Upload>,
        instances: &mut Vec<Instance>,
    ) {
        self.frame += 1;
        for d in self.loader.poll() {
            if !self.resident.contains_key(&d.0) {
                self.pending.insert(d.0, d);
            }
        }
        // Re-send uploads whose frame was never rendered.
        for r in self.resident.values_mut() {
            if let Some(u) = &r.unconfirmed {
                if u.done.load(Ordering::Acquire) {
                    r.unconfirmed = None;
                } else {
                    let again = Upload {
                        done: Arc::new(AtomicBool::new(false)),
                        ..u.clone()
                    };
                    uploads.push(again.clone());
                    r.unconfirmed = Some(again);
                }
            }
        }
        let px_m = cam.mpp / f64::from(ppp.max(0.1));
        let lv = choose_level(&self.levels, px_m);
        let vis = cam.visible(size);
        let view = [
            vis.xmin - self.origin[0],
            vis.ymin - self.origin[1],
            vis.xmax - self.origin[0],
            vis.ymax - self.origin[1],
        ];
        let centre = [
            cam.center[0] - self.origin[0],
            cam.center[1] - self.origin[1],
        ];
        let rel = |x: f64, y: f64| -> [f32; 2] { [(x - centre[0]) as f32, (y - centre[1]) as f32] };

        // Wanted tiles: the coarsest level in view first (so there is always
        // something to fall back on), then the chosen level nearest-first.
        let coarsest = self.levels.len() - 1;
        let mut want: Vec<TileKey> = Vec::new();
        let mut needed: Vec<TileKey> = Vec::new();
        for (level, list) in [(coarsest, &mut want), (lv, &mut needed)] {
            let l = &self.levels[level];
            if let Some((i0, j0, i1, j1)) = l.tiles_in(view) {
                let mut ks: Vec<(f64, TileKey)> = (j0..=j1)
                    .flat_map(|j| (i0..=i1).map(move |i| (i, j)))
                    .map(|(i, j)| {
                        let r = l.tile_rect(i, j);
                        let d = ((r[0] + r[2]) / 2.0 - centre[0])
                            .hypot((r[1] + r[3]) / 2.0 - centre[1]);
                        (
                            d,
                            TileKey {
                                level: level as u8,
                                tx: i as u16,
                                ty: j as u16,
                            },
                        )
                    })
                    .collect();
                ks.sort_by(|a, b| a.0.total_cmp(&b.0));
                list.extend(ks.into_iter().map(|k| k.1));
            }
        }
        want.extend(needed.iter().copied());

        // Upload decoded tiles, wanted ones first.
        let mut n_up = 0;
        for k in &want {
            if n_up >= budget {
                break;
            }
            let Some(d) = self.pending.remove(k) else {
                continue;
            };
            let Some(slot) = self.alloc() else {
                self.pending.insert(*k, d);
                break;
            };
            let u = Upload {
                layer: self.id,
                slot,
                w: d.1,
                h: d.2,
                data: Arc::new(d.3),
                done: Arc::new(AtomicBool::new(false)),
            };
            uploads.push(u.clone());
            self.resident.insert(
                *k,
                Resident {
                    slot,
                    last_used: self.frame,
                    unconfirmed: Some(u),
                },
            );
            n_up += 1;
        }
        // Decoded tiles nobody wants any more are dropped (they'll be re-decoded if needed).
        let wanted_set: HashSet<TileKey> = want.iter().copied().collect();
        self.pending.retain(|k, _| wanted_set.contains(k));

        // Draw the chosen level, each tile from itself or its nearest loaded ancestor.
        let mut st = LayerStats {
            level: lv,
            cell: self.levels[lv].cell,
            uploads: n_up,
            ..Default::default()
        };
        for k in &needed {
            let rect = self.levels[lv].tile_rect(k.tx as usize, k.ty as usize);
            let mut found = None;
            for up in 0..self.levels.len() - lv {
                let a = TileKey {
                    level: (lv + up) as u8,
                    tx: k.tx >> up,
                    ty: k.ty >> up,
                };
                if let Some(r) = self.resident.get_mut(&a) {
                    r.last_used = self.frame;
                    found = Some((a, r.slot, up));
                    break;
                }
            }
            let Some((a, slot, up)) = found else {
                st.loading += 1;
                continue;
            };
            let al = &self.levels[a.level as usize];
            let ar = al.tile_rect(a.tx as usize, a.ty as usize);
            // Crop to the child's footprint (and the ancestor's data, which can be smaller at edges).
            let r = [
                rect[0].max(ar[0]),
                rect[1].max(ar[1]),
                rect[2].min(ar[2]),
                rect[3].min(ar[3]),
            ];
            if r[0] >= r[2] || r[1] >= r[3] {
                continue;
            }
            let o = al.tile_origin(a.tx as usize, a.ty as usize);
            let (w, h) = al.tile_size(a.tx as usize, a.ty as usize);
            let (p0, p1, po) = (rel(r[0], r[1]), rel(r[2], r[3]), rel(o[0], o[1]));
            instances.push(Instance {
                rect: [p0[0], p0[1], p1[0], p1[1]],
                origin: po,
                cell: al.cell as f32,
                slot,
                size: [w as u32, h as u32],
                _pad: [0; 2],
            });
            st.tiles += 1;
            if up > 0 {
                st.fallbacks += 1;
                st.loading += 1;
            }
        }

        // Ask for what is neither resident nor already decoded.
        let queue: Vec<TileKey> = want
            .into_iter()
            .filter(|k| !self.resident.contains_key(k) && !self.pending.contains_key(k))
            .collect();
        self.loader.want(queue);
        self.stats = st;
    }

    /// A free slot, evicting the least recently drawn tile not used this frame.
    fn alloc(&mut self) -> Option<u32> {
        if let Some(s) = self.free.pop() {
            return Some(s);
        }
        let (&k, _) = self
            .resident
            .iter()
            .filter(|(_, r)| r.last_used < self.frame)
            .min_by_key(|(_, r)| r.last_used)?;
        self.resident.remove(&k).map(|r| r.slot)
    }

    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    pub fn resident(&self) -> usize {
        self.resident.len()
    }

    /// Ground elevation at an absolute point from the finest decoded tile, if any.
    pub fn height_at(&self, x: f64, y: f64) -> Option<f32> {
        let (px, py) = (x - self.origin[0], y - self.origin[1]);
        let raw = self.loader.shared.raw.lock().unwrap();
        for (lv, l) in self.levels.iter().enumerate() {
            let i = ((px - l.x0) / l.cell).floor();
            let j = ((py - l.y0) / l.cell).floor();
            if i < 0.0 || j < 0.0 || i >= l.nx as f64 || j >= l.ny as f64 {
                return None;
            }
            let (i, j) = (i as usize, j as usize);
            let k = TileKey {
                level: lv as u8,
                tx: (i / DEM_TILE) as u16,
                ty: (j / DEM_TILE) as u16,
            };
            if let Some(g) = raw.get(&k) {
                let v = g.get(i % DEM_TILE, j % DEM_TILE);
                return (!v.is_nan()).then_some(v);
            }
        }
        None
    }

    /// Decode errors so far (corrupt tiles), for the UI to report.
    pub fn take_errors(&self) -> Vec<String> {
        std::mem::take(&mut *self.loader.shared.errors.lock().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_core::grid::Grid;

    /// A 600 × 300 cell, 10 m DEM (3 × 2 tiles at level 0) with heights = x + 2y metres.
    fn dem() -> Dem {
        let mut g = Grid::new(-3000.0, -1500.0, 10.0, 600, 300);
        for j in 0..300 {
            for i in 0..600 {
                g.set(i, j, 300.0 + i as f32 * 0.1 + j as f32 * 0.2);
            }
        }
        g.set(256, 0, f32::NAN);
        let mut levels = vec![g];
        while levels.last().unwrap().nx > 256 {
            let n = levels.last().unwrap().downsample2();
            levels.push(n);
        }
        Dem::from_grids(&levels, 0.01)
    }

    #[test]
    fn level_choice_follows_pixel_size() {
        let ls = LevelInfo::of(&dem());
        assert_eq!(ls.len(), 3);
        assert_eq!(choose_level(&ls, 1.0), 0);
        assert_eq!(choose_level(&ls, 10.0), 0);
        assert_eq!(choose_level(&ls, 10.5), 1);
        assert_eq!(choose_level(&ls, 40.0), 2);
        assert_eq!(choose_level(&ls, 1e6), 2);
    }

    #[test]
    fn tile_ranges_clamp_to_the_level() {
        let l = LevelInfo::of(&dem())[0];
        assert_eq!(l.tiles_x(), 3);
        assert_eq!(l.tiles_in([-1e9, -1e9, 1e9, 1e9]), Some((0, 0, 2, 1)));
        assert_eq!(
            l.tiles_in([-3000.0, -1500.0, -2990.0, -1490.0]),
            Some((0, 0, 0, 0))
        );
        assert_eq!(l.tiles_in([1e6, 0.0, 2e6, 1.0]), None);
        assert_eq!(l.tile_size(2, 1), (600 - 512, 300 - 256));
    }

    #[test]
    fn padded_tiles_carry_their_neighbours() {
        let d = Arc::new(dem());
        let l = Loader::new(d.clone());
        let (_, w, h, data) = l
            .shared
            .padded(TileKey {
                level: 0,
                tx: 1,
                ty: 0,
            })
            .unwrap();
        assert_eq!((w, h), (256, 256));
        let pw = w as usize + 2;
        let at = |pi: usize, pj: usize| data[pj * pw + pi];
        let expect = |gi: usize, gj: usize| 300.0 + gi as f32 * 0.1 + gj as f32 * 0.2;
        // Interior, left border (from tile 0), right border (from tile 2), top border (row 256).
        assert!((at(5, 5) - expect(256 + 4, 4)).abs() < 0.01);
        assert!((at(0, 10) - expect(255, 9)).abs() < 0.01);
        assert!((at(257, 10) - expect(512, 9)).abs() < 0.01);
        assert!((at(10, 257) - expect(265, 256)).abs() < 0.01);
        // Bottom border replicates row 0 (nothing south of the DEM).
        assert!((at(10, 0) - expect(265, 0)).abs() < 0.01);
        // NoData becomes the sentinel.
        assert_eq!(at(1, 1), NODATA);
    }

    #[test]
    fn split_dem_shows_the_parent_until_its_chunk_arrives() {
        let full = dem();
        let (index, chunks) = full.split(0);
        let lazy = Arc::new(Dem::decode_index(&index).unwrap());
        let mut t = TerrainLayer::new(0, lazy.clone(), [500_000.0, 5_000_000.0, 0.0], 16);
        // Level 0 view of the south-west corner.
        let cam = Camera {
            center: [497_200.0, 4_998_700.0],
            mpp: 5.0,
        };
        let mut drew_parent = false;
        for _ in 0..500 {
            let (mut up, mut inst) = (Vec::new(), Vec::new());
            t.frame(&cam, [100.0, 100.0], 1.0, 64, &mut up, &mut inst);
            drew_parent |= t.stats.fallbacks > 0;
            // Serve whatever the layer asked for, as the web app does.
            for k in lazy.take_requests() {
                let b = &chunks.iter().find(|c| c.0 == k).unwrap().1;
                lazy.add_chunk(k, b).unwrap();
            }
            if t.stats.level == 0
                && t.stats.loading == 0
                && t.stats.fallbacks == 0
                && t.stats.tiles > 0
            {
                assert!(
                    drew_parent,
                    "a coarser tile stood in while level 0 downloaded"
                );
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("never settled at level 0: {:?}", t.stats);
    }

    /// Run frames until the layer stops loading; returns the last frame's instances.
    fn settle(t: &mut TerrainLayer, cam: &Camera, size: [f32; 2]) -> (Vec<Upload>, Vec<Instance>) {
        let mut all_up = Vec::new();
        for _ in 0..2000 {
            let (mut up, mut inst) = (Vec::new(), Vec::new());
            t.frame(cam, size, 1.0, 64, &mut up, &mut inst);
            all_up.extend(up);
            if t.stats.loading == 0 && t.stats.fallbacks == 0 {
                return (all_up, inst);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("layer never settled: {:?}", t.stats);
    }

    #[test]
    fn layer_draws_the_view_at_the_right_level() {
        let mut t = TerrainLayer::new(0, Arc::new(dem()), [500_000.0, 5_000_000.0, 0.0], 16);
        // Whole DEM (6 km × 3 km) in 300 × 150 px: 20 m/px -> level 1.
        let cam = Camera {
            center: [500_000.0, 5_000_000.0],
            mpp: 20.0,
        };
        let (up, inst) = settle(&mut t, &cam, [300.0, 150.0]);
        assert_eq!(t.stats.level, 1);
        assert_eq!(inst.len(), 2, "{inst:?}");
        assert!(
            up.iter()
                .all(|u| u.data.len() == (u.w as usize + 2) * (u.h as usize + 2))
        );
        // The instances tile the DEM extent exactly (camera-relative).
        let xmin = inst.iter().map(|i| i.rect[0]).fold(f32::MAX, f32::min);
        let xmax = inst.iter().map(|i| i.rect[2]).fold(f32::MIN, f32::max);
        assert_eq!((xmin, xmax), (-3000.0, 3000.0));
        // Zoom into the south-west corner at 5 m/px: level 0, one tile, and
        // slots are recycled within the capacity.
        let cam = Camera {
            center: [497_200.0, 4_998_700.0],
            mpp: 5.0,
        };
        let (_, inst) = settle(&mut t, &cam, [100.0, 100.0]);
        assert_eq!(t.stats.level, 0);
        assert_eq!(inst.len(), 1);
        assert!(t.resident() <= 16);
        assert!((t.height_at(497_005.0, 4_998_505.0).unwrap() - 300.0).abs() < 0.02);
    }

    #[test]
    fn missing_tiles_fall_back_to_an_ancestor() {
        let mut t = TerrainLayer::new(0, Arc::new(dem()), [0.0, 0.0, 0.0], 16);
        let cam = Camera {
            center: [0.0, 0.0],
            mpp: 5.0,
        };
        // Load only the coarsest level first by viewing from far away.
        let far = Camera {
            center: [0.0, 0.0],
            mpp: 1000.0,
        };
        settle(&mut t, &far, [100.0, 100.0]);
        // First close-up frame: nothing at level 0 is decoded yet, so every
        // tile comes from the coarsest level, cropped to its own footprint.
        let (mut up, mut inst) = (Vec::new(), Vec::new());
        t.frame(&cam, [200.0, 200.0], 1.0, 0, &mut up, &mut inst);
        assert_eq!(t.stats.level, 0);
        assert!(!inst.is_empty());
        assert_eq!(t.stats.fallbacks, inst.len());
        assert!(inst.iter().all(|i| i.cell == 40.0));
        for i in &inst {
            assert!(i.rect[2] - i.rect[0] <= 2560.0 && i.rect[3] - i.rect[1] <= 2560.0);
        }
    }
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    use geo_core::grid::Grid;

    #[test]
    fn unconfirmed_uploads_are_resent() {
        let mut g = Grid::new(0.0, 0.0, 1.0, 100, 100);
        g.data.iter_mut().for_each(|v| *v = 5.0);
        let mut t = TerrainLayer::new(0, Arc::new(Dem::from_grids(&[g], 0.01)), [0.0; 3], 4);
        let cam = Camera {
            center: [50.0, 50.0],
            mpp: 1.0,
        };
        // Frames until the tile is uploaded once.
        let mut first = None;
        for _ in 0..2000 {
            let (mut up, mut inst) = (Vec::new(), Vec::new());
            t.frame(&cam, [100.0, 100.0], 1.0, 8, &mut up, &mut inst);
            if let Some(u) = up.pop() {
                first = Some(u);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let first = first.expect("tile never uploaded");
        // That frame was discarded (never rendered): the next frame sends it again.
        let (mut up, mut inst) = (Vec::new(), Vec::new());
        t.frame(&cam, [100.0, 100.0], 1.0, 8, &mut up, &mut inst);
        assert_eq!(up.len(), 1);
        assert_eq!(
            (up[0].slot, up[0].data.len()),
            (first.slot, first.data.len())
        );
        assert_eq!(inst.len(), 1);
        // Once the GPU confirms it, nothing more is sent.
        up[0].done.store(true, Ordering::Release);
        let (mut up, mut inst) = (Vec::new(), Vec::new());
        t.frame(&cam, [100.0, 100.0], 1.0, 8, &mut up, &mut inst);
        assert!(up.is_empty());
    }
}
