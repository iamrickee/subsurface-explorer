# Modelling method

How the engine turns well logs into the surfaces a cross-section is drawn from: the bedrock
surface, the full formation column, and the sand-and-gravel probability in the glacial drift.
The accuracy evidence is in [VALIDATION.md](VALIDATION.md).

**In short.**

1. Every surface is a depth or thickness below the one above it, starting from the lidar
   ground, so layers can't cross.
2. Each is interpolated by ordinary kriging with a fitted variogram, and comes with a
   predictive standard deviation.
3. The bedrock column is a stack of unit thicknesses hung from the best-sampled formation top,
   then cut by the bedrock surface where valleys eroded it.
4. Wells that never reached bedrock become "deeper than" constraints.
5. The glacial drift is a 3D probability of sand and gravel, not fixed layers.
6. Every uncertainty is checked, and where needed calibrated, against wells held out in whole
   5 km blocks.

## Surfaces are hung below the ground as thicknesses

Each modelled surface is a **depth or thickness below the surface above it**, starting from the
lidar ground surface. It is never an independent elevation. For bedrock:

> bedrock elevation = ground − max(D̂, 0), where D̂ is the interpolated depth to bedrock.

A unit below works the same way: its base is its top minus its interpolated thickness, with
thickness ≥ 0. Three reasons for this:

1. **Ordering is guaranteed.** Two independently interpolated elevations can cross: bedrock
   above the ground, or a unit's base above its top. A geologist would reject that at a glance.
   Thicknesses are clamped at zero, so the stack can only touch, never cross. In Dakota,
   interpolating bedrock elevation directly put bedrock above the ground in 9.9% of a 100 m
   grid. Interpolating depth below ground did that nowhere.
2. **It is more accurate.** In Dakota, kriging depth below ground has an RMSE of 18.1 m at
   held-out wells. Kriging bedrock elevation directly gives 20.9 m. The ground surface carries
   the large-scale topography (river valleys, uplands) exactly, from the 10 m lidar. The
   interpolator only has to fill in the depth, which varies less.
3. **Pinch-outs are natural.** A unit that is absent has thickness zero, not an elevation that
   has to coincide with another surface.

## Units that pinch out: a hurdle model

Where a unit can be absent (eroded by a buried valley, or never deposited), its thickness is
modelled in two parts:

- **Presence.** The 0/1 indicator "the unit is present at this well" is interpolated, giving
  P(present).
- **Thickness where present.** Log-thickness, interpolated over the wells that have the unit
  only. The log keeps it positive and tames the long tail of thick sections.

The thickness is exp(log T̂) where P(present) ≥ 0.5, otherwise 0. Thicknesses under 0.3 m count
as absent, since that is finer than a log interval resolves.

## Interpolators

All interpolators sit behind one `Method` type, so they can be swapped and compared.

- **Nearest well** and **inverse-distance weighting** (12 wells, power 2) are the baselines.
- **Local ordinary kriging** over the 24 nearest wells is the default. It uses a variogram
  fitted to the data:
  - **Empirical semivariance**: in 15 lag bins out to a third of the data's extent, for all
    directions and in four 45° directional fans. Above 2,500 wells it is computed from a
    seeded random subsample.
  - **Model**: nugget + partial sill × (1 − ρ(h)), with ρ spherical, exponential or Gaussian.
    The fit is weighted least squares with weights N(h)/γ̂(h)². The nugget and sill are solved
    in closed form (non-negative) for each candidate family and range, and the best fit wins.
  - **Geometric anisotropy**: a direction of longest continuity and a minor/major range ratio
    are searched on a grid against the directional variograms. Anisotropy is kept only if it
    cuts the misfit by 15% or more, and is only considered with at least 300 wells.
  - **The nugget is measurement noise.** Driller depths and log descriptions are imprecise.
    So the estimate is the smooth surface, with no bull's-eyes at wells. The reported variance
    is the surface's error variance plus the nugget: the spread of a new well's observation,
    which is what the uncertainty band should show.
- **Local universal kriging** adds a linear drift (with the variogram fitted to residuals from
  a plane). It is exact on dipping planes, but cross-validation showed it extrapolating badly
  into gaps between wells, so it isn't the default.

**Numerics.**
- Neighbours come from a k-d tree built in the variogram's anisotropic metric.
- Each prediction solves a (k + 1)-square system by Gaussian elimination with partial pivoting.
- Long-range, smooth models make the system nearly singular. The solver then retries with a
  small diagonal jitter before falling back to the local mean, and fallbacks are counted.
- Wells within 1 m of each other are merged first.

## The bedrock column: a layer cake cut by erosion

Every bedrock formation in a county's column (Dakota has 13, Cretaceous down to Precambrian) is
modelled as a surface. Ordering is still guaranteed by construction:

1. **A reference surface.** The formation top with the most buried picks is interpolated as an
   elevation. Buried means another bedrock unit lies above it in the well, so the top is
   undisturbed. In Dakota that's the Jordan Sandstone, with 3,537 picks.
2. **Thicknesses up and down.** Units above the reference add their thicknesses going up, and
   units below subtract them going down. Each thickness uses the presence-plus-thickness model.
   A thickness comes from consecutive buried tops in a well, and units missing between two
   consecutive tops count as present with zero thickness. Thicknesses can be zero, never
   negative, so the tops never cross.
3. **Erosion.** The cake describes the rock before the buried valleys were cut. The bedrock
   surface (depth below ground, above) then removes everything above it:
   - A unit exists at a point only where the bedrock surface is above its base.
   - Its visible top is the lower of its cake top and the bedrock surface.
   - The topmost remaining unit always reaches the bedrock surface.
4. **Eroded thicknesses as a fallback.** The first unit under the drift has an eroded top, so
   its thickness there is only a lower bound. These eroded thicknesses are used only for units
   with fewer than 20 complete ones (Dakota's Galena and Cretaceous remnants).

**Uncertainty.** A top's variance is the reference's variance plus the thickness variances
along the chain. Those errors aren't independent: a mis-logged contact moves a top and the
thickness above it in opposite directions. So each unit's variance is scaled by a factor from
an inner blocked cross-validation on the training data. The factor is the unit's mean squared
standardised error there. Above the Jordan the factors are about 0.1–0.2 (the raw bands were
far too wide). Below it they are about 1.4–3.

## Wells that end in sediment

A well that stops in glacial sediment says "bedrock is deeper than here": an inequality, which
kriging can't take directly. These constraints are used as follows:

- **The tops-only model goes first.** It gives a mean μ and a standard deviation σ at each such
  well. Where that model gives at least a 5% chance of contradicting the well, the well becomes
  a pseudo-observation at the mean of the truncated normal: E[depth | depth > bottom] =
  μ + σ·φ(α)/(1 − Φ(α)), with α = (bottom − μ)/σ.
- **Each pseudo-observation carries its own error variance.** That is the variance of the
  truncated normal, in place of the nugget, so kriging trusts it as much as it deserves.
- **The variogram stays the tops' one.**

Both bedrock surfaces are baked. The tops-only one is the default because it scores better at
held-out bedrock wells. The constrained one ("Honour wells that stop in sediment") contradicts
about a quarter fewer held-out wells in Dakota and two-thirds fewer in Otter Tail. See
VALIDATION.md for why the two measures disagree.

## Sand and gravel in the glacial sediments

Glacial sediment isn't modelled as layers. Sand and gravel lenses in till are real, but rarely
traceable from one well to the next, so the model gives a probability instead (spec §13):

- **Data:** coarse (sand, gravel) and fine (clay, silt, till) log intervals, sampled every 2 m
  as 0/1 indicators at (x, y, elevation). Unknown textures, organic material and fill are left
  out.
- **3D anisotropy, measured.** Two indicator variograms are fitted: one down each hole, and one
  between wells at the same elevation (±1 m). The ratio of their ranges sets how many
  horizontal metres one vertical metre is worth: 166 in Dakota, 510 in Otter Tail.
- **Estimate:** local ordinary indicator kriging over the 24 nearest samples in that scaled 3D
  space, clamped to 0–1.
- **Calibration.** Raw indicator kriging is overconfident, because samples from one well agree
  with each other more than with the next well. Predictions are pulled towards the overall
  proportion: P′ = q + λ (P − q). The factor λ is the least-squares (Brier-optimal) factor from
  an inner blocked cross-validation: 0.68 in Dakota, 0.62 in Otter Tail.
- **In the app.** The package stores the variogram, the anisotropy and λ. The app rebuilds the
  model from the logs when a county opens. It computes the section's probability grid on a
  background thread once the line stops moving, so dragging stays smooth.

## Baking and sections

`ingest bake` fits each surface to the package and evaluates it once on a 100 m grid, in
parallel with rayon. Each grid is stored as a mean and a predictive standard deviation in
`surfaces/`, in the tiled `dem.bin` format. The surfaces are:
- the bedrock depth, tops-only and constrained;
- the column's reference top;
- every unit's thickness.

Baking takes about 10 s for Dakota, including the cross-validations recorded with it.

`meta.json` records, for each surface:
- the model and variogram;
- the number of wells it was fitted to;
- its blocked cross-validation scores: for Dakota's bedrock, RMSE 18.0 m with 93% of
  held-out wells inside the 95% band.

It also records the column's calibration factors, and the texture model's parameters and scores.

A cross-section then only samples grids. The ground comes from the 10 m DEM, and the bedrock
surface is ground − baked depth, with its 95% band. With a column, it also samples every
unit's reference and thickness grids and stacks them at each station. It also shows the distance to the nearest
well the surface was fitted to, and nearby wells projected onto the line. With the full
column a section takes about 1.5 ms (p99 under 4 ms), so it follows a dragged vertex every
frame (RENDERING.md).

## Comparing one well with the model

The app's well inspector (M7) samples the same baked grids at the well's location:
- the bedrock depth with its 95% band;
- every unit's cake top;
- P(sand and gravel) every 2 m down the modelled drift.

It sets them beside the driller's log. It reports:
- the logged bedrock depth against the model's, or for a well that stops in sediment, how far
  it was logged;
- how many of the logged bedrock intervals the model's column assigns to the same formation
  (at each interval's midpoint).

The well was one of those the grids were fitted to, so this is a consistency check and the
inspector says so. The independent test is the blocked cross-validation in VALIDATION.md, where
each well is scored by a model that never saw its block.

## The model in 3D

The 3D view (M8) shows the same baked grids as the sections, so it adds no modelling of its
own. Two choices in it are about honesty:
- **The bedrock surface is coloured by the formation just below it**, from the same layer cake
  the section uses. That's a subcrop map, at the model's resolution.
- **It is paler where the model is less sure.** It fades towards grey as the 95% half-width
  grows beyond the county's best (its 5th percentile, about ±20 m in Dakota, set by the
  nugget). So well-drilled ground stays saturated, and buried valleys between wells, which no
  well has seen, look tentative rather than surveyed.

The caveat in the next section shows clearly in 3D: with strong vertical exaggeration, the
bedrock surface echoes the hills of glacial drift above it where wells are sparse.

## What the model doesn't do yet

- **The bedrock copies surface relief where wells are sparse.** Because bedrock is modelled
  as a depth below the ground, relief the bedrock doesn't share is copied onto it until wells
  say otherwise. Examples are a hill of glacial drift, or a river valley cut into the drift.
  This shows in sections as bumps in the bedrock under hills. On average the trade is worth
  it (VALIDATION.md: lower error, and no crossings). A hybrid could interpolate depth but
  smooth the ground term over the variogram's range.
- **The deepest units hang on a long chain.** The Cambrian units below the Tunnel City hang
  from the Jordan through four or five thicknesses, and there kriging is worse than IDW at
  held-out tops. A second reference surface for the deepest units would shorten the chain.
- **Otter Tail's column is mostly the bedrock surface.** It has almost no buried formation
  tops, so the model can only say Precambrian, with Cretaceous where the few logs show it.
- **The two ways of scoring the bedrock surface disagree** on whether to use wells that end in
  sediment (VALIDATION.md). Both surfaces are offered.
