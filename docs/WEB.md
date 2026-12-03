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
| Terrain tiles | decoded on up to 4 threads | decoded on the main thread, 4 per frame |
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
| App: WASM | 7.27 MB raw; 2.87 MB gzip; 2.07 MB Brotli | 3 MB compressed |
| App: JS glue | 156 KB raw; 23 KB gzip | |
| State view: manifest, 250 m terrain, 87 county outlines, rivers, lakes and roads | 6.9 MB | 8 MB |
| Dakota County package: terrain 42.2 MB; wells, logs and model surfaces 7.4 MB; rivers, lakes and roads 0.3 MB | 50.0 MB | 100 MB |
| Otter Tail County package: terrain 90.3 MB; wells, logs and model surfaces 3.8 MB; rivers, lakes and roads 0.7 MB | 94.9 MB | 100 MB |
| The other 47 county packages | 20–95 MB, except St. Louis 295 MB, Cass 153 MB and Lake 110 MB | 100 MB |

`ingest publish` checks the data rows against these budgets on every publish. Three packages are over the county budget at present. Their lidar terrain must be loaded by level, or trimmed on the web, before the site goes public (DATA_NOTES §13). For a visitor on a
50 Mbit/s connection:

- **First map:** about 1.6 s (2.9 MB of compressed WASM plus 6.9 MB of state data).
- **Dakota:** about 8 s more.
- **Otter Tail:** about 15 s more.

A county's terrain is most of its package, and it all downloads before the county opens. The
progress bar counts files. That's acceptable on broadband, but it's the obvious next
improvement:

- write an offset index for `dem.bin`;
- fetch tiles with HTTP range requests as the view needs them, as the desktop decoder already
  does from memory.

The first county view would then need a few megabytes, not 50–94.
