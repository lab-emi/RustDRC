use crate::{BBox, Point, Result};

const LEAF_LEN: usize = 12;
const PAR_SPLIT_MIN: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SmallBox(pub [i32; 4]);

impl SmallBox {
    #[inline]
    pub(crate) fn pack(b: BBox) -> Option<Self> {
        Some(Self([
            b.min.x.try_into().ok()?,
            b.min.y.try_into().ok()?,
            b.max.x.try_into().ok()?,
            b.max.y.try_into().ok()?,
        ]))
    }

    #[inline]
    pub(crate) fn expand(self) -> BBox {
        let [x, y, r, t] = self.0.map(i64::from);
        BBox {
            min: Point::new(x, y),
            max: Point::new(r, t),
        }
    }
}

trait Bounds: Copy + Send + Sync {
    fn full(self) -> BBox;
    fn union(self, other: Self) -> Self;
    fn intersects(self, query: BBox) -> bool {
        self.full().touches(query)
    }
}

impl Bounds for SmallBox {
    fn full(self) -> BBox {
        self.expand()
    }
    fn union(self, other: Self) -> Self {
        let [a, b, c, d] = self.0;
        let [x, y, r, t] = other.0;
        Self([a.min(x), b.min(y), c.max(r), d.max(t)])
    }
}
impl Bounds for BBox {
    fn full(self) -> BBox {
        self
    }
    fn union(self, other: Self) -> Self {
        self.union(other)
    }
}

/// Balanced BVH with implicit child indices. The tree always bisects the
/// item slice, so neither nodes nor leaves need pointers or range fields.
#[derive(Debug)]
struct Tree<B, I> {
    items: Vec<(B, I)>,
    nodes: Vec<B>,
}

#[derive(Debug)]
enum Storage {
    Compact(Tree<SmallBox, u32>),
    Wide(Tree<BBox, usize>),
}
#[derive(Debug)]
pub struct SpatialIndex(Storage);

impl SpatialIndex {
    pub fn new(bounds: impl IntoIterator<Item = BBox>) -> Self {
        Self::build(bounds, true)
    }

    // A Rayon join inside a OnceLock initializer can steal another task
    // waiting on the same lock. Shared lazy initialization must not yield.
    pub(crate) fn serial(bounds: impl IntoIterator<Item = BBox>) -> Self {
        Self::build(bounds, false)
    }

    fn build(bounds: impl IntoIterator<Item = BBox>, parallel: bool) -> Self {
        let mut input = bounds.into_iter().enumerate();
        let mut items = Vec::with_capacity(input.size_hint().0);
        while let Some((i, b)) = input.next() {
            if let (Some(s), Ok(id)) = (SmallBox::pack(b), u32::try_from(i)) {
                items.push((s, id));
            } else {
                let mut wide = Vec::with_capacity(i + 1 + input.size_hint().0);
                wide.extend(items.into_iter().map(|(s, id)| (s.expand(), id as usize)));
                wide.push((b, i));
                wide.extend(input.map(|(i, b)| (b, i)));
                return Self(Storage::Wide(Tree::new(wide, parallel)));
            }
        }
        Self(Storage::Compact(Tree::new(items, parallel)))
    }

    /// First vertical edge strictly to the right in a Manhattan boundary
    /// tree. Half-open Y intervals count a vertex exactly once.
    pub(crate) fn first_vertical(&self, x: i64, y: i64) -> Option<usize> {
        match &self.0 {
            Storage::Compact(t) => t.first_vertical(x, y).map(|id| id as usize),
            Storage::Wide(t) => t.first_vertical(x, y),
        }
    }

    /// Number of closed boxes intersecting the window. Fully contained
    /// subtrees need no leaf visits when estimating work for a tile.
    pub fn count(&self, window: BBox) -> usize {
        match &self.0 {
            Storage::Compact(t) => Tree::count(&t.nodes, &t.items, window),
            Storage::Wide(t) => Tree::count(&t.nodes, &t.items, window),
        }
    }

    pub fn bytes(&self) -> usize {
        match &self.0 {
            Storage::Compact(t) => t.bytes(),
            Storage::Wide(t) => t.bytes(),
        }
    }

    #[inline]
    pub fn any(&self, query: BBox, predicate: impl FnMut(usize) -> bool) -> bool {
        self.any_filtered(query, |_| true, predicate)
    }

    /// Reject an entire subtree only if its closed bounds cannot contain
    /// any hit. Leaves still use the caller's exact per-item predicate.
    #[inline]
    pub(crate) fn any_filtered(
        &self,
        query: BBox,
        overlaps: impl Fn(BBox) -> bool,
        mut predicate: impl FnMut(usize) -> bool,
    ) -> bool {
        match &self.0 {
            Storage::Compact(t) => t.any(query, &overlaps, &mut |i| predicate(i as usize)),
            Storage::Wide(t) => t.any(query, &overlaps, &mut predicate),
        }
    }

    #[inline]
    pub fn visit(&self, query: BBox, mut visit: impl FnMut(usize) -> Result<()>) -> Result<()> {
        let mut status = Ok(());
        self.any(query, |i| {
            status = visit(i);
            status.is_err()
        });
        status
    }
}

impl<B: Bounds, I: Copy + Ord + Send + Sync> Tree<B, I> {
    fn new(mut items: Vec<(B, I)>, parallel: bool) -> Self {
        let mut nodes = Vec::new();
        if let Some(&(first, _)) = items.first() {
            let leaves = items.len().div_ceil(LEAF_LEN).next_power_of_two();
            // The median split yields at most LEAF_LEN items in each leaf.
            nodes.resize(2 * leaves - 1, first);
            Self::build(&mut items, &mut nodes, parallel);
        }
        Self { items, nodes }
    }
    fn bytes(&self) -> usize {
        self.items.capacity() * size_of::<(B, I)>() + self.nodes.capacity() * size_of::<B>()
    }
    fn build(items: &mut [(B, I)], nodes: &mut [B], parallel: bool) {
        let b = items[1..].iter().fold(items[0].0, |acc, i| acc.union(i.0));
        nodes[0] = b;
        if nodes.len() == 1 {
            return;
        }
        let x_axis = b.full().width() >= b.full().height();
        let mid = items.len() / 2;
        items.select_nth_unstable_by_key(mid, |(b, id)| {
            let b = b.full();
            let x = b.min.x + b.max.x;
            let y = b.min.y + b.max.y;
            if x_axis { (x, y, *id) } else { (y, x, *id) }
        });
        let (a, b) = items.split_at_mut(mid);
        let half = nodes.len() / 2;
        let (l, r) = nodes[1..].split_at_mut(half);
        if parallel && mid >= PAR_SPLIT_MIN / 2 {
            rayon::join(
                || Self::build(a, l, parallel),
                || Self::build(b, r, parallel),
            );
        } else {
            Self::build(a, l, parallel);
            Self::build(b, r, parallel);
        }
    }

    fn any(
        &self,
        q: BBox,
        overlaps: &impl Fn(BBox) -> bool,
        f: &mut impl FnMut(I) -> bool,
    ) -> bool {
        !self.nodes.is_empty() && Self::search(&self.nodes, &self.items, q, overlaps, f)
    }
    fn first_vertical(&self, x: i64, y: i64) -> Option<I> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut hit = (i64::MAX, None);
        Self::ray(&self.nodes, &self.items, x, y, &mut hit);
        hit.1
    }

    fn ray(nodes: &[B], items: &[(B, I)], x: i64, y: i64, hit: &mut (i64, Option<I>)) {
        let b = nodes[0].full();
        if b.max.x <= x || b.min.x >= hit.0 || b.min.y > y || b.max.y <= y {
            return;
        }
        if nodes.len() == 1 {
            for &(bounds, id) in items {
                let b = bounds.full();
                if b.min.y <= y && y < b.max.y && x < b.min.x && b.min.x < hit.0 {
                    *hit = (b.min.x, Some(id));
                }
            }
            return;
        }
        let (l, r) = nodes[1..].split_at(nodes.len() / 2);
        let (a, b) = items.split_at(items.len() / 2);
        if l[0].full().min.x <= r[0].full().min.x {
            Self::ray(l, a, x, y, hit);
            Self::ray(r, b, x, y, hit);
        } else {
            Self::ray(r, b, x, y, hit);
            Self::ray(l, a, x, y, hit);
        }
    }

    fn count(nodes: &[B], items: &[(B, I)], w: BBox) -> usize {
        if nodes.is_empty() || !nodes[0].intersects(w) {
            return 0;
        }
        if w.contains(nodes[0].full()) {
            return items.len();
        }
        if nodes.len() == 1 {
            return items.iter().filter(|(b, _)| b.intersects(w)).count();
        }
        let (l, r) = nodes[1..].split_at(nodes.len() / 2);
        let (a, b) = items.split_at(items.len() / 2);
        Self::count(l, a, w) + Self::count(r, b, w)
    }

    fn search(
        nodes: &[B],
        items: &[(B, I)],
        q: BBox,
        overlaps: &impl Fn(BBox) -> bool,
        f: &mut impl FnMut(I) -> bool,
    ) -> bool {
        if !nodes[0].intersects(q) || !overlaps(nodes[0].full()) {
            return false;
        }
        if nodes.len() == 1 {
            return items.iter().any(|&(b, i)| b.intersects(q) && f(i));
        }
        let (l, r) = nodes[1..].split_at(nodes.len() / 2);
        let (a, b) = items.split_at(items.len() / 2);
        Self::search(l, a, q, overlaps, f) || Self::search(r, b, q, overlaps, f)
    }
}

pub struct DisjointSet {
    parent: Vec<usize>,
    size: Vec<usize>,
}

impl DisjointSet {
    pub fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
            size: vec![1; len],
        }
    }

    pub fn root(&mut self, mut i: usize) -> usize {
        while self.parent[i] != i {
            self.parent[i] = self.parent[self.parent[i]];
            i = self.parent[i];
        }
        i
    }

    /// Returns the retained root and the absorbed root if a merge took place.
    pub fn union(&mut self, i: usize, j: usize) -> Option<(usize, usize)> {
        let (mut a, mut b) = (self.root(i), self.root(j));
        if a == b {
            return None;
        }
        if (self.size[a], std::cmp::Reverse(a)) < (self.size[b], std::cmp::Reverse(b)) {
            std::mem::swap(&mut a, &mut b);
        }
        self.parent[b] = a;
        self.size[a] += self.size[b];
        Some((a, b))
    }
}
