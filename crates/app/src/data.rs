//! Loading the processed data: the statewide base map and manifest at
//! start-up, county packages on demand (on a background thread natively).
//! Everything is read from a directory laid out like `data/processed/`; the
//! web build (M6) will fetch the same files over HTTP.

use engine::kdtree::KdTree;
use geo_core::Bbox;
use geo_core::grid::Grid;
use geo_core::package::{
    CountyStatus, Dem, Geology, Intervals, Manifest, Meta, Picks, StateMeta, Wells,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Result<T> = std::result::Result<T, String>;

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&read(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

/// One county as the state view needs it.
pub struct County {
    pub name: String,
    pub slug: String,
    pub status: CountyStatus,
    /// Why it isn't available (empty when ready).
    pub reason: String,
    pub package_bytes: Option<u64>,
    pub bbox: Bbox,
    /// Exterior rings in absolute coordinates.
    pub rings: Vec<Vec<[f64; 2]>>,
    /// Where to put the label (centroid of the largest ring).
    pub label_at: [f64; 2],
    /// Colour-table index in the counties overlay mesh.
    pub group: u16,
}

impl County {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.bbox.xmin
            && x <= self.bbox.xmax
            && y >= self.bbox.ymin
            && y <= self.bbox.ymax
            && self.rings.iter().any(|r| in_ring(r, x, y))
    }

    pub fn ready(&self) -> bool {
        self.status == CountyStatus::Ready
    }
}

pub struct StateData {
    pub dir: PathBuf,
    pub meta: StateMeta,
    pub dem: Arc<Dem>,
    pub counties_mesh: Geology,
    pub counties: Vec<County>,
}

/// Read `state/` and `manifest.json` from a processed-data directory.
pub fn load_state(dir: &Path) -> Result<StateData> {
    let sdir = dir.join("state");
    let meta: StateMeta = json(&sdir.join("meta.json"))?;
    let dem =
        Dem::decode(&read(&sdir.join("dem.bin"))?).map_err(|e| format!("state dem.bin: {e}"))?;
    let mesh = Geology::decode(&read(&sdir.join("counties.bin"))?)
        .map_err(|e| format!("state counties.bin: {e}"))?;
    let manifest: Manifest = json(&dir.join("manifest.json"))?;
    let o = meta.origin;
    let mut counties = Vec::new();
    for (u, slug) in mesh.unit_code.iter().enumerate() {
        let entry = manifest
            .counties
            .iter()
            .find(|c| &c.slug == slug)
            .ok_or_else(|| format!("{slug} is in counties.bin but not in manifest.json"))?;
        let mut rings = Vec::new();
        let mut bbox = Bbox::empty();
        for p in (0..mesh.polygons()).filter(|&p| mesh.poly_unit[p] as usize == u) {
            let r = mesh.poly_ring[p] as usize;
            let ring: Vec<[f64; 2]> = (mesh.ring_start[r]..mesh.ring_start[r + 1])
                .map(|v| {
                    let v = v as usize;
                    [f64::from(mesh.x[v]) + o[0], f64::from(mesh.y[v]) + o[1]]
                })
                .collect();
            for p in &ring {
                bbox.include(p[0], p[1]);
            }
            rings.push(ring);
        }
        let label_at = rings
            .iter()
            .max_by(|a, b| area(a).abs().total_cmp(&area(b).abs()))
            .map(|r| centroid(r))
            .unwrap_or([(bbox.xmin + bbox.xmax) / 2.0, (bbox.ymin + bbox.ymax) / 2.0]);
        counties.push(County {
            name: entry.name.clone(),
            slug: slug.clone(),
            status: entry.status,
            reason: entry.reason.clone(),
            package_bytes: entry.package_bytes,
            bbox,
            rings,
            label_at,
            group: u as u16,
        });
    }
    Ok(StateData {
        dir: dir.to_path_buf(),
        meta,
        dem: Arc::new(dem),
        counties_mesh: mesh,
        counties,
    })
}

pub struct CountyData {
    pub meta: Meta,
    pub dem: Arc<Dem>,
    pub wells: Wells,
    pub intervals: Intervals,
    /// Package coordinates of the wells that have logged intervals, and their
    /// rows in `wells` (the candidates a section projects).
    pub logged_xy: Vec<[f64; 2]>,
    pub logged_row: Vec<usize>,
    /// The baked bedrock surface (depth below ground: mean, sd), if any.
    pub bedrock: Option<(Grid, Grid)>,
    /// The same, also honouring wells that end in sediment.
    pub bedrock_constrained: Option<(Grid, Grid)>,
    /// The bedrock column (M5 packages).
    pub column: Option<ColumnData>,
    /// P(sand and gravel) in the glacial sediments (M5 packages).
    pub texture: Option<Arc<engine::texture::TextureModel>>,
    /// Wells the bedrock surface was fitted to.
    pub bedrock_wells: KdTree,
}

/// The baked layer cake: the reference unit's top and every unit's thickness.
pub struct ColumnData {
    pub reference: usize,
    pub reference_top: (Grid, Grid),
    pub thickness: Vec<Option<(Grid, Grid)>>,
    pub var_scale: Vec<f64>,
}

/// Read a file listed in `meta.json`, checking its size.
fn package_file(cdir: &Path, slug: &str, meta: &Meta, name: &str) -> Result<Vec<u8>> {
    let bytes = read(&cdir.join(name))?;
    if let Some(f) = meta.files.iter().find(|f| f.name == name)
        && f.size != bytes.len() as u64
    {
        return Err(format!(
            "{slug}/{name} is {} bytes, meta.json says {}",
            bytes.len(),
            f.size
        ));
    }
    Ok(bytes)
}

fn baked(cdir: &Path, slug: &str, meta: &Meta, file: &str) -> Result<Grid> {
    let name = format!("surfaces/{file}");
    let d = Dem::decode(&package_file(cdir, slug, meta, &name)?)
        .map_err(|e| format!("{slug}/{name}: {e}"))?;
    d.levels
        .first()
        .ok_or_else(|| format!("{slug}/{name} is empty"))?
        .grid()
        .map_err(|e| format!("{slug}/{name}: {e}"))
}

/// Read a county package: metadata, terrain, wells and logs, and the baked
/// surfaces. File sizes are checked against `meta.json` (the full hashes are
/// checked by `ingest verify`).
pub fn load_county(dir: &Path, slug: &str) -> Result<CountyData> {
    let cdir = dir.join(slug);
    let meta: Meta = json(&cdir.join("meta.json"))?;
    let file = |name: &str| package_file(&cdir, slug, &meta, name);
    let dem = Dem::decode(&file("dem.bin")?).map_err(|e| format!("{slug}/dem.bin: {e}"))?;
    let wells = Wells::decode(&file("wells.bin")?).map_err(|e| format!("{slug}/wells.bin: {e}"))?;
    let intervals = Intervals::decode(&file("intervals.bin")?)
        .map_err(|e| format!("{slug}/intervals.bin: {e}"))?;
    let picks = Picks::decode(&file("picks.bin")?).map_err(|e| format!("{slug}/picks.bin: {e}"))?;
    let surface = |id: &str| -> Result<Option<(Grid, Grid)>> {
        match meta.surfaces.iter().find(|s| s.id == id) {
            Some(s) => Ok(Some((
                baked(&cdir, slug, &meta, &s.mean_file)?,
                baked(&cdir, slug, &meta, &s.sd_file)?,
            ))),
            None => Ok(None),
        }
    };
    let bedrock = surface("bedrock")?;
    let bedrock_constrained = surface("bedrock_constrained")?;
    let column = match (&meta.column_model, surface("column_ref")?) {
        (Some(cm), Some(reference_top)) => {
            let reference = meta
                .column
                .iter()
                .position(|u| u.id == cm.reference)
                .ok_or_else(|| format!("{slug}: unknown reference unit {}", cm.reference))?;
            let thickness = meta
                .column
                .iter()
                .map(|u| surface(&format!("thickness:{}", u.id)))
                .collect::<Result<Vec<_>>>()?;
            Some(ColumnData {
                reference,
                reference_top,
                thickness,
                var_scale: cm.var_scale.clone(),
            })
        }
        _ => None,
    };
    let texture = meta.texture_model.as_ref().and_then(|t| {
        use engine::texture::{Structure, TexMethod, TextureModel};
        use engine::variogram::{Anisotropy, Family, Model};
        let family = Family::from_name(&t.family)?;
        let horizontal = Model {
            family,
            nugget: t.nugget,
            psill: t.psill,
            range: t.range_m,
            aniso: Anisotropy::NONE,
        };
        let st = Structure {
            vertical: Model {
                range: t.vertical_range_m,
                ..horizontal
            },
            horizontal,
            ratio: t.ratio,
        };
        let s = engine::texture::samples(&wells, &intervals);
        Some(Arc::new(TextureModel::with_parameters(
            TexMethod::Kriging,
            &s,
            st,
            t.shrink,
        )))
    });
    let (tops, _) = engine::bedrock::observations(&wells, &picks);
    let bedrock_wells = KdTree::new(&tops.iter().map(|o| o.p).collect::<Vec<_>>());
    let logged_row: Vec<usize> = (0..wells.len())
        .filter(|&k| wells.n_intervals[k] > 0)
        .collect();
    let logged_xy = logged_row
        .iter()
        .map(|&k| [f64::from(wells.x[k]), f64::from(wells.y[k])])
        .collect();
    Ok(CountyData {
        meta,
        dem: Arc::new(dem),
        wells,
        intervals,
        logged_xy,
        logged_row,
        bedrock,
        bedrock_constrained,
        column,
        texture,
        bedrock_wells,
    })
}

/// A county package being read in the background.
pub struct Pending {
    pub county: usize,
    rx: std::sync::mpsc::Receiver<Result<CountyData>>,
}

impl Pending {
    pub fn start(dir: &Path, county: usize, slug: &str, ctx: egui::Context) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let (dir, slug) = (dir.to_path_buf(), slug.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(load_county(&dir, &slug));
            ctx.request_repaint();
        });
        Self { county, rx }
    }

    pub fn poll(&self) -> Option<Result<CountyData>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err("county loader stopped unexpectedly".into()))
            }
        }
    }
}

fn in_ring(r: &[[f64; 2]], x: f64, y: f64) -> bool {
    let mut inside = false;
    let n = r.len();
    for i in 0..n {
        let (a, b) = (r[i], r[(i + 1) % n]);
        if (a[1] > y) != (b[1] > y) && x < a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) {
            inside = !inside;
        }
    }
    inside
}

fn area(r: &[[f64; 2]]) -> f64 {
    let n = r.len();
    (0..n)
        .map(|i| r[i][0] * r[(i + 1) % n][1] - r[(i + 1) % n][0] * r[i][1])
        .sum::<f64>()
        / 2.0
}

fn centroid(r: &[[f64; 2]]) -> [f64; 2] {
    let n = r.len();
    let a = area(r);
    if a.abs() < 1e-9 {
        return r[0];
    }
    // Relative to the first vertex for precision.
    let o = r[0];
    let (mut cx, mut cy) = (0.0, 0.0);
    for i in 0..n {
        let (p, q) = (r[i], r[(i + 1) % n]);
        let (px, py, qx, qy) = (p[0] - o[0], p[1] - o[1], q[0] - o[0], q[1] - o[1]);
        let c = px * qy - qx * py;
        cx += (px + qx) * c;
        cy += (py + qy) * c;
    }
    [o[0] + cx / (6.0 * a), o[1] + cy / (6.0 * a)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centroid_and_containment() {
        let sq = vec![[10.0, 10.0], [14.0, 10.0], [14.0, 12.0], [10.0, 12.0]];
        assert_eq!(centroid(&sq), [12.0, 11.0]);
        assert!(in_ring(&sq, 11.0, 11.0));
        assert!(!in_ring(&sq, 15.0, 11.0));
    }

    /// The real processed data, when it has been built (`ingest build`).
    #[test]
    fn state_package_loads_if_built() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/processed");
        if !dir.join("state/meta.json").is_file() {
            eprintln!("no processed state package; skipping");
            return;
        }
        let s = load_state(&dir).unwrap();
        assert_eq!(s.counties.len(), 87);
        let dakota = s.counties.iter().find(|c| c.slug == "Dakota").unwrap();
        // Farmington (central Dakota) is inside; downtown Minneapolis is not.
        assert!(dakota.contains(488_700.0, 4_944_000.0));
        assert!(!dakota.contains(479_000.0, 4_981_500.0));
        assert!(dakota.contains(dakota.label_at[0], dakota.label_at[1]));
        for c in &s.counties {
            assert!(!c.rings.is_empty(), "{} has no polygon", c.name);
        }
    }
}
