//! Closed contact queries against orthogonal conductors. The original shells,
//! areas and process node IDs stay intact. Only the search index uses strips.
use super::frontier::{Labels, Live};
use rayon::prelude::*;
use rustdrc_geom::{BBox, IndexedShape, Point, ResourceLimits, Shape, SpatialIndex};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Default)]
struct Strip {
    bounds: [i32; 4],
    id: u32,
}

impl Strip {
    fn new(b: BBox, id: u32) -> Option<Self> {
        Some(Self {
            bounds: [
                b.min.x.try_into().ok()?,
                b.min.y.try_into().ok()?,
                b.max.x.try_into().ok()?,
                b.max.y.try_into().ok()?,
            ],
            id,
        })
    }

    fn bbox(self) -> BBox {
        let [x, y, r, t] = self.bounds.map(i64::from);
        BBox::new(x, y, r, t)
    }
}

// Sweep a single canonical polygon including its holes. Downward edges
// open material. Upward edges close exactly the subinterval they cover,
// possibly leaving two remainders with the original opening coordinate.
// No scan across all live Y intervals and no rounding at slab boundaries.
fn split(shape: &Shape, id: u32, output: &mut Vec<Strip>) -> Option<()> {
    let mut events = Vec::with_capacity(shape.vertex_count() / 2);
    shape.visit_rings(|r| {
        for (a, b) in r.iter().zip(r.iter().cycle().skip(1)) {
            if a.x == b.x && a.y != b.y {
                events.push((a.x, a.y > b.y, a.y.min(b.y), a.y.max(b.y)));
            }
        }
    });
    events.sort_unstable(); // Close before opening at coincident X.
    let mut open = BTreeMap::new();
    for (x, enter, mut lo, hi) in events {
        if enter {
            if open.insert(lo, (hi, x)).is_some() {
                return None;
            }
            continue;
        }
        while lo < hi {
            let (&start, &(end, left)) = open.range(..=lo).next_back()?;
            if end <= lo {
                return None;
            }
            open.remove(&start);
            let stop = end.min(hi);
            output.push(Strip::new(BBox::new(left, lo, x, stop), id)?);
            if start < lo {
                open.insert(start, (lo, left));
            }
            if stop < end {
                open.insert(stop, (end, left));
            }
            lo = stop;
        }
    }
    open.is_empty().then_some(())
}

struct Grid {
    origin: Point,
    shift: u32,
    nx: usize,
    ny: usize,
}

impl Grid {
    fn new(b: BBox, n: usize) -> Self {
        let mut shift = 0;
        loop {
            let nx = 1 + (b.width() >> shift) as usize;
            let ny = 1 + (b.height() >> shift) as usize;
            if nx.saturating_mul(ny) <= n.max(1) {
                return Self {
                    origin: b.min,
                    shift,
                    nx,
                    ny,
                };
            }
            shift += 1;
        }
    }

    #[inline]
    fn bins(&self, b: BBox, mut visit: impl FnMut(usize)) {
        let x =
            |p: Point| ((p.x - self.origin.x) >> self.shift).clamp(0, self.nx as i64 - 1) as usize;
        let y =
            |p: Point| ((p.y - self.origin.y) >> self.shift).clamp(0, self.ny as i64 - 1) as usize;
        for row in y(b.min)..=y(b.max) {
            for col in x(b.min)..=x(b.max) {
                visit(row * self.nx + col);
            }
        }
    }
}

// A fixed-size contiguous posting list per bin. A cut touching several
// bins may produce redundant joins, which are idempotent. Non-Manhattan
// conductors keep the exact polygon predicate. Wide coordinates, extreme
// aspect ratios and insufficient scratch fall back to the general BVH.
pub(super) fn connect(labels: &Labels, q: &Live, t: &Live, limits: ResourceLimits) -> Option<()> {
    let n = t.nodes.len();
    if q.nodes.len() < 32768
        || !t.region.is_normalized()
        || q.region.polygons().len() > q.region.len() / 1024
        || n < 128
    {
        return None;
    }
    let vertices: usize = t.region.polygons().iter().map(Shape::vertex_count).sum();
    let bound = n.saturating_add(vertices);
    let largest = q
        .region
        .polygons()
        .iter()
        .map(Shape::vertex_count)
        .max()
        .unwrap_or_default();
    let limits = limits
        .after_reserving(
            largest
                .saturating_mul(128)
                .saturating_mul(rayon::current_num_threads()),
        )
        .ok()?;
    if limits.memory_for(bound, 192).is_err() {
        return None;
    }
    let pieces: Vec<_> = (0..n.div_ceil(4096))
        .into_par_iter()
        .map(|k| {
            let mut strips = Vec::with_capacity(4096.min(n - k * 4096));
            let mut other = Vec::new();
            for i in k * 4096..n.min((k + 1) * 4096) {
                if let Some(b) = t.region.rect(i) {
                    strips.push(Strip::new(b, t.nodes[i])?);
                } else {
                    let s = &t.region.polygons()[t.region.polygon_index(i)?];
                    if s.manhattan() {
                        split(s, t.nodes[i], &mut strips)?;
                    } else {
                        other.push((s, t.nodes[i]));
                    }
                }
            }
            Some((strips, other))
        })
        .collect::<Option<_>>()?;
    let count: usize = pieces.iter().map(|p| p.0.len()).sum();
    let angular: usize = pieces.iter().map(|p| p.1.len()).sum();
    if angular > n / 8 {
        return None;
    }
    let bounds = pieces
        .par_iter()
        .flat_map_iter(|p| p.0.iter().map(|s| s.bbox()))
        .reduce_with(BBox::union)?;
    let grid = Grid::new(bounds, count);
    let mut offsets = vec![0usize; grid.nx * grid.ny + 1];
    let mut total = 0usize;
    for s in pieces.iter().flat_map(|p| &p.0) {
        grid.bins(s.bbox(), |i| {
            offsets[i] += 1;
            total += 1;
        });
        if total > bound.saturating_mul(4) {
            return None;
        }
    }
    let mut end = 0;
    for offset in &mut offsets {
        end += *offset;
        *offset = end;
    }
    let mut entries = vec![Strip::default(); total];
    let mut other = Vec::with_capacity(angular);
    for (strips, rest) in pieces {
        for s in strips {
            grid.bins(s.bbox(), |i| {
                offsets[i] -= 1;
                entries[offsets[i]] = s;
            });
        }
        other.extend(rest);
    }
    let index = SpatialIndex::new(other.iter().map(|(s, _)| s.bbox()));
    let polys: Vec<_> = other
        .par_iter()
        .map(|(s, _)| IndexedShape::new(s))
        .collect();
    q.nodes.par_iter().enumerate().for_each(|(i, &u)| {
        let b = q.region.bounds(i);
        let poly = q
            .region
            .polygon_index(i)
            .map(|p| IndexedShape::new(&q.region.polygons()[p]));
        grid.bins(b, |bin| {
            for s in &entries[offsets[bin]..offsets[bin + 1]] {
                if s.bbox().touches(b) && poly.as_ref().is_none_or(|p| p.touches_rect(s.bbox())) {
                    labels.join(u, s.id);
                }
            }
        });
        if !other.is_empty() {
            index.any(b, |j| {
                if polys[j].touches(&IndexedShape::new(&q.region.shape(i))) {
                    labels.join(u, other[j].1);
                }
                false
            });
        }
    });
    Some(())
}

// Closed, normalized orthogonal shells cannot share an edge or overlap.
// Point contacts must therefore be vertices on both shells. Sorting the
// vertices partitions the work independently of shell extent and order.
pub(super) fn corners(labels: &Labels, layer: &Live, limits: ResourceLimits) -> Option<()> {
    let r = &layer.region;
    if r.len() < 4096 || !r.polygons().par_iter().all(Shape::manhattan) {
        return None;
    }
    let n = 4 * (r.len() - r.polygons().len())
        + r.polygons().iter().map(Shape::vertex_count).sum::<usize>();
    limits.memory_for(n, 32).ok()?;
    Strip::new(r.bbox()?, 0)?;
    let mut keys: Vec<_> = layer
        .nodes
        .par_chunks(4096)
        .enumerate()
        .flat_map_iter(|(k, chunk)| {
            let mut v = Vec::with_capacity(chunk.len() * 4);
            for (i, &id) in chunk.iter().enumerate() {
                r.shape(k * 4096 + i).visit_rings(|ring| {
                    v.extend(ring.iter().map(|p| (p.x as i32, p.y as i32, id)))
                });
            }
            v
        })
        .collect();
    keys.par_sort_unstable();
    keys.par_windows(2).for_each(|p| {
        if p[0].0 == p[1].0 && p[0].1 == p[1].1 {
            labels.join(p[0].2, p[1].2);
        }
    });
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_queries_include_hole_boundaries_and_keep_the_original_node() {
        let ring = |b: BBox| b.vertices().to_vec();
        let shape = Shape::polygon(
            ring(BBox::new(-12, -7, 11, 14)),
            vec![ring(BBox::new(-3, -3, 6, 5))],
        )
        .unwrap();
        let mut strips = vec![];
        split(&shape, 42, &mut strips).unwrap();
        assert!(strips.iter().all(|s| s.id == 42));
        assert_eq!(
            strips.iter().map(|s| s.bbox().area() * 2).sum::<i128>(),
            shape.area2()
        );
        for x in -15..15 {
            for y in -10..17 {
                let b = BBox::new(x, y, x + 2, y + 2);
                assert_eq!(
                    strips.iter().any(|s| s.bbox().touches(b)),
                    shape.touches(&Shape::rectangle(b).unwrap()),
                    "{b:?}"
                );
            }
        }
    }
}
