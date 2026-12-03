//! Polygon handling for packages: read GeoJSON polygons, simplify rings
//! (Douglas–Peucker) and triangulate (earcut) into `geo_core::package::Geology`.

use anyhow::{Context, Result, bail};
use geo_core::package::Geology;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

/// A polygon: exterior ring first, then holes. Rings are open (no repeated
/// closing vertex), in absolute map coordinates.
pub type Polygon = Vec<Vec<[f64; 2]>>;

#[derive(Deserialize)]
struct Collection {
    features: Vec<Feature>,
}

#[derive(Deserialize)]
struct Feature {
    #[serde(default)]
    properties: serde_json::Map<String, serde_json::Value>,
    geometry: Option<Geometry>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Geometry {
    Polygon {
        coordinates: Vec<Vec<Vec<f64>>>,
    },
    MultiPolygon {
        coordinates: Vec<Vec<Vec<Vec<f64>>>>,
    },
    LineString {
        coordinates: Vec<Vec<f64>>,
    },
    MultiLineString {
        coordinates: Vec<Vec<Vec<f64>>>,
    },
    #[serde(other)]
    Other,
}

fn ring(r: &[Vec<f64>]) -> Vec<[f64; 2]> {
    let mut v: Vec<[f64; 2]> = r
        .iter()
        .filter(|p| p.len() >= 2)
        .map(|p| [p[0], p[1]])
        .collect();
    if v.len() > 1 && v.first() == v.last() {
        v.pop();
    }
    v
}

/// Polygons of a GeoJSON file, each with its feature's properties.
pub fn read_polygons(
    path: &Path,
) -> Result<Vec<(serde_json::Map<String, serde_json::Value>, Polygon)>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let fc: Collection =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    let mut out = Vec::new();
    for f in fc.features {
        match f.geometry {
            Some(Geometry::Polygon { coordinates }) => {
                out.push((f.properties, coordinates.iter().map(|r| ring(r)).collect()));
            }
            Some(Geometry::MultiPolygon { coordinates }) => {
                for p in coordinates {
                    out.push((f.properties.clone(), p.iter().map(|r| ring(r)).collect()));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn perp_dist2(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return (p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0);
    (p[0] - a[0] - t * dx).powi(2) + (p[1] - a[1] - t * dy).powi(2)
}

/// Douglas–Peucker on an open ring. The ring is split at vertex 0 and the
/// vertex farthest from it so both halves simplify as polylines.
pub fn simplify_ring(r: &[[f64; 2]], tol: f64) -> Vec<[f64; 2]> {
    if r.len() <= 4 || tol <= 0.0 {
        return r.to_vec();
    }
    let far = (1..r.len())
        .max_by(|&i, &j| {
            let d = |k: usize| (r[k][0] - r[0][0]).powi(2) + (r[k][1] - r[0][1]).powi(2);
            d(i).total_cmp(&d(j))
        })
        .unwrap();
    let mut keep = vec![false; r.len() + 1];
    keep[0] = true;
    keep[far] = true;
    keep[r.len()] = true;
    let at = |k: usize| r[k % r.len()];
    let tol2 = tol * tol;
    let mut stack = vec![(0usize, far), (far, r.len())];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let (mut best, mut idx) = (0.0, 0);
        for k in a + 1..b {
            let d = perp_dist2(at(k), at(a), at(b));
            if d > best {
                best = d;
                idx = k;
            }
        }
        if best > tol2 {
            keep[idx] = true;
            stack.push((a, idx));
            stack.push((idx, b));
        }
    }
    (0..r.len()).filter(|&k| keep[k]).map(|k| r[k]).collect()
}

fn area(r: &[[f64; 2]]) -> f64 {
    let n = r.len();
    (0..n)
        .map(|i| {
            let (a, b) = (r[i], r[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum::<f64>()
        / 2.0
}

/// Builds a `Geology` incrementally. Coordinates are stored relative to `origin`.
pub struct GeologyBuilder {
    pub g: Geology,
    origin: [f64; 2],
    units: HashMap<String, u16>,
    pub dropped_rings: usize,
}

impl GeologyBuilder {
    pub fn new(origin: [f64; 2]) -> Self {
        let g = Geology {
            poly_ring: vec![0],
            ring_start: vec![0],
            tri_start: vec![0],
            ..Default::default()
        };
        Self {
            g,
            origin,
            units: HashMap::new(),
            dropped_rings: 0,
        }
    }

    pub fn unit(&mut self, code: &str, desc: &str, lith: &str) -> u16 {
        if let Some(&k) = self.units.get(code) {
            return k;
        }
        let k = self.g.unit_code.len() as u16;
        self.g.unit_code.push(code.to_string());
        self.g.unit_desc.push(desc.to_string());
        self.g.unit_lith.push(lith.to_string());
        self.units.insert(code.to_string(), k);
        k
    }

    /// Simplify and append rings, returning the range of ring indices added.
    /// Rings that collapse below 3 vertices or ~zero area are dropped; if the
    /// exterior collapses the whole polygon is dropped.
    fn push_rings(&mut self, poly: &Polygon, tol: f64) -> (u32, u32) {
        let first = (self.g.ring_start.len() - 1) as u32;
        for (k, r) in poly.iter().enumerate() {
            let s = simplify_ring(r, tol);
            if s.len() < 3 || area(&s).abs() < 1e-6 {
                self.dropped_rings += 1;
                if k == 0 {
                    break;
                }
                continue;
            }
            for p in &s {
                self.g.x.push((p[0] - self.origin[0]) as f32);
                self.g.y.push((p[1] - self.origin[1]) as f32);
            }
            self.g.ring_start.push(self.g.x.len() as u32);
        }
        (first, (self.g.ring_start.len() - 1) as u32)
    }

    /// Add a polygon with its triangulation. Returns false if it was dropped.
    pub fn polygon(&mut self, unit: u16, poly: &Polygon, tol: f64) -> Result<bool> {
        let (r0, r1) = self.push_rings(poly, tol);
        if r0 == r1 {
            return Ok(false);
        }
        let v0 = self.g.ring_start[r0 as usize] as usize;
        let v1 = self.g.ring_start[r1 as usize] as usize;
        // Triangulate in local f64 coordinates (relative to the first vertex for precision).
        let mut flat = Vec::with_capacity(2 * (v1 - v0));
        for v in v0..v1 {
            flat.push(f64::from(self.g.x[v]));
            flat.push(f64::from(self.g.y[v]));
        }
        let holes: Vec<usize> = (r0 + 1..r1)
            .map(|r| self.g.ring_start[r as usize] as usize - v0)
            .collect();
        let tris = earcutr::earcut(&flat, &holes, 2)
            .map_err(|e| anyhow::anyhow!("triangulation failed: {e:?}"))?;
        self.g
            .tris
            .extend(tris.into_iter().map(|t| (t + v0) as u32));
        self.g.poly_unit.push(unit);
        self.g.poly_ring.push(r1);
        self.g.tri_start.push(self.g.tris.len() as u32);
        Ok(true)
    }

    /// Set the county outline (rings only, no triangles).
    pub fn outline(&mut self, poly: &Polygon, tol: f64) {
        let (r0, r1) = self.push_rings(poly, tol);
        self.g.outline_rings = vec![r0, r1];
    }

    pub fn finish(self) -> Result<Geology> {
        self.g.validate().map_err(|e| anyhow::anyhow!("{e}"))?;
        if self.g.poly_unit.is_empty() {
            bail!("no polygons");
        }
        Ok(self.g)
    }
}

/// Triangle area / polygon area check: the triangulation of a polygon covers
/// its area (exterior minus holes). Returns (triangulated, polygon) areas.
pub fn coverage(g: &Geology, p: usize) -> (f64, f64) {
    let pt = |v: u32| [f64::from(g.x[v as usize]), f64::from(g.y[v as usize])];
    let tri: f64 = g.tris[g.tri_start[p] as usize..g.tri_start[p + 1] as usize]
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| area(&[pt(t[0]), pt(t[1]), pt(t[2])]).abs())
        .sum();
    let mut poly = 0.0;
    for (k, r) in (g.poly_ring[p]..g.poly_ring[p + 1]).enumerate() {
        let ring: Vec<[f64; 2]> = (g.ring_start[r as usize]..g.ring_start[r as usize + 1])
            .map(pt)
            .collect();
        let a = area(&ring).abs();
        poly += if k == 0 { a } else { -a };
    }
    (tri, poly)
}

/// A polyline in absolute map coordinates.
pub type Line = Vec<[f64; 2]>;

/// Polylines of a GeoJSON file (LineString and MultiLineString), each with
/// its feature's properties.
pub fn read_lines(path: &Path) -> Result<Vec<(serde_json::Map<String, serde_json::Value>, Line)>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let fc: Collection =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    let pt = |c: &[Vec<f64>]| -> Line {
        c.iter()
            .filter(|p| p.len() >= 2)
            .map(|p| [p[0], p[1]])
            .collect()
    };
    let mut out = Vec::new();
    for f in fc.features {
        match f.geometry {
            Some(Geometry::LineString { coordinates }) => {
                out.push((f.properties, pt(&coordinates)))
            }
            Some(Geometry::MultiLineString { coordinates }) => {
                for c in coordinates {
                    out.push((f.properties.clone(), pt(&c)));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Douglas–Peucker for an open polyline (endpoints kept).
pub fn simplify_line(l: &[[f64; 2]], tol: f64) -> Line {
    if l.len() <= 2 {
        return l.to_vec();
    }
    let mut keep = vec![false; l.len()];
    keep[0] = true;
    keep[l.len() - 1] = true;
    let mut stack = vec![(0, l.len() - 1)];
    let t2 = tol * tol;
    while let Some((a, b)) = stack.pop() {
        let (mut best, mut bi) = (0.0, 0);
        for i in a + 1..b {
            let d = perp_dist2(l[i], l[a], l[b]);
            if d > best {
                best = d;
                bi = i;
            }
        }
        if best > t2 {
            keep[bi] = true;
            stack.push((a, bi));
            stack.push((bi, b));
        }
    }
    l.iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(p, _)| *p)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simplify_keeps_corners_and_drops_collinear_noise() {
        // Square with jittery points along each edge.
        let mut r = Vec::new();
        for i in 0..10 {
            r.push([i as f64 * 10.0, if i % 2 == 0 { 0.0 } else { 0.4 }]);
        }
        r.push([100.0, 0.0]);
        r.push([100.0, 100.0]);
        r.push([50.0, 100.3]);
        r.push([0.0, 100.0]);
        let s = simplify_ring(&r, 1.0);
        assert_eq!(
            s,
            vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]]
        );
        // With a tighter tolerance the bumps survive.
        assert!(simplify_ring(&r, 0.1).len() > 4);
    }

    #[test]
    fn triangulates_polygon_with_hole() {
        let square = |o: f64, s: f64| vec![[o, o], [o + s, o], [o + s, o + s], [o, o + s]];
        let poly: Polygon = vec![square(500_000.0, 100.0), square(500_040.0, 20.0)];
        let mut b = GeologyBuilder::new([500_000.0, 4_900_000.0]);
        let u = b.unit("al", "Alluvium", "Sand");
        assert!(b.polygon(u, &poly, 0.5).unwrap());
        // A sliver that collapses is dropped.
        let sliver: Polygon = vec![vec![[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]]];
        assert!(!b.polygon(u, &sliver, 0.5).unwrap());
        b.outline(&vec![square(499_000.0, 2000.0)], 1.0);
        let g = b.finish().unwrap();
        assert_eq!(g.polygons(), 1);
        let (tri, area) = coverage(&g, 0);
        assert!((area - (10_000.0 - 400.0)).abs() < 1e-6);
        assert!((tri - area).abs() < 1e-6, "{tri} vs {area}");
        assert_eq!(g.outline_rings, vec![2, 3]);
        assert_eq!(geo_core::package::Geology::decode(&g.encode()).unwrap(), g);
    }

    #[test]
    fn reads_geojson_polygons() {
        let dir = std::env::temp_dir().join(format!("geom-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.geojson");
        std::fs::write(
            &p,
            r#"{"type":"FeatureCollection","features":[
              {"type":"Feature","properties":{"unit":"al"},"geometry":{"type":"MultiPolygon","coordinates":[
                 [[[0,0],[1,0],[1,1],[0,0]]], [[[5,5],[6,5],[6,6],[5,5]]]]}},
              {"type":"Feature","properties":{"unit":"x"},"geometry":{"type":"Point","coordinates":[0,0]}},
              {"type":"Feature","properties":{"unit":"y"},"geometry":null}]}"#,
        )
        .unwrap();
        let v = read_polygons(&p).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0["unit"], "al");
        assert_eq!(v[1].1[0], vec![[5.0, 5.0], [6.0, 5.0], [6.0, 6.0]]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
