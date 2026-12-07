#![deny(unsafe_code)]

//! Antenna checks at manufacturing prefixes of a physical connection graph.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use num_bigint::BigInt;
use num_rational::BigRational;
use rayon::prelude::*;
use rustdrc_geom::{
    BBox, DisjointSet, Error, Finding, IndexedShape, Measurement, Perimeter, Region,
    ResourceLimits, Result, Shape, SpatialIndex,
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
    let mut layers = Layers::new(deck, masks, units, limits);
    check_antenna_with_layers(deck, &mut layers, units, limits)
}

/// Layer names required by [`check_antenna_with_precomputed_layers`].
pub fn antenna_needed_layers(deck: &Deck) -> Vec<&str> {
    deck.process
        .as_ref()
        .map(|p| p.steps.iter().map(|s| s.layer.as_str()).collect())
        .unwrap_or_default()
}

/// Like [`check_antenna`], reusing an existing `Layers` cache across suites.
pub fn check_antenna_with_layers(
    deck: &Deck,
    layers: &mut Layers<'_>,
    units: Units,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    let step_names = antenna_needed_layers(deck);
    if !step_names.is_empty() {
        layers.precompute_parallel(&step_names)?;
    }
    check_antenna_with_precomputed_layers(deck, layers, units, limits)
}

/// Read-only antenna check for concurrent multi-suite execution after `precompute_parallel`.
pub fn check_antenna_with_precomputed_layers(
    deck: &Deck,
    layers: &Layers<'_>,
    units: Units,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    let process = deck
        .process
        .as_ref()
        .ok_or_else(|| Error::new("deck.process", "missing antenna process stack"))?;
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
        let region = layers.cached(&step.layer)?;
        let visit = rules
            .get(step.layer.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        names.insert(step.layer.as_str(), stages.len());
        stages.push(Stage {
            step,
            region,
            offset: count,
            rules: visit,
        });
        count = count.saturating_add(stages.last().map_or(0, |stage| stage.region.shapes().len()));
        limits.memory_for(count, 416)?;
    }
    // Precompute spatial indices, edge indices, and per-stage component labels in parallel.
    let stage_indices: Vec<Option<SpatialIndex>> = stages
        .par_iter()
        .map(|st| {
            (!st.region.is_empty())
                .then(|| SpatialIndex::new(st.region.shapes().iter().map(Shape::bbox)))
        })
        .collect();
    let stage_indexed: Vec<Vec<IndexedShape<'_>>> = stages
        .par_iter()
        .map(|st| {
            st.region
                .shapes()
                .par_iter()
                .map(IndexedShape::new)
                .collect()
        })
        .collect();
    // Reuse the already-built stage spatial indices and indexed shapes to find
    // same-layer point-contact components in parallel without rebuilding them.
    let stage_labels: Vec<Vec<usize>> = stages
        .par_iter()
        .enumerate()
        .map(|(s, st)| -> Result<Vec<usize>> {
            let shapes = st.region.shapes();
            let n = shapes.len();
            if n == 0 {
                return Ok(Vec::new());
            }
            let Some(index) = &stage_indices[s] else {
                return Ok((0..n).collect());
            };
            let idx = &stage_indexed[s];
            let pairs: Result<Vec<Vec<(usize, usize)>>> = if n >= 256 {
                shapes
                    .par_chunks(256)
                    .enumerate()
                    .map(|(chunk_idx, chunk)| {
                        let base = chunk_idx * 256;
                        let mut local = Vec::new();
                        for (k, shape) in chunk.iter().enumerate() {
                            let i = base + k;
                            index.visit(shape.bbox(), |j| {
                                if j < i && idx[i].boundaries_touch(&idx[j]) {
                                    local.push((i, j));
                                }
                                Ok(())
                            })?;
                        }
                        Ok(local)
                    })
                    .collect()
            } else {
                let mut local = Vec::new();
                for (i, shape) in shapes.iter().enumerate() {
                    index.visit(shape.bbox(), |j| {
                        if j < i && idx[i].boundaries_touch(&idx[j]) {
                            local.push((i, j));
                        }
                        Ok(())
                    })?;
                }
                Ok(vec![local])
            };
            let mut dsu = DisjointSet::new(n);
            for batch in pairs? {
                for (i, j) in batch {
                    dsu.union(i, j);
                }
            }
            Ok((0..n).map(|i| dsu.root(i)).collect())
        })
        .collect::<Result<_>>()?;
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
    let has_cumulative_area = rules.values().flatten().any(|(_, r)| {
        matches!(
            r.check,
            Check::Antenna {
                accumulation: Accumulation::Cumulative,
                metric: AntennaMetric::Area | AntennaMetric::Cut,
                ..
            }
        )
    });
    // Per-gate cumulative partial-ratio terms `(stage_area2, stage_gate_area2)`
    // keyed by `(gate_layer, process_kind)`, matching physical plasma-etch CAR:
    // each stage adds `area(stage_s_shapes_connected_to_gate) / gate_area_at_stage_s`
    // only for shapes exposed during stage `s` (never retroactively adding buried
    // lower-layer islands that were floating when those lower layers were etched).
    type CumRatioEntry = (Vec<(i128, i128)>, f64);
    let mut cum_ratios: BTreeMap<(&str, ProcessKind), Vec<CumRatioEntry>> = BTreeMap::new();
    for s in 0..stages.len() {
        let stage = &stages[s];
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
        for (i, &label) in stage_labels[s].iter().enumerate() {
            connectivity.join(i + stage.offset, label + stage.offset);
        }
        for name in &stage.step.connects_to {
            let other_id = names[name.as_str()];
            let other = &stages[other_id];
            let my_shapes = stage.region.shapes();
            let other_shapes = other.region.shapes();
            if my_shapes.is_empty() || other_shapes.is_empty() {
                continue;
            }
            // Query from the denser layer into the sparser layer's spatial index so
            // dense contact/via layers (`cont`, `mcon`) parallelize cleanly across
            // all cores and exploit strict-containment inside normalized metal rects.
            let flip = other_shapes.len() > my_shapes.len() && stage_indices[s].is_some();
            let (q_shapes, q_idx, q_off, t_shapes, t_idx, t_off, t_index) = if flip {
                (
                    other_shapes,
                    &stage_indexed[other_id],
                    other.offset,
                    my_shapes,
                    &stage_indexed[s],
                    stage.offset,
                    stage_indices[s].as_ref(),
                )
            } else {
                (
                    my_shapes,
                    &stage_indexed[s],
                    stage.offset,
                    other_shapes,
                    &stage_indexed[other_id],
                    other.offset,
                    stage_indices[other_id].as_ref(),
                )
            };
            if let Some(index) = t_index {
                let strict_contains = |outer: BBox, inner: BBox| {
                    outer.min.x < inner.min.x
                        && inner.max.x < outer.max.x
                        && outer.min.y < inner.min.y
                        && inner.max.y < outer.max.y
                };
                let visit_one = |i: usize,
                                 shape: &Shape,
                                 cands: &mut Vec<usize>,
                                 local: &mut Vec<(usize, usize)>|
                 -> Result<()> {
                    let sb = shape.bbox();
                    cands.clear();
                    index.visit(sb, |j| {
                        cands.push(j);
                        Ok(())
                    })?;
                    if cands.is_empty() {
                        return Ok(());
                    }
                    // Target region is normalized (disjoint interiors), so if `sb` lies strictly
                    // inside a rectangular shape in target, no other shape in target can touch `shape`.
                    if let Some(&j) = cands.iter().find(|&&j| {
                        t_shapes[j]
                            .as_rect()
                            .is_some_and(|r| strict_contains(r, sb))
                    }) {
                        local.push((i + q_off, j + t_off));
                        return Ok(());
                    }
                    if cands.len() >= 1024 {
                        let hits: Vec<usize> = cands
                            .par_chunks(512)
                            .flat_map_iter(|ch| {
                                ch.iter()
                                    .copied()
                                    .filter(|&j| q_idx[i].touches(&t_idx[j]))
                                    .collect::<Vec<_>>()
                            })
                            .collect();
                        for j in hits {
                            local.push((i + q_off, j + t_off));
                        }
                    } else {
                        for &j in cands.iter() {
                            if q_idx[i].touches(&t_idx[j]) {
                                local.push((i + q_off, j + t_off));
                            }
                        }
                    }
                    Ok(())
                };
                let pairs: Result<Vec<Vec<(usize, usize)>>> = if q_shapes.len() >= 256 {
                    q_shapes
                        .par_chunks(256)
                        .enumerate()
                        .map(|(chunk_idx, chunk)| {
                            let base = chunk_idx * 256;
                            let mut local = Vec::new();
                            let mut cands = Vec::new();
                            for (k, shape) in chunk.iter().enumerate() {
                                visit_one(base + k, shape, &mut cands, &mut local)?;
                            }
                            Ok(local)
                        })
                        .collect()
                } else {
                    let mut local = Vec::new();
                    let mut cands = Vec::new();
                    for (i, shape) in q_shapes.iter().enumerate() {
                        visit_one(i, shape, &mut cands, &mut local)?;
                    }
                    Ok(vec![local])
                };
                for batch in pairs? {
                    for (u, v) in batch {
                        connectivity.join(u, v);
                    }
                }
            }
        }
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
        let need_stage_partial = measure_partial
            || (has_cumulative_area
                && stage.step.kind != ProcessKind::Seed
                && !stage.region.is_empty());
        let mark_conductors = stage.rules.iter().any(|(_, r)| {
            matches!(
                r.check,
                Check::Antenna {
                    marker: AntennaMarker::Conductor | AntennaMarker::Both,
                    ..
                }
            )
        });
        if need_stage_partial {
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
        let mut groups: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
        if has_cumulative_area && stage.step.kind != ProcessKind::Seed && !partial.is_empty() {
            for (&gate_name, &(offset, ref region)) in &gates {
                let ordered = groups.entry(gate_name).or_insert_with(|| {
                    let mut roots: Vec<_> = (0..region.shapes().len())
                        .map(|i| (connectivity.labels.root(offset + i), i))
                        .collect();
                    roots.sort_unstable();
                    roots
                });
                let table = cum_ratios
                    .entry((gate_name, stage.step.kind))
                    .or_insert_with(|| vec![(Vec::new(), 0.0); region.shapes().len()]);
                for group in ordered.chunk_by(|a, b| a.0 == b.0) {
                    let root = group[0].0;
                    let Some(q) = partial.get(&root) else {
                        continue;
                    };
                    if q.area <= 0 {
                        continue;
                    }
                    let area2: i128 = group.iter().map(|&(_, i)| region.shapes()[i].area2()).sum();
                    if area2 <= 0 {
                        continue;
                    }
                    let approx_inc = q.area as f64 / area2 as f64;
                    for &(_, i) in group {
                        table[i].0.push((q.area, area2));
                        table[i].1 += approx_inc;
                    }
                }
            }
        }
        if !stage.rules.is_empty() {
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
                let use_per_gate_cum = *accumulation == Accumulation::Cumulative
                    && matches!(metric, AntennaMetric::Area | AntennaMetric::Cut)
                    && !matches!(diode, DiodeModel::GateAreaMultiplier { .. });
                let cum_table = use_per_gate_cum
                    .then(|| cum_ratios.get(&(gate, stage.step.kind)))
                    .flatten();
                let base_limit_f64 = limit.num as f64 / limit.den.max(1) as f64;
                let pm2_scale = (units.pm_per_dbu as f64) * (units.pm_per_dbu as f64) / 2_000_000.0;
                let sidewall_scale = 2000.0 / (units.pm_per_dbu as f64);
                for group in ordered.chunk_by(|a, b| a.0 == b.0) {
                    let root = group[0].0;
                    let charge = &connectivity.charges[root];
                    let diode_area_nm2_f64 = (charge.diode_area as f64) * pm2_scale;
                    if let Some(condition) = diode_condition {
                        // Conservative f64 pre-filter: only skip when safely away from threshold.
                        let thr = condition.threshold_nm2 as f64;
                        let definitely_above = diode_area_nm2_f64 > thr * 1.001 + 1e-6;
                        let definitely_not_above = diode_area_nm2_f64 < thr * 0.999 - 1e-6;
                        if (definitely_above && !condition.above)
                            || (definitely_not_above && condition.above)
                        {
                            continue;
                        }
                    }
                    let area2: i128 = group.iter().map(|&(_, i)| region.shapes()[i].area2()).sum();
                    if area2 <= 0 {
                        continue;
                    }
                    let (gate_area_f64, max_f64) = adjusted_f64(
                        area2 as f64,
                        base_limit_f64,
                        diode,
                        diode_area_nm2_f64,
                        charge.diode_area as f64,
                    );
                    let safe_limit_f64 = max_f64 * 0.98;
                    if use_per_gate_cum {
                        let Some(table) = cum_table else {
                            continue;
                        };
                        let any_near = group
                            .iter()
                            .any(|&(_, i)| !table[i].0.is_empty() && table[i].1 >= safe_limit_f64);
                        if !any_near {
                            continue;
                        }
                    } else {
                        let quantity = match accumulation {
                            Accumulation::Partial => partial.get(&root),
                            Accumulation::Cumulative => charge.by_kind.get(stage.step.kind),
                        };
                        let Some(quantity) = quantity else {
                            continue;
                        };
                        let approx_ratio = match metric {
                            AntennaMetric::Area | AntennaMetric::Cut if quantity.area > 0 => {
                                (quantity.area as f64) / gate_area_f64
                            }
                            AntennaMetric::Sidewall if !quantity.sidewall.is_zero() => {
                                let mut perim = quantity.sidewall.integer as f64;
                                for (&rad, &coeff) in &quantity.sidewall.radicals {
                                    perim += (rad as f64).sqrt() * (coeff as f64);
                                }
                                perim * sidewall_scale / gate_area_f64
                            }
                            _ => continue,
                        };
                        if approx_ratio < safe_limit_f64 {
                            continue;
                        }
                    }
                    let diode_area_nm2 = if charge.diode_area == 0 {
                        integer(0)
                    } else {
                        ratio(
                            BigInt::from(charge.diode_area) * BigInt::from(units.pm_per_dbu).pow(2),
                            2_000_000,
                        )
                    };
                    if diode_condition.is_some_and(|condition| {
                        (diode_area_nm2 > integer(condition.threshold_nm2)) != condition.above
                    }) {
                        continue;
                    }
                    let (gate_area, max) =
                        adjusted(area2, *limit, diode, &diode_area_nm2, charge.diode_area);
                    let exceeds =
                        |cmp| cmp == Ordering::Greater || *inclusive && cmp == Ordering::Equal;
                    if use_per_gate_cum {
                        let Some(table) = cum_table else {
                            continue;
                        };
                        let mut any_hit = None;
                        for &(_, i) in group {
                            let (terms, approx) = &table[i];
                            if terms.is_empty() || *approx < safe_limit_f64 {
                                continue;
                            }
                            let total: BigRational = terms.iter().map(|&(a, g)| ratio(a, g)).sum();
                            if exceeds(total.cmp(&max)) {
                                let measured = Measurement::big("ratio", &total);
                                let required = Measurement::big("ratio", &max);
                                if *marker != AntennaMarker::Conductor {
                                    limits.violations(findings.len() + 1)?;
                                    limits.memory_for(findings.len() + 1, 512)?;
                                    findings.push(RuleFinding {
                                        rule,
                                        finding: Finding::new(
                                            region.shapes()[i].bbox(),
                                            Vec::new(),
                                            Some(measured.clone()),
                                            required.clone(),
                                        ),
                                    });
                                }
                                any_hit = Some((measured, required));
                            }
                        }
                        if let Some((measured, required)) = any_hit
                            && *marker != AntennaMarker::Gate
                            && let Some(conds) = conductors.get(&root)
                        {
                            for &bbox in conds {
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
                        continue;
                    }
                    let quantity = match accumulation {
                        Accumulation::Partial => partial.get(&root),
                        Accumulation::Cumulative => charge.by_kind.get(stage.step.kind),
                    };
                    let Some(quantity) = quantity else {
                        continue;
                    };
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
    }
    findings.sort_unstable();
    findings.dedup();
    Ok(findings)
}

struct Stage<'a> {
    step: &'a ProcessStep,
    region: Arc<Region>,
    offset: usize,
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

fn adjusted_f64(
    mut gate: f64,
    mut limit: f64,
    model: &DiodeModel,
    diode_nm2: f64,
    diode: f64,
) -> (f64, f64) {
    if diode <= 0.0 {
        return (gate, limit);
    }
    let frac = |f: Fraction| f.num as f64 / f.den.max(1) as f64;
    match model {
        DiodeModel::None => {}
        DiodeModel::GateAreaMultiplier { multiplier } => {
            gate += frac(*multiplier) * diode;
        }
        DiodeModel::Threshold {
            min_diode_nm2,
            limit: relaxed,
        } => {
            // Only apply relaxed limit in fast pre-filter if clearly above threshold.
            if diode_nm2 >= (*min_diode_nm2 as f64) * 1.001 + 1e-6 {
                limit = frac(*relaxed);
            }
        }
        DiodeModel::Linear {
            intercept,
            slope_per_um2,
        } => {
            limit = frac(*intercept) + frac(*slope_per_um2) * diode_nm2 / 1_000_000.0;
        }
        DiodeModel::Curve { points } => {
            let mut last_x = 0.0f64;
            for point in points {
                let x = point.area_nm2 as f64;
                let next = frac(point.limit);
                if diode_nm2 <= x {
                    let span = (x - last_x).max(1e-12);
                    limit += (next - limit) * ((diode_nm2 - last_x) / span);
                    break;
                }
                (last_x, limit) = (x, next);
            }
        }
    }
    (gate, limit)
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
