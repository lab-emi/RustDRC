#![deny(unsafe_code)]

//! Hierarchy traversal, exact derived layers and spatially tiled rule evaluation.

mod engine;
mod layers;
mod layout;

pub use engine::{RuleFinding, local_checks};
pub use layers::Layers;
pub use layout::{Layout, MaskRegions, Units};

pub use rustdrc_geom::ResourceLimits;
