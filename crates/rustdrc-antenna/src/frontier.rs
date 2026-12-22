use super::{Charge, Quantities};
use rayon::prelude::*;
use rustdrc_geom::{BBox, Error, PolygonIndex, Region, ResourceLimits, Result};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const CHUNK: usize = 16384;

/// Parent links only move to smaller indices. Concurrent path splitting and
/// root CAS cannot introduce cycles. No contact-pair graph is materialized.
pub(super) struct Labels(Vec<AtomicU32>);
impl Labels {
    pub fn new(count: usize) -> Result<Self> {
        if count >= u32::MAX as usize {
            return Err(Error::limit("limit.antenna_nodes", count, u32::MAX - 1));
        }
        Ok(Self(
            (0..count as u32)
                .into_par_iter()
                .map(AtomicU32::new)
                .collect(),
        ))
    }

    #[inline]
    pub fn root(&self, mut i: u32) -> u32 {
        loop {
            let at = &self.0[i as usize];
            let j = at.load(Relaxed);
            if j == i {
                return i;
            }
            let k = self.0[j as usize].load(Relaxed);
            if j == k {
                return j;
            }
            let _ = at.compare_exchange(j, k, Relaxed, Relaxed);
            i = k;
        }
    }

    #[inline]
    pub(super) fn join(&self, a: u32, b: u32) {
        let (lo, hi) = (a.min(b), a.max(b));
        let high = &self.0[hi as usize];
        let mut a = self.0[lo as usize].load(Relaxed);
        let mut b = high.load(Relaxed);
        if a == b {
            return;
        }
        // A newly activated cut usually still points to itself. Attach
        // directly to a smaller ancestor, without writing the shared net.
        if b == hi {
            match high.compare_exchange(hi, a, Relaxed, Relaxed) {
                Ok(_) => return,
                Err(parent) => b = parent,
            }
        }
        loop {
            a = self.root(a);
            b = self.root(b);
            if a == b {
                return;
            }
            let (lo, hi) = (a.min(b), a.max(b));
            if self.0[hi as usize]
                .compare_exchange(hi, lo, Relaxed, Relaxed)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Canonical union shells have disjoint interiors and no shared edge
    /// segment. Two remaining rectangles can only meet at opposite corners.
    /// Sweep runs of equal right X against the sorted left edges at that X.
    /// Within a column the Y intervals are disjoint, hence both ends increase.
    fn rect_sweep(&self, layer: &Live, limits: ResourceLimits) -> Result<()> {
        let region = &layer.region;
        limits.memory_for(region.len(), size_of::<u32>())?;
        let mut ids: Vec<_> = (0..region.len() as u32).collect();
        // Sparse non-rectangular exceptions need their own closed contact
        // tests, but must not force a full tree on a multi-million cut array.
        if !region.all_rectangles() {
            let scratch = limits.after_reserving(ids.capacity() * 4)?;
            let extra = region.polygons();
            scratch.memory_for(extra.len(), 128)?;
            scratch
                .after_reserving(extra.len() * 128)?
                .memory(region.index_reserve(false, true))?;
            let mut polys = Vec::with_capacity(extra.len());
            ids.retain(|&i| {
                if region.rect(i as usize).is_some() {
                    true
                } else {
                    polys.push(i as usize);
                    false
                }
            });
            let index = rustdrc_geom::SpatialIndex::new(polys.iter().map(|&i| region.bounds(i)));
            PolygonIndex::prepare(region);
            let edges = PolygonIndex::new(region);
            layer.nodes.par_iter().enumerate().try_for_each(|(i, &u)| {
                index.visit(region.bounds(i), |j| {
                    let k = polys[j];
                    if k != i && edges.touches(i, &edges, k, true) {
                        self.join(u, layer.nodes[k]);
                    }
                    Ok(())
                })
            })?;
        }
        let bounds = |i: u32| region.bounds(i as usize);
        ids.par_sort_unstable_by_key(|&i| bounds(i).min);
        ids.par_chunks(CHUNK).for_each(|chunk| {
            for run in chunk.chunk_by(|&i, &j| {
                let (a, b) = (bounds(i), bounds(j));
                a.min.x == b.min.x && a.max.x == b.max.x
            }) {
                let first = bounds(run[0]);
                let x = first.max.x;
                let mut start = ids.partition_point(|&i| {
                    let b = bounds(i);
                    b.min.x < x || (b.min.x == x && b.max.y < first.min.y)
                });
                if start == ids.len() || bounds(ids[start]).min.x != x {
                    continue;
                }
                for &i in run {
                    let b = bounds(i);
                    while start < ids.len() {
                        let other = bounds(ids[start]);
                        if other.min.x != x || other.max.y >= b.min.y {
                            break;
                        }
                        start += 1;
                    }
                    for &j in &ids[start..] {
                        let other = bounds(j);
                        if other.min.x != x || other.min.y > b.max.y {
                            break;
                        }
                        self.join(layer.nodes[i as usize], layer.nodes[j as usize]);
                    }
                }
            }
        });
        Ok(())
    }

    pub fn connect(&self, a: &Live, b: &Live, same: bool, limits: ResourceLimits) -> Result<()> {
        if a.region.is_empty() || b.region.is_empty() {
            return Ok(());
        }
        if same && a.region.polygons().len() <= a.region.len() / 1024 && a.region.is_normalized() {
            return self.rect_sweep(a, limits);
        }
        let (q, t) = if a.nodes.len() < b.nodes.len() {
            (b, a)
        } else {
            (a, b)
        };
        if same && q.region.is_normalized() && super::contacts::corners(self, q, limits).is_some() {
            return Ok(());
        }
        if !same && super::contacts::connect(self, q, t, limits).is_some() {
            return Ok(());
        }
        let (query, target) = (&q.nodes, &t.nodes);
        let (q, t) = (&q.region, &t.region);
        limits.memory(
            t.index_reserve(true, true)
                + if same {
                    0
                } else {
                    q.index_reserve(false, true)
                },
        )?;
        t.prepare_index();
        PolygonIndex::prepare(t);
        if !same {
            PolygonIndex::prepare(q);
        }
        let index = t.index();
        let ti = PolygonIndex::new(t);
        let qi = PolygonIndex::new(q);
        query.par_iter().enumerate().try_for_each(|(i, &u)| {
            let rect = q.rect(i).is_some();
            let b = q.bounds(i);
            // Give the exact predicate to the smaller query. A single
            // chip-wide shell must not serially test millions of contacts.
            index.visit(b, |j| {
                if (!same || (b.area(), i) < (t.bounds(j).area(), j))
                    && ((rect && t.rect(j).is_some()) || qi.touches(i, &ti, j, same))
                {
                    self.join(u, target[j]);
                }
                Ok(())
            })
        })
    }

    /// Mark live roots, then prefix-sum block counts in root order. Neither
    /// stealing nor the order of CAS successes determines the compact ids.
    pub fn compact(
        &self,
        live: &mut BTreeMap<&str, Live>,
        gates: &mut BTreeMap<&str, Gates>,
        charges: &mut Charges,
    ) -> usize {
        let mut mapping: Vec<_> = (0..self.0.len())
            .into_par_iter()
            .map(|_| AtomicU32::new(0))
            .collect();
        for nodes in live
            .values_mut()
            .map(|l| &mut l.nodes)
            .chain(gates.values_mut().map(|g| &mut g.nodes))
        {
            nodes.par_iter_mut().for_each(|id| {
                *id = self.root(*id);
                let slot = &mapping[*id as usize];
                if slot.load(Relaxed) == 0 {
                    slot.store(1, Relaxed);
                }
            });
        }
        let mut offsets: Vec<u32> = mapping
            .par_chunks(CHUNK)
            .map(|c| c.iter().map(|s| s.load(Relaxed)).sum())
            .collect();
        let mut count = 0;
        for offset in &mut offsets {
            let start = count;
            count += *offset;
            *offset = start;
        }
        mapping
            .par_chunks_mut(CHUNK)
            .zip(offsets)
            .for_each(|(chunk, mut id)| {
                for slot in chunk {
                    let v = slot.get_mut();
                    if *v == 0 {
                        *v = u32::MAX;
                    } else {
                        *v = id;
                        id += 1;
                    }
                }
            });
        let remap = |id: &mut u32| *id = mapping[*id as usize].load(Relaxed);
        for nodes in live
            .values_mut()
            .map(|l| &mut l.nodes)
            .chain(gates.values_mut().map(|g| &mut g.nodes))
        {
            nodes.par_iter_mut().for_each(remap);
        }
        charges.par_iter_mut().for_each(|(id, _)| remap(id));
        charges.retain(|(id, _)| *id != u32::MAX);
        count as usize
    }
}

pub(super) struct Live {
    pub region: Region,
    pub nodes: Vec<u32>,
}
pub(super) struct Gates {
    pub markers: Vec<(BBox, i128)>,
    pub nodes: Vec<u32>,
}

pub(super) type Charges = Vec<(u32, Charge)>;

/// Merge integer quantities per root. Sorting permits disjoint parallel
/// folds, even when millions of independent diode islands are still live.
pub(super) fn fold(charges: &mut Charges, labels: &Labels) {
    charges
        .par_iter_mut()
        .for_each(|(id, _)| *id = labels.root(*id));
    if charges.par_windows(2).all(|p| p[0].0 < p[1].0) {
        return;
    }
    charges.par_sort_unstable_by_key(|p| p.0);
    charges
        .par_chunk_by_mut(|a, b| a.0 == b.0)
        .for_each(|group| {
            let ((_, total), others) = group.split_first_mut().expect("nonempty group");
            for (_, c) in others {
                total.diode_area += c.diode_area;
                let Quantities(hist) = std::mem::take(&mut c.by_kind);
                for (kind, q) in hist {
                    total.by_kind.add(kind, q);
                }
            }
        });
    charges.dedup_by_key(|p| p.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrc_geom::Shape;

    #[test]
    fn rectangle_sweep_matches_closed_box_pairs_across_chunk_boundaries() {
        let limits = ResourceLimits::default();
        let mut shapes = Vec::new();
        // One column spans multiple chunks. The two diagonal neighbors at
        // each end meet at corners, including beyond the compact i32 range.
        for i in 0..(CHUNK as i64 + 3) {
            let y = i * 10;
            shapes.push(Shape::rectangle(BBox::new(-3, y, 0, y + 3)).unwrap());
        }
        let y = CHUNK as i64 * 10;
        for b in [
            BBox::new(0, -3, 5, 0),
            BBox::new(0, y + 3, 8, y + 10),
            BBox::new(0, y + 14, 4, y + 16),
            BBox::new(1 << 33, 0, (1 << 33) + 3, 2),
        ] {
            shapes.push(Shape::rectangle(b).unwrap());
        }
        let region = Region::new(shapes).normalized(limits).unwrap();
        assert!(region.all_rectangles());
        let layer = Live {
            nodes: (0..region.len() as u32).collect(),
            region,
        };
        let labels = Labels::new(layer.nodes.len()).unwrap();
        labels.connect(&layer, &layer, true, limits).unwrap();
        assert_eq!(layer.region.index_bytes(), 0);
        let reference = Labels::new(layer.nodes.len()).unwrap();
        let mut pairs = 0;
        for i in 0..layer.nodes.len() {
            layer
                .region
                .index()
                .visit(layer.region.bounds(i), |j| {
                    if j < i {
                        reference.join(i as u32, j as u32);
                        pairs += 1;
                    }
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(pairs, 3);
        for id in layer.nodes {
            assert_eq!(labels.root(id), reference.root(id));
        }
    }

    #[test]
    fn parallel_folds_and_compaction_preserve_charge_on_shared_nets() {
        let n = 2 * CHUNK + 1;
        let labels = Labels::new(n).unwrap();
        (0..n as u32)
            .into_par_iter()
            .for_each(|i| labels.join(i, i % 3));
        let mut charges: Charges = (0..n as u32)
            .map(|id| {
                (
                    id,
                    Charge {
                        diode_area: 2,
                        ..Default::default()
                    },
                )
            })
            .collect();
        fold(&mut charges, &labels);
        assert_eq!(charges.len(), 3);
        assert_eq!(
            charges.iter().map(|(_, c)| c.diode_area).sum::<i128>(),
            2 * n as i128
        );
        let mut live = BTreeMap::from([(
            "metal",
            Live {
                region: Region::default(),
                nodes: vec![5, 3, 8],
            },
        )]);
        assert_eq!(
            labels.compact(&mut live, &mut BTreeMap::new(), &mut charges),
            2
        );
        assert_eq!(live["metal"].nodes, [1, 0, 1]);
        assert_eq!(charges.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 1]);
    }
}
