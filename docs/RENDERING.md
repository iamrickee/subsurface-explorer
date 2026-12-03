# Map rendering (M2)

How the `render` and `app` crates draw the terrain map, how its speed was measured, and what is
still missing.

## What is drawn

The map is a top-down view in UTM zone 15N metres. Each frame draws, in order:

1. **Water underlay.** The county polygons are filled in water blue. Inside Minnesota the lidar
   DEMs have no data only over large lakes (Mille Lacs, Leech Lake and others), so wherever the
   terrain has a hole inside the state, this shows through.
2. **State terrain.** A 250 m statewide grid (`data/processed/state/dem.bin`, 5.4 MB).
3. **County terrain**, when a county is open: the package's 10 m grid.
4. **County fills.** Grey over counties without data (and, in county view, over the other
   counties), plus the hover highlight.
5. **egui shapes.** County outlines, labels, the scale bar and tooltips.

Layers 1–4 are one egui paint callback that runs hand-written wgpu pipelines. Layer 5 is
ordinary egui painting.

## Terrain

### Choosing tiles

Every DEM is a pyramid: each level halves the resolution of the one below, and each level is
cut into 256 × 256 cell tiles that are compressed separately (see `geo_core::package::Dem`).

The view is orthographic and top-down, so every visible tile has the same screen scale. One
pyramid level is therefore right for the whole view: the finest whose cells are at least one
physical pixel. A 3D terrain renderer would need per-tile level of detail, such as CDLOD or
geoclipmaps; a flat map doesn't.

Each frame, `TerrainLayer::frame` does the following:

1. **Requests tiles.** It lists the visible tiles at that level, nearest the view centre first,
   after the visible tiles of the coarsest level. The coarsest tiles cover everything, so there
   is always something to show.
2. **Draws a substitute for missing tiles.** A tile that isn't loaded yet is drawn from its
   nearest loaded ancestor, cropped to the tile's footprint. Zooming in shows a slightly blurry
   map for a frame or two, never a hole.
3. **Decodes in the background.** Tiles are decoded on worker threads (up to four natively).
   The web build will decode a few per frame instead. The request queue is replaced every
   frame, so tiles that have scrolled out of view are never decoded.
4. **Uploads to a fixed pool of slots.** Decoded tiles go into a fixed pool of GPU texture
   slots: 192 for the state layer, 256 for a county. Each upload is limited per frame and
   recycled least-recently-drawn first.

### Tile borders

Each slot holds the tile plus a one-cell border copied from its neighbours: 258 × 258 R32Float
texels, about 266 KB. With the border, bilinear heights and slope differences are seamless
across tile edges. Where there is no neighbour, the edge cells are repeated.

### Shading

`terrain.wgsl` reads heights with `textureLoad` and filters them by hand. R32Float textures
can't be filtered on every backend, WebGL2 included. Per pixel it computes:

- **Height**, by bilinear interpolation. If any of the four taps is NoData, the pixel is
  discarded.
- **Hillshade.** A Lambertian light from the north-west, from central differences of the
  height, normalised so flat ground keeps its colour.
  - Minnesota is flat and coarse views flatten it further, so slopes are exaggerated by
    √(metres per pixel ÷ 2), clamped to 1–12. The user can scale this further.
- **Contours.**
  - **Placement.** Lines are drawn where the height crosses a multiple of the interval. They
    are anti-aliased using the screen-space derivative of height ÷ interval. Every fifth line
    is heavier.
  - **Interval.** It is chosen from the zoom: lines at least ~8 px apart on a 5% slope,
    rounded to 1-2-5 and kept between 1 m and 50 m.
  - **Fading.** Lines fade out before they get closer than about 4 px apart.
- **Colour**, from a hypsometric ramp over the state's elevation range (199–605 m, Minnesota
  cells only, 0.1% trimmed each end).

### Coordinates

World coordinates stay f64 on the CPU. The GPU sees only f32 offsets from the camera centre,
so precision doesn't depend on where in the state the view is.

## Correctness checks

- **Unit tests (render)** cover:
  - camera inverses and zooming about the cursor;
  - level choice;
  - tile ranges;
  - neighbour borders, including NoData and edge replication;
  - ancestor fallback;
  - slot recycling within capacity;
  - re-sending unconfirmed uploads.
- **Offscreen GPU tests** (`crates/render/tests/gpu.rs`) push a synthetic 256 m ridge (h =
  120 − 0.2·|x|) with a NoData block through the real pipeline. That is tile decode, padding,
  upload and shader, rendered on whatever adapter the machine has. They check that:
  - **NoData pixels** stay transparent and all others are opaque;
  - **the west-facing slope** is brighter than the east-facing one at the same elevation, by
    more than 20 levels;
  - **every pixel the contours darken** is within 0.65 m of a multiple of 5 m, and every
    multiple of 5 m the ridge crosses gets a line;
  - **with two layers**, the base layer shows outside the top one.

  If no adapter is found, the GPU tests skip with a message.

### A bug the GPU checks didn't catch

egui can **discard a UI pass** and lay it out again, for example on the first frame a Grid
sizes itself. A discarded pass's paint callback never runs. The first version marked a tile as
resident as soon as it queued the upload. So when a discarded pass carried an upload, that slot
stayed empty forever and drew as height 0: a flat olive sheet, because 0 is a multiple of every
contour interval.

Now every upload carries a flag that the GPU side sets after `write_texture`. Any upload not
confirmed by the next frame is sent again. A unit test covers this. It showed up only in the
county view, whose side panel used a Grid, and was found from the app's `--screenshot` output.

## Performance

`subsurface-explorer --bench` runs with vsync off and flies a fixed camera path:

1. **Warm-up.** 1.5 s at the state view, not measured.
2. **State tour.** 8 s zooming from the whole state to 25 m per point near Mille Lacs and back,
   panning as it goes.
3. **Open Dakota.** Opening the package is timed, but its frames aren't counted.
4. **County tour.** 12 s panning across the county while zooming between 60 m and 1.5 m per
   point. Tiles of every pyramid level stream in while it moves.

Frame time is the wall-clock time between frames, so it includes CPU work, GPU work and
presentation. Add `--fullscreen` for a borderless 1920 × 1080 window.

**Results** (2026-12-03, Windows 11, Vulkan, AMD Ryzen 5 9600X; release build; 1650 × 1016 px
map in a 1920 × 1080 window; Dakota opened and showed its first tiles in 0.02–0.04 s from a
warm disk cache):

| GPU | Tour | Frames | p50 | p95 | p99 | Worst | Over 16.7 ms |
|---|---|---|---|---|---|---|---|
| AMD Radeon integrated (2 CUs) | State | 2,985 | 2.70 ms | 3.09 ms | 3.39 ms | 9.61 ms | 0 |
| AMD Radeon integrated (2 CUs) | Dakota, streaming | 3,118 | 3.95 ms | 4.31 ms | 4.62 ms | 14.24 ms | 0 |
| NVIDIA RTX 5070 | State | 17,553 | 0.39 ms | 0.82 ms | 1.11 ms | 3.51 ms | 0 |
| NVIDIA RTX 5070 | Dakota, streaming | 29,822 | 0.38 ms | 0.54 ms | 0.67 ms | 2.64 ms | 0 |

The spec's target is 60 fps on a mid-range laptop. The integrated GPU in this desktop CPU has
2 compute units, which is weaker than typical laptop integrated graphics (for example, the
Radeon 680M has 12). It stays at least 3.6× inside the 16.7 ms frame budget at the 99th
percentile. Its worst frames (about 14 ms) come while tiles are uploading. About 2% of county
frames briefly showed a coarser ancestor tile while a sharper one loaded.

To force the integrated GPU, set `WGPU_POWER_PREF=low`; for the discrete GPU, set
`WGPU_POWER_PREF=high`.

## Limits and next steps

- **No laptop measurement yet.** The 60 fps target hasn't been measured on an actual laptop.
  The integrated GPU above stands in as a weaker part.
- **Web build untested.** The renderer compiles for `wasm32-unknown-unknown`, but the web build
  and its WebGL2 fallback come in M6.
- **The state base map is 250 m.** Zoomed into a county that has no package, the terrain is
  blurry.
- **Lakes inside the 10 m county DEMs** are hydro-flattened surfaces with data, so they're
  shaded as flat ground, not drawn as water.
- **Geology polygons and wells** aren't drawn yet. They are in the packages and the overlay
  pipeline can already draw triangulated polygons.
