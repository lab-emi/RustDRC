//! Optional, per-run counters. No process-global state or timers on the default path.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rustdrc_rules::Rule;
use serde::Serialize;

#[derive(Clone, Default)]
pub struct Profile(Option<Arc<Mutex<Counters>>>);

#[derive(Default)]
struct Counters {
    stages: BTreeMap<&'static str, Option<f64>>,
    hierarchy: HierarchyStats,
    occupied: BTreeSet<rustdrc_geom::Point>,
    layers: BTreeMap<String, LayerTime>,
    rules: BTreeMap<String, RuleTime>,
    antenna_steps: Vec<AntennaStep>,
}

#[derive(Clone, Default, Serialize)]
pub struct HierarchyStats {
    pub total_instances: Option<usize>,
    pub active_shapes: Option<usize>,
    pub cached_interior_instances: usize,
    pub cache_hits: usize,
    pub flattened_residual_instances: usize,
    pub grid_tiles: usize,
    pub tiling_mode: Option<&'static str>,
    pub tile_count: usize,
    pub max_tile_shapes: usize,
    pub single_tile_cause: Option<&'static str>,
}

#[derive(Clone, Serialize)]
pub struct LayerTime {
    name: String,
    wall_ms: f64,
    shapes: usize,
    calls: usize,
}

#[derive(Clone, Serialize)]
pub struct RuleTime {
    rule_id: String,
    category: &'static str,
    wall_ms: f64,
    calls: usize,
    violations: Option<usize>,
}

#[derive(Clone, Serialize)]
struct AntennaStep {
    name: String,
    shapes: usize,
    load_ms: f64,
    connect_ms: f64,
    eval_ms: f64,
}

#[derive(Serialize)]
pub struct Timing {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    antenna_steps: Vec<AntennaStep>,
    stages: BTreeMap<&'static str, Option<f64>>,
    hierarchy: HierarchyStats,
    slowest_derived_layers: Vec<LayerTime>,
    slowest_rules: Vec<RuleTime>,
    layers_truncated: bool,
    rules_truncated: bool,
}

impl Profile {
    pub fn enabled() -> Self {
        let mut counters = Counters::default();
        for key in [
            "parse_ms",
            "master_build_ms",
            "flatten_ms",
            "layer_normalize_ms",
            "layer_derive_ms",
            "main_eval_ms",
            "antenna_ms",
            "density_ms",
            "latchup_ms",
            "report_write_ms",
            "hierarchy_ms",
            "tiling_ms",
            "antenna_index_ms",
        ] {
            counters.stages.insert(key, None);
        }
        Self(Some(Arc::new(Mutex::new(counters))))
    }

    fn update(&self, f: impl FnOnce(&mut Counters)) {
        if let Some(state) = &self.0 {
            f(&mut state.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }

    pub fn start(&self) -> Option<Instant> {
        self.0.as_ref().map(|_| Instant::now())
    }

    pub fn stage(&self, name: &'static str) -> Stage<'_> {
        Stage {
            profile: self,
            name,
            start: self.start(),
        }
    }

    pub(crate) fn hierarchy(&self, f: impl FnOnce(&mut HierarchyStats)) {
        self.update(|c| f(&mut c.hierarchy));
    }

    pub(crate) fn tile(&self, core: rustdrc_geom::BBox, slots: usize, shapes: usize) {
        self.update(|c| {
            let h = &mut c.hierarchy;
            h.grid_tiles = slots;
            h.tiling_mode = Some(if slots > 1 {
                "clipped_halo"
            } else {
                "single_tile"
            });
            if shapes > 0 {
                c.occupied.insert(core.min);
            }
            h.tile_count = c.occupied.len();
            h.max_tile_shapes = h.max_tile_shapes.max(shapes);
        });
    }

    pub fn antenna_step(
        &self,
        name: &str,
        shapes: usize,
        load: Option<Instant>,
        connect: Option<Instant>,
        eval: Option<Instant>,
    ) {
        if let (Some(load), Some(connect), Some(eval)) = (load, connect, eval) {
            let eval_ms = eval.elapsed().as_secs_f64() * 1000.;
            self.update(|c| {
                c.antenna_steps.push(AntennaStep {
                    name: name.to_owned(),
                    shapes,
                    load_ms: (connect - load).as_secs_f64() * 1000.,
                    connect_ms: (eval - connect).as_secs_f64() * 1000.,
                    eval_ms,
                })
            });
        }
    }

    pub fn rule(&self, rule: &Rule, start: Option<Instant>) {
        if let Some(start) = start {
            let ms = start.elapsed().as_secs_f64() * 1000.;
            self.update(|c| {
                let t = c.rules.entry(rule.id.clone()).or_insert_with(|| RuleTime {
                    rule_id: rule.id.clone(),
                    category: rule.check.category(),
                    wall_ms: 0.,
                    calls: 0,
                    violations: None,
                });
                t.wall_ms += ms;
                t.calls += 1;
            });
        }
    }

    pub(crate) fn layer(&self, name: &str, start: Option<Instant>, shapes: usize) {
        if let Some(start) = start {
            let ms = start.elapsed().as_secs_f64() * 1000.;
            self.update(|c| {
                let t = c
                    .layers
                    .entry(name.to_owned())
                    .or_insert_with(|| LayerTime {
                        name: name.to_owned(),
                        wall_ms: 0.,
                        shapes: 0,
                        calls: 0,
                    });
                t.wall_ms += ms;
                t.shapes = t.shapes.saturating_add(shapes);
                t.calls += 1;
            });
        }
    }

    /// Final report counts include replicated cached placements and deduplication.
    pub fn snapshot(&self, counts: Option<&BTreeMap<String, usize>>) -> Option<Timing> {
        let c = self.0.as_ref()?.lock().unwrap_or_else(|e| e.into_inner());
        let mut layers: Vec<_> = c.layers.values().cloned().collect();
        let mut rules: Vec<_> = c.rules.values().cloned().collect();
        let layers_truncated = layers.len() > 10;
        let rules_truncated = rules.len() > 15;
        layers.sort_by(|a, b| b.wall_ms.total_cmp(&a.wall_ms).then(a.name.cmp(&b.name)));
        layers.truncate(10);
        rules.sort_by(|a, b| {
            b.wall_ms
                .total_cmp(&a.wall_ms)
                .then(a.rule_id.cmp(&b.rule_id))
        });
        rules.truncate(15);
        for r in &mut rules {
            r.violations = counts.map(|m| m.get(&r.rule_id).copied().unwrap_or_default());
        }
        Some(Timing {
            stages: c.stages.clone(),
            antenna_steps: c.antenna_steps.clone(),
            hierarchy: c.hierarchy.clone(),
            slowest_derived_layers: layers,
            slowest_rules: rules,
            layers_truncated,
            rules_truncated,
        })
    }
}

#[must_use]
pub struct Stage<'a> {
    profile: &'a Profile,
    name: &'static str,
    start: Option<Instant>,
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let ms = start.elapsed().as_secs_f64() * 1000.;
            self.profile
                .update(|c| *c.stages.entry(self.name).or_default().get_or_insert(0.) += ms);
        }
    }
}
