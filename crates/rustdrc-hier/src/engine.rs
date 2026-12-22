use std::collections::{BTreeMap, BTreeSet};

use num_rational::BigRational;
use rayon::prelude::*;
use rustdrc_geom::{
    BBox, DensityWindow, DeviceChoice, DeviceDecision, Dimension, DisjointSet, Error, Finding,
    PolygonIndex, ResourceLimits, Result, SameNetMode, check_angles, check_density_with_device,
    check_dimension, check_enclosure, check_eol_enclosure, check_eol_spacing_with_run,
    check_forbidden, check_grid, check_latchup, check_max_area, check_min_area,
    check_min_hole_area, check_min_spacing, check_min_width_from, check_notch, check_notch_from,
    check_replay_spacing, check_spacing_with_labels, check_two_layer_spacing_filtered,
    check_wide_metal_spacing,
};
use rustdrc_rules::{Check, Deck, Suite};

use crate::{Layers, Layout, MaskRegions, Units};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RuleFinding {
    pub rule: usize,
    pub finding: Finding,
}

/// Runs checks in the calling Rayon pool. Main uses clipped windows with
/// whole-shell reconciliation. Tap coverage streams the contact mask.
pub fn local_checks(
    layout: &Layout,
    deck: &Deck,
    suite: Suite,
    flat: bool,
    tile_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    local_checks_with_device(
        layout,
        deck,
        suite,
        flat,
        tile_dbu,
        limits,
        DeviceChoice::Cpu,
    )
    .map(|(findings, _)| findings)
}

/// Runs selected geometric rules with explicit accelerator selection (`cpu`, `gpu`, `auto`,
/// `metal`, `cuda`) for sliding-window density checks, returning findings and the resolved
/// accelerator decision when density rules executed.
pub fn local_checks_with_device(
    layout: &Layout,
    deck: &Deck,
    suite: Suite,
    flat: bool,
    tile_dbu: i64,
    limits: ResourceLimits,
    device: DeviceChoice,
) -> Result<(Vec<RuleFinding>, Option<DeviceDecision>)> {
    if tile_dbu <= 0 {
        return Err(Error::new("engine.tile_size", "tile size must be positive"));
    }
    let limits = limits.after_reserving(layout.resident_bytes())?;
    if !flat
        && suite == Suite::Density
        && matches!(device, DeviceChoice::Auto | DeviceChoice::Cpu)
        && let Some(mut found) = crate::density::evaluate(layout, deck, limits)?
    {
        canonical(&mut found, limits)?;
        let decision = rusteda_compute::device::select_device(
            device,
            &rusteda_compute::device::WorkloadProfile::serial_or_io(rayon::current_num_threads()),
        )
        .map_err(|e| Error::new("compute.device", e.to_string()))?;
        return Ok((found, Some(decision)));
    }
    let mut findings = Vec::new();
    let mut decision = None;
    for sub in [Suite::Main, Suite::Latchup, Suite::Density] {
        if !suite.selects(sub) || !deck.rules.iter().any(|r| r.suite == sub) {
            continue;
        }
        let (found, dec) = if !flat && sub == Suite::Main {
            (
                crate::tiles::main_checks(layout, deck, tile_dbu, limits)?,
                None,
            )
        } else if !flat && sub == Suite::Latchup {
            (
                crate::tiles::latchup(layout, deck, tile_dbu, limits, &[], &mut BTreeMap::new())?,
                None,
            )
        } else {
            let masks = layout.extract(&crate::active_masks(deck, sub)?, None, limits)?;
            let scratch = limits.after_reserving(masks.values().map(|r| r.bytes()).sum())?;
            if sub == Suite::Main {
                // A flat pass admits every normalization workspace concurrently.
                // Reserve its input shape buffers and indexes before dispatch.
                scratch.memory(
                    masks
                        .values()
                        .map(|r| {
                            r.len()
                                .saturating_mul(if r.all_rectangles() { 96 } else { 240 })
                        })
                        .sum(),
                )?;
            }
            evaluate(deck, &masks, layout, sub, layout.chip_bbox, scratch, device)?
        };
        if dec.is_some() {
            decision = dec;
        }
        extend_findings(&mut findings, found, limits)?;
    }
    canonical(&mut findings, limits)?;
    Ok((findings, decision))
}

fn canonical(items: &mut Vec<RuleFinding>, limits: ResourceLimits) -> Result<()> {
    items.sort_unstable();
    items.dedup();
    limits.violations(items.len())
}

pub(crate) fn extend_findings(
    out: &mut Vec<RuleFinding>,
    mut results: Vec<RuleFinding>,
    limits: ResourceLimits,
) -> Result<()> {
    let count = out.len().saturating_add(results.len());
    limits.violations(count)?;
    limits.memory_for(count, 512)?;
    out.append(&mut results);
    Ok(())
}

/// Collect all layer names that need to be normalized/derived before calling
/// [`evaluate_with_precomputed_layers`] in parallel across multiple suites.
pub fn suite_needed_layers<'a>(deck: &'a Deck, suite: Suite) -> Vec<&'a str> {
    let mut needed: Vec<&'a str> = Vec::new();
    for rule in deck.rules.iter().filter(|r| suite.selects(r.suite)) {
        match &rule.check {
            Check::MinWidth { layer, .. }
            | Check::MinSpacing { layer, .. }
            | Check::WideMetalSpacing { layer, .. }
            | Check::EolSpacing { layer, .. }
            | Check::MaxWidth { layer, .. }
            | Check::ExactSize { layer, .. }
            | Check::MaxArea { layer, .. }
            | Check::MaxEdge { layer, .. }
            | Check::RoundPad { layer, .. }
            | Check::MinArea { layer, .. }
            | Check::MinHoleArea { layer, .. }
            | Check::Notch { layer, .. }
            | Check::Density { layer, .. } => needed.push(layer.as_str()),
            Check::SameNetSpacing {
                layer, connections, ..
            } => {
                needed.push(layer.as_str());
                for [a, b] in connections {
                    needed.push(a.as_str());
                    needed.push(b.as_str());
                }
            }
            Check::EolEnclosure { outer, inner, .. } | Check::Enclosure { outer, inner, .. } => {
                needed.push(outer.as_str());
                needed.push(inner.as_str());
            }
            Check::TwoLayerSpacing { a, b, .. } => {
                needed.push(a.as_str());
                needed.push(b.as_str());
            }
            Check::OffGrid { layer, .. }
            | Check::Angle { layer, .. }
            | Check::Forbidden { layer } => {
                if !matches!(
                    deck.layers.get(layer),
                    Some(rustdrc_rules::Layer::Gds { .. })
                ) {
                    needed.push(layer.as_str());
                }
            }
            Check::Latchup {
                active, well, taps, ..
            } => {
                needed.push(active.as_str());
                needed.push(well.as_str());
                needed.push(taps.as_str());
            }
            Check::Antenna { .. } => {}
        }
    }
    needed.sort_unstable();
    needed.dedup();
    needed
}

/// Evaluate all rules in `suite` using an already-populated (or lazily precomputed)
/// `Layers` cache. Enables sharing one GDS flatten + layer-normalization cache across
/// multiple suites (e.g., `main` + `antenna` + `latchup`).
pub fn evaluate_with_layers(
    deck: &Deck,
    layers: &mut Layers<'_>,
    units: Units,
    suite: Suite,
    bbox: Option<BBox>,
    limits: ResourceLimits,
    device: DeviceChoice,
) -> Result<(Vec<RuleFinding>, Option<DeviceDecision>)> {
    let needed = suite_needed_layers(deck, suite);
    if !needed.is_empty() {
        layers.precompute_outputs(&needed)?;
    }
    evaluate_with_precomputed_layers(deck, layers, units, suite, bbox, limits, device)
}

/// Read-only variant of [`evaluate_with_layers`] for running multiple suites concurrently
/// after calling `layers.precompute_parallel(...)` for all required layers.
pub fn evaluate_with_precomputed_layers(
    deck: &Deck,
    layers_ref: &Layers<'_>,
    units: Units,
    suite: Suite,
    bbox: Option<BBox>,
    limits: ResourceLimits,
    device: DeviceChoice,
) -> Result<(Vec<RuleFinding>, Option<DeviceDecision>)> {
    let selected: Vec<_> = deck
        .rules
        .iter()
        .enumerate()
        .filter(|(_, r)| suite.selects(r.suite))
        .map(|(i, _)| i)
        .collect();
    selected_checks(layers_ref, units, &selected, suite, bbox, limits, device)
}

pub(crate) fn selected_checks(
    layers_ref: &Layers<'_>,
    units: Units,
    indices: &[usize],
    suite: Suite,
    bbox: Option<BBox>,
    limits: ResourceLimits,
    device: DeviceChoice,
) -> Result<(Vec<RuleFinding>, Option<DeviceDecision>)> {
    let deck = layers_ref.deck;

    let selected: Vec<_> = indices.iter().map(|&i| (i, &deck.rules[i])).collect();
    if selected.is_empty() {
        return Ok((Vec::new(), None));
    }
    let _timer = layers_ref.profile.stage(match suite {
        Suite::Density => "density_ms",
        Suite::Latchup => "latchup_ms",
        Suite::Main => "main_eval_ms",
        Suite::All => "combined_eval_ms",
        Suite::Antenna => "antenna_ms",
    });
    // Admit the aggregate cache before dispatching independent rules.
    // Large shared trees benefit from parallel construction outside OnceLock.
    let limits = if suite == Suite::Main {
        let mut wanted = BTreeMap::<&str, (bool, bool)>::new();
        for &(_, rule) in &selected {
            match &rule.check {
                Check::MinWidth { layer, .. }
                | Check::WideMetalSpacing { layer, .. }
                | Check::Notch { layer, .. } => wanted.entry(layer).or_default().1 = true,
                Check::MinSpacing { layer, .. }
                | Check::SameNetSpacing { layer, .. }
                | Check::Enclosure { outer: layer, .. } => {
                    wanted.insert(layer, (true, true));
                }
                Check::TwoLayerSpacing { a, b, .. } => {
                    wanted.entry(a).or_default().1 = true;
                    wanted.insert(b, (true, true));
                }
                Check::EolEnclosure { inner, .. } => wanted.entry(inner).or_default().0 = true,
                _ => {}
            }
        }
        let scratch = limits.after_reserving(layers_ref.retained_bytes())?;
        let mut extra = 0usize;
        let mut prepare = Vec::new();
        for (name, (spatial, edges)) in wanted {
            let r = layers_ref.cached(name)?;
            extra = extra.saturating_add(r.index_reserve(spatial, edges));
            scratch.memory(extra)?;
            prepare.push((r, spatial, edges));
        }
        let remaining = scratch.after_reserving(extra)?;
        // A lazy check also validates its own index reserve. If that could
        // charge the same storage twice, finish even the small trees now.
        if extra <= remaining.max_memory_bytes {
            prepare.retain(|(r, ..)| r.len() >= 32768);
        }
        prepare.into_par_iter().for_each(|(r, spatial, edges)| {
            if spatial {
                r.prepare_index();
            }
            if edges {
                PolygonIndex::prepare(&r);
            }
        });
        remaining
    } else {
        limits
    };
    let eval_rule = |index: usize,
                     rule: &rustdrc_rules::Rule|
     -> Result<(Vec<RuleFinding>, Option<DeviceDecision>)> {
        let start = layers_ref.profile.start();
        let dbu = |nm| units.dbu(nm);
        let area = |nm2: i64| {
            BigRational::new(
                (i128::from(nm2) * 1_000_000).into(),
                (i128::from(units.pm_per_dbu).pow(2)).into(),
            )
        };
        let mut local_decision = None;
        let found = match &rule.check {
            Check::MinWidth { layer, min_nm } => check_min_width_from(
                layers_ref.cached(layer)?.as_ref(),
                dbu(*min_nm)?,
                layers_ref.ends(layer).last().copied().unwrap_or_default(),
                limits,
            )?,
            Check::MinSpacing {
                layer,
                min_nm,
                metric,
                include_notch,
            } => {
                let region = layers_ref.cached(layer)?;
                let distance = dbu(*min_nm)?;
                let ends = layers_ref.ends(layer);
                let mut output = if ends.is_empty() {
                    check_min_spacing(&region, distance, *metric, SameNetMode::Any, limits)?
                } else {
                    check_replay_spacing(&region, distance, *metric, ends, limits)?
                };
                if *include_notch {
                    output.extend(check_notch_from(
                        &region,
                        distance,
                        ends.last().copied().unwrap_or_default(),
                        limits,
                    )?);
                }
                output
            }
            Check::SameNetSpacing {
                layer,
                min_nm,
                metric,
                connections,
            } => {
                let region = layers_ref.cached(layer)?;
                let labels = net_labels_readonly(layers_ref, layer, connections, limits)?;
                let mut found = check_spacing_with_labels(
                    &region,
                    dbu(*min_nm)?,
                    *metric,
                    SameNetMode::SameNet,
                    Some(&labels),
                    limits,
                )?;
                // A same-net gap within a connected polygon is a notch.
                found.extend(check_notch(&region, dbu(*min_nm)?, limits)?);
                found
            }
            Check::WideMetalSpacing {
                layer,
                width_nm,
                run_nm,
                min_nm,
            } => check_wide_metal_spacing(
                layers_ref.cached(layer)?.as_ref(),
                dbu(*width_nm)?,
                dbu(*run_nm)?,
                dbu(*min_nm)?,
                limits,
            )?,
            Check::EolSpacing {
                layer,
                width_nm,
                space_nm,
                within_nm,
                min_prl_nm,
            } => check_eol_spacing_with_run(
                layers_ref.cached(layer)?.as_ref(),
                dbu(*width_nm)?,
                dbu(*space_nm)?,
                dbu(*within_nm)?,
                dbu(*min_prl_nm)?,
                limits,
            )?,
            Check::EolEnclosure {
                outer,
                inner,
                width_nm,
                run_nm,
                min_nm,
            } => check_eol_enclosure(
                layers_ref.cached(outer)?.as_ref(),
                layers_ref.cached(inner)?.as_ref(),
                dbu(*width_nm)?,
                dbu(*run_nm)?,
                dbu(*min_nm)?,
                limits,
            )?,
            Check::TwoLayerSpacing {
                a,
                b,
                min_nm,
                metric,
                allow_interaction,
            } => check_two_layer_spacing_filtered(
                layers_ref.cached(a)?.as_ref(),
                layers_ref.cached(b)?.as_ref(),
                dbu(*min_nm)?,
                *metric,
                *allow_interaction,
                limits,
            )?,
            Check::Enclosure {
                outer,
                inner,
                min_nm,
                opposite_nm,
            } => check_enclosure(
                layers_ref.cached(outer)?.as_ref(),
                layers_ref.cached(inner)?.as_ref(),
                dbu(*min_nm)?,
                opposite_nm.map(dbu).transpose()?,
                limits,
            )?,
            Check::MinArea { layer, min_nm2 } => {
                check_min_area(layers_ref.cached(layer)?.as_ref(), &area(*min_nm2), limits)?
            }
            Check::MinHoleArea { layer, min_nm2 } => {
                let region = layers_ref.cached(layer)?;
                if let Some(window) = layers_ref.measure_window {
                    rustdrc_geom::check_hole_window(&region, window, &area(*min_nm2), limits)?
                } else {
                    check_min_hole_area(&region, &area(*min_nm2), limits)?
                }
            }
            Check::Notch { layer, min_nm } => {
                check_notch(layers_ref.cached(layer)?.as_ref(), dbu(*min_nm)?, limits)?
            }
            Check::OffGrid {
                layer,
                exclude_circles,
            } => check_grid(
                layers_ref.raw_readonly(layer)?.as_ref(),
                dbu(deck.grid_nm)?,
                *exclude_circles,
                limits,
            )?,
            Check::Angle { layer, policy } => {
                check_angles(layers_ref.raw_readonly(layer)?.as_ref(), *policy, limits)?
            }
            Check::Forbidden { layer } => {
                check_forbidden(layers_ref.raw_readonly(layer)?.as_ref(), limits)?
            }
            Check::MaxWidth { layer, max_nm } => check_dimension(
                layers_ref.cached(layer)?.as_ref(),
                Dimension::MaxWidth(dbu(*max_nm)?),
                limits,
            )?,
            Check::MaxEdge { layer, max_nm } => check_dimension(
                layers_ref.cached(layer)?.as_ref(),
                Dimension::MaxEdge(dbu(*max_nm)?),
                limits,
            )?,
            Check::ExactSize { layer, size_nm } => check_dimension(
                layers_ref.cached(layer)?.as_ref(),
                Dimension::ExactSize(dbu(*size_nm)?),
                limits,
            )?,
            Check::RoundPad {
                layer,
                allow_octagon,
            } => check_dimension(
                layers_ref.cached(layer)?.as_ref(),
                Dimension::RoundPad {
                    allow_octagon: *allow_octagon,
                },
                limits,
            )?,
            Check::MaxArea {
                layer,
                max_nm2,
                global,
            } => check_max_area(
                layers_ref.cached(layer)?.as_ref(),
                &area(*max_nm2),
                *global,
                limits,
            )?,
            Check::Density {
                layer,
                window_nm,
                step_nm,
                global,
                min_ppm,
                max_ppm,
            } => {
                let Some(bbox) = bbox else {
                    return Ok((Vec::new(), None));
                };
                let whole = [bbox.width(), bbox.height()];
                let (size, step) = if *global {
                    (whole, whole)
                } else {
                    (
                        [dbu(window_nm[0])?, dbu(window_nm[1])?],
                        [dbu(step_nm[0])?, dbu(step_nm[1])?],
                    )
                };
                if whole.into_iter().any(|d| d == 0) {
                    return Ok((Vec::new(), None));
                }
                let (found, dec) = check_density_with_device(
                    layers_ref.cached(layer)?.as_ref(),
                    bbox,
                    DensityWindow {
                        size,
                        step,
                        min_ppm: *min_ppm,
                        max_ppm: *max_ppm,
                    },
                    limits,
                    device,
                )?;
                local_decision = Some(dec);
                found
            }
            Check::Latchup {
                active,
                well,
                taps,
                side,
                max_nm,
            } => check_latchup(
                layers_ref.cached(active)?.as_ref(),
                layers_ref.cached(well)?.as_ref(),
                layers_ref.cached(taps)?.as_ref(),
                *side,
                dbu(*max_nm)?,
                limits,
            )?,
            Check::Antenna { .. } => return Ok((Vec::new(), None)),
        };
        let mut found: Vec<_> = found
            .into_iter()
            .map(|finding| RuleFinding {
                rule: index,
                finding,
            })
            .collect();
        found.sort_unstable();
        found.dedup();
        layers_ref.profile.rule(rule, start);
        Ok((found, local_decision))
    };

    let per_rule: Vec<(Vec<RuleFinding>, Option<DeviceDecision>)> = if selected.len() > 1 {
        selected
            .par_iter()
            .map(|&(index, rule)| eval_rule(index, rule))
            .collect::<Result<_>>()?
    } else {
        vec![eval_rule(selected[0].0, selected[0].1)?]
    };
    let mut results = Vec::new();
    let mut decision: Option<DeviceDecision> = None;
    for (found, dec) in per_rule {
        if let Some(d) = dec
            && (decision.is_none() || d.uses_gpu())
        {
            decision = Some(d);
        }
        extend_findings(&mut results, found, limits)?;
    }
    Ok((results, decision))
}

fn evaluate(
    deck: &Deck,
    masks: &MaskRegions,
    layout: &Layout,
    suite: Suite,
    bbox: Option<BBox>,
    limits: ResourceLimits,
    device: DeviceChoice,
) -> Result<(Vec<RuleFinding>, Option<DeviceDecision>)> {
    let units = layout.units;
    let mut layers = Layers::new(deck, masks, units, limits).with_profile(&layout.profile);
    evaluate_with_layers(deck, &mut layers, units, suite, bbox, limits, device)
}

fn net_labels_readonly(
    layers: &Layers<'_>,
    output: &str,
    connections: &[[String; 2]],
    limits: ResourceLimits,
) -> Result<Vec<usize>> {
    if connections.is_empty() {
        return layers.cached(output)?.component_labels(limits);
    }
    let names = BTreeSet::from_iter(
        std::iter::once(output).chain(connections.iter().flatten().map(String::as_str)),
    );
    let mut total = 0usize;
    let mut masks = BTreeMap::new();
    for name in names {
        let region = layers.cached(name)?;
        masks.insert(name, (region.clone(), total));
        total += region.len();
    }
    limits.memory_for(total, 224)?;
    let mut dsu = DisjointSet::new(total);
    for (region, offset) in masks.values() {
        for (i, label) in region.component_labels(limits)?.into_iter().enumerate() {
            dsu.union(i + offset, label + offset);
        }
    }
    for [a, b] in connections {
        let (a, ia) = &masks[a.as_str()];
        let (b, ib) = &masks[b.as_str()];
        let index = b.index();
        let (ai, bi) = (PolygonIndex::new(a), PolygonIndex::new(b));
        for i in 0..a.len() {
            index.visit(a.bounds(i), |j| {
                if ai.touches(i, &bi, j, false) {
                    dsu.union(i + ia, j + ib);
                }
                Ok(())
            })?;
        }
    }
    let (region, offset) = &masks[output];
    Ok((0..region.len()).map(|i| dsu.root(i + offset)).collect())
}
