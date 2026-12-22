//! Fuse a density-only union DAG into one exact area pass per target layer.
//! The generic evaluator handles arbitrary derivations and forced accelerators.

use crate::{Layout, RuleFinding, layout::Transform};
use rayon::prelude::*;
use rustdrc_geom::{BBox, Finding, Measurement, ResourceLimits, Result, UnionArea};
use rustdrc_rules::{Check, Deck, Layer, Suite};
use rustlayout_core::LayerKey;
use rustlayout_gds::CellId;
use std::collections::{BTreeMap, BTreeSet};

fn union_sources(deck: &Deck, name: &str) -> Option<BTreeSet<LayerKey>> {
    let mut keys = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut stack = vec![name];
    while let Some(name) = stack.pop() {
        if !visited.insert(name) {
            continue;
        }
        match deck.layers.get(name)? {
            Layer::Gds {
                gds_layer,
                gds_datatype,
            } => {
                keys.insert(LayerKey::new(*gds_layer, *gds_datatype));
            }
            Layer::Or { a, b } => stack.extend([a.as_str(), b.as_str()]),
            _ => return None,
        }
    }
    Some(keys)
}

// A slit can extend outside the metal. Integrate |A \ B| as
// |A union B| - |B| to avoid subtracting the uncovered portion twice.
fn sources(deck: &Deck, name: &str) -> Option<(BTreeSet<LayerKey>, BTreeSet<LayerKey>)> {
    if let Layer::Not { a, b } = &deck.layers[name] {
        let mut keys = union_sources(deck, a)?;
        let remove = union_sources(deck, b)?;
        keys.extend(&remove);
        Some((keys, remove))
    } else {
        Some((union_sources(deck, name)?, BTreeSet::new()))
    }
}

struct Masks<'a> {
    layout: &'a Layout,
    keys: BTreeSet<LayerKey>,
    present: BTreeMap<CellId, bool>,
}

impl Masks<'_> {
    fn mark(&mut self, cell: CellId) -> bool {
        if let Some(&v) = self.present.get(&cell) {
            return v;
        }
        let master = &self.layout.masters[&cell];
        let mut active = master.layers.keys().any(|k| self.keys.contains(k));
        for c in &master.children {
            active |= self.mark(c.cell);
        }
        self.present.insert(cell, active);
        active
    }

    fn emit(&self, cell: CellId, pose: Transform, sweep: &mut UnionArea) -> Result<usize> {
        let master = &self.layout.masters[&cell];
        let mut count = 0;
        for key in &self.keys {
            if let Some(region) = master.layers.get(key) {
                let identity = pose.matrix == [1, 0, 0, 1] && pose.offset == Default::default();
                for i in 0..region.len() {
                    if let Some(b) = region.rect(i) {
                        sweep.add_rect(if identity { b } else { pose.bbox(b)? })?;
                    } else if identity {
                        sweep.add(&region.shape(i))?;
                    } else {
                        sweep.add(&region.shape(i).map(|p| pose.point(p))?)?;
                    }
                }
                count += region.len();
            }
        }
        for &children in &master.children {
            if self.present[&children.cell] {
                children.for_each(|p| {
                    count += self.emit(children.cell, pose.compose(p)?, sweep)?;
                    Ok(())
                })?;
            }
        }
        Ok(count)
    }
}

pub(crate) fn evaluate(
    layout: &Layout,
    deck: &Deck,
    limits: ResourceLimits,
) -> Result<Option<Vec<RuleFinding>>> {
    let Some(bbox) = layout.chip_bbox else {
        return Ok(None);
    };
    let whole = [bbox.width(), bbox.height()];
    if whole.contains(&0) {
        return Ok(None);
    }
    let mut groups = BTreeMap::<&str, Vec<usize>>::new();
    for (i, r) in deck
        .rules
        .iter()
        .enumerate()
        .filter(|(_, r)| r.suite == Suite::Density)
    {
        let Check::Density { layer, .. } = &r.check else {
            return Ok(None);
        };
        if sources(deck, layer).is_none() {
            return Ok(None);
        }
        groups.entry(layer).or_default().push(i);
    }
    let _timer = layout.profile.stage("density_ms");
    // Emission traverses the hierarchy serially per target. Overlap a few
    // independent targets, bounding live event buffers even when a nested
    // parallel band sweep steals work. A large target can still run alone.
    let width = rayon::current_num_threads()
        .min(3)
        .min((limits.max_memory_bytes / (2 << 30)).max(1));
    let groups: Vec<_> = groups.into_iter().collect();
    let mut findings = Vec::new();
    for wave in groups.chunks(width) {
        let scratch = limits.after_reserving(findings.len() * 512)?;
        let task = ResourceLimits {
            max_memory_bytes: scratch.max_memory_bytes / wave.len(),
            ..scratch
        };
        let batches: Vec<_> = wave
            .par_iter()
            .map(|(name, ids)| evaluate_group(layout, deck, bbox, name, ids, task))
            .collect();
        let mut retry = Vec::new();
        for ((name, ids), result) in wave.iter().zip(batches) {
            match result {
                Err(e) if e.code == "limit.memory" && wave.len() > 1 => retry.push((name, ids)),
                Ok(None) if wave.len() > 1 => retry.push((name, ids)),
                other => {
                    let Some(items) = other? else { return Ok(None) };
                    crate::engine::extend_findings(&mut findings, items, limits)?;
                }
            }
        }
        for (name, ids) in retry {
            let scratch = limits.after_reserving(findings.len() * 512)?;
            let Some(items) = evaluate_group(layout, deck, bbox, name, ids, scratch)? else {
                return Ok(None);
            };
            crate::engine::extend_findings(&mut findings, items, limits)?;
        }
    }
    Ok(Some(findings))
}

fn evaluate_group(
    layout: &Layout,
    deck: &Deck,
    bbox: BBox,
    name: &str,
    indices: &[usize],
    limits: ResourceLimits,
) -> Result<Option<Vec<RuleFinding>>> {
    let profile = &layout.profile;
    let whole = [bbox.width(), bbox.height()];
    let mut findings = Vec::new();
    let mut windows = Vec::new();
    let mut ranges = Vec::new();
    for &i in indices {
        let Check::Density {
            window_nm,
            step_nm,
            global,
            ..
        } = &deck.rules[i].check
        else {
            return Ok(None);
        };
        let dbu =
            |v: &[i64; 2]| -> Result<_> { Ok([layout.units.dbu(v[0])?, layout.units.dbu(v[1])?]) };
        let (size, step) = if *global {
            (whole, whole)
        } else {
            (dbu(window_nm)?, dbu(step_nm)?)
        };
        if size.into_iter().chain(step).any(|x| x <= 0) {
            return Ok(None);
        }
        let start = windows.len();
        for y in (bbox.min.y..bbox.max.y).step_by(step[1] as usize) {
            for x in (bbox.min.x..bbox.max.x).step_by(step[0] as usize) {
                // Do not reject a legal individual rule because combining
                // several rules would exceed the per-pass budget.
                if windows.len() >= limits.max_tiles {
                    return Ok(None);
                }
                windows.push(BBox::new(
                    x,
                    y,
                    bbox.max.x.min(x.saturating_add(size[0])),
                    bbox.max.y.min(y.saturating_add(size[1])),
                ));
            }
        }
        ranges.push(start..windows.len());
    }
    let mut sweep = match UnionArea::new(&windows, limits) {
        Err(e) if matches!(e.code, "limit.tiles" | "limit.memory") => return Ok(None),
        other => other?,
    };
    let (keys, remove) = sources(deck, name).expect("validated union");
    let mut masks = Masks {
        layout,
        keys,
        present: BTreeMap::new(),
    };
    let count = {
        let _emit = profile.stage("flatten_ms");
        masks.mark(layout.top);
        match masks.emit(layout.top, Transform::IDENTITY, &mut sweep) {
            Err(e) if e.code == "geometry.density_angle" => return Ok(None),
            other => other?,
        }
    };
    let mut areas = {
        let _derive = profile.stage("layer_derive_ms");
        let start = profile.start();
        let areas = sweep.finish()?;
        profile.layer(name, start, count);
        areas
    };
    if !remove.is_empty() {
        let mut excluded = Masks {
            layout,
            keys: remove,
            present: BTreeMap::new(),
        };
        if excluded.mark(layout.top) {
            let mut holes = UnionArea::new(&windows, limits)?;
            match excluded.emit(layout.top, Transform::IDENTITY, &mut holes) {
                Err(e) if e.code == "geometry.density_angle" => return Ok(None),
                other => other?,
            };
            for (area, sub) in areas.iter_mut().zip(holes.finish()?) {
                *area -= sub;
            }
        }
    }
    for (&i, range) in indices.iter().zip(ranges) {
        let start = profile.start();
        let rule = &deck.rules[i];
        let Check::Density {
            min_ppm, max_ppm, ..
        } = &rule.check
        else {
            return Ok(None);
        };
        for j in range {
            let w = windows[j];
            let numerator = areas[j];
            let denominator = w.area() * 8;
            let measured = numerator * 1_000_000;
            let limit = if measured < denominator * i128::from(*min_ppm) {
                *min_ppm
            } else if measured > denominator * i128::from(*max_ppm) {
                *max_ppm
            } else {
                continue;
            };
            limits.violations(findings.len() + 1)?;
            limits.memory_for(findings.len() + 1, 512)?;
            findings.push(RuleFinding {
                rule: i,
                finding: Finding::new(
                    w,
                    vec![],
                    Some(Measurement::rational("fraction", numerator, denominator)),
                    Measurement::rational("fraction", i128::from(limit), 1_000_000),
                ),
            });
        }
        profile.rule(rule, start);
    }
    Ok(Some(findings))
}
