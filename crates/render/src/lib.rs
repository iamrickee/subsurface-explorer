//! Hand-written wgpu map renderer for Minnesota Subsurface Explorer.
//!
//! - [`camera`]: top-down orthographic camera in projected metres (f64 on the
//!   CPU; the GPU only sees camera-relative f32 offsets).
//! - [`terrain`]: tiled DEM pyramid → level choice, ancestor fallback, GPU slot
//!   cache, background tile decoding.
//! - [`gpu`]: pipelines and the egui paint callback. Hillshade and contours
//!   are computed per pixel in `terrain.wgsl`; filled polygon overlays
//!   (counties, geology) in `overlay.wgsl`.

pub mod camera;
pub mod gpu;
pub mod terrain;

pub use camera::Camera;
pub use gpu::{MapFrame, MapGpu, OverlayUniform, OverlayVertex, Shading, map_callback};
pub use terrain::{LayerStats, TerrainLayer};

use geo_core::package::Geology;

/// Triangles of a [`Geology`] as an overlay mesh, each vertex tagged with its
/// polygon's unit (the colour-table index). Coordinates stay relative to the
/// package origin.
pub fn overlay_mesh(g: &Geology) -> (Vec<OverlayVertex>, Vec<u32>) {
    let mut group = vec![0u32; g.x.len()];
    for p in 0..g.polygons() {
        let (r0, r1) = (g.poly_ring[p] as usize, g.poly_ring[p + 1] as usize);
        let (v0, v1) = (g.ring_start[r0] as usize, g.ring_start[r1] as usize);
        for v in &mut group[v0..v1] {
            *v = u32::from(g.poly_unit[p]);
        }
    }
    let vertices = (0..g.x.len())
        .map(|v| OverlayVertex {
            p: [g.x[v], g.y[v]],
            group: group[v],
        })
        .collect();
    (vertices, g.tris.clone())
}
