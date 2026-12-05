use crate::{BBox, Result};

const LEAF_LEN: usize = 12;

/// Deterministic packed bounding-volume hierarchy.
pub struct SpatialIndex {
    items: Vec<(BBox, usize)>,
    nodes: Vec<Node>,
}

struct Node {
    bbox: BBox,
    kind: NodeKind,
}

enum NodeKind {
    Leaf(std::ops::Range<usize>),
    Branch { left: usize, right: usize },
}

impl SpatialIndex {
    pub fn new(bounds: impl IntoIterator<Item = BBox>) -> Self {
        let mut items: Vec<_> = bounds
            .into_iter()
            .enumerate()
            .map(|(i, b)| (b, i))
            .collect();
        let mut nodes = Vec::with_capacity(items.len().div_ceil(LEAF_LEN) * 4);
        if !items.is_empty() {
            build(&mut items, 0, &mut nodes);
        }
        Self { items, nodes }
    }

    pub fn any(&self, query: BBox, mut predicate: impl FnMut(usize) -> bool) -> bool {
        !self.nodes.is_empty() && self.any_node(0, query, &mut predicate)
    }

    fn any_node(&self, i: usize, query: BBox, predicate: &mut impl FnMut(usize) -> bool) -> bool {
        let node = &self.nodes[i];
        if !node.bbox.touches(query) {
            return false;
        }
        match &node.kind {
            NodeKind::Leaf(range) => self.items[range.clone()]
                .iter()
                .any(|&(bbox, id)| bbox.touches(query) && predicate(id)),
            NodeKind::Branch { left, right } => {
                self.any_node(*left, query, predicate) || self.any_node(*right, query, predicate)
            }
        }
    }

    pub fn visit(&self, query: BBox, mut visit: impl FnMut(usize) -> Result<()>) -> Result<()> {
        if !self.nodes.is_empty() {
            self.visit_node(0, query, &mut visit)?;
        }
        Ok(())
    }

    fn visit_node(
        &self,
        index: usize,
        query: BBox,
        visit: &mut impl FnMut(usize) -> Result<()>,
    ) -> Result<()> {
        let node = &self.nodes[index];
        if !node.bbox.touches(query) {
            return Ok(());
        }
        match &node.kind {
            NodeKind::Leaf(range) => {
                for &(bbox, id) in &self.items[range.clone()] {
                    if bbox.touches(query) {
                        visit(id)?;
                    }
                }
            }
            NodeKind::Branch { left, right } => {
                self.visit_node(*left, query, visit)?;
                self.visit_node(*right, query, visit)?;
            }
        }
        Ok(())
    }
}

fn build(items: &mut [(BBox, usize)], offset: usize, nodes: &mut Vec<Node>) -> usize {
    let bbox = items
        .iter()
        .skip(1)
        .fold(items[0].0, |acc, item| acc.union(item.0));
    let index = nodes.len();
    nodes.push(Node {
        bbox,
        kind: NodeKind::Leaf(offset..offset + items.len()),
    });
    if items.len() > LEAF_LEN {
        let mid = items.len() / 2;
        let x_axis = bbox.width() >= bbox.height();
        items.select_nth_unstable_by_key(mid, |(b, id)| {
            if x_axis {
                (b.min.x + b.max.x, b.min.y + b.max.y, *id)
            } else {
                (b.min.y + b.max.y, b.min.x + b.max.x, *id)
            }
        });
        let (left, right) = items.split_at_mut(mid);
        let left = build(left, offset, nodes);
        let right = build(right, offset + mid, nodes);
        nodes[index].kind = NodeKind::Branch { left, right };
    }
    index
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
