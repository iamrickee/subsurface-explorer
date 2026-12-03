//! `validate`: cross-validate the bedrock-top and unit-thickness models on
//! the processed county packages and print a Markdown report (also written
//! as JSON next to each package, `data/processed/<County>/validation.json`).
//!
//! ```text
//! cargo run --release -p engine --bin validate -- [--data DIR] [County ...]
//! ```

use engine::bedrock::{self, Obs};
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
const SEED: u64 = bedrock::CV_SEED;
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

fn best() -> Method {
    bedrock::default_method()
}

struct Pkg {
    slug: String,
    meta: Meta,
    wells: Wells,
    picks: Picks,
    intervals: Intervals,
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
        intervals: Intervals::decode(&read(&dir.join("intervals.bin"))).expect("intervals.bin"),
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

fn bedrock_obs(pkg: &Pkg) -> (Vec<Obs>, Vec<Obs>) {
    bedrock::observations(&pkg.wells, &pkg.picks)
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
    column: Vec<ColumnRow>,
    censored_cv: Vec<(String, Metrics, f64, usize)>,
    texture: Vec<(String, engine::texture::TexScore)>,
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
    censored_report(pkg, &mut r);
    column_report(pkg, &mut r);
    texture_report(pkg, &mut r);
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
        // Every built county package.
        let mut found: Vec<String> = std::fs::read_dir(&data)
            .expect("reading the data directory")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join("wells.bin").is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        names = found;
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

// ---------------------------------------------------------------- the bedrock column

#[derive(Serialize, Default)]
struct ColumnRow {
    method: String,
    /// Per unit: (unit id, metrics of cake-top elevation at held-out covered tops).
    tops: Vec<(String, Metrics)>,
    /// Same, with the uncalibrated (independence) variances.
    tops_raw: Vec<(String, Metrics)>,
    /// Intervals the model put in the glacial drift (bedrock surface too low).
    in_drift: usize,
    /// The same two counts with the constrained bedrock surface (kriging only).
    right_constrained: Option<usize>,
    in_drift_constrained: Option<usize>,
    /// Logged bedrock intervals at held-out wells assigned the right unit.
    accuracy: f64,
    samples: usize,
    /// Per unit: (id, intervals, right).
    per_unit: Vec<(String, usize, usize)>,
}

fn column_report(pkg: &Pkg, r: &mut Report) {
    use engine::column::{self, Column};
    let n = pkg.meta.column.len();
    let id = |u: usize| pkg.meta.column[u].id.clone();
    let obs = column::observations(n, &pkg.wells, &pkg.picks, &pkg.intervals);
    let (btops, bbelow) = bedrock_obs(pkg);
    println!(
        "\n### Bedrock column ({} km blocks, the same blocks held out for every dataset)\n",
        BLOCK_M / 1000.0
    );
    println!(
        "Reference surface: top of the {} ({} observations). Units, top to bottom:\n",
        pkg.meta.column[obs.reference].name,
        obs.ref_obs.len()
    );
    println!("| Unit | Covered tops | Thickness observations (absent) | Notes |");
    println!("|---|---|---|---|");
    for u in 0..n {
        let t = &obs.thickness[u];
        let absent = t.iter().filter(|o| o.thickness < column::PRESENT_M).count();
        let note = if u == obs.reference {
            "reference surface"
        } else if u + 1 == n {
            "bottom unit (no base)"
        } else if t.is_empty() {
            "no thickness data: modelled as absent"
        } else if obs.thickness_eroded[u] {
            "includes eroded thicknesses (lower bounds)"
        } else {
            ""
        };
        println!(
            "| {} ({}) | {} | {} ({}) | {} |",
            pkg.meta.column[u].name,
            id(u),
            obs.covered_tops[u].len(),
            t.len(),
            absent,
            note
        );
    }

    let fold = |p: [f64; 2]| cv::block_fold(p, BLOCK_M, FOLDS, SEED);
    let mut rows = Vec::new();
    for m in [Method::Nearest, Method::Idw { power: 2.0, k: 12 }, best()] {
        // Predictions for every held-out observation, fold by fold.
        let mut top_err: Vec<(Vec<f64>, Vec<f64>, Vec<f64>)> =
            vec![(Vec::new(), Vec::new(), Vec::new()); n];
        let (mut right, mut total, mut in_drift) = (0usize, 0usize, 0usize);
        let (mut rc, mut dc) = (0usize, 0usize);
        let krig = matches!(m, Method::Kriging { .. });
        let mut per_unit = vec![(0usize, 0usize); n];
        for f in 0..FOLDS {
            let col = if krig {
                Column::fit_calibrated(&m, &obs, |p| fold(p) != f, BLOCK_M, FOLDS, SEED)
            } else {
                Column::fit(&m, &obs, |p| fold(p) != f)
            };
            let train: Vec<Obs> = btops.iter().filter(|o| fold(o.p) != f).copied().collect();
            let train_b: Vec<Obs> = bbelow.iter().filter(|o| fold(o.p) != f).copied().collect();
            let bed = bedrock::fit(&m, &train);
            let bed_c = krig.then(|| bedrock::fit_censored(&m, &train, &train_b).0);
            for (u, tops) in obs.covered_tops.iter().enumerate() {
                let test: Vec<&column::TopObs> = tops.iter().filter(|o| fold(o.p) == f).collect();
                let preds = cv::par_map(test.len(), |i| col.tops(test[i].p)[u]);
                for (o, p) in test.iter().zip(preds) {
                    top_err[u].0.push(p.mean - o.elev);
                    top_err[u].1.push(p.var);
                    top_err[u].2.push(p.var / col.var_scale[u]);
                }
            }
            let test: Vec<&column::UnitSample> =
                obs.samples.iter().filter(|s| fold(s.p) == f).collect();
            let got = cv::par_map(test.len(), |i| {
                let s = test[i];
                let tops = col.tops(s.p);
                let b = bed.elev(s.p, s.ground).mean;
                let bc = bed_c.as_ref().map(|c| c.elev(s.p, s.ground).mean);
                (
                    column::unit_at(&tops, b, s.z),
                    bc.map(|bc| column::unit_at(&tops, bc, s.z)),
                )
            });
            for (s, (g, gc)) in test.iter().zip(got) {
                if let Some(gc) = gc {
                    rc += usize::from(gc == Some(s.unit as usize));
                    dc += usize::from(gc.is_none());
                }
                total += 1;
                in_drift += usize::from(g.is_none());
                per_unit[s.unit as usize].0 += 1;
                if g == Some(s.unit as usize) {
                    right += 1;
                    per_unit[s.unit as usize].1 += 1;
                }
            }
        }
        rows.push(ColumnRow {
            method: m.name(),
            tops: (0..n)
                .map(|u| (id(u), cv::metrics(&top_err[u].0, &top_err[u].1)))
                .collect(),
            tops_raw: (0..n)
                .map(|u| (id(u), cv::metrics(&top_err[u].0, &top_err[u].2)))
                .collect(),
            in_drift,
            right_constrained: krig.then_some(rc),
            in_drift_constrained: krig.then_some(dc),
            accuracy: right as f64 / total.max(1) as f64,
            samples: total,
            per_unit: (0..n)
                .map(|u| (id(u), per_unit[u].0, per_unit[u].1))
                .collect(),
        });
    }

    // Formation tops: RMSE per unit and method, with the default model's calibration.
    println!(
        "\n**Formation tops at held-out wells** (covered tops, the undisturbed layer cake): RMSE in metres. \
         For kriging, the share inside its 95% band and the MSSE, first with the raw variances (reference and \
         thickness errors treated as independent), then calibrated by an inner cross-validation on the training \
         folds only.\n"
    );
    println!(
        "| Unit | n | Nearest well | IDW | Kriging | In 95% band, raw → calibrated | MSSE, raw → calibrated |"
    );
    println!("|---|---|---|---|---|---|---|");
    for u in 0..n {
        let k = &rows[2].tops[u].1;
        if k.n == 0 {
            continue;
        }
        let raw = &rows[2].tops_raw[u].1;
        println!(
            "| {} | {} | {} | {} | {} | {} → {} | {} → {} |",
            pkg.meta.column[u].name,
            k.n,
            f(rows[0].tops[u].1.rmse),
            f(rows[1].tops[u].1.rmse),
            f(k.rmse),
            pct(raw.cover_95),
            pct(k.cover_95),
            raw.msse.map_or("–".into(), f),
            k.msse.map_or("–".into(), f)
        );
    }
    // Pooled over all units, weighted by observations.
    let pooled = |row: &ColumnRow| {
        let (mut se, mut n_all) = (0.0, 0usize);
        for (_, m) in &row.tops {
            se += m.rmse * m.rmse * m.n as f64;
            n_all += m.n;
        }
        (se / n_all.max(1) as f64).sqrt()
    };
    println!(
        "\nAll formation tops pooled: RMSE {} m (nearest well), {} m (IDW), {} m (kriging).",
        f(pooled(&rows[0])),
        f(pooled(&rows[1])),
        f(pooled(&rows[2]))
    );
    let (mut c95, mut nn) = (0.0, 0.0);
    for (_, m) in &rows[2].tops {
        if let Some(c) = m.cover_95 {
            c95 += c * m.n as f64;
            nn += m.n as f64;
        }
    }
    if nn > 0.0 {
        println!(
            "Kriging's 95% bands hold {:.0}% of held-out formation tops (pooled).",
            100.0 * c95 / nn
        );
    }

    // Unit classification.
    println!(
        "\n**Which unit is at each logged bedrock interval** of held-out wells ({} intervals in geologist-interpreted logs):\n",
        rows[0].samples
    );
    println!(
        "| Method | Right unit | Wrong: put in the glacial drift | Wrong: another formation |"
    );
    println!("|---|---|---|---|");
    for row in &rows {
        let drift = row.in_drift as f64 / row.samples.max(1) as f64;
        println!(
            "| {} | {:.1}% | {:.1}% | {:.1}% |",
            row.method,
            row.accuracy * 100.0,
            drift * 100.0,
            (1.0 - row.accuracy - drift) * 100.0
        );
        if let (Some(rc), Some(dc)) = (row.right_constrained, row.in_drift_constrained) {
            let (a, d) = (
                rc as f64 / row.samples.max(1) as f64,
                dc as f64 / row.samples.max(1) as f64,
            );
            println!(
                "| {}, bedrock with constraints | {:.1}% | {:.1}% | {:.1}% |",
                row.method,
                a * 100.0,
                d * 100.0,
                (1.0 - a - d) * 100.0
            );
        }
    }
    println!(
        "\nPer unit (kriging): share of that unit's logged intervals the model assigns to it.\n"
    );
    println!("| Unit | Intervals | Right |");
    println!("|---|---|---|");
    for (u, (_, n_u, ok)) in rows[2].per_unit.iter().enumerate() {
        if *n_u > 0 {
            println!(
                "| {} | {} | {:.0}% |",
                pkg.meta.column[u].name,
                n_u,
                100.0 * *ok as f64 / *n_u as f64
            );
        }
    }

    // Context: the atlas formation-top surfaces at the same covered tops (not independent).
    let mut atlas_rows = Vec::new();
    for rf in &pkg.meta.references {
        let Some(u) = pkg.meta.column.iter().position(|c| c.id == rf.unit) else {
            continue;
        };
        if !rf.file.ends_with("_top.bin") {
            continue;
        }
        let Some(g) = pkg.reference(&rf.file) else {
            continue;
        };
        let err: Vec<f64> = obs.covered_tops[u]
            .iter()
            .filter_map(|o| {
                let v = g.sample_bilinear(o.p[0], o.p[1]);
                (!v.is_nan()).then(|| f64::from(v) - o.elev)
            })
            .collect();
        if err.len() >= 5 {
            let m = cv::metrics(&err, &[]);
            atlas_rows.push(format!(
                "| {} | {} | {} | {} |",
                pkg.meta.column[u].name,
                m.n,
                f(m.rmse),
                f(m.bias)
            ));
        }
    }
    if !atlas_rows.is_empty() {
        println!(
            "\nThe county atlas formation-top surfaces (MGS) at the same covered tops, for context only (they were drawn from these wells plus other data):\n"
        );
        println!("| Unit | n | RMSE (m) | Bias (m) |");
        println!("|---|---|---|---|");
        for l in atlas_rows {
            println!("{l}");
        }
    }
    r.column = rows;
}

// ---------------------------------------------------------------- censored constraints

fn censored_report(pkg: &Pkg, r: &mut Report) {
    let (tops, below) = bedrock_obs(pkg);
    if tops.len() < 20 || below.is_empty() {
        return;
    }
    println!(
        "\n### Using the \"bedrock is deeper than here\" wells ({} km blocks; tops and constraints held out together)\n",
        BLOCK_M / 1000.0
    );
    println!(
        "| Model | Held-out tops: RMSE (m) | MAE (m) | Bias (m) | In 95% band | Held-out constraints violated | Constraints used |"
    );
    println!("|---|---|---|---|---|---|---|");
    let fold = |p: [f64; 2]| cv::block_fold(p, BLOCK_M, FOLDS, SEED);
    for (name, m, use_c) in [
        ("IDW, tops only", Method::Idw { power: 2.0, k: 12 }, None),
        ("Kriging, tops only", best(), None),
        (
            "Kriging + constraints where P(violated) ≥ 5%",
            best(),
            Some(0.05),
        ),
        (
            "Kriging + constraints where P(violated) ≥ 25%",
            best(),
            Some(0.25),
        ),
        (
            "Kriging + constraints where P(violated) ≥ 50%",
            best(),
            Some(0.5),
        ),
    ] {
        let (mut err, mut var) = (Vec::new(), Vec::new());
        let (mut viol, mut n_c, mut used) = (0usize, 0usize, 0usize);
        for f in 0..FOLDS {
            let tr_t: Vec<Obs> = tops.iter().filter(|o| fold(o.p) != f).copied().collect();
            let tr_b: Vec<Obs> = below.iter().filter(|o| fold(o.p) != f).copied().collect();
            let s = if let Some(min_p) = use_c {
                let (s, u) = bedrock::fit_censored_p(&m, &tr_t, &tr_b, min_p);
                used += u.imputed;
                s
            } else {
                bedrock::fit(&m, &tr_t)
            };
            let te: Vec<&Obs> = tops.iter().filter(|o| fold(o.p) == f).collect();
            let p = cv::par_map(te.len(), |i| s.elev(te[i].p, te[i].ground));
            for (o, p) in te.iter().zip(p) {
                err.push(p.mean - o.elev());
                var.push(p.var);
            }
            let tb: Vec<&Obs> = below.iter().filter(|o| fold(o.p) == f).collect();
            let d = cv::par_map(tb.len(), |i| s.depth(tb[i].p).mean);
            for (o, d) in tb.iter().zip(d) {
                n_c += 1;
                viol += usize::from(d < o.depth);
            }
        }
        let mt = cv::metrics(&err, &var);
        let vr = viol as f64 / n_c.max(1) as f64;
        println!(
            "| {name} | {} | {} | {} | {} | {:.1}% of {n_c} | {} |",
            f(mt.rmse),
            f(mt.mae),
            f(mt.bias),
            pct(mt.cover_95),
            vr * 100.0,
            if use_c.is_some() {
                format!("{:.0} per fold", used as f64 / FOLDS as f64)
            } else {
                "–".into()
            }
        );
        r.censored_cv.push((name.into(), mt, vr, used));
    }
}

// ---------------------------------------------------------------- sediment texture

fn texture_report(pkg: &Pkg, r: &mut Report) {
    use engine::texture::{self, TexMethod};
    let s = texture::samples(&pkg.wells, &pkg.intervals);
    if s.len() < 1000 {
        return;
    }
    let coarse = s.iter().filter(|x| x.coarse).count();
    println!(
        "\n### Sand and gravel in the glacial sediments ({} km blocks of wells held out)\n",
        BLOCK_M / 1000.0
    );
    println!(
        "{} samples every {} m down coarse (sand, gravel) and fine (clay, silt, till) log intervals; {:.0}% coarse.",
        s.len(),
        texture::STEP_M,
        100.0 * coarse as f64 / s.len() as f64
    );
    if let Some(st) = texture::structure(&s, SEED) {
        println!(
            "Indicator variograms: down-hole range {:.1} m, between wells at the same elevation {:.0} m, so one metre vertically counts as {:.0} m horizontally.\n",
            st.vertical.range, st.horizontal.range, st.ratio
        );
    }
    println!(
        "| Method | Brier score (lower is better) | Skill vs the overall proportion | Right at P ≥ 0.5 |"
    );
    println!("|---|---|---|---|");
    let mut kriging = None;
    let mut raw_rel = None;
    for (m, cal) in [
        (TexMethod::Proportion, false),
        (TexMethod::Nearest, false),
        (TexMethod::Idw, false),
        (TexMethod::Idw, true),
        (TexMethod::Kriging, false),
        (TexMethod::Kriging, true),
    ] {
        let sc = texture::cross_validate(&s, m, cal, BLOCK_M, FOLDS, SEED);
        let name = if cal {
            format!("{}, calibrated (λ ≈ {:.2})", m.name(), sc.shrink)
        } else {
            m.name().to_string()
        };
        println!(
            "| {} | {:.4} | {:+.1}% | {:.1}% |",
            name,
            sc.brier,
            sc.skill * 100.0,
            sc.accuracy * 100.0
        );
        if m == TexMethod::Kriging {
            if cal {
                kriging = Some(sc.clone());
            } else {
                raw_rel = Some(sc.reliability.clone());
            }
        }
        r.texture.push((name, sc));
    }
    if let Some(k) = kriging {
        println!(
            "\nCalibration: held-out samples grouped by predicted P(sand and gravel), before and after calibration.\n"
        );
        println!(
            "| Predicted | Raw: mean prediction → observed | Calibrated: mean prediction → observed | Samples (calibrated) |"
        );
        println!("|---|---|---|---|");
        let raw = raw_rel.unwrap_or_default();
        for b in 0..10 {
            let cell = |rel: &texture::Reliability| {
                if rel.count.get(b).copied().unwrap_or(0) > 0 {
                    format!("{:.2} → {:.2}", rel.predicted[b], rel.observed[b])
                } else {
                    "–".into()
                }
            };
            println!(
                "| {:.1}–{:.1} | {} | {} | {} |",
                b as f64 / 10.0,
                (b + 1) as f64 / 10.0,
                cell(&raw),
                cell(&k.reliability),
                k.reliability.count[b]
            );
        }
    }
}
