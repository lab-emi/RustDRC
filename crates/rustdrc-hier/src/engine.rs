use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use num_rational::BigRational;
use rayon::prelude::*;
use rustdrc_geom::{
    BBox, DensityWindow, DeviceChoice, DeviceDecision, DisjointSet, Error, Finding, IndexedShape,
    Point, Region, ResourceLimits, Result, SameNetMode, Shape, SpatialIndex,
    check_density_with_device, check_enclosure, check_eol_enclosure, check_eol_spacing_with_run,
    check_latchup, check_min_area, check_min_hole_area, check_min_spacing, check_min_width,
    check_notch, check_off_grid, check_spacing_with_labels, check_two_layer_spacing_filtered,
    check_wide_metal_spacing,
};
use rustdrc_rules::{Check, Deck, Suite};
use rustlayout_core::LayerKey;
use rustlayout_gds::CellId;

use crate::layout::Transform;
use crate::{Layers, Layout, MaskRegions, Units};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RuleFinding {
    pub rule: usize,
    pub finding: Finding,
}

/// Runs selected geometric rules in the calling Rayon pool. Density and tap
/// coverage consume the complete chip domain. Main checks can certify isolated
/// master placements and parallelize the remaining interaction components.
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
    let rules = |include: Suite| {
        deck.rules
            .iter()
            .any(|r| r.suite == include && suite.selects(include))
    };
    let main = rules(Suite::Main);
    let global = rules(Suite::Density) || rules(Suite::Latchup);
    let mut findings = Vec::new();
    let mut decision = None;
    if flat && (main || global) {
        let masks = layout.flatten(limits)?;
        let (found, dec) = evaluate(
            deck,
            &masks,
            layout.units,
            suite,
            layout.chip_bbox,
            limits,
            device,
        )?;
        findings = found;
        decision = dec;
    } else {
        if main {
            findings = Hierarchy {
                layout,
                deck,
                halo: layout.units.dbu(deck.max_rule_halo_nm(Suite::Main)?)?,
                grid: layout.units.dbu(deck.grid_nm)?,
                tile_dbu,
                limits,
            }
            .run()?;
        }
        if global {
            let masks = layout.flatten(limits)?;
            for target in [Suite::Density, Suite::Latchup]
                .into_iter()
                .filter(|s| rules(*s))
            {
                let (found, dec) = evaluate(
                    deck,
                    &masks,
                    layout.units,
                    target,
                    layout.chip_bbox,
                    limits,
                    device,
                )?;
                if let Some(d) = dec
                    && (decision.is_none() || d.uses_gpu())
                {
                    decision = Some(d);
                }
                extend_findings(&mut findings, found, limits)?;
            }
        }
    }
    canonical(&mut findings, limits)?;
    Ok((findings, decision))
}

fn canonical(items: &mut Vec<RuleFinding>, limits: ResourceLimits) -> Result<()> {
    items.sort_unstable();
    items.dedup();
    limits.violations(items.len())
}

fn extend_findings(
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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CacheKey {
    cell: CellId,
    matrix: [i64; 4],
    phase: Point,
}

#[derive(Clone, Copy)]
struct Instance {
    cell: CellId,
    pose: Transform,
    bbox: BBox,
}

struct Hierarchy<'a> {
    layout: &'a Layout,
    deck: &'a Deck,
    halo: i64,
    grid: i64,
    tile_dbu: i64,
    limits: ResourceLimits,
}

impl Hierarchy<'_> {
    fn run(&self) -> Result<Vec<RuleFinding>> {
        let top = &self.layout.masters[&self.layout.top];
        if let Some(bbox) = top.bbox {
            self.check_tile_count(bbox)?;
        }
        self.interior(self.layout.top, Transform::IDENTITY, &mut BTreeMap::new())
    }

    fn check_tile_count(&self, bbox: BBox) -> Result<()> {
        let count =
            |span| (i128::from(span) + i128::from(self.tile_dbu) - 1) / i128::from(self.tile_dbu);
        let count = count(bbox.width()) * count(bbox.height());
        self.limits
            .tiles(usize::try_from(count).unwrap_or(usize::MAX))
    }

    fn interior(
        &self,
        cell: CellId,
        pose: Transform,
        cache: &mut BTreeMap<CacheKey, Vec<RuleFinding>>,
    ) -> Result<Vec<RuleFinding>> {
        let master = &self.layout.masters[&cell];
        let mut instances = Vec::new();
        let mut artwork = Vec::new();
        for (&key, region) in &master.layers {
            for shape in region.shapes() {
                artwork.push((key, shape.map(|p| pose.point(p))?));
            }
        }
        for &children in &master.children {
            if let Some(bbox) = self.layout.masters[&children.cell].bbox {
                children.for_each(|child| {
                    let child = pose.compose(child)?;
                    self.limits.memory_for(instances.len() + 1, 224)?;
                    instances.push(Instance {
                        cell: children.cell,
                        pose: child,
                        bbox: child.bbox(bbox)?,
                    });
                    Ok(())
                })?;
            }
        }
        let index = SpatialIndex::new(instances.iter().map(|instance| instance.bbox));
        let top_index = SpatialIndex::new(artwork.iter().map(|(_, shape)| shape.bbox()));
        let mut findings = Vec::new();
        let mut residual = Vec::new();
        for (i, instance) in instances.into_iter().enumerate() {
            let halo = instance.bbox.expanded(self.halo, self.halo);
            let touching = index.any(halo, |j| i != j) || top_index.any(halo, |_| true);
            if touching {
                self.layout
                    .visit(instance.cell, instance.pose, &mut |key, shape| {
                        self.limits
                            .memory_for(artwork.len() + residual.len() + 1, 224)?;
                        residual.push((key, shape));
                        Ok(())
                    })?;
                continue;
            }
            let phase = Point::new(
                instance.pose.offset.x.rem_euclid(self.grid),
                instance.pose.offset.y.rem_euclid(self.grid),
            );
            let key = CacheKey {
                cell: instance.cell,
                matrix: instance.pose.matrix,
                phase,
            };
            if !cache.contains_key(&key) {
                let cached = self.interior(
                    instance.cell,
                    Transform {
                        offset: phase,
                        ..instance.pose
                    },
                    cache,
                )?;
                cache.insert(key, cached);
            }
            let dx = instance.pose.offset.x - phase.x;
            let dy = instance.pose.offset.y - phase.y;
            let template = &cache[&key];
            self.limits
                .violations(findings.len().saturating_add(template.len()))?;
            self.limits
                .memory_for(findings.len().saturating_add(template.len()), 512)?;
            for found in template {
                let mut found = found.clone();
                found.finding.bbox_dbu = found.finding.bbox_dbu.translated(dx, dy)?;
                for edge in &mut found.finding.edges_dbu {
                    *edge = edge.translated(dx, dy)?;
                }
                findings.push(found);
            }
        }
        drop(index);
        drop(top_index);
        artwork.append(&mut residual);
        extend_findings(&mut findings, self.tiles(artwork)?, self.limits)?;
        canonical(&mut findings, self.limits)?;
        Ok(findings)
    }

    fn tiles(&self, artwork: Vec<(LayerKey, Shape)>) -> Result<Vec<RuleFinding>> {
        if artwork.is_empty() {
            return Ok(Vec::new());
        }
        self.limits.memory_for(artwork.len(), 224)?;
        // A shape claims every tile touched by its half-halo. If a pair
        // can interact, its claimed tile ranges intersect. Union tile
        // ownership before dispatch so complete polygons are never clipped.
        let overlap = (self.halo + 1) / 2;
        let bounds = artwork
            .iter()
            .map(|(_, s)| s.bbox())
            .reduce(BBox::union)
            .ok_or_else(|| Error::new("engine.tiles", "no tile origin"))?
            .expanded(overlap, overlap);
        let x_tile = |x| (x - bounds.min.x) / self.tile_dbu;
        let y_tile = |y| (y - bounds.min.y) / self.tile_dbu;
        let nx = 1 + x_tile(bounds.max.x);
        let ny = 1 + y_tile(bounds.max.y);
        let grid_len = usize::try_from(i128::from(nx) * i128::from(ny)).unwrap_or(usize::MAX);
        self.limits.tiles(grid_len)?;
        self.limits.memory_for(grid_len, 32)?;
        let tile = |x, y| (y * nx + x) as usize;
        let tile_weight =
            |shape: &Shape| 192usize.saturating_add(shape.vertex_count().saturating_mul(16));
        let occupied = artwork.iter().fold(0usize, |sum, (_, shape)| {
            sum.saturating_add(tile_weight(shape))
        });
        let scratch = self
            .limits
            .after_reserving(occupied.saturating_add(grid_len.saturating_mul(32)))?;
        let mut tiles = DisjointSet::new(grid_len);
        let mut owned = Vec::with_capacity(artwork.len());
        let mut claims = 0usize;
        for (_, shape) in &artwork {
            let footprint = shape.bbox().expanded(overlap, overlap);
            let (x0, y0) = (x_tile(footprint.min.x), y_tile(footprint.min.y));
            let (x1, y1) = (x_tile(footprint.max.x), y_tile(footprint.max.y));
            let owner = tile(x0, y0);
            claims = claims.saturating_add(((x1 - x0 + 1) * (y1 - y0 + 1)) as usize);
            self.limits.memory_for(claims.div_ceil(16), 1)?;
            for y in y0..=y1 {
                for x in x0..=x1 {
                    tiles.union(owner, tile(x, y));
                }
            }
            owned.push(owner);
        }
        let mut ordered: Vec<_> = artwork
            .into_iter()
            .zip(owned)
            .map(|(shape, owner)| {
                let id = tiles.root(owner) as u64;
                let (x, y) = (id % nx as u64, id / nx as u64);
                ((hilbert(x, y), x, y), shape)
            })
            .collect();
        ordered.sort_unstable_by_key(|(tile, _)| *tile);
        let tile_count = ordered.chunk_by(|a, b| a.0 == b.0).count();
        self.limits.tiles(tile_count)?;
        if tile_count == 1 {
            // Single merged tile (e.g. full-chip power rails): move shapes directly
            // into `masks` without cloning all polygons or double-charging memory.
            let mut grouped: BTreeMap<LayerKey, Vec<Shape>> = BTreeMap::new();
            for (_, (key, shape)) in ordered {
                grouped.entry(key).or_default().push(shape);
            }
            let masks: MaskRegions = grouped
                .into_iter()
                .map(|(k, shapes)| (k, Region::new(shapes)))
                .collect();
            let (mut findings, _) = evaluate(
                self.deck,
                &masks,
                self.layout.units,
                Suite::Main,
                None,
                self.limits,
                DeviceChoice::Cpu,
            )?;
            canonical(&mut findings, self.limits)?;
            return Ok(findings);
        }
        let tiles: Vec<_> = ordered.chunk_by(|a, b| a.0 == b.0).collect();
        let count = AtomicUsize::new(0);
        let results: Vec<_> = tiles
            .into_par_iter()
            .map(|tile| {
                let mut masks = BTreeMap::new();
                for (_, (key, shape)) in tile {
                    masks
                        .entry(*key)
                        .or_insert_with(Vec::new)
                        .push(shape.clone());
                }
                let masks = masks
                    .into_iter()
                    .map(|(k, shapes)| (k, Region::new(shapes)))
                    .collect();
                let footprint: usize = tile.iter().map(|(_, (_, shape))| tile_weight(shape)).sum();
                let memory = (scratch.max_memory_bytes as u128 * footprint as u128
                    / occupied as u128) as usize;
                let task_limits = ResourceLimits {
                    max_memory_bytes: memory,
                    ..self.limits
                };
                let (mut findings, _) = evaluate(
                    self.deck,
                    &masks,
                    self.layout.units,
                    Suite::Main,
                    None,
                    task_limits,
                    DeviceChoice::Cpu,
                )?;
                canonical(&mut findings, self.limits)?;
                let n = count.fetch_add(findings.len(), Ordering::Relaxed) + findings.len();
                if n > self.limits.max_violations {
                    self.limits
                        .violations(self.limits.max_violations.saturating_add(1))?;
                }
                self.limits.memory_for(n, 512)?;
                Ok(findings)
            })
            .collect::<Result<_>>()?;
        Ok(results.into_iter().flatten().collect())
    }
}

// Encode both axes without a signed cast or a fixed 32-bit chip-coordinate assumption.
fn hilbert(x: u64, y: u64) -> u128 {
    const BITS: u32 = 46; // Geometry coordinates are bounded to ±2^44 DBU.
    let mask = (1u64 << BITS) - 1;
    let (mut x, mut y) = (x, y);
    let mut value = 0u128;
    for bit in (0..BITS).rev() {
        let rx = (x >> bit) & 1;
        let ry = (y >> bit) & 1;
        value = (value << 2) | u128::from((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                x ^= mask;
                y ^= mask;
            }
            std::mem::swap(&mut x, &mut y);
        }
    }
    value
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
            Check::OffGrid { layer } => {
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
        layers.precompute_parallel(&needed)?;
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
    let selected: Vec<(usize, &rustdrc_rules::Rule)> = deck
        .rules
        .iter()
        .enumerate()
        .filter(|(_, r)| suite.selects(r.suite))
        .collect();
    if selected.is_empty() {
        return Ok((Vec::new(), None));
    }
    let eval_rule = |index: usize,
                     rule: &rustdrc_rules::Rule|
     -> Result<(Vec<RuleFinding>, Option<DeviceDecision>)> {
        let dbu = |nm| units.dbu(nm);
        let area = |nm2: i64| {
            BigRational::new(
                (i128::from(nm2) * 1_000_000).into(),
                (i128::from(units.pm_per_dbu).pow(2)).into(),
            )
        };
        let mut local_decision = None;
        let found = match &rule.check {
            Check::MinWidth { layer, min_nm } => {
                check_min_width(layers_ref.cached(layer)?.as_ref(), dbu(*min_nm)?, limits)?
            }
            Check::MinSpacing {
                layer,
                min_nm,
                metric,
                include_notch,
            } => {
                let region = layers_ref.cached(layer)?;
                let distance = dbu(*min_nm)?;
                let mut output =
                    check_min_spacing(&region, distance, *metric, SameNetMode::Any, limits)?;
                if *include_notch {
                    output.extend(check_notch(&region, distance, limits)?);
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
                check_min_hole_area(layers_ref.cached(layer)?.as_ref(), &area(*min_nm2), limits)?
            }
            Check::Notch { layer, min_nm } => {
                check_notch(layers_ref.cached(layer)?.as_ref(), dbu(*min_nm)?, limits)?
            }
            Check::OffGrid { layer } => check_off_grid(
                layers_ref.raw_readonly(layer)?.as_ref(),
                dbu(deck.grid_nm)?,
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
    units: Units,
    suite: Suite,
    bbox: Option<BBox>,
    limits: ResourceLimits,
    device: DeviceChoice,
) -> Result<(Vec<RuleFinding>, Option<DeviceDecision>)> {
    let mut layers = Layers::new(deck, masks, units, limits);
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
        total += region.shapes().len();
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
        let index = SpatialIndex::new(b.shapes().iter().map(Shape::bbox));
        let a_idx: Vec<IndexedShape<'_>> = a.shapes().par_iter().map(IndexedShape::new).collect();
        let b_idx: Vec<IndexedShape<'_>> = b.shapes().par_iter().map(IndexedShape::new).collect();
        let pairs: Result<Vec<Vec<(usize, usize)>>> = a
            .shapes()
            .par_iter()
            .enumerate()
            .map(|(i, shape)| {
                let mut local = Vec::new();
                index.visit(shape.bbox(), |j| {
                    if a_idx[i].touches(&b_idx[j]) {
                        local.push((i + ia, j + ib));
                    }
                    Ok(())
                })?;
                Ok(local)
            })
            .collect();
        for batch in pairs? {
            for (u, v) in batch {
                dsu.union(u, v);
            }
        }
    }
    let (region, offset) = &masks[output];
    Ok((0..region.shapes().len())
        .map(|i| dsu.root(i + offset))
        .collect())
}
