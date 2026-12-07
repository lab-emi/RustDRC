use std::collections::BTreeMap;

use num_bigint::{BigInt, BigUint};
use num_rational::BigRational;
use num_traits::{One, Zero};
use serde::{Deserialize, Serialize};

use crate::checks::IndexedShape;
use crate::primitives::{big, cross, dot};
use crate::{BBox, Edge, Error, Measurement, Point, RadicalTerm, Result, Shape};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    #[default]
    Euclidean,
    Projection,
    Manhattan,
}

impl Metric {
    pub(crate) fn unit(self) -> &'static str {
        if self == Self::Manhattan {
            "dbu"
        } else {
            "dbu_squared"
        }
    }
    pub(crate) fn target(self, distance: i64) -> BigRational {
        let d = i128::from(distance);
        big(if self == Self::Manhattan { d } else { d * d })
    }
}

/// Exact perimeter as an integer term and a sum of square roots.
#[derive(Clone, Debug, Default)]
pub struct Perimeter {
    pub integer: i128,
    pub radicals: BTreeMap<u128, i128>,
}

impl Perimeter {
    pub fn add_shape(&mut self, shape: &Shape) {
        if let Some(bbox) = shape.as_rect() {
            self.integer += 2 * (i128::from(bbox.width()) + i128::from(bbox.height()));
        } else {
            for edge in shape.edges() {
                let (x, y) = edge.vector();
                let squared = edge.length_squared() as u128;
                let root = squared.isqrt();
                if root * root == squared {
                    self.integer += root as i128;
                } else if x.abs() == y.abs() {
                    *self.radicals.entry(2).or_default() += x.abs();
                } else {
                    *self.radicals.entry(squared).or_default() += 1;
                }
            }
        }
    }

    pub fn add_scaled(&mut self, other: Self, scale: i128) {
        self.integer += other.integer * scale;
        for (radicand, coefficient) in other.radicals {
            *self.radicals.entry(radicand).or_default() += coefficient * scale;
        }
    }

    pub fn is_zero(&self) -> bool {
        self.integer == 0 && self.radicals.is_empty()
    }

    pub fn comparison(
        &self,
        scale: &BigRational,
        bound: &BigRational,
    ) -> Result<std::cmp::Ordering> {
        let base = big(self.integer) * scale;
        if self.radicals.is_empty() || scale.is_zero() {
            return Ok(base.cmp(bound));
        }
        let target = (bound - base) / scale;
        // A nonempty sum of positive irrational square roots cannot equal a
        // rational. Integer square root gives rigorous enclosing intervals.
        for bits in [16usize, 32, 64, 128, 256, 512, 1024] {
            let den = BigInt::one() << bits;
            let mut lower = BigInt::zero();
            let mut upper = BigInt::zero();
            for (&n, &coefficient) in &self.radicals {
                let floor = BigInt::from((BigUint::from(n) << (2 * bits)).sqrt());
                lower += &floor * coefficient;
                upper += (floor + 1) * coefficient;
            }
            if BigRational::new(lower, den.clone()) >= target {
                return Ok(std::cmp::Ordering::Greater);
            }
            if BigRational::new(upper, den) <= target {
                return Ok(std::cmp::Ordering::Less);
            }
        }
        Err(Error::new(
            "geometry.radical_precision",
            "could not separate exact sidewall ratio from threshold",
        ))
    }

    pub fn measurement(&self, unit: &'static str, scale: &BigRational) -> Measurement {
        if self.radicals.is_empty() {
            return Measurement::big(unit, &(big(self.integer) * scale));
        }
        Measurement {
            unit,
            numerator: (scale.numer() * self.integer).to_string(),
            denominator: scale.denom().to_string(),
            radicals: self
                .radicals
                .iter()
                .map(|(radicand, coefficient)| RadicalTerm {
                    coefficient: (scale.numer() * coefficient).to_string(),
                    radicand: radicand.to_string(),
                })
                .collect(),
        }
    }
}

pub(crate) fn box_gaps(a: BBox, b: BBox) -> (i128, i128) {
    let x = (a.min.x.max(b.min.x) - a.max.x.min(b.max.x)).max(0);
    let y = (a.min.y.max(b.min.y) - a.max.y.min(b.max.y)).max(0);
    (i128::from(x), i128::from(y))
}

pub(crate) fn separation_indexed(
    a: &IndexedShape<'_>,
    b: &IndexedShape<'_>,
    metric: Metric,
    distance: i64,
    max: i128,
) -> Option<(BigRational, Vec<Edge>)> {
    let metric_value = |x, y| {
        if metric == Metric::Manhattan {
            x + y
        } else {
            x * x + y * y
        }
    };
    let sa = a.shape();
    let sb = b.shape();
    if metric != Metric::Projection && sa.as_rect().is_some() && sb.as_rect().is_some() {
        let (x, y) = box_gaps(sa.bbox(), sb.bbox());
        return Some((big(metric_value(x, y)), Vec::new()));
    }
    if a.touches(b) {
        return Some((big(0), Vec::new()));
    }
    let mut integer = None::<(i128, [Edge; 2])>;
    let mut general = None::<(BigRational, [Edge; 2])>;
    let query_a = sb.bbox().expanded(distance, distance);
    let mut consider = |x: Edge, y: Edge| {
        let (dx, dy) = box_gaps(x.bbox(), y.bbox());
        let lower = metric_value(dx, dy);
        if lower >= max || integer.is_some_and(|(best, _)| lower > best) {
            return;
        }
        if x.manhattan() && y.manhattan() {
            if metric == Metric::Projection && !orthogonal_projection(x, y) {
                return;
            }
            let candidate = (lower, sorted_pair(x, y));
            if integer.is_none_or(|old| candidate < old) {
                integer = Some(candidate);
            }
        } else if let Some(value) = edge_distance(x, y, metric) {
            let candidate = (value, sorted_pair(x, y));
            if general.as_ref().is_none_or(|old| &candidate < old) {
                general = Some(candidate);
            }
        }
    };
    if b.has_edge_index() {
        a.visit_edges(query_a, |x| {
            let query_b = x.bbox().expanded(distance, distance);
            b.visit_edges(query_b, |y| consider(x, y));
        });
    } else {
        let b_edges: Vec<Edge> = sb.edges();
        a.visit_edges(query_a, |x| {
            for &y in &b_edges {
                consider(x, y);
            }
        });
    }
    if let Some((n, edges)) = integer {
        let candidate = (big(n), edges);
        if general.as_ref().is_none_or(|old| &candidate < old) {
            general = Some(candidate);
        }
    }
    general.map(|(distance, edges)| (distance, Vec::from(edges)))
}

fn orthogonal_projection(a: Edge, b: Edge) -> bool {
    if a.horizontal() != b.horizontal() {
        return false;
    }
    let (a, b) = (a.bbox(), b.bbox());
    if a.width() != 0 {
        a.max.x.min(b.max.x) > a.min.x.max(b.min.x)
    } else {
        a.max.y.min(b.max.y) > a.min.y.max(b.min.y)
    }
}

fn sorted_pair(a: Edge, b: Edge) -> [Edge; 2] {
    let mut pair = [a.canonical(), b.canonical()];
    pair.sort_unstable();
    pair
}

pub(crate) fn edge_distance(a: Edge, b: Edge, metric: Metric) -> Option<BigRational> {
    if metric == Metric::Projection {
        let (d, _) = projection(a, b)?;
        return Some(d);
    }
    if a.manhattan() && b.manhattan() {
        let (x, y) = box_gaps(a.bbox(), b.bbox());
        return Some(big(if metric == Metric::Manhattan {
            x + y
        } else {
            x * x + y * y
        }));
    }
    if a.touches(b) {
        return Some(big(0));
    }
    [
        point_distance(a.start, b, metric),
        point_distance(a.end, b, metric),
        point_distance(b.start, a, metric),
        point_distance(b.end, a, metric),
    ]
    .into_iter()
    .min()
}

pub(crate) fn point_distance(p: Point, edge: Edge, metric: Metric) -> BigRational {
    let delta = edge.start.vector_to(p);
    let vector = edge.vector();
    if metric == Metric::Manhattan {
        let mut min = big(delta.0.abs() + delta.1.abs());
        let end = edge.end.vector_to(p);
        min = min.min(big(end.0.abs() + end.1.abs()));
        for (u, v, w, z) in [
            (delta.0, vector.0, delta.1, vector.1),
            (delta.1, vector.1, delta.0, vector.0),
        ] {
            if v != 0 {
                let t = big(u) / big(v);
                if t >= big(0) && t <= big(1) {
                    min = min.min((big(w) - t * big(z)).abs());
                }
            }
        }
        return min;
    }
    let dot_product = dot(delta, vector);
    let len = edge.length_squared();
    if dot_product <= 0 {
        return big(dot(delta, delta));
    }
    if dot_product >= len {
        let d = edge.end.vector_to(p);
        return big(dot(d, d));
    }
    squared_over(cross(vector, delta), len)
}

pub(crate) fn squared_over(n: i128, d: i128) -> BigRational {
    let n = BigInt::from(n);
    BigRational::new(&n * &n, d.into())
}

/// Perpendicular distance squared and overlapping projected run squared.
pub(crate) fn projection(a: Edge, b: Edge) -> Option<(BigRational, BigRational)> {
    let v = a.vector();
    if cross(v, b.vector()) != 0 {
        return None;
    }
    let u0 = dot(v, a.start.vector_to(b.start));
    let u1 = dot(v, a.start.vector_to(b.end));
    let len2 = a.length_squared();
    let overlap = u0.max(u1).min(len2) - u0.min(u1).max(0);
    if overlap <= 0 {
        return None;
    }
    Some((
        squared_over(a.side(b.start), len2),
        squared_over(overlap, len2),
    ))
}

use num_traits::Signed;
