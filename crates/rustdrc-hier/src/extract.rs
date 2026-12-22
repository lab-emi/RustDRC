//! Prune in master coordinates. D4 inverses are transposes, so neither the
//! pruning box nor a repetition interval requires rounding a transform.
use crate::{
    Layout, MaskRegions,
    layout::{Placement, Transform},
};
use rustdrc_geom::{BBox, Point, RegionBuilder, ResourceLimits, Result, Shape};
use rustlayout_core::LayerKey;
use rustlayout_gds::CellId;
use std::collections::{BTreeMap, BTreeSet};

impl Transform {
    pub(crate) fn inverse_bbox(self, b: BBox) -> BBox {
        let [a, bx, c, d] = self.matrix;
        let map = |p: Point| {
            let x = p.x - self.offset.x;
            let y = p.y - self.offset.y;
            Point::new(a * x + c * y, bx * x + d * y)
        };
        BBox::from_points(map(b.min), map(b.max))
    }
}

// Solve lo <= pitch * index <= hi including negative, zero and coincident pitches.
fn constrain(range: &mut [i128; 2], pitch: i128, lo: i128, hi: i128) {
    if pitch == 0 {
        if lo > 0 || hi < 0 {
            *range = [1, 0];
        }
        return;
    }
    let (a, b) = if pitch > 0 { (lo, hi) } else { (-hi, -lo) };
    range[0] = range[0].max(-(-a).div_euclid(pitch.abs()));
    range[1] = range[1].min(b.div_euclid(pitch.abs()));
}

impl Placement {
    pub(crate) fn within(
        self,
        child_bbox: BBox,
        window: BBox,
        mut emit: impl FnMut(Transform) -> Result<()>,
    ) -> Result<()> {
        let base = self.pose.bbox(child_bbox)?;
        if self.rows == 1 && self.cols == 1 {
            if base.touches(window) {
                emit(self.pose)?;
            }
            return Ok(());
        }
        let constraints = [
            (
                self.col.x,
                self.row.x,
                window.min.x - base.max.x,
                window.max.x - base.min.x,
            ),
            (
                self.col.y,
                self.row.y,
                window.min.y - base.max.y,
                window.max.y - base.min.y,
            ),
        ]
        .map(|(x, y, l, h)| (i128::from(x), i128::from(y), i128::from(l), i128::from(h)));
        let last = i128::from(self.cols) - 1;
        let mut rows = [0, i128::from(self.rows) - 1];
        for (c, r, l, h) in constraints {
            constrain(&mut rows, r, l - (c * last).max(0), h - (c * last).min(0));
        }
        // Eliminate the column for oblique lattices as well. A skew array
        // does not in general have a rectangular set of intersecting indices.
        let [(a, b, x0, x1), (c, d, y0, y1)] = constraints;
        let x = [c * x0, c * x1];
        let y = [a * y0, a * y1];
        constrain(
            &mut rows,
            a * d - b * c,
            y[0].min(y[1]) - x[0].max(x[1]),
            y[0].max(y[1]) - x[0].min(x[1]),
        );
        for r in rows[0]..=rows[1] {
            let mut cols = [0, last];
            for (p, q, l, h) in constraints {
                constrain(&mut cols, p, l - r * q, h - r * q);
            }
            for c in cols[0]..=cols[1] {
                emit(self.at(c as u16, r as u16)?)?;
            }
        }
        Ok(())
    }
}

impl Layout {
    pub fn resident_bytes(&self) -> usize {
        self.masters
            .values()
            .map(|m| {
                size_of_val(m)
                    + m.children.capacity() * size_of::<Placement>()
                    + m.layers.values().map(|r| r.bytes() + 128).sum::<usize>()
                    + m.child_index.as_ref().map_or(0, |i| i.bytes())
            })
            .sum()
    }

    pub(crate) fn extract(
        &self,
        keys: &BTreeSet<LayerKey>,
        window: Option<BBox>,
        limits: ResourceLimits,
    ) -> Result<MaskRegions> {
        let _timer = self.profile.stage("flatten_ms");
        let mut regions = BTreeMap::<LayerKey, RegionBuilder>::new();
        let mut bytes = 0usize;
        let mut count = 0usize;
        self.walk(
            self.top,
            Transform::IDENTITY,
            keys,
            window,
            &mut |key, shape| {
                let slot = regions.entry(key).or_default();
                let before = slot.bytes();
                let mut add = |s| {
                    slot.push(s);
                    count += 1;
                };
                if let Some(w) = window
                    && !w.contains(shape.bbox())
                {
                    if let Some(b) = shape.as_rect() {
                        if let Some(b) = b.intersection(w).filter(|b| b.area() > 0) {
                            add(Shape::rectangle(b)?);
                        }
                    } else if shape.octilinear() {
                        for s in shape.clipped(w, limits)? {
                            add(s);
                        }
                    } else {
                        add(shape);
                    }
                } else {
                    add(shape);
                }
                bytes = bytes.saturating_add(slot.bytes() - before);
                limits.shapes(count)?;
                limits.memory(bytes)
            },
        )?;
        Ok(regions.into_iter().map(|(k, r)| (k, r.finish())).collect())
    }

    pub(crate) fn walk(
        &self,
        cell: CellId,
        pose: Transform,
        keys: &BTreeSet<LayerKey>,
        window: Option<BBox>,
        visit: &mut impl FnMut(LayerKey, Shape) -> Result<()>,
    ) -> Result<()> {
        let master = &self.masters[&cell];
        let local = window.map(|w| pose.inverse_bbox(w));
        for (&key, region) in &master.layers {
            if !keys.contains(&key) {
                continue;
            }
            let mut emit = |i| {
                let shape = region.shape(i);
                visit(key, shape.map(|p| pose.point(p))?)
            };
            if let Some(w) = local
                && region.len() >= 256
            {
                region.index().visit(w, emit)?;
            } else {
                for i in 0..region.len() {
                    if local.is_none_or(|w| region.bounds(i).touches(w)) {
                        emit(i)?;
                    }
                }
            }
        }
        let mut descend = |i: usize| {
            let child = master.children[i];
            let Some(bbox) = self.masters[&child.cell].bbox else {
                return Ok(());
            };
            let next = |p| self.walk(child.cell, pose.compose(p)?, keys, window, visit);
            if let Some(w) = local {
                child.within(bbox, w, next)
            } else {
                child.for_each(next)
            }
        };
        if let (Some(w), Some(index)) = (local, &master.child_index) {
            index.visit(w, descend)?;
        } else {
            for i in 0..master.children.len() {
                descend(i)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pruned_repetitions_match_exhaustive_enumeration() {
        let child = BBox::new(-8, -9, 17, 21);
        for (c, r) in [
            ((0, 21), (-29, 0)),
            ((-10, -2), (7, 31)),
            ((1, 2), (-2, -4)),
            ((0, 0), (0, 0)),
        ] {
            let array = Placement {
                cell: CellId(0),
                pose: Transform {
                    matrix: [0, 1, -1, 0],
                    offset: Point::new(-73, 88),
                },
                cols: 16,
                rows: 24,
                col: Point::new(c.0, c.1),
                row: Point::new(r.0, r.1),
            };
            for x in (-300..300).step_by(17) {
                let w = BBox::new(x, -36, x + 80, 95);
                let mut expected = Vec::new();
                array
                    .for_each(|p| {
                        if p.bbox(child)?.touches(w) {
                            expected.push(p.offset);
                        }
                        Ok(())
                    })
                    .unwrap();
                let mut got = Vec::new();
                array
                    .within(child, w, |p| {
                        got.push(p.offset);
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(got, expected);
            }
        }
    }
}
