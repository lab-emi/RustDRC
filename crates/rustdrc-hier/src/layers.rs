use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rayon::prelude::*;
use rustdrc_geom::{Boolean, Error, Region, ResourceLimits, Result};
use rustdrc_rules::{Deck, Layer};
use rustlayout_core::LayerKey;

use crate::{MaskRegions, Units};

/// Normalizes each input mask and evaluates each derivation once per work unit.
pub struct Layers<'a> {
    deck: &'a Deck,
    masks: &'a MaskRegions,
    units: Units,
    limits: ResourceLimits,
    cache: BTreeMap<String, Arc<Region>>,
    normalized_masks: BTreeMap<LayerKey, Arc<Region>>,
    retained: usize,
}

impl<'a> Layers<'a> {
    pub fn new(
        deck: &'a Deck,
        masks: &'a MaskRegions,
        units: Units,
        limits: ResourceLimits,
    ) -> Self {
        Self {
            deck,
            masks,
            units,
            limits,
            cache: BTreeMap::new(),
            normalized_masks: BTreeMap::new(),
            retained: 0,
        }
    }

    pub fn raw(&mut self, name: &str) -> Result<Arc<Region>> {
        if let Some(Layer::Gds {
            gds_layer,
            gds_datatype,
        }) = self.deck.layers.get(name)
        {
            let key = LayerKey::new(*gds_layer, *gds_datatype);
            return Ok(Arc::new(self.masks.get(&key).cloned().unwrap_or_default()));
        }
        self.get(name)
    }

    /// Read-only raw lookup (for parallel rule evaluation after `precompute_parallel`).
    pub fn raw_readonly(&self, name: &str) -> Result<Arc<Region>> {
        if let Some(Layer::Gds {
            gds_layer,
            gds_datatype,
        }) = self.deck.layers.get(name)
        {
            let key = LayerKey::new(*gds_layer, *gds_datatype);
            return Ok(Arc::new(self.masks.get(&key).cloned().unwrap_or_default()));
        }
        self.cached(name)
    }

    /// Read-only cached lookup (requires `precompute_parallel` or `get` first).
    pub fn cached(&self, name: &str) -> Result<Arc<Region>> {
        if let Some(v) = self.cache.get(name) {
            return Ok(v.clone());
        }
        if let Some(Layer::Gds {
            gds_layer,
            gds_datatype,
        }) = self.deck.layers.get(name)
        {
            let key = LayerKey::new(*gds_layer, *gds_datatype);
            if let Some(region) = self.normalized_masks.get(&key) {
                return Ok(region.clone());
            }
        }
        Err(Error::new(
            "deck.layer",
            format!("layer {name} not precomputed"),
        ))
    }

    /// Precompute a set of layers and all their transitive dependencies in
    /// level-by-level topological order, evaluating independent layers in parallel.
    pub fn precompute_parallel(&mut self, targets: &[&str]) -> Result<()> {
        let deck = self.deck;
        let mut depths: BTreeMap<&'a str, usize> = BTreeMap::new();
        let mut visiting: BTreeSet<String> = BTreeSet::new();
        for &name in targets {
            measure_depth(deck, name, &mut depths, &mut visiting)?;
        }
        let max_depth = depths.values().copied().max().unwrap_or(0);
        // Level 0: normalize all uncached unique LayerKey GDS masks in parallel.
        let mut raw_keys: BTreeSet<LayerKey> = BTreeSet::new();
        let mut gds_names: Vec<(&'a str, LayerKey)> = Vec::new();
        for (&name, &d) in &depths {
            if d == 0
                && !self.cache.contains_key(name)
                && let Some(Layer::Gds {
                    gds_layer,
                    gds_datatype,
                }) = deck.layers.get(name)
            {
                let key = LayerKey::new(*gds_layer, *gds_datatype);
                gds_names.push((name, key));
                if !self.normalized_masks.contains_key(&key) {
                    raw_keys.insert(key);
                }
            }
        }
        if !raw_keys.is_empty() {
            let scratch = self.limits.after_reserving(self.retained)?;
            let keys_vec: Vec<LayerKey> = raw_keys.into_iter().collect();
            let masks = self.masks;
            let normalized: Result<Vec<(LayerKey, Region)>> = keys_vec
                .par_iter()
                .map(|&key| {
                    let region = masks
                        .get(&key)
                        .map(|r| r.normalized(scratch))
                        .transpose()?
                        .unwrap_or_default();
                    Ok((key, region))
                })
                .collect();
            for (key, region) in normalized? {
                let region = self.retain(region)?;
                self.normalized_masks.insert(key, region);
            }
        }
        for (name, key) in gds_names {
            if let Some(region) = self.normalized_masks.get(&key).cloned() {
                self.cache.insert(name.into(), region);
            }
        }
        // Levels 1..=max_depth: compute derived layers at each level in parallel.
        for level in 1..=max_depth {
            let pending: Vec<&'a str> = depths
                .iter()
                .filter_map(|(&name, &d)| {
                    (d == level && !self.cache.contains_key(name)).then_some(name)
                })
                .collect();
            if pending.is_empty() {
                continue;
            }
            let scratch = self.limits.after_reserving(self.retained)?;
            let computed: Vec<(String, Region)> = {
                let this: &Self = self;
                let eval_one = |name: &str| -> Result<(String, Region)> {
                    let def = this
                        .deck
                        .layers
                        .get(name)
                        .ok_or_else(|| Error::new("deck.layer", format!("no layer {name}")))?;
                    let region = match def {
                        Layer::Gds { .. } => this.cached(name)?.as_ref().clone(),
                        Layer::Size {
                            layer,
                            dx_nm,
                            dy_nm,
                        } => {
                            let input = this.cached(layer)?;
                            input.size(this.units.dbu(*dx_nm)?, this.units.dbu(*dy_nm)?, scratch)?
                        }
                        Layer::Interacting { a, b } => {
                            let (a, b) = (this.cached(a)?, this.cached(b)?);
                            a.interacting(&b, scratch)?
                        }
                        Layer::Or { a, b }
                        | Layer::And { a, b }
                        | Layer::Not { a, b }
                        | Layer::Xor { a, b } => {
                            let op = match def {
                                Layer::Or { .. } => Boolean::Or,
                                Layer::And { .. } => Boolean::And,
                                Layer::Not { .. } => Boolean::Not,
                                _ => Boolean::Xor,
                            };
                            let (a, b) = (this.cached(a)?, this.cached(b)?);
                            a.boolean(&b, op, scratch)?
                        }
                    };
                    Ok((name.to_owned(), region))
                };
                if pending.len() > 1 {
                    pending
                        .par_iter()
                        .map(|&name| eval_one(name))
                        .collect::<Result<_>>()?
                } else {
                    vec![eval_one(pending[0])?]
                }
            };
            for (name, region) in computed {
                let region = self.retain(region)?;
                self.cache.insert(name, region);
            }
        }
        Ok(())
    }

    pub fn get(&mut self, name: &str) -> Result<Arc<Region>> {
        if let Some(v) = self.cache.get(name) {
            return Ok(v.clone());
        }
        let def = self
            .deck
            .layers
            .get(name)
            .ok_or_else(|| Error::new("deck.layer", format!("no layer {name}")))?;
        let value = match def {
            Layer::Gds {
                gds_layer,
                gds_datatype,
            } => {
                let key = LayerKey::new(*gds_layer, *gds_datatype);
                if let Some(region) = self.normalized_masks.get(&key) {
                    return Ok(region.clone());
                }
                let scratch = self.limits.after_reserving(self.retained)?;
                let region = self
                    .masks
                    .get(&key)
                    .map(|r| r.normalized(scratch))
                    .transpose()?
                    .unwrap_or_default();
                let region = self.retain(region)?;
                self.normalized_masks.insert(key, region.clone());
                region
            }
            Layer::Size {
                layer,
                dx_nm,
                dy_nm,
            } => {
                let input = self.get(layer)?;
                let result = input.size(
                    self.units.dbu(*dx_nm)?,
                    self.units.dbu(*dy_nm)?,
                    self.limits.after_reserving(self.retained)?,
                )?;
                self.retain(result)?
            }
            Layer::Interacting { a, b } => {
                let (a, b) = (self.get(a)?, self.get(b)?);
                let result = a.interacting(&b, self.limits.after_reserving(self.retained)?)?;
                self.retain(result)?
            }
            Layer::Or { a, b }
            | Layer::And { a, b }
            | Layer::Not { a, b }
            | Layer::Xor { a, b } => {
                let op = match def {
                    Layer::Or { .. } => Boolean::Or,
                    Layer::And { .. } => Boolean::And,
                    Layer::Not { .. } => Boolean::Not,
                    _ => Boolean::Xor,
                };
                let (a, b) = (self.get(a)?, self.get(b)?);
                let result = a.boolean(&b, op, self.limits.after_reserving(self.retained)?)?;
                self.retain(result)?
            }
        };
        self.cache.insert(name.into(), value.clone());
        Ok(value)
    }

    fn retain(&mut self, value: Region) -> Result<Arc<Region>> {
        self.retained = self.retained.saturating_add(
            value
                .shapes()
                .iter()
                .map(|s| 96usize.saturating_add(s.vertex_count().saturating_mul(16)))
                .sum::<usize>(),
        );
        self.limits.memory(self.retained)?;
        Ok(Arc::new(value))
    }
}

fn measure_depth<'d>(
    deck: &'d Deck,
    name: &str,
    depths: &mut BTreeMap<&'d str, usize>,
    visiting: &mut BTreeSet<String>,
) -> Result<usize> {
    if let Some(&d) = depths.get(name) {
        return Ok(d);
    }
    if !visiting.insert(name.to_owned()) {
        return Err(Error::new(
            "deck.layer",
            format!("cyclic layer dependency involving {name}"),
        ));
    }
    let (canonical, def) = deck
        .layers
        .get_key_value(name)
        .ok_or_else(|| Error::new("deck.layer", format!("no layer {name}")))?;
    let d = match def {
        Layer::Gds { .. } => 0,
        Layer::Size { layer, .. } => measure_depth(deck, layer, depths, visiting)? + 1,
        Layer::Interacting { a, b }
        | Layer::Or { a, b }
        | Layer::And { a, b }
        | Layer::Not { a, b }
        | Layer::Xor { a, b } => {
            let da = measure_depth(deck, a, depths, visiting)?;
            let db = measure_depth(deck, b, depths, visiting)?;
            da.max(db) + 1
        }
    };
    visiting.remove(name);
    depths.insert(canonical.as_str(), d);
    Ok(d)
}
