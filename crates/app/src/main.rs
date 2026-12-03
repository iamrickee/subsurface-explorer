//! Minnesota Subsurface Explorer: the desktop app.
//!
//! ```text
//! subsurface-explorer [--data DIR] [--county NAME] [--camera E,N,MPP] [--section E,N,E,N,...] [--export FILE.svg|.png] [--bench] [--fullscreen] [--screenshot FILE.png]
//! ```
//!
//! `--data` is the processed-data directory (default `data/processed`, built
//! by `ingest build`). `--county` opens a county straight away. `--bench`
//! runs a scripted pan/zoom tour with vsync off, prints frame-time statistics
//! and exits. `--camera` starts centred on easting E, northing N (UTM 15N) at
//! MPP metres per point. `--screenshot` saves the window once everything has
//! loaded, then exits.

mod app;
mod bench;
mod data;
mod png;
mod section_ui;

use std::path::PathBuf;

struct Args {
    data: PathBuf,
    opts: app::Options,
    fullscreen: bool,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        data: PathBuf::from("data/processed"),
        opts: app::Options {
            county: None,
            bench: false,
            screenshot: None,
            camera: None,
            section: None,
            export: None,
        },
        fullscreen: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--data" => a.data = it.next().ok_or("--data needs a directory")?.into(),
            "--county" => a.opts.county = Some(it.next().ok_or("--county needs a name")?),
            "--bench" => a.opts.bench = true,
            "--fullscreen" => a.fullscreen = true,
            "--export" => {
                a.opts.export = Some(it.next().ok_or("--export needs FILE.svg or FILE.png")?)
            }
            "--section" => {
                let v: Vec<f64> = it
                    .next()
                    .ok_or("--section needs E,N,E,N[,...]")?
                    .split(',')
                    .map(|s| s.trim().parse::<f64>())
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("--section: {e}"))?;
                if v.len() < 4 || !v.len().is_multiple_of(2) {
                    return Err("--section needs at least two E,N vertices".into());
                }
                a.opts.section = Some(v.chunks(2).map(|c| [c[0], c[1]]).collect());
            }
            "--screenshot" => {
                a.opts.screenshot = Some(it.next().ok_or("--screenshot needs a file")?.into())
            }
            "--camera" => {
                let v: Vec<f64> = it
                    .next()
                    .ok_or("--camera needs E,N,MPP")?
                    .split(',')
                    .map(|s| s.trim().parse::<f64>())
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("--camera: {e}"))?;
                let [e, n, mpp] = v[..] else {
                    return Err("--camera needs E,N,MPP".into());
                };
                a.opts.camera = Some(render::Camera {
                    center: [e, n],
                    mpp,
                });
            }
            "-h" | "--help" => {
                println!(
                    "usage: subsurface-explorer [--data DIR] [--county NAME] [--camera E,N,MPP] [--section E,N,E,N,...] [--export FILE.svg|.png] [--bench] [--fullscreen] [--screenshot FILE.png]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other:?} (try --help)")),
        }
    }
    Ok(a)
}

fn main() {
    let a = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let state = match data::load_state(&a.data) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "Can't read the processed data in {}: {e}\n\
                 Build it with `cargo run --release -p ingest -- build --state` \
                 (and `build <County>` for county packages), or pass --data DIR.",
                a.data.display()
            );
            std::process::exit(1);
        }
    };
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Minnesota Subsurface Explorer")
            .with_inner_size([1400.0, 900.0]),
        ..Default::default()
    };
    if a.fullscreen {
        // A borderless window covering a 1080p screen (`with_fullscreen` isn't
        // honoured at start-up here).
        options.viewport = options
            .viewport
            .with_decorations(false)
            .with_position([0.0, 0.0])
            .with_inner_size([1920.0, 1080.0]);
    } else if a.opts.bench {
        options.viewport = options
            .viewport
            .with_inner_size([1600.0, 900.0])
            .with_resizable(false);
    }
    if a.opts.bench {
        options.wgpu_options.surface.present_mode = eframe::wgpu::PresentMode::AutoNoVsync;
    }
    let opts = a.opts;
    let r = eframe::run_native(
        "subsurface-explorer",
        options,
        Box::new(move |cc| {
            app::App::new(cc, state, opts)
                .map(|a| Box::new(a) as Box<dyn eframe::App>)
                .map_err(|e| e.into())
        }),
    );
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
