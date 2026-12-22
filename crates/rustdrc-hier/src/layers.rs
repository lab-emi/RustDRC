use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rayon::prelude::*;
use rustdrc_geom::{Boolean, Error, Region, ResourceLimits, Result};
use rustdrc_rules::{Deck, Layer};
use rustlayout_core::LayerKey;

use crate::{MaskRegions, Units};

/// Normalizes each input mask and evaluates each derivation once per work unit.
pub struct Layers<'a> {
    pub profile: crate::Profile,
    pub(crate) deck: &'a Deck,
    masks: &'a MaskRegions,
    units: Units,
    limits: ResourceLimits,
    cache: BTreeMap<String, Arc<Region>>,
    normalized_masks: BTreeMap<LayerKey, Arc<Region>>,
    retained: usize,
    pub(crate) measure_window: Option<rustdrc_geom::BBox>,
    pub(crate) tile_ends: BTreeMap<String, Vec<usize>>,
}

impl<'a> Layers<'a> {
    pub fn new(
        deck: &'a Deck,
        masks: &'a MaskRegions,
        units: Units,
        limits: ResourceLimits,
    ) -> Self {
        Self {
            profile: crate::Profile::default(),
            deck,
            masks,
            units,
            limits,
            cache: BTreeMap::new(),
            normalized_masks: BTreeMap::new(),
            retained: 0,
            measure_window: None,
            tile_ends: BTreeMap::new(),
        }
    }

    pub fn with_profile(mut self, profile: &crate::Profile) -> Self {
        self.profile = profile.clone();
        self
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
        self.precompute(targets, false)
    }

    /// The caller will only read the requested outputs, so temporary inputs
    /// can be freed after the last dependent level completes.
    pub fn precompute_outputs(&mut self, targets: &[&str]) -> Result<()> {
        self.precompute(targets, true)
    }

    fn precompute(&mut self, targets: &[&str], release: bool) -> Result<()> {
        let profile = self.profile.clone();
        let deck = self.deck;
        let mut depths: BTreeMap<&'a str, usize> = BTreeMap::new();
        let mut visiting: BTreeSet<String> = BTreeSet::new();
        for &name in targets {
            measure_depth(deck, name, &mut depths, &mut visiting)?;
        }
        let mut last_use = BTreeMap::new();
        if release {
            for (&name, &level) in &depths {
                for src in deck.layers[name].sources() {
                    let last = last_use.entry(src).or_insert(0);
                    *last = level.max(*last);
                }
            }
            for target in targets {
                last_use.remove(target);
            }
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
            let _normalize = profile.stage("layer_normalize_ms");
            let scratch = self.limits.after_reserving(self.retained_bytes())?;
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
            let scratch = self.limits.after_reserving(self.retained_bytes())?;
            let _derive = profile.stage("layer_derive_ms");
            let computed: Vec<(String, Region)> = {
                let this: &Self = self;
                let eval_one = |name: &str| -> Result<(String, Region)> {
                    let start = this.profile.start();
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
                        Layer::Squares {
                            layer,
                            size_nm,
                            invert,
                        } => squares(this.cached(layer)?.as_ref(), *size_nm, *invert, this.units)?,
                        Layer::Overlapping { a, b } => overlapping(
                            this.cached(a)?.as_ref(),
                            this.cached(b)?.as_ref(),
                            scratch,
                        )?,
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
                    this.profile.layer(name, start, region.len());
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
            for (&name, &last) in &last_use {
                if last == level
                    && let Some(value) = self.cache.remove(name)
                {
                    if let Layer::Gds {
                        gds_layer,
                        gds_datatype,
                    } = deck.layers[name]
                    {
                        self.normalized_masks
                            .remove(&LayerKey::new(gds_layer, gds_datatype));
                    }
                    if Arc::strong_count(&value) == 1 {
                        self.retained = self.retained.saturating_sub(region_bytes(&value));
                    }
                }
            }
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
        let start = self.profile.start();
        let value = match def {
            Layer::Gds {
                gds_layer,
                gds_datatype,
            } => {
                let key = LayerKey::new(*gds_layer, *gds_datatype);
                if let Some(region) = self.normalized_masks.get(&key) {
                    return Ok(region.clone());
                }
                let scratch = self.limits.after_reserving(self.retained_bytes())?;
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
                    self.limits.after_reserving(self.retained_bytes())?,
                )?;
                self.retain(result)?
            }
            Layer::Squares {
                layer,
                size_nm,
                invert,
            } => {
                let r = squares(self.get(layer)?.as_ref(), *size_nm, *invert, self.units)?;
                self.retain(r)?
            }
            Layer::Overlapping { a, b } => {
                let (a, b) = (self.get(a)?, self.get(b)?);
                let r = overlapping(&a, &b, self.limits.after_reserving(self.retained_bytes())?)?;
                self.retain(r)?
            }
            Layer::Interacting { a, b } => {
                let (a, b) = (self.get(a)?, self.get(b)?);
                let result =
                    a.interacting(&b, self.limits.after_reserving(self.retained_bytes())?)?;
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
                let result =
                    a.boolean(&b, op, self.limits.after_reserving(self.retained_bytes())?)?;
                self.retain(result)?
            }
        };
        if !matches!(def, Layer::Gds { .. }) {
            self.profile.layer(name, start, value.len());
        }
        self.cache.insert(name.into(), value.clone());
        Ok(value)
    }

    /// Compute one stage in an independent cache, preserving caller-owned layers.
    pub fn stage(&self, name: &str, limits: ResourceLimits) -> Result<Region> {
        if let Ok(value) = self.cached(name) {
            return Ok(value.as_ref().clone());
        }
        let mut layer =
            Self::new(self.deck, self.masks, self.units, limits).with_profile(&self.profile);
        Ok(layer.get(name)?.as_ref().clone())
    }

    pub(crate) fn set(&mut self, name: &str, region: Region) -> Result<()> {
        let r = self.retain(region)?;
        self.cache.insert(name.to_owned(), r);
        Ok(())
    }

    pub(crate) fn release_indices(&mut self, name: &str) {
        if let Some(region) = self.cache.get_mut(name) {
            Arc::make_mut(region).release_indices();
        }
    }

    pub(crate) fn ends(&self, name: &str) -> &[usize] {
        self.tile_ends
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    // Lazy indices can appear after retention. Charge the current sizes,
    // keeping the geometry balance independent of index construction.
    pub(crate) fn retained_bytes(&self) -> usize {
        self.cache
            .values()
            .fold(self.retained, |n, r| n.saturating_add(r.index_bytes()))
    }

    fn retain(&mut self, value: Region) -> Result<Arc<Region>> {
        self.retained = self.retained.saturating_add(region_bytes(&value));
        self.limits
            .memory(self.retained_bytes().saturating_add(value.index_bytes()))?;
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
        Layer::Size { layer, .. } | Layer::Squares { layer, .. } => {
            measure_depth(deck, layer, depths, visiting)? + 1
        }
        Layer::Overlapping { a, b }
        | Layer::Interacting { a, b }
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

fn region_bytes(value: &Region) -> usize {
    value.bytes().saturating_sub(value.index_bytes())
}

// not_outside retains whole pads. Edge or corner contact alone has no area.
fn overlapping(a: &Region, b: &Region, limits: ResourceLimits) -> Result<Region> {
    if a.is_empty() || b.is_empty() {
        return Ok(Region::default());
    }
    limits.memory_for(a.len() + b.len(), 128)?;
    let mut keep = vec![false; a.len()];
    let index = b.index();
    for (i, k) in keep.iter_mut().enumerate() {
        let bbox = a.bounds(i);
        index.visit(bbox, |j| {
            if !*k && bbox.intersection(b.bounds(j)).is_some_and(|r| r.area() > 0) {
                *k = (a.rect(i).is_some() && b.rect(j).is_some())
                    || !Region::new(vec![a.shape(i)])
                        .boolean(&Region::new(vec![b.shape(j)]), Boolean::And, limits)?
                        .is_empty();
            }
            Ok(())
        })?;
    }
    Ok(a.select(|i| keep[i]))
}

fn squares(region: &Region, size: Option<i64>, invert: bool, units: Units) -> Result<Region> {
    let size = size.map(|n| units.dbu(n)).transpose()?;
    let keep = |i| {
        region
            .rect(i)
            .is_some_and(|b| b.width() == b.height() && size.is_none_or(|n| b.width() == n))
            != invert
    };
    if (0..region.len()).all(keep) {
        return Ok(region.clone());
    }
    Ok(region.select(keep))
}
