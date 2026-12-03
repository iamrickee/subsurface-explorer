# The web build (M6, M7)

The same app runs in the browser: one Rust codebase, built with Trunk to WebAssembly. It loads
its data from static files and draws with WebGPU, falling back to WebGL2.

## Building and serving

```sh
# 1. Assemble the data the app downloads into web/data
#    (also rewrites the manifest's package sizes and checks the size budget)
cargo run --release -p ingest -- publish

# 2. Build (or `trunk serve` for a local server on http://127.0.0.1:8765)
trunk build --release
```

`dist/` is then the whole site: `index.html`, the `.wasm` and its JS glue, and `data/`. Any
static host works as long as it serves `.wasm` as `application/wasm`. Gzip or Brotli on the
host shrinks the WASM by 60–70%; the data files are already compressed.

**Licence before going public.** The lidar DEMs have no explicit licence (DATA_NOTES §9 item 3),
and the email to MnGeo is still pending. Don't put the site on a public host until it's
answered.

## How the browser version differs

| | Desktop | Web |
|---|---|---|
| Data | read from `data/processed` | fetched from `data/` beside the page, files in parallel |
| Terrain tiles | whole pyramid read from disk; decoded on up to 4 threads | coarse levels on opening, finer ones fetched in chunks as needed (below); decoded on the main thread, 4 per frame |
| Sand-and-gravel shading | 220 × 140 grid on a background thread | 120 × 80 grid on the main thread, once the line stops moving |
| Kriging and baking | rayon, in parallel | not needed: the app only samples baked grids |
| Exports | written to `exports/` | offered as downloads |
| Opening a view | `--county`, `--section`, `--well` | the URL's query string (below) |

The engine compiles to `wasm32-unknown-unknown` without its `parallel` feature, and the app
uses the same section-sampling code on both. In single-threaded WASM, a 54 km section across
Dakota sampled in 2.2 ms.

## Shareable links

The address bar follows the view, so a link reopens what the sender saw. The app rewrites it with
`history.replaceState` whenever the view changes (no new history entries), and **Copy link** in
the top bar copies it.

| Parameter | Meaning | Example |
|---|---|---|
| `county` | The open county, with `_` for spaces | `county=Otter_Tail` |
| `line` | Section vertices, easting,northing in UTM 15N metres, `;` between them | `line=480000,4966000;516000,4936000` |
| `ve` | Vertical exaggeration | `ve=20` |
| `buf` | Wells within this many metres of the line | `buf=500` |
| `constrained` | `1`: the bedrock surface that honours wells ending in sediment | `constrained=1` |
| `well` | The CWI well open in the inspector | `well=408180` |
| `view` | `3d`: the section in 3D | `view=3d` |
| `renderer` | `webgl` forces the WebGL2 fallback | `renderer=webgl` |

Unknown or malformed parameters are ignored, so an old link still opens the state map. The map
camera isn't stored: the app frames the section, or the county, as it opens.

## Graphics: WebGPU first, WebGL2 fallback

eframe's wgpu backend asks for WebGPU, and wgpu falls back to WebGL2 when the browser doesn't
offer it. WebGPU also needs a secure context: HTTPS, or `localhost`. The status bar shows which
backend is in use. `?renderer=webgl` forces the fallback for testing.

Three things had to change for WebGL2:

1. **No base instance.** WebGL2 can't start an instanced draw at instance n > 0, so each terrain
   layer binds its own slice of the instance buffer and draws from instance 0.
2. **No cube-map arrays.** OpenGL fixes a texture's type when it's created, and wgpu's GL backend
   infers it from the layer count: a multiple of 6 is taken as a cube-map array. The state layer
   had 192 tile slots, and on WebGL2 every upload to it failed, so the terrain read as zero (a
   flat olive map). Slot counts are now kept off multiples of 6 (`gl_safe_layers`).
3. **Heights are read through a nearest, non-filtering sampler**, not `textureLoad`. On GL that
   guarantees nearest filtering on the 32-bit float texture.

**How these were found.** All three came out of the browser tests below. The second showed up as
`GL_INVALID_ENUM: glTexStorage3D: … 0x9009` (`GL_TEXTURE_CUBE_MAP_ARRAY`) in the console. The
render crate's GPU tests now also run on wgpu's native OpenGL backend.

### Browser test results (2026-12-03, Chrome 158.0.8127.89 headless on Windows, driven over the DevTools protocol)

| Case | Result |
|---|---|
| Default (WebGPU) | State map and Dakota render; status bar "WebGPU · 60 fps". |
| Drawing a section with real mouse events | "Draw section" clicked, a 54 km line dragged across Dakota: the section appears (formations, sand-and-gravel shading, 123 wells), sampled in 2.2 ms. |
| `?renderer=webgl` (WebGL2) | State map and Dakota render identically; no WebGL errors in the console. |
| Shared link `?county=Dakota&line=…&well=408180` | Dakota opens with the section drawn and the inspector on that well. |
| URL follows the view | After drawing a line, the address bar reads `?county=Dakota&line=479761,4959004;513369,4932117`. |
| Data and model panel | Opens over the map, with sources, licences and held-out scores. |
| 3D view, WebGPU (`view=3d`) | The section opens in 3D; dragging turns it; see-through ground shows the bedrock surface; the link keeps `view=3d`. |
| 3D view, WebGL2 (`view=3d&renderer=webgl`) | The same, with hidden ground; no WebGL errors. |
| No WebGPU and no WebGL | The page explains that the browser needs WebGPU or WebGL2, instead of staying blank. |

**Not tested:** Firefox and Safari (not installed here); real mobile devices; a deployed host.
Headless Chrome's virtual clock doesn't advance WebGPU's GPU-process promises, so the WebGPU
runs use real time.

## Size budget

| Download | Size | Budget |
|---|---|---|
| App: WASM | 7.31 MB raw; 2.89 MB gzip | 3 MB compressed |
| App: JS glue | 156 KB raw; 23 KB gzip | |
| State view: manifest, 250 m terrain, 87 county outlines, rivers, lakes and roads | 6.9 MB | 8 MB |
| Opening a county: coarse terrain (the levels up to 4 MB), wells, logs, model surfaces, rivers, lakes and roads | 2.7–19.7 MB (Dakota 11.0, Otter Tail 6.4, St. Louis 19.7) | 25 MB |
| Terrain detail, fetched as the view needs it | 19–275 MB per county in all, in chunks of about 3 MB (at most 5.8 MB) | |

`ingest publish` checks the data rows against these budgets on every publish. For a visitor on a
50 Mbit/s connection:

- **First map:** about 1.6 s (2.9 MB of compressed WASM plus 6.9 MB of state data).
- **Opening a county:** about 2 s for Dakota, 3 s for St. Louis. Sharper terrain follows, about
  half a second per chunk, as you zoom in or draw a section.

### Terrain on demand

`ingest publish` splits each county's terrain pyramid (`dem.bin`, which the desktop app reads
whole) into:
- `dem/index.bin`: every level's header, plus the tiles of the coarsest levels, as many as
  fit in 4 MB;
- `dem/<level>_<cx>_<cy>.bin`: the finer levels, in chunks of 8 × 8 tiles (2,048 × 2,048
  cells, 20 km square at 10 m).

The app downloads the index when the county opens. When the map, a section or the 3D view
needs a tile that isn't there yet, it asks for its chunk:
- **The map** shows the tile's nearest loaded ancestor meanwhile, as it already did while
  decoding.
- **Sections and the 3D block** sample the next coarser loaded level, then redraw when the
  chunk arrives.

Each chunk is tried twice. A chunk that still fails stays coarse until a reload, with a console
warning.

Chunks are plain files, so any static host works: no HTTP range requests needed. Tested in
headless Chrome:
- St. Louis opens as 20 MB (295 MB before).
- Zooming to 3 m/px fetched 12 chunks and drew 10 m terrain identical to the desktop
  rendering.
- A 57 km section fetched the 8 chunks along its line.
- The 3D view rebuilt itself once its 3 chunks arrived.
