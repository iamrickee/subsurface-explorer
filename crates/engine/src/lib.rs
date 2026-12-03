//! Modelling engine for Minnesota Subsurface Explorer. No GPU or UI
//! dependencies; compiles to `wasm32-unknown-unknown` (without the default
//! `parallel` feature).
//!
//! - [`variogram`]: empirical variograms and weighted least-squares model
//!   fitting (spherical, exponential, Gaussian; geometric anisotropy).
//! - [`interp`]: nearest neighbour, IDW and local ordinary kriging.
//! - [`surface`]: thickness-based surfaces (depth below ground, hurdle
//!   model for units that pinch out) and grid baking.
//! - [`cv`]: spatially blocked cross-validation and error metrics.
//! - [`synth`]: synthetic fields with known truth for the tests.

pub mod bedrock;
pub mod column;
pub mod cv;
pub mod interp;
pub mod kdtree;
pub mod linalg;
pub mod rng;
pub mod section;
pub mod surface;
pub mod synth;
pub mod texture;
pub mod variogram;

pub use interp::{Method, Pred};
