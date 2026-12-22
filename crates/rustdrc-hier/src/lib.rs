#![deny(unsafe_code)]

//! Hierarchy traversal, exact derived layers and spatially tiled rule evaluation.

mod artwork;
mod density;
mod engine;
mod layers;
mod layout;

pub use engine::{
    RuleFinding, evaluate_with_layers, evaluate_with_precomputed_layers, local_checks,
    local_checks_with_device, suite_needed_layers,
};
pub use layers::Layers;
pub use layout::{Layout, MaskRegions, Units, active_masks};

pub use rustdrc_geom::{DeviceChoice, DeviceDecision, ResourceLimits};

mod profile;
pub use profile::{Profile, Timing};
mod extract;
mod tiles;
pub use tiles::{LayerBatch, latchup_with_seeds};
