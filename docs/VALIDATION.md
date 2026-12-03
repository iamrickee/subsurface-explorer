# Validation

How accurate is the subsurface model? The model is fitted to some wells and scored on wells it
hasn't seen, which are held out in whole spatial blocks. These are the M3 baseline results:
the bedrock surface in both pilot counties, and one unit thickness (the Prairie du Chien
Group in Dakota).

The full generated report, every table, is in
[validation/results.md](validation/results.md). Reproduce it with:

```sh
cargo run --release -p engine --bin validate          # Dakota and Otter Tail
cargo test --release -p engine                         # synthetic and unit tests
```

The run is deterministic (fixed seed) and takes about 10 s. It also writes
`data/processed/<County>/validation.json`.

## Method

### Data

- **Bedrock tops** are the package's clean picks: the first bedrock interval in a
  geologist-interpreted log, with a well located to ~25 m or better, a collar elevation that
  agrees with the lidar DEM, and a known contact above (DATA_NOTES §10). Wells within 1 m of
  each other are merged, so one well can't be "predicted" from its twin.
- **The target** is bedrock elevation (NAVD88 metres). Every error is predicted minus
  observed, in metres.
- **Censored data:** wells that end in sediment say "bedrock is deeper than here". The models
  don't use these yet; they are used to check the models.

### Hold-out scheme

The data are split into 5 folds of 5 km square blocks. Each fold is predicted from the other
four. With per-well random folds, a held-out well is predicted from neighbours a few hundred
metres away, which overstates accuracy. Blocks force real interpolation across gaps of a few
kilometres, which is what a cross-section between wells needs.

### Methods compared

- **Nearest well and IDW** (power 2, 12 wells) are the baselines the engine has to beat.
- **Ordinary kriging** (24 nearest wells) uses a variogram fitted to the training folds only.
  - The variogram is fitted by weighted least squares, with weights N(h)/γ̂(h)². The fit
    chooses the best of three families (spherical, exponential, Gaussian).
  - Anisotropy is considered only with at least 300 wells.
  - The nugget is treated as measurement noise, so the estimate is the smooth surface and the
    variance is that of a new observation.
- **Universal kriging** is the same with a local linear drift.

### Two formulations

- **Depth below ground** is the spec's thickness-based approach: interpolate the depth to
  bedrock, then bedrock = DEM − max(depth, 0).
- **Elevation** interpolates the bedrock elevation directly.

### Metrics

- **Accuracy:** MAE, RMSE, bias, and the median and 90th percentile of the absolute error.
- **Calibration**, for methods with a variance:
  - the share of held-out wells inside the ±1σ and ±1.96σ bands (ideal 68% and 95%);
  - the mean squared standardised error, MSSE (ideal 1).

## Synthetic tests

`crates/engine/tests/synthetic.rs` checks the engine against fields whose truth is known. All
of these pass:

| Test | What it checks |
|---|---|
| Horizontal layers | Every method reproduces constant depth and thickness exactly. |
| Dipping plane | Universal kriging is exact (< 10⁻⁶ m). Ordinary kriging is within 1 m and has less than half IDW's error. |
| Buried valley | The fitted variogram finds the valley's trend (N30°E) within 20°. Anisotropic kriging recovers the valley floor within 8 m along its axis and beats isotropic kriging and IDW. |
| Pinch-out | The hurdle model gives exactly 0 m where the unit is absent, positive thickness where it's present (within 25% + 1 m), and never a negative value. |
| Random inputs (40 cases, all methods) | Bedrock is never above the ground, and a unit's base is never above its top. |
| Calibration on a known random field | On an exponential field (sill 104 m², range 2.5 km), averaged over 4 realisations, 92–98% of held-out points fall in the 95% band, 62–75% in the 68% band, and the MSSE is 0.8–1.25. The fitted range and sill land near the truth. |

The first version failed the dipping-plane test. The variogram fit chose a long-range Gaussian
model with no nugget, which makes the kriging system nearly singular, so every prediction fell
back to the local mean. The solver now retries with a little diagonal jitter, and the baked
grids report how many cells still fall back (0 in both counties).

## Results: bedrock surface

### Dakota County

There are 10,888 bedrock tops. The variogram of depth is exponential, with a nugget of
128 m² (σ ≈ 11 m), a partial sill of 677 m² and a range of 21 km.

| Method (depth below ground) | MAE (m) | RMSE (m) | Bias (m) | In 68% band | In 95% band | MSSE |
|---|---|---|---|---|---|---|
| Nearest well | 14.53 | 20.92 | −2.31 | – | – | – |
| IDW | 13.84 | 19.55 | −1.88 | – | – | – |
| **Ordinary kriging** | **13.19** | **18.07** | −1.96 | 75% | 94% | 1.08 |
| Ordinary kriging, anisotropic | 13.36 | 18.27 | −1.99 | 74% | 93% | 1.10 |
| Universal kriging, anisotropic | 15.57 | 22.02 | −2.53 | 76% | 95% | 0.95 |

- **Kriging beats both baselines.** Ordinary kriging cuts RMSE by 7.6% against IDW and by
  13.6% against the nearest well. Over 10 different assignments of blocks to folds it has the
  lower RMSE every time: mean 17.9 m, against 19.0 m for IDW and 21.4 m for the nearest well.
- **Its uncertainty is calibrated.** 94% of held-out wells fall inside its 95% band and the
  MSSE is 1.08, so the ±1.96σ band in a cross-section will mean what it says.
- **Depth beats elevation, and only depth keeps the order.** Interpolating elevation directly
  is worse for every method (ordinary kriging RMSE 20.9 m against 18.1 m). On a baked 100 m
  grid it also puts bedrock above the ground in 9.9% of cells. Interpolating depth below the ground can't do that.
- **Universal kriging hurts on real data.** Its local linear drift extrapolates into the
  held-out block. It is exact on planes (see the synthetic tests) but not the right default
  here.
- **Errors are large in absolute terms.** RMSE is about 18 m, and the 90th percentile is about
  30 m. Dakota's bedrock surface is cut by buried valleys tens of metres deep and a few hundred
  metres wide. Five kilometres from the nearest training well, no interpolator can know where
  those valleys run. The large nugget says the same thing at short range.

**Hold-out scheme matters more than method.** MAE and RMSE in metres:

| Method | Random wells | 2 km blocks | 5 km blocks | 10 km blocks |
|---|---|---|---|---|
| IDW | 5.70 / 9.12 | 10.02 / 15.02 | 13.84 / 19.55 | 16.45 / 23.37 |
| Ordinary kriging | 6.21 / 9.30 | 9.73 / 14.02 | 13.19 / 18.07 | 15.65 / 21.65 |

Random folds report errors 1.9–2.4 times smaller than 5 km blocks. They also rank IDW above
kriging, because with a neighbour 200 m away the nearest values win. Kriging's advantage
appears once the model has to interpolate.

**Constraints from wells that end in sediment.** A violation means the model puts bedrock
above the bottom of a hole that never reached it. Every method fitted to the tops alone
violates about 16% of the 5,075 such constraints, by a median of about 5 m. This is the clearest
target for M5: the model should honour these as inequalities, not ignore them.

**Context, not competition.** The MGS county atlas bedrock surface is off by 2.3 m MAE at the
same wells, and the statewide D-04 surface by 3.9 m. Both were drawn from these same wells,
plus geophysics and expert interpretation, so this is a fitting error, not a hold-out error.

### Otter Tail County

Only 69 wells have clean bedrock tops (there are 15,375 "deeper than" constraints), so these
numbers are rough.

- **Kriging is no better than IDW here.** Over 10 fold assignments ordinary kriging wins 4
  against IDW (mean RMSE 21.4 m against 20.8 m), and all 10 against the nearest well.
- **Its uncertainty is under-dispersed.** 54% fall in the 68% band, 93% in the 95% band, and
  the MSSE is 1.8.
- **Fixed during M3: spurious anisotropy.** With 69 wells, the anisotropic fits were wildly
  miscalibrated (MSSE 4.5–27). So anisotropy now needs at least 300 wells.
- **Constraints:** only 1% are violated, because most Otter Tail wells stop far above bedrock
  in the thick drift.

Otter Tail is the hard case the spec anticipated. Its bedrock model will have to lean on the
censored constraints and on the statewide D-04 surface as a prior (M5).

## Results: Prairie du Chien Group thickness (Dakota)

This is a hurdle model:
- indicator kriging (or IDW or nearest well) for whether the unit is present;
- log-thickness where it is present;
- the thickness is set to 0 where P(present) < 0.5.

There are 3,796 wells with a clean Jordan Sandstone top below. 3,492 of them pass through the
Prairie du Chien, and 304 enter bedrock directly at the Jordan, where buried valleys have cut
the Prairie du Chien away. The observed thickness is 48.6 ± 26.3 m.

| Method | Presence right | MAE (m) | RMSE (m) | Bias (m) |
|---|---|---|---|---|
| Nearest well | 91.0% | 12.15 | 17.29 | −0.75 |
| IDW | 92.4% | 11.28 | 15.50 | −0.19 |
| Ordinary kriging | 92.5% | 11.35 | 15.49 | −0.30 |
| Universal kriging, anisotropic | 90.7% | 13.15 | 19.21 | −1.25 |

Kriging and IDW tie here. Both beat the nearest well, and both explain about two-thirds of the
thickness variance (RMSE 15.5 m against a standard deviation of 26.3 m). Much of the remaining
error is probably the eroded top of the Prairie du Chien under buried valleys: where it is
truncated it is thinner, which is the same short-range structure that limits the bedrock
surface.

## Speed

Fitting ordinary kriging and baking a 100 m grid takes:
- **Dakota:** 0.29 s (533 × 562 cells);
- **Otter Tail:** 0.44 s (937 × 765 cells).

That's the whole county, on 6 cores (Ryzen 5 9600X), with 0 cells falling back to the local mean.

## Not yet done

- **Censored data as constraints.** These are the "bedrock is deeper than here" picks (M5).
- **Figures.** Error maps and calibration plots come with the app's validation panel (M7).
- **All units.** The remaining bedrock units, and pinch-outs across the full column (M5).
- **The sand-and-gravel probability model** for the glacial sediments (M5).
