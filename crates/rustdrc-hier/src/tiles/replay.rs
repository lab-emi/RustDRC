//! Bounded replay of complete cuts restored at tile seams.
use super::{Cuts, run};
use crate::{Layers, Layout, RuleFinding, engine::extend_findings};
use rayon::prelude::*;
use rustdrc_geom::{ResourceLimits, Result};
use rustdrc_rules::Suite;
use std::collections::{BTreeMap, BTreeSet};

struct ReplayCut<'a> {
    name: &'a str,
    plan: &'a Cuts<'a>,
    first: usize,
    work: usize,
}

impl ReplayCut<'_> {
    fn run_alone(
        &self,
        layout: &Layout,
        boundary: &mut Layers<'_>,
        scratch: ResourceLimits,
    ) -> Result<Vec<RuleFinding>> {
        let result = self.run(layout, boundary, scratch);
        for &mask in &self.plan.masks {
            boundary.release_indices(mask);
        }
        result
    }

    fn run(
        &self,
        layout: &Layout,
        boundary: &Layers<'_>,
        scratch: ResourceLimits,
    ) -> Result<Vec<RuleFinding>> {
        // Layers accounts for the shared inputs locally too. Credit exactly
        // the bytes already charged to the boundary, including ready trees.
        let mut task = scratch;
        for &mask in &self.plan.masks {
            task.max_memory_bytes = task
                .max_memory_bytes
                .saturating_add(boundary.cached(mask)?.bytes());
        }
        let empty = BTreeMap::new();
        let mut group =
            Layers::new(boundary.deck, &empty, layout.units, task).with_profile(&layout.profile);
        let raw = boundary.cached(self.name)?;
        group.set(self.name, raw.select(|i| i >= self.first))?;
        for &mask in &self.plan.masks {
            group.set(mask, boundary.cached(mask)?.as_ref().clone())?;
        }
        for &i in &self.plan.rules {
            for layer in boundary.deck.rules[i].check.layers() {
                group.get(layer)?;
            }
        }
        run(&group, layout, &self.plan.rules, Suite::Main, task)
    }
}

/// Pack restored groups by private work and the union of their partner
/// trees. Only the restored suffix owns cuts. All partners are read-only.
pub(super) fn replay_cuts<'a>(
    layout: &Layout,
    plans: &'a BTreeMap<&'a str, Cuts<'a>>,
    boundary: &mut Layers<'_>,
    found: &mut Vec<RuleFinding>,
    limits: ResourceLimits,
) -> Result<BTreeSet<&'a str>> {
    let _timer = layout.profile.stage("main_cut_replay_ms");
    let mut pending = Vec::new();
    let mut reserves = BTreeMap::new();
    for (&name, plan) in plans {
        let first = boundary.ends(name).last().copied().unwrap_or_default();
        let count = boundary.cached(name)?.len() - first;
        if count == 0 {
            continue;
        }
        // Estimate selection buffers and one interaction workspace. Boolean
        // fragmentation is data-dependent, so this is not a rejection test.
        let mut workspace = 0;
        for &mask in &plan.masks {
            let r = boundary.cached(mask)?;
            reserves
                .entry(mask)
                .or_insert_with(|| r.index_reserve(true, true));
            workspace = workspace.max(r.bytes()).max(r.len().saturating_mul(128));
        }
        let work = workspace.saturating_add(count.saturating_mul(512));
        pending.push(ReplayCut {
            name,
            plan,
            first,
            work,
        });
    }
    pending.sort_unstable_by_key(|job| (job.work, job.name));
    let scratch = |boundary: &Layers<'_>, n: usize| {
        limits.after_reserving(
            boundary
                .retained_bytes()
                .saturating_add(n.saturating_mul(512)),
        )
    };
    while !pending.is_empty() {
        let mut spare = scratch(boundary, found.len())?.max_memory_bytes;
        let mut masks = BTreeSet::new();
        let mut wave = Vec::new();
        let mut private = 0;
        for i in (0..pending.len()).rev() {
            let job = &pending[i];
            let cost = job
                .plan
                .masks
                .difference(&masks)
                .fold(job.work, |n, mask| n.saturating_add(reserves[mask]));
            if cost <= spare {
                spare -= cost;
                private += job.work;
                masks.extend(&job.plan.masks);
                wave.push(pending.remove(i));
            }
        }
        if wave.is_empty() {
            // A conservative estimate can exceed the remaining budget.
            // Admit one cold group and let the actual geometry decide.
            let job = pending.pop().expect("pending cut");
            let hits = job.run_alone(layout, boundary, scratch(boundary, found.len())?)?;
            extend_findings(found, hits, limits)?;
            continue;
        }
        {
            let _warm = layout.profile.stage("main_cut_index_ms");
            masks.par_iter().try_for_each(|&name| -> Result<()> {
                let r = boundary.cached(name)?;
                rayon::join(
                    || r.prepare_index(),
                    || rustdrc_geom::PolygonIndex::prepare(&r),
                );
                Ok(())
            })?;
        }
        let available = scratch(boundary, found.len())?;
        let extra = available.after_reserving(private)?.max_memory_bytes / wave.len();
        let batches: Vec<_> = wave
            .par_iter()
            .map(|job| {
                job.run(
                    layout,
                    boundary,
                    ResourceLimits {
                        max_memory_bytes: job.work + extra,
                        ..available
                    },
                )
            })
            .collect();
        let mut retry = Vec::new();
        for (job, batch) in wave.into_iter().zip(batches) {
            match batch {
                Err(e) if e.code == "limit.memory" => retry.push(job),
                other => extend_findings(found, other?, limits)?,
            }
        }
        if pending.is_empty() && retry.is_empty() {
            return Ok(masks);
        }
        for mask in masks {
            boundary.release_indices(mask);
        }
        // Drop the other tasks and their indexes before retrying. No
        // partial findings from a failed task have escaped into the sink.
        for job in retry {
            let hits = job.run_alone(layout, boundary, scratch(boundary, found.len())?)?;
            extend_findings(found, hits, limits)?;
        }
    }
    Ok(BTreeSet::new())
}

/// Consume local rules that query the last wave's partner trees before
/// releasing them. A cold second operand still needs its usual admission
/// check. If it cannot fit, leave the rules for ordinary grouped replay.
pub(super) fn reuse_partners(
    layout: &Layout,
    masks: BTreeSet<&str>,
    local: &mut Vec<usize>,
    boundary: &mut Layers<'_>,
    found: &mut Vec<RuleFinding>,
    limits: ResourceLimits,
) -> Result<()> {
    if masks.is_empty() {
        return Ok(());
    }
    let _timer = layout.profile.stage("main_local_replay_ms");
    let (ready, remaining): (Vec<_>, Vec<_>) = local.iter().copied().partition(|&i| {
        let names = boundary.deck.rules[i].check.layers();
        names.iter().any(|name| masks.contains(name))
            && names.iter().all(|name| boundary.cached(name).is_ok())
    });
    if !ready.is_empty() {
        let task = limits.after_reserving(found.len() * 512)?;
        match run(boundary, layout, &ready, Suite::Main, task) {
            Err(e) if e.code == "limit.memory" => (),
            other => {
                extend_findings(found, other?, limits)?;
                *local = remaining;
            }
        }
        for i in ready {
            for name in boundary.deck.rules[i].check.layers() {
                boundary.release_indices(name);
            }
        }
    }
    for name in masks {
        boundary.release_indices(name);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::cut_plan;
    use super::*;
    use rustdrc_geom::{BBox, Region, Shape};
    use rustlayout_gds::CellId;

    fn replay_layout() -> Layout {
        Layout {
            profile: crate::Profile::default(),
            top_name: "TOP".into(),
            units: crate::Units { pm_per_dbu: 1000 },
            chip_bbox: None,
            expanded_shapes: 0,
            grid: Default::default(),
            top: CellId(0),
            masters: BTreeMap::new(),
        }
    }

    fn rectangles(n: i64, y: i64) -> Region {
        Region::new(
            (0..n)
                .map(|i| Shape::rectangle(BBox::new(i * 100, y, i * 100 + 80, y + 80)).unwrap())
                .collect(),
        )
        .normalized(ResourceLimits::default())
        .unwrap()
    }

    #[test]
    fn heavy_cut_borrows_spare_budget_without_rechecking_owned_prefix() {
        let layout = replay_layout();
        let deck = rustdrc_rules::Pdk::IhpSg13g2.builtin().unwrap();
        let empty = BTreeMap::new();
        let mut boundary = Layers::new(&deck, &empty, layout.units, ResourceLimits::default());
        let mut plans = BTreeMap::new();
        for (id, count) in [("V1.c", 4096), ("V3.c", 1), ("TV2.c", 1)] {
            let rule = deck.rules.iter().position(|r| r.id == id).unwrap();
            let (name, masks) = cut_plan(&deck, &deck.rules[rule].check).unwrap();
            let mask = *masks.first().unwrap();
            boundary.set(mask, rectangles(count, 1000)).unwrap();
            boundary.set(name, rectangles(2, 0)).unwrap();
            boundary.tile_ends.insert(name.into(), vec![1]);
            plans.insert(
                name,
                Cuts {
                    rules: vec![rule],
                    masks,
                },
            );
        }
        let retained = boundary.retained_bytes();
        let budget = 384 << 10;
        let need = boundary.cached("m1").unwrap().index_reserve(true, true);
        assert!(budget / plans.len() < need && need < budget);
        let equal_slice = ResourceLimits {
            max_memory_bytes: budget / plans.len(),
            ..Default::default()
        };
        let heavy = ReplayCut {
            name: "v1",
            plan: &plans["v1"],
            first: 1,
            work: 0,
        };
        assert_eq!(
            heavy.run(&layout, &boundary, equal_slice).unwrap_err().code,
            "limit.memory"
        );
        let run = |boundary: &mut Layers<'_>, spare, cap| {
            let limits = ResourceLimits {
                max_memory_bytes: retained + spare,
                max_violations: cap,
                ..Default::default()
            };
            let mut found = Vec::new();
            let masks = replay_cuts(&layout, &plans, boundary, &mut found, limits)?;
            reuse_partners(&layout, masks, &mut vec![], boundary, &mut found, limits)?;
            found.sort_unstable();
            Ok::<_, rustdrc_geom::Error>(found)
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        pool.install(|| {
            let expected = run(&mut boundary, 4 << 20, 3).unwrap();
            assert_eq!(expected.len(), 3);
            assert!(expected.iter().all(|f| f.finding.bbox_dbu.min.x == 100));
            assert_eq!(run(&mut boundary, budget, 3).unwrap(), expected);
            assert_eq!(boundary.retained_bytes(), retained);
            assert_eq!(
                run(&mut boundary, need - 1, 3).unwrap_err().code,
                "limit.memory"
            );
            assert_eq!(
                run(&mut boundary, budget, 2).unwrap_err().code,
                "limit.violations"
            );
        });
    }

    #[test]
    fn underestimated_output_retries_alone_and_keeps_each_marker_once() {
        let layout = replay_layout();
        let deck = rustdrc_rules::Pdk::IhpSg13g2.builtin().unwrap();
        let empty = BTreeMap::new();
        let mut boundary = Layers::new(&deck, &empty, layout.units, ResourceLimits::default());
        let mut plans = BTreeMap::<_, Cuts>::new();
        for id in ["V1.c", "M2.c", "V3.c"] {
            let rule = deck.rules.iter().position(|r| r.id == id).unwrap();
            let (name, masks) = cut_plan(&deck, &deck.rules[rule].check).unwrap();
            boundary
                .set(masks.first().unwrap(), rectangles(1, 1000))
                .unwrap();
            let group = plans.entry(name).or_default();
            group.rules.push(rule);
            group.masks.extend(masks);
        }
        boundary.set("v1", rectangles(64, 0)).unwrap();
        boundary.set("v3", rectangles(1, 0)).unwrap();
        // Two checks produce 128 distinct findings for the same 64 cuts.
        // They fit together only after the other group has retired.
        let limits = ResourceLimits {
            max_memory_bytes: boundary.retained_bytes() + (85 << 10),
            max_violations: 129,
            ..Default::default()
        };
        let mut found = Vec::new();
        let warm = replay_cuts(&layout, &plans, &mut boundary, &mut found, limits).unwrap();
        assert!(warm.is_empty());
        found.sort_unstable();
        assert_eq!(found.len(), 129);
        assert!(found.windows(2).all(|p| p[0] != p[1]));
    }
}
