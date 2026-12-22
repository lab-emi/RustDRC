#![deny(unsafe_code)]

//! Serializable physical rule decks and process stacks.

pub mod importer;

use std::collections::{BTreeMap, BTreeSet};

use rustdrc_geom::{AnglePolicy, Error, Metric, Result, WellSide};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Schema {
    #[default]
    #[serde(rename = "rustdrc.deck.v1")]
    V1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pdk {
    #[serde(rename = "ihp-sg13g2")]
    IhpSg13g2,
    #[serde(rename = "sky130A")]
    Sky130A,
    #[serde(rename = "gf180mcuD")]
    Gf180mcuD,
}

impl Pdk {
    pub fn name(self) -> &'static str {
        match self {
            Self::IhpSg13g2 => "ihp-sg13g2",
            Self::Sky130A => "sky130A",
            Self::Gf180mcuD => "gf180mcuD",
        }
    }

    pub fn maximal(self) -> Result<Deck> {
        if self != Self::IhpSg13g2 {
            return Err(Error::new(
                "deck.profile",
                "maximal is available only for ihp-sg13g2",
            ));
        }
        Deck::from_json(include_bytes!(
            "../../../fixtures/pdk/ihp-sg13g2-maximal-drc-deck.json"
        ))
    }

    pub fn builtin(self) -> Result<Deck> {
        let json = match self {
            Self::IhpSg13g2 => include_str!("../../../fixtures/pdk/ihp-sg13g2-drc-deck.json"),
            Self::Sky130A => include_str!("../../../fixtures/pdk/sky130A-drc-deck.json"),
            Self::Gf180mcuD => include_str!("../../../fixtures/pdk/gf180mcuD-drc-deck.json"),
        };
        Deck::from_json(json.as_bytes())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Suite {
    Main,
    Antenna,
    Density,
    Latchup,
    All,
}

impl Suite {
    pub fn selects(self, tag: Self) -> bool {
        self == Self::All || self == tag
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deck {
    pub schema: Schema,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdk: Option<Pdk>,
    pub grid_nm: i64,
    pub layers: BTreeMap<String, Layer>,
    pub rules: Vec<Rule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<Process>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub import_diagnostics: Vec<importer::Diagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Layer {
    Gds {
        gds_layer: u16,
        gds_datatype: u16,
    },
    Or {
        a: String,
        b: String,
    },
    And {
        a: String,
        b: String,
    },
    Not {
        a: String,
        b: String,
    },
    Xor {
        a: String,
        b: String,
    },
    Size {
        layer: String,
        dx_nm: i64,
        dy_nm: i64,
    },
    Squares {
        layer: String,
        #[serde(default)]
        size_nm: Option<i64>,
        #[serde(default)]
        invert: bool,
    },
    /// Whole left polygons with positive area inside the right mask.
    Overlapping {
        a: String,
        b: String,
    },
    Interacting {
        a: String,
        b: String,
    },
}

impl Layer {
    pub fn sources(&self) -> impl Iterator<Item = &str> {
        match self {
            Self::Gds { .. } => [None, None],
            Self::Size { layer, .. } | Self::Squares { layer, .. } => [Some(layer.as_str()), None],
            Self::Or { a, b }
            | Self::And { a, b }
            | Self::Not { a, b }
            | Self::Xor { a, b }
            | Self::Overlapping { a, b }
            | Self::Interacting { a, b } => [Some(a.as_str()), Some(b.as_str())],
        }
        .into_iter()
        .flatten()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub suite: Suite,
    pub check: Check,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Check {
    MinWidth {
        layer: String,
        min_nm: i64,
    },
    MinSpacing {
        layer: String,
        min_nm: i64,
        #[serde(default)]
        metric: Metric,
        #[serde(default)]
        include_notch: bool,
    },
    SameNetSpacing {
        layer: String,
        min_nm: i64,
        #[serde(default)]
        metric: Metric,
        #[serde(default)]
        connections: Vec<[String; 2]>,
    },
    WideMetalSpacing {
        layer: String,
        width_nm: i64,
        run_nm: i64,
        min_nm: i64,
    },
    EolSpacing {
        layer: String,
        width_nm: i64,
        space_nm: i64,
        within_nm: i64,
        #[serde(default)]
        min_prl_nm: i64,
    },
    EolEnclosure {
        outer: String,
        inner: String,
        width_nm: i64,
        run_nm: i64,
        min_nm: i64,
    },
    TwoLayerSpacing {
        a: String,
        b: String,
        min_nm: i64,
        #[serde(default)]
        metric: Metric,
        #[serde(default)]
        allow_interaction: bool,
    },
    Enclosure {
        outer: String,
        inner: String,
        min_nm: i64,
        #[serde(default)]
        opposite_nm: Option<i64>,
    },
    MinArea {
        layer: String,
        min_nm2: i64,
    },
    MinHoleArea {
        layer: String,
        min_nm2: i64,
    },
    Notch {
        layer: String,
        min_nm: i64,
    },
    OffGrid {
        layer: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        exclude_circles: bool,
    },
    Angle {
        layer: String,
        policy: AnglePolicy,
    },
    Forbidden {
        layer: String,
    },
    MaxWidth {
        layer: String,
        max_nm: i64,
    },
    ExactSize {
        layer: String,
        size_nm: i64,
    },
    MaxEdge {
        layer: String,
        max_nm: i64,
    },
    MaxArea {
        layer: String,
        max_nm2: i64,
        #[serde(default)]
        global: bool,
    },
    RoundPad {
        layer: String,
        #[serde(default)]
        allow_octagon: bool,
    },
    Density {
        layer: String,
        #[serde(default)]
        window_nm: [i64; 2],
        #[serde(default)]
        step_nm: [i64; 2],
        #[serde(default)]
        global: bool,
        min_ppm: u32,
        max_ppm: u32,
    },
    Latchup {
        active: String,
        well: String,
        taps: String,
        side: WellSide,
        max_nm: i64,
    },
    Antenna {
        layer: String,
        #[serde(default)]
        gate: Option<String>,
        metric: AntennaMetric,
        #[serde(default)]
        accumulation: Accumulation,
        limit: Fraction,
        #[serde(default)]
        diode: DiodeModel,
        #[serde(default)]
        inclusive: bool,
        #[serde(default)]
        diode_condition: Option<DiodeCondition>,
        #[serde(default)]
        marker: AntennaMarker,
    },
}

impl Check {
    pub fn category(&self) -> &'static str {
        match self {
            Self::MinWidth { .. } => "min_width",
            Self::MinSpacing { .. } => "min_spacing",
            Self::SameNetSpacing { .. } => "same_net_spacing",
            Self::WideMetalSpacing { .. } => "wide_metal_spacing",
            Self::EolSpacing { .. } => "eol_spacing",
            Self::EolEnclosure { .. } => "eol_enclosure",
            Self::TwoLayerSpacing { .. } => "two_layer_spacing",
            Self::Enclosure { .. } => "enclosure",
            Self::MinArea { .. } => "min_area",
            Self::MinHoleArea { .. } => "min_hole_area",
            Self::Notch { .. } => "notch",
            Self::OffGrid { .. } => "off_grid",
            Self::Angle { policy, .. } => match policy {
                AnglePolicy::Acute87 => "acute_corner",
                AnglePolicy::OrthogonalOnly => "orthogonal_only",
                AnglePolicy::OctilinearOnly => "octilinear_only",
            },
            Self::Forbidden { .. } => "forbidden",
            Self::MaxWidth { .. } => "max_width",
            Self::ExactSize { .. } => "exact_size",
            Self::MaxEdge { .. } => "max_edge",
            Self::MaxArea { .. } => "max_area",
            Self::RoundPad { .. } => "round_pad",
            Self::Density { .. } => "density",
            Self::Latchup { .. } => "latchup",
            Self::Antenna { .. } => "antenna",
        }
    }

    pub fn layers(&self) -> Vec<&str> {
        match self {
            Self::MinWidth { layer, .. }
            | Self::MinSpacing { layer, .. }
            | Self::WideMetalSpacing { layer, .. }
            | Self::EolSpacing { layer, .. }
            | Self::MinArea { layer, .. }
            | Self::MinHoleArea { layer, .. }
            | Self::Notch { layer, .. }
            | Self::OffGrid { layer, .. }
            | Self::Angle { layer, .. }
            | Self::Forbidden { layer }
            | Self::MaxWidth { layer, .. }
            | Self::ExactSize { layer, .. }
            | Self::MaxArea { layer, .. }
            | Self::MaxEdge { layer, .. }
            | Self::RoundPad { layer, .. }
            | Self::Density { layer, .. }
            | Self::Antenna { layer, .. } => vec![layer],
            Self::TwoLayerSpacing { a, b, .. } => vec![a, b],
            Self::Enclosure { outer, inner, .. } | Self::EolEnclosure { outer, inner, .. } => {
                vec![outer, inner]
            }
            Self::Latchup {
                active, well, taps, ..
            } => vec![active, well, taps],
            Self::SameNetSpacing {
                layer, connections, ..
            } => {
                let mut out = vec![layer.as_str()];
                out.extend(connections.iter().flatten().map(String::as_str));
                out
            }
        }
    }

    pub fn halo_nm(&self) -> i64 {
        match self {
            Self::MinWidth { min_nm, .. }
            | Self::MinSpacing { min_nm, .. }
            | Self::SameNetSpacing { min_nm, .. }
            | Self::TwoLayerSpacing { min_nm, .. }
            | Self::WideMetalSpacing { min_nm, .. }
            | Self::Notch { min_nm, .. } => *min_nm,
            Self::EolSpacing {
                space_nm,
                within_nm,
                ..
            } => space_nm.saturating_add(*within_nm),
            Self::EolEnclosure { min_nm, .. } => *min_nm,
            Self::Enclosure {
                min_nm,
                opposite_nm,
                ..
            } => opposite_nm.unwrap_or(*min_nm),
            Self::Latchup { max_nm, .. } => *max_nm,
            _ => 0,
        }
    }

    fn validate(&self) -> bool {
        let pos = |n: i64| (1..=1_000_000_000).contains(&n);
        match self {
            Self::WideMetalSpacing {
                width_nm,
                run_nm,
                min_nm,
                ..
            } => [*width_nm, *run_nm, *min_nm].into_iter().all(pos),
            Self::EolSpacing {
                width_nm,
                space_nm,
                within_nm,
                min_prl_nm,
                ..
            } => {
                pos(*width_nm)
                    && pos(*space_nm)
                    && [within_nm, min_prl_nm]
                        .into_iter()
                        .all(|n| (0..=1_000_000_000).contains(n))
            }
            Self::EolEnclosure {
                width_nm,
                run_nm,
                min_nm,
                ..
            } => [*width_nm, *run_nm, *min_nm].into_iter().all(pos),
            Self::Enclosure {
                min_nm,
                opposite_nm,
                ..
            } => {
                (*min_nm == 0 || pos(*min_nm)) && opposite_nm.is_none_or(|n| n >= *min_nm && pos(n))
            }
            Self::MinArea { min_nm2, .. } | Self::MinHoleArea { min_nm2, .. } => *min_nm2 > 0,
            Self::Density {
                window_nm,
                step_nm,
                min_ppm,
                max_ppm,
                global,
                ..
            } => {
                (*global || window_nm.iter().chain(step_nm).copied().all(pos))
                    && min_ppm <= max_ppm
                    && *max_ppm <= 1_000_000
            }
            Self::Antenna {
                limit,
                diode,
                diode_condition,
                marker,
                accumulation,
                ..
            } => {
                limit.num > 0
                    && limit.valid()
                    && diode.valid()
                    && diode_condition.is_none_or(|condition| condition.threshold_nm2 > 0)
                    && (*marker == AntennaMarker::Gate || *accumulation == Accumulation::Partial)
            }
            Self::OffGrid { .. }
            | Self::Angle { .. }
            | Self::Forbidden { .. }
            | Self::RoundPad { .. } => true,
            Self::MaxWidth { max_nm, .. } | Self::MaxEdge { max_nm, .. } => pos(*max_nm),
            Self::ExactSize { size_nm, .. } => pos(*size_nm),
            Self::MaxArea { max_nm2, .. } => *max_nm2 > 0,
            _ => pos(self.halo_nm()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntennaMetric {
    Area,
    Sidewall,
    Cut,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntennaMarker {
    #[default]
    Gate,
    Conductor,
    Both,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiodeCondition {
    pub threshold_nm2: u64,
    pub above: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Accumulation {
    #[default]
    Partial,
    Cumulative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fraction {
    pub num: u64,
    #[serde(default = "one")]
    pub den: u64,
}

const fn one() -> u64 {
    1
}

impl Fraction {
    pub const fn integer(num: u64) -> Self {
        Self { num, den: 1 }
    }
    fn valid(self) -> bool {
        self.den != 0
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiodeModel {
    #[default]
    None,
    /// Add k times the diode area to the denominator.
    GateAreaMultiplier { multiplier: Fraction },
    /// Use a separate limit once sufficient diode area is connected.
    Threshold { min_diode_nm2: u64, limit: Fraction },
    /// Use intercept + slope × connected diode area in square micrometers.
    Linear {
        intercept: Fraction,
        slope_per_um2: Fraction,
    },
    /// Interpolate between diode-area/ratio knots, then clamp at the last knot.
    Curve { points: Vec<DiodePoint> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiodePoint {
    pub area_nm2: u64,
    pub limit: Fraction,
}

impl DiodeModel {
    fn valid(&self) -> bool {
        match self {
            Self::None => true,
            Self::GateAreaMultiplier { multiplier } => multiplier.valid(),
            Self::Threshold {
                min_diode_nm2,
                limit,
            } => *min_diode_nm2 > 0 && limit.valid(),
            Self::Linear {
                intercept,
                slope_per_um2,
            } => intercept.valid() && slope_per_um2.valid(),
            Self::Curve { points } => {
                !points.is_empty()
                    && points[0].area_nm2 > 0
                    && points.iter().all(|p| p.limit.valid())
                    && points.windows(2).all(|p| p[0].area_nm2 < p[1].area_nm2)
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    pub gate: String,
    /// Optional diode geometry. Contacts are the only means of connecting it
    /// into a gate component unless the deck explicitly defines another link.
    pub diode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secondary_diodes: Vec<String>,
    pub steps: Vec<ProcessStep>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessKind {
    Seed,
    Poly,
    Contact,
    Metal,
    Via,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessStep {
    pub layer: String,
    pub kind: ProcessKind,
    #[serde(default)]
    pub connects_to: Vec<String>,
    #[serde(default)]
    pub thickness_nm: i64,
}

impl Deck {
    pub fn from_json(data: &[u8]) -> Result<Self> {
        let deck: Self =
            serde_json::from_slice(data).map_err(|e| Error::new("deck.json", e.to_string()))?;
        deck.validate()?;
        Ok(deck)
    }

    pub fn validate(&self) -> Result<()> {
        if self.grid_nm <= 0 || self.grid_nm > 1_000_000_000 || self.name.is_empty() {
            return Err(Error::new(
                "deck.grid",
                "a named deck requires a positive manufacturing grid",
            ));
        }
        let mut halos = BTreeMap::new();
        for name in self.layers.keys() {
            self.layer_halo(name, &mut halos, &mut BTreeSet::new())?;
        }
        let mut seen = BTreeSet::new();
        for rule in &self.rules {
            if rule.id.is_empty()
                || rule.id.chars().any(|c| c.is_control())
                || !seen.insert(rule.id.as_str())
            {
                return Err(Error::new(
                    "deck.rule_id",
                    format!("empty, invalid or duplicate rule ID {:?}", rule.id),
                ));
            }
            let expected = match rule.check {
                Check::Antenna { .. } => Suite::Antenna,
                Check::Forbidden { .. } if rule.suite == Suite::Antenna => Suite::Antenna,
                Check::Density { .. } => Suite::Density,
                Check::Latchup { .. } => Suite::Latchup,
                _ => Suite::Main,
            };
            if rule.suite != expected || !rule.check.validate() {
                return Err(Error::new(
                    "deck.rule",
                    format!("invalid suite or parameters for {}", rule.id),
                ));
            }
            for layer in rule.check.layers() {
                if !self.layers.contains_key(layer) {
                    return Err(Error::new(
                        "deck.layer",
                        format!("{} names missing layer {layer}", rule.id),
                    ));
                }
            }
        }
        if let Some(process) = &self.process {
            process.validate(self)?;
        } else if self.rules.iter().any(|rule| rule.suite == Suite::Antenna) {
            return Err(Error::new(
                "deck.process",
                "antenna rules require a process stack",
            ));
        }
        Ok(())
    }

    fn layer_halo<'a>(
        &'a self,
        name: &'a str,
        memo: &mut BTreeMap<&'a str, i64>,
        visiting: &mut BTreeSet<&'a str>,
    ) -> Result<i64> {
        if let Some(&v) = memo.get(name) {
            return Ok(v);
        }
        if visiting.len() >= 128 || !visiting.insert(name) {
            return Err(Error::new(
                "deck.layer_cycle",
                format!("cyclic or excessively deep derivation involving {name}"),
            ));
        }
        let layer = self
            .layers
            .get(name)
            .ok_or_else(|| Error::new("deck.layer", format!("unknown layer {name}")))?;
        let mut h = 0;
        for input in layer.sources() {
            h = h.max(self.layer_halo(input, memo, visiting)?);
        }
        if let Layer::Squares {
            size_nm: Some(size),
            ..
        } = layer
            && !(1..=1_000_000_000).contains(size)
        {
            return Err(Error::new("deck.layer_size", "invalid square size"));
        }
        if let Layer::Size { dx_nm, dy_nm, .. } = layer {
            if dx_nm.unsigned_abs().max(dy_nm.unsigned_abs()) > 1_000_000_000 {
                return Err(Error::new(
                    "deck.layer_size",
                    format!("sizing range exceeded for {name}"),
                ));
            }
            h += dx_nm.abs().max(dy_nm.abs());
        }
        visiting.remove(name);
        memo.insert(name, h);
        Ok(h)
    }

    pub fn max_rule_halo_nm(&self, suite: Suite) -> Result<i64> {
        let mut memo = BTreeMap::new();
        let mut halo = 0;
        for rule in self.rules.iter().filter(|r| suite.selects(r.suite)) {
            let mut radius = 0;
            for layer in rule.check.layers() {
                radius = radius.max(self.layer_halo(layer, &mut memo, &mut BTreeSet::new())?);
            }
            halo = halo.max(rule.check.halo_nm() + 2 * radius);
        }
        Ok(halo)
    }
}

impl Process {
    fn validate(&self, deck: &Deck) -> Result<()> {
        let mut prior = BTreeSet::new();
        let mut steps = BTreeMap::new();
        for step in &self.steps {
            if step.thickness_nm < 0
                || step.thickness_nm > 1_000_000_000
                || !deck.layers.contains_key(&step.layer)
                || step.connects_to.iter().any(|s| !prior.contains(s.as_str()))
                || !prior.insert(step.layer.as_str())
            {
                return Err(Error::new(
                    "deck.process_step",
                    format!("invalid process step {}", step.layer),
                ));
            }
            steps.insert(step.layer.as_str(), step);
        }
        let seed = |layer: &str| {
            steps
                .get(layer)
                .is_some_and(|s| s.kind == ProcessKind::Seed)
        };
        let mut diodes = BTreeSet::new();
        if !seed(&self.gate)
            || self
                .diode
                .iter()
                .chain(&self.secondary_diodes)
                .any(|diode| !seed(diode) || diode == &self.gate || !diodes.insert(diode.as_str()))
        {
            return Err(Error::new(
                "deck.process_seed",
                "gate and diodes must be distinct seed layers",
            ));
        }
        let order: BTreeMap<_, _> = self
            .steps
            .iter()
            .enumerate()
            .map(|(i, step)| (step.layer.as_str(), i))
            .collect();
        for rule in &deck.rules {
            if let Check::Antenna {
                layer,
                gate,
                metric,
                ..
            } = &rule.check
            {
                let step = steps.get(layer.as_str()).ok_or_else(|| {
                    Error::new(
                        "deck.antenna_layer",
                        format!("{} has no process step", rule.id),
                    )
                })?;
                let gate = gate.as_deref().unwrap_or(&self.gate);
                if !seed(gate) || diodes.contains(gate) || order[gate] >= order[layer.as_str()] {
                    return Err(Error::new(
                        "deck.antenna_gate",
                        format!(
                            "{} requires a gate seed before its measurement step",
                            rule.id
                        ),
                    ));
                }
                let valid = match metric {
                    AntennaMetric::Area => {
                        matches!(step.kind, ProcessKind::Metal | ProcessKind::Poly)
                    }
                    AntennaMetric::Cut => {
                        matches!(step.kind, ProcessKind::Contact | ProcessKind::Via)
                    }
                    AntennaMetric::Sidewall => {
                        step.thickness_nm > 0
                            && matches!(step.kind, ProcessKind::Metal | ProcessKind::Poly)
                    }
                };
                if !valid {
                    return Err(Error::new(
                        "deck.antenna_metric",
                        format!("{} has an invalid process metric", rule.id),
                    ));
                }
            }
        }
        Ok(())
    }
}
