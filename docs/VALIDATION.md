# Validation

How accurate is the subsurface model? The model is fitted to some wells and scored on wells it
hasn't seen, which are held out in whole spatial blocks. Covered here:

- **M3:** the bedrock surface in both pilot counties, and one unit thickness (the Prairie du
  Chien Group in Dakota).
- **M5:** the full formation column, wells that end in sediment used as constraints, and the
  sand-and-gravel probability in the glacial drift.

The full generated report, every table, is in
[validation/results.md](validation/results.md). Reproduce it with:

```sh
cargo run --release -p engine --bin validate          # Dakota and Otter Tail
cargo test --release -p engine                         # synthetic and unit tests
```

The run is deterministic (fixed seed) and takes about 25 s. It also writes
`data/processed/<County>/validation.json`.

The figures below are drawn from that report by `tools/figures.py` (standard-library Python;
it runs in the pinned GDAL image if there is no local Python):

```sh
docker run --rm -v "$PWD:/w" -w /w ghcr.io/osgeo/gdal:ubuntu-small-3.13.2 python3 tools/figures.py
```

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

![RMSE of IDW and ordinary kriging under four hold-out schemes](figures/holdout.svg)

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

## M5: the full bedrock column (Dakota)

The column is a layer cake hung from one reference surface, the top of the Jordan Sandstone,
which has 3,537 buried picks. Every other formation top adds or subtracts unit thicknesses
from it. Units that pinch out use the presence-plus-thickness model, and the bedrock surface
then cuts the cake where buried valleys eroded it (see METHOD.md). The same 5 km blocks are
held out for every dataset: reference tops, thicknesses, bedrock tops and logged intervals.

### Formation tops at held-out wells

These are tops where the formation is buried under another bedrock unit, so the undisturbed
cake top. RMSE in metres:

| Unit | n | Nearest well | IDW | Kriging | Kriging in 95% band (raw → calibrated) |
|---|---|---|---|---|---|
| Decorah Shale | 26 | 20.2 | 15.6 | **11.9** | 100% → 100% |
| Platteville and Glenwood | 209 | 14.7 | 5.2 | **5.1** | 100% → 91% |
| St. Peter Sandstone | 1,152 | 14.4 | 7.3 | **5.3** | 100% → 95% |
| Prairie du Chien Group | 2,441 | 17.0 | 9.4 | **7.6** | 100% → 95% |
| Jordan Sandstone (reference) | 3,537 | 16.8 | 14.8 | **11.5** | 95% → 95% |
| St. Lawrence Formation | 725 | 26.2 | 25.2 | **17.3** | 87% → 90% |
| Tunnel City Group | 460 | 29.4 | 28.8 | **20.4** | 83% → 86% |
| Wonewoc Sandstone | 130 | **22.5** | 23.8 | 25.2 | 79% → 92% |
| Eau Claire Formation | 116 | 26.1 | **20.2** | 30.5 | 75% → 85% |
| Mt. Simon Sandstone | 82 | 26.7 | **20.3** | 30.4 | 79% → 85% |
| Precambrian | 40 | 30.8 | **21.6** | 29.8 | 80% → 90% |
| **All tops pooled** | 8,918 | 18.7 | 15.3 | **12.3** | 94% (calibrated) |

![RMSE of formation tops by unit and method](figures/formations.svg)

**Kriging wins where the data are.** The pooled RMSE is 12.3 m against IDW's 15.3 m and the
nearest well's 18.7 m. The main aquifer and aquitard tops are within 5–8 m: the St. Peter,
Prairie du Chien and Platteville. These sit close to the Jordan reference, which is the best
sampled surface.

**It loses on the deepest units.** Below the Tunnel City, kriging is worse than IDW. These units
have 40–130 picks each, and their tops hang from the Jordan through four or five uncertain
thicknesses. IDW interpolates each top's own picks more directly. For the deepest units, a
second reference surface (for example the Mt. Simon top) would shorten the chain. That's the
obvious next refinement.

### Calibration of the formation tops

The raw variance of a stacked top adds the reference's variance and every thickness variance
in between, as if their errors were independent. They aren't. A mis-logged contact moves a
top and the thickness above it in opposite directions, so their errors partly cancel. The raw
bands were therefore:
- **far too wide above the Jordan:** every held-out top inside the 95% band, MSSE 0.08–0.19;
- **too narrow below it:** 75–87% coverage, MSSE 1.8–3.4.

Each unit's variance is now scaled by its mean squared standardised error from an inner
blocked cross-validation on the training folds only, so the held-out wells never inform their
own calibration. The result:
- **Well-sampled units:** 90–95% inside the 95% band, MSSE 0.9–1.4.
- **Deep, sparse units:** still slightly narrow at 85–92%.

### Which unit is at each logged bedrock interval

These are 26,228 intervals in geologist-interpreted logs of held-out wells:

| Model | Right unit | Wrong: put in the glacial drift | Wrong: another formation |
|---|---|---|---|
| Nearest well | 59.7% | 18.2% | 22.1% |
| IDW | 65.8% | 18.6% | 15.7% |
| **Kriging** | **67.2%** | 18.7% | **14.1%** |
| Kriging, bedrock honouring wells that stop in sediment | 65.1% | 21.3% | 13.6% |

**Most errors are about the bedrock surface, not the formations.** About 19% of logged bedrock
intervals fall above the modelled bedrock surface. Kriging gets the formation wrong in 14%,
against 16% for IDW and 22% for the nearest well. Thick, well-sampled units are usually right:
Prairie du Chien 76%, Jordan 80%, Precambrian 91%. Thin units near the bedrock surface rarely
are: Platteville 31%, Decorah 35%, and the Galena and Cretaceous remnants 0%. Their presence
depends on the bedrock surface to within a few metres, and that surface's error is about 18 m.

**Context.** The MGS atlas formation surfaces fit the same buried tops to 2.7–8.5 m RMSE, but
they were drawn from these wells, so that's a fitting error, not a hold-out error. Their bias
against the picks matches DATA_NOTES §9 item 7. The Cambrian tops below the Jordan sit 2–6 m
lower in the atlas than in the logs.

## M5: wells that end in sediment

A well that stops in glacial sediment shows that bedrock is deeper than the bottom of the hole.
These constraints enter the bedrock surface as pseudo-observations:

1. Krige the bedrock tops alone.
2. Wherever the model gives at least a 5% chance that bedrock is shallower than the hole's
   bottom, add the mean of the truncated normal, E[depth | depth > bottom].
3. Give each pseudo-observation its own error variance: the variance of that truncated normal.
   So a badly violated constraint counts as a near-certain observation at about the hole's
   bottom, and a marginal one counts for little.
4. Re-krige.

Tops and constraints are held out in the same 5 km blocks.

| Model | Dakota: tops RMSE | Bias | Held-out constraints violated | Otter Tail: tops RMSE | Bias | Violated |
|---|---|---|---|---|---|---|
| IDW, tops only | 19.27 m | −0.4 m | 26.2% | 21.35 m | +4.0 m | 1.7% |
| Kriging, tops only | **18.00 m** | −0.6 m | 20.9% | 22.88 m | +2.2 m | 1.4% |
| Kriging + constraints (P ≥ 5%) | 18.30 m | −2.4 m | **15.2%** | **22.23 m** | −4.2 m | **0.5%** |
| Kriging + constraints (P ≥ 25%) | 18.30 m | −2.3 m | 15.3% | 22.69 m | −9.0 m | 0.4% |
| Kriging + constraints (P ≥ 50%) | 18.15 m | −1.9 m | 15.9% | 24.06 m | −12.4 m | 0.4% |

**What the constraints change.**
- **Fewer contradictions:** in Dakota the surface contradicts about a quarter fewer held-out
  wells (21% to 15%); in Otter Tail, two-thirds fewer.
- **A cost on held-out tops:** in Dakota they get 0.3 m worse and about 2 m too deep.
- **The cut-off matters little in Dakota, but in Otter Tail stricter cut-offs bias the surface
  badly.** With only 69 tops, a few confident pseudo-observations dominate.

**Why the default is tops-only.** Bedrock tops and logged bedrock intervals come from wells
that reached bedrock. Those cluster where it is shallow, so scoring on them favours a shallow
surface. The constraints matter most in buried valleys, where wells stop in deep drift, and
that is exactly where tops can't score them. The evidence splits, so:
- **The default baked surface is tops-only.** It beats IDW and the nearest well on every
  standard measure.
- **The constrained surface is baked alongside it.** The section panel offers it as "Honour
  wells that stop in sediment".

## M5: sand and gravel in the glacial sediments

Coarse (sand, gravel) and fine (clay, silt, till) log intervals are sampled every 2 m as 0/1
indicators: about 250,000 samples per county. P(sand and gravel) is interpolated in 3D:

- **Distance:** the anisotropy comes from the data, from the down-hole indicator variogram
  against the variogram between wells at the same elevation. In Dakota one metre vertically
  counts as 166 m horizontally (ranges 47 m and 7.8 km). In Otter Tail it counts as 510 m
  (12 m and 6.3 km), where the drift is more thinly layered.
- **Held-out data:** whole wells, in 5 km blocks.

| Method | Dakota: Brier | Skill | Right at P ≥ 0.5 | Otter Tail: Brier | Skill | Right |
|---|---|---|---|---|---|---|
| Overall proportion | 0.258 | 0% | 41.2% | 0.242 | 0% | 59.1% |
| Nearest sample | 0.326 | −26% | 67.4% | 0.379 | −57% | 62.1% |
| IDW (3D) | 0.199 | +22.9% | 70.6% | 0.222 | +8.1% | 66.9% |
| IDW, calibrated | 0.194 | +24.7% | 70.2% | 0.211 | +12.6% | 67.2% |
| Indicator kriging (3D) | 0.196 | +24.0% | 70.9% | 0.220 | +9.1% | 67.1% |
| **Indicator kriging, calibrated** | **0.193** | **+25.3%** | 70.5% | **0.211** | **+12.9%** | **67.5%** |

**Calibration.** The raw indicator-kriging probabilities were overconfident:
- predicted 2% (Dakota) → 12% of held-out samples were sand;
- predicted 98% → 86% were sand;
- Otter Tail was worse.

Samples from one well agree with each other more than with the next well. The probabilities
are now pulled towards the overall proportion by a factor fitted in an inner blocked
cross-validation: 0.66 in Dakota, 0.59 in Otter Tail. Afterwards, every bin's mean prediction
is within 0.05 of the observed share except one (Dakota's 0.2–0.3 bin: 0.26 predicted, 0.17
observed). No predictions are left below 0.1 or above 0.9, which is the honest range for this
data. The full reliability tables are in [validation/results.md](validation/results.md).

![Reliability diagram: predicted against observed share of sand and gravel](figures/reliability.svg)

**What this means.** Calibrated kriging beats every baseline, but only slightly beats
calibrated IDW. The skill is real but modest, especially in Otter Tail's thinly layered drift.
That's why the app shows sand and gravel as a probability shading rather than drawing sand
bodies (spec §13).

## Speed

Fitting ordinary kriging and baking a 100 m grid takes:
- **Dakota:** 0.29 s (533 × 562 cells);
- **Otter Tail:** 0.44 s (937 × 765 cells).

That's the whole county, on 6 cores (Ryzen 5 9600X), with 0 cells falling back to the local mean.

## Not yet done

- **A second reference surface** for the deepest Cambrian units, to shorten their chain of
  thicknesses.
- **Otter Tail's column.** It has almost no buried formation tops (1 Precambrian, 1
  Cretaceous thickness), so its column is essentially the bedrock surface over Precambrian,
  with Cretaceous where the data allow.
