#![deny(unsafe_code)]

//! Antenna checks at manufacturing prefixes of a physical connection graph.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use num_bigint::BigInt;
use num_rational::BigRational;
use rustdrc_geom::{
    BBox, DisjointSet, Error, Finding, Measurement, Perimeter, Region, ResourceLimits, Result,
    Shape, SpatialIndex,
};
use rustdrc_hier::{Layers, MaskRegions, RuleFinding, Units};
use rustdrc_rules::{
    Accumulation, AntennaMarker, AntennaMetric, Check, Deck, DiodeModel, Fraction, ProcessKind,
    ProcessStep, Rule, Suite,
};

/// Activates one process layer at a time. Already formed components can
/// merge at later steps, while earlier measurements remain unchanged.
pub fn check_antenna(
    deck: &Deck,
    masks: &MaskRegions,
    units: Units,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    let process = deck
        .process
        .as_ref()
        .ok_or_else(|| Error::new("deck.process", "missing antenna process stack"))?;
    let mut layers = Layers::new(deck, masks, units, limits);
    let mut stages = Vec::new();
    let mut names = BTreeMap::new();
    let mut count = 0usize;
    let mut rules = BTreeMap::<&str, Vec<(usize, &Rule)>>::new();
    let mut gate_names = BTreeSet::from([process.gate.as_str()]);
    for (i, rule) in deck
        .rules
        .iter()
        .enumerate()
        .filter(|(_, r)| r.suite == Suite::Antenna)
    {
        if let Check::Antenna { layer, gate, .. } = &rule.check {
            rules.entry(layer.as_str()).or_default().push((i, rule));
            if let Some(gate) = gate {
                gate_names.insert(gate);
            }
        }
    }
    for step in &process.steps {
        let region = layers.get(&step.layer)?;
        let visit = rules
            .get(step.layer.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        names.insert(step.layer.as_str(), stages.len());
        stages.push(Stage {
            step,
            region,
            offset: count,
            index: None,
            rules: visit,
        });
        count = count.saturating_add(stages.last().map_or(0, |stage| stage.region.shapes().len()));
        limits.memory_for(count, 416)?;
    }
    let mut gates = BTreeMap::new();
    for &name in &gate_names {
        let id = names
            .get(name)
            .ok_or_else(|| Error::new("deck.antenna_gate", format!("missing gate stage {name}")))?;
        gates.insert(name, (stages[*id].offset, stages[*id].region.clone()));
    }
    let mut connectivity = Connectivity {
        labels: DisjointSet::new(count),
        charges: vec![Charge::default(); count],
    };
    let mut findings = Vec::new();
    let need_wall = rules.values().flatten().any(|(_, r)| {
        matches!(
            r.check,
            Check::Antenna {
                metric: AntennaMetric::Sidewall,
                ..
            }
        )
    });
    for s in 0..stages.len() {
        let (previous, remaining) = stages.split_at_mut(s);
        let stage = &mut remaining[0];
        let is_gate = gate_names.contains(stage.step.layer.as_str());
        let is_diode = process
            .diode
            .iter()
            .chain(&process.secondary_diodes)
            .any(|name| name == &stage.step.layer);
        for (i, shape) in stage.region.shapes().iter().enumerate() {
            let at = i + stage.offset;
            connectivity.charges[at].has_gate = is_gate;
            if is_diode {
                connectivity.charges[at].diode_area = shape.area2();
            }
            let mut quantity = Quantity::default();
            quantity.add_shape(shape, stage.step, need_wall);
            connectivity.charges[at]
                .by_kind
                .add(stage.step.kind, quantity);
        }
        let labels = stage.region.component_labels(limits)?;
        for (i, label) in labels.into_iter().enumerate() {
            connectivity.join(i + stage.offset, label + stage.offset);
        }
        for name in &stage.step.connects_to {
            let other = &previous[names[name.as_str()]];
            if let Some(index) = &other.index {
                for (i, shape) in stage.region.shapes().iter().enumerate() {
                    index.visit(shape.bbox(), |j| {
                        if shape.touches(&other.region.shapes()[j]) {
                            connectivity.join(i + stage.offset, j + other.offset);
                        }
                        Ok(())
                    })?;
                }
            }
        }
        if !stage.rules.is_empty() {
            let mut partial: BTreeMap<usize, Quantity> = BTreeMap::new();
            let mut conductors: BTreeMap<usize, Vec<BBox>> = BTreeMap::new();
            let measure_partial = stage.rules.iter().any(|(_, r)| {
                matches!(
                    r.check,
                    Check::Antenna {
                        accumulation: Accumulation::Partial,
                        ..
                    }
                )
            });
            let mark_conductors = stage.rules.iter().any(|(_, r)| {
                matches!(
                    r.check,
                    Check::Antenna {
                        marker: AntennaMarker::Conductor | AntennaMarker::Both,
                        ..
                    }
                )
            });
            if measure_partial {
                for (i, shape) in stage.region.shapes().iter().enumerate() {
                    let root = connectivity.labels.root(i + stage.offset);
                    if connectivity.charges[root].has_gate {
                        partial
                            .entry(root)
                            .or_default()
                            .add_shape(shape, stage.step, need_wall);
                        if mark_conductors {
                            conductors.entry(root).or_default().push(shape.bbox());
                        }
                    }
                }
            }
            let mut groups = BTreeMap::new();
            for &(rule, r) in stage.rules {
                let Check::Antenna {
                    gate,
                    metric,
                    accumulation,
                    limit,
                    diode,
                    inclusive,
                    diode_condition,
                    marker,
                    ..
                } = &r.check
                else {
                    continue;
                };
                let gate = gate.as_deref().unwrap_or(&process.gate);
                let (offset, region) = &gates[gate];
                let ordered = groups.entry(gate).or_insert_with(|| {
                    let mut roots: Vec<_> = (0..region.shapes().len())
                        .map(|i| (connectivity.labels.root(offset + i), i))
                        .collect();
                    roots.sort_unstable();
                    roots
                });
                for group in ordered.chunk_by(|a, b| a.0 == b.0) {
                    let root = group[0].0;
                    let charge = &connectivity.charges[root];
                    let quantity = match accumulation {
                        Accumulation::Partial => partial.get(&root),
                        Accumulation::Cumulative => charge.by_kind.get(stage.step.kind),
                    };
                    let Some(quantity) = quantity else {
                        continue;
                    };
                    let diode_area_nm2 = ratio(
                        BigInt::from(charge.diode_area) * BigInt::from(units.pm_per_dbu).pow(2),
                        2_000_000,
                    );
                    if diode_condition.is_some_and(|condition| {
                        (diode_area_nm2 > integer(condition.threshold_nm2)) != condition.above
                    }) {
                        continue;
                    }
                    let area2 = group.iter().map(|&(_, i)| region.shapes()[i].area2()).sum();
                    let (gate_area, max) =
                        adjusted(area2, *limit, diode, &diode_area_nm2, charge.diode_area);
                    let exceeds =
                        |cmp| cmp == Ordering::Greater || *inclusive && cmp == Ordering::Equal;
                    let measured = match metric {
                        AntennaMetric::Area | AntennaMetric::Cut if quantity.area > 0 => {
                            let ratio = integer(quantity.area) / &gate_area;
                            exceeds(ratio.cmp(&max)).then(|| Measurement::big("ratio", &ratio))
                        }
                        AntennaMetric::Sidewall if !quantity.sidewall.is_zero() => {
                            let scale = ratio(2000, units.pm_per_dbu) / &gate_area;
                            exceeds(quantity.sidewall.comparison(&scale, &max)?)
                                .then(|| quantity.sidewall.measurement("ratio", &scale))
                        }
                        _ => None,
                    };
                    if let Some(measured) = measured {
                        let conductors = if *marker != AntennaMarker::Gate {
                            conductors.get(&root).map(Vec::as_slice).unwrap_or_default()
                        } else {
                            &[]
                        };
                        let gate = group
                            .iter()
                            .filter(|_| *marker != AntennaMarker::Conductor)
                            .map(|&(_, i)| region.shapes()[i].bbox());
                        let required = Measurement::big("ratio", &max);
                        for bbox in gate.chain(conductors.iter().copied()) {
                            limits.violations(findings.len() + 1)?;
                            limits.memory_for(findings.len() + 1, 512)?;
                            findings.push(RuleFinding {
                                rule,
                                finding: Finding::new(
                                    bbox,
                                    Vec::new(),
                                    Some(measured.clone()),
                                    required.clone(),
                                ),
                            });
                        }
                    }
                }
            }
        }
        if !stage.region.is_empty() {
            stage.index = Some(SpatialIndex::new(
                stage.region.shapes().iter().map(Shape::bbox),
            ));
        }
    }
    findings.sort_unstable();
    findings.dedup();
    Ok(findings)
}

struct Stage<'a> {
    step: &'a ProcessStep,
    region: Arc<Region>,
    offset: usize,
    index: Option<SpatialIndex>,
    rules: &'a [(usize, &'a Rule)],
}

struct Connectivity {
    labels: DisjointSet,
    charges: Vec<Charge>,
}

impl Connectivity {
    fn join(&mut self, a: usize, b: usize) {
        if let Some((keep, lose)) = self.labels.union(a, b) {
            let other = std::mem::take(&mut self.charges[lose]);
            let current = &mut self.charges[keep];
            current.has_gate |= other.has_gate;
            current.diode_area += other.diode_area;
            for (kind, quantity) in other.by_kind.0 {
                current.by_kind.add(kind, quantity);
            }
        }
    }
}

#[derive(Clone, Default)]
struct Charge {
    has_gate: bool,
    diode_area: i128,
    by_kind: Quantities,
}

#[derive(Clone, Default)]
struct Quantities(Vec<(ProcessKind, Quantity)>);

impl Quantities {
    fn get(&self, kind: ProcessKind) -> Option<&Quantity> {
        self.0.iter().find(|(k, _)| *k == kind).map(|(_, q)| q)
    }

    fn add(&mut self, kind: ProcessKind, quantity: Quantity) {
        if kind == ProcessKind::Seed {
            return;
        }
        if let Some((_, current)) = self.0.iter_mut().find(|(k, _)| *k == kind) {
            current.area += quantity.area;
            current.sidewall.add_scaled(quantity.sidewall, 1);
        } else {
            self.0.push((kind, quantity));
        }
    }
}

#[derive(Clone, Default)]
struct Quantity {
    area: i128,
    sidewall: Perimeter,
}

impl Quantity {
    fn add_shape(&mut self, shape: &Shape, step: &ProcessStep, need_wall: bool) {
        self.area += shape.area2();
        if need_wall && step.thickness_nm > 0 {
            let mut p = Perimeter::default();
            p.add_shape(shape);
            self.sidewall.add_scaled(p, i128::from(step.thickness_nm));
        }
    }
}

fn integer(n: impl Into<BigInt>) -> BigRational {
    BigRational::from_integer(n.into())
}
fn ratio(n: impl Into<BigInt>, d: impl Into<BigInt>) -> BigRational {
    BigRational::new(n.into(), d.into())
}
fn fraction(f: Fraction) -> BigRational {
    ratio(f.num, f.den)
}

fn adjusted(
    gate: i128,
    limit: Fraction,
    model: &DiodeModel,
    diode_nm2: &BigRational,
    diode: i128,
) -> (BigRational, BigRational) {
    let mut gate = integer(gate);
    let mut limit = fraction(limit);
    if diode == 0 {
        return (gate, limit);
    }
    match model {
        DiodeModel::None => {}
        DiodeModel::GateAreaMultiplier { multiplier } => {
            gate += fraction(*multiplier) * integer(diode)
        }
        DiodeModel::Threshold {
            min_diode_nm2,
            limit: relaxed,
        } => {
            if diode_nm2 >= &integer(*min_diode_nm2) {
                limit = fraction(*relaxed);
            }
        }
        DiodeModel::Linear {
            intercept,
            slope_per_um2,
        } => {
            limit =
                fraction(*intercept) + fraction(*slope_per_um2) * diode_nm2 / integer(1_000_000);
        }
        DiodeModel::Curve { points } => {
            let mut last_x = integer(0);
            for point in points {
                let x = integer(point.area_nm2);
                let next = fraction(point.limit);
                if diode_nm2 <= &x {
                    limit = &limit + (next - &limit) * (diode_nm2 - &last_x) / (x - &last_x);
                    break;
                }
                (last_x, limit) = (x, next);
            }
        }
    }
    (gate, limit)
}
