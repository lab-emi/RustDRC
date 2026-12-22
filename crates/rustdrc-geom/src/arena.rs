//! Packed, immutable geometry. Rectangle-only masks need no permutation or
//! per-shape tag. A mixed mask retains input order (including distance ties).
use crate::checks::EdgeCache;
use crate::{BBox, ResourceLimits, Result, Shape, SpatialIndex, index::SmallBox};
use rayon::prelude::*;
use std::sync::{Arc, OnceLock};

#[derive(Default, Debug)]
pub struct RegionBuilder {
    rects: Vec<SmallBox>,
    wide: Vec<BBox>,
    polygons: Vec<Shape>,
    order: Vec<usize>,
    payload: usize,
}

#[derive(Default, Debug)]
struct Indices {
    index: OnceLock<SpatialIndex>,
    edges: OnceLock<EdgeCache>,
}

#[derive(Clone, Debug, Default)]
pub struct Region {
    arena: Arc<RegionBuilder>,
    indices: Arc<Indices>,
    pub(crate) normalized: bool,
}

impl RegionBuilder {
    pub fn len(&self) -> usize {
        self.rects.len() + self.wide.len() + self.polygons.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn bytes(&self) -> usize {
        size_of::<Self>()
            + size_of::<Indices>()
            + 4 * size_of::<usize>()
            + self.rects.capacity() * size_of::<SmallBox>()
            + self.wide.capacity() * size_of::<BBox>()
            + self.polygons.capacity() * size_of::<Shape>()
            + self.order.capacity() * size_of::<usize>()
            + self.payload
    }
    pub fn push(&mut self, shape: Shape) {
        if let Some(b) = shape.as_rect() {
            if let Some(s) = SmallBox::pack(b) {
                if !self.order.is_empty() {
                    self.order.push(self.rects.len() << 2);
                }
                self.rects.push(s);
                return;
            }
            self.start_mixed();
            self.order.push((self.wide.len() << 2) | 1);
            self.wide.push(b);
        } else {
            self.start_mixed();
            self.order.push((self.polygons.len() << 2) | 2);
            self.payload += shape.heap_bytes();
            self.polygons.push(shape);
        }
    }

    pub fn extend_region(&mut self, region: &Region) {
        if self.order.is_empty() && region.arena.order.is_empty() {
            self.rects.extend_from_slice(&region.arena.rects);
        } else {
            for shape in region.iter() {
                self.push(shape);
            }
        }
    }

    fn start_mixed(&mut self) {
        if self.order.is_empty() {
            self.order.extend((0..self.rects.len()).map(|i| i << 2));
        }
    }

    pub fn finish(mut self) -> Region {
        self.rects.shrink_to_fit();
        self.wide.shrink_to_fit();
        self.polygons.shrink_to_fit();
        self.order.shrink_to_fit();
        Region {
            arena: Arc::new(self),
            indices: Arc::default(),
            normalized: false,
        }
    }
}

impl Region {
    pub fn new(shapes: Vec<Shape>) -> Self {
        let mut builder = RegionBuilder::default();
        if shapes.iter().all(|s| s.as_rect().is_some()) {
            builder.rects.reserve_exact(shapes.len());
        }
        for shape in shapes {
            builder.push(shape);
        }
        builder.finish()
    }

    pub(crate) fn from_normalized(shapes: Vec<Shape>) -> Self {
        Self {
            normalized: true,
            ..Self::new(shapes)
        }
    }
    pub fn len(&self) -> usize {
        self.arena.len()
    }
    pub fn is_empty(&self) -> bool {
        self.arena.is_empty()
    }
    pub fn bytes(&self) -> usize {
        self.arena.bytes() + self.index_bytes()
    }
    pub fn is_normalized(&self) -> bool {
        self.normalized
    }
    pub fn all_rectangles(&self) -> bool {
        self.arena.polygons.is_empty()
    }
    pub fn polygons(&self) -> &[Shape] {
        &self.arena.polygons
    }
    #[inline]
    fn slot(&self, i: usize) -> usize {
        if self.arena.order.is_empty() {
            i << 2
        } else {
            self.arena.order[i]
        }
    }
    #[inline]
    pub fn rect(&self, i: usize) -> Option<BBox> {
        let s = self.slot(i);
        match s & 3 {
            0 => Some(self.arena.rects[s >> 2].expand()),
            1 => Some(self.arena.wide[s >> 2]),
            _ => None,
        }
    }
    #[inline]
    pub fn polygon_index(&self, i: usize) -> Option<usize> {
        let s = self.slot(i);
        (s & 3 == 2).then_some(s >> 2)
    }
    #[inline]
    pub fn bounds(&self, i: usize) -> BBox {
        self.rect(i)
            .unwrap_or_else(|| self.arena.polygons[self.slot(i) >> 2].bbox())
    }
    #[inline]
    pub fn shape(&self, i: usize) -> Shape {
        if let Some(b) = self.rect(i) {
            Shape::from_valid_rect(b)
        } else {
            self.arena.polygons[self.slot(i) >> 2].clone()
        }
    }
    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = Shape> + '_ {
        (0..self.len()).map(|i| self.shape(i))
    }
    pub fn to_shapes(&self) -> Vec<Shape> {
        self.iter().collect()
    }
    pub fn into_shapes(self) -> Vec<Shape> {
        self.to_shapes()
    }
    pub fn bbox(&self) -> Option<BBox> {
        (0..self.len()).map(|i| self.bounds(i)).reduce(BBox::union)
    }
    pub fn area2(&self) -> i128 {
        self.iter().map(|s| s.area2()).sum()
    }
    /// Cached indices belong to the immutable arena and are shared by clones.
    pub fn index(&self) -> &SpatialIndex {
        self.indices
            .index
            .get_or_init(|| SpatialIndex::serial((0..self.len()).map(|i| self.bounds(i))))
    }

    /// Build in parallel before dispatching readers. No locks span Rayon work.
    pub fn prepare_index(&self) {
        if self.indices.index.get().is_none() {
            let index = SpatialIndex::new((0..self.len()).map(|i| self.bounds(i)));
            let _ = self.indices.index.set(index);
        }
    }

    pub(crate) fn edge_cache(&self) -> &OnceLock<EdgeCache> {
        &self.indices.edges
    }

    /// End this query window without copying any geometry. Outstanding
    /// readers of other clones keep their trees until they too leave scope.
    pub fn release_indices(&mut self) {
        if self.indices.index.get().is_some() || self.indices.edges.get().is_some() {
            self.indices = Arc::default();
        }
    }

    pub fn index_bytes(&self) -> usize {
        self.indices.index.get().map_or(0, SpatialIndex::bytes)
            + self.indices.edges.get().map_or(0, |e| e.bytes)
    }

    /// Upper bound for additional retained index storage. A wide BVH uses
    /// 40 bytes per item and fewer than four 32-byte nodes per 12 items.
    pub fn index_reserve(&self, spatial: bool, edges: bool) -> usize {
        let mut bytes = if spatial && !self.is_empty() && self.indices.index.get().is_none() {
            self.len().saturating_mul(64).saturating_add(128)
        } else {
            0
        };
        if edges && self.indices.edges.get().is_none() {
            for s in self.polygons() {
                bytes = bytes.saturating_add(size_of::<usize>());
                let n = s.vertex_count();
                if n > 16 {
                    bytes = bytes.saturating_add(128 + n.saturating_mul(96));
                }
            }
        }
        bytes
    }

    /// A subset of normalized shells still has disjoint interiors.
    pub fn select(&self, mut keep: impl FnMut(usize) -> bool) -> Self {
        let mut builder = RegionBuilder::default();
        for i in 0..self.len() {
            if keep(i) {
                builder.push(self.shape(i));
            }
        }
        Self {
            normalized: self.normalized,
            ..builder.finish()
        }
    }

    // Isolated rectangles are already canonical. Test closed boxes (including
    // corner contacts) before skipping the general arrangement.
    pub(crate) fn isolated_rects(&self, limits: ResourceLimits) -> Result<Option<Self>> {
        if self.len() < 2 || !self.arena.order.is_empty() {
            return Ok(None);
        }
        let n = self.len();
        limits.memory_for(n, 48)?;
        let mut v = self.arena.rects.clone();
        if n > 8192 {
            v.par_sort_unstable()
        } else {
            v.sort_unstable()
        }
        // A cut array can contain thousands of boxes in a single X
        // column. Sweep each sorted Y list once, merging only columns whose
        // X intervals overlap. Any contact uses the exact arrangement below.
        let mut columns = Vec::<(usize, usize, i32)>::new();
        let mut first = 0;
        let mut cost = 0;
        while first < n {
            let x = v[first].0[0];
            let mut end = first + 1;
            let mut right = v[first].0[2];
            while end < n && v[end].0[0] == x {
                if v[end].0[1] <= v[end - 1].0[3] {
                    return Ok(None);
                }
                right = right.max(v[end].0[2]);
                end += 1;
            }
            columns.retain(|&(_, _, r)| r >= x);
            for &(mut j, last, _) in &columns {
                cost += last - j + end - first;
                if cost > n.saturating_mul(12) {
                    // Irregular long rectangles can span many columns.
                    drop(columns);
                    let index = SpatialIndex::new(v.iter().map(|s| s.expand()));
                    if v.par_iter()
                        .enumerate()
                        .any(|(i, b)| index.any(b.expand(), |j| j < i))
                    {
                        return Ok(None);
                    }
                    return Ok(Some(Self::isolated(v)));
                }
                for b in &v[first..end] {
                    while j < last && (v[j].0[3] < b.0[1] || v[j].0[2] < x) {
                        j += 1;
                    }
                    if j == last {
                        break;
                    }
                    if v[j].0[1] <= b.0[3] {
                        return Ok(None);
                    }
                }
            }
            columns.push((first, end, right));
            first = end;
        }
        Ok(Some(Self::isolated(v)))
    }
    fn isolated(rects: Vec<SmallBox>) -> Self {
        Self {
            arena: Arc::new(RegionBuilder {
                rects,
                ..Default::default()
            }),
            normalized: true,
            indices: Arc::default(),
        }
    }
}
