use std::sync::Arc;

use num_rational::BigRational;
use num_traits::Zero;
use serde::{Serialize, Serializer};

use crate::{Error, Result};

// Leave headroom for exact cross products and accumulated shoelace sums.
pub const COORD_LIMIT: i64 = 1 << 44;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Point {
    pub x: i64,
    pub y: i64,
}

impl Point {
    pub const fn new(x: i64, y: i64) -> Self {
        Self { x, y }
    }

    pub fn checked(self) -> Result<Self> {
        if self.x.unsigned_abs() > COORD_LIMIT as u64 || self.y.unsigned_abs() > COORD_LIMIT as u64
        {
            return Err(Error::new(
                "geometry.coordinate_range",
                format!(
                    "coordinate ({}, {}) exceeds the exact arithmetic range",
                    self.x, self.y
                ),
            ));
        }
        Ok(self)
    }

    pub fn translated(self, x: i64, y: i64) -> Result<Self> {
        let component = |a: i64, b: i64| {
            a.checked_add(b)
                .ok_or_else(|| Error::new("geometry.coordinate_range", "translation overflow"))
        };
        Self::new(component(self.x, x)?, component(self.y, y)?).checked()
    }

    pub(crate) fn vector_to(self, other: Self) -> (i128, i128) {
        (
            i128::from(other.x) - i128::from(self.x),
            i128::from(other.y) - i128::from(self.y),
        )
    }
}

impl Serialize for Point {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        [self.x, self.y].serialize(serializer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BBox {
    pub min: Point,
    pub max: Point,
}

impl BBox {
    pub fn new(x0: i64, y0: i64, x1: i64, y1: i64) -> Self {
        Self::from_points(Point::new(x0, y0), Point::new(x1, y1))
    }

    pub fn from_points(a: Point, b: Point) -> Self {
        Self {
            min: Point::new(a.x.min(b.x), a.y.min(b.y)),
            max: Point::new(a.x.max(b.x), a.y.max(b.y)),
        }
    }

    pub fn bounds(points: impl IntoIterator<Item = Point>) -> Option<Self> {
        points
            .into_iter()
            .map(|p| Self { min: p, max: p })
            .reduce(Self::union)
    }

    pub fn width(self) -> i64 {
        self.max.x - self.min.x
    }
    pub fn height(self) -> i64 {
        self.max.y - self.min.y
    }
    pub fn area(self) -> i128 {
        i128::from(self.width()) * i128::from(self.height())
    }

    pub fn vertices(self) -> [Point; 4] {
        [
            self.min,
            Point::new(self.max.x, self.min.y),
            self.max,
            Point::new(self.min.x, self.max.y),
        ]
    }

    pub fn union(self, rhs: Self) -> Self {
        Self {
            min: Point::new(self.min.x.min(rhs.min.x), self.min.y.min(rhs.min.y)),
            max: Point::new(self.max.x.max(rhs.max.x), self.max.y.max(rhs.max.y)),
        }
    }

    pub fn intersection(self, rhs: Self) -> Option<Self> {
        let min = Point::new(self.min.x.max(rhs.min.x), self.min.y.max(rhs.min.y));
        let max = Point::new(self.max.x.min(rhs.max.x), self.max.y.min(rhs.max.y));
        (min.x <= max.x && min.y <= max.y).then_some(Self { min, max })
    }

    pub fn touches(self, rhs: Self) -> bool {
        self.intersection(rhs).is_some()
    }

    pub fn contains(self, rhs: Self) -> bool {
        self.min.x <= rhs.min.x
            && self.min.y <= rhs.min.y
            && self.max.x >= rhs.max.x
            && self.max.y >= rhs.max.y
    }

    /// Broad-phase query expansion. Saturation adds no shapes outside the DBU domain.
    pub fn expanded(self, dx: i64, dy: i64) -> Self {
        Self {
            min: Point::new(self.min.x.saturating_sub(dx), self.min.y.saturating_sub(dy)),
            max: Point::new(self.max.x.saturating_add(dx), self.max.y.saturating_add(dy)),
        }
    }

    pub fn translated(self, x: i64, y: i64) -> Result<Self> {
        Ok(Self {
            min: self.min.translated(x, y)?,
            max: self.max.translated(x, y)?,
        })
    }
}

impl Serialize for BBox {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        [self.min.x, self.min.y, self.max.x, self.max.y].serialize(serializer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Edge {
    pub start: Point,
    pub end: Point,
}

impl Edge {
    pub const fn new(start: Point, end: Point) -> Self {
        Self { start, end }
    }
    pub fn bbox(self) -> BBox {
        BBox::from_points(self.start, self.end)
    }
    pub fn horizontal(self) -> bool {
        self.start.y == self.end.y
    }
    pub fn vertical(self) -> bool {
        self.start.x == self.end.x
    }
    pub fn manhattan(self) -> bool {
        self.horizontal() || self.vertical()
    }
    pub fn canonical(self) -> Self {
        if self.start <= self.end {
            self
        } else {
            Self::new(self.end, self.start)
        }
    }
    pub(crate) fn vector(self) -> (i128, i128) {
        self.start.vector_to(self.end)
    }
    pub fn length_squared(self) -> i128 {
        dot(self.vector(), self.vector())
    }
    pub fn side(self, p: Point) -> i128 {
        cross(self.vector(), self.start.vector_to(p))
    }

    pub fn touches(self, rhs: Self) -> bool {
        if !self.bbox().touches(rhs.bbox()) {
            return false;
        }
        let a = self.side(rhs.start);
        let b = self.side(rhs.end);
        let c = rhs.side(self.start);
        let d = rhs.side(self.end);
        straddles(a, b) && straddles(c, d)
    }

    pub fn translated(self, x: i64, y: i64) -> Result<Self> {
        Ok(Self::new(
            self.start.translated(x, y)?,
            self.end.translated(x, y)?,
        ))
    }
}

impl Serialize for Edge {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        [self.start, self.end].serialize(serializer)
    }
}

fn straddles(a: i128, b: i128) -> bool {
    a == 0 || b == 0 || a.signum() != b.signum()
}

pub(crate) fn cross(a: (i128, i128), b: (i128, i128)) -> i128 {
    a.0 * b.1 - a.1 * b.0
}
pub(crate) fn dot(a: (i128, i128), b: (i128, i128)) -> i128 {
    a.0 * b.0 + a.1 * b.1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    Convex,
    Concave,
    Straight,
}

pub(crate) fn corner(a: Point, b: Point, c: Point) -> Corner {
    match cross(a.vector_to(b), b.vector_to(c)).cmp(&0) {
        std::cmp::Ordering::Greater => Corner::Convex,
        std::cmp::Ordering::Less => Corner::Concave,
        std::cmp::Ordering::Equal => Corner::Straight,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Shape {
    bbox: BBox,
    // Rectangles need no allocation. Polygon shells are CCW and holes CW.
    rings: Option<Arc<[Box<[Point]>]>>,
}

impl Shape {
    pub(crate) fn from_valid_rect(bbox: BBox) -> Self {
        Self { bbox, rings: None }
    }
    pub(crate) fn heap_bytes(&self) -> usize {
        self.rings.as_ref().map_or(0, |rings| {
            2 * size_of::<usize>()
                + size_of_val(rings.as_ref())
                + self.vertex_count() * size_of::<Point>()
        })
    }
    pub fn rectangle(bbox: BBox) -> Result<Self> {
        bbox.min.checked()?;
        bbox.max.checked()?;
        if bbox.width() <= 0 || bbox.height() <= 0 {
            return Err(Error::new(
                "geometry.degenerate",
                "rectangle has zero or negative extent",
            ));
        }
        Ok(Self { bbox, rings: None })
    }

    pub fn polygon(outline: Vec<Point>, holes: Vec<Vec<Point>>) -> Result<Self> {
        let outline = prepare_ring(outline, true)?;
        let bbox = BBox::bounds(outline.iter().copied())
            .ok_or_else(|| Error::new("geometry.degenerate", "empty polygon"))?;
        if holes.is_empty()
            && outline.len() == 4
            && outline.iter().all(|p| bbox.vertices().contains(p))
            && signed_area2(&outline) == bbox.area() * 2
        {
            return Self::rectangle(bbox);
        }
        let mut rings = vec![outline];
        for hole in holes {
            rings.push(prepare_ring(hole, false)?);
        }
        rings[1..].sort_unstable();
        Ok(Self {
            bbox,
            rings: Some(rings.into_iter().map(Vec::into_boxed_slice).collect()),
        })
    }

    pub fn bbox(&self) -> BBox {
        self.bbox
    }
    pub fn as_rect(&self) -> Option<BBox> {
        self.rings.is_none().then_some(self.bbox)
    }
    pub fn vertex_count(&self) -> usize {
        self.rings
            .as_ref()
            .map_or(4, |rings| rings.iter().map(|r| r.len()).sum())
    }

    pub fn visit_rings(&self, mut visit: impl FnMut(&[Point])) {
        if let Some(rings) = &self.rings {
            for ring in rings.iter() {
                visit(ring);
            }
        } else {
            visit(&self.bbox.vertices());
        }
    }

    pub(crate) fn any_edge(&self, mut predicate: impl FnMut(Edge) -> bool) -> bool {
        if let Some(rings) = &self.rings {
            rings
                .iter()
                .any(|ring| ring_edges(ring).any(&mut predicate))
        } else {
            ring_edges(&self.bbox.vertices()).any(predicate)
        }
    }

    pub(crate) fn first_vertex(&self) -> Point {
        self.rings
            .as_ref()
            .map_or(self.bbox.min, |rings| rings[0][0])
    }

    pub fn edges(&self) -> Vec<Edge> {
        let mut edges = Vec::with_capacity(self.vertex_count());
        self.visit_rings(|ring| edges.extend(ring_edges(ring)));
        edges
    }

    pub fn manhattan(&self) -> bool {
        let mut manhattan = true;
        self.visit_rings(|ring| manhattan &= ring_edges(ring).all(Edge::manhattan));
        manhattan
    }

    pub fn area2(&self) -> i128 {
        self.rings.as_ref().map_or_else(
            || 2 * self.bbox.area(),
            |rings| rings.iter().map(|r| signed_area2(r)).sum(),
        )
    }

    pub fn holes(&self) -> impl Iterator<Item = &[Point]> {
        self.rings
            .iter()
            .flat_map(|rings| rings.iter().skip(1).map(AsRef::as_ref))
    }

    pub fn map(&self, mut transform: impl FnMut(Point) -> Result<Point>) -> Result<Self> {
        if self.rings.is_none() {
            let a = transform(self.bbox.min)?;
            let b = transform(self.bbox.max)?;
            return Self::rectangle(BBox::from_points(a, b));
        }
        let mut mapped = Vec::new();
        self.visit_rings(|ring| {
            mapped.push(
                ring.iter()
                    .copied()
                    .map(&mut transform)
                    .collect::<Result<Vec<_>>>(),
            )
        });
        let mut mapped = mapped.into_iter();
        let outline = mapped
            .next()
            .ok_or_else(|| Error::new("geometry.degenerate", "empty polygon"))??;
        Self::polygon(outline, mapped.collect::<Result<_>>()?)
    }

    pub(crate) fn contains_twice(&self, x: i128, y: i128) -> bool {
        let min_x2 = 2 * i128::from(self.bbox.min.x);
        let max_x2 = 2 * i128::from(self.bbox.max.x);
        let min_y2 = 2 * i128::from(self.bbox.min.y);
        let max_y2 = 2 * i128::from(self.bbox.max.y);
        if x < min_x2 || x >= max_x2 || y < min_y2 || y >= max_y2 {
            return false;
        }
        if self.rings.is_none() {
            return true;
        }
        let mut winding = 0i64;
        self.visit_rings(|ring| {
            for e in ring_edges(ring) {
                let (ay, by) = (i128::from(e.start.y) * 2, i128::from(e.end.y) * 2);
                if ay <= y && y < by {
                    if cross(e.vector(), (x - 2 * i128::from(e.start.x), y - ay)) > 0 {
                        winding += 1;
                    }
                } else if by <= y
                    && y < ay
                    && cross(e.vector(), (x - 2 * i128::from(e.start.x), y - ay)) < 0
                {
                    winding -= 1;
                }
            }
        });
        winding != 0
    }

    pub(crate) fn contains_rational(&self, point: &(BigRational, BigRational)) -> bool {
        let mut winding = 0i64;
        self.visit_rings(|ring| {
            for edge in ring_edges(ring) {
                let offset = (&point.0 - big(edge.start.x), &point.1 - big(edge.start.y));
                let (dx, dy) = edge.vector();
                let side = &offset.1 * big(dx) - &offset.0 * big(dy);
                let ay = offset.1 >= BigRational::zero();
                let by = point.1 >= big(edge.end.y);
                if ay && !by && side > BigRational::zero() {
                    winding += 1;
                }
                if by && !ay && side < BigRational::zero() {
                    winding -= 1;
                }
            }
        });
        winding != 0
    }

    pub fn touches(&self, other: &Self) -> bool {
        if !self.bbox.touches(other.bbox) {
            return false;
        }
        if self.as_rect().is_some() && other.as_rect().is_some() {
            return true;
        }
        let a = self.first_vertex();
        let b = other.first_vertex();
        self.any_edge(|edge| other.any_edge(|test| edge.touches(test)))
            || self.contains_twice(2 * i128::from(b.x), 2 * i128::from(b.y))
            || other.contains_twice(2 * i128::from(a.x), 2 * i128::from(a.y))
    }
}

pub(crate) fn big(value: impl Into<num_bigint::BigInt>) -> BigRational {
    BigRational::from_integer(value.into())
}

pub(crate) fn ring_edges(ring: &[Point]) -> impl Iterator<Item = Edge> + '_ {
    ring.iter()
        .zip(ring.iter().cycle().skip(1))
        .map(|(&a, &b)| Edge::new(a, b))
}

pub(crate) fn signed_area2(ring: &[Point]) -> i128 {
    ring_edges(ring)
        .map(|e| {
            i128::from(e.start.x) * i128::from(e.end.y)
                - i128::from(e.start.y) * i128::from(e.end.x)
        })
        .sum()
}

fn prepare_ring(mut ring: Vec<Point>, ccw: bool) -> Result<Vec<Point>> {
    for point in &ring {
        point.checked()?;
    }
    ring.dedup();
    if ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
    let area2 = signed_area2(&ring);
    if ring.len() < 3 || area2 == 0 {
        return Err(Error::new(
            "geometry.degenerate",
            "polygon ring has zero area",
        ));
    }
    if (area2 > 0) != ccw {
        ring.reverse();
    }
    if let Some((start, _)) = ring.iter().enumerate().min_by_key(|(_, p)| *p) {
        ring.rotate_left(start);
    }
    Ok(ring)
}
