# Minnesota Subsurface Explorer

**Draw a line anywhere on a Minnesota county map and see what lies underneath it.**
The app builds a geologic cross-section on the fly from tens of thousands of water-well
drilling logs. It shows the glacial sediments, the bedrock formations and the buried valleys
cut into them, and how confident the model is at each depth.

**[Try it in your browser →](https://iamricky.com/subsurface-explorer/)**

![Opening Dakota County in the browser, drawing a section and reading it](docs/demo.gif)

> **Status: milestones M0–M8 are done, and 49 of Minnesota's 87 counties are ready to explore.**
> The milestones were developed on two pilot counties, Dakota and Otter Tail. Done so far:
>
> - **M0:** the data pipeline.
> - **M1:** compact county packages.
> - **M2:** the desktop terrain map, with a county picker and 10 m lidar terrain for the two
>   pilot counties.
> - **M3:** the modelling engine's baseline: kriged bedrock surfaces, validated on held-out
>   wells.
> - **M4:** cross-sections. Draw a line on a pilot county and get a live section with the
>   modelled bedrock surface, its 95% band and the nearby well logs, exportable as SVG or PNG.
> - **M5:** the full column. Sections show every bedrock formation by name (13 in Dakota,
>   with pinch-outs and buried-valley erosion), the chance of sand and gravel in the glacial
>   drift, and optionally a bedrock surface that honours wells that stopped in sediment. All
>   of it is validated on held-out wells, with calibrated uncertainty.
> - **M6:** the web version. The same Rust app runs in the browser on WebGPU, with a WebGL2
>   fallback, from static files. See [docs/WEB.md](docs/WEB.md).
>
> - **M7:** polish. Rivers, lakes and roads on the map; a well inspector that sets each log
>   beside the model at that spot; shareable links that restore the whole view; a "Data and
>   model" panel with every source, its terms and each model's held-out scores; and figures
>   for the [validation report](docs/VALIDATION.md).
> - **M8:** the 3D view. One click stands the section up in a block of terrain that you can
>   turn and zoom; make the ground see-through to reveal the modelled bedrock surface,
>   coloured by the formation it cuts and paler where the model is less sure.
>
> - **More counties:** 47 more counties, from every county with published atlas GIS. Four of
>   those were left out because too few of their wells reach bedrock for a model; see
>   [DATA_NOTES §13](docs/DATA_NOTES.md).
>
> - **Live:** the web version is hosted at
>   [iamricky.com/subsurface-explorer](https://iamricky.com/subsurface-explorer/).

## What it does

- **Pick a county, draw a line, get a section.** Bedrock surfaces are interpolated from well
  logs (inverse-distance weighting and kriging). Glacial sediments are modelled as the probability
  of sand and gravel versus clay and till, not as fixed layers, because that's what the logs support.
- **Show the uncertainty.** Each section shows how sure the model is, and the nearby wells
  it was built from.
- **Prove it against held-out data.** Accuracy is measured by spatially blocked cross-validation
  (whole areas of wells held out at a time) and compared with the Minnesota Geological Survey's
  own published atlas surfaces.
- **Run anywhere.** Native desktop and in the browser (WebAssembly + WebGPU), from small
  pre-processed county packages on static hosting.

Pilot counties are **Dakota** (a Paleozoic layer-cake with deep buried bedrock valleys, and
dense wells) and **Otter Tail** (thick glacial drift, where few wells reach bedrock, which makes
it the hard test). The other counties use the same pipeline with the
statewide surficial geology map in place of each atlas's own, and their log-code mappings are
accepted on automated checks (DATA_NOTES §13).

## How it's built

An all-Rust Cargo workspace: egui for the interface, hand-written wgpu for the map, and Trunk for the
web build.

```
crates/
├── geo-core/   Shared types and the county package format (also compiles for the browser).
├── ingest/     Downloads source data with provenance and builds the packages.
├── engine/     Interpolation (IDW, kriging), thickness-based surfaces, blocked cross-validation.
├── render/     wgpu map renderer: streamed terrain tiles, in-shader hillshade and contours.
└── app/        The egui app (desktop and browser): map, sections, well inspector.
```

Highlights of `ingest` so far:

- **Partial downloads from remote ZIPs.** County atlas archives are up to 1.8 GB, but only a
  fraction is needed. `ingest` reads the ZIP central directory with HTTP range requests and
  fetches only the wanted files, with ZIP64, CRC-32 checks and protection against unsafe paths.
  Otter Tail needs 317 MB transferred instead of 1.8 GB.
- **Provenance for every byte.** `data/manifest.json` records each file's source URL, download
  date, size, SHA-256 and licence. `ingest verify` re-checks all of it.
- **Robust ArcGIS paging.** Feature layers are paged until the server runs dry and checked against
  its reported count. Rasters are fetched as aligned tiles whose georeferencing is verified.
- **GDAL only as a one-time converter**, run in a throwaway Docker container, to turn Esri File
  Geodatabases into GeoTIFF and GeoJSON. Nothing in the app or pipeline links GDAL.
- **Compact county packages.** About 4% of the size of the data behind them: a tiled lidar
  terrain pyramid (JPEG-LS-style prediction plus zstd, in pure Rust so the browser can decode
  it), wells and logs stored column by column, and unit-top picks derived from the logs. Picks
  also include "bedrock is deeper than here" constraints from wells that never reach it.
- **Reviewable geology decisions.** How each of the ~230 CWI log codes maps to model units lives
  in a plain TOML file per county, with counts and meanings, rather than buried in code.
- **Checked end to end.** Dakota's well picks match the Geological Survey's published bedrock
  surfaces to a median of about 0.4 m, which confirms coordinates, elevations and unit
  conversions all line up.

Highlights of `engine`:

- **Thickness-based surfaces, so the layers can never cross.** Bedrock is modelled as a depth
  below the lidar ground surface, and units that pinch out as a presence probability times
  log-thickness. Interpolating bedrock elevation directly put bedrock above the ground in 10%
  of a Dakota grid. The thickness-based approach is also more accurate.
- **Kriging written from scratch**, with no linear-algebra or geostatistics crates:
  - variogram fitting with anisotropy;
  - local ordinary and universal kriging on a k-d tree;
  - uncertainty that is checked, not assumed: on synthetic fields with a known variogram,
    95% bands cover 92–98% of held-out points.
- **Spatially blocked cross-validation.** Holding out whole 5 km blocks, kriging beats IDW and
  the nearest well in Dakota in all 10 fold assignments (RMSE 17.9 m against 19.0 m and
  21.4 m). Its 95% band covers 94% of held-out wells. Random per-well folds would have
  reported errors about twice as small. See [docs/VALIDATION.md](docs/VALIDATION.md) and
  [docs/METHOD.md](docs/METHOD.md).
- **The full formation column.**
  - **How it's built:** a layer cake of unit thicknesses hung from the best-sampled
    formation top, cut by the bedrock surface where buried valleys eroded it.
  - **Accuracy:** in Dakota, formation tops at held-out wells come out at RMSE 12.3 m, against
    15.3 m for IDW and 18.7 m for the nearest well. The main aquifers (St. Peter, Prairie du
    Chien) are within 5–8 m.
  - **Calibration:** each unit's uncertainty is calibrated by an inner cross-validation, so
    its 95% band holds 90–95% of held-out tops for the well-sampled units.
- **Sand and gravel as a probability.** The model is 3D indicator kriging, with the
  vertical-to-horizontal anisotropy measured from the logs and the probabilities calibrated:
  held-out predictions match observed frequencies to within about 0.05 in nearly every bin.

Highlights of `render` and `app`:

- **Live cross-sections.**
  - **What it shows:** the 10 m lidar ground, the kriged bedrock surface with its 95% band, the
    distance to the nearest bedrock well, and every logged well within a chosen distance,
    projected onto the line and coloured by what the driller found.
  - **Speed:** dragging a vertex resamples the section every frame, in 0.65 ms (p99 1.6 ms).
  - **Export:** the same figure saves as SVG or PNG.
- **Terrain streamed from the package pyramid.** The map draws one level of the DEM pyramid
  for the whole view (the finest whose cells are at least a pixel) and decodes tiles on
  background threads. Until a sharper tile arrives, its loaded parent is drawn in its place, so
  panning and zooming never show holes.
- **Sections in 3D.** A **3D** toggle stands the section up as a curtain in a block of
  lidar terrain, with the logged wells as columns at their true positions. Drag to turn it,
  scroll to zoom. With the ground see-through or hidden, the modelled bedrock surface appears
  underneath: coloured by the formation it cuts, and paler where its 95% band is wider than
  the model's best, so buried valleys don't look like surveyed fact. It's drawn offscreen with
  depth and 4× MSAA, then composited into the panel, so it runs the same on WebGPU and WebGL2.

  ![A Dakota County section in 3D: formations under the glacial drift, with wells and the lidar terrain behind](docs/section3d.png)

- **Well inspector.** Click a well on the map or in a section to see its log beside the
  modelled column at the same spot: the bedrock depth logged against the model's estimate and
  95% range, which formations agree, and the full interval table. It says plainly when the well
  was one the model was fitted to.
- **Shareable views.** The address bar tracks the open county, the section line, its settings
  and the inspected well, so a copied link (or the **Copy link** button) reopens the same view.
- **Rivers, lakes and roads** from the National Hydrography Dataset and TIGER/Line, drawn as
  anti-aliased lines a constant number of pixels wide, simplified for the state view and kept
  at full detail in each county.
- **Hillshade and contours computed per pixel** in a WGSL shader from the raw heights, so they
  stay sharp at any zoom. Tiles carry a one-cell border from their neighbours, so shading is
  seamless across tile edges. An offscreen GPU test renders a synthetic ridge and checks the
  pixels: contours fall on the right heights, slopes facing the sun are lit, NoData stays empty.
- **Fast on weak hardware.** On a desktop CPU's small integrated GPU (AMD Radeon, 2 compute
  units) at 1080p, a scripted pan-and-zoom tour that streams Dakota's 10 m tiles runs at a
  99th-percentile frame time of 4.6 ms, with no frame over 16.7 ms. Details are in
  [docs/RENDERING.md](docs/RENDERING.md).

## Running it

Requires a recent stable Rust toolchain (edition 2024).

```sh
cargo test --workspace

# Download statewide sources and the two pilot counties into data/raw (about 4 GB)
cargo run --release -p ingest -- fetch all

# Or pieces of it
cargo run --release -p ingest -- fetch statewide --only cwi
cargo run --release -p ingest -- fetch county Dakota

# Any other county: lidar and MGS clips only, no atlas download (DATA_NOTES §13)
cargo run --release -p ingest -- fetch county Olmsted --no-atlas
cargo run --release -p ingest -- mapping Olmsted   # drafts data/mappings/Olmsted.toml

# Re-check every downloaded file against the manifest
cargo run --release -p ingest -- verify

# Convert atlas geodatabases to GeoTIFF/GeoJSON (needs Docker running)
cargo run --release -p ingest -- convert Dakota "Otter Tail"

# Build the county packages into data/processed (every county with a data/mappings/<County>.toml)
cargo run --release -p ingest -- build

# Only the statewide base map the app's state view draws (data/processed/state)
cargo run --release -p ingest -- build --state

# Rivers, lakes and roads for the state and county packages
cargo run --release -p ingest -- fetch statewide --only basemap
cargo run --release -p ingest -- basemap

# Fit the modelled surfaces and bake them into the packages (needs only the packages)
cargo run --release -p ingest -- bake

# Once a package is built from a reviewed mapping, delete the raw data behind it
cargo run --release -p ingest -- prune Dakota --dry-run
```

Cross-validate the models on the built packages (writes a Markdown report to stdout):

```sh
cargo run --release -p engine --bin validate
```

Then run the app (it reads `data/processed`):

```sh
cargo run --release -p app
cargo run --release -p app -- --county Dakota      # open a county straight away
cargo run --release -p app -- --county Dakota --section 480000,4966000,516000,4936000 --export section.svg
cargo run --release -p app -- --bench --fullscreen # frame-time benchmark, then exit
cargo run --release -p app -- --county Dakota --well 408180   # open the well inspector
cargo run --release -p app -- --county Dakota --section 480000,4966000,516000,4936000 --3d   # the section in 3D
```

In the browser (needs Trunk: `cargo install trunk`):

```sh
cargo run --release -p ingest -- publish   # data for the site, into web/data
trunk serve                                 # http://127.0.0.1:8765 (or `trunk build --release` for dist/)
```

Links carry the view: for example
`?county=Dakota&line=480000,4966000;516000,4936000&ve=20&well=408180&view=3d`. See
[docs/WEB.md](docs/WEB.md#shareable-links).

Drag to pan, scroll to zoom, double-click to zoom in, click a blue-outlined county to open it,
and press Escape to go back to the state. The Display menu has the hillshade, contour and well
settings, and toggles for rivers, lakes and roads.

In a county, turn on **Draw section**. Then either drag on the map for a straight line, or click
points and double-click to finish. Drag a vertex to move it (the section follows live), and
right-click a vertex to delete it. Hover over the section for depths, the bedrock estimate and
its uncertainty, or over a well for its log. Click a well, on the map when zoomed in or in the section, to open
the inspector. **Data and model** in the top bar lists every source and how well each model did.
Switch the section to **3D** with the toggle in its toolbar: drag to turn, right-drag or
Shift-drag to pan, scroll to zoom, and double-click to reset the view.

Downloaded, intermediate and built data (`data/raw/`, `data/derived/`, `data/processed/`) is
not committed; it's all reproducible from the manifest and the mapping files.
[docs/DATA_NOTES.md](docs/DATA_NOTES.md) documents every source, its quirks, and the decisions
made about it.

## Roadmap

- [x] **M0: Data in hand.** Reproducible downloads, provenance manifest, atlas conversion.
- [x] **M1: County packages.** Compact per-county data the app loads; well-log codes mapped
      to model units.
- [x] **M2: Terrain map.** Desktop app with shaded relief, pan and zoom, county picker.
- [x] **M3: Model baseline.** Kriged bedrock surface and one unit thickness, with spatially
      blocked cross-validation against IDW and nearest-well baselines.
- [x] **M4: Cross-sections.** Draw a line, get a section with uncertainty and nearby wells.
- [x] **M5: Full column.** All bedrock formations, buried valleys and the sand-and-gravel
      probability model; "bedrock is deeper than here" wells used as constraints; validated
      against MGS atlas surfaces.
- [x] **M6: Web version.** WebAssembly build served from static hosting.
- [x] **M7: Polish.** Well inspector, shareable views, rivers and roads on the base map, method
      and validation write-ups.
- [x] **M8: 3D view.** The section as a curtain in a terrain block, with the bedrock surface
      (shaded by its uncertainty) and the wells; orbit, pan and zoom.
- [x] **More counties.** 49 counties ready: every county with published atlas GIS where enough
      wells reach bedrock.
- [x] **Public hosting.** Live at [iamricky.com/subsurface-explorer](https://iamricky.com/subsurface-explorer/);
      opening any county downloads 3–20 MB, with terrain detail fetched as you zoom in.

## Data sources

This project uses public data and is not affiliated with or endorsed by any of these agencies.

- **County Well Index (CWI)**, Minnesota Geological Survey. Public supply wells are excluded
  from the public release.
- **County Geologic Atlases**, Minnesota Geological Survey (for example, Steenberg, J.R., et
  al., *C-57 Geologic Atlas of Dakota County*), via the University of Minnesota Digital
  Conservancy.
- **Statewide bedrock and surficial geology** (D-01, D-03, D-04, D-05), Minnesota Geological
  Survey.
- **Statewide Seamless Lidar DEM** (2nd generation) and the **1st-generation lidar DEM**,
  Minnesota IT Services / MnGeo.
- **County boundaries**, Minnesota Geospatial Commons.
- **Rivers and lakes**: the National Hydrography Dataset (U.S. Geological Survey), via the
  Minnesota Pollution Control Agency's map service.
- **Roads**: TIGER/Line, U.S. Census Bureau.

The data keeps its original terms; the licence below covers only the code. Details are in
[docs/DATA_NOTES.md](docs/DATA_NOTES.md#7-licenses-and-attribution-phase-0-task-4).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in this work, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.
