# Data Notes

Findings from Phase 0 (data acquisition and assessment), started 2026-12-01.
The first downloads were made by hand-run scripts. Since 2026-12-02, `ingest fetch` reproduces them (§1a); the URLs and request parameters below are what it implements.

Everything lives in `data/raw/` (not version-controlled). Provenance is in `data/manifest.json`.

## 1a. Reproducing the downloads

```text
cargo run --release -p ingest -- fetch all        # statewide sources + pilot counties (Dakota, Otter Tail)
cargo run --release -p ingest -- fetch statewide --only cwi,surficial-geology
cargo run --release -p ingest -- fetch county "Otter Tail" [--quaternary-grids | --atlas-all]
cargo run --release -p ingest -- verify            # re-hash every manifest entry, CRC-check atlas members
```

- **Files already on disk are verified, not re-downloaded.** This covers sizes, GeoTIFF georeferencing, feature counts against the server, and archive CRCs. `--refresh` forces a fresh download.
- **County clip extent:** the county polygon from the atlas status layer, plus 3 km, snapped outward to 30 m. (The first scripts used the CWI well extent instead, so the Dakota clips were re-tiled on 2026-12-02.) Each clip writes `<product>.tiles.json` with the exact tile grid.
- **Atlases are fetched selectively, without downloading whole archives.** `ingest` reads the zip's central directory with an HTTP range request, then fetches only the wanted members with more range requests, checking each one's CRC-32.
  - Default filter: geodatabases, shapefiles, ArcInfo grids/coverages, e00 and metadata.
  - Skipped by default: map documents, display GeoPackages, figure/plate PDFs, and `Quaternary_grids.gdb` (about 3 GB uncompressed for Otter Tail).
  - Each archive gets a `<zip>.members.tsv` listing (name, sizes, CRC, extracted y/n), which the manifest entry points to.
  - Member names are treated as untrusted (no absolute paths and no `..`).
- **Atlas index:** `data/raw/atlas/index/<County>.json` lists each county's Conservancy items and files. It finds 92 zip archives across 54 counties. The 2026-12-01 probe found 89: it missed Ramsey's two archives and Scott's "C17 Extras". Older atlas links use `purl.umn.edu/<n>`, which redirects to handle `11299/<n>`.

---

## 1. What we have on disk

| Dataset | Local path | Size | Source |
|---|---|---|---|
| County Well Index (CWI), non-public-supply, update of 2026-05-12 | `data/raw/cwi/` | 215 MB zipped, 775 MB CSV | `ftp://mgsftp2.mngs.umn.edu/pub2/cwi4/` (anonymous FTP) |
| CWI code lists and docs | `data/raw/cwi/cwi_info.zip`, `data/raw/cwi/docs/` | 1 MB | same FTP; `https://mgsweb2.mngs.umn.edu/cwi_doc/` |
| MN county boundaries (87) | `data/raw/boundaries/434_bdry_counties_minnesota.gpkg` | 4.8 MB | `https://operations.gis.data.mn.gov/api/publicdownload/download/434/bdry_counties_minnesota.gpkg` |
| MN state boundary | `data/raw/boundaries/1382_bdry_state_of_minnesota.gpkg` | 1 MB | `.../download/1382/bdry_state_of_minnesota.gpkg` |
| County Geologic Atlas status (all counties) | `data/raw/atlas/cga_status.{geojson,tsv}` | 3.5 MB | `https://services.arcgis.com/8df8p0NlLFEShl0r/arcgis/rest/services/CGA_Status_WFL1/FeatureServer/4` |
| Atlas archive file index (53 counties, 89 zips) | `data/raw/atlas/listings/*.txt` | small | Built from ZIP central directories by HTTP range reads; no full download |
| Dakota atlas C-57 (full GIS) | `data/raw/atlas/Dakota/` | 401 + 144 MB | UMN Digital Conservancy, hdl 11299/259989 |
| Otter Tail atlas C-55 (GIS data only, selective) | `data/raw/atlas/Otter_Tail/` | 496 MB on disk; 317 MB transferred of a 1.8 GB zip | UMN Digital Conservancy, hdl 11299/256920; 1,265 of 5,677 members (`Quaternary_grids.gdb` not fetched) |
| Otter Tail clips: DEM 10 m, D-03/D-04 30 m | `data/raw/{dem,mgs_statewide}/Otter_Tail/` | 313 + 69 MB | same services as Dakota; extent 244290 5105130 338010 5181720 |
| Pipestone atlas C-59 (full GIS) | `data/raw/atlas/Pipestone/` | 269 MB | UMN Digital Conservancy, hdl 11299/265725 |
| Lidar DEM 10 m clips: Dakota, Pipestone | `data/raw/dem/{Dakota,Pipestone}/dem_10m_r*c*.tif` | ~80 MB | MnTopo 2 m ImageServer `exportImage` (nearest neighbour) |
| Lidar DEM 250 m statewide | `data/raw/dem/state/dem_250m_r*c*.tif` | 23 MB | same |
| Seamless 0.5 m DEM VRT (index only) | `data/raw/dem/seamless_0p5m.vrt` | 18 KB | `https://g46prsaddst01.blob.core.windows.net/mntopo/dem_100k/2nd_Generation_Seamless_Lidar_DEM.vrt` |
| MGS D-04 Bedrock Topography 2025 (statewide 250 m; 30 m pilot clips) | `data/raw/mgs_statewide/{state,Dakota,Pipestone}/d04_*` | ~40 MB | `https://mgs-gispub.mngs.umn.edu/arcgis/rest/services/mosaics/D_04_Minnesota_Bedrock_Topography_2025/ImageServer` |
| MGS D-03 Depth to Bedrock 2025 (same) | `data/raw/mgs_statewide/.../d03_*` | ~40 MB | `.../mosaics/D_03_Depth_to_Bedrock_2025/ImageServer` |
| MGS D-05 Bedrock Geology 2025 (16 layers, ~45k features) | `data/raw/mgs_statewide/vector/d05_layer*/` | ~200 MB GeoJSON | `https://services.arcgis.com/8df8p0NlLFEShl0r/arcgis/rest/services/D_05_Bedrock_Geology_2025/FeatureServer/<n>` |
| MGS D-01 Surficial Geology (124,454 polygons, statewide) | `data/raw/mgs_statewide/vector/d01_surficial/` | 1.3 GB GeoJSON | `.../D_01_Surficial_Geology_WFL1/FeatureServer/0` |

Feature service paging: when the transfer limit is hit, the server returns *fewer* than `resultRecordCount` features. Advance `resultOffset` by the number actually returned, stop only on an empty page, and compare the final total with `returnCountOnly`. All layers here are verified against the server counts.

Not downloaded yet (on purpose):
- **The other 51 atlases (~76 GB).** C: has about 200 GB free. Each atlas's file list is already indexed, so we can pull any county on demand.
- **County Geologic Atlas Part B (DNR hydrogeology).** Optional, and not needed for the model.
- **Hydrography and roads for the base map** (needed at M2). Proposed sources, chosen for their licence terms:
  - **Water: NHD-MN.** The state hosts it at `enterprise.gisdata.mn.gov/aghost/rest/services/us_mn_state_pca/water_national_hydrography_data/FeatureServer`. It's federal public-domain data; acknowledgment is requested.
  - **Not the DNR Hydrography Dataset.** It's authoritative, but its Commons record says "License: None", the same open question as the lidar.
  - **Roads: Census TIGER/Line primary and secondary roads** (federal, public domain). No statewide MnDOT roads layer turned up on the Commons search.

---

## 2. CWI (County Well Index)

**Format.** There are 10 CSV tables joined on `relateid` (`c5ix` = index/header, `c5st` = stratigraphy, `c5c1/c5c2` = construction, `c5wl` = water levels, and others). Files are UTF-8 with a BOM. Some quoted fields contain commas, so use a real CSV parser (awk splitting breaks on them). The same FTP folder also has an Esri FGDB (`NPS_Data.gdb.zip`) with the location points, but we don't need it: `c5ix` already carries `utme`/`utmn`.

**Counts (2026-05-12 release).** 403,867 wells; 2,003,368 stratigraphy intervals; 631 intervals have bottom < top or a non-numeric depth. Public supply wells are excluded (MDH policy). The full set requires an MDH request and isn't needed.

**Coordinates.** `utme`/`utmn` are UTM 15N NAD83 metres. Location quality is in `gcm_code`, *not* `loc_mc`:
- `loc_mc` is "unique well number verification" (how the well's ID was confirmed: address, tag, and so on).
- `gcm_code` distribution: DS1 (screen-digitized at 1:24k, ≤15 m) 164,927; G6O (GPS averaged, ≈15 m) 132,459; A (table-digitized at 1:24k, ±25 m) 75,673; DS2 15,890; SPL 5,691; G6A (≈100 m) 3,294; G3 1,598; UNK 1,480; PQ6 (section-centroid) 347; blank 891.
- **More than 99% of wells in this distribution have field-located coordinates good to roughly 15–25 m.** The readme describes a separate "unlocated" set of computed section centroids, but it is not in `c5ix` here.

**Collar elevation.** `elevation` is in **feet**, with the method in `elev_mc`: T (7.5′ topographic map, ±5 ft) 197,540; L1 (1 m lidar DEM) 152,745; T3 (2-ft county DEM) 19,497; blank 11,039; S (surveyed) 10,689; T2 7,262; T4 (30 m NED) 4,410; L3 665; A (altimeter) 20.
- Decision (as the spec says): **sample our own lidar DEM at each collar.** Keep the CWI value only for QA, and flag wells where |DEM − CWI| exceeds about 3 m for T/T2/T4 methods or about 1 m for L1/S.
- The datum of the CWI elevation isn't stated per record. The older T codes are effectively NGVD29 topo-map elevations; treat that as part of the disagreement budget, not something to correct.
- **Measured agreement**, CWI elevation (ft → m) minus lidar DEM at 10 m nearest cell:

  | county | elev_mc | n | median (m) | MAD (m) | p05 / p95 (m) | \|d\|>3 m |
  |---|---|---|---|---|---|---|
  | Dakota | L1 (lidar) | 4,411 | −0.04 | 0.21 | −0.80 / 0.67 | 0.6% |
  | Dakota | T (topo map) | 3,706 | −0.09 | 0.59 | −2.24 / 2.09 | 5.2% |
  | Dakota | S (surveyed) | 256 | −0.13 | 0.34 | −4.16 / 1.06 | 7.0% |
  | Dakota | T2 | 119 | 0.10 | 1.11 | −3.84 / 2.92 | 10.9% |
  | Pipestone | L1 | 361 | −0.06 | 0.16 | −0.57 / 0.40 | 0.3% |
  | Pipestone | T | 373 | −0.02 | 0.41 | −1.49 / 1.57 | 1.6% |

  No systematic datum offset is visible. Topo-map elevations carry the expected ±5 ft scatter. "Surveyed" has a surprisingly heavy tail, possibly measured at the casing top rather than the ground.
  - **399 Dakota wells fell on NoData DEM cells.** The ImageServer output has NoData patches along the east (Mississippi River) side. Check this against the COG before trusting the image service for coverage.

**Depths.** `c5st.depth_top` and `depth_bot` are **feet below land surface**. `c5ix.depth2bdrk` is feet. Everything gets converted to metres and elevations at ingest.

**Stratigraphy interpretation.** `strat_src` = MGS for 359,134 wells. `strat_mc` (interpretation method) = Q, meaning "geologic study 1:24k–1:100k", for 346,014 wells. Other methods: D (driller's log only) 5,292, B (geophysical log) 3,032, and small counts of core/cuttings codes.

### Biggest spec correction: CWI Quaternary codes are lithology, not formations

The `c5st.strat` codes are 4 characters (620 distinct), with the first character giving age (Q, R, O, C, P, K, …).
- **Bedrock codes are formations.** Examples: `OPDC` Prairie du Chien Gp, `OSTP` St. Peter Ss, `CJDN` Jordan Ss, `CSTL` St. Lawrence, `CTCG` Tunnel City, `PEBI` Biwabik Fm, `PESX` Sioux Quartzite, `KRET` Cretaceous. These map directly to a bedrock column.
- **Quaternary codes are texture plus colour (plus a calcareous flag), not glacial units.** Examples: `QCUG` = clay, gray; `QFUB` = sand, brown; `QTUU` = till; `QHUB` = sand+larger, brown; `QPUB` = pebbly sand/silt/clay, brown. The 3rd character is almost always `U` (undifferentiated). The handful of non-`U` codes encode calcareous or sorting, not formations.
- `c5st.stratcode_gen` (till / sand / gravel / bdrk / fill / clay / peat …) is a cleaner grouping of the same information.

**So spec §7 ("group CWI codes into atlas units, e.g. upper till, lower till") is not directly possible.** The atlas Quaternary units (e.g. Dakota's ~60 units such as `csm`, `hnd`, `nm`) come from MGS geologists correlating texture, colour, provenance, and depth. Those per-well unit picks are **not** distributed: not in CWI, and not in the atlas GeoPackages either. Proposed adjustment:
1. **Bedrock top:** from CWI (`depth2bdrk`, first bedrock interval). This is strong data: 6,226 wells reach bedrock in Dakota.
2. **Bedrock formations:** a real layer-cake with pinch-outs and erosional truncation by buried valleys, built from formation-coded intervals.
3. **Quaternary:** a coarse/fine (aquifer/aquitard) texture model from `stratcode_gen`, using indicator interpolation for P(coarse) and presented as probability (matches spec §13 on lenticular sands). Optionally split by colour (brown = oxidized/upper vs gray = unoxidized/lower) as a weak upper/lower proxy.
4. **Atlas Quaternary unit grids are used only as a validation reference,** never as model input.

---

## 3. County Geologic Atlases

**Status layer** (`cga_status.tsv`, field `stat_parta`):

| code | meaning | counties |
|---|---|---|
| 7 | complete, PDF + GIS with sand model | 42 |
| 4 | complete, PDF + GIS | 12 |
| 6 | complete, PDF only | 4 (some also have a newer atlas) |
| 3 | in progress | 25 |
| 2 | being updated | 2 |
| 1 | no atlas | 7 |

The layer has 92 rows for 87 counties. Hennepin, Olmsted, Washington, and Winona have both an old and a new atlas; use the highest-numbered (newest) one.

**Where the GIS is.** Each atlas item in the UMN Digital Conservancy (DSpace 7). The REST API works without auth:
- `GET /server/api/pid/find?id=hdl:11299/<n>` returns the item.
- `GET /server/api/core/items/<uuid>/bundles?embed=bitstreams` lists the files.
- `GET /server/api/core/bitstreams/<uuid>/content` downloads (supports HTTP Range).
- `purl.umn.edu/<n>` links resolve to handle `11299/<n>`.

**Formats vary by era** (from the ZIP listings):
- C-7 to C-16 (1990s): ArcInfo `.e00` interchange plus converted shapefiles. Vector only, no Quaternary model grids.
- C-18 to C-39: shapefiles plus **ArcInfo binary grids** (`hdr.adf`) and some GeoTIFFs.
- C-40 onward: **Esri File Geodatabase only**, rasters stored inside the FGDB.
- **Exceptions: Dakota C-57 and Pipestone C-59 also ship GeoPackages.**

**GeoPackage rasters are 8-bit PNG tiles** (gray+alpha or RGBA, 30 m). They are quantized display images, not elevation values, and **must not be used as numbers.** The float rasters exist only in the FGDBs (e.g. `Quaternary_grids.gdb`, `Bedrock_topography.gdb`). GeoPackage **vectors** are real data: geology polygons, contours, sinkholes, `Cross_section_lines`, and `Stratigraphy_polygons` (cross-section polygons with a `unit` field, in section distance/elevation coordinates, srs −1).

**What Dakota C-57 contains (the model of a modern atlas):**
- `Quaternary_grids`: about 60 units × {top, base, thck, depth} at 30 m.
- `Quaternary_stratigraphy`: 6+ published cross-sections A–F as polygons; `CWI_lixpys_*` and `QDI_lixpys_*` are well sticks projected onto the sections (39,704 and 10,406 records).
- `Database`: Wells (11,545), Quaternary_data_points (1,547), geophysics, cuttings, core; base layers (roads, rail, streams, lakes, municipal boundaries).
- `Bedrock_topography`: polygons, contours, raster; `Sand_distribution_model`: stacked sands; `Surficial_geology`, `Bedrock_geology`.
- Coordinate system: EPSG:26915 throughout, except one layer in EPSG:102039 and section layers in local coordinates.

**Validation opportunity:** the published MGS cross-sections are an expert "answer key." We can render our section along the same `Cross_section_lines` and score unit/texture agreement cell by cell.

**Reading FGDB and ArcInfo grids** needs GDAL (OpenFileGDB raster support needs GDAL ≥ 3.7; ArcInfo grids use the AIG driver). **Decided 2026-12-02:** `ingest convert <County>` runs the pinned image `ghcr.io/osgeo/gdal:ubuntu-small-3.13.2` in throwaway containers (`docker run --rm`; raw data mounted read-only). Rasters become DEFLATE-tiled GeoTIFF and vector layers become GeoJSON. Output goes to `data/derived/atlas/<County>/<gdb>/`, with SHA-256 values and the exact options in `conversion.json`. Annotation (map label) layers are skipped.

**Conversion results (2026-12-02):**
- Dakota: 116 files, 44 of them rasters, 337 MB.
- Otter Tail: 149 files, 2 rasters, 1.1 GB.
- **The conversion is lossless.** GDAL's pixel checksums match between source and output (Otter Tail bedrock topography 28632 = 28632; Dakota `ostp_top` 23596 = 23596), with identical origin and cell size.
- **Most of Otter Tail's size is sand-thickness contour lines** (`Sand_distribution_model/*_thick.geojson`, up to 128 MB each). They're validation-only; simplify or drop them when building packages.
- **Layers with no CRS were copied as-is,** with a `<file>.local-crs` marker and `"crs": "none"` in `conversion.json`:
  - The cross-section layers (`Stratigraphy_polygons`, profiles, well sticks), which use (distance along section, elevation) coordinates.
  - Two Dakota surficial layers, `Pitted_outwash` and `Thin_till_over_outwash`. That's unexpected for map layers. **TODO:** check whether they line up with UTM coordinates anyway.
- Otter Tail's plate 4 cross-section polygons (`strat_poly_*`) *do* carry a CRS. **TODO (M5):** check whether they're truly in map space or drawn in section space with a nominal CRS.

**Atlas raster facts (checked with gdalinfo, 2026-12-02):**
- All grids are EPSG:26915 with ~30 m cells, Float32, NoData = 3.4e38.
- **Values are elevations in feet** (Dakota bedrock topography: 333–1,044; Otter Tail: 580–1,311), like D-03/D-04.
- Dakota `Bedrock_topography_raster` has slightly irregular cells (29.985 × 29.995 m) and a non-round origin. Every other grid uses an exact 30 m grid on 30 m multiples, so resample deliberately and never assume alignment.
- Otter Tail `Bedrock_topography_raster` is 2979 × 2486 cells, 100% valid. The Dakota grids are 64% valid, because they're masked to the county.
- **Dakota `Bedrock_surfaces.zip` → `Bedrock_surfaces.gdb`** holds `*_top/_base/_thck` grids for 13 units, plus `opdc_thick` (Prairie du Chien, thickness only). By CWI code: odcr Decorah, opgw Platteville, ogcm Glenwood, ostp St. Peter, opsh Shakopee, opod Oneota, cjdn Jordan, cstl St. Lawrence, ctcg Tunnel City, cwoc Wonewoc, cecr Eau Claire, cmts Mt. Simon, and `cp`. **TODO:** identify `cp` from the atlas metadata (possibly a Cambrian–Precambrian unit). This is the expert answer key for the M5 full-column model.

---

## 4. Lidar DEM

- The 0.5 m seamless DEM is 33 BigTIFF COGs (`dem_<col>_<row>_m.tif`, about 100 km blocks, 64–111 GB each) on Azure blob storage. The VRT above indexes them.
- CRS: **NAD83(2011) / UTM 15N + NAVD88 height (EPSG:6344 + 5703)**, metres. This matches our processing CRS. Note the realization: NAD83(2011), whereas CWI is NAD83 (unspecified realization). The difference is under 1–2 m, which is negligible against 15 m well location accuracy.
- COG structure (read from the header of `dem_6_52_m.tif`): 512×512 tiles, **LZW** (compression 5), no predictor, F32, GDAL NoData tag, `LAYOUT=IFDS_BEFORE_DATA`, and **7 overviews (1, 2, 4, 8, 16, 32, 64 m)**.
  - All of this is readable in pure Rust: range requests, BigTIFF IFD parsing, and LZW via the `weezl` crate.
  - **Plan: `ingest` clips per county straight from the COGs at the needed overview level. No GDAL, no image server.**
- The ImageServer (`.../MnTopo/Gen_2_2M_DEM/ImageServer/exportImage`) works for quick clips but has quirks:
  - It returns HTTP 500 for requests above roughly 30–40 MB. Tiling at ≤1800 px works.
  - **Bilinear resampling smears the source NoData (~3.4e38) into neighbouring cells,** so always request `interpolation=RSP_NearestNeighbor`.
  - Output TIFFs are **sparse-tiled**: all-NoData 128×128 tiles have byte count 0. The Rust `tiff` crate (0.9) doesn't handle that and reads those tiles from file offset 0, giving garbage. GDAL handles it. Any reader we write must treat zero-length tiles as NoData.
- 1 m and 2 m seamless products are also listed on the Commons (STAC: `https://stacbrowser.gis.data.mn.gov/collections/minnesota-virtual-raster-tile/`).
- Sanity checks: Dakota 10 m is 183–375 m (Mississippi/Minnesota River valleys to uplands). Pipestone is 461–608 m.

---

## 5. MGS statewide rasters (D-03, D-04)

- 30 m F32, EPSG:26915. **Values are in feet** (Dakota bedrock surface median 841 ft ≈ 256 m; D-04 goes negative beneath Lake Superior). They have the same ImageServer quirks as the DEM.
- D-04 Bedrock Topography 2025 is an MGS interpretation, used **for validation only** (our bedrock surface must be built from wells).
  - It also gives a statewide context surface for counties we don't model. If we show it, label it as MGS's model, not ours.

---

## 6. County boundaries

- GeoPackage, 87 features, fields `CO_NAME, CO_FIPS, CO_CODE, CO_GNIS`.
- **Stored in EPSG:3857 (Web Mercator)**, so it must be reprojected to UTM 15N at ingest.
- CWI `county_c` uses MN's alphabetical 1–87 code (e.g. 19 = Dakota, 43 = McLeod, 44 = Mahnomen, 69 = St. Louis), **not** FIPS (Dakota FIPS = 27037). Codes 91–99 are out-of-state, with a handful of wells.
- The Android SDK's `sqlite3` build (on PATH here) lacks the R-tree module. Irrelevant to the app, but avoid relying on R-tree tables in ad-hoc probing.

---

## 7. Licenses and attribution (Phase 0 task 4)

| Dataset | Terms found | Action |
|---|---|---|
| CWI | Free download. No license text in the distribution. MGS Open Data: "no restrictions… Please reference the Minnesota Geological Survey." | Attribute "Minnesota Geological Survey, County Well Index (CWI), <update date>". State that public supply wells are excluded. |
| County Geologic Atlases | Conservancy deposit license grants UMN distribution rights. No explicit end-user license. MGS publications; citation expected. | Cite each atlas (e.g. "Steenberg, J.R., et al., C-57 Geologic Atlas of Dakota County, MGS"). Use for validation and context. |
| MGS D-03/D-04/D-05/D-01 | "There are no restrictions with the use of this data. Please reference the Minnesota Geological Survey." | Attribute MGS. |
| Lidar DEM (MnGeo/MnTopo) | Commons: "See Disclaimer field." No specific license (as the spec anticipated). Public state data. | Attribute "Minnesota IT Services / MnGeo, Statewide Seamless Lidar DEM (2nd generation, 2021–2024)". **TODO: email gisinfo.mngeo@state.mn.us to confirm.** |
| County boundaries | "Best suited for general reference only." | Attribute MnGeo / Minnesota Geospatial Commons. |

---

## 8. Pilot county assessment (Phase 0 tasks 1 and 5)

Wells per county, top by wells reaching bedrock. `wells_quat_coded` means at least one Q-coded interval. Full table: `data/probe/county_assessment_h.tsv`.

| county | wells | wells reaching bedrock | atlas | atlas GIS formats |
|---|---|---|---|---|
| St. Louis | 34,260 | 19,667 | C-51 (7) | FGDB |
| Washington | 15,014 | 10,067 | C-39 (7) | FGDB, shp, ArcInfo grid, tif |
| Anoka | 24,955 | 9,990 | C-27 (7) | FGDB, shp, ArcInfo grid, tif |
| Hennepin | 20,623 | 9,431 | C-45 (7) | FGDB |
| Itasca | 17,635 | 7,796 | in progress | none |
| **Dakota** | 8,901 | 6,226 | **C-57 (7)** | **GeoPackage** + FGDB |
| Otter Tail | 14,393 | 5,312 | C-55 (7) | FGDB |
| Olmsted | 7,121 | 3,973 | C-49 (7) | FGDB |
| Pipestone | 757 | 579 | C-59 (7) | GeoPackage + FGDB |

Bedrock formation coding in the two downloaded pilots (count of coded intervals):
- **Dakota:** OPDC 5,495; OSTP 2,699; CJDN 2,528; OPVL 392; CSTL 354; OGWD 313; CTLR 289; … This is a classic Paleozoic layer-cake with deep buried bedrock valleys, which makes an ideal showcase.
- **Pipestone:** PESX (Sioux Quartzite) 254; KRET 27. Sparse and nearly a single bedrock unit, so a **weak pilot.**

**Recommendation:**
- **Pilot 1 = Dakota.** Dense wells, a strong formation column, GeoPackage vectors and cross-sections readable without GDAL, and recent (2024) MGS products.
- **Pilot 2 = Hennepin** (adjacent, so later multi-county stitching is possible; same bedrock column; 20k wells) **or Otter Tail** (contrasting thick-drift setting; few wells reach bedrock). Both are FGDB-only. Pipestone is the fallback if we want to avoid GDAL entirely.

---

## 9. Open questions and next steps

1. **Decided 2026-12-02:** the owner approved GDAL for one-time extraction only, run through Docker (the official `ghcr.io/osgeo/gdal` image with `gdal_translate`). It converts the atlas FGDB and ArcInfo grids to GeoTIFF, which `ingest` then reads in pure Rust. No crate links GDAL, and there is no local install. The owner considered and dropped a pure-Rust FGDB raster reader: demand is low and GDAL covers the need. Revisit only if the web build needs to read `.gdb` files in the browser. As of 2026-12-02, `geonative-filegdb` 0.4.0 reads vectors only, and no ArcInfo binary-grid crate exists.
2. ~~Confirm the Quaternary modelling change in §2.~~ **Decided 2026-12-02:** the owner accepted the texture/probability model. Dakota is confirmed as pilot 1, and Otter Tail as pilot 2 (atlas C-55, FGDB only, 1.8 GB zip; 14,393 wells, 5,312 reaching bedrock).
3. Lidar licence: the owner is emailing MnGeo (draft written 2026-12-02). This blocks only the public web release (M6).
4. ~~Turn the probe scripts into `ingest fetch`.~~ Done 2026-12-02 (§1a).
5. Base map: NHD-MN and TIGER/Line proposed (§1). Fetch at M2.
