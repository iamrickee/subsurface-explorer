//! County package: the compact, permanent data the app loads for one county.
//!
//! ```text
//! data/processed/manifest.json        every county: status, reason, package size
//! data/processed/<Slug>/meta.json     bounds, local origin, column, sources, counts
//!                       dem.bin       lidar DEM pyramid, tiled, 1 cm quantized
//!                       wells.bin     one row per well (struct of arrays)
//!                       intervals.bin logged intervals, wells index into these
//!                       picks.bin     unit-top picks derived from intervals
//!                       geology.bin   surficial geology polygons, triangulated
//! ```
//!
//! Horizontal coordinates in the binaries are `f32` metres relative to
//! `Meta::origin` (EPSG:26915), so they keep millimetre precision on the GPU.
//! Elevations are absolute metres (NAVD88); depths are metres below the collar.

use crate::Bbox;
use crate::grid::Grid;
use crate::pack::{self, Kind, Reader, Result, Writer, invalid};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Version of the package as a whole (meta.json `format`).
pub const FORMAT: u32 = 1;

/// Unit index meaning "no unit".
pub const NO_UNIT: u8 = 255;
/// Pseudo-unit for the bedrock surface (top of whichever formation subcrops).
pub const BEDROCK_TOP: u8 = 254;

// ---------------------------------------------------------------- materials

/// What an interval is made of, as far as the model is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Material {
    /// No interpretation, or a non-geologic code (no record, pit, pavement).
    None = 0,
    /// Sand and/or gravel: aquifer material.
    Coarse = 1,
    /// Clay, silt, till: aquitard material.
    Fine = 2,
    /// Peat, muck.
    Organic = 3,
    /// Man-made fill.
    Fill = 4,
    /// Unconsolidated, texture unknown.
    Sediment = 5,
    /// Bedrock (formation in the interval's unit, if known).
    Bedrock = 6,
}

impl Material {
    pub const ALL: [Material; 7] = [
        Material::None,
        Material::Coarse,
        Material::Fine,
        Material::Organic,
        Material::Fill,
        Material::Sediment,
        Material::Bedrock,
    ];

    pub fn from_u8(v: u8) -> Option<Self> {
        Self::ALL.get(v as usize).copied()
    }

    pub fn is_unconsolidated(self) -> bool {
        matches!(
            self,
            Material::Coarse
                | Material::Fine
                | Material::Organic
                | Material::Fill
                | Material::Sediment
        )
    }
}

// ---------------------------------------------------------------- dictionary

/// Dictionary-encoded strings: `values[idx[k]]` is row k.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dict {
    pub values: Vec<String>,
    pub idx: Vec<u32>,
    lookup: HashMap<String, u32>,
}

impl Dict {
    pub fn push(&mut self, s: &str) {
        let k = match self.lookup.get(s) {
            Some(&k) => k,
            None => {
                let k = self.values.len() as u32;
                self.values.push(s.to_string());
                self.lookup.insert(s.to_string(), k);
                k
            }
        };
        self.idx.push(k);
    }

    pub fn get(&self, row: usize) -> &str {
        &self.values[self.idx[row] as usize]
    }

    pub fn len(&self) -> usize {
        self.idx.len()
    }

    pub fn is_empty(&self) -> bool {
        self.idx.is_empty()
    }

    fn write(&self, w: &mut Writer) {
        w.strs(&self.values);
        w.u32s(&self.idx);
    }

    fn read(r: &mut Reader) -> Result<Self> {
        let values = r.strs()?;
        let idx = r.u32s()?;
        if let Some(bad) = idx.iter().find(|&&k| k as usize >= values.len()) {
            return invalid(format!("dictionary index {bad} >= {}", values.len()));
        }
        let lookup = values
            .iter()
            .enumerate()
            .map(|(k, v)| (v.clone(), k as u32))
            .collect();
        Ok(Self {
            values,
            idx,
            lookup,
        })
    }
}

fn check_len(name: &str, n: usize, cols: &[(&str, usize)]) -> Result<()> {
    for (c, len) in cols {
        if *len != n {
            return invalid(format!("{name}: column {c} has {len} rows, expected {n}"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- DEM

/// Tile edge in cells.
pub const DEM_TILE: usize = 256;
const DEM_VERSION: u16 = 1;
/// Tiles per side of one chunk file in the split (web) layout.
pub const DEM_CHUNK: usize = 8;
const DEM_SPLIT_VERSION: u16 = 1;
/// Quantization code reserved for NoData.
const Q_NODATA: u16 = u16::MAX;

/// One level of the DEM pyramid: a grid cut into `DEM_TILE`-square tiles
/// (edge tiles are smaller), each compressed on its own so a viewer can
/// decode just the tiles it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct DemLevel {
    pub x0: f64,
    pub y0: f64,
    pub cell: f64,
    pub nx: usize,
    pub ny: usize,
    /// Compressed tiles, row-major starting from the south-west tile. Empty
    /// until downloaded for a split DEM's chunked levels (see [`Dem::split`]).
    pub tiles: Vec<OnceLock<Vec<u8>>>,
}

impl DemLevel {
    pub fn tiles_x(&self) -> usize {
        self.nx.div_ceil(DEM_TILE)
    }

    pub fn tiles_y(&self) -> usize {
        self.ny.div_ceil(DEM_TILE)
    }

    /// Whether a tile's bytes are here (always, unless the DEM is split).
    pub fn ready(&self, tx: usize, ty: usize) -> bool {
        tx < self.tiles_x()
            && self
                .tiles
                .get(ty * self.tiles_x() + tx)
                .is_some_and(|t| t.get().is_some())
    }

    /// Decode one tile as a grid positioned in package coordinates.
    pub fn tile(&self, tx: usize, ty: usize) -> Result<Grid> {
        let (i0, j0) = (tx * DEM_TILE, ty * DEM_TILE);
        if tx >= self.tiles_x() || ty >= self.tiles_y() {
            return invalid(format!("tile ({tx}, {ty}) out of range"));
        }
        let (w, h) = (DEM_TILE.min(self.nx - i0), DEM_TILE.min(self.ny - j0));
        let Some(bytes) = self.tiles[ty * self.tiles_x() + tx].get() else {
            return Err(pack::Error::NotLoaded);
        };
        let data = decode_tile(bytes, w, h)?;
        Ok(Grid {
            x0: self.x0 + i0 as f64 * self.cell,
            y0: self.y0 + j0 as f64 * self.cell,
            cell: self.cell,
            nx: w,
            ny: h,
            data,
        })
    }

    /// Decode every tile into one grid.
    pub fn grid(&self) -> Result<Grid> {
        let mut g = Grid::new(self.x0, self.y0, self.cell, self.nx, self.ny);
        for ty in 0..self.tiles_y() {
            for tx in 0..self.tiles_x() {
                let t = self.tile(tx, ty)?;
                for j in 0..t.ny {
                    let dst = (ty * DEM_TILE + j) * self.nx + tx * DEM_TILE;
                    g.data[dst..dst + t.nx].copy_from_slice(&t.data[j * t.nx..(j + 1) * t.nx]);
                }
            }
        }
        Ok(g)
    }
}

/// One chunk file of a split DEM: `DEM_CHUNK` × `DEM_CHUNK` tiles of a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChunkKey {
    pub level: u8,
    pub cx: u16,
    pub cy: u16,
}

impl ChunkKey {
    /// Path of the chunk file, relative to the package directory.
    pub fn file(&self) -> String {
        format!("dem/{}_{}_{}.bin", self.level, self.cx, self.cy)
    }
}

/// Download bookkeeping for a split DEM, shared by everything sampling it.
#[derive(Default)]
struct Lazy {
    requested: Mutex<HashSet<ChunkKey>>,
    queue: Mutex<Vec<ChunkKey>>,
    generation: AtomicU64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Dem {
    /// Finest first; each level halves the resolution of the one before.
    pub levels: Vec<DemLevel>,
    lazy: Option<Arc<LazyRef>>,
}

/// Wrapper so `Dem` keeps `Debug` and `PartialEq` (identity, not contents).
struct LazyRef(Lazy);

impl PartialEq for LazyRef {
    fn eq(&self, o: &Self) -> bool {
        std::ptr::eq(self, o)
    }
}

impl std::fmt::Debug for LazyRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lazy")
    }
}

impl Dem {
    /// Tile and quantize a pyramid. Heights keep `quantum` metres precision
    /// (error ≤ quantum/2) unless a tile's relief exceeds 65534 quanta, in
    /// which case that tile uses a coarser step.
    pub fn from_grids(grids: &[Grid], quantum: f32) -> Dem {
        let levels = grids
            .iter()
            .map(|g| {
                let (tx, ty) = (g.nx.div_ceil(DEM_TILE), g.ny.div_ceil(DEM_TILE));
                let mut tiles = Vec::with_capacity(tx * ty);
                for ty in 0..ty {
                    for tx in 0..tx {
                        let (i0, j0) = (tx * DEM_TILE, ty * DEM_TILE);
                        let (w, h) = (DEM_TILE.min(g.nx - i0), DEM_TILE.min(g.ny - j0));
                        let mut vals = Vec::with_capacity(w * h);
                        for j in j0..j0 + h {
                            vals.extend_from_slice(&g.data[j * g.nx + i0..j * g.nx + i0 + w]);
                        }
                        tiles.push(OnceLock::from(encode_tile(&vals, w, quantum)));
                    }
                }
                DemLevel {
                    x0: g.x0,
                    y0: g.y0,
                    cell: g.cell,
                    nx: g.nx,
                    ny: g.ny,
                    tiles,
                }
            })
            .collect();
        Dem { levels, lazy: None }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.u32(self.levels.len() as u32);
        for l in &self.levels {
            w.f64(l.x0);
            w.f64(l.y0);
            w.f64(l.cell);
            w.u32(l.nx as u32);
            w.u32(l.ny as u32);
            w.u32(l.tiles.len() as u32);
            for t in &l.tiles {
                w.u8s(t.get().expect("encoding a split DEM with tiles missing"));
            }
        }
        pack::seal_stored(Kind::Dem, DEM_VERSION, &w.buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<Dem> {
        let body = pack::open(bytes, Kind::Dem, DEM_VERSION)?;
        let mut r = Reader::new(&body);
        let n = r.u32()? as usize;
        let mut levels = Vec::with_capacity(n.min(32));
        for _ in 0..n {
            let (x0, y0, cell) = (r.f64()?, r.f64()?, r.f64()?);
            let (nx, ny) = (r.u32()? as usize, r.u32()? as usize);
            let nt = r.u32()? as usize;
            if nt != nx.div_ceil(DEM_TILE) * ny.div_ceil(DEM_TILE) {
                return invalid(format!("DEM level {nx}x{ny} has {nt} tiles"));
            }
            let tiles = (0..nt)
                .map(|_| r.u8s().map(OnceLock::from))
                .collect::<Result<_>>()?;
            levels.push(DemLevel {
                x0,
                y0,
                cell,
                nx,
                ny,
                tiles,
            });
        }
        r.finish()?;
        Ok(Dem { levels, lazy: None })
    }

    // ------------------------------------------------------------ split layout

    /// Split for the web: an index holding every level's header plus the
    /// coarsest levels' tiles (as many as fit in `inline_bytes`, and always the
    /// coarsest), and the finer levels as chunk files of `DEM_CHUNK`² tiles.
    /// The app downloads the index up front and chunks as the view needs them.
    pub fn split(&self, inline_bytes: usize) -> (Vec<u8>, Vec<(ChunkKey, Vec<u8>)>) {
        let size =
            |l: &DemLevel| -> usize { l.tiles.iter().map(|t| t.get().map_or(0, Vec::len)).sum() };
        // Levels from `first_inline` (finest inlined) to the coarsest go in the index.
        let mut first_inline = self.levels.len().saturating_sub(1);
        let mut total = self.levels.last().map_or(0, size);
        while first_inline > 0 && total + size(&self.levels[first_inline - 1]) <= inline_bytes {
            first_inline -= 1;
            total += size(&self.levels[first_inline]);
        }
        let mut w = Writer::default();
        w.u32(self.levels.len() as u32);
        let mut chunks = Vec::new();
        for (k, l) in self.levels.iter().enumerate() {
            w.f64(l.x0);
            w.f64(l.y0);
            w.f64(l.cell);
            w.u32(l.nx as u32);
            w.u32(l.ny as u32);
            let inline = k >= first_inline;
            w.u8(u8::from(inline));
            let bytes = |i: usize| {
                l.tiles[i]
                    .get()
                    .expect("splitting a DEM with tiles missing")
            };
            if inline {
                for i in 0..l.tiles.len() {
                    w.u8s(bytes(i));
                }
                continue;
            }
            let (ntx, nty) = (l.tiles_x(), l.tiles_y());
            for cy in 0..nty.div_ceil(DEM_CHUNK) {
                for cx in 0..ntx.div_ceil(DEM_CHUNK) {
                    let mut c = Writer::default();
                    for ty in cy * DEM_CHUNK..((cy + 1) * DEM_CHUNK).min(nty) {
                        for tx in cx * DEM_CHUNK..((cx + 1) * DEM_CHUNK).min(ntx) {
                            c.u8s(bytes(ty * ntx + tx));
                        }
                    }
                    let key = ChunkKey {
                        level: k as u8,
                        cx: cx as u16,
                        cy: cy as u16,
                    };
                    chunks.push((
                        key,
                        pack::seal_stored(Kind::DemChunk, DEM_SPLIT_VERSION, &c.buf),
                    ));
                }
            }
        }
        (
            pack::seal_stored(Kind::DemIndex, DEM_SPLIT_VERSION, &w.buf),
            chunks,
        )
    }

    /// Read a split DEM's index. Chunked levels start empty: samplers see
    /// [`pack::Error::NotLoaded`], call [`Dem::request`], and the app feeds the
    /// downloaded chunks to [`Dem::add_chunk`].
    pub fn decode_index(bytes: &[u8]) -> Result<Dem> {
        let body = pack::open(bytes, Kind::DemIndex, DEM_SPLIT_VERSION)?;
        let mut r = Reader::new(&body);
        let n = r.u32()? as usize;
        let mut levels = Vec::with_capacity(n.min(32));
        for _ in 0..n {
            let (x0, y0, cell) = (r.f64()?, r.f64()?, r.f64()?);
            let (nx, ny) = (r.u32()? as usize, r.u32()? as usize);
            let nt = nx.div_ceil(DEM_TILE) * ny.div_ceil(DEM_TILE);
            let tiles = if r.u8()? == 1 {
                (0..nt)
                    .map(|_| r.u8s().map(OnceLock::from))
                    .collect::<Result<_>>()?
            } else {
                (0..nt).map(|_| OnceLock::new()).collect()
            };
            levels.push(DemLevel {
                x0,
                y0,
                cell,
                nx,
                ny,
                tiles,
            });
        }
        r.finish()?;
        if levels.last().is_some_and(|l| !l.ready(0, 0)) {
            return invalid("split DEM index lacks its coarsest level");
        }
        Ok(Dem {
            levels,
            lazy: Some(Arc::new(LazyRef(Lazy::default()))),
        })
    }

    /// Whether this DEM downloads its finer levels on demand.
    pub fn is_split(&self) -> bool {
        self.lazy.is_some()
    }

    /// Ask for the chunk holding a tile (no-op unless split, or if already asked).
    pub fn request(&self, level: usize, tx: usize, ty: usize) {
        let Some(l) = &self.lazy else { return };
        let key = ChunkKey {
            level: level as u8,
            cx: (tx / DEM_CHUNK) as u16,
            cy: (ty / DEM_CHUNK) as u16,
        };
        if l.0.requested.lock().unwrap().insert(key) {
            l.0.queue.lock().unwrap().push(key);
        }
    }

    /// Chunks asked for since the last call (for the app to download).
    pub fn take_requests(&self) -> Vec<ChunkKey> {
        self.lazy
            .as_ref()
            .map(|l| std::mem::take(&mut *l.0.queue.lock().unwrap()))
            .unwrap_or_default()
    }

    /// Forget a request whose download failed, so it is asked for again.
    pub fn forget_request(&self, key: ChunkKey) {
        if let Some(l) = &self.lazy {
            l.0.requested.lock().unwrap().remove(&key);
        }
    }

    /// Bumped every time a chunk arrives (to redo work done on coarser data).
    pub fn generation(&self) -> u64 {
        self.lazy
            .as_ref()
            .map_or(0, |l| l.0.generation.load(Ordering::Acquire))
    }

    /// Store a downloaded chunk's tiles.
    pub fn add_chunk(&self, key: ChunkKey, bytes: &[u8]) -> Result<()> {
        let body = pack::open(bytes, Kind::DemChunk, DEM_SPLIT_VERSION)?;
        let Some(l) = self.levels.get(key.level as usize) else {
            return invalid(format!("chunk {key:?}: no such level"));
        };
        let (ntx, nty) = (l.tiles_x(), l.tiles_y());
        let (cx, cy) = (key.cx as usize, key.cy as usize);
        if cx * DEM_CHUNK >= ntx || cy * DEM_CHUNK >= nty {
            return invalid(format!("chunk {key:?} out of range"));
        }
        let mut r = Reader::new(&body);
        for ty in cy * DEM_CHUNK..((cy + 1) * DEM_CHUNK).min(nty) {
            for tx in cx * DEM_CHUNK..((cx + 1) * DEM_CHUNK).min(ntx) {
                let b = r.u8s()?;
                let _ = l.tiles[ty * ntx + tx].set(b);
            }
        }
        r.finish()?;
        if let Some(lz) = &self.lazy {
            lz.0.generation.fetch_add(1, Ordering::AcqRel);
        }
        Ok(())
    }
}

/// Tile layout: `f32 min, f32 step`, then one zstd frame holding the u16
/// codes (65535 = NoData) as prediction residuals. The predictor is JPEG-LS's
/// median edge detector over the left, lower and lower-left neighbours (exact
/// on planar slopes); residuals are zigzag-coded and byte-planed (all low
/// bytes, then all high bytes) so zstd sees long runs of small values.
/// An all-NoData tile is just `NaN, 0`.
fn encode_tile(vals: &[f32], w: usize, quantum: f32) -> Vec<u8> {
    let mut out = Vec::new();
    let Some((lo, hi)) = vals
        .iter()
        .filter(|v| !v.is_nan())
        .fold(None, |a, &v| match a {
            None => Some((v, v)),
            Some((l, h)) => Some((f32::min(l, v), f32::max(h, v))),
        })
    else {
        out.extend(f32::NAN.to_le_bytes());
        out.extend(0f32.to_le_bytes());
        return out;
    };
    let step = quantum.max((hi - lo) / f32::from(Q_NODATA - 1));
    let codes: Vec<u16> = vals
        .iter()
        .map(|&v| {
            if v.is_nan() {
                Q_NODATA
            } else {
                (((v - lo) / step).round() as u16).min(Q_NODATA - 1)
            }
        })
        .collect();
    let n = codes.len();
    let mut planes = vec![0u8; 2 * n];
    for k in 0..n {
        let z = zigzag(codes[k].wrapping_sub(predict(&codes, k, w)));
        planes[k] = z as u8;
        planes[n + k] = (z >> 8) as u8;
    }
    out.extend(lo.to_le_bytes());
    out.extend(step.to_le_bytes());
    out.extend(pack::zstd_compress(&planes));
    out
}

fn decode_tile(b: &[u8], w: usize, h: usize) -> Result<Vec<f32>> {
    let n = w * h;
    if b.len() < 8 {
        return invalid("DEM tile shorter than its header");
    }
    let lo = f32::from_le_bytes(b[0..4].try_into().unwrap());
    let step = f32::from_le_bytes(b[4..8].try_into().unwrap());
    if lo.is_nan() {
        return Ok(vec![f32::NAN; n]);
    }
    let planes = pack::zstd_decompress(&b[8..], 2 * n)?;
    if planes.len() != 2 * n {
        return invalid(format!(
            "DEM tile has {} bytes, expected {}",
            planes.len(),
            2 * n
        ));
    }
    let mut codes = vec![0u16; n];
    for k in 0..n {
        let z = u16::from(planes[k]) | (u16::from(planes[n + k]) << 8);
        codes[k] = unzigzag(z).wrapping_add(predict(&codes, k, w));
    }
    Ok(codes
        .into_iter()
        .map(|c| {
            if c == Q_NODATA {
                f32::NAN
            } else {
                lo + f32::from(c) * step
            }
        })
        .collect())
}

/// JPEG-LS median edge detector from already-coded neighbours: a = left,
/// b = below (previous row), c = below-left. First row uses a, first column b.
fn predict(codes: &[u16], k: usize, w: usize) -> u16 {
    let (col, row) = (k % w, k / w);
    match (col, row) {
        (0, 0) => 0,
        (_, 0) => codes[k - 1],
        (0, _) => codes[k - w],
        _ => {
            let (a, b, c) = (
                i32::from(codes[k - 1]),
                i32::from(codes[k - w]),
                i32::from(codes[k - w - 1]),
            );
            let p = if c >= a.max(b) {
                a.min(b)
            } else if c <= a.min(b) {
                a.max(b)
            } else {
                a + b - c
            };
            p as u16
        }
    }
}

fn zigzag(d: u16) -> u16 {
    let s = d as i16;
    ((s << 1) ^ (s >> 15)) as u16
}

fn unzigzag(z: u16) -> u16 {
    ((z >> 1) as i16 ^ -((z & 1) as i16)) as u16
}

// ---------------------------------------------------------------- wells

/// Bit flags in `Wells::flags`.
pub mod well_flag {
    /// Inside the county itself (not just its buffer).
    pub const IN_COUNTY: u16 = 1;
    /// Collar elevation came from CWI because the DEM had no value there.
    pub const COLLAR_FROM_CWI: u16 = 2;
    /// CWI elevation and the DEM disagree beyond the method's tolerance.
    pub const ELEV_DISAGREE: u16 = 4;
    /// Location is not field-verified to ~25 m (section centroid, unknown, ...).
    pub const LOC_POOR: u16 = 8;
    /// Stratigraphy interpreted by a geologist (not the driller's log alone).
    pub const STRAT_GEOLOGIST: u16 = 16;
    /// At least one interval is bedrock.
    pub const REACHES_BEDROCK: u16 = 32;
    /// Intervals overlap, have gaps, invert, or run past the total depth.
    pub const LOG_IRREGULAR: u16 = 64;
}

const WELLS_VERSION: u16 = 1;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wells {
    /// CWI `relateid` (numeric).
    pub id: Vec<u32>,
    pub x: Vec<f32>,
    pub y: Vec<f32>,
    /// Ground elevation used by the model: the DEM at the well, else CWI.
    pub collar: Vec<f32>,
    /// Elevation reported in CWI, converted to metres (NaN if missing).
    pub cwi_elev: Vec<f32>,
    /// Total depth below collar, metres (NaN if unknown).
    pub depth: Vec<f32>,
    /// CWI `depth2bdrk`, metres (NaN if bedrock not reached or not recorded).
    pub bedrock_depth: Vec<f32>,
    /// CWI `gcm_code` (location method), `elev_mc`, `strat_mc`, `use_c`.
    pub loc_method: Dict,
    pub elev_method: Dict,
    pub strat_method: Dict,
    pub use_code: Dict,
    pub flags: Vec<u16>,
    /// Interval range: `first_interval[k] .. first_interval[k] + n_intervals[k]`.
    pub first_interval: Vec<u32>,
    pub n_intervals: Vec<u16>,
}

impl Wells {
    pub fn len(&self) -> usize {
        self.id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.id.is_empty()
    }

    pub fn intervals(&self, k: usize) -> std::ops::Range<usize> {
        let a = self.first_interval[k] as usize;
        a..a + self.n_intervals[k] as usize
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.u32s(&self.id);
        w.f32s(&self.x);
        w.f32s(&self.y);
        w.f32s(&self.collar);
        w.f32s(&self.cwi_elev);
        w.f32s(&self.depth);
        w.f32s(&self.bedrock_depth);
        self.loc_method.write(&mut w);
        self.elev_method.write(&mut w);
        self.strat_method.write(&mut w);
        self.use_code.write(&mut w);
        w.u16s(&self.flags);
        w.u32s(&self.first_interval);
        w.u16s(&self.n_intervals);
        pack::seal(Kind::Wells, WELLS_VERSION, &w.buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<Wells> {
        let body = pack::open(bytes, Kind::Wells, WELLS_VERSION)?;
        let mut r = Reader::new(&body);
        let w = Wells {
            id: r.u32s()?,
            x: r.f32s()?,
            y: r.f32s()?,
            collar: r.f32s()?,
            cwi_elev: r.f32s()?,
            depth: r.f32s()?,
            bedrock_depth: r.f32s()?,
            loc_method: Dict::read(&mut r)?,
            elev_method: Dict::read(&mut r)?,
            strat_method: Dict::read(&mut r)?,
            use_code: Dict::read(&mut r)?,
            flags: r.u16s()?,
            first_interval: r.u32s()?,
            n_intervals: r.u16s()?,
        };
        r.finish()?;
        let n = w.id.len();
        check_len(
            "wells",
            n,
            &[
                ("x", w.x.len()),
                ("y", w.y.len()),
                ("collar", w.collar.len()),
                ("cwi_elev", w.cwi_elev.len()),
                ("depth", w.depth.len()),
                ("bedrock_depth", w.bedrock_depth.len()),
                ("loc_method", w.loc_method.len()),
                ("elev_method", w.elev_method.len()),
                ("strat_method", w.strat_method.len()),
                ("use_code", w.use_code.len()),
                ("flags", w.flags.len()),
                ("first_interval", w.first_interval.len()),
                ("n_intervals", w.n_intervals.len()),
            ],
        )?;
        Ok(w)
    }
}

// ---------------------------------------------------------------- intervals

const INTERVALS_VERSION: u16 = 1;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Intervals {
    /// Depth below collar, metres.
    pub top: Vec<f32>,
    pub bot: Vec<f32>,
    /// CWI `strat` code (e.g. QFUB, OSTP; empty if uninterpreted).
    pub strat: Dict,
    /// CWI `lith_prim` code.
    pub lith: Dict,
    /// Driller's description, as written.
    pub desc: Dict,
    pub material: Vec<u8>,
    /// Column unit index (`Meta::column`), or `NO_UNIT`. A code spanning two
    /// formations (e.g. OSPC, St. Peter–Prairie du Chien) has `unit` = the
    /// upper one and `unit_lower` = the lower one; otherwise they're equal.
    pub unit: Vec<u8>,
    pub unit_lower: Vec<u8>,
}

impl Intervals {
    pub fn len(&self) -> usize {
        self.top.len()
    }

    pub fn is_empty(&self) -> bool {
        self.top.is_empty()
    }

    pub fn material(&self, k: usize) -> Material {
        Material::from_u8(self.material[k]).unwrap_or(Material::None)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.f32s(&self.top);
        w.f32s(&self.bot);
        self.strat.write(&mut w);
        self.lith.write(&mut w);
        self.desc.write(&mut w);
        w.u8s(&self.material);
        w.u8s(&self.unit);
        w.u8s(&self.unit_lower);
        pack::seal(Kind::Intervals, INTERVALS_VERSION, &w.buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<Intervals> {
        let body = pack::open(bytes, Kind::Intervals, INTERVALS_VERSION)?;
        let mut r = Reader::new(&body);
        let v = Intervals {
            top: r.f32s()?,
            bot: r.f32s()?,
            strat: Dict::read(&mut r)?,
            lith: Dict::read(&mut r)?,
            desc: Dict::read(&mut r)?,
            material: r.u8s()?,
            unit: r.u8s()?,
            unit_lower: r.u8s()?,
        };
        r.finish()?;
        check_len(
            "intervals",
            v.top.len(),
            &[
                ("bot", v.bot.len()),
                ("strat", v.strat.len()),
                ("lith", v.lith.len()),
                ("desc", v.desc.len()),
                ("material", v.material.len()),
                ("unit", v.unit.len()),
                ("unit_lower", v.unit_lower.len()),
            ],
        )?;
        if let Some(m) = v.material.iter().find(|&&m| Material::from_u8(m).is_none()) {
            return invalid(format!("unknown material code {m}"));
        }
        Ok(v)
    }
}

// ---------------------------------------------------------------- picks

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum PickKind {
    /// The well passes from a different, known material into the unit here:
    /// an observed top.
    Top = 0,
    /// The well ends above the unit: its top is somewhere below `elev`
    /// (a censored observation, e.g. bedrock not reached).
    Below = 1,
}

/// Bit flags in `Picks::flags`.
pub mod pick_flag {
    /// Unit sits above a unit that belongs higher in the column.
    pub const OUT_OF_ORDER: u8 = 1;
    /// What lies directly above the contact is unknown or unmapped, so the
    /// contact may be higher than recorded.
    pub const CONTACT_UNCERTAIN: u8 = 2;
    /// Copied from the well's flags for convenience.
    pub const LOC_POOR: u8 = 4;
    pub const ELEV_SUSPECT: u8 = 8;
    /// Driller's log only, no geologist interpretation.
    pub const DRILLER_ONLY: u8 = 16;
}

const PICKS_VERSION: u16 = 1;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picks {
    /// Row in `Wells`.
    pub well: Vec<u32>,
    /// Column unit index, or `BEDROCK_TOP`.
    pub unit: Vec<u8>,
    pub kind: Vec<u8>,
    /// Elevation of the top (or of the well bottom for `Below`), metres.
    pub elev: Vec<f32>,
    /// Same, as depth below the collar.
    pub depth: Vec<f32>,
    pub flags: Vec<u8>,
}

impl Picks {
    pub fn len(&self) -> usize {
        self.well.len()
    }

    pub fn is_empty(&self) -> bool {
        self.well.is_empty()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.u32s(&self.well);
        w.u8s(&self.unit);
        w.u8s(&self.kind);
        w.f32s(&self.elev);
        w.f32s(&self.depth);
        w.u8s(&self.flags);
        pack::seal(Kind::Picks, PICKS_VERSION, &w.buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<Picks> {
        let body = pack::open(bytes, Kind::Picks, PICKS_VERSION)?;
        let mut r = Reader::new(&body);
        let p = Picks {
            well: r.u32s()?,
            unit: r.u8s()?,
            kind: r.u8s()?,
            elev: r.f32s()?,
            depth: r.f32s()?,
            flags: r.u8s()?,
        };
        r.finish()?;
        check_len(
            "picks",
            p.well.len(),
            &[
                ("unit", p.unit.len()),
                ("kind", p.kind.len()),
                ("elev", p.elev.len()),
                ("depth", p.depth.len()),
                ("flags", p.flags.len()),
            ],
        )?;
        if p.kind.iter().any(|&k| k > PickKind::Below as u8) {
            return invalid("unknown pick kind");
        }
        Ok(p)
    }
}

// ---------------------------------------------------------------- geology

const GEOLOGY_VERSION: u16 = 1;

/// Surface geology polygons plus the county outline. Rings and triangles
/// index one shared vertex array.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geology {
    /// Per map unit: code (e.g. "al"), description, lithology.
    pub unit_code: Vec<String>,
    pub unit_desc: Vec<String>,
    pub unit_lith: Vec<String>,
    pub x: Vec<f32>,
    pub y: Vec<f32>,
    /// Per polygon: unit index, and its rings `ring_start[poly_ring[p]..poly_ring[p+1]]`
    /// (first ring is the exterior).
    pub poly_unit: Vec<u16>,
    pub poly_ring: Vec<u32>,
    /// Ring r is vertices `ring_start[r]..ring_start[r+1]` (not closed: the
    /// last vertex is not a repeat of the first).
    pub ring_start: Vec<u32>,
    /// Triangles (vertex indices, 3 per triangle); polygon p owns
    /// `tri_start[p]..tri_start[p+1]` (in indices, not triangles).
    pub tri_start: Vec<u32>,
    pub tris: Vec<u32>,
    /// County boundary rings, as ranges of `ring_start` like a polygon.
    pub outline_rings: Vec<u32>,
}

impl Geology {
    pub fn polygons(&self) -> usize {
        self.poly_unit.len()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.strs(&self.unit_code);
        w.strs(&self.unit_desc);
        w.strs(&self.unit_lith);
        w.f32s(&self.x);
        w.f32s(&self.y);
        w.u16s(&self.poly_unit);
        w.u32s(&self.poly_ring);
        w.u32s(&self.ring_start);
        w.u32s(&self.tri_start);
        w.u32s(&self.tris);
        w.u32s(&self.outline_rings);
        pack::seal(Kind::Geology, GEOLOGY_VERSION, &w.buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<Geology> {
        let body = pack::open(bytes, Kind::Geology, GEOLOGY_VERSION)?;
        let mut r = Reader::new(&body);
        let g = Geology {
            unit_code: r.strs()?,
            unit_desc: r.strs()?,
            unit_lith: r.strs()?,
            x: r.f32s()?,
            y: r.f32s()?,
            poly_unit: r.u16s()?,
            poly_ring: r.u32s()?,
            ring_start: r.u32s()?,
            tri_start: r.u32s()?,
            tris: r.u32s()?,
            outline_rings: r.u32s()?,
        };
        r.finish()?;
        g.validate()?;
        Ok(g)
    }

    /// Every index in range and every range monotonic.
    pub fn validate(&self) -> Result<()> {
        let nu = self.unit_code.len();
        check_len(
            "geology units",
            nu,
            &[
                ("desc", self.unit_desc.len()),
                ("lith", self.unit_lith.len()),
            ],
        )?;
        check_len("geology vertices", self.x.len(), &[("y", self.y.len())])?;
        let np = self.poly_unit.len();
        let nr = self.ring_start.len().saturating_sub(1);
        let monotonic = |v: &[u32], end: usize, what: &str| -> Result<()> {
            if v.first() != Some(&0)
                || v.last().map(|&l| l as usize) != Some(end)
                || v.windows(2).any(|w| w[0] > w[1])
            {
                return invalid(format!("geology {what} ranges are inconsistent"));
            }
            Ok(())
        };
        if self.poly_unit.iter().any(|&u| u as usize >= nu) {
            return invalid("geology polygon unit out of range");
        }
        if self.poly_ring.len() != np + 1 || self.tri_start.len() != np + 1 {
            return invalid("geology polygon tables have the wrong length");
        }
        if !self.outline_rings.is_empty() {
            if self.outline_rings.len() != 2 {
                return invalid("geology outline must be one ring range");
            }
            let (a, b) = (
                self.outline_rings[0] as usize,
                self.outline_rings[1] as usize,
            );
            if a > b || b > nr {
                return invalid("geology outline ring range out of bounds");
            }
        }
        let poly_ring_end = self.poly_ring.last().copied().unwrap_or(0) as usize;
        monotonic(&self.poly_ring, poly_ring_end, "ring")?;
        if poly_ring_end > nr {
            return invalid("geology polygon rings exceed the ring table");
        }
        monotonic(&self.ring_start, self.x.len(), "vertex")?;
        monotonic(&self.tri_start, self.tris.len(), "triangle")?;
        if !self.tris.len().is_multiple_of(3)
            || self.tris.iter().any(|&t| t as usize >= self.x.len())
        {
            return invalid("geology triangles out of range");
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- meta.json

/// A modelled unit, top of the column first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unit {
    /// Short id, e.g. "ostp".
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DemInfo {
    /// Cell size of each pyramid level, finest first.
    pub cells: Vec<f64>,
    pub tile: usize,
    /// Height quantization step, metres.
    pub quantum: f32,
    /// Source grid and how it was resampled.
    pub source: String,
    /// Fraction of finest-level cells with a value.
    pub coverage: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// Clean picks of one unit compared with a reference surface at the wells
/// (pick elevation minus reference), metres.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RefCheck {
    pub reference: String,
    pub unit: String,
    pub n: usize,
    pub median_m: f32,
    /// Median absolute deviation from the median.
    pub mad_m: f32,
    /// 90th percentile of |difference|.
    pub p90_abs_m: f32,
}

/// A modelled surface baked onto a regular grid: a mean and a standard
/// deviation grid, each in the tiled `dem.bin` format (one level).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceInfo {
    /// Short id, e.g. "bedrock".
    pub id: String,
    /// What the grids hold, e.g. "depth of the bedrock surface below ground (m)".
    pub quantity: String,
    /// Files under `surfaces/`.
    pub mean_file: String,
    pub sd_file: String,
    pub cell: f64,
    /// Interpolator and fitted variogram, human-readable.
    pub method: String,
    pub variogram: String,
    /// Observations the surface was fitted to.
    pub wells: usize,
    /// Spatially blocked cross-validation of the same model (docs/VALIDATION.md);
    /// None where there was nothing to hold out.
    pub cv_block_m: f64,
    pub cv_mae_m: Option<f64>,
    pub cv_rmse_m: Option<f64>,
    /// Share of held-out wells inside the ±1.96 sd band.
    pub cv_cover_95: Option<f64>,
}

/// A reference grid stored in the package (same tiled format as `dem.bin`, one level).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    /// File name under `reference/`.
    pub file: String,
    /// What the values are, e.g. "bedrock surface elevation (m)".
    pub quantity: String,
    /// Column unit id when the grid is a formation top, else empty.
    pub unit: String,
    /// Who made it and from which file.
    pub source: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceRef {
    pub path: String,
    pub url: String,
    pub downloaded: String,
    pub sha256: String,
    pub license: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PickCounts {
    pub top: usize,
    pub below: usize,
    /// Of the tops, how many have no quality flag set.
    pub clean_tops: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    pub wells: usize,
    pub wells_in_county: usize,
    pub wells_with_strat: usize,
    pub wells_reaching_bedrock: usize,
    pub intervals: usize,
    /// Intervals per material (snake_case names).
    pub materials: BTreeMap<String, usize>,
    /// Intervals whose code the mapping file doesn't list.
    pub unmapped_intervals: usize,
    /// Picks per unit id ("bedrock_top" for the bedrock surface).
    pub picks: BTreeMap<String, PickCounts>,
    pub geology_polygons: usize,
    pub geology_units: usize,
    /// Collar elevation QA.
    pub collar_from_cwi: usize,
    pub elev_disagree: usize,
    /// Other data-quality counters (named, e.g. "bedrock_depth_mismatch").
    pub qa: BTreeMap<String, usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub format: u32,
    pub county: String,
    pub slug: String,
    /// Minnesota's alphabetical county code (as used by CWI).
    pub cwi_code: u8,
    pub crs: u32,
    pub vertical: String,
    /// Easting, northing (EPSG:26915) and elevation subtracted from coordinates.
    pub origin: [f64; 3],
    /// Package extent (county plus buffer), absolute coordinates.
    pub extent: Bbox,
    pub county_bbox: Bbox,
    pub built: String,
    pub builder: String,
    /// Modelled units, top of the column first. Quaternary materials are not
    /// units; they're the `Material` of each interval.
    pub column: Vec<Unit>,
    pub dem: DemInfo,
    pub counts: Counts,
    pub mapping: FileInfo,
    pub mapping_reviewed: bool,
    pub files: Vec<FileInfo>,
    pub sources: Vec<SourceRef>,
    pub attribution: Vec<String>,
    /// Expert/published grids kept for validation (`reference/*.bin`), not loaded by default.
    pub references: Vec<Reference>,
    pub reference_checks: Vec<RefCheck>,
    pub notes: Vec<String>,
    /// Modelled surfaces baked onto grids (`surfaces/*.bin`, written by
    /// `ingest bake`). Absent in packages built before M4.
    #[serde(default)]
    pub surfaces: Vec<SurfaceInfo>,
    /// How the bedrock column is assembled from the baked surfaces (M5).
    #[serde(default)]
    pub column_model: Option<ColumnInfo>,
    /// The sand-and-gravel probability model for the glacial sediments (M5).
    #[serde(default)]
    pub texture_model: Option<TextureInfo>,
}

/// Parameters of the 3D indicator model for P(sand and gravel), refitted by
/// the app from the package's logs (`engine::texture`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextureInfo {
    /// Horizontal metres equivalent to one vertical metre.
    pub ratio: f64,
    /// Down-hole indicator variogram range, metres.
    pub vertical_range_m: f64,
    /// Same-elevation indicator variogram (used in the scaled 3D metric).
    pub family: String,
    pub nugget: f64,
    pub psill: f64,
    pub range_m: f64,
    /// Calibration: predictions pulled towards the overall proportion by this factor.
    pub shrink: f64,
    pub samples: usize,
    /// Blocked cross-validation (5 km blocks of wells held out).
    pub cv_brier: f64,
    pub cv_skill: f64,
    pub cv_accuracy: f64,
}

/// The bedrock column as a layer cake: the reference unit's top (surface
/// `column_ref`) and each unit's thickness (surfaces `thickness:<unit>`);
/// tops above the reference add thicknesses going up, tops below subtract
/// them going down; the bedrock surface then cuts the cake.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnInfo {
    /// Column unit id of the reference surface.
    pub reference: String,
    /// Per column unit: factor applied to the variance of its top (from an
    /// inner blocked cross-validation; 1 = uncalibrated).
    pub var_scale: Vec<f64>,
    /// Blocked cross-validation of each unit's top where it is buried.
    pub unit_cv: Vec<UnitCv>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnitCv {
    pub unit: String,
    pub n: usize,
    pub rmse_m: Option<f64>,
    /// Share of held-out tops inside the calibrated 95% band.
    pub cover_95: Option<f64>,
}

impl Meta {
    /// Unit id for a unit index, including the bedrock pseudo-unit.
    pub fn unit_id(&self, u: u8) -> &str {
        match u {
            BEDROCK_TOP => "bedrock_top",
            NO_UNIT => "none",
            _ => self.column.get(u as usize).map_or("?", |c| c.id.as_str()),
        }
    }
}

// ---------------------------------------------------------------- state package

/// `processed/state/meta.json`: the statewide base map the state view draws
/// before any county is loaded. `dem.bin` is a coarse terrain pyramid;
/// `counties.bin` is a [`Geology`] whose units are the 87 counties
/// (`unit_code` = slug, `unit_desc` = name).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateMeta {
    pub format: u32,
    pub crs: u32,
    pub vertical: String,
    /// Easting, northing and elevation subtracted from coordinates.
    pub origin: [f64; 3],
    pub extent: Bbox,
    pub built: String,
    pub builder: String,
    pub dem: DemInfo,
    /// Lowest and highest ground elevation in the state DEM, metres (absolute),
    /// so every view can share one colour ramp.
    pub elevation_range: [f32; 2],
    pub files: Vec<FileInfo>,
    pub sources: Vec<SourceRef>,
    pub attribution: Vec<String>,
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------- manifest.json

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CountyStatus {
    /// A processed package exists.
    Ready,
    /// Atlas GIS exists, package not built yet.
    Available,
    /// Atlas GIS processed, but too few wells reach bedrock for a model.
    TooFewWells,
    /// Atlas complete but published as PDF only.
    NoDigitalData,
    InProgress,
    NoAtlas,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CountyEntry {
    pub name: String,
    pub slug: String,
    pub cwi_code: u8,
    pub status: CountyStatus,
    /// Human-readable reason, shown as the tooltip for greyed-out counties.
    pub reason: String,
    pub bbox: Bbox,
    /// Total bytes of the package files, when ready.
    pub package_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub built: String,
    pub counties: Vec<CountyEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(v: &[&str]) -> Dict {
        let mut d = Dict::default();
        for s in v {
            d.push(s);
        }
        d
    }

    /// A terrain-like surface with relief, a NoData hole and odd dimensions
    /// so edge tiles are partial.
    fn terrain(nx: usize, ny: usize) -> Grid {
        let mut g = Grid::new(-1000.0, 2500.0, 10.0, nx, ny);
        for j in 0..ny {
            for i in 0..nx {
                let (x, y) = (i as f32, j as f32);
                let v = 250.0 + 40.0 * (x / 37.0).sin() * (y / 53.0).cos() + 0.013 * x * y / 10.0;
                g.set(i, j, v);
            }
        }
        for j in 100..140 {
            for i in 300..380 {
                g.set(i, j, f32::NAN);
            }
        }
        g
    }

    #[test]
    fn dem_round_trip_within_quantum() {
        let g = terrain(600, 300);
        let levels = vec![g.clone(), g.downsample2(), g.downsample2().downsample2()];
        let dem = Dem::from_grids(&levels, 0.01);
        assert_eq!(dem.levels[0].tiles.len(), 3 * 2);
        let bytes = dem.encode();
        let back = Dem::decode(&bytes).unwrap();
        assert_eq!(back, dem);
        for (orig, lvl) in levels.iter().zip(&back.levels) {
            let d = lvl.grid().unwrap();
            assert_eq!(
                (d.x0, d.y0, d.cell, d.nx, d.ny),
                (orig.x0, orig.y0, orig.cell, orig.nx, orig.ny)
            );
            for (a, b) in orig.data.iter().zip(&d.data) {
                if a.is_nan() {
                    assert!(b.is_nan());
                } else {
                    assert!((a - b).abs() <= 0.005 + 1e-4, "{a} vs {b}");
                }
            }
        }
        // A partial edge tile decodes to its own size and position.
        let t = back.levels[0].tile(2, 1).unwrap();
        assert_eq!((t.nx, t.ny), (600 - 512, 300 - 256));
        assert_eq!((t.x0, t.y0), (-1000.0 + 5120.0, 2500.0 + 2560.0));
        // Smooth terrain should compress well below 4 bytes per cell.
        let cells: usize = levels.iter().map(|l| l.nx * l.ny).sum();
        assert!(
            bytes.len() < cells,
            "{} bytes for {cells} cells",
            bytes.len()
        );
    }

    #[test]
    fn split_dem_loads_chunks_on_demand() {
        // 11 x 2 tiles at the finest level: two chunks across.
        let g = terrain(2600, 300);
        let levels = vec![g.clone(), g.downsample2(), g.downsample2().downsample2()];
        let dem = Dem::from_grids(&levels, 0.01);
        let (index, chunks) = dem.split(0);
        // Only the coarsest level is inline with no budget; the other two are chunked.
        let keys: Vec<ChunkKey> = chunks.iter().map(|c| c.0).collect();
        assert!(keys.contains(&ChunkKey {
            level: 0,
            cx: 1,
            cy: 0
        }));
        assert!(keys.iter().all(|k| k.level < 2));
        let lazy = Dem::decode_index(&index).unwrap();
        assert!(lazy.is_split());
        assert!(lazy.levels[2].ready(0, 0));
        assert!(!lazy.levels[0].ready(9, 1));
        assert!(matches!(
            lazy.levels[0].tile(9, 1),
            Err(pack::Error::NotLoaded)
        ));
        // Asking twice for tiles of the same chunk queues it once.
        lazy.request(0, 9, 1);
        lazy.request(0, 10, 0);
        let want = lazy.take_requests();
        assert_eq!(
            want,
            vec![ChunkKey {
                level: 0,
                cx: 1,
                cy: 0
            }]
        );
        assert!(lazy.take_requests().is_empty());
        let g0 = lazy.generation();
        let bytes = &chunks.iter().find(|c| c.0 == want[0]).unwrap().1;
        lazy.add_chunk(want[0], bytes).unwrap();
        assert!(lazy.generation() > g0);
        assert_eq!(
            lazy.levels[0].tile(9, 1).unwrap(),
            dem.levels[0].tile(9, 1).unwrap()
        );
        assert!(!lazy.levels[0].ready(0, 0), "other chunks stay unloaded");
        // A generous budget inlines everything.
        let (all, none) = dem.split(usize::MAX);
        assert!(none.is_empty());
        assert!(Dem::decode_index(&all).unwrap().levels[0].ready(0, 0));
    }

    #[test]
    fn dem_handles_empty_tiles_and_large_relief() {
        let mut g = Grid::new(0.0, 0.0, 30.0, 300, 10);
        for i in 0..256 {
            g.set(i, 0, i as f32 * 10.0); // 2550 m relief in one tile: coarser step
        }
        let dem = Dem::from_grids(&[g.clone()], 0.01);
        let back = Dem::decode(&dem.encode()).unwrap().levels[0]
            .grid()
            .unwrap();
        assert!((back.get(255, 0) - 2550.0).abs() < 0.03);
        assert!(back.get(0, 5).is_nan());
        assert!(back.get(299, 9).is_nan()); // second tile is all NoData
    }

    #[test]
    fn wells_intervals_picks_round_trip() {
        let wells = Wells {
            id: vec![180598, 1000034590],
            x: vec![-12.5, 3001.25],
            y: vec![0.0, -2.0],
            collar: vec![301.2, 288.0],
            cwi_elev: vec![301.0, f32::NAN],
            depth: vec![85.3, 12.0],
            bedrock_depth: vec![18.3, f32::NAN],
            loc_method: dict(&["DS1", "G6O"]),
            elev_method: dict(&["L1", ""]),
            strat_method: dict(&["Q", "D"]),
            use_code: dict(&["DO", "DO"]),
            flags: vec![well_flag::IN_COUNTY | well_flag::REACHES_BEDROCK, 0],
            first_interval: vec![0, 2],
            n_intervals: vec![2, 1],
        };
        let mut back = Wells::decode(&wells.encode()).unwrap();
        assert!(back.cwi_elev[1].is_nan());
        back.cwi_elev[1] = wells.cwi_elev[1];
        let mut orig = wells.clone();
        orig.cwi_elev[1] = back.cwi_elev[1];
        assert_eq!(back.id, orig.id);
        assert_eq!(back.loc_method.get(1), "G6O");
        assert_eq!(back.intervals(0), 0..2);
        assert_eq!(back.intervals(1), 2..3);

        let iv = Intervals {
            top: vec![0.0, 18.3, 0.0],
            bot: vec![18.3, 85.3, 12.0],
            strat: dict(&["QFUB", "OSPC", "QCUG"]),
            lith: dict(&["SAND", "SNDS", "CLAY"]),
            desc: dict(&["SAND, BROWN", "SANDROCK \"HARD\", WHITE", "CLAY"]),
            material: vec![
                Material::Coarse as u8,
                Material::Bedrock as u8,
                Material::Fine as u8,
            ],
            unit: vec![NO_UNIT, 3, NO_UNIT],
            unit_lower: vec![NO_UNIT, 4, NO_UNIT],
        };
        let back = Intervals::decode(&iv.encode()).unwrap();
        assert_eq!(back, iv);
        assert_eq!(back.desc.get(1), "SANDROCK \"HARD\", WHITE");
        assert_eq!(back.material(1), Material::Bedrock);

        let picks = Picks {
            well: vec![0, 0, 1],
            unit: vec![BEDROCK_TOP, 3, BEDROCK_TOP],
            kind: vec![
                PickKind::Top as u8,
                PickKind::Top as u8,
                PickKind::Below as u8,
            ],
            elev: vec![282.9, 282.9, 276.0],
            depth: vec![18.3, 18.3, 12.0],
            flags: vec![0, pick_flag::CONTACT_UNCERTAIN, 0],
        };
        assert_eq!(Picks::decode(&picks.encode()).unwrap(), picks);

        // Mismatched column lengths are rejected, not silently truncated.
        let mut bad = picks.clone();
        bad.elev.pop();
        assert!(Picks::decode(&bad.encode()).is_err());
        let mut bad = iv.clone();
        bad.material[0] = 99;
        assert!(Intervals::decode(&bad.encode()).is_err());
    }

    #[test]
    fn geology_round_trip_and_validation() {
        // One square with a square hole (2 triangles drawn as an example),
        // plus an outline ring.
        let g = Geology {
            unit_code: vec!["al".into()],
            unit_desc: vec!["Alluvium".into()],
            unit_lith: vec!["Sand".into()],
            x: vec![0.0, 10.0, 10.0, 0.0, 4.0, 6.0, 6.0, 4.0, -1.0, 11.0, 5.0],
            y: vec![0.0, 0.0, 10.0, 10.0, 4.0, 4.0, 6.0, 6.0, -1.0, -1.0, 11.0],
            poly_unit: vec![0],
            poly_ring: vec![0, 2],
            ring_start: vec![0, 4, 8, 11],
            tri_start: vec![0, 6],
            tris: vec![0, 1, 5, 0, 5, 4],
            outline_rings: vec![2, 3],
        };
        let back = Geology::decode(&g.encode()).unwrap();
        assert_eq!(back, g);
        let mut bad = g.clone();
        bad.tris[0] = 99;
        assert!(Geology::decode(&bad.encode()).is_err());
        let mut bad = g;
        bad.poly_unit[0] = 1;
        assert!(Geology::decode(&bad.encode()).is_err());
    }

    #[test]
    fn meta_json_round_trip() {
        let mut counts = Counts::default();
        counts.picks.insert(
            "ostp".into(),
            PickCounts {
                top: 3,
                below: 1,
                clean_tops: 2,
            },
        );
        let m = Meta {
            format: FORMAT,
            county: "Dakota".into(),
            slug: "Dakota".into(),
            cwi_code: 19,
            crs: crate::EPSG_UTM15N,
            vertical: "NAVD88 metres".into(),
            origin: [497580.0, 4949325.0, 0.0],
            extent: Bbox::new(470910.0, 4921200.0, 524250.0, 4977450.0),
            county_bbox: Bbox::new(473910.0, 4924200.0, 521250.0, 4974450.0),
            built: "2026-12-02".into(),
            builder: "ingest 0.1.0".into(),
            column: vec![Unit {
                id: "ostp".into(),
                name: "St. Peter Sandstone".into(),
            }],
            dem: DemInfo {
                cells: vec![10.0, 20.0],
                tile: DEM_TILE,
                quantum: 0.01,
                source: "x".into(),
                coverage: 0.99,
            },
            counts,
            mapping: FileInfo {
                name: "Dakota.toml".into(),
                size: 1,
                sha256: "00".into(),
            },
            mapping_reviewed: false,
            files: vec![],
            sources: vec![],
            attribution: vec![],
            references: vec![],
            reference_checks: vec![],
            notes: vec![],
            surfaces: vec![],
            column_model: None,
            texture_model: None,
        };
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<Meta>(&s).unwrap(), m);
        assert_eq!(m.unit_id(0), "ostp");
        assert_eq!(m.unit_id(BEDROCK_TOP), "bedrock_top");
    }
}

// ---------------------------------------------------------------- base-map lines

const LINES_VERSION: u16 = 1;

/// Polylines for the base map (rivers, roads), relative to the package origin.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lines {
    /// Class names, e.g. "river", "primary road"; `line_class` indexes them.
    pub classes: Vec<String>,
    pub x: Vec<f32>,
    pub y: Vec<f32>,
    /// Line l is vertices `line_start[l]..line_start[l + 1]`.
    pub line_start: Vec<u32>,
    pub line_class: Vec<u8>,
    /// Feature names (e.g. "Minnesota River"), one per line.
    pub name: Dict,
}

impl Lines {
    pub fn len(&self) -> usize {
        self.line_class.len()
    }

    pub fn is_empty(&self) -> bool {
        self.line_class.is_empty()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.strs(&self.classes);
        w.f32s(&self.x);
        w.f32s(&self.y);
        w.u32s(&self.line_start);
        w.u8s(&self.line_class);
        self.name.write(&mut w);
        pack::seal(Kind::Lines, LINES_VERSION, &w.buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<Lines> {
        let body = pack::open(bytes, Kind::Lines, LINES_VERSION)?;
        let mut r = Reader::new(&body);
        let l = Lines {
            classes: r.strs()?,
            x: r.f32s()?,
            y: r.f32s()?,
            line_start: r.u32s()?,
            line_class: r.u8s()?,
            name: Dict::read(&mut r)?,
        };
        r.finish()?;
        let n = l.line_class.len();
        check_len("lines", n, &[("names", l.name.len())])?;
        check_len("line vertices", l.x.len(), &[("y", l.y.len())])?;
        if l.line_start.len() != n + 1
            || l.line_start.first() != Some(&0)
            || l.line_start.last().map(|&v| v as usize) != Some(l.x.len())
            || l.line_start.windows(2).any(|w| w[0] > w[1])
        {
            return invalid("line ranges are inconsistent");
        }
        if l.line_class.iter().any(|&c| c as usize >= l.classes.len()) {
            return invalid("line class out of range");
        }
        Ok(l)
    }
}

#[cfg(test)]
mod lines_tests {
    use super::*;

    #[test]
    fn lines_round_trip_and_reject_bad_ranges() {
        let mut name = Dict::default();
        name.push("Minnesota River");
        name.push("");
        let l = Lines {
            classes: vec!["river".into(), "road".into()],
            x: vec![0.0, 1.0, 2.0, 5.0, 6.0],
            y: vec![0.0, 1.0, 0.5, 5.0, 4.0],
            line_start: vec![0, 3, 5],
            line_class: vec![0, 1],
            name,
        };
        let back = Lines::decode(&l.encode()).unwrap();
        assert_eq!(back, l);
        let mut bad = l.clone();
        bad.line_start = vec![0, 4, 3];
        assert!(Lines::decode(&bad.encode()).is_err());
    }
}
