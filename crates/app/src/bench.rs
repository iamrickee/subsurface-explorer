//! `--bench`: drive the camera along a fixed path with vsync off and report
//! frame times, as evidence for the 60 fps interaction target.
//!
//! Phases: warm-up at the state view (not measured); a zoom-and-pan tour of
//! the state base map; open Dakota County (load time reported, not counted as
//! frames); then a tour inside the county that pans continuously while zooming
//! between 60 m and 1.5 m per point, so tiles of every pyramid level stream in
//! while it moves. Each measured frame is the wall time between successive
//! frames, which includes CPU work, GPU work and presentation.

use crate::app::App;
use render::{Camera, LayerStats};
use std::f64::consts::PI;
use std::time::Instant;

const WARMUP_S: f64 = 1.5;
const STATE_S: f64 = 8.0;
const COUNTY_S: f64 = 12.0;
const LOAD_TIMEOUT_S: f64 = 60.0;
const BENCH_COUNTY: &str = "Dakota";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Warmup,
    State,
    Load,
    County,
    Done,
}

pub struct Step {
    pub camera: Option<Camera>,
    pub open: Option<usize>,
}

pub enum Action {
    Continue,
    Quit,
}

struct Sample {
    ms: f64,
    fallback: bool,
}

pub struct Bench {
    phase: Phase,
    t0: Option<f64>,
    last: Option<Instant>,
    load_started: Option<Instant>,
    samples: Vec<Sample>,
    report: Vec<String>,
    pixels: [f32; 2],
}

impl Default for Bench {
    fn default() -> Self {
        Self {
            phase: Phase::Warmup,
            t0: None,
            last: None,
            load_started: None,
            samples: Vec::new(),
            report: Vec::new(),
            pixels: [0.0; 2],
        }
    }
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

impl Bench {
    fn enter(&mut self, p: Phase, now: f64) {
        self.phase = p;
        self.t0 = Some(now);
        self.samples.clear();
    }

    /// The camera for this frame (and whether to open the bench county).
    pub fn camera(&mut self, now: f64, app: &App) -> Step {
        let t0 = *self.t0.get_or_insert(now);
        let t = now - t0;
        let state = app.bench_state_camera();
        self.pixels = app.bench_pixels();
        let mut step = Step {
            camera: None,
            open: None,
        };
        match self.phase {
            Phase::Warmup => {
                step.camera = Some(state);
                if t > WARMUP_S {
                    self.enter(Phase::State, now);
                }
            }
            Phase::State => {
                // In towards the Mille Lacs area and back out, panning as it goes.
                let s = (PI * t / STATE_S).sin();
                let target = [440_000.0, 5_120_000.0];
                step.camera = Some(Camera {
                    center: [
                        lerp(state.center[0], target[0], s)
                            + 20_000.0 * (2.0 * PI * t / 3.0).sin() * s,
                        lerp(state.center[1], target[1], s),
                    ],
                    mpp: state.mpp * (25.0 / state.mpp).powf(s),
                });
                if t > STATE_S {
                    self.finish_phase("state view");
                    if let Some((i, _)) = app.bench_county(BENCH_COUNTY) {
                        step.open = Some(i);
                        self.load_started = Some(Instant::now());
                        self.enter(Phase::Load, now);
                    } else {
                        self.report.push(format!(
                            "{BENCH_COUNTY} is not in the data; county tour skipped"
                        ));
                        self.phase = Phase::Done;
                    }
                }
            }
            Phase::Load => {
                let (i, b) = app.bench_county(BENCH_COUNTY).unwrap();
                step.camera = Some(Camera::fit(&b, app.bench_viewport(), 0.06));
                if app.bench_county_ready(i) {
                    let s = self.load_started.map_or(0.0, |s| s.elapsed().as_secs_f64());
                    self.report.push(format!(
                        "{BENCH_COUNTY} package opened and first tiles shown in {s:.2} s"
                    ));
                    self.enter(Phase::County, now);
                } else if t > LOAD_TIMEOUT_S {
                    self.report.push(format!(
                        "{BENCH_COUNTY} did not load within {LOAD_TIMEOUT_S} s"
                    ));
                    self.phase = Phase::Done;
                }
            }
            Phase::County => {
                let (_, b) = app.bench_county(BENCH_COUNTY).unwrap();
                let (cx, cy) = ((b.xmin + b.xmax) / 2.0, (b.ymin + b.ymax) / 2.0);
                let zoom = 0.5 - 0.5 * (2.0 * PI * t / 6.0).cos();
                step.camera = Some(Camera {
                    center: [
                        cx + b.width() * 0.35 * (2.0 * PI * t / COUNTY_S).sin(),
                        cy + b.height() * 0.35 * (2.0 * PI * t / 7.0).sin(),
                    ],
                    mpp: (lerp(60f64.ln(), 1.5f64.ln(), zoom)).exp(),
                });
                if t > COUNTY_S {
                    self.finish_phase("county view (streaming 10 m tiles)");
                    self.phase = Phase::Done;
                }
            }
            Phase::Done => {}
        }
        step
    }

    /// Record the frame that just ran.
    pub fn after_frame(&mut self, state: &LayerStats, county: Option<&LayerStats>) -> Action {
        let now = Instant::now();
        let dt = self.last.map(|l| (now - l).as_secs_f64() * 1000.0);
        self.last = Some(now);
        if matches!(self.phase, Phase::State | Phase::County)
            && let Some(ms) = dt
        {
            let fallback = state.fallbacks > 0 || county.is_some_and(|c| c.fallbacks > 0);
            self.samples.push(Sample { ms, fallback });
        }
        if self.phase == Phase::Done {
            println!();
            for l in self.report.drain(..) {
                println!("{l}");
            }
            return Action::Quit;
        }
        Action::Continue
    }

    fn finish_phase(&mut self, name: &str) {
        // Drop the first frame of a phase (it includes the phase switch).
        let s = if self.samples.len() > 1 {
            &self.samples[1..]
        } else {
            &self.samples[..]
        };
        if s.is_empty() {
            self.report.push(format!("{name}: no frames"));
            return;
        }
        let mut ms: Vec<f64> = s.iter().map(|x| x.ms).collect();
        ms.sort_by(f64::total_cmp);
        let pct = |p: f64| ms[((ms.len() - 1) as f64 * p).round() as usize];
        let mean = ms.iter().sum::<f64>() / ms.len() as f64;
        let over = ms.iter().filter(|&&m| m > 1000.0 / 60.0).count();
        let fb = s.iter().filter(|x| x.fallback).count();
        self.report.push(format!(
            "{name} ({:.0}×{:.0} px map): {} frames, mean {:.0} fps; frame time p50 {:.2} ms, p95 {:.2} ms, p99 {:.2} ms, max {:.2} ms; \
             {over} frames ({:.1}%) over 16.7 ms; {fb} frames ({:.0}%) showed coarser tiles while finer ones loaded",
            self.pixels[0],
            self.pixels[1],
            ms.len(),
            1000.0 / mean,
            pct(0.5),
            pct(0.95),
            pct(0.99),
            ms[ms.len() - 1],
            100.0 * over as f64 / ms.len() as f64,
            100.0 * fb as f64 / ms.len() as f64,
        ));
    }
}
