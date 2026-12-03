# Minnesota Subsurface Explorer

**Draw a line anywhere on a Minnesota county map and see what lies underneath it.**
The app builds a geologic cross-section on the fly from tens of thousands of water-well
drilling logs. It shows the glacial sediments, the bedrock formations and the buried valleys
cut into them, and how confident the model is at each depth.

> **Status: early development.** The data pipeline is done (M0), and the two pilot counties are
> built into compact packages the app will load (M1 complete for the two pilot counties).
> The app itself is not built yet. See the [roadmap](#roadmap).

## What it will do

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
it the hard test).

## How it's built

An all-Rust Cargo workspace. The app will use egui with hand-written wgpu rendering, and Trunk
for the web build.

```
crates/
├── geo-core/   Shared types and the county package format (also compiles for the browser).
└── ingest/     Downloads source data with provenance and builds the county packages.
```

Planned: `engine` (interpolation and validation), `render` (wgpu), `app` (egui frontend).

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

## Running it

Requires a recent stable Rust toolchain (edition 2024).

```sh
cargo test --workspace

# Download statewide sources and the two pilot counties into data/raw (about 4 GB)
cargo run --release -p ingest -- fetch all

# Or pieces of it
cargo run --release -p ingest -- fetch statewide --only cwi
cargo run --release -p ingest -- fetch county Dakota

# Re-check every downloaded file against the manifest
cargo run --release -p ingest -- verify

# Convert atlas geodatabases to GeoTIFF/GeoJSON (needs Docker running)
cargo run --release -p ingest -- convert Dakota "Otter Tail"

# Build the county packages into data/processed (uses data/mappings/<County>.toml)
cargo run --release -p ingest -- build

# Once a package is built from a reviewed mapping, delete the raw data behind it
cargo run --release -p ingest -- prune Dakota --dry-run
```

Downloaded, intermediate and built data (`data/raw/`, `data/derived/`, `data/processed/`) is
not committed; it's all reproducible from the manifest and the mapping files.
[docs/DATA_NOTES.md](docs/DATA_NOTES.md) documents every source, its quirks, and the decisions
made about it.

## Roadmap

- [x] **M0: Data in hand.** Reproducible downloads, provenance manifest, atlas conversion.
- [x] **M1: County packages.** Compact per-county data the app loads; well-log codes mapped
      to model units.
- [ ] **M2: Terrain map.** Desktop app with shaded relief, pan and zoom, county picker.
- [ ] **M3: Model baseline.** Bedrock-top surface and sand/gravel probability, with
      cross-validation.
- [ ] **M4: Cross-sections.** Draw a line, get a section with uncertainty and nearby wells.
- [ ] **M5: Full column.** All bedrock formations and buried valleys, validated against MGS
      atlas surfaces.
- [ ] **M6: Web version.** WebAssembly build served from static hosting.
- [ ] **M7: Polish.** Well inspector, shareable views, method and validation write-ups.

## Data sources

This project uses public data and is not affiliated with or endorsed by any of these agencies.

- **County Well Index (CWI)**, Minnesota Geological Survey. Public supply wells are excluded
  from the public release.
- **County Geologic Atlases**, Minnesota Geological Survey (for example, Steenberg, J.R., et
  al., *C-57 Geologic Atlas of Dakota County*), via the University of Minnesota Digital
  Conservancy.
- **Statewide bedrock and surficial geology** (D-01, D-03, D-04, D-05), Minnesota Geological
  Survey.
- **Statewide Seamless Lidar DEM**, Minnesota IT Services / MnGeo.
- **County boundaries**, Minnesota Geospatial Commons.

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
