#![deny(unsafe_code)]

//! Hierarchy traversal, exact derived layers and spatially tiled rule evaluation.

mod engine;
mod layers;
mod layout;

pub use engine::{RuleFinding, local_checks, local_checks_with_device};
pub use layers::Layers;
pub use layout::{Layout, MaskRegions, Units};

pub use rustdrc_geom::{DeviceChoice, DeviceDecision, ResourceLimits};
