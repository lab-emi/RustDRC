#![deny(unsafe_code)]

//! Antenna checks at manufacturing prefixes of a physical connection graph.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
mod contacts;
mod frontier;
use frontier::{Gates, Labels, Live};

use num_bigint::BigInt;
use num_rational::BigRational;
use rayon::prelude::*;
use rustdrc_geom::{
    BBox, Error, Finding, Measurement, Perimeter, Region, ResourceLimits, Result, Shape,
};
use rustdrc_hier::{LayerBatch, Layers, Layout, MaskRegions, Profile, RuleFinding, Units};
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
    stream(
        deck,
        units,
        limits,
        &Profile::default(),
        LayerBatch::new(),
        |name, scratch| {
            let mut layers = Layers::new(deck, masks, units, scratch);
            Ok(layers.get(name)?.as_ref().clone())
        },
    )
}

pub fn check_layout(
    deck: &Deck,
    layout: &Layout,
    tile_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    let seeds = {
        let _timer = layout.profile.stage("antenna_ms");
        let _load = layout.profile.stage("antenna_feol_ms");
        layout.process_layers_batch(
            deck,
            &seed_layers(deck),
            tile_dbu,
            limits.after_reserving(layout.resident_bytes())?,
        )?
    };
    check_layout_with_seeds(deck, layout, tile_dbu, limits, seeds)
}

/// Consecutive FEOL steps precede the first high-cardinality contact mask.
pub fn seed_layers(deck: &Deck) -> Vec<&str> {
    deck.process
        .iter()
        .flat_map(|p| &p.steps)
        .take_while(|s| matches!(s.kind, ProcessKind::Seed | ProcessKind::Poly))
        .map(|s| s.layer.as_str())
        .collect()
}

pub fn check_layout_with_seeds(
    deck: &Deck,
    layout: &Layout,
    tile_dbu: i64,
    limits: ResourceLimits,
    seeds: LayerBatch,
) -> Result<Vec<RuleFinding>> {
    let limits = limits.after_reserving(layout.resident_bytes())?;
    stream(
        deck,
        layout.units,
        limits,
        &layout.profile,
        seeds,
        |name, scratch| layout.process_layer(deck, name, tile_dbu, scratch),
    )
}

/// Layer names required by [`check_antenna_with_precomputed_layers`].
pub fn antenna_needed_layers(deck: &Deck) -> Vec<&str> {
    deck.process
        .as_ref()
        .map(|p| {
            p.steps
                .iter()
                .map(|s| s.layer.as_str())
                .chain(deck.rules.iter().filter_map(|r| match &r.check {
                    Check::Forbidden { layer } if r.suite == Suite::Antenna => Some(layer.as_str()),
                    _ => None,
                }))
                .collect()
        })
        .unwrap_or_default()
}

/// Like [`check_antenna`], reusing an existing `Layers` cache across suites.
pub fn check_antenna_with_layers(
    deck: &Deck,
    layers: &mut Layers<'_>,
    units: Units,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    stream(
        deck,
        units,
        limits,
        &layers.profile,
        LayerBatch::new(),
        |name, scratch| layers.stage(name, scratch),
    )
}

/// Read-only antenna check for concurrent multi-suite execution after `precompute_parallel`.
pub fn check_antenna_with_precomputed_layers(
    deck: &Deck,
    layers: &Layers<'_>,
    units: Units,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    stream(
        deck,
        units,
        limits,
        &layers.profile,
        LayerBatch::new(),
        |name, _| Ok(layers.cached(name)?.as_ref().clone()),
    )
}

fn stream(
    deck: &Deck,
    units: Units,
    limits: ResourceLimits,
    profile: &Profile,
    mut seeds: LayerBatch,
    mut load: impl FnMut(&str, ResourceLimits) -> Result<Region>,
) -> Result<Vec<RuleFinding>> {
    let _timer = profile.stage("antenna_ms");
    let process = deck
        .process
        .as_ref()
        .ok_or_else(|| Error::new("deck.process", "missing antenna process stack"))?;
    let mut last = BTreeMap::new();
    for (i, step) in process.steps.iter().enumerate() {
        for name in &step.connects_to {
            last.insert(name.as_str(), i);
        }
    }
    let mut live = BTreeMap::<&str, Live>::new();
    let mut gates = BTreeMap::<&str, Gates>::new();
    let mut count = 0usize;
    let mut charges = frontier::Charges::new();
    let mut histogram_bytes = 0usize;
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
    // Per-gate cumulative area uses the exact history below. A second
    // per-node process histogram is only read by the other cumulative modes.
    let need_histogram = rules.values().flatten().any(|(_, r)| {
        matches!(
            r.check,
            Check::Antenna {
                accumulation: Accumulation::Cumulative,
                metric: AntennaMetric::Sidewall,
                ..
            } | Check::Antenna {
                accumulation: Accumulation::Cumulative,
                diode: DiodeModel::GateAreaMultiplier { .. },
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
    let mut cum_ratios: BTreeMap<(&str, ProcessKind), History> = BTreeMap::new();
    for (s, step) in process.steps.iter().enumerate() {
        let name = step.layer.as_str();
        let load_start = profile.start();
        let gate_count: usize = gates.values().map(|g| g.nodes.len()).sum();
        let occupied = live
            .values()
            .map(|l| l.region.bytes() + l.nodes.capacity() * 4)
            .sum::<usize>()
            + charges.capacity() * size_of::<(u32, Charge)>()
            + histogram_bytes
            + gate_count * size_of::<(BBox, i128)>()
            + gate_count * 4
            + cum_ratios.values().map(History::bytes).sum::<usize>()
            + findings.len() * 512;
        let seed = seeds.remove(name);
        let scratch =
            limits.after_reserving(occupied + seeds.values().map(Region::bytes).sum::<usize>())?;
        let region = match seed {
            Some(r) => r,
            None => load(name, scratch)?,
        };
        let shapes = region.len();
        let connect_start = profile.start();
        let scratch = scratch.after_reserving(region.bytes())?;
        let n = count.saturating_add(region.len());
        scratch.memory_for(n, 16)?;
        let labels = Labels::new(n)?;
        let mut current = Live {
            nodes: (count as u32..n as u32).into_par_iter().collect(),
            region,
        };
        let rules = rules.get(name).map(Vec::as_slice).unwrap_or_default();
        let index_timer = profile.stage("antenna_index_ms");
        let mut work = scratch.after_reserving(n * 16)?;
        let before = current.region.index_bytes();
        labels.connect(&current, &current, true, work)?;
        work = work.after_reserving(current.region.index_bytes() - before)?;
        for pred in &step.connects_to {
            let other = live
                .get(pred.as_str())
                .ok_or_else(|| Error::new("deck.process_step", "missing predecessor"))?;
            let before = current.region.index_bytes() + other.region.index_bytes();
            labels.connect(&current, other, false, work)?;
            work = work.after_reserving(
                current.region.index_bytes() + other.region.index_bytes() - before,
            )?;
            if last[pred.as_str()] == s {
                live.remove(pred.as_str());
            }
        }
        // Later steps use compact labels. Keep the geometry, but let
        // new spatial queries choose their own accelerator.
        current.region.release_indices();
        drop(index_timer);
        let eval_start = profile.start();

        if gate_names.contains(name) {
            // Gate markers outlive the gate geometry, preserving the original
            // canonical order for per-gate histories and conductor markers.
            work = work.after_reserving(shapes * (size_of::<(BBox, i128)>() + 12))?;
            let mut ids: Vec<_> = (0..current.region.len()).collect();
            ids.par_sort_unstable_by(|&a, &b| {
                current
                    .region
                    .bounds(a)
                    .cmp(&current.region.bounds(b))
                    .then_with(|| current.region.shape(a).cmp(&current.region.shape(b)))
            });
            gates.insert(
                name,
                Gates {
                    nodes: ids.par_iter().map(|&i| current.nodes[i]).collect(),
                    markers: ids
                        .par_iter()
                        .map(|&i| (current.region.bounds(i), current.region.shape(i).area2()))
                        .collect(),
                },
            );
        }
        let is_diode = process
            .diode
            .iter()
            .chain(&process.secondary_diodes)
            .any(|d| d == name);
        if is_diode || (need_histogram && step.kind != ProcessKind::Seed) {
            let capacity = charges.capacity();
            work.memory_for(
                shapes,
                size_of::<(u32, Charge)>() + if need_histogram { 256 } else { 0 },
            )?;
            charges.reserve_exact(shapes);
            charges.par_extend(current.nodes.par_iter().enumerate().map(|(i, &id)| {
                let shape = current.region.shape(i);
                let mut c = Charge::default();
                if is_diode {
                    c.diode_area = shape.area2();
                }
                if need_histogram && step.kind != ProcessKind::Seed {
                    let mut q = Quantity::default();
                    q.add_shape(&shape, step, need_wall);
                    c.by_kind.add(step.kind, q);
                }
                (id, c)
            }));
            work =
                work.after_reserving((charges.capacity() - capacity) * size_of::<(u32, Charge)>())?;
        }
        frontier::fold(&mut charges, &labels);
        if need_histogram {
            histogram_bytes = charges
                .par_iter()
                .map(|(_, c)| c.by_kind.0.capacity() * size_of::<(ProcessKind, Quantity)>())
                .sum();
            work = work.after_reserving(histogram_bytes)?;
        }
        let mut partial = Partials::default();
        let measure_partial = rules.iter().any(|(_, r)| {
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
                && step.kind != ProcessKind::Seed
                && !current.region.is_empty());
        let mark_conductors = rules.iter().any(|(_, r)| {
            matches!(
                r.check,
                Check::Antenna {
                    marker: AntennaMarker::Conductor | AntennaMarker::Both,
                    ..
                }
            )
        });
        let accumulate = has_cumulative_area && step.kind != ProcessKind::Seed
            && process.steps[s..].iter().any(|st| {
                st.kind == step.kind && deck.rules.iter().any(|r| {
                    matches!(&r.check, Check::Antenna {layer,accumulation:Accumulation::Cumulative,..} if layer==&st.layer)
                })
            });
        if need_stage_partial && (accumulate || measure_partial) {
            let has_gate: Vec<_> = (0..n)
                .into_par_iter()
                .map(|_| AtomicBool::new(false))
                .collect();
            for g in gates.values() {
                g.nodes.par_iter().for_each(|&id| {
                    let bit = &has_gate[labels.root(id) as usize];
                    if !bit.load(Relaxed) {
                        bit.store(true, Relaxed);
                    }
                });
            }
            // One compact pair per relevant conductor. Keep the shape id,
            // resolving its bbox only if a rule actually emits a marker.
            work.memory_for(shapes, 16)?;
            let mut pairs: Vec<_> = current
                .nodes
                .par_chunks(8192)
                .enumerate()
                .flat_map_iter(|(k, chunk)| {
                    let has_gate = &has_gate;
                    let labels = &labels;
                    chunk.iter().enumerate().filter_map(move |(i, &id)| {
                        let root = labels.root(id);
                        has_gate[root as usize]
                            .load(Relaxed)
                            .then_some((root, (k * 8192 + i) as u32))
                    })
                })
                .collect();
            drop(has_gate);
            pairs.par_sort_unstable();
            let distinct = pairs.par_windows(2).filter(|p| p[0].0 != p[1].0).count()
                + usize::from(!pairs.is_empty());
            work = work.after_reserving(
                pairs.capacity() * 8 + distinct * size_of::<(u32, Quantity)>() * 2,
            )?;
            partial.values = pairs
                .par_chunk_by(|a, b| a.0 == b.0)
                .map(|group| {
                    let mut q = Quantity::default();
                    for &(_, i) in group {
                        q.add_shape(&current.region.shape(i as usize), step, need_wall);
                    }
                    (group[0].0, q)
                })
                .collect();
            if mark_conductors {
                partial.ids = pairs;
            }
        }
        work.memory_for(gate_count, 20)?;
        let mut charge_slots = Vec::new();
        if !rules.is_empty() && !charges.is_empty() {
            charge_slots = vec![u32::MAX; n];
            for (i, &(root, _)) in charges.iter().enumerate() {
                charge_slots[root as usize] = i as u32;
            }
        }
        let mut groups = BTreeMap::new();
        if accumulate || !rules.is_empty() {
            for (&gate_name, g) in &gates {
                let mut ordered: Vec<_> = g
                    .nodes
                    .par_iter()
                    .enumerate()
                    .map(|(i, &node)| (labels.root(node), i))
                    .collect();
                ordered.par_sort_unstable();
                if accumulate && !partial.values.is_empty() {
                    let table = cum_ratios.entry((gate_name, step.kind)).or_default();
                    let mut stage_terms = vec![u32::MAX; g.nodes.len()];
                    for group in ordered.chunk_by(|a, b| a.0 == b.0) {
                        let Some(q) = partial.get(&group[0].0) else {
                            continue;
                        };
                        if q.area <= 0 {
                            continue;
                        }
                        let area2: i128 = group.iter().map(|&(_, i)| g.markers[i].1).sum();
                        if area2 <= 0 {
                            continue;
                        }
                        let term = u32::try_from(table.terms.len()).map_err(|_| {
                            Error::new("limit.antenna_terms", "too many distinct antenna terms")
                        })?;
                        if term == u32::MAX {
                            return Err(Error::new(
                                "limit.antenna_terms",
                                "antenna history exceeds index range",
                            ));
                        }
                        table.terms.push((q.area, area2));
                        for &(_, i) in group {
                            stage_terms[i] = term;
                        }
                    }
                    table.stages.push(stage_terms);
                }
                groups.insert(gate_name, ordered);
            }
        }
        let no_charge = Charge::default();
        if !rules.is_empty() {
            for &(rule, r) in rules {
                let start = profile.start();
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
                let region = &gates[gate].markers;
                let ordered = &groups[gate];
                let use_per_gate_cum = *accumulation == Accumulation::Cumulative
                    && matches!(metric, AntennaMetric::Area | AntennaMetric::Cut)
                    && !matches!(diode, DiodeModel::GateAreaMultiplier { .. });
                let cum_table = use_per_gate_cum
                    .then(|| cum_ratios.get(&(gate, step.kind)))
                    .flatten();
                let base_limit_f64 = limit.num as f64 / limit.den.max(1) as f64;
                let pm2_scale = (units.pm_per_dbu as f64) * (units.pm_per_dbu as f64) / 2_000_000.0;
                let sidewall_scale = 2000.0 / (units.pm_per_dbu as f64);
                for group in ordered.chunk_by(|a, b| a.0 == b.0) {
                    let root = group[0].0;
                    let charge = charge_slots
                        .get(root as usize)
                        .and_then(|&i| charges.get(i as usize))
                        .map_or(&no_charge, |(_, c)| c);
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
                    let area2: i128 = group.iter().map(|&(_, i)| region[i].1).sum();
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
                        let any_near = group.iter().any(|&(_, i)| table.near(i, safe_limit_f64));
                        if !any_near {
                            continue;
                        }
                    } else {
                        let quantity = match accumulation {
                            Accumulation::Partial => partial.get(&root),
                            Accumulation::Cumulative => charge.by_kind.get(step.kind),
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
                            if !table.near(i, safe_limit_f64) {
                                continue;
                            }
                            let total: BigRational =
                                table.values(i).map(|(a, g)| ratio(a, g)).sum();
                            if exceeds(total.cmp(&max)) {
                                let measured = Measurement::big("ratio", &total);
                                let required = Measurement::big("ratio", &max);
                                if *marker != AntennaMarker::Conductor {
                                    limits.violations(findings.len() + 1)?;
                                    limits.memory_for(findings.len() + 1, 512)?;
                                    findings.push(RuleFinding {
                                        rule,
                                        finding: Finding::new(
                                            region[i].0,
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
                        {
                            for bbox in partial.conductors(root, &current.region) {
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
                        Accumulation::Cumulative => charge.by_kind.get(step.kind),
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
                        let conductors = partial
                            .conductors(root, &current.region)
                            .filter(|_| *marker != AntennaMarker::Gate);
                        let gate = group
                            .iter()
                            .filter(|_| *marker != AntennaMarker::Conductor)
                            .map(|&(_, i)| region[i].0);
                        let required = Measurement::big("ratio", &max);
                        for bbox in gate.chain(conductors) {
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
                profile.rule(r, start);
            }
        }
        drop(charge_slots);
        drop(groups);
        drop(partial);
        if last.contains_key(name) {
            live.insert(name, current);
        }
        count = labels.compact(&mut live, &mut gates, &mut charges);
        profile.antenna_step(name, shapes, load_start, connect_start, eval_start);
    }
    // Marker-only diode restrictions are evaluated after the last etch.
    // They neither add process nodes nor change any accumulated gate charge.
    drop(live);
    drop(gates);
    drop(charges);
    drop(cum_ratios);
    for (rule, r) in deck.rules.iter().enumerate() {
        if let Check::Forbidden { layer } = &r.check
            && r.suite == Suite::Antenna
        {
            let start = profile.start();
            let scratch = limits.after_reserving(findings.len() * 512)?;
            let region = load(layer, scratch)?;
            limits.violations(findings.len() + region.len())?;
            let hits =
                rustdrc_geom::check_forbidden(&region, scratch.after_reserving(region.bytes())?)?;
            findings.extend(
                hits.into_iter()
                    .map(|finding| RuleFinding { rule, finding }),
            );
            profile.rule(r, start);
        }
    }
    findings.sort_unstable();
    findings.dedup();
    Ok(findings)
}

#[derive(Default)]
struct Partials {
    values: Vec<(u32, Quantity)>,
    ids: Vec<(u32, u32)>,
}
impl Partials {
    fn get(&self, root: &u32) -> Option<&Quantity> {
        self.values
            .binary_search_by_key(root, |p| p.0)
            .ok()
            .map(|i| &self.values[i].1)
    }
    fn conductors<'a>(&'a self, root: u32, region: &'a Region) -> impl Iterator<Item = BBox> + 'a {
        let start = self.ids.partition_point(|p| p.0 < root);
        self.ids[start..]
            .iter()
            .take_while(move |p| p.0 == root)
            .map(|p| region.bounds(p.1 as usize))
    }
}

// A stage contributes one exact term per connected gate group. Keep
// four-byte references per gate, not a heap allocation per gate per stage.
#[derive(Default)]
struct History {
    terms: Vec<(i128, i128)>,
    stages: Vec<Vec<u32>>,
}
impl History {
    fn bytes(&self) -> usize {
        self.terms.capacity() * 32
            + self
                .stages
                .iter()
                .map(|s| s.capacity() * 4 + 24)
                .sum::<usize>()
    }
    fn values(&self, i: usize) -> impl Iterator<Item = (i128, i128)> + '_ {
        self.stages
            .iter()
            .filter(move |s| s[i] != u32::MAX)
            .map(move |s| self.terms[s[i] as usize])
    }
    fn near(&self, i: usize, limit: f64) -> bool {
        let mut sum = 0.;
        let mut any = false;
        for (a, g) in self.values(i) {
            any = true;
            sum += a as f64 / g as f64;
        }
        any && sum >= limit
    }
}
#[derive(Clone, Default)]
struct Charge {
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
