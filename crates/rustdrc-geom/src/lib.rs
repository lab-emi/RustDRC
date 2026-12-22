#![deny(unsafe_code)]

//! Integer layout geometry. The Cartesian y axis points up, and oriented
//! boundaries have material on their left.

mod arena;
mod boolean;
mod checks;
mod density;
mod distance;
mod index;
mod octilinear;
mod primitives;

pub use arena::{Region, RegionBuilder};
pub use boolean::{Boolean, Component};
pub use checks::*;
pub use density::{density_workload_profile, window_areas_with_device};
pub use distance::{Metric, Perimeter};
pub use index::{DisjointSet, SpatialIndex};
pub use primitives::{BBox, Corner, Edge, Point, Shape};
pub use rusteda_compute::device::{DeviceChoice, DeviceDecision};

use num_rational::BigRational;
use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[error("{code}: {message}")]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn limit(
        name: &'static str,
        observed: impl std::fmt::Display,
        maximum: impl std::fmt::Display,
    ) -> Self {
        Self::new(
            name,
            format!("resource limit exceeded ({observed} > {maximum})"),
        )
    }
}

/// Caps apply to the complete reachable layout, including expanded array entries.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceLimits {
    pub max_input_bytes: u64,
    pub max_shapes: usize,
    pub max_violations: usize,
    pub max_tiles: usize,
    pub max_memory_bytes: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 256 * 1024 * 1024,
            max_shapes: 4_000_000,
            max_violations: 250_000,
            max_tiles: 131_072,
            max_memory_bytes: 768 * 1024 * 1024,
        }
    }
}

impl ResourceLimits {
    pub fn shapes(self, n: usize) -> Result<()> {
        bounded("limit.shapes", n, self.max_shapes)
    }

    pub fn violations(self, n: usize) -> Result<()> {
        bounded("limit.violations", n, self.max_violations)
    }

    pub fn tiles(self, n: usize) -> Result<()> {
        bounded("limit.tiles", n, self.max_tiles)
    }

    pub fn memory(self, n: usize) -> Result<()> {
        bounded("limit.memory", n, self.max_memory_bytes)
    }

    pub fn after_reserving(self, bytes: usize) -> Result<Self> {
        self.memory(bytes)?;
        Ok(Self {
            max_memory_bytes: self.max_memory_bytes - bytes,
            ..self
        })
    }

    pub fn memory_for(self, count: usize, bytes_each: usize) -> Result<()> {
        let bytes = count.checked_mul(bytes_each).ok_or_else(|| {
            Error::new("limit.memory", "allocation size exceeds the address space")
        })?;
        self.memory(bytes)
    }
}

fn bounded(code: &'static str, n: usize, max: usize) -> Result<()> {
    if n > max {
        Err(Error::limit(code, n, max))
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct RadicalTerm {
    pub coefficient: String,
    pub radicand: String,
}

/// A rational or a sum of square roots divided by a common denominator.
/// Strings preserve precision through JSON readers with IEEE-754 numbers.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Measurement {
    pub unit: &'static str,
    pub numerator: String,
    pub denominator: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub radicals: Vec<RadicalTerm>,
}

impl Measurement {
    pub fn rational(unit: &'static str, n: i128, d: i128) -> Self {
        let v = num_rational::Ratio::new(n, d);
        Self {
            unit,
            numerator: v.numer().to_string(),
            denominator: v.denom().to_string(),
            radicals: Vec::new(),
        }
    }

    pub fn big(unit: &'static str, value: &BigRational) -> Self {
        Self {
            unit,
            numerator: value.numer().to_string(),
            denominator: value.denom().to_string(),
            radicals: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Finding {
    pub bbox_dbu: BBox,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub edges_dbu: Vec<Edge>,
    pub measured: Option<Measurement>,
    pub required: Measurement,
}

impl Finding {
    pub fn new(
        bbox: BBox,
        mut edges: Vec<Edge>,
        measured: Option<Measurement>,
        required: Measurement,
    ) -> Self {
        for edge in &mut edges {
            *edge = edge.canonical();
        }
        edges.sort_unstable();
        edges.dedup();
        Self {
            bbox_dbu: bbox,
            edges_dbu: edges,
            measured,
            required,
        }
    }
}

#[cfg(test)]
mod tests;

mod union_area;
pub use union_area::UnionArea;
mod artwork;
mod clip;
pub use artwork::{
    AnglePolicy, Dimension, check_angles, check_dimension, check_forbidden, check_max_area,
    circular,
};
