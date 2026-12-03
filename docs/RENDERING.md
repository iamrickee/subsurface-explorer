# Map rendering (M2, M7, M8)

How the `render` and `app` crates draw the terrain map, how its speed was measured, and what is
still missing.

## What is drawn

The map is a top-down view in UTM zone 15N metres. Each frame draws, in order:

1. **Water underlay.** The county polygons are filled in water blue. Inside Minnesota the lidar
   DEMs have no data only over large lakes (Mille Lacs, Leech Lake and others), so wherever the
   terrain has a hole inside the state, this shows through.
2. **State terrain.** A 250 m statewide grid (`data/processed/state/dem.bin`, 5.4 MB).
3. **County terrain**, when a county is open: the package's 10 m grid.
4. **Lakes and river areas** (M7): NHD polygons, the state's simplified set and, in county view,
   the county's full-detail set, filled with the overlay pipeline.
5. **County fills.** Grey over counties without data (and, in county view, over the other
   counties), plus the hover highlight.
6. **Rivers and roads** (M7): the line pipeline below.
7. **egui shapes.** County outlines, labels, wells, the section line, the scale bar and tooltips.

Layers 1–6 are one egui paint callback that runs hand-written wgpu pipelines. Layer 7 is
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
   The web build decodes a few per frame instead. The request queue is replaced every
   frame, so tiles that have scrolled out of view are never decoded.
   On the web, the finer levels may not have been downloaded yet (WEB.md, "Terrain on
   demand"). A tile whose chunk, or a neighbour's chunk, is missing asks for it and is
   tried again on a later frame, so it is never decoded with a blank border.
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

## Cross-sections (M4)

The section panel is drawn from a small **scene**: filled strips between two polylines,
polylines, rectangles and text, in panel coordinates. The same scene is painted with egui
(triangulated meshes, which egui_wgpu draws on the GPU) and written out as SVG, so the export
matches the screen exactly. PNG export crops a screenshot of the panel.

**A deviation from spec §9.** The spec sketches the section view as a hand-written wgpu ribbon
mesh. For a flat 2-D section that would only redo what egui's tessellator already does. It
would also need a second renderer for SVG. A custom wgpu path is still the plan for the 3-D
block and fence diagrams (a stretch goal), where it pays off.

**What the section samples** (`engine::section`):

- **Terrain:** from the county DEM at its finest level (10 m), or a coarser level once the line
  needs more than 4,000 stations. Tiles are decoded on demand and cached.
- **The baked bedrock surface:** the depth below ground and its standard deviation, bilinear
  at the same stations.
- **The distance to the nearest well** the surface was fitted to, from a k-d tree.
- **Wells:** every logged well within the buffer, projected onto its nearest segment with its
  distance along the line and its signed offset.

**With the full column (M5)** each station also samples 14 more grids: the reference top and 13
thicknesses. Over 1,419 dragged sections on the integrated GPU, sampling took p50 1.54 ms,
p95 2.32 ms and p99 3.78 ms; the first, cold section took 17.2 ms. Frames while dragging took
p50 5.3 ms and p99 11.3 ms, with 4 of 1,420 frames (0.3%) over 16.7 ms. Most of that is
egui tessellating the 13 formation bands. The sand-and-gravel shading is computed on a
background thread once the line stops moving, so it never costs a dragging frame.

**Speed.** The benchmark's section phase drags the middle vertex of a three-point line around
Dakota for 8 s and resamples the section every frame. Results, integrated GPU and RTX 5070
(1650 × 656 px map, section panel open):

| | p50 | p95 | p99 | Worst |
|---|---|---|---|---|
| Section sampling (2,454 sections) | 0.65 ms | 1.06 ms | 1.63 ms | 15.9 ms (first section, cold tile decode) |
| Frame time, integrated GPU | 2.98 ms | 4.49 ms | 6.10 ms | 21.5 ms (1 frame) |
| Frame time, RTX 5070 | 2.70 ms | 4.33 ms | 5.42 ms | 13.5 ms |

The spec's target is a section update in under 16 ms after a line change; all but the very
first section met it. Most of each frame goes to egui tessellating the section on the CPU
(hundreds of well intervals and ~4,000-point strips), not to sampling it.

## Rivers, lakes and roads (M7)

`ingest basemap` packs NHD flowlines and TIGER roads into a `Lines` package section: vertices
column by column, a start index per polyline and a class per polyline (river, primary road,
secondary road). Two detail levels are built:

| | Line tolerance | Kept | Size |
|---|---|---|---|
| State (`state/basemap/`) | 100–150 m Douglas–Peucker | named rivers ≥ 40 km long, lakes ≥ 10 km², river areas ≥ 2 km², clipped to Minnesota | 1.4 MB |
| County (`<County>/basemap/`) | 5 m | everything in the county's extent, islands kept | 0.3 MB (Dakota), 0.7 MB (Otter Tail) |

**Lines are drawn as instanced quads** (`lines.wgsl`). Each instance is one segment a→b with
a class. The vertex shader widens it by a constant number of pixels (half the class width plus
one pixel for anti-aliasing) and extends both ends by the same amount: square caps, so joints
between segments have no gaps. The fragment shader fades the outer pixel by the distance from
the centreline. Width and colour per class come from a uniform, so the zoom-dependent styling
(thinner, fainter rivers and no secondary roads when zoomed out past 250 m per point) costs
nothing to change. A width of 0 hides a class: its vertices go off screen.

**Two detail levels without double lines.** When a county is open, the state lines skip every
fragment inside the county's extent (an exclusion box in the uniform), and the county's own lines
are drawn there instead.

The GPU test `lines_have_width_colour_and_exclusion` renders lines offscreen and checks their
pixel width, colour, a hidden class and the exclusion box.

## The 3D section view (M8)

The **3D** toggle on the section panel replaces the 2D figure with a perspective view of the
section standing in a block of terrain (`render::scene3d`, `app/src/view3d.rs`).

**What's in the scene.** Four meshes, rebuilt only when the section or a setting changes
(13–19 ms for a 43 km Dakota section, in the browser too); turning the camera only redraws them.

| Mesh | Built from |
|---|---|
| Curtain | One pair of vertices per station (ground and section bottom), textured with a 2D image of the section: sediment shading, formations, the bedrock surface and its 95% band, in the same colours as the 2D figure. |
| Terrain | A ribbon on one side of the line, up to 8 km wide: the DEM sampled on a grid in (distance along, offset across), so its edge meets the curtain exactly. Normals mitre at bends. |
| Bedrock surface | The same grid, at ground minus the baked bedrock depth. Coloured by the formation just below it, and mixed towards pale grey where the 95% half-width exceeds the county's best (its 5th percentile over the baked grid; ±20 m or so in Dakota, set by the variogram's nugget). |
| Wells | A square column per logged well near the line, one box per log interval, at the well's true position. |

The terrain can be solid, see-through (35% opacity, drawn last without writing depth) or hidden;
the curtain is on the open side of the block, and a button puts the terrain on the other side.

**Drawn offscreen, then composited.** egui's render pass has no depth buffer, so the scene is
drawn into its own colour and depth targets (4× MSAA, `Depth24Plus`) during the paint callback's
`prepare`, resolved, and copied into the panel by a full-screen triangle in `paint`. Nothing
here needs compute or features WebGL2 lacks. One uniform slot per draw (256-byte dynamic
offsets) carries the view-projection matrix, the light and the draw's opacity.

**Camera.** An orbit camera around a target (yaw, pitch, distance) with a perspective projection
whose near and far planes scale with the distance. The default view looks at the curtain from the
open side, slightly from the left, and backs off until all the block's corners are in view.
Vertical exaggeration is shared with the 2D section; with "Fit height" on, the depth range is
shown at an eighth of the section's length.

**Tests.** `scene3d_depth_texture_and_blit` draws overlapping quads offscreen and checks that depth
(not draw order) decides what's in front, that the textured draw samples the texture, that a
half-transparent draw blends 50/50, and that the blit fills the target. It runs on the default
backend and on OpenGL (`scene3d_on_opengl`). Unit tests check the camera (the target projects to
the centre; at yaw 0 the camera looks north with east to the right) and the ribbon normals at bends.

## Limits and next steps

- **No laptop measurement yet.** The 60 fps target hasn't been measured on an actual laptop.
  The integrated GPU above stands in as a weaker part.
- **The web build** (M6) runs on WebGPU and WebGL2; the WebGL2 fixes are in [WEB.md](WEB.md).
- **The state base map is 250 m.** Zoomed into a county that has no package, the terrain is
  blurry.
- **Lakes inside the 10 m county DEMs** are hydro-flattened surfaces with data. Since M7 the
  NHD lake polygons are drawn over them in blue.
- **Line joints are square-capped**, not mitred: at sharp bends of thick lines the corner is
  slightly clipped. At 1–2 px it isn't visible.
- **Geology polygons** aren't drawn yet. They are in the packages, and the overlay pipeline can
  already draw triangulated polygons. Wells are drawn as dots with egui once zoomed in.
