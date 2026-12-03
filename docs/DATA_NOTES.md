# Data Notes

Findings from Phase 0 (data acquisition and assessment), started 2026-12-01.
The first downloads were made by hand-run scripts. Since 2026-12-02, `ingest fetch` reproduces them (§1a); the URLs and request parameters below are what it implements.

Everything lives in `data/raw/` (not version-controlled). Provenance is in `data/manifest.json`.

## 1a. Reproducing the downloads

```text
cargo run --release -p ingest -- fetch all        # statewide sources + pilot counties (Dakota, Otter Tail)
cargo run --release -p ingest -- fetch statewide --only cwi,surficial-geology
cargo run --release -p ingest -- fetch county "Otter Tail" [--quaternary-grids | --atlas-all]
cargo run --release -p ingest -- fetch county Olmsted --no-atlas   # clips only; surficial geology from D-01 (§13)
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
- **Hydrography and roads for the base map.** Fetched at M7 (§12). The sources, chosen for their licence terms:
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
  - **399 Dakota wells fell on NoData DEM cells.** Resolved: the 2nd-generation lidar doesn't cover south-east Dakota yet, and the 1st-generation DEM now fills it (§4). No in-county well needs the CWI elevation any more.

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
- **The 2nd-generation DEM has real gaps (found 2026-12-02).** South-east Dakota County (about 16% of the package extent, stepped rectangular blocks) is NoData in the ImageServer, and `gdallocationinfo` on the seamless COG VRT returns −999999 there too. The gen-2 collection hasn't covered it yet; this is not an ImageServer artifact. These were the "399 Dakota wells on NoData" in §2.
  - **Fix:** `fetch county` also clips the **1st-generation** lidar DEM (`MnTopo/1st_Generation_DEM_Data/ImageServer`, 2008–2012, statewide, F32 metres, EPSG:26915) as `dem1_10m`, and `build` fills gen-2 NoData cells from it.
  - Where both exist, gen-2 − gen-1 has median |d| 0.21 m and p95 1.84 m in Dakota, and 0.20 m and 1.00 m in Otter Tail. That's real terrain change between collections plus collection differences; it's acceptable for filling, and `meta.json` records it.
  - After filling, both pilot counties have 100% DEM coverage. The only remaining NoData is the part of Dakota's buffer that lies in Wisconsin.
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
| NHD (rivers, lakes) | Federal, public domain; acknowledgment requested. Served by MPCA. | Attribute "U.S. Geological Survey, National Hydrography Dataset (via the Minnesota Pollution Control Agency)". |
| TIGER/Line roads | Federal, public domain. | Attribute "U.S. Census Bureau, TIGER/Line". |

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
3. Lidar licence: the owner is emailing MnGeo (draft in `docs/email_mngeo_lidar.md`, covers both DEM generations). This blocks only the public web release (M6). The 1st-generation DEM (§4) comes from the same publisher, so the same email should cover it.
4. ~~Turn the probe scripts into `ingest fetch`.~~ Done 2026-12-02 (§1a).
5. Base map: NHD-MN and TIGER/Line proposed (§1). **Not fetched at M2 (2026-12-03):** the M2 map is hillshade, county lines and a water fill for lakes the DEM leaves empty (§11), which meets the M2 criteria; rivers and roads are still wanted for orientation. **Decided 2026-12-03:** the owner agreed to add them in M7 (polish). **Done in M7 (2026-12-03):** see §12.
6. ~~M1 mapping review.~~ **Done 2026-12-03:** the owner reviewed both mappings; packages rebuilt and both pilots pruned (3.76 GB freed).
7. For M5: the atlas Cambrian tops below the Jordan (Tunnel City, Wonewoc, Eau Claire, Mt. Simon) sit 2–5 m *below* our CWI picks, compared with about 0.4 m for the units above (§10). Find out why (different contact definitions? geophysical picks?) before scoring against them.
8. ~~Use wells that end in sediment.~~ **Done in M5 (2026-12-03):** as truncated-normal pseudo-observations; the constrained bedrock surface is baked next to the tops-only one and offered in the app (docs/VALIDATION.md, docs/METHOD.md). Before that: Fitted to the tops alone, every method violates about 16% of Dakota's 5,075 such constraints, by a median of about 5 m (docs/VALIDATION.md). Otter Tail has 15,375 of them against only 69 clean bedrock tops, so its bedrock model depends on using them.

---

## 10. County packages (M1, 2026-12-02)

```text
cargo run --release -p ingest -- mapping Dakota       # draft data/mappings/Dakota.toml (review it)
cargo run --release -p ingest -- build                # pilots -> data/processed/<County>/ + manifest.json
cargo run --release -p ingest -- prune Dakota --dry-run
```

**Layout and format.** The layout is in `crates/geo-core/src/package.rs`, which both `ingest` and the app use.
- Binaries share a 16-byte header (magic, kind, format version, body length) and a pure-Rust zstd body (`ruzstd`, so the browser can decode it). Columns are length-prefixed little-endian arrays, struct-of-arrays as spec §6 asks.
- Horizontal coordinates are `f32` metres relative to `meta.origin`. Elevations are absolute NAVD88 metres, and depths are metres below the collar.
- Every decoder checks column lengths, dictionary indices and ranges, and rejects trailing bytes. Round-trip tests cover each kind.

**DEM (`dem.bin`).**
- A 10 m pyramid that halves until the grid fits in 512 cells, in 256² tiles compressed individually so the app can decode only the tiles it shows.
- Heights are quantized per tile (min plus step).
- Prediction uses JPEG-LS's median edge detector; residuals are zigzag-coded and byte-planed, then zstd-compressed.
- **Quantum 5 cm** (max error 2.5 cm). Measured on Otter Tail level 0:

  | step | size | bits per cell |
  |---|---|---|
  | 1 cm | 83.8 MB | 9.3 |
  | 2 cm | 76.2 MB | 8.5 |
  | 5 cm | 65.0 MB | 7.2 |
  | 10 cm | 58.8 MB | 6.6 |

- The bits are real information, not a weak coder: ruzstd entropy-codes a 4-bit source at 4.13 bits (DEFLATE: 4.57). Nearest-neighbour 10 m samples of 2 m lidar keep ±0.3–0.5 m of micro-relief, so steps finer than lidar's own ~5–10 cm accuracy just encode noise.
- Web size budgets are M6's job. Lazy per-tile loading matters more there than the step size.

**Wells, intervals, picks.**
- Wells are those inside the package extent (county + 3 km) from any county, flagged `IN_COUNTY`, so the model has support at the edges.
- **Collar:** our DEM, bilinear, at the well. CWI is used only as a fallback and for the `ELEV_DISAGREE` flag (tolerances from §2).
- **Total depth** is the deeper of `depth_drll` and `depth_comp`. Logs run to the drilled depth even when the well was backfilled; using the completed depth wrongly flagged 1,281 Dakota intervals.
- Each interval keeps its CWI code, lithology and driller's description. It gets a `material` (none, coarse, fine, organic, fill, sediment, bedrock) and, for bedrock, a column unit. A code spanning two formations (e.g. OSPC) stores both an upper and a lower unit.
- **Pick rules** (`build.rs`, `well_picks`, unit-tested):
  - **Bedrock top** = top of the first bedrock interval.
  - **Formation top** = each change to a different known unit going down. A combined-code interval gives only its upper unit's top.
  - **`Below` picks** are censored constraints: if bedrock isn't reached, the bedrock top is below the deepest known sediment; if the well ends in unit U, the next unit's top is below the well bottom.
  - **Flags:**
    - `CONTACT_UNCERTAIN`: no record, a gap, or unknown-formation rock directly above.
    - `OUT_OF_ORDER`: an older unit above a younger one.
    - The well's location, elevation and driller-only flags are copied onto its picks.
  - "Clean" = no flag.
- The mapping file (`data/mappings/<County>.toml`, committed) lists every code seen in the extent's logs, with counts and meanings, and assigns each to a material or unit.
  - Defaults come from CWI Appendix C.2 plus 30 newer member codes from the current online list (`str_code.txt`), e.g. OPMI Platteville/Mifflin and OSTN St. Peter/Tonti.
  - Quaternary codes decode by their texture letter: F/G/H/R/N → coarse; C/I/J/L/W/P/T → fine; S → organic; B/U → sediment (texture unknown).
  - The draft is marked `reviewed = false`, and `prune` refuses to delete raw data behind a package built from an unreviewed mapping.

**Geology (`geology.bin`).** These are the atlas surficial polygons:
- simplified with Douglas–Peucker at 2 m;
- triangulated with earcut;
- stored with the county outline (5 m).

Polygons whose triangles miss more than 1% of their area are counted in QA: 3 per pilot.

**Reference grids (`reference/*.bin`).** These are for validation only, so the app doesn't load them by default.
- **Bedrock surfaces:** MGS D-04 bedrock topography, the atlas bedrock topography and the atlas depth to bedrock.
- **Formation tops:** for Dakota, the 13 `Bedrock_surfaces` formation tops.
- **Processing:** converted feet → metres and resampled (bilinear) to a 30 m grid aligned with the extent. This also handles the irregular Dakota grid (§3).

With these in the package, `prune` can delete `derived/` without losing the M3/M5 answer keys.

**Results (2026-12-02).**

| | Dakota | Otter Tail |
|---|---|---|
| wells in extent (in county) | 18,725 (8,901) | 16,335 (14,393) |
| with interpreted logs / reaching bedrock | 17,298 / 11,813 | 16,080 / **78** |
| intervals (unmapped codes) | 79,385 (0) | 86,564 (0) |
| bedrock-top picks: top (clean) / below | 11,813 (10,935) / 5,485 | 78 (69) / **16,002** |
| our bedrock top ≠ CWI `depth2bdrk` by > 0.5 m | 101 | 4 |
| collars disagreeing with the DEM | 996 | 641 |
| package (dem / wells+intervals+picks / geology) | 46.1 MB (42.2 / 1.9 / 1.9) | 109.2 MB (90.3 / 1.4 / 17.5) |
| reference grids | 16, 18.7 MB | 3, 18.9 MB |
| build time | ~4 s | ~7 s |

Otter Tail is the censored-data case: 99.5% of its bedrock information is "the top is deeper than X". The M3/M5 models must use `Below` picks as inequality constraints, not drop them.

**End-to-end check: clean picks vs published surfaces** (pick − reference at the well, metres). The atlas surfaces were drawn from largely the same wells, so this checks our pipeline (coordinates, collars, feet → metres, resampling), not the model.

| unit | reference | n | median | MAD | p90 \|d\| |
|---|---|---|---|---|---|
| bedrock top | Dakota atlas | 5,408 | +0.41 | 1.66 | 4.73 |
| bedrock top | MGS D-04 (statewide) | 10,935 | +0.72 | 2.52 | 9.12 |
| Prairie du Chien | atlas `opsh_top` | 3,774 | +0.35 | 1.55 | 4.79 |
| St. Peter | atlas | 1,921 | +0.44 | 1.79 | 4.89 |
| Jordan | atlas | 1,990 | +0.32 | 1.70 | 4.76 |
| Platteville–Glenwood | atlas | 507 | +0.70 | 1.43 | 3.79 |
| Tunnel City | atlas | 302 | +2.85 | 2.39 | 7.52 |
| Mt. Simon | atlas | 45 | +5.25 | 2.99 | 11.43 |
| bedrock top | Otter Tail atlas | 66 | +3.47 | 3.60 | 11.07 |

The upper units agree to about 0.4 m, which confirms the chain. The deeper Cambrian offsets are §9 item 7. Otter Tail's handful of bedrock wells sit about 3.5 m above the atlas surface, which was also drawn from other data (geophysics, sand-and-gravel pits).

**Baked surfaces (M4, 2026-12-03).** `ingest bake` adds `surfaces/bedrock_depth.bin` and `surfaces/bedrock_depth_sd.bin` (100 m, 0.6 MB for Dakota and 1.0 MB for Otter Tail), lists them in `meta.json` `files` (so `verify` and `prune` hash them) and describes them in `meta.json` `surfaces`. It needs only the package, so it works on pruned counties. `ingest build` runs it after each county.

**Disk.** A package is about 4% of the raw and converted data behind it: Dakota's 65 MB (with references) against 1,382 MB for `prune`. The statewide bulk (CWI tables, MGS vector layers) adds 2.4 GB, freed by `prune --statewide`.

---

## 11. State base map (M2, 2026-12-03)

`ingest build --state` writes `data/processed/state/`: a 250 m terrain pyramid (`dem.bin`), the 87 county polygons triangulated (`counties.bin`, a `Geology` whose units are the counties) and `meta.json`. In all, 5.4 MB. The app's state view draws it before any county is loaded. `ingest build` (with or without county names) rebuilds it too.

**Source.** 2nd-generation lidar via the ImageServer at 250 m nearest-neighbour (`raw/dem/state/dem_250m`), with gaps filled from the 1st generation at the same grid (`dem1_250m`, newly fetched by `fetch statewide --only state-rasters`, about 17 MB).

**The 2nd-generation 250 m clip has pits.** These are single cells 200–400 m below their neighbours, scattered over the eastern half of the state. Most likely a nearest-neighbour sample landing on one bad pixel in the service's overviews; the 10 m county clips don't show it (§10 RefChecks).

- **Despiking:** 2,667 cells were replaced by their 8-neighbour median. A cell is a spike when it lies more than 100 m below that median; at 250 m no real step is that deep (a unit test keeps a 60 m one-cell gorge).
- **Cross-generation check:** in 391 more cells, in small clusters, the two generations differ by more than 100 m. In all 391 the 2nd generation was the lower one, so the build keeps the higher value.
- **What's left:** after both steps, 11 cells inside Minnesota are below 170 m: 9 on Cook County's Lake Superior shoreline (lake bathymetry, about 121 m) and 2 in Pine County (157 m).

**Clipping and colour.**
- Terrain beyond the state line plus 2 cells (scattered clips of the Dakotas, Wisconsin and Canada) is set to NoData: 101,876 cells.
- The colour-ramp range is taken from Minnesota cells only, 0.1% trimmed at each end: **199–605 m**.
- Coverage inside Minnesota is 99.78%. The remaining NoData is large lakes (Mille Lacs, Leech, and others), which the app draws as water.

**County view.** The county DEMs need none of this: their lakes are hydro-flattened surfaces with data, and their RefChecks (§10) agree with the atlas.

## 12. Rivers, lakes and roads (M7, 2026-12-03)

`fetch statewide --only basemap` downloads five layers into `raw/basemap/` (48 MB of GeoJSON in 34 pages). Each request is filtered on the server and generalised to 10 m (`maxAllowableOffset`), and the filter is part of the manifest record, so changing it refetches.

| Layer | Source | Filter |
|---|---|---|
| `nhd_rivers` | NHD flowlines (MPCA FeatureServer layer 5) | `gnis_name LIKE '%River%'` |
| `nhd_lakes` | NHD waterbodies (layer 14) | lakes and reservoirs (`ftype` 390, 436) over 5 ha |
| `nhd_river_areas` | NHD areas (layer 16) | wide rivers mapped as polygons (`ftype` 460) |
| `tiger_primary_roads` | TIGERweb Transportation layer 2 | the state's bounding box |
| `tiger_secondary_roads` | TIGERweb Transportation layer 6 | the state's bounding box |

**Why a name filter for rivers.** Unfiltered, the flowline layer is 372,946 features (about 690 MB): every ditch and unnamed creek. Named rivers are about 32,000, which is what a base map needs for orientation.

`ingest basemap` packs them into `basemap/lines.bin` (rivers and roads, a `Lines` section) and `basemap/water.bin` (lakes and river areas, a `Geology` with units lake and river) for the state and for each county. It reads only `raw/basemap/` and the built package, so it works on pruned counties.

| | State | County |
|---|---|---|
| Line simplification | 100 m (rivers, primary roads), 150 m (secondary roads) | 5 m |
| Polygon simplification | 100 m, islands dropped | 5 m, islands kept |
| Kept | rivers whose named length in Minnesota is ≥ 40 km; lakes ≥ 10 km²; river areas ≥ 2 km²; only features touching Minnesota | everything inside the county extent |
| Size | 1.4 MB | 0.3 MB (Dakota), 0.7 MB (Otter Tail) |

The first state build was 6.5 MB, over the 8 MB state-view budget once the terrain is counted. The thresholds above bring it to 1.4 MB. The package's `meta.json` lists the files, the sources and the two attribution lines, and the Data and model panel in the app shows them.

**Known gap.** Streams without "River" in their name, such as named creeks, are not drawn.

---

## 13. More counties (2026-12-03)

The pipeline ran on the other 51 counties whose atlas GIS is out (status 7 or 4 in the atlas status layer). **47 were added, so 49 counties are ready in all.** Four were left out (below). Ramsey and Scott have no finished atlas GIS and were not attempted.

**How the new counties differ from the pilots:**

- **No atlas downloads.** `fetch county <name> --no-atlas` fetches only the lidar and D-03/D-04 clips, about 300 MB per county. The atlases would have been about 76 GB across roughly 50 different layouts (FGDB, e00, shapefiles, ArcInfo grids), for two things the package can get elsewhere:
  - **Surficial geology.** It comes from the statewide MGS D-01 layer (§1) instead of each atlas's own layer. `ingest` clips it once per county to `derived/d01/<Slug>.geojson`, keeping every polygon that touches the package extent and only the fields `MapUnit`, `Description` and `lithology`. The mapping selects it with `layer = "statewide/d01_surficial"`. The clip is kept after `prune`, so a rebuild doesn't need the 1.3 GB statewide layer again. Geology files come out at 2–11 MB, within the pilots' range (Dakota 1.9 MB, Otter Tail 17 MB).
  - **Validation references.** The only reference is the statewide D-04 bedrock grid. The atlas's own bedrock surfaces are not used.
- **Mappings accepted on automated checks, not reviewed by hand.** This was the owner's decision, made on 2026-12-03. `ingest mapping` drafts each mapping as before. A mapping is marked `reviewed = true` only if all three of these pass:
  1. unrecognised codes cover at most 1% of the logged intervals;
  2. bedrock picks agree with D-04: median of (pick − D-04) within ±5 m, and MAD at most 10 m;
  3. the bedrock model's blocked-CV 95% band covers 80–99% of held-out tops.

  The mapping's header records the numbers. Every county that was added had no unrecognised codes. The batch driver was a throwaway shell script that ran `fetch`, `mapping`, `build`, `basemap` and `prune` with these checks in between.
- **Defaults.** With no county named, `build`, `bake` and `basemap` now run on every county with a mapping, not only the pilots. With no county named, the `validate` binary runs on every built package.

**Left out: too few wells reach bedrock.** Each mapping file has an `exclude = "<reason>"` line, so `build` refuses the county and the default runs skip it. The root manifest gives the county the status `too_few_wells` with that reason, and the app's county picker shows it. `prune` deletes everything else for an excluded county, including the package.

| County | Clean bedrock tops in the extent | Wells in the county | What happened |
|---|---|---|---|
| Hubbard | 15 | 7,380 | the bake stopped ("only 15 clean bedrock tops") |
| Becker | 22 | 6,033 | 95% band covered 100% of held-out tops, a figure 22 points can't support |
| Wadena | 44 | 2,334 | 95% band covered only 68% |
| Lincoln | 49 | 575 | 95% band covered only 61% |

Here the drift is thick and the wells are shallow, as in Otter Tail. A bedrock model there would have to lean on the wells that stop in sediment (the constrained surface, §9 item 8). That hasn't been tried.

**Results for the added counties.** Columns:
- **Tops:** clean bedrock tops in the package extent.
- **RMSE** and **95% band:** spatially blocked cross-validation of the bedrock surface (ordinary kriging, tops only).
- **D-04:** median and MAD of (our pick − D-04), in metres.

| County | Tops | RMSE (m) | 95% band | D-04 median / MAD (m) |
|---|---|---|---|---|
| Aitkin | 2447 | 12.36 | 86% | 2.29 / 2.93 |
| Anoka | 14157 | 13.68 | 92% | 2.22 / 3.51 |
| Benton | 879 | 9.39 | 92% | 1.39 / 2.74 |
| Blue Earth | 2172 | 18.21 | 95% | 1.10 / 3.22 |
| Brown | 1078 | 18.84 | 89% | 1.97 / 3.86 |
| Carlton | 1546 | 13.94 | 85% | 1.48 / 3.47 |
| Carver | 3533 | 18.35 | 87% | 1.04 / 2.90 |
| Cass | 2154 | 18.55 | 81% | 2.06 / 3.48 |
| Chisago | 3181 | 16.63 | 90% | 1.78 / 3.55 |
| Clay | 221 | 15.33 | 90% | 2.77 / 3.48 |
| Cook | 2265 | 8.19 | 92% | 0.71 / 3.54 |
| Crow Wing | 2038 | 15.62 | 88% | 1.96 / 3.71 |
| Dodge | 1546 | 10.68 | 92% | 0.86 / 1.91 |
| Fillmore | 2113 | 7.32 | 93% | 2.32 / 4.97 |
| Goodhue | 4215 | 20.91 | 93% | 0.88 / 2.90 |
| Hennepin | 12320 | 15.28 | 92% | 1.66 / 2.91 |
| Houston | 1135 | 13.34 | 95% | -0.48 / 6.53 |
| Isanti | 2985 | 12.49 | 91% | 1.41 / 2.78 |
| Kanabec | 1434 | 10.47 | 90% | 1.59 / 3.27 |
| Kandiyohi | 280 | 17.82 | 94% | 0.86 / 1.89 |
| Lac Qui Parle | 697 | 13.18 | 95% | 0.86 / 2.15 |
| Lake | 3011 | 7.25 | 89% | 0.71 / 2.70 |
| McLeod | 104 | 18.75 | 92% | 1.99 / 3.26 |
| Meeker | 266 | 16.98 | 88% | 2.29 / 3.66 |
| Morrison | 1018 | 13.15 | 90% | 2.89 / 3.52 |
| Mower | 1299 | 9.22 | 93% | 0.88 / 2.36 |
| Nicollet | 1988 | 19.37 | 95% | 1.49 / 3.33 |
| Nobles | 179 | 18.73 | 94% | 0.34 / 1.12 |
| Olmsted | 4946 | 9.94 | 92% | 1.45 / 2.83 |
| Pine | 2375 | 11.88 | 92% | 1.27 / 3.31 |
| Pipestone | 167 | 31.19 | 88% | 0.13 / 0.91 |
| Pope | 62 | 18.44 | 88% | 1.81 / 3.68 |
| Redwood | 1546 | 11.59 | 93% | 2.07 / 3.79 |
| Renville | 1146 | 14.31 | 90% | 1.91 / 4.02 |
| Rice | 2723 | 14.20 | 94% | 0.76 / 3.17 |
| Rock | 171 | 21.82 | 90% | 0.33 / 1.24 |
| Sherburne | 4569 | 11.33 | 94% | 2.61 / 3.83 |
| Sibley | 574 | 23.07 | 94% | 1.47 / 3.38 |
| St. Louis | 24703 | 9.95 | 91% | 1.39 / 3.25 |
| Stearns | 1676 | 11.75 | 90% | 1.50 / 3.78 |
| Steele | 1160 | 9.54 | 94% | 1.42 / 3.19 |
| Todd | 244 | 17.70 | 91% | 1.62 / 3.69 |
| Wabasha | 1867 | 12.38 | 88% | 1.47 / 4.33 |
| Washington | 11850 | 15.13 | 92% | 1.72 / 3.85 |
| Winona | 2099 | 12.13 | 89% | 0.41 / 5.35 |
| Wright | 6336 | 14.15 | 92% | 2.15 / 3.38 |
| Yellow Medicine | 1031 | 15.39 | 93% | 0.93 / 2.07 |

The median of (pick − D-04) is between −0.5 m (Houston) and +2.9 m (Morrison) in every county. D-04 was built from largely the same wells, so this checks the code mapping and the pick logic. It is not an independent accuracy test. The highest RMSEs belong to Pipestone (31 m, from 167 tops over Sioux Quartzite ridges), Sibley (23 m) and Rock (22 m).

**Package sizes and the web budget.** The packages are 20–95 MB, except three that are over the 100 MB web budget because of their lidar terrain:
- St. Louis: 295 MB, the state's largest county;
- Cass: 153 MB;
- Lake: 110 MB.

Desktop is unaffected. Before the public web release, those three need their terrain loaded by level, or a coarser finest level on the web.
