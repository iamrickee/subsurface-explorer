//! `validate`: cross-validate the bedrock-top and unit-thickness models on
//! the processed county packages and print a Markdown report (also written
//! as JSON next to each package, `data/processed/<County>/validation.json`).
//!
//! ```text
//! cargo run --release -p engine --bin validate -- [--data DIR] [County ...]
//! ```

use engine::cv::{self, Metrics};
use engine::interp::{Method, merge_colocated};
use engine::surface::{self, DepthSurface, Hurdle, MIN_THICKNESS_M, ThicknessObs};
use engine::variogram::{self, FitOptions};
use geo_core::grid::Grid;
use geo_core::package::*;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

const FOLDS: usize = 5;
const SEED: u64 = 20261203;
/// Main block size for spatial cross-validation.
const BLOCK_M: f64 = 5000.0;
const BLOCKS: [Option<f64>; 4] = [None, Some(2000.0), Some(5000.0), Some(10_000.0)];
const BAKE_CELL_M: f64 = 100.0;

fn methods() -> Vec<Method> {
    vec![
        Method::Nearest,
        Method::Idw { power: 2.0, k: 12 },
        Method::Kriging {
            k: 24,
            anisotropy: false,
            drift: false,
        },
        Method::Kriging {
            k: 24,
            anisotropy: true,
            drift: false,
        },
        Method::Kriging {
            k: 24,
            anisotropy: true,
            drift: true,
        },
    ]
}

/// The default model: ordinary kriging of depth below ground. Universal
/// kriging's drift extrapolates badly into held-out blocks, and anisotropy
/// didn't help on Dakota (see docs/VALIDATION.md).
fn best() -> Method {
    Method::Kriging {
        k: 24,
        anisotropy: false,
        drift: false,
    }
}

struct Pkg {
    slug: String,
    meta: Meta,
    wells: Wells,
    picks: Picks,
    dir: PathBuf,
}

fn read(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn load(data: &Path, slug: &str) -> Pkg {
    let dir = data.join(slug);
    let meta: Meta = serde_json::from_slice(&read(&dir.join("meta.json"))).expect("meta.json");
    Pkg {
        slug: slug.into(),
        wells: Wells::decode(&read(&dir.join("wells.bin"))).expect("wells.bin"),
        picks: Picks::decode(&read(&dir.join("picks.bin"))).expect("picks.bin"),
        meta,
        dir,
    }
}

impl Pkg {
    fn reference(&self, file: &str) -> Option<Grid> {
        self.meta.references.iter().find(|r| r.file == file)?;
        let d = Dem::decode(&read(&self.dir.join("reference").join(file))).ok()?;
        d.levels.first()?.grid().ok()
    }

    /// The finest DEM level at least `cell` metres (for ground at baked cells).
    fn ground(&self, cell: f64) -> Grid {
        let d = Dem::decode(&read(&self.dir.join("dem.bin"))).expect("dem.bin");
        let l = d
            .levels
            .iter()
            .find(|l| l.cell >= cell * 0.79)
            .unwrap_or(d.levels.last().unwrap());
        l.grid().expect("DEM level")
    }

    fn unit(&self, id: &str) -> Option<u8> {
        self.meta
            .column
            .iter()
            .position(|u| u.id == id)
            .map(|i| i as u8)
    }
}

/// A bedrock observation at a (merged) well location.
#[derive(Clone, Copy, Debug)]
struct Obs {
    p: [f64; 2],
    depth: f64,
    ground: f64,
}

impl Obs {
    fn elev(&self) -> f64 {
        self.ground - self.depth
    }
}

fn merge(obs: &[Obs]) -> Vec<Obs> {
    let pts: Vec<[f64; 2]> = obs.iter().map(|o| o.p).collect();
    let (p, d) = merge_colocated(&pts, &obs.iter().map(|o| o.depth).collect::<Vec<_>>(), 1.0);
    let (_, g) = merge_colocated(&pts, &obs.iter().map(|o| o.ground).collect::<Vec<_>>(), 1.0);
    p.into_iter()
        .zip(d)
        .zip(g)
        .map(|((p, depth), ground)| Obs { p, depth, ground })
        .collect()
}

const QUALITY: u8 = pick_flag::LOC_POOR | pick_flag::ELEV_SUSPECT;

/// Clean bedrock tops, and "bedrock is below" constraints from good-location wells.
fn bedrock_obs(pkg: &Pkg) -> (Vec<Obs>, Vec<Obs>) {
    let (mut tops, mut below) = (Vec::new(), Vec::new());
    let pk = &pkg.picks;
    for k in 0..pk.len() {
        if pk.unit[k] != BEDROCK_TOP {
            continue;
        }
        let w = pk.well[k] as usize;
        let o = Obs {
            p: [f64::from(pkg.wells.x[w]), f64::from(pkg.wells.y[w])],
            depth: f64::from(pk.depth[k]),
            ground: f64::from(pkg.wells.collar[w]),
        };
        if pk.kind[k] == PickKind::Top as u8 && pk.flags[k] == 0 {
            tops.push(o);
        } else if pk.kind[k] == PickKind::Below as u8 && pk.flags[k] & QUALITY == 0 {
            below.push(o);
        }
    }
    (merge(&tops), below)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
enum Form {
    /// Interpolate depth below ground; bedrock = ground − depth.
    Depth,
    /// Interpolate bedrock elevation directly.
    Elevation,
}

impl Form {
    fn name(self) -> &'static str {
        match self {
            Form::Depth => "depth below ground",
            Form::Elevation => "elevation",
        }
    }

    fn value(self, o: &Obs) -> f64 {
        match self {
            Form::Depth => o.depth,
            Form::Elevation => o.elev(),
        }
    }

    /// Predicted bedrock elevation at an observation's location.
    fn elev(self, m: &DepthSurface, o: &Obs) -> engine::Pred {
        match self {
            Form::Depth => m.elev(o.p, o.ground),
            Form::Elevation => m.fit.predict(o.p),
        }
    }
}

#[derive(Serialize)]
struct Row {
    method: String,
    form: Form,
    block_m: Option<f64>,
    metrics: Metrics,
}

/// Blocked CV of bedrock elevation for one method and formulation.
fn cv_bedrock(obs: &[Obs], m: &Method, form: Form, block: Option<f64>) -> Metrics {
    cv_bedrock_seed(obs, m, form, block, SEED)
}

fn cv_bedrock_seed(obs: &[Obs], m: &Method, form: Form, block: Option<f64>, seed: u64) -> Metrics {
    let pts: Vec<[f64; 2]> = obs.iter().map(|o| o.p).collect();
    let fold = cv::folds(&pts, block, FOLDS, seed);
    let preds = cv::run(
        &fold,
        FOLDS,
        |train| {
            let tp: Vec<[f64; 2]> = train.iter().map(|&i| obs[i].p).collect();
            let tv: Vec<f64> = train.iter().map(|&i| form.value(&obs[i])).collect();
            DepthSurface::fit(m, &tp, &tv)
        },
        |s, i| {
            let p = form.elev(s, &obs[i]);
            (p.mean, p.var)
        },
    );
    let err: Vec<f64> = preds.iter().zip(obs).map(|(p, o)| p.0 - o.elev()).collect();
    let var: Vec<f64> = preds.iter().map(|p| p.1).collect();
    cv::metrics(&err, &var)
}

#[derive(Serialize, Default)]
struct Censored {
    method: String,
    form: Option<Form>,
    n: usize,
    violated: usize,
    median_violation_m: f64,
}

/// Fit on all tops; at wells that end in sediment, how often does the model
/// put bedrock *above* the bottom of the hole (which the well shows is impossible)?
fn censored_check(tops: &[Obs], below: &[Obs], m: &Method, form: Form) -> Censored {
    let tp: Vec<[f64; 2]> = tops.iter().map(|o| o.p).collect();
    let tv: Vec<f64> = tops.iter().map(|o| form.value(o)).collect();
    let s = DepthSurface::fit(m, &tp, &tv);
    let gaps: Vec<f64> = cv::par_map(below.len(), |i| {
        let o = &below[i];
        let pred_depth = o.ground - form.elev(&s, o).mean;
        o.depth - pred_depth
    })
    .into_iter()
    .filter(|&g| g > 0.0)
    .collect();
    let mut g = gaps.clone();
    g.sort_by(f64::total_cmp);
    Censored {
        method: m.name(),
        form: Some(form),
        n: below.len(),
        violated: gaps.len(),
        median_violation_m: g.get(g.len() / 2).copied().unwrap_or(0.0),
    }
}

/// Prairie du Chien-style unit thickness: wells with a clean top of the unit
/// below (`under`) give the unit's thickness (top(unit) − top(under)), or 0
/// where the well's bedrock surface is already at or below `under`.
fn thickness_obs(pkg: &Pkg, unit: u8, under: u8) -> Vec<ThicknessObs> {
    let pk = &pkg.picks;
    // Ordered by well so the observation order (and with it the variogram
    // subsample) is the same on every run.
    let mut by_well: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (k, &w) in pk.well.iter().enumerate() {
        by_well.entry(w).or_default().push(k);
    }
    let mut out = Vec::new();
    for (&w, ks) in &by_well {
        let top_of = |u: u8| {
            ks.iter()
                .find(|&&k| pk.unit[k] == u && pk.kind[k] == PickKind::Top as u8)
                .copied()
        };
        let Some(ku) = top_of(under) else { continue };
        if pk.flags[ku] != 0 {
            continue;
        }
        let Some(kb) = top_of(BEDROCK_TOP) else {
            continue;
        };
        let p = [
            f64::from(pkg.wells.x[w as usize]),
            f64::from(pkg.wells.y[w as usize]),
        ];
        if let Some(kt) = top_of(unit) {
            if pk.flags[kt] == 0 {
                let t = f64::from(pk.elev[kt] - pk.elev[ku]);
                if t >= 0.0 {
                    out.push(ThicknessObs { p, thickness: t });
                }
            }
        } else if (pk.depth[ku] - pk.depth[kb]).abs() < 0.5 {
            // The well enters bedrock at `under`: the unit is absent here.
            out.push(ThicknessObs { p, thickness: 0.0 });
        }
    }
    // Merge co-located wells (thickness averaged).
    let pts: Vec<[f64; 2]> = out.iter().map(|o| o.p).collect();
    let (p, t) = merge_colocated(
        &pts,
        &out.iter().map(|o| o.thickness).collect::<Vec<_>>(),
        1.0,
    );
    p.into_iter()
        .zip(t)
        .map(|(p, thickness)| ThicknessObs { p, thickness })
        .collect()
}

#[derive(Serialize, Default)]
struct ThicknessRow {
    method: String,
    n: usize,
    present: usize,
    /// Presence classified correctly (P ≥ 0.5 vs observed).
    presence_accuracy: f64,
    metrics: Metrics,
}

fn cv_thickness(obs: &[ThicknessObs], m: &Method) -> ThicknessRow {
    let pts: Vec<[f64; 2]> = obs.iter().map(|o| o.p).collect();
    let fold = cv::folds(&pts, Some(BLOCK_M), FOLDS, SEED);
    let preds = cv::run(
        &fold,
        FOLDS,
        |train| {
            let t: Vec<ThicknessObs> = train.iter().map(|&i| obs[i]).collect();
            Hurdle::fit(m, &t)
        },
        |h, i| h.predict(obs[i].p),
    );
    let err: Vec<f64> = preds
        .iter()
        .zip(obs)
        .map(|(p, o)| p.thickness - o.thickness)
        .collect();
    let right = preds
        .iter()
        .zip(obs)
        .filter(|(p, o)| (p.p_present >= 0.5) == (o.thickness >= MIN_THICKNESS_M))
        .count();
    ThicknessRow {
        method: m.name(),
        n: obs.len(),
        present: obs
            .iter()
            .filter(|o| o.thickness >= MIN_THICKNESS_M)
            .count(),
        presence_accuracy: right as f64 / obs.len().max(1) as f64,
        metrics: cv::metrics(&err, &[]),
    }
}

#[derive(Serialize, Default)]
struct Report {
    county: String,
    tops: usize,
    below: usize,
    variogram_depth: Option<variogram::Model>,
    variogram_elev: Option<variogram::Model>,
    bedrock: Vec<Row>,
    censored: Vec<Censored>,
    atlas: Vec<(String, Metrics)>,
    crossing_cells: Vec<(String, usize, usize)>,
    bake: Option<(usize, f64)>,
    thickness_unit: Option<String>,
    thickness: Vec<ThicknessRow>,
}

fn f(x: f64) -> String {
    format!("{x:.2}")
}

fn pct(x: Option<f64>) -> String {
    x.map_or("–".into(), |v| format!("{:.0}%", v * 100.0))
}

fn describe(m: &variogram::Model) -> String {
    let an = if m.aniso.ratio < 1.0 {
        format!(
            ", anisotropic: longest along {:.0}° (ratio {:.2})",
            m.aniso.azimuth, m.aniso.ratio
        )
    } else {
        String::new()
    };
    format!(
        "{:?}, nugget {:.1} m², partial sill {:.1} m², range {:.0} m{an}",
        m.family, m.nugget, m.psill, m.range
    )
}

fn county(pkg: &Pkg) -> Report {
    let t0 = Instant::now();
    let mut r = Report {
        county: pkg.meta.county.clone(),
        ..Default::default()
    };
    let (tops, below) = bedrock_obs(pkg);
    r.tops = tops.len();
    r.below = below.len();
    println!("\n## {} County\n", pkg.meta.county);
    println!(
        "Bedrock tops: {} clean picks at {} locations after merging wells within 1 m. \
         \"Bedrock is deeper than here\" constraints from good-location wells: {}.\n",
        pkg.meta
            .counts
            .picks
            .get("bedrock_top")
            .map_or(0, |p| p.clean_tops),
        tops.len(),
        below.len()
    );
    if tops.len() < 20 {
        println!("Too few bedrock tops to cross-validate.");
        return r;
    }
    let pts: Vec<[f64; 2]> = tops.iter().map(|o| o.p).collect();
    for form in [Form::Depth, Form::Elevation] {
        let v: Vec<f64> = tops.iter().map(|o| form.value(o)).collect();
        let resid = match surface::fit_plane(&pts, &v) {
            Some(c) => pts
                .iter()
                .zip(&v)
                .map(|(p, z)| z - c[0] - c[1] * p[0] - c[2] * p[1])
                .collect(),
            None => v.clone(),
        };
        let fit = variogram::fit(&pts, &resid, &FitOptions::default());
        println!(
            "Variogram of {} (residuals from a plane): {}.",
            form.name(),
            describe(&fit.model)
        );
        match form {
            Form::Depth => r.variogram_depth = Some(fit.model),
            Form::Elevation => r.variogram_elev = Some(fit.model),
        }
    }

    // Main table: every method, both formulations, 5 km blocks.
    println!(
        "\n### Bedrock elevation at held-out wells ({} km blocks, {FOLDS} folds)\n",
        BLOCK_M / 1000.0
    );
    println!(
        "| Method | Interpolates | MAE (m) | RMSE (m) | Bias (m) | Median (m) | 90th pct (m) | In 68% band | In 95% band | MSSE |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|");
    for form in [Form::Depth, Form::Elevation] {
        for m in methods() {
            let x = cv_bedrock(&tops, &m, form, Some(BLOCK_M));
            println!(
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                m.name(),
                form.name(),
                f(x.mae),
                f(x.rmse),
                f(x.bias),
                f(x.median_abs),
                f(x.p90_abs),
                pct(x.cover_68),
                pct(x.cover_95),
                x.msse.map_or("–".into(), f)
            );
            r.bedrock.push(Row {
                method: m.name(),
                form,
                block_m: Some(BLOCK_M),
                metrics: x,
            });
        }
    }

    // Headline: the default model against the baselines.
    let get = |name: String| {
        r.bedrock
            .iter()
            .find(|row| row.method == name && row.form == Form::Depth)
            .map(|row| (row.metrics.mae, row.metrics.rmse))
    };
    if let (Some(b), Some(i), Some(n)) = (
        get(best().name()),
        get(Method::Idw { power: 2.0, k: 12 }.name()),
        get(Method::Nearest.name()),
    ) {
        println!(
            "
**Default model ({}, depth below ground) against the baselines:** RMSE {:.2} m vs {:.2} m for IDW ({:+.1}%) and {:.2} m for the nearest well ({:+.1}%); MAE {:.2} m vs {:.2} m ({:+.1}%) and {:.2} m ({:+.1}%).",
            best().name(),
            b.1,
            i.1,
            100.0 * (b.1 / i.1 - 1.0),
            n.1,
            100.0 * (b.1 / n.1 - 1.0),
            b.0,
            i.0,
            100.0 * (b.0 / i.0 - 1.0),
            n.0,
            100.0 * (b.0 / n.0 - 1.0),
        );
    }

    // Is the ranking stable across fold assignments?
    println!(
        "
### Repeatability: 10 different assignments of {} km blocks to folds ({})
",
        BLOCK_M / 1000.0,
        Form::Depth.name()
    );
    let contenders = [Method::Nearest, Method::Idw { power: 2.0, k: 12 }, best()];
    let runs: Vec<Vec<f64>> = contenders
        .iter()
        .map(|m| {
            (0..10u64)
                .map(|s| cv_bedrock_seed(&tops, m, Form::Depth, Some(BLOCK_M), SEED + 1 + s).rmse)
                .collect()
        })
        .collect();
    println!("| Method | RMSE mean (m) | RMSE range (m) |");
    println!("|---|---|---|");
    for (m, v) in contenders.iter().zip(&runs) {
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        let (lo, hi) = v
            .iter()
            .fold((f64::MAX, f64::MIN), |a, &x| (a.0.min(x), a.1.max(x)));
        println!("| {} | {} | {}–{} |", m.name(), f(mean), f(lo), f(hi));
    }
    let wins_idw = (0..10).filter(|&s| runs[2][s] < runs[1][s]).count();
    let wins_nn = (0..10).filter(|&s| runs[2][s] < runs[0][s]).count();
    println!(
        "
{} has the lower RMSE in {wins_idw} of 10 assignments against IDW and {wins_nn} of 10 against the nearest well.",
        best().name()
    );

    // Context: the published surfaces at the same wells (not independent).
    println!();
    for (file, label) in [
        (
            "atlas_bedrock_topography.bin",
            "County atlas bedrock surface (MGS)",
        ),
        (
            "d04_bedrock_topography.bin",
            "D-04 statewide bedrock surface (MGS)",
        ),
    ] {
        if let Some(g) = pkg.reference(file) {
            let err: Vec<f64> = tops
                .iter()
                .filter_map(|o| {
                    let v = g.sample_bilinear(o.p[0], o.p[1]);
                    (!v.is_nan()).then(|| f64::from(v) - o.elev())
                })
                .collect();
            let m = cv::metrics(&err, &[]);
            println!(
                "{label} at the same wells: MAE {} m, RMSE {} m, bias {} m (n = {}). \
                 Not a fair comparison: it was drawn from these wells plus other data.",
                f(m.mae),
                f(m.rmse),
                f(m.bias),
                m.n
            );
            r.atlas.push((label.into(), m));
        }
    }

    // How much random folds flatter the models.
    println!(
        "\n### Effect of the hold-out scheme ({})\n",
        Form::Depth.name()
    );
    println!("| Method | Random wells | 2 km blocks | 5 km blocks | 10 km blocks |");
    println!("|---|---|---|---|---|");
    for m in [Method::Idw { power: 2.0, k: 12 }, best()] {
        let cells: Vec<String> = BLOCKS
            .iter()
            .map(|&b| {
                let x = cv_bedrock(&tops, &m, Form::Depth, b);
                let s = format!("MAE {} / RMSE {}", f(x.mae), f(x.rmse));
                r.bedrock.push(Row {
                    method: m.name(),
                    form: Form::Depth,
                    block_m: b,
                    metrics: x,
                });
                s
            })
            .collect();
        println!("| {} | {} |", m.name(), cells.join(" | "));
    }

    // Censored constraints.
    if !below.is_empty() {
        println!("\n### \"Bedrock is deeper than here\" constraints\n");
        println!(
            "Models fitted to all {} tops, checked at the {} wells that end in sediment. \
             A violation means the model puts bedrock above the bottom of a hole that never reached it.\n",
            tops.len(),
            below.len()
        );
        println!("| Method | Interpolates | Violated | Median violation (m) |");
        println!("|---|---|---|---|");
        for form in [Form::Depth, Form::Elevation] {
            for m in [Method::Nearest, Method::Idw { power: 2.0, k: 12 }, best()] {
                let c = censored_check(&tops, &below, &m, form);
                println!(
                    "| {} | {} | {} of {} ({:.0}%) | {} |",
                    c.method,
                    form.name(),
                    c.violated,
                    c.n,
                    100.0 * c.violated as f64 / c.n.max(1) as f64,
                    f(c.median_violation_m)
                );
                r.censored.push(c);
            }
        }
    }

    // Ordering on a baked grid, and baking speed.
    let ground = pkg.ground(BAKE_CELL_M);
    let ext = pkg.meta.extent;
    let o = pkg.meta.origin;
    let (x0, y0) = (ext.xmin - o[0], ext.ymin - o[1]);
    let nx = (ext.width() / BAKE_CELL_M).floor() as usize;
    let ny = (ext.height() / BAKE_CELL_M).floor() as usize;
    println!("\n### Baked {BAKE_CELL_M} m grids ({nx} × {ny} cells)\n");
    for form in [Form::Depth, Form::Elevation] {
        let v: Vec<f64> = tops.iter().map(|o| form.value(o)).collect();
        let t = Instant::now();
        let s = DepthSurface::fit(&best(), &pts, &v);
        let g = |p: [f64; 2]| f64::from(ground.sample_bilinear(p[0], p[1]));
        let baked = surface::bake(x0, y0, BAKE_CELL_M, nx, ny, |p| {
            let gr = g(p);
            if gr.is_nan() {
                return engine::Pred {
                    mean: f64::NAN,
                    var: f64::NAN,
                };
            }
            match form {
                Form::Depth => s.elev(p, gr),
                Form::Elevation => s.fit.predict(p),
            }
        });
        let secs = t.elapsed().as_secs_f64();
        let fallbacks = match &s.fit {
            engine::interp::Fitted::Kriging(k) => {
                k.fallbacks.load(std::sync::atomic::Ordering::Relaxed)
            }
            _ => 0,
        };
        let (mut cells, mut above) = (0, 0);
        for j in 0..ny {
            for i in 0..nx {
                let z = baked.mean[j * nx + i];
                if z.is_nan() {
                    continue;
                }
                cells += 1;
                let p = [
                    x0 + (i as f64 + 0.5) * BAKE_CELL_M,
                    y0 + (j as f64 + 0.5) * BAKE_CELL_M,
                ];
                if f64::from(z) > g(p) + 0.01 {
                    above += 1;
                }
            }
        }
        println!(
            "- {} with {}: fitted and baked in {:.2} s; bedrock above the ground in {above} of {cells} cells ({:.2}%); {fallbacks} cells fell back to the local mean.",
            form.name(),
            best().name(),
            secs,
            100.0 * above as f64 / cells.max(1) as f64
        );
        if form == Form::Depth {
            r.bake = Some((cells, secs));
        }
        r.crossing_cells.push((form.name().into(), above, cells));
    }

    // One unit thickness: the Prairie du Chien Group over the Jordan Sandstone.
    if let (Some(u), Some(under)) = (pkg.unit("opdc"), pkg.unit("cjdn")) {
        let obs = thickness_obs(pkg, u, under);
        let present = obs
            .iter()
            .filter(|o| o.thickness >= MIN_THICKNESS_M)
            .count();
        println!(
            "\n### Prairie du Chien Group thickness ({} km blocks)\n\n{} wells with a clean Jordan top: \
             {present} pass through the Prairie du Chien, {} enter bedrock at the Jordan (Prairie du Chien absent).\n",
            BLOCK_M / 1000.0,
            obs.len(),
            obs.len() - present
        );
        println!(
            "| Method | Presence right | MAE (m) | RMSE (m) | Bias (m) | Median (m) | 90th pct (m) |"
        );
        println!("|---|---|---|---|---|---|---|");
        for m in methods() {
            let t = cv_thickness(&obs, &m);
            println!(
                "| {} | {:.1}% | {} | {} | {} | {} | {} |",
                t.method,
                t.presence_accuracy * 100.0,
                f(t.metrics.mae),
                f(t.metrics.rmse),
                f(t.metrics.bias),
                f(t.metrics.median_abs),
                f(t.metrics.p90_abs)
            );
            r.thickness.push(t);
        }
        let ts: Vec<f64> = obs.iter().map(|o| o.thickness).collect();
        let mean = ts.iter().sum::<f64>() / ts.len().max(1) as f64;
        let sd =
            (ts.iter().map(|t| (t - mean).powi(2)).sum::<f64>() / ts.len().max(1) as f64).sqrt();
        println!("\nObserved thickness: mean {mean:.1} m, standard deviation {sd:.1} m.");
        r.thickness_unit = Some("opdc over cjdn".into());
    }
    println!(
        "\n_{} validated in {:.0} s._",
        pkg.meta.county,
        t0.elapsed().as_secs_f64()
    );
    r
}

fn main() {
    let mut data = PathBuf::from("data/processed");
    let mut names = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--data" {
            data = it.next().expect("--data DIR").into();
        } else {
            names.push(a);
        }
    }
    if names.is_empty() {
        names = vec!["Dakota".into(), "Otter Tail".into()];
    }
    println!("# Cross-validation results\n");
    println!(
        "Generated by `cargo run --release -p engine --bin validate` (seed {SEED}, {FOLDS} folds). \
         Errors are predicted minus observed bedrock elevation, in metres."
    );
    for n in names {
        let slug = n.replace(' ', "_");
        let pkg = load(&data, &slug);
        let r = county(&pkg);
        let out = data.join(&pkg.slug).join("validation.json");
        std::fs::write(&out, serde_json::to_vec_pretty(&r).unwrap())
            .expect("writing validation.json");
    }
}
