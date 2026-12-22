use crate::Region;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use num_rational::BigRational;
use num_traits::{ToPrimitive, Zero};
use rayon::prelude::*;

use crate::checks::IndexedShape;
use crate::primitives::{big, cross, dot, ring_edges, signed_area2};
use crate::{
    BBox, DisjointSet, Edge, Error, Perimeter, Point, ResourceLimits, Result, Shape, SpatialIndex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boolean {
    Or,
    And,
    Not,
    Xor,
}

impl Boolean {
    pub(crate) fn apply(self, a: bool, b: bool) -> bool {
        match self {
            Self::Or => a || b,
            Self::And => a && b,
            Self::Not => a && !b,
            Self::Xor => a != b,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Component {
    pub parts: Vec<usize>,
    pub bbox: BBox,
    pub area2: i128,
    pub perimeter: Perimeter,
    pub holes: Vec<Vec<Point>>,
}

impl Region {
    // Coverage fronts often overlap thousands of other fronts. Sweep
    // them directly instead of allocating a quadratic intersection graph.
    pub(crate) fn union_boxes(boxes: Vec<Shape>, limits: ResourceLimits) -> Result<Self> {
        limits.shapes(boxes.len())?;
        let refs: Vec<_> = boxes.iter().map(|b| (b, 0)).collect();
        let strips = scan(&refs, Boolean::Or, limits)?;
        Ok(Self::from_normalized(trace(
            rectangle_edges(&strips),
            limits,
        )?))
    }

    pub fn normalized(&self, limits: ResourceLimits) -> Result<Self> {
        self.boolean(&Self::default(), Boolean::Or, limits)
    }

    pub fn boolean(&self, rhs: &Self, operation: Boolean, limits: ResourceLimits) -> Result<Self> {
        if self.is_empty() && matches!(operation, Boolean::And | Boolean::Not)
            || rhs.is_empty() && operation == Boolean::And
        {
            return Ok(Self::default());
        }
        if rhs.is_empty() && self.normalized && operation != Boolean::And {
            limits.shapes(self.len())?;
            limits.memory(self.bytes())?;
            return Ok(self.clone());
        }
        if self.is_empty() && rhs.normalized && matches!(operation, Boolean::Or | Boolean::Xor) {
            return rhs.normalized(limits);
        }
        let count = self.len() + rhs.len();
        limits.shapes(count)?;
        if rhs.is_empty()
            && operation == Boolean::Or
            && let Some(normalized) = self.isolated_rects(limits)?
        {
            return Ok(normalized);
        }
        // A sparse selection mask (e.g. SRAM) may enclose millions of
        // disjoint cuts. They need no common scanline arrangement.
        if self.normalized
            && rhs.normalized
            && matches!(operation, Boolean::And | Boolean::Not)
            && self.len() >= 1024
            && self.len() / 64 >= rhs.len()
        {
            // The input never needs a pair graph or a full edge sweep.
            // Charge two shape slots per cut (including vector growth),
            // classification, and the independent selector indices.
            let mut work = self.len().saturating_mul(2 * size_of::<Shape>() + 1);
            for shape in rhs.iter() {
                work = work.saturating_add(192);
                if shape.vertex_count() > 16 {
                    work = work.saturating_add(shape.vertex_count().saturating_mul(160));
                }
            }
            limits.memory(work)?;
            return self.select_sparse(rhs, operation, limits);
        }
        limits.memory_for(count, 240)?;
        let left = self.to_shapes();
        let right = rhs.to_shapes();
        let all: Vec<_> = left
            .iter()
            .map(|shape| (shape, 0))
            .chain(right.iter().map(|shape| (shape, 1)))
            .collect();
        let grouped = if self.normalized
            && rhs.normalized
            && (operation == Boolean::Or || all.iter().any(|(s, _)| !s.manhattan()))
        {
            // Normalized inputs have no internal overlaps. Filler can sit
            // inside a ring's bbox without touching its material. Certify the
            // interaction before sending whole layers to the same arrangement.
            cluster(&all, 0, true, false, limits)?
        } else {
            groups(&all, 0, limits)?
        };
        let clusters: Vec<_> = grouped.chunk_by(|a, b| a.0 == b.0).collect();
        let eval_group = |group: &[(usize, usize)]| -> Result<Vec<Shape>> {
            if group.len() == 1 {
                let (shape, side) = all[group[0].1];
                if !operation.apply(side == 0, side == 1) {
                    return Ok(Vec::new());
                }
                if shape.as_rect().is_some()
                    || if side == 0 {
                        self.normalized
                    } else {
                        rhs.normalized
                    }
                {
                    return Ok(vec![shape.clone()]);
                }
            }
            let cluster: Vec<_> = group.iter().map(|&(_, i)| all[i]).collect();
            if operation == Boolean::And && cluster.iter().all(|item| item.1 == cluster[0].1)
                || operation == Boolean::Not && cluster.iter().all(|item| item.1 == 1)
            {
                return Ok(Vec::new());
            }
            if cluster.iter().all(|(shape, _)| shape.manhattan()) {
                let strips = scan(&cluster, operation, limits)?;
                trace(rectangle_edges(&strips), limits)
            } else {
                let edges = if cluster.iter().all(|(s, _)| {
                    !s.any_edge(|e| {
                        let (dx, dy) = e.vector();
                        dx != 0 && dy != 0 && dx.abs() != dy.abs()
                    })
                }) {
                    crate::octilinear::boundary(&cluster, operation, limits)?
                } else {
                    general_edges(&cluster, operation, limits)?
                };
                trace(edges, limits)
            }
        };
        let mut output = Vec::new();
        if clusters.len() >= 16 {
            // The common case is a large number of isolated cut rectangles.
            // Allocate an output vector per batch, not per isolated shape.
            let batches: Result<Vec<Vec<Shape>>> = clusters
                .par_chunks(128)
                .map(|groups| {
                    let mut batch = Vec::with_capacity(groups.len());
                    for &group in groups {
                        if let [(_, i)] = group {
                            let (shape, side) = all[*i];
                            if !operation.apply(side == 0, side == 1) {
                                continue;
                            }
                            if shape.as_rect().is_some()
                                || (if side == 0 {
                                    self.normalized
                                } else {
                                    rhs.normalized
                                })
                            {
                                batch.push(shape.clone());
                                continue;
                            }
                        }
                        batch.extend(eval_group(group)?);
                    }
                    Ok(batch)
                })
                .collect();
            for mut parts in batches? {
                limits.shapes(output.len() + parts.len())?;
                output.append(&mut parts);
            }
        } else {
            for group in clusters {
                let mut parts = eval_group(group)?;
                limits.shapes(output.len() + parts.len())?;
                output.append(&mut parts);
            }
        }
        if output.len() > 8192 {
            output.par_sort_unstable()
        } else {
            output.sort_unstable()
        }
        Ok(Self::from_normalized(output))
    }

    /// Both inputs have disjoint interiors. Intersecting or subtracting
    /// the mask can only shrink each input component. Whole components that
    /// survive can thus be concatenated with the clipped boundary pieces.
    fn select_sparse(
        &self,
        mask: &Self,
        operation: Boolean,
        limits: ResourceLimits,
    ) -> Result<Self> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Action {
            Keep,
            Drop,
            Clip,
        }
        let index = mask.index();
        let mask_shapes = mask.to_shapes();
        let indexed: Vec<_> = mask_shapes.iter().map(IndexedShape::new).collect();
        let classify = |s: &Shape| {
            let b = s.bbox();
            let mut uncertain = false;
            let inside = index.any(b, |i| {
                if indexed[i].contains_box(b) {
                    return true;
                }
                // Edge contact alone has no intersection area. A bounding
                // box inside a hole can be excluded by exact disjointness.
                if !uncertain
                    && mask_shapes[i]
                        .bbox()
                        .intersection(b)
                        .is_some_and(|r| r.area() > 0)
                {
                    uncertain = indexed[i].touches(&IndexedShape::new(s));
                }
                false
            });
            if !inside && uncertain {
                Action::Clip
            } else if inside == (operation == Boolean::And) {
                Action::Keep
            } else {
                Action::Drop
            }
        };
        let actions: Vec<_> = (0..self.len())
            .into_par_iter()
            .map(|i| classify(&self.shape(i)))
            .collect();
        let count = |action| actions.iter().filter(|&&a| a == action).count();
        let keep = count(Action::Keep);
        if keep == self.len() {
            return Ok(self.clone());
        }
        let mut output = Vec::with_capacity(keep);
        let mut boundary = Vec::with_capacity(count(Action::Clip));
        for (s, action) in self.iter().zip(actions) {
            match action {
                Action::Keep => output.push(s.clone()),
                Action::Clip => boundary.push(s.clone()),
                Action::Drop => {}
            }
        }
        if !boundary.is_empty() {
            // The unnormalized constructor deliberately selects the general
            // operation on the remaining candidates, with no recursion here.
            let parts = Self::new(boundary).boolean(mask, operation, limits)?;
            limits.shapes(keep.saturating_add(parts.len()))?;
            output.extend(parts.into_shapes());
            output.par_sort_unstable();
        }
        Ok(Self::from_normalized(output))
    }

    /// Disjoint rectangles of the exact orthogonal fill, in scanline order.
    pub fn manhattan_rectangles(&self, limits: ResourceLimits) -> Result<Vec<BBox>> {
        if !self.polygons().iter().all(Shape::manhattan) {
            return Err(Error::new(
                "geometry.not_manhattan",
                "rectangle decomposition requires orthogonal edges",
            ));
        }
        scan(
            &self
                .to_shapes()
                .iter()
                .map(|shape| (shape, 0))
                .collect::<Vec<_>>(),
            Boolean::Or,
            limits,
        )
    }

    pub fn interacting(&self, rhs: &Self, limits: ResourceLimits) -> Result<Self> {
        if self.is_empty() || rhs.is_empty() {
            return Ok(Self::default());
        }
        limits.memory_for(self.len() + rhs.len(), 128)?;
        let a = self.normalized(limits)?;
        let b = rhs.normalized(limits)?;
        let index = b.index();
        let polys = crate::PolygonIndex::new(&b);
        let keep: Vec<_> = (0..a.len())
            .into_par_iter()
            .map(|i| {
                let bbox = a.bounds(i);
                let Some(p) = a.polygon_index(i) else {
                    return index.any(bbox, |j| {
                        polys.get(j).is_none_or(|target| target.touches_rect(bbox))
                    });
                };
                // A single ring can surround millions of partners without
                // touching any. Reuse its edge tree across candidates and
                // prune whole BVH nodes in holes. Closed boxes preserve
                // both edge and corner contacts.
                let source = &a.polygons()[p];
                let indexed = std::cell::OnceCell::new();
                let query = || indexed.get_or_init(|| IndexedShape::new(source));
                index.any_filtered(
                    bbox,
                    |node| !bbox.contains(node) || query().touches_rect(node),
                    |j| match polys.get(j) {
                        None => query().touches_rect(b.bounds(j)),
                        Some(target) => target.contains_box(bbox) || target.touches(query()),
                    },
                )
            })
            .collect();
        if keep.iter().all(|v| *v) {
            return Ok(a);
        }
        Ok(a.select(|i| keep[i]))
    }

    /// Minkowski dilation or erosion by an axis-aligned rectangle.
    /// Mixed signs apply independent 1D operations in x, then y.
    pub fn size(&self, dx: i64, dy: i64, limits: ResourceLimits) -> Result<Self> {
        if self.is_empty() {
            return Ok(Self::default());
        }
        if dx == 0 && dy == 0 {
            return self.normalized(limits);
        }
        if dx >= 0 && dy >= 0 {
            let mut swept = Vec::new();
            for shape in self.iter() {
                if let Some(bbox) = shape.as_rect() {
                    swept.push(Shape::rectangle(BBox {
                        min: bbox.min.translated(-dx, -dy)?,
                        max: bbox.max.translated(dx, dy)?,
                    })?);
                    continue;
                }
                swept.push(shape.clone());
                limits.shapes(swept.len().saturating_add(shape.vertex_count()))?;
                for edge in shape.edges() {
                    let mut points = Vec::with_capacity(8);
                    for p in [edge.start, edge.end] {
                        for x in [-dx, dx] {
                            for y in [-dy, dy] {
                                points.push(p.translated(x, y)?);
                            }
                        }
                    }
                    let hull = convex_hull(points);
                    if hull.len() >= 3 {
                        swept.push(Shape::polygon(hull, Vec::new())?);
                    }
                }
            }
            if swept.len() >= 256 && swept.iter().all(Shape::manhattan) {
                return Self::union_boxes(swept, limits);
            }
            return Self::new(swept).normalized(limits);
        }
        if dx <= 0 && dy <= 0 {
            let x = dx
                .checked_neg()
                .ok_or_else(|| Error::new("geometry.coordinate_range", "size range"))?;
            let y = dy
                .checked_neg()
                .ok_or_else(|| Error::new("geometry.coordinate_range", "size range"))?;
            let bbox = self
                .bbox()
                .ok_or_else(|| Error::new("geometry.degenerate", "empty size input"))?;
            let frame = Shape::rectangle(BBox {
                min: bbox.min.translated(-x, -y)?,
                max: bbox.max.translated(x, y)?,
            })?;
            let complement = Self::new(vec![frame]).boolean(self, Boolean::Not, limits)?;
            return self.boolean(&complement.size(x, y, limits)?, Boolean::Not, limits);
        }
        self.size(dx, 0, limits)?.size(0, dy, limits)
    }

    /// Connected components of a normalized region, including point contacts.
    pub fn component_labels(&self, limits: ResourceLimits) -> Result<Vec<usize>> {
        let shapes = self.to_shapes();
        let all: Vec<_> = shapes.iter().map(|shape| (shape, 0)).collect();
        let groups = cluster(&all, 0, true, self.normalized, limits)?;
        let mut labels = vec![0; all.len()];
        for (root, i) in groups {
            labels[i] = root;
        }
        Ok(labels)
    }

    pub fn connected_components(&self, limits: ResourceLimits) -> Result<Vec<Component>> {
        let normalized = self.normalized(limits)?;
        normalized.components_on_normalized(limits)
    }

    /// Indices in the result refer to this pre-normalized region.
    pub fn components_on_normalized(&self, limits: ResourceLimits) -> Result<Vec<Component>> {
        let shapes = self.to_shapes();
        let all: Vec<_> = shapes.iter().map(|shape| (shape, 0)).collect();
        let groups = cluster(&all, 0, true, self.normalized, limits)?;
        let mut components = Vec::new();
        for group in groups.chunk_by(|a, b| a.0 == b.0) {
            let mut component = Component {
                bbox: shapes[group[0].1].bbox(),
                area2: 0,
                perimeter: Perimeter::default(),
                parts: Vec::new(),
                holes: Vec::new(),
            };
            for &(_, i) in group {
                let shape = &shapes[i];
                component.parts.push(i);
                component.bbox = component.bbox.union(shape.bbox());
                component.area2 += shape.area2();
                component.perimeter.add_shape(shape);
                component.holes.extend(shape.holes().map(<[Point]>::to_vec));
            }
            components.push(component);
        }
        Ok(components)
    }

    /// Exact enclosed voids, including voids closed by a point contact.
    /// Islands inside a void are removed from its filled area.
    pub fn enclosed_holes(&self, limits: ResourceLimits) -> Result<Self> {
        let Some(bbox) = self.bbox() else {
            return Ok(Self::default());
        };
        let frame = Shape::rectangle(BBox {
            min: bbox.min.translated(-1, -1)?,
            max: bbox.max.translated(1, 1)?,
        })?;
        let complement = Self::new(vec![frame.clone()]).boolean(self, Boolean::Not, limits)?;
        Ok(Self::new(
            complement
                .into_shapes()
                .into_iter()
                .filter(|shape| shape.bbox() != frame.bbox())
                .collect(),
        ))
    }
}

fn groups(
    all: &[(&Shape, usize)],
    halo: i64,
    limits: ResourceLimits,
) -> Result<Vec<(usize, usize)>> {
    cluster(all, halo, false, false, limits)
}

fn cluster(
    all: &[(&Shape, usize)],
    halo: i64,
    exact: bool,
    boundary_only: bool,
    limits: ResourceLimits,
) -> Result<Vec<(usize, usize)>> {
    limits.memory_for(all.len(), 144)?;
    let index = SpatialIndex::new(all.iter().map(|(shape, _)| shape.bbox()));
    let indexed: Option<Vec<IndexedShape<'_>>> = exact.then(|| {
        if all.len() >= 128 {
            all.par_iter().map(|(s, _)| IndexedShape::new(s)).collect()
        } else {
            all.iter().map(|(s, _)| IndexedShape::new(s)).collect()
        }
    });
    let mut components = DisjointSet::new(all.len());
    if all.len() >= 512 {
        let visits = std::sync::atomic::AtomicUsize::new(0);
        let stored = std::sync::atomic::AtomicUsize::new(0);
        let pairs: Result<Vec<Vec<(usize, usize)>>> = all
            .par_chunks(512)
            .enumerate()
            .map(|(chunk_idx, chunk)| {
                let base = chunk_idx * 512;
                let mut local = Vec::new();
                let mut local_visits = 0usize;
                for (k, (shape, _)) in chunk.iter().enumerate() {
                    let i = base + k;
                    index.visit(shape.bbox().expanded(halo, halo), |j| {
                        if j < i {
                            local_visits += 1;
                            if (local_visits & 63) == 0 {
                                let total =
                                    visits.fetch_add(64, std::sync::atomic::Ordering::Relaxed) + 64;
                                limits.memory_for(total.div_ceil(16), 1)?;
                            }
                            if indexed.as_ref().is_none_or(|idx| {
                                if boundary_only {
                                    idx[i].boundaries_touch(&idx[j])
                                } else {
                                    idx[i].touches(&idx[j])
                                }
                            }) {
                                if local.len().is_multiple_of(256) {
                                    let reserved =
                                        stored.fetch_add(256, std::sync::atomic::Ordering::Relaxed);
                                    limits.memory_for(reserved.saturating_add(1), 32)?;
                                }
                                local.push((i, j));
                            }
                        }
                        Ok(())
                    })?;
                }
                let rem = local_visits & 63;
                if rem > 0 {
                    let total = visits.fetch_add(rem, std::sync::atomic::Ordering::Relaxed) + rem;
                    limits.memory_for(total.div_ceil(16), 1)?;
                }
                Ok(local)
            })
            .collect();
        for batch in pairs? {
            for (i, j) in batch {
                components.union(i, j);
            }
        }
    } else {
        let mut visits = 0usize;
        for (i, (shape, _)) in all.iter().enumerate() {
            index.visit(shape.bbox().expanded(halo, halo), |j| {
                if j < i {
                    visits += 1;
                    // Bound dense coincident input before a quadratic scan dominates.
                    limits.memory_for(visits.div_ceil(16), 1)?;
                    if components.root(i) != components.root(j)
                        && indexed.as_ref().is_none_or(|idx| {
                            if boundary_only {
                                idx[i].boundaries_touch(&idx[j])
                            } else {
                                idx[i].touches(&idx[j])
                            }
                        })
                    {
                        components.union(i, j);
                    }
                }
                Ok(())
            })?;
        }
    }
    let mut ordered: Vec<_> = (0..all.len()).map(|i| (components.root(i), i)).collect();
    ordered.sort_unstable();
    Ok(ordered)
}

fn convex_hull(mut points: Vec<Point>) -> Vec<Point> {
    points.sort_unstable();
    points.dedup();
    if points.len() <= 2 {
        return points;
    }
    fn half(points: impl Iterator<Item = Point>) -> Vec<Point> {
        let mut chain: Vec<Point> = Vec::new();
        for p in points {
            while let [.., a, b] = chain.as_slice() {
                if cross(a.vector_to(*b), b.vector_to(p)) > 0 {
                    break;
                }
                chain.pop();
            }
            chain.push(p);
        }
        chain.pop();
        chain
    }
    let mut hull = half(points.iter().copied());
    hull.extend(half(points.iter().rev().copied()));
    hull
}

#[derive(Clone, Copy)]
struct Event {
    x: i64,
    lo: i64,
    hi: i64,
    side: usize,
    delta: i64,
}

fn scan(
    input: &[(&Shape, usize)],
    operation: Boolean,
    limits: ResourceLimits,
) -> Result<Vec<BBox>> {
    let count = input.iter().map(|(shape, _)| shape.vertex_count()).sum();
    limits.memory_for(count, 512)?;
    let mut events = Vec::new();
    let mut ys = Vec::new();
    for &(shape, side) in input {
        shape.visit_rings(|ring| {
            for e in ring_edges(ring).filter(|e| e.vertical() && e.start != e.end) {
                let bbox = e.bbox();
                events.push(Event {
                    x: e.start.x,
                    lo: bbox.min.y,
                    hi: bbox.max.y,
                    side,
                    delta: (e.start.y - e.end.y).signum(),
                });
                ys.extend([bbox.min.y, bbox.max.y]);
            }
        });
    }
    if events.is_empty() {
        return Ok(Vec::new());
    }
    ys.sort_unstable();
    ys.dedup();
    if events.len() >= 2048 && ys.len() >= 64 {
        // Horizontal Y-band decomposition: exact for all orthogonal booleans because
        // vertical edges clip cleanly onto disjoint Y-slabs, shrinking each sweep's
        // segment tree and X-event density by ~B and parallelizing all B bands.
        let num_bands = (ys.len() / 16).clamp(8, 64);
        let y_max_idx = ys.len() - 1;
        let mut cuts: Vec<i64> = Vec::with_capacity(num_bands + 1);
        for b in 0..num_bands {
            cuts.push(ys[b * y_max_idx / num_bands]);
        }
        cuts.push(ys[y_max_idx]);
        cuts.dedup();
        let bands = cuts.len() - 1;
        let mut band_events: Vec<Vec<Event>> = vec![Vec::new(); bands];
        for &e in &events {
            let b0 = cuts.partition_point(|&c| c <= e.lo).saturating_sub(1);
            let b1 = cuts.partition_point(|&c| c < e.hi).min(bands);
            for b in b0..b1 {
                let clo = e.lo.max(cuts[b]);
                let chi = e.hi.min(cuts[b + 1]);
                if clo < chi {
                    band_events[b].push(Event {
                        lo: clo,
                        hi: chi,
                        ..e
                    });
                }
            }
        }
        let band_results: Result<Vec<Vec<BBox>>> = band_events
            .into_par_iter()
            .map(|mut ev| {
                if ev.is_empty() {
                    return Ok(Vec::new());
                }
                let mut local_ys = Vec::with_capacity(ev.len() * 2);
                for e in &ev {
                    local_ys.push(e.lo);
                    local_ys.push(e.hi);
                }
                local_ys.sort_unstable();
                local_ys.dedup();
                scan_band(&mut ev, &local_ys, operation, limits)
            })
            .collect();
        let mut rectangles = Vec::new();
        for mut batch in band_results? {
            rectangles.append(&mut batch);
        }
        limits.shapes(rectangles.len())?;
        limits.memory_for(rectangles.len(), 480)?;
        return Ok(rectangles);
    }
    scan_band(&mut events, &ys, operation, limits)
}

fn scan_band(
    events: &mut [Event],
    ys: &[i64],
    operation: Boolean,
    limits: ResourceLimits,
) -> Result<Vec<BBox>> {
    if events.is_empty() || ys.len() < 2 {
        return Ok(Vec::new());
    }
    events.sort_unstable_by_key(|e| e.x);
    let mut cover = Cover::new(ys.len() - 1);
    let mut previous: Vec<BBox> = Vec::new();
    let mut current: Vec<BBox> = Vec::new();
    let mut slab: Vec<(i64, i64)> = Vec::new();
    let mut rectangles: Vec<BBox> = Vec::new();
    let mut slices = events.chunk_by(|a, b| a.x == b.x).peekable();
    while let Some(slice) = slices.next() {
        for &e in slice {
            let lo = ys.partition_point(|y| *y < e.lo);
            let hi = ys.partition_point(|y| *y < e.hi);
            cover.update(1, 0, cover.len, lo..hi, e.side, e.delta);
        }
        let Some(next) = slices.peek() else {
            break;
        };
        let (x, right) = (slice[0].x, next[0].x);
        slab.clear();
        cover.intervals(1, 0, cover.len, operation, ys, &mut slab);
        // Two-pointer linear merge of sorted `previous` and sorted `slab` (zero heap maps).
        current.clear();
        let mut pi = 0usize;
        for &(lo, hi) in &slab {
            while pi < previous.len()
                && (previous[pi].min.y < lo
                    || (previous[pi].min.y == lo && previous[pi].max.y < hi))
            {
                rectangles.push(previous[pi]);
                pi += 1;
            }
            if pi < previous.len() && previous[pi].min.y == lo && previous[pi].max.y == hi {
                let mut rect = previous[pi];
                rect.max.x = right;
                current.push(rect);
                pi += 1;
            } else {
                current.push(BBox::new(x, lo, right, hi));
            }
        }
        while pi < previous.len() {
            rectangles.push(previous[pi]);
            pi += 1;
        }
        std::mem::swap(&mut previous, &mut current);
        let generated = rectangles.len() + previous.len();
        limits.shapes(generated)?;
        limits.memory_for(generated, 480)?;
    }
    rectangles.extend(previous);
    Ok(rectangles)
}

#[derive(Clone, Copy, Default)]
struct Coverage {
    low: [i64; 2],
    high: [i64; 2],
    lazy: [i64; 2],
}

struct Cover {
    tree: Vec<Coverage>,
    len: usize,
}

impl Cover {
    fn new(len: usize) -> Self {
        Self {
            tree: vec![Coverage::default(); 4 * len],
            len,
        }
    }

    fn add(&mut self, node: usize, side: usize, delta: i64) {
        let entry = &mut self.tree[node];
        entry.low[side] += delta;
        entry.high[side] += delta;
        entry.lazy[side] += delta;
    }

    fn push(&mut self, node: usize) {
        let lazy = std::mem::take(&mut self.tree[node].lazy);
        for (side, delta) in lazy.into_iter().enumerate() {
            if delta != 0 {
                self.add(node * 2, side, delta);
                self.add(node * 2 + 1, side, delta);
            }
        }
    }

    fn update(
        &mut self,
        node: usize,
        lo: usize,
        hi: usize,
        range: std::ops::Range<usize>,
        side: usize,
        delta: i64,
    ) {
        if range.start >= hi || range.end <= lo {
            return;
        }
        if range.start <= lo && hi <= range.end {
            self.add(node, side, delta);
            return;
        }
        self.push(node);
        let mid = (lo + hi) / 2;
        self.update(2 * node, lo, mid, range.clone(), side, delta);
        self.update(2 * node + 1, mid, hi, range, side, delta);
        self.tree[node].low[side] =
            self.tree[2 * node].low[side].min(self.tree[2 * node + 1].low[side]);
        self.tree[node].high[side] =
            self.tree[2 * node].high[side].max(self.tree[2 * node + 1].high[side]);
    }

    fn intervals(
        &mut self,
        node: usize,
        lo: usize,
        hi: usize,
        op: Boolean,
        ys: &[i64],
        output: &mut Vec<(i64, i64)>,
    ) {
        let state = |side: usize| {
            let e = &self.tree[node];
            if e.low[side] > 0 {
                &[true][..]
            } else if e.high[side] <= 0 {
                &[false][..]
            } else {
                &[false, true][..]
            }
        };
        let (a, b) = (state(0), state(1));
        let (mut some, mut all) = (false, true);
        for &a in a {
            for &b in b {
                let fill = op.apply(a, b);
                some |= fill;
                all &= fill;
            }
        }
        if all {
            if let Some(last) = output.last_mut().filter(|last| last.1 == ys[lo]) {
                last.1 = ys[hi];
            } else {
                output.push((ys[lo], ys[hi]));
            }
        } else if some {
            self.push(node);
            let mid = (lo + hi) / 2;
            self.intervals(node * 2, lo, mid, op, ys, output);
            self.intervals(node * 2 + 1, mid, hi, op, ys, output);
        }
    }
}

fn rectangle_edges(strips: &[BBox]) -> Vec<Edge> {
    let mut events: Vec<_> = strips
        .iter()
        .flat_map(|b| {
            let (x, y, r, t) = (b.min.x, b.min.y, b.max.x, b.max.y);
            [
                (false, y, x, 1),
                (false, y, r, -1),
                (false, t, x, -1),
                (false, t, r, 1),
                (true, x, y, -1),
                (true, x, t, 1),
                (true, r, y, 1),
                (true, r, t, -1),
            ]
        })
        .collect();
    if events.len() >= 4096 {
        events.par_sort_unstable();
    } else {
        events.sort_unstable();
    }
    let mut edges = Vec::new();
    for line in events.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
        let (vertical, fixed, mut start, _) = line[0];
        let mut count = 0i64;
        for at in line.chunk_by(|a, b| a.2 == b.2) {
            let p = at[0].2;
            let next = count + at.iter().map(|e| i64::from(e.3)).sum::<i64>();
            if count.signum() != next.signum() {
                if count != 0 {
                    let point = |v| {
                        if vertical {
                            Point::new(fixed, v)
                        } else {
                            Point::new(v, fixed)
                        }
                    };
                    let (a, b) = (point(start), point(p));
                    edges.push(if count > 0 {
                        Edge::new(a, b)
                    } else {
                        Edge::new(b, a)
                    });
                }
                start = p;
            }
            count = next;
        }
    }
    edges
}

type QPoint = (BigRational, BigRational);

fn general_edges(
    input: &[(&Shape, usize)],
    operation: Boolean,
    limits: ResourceLimits,
) -> Result<Vec<Edge>> {
    let n: usize = input.iter().map(|(shape, _)| shape.vertex_count()).sum();
    limits.memory_for(n, 640)?;
    let edges: Vec<_> = input
        .iter()
        .flat_map(|(shape, side)| shape.edges().into_iter().map(|edge| (edge, *side)))
        .collect();
    let index = SpatialIndex::new(edges.iter().map(|(edge, _)| edge.bbox()));
    let mut fragments = BTreeMap::new();
    let mut work = 0usize;
    let work_limit = limits.max_memory_bytes / 8;
    for (i, &(edge, _)) in edges.iter().enumerate() {
        let mut ts = BTreeSet::from([big(0), big(1)]);
        index.visit(edge.bbox(), |j| {
            if i != j {
                work += 1;
                if work > work_limit {
                    return Err(Error::limit("limit.geometry_work", work, work_limit));
                }
                split_at(edge, edges[j].0, &mut ts);
                limits.memory_for(ts.len(), 400)?;
            }
            Ok(())
        })?;
        let points: Vec<_> = ts.into_iter().map(|t| at(edge, &t)).collect();
        for pair in points.windows(2) {
            let (mut a, mut b) = (&pair[0], &pair[1]);
            if a > b {
                std::mem::swap(&mut a, &mut b);
            }
            fragments.entry((a.clone(), b.clone())).or_insert_with(|| {
                let (dx, dy) = edge.vector();
                if edge.start < edge.end {
                    (-dy, dx)
                } else {
                    (dy, -dx)
                }
            });
            limits.memory_for(fragments.len(), 640)?;
        }
    }
    let mut boundary = Vec::new();
    for ((a, b), normal) in fragments {
        work = work.saturating_add(edges.len());
        if work > work_limit {
            return Err(Error::limit("limit.geometry_work", work, work_limit));
        }
        let mid = ((&a.0 + &b.0) / big(2), (&a.1 + &b.1) / big(2));
        let filled = |normal| {
            let mut wind = [0i64; 2];
            for &(e, side) in &edges {
                wind[side] += symbolic_winding(e, &mid, normal);
            }
            operation.apply(wind[0] > 0, wind[1] > 0)
        };
        let left = filled(normal);
        let right = filled((-normal.0, -normal.1));
        if left != right {
            let a = lattice_point(&a)?;
            let b = lattice_point(&b)?;
            boundary.push(if left {
                Edge::new(a, b)
            } else {
                Edge::new(b, a)
            });
        }
    }
    Ok(boundary)
}

fn split_at(edge: Edge, other: Edge, splits: &mut BTreeSet<BigRational>) {
    let r = edge.vector();
    let s = other.vector();
    let q = edge.start.vector_to(other.start);
    let den = cross(r, s);
    if den != 0 {
        let t = num_rational::Ratio::new(cross(q, s), den);
        let u = num_rational::Ratio::new(cross(q, r), den);
        if (0..=*t.denom()).contains(t.numer()) && (0..=*u.denom()).contains(u.numer()) {
            splits.insert(BigRational::new((*t.numer()).into(), (*t.denom()).into()));
        }
    } else if cross(q, r) == 0 {
        for point in [other.start, other.end] {
            if edge.bbox().contains(BBox::from_points(point, point)) {
                let v = edge.start.vector_to(point);
                splits.insert(if r.0 != 0 {
                    big(v.0) / big(r.0)
                } else {
                    big(v.1) / big(r.1)
                });
            }
        }
    }
}

fn at(edge: Edge, t: &BigRational) -> QPoint {
    let (dx, dy) = edge.vector();
    (
        big(edge.start.x) + t * big(dx),
        big(edge.start.y) + t * big(dy),
    )
}

fn symbolic_winding(edge: Edge, mid: &QPoint, normal: (i128, i128)) -> i64 {
    let inf = |value: &BigRational, delta: i128| {
        value.cmp(&BigRational::zero()).then_with(|| delta.cmp(&0))
    };
    let dy_a = &mid.1 - big(edge.start.y);
    let above_a = inf(&dy_a, normal.1) != Ordering::Less;
    let above_b = inf(&(&mid.1 - big(edge.end.y)), normal.1) != Ordering::Less;
    if above_a == above_b {
        return 0;
    }
    let dx_a = &mid.0 - big(edge.start.x);
    let v = edge.vector();
    let side = inf(&(big(v.0) * dy_a - big(v.1) * dx_a), cross(v, normal));
    if above_a && side == Ordering::Greater {
        1
    } else if above_b && side == Ordering::Less {
        -1
    } else {
        0
    }
}

fn lattice_point(p: &QPoint) -> Result<Point> {
    if p.0.is_integer()
        && p.1.is_integer()
        && let (Some(x), Some(y)) = (p.0.to_integer().to_i64(), p.1.to_integer().to_i64())
    {
        return Point::new(x, y).checked();
    }
    Err(Error::new(
        "geometry.non_integral_vertex",
        format!("Boolean result intersects at ({}, {}) DBU", p.0, p.1),
    ))
}

// Bound the binary search for each successor to one X bucket. This is
// the same lower bound as searching all edges, including at a point contact.
fn successor_offsets(edges: &[Edge]) -> Vec<usize> {
    let origin = edges[0].start.x;
    let span = edges[edges.len() - 1].start.x - origin;
    // At most one offset per 32 edges and at most 64K buckets.
    let buckets = (edges.len() / 32).min(1 << 16);
    let shift = ((span as u64) / buckets as u64)
        .checked_ilog2()
        .map_or(0, |n| n + 1);
    let bucket = |x: i64| ((x - origin).max(0) >> shift) as usize;
    let last = bucket(origin + span);
    let mut offsets = Vec::with_capacity(last + 2);
    for i in 0..=last {
        let start = origin + ((i as i64) << shift);
        offsets.push(edges.partition_point(|e| e.start.x < start));
    }
    offsets.push(edges.len());
    edges
        .par_iter()
        .map(|edge| {
            let i = bucket(edge.end.x).min(last);
            let lo = offsets[i];
            lo + edges[lo..offsets[i + 1]].partition_point(|e| e.start < edge.end)
        })
        .collect()
}

pub(crate) fn trace(mut edges: Vec<Edge>, limits: ResourceLimits) -> Result<Vec<Shape>> {
    limits.memory_for(edges.len(), 240)?;
    // Find outgoing edge runs independently. Which way to turn at a point
    // contact still depends on the traced face, so keep that choice ordered.
    let large = edges.len() >= 32768;
    if large {
        edges.par_sort_unstable();
    } else {
        edges.sort_unstable();
    }
    let first = |edge: &Edge| edges.partition_point(|e| e.start < edge.end);
    let links: Option<Vec<usize>> = (large
        && limits.max_memory_bytes / (240 + size_of::<usize>() + 1) >= edges.len())
    .then(|| successor_offsets(&edges));
    let mut used = vec![false; edges.len()];
    let mut shells = Vec::new();
    let mut holes = Vec::new();
    for i in 0..edges.len() {
        if used[i] {
            continue;
        }
        let mut ring = Vec::new();
        let mut current = i;
        loop {
            let edge = edges[current];
            used[current] = true;
            ring.push(edge.start);
            let lo = links.as_ref().map_or_else(|| first(&edge), |v| v[current]);
            let next = (lo..edges.len())
                .take_while(|&j| edges[j].start == edge.end)
                .filter(|&j| !used[j] || j == i)
                .max_by(|&a, &b| turn_cmp(edge, edges[a], edges[b]))
                .ok_or_else(|| {
                    Error::new(
                        "geometry.open_boundary",
                        "Boolean sweep produced an open boundary",
                    )
                })?;
            if next == i {
                break;
            }
            current = next;
        }
        let ring = simplify(ring);
        if signed_area2(&ring) > 0 {
            shells.push((Shape::polygon(ring, Vec::new())?, Vec::new()));
        } else if signed_area2(&ring) < 0 {
            holes.push(ring);
        }
    }
    drop(links);
    drop(edges);
    if holes.is_empty() {
        return Ok(shells.into_iter().map(|(shape, _)| shape).collect());
    }
    let index = SpatialIndex::new(shells.iter().map(|(shape, _)| shape.bbox()));
    // A clipped exterior may contain thousands of islands. Borrow the
    // immutable contours while assigning ring owners and avoid scanning
    // every edge of the exterior once per island.
    let mut assigned = vec![Vec::new(); shells.len()];
    let indexed: Vec<_> = shells.iter().map(|(s, _)| IndexedShape::new(s)).collect();
    for hole in holes {
        let bbox = BBox::bounds(hole.iter().copied())
            .ok_or_else(|| Error::new("geometry.open_boundary", "empty hole boundary"))?;
        let mut owner = None;
        let edge = Edge::new(hole[0], hole[1]);
        let x = i128::from(edge.start.x) + i128::from(edge.end.x);
        let y = i128::from(edge.start.y) + i128::from(edge.end.y);
        index.visit(bbox, |i| {
            let (shape, _) = &shells[i];
            if shape.bbox().contains(bbox)
                && indexed[i].contains_twice(x, y)
                && owner.is_none_or(|j: usize| shape.area2() < shells[j].0.area2())
            {
                owner = Some(i);
            }
            Ok(())
        })?;
        let owner = owner.ok_or_else(|| {
            Error::new(
                "geometry.orphan_hole",
                "could not locate hole within a polygon shell",
            )
        })?;
        assigned[owner].push(hole);
    }
    drop(indexed);
    for ((_, holes), rings) in shells.iter_mut().zip(assigned) {
        *holes = rings;
    }
    shells
        .into_iter()
        .map(|(shape, holes)| {
            if holes.is_empty() {
                Ok(shape)
            } else {
                let mut outline = Vec::new();
                shape.visit_rings(|ring| outline.extend_from_slice(ring));
                Shape::polygon(outline, holes)
            }
        })
        .collect()
}

fn turn_cmp(incoming: Edge, a: Edge, b: Edge) -> Ordering {
    let v = incoming.vector();
    let half = |e: Edge| {
        let cr = cross(v, e.vector());
        cr > 0 || cr == 0 && dot(v, e.vector()) < 0
    };
    half(a)
        .cmp(&half(b))
        .then_with(|| cross(a.vector(), b.vector()).cmp(&0).reverse())
}

fn simplify(ring: Vec<Point>) -> Vec<Point> {
    let n = ring.len();
    (0..n)
        .filter_map(|i| {
            let a = ring[(i + n - 1) % n].vector_to(ring[i]);
            let b = ring[i].vector_to(ring[(i + 1) % n]);
            (cross(a, b) != 0 || dot(a, b) < 0).then_some(ring[i])
        })
        .collect()
}

/// Integrate the exact rational area in a window without publishing any
/// non-integral intersection vertices. Signed ring clipping handles holes.
pub(crate) fn clipped_area(shapes: &[Shape], bbox: BBox) -> BigRational {
    let mut sum = BigRational::zero();
    for shape in shapes {
        shape.visit_rings(|ring| {
            let mut points: Vec<_> = ring.iter().map(|p| [big(p.x), big(p.y)]).collect();
            for (axis, bound, greater) in [
                (0, bbox.min.x, true),
                (0, bbox.max.x, false),
                (1, bbox.min.y, true),
                (1, bbox.max.y, false),
            ] {
                let boundary = big(bound);
                let mut output = Vec::new();
                for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
                    let inside = |p: &[BigRational; 2]| {
                        if greater {
                            p[axis] >= boundary
                        } else {
                            p[axis] <= boundary
                        }
                    };
                    if inside(a) {
                        output.push(a.clone());
                    }
                    if inside(a) != inside(b) {
                        let t = (&boundary - &a[axis]) / (&b[axis] - &a[axis]);
                        let mut p = a.clone();
                        p[axis] = boundary.clone();
                        p[1 - axis] += t * (&b[1 - axis] - &a[1 - axis]);
                        output.push(p);
                    }
                }
                points = output;
            }
            for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
                sum += &a[0] * &b[1] - &a[1] * &b[0];
            }
        });
    }
    sum / big(2)
}

#[test]
fn octilinear_faces_match_the_rational_arrangement() {
    fn diamond(x: i64, y: i64, r: i64) -> Shape {
        Shape::polygon(
            vec![
                Point::new(x - r, y),
                Point::new(x, y - r),
                Point::new(x + r, y),
                Point::new(x, y + r),
            ],
            Vec::new(),
        )
        .unwrap()
    }
    let a = diamond(-3, 0, 7);
    let b = Shape::rectangle(BBox::new(-6, -4, 0, 4)).unwrap();
    let limits = ResourceLimits::default();
    for x in -9..=6 {
        let c = diamond(x, x.rem_euclid(3), 5);
        let input = [(&a, 0), (&b, 0), (&c, 1)];
        for op in [Boolean::Or, Boolean::And, Boolean::Not, Boolean::Xor] {
            let classify =
                |edges: Result<Vec<Edge>>| edges.and_then(|e| trace(e, limits)).map_err(|e| e.code);
            assert_eq!(
                classify(crate::octilinear::boundary(&input, op, limits)),
                classify(general_edges(&input, op, limits)),
                "x={x}, op={op:?}"
            );
        }
    }
}

#[test]
fn sparse_selection_matches_complete_boolean_with_holes_and_edge_contacts() {
    let limits = ResourceLimits::default();
    let ring = |x: i64, y: i64, n: i64| {
        vec![
            Point::new(x, y),
            Point::new(x + n, y),
            Point::new(x + n, y + n),
            Point::new(x, y + n),
        ]
    };
    let mask = Region::new(vec![
        Shape::polygon(ring(2, 2, 105), vec![ring(20, 20, 20)]).unwrap(),
        Shape::polygon(
            vec![
                Point::new(109, 20),
                Point::new(145, 56),
                Point::new(109, 92),
            ],
            vec![],
        )
        .unwrap(),
    ])
    .normalized(limits)
    .unwrap();
    let cuts = Region::new(
        (0..1100)
            .map(|i| {
                let (x, y) = ((i % 40) * 4, (i / 40) * 4);
                Shape::rectangle(BBox::new(x, y, x + 2, y + 2)).unwrap()
            })
            .collect(),
    );
    let normalized = cuts.normalized(limits).unwrap();
    for op in [Boolean::And, Boolean::Not] {
        let expected = cuts.boolean(&mask, op, limits).unwrap();
        let selected = normalized.boolean(&mask, op, limits).unwrap();
        assert_eq!(selected.to_shapes(), expected.to_shapes());
    }
}

#[test]
fn sparse_selectors_charge_only_the_required_working_set() {
    let limits = ResourceLimits::default();
    let cuts = Region::new(
        (0..2000)
            .map(|i| Shape::rectangle(BBox::new(2 * i, 0, 2 * i + 1, 1)).unwrap())
            .collect(),
    )
    .normalized(limits)
    .unwrap();
    let mask = Region::new(vec![Shape::rectangle(BBox::new(-1, -1, 2000, 2)).unwrap()])
        .normalized(limits)
        .unwrap();
    let small = ResourceLimits {
        max_memory_bytes: 300_000,
        ..limits
    };
    let kept = cuts.boolean(&mask, Boolean::And, small).unwrap();
    assert_eq!(kept.len(), 1000);
    let tiny = ResourceLimits {
        max_memory_bytes: 1000,
        ..limits
    };
    assert_eq!(
        cuts.boolean(&mask, Boolean::And, tiny).unwrap_err().code,
        "limit.memory"
    );
}
