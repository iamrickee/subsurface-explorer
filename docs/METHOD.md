# Modelling method

How the engine turns well logs into the surfaces a cross-section is drawn from. The current
state is the M3 baseline. The accuracy evidence is in [VALIDATION.md](VALIDATION.md).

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

## Baking and sections

`ingest bake` fits each surface to the package and evaluates it once on a 100 m grid, in
parallel with rayon. It stores the mean depth and the predictive standard deviation as
`surfaces/bedrock_depth.bin` and `surfaces/bedrock_depth_sd.bin`, in the tiled `dem.bin`
format. Fitting and baking takes about half a second per county.

`meta.json` records, for each surface:
- the model and variogram;
- the number of wells it was fitted to;
- its blocked cross-validation scores: Dakota RMSE 18.1 m, 94% of held-out wells inside the
  95% band.

A cross-section then only samples grids. The ground comes from the 10 m DEM, and the bedrock
surface is ground − baked depth, with its 95% band. It also shows the distance to the nearest
well the surface was fitted to, and nearby wells projected onto the line. A section takes
under a millisecond, so it follows a dragged vertex every frame (RENDERING.md).

## What the model doesn't do yet

- **The bedrock copies surface relief where wells are sparse.** Because bedrock is modelled
  as a depth below the ground, relief the bedrock doesn't share is copied onto it until wells
  say otherwise. Examples are a hill of glacial drift, or a river valley cut into the drift.
  This shows in sections as bumps in the bedrock under hills. On average the trade is worth
  it (VALIDATION.md: lower error, and no crossings). A hybrid for M5 could interpolate depth
  but smooth the ground term over the variogram's range.
- **"Bedrock is deeper than here" is ignored.** Wells that end in sediment show this, but the
  model doesn't use it. In Dakota, about 16% of these constraints are violated (VALIDATION.md).
  Honouring them as inequality constraints is planned for M5. They matter most for Otter
  Tail, where 15,375 such wells exist alongside only 69 bedrock tops.
- **Only the bedrock surface and one unit thickness (the Prairie du Chien Group) are modelled.**
  The full column, and the probability model for glacial sand and gravel, come in M5.
