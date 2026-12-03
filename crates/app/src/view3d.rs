//! The 3D section view: the section stands as a curtain in a block of
//! terrain on one side of the line, with the modelled bedrock surface and
//! the logged wells.
//!
//! - **Curtain:** the section's own colours (sediment texture, formations,
//!   the bedrock surface and its 95% band), rasterised into a texture and
//!   hung under the ground line.
//! - **Terrain:** the lidar ground on one side of the line, solid,
//!   see-through or hidden.
//! - **Bedrock surface:** ground minus the baked bedrock depth on the same
//!   side, coloured by the formation it cuts, and paler where the model is
//!   less sure.
//! - **Wells:** each logged well near the line as a square column coloured
//!   by its log, at its true position.
//!
//! The meshes are rebuilt only when the section or a setting changes;
//! turning the camera just redraws them (see `render::scene3d`).

use crate::data::CountyData;
use crate::inspector::column_at;
use crate::section_ui::{self, TexGrid, material_colour, unit_colour};
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use engine::section::{DemSampler, Section};
use geo_core::package::Material;
use render::scene3d::{self, Draw3, Frame3, Image3, Mesh3, OrbitCamera, Scene3, Vertex3};
use std::sync::Arc;

const CURTAIN: usize = 0;
const TERRAIN: usize = 1;
const BEDROCK: usize = 2;
const WELLS: usize = 3;

/// Background: the same light paper as the 2D figure.
const PAPER: [f32; 4] = [0.965, 0.96, 0.95, 1.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    Solid,
    SeeThrough,
    Hidden,
}

/// What a built scene depends on; a change rebuilds it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Key {
    computes: u64,
    /// Split-DEM generation, while the last build used coarser terrain.
    dem_gen: u64,
    textured: bool,
    ve: f32,
    flip: bool,
    constrained: bool,
}

struct Built {
    key: Key,
    generation: u64,
    scene: Arc<Scene3>,
    /// Horizontal size of the block (for the camera's zoom range), metres.
    radius: f32,
    /// Half the line's extent, and how far the terrain reaches from it, metres.
    half_len: f32,
    width: f32,
    /// Height of the curtain in the scene (exaggerated), metres.
    depth: f32,
    /// Where the default camera looks from (unit, horizontal).
    front: [f32; 2],
    /// Scene z of the mean ground.
    z_mid: f32,
    corners: Vec<[f32; 3]>,
}

pub struct View3d {
    cam: Option<OrbitCamera>,
    pub ground: Ground,
    pub show_bedrock: bool,
    pub show_wells: bool,
    /// Put the terrain on the other side of the line.
    pub flip: bool,
    built: Option<Built>,
    generation: u64,
    /// The last build used coarser terrain while tiles downloaded (web).
    partial: bool,
    /// A PNG export is capturing this frame: leave out the control hints.
    pub exporting: bool,
    /// Time to build the last scene, ms.
    pub build_ms: f64,
}

impl Default for View3d {
    fn default() -> Self {
        Self {
            cam: None,
            ground: Ground::Solid,
            show_bedrock: true,
            show_wells: true,
            flip: false,
            built: None,
            partial: false,
            exporting: false,
            generation: 0,
            build_ms: 0.0,
        }
    }
}

// ---------------------------------------------------------------- geometry

fn srgb(c: Color32) -> [f32; 4] {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    [
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        f32::from(a) / 255.0,
    ]
}

fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

/// Position and unit left-hand normal along the polyline at distance `s`.
/// The normal is the segment's own, turning towards the mitre direction
/// within `r` metres of an inner vertex, so ribbons don't tear at bends.
fn along(line: &[[f64; 2]], vs: &[f64], s: f64, r: f64) -> ([f64; 2], [f64; 2]) {
    let seg_n = |i: usize| {
        let (a, b) = (line[i], line[i + 1]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = dx.hypot(dy).max(1e-9);
        [-dy / l, dx / l]
    };
    let nseg = line.len() - 1;
    let vert_n = |v: usize| -> [f64; 2] {
        if v == 0 {
            seg_n(0)
        } else if v == nseg {
            seg_n(nseg - 1)
        } else {
            let (a, b) = (seg_n(v - 1), seg_n(v));
            let m = [a[0] + b[0], a[1] + b[1]];
            let l = m[0].hypot(m[1]);
            if l < 1e-6 { b } else { [m[0] / l, m[1] / l] }
        }
    };
    let i = (0..nseg).find(|&i| s <= vs[i + 1]).unwrap_or(nseg - 1);
    let len = (vs[i + 1] - vs[i]).max(1e-9);
    let t = ((s - vs[i]) / len).clamp(0.0, 1.0);
    let (a, b) = (line[i], line[i + 1]);
    let p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    let r = r.min(len / 2.0).max(1e-9);
    let mut n = seg_n(i);
    for (d, v) in [(s - vs[i], i), (vs[i + 1] - s, i + 1)] {
        if d < r {
            let w = 1.0 - d.max(0.0) / r;
            let m = vert_n(v);
            n = [n[0] + (m[0] - n[0]) * w, n[1] + (m[1] - n[1]) * w];
        }
    }
    let l = n[0].hypot(n[1]).max(1e-9);
    (p, [n[0] / l, n[1] / l])
}

/// A regular grid of vertices (`cols × rows`, NaN z = missing) as triangles
/// with normals from the neighbours; quads touching a missing vertex are dropped.
fn grid_mesh(pos: &[[f32; 3]], colors: &[[f32; 4]], cols: usize, rows: usize) -> Mesh3 {
    let at = |i: usize, j: usize| pos[j * cols + i];
    let mut vertices = Vec::with_capacity(pos.len());
    for j in 0..rows {
        for i in 0..cols {
            let p = at(i, j);
            let (il, ir) = (i.saturating_sub(1), (i + 1).min(cols - 1));
            let (jd, ju) = (j.saturating_sub(1), (j + 1).min(rows - 1));
            let (a, b, c, d) = (at(il, j), at(ir, j), at(i, jd), at(i, ju));
            let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let v = [d[0] - c[0], d[1] - c[1], d[2] - c[2]];
            let mut n = [
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ];
            let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if !(l.is_finite() && l > 0.0) {
                n = [0.0, 0.0, 1.0];
            } else {
                n = [n[0] / l, n[1] / l, n[2] / l];
            }
            vertices.push(Vertex3 {
                p,
                n,
                c: colors[j * cols + i],
                uv: [0.0; 2],
            });
        }
    }
    let mut indices = Vec::new();
    for j in 0..rows - 1 {
        for i in 0..cols - 1 {
            let k = [
                j * cols + i,
                j * cols + i + 1,
                (j + 1) * cols + i,
                (j + 1) * cols + i + 1,
            ];
            if k.iter().all(|&k| pos[k][2].is_finite()) {
                let k = k.map(|k| k as u32);
                indices.extend_from_slice(&[k[0], k[1], k[3], k[0], k[3], k[2]]);
            }
        }
    }
    Mesh3 { vertices, indices }
}

/// Terrain colours by height within the block: low green, mid tan, high pale.
fn terrain_colour(t: f32) -> [f32; 4] {
    let stops = [
        [0.47, 0.60, 0.40, 1.0],
        [0.70, 0.68, 0.48, 1.0],
        [0.84, 0.78, 0.68, 1.0],
    ];
    let t = t.clamp(0.0, 1.0) * 2.0;
    if t < 1.0 {
        mix(stops[0], stops[1], t)
    } else {
        mix(stops[1], stops[2], t - 1.0)
    }
}

/// How much to pale the bedrock surface where its 95% half-width is `h`
/// metres, against `best`, the half-width where the county's model is most
/// sure (its floor is the variogram's nugget, ±20 m or so in Dakota): none up
/// to 15% above that, most by 2.6 times it.
pub fn uncertainty_fade(h: f32, best: f32) -> f32 {
    let best = best.max(1.0);
    let t = ((h - 1.15 * best) / (1.45 * best)).clamp(0.0, 1.0);
    0.75 * t * t * (3.0 - 2.0 * t)
}

/// The 95% half-width of the bedrock surface where the county's model is
/// surest: the 5th percentile over its baked grid.
fn best_half95(c: &CountyData, constrained: bool) -> f32 {
    let g = if constrained {
        c.bedrock_constrained.as_ref().or(c.bedrock.as_ref())
    } else {
        c.bedrock.as_ref()
    };
    let Some((_, sd)) = g else { return 1.0 };
    let mut v: Vec<f32> = sd.data.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return 1.0;
    }
    let k = v.len() / 20;
    let (_, x, _) = v.select_nth_unstable_by(k, f32::total_cmp);
    1.96 * *x
}

/// Section bottom and top elevations, as in the 2D layout.
fn z_range(sec: &Section, c: &CountyData) -> (f64, f64) {
    let (mut hi, mut lo) = (f64::MIN, f64::MAX);
    for st in &sec.stations {
        if st.ground.is_finite() {
            hi = hi.max(f64::from(st.ground));
            lo = lo.min(f64::from(st.ground));
            if st.depth.is_finite() {
                lo = lo.min(f64::from(st.bedrock() - 1.96 * st.sd.max(0.0)));
            }
        }
    }
    for pw in &sec.wells {
        let row = c.logged_row[pw.well];
        let collar = f64::from(c.wells.collar[row]);
        let bot = c
            .wells
            .intervals(row)
            .map(|k| c.intervals.bot[k])
            .fold(0.0f32, f32::max);
        hi = hi.max(collar);
        lo = lo.min(collar - f64::from(bot));
    }
    if hi < lo {
        return (0.0, 1.0);
    }
    let pad = ((hi - lo) * 0.06).max(2.0);
    (lo - pad, hi + pad)
}

/// The vertical exaggeration the 3D view uses when "Fit height" is on: the
/// section's depth range shown at about an eighth of its length.
pub fn auto_ve(sec: &Section, c: &CountyData) -> f32 {
    let (lo, hi) = z_range(sec, c);
    ((sec.length * 0.125 / (hi - lo).max(1.0)) as f32).clamp(1.0, 100.0)
}

/// The section's colours as an image: columns along the line, rows down
/// from `z_top` to `z_bot`.
fn curtain_image(
    sec: &Section,
    c: &CountyData,
    tex: Option<&TexGrid>,
    z_top: f64,
    z_bot: f64,
) -> Image3 {
    let st = &sec.stations;
    let n = st.len();
    let (w, h) = ((n.clamp(256, 1024)) as u32, 512u32);
    let dz = (z_top - z_bot) / f64::from(h);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let units: Vec<Color32> = c.meta.column.iter().map(|u| unit_colour(&u.id)).collect();
    for i in 0..w {
        let s = (f64::from(i) + 0.5) / f64::from(w) * sec.length;
        let k = ((s / sec.length.max(1e-9)) * (n - 1) as f64)
            .round()
            .clamp(0.0, (n - 1) as f64) as usize;
        let sta = st[k];
        if !sta.ground.is_finite() {
            continue;
        }
        let ground = f64::from(sta.ground);
        let has_rock = sta.depth.is_finite();
        let rock = if has_rock {
            f64::from(sta.bedrock())
        } else {
            f64::NEG_INFINITY
        };
        let band = if has_rock {
            1.96 * f64::from(sta.sd.max(0.0))
        } else {
            0.0
        };
        let tops = (sec.units > 0).then(|| sec.tops_at(k));
        let tcol = tex.and_then(|t| t.col_of(s));
        for j in 0..h {
            let z = z_top - (f64::from(j) + 0.5) * dz;
            if z > ground + dz {
                continue;
            }
            let mut col = if ground - z < 1.5 * dz {
                section_ui::GROUND
            } else if z > rock {
                tcol.and_then(|tc| tex.and_then(|t| t.value(tc, z)))
                    .map_or(section_ui::SEDIMENT, section_ui::texture_colour)
            } else if let Some(t) = &tops {
                engine::column::unit_at(t, rock, z)
                    .and_then(|u| units.get(u).copied())
                    .unwrap_or(section_ui::BEDROCK)
            } else {
                section_ui::BEDROCK
            };
            if has_rock && (z - rock).abs() < 1.2 * dz {
                col = section_ui::BEDROCK_LINE;
            } else if has_rock && (z - rock).abs() <= band && z < ground - 1.5 * dz {
                // The 95% band, as in the 2D figure.
                let a = 48.0 / 255.0;
                let [r, g, b, _] = col.to_array();
                let m = |v: u8, t: f32| (f32::from(v) * (1.0 - a) + t * a) as u8;
                col = Color32::from_rgb(m(r, 90.0), m(g, 40.0), m(b, 30.0));
            }
            let o = ((j * w + i) * 4) as usize;
            rgba[o..o + 4].copy_from_slice(&col.to_srgba_unmultiplied());
        }
    }
    Image3 {
        width: w,
        height: h,
        rgba,
    }
}

#[allow(clippy::too_many_arguments)]
fn build(
    key: Key,
    generation: u64,
    sec: &Section,
    line: &[[f64; 2]],
    c: &CountyData,
    dem: &mut DemSampler,
    tex: Option<&TexGrid>,
) -> Built {
    let ve = key.ve;
    let st = &sec.stations;
    let (z_bot, z_top) = z_range(sec, c);
    let (mut bx0, mut by0, mut bx1, mut by1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in line {
        bx0 = bx0.min(p[0]);
        by0 = by0.min(p[1]);
        bx1 = bx1.max(p[0]);
        by1 = by1.max(p[1]);
    }
    let (cx, cy) = ((bx0 + bx1) / 2.0, (by0 + by1) / 2.0);
    let grounds: Vec<f64> = st
        .iter()
        .filter(|s| s.ground.is_finite())
        .map(|s| f64::from(s.ground))
        .collect();
    let z0 = if grounds.is_empty() {
        (z_top + z_bot) / 2.0
    } else {
        grounds.iter().sum::<f64>() / grounds.len() as f64
    };
    let to_scene = |x: f64, y: f64, z: f64| -> [f32; 3] {
        [
            (x - cx) as f32,
            (y - cy) as f32,
            ((z - z0) * f64::from(ve)) as f32,
        ]
    };
    let mut meshes = vec![Mesh3::default(); 4];

    // Curtain: one column of two vertices per station (subsampled).
    {
        let cols = st.len().min(800);
        let mut m = Mesh3::default();
        let mut prev_ok = false;
        for ci in 0..cols {
            let k = ci * (st.len() - 1) / (cols - 1).max(1);
            let s = st[k];
            let ok = s.ground.is_finite();
            let u = (s.s / sec.length.max(1e-9)) as f32;
            let v_of = |z: f64| ((z_top - z) / (z_top - z_bot)) as f32;
            let g = if ok { f64::from(s.ground) } else { z_bot };
            let base = m.vertices.len() as u32;
            for (z, v) in [(g, v_of(g)), (z_bot, 1.0)] {
                m.vertices.push(Vertex3 {
                    p: to_scene(s.p[0], s.p[1], z),
                    n: [0.0; 3],
                    c: [1.0; 4],
                    uv: [u, v],
                });
            }
            if ok && prev_ok {
                let (a, b, c2, d) = (base - 2, base - 1, base, base + 1);
                m.indices.extend_from_slice(&[a, b, d, a, d, c2]);
            }
            prev_ok = ok;
        }
        meshes[CURTAIN] = m;
    }

    // Terrain and bedrock ribbons on one side of the line.
    let width = (sec.length * 0.3).clamp(1500.0, 8000.0);
    let along_n = ((sec.length / 60.0) as usize).clamp(24, 360);
    let across_n = 48usize;
    let step = (sec.length / along_n as f64).max(width / across_n as f64);
    let level = (0..dem.levels())
        .rev()
        .find(|&l| dem.cell(l) <= step * 0.75)
        .unwrap_or(0);
    let side = if key.flip { -1.0 } else { 1.0 };
    let (cols, rows) = (along_n + 1, across_n + 1);
    let mut ground_xyz = Vec::with_capacity(cols * rows);
    let mut pts = Vec::with_capacity(cols * rows);
    let (mut glo, mut ghi) = (f64::MAX, f64::MIN);
    for j in 0..rows {
        let o = side * width * j as f64 / across_n as f64;
        for i in 0..cols {
            let s = sec.length * i as f64 / along_n as f64;
            let (p, n) = along(line, &sec.vertex_s, s, width * 0.5);
            let q = [p[0] + n[0] * o, p[1] + n[1] * o];
            let h = f64::from(dem.height(level, q));
            if h.is_finite() {
                glo = glo.min(h);
                ghi = ghi.max(h);
            }
            ground_xyz.push(h);
            pts.push(q);
        }
    }
    let span = (ghi - glo).max(1.0);
    let tpos: Vec<[f32; 3]> = pts
        .iter()
        .zip(&ground_xyz)
        .map(|(q, &h)| {
            let mut p = to_scene(q[0], q[1], h);
            if !h.is_finite() {
                p[2] = f32::NAN;
            }
            p
        })
        .collect();
    let tcol: Vec<[f32; 4]> = ground_xyz
        .iter()
        .map(|&h| terrain_colour(((h - glo) / span) as f32))
        .collect();
    meshes[TERRAIN] = grid_mesh(&tpos, &tcol, cols, rows);

    if c.bedrock.is_some() {
        let units: Vec<[f32; 4]> = c
            .meta
            .column
            .iter()
            .map(|u| srgb(unit_colour(&u.id)))
            .collect();
        let pale = [0.86, 0.85, 0.83, 1.0];
        let best = best_half95(c, key.constrained);
        let mut bpos = Vec::with_capacity(pts.len());
        let mut bcol = Vec::with_capacity(pts.len());
        for (q, &h) in pts.iter().zip(&ground_xyz) {
            let (d, tops) = column_at(c, *q, key.constrained);
            match d {
                Some(d) if h.is_finite() && d.mean.is_finite() => {
                    let z = h - d.mean;
                    bpos.push(to_scene(q[0], q[1], z));
                    let base = if tops.is_empty() {
                        srgb(section_ui::BEDROCK)
                    } else {
                        engine::column::unit_at(&tops, z, z - 0.01)
                            .and_then(|u| units.get(u).copied())
                            .unwrap_or(srgb(section_ui::BEDROCK))
                    };
                    let half95 = 1.96 * d.var.max(0.0).sqrt() as f32;
                    bcol.push(mix(base, pale, uncertainty_fade(half95, best)));
                }
                _ => {
                    bpos.push([f32::NAN; 3]);
                    bcol.push([0.0; 4]);
                }
            }
        }
        meshes[BEDROCK] = grid_mesh(&bpos, &bcol, cols, rows);
    }

    // Wells: a square column per logged well, one box per log interval.
    {
        let hw = (sec.length / 600.0).clamp(6.0, 40.0);
        let mut m = Mesh3::default();
        for pw in &sec.wells {
            let row = c.logged_row[pw.well];
            let [x, y] = c.logged_xy[pw.well];
            let collar = f64::from(c.wells.collar[row]);
            for k in c.wells.intervals(row) {
                let (zt, zb) = (
                    collar - f64::from(c.intervals.top[k]),
                    collar - f64::from(c.intervals.bot[k]),
                );
                if zt.partial_cmp(&zb) != Some(std::cmp::Ordering::Greater) {
                    continue;
                }
                let col = srgb(material_colour(Material::from_u8(c.intervals.material[k])));
                let sides = [
                    ([-hw, -hw], [hw, -hw], [0.0, -1.0]),
                    ([hw, -hw], [hw, hw], [1.0, 0.0]),
                    ([hw, hw], [-hw, hw], [0.0, 1.0]),
                    ([-hw, hw], [-hw, -hw], [-1.0, 0.0]),
                ];
                for (a, b, n) in sides {
                    let base = m.vertices.len() as u32;
                    for (d, z) in [(a, zt), (b, zt), (b, zb), (a, zb)] {
                        m.vertices.push(Vertex3 {
                            p: to_scene(x + d[0], y + d[1], z),
                            n: [n[0] as f32, n[1] as f32, 0.0],
                            c: col,
                            uv: [0.0; 2],
                        });
                    }
                    m.indices.extend_from_slice(&[
                        base,
                        base + 1,
                        base + 2,
                        base,
                        base + 2,
                        base + 3,
                    ]);
                }
            }
        }
        meshes[WELLS] = m;
    }

    // The camera looks at the curtain from the side without terrain.
    let (a, b) = (line[0], line[line.len() - 1]);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l = dx.hypot(dy).max(1e-9);
    let left = [-dy / l, dx / l];
    let front = [(-side * left[0]) as f32, (-side * left[1]) as f32];
    // The block's corners: curtain ends at top and bottom, and the far edge
    // of the terrain behind them (for framing the default view).
    let mut corners = Vec::new();
    for (s, end) in [(0.0, line[0]), (sec.length, line[line.len() - 1])] {
        let (_, n) = along(line, &sec.vertex_s, s, width * 0.5);
        for z in [z_top, z_bot] {
            corners.push(to_scene(end[0], end[1], z));
        }
        corners.push(to_scene(
            end[0] + n[0] * side * width,
            end[1] + n[1] * side * width,
            z_top,
        ));
    }

    Built {
        key,
        generation,
        scene: Arc::new(Scene3 {
            meshes,
            texture: Some(curtain_image(sec, c, tex, z_top, z_bot)),
        }),
        radius: ((bx1 - bx0).hypot(by1 - by0) / 2.0 + width) as f32,
        half_len: ((bx1 - bx0).hypot(by1 - by0) / 2.0) as f32,
        width: width as f32,
        depth: ((z_top - z_bot) * f64::from(ve)) as f32,
        corners,
        front,
        z_mid: (((z_top + z_bot) / 2.0 - z0) * f64::from(ve)) as f32,
    }
}

impl View3d {
    pub fn reset_camera(&mut self) {
        self.cam = None;
    }

    /// From the open side, a little to the left of square-on, framing the
    /// line across a view of this aspect ratio.
    fn default_camera(b: &Built, aspect: f32) -> OrbitCamera {
        let yaw = b.front[0].atan2(-b.front[1]) - 0.45;
        let fov_y = 0.65f32;
        let back = 0.4 * b.width;
        let mut cam = OrbitCamera {
            target: [
                -b.front[0] * back,
                -b.front[1] * back,
                b.z_mid - 0.35 * b.depth,
            ],
            yaw,
            pitch: 0.42,
            dist: (b.half_len * 0.6).max(100.0),
            fov_y,
        };
        // Back off until every corner of the block is in view.
        for _ in 0..60 {
            let vp = cam.view_proj(aspect);
            let inside = b.corners.iter().all(|&p| {
                let c = scene3d::transform(&vp, p);
                c[3] > 0.0 && (c[0] / c[3]).abs() < 0.92 && (c[1] / c[3]).abs() < 0.8
            });
            if inside {
                break;
            }
            cam.dist *= 1.07;
        }
        cam
    }

    /// Draw the view into `rect` and handle its input.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        sec: &Section,
        line: &[[f64; 2]],
        computes: u64,
        c: &CountyData,
        dem: &mut DemSampler,
        tex: Option<&TexGrid>,
        ve: f32,
        constrained: bool,
    ) -> egui::Response {
        let dem_gen = match &self.built {
            Some(b) if !self.partial => b.key.dem_gen,
            _ => dem.generation(),
        };
        let key = Key {
            computes,
            dem_gen,
            textured: tex.is_some(),
            ve,
            flip: self.flip,
            constrained,
        };
        if self.built.as_ref().is_none_or(|b| b.key != key) {
            let t = web_time::Instant::now();
            self.generation += 1;
            let old_ve = self.built.as_ref().map(|b| b.key.ve);
            let flipped = self.built.as_ref().is_some_and(|b| b.key.flip != key.flip);
            dem.take_missed();
            let b = build(key, self.generation, sec, line, c, dem, tex);
            self.partial = dem.take_missed();
            // Keep the camera when only the line moved; re-aim it when the
            // vertical scale changed, and turn it round when the side did.
            if let (Some(cam), Some(v)) = (&mut self.cam, old_ve)
                && v != ve
            {
                cam.target[2] *= ve / v;
            }
            if flipped && let Some(cam) = &mut self.cam {
                cam.yaw += std::f32::consts::PI;
            }
            self.built = Some(b);
            self.build_ms = t.elapsed().as_secs_f64() * 1000.0;
        }
        let b = self.built.as_ref().expect("built");
        let aspect = rect.width() / rect.height().max(1.0);
        let cam = self
            .cam
            .get_or_insert_with(|| Self::default_camera(b, aspect));

        let resp = ui.interact(rect, ui.scope_id().with("view3d"), Sense::click_and_drag());
        let shift = ui.input(|i| i.modifiers.shift);
        let d = resp.drag_delta();
        if resp.dragged_by(egui::PointerButton::Primary) && !shift {
            cam.orbit(d.x, d.y);
        } else if resp.dragged_by(egui::PointerButton::Secondary)
            || resp.dragged_by(egui::PointerButton::Middle)
            || (resp.dragged_by(egui::PointerButton::Primary) && shift)
        {
            cam.pan(d.x, d.y, rect.height());
        }
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                cam.zoom(scroll, b.radius * 0.05, b.radius * 8.0);
            }
        }
        if resp.double_clicked() {
            *cam = Self::default_camera(b, aspect);
        }

        let ppp = ui.ctx().pixels_per_point();
        let size = [
            (rect.width() * ppp).round().max(1.0) as u32,
            (rect.height() * ppp).round().max(1.0) as u32,
        ];
        let vp = cam.view_proj(rect.width() / rect.height().max(1.0));
        let opaque = |mesh| Draw3 {
            mesh,
            alpha: 1.0,
            textured: false,
            transparent: false,
        };
        let mut draws = vec![Draw3 {
            textured: true,
            ..opaque(CURTAIN)
        }];
        if self.show_bedrock {
            draws.push(opaque(BEDROCK));
        }
        if self.show_wells {
            draws.push(opaque(WELLS));
        }
        match self.ground {
            Ground::Solid => draws.push(opaque(TERRAIN)),
            Ground::SeeThrough => draws.push(Draw3 {
                alpha: 0.35,
                transparent: true,
                ..opaque(TERRAIN)
            }),
            Ground::Hidden => {}
        }
        // Light from the north-west, above.
        let light = {
            let v = [-0.45f32, 0.55, 0.7];
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            [v[0] / l, v[1] / l, v[2] / l, 0.45]
        };
        let painter = ui.painter_at(rect);
        painter.add(scene3d::scene3d_callback(
            rect,
            Frame3 {
                generation: b.generation,
                scene: b.scene.clone(),
                view_proj: vp,
                light,
                size,
                clear: PAPER,
                draws,
            },
        ));
        self.overlay(&painter, rect, &vp, b.radius);
        resp
    }

    /// North arrow, help line and the model caveat.
    fn overlay(&self, painter: &egui::Painter, rect: Rect, vp: &scene3d::Mat4, radius: f32) {
        let ink = Color32::from_rgb(60, 52, 46);
        let soft = Color32::from_rgb(110, 100, 92);
        // North arrow: the screen direction of north at the block's centre.
        let ndc = |p: [f32; 3]| {
            let c = scene3d::transform(vp, p);
            (c[3] > 0.0).then(|| Vec2::new(c[0] / c[3], -c[1] / c[3]))
        };
        if let (Some(a), Some(b)) = (ndc([0.0, 0.0, 0.0]), ndc([0.0, radius * 0.2, 0.0])) {
            let d = (b - a) * Vec2::new(rect.width(), rect.height());
            if d.length() > 1e-3 {
                let dir = d.normalized();
                let c = Pos2::new(rect.right() - 34.0, rect.top() + 34.0);
                let tip = c + dir * 16.0;
                let tail = c - dir * 12.0;
                let side = Vec2::new(-dir.y, dir.x) * 6.0;
                painter.circle_filled(c, 22.0, Color32::from_white_alpha(170));
                painter.add(egui::Shape::convex_polygon(
                    vec![tip, tail + side, c - dir * 6.0, tail - side],
                    ink,
                    Stroke::NONE,
                ));
                painter.text(
                    c + dir * 26.0,
                    Align2::CENTER_CENTER,
                    "N",
                    FontId::proportional(12.0),
                    ink,
                );
            }
        }
        // Text on a paper backing, so the scene can pass behind it.
        let label = |text: String, size: f32, color: Color32, at: Pos2, anchor: Align2| {
            let g = painter.layout_no_wrap(text, FontId::proportional(size), color);
            let r = anchor.anchor_size(at, g.size());
            painter.rect_filled(
                r.expand(4.0),
                3.0,
                Color32::from_rgba_unmultiplied(246, 245, 242, 215),
            );
            painter.galley(r.min, g, color);
        };
        label(
            "Interpolated model — not a substitute for site investigation".into(),
            12.0,
            ink,
            rect.left_top() + Vec2::new(10.0, 8.0),
            Align2::LEFT_TOP,
        );
        // Exported images keep the caveat and the colour key, not the controls.
        let mut lines = Vec::new();
        if !self.exporting {
            lines.push(
                "Drag to turn · right-drag or Shift-drag to pan · scroll to zoom · double-click to reset",
            );
        }
        if self.show_bedrock {
            lines.push("Bedrock surface coloured by the formation it cuts; paler where the model is less sure than at its best (wider 95% band)");
        }
        if lines.is_empty() {
            return;
        }
        let help = lines.join("\n");
        label(
            help,
            11.0,
            soft,
            rect.left_bottom() + Vec2::new(10.0, -8.0),
            Align2::LEFT_BOTTOM,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ribbon_normals_point_left_and_mitre_at_bends() {
        let line = [[0.0, 0.0], [100.0, 0.0], [100.0, 100.0]];
        let vs = [0.0, 100.0, 200.0];
        let (p, n) = along(&line, &vs, 50.0, 20.0);
        assert!((p[0] - 50.0).abs() < 1e-9 && p[1].abs() < 1e-9);
        // Travelling east, left is north.
        assert!((n[1] - 1.0).abs() < 1e-9);
        // At the corner, halfway between north and west.
        let (_, n) = along(&line, &vs, 100.0, 20.0);
        let h = std::f64::consts::FRAC_1_SQRT_2;
        assert!((n[0] + h).abs() < 1e-9 && (n[1] - h).abs() < 1e-9);
    }

    #[test]
    fn uncertainty_fades_smoothly() {
        // Relative to the county's surest half-width (20 m here).
        assert_eq!(uncertainty_fade(20.0, 20.0), 0.0);
        assert_eq!(uncertainty_fade(22.0, 20.0), 0.0);
        let (a, b) = (uncertainty_fade(30.0, 20.0), uncertainty_fade(40.0, 20.0));
        assert!(a > 0.0 && a < b);
        assert!((uncertainty_fade(60.0, 20.0) - 0.75).abs() < 1e-6);
    }
}
