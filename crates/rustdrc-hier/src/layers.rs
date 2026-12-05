use std::collections::BTreeMap;
use std::sync::Arc;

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
