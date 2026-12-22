use num_rational::BigRational;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::distance::{box_gaps, edge_distance, projection, separation_indexed, squared_over};
use crate::primitives::{big, corner, cross, dot, ring_edges};
use crate::{
    BBox, Boolean, Corner, Edge, Error, Finding, Measurement, Metric, Point, Region,
    ResourceLimits, Result, Shape, SpatialIndex,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SameNetMode {
    #[default]
    Any,
    SameNet,
    DifferentNets,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WellSide {
    Inside,
    Outside,
}

struct Findings {
    limits: ResourceLimits,
    items: Vec<Finding>,
}

impl Findings {
    fn new(limits: ResourceLimits) -> Self {
        Self {
            limits,
            items: Vec::new(),
        }
    }

    fn push(&mut self, item: Finding) -> Result<()> {
        self.limits.violations(self.items.len() + 1)?;
        self.limits.memory_for(self.items.len() + 1, 512)?;
        self.items.push(item);
        Ok(())
    }
}

fn measurement(unit: &'static str, value: impl Into<num_bigint::BigInt>) -> Measurement {
    Measurement::big(unit, &big(value))
}

fn distance_finding(
    bbox: BBox,
    edges: Vec<Edge>,
    metric: Metric,
    actual: &BigRational,
    required: &BigRational,
) -> Finding {
    Finding::new(
        bbox,
        edges,
        Some(Measurement::big(metric.unit(), actual)),
        Measurement::big(metric.unit(), required),
    )
}

/// Run on the filled, normalized shapes so shared edges cannot become width markers.
pub fn check_min_width(
    region: &Region,
    min_width_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    check_min_width_from(region, min_width_dbu, 0, limits)
}

/// The leading complete shells already had their unary checks in the tile.
pub fn check_min_width_from(
    region: &Region,
    min_width_dbu: i64,
    first: usize,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let target2 = Metric::Euclidean.target(min_width_dbu);
    limits.memory(region.index_reserve(false, true))?;
    let polygons = PolygonIndex::new(region);
    let check_one = |i| -> Result<Vec<Finding>> {
        if let Some(rect) = region.rect(i) {
            let width = rect.width().min(rect.height());
            if width < min_width_dbu {
                return Ok(vec![Finding::new(
                    rect,
                    Vec::new(),
                    Some(measurement("dbu", width)),
                    measurement("dbu", min_width_dbu),
                )]);
            }
            return Ok(Vec::new());
        }
        boundary_gaps_vec(
            polygons.get(i).expect("polygon"),
            min_width_dbu,
            true,
            &target2,
        )
    };
    let batches: Result<Vec<_>> = (0..region.len().div_ceil(1024))
        .into_par_iter()
        .map(|k| {
            let mut batch = Vec::new();
            for i in (k * 1024).max(first)..region.len().min((k + 1) * 1024) {
                batch.extend(check_one(i)?);
            }
            Ok(batch)
        })
        .collect();
    for batch in batches? {
        for f in batch {
            findings.push(f)?;
        }
    }
    Ok(findings.items)
}

pub fn check_notch(
    region: &Region,
    min_notch_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    check_notch_from(region, min_notch_dbu, 0, limits)
}

pub fn check_notch_from(
    region: &Region,
    min_notch_dbu: i64,
    first: usize,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let target2 = Metric::Euclidean.target(min_notch_dbu);
    limits.memory(region.index_reserve(false, true))?;
    let polygons = PolygonIndex::new(region);
    let non_rects = region.polygons();
    let skip = if first == 0 || non_rects.is_empty() {
        0
    } else {
        (first..region.len())
            .find_map(|i| region.polygon_index(i))
            .unwrap_or(non_rects.len())
    };
    if non_rects.len() >= 32 {
        let batches: Result<Vec<Vec<Finding>>> = non_rects
            .par_iter()
            .enumerate()
            .skip(skip)
            .map(|(i, _)| boundary_gaps_vec(polygons.polygon(i), min_notch_dbu, false, &target2))
            .collect();
        for batch in batches? {
            for f in batch {
                findings.push(f)?;
            }
        }
    } else {
        for i in skip..non_rects.len() {
            for f in boundary_gaps_vec(polygons.polygon(i), min_notch_dbu, false, &target2)? {
                findings.push(f)?;
            }
        }
    }
    Ok(findings.items)
}

fn boundary_gaps_vec(
    indexed: IndexedShape<'_>,
    gap: i64,
    inside: bool,
    target2_rat: &BigRational,
) -> Result<Vec<Finding>> {
    let shape = indexed.shape();
    let owned_edges;
    let owned_index;
    let (edges, index): (&[Edge], &SpatialIndex) =
        if let Some((e, idx, _)) = indexed.edge_index.as_deref() {
            (e.as_slice(), idx)
        } else {
            owned_edges = shape.edges();
            owned_index = SpatialIndex::new(owned_edges.iter().map(|e| e.bbox()));
            (&owned_edges, &owned_index)
        };
    let manhattan = edges.iter().all(|edge| edge.manhattan());
    let target2 = i128::from(gap) * i128::from(gap);
    let target = big(target2);
    let eval_edge = |i: usize, a: Edge| -> Result<Vec<Finding>> {
        let mut local = Vec::new();
        index.visit(a.bbox().expanded(gap, gap), |j| {
            if j <= i {
                return Ok(());
            }
            let b = edges[j];
            if dot(a.vector(), b.vector()) >= 0 {
                return Ok(());
            }
            if manhattan {
                if let Some((d, lo, hi)) = orthogonal_gap(a, b, inside)
                    && i128::from(d).pow(2) < target2
                    && visible_orthogonal_chord(&indexed, edges, index, a, b, lo, hi, inside)
                {
                    local.push(distance_finding(
                        a.bbox().union(b.bbox()),
                        vec![a, b],
                        Metric::Euclidean,
                        &big(i128::from(d).pow(2)),
                        target2_rat,
                    ));
                }
            } else if crate::primitives::cross(a.vector(), b.vector()) == 0 {
                if let Some((d, _)) = projection(a, b)
                    && d < target
                    && d > big(0)
                    && (a.side(b.start) > 0) == inside
                    && visible_parallel_chord(shape, edges, a, b, inside)
                {
                    local.push(distance_finding(
                        a.bbox().union(b.bbox()),
                        vec![a, b],
                        Metric::Euclidean,
                        &d,
                        target2_rat,
                    ));
                }
            } else if a.end == b.start || b.end == a.start {
                let turn = if a.end == b.start {
                    corner(a.start, a.end, b.end)
                } else {
                    corner(b.start, b.end, a.end)
                };
                if (inside && turn == Corner::Convex) || (!inside && turn == Corner::Concave) {
                    local.push(distance_finding(
                        a.bbox().union(b.bbox()),
                        vec![a, b],
                        Metric::Euclidean,
                        &big(0),
                        target2_rat,
                    ));
                }
            } else if let Some(d) = visible_nonparallel_gap(shape, edges, a, b, inside, &target) {
                local.push(distance_finding(
                    a.bbox().union(b.bbox()),
                    vec![a, b],
                    Metric::Euclidean,
                    &d,
                    target2_rat,
                ));
            }
            Ok(())
        })?;
        Ok(local)
    };
    if edges.len() >= 256 {
        let batches: Result<Vec<Vec<Finding>>> = edges
            .par_chunks(256)
            .enumerate()
            .map(|(chunk_idx, chunk)| {
                let base = chunk_idx * 256;
                let mut local = Vec::new();
                for (k, &a) in chunk.iter().enumerate() {
                    local.extend(eval_edge(base + k, a)?);
                }
                Ok(local)
            })
            .collect();
        Ok(batches?.into_iter().flatten().collect())
    } else {
        let mut out = Vec::new();
        for (i, &a) in edges.iter().enumerate() {
            out.extend(eval_edge(i, a)?);
        }
        Ok(out)
    }
}

fn orthogonal_gap(a: Edge, b: Edge, inside: bool) -> Option<(i64, i64, i64)> {
    if a.horizontal() != b.horizontal() || dot(a.vector(), b.vector()) >= 0 {
        return None;
    }
    let side = a.side(b.start);
    if side == 0 || (side > 0) != inside {
        return None;
    }
    let x = a.bbox();
    let y = b.bbox();
    let (d, lo, hi) = if a.horizontal() {
        (
            (a.start.y - b.start.y).abs(),
            x.min.x.max(y.min.x),
            x.max.x.min(y.max.x),
        )
    } else {
        (
            (a.start.x - b.start.x).abs(),
            x.min.y.max(y.min.y),
            x.max.y.min(y.max.y),
        )
    };
    (hi > lo).then_some((d, lo, hi))
}

#[allow(clippy::too_many_arguments)]
fn visible_orthogonal_chord(
    indexed: &IndexedShape<'_>,
    edges: &[Edge],
    index: &SpatialIndex,
    a: Edge,
    b: Edge,
    lo: i64,
    hi: i64,
    inside: bool,
) -> bool {
    let horizontal = a.horizontal();
    let normal = |p: Point| if horizontal { p.y } else { p.x };
    let tangent = |p: Point| if horizontal { p.x } else { p.y };
    let (p0, p1) = (
        normal(a.start).min(normal(b.start)),
        normal(a.start).max(normal(b.start)),
    );
    let fixed2 = i128::from(p0) + i128::from(p1);
    let query = if horizontal {
        BBox::new(lo, p0, hi, p1)
    } else {
        BBox::new(p0, lo, p1, hi)
    };
    let mut blockers = Vec::new();
    let _ = index.visit(query, |k| {
        let e = edges[k];
        if e == a || e == b {
            return Ok(());
        }
        let (n0, n1) = (normal(e.start), normal(e.end));
        if n0.max(n1) <= p0 || n0.min(n1) >= p1 {
            return Ok(());
        }
        let (t0, t1) = (tangent(e.start), tangent(e.end));
        let (l, r) = (t0.min(t1).max(lo), t0.max(t1).min(hi));
        if l <= r {
            blockers.push((l, r));
        }
        Ok(())
    });
    blockers.sort_unstable();
    let test = |l, r| {
        let u = i128::from(l) + i128::from(r);
        let (x, y) = if horizontal { (u, fixed2) } else { (fixed2, u) };
        indexed.contains_twice(x, y) == inside
    };
    let mut cursor = lo;
    for (l, r) in blockers {
        if l > cursor && test(cursor, l) {
            return true;
        }
        cursor = cursor.max(r);
    }
    cursor < hi && test(cursor, hi)
}

type ExactPoint = (BigRational, BigRational);

fn visible_parallel_chord(shape: &Shape, edges: &[Edge], a: Edge, b: Edge, inside: bool) -> bool {
    let v = a.vector();
    let len = a.length_squared();
    let project = |p| dot(v, a.start.vector_to(p));
    let p0 = project(b.start);
    let p1 = project(b.end);
    let lo = big(p0.min(p1).max(0));
    let hi = big(p0.max(p1).min(len));
    let q = a.side(b.start);
    let (near, far) = (q.min(0), q.max(0));
    let mut blockers = Vec::new();
    for &edge in edges {
        if edge == a || edge == b {
            continue;
        }
        let (w0, w1) = (a.side(edge.start), a.side(edge.end));
        if w0.max(w1) <= near || w0.min(w1) >= far {
            continue;
        }
        let u0 = project(edge.start);
        let u1 = project(edge.end);
        let (start, end) = if w0 == w1 {
            (big(u0), big(u1))
        } else {
            let at = |n| big(n - w0) / big(w1 - w0);
            let (f, g) = (at(near), at(far));
            let (from, to) = if f < g { (f, g) } else { (g, f) };
            let tangent = |t| big(u0) + big(u1 - u0) * t;
            (tangent(from.max(big(0))), tangent(to.min(big(1))))
        };
        let (start, end) = if start < end {
            (start, end)
        } else {
            (end, start)
        };
        let start = start.max(lo.clone());
        let end = end.min(hi.clone());
        if start <= end {
            blockers.push((start, end));
        }
    }
    let test = |left: &BigRational, right: &BigRational| {
        let middle = (left + right) / big(2 * len);
        let normal = big(q) / big(2 * len);
        let point = (
            big(a.start.x) + &middle * big(v.0) - &normal * big(v.1),
            big(a.start.y) + &middle * big(v.1) + &normal * big(v.0),
        );
        shape.contains_rational(&point) == inside
    };
    blockers.sort_unstable();
    let mut cursor = lo;
    for (start, end) in blockers {
        if cursor < start && test(&cursor, &start) {
            return true;
        }
        cursor = cursor.max(end);
    }
    cursor < hi && test(&cursor, &hi)
}

fn visible_nonparallel_gap(
    shape: &Shape,
    edges: &[Edge],
    a: Edge,
    b: Edge,
    inside: bool,
    target: &BigRational,
) -> Option<BigRational> {
    let mut best = target.clone();
    for (source, destination) in [(a, b), (b, a)] {
        for p in [source.start, source.end] {
            let v = destination.vector();
            let len = destination.length_squared();
            let proj = dot(destination.start.vector_to(p), v).clamp(0, len);
            let ratio = big(proj) / big(len);
            let q = (
                big(destination.start.x) + big(v.0) * &ratio,
                big(destination.start.y) + big(v.1) * ratio,
            );
            if (destination.side(p) > 0) != inside || (side_of(source, &q) > big(0)) != inside {
                continue;
            }
            let p = (big(p.x), big(p.y));
            let (dx, dy) = (&q.0 - &p.0, &q.1 - &p.1);
            let d = &dx * &dx + &dy * &dy;
            if d >= best || d == big(0) {
                continue;
            }
            let midpoint = ((&p.0 + &q.0) / big(2), (&p.1 + &q.1) / big(2));
            if shape.contains_rational(&midpoint) == inside
                && !edges
                    .iter()
                    .any(|&edge| edge != a && edge != b && cuts_chord(edge, &p, &q))
            {
                best = d;
            }
        }
    }
    (best < *target).then_some(best)
}

fn side_of(edge: Edge, p: &ExactPoint) -> BigRational {
    let (x, y) = edge.vector();
    big(x) * (&p.1 - big(edge.start.y)) - big(y) * (&p.0 - big(edge.start.x))
}

fn cuts_chord(edge: Edge, p: &ExactPoint, q: &ExactPoint) -> bool {
    let (r, s) = (side_of(edge, p), side_of(edge, q));
    if r == s {
        return false;
    }
    let t = &r / (&r - s);
    if t <= big(0) || t >= big(1) {
        return false;
    }
    let x = &p.0 + (&q.0 - &p.0) * &t;
    let y = &p.1 + (&q.1 - &p.1) * t;
    let b = edge.bbox();
    x >= big(b.min.x) && x <= big(b.max.x) && y >= big(b.min.y) && y <= big(b.max.y)
}

pub fn check_min_spacing(
    region: &Region,
    min_space_dbu: i64,
    metric: Metric,
    same_net_mode: SameNetMode,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let labels = if same_net_mode == SameNetMode::Any {
        None
    } else {
        Some(region.component_labels(limits)?)
    };
    check_spacing_with_labels(
        region,
        min_space_dbu,
        metric,
        same_net_mode,
        labels.as_deref(),
        limits,
    )
}

/// The optional labels can describe connections through other process layers.
pub fn check_spacing_with_labels(
    region: &Region,
    distance: i64,
    metric: Metric,
    mode: SameNetMode,
    labels: Option<&[usize]>,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    if labels.is_some_and(|labels| labels.len() != region.len())
        || labels.is_none() && mode != SameNetMode::Any
    {
        return Err(Error::new(
            "geometry.net_labels",
            "spacing labels must cover every shape",
        ));
    }
    spacing(
        region,
        region,
        true,
        false,
        distance,
        metric,
        limits,
        |i, j| {
            let same = labels.is_some_and(|labels| labels[i] == labels[j]);
            mode == SameNetMode::Any || (mode == SameNetMode::SameNet) == same
        },
    )
}

/// The packed prefix is ordered by tile. Within one tile all complete
/// pairs were evaluated together. Cross-tile and restored pairs still need
/// both full shells, in canonical order, for exact marker witnesses.
pub fn check_replay_spacing(
    region: &Region,
    distance: i64,
    metric: Metric,
    ends: &[usize],
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    spacing(
        region,
        region,
        true,
        false,
        distance,
        metric,
        limits,
        |i, j| {
            let k = ends.partition_point(|&end| end <= i);
            ends.get(k).is_none_or(|&end| j >= end)
        },
    )
}

pub fn check_two_layer_spacing(
    a: &Region,
    b: &Region,
    min_space_dbu: i64,
    metric: Metric,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    check_two_layer_spacing_filtered(a, b, min_space_dbu, metric, false, limits)
}

pub fn check_two_layer_spacing_filtered(
    a: &Region,
    b: &Region,
    min_space_dbu: i64,
    metric: Metric,
    allow_interaction: bool,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    spacing(
        a,
        b,
        false,
        allow_interaction,
        min_space_dbu,
        metric,
        limits,
        |_, _| true,
    )
}

#[allow(clippy::too_many_arguments)]
fn spacing(
    a: &Region,
    b: &Region,
    same_layer: bool,
    skip_touching: bool,
    distance: i64,
    metric: Metric,
    limits: ResourceLimits,
    filter: impl Fn(usize, usize) -> bool + Sync,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let target = metric.target(distance);
    let d = i128::from(distance);
    let target_int = if metric == Metric::Manhattan {
        d
    } else {
        d * d
    };
    limits.memory(
        b.index_reserve(true, true)
            + if same_layer {
                0
            } else {
                a.index_reserve(false, true)
            },
    )?;
    let index = b.index();
    let a_indexed = PolygonIndex::new(a);
    let b_owned = (!same_layer).then(|| PolygonIndex::new(b));
    let b_indexed = b_owned.as_ref().unwrap_or(&a_indexed);
    let eval_one_into = |i: usize, local: &mut Vec<Finding>| -> Result<()> {
        let xb = a.bounds(i);
        index.visit(xb.expanded(distance, distance), |j| {
            if same_layer && j <= i || !filter(i, j) {
                return Ok(());
            }
            let yb = b.bounds(j);
            let (dx, dy) = box_gaps(xb, yb);
            let gap_int = if metric == Metric::Manhattan {
                dx + dy
            } else {
                dx * dx + dy * dy
            };
            if gap_int >= target_int {
                return Ok(());
            }
            let x = a.shape(i);
            let y = b.shape(j);
            let xi = a_indexed.get(i).unwrap_or_else(|| IndexedShape::new(&x));
            let yi = b_indexed.get(j).unwrap_or_else(|| IndexedShape::new(&y));
            if skip_touching && xi.touches(&yi) {
                return Ok(());
            }
            if let Some((actual, edges)) =
                separation_indexed(&xi, &yi, metric, distance, target_int)
                && actual < target
            {
                local.push(distance_finding(
                    x.bbox().union(y.bbox()),
                    edges,
                    metric,
                    &actual,
                    &target,
                ));
            }
            Ok(())
        })?;
        Ok(())
    };
    if a.len() >= 512 {
        let batches: Result<Vec<Vec<Finding>>> = (0..a.len())
            .into_par_iter()
            .chunks(512)
            .map(|chunk| {
                let mut local = Vec::new();
                for i in chunk {
                    eval_one_into(i, &mut local)?;
                }
                Ok(local)
            })
            .collect();
        for batch in batches? {
            for f in batch {
                findings.push(f)?;
            }
        }
    } else if a.len() >= 64 {
        let batches: Result<Vec<Vec<Finding>>> = (0..a.len())
            .into_par_iter()
            .map(|i| {
                let mut local = Vec::new();
                eval_one_into(i, &mut local)?;
                Ok(local)
            })
            .collect();
        for batch in batches? {
            for f in batch {
                findings.push(f)?;
            }
        }
    } else {
        for i in 0..a.len() {
            let mut local = Vec::new();
            eval_one_into(i, &mut local)?;
            for f in local {
                findings.push(f)?;
            }
        }
    }
    Ok(findings.items)
}

pub fn check_wide_metal_spacing(
    region: &Region,
    wide_width_dbu: i64,
    wide_length_dbu: i64,
    min_space_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let distance = Metric::Projection.target(min_space_dbu);
    let run = Metric::Projection.target(wide_length_dbu);
    let run2 = i128::from(wide_length_dbu).pow(2);
    // Both witnesses must carry the full run. Avoid indexing tiny cuts
    // and filler shapes, even on layers that also contain a power grid.
    limits.memory(region.index_reserve(false, true))?;
    let polygons = PolygonIndex::new(region);
    let (ids, shapes): (Vec<_>, Vec<_>) = region
        .iter()
        .enumerate()
        .filter(|(_, s)| s.any_edge(|e| e.length_squared() >= run2))
        .unzip();
    let indexed: Vec<_> = shapes
        .iter()
        .zip(ids)
        .map(|(s, i)| polygons.get(i).unwrap_or_else(|| IndexedShape::new(s)))
        .collect();
    let index = SpatialIndex::new(shapes.iter().map(Shape::bbox));
    let per_shape: Result<Vec<Vec<Finding>>> = shapes
        .par_iter()
        .enumerate()
        .map(|(i, a)| {
            let mut local = Vec::new();
            let a_edges_owned;
            let a_edges_slice: &[Edge] =
                if let Some((edges, _, _)) = indexed[i].edge_index.as_deref() {
                    edges.as_slice()
                } else {
                    a_edges_owned = a.edges();
                    &a_edges_owned
                };
            index.visit(a.bbox().expanded(min_space_dbu, min_space_dbu), |j| {
                if j < i {
                    return Ok(());
                }
                let b = &shapes[j];
                let query_a = b.bbox().expanded(min_space_dbu, min_space_dbu);
                let mut check_pair = |p: usize, x: Edge, q: usize, y: Edge| {
                    if i == j && p >= q
                        || x.length_squared() < run2
                        || y.length_squared() < run2
                        || dot(x.vector(), y.vector()) >= 0
                        || x.side(y.start) >= 0
                    {
                        return;
                    }
                    if let Some((gap, prl)) = projection(x, y)
                        && gap < distance
                        && prl >= run
                        && (has_wide_body(&indexed[i], x, y, wide_width_dbu, wide_length_dbu)
                            || has_wide_body(&indexed[j], y, x, wide_width_dbu, wide_length_dbu))
                    {
                        local.push(distance_finding(
                            x.bbox().union(y.bbox()),
                            vec![x, y],
                            Metric::Projection,
                            &gap,
                            &distance,
                        ));
                    }
                };
                if let Some((b_edges_all, b_idx, _)) = indexed[j].edge_index.as_deref() {
                    // Query by edge, including the self pair of a power grid.
                    // A shape-wide candidate list would compare every edge
                    // with every other edge on that grid.
                    let mut visit = |p: usize| {
                        let x = a_edges_slice[p];
                        if x.length_squared() >= run2 {
                            b_idx.visit(x.bbox().expanded(min_space_dbu, min_space_dbu), |q| {
                                check_pair(p, x, q, b_edges_all[q]);
                                Ok(())
                            })?;
                        }
                        Ok(())
                    };
                    if let Some((_, a_idx, _)) = indexed[i].edge_index.as_deref() {
                        a_idx.visit(query_a, visit)?;
                    } else {
                        for (p, x) in a_edges_slice.iter().enumerate() {
                            if x.bbox().touches(query_a) {
                                visit(p)?;
                            }
                        }
                    }
                } else {
                    let b_edges = b.edges();
                    if let Some((_, a_idx, _)) = indexed[i].edge_index.as_deref() {
                        a_idx.visit(query_a, |p| {
                            let x = a_edges_slice[p];
                            let x_query = x.bbox().expanded(min_space_dbu, min_space_dbu);
                            for (q, &y) in b_edges.iter().enumerate() {
                                if y.bbox().touches(x_query) {
                                    check_pair(p, x, q, y);
                                }
                            }
                            Ok(())
                        })?;
                    } else {
                        for (p, &x) in a_edges_slice.iter().enumerate() {
                            if !x.bbox().touches(query_a) {
                                continue;
                            }
                            for (q, &y) in b_edges.iter().enumerate() {
                                check_pair(p, x, q, y);
                            }
                        }
                    }
                }
                Ok(())
            })?;
            Ok(local)
        })
        .collect();
    for batch in per_shape? {
        for finding in batch {
            findings.push(finding)?;
        }
    }
    Ok(findings.items)
}

/// Checks whether `shape` genuinely has an interior solid wide body of depth >= `wide_width_dbu`
/// and along-edge extent >= `max(wide_width_dbu, wide_length_dbu)` covering the facing overlap
/// where `edge` faces `other`. Requiring along-edge extent >= `wide_width_dbu` ensures a narrow
/// wire's short end-cap never falsely matches a wide-metal rule when `wide_length_dbu == 0`.
fn has_wide_body(
    indexed: &IndexedShape<'_>,
    edge: Edge,
    other: Edge,
    wide_width_dbu: i64,
    wide_length_dbu: i64,
) -> bool {
    let min_body_len = wide_length_dbu.max(wide_width_dbu);
    if let Some(rect) = indexed.shape.as_rect() {
        let (width, length) = if edge.horizontal() {
            (rect.height(), rect.width())
        } else {
            (rect.width(), rect.height())
        };
        return width >= wide_width_dbu && length >= min_body_len;
    }
    if edge.horizontal() {
        let e0 = edge.start.x.min(edge.end.x);
        let e1 = edge.start.x.max(edge.end.x);
        let ov0 = e0.max(other.start.x.min(other.end.x));
        let ov1 = e1.min(other.start.x.max(other.end.x));
        if e1 - e0 < min_body_len || ov1 <= ov0 || ov1 - ov0 < wide_length_dbu {
            return false;
        }
        let scan0 = e0.max(ov0.saturating_sub(min_body_len));
        let scan1 = e1.min(ov1.saturating_add(min_body_len));
        if scan1 - scan0 < min_body_len {
            return false;
        }
        // Inward normal is to the left of directed edge (CCW outer shell, CW hole).
        let y = edge.start.y;
        let slab = if edge.end.x > edge.start.x {
            BBox::new(scan0, y, scan1, y + wide_width_dbu)
        } else {
            BBox::new(scan0, y - wide_width_dbu, scan1, y)
        };
        if indexed.contains_box(slab) {
            return true;
        }
        // Collect x-intervals blocked by any edge of `shape` crossing the open slab.
        let mut blocked: Vec<(i64, i64)> = Vec::new();
        indexed.visit_edges(slab, |e| {
            if crosses_open_box(e, slab) {
                let b = e.bbox();
                let bx0 = b.min.x.max(scan0);
                let bx1 = b.max.x.min(scan1);
                if bx0 <= bx1 {
                    blocked.push((bx0, bx1));
                }
            }
        });
        let mid_y2 = i128::from(slab.min.y) + i128::from(slab.max.y);
        has_unblocked_wide_run(
            scan0,
            scan1,
            ov0,
            ov1,
            min_body_len,
            wide_length_dbu,
            &mut blocked,
            |u0, u1| indexed.contains_twice(i128::from(u0) + i128::from(u1), mid_y2),
        )
    } else if edge.vertical() {
        let e0 = edge.start.y.min(edge.end.y);
        let e1 = edge.start.y.max(edge.end.y);
        let ov0 = e0.max(other.start.y.min(other.end.y));
        let ov1 = e1.min(other.start.y.max(other.end.y));
        if e1 - e0 < min_body_len || ov1 <= ov0 || ov1 - ov0 < wide_length_dbu {
            return false;
        }
        let scan0 = e0.max(ov0.saturating_sub(min_body_len));
        let scan1 = e1.min(ov1.saturating_add(min_body_len));
        if scan1 - scan0 < min_body_len {
            return false;
        }
        // Inward normal is to the left of directed edge: upward (+y) -> left (-x).
        let x = edge.start.x;
        let slab = if edge.end.y > edge.start.y {
            BBox::new(x - wide_width_dbu, scan0, x, scan1)
        } else {
            BBox::new(x, scan0, x + wide_width_dbu, scan1)
        };
        if indexed.contains_box(slab) {
            return true;
        }
        let mut blocked: Vec<(i64, i64)> = Vec::new();
        indexed.visit_edges(slab, |e| {
            if crosses_open_box(e, slab) {
                let b = e.bbox();
                let by0 = b.min.y.max(scan0);
                let by1 = b.max.y.min(scan1);
                if by0 <= by1 {
                    blocked.push((by0, by1));
                }
            }
        });
        let mid_x2 = i128::from(slab.min.x) + i128::from(slab.max.x);
        has_unblocked_wide_run(
            scan0,
            scan1,
            ov0,
            ov1,
            min_body_len,
            wide_length_dbu,
            &mut blocked,
            |u0, u1| indexed.contains_twice(mid_x2, i128::from(u0) + i128::from(u1)),
        )
    } else {
        // Non-Manhattan fallback: check nearest facing edge inside the polygon.
        let width = Metric::Projection.target(wide_width_dbu);
        let run = Metric::Projection.target(min_body_len);
        indexed
            .shape
            .edges()
            .into_iter()
            .filter(|b| dot(edge.vector(), b.vector()) < 0 && edge.side(b.start) > 0)
            .filter_map(|b| projection(edge, b))
            .filter(|(_, span)| *span >= run)
            .map(|(d, _)| d)
            .min()
            .is_some_and(|d| d >= width)
    }
}

#[allow(clippy::too_many_arguments)]
fn has_unblocked_wide_run(
    start: i64,
    end: i64,
    ov0: i64,
    ov1: i64,
    min_body_len: i64,
    min_overlap: i64,
    blocked: &mut [(i64, i64)],
    contains_mid: impl Fn(i64, i64) -> bool,
) -> bool {
    let qualifies = |u0: i64, u1: i64| -> bool {
        if u1 - u0 < min_body_len {
            return false;
        }
        let o0 = u0.max(ov0);
        let o1 = u1.min(ov1);
        let overlap_ok = if min_overlap > 0 {
            o1 - o0 >= min_overlap
        } else {
            o1 > o0
        };
        overlap_ok && contains_mid(u0, u1)
    };
    blocked.sort_unstable();
    let mut cursor = start;
    for &(b0, b1) in blocked.iter() {
        if b0 > cursor && qualifies(cursor, b0) {
            return true;
        }
        if b1 > cursor {
            cursor = b1;
        }
    }
    end > cursor && qualifies(cursor, end)
}

pub fn eol_edges(shape: &Shape, eol_width_dbu: i64) -> Vec<Edge> {
    eol_edges_with_side_runs(shape, eol_width_dbu, 0)
}

fn eol_edges_with_side_runs(shape: &Shape, eol_width_dbu: i64, run_dbu: i64) -> Vec<Edge> {
    let mut result = Vec::new();
    let width = i128::from(eol_width_dbu).pow(2);
    let run = i128::from(run_dbu).pow(2);
    shape.visit_rings(|r| {
        let n = r.len();
        for (i, edge) in ring_edges(r).enumerate() {
            let previous = Edge::new(r[(i + n - 1) % n], edge.start);
            let next = Edge::new(edge.end, r[(i + 2) % n]);
            if edge.length_squared() <= width
                && previous.length_squared().min(next.length_squared()) >= run
                && (run == 0
                    || dot(edge.vector(), previous.vector()) == 0
                        && dot(edge.vector(), next.vector()) == 0)
                && corner(previous.start, edge.start, edge.end) == Corner::Convex
                && corner(edge.start, edge.end, next.end) == Corner::Convex
            {
                result.push(edge);
            }
        }
    });
    result
}

pub fn check_eol_spacing(
    region: &Region,
    eol_width_dbu: i64,
    eol_space_dbu: i64,
    eol_within_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    check_eol_spacing_with_run(
        region,
        eol_width_dbu,
        eol_space_dbu,
        eol_within_dbu,
        0,
        limits,
    )
}

pub fn check_eol_spacing_with_run(
    region: &Region,
    eol_width_dbu: i64,
    eol_space_dbu: i64,
    eol_within_dbu: i64,
    min_prl_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let threshold = Metric::Euclidean.target(eol_space_dbu);
    let required_run = Metric::Euclidean.target(min_prl_dbu);
    let within = Metric::Euclidean.target(eol_within_dbu);
    let halo = eol_space_dbu.max(eol_within_dbu);
    let shapes = region.to_shapes();
    let index = SpatialIndex::new(shapes.iter().map(Shape::bbox));
    let indexed: Vec<IndexedShape<'_>> = if shapes.len() >= 64 {
        shapes.par_iter().map(IndexedShape::new).collect()
    } else {
        shapes.iter().map(IndexedShape::new).collect()
    };
    let eval_shape = |i: usize, shape: &Shape| -> Result<Vec<Finding>> {
        let mut local = Vec::new();
        for edge in eol_edges(shape, eol_width_dbu) {
            let query = edge.bbox().expanded(halo, halo);
            index.visit(query, |j| {
                indexed[j].visit_edges(query, |other| {
                    if i == j && edge.touches(other) {
                        return;
                    }
                    if edge.side(other.start) >= 0 && edge.side(other.end) >= 0 {
                        return;
                    }
                    let v = edge.vector();
                    let p = dot(v, edge.start.vector_to(other.start));
                    let q = dot(v, edge.start.vector_to(other.end));
                    let len = edge.length_squared();
                    let outside_projected = (-p.max(q)).max(p.min(q) - len).max(0);
                    if squared_over(outside_projected, len) > within {
                        return;
                    }
                    let parallel = projection(edge, other);
                    if min_prl_dbu > 0
                        && parallel.as_ref().is_none_or(|(_, run)| *run < required_run)
                    {
                        return;
                    }
                    let gap = if let Some((distance, _)) = parallel {
                        distance
                    } else if other.manhattan()
                        && edge.manhattan()
                        && (edge.horizontal() == other.horizontal())
                    {
                        squared_over(edge.side(other.start), len)
                    } else {
                        edge_distance(edge, other, Metric::Euclidean).unwrap_or_default()
                    };
                    if gap < threshold {
                        local.push(distance_finding(
                            edge.bbox().union(other.bbox()),
                            vec![edge, other],
                            Metric::Euclidean,
                            &gap,
                            &threshold,
                        ));
                    }
                });
                Ok(())
            })?;
        }
        Ok(local)
    };
    if shapes.len() >= 64 {
        let batches: Result<Vec<Vec<Finding>>> = shapes
            .par_iter()
            .enumerate()
            .map(|(i, s)| eval_shape(i, s))
            .collect();
        for batch in batches? {
            for f in batch {
                findings.push(f)?;
            }
        }
    } else {
        for (i, shape) in shapes.iter().enumerate() {
            for f in eval_shape(i, shape)? {
                findings.push(f)?;
            }
        }
    }
    findings.items.sort_unstable();
    findings.items.dedup();
    Ok(findings.items)
}

/// Check the interior projection from a cut edge to a narrow wire's end cap.
pub fn check_eol_enclosure(
    outer: &Region,
    inner: &Region,
    max_width_dbu: i64,
    min_run_dbu: i64,
    min_enc_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let threshold = Metric::Projection.target(min_enc_dbu);
    if inner.is_empty() {
        return Ok(findings.items);
    }
    let index = inner.index();
    let outer_shapes = outer.to_shapes();
    let eval_cap = |shape_bbox: BBox, cap: Edge, local: &mut Vec<Finding>| -> Result<()> {
        index.visit(cap.bbox().expanded(min_enc_dbu, min_enc_dbu), |i| {
            let cut = &inner.shape(i);
            if !shape_bbox.contains(cut.bbox()) {
                return Ok(());
            }
            for edge in cut.edges() {
                if cap.side(edge.start) < 0 || dot(cap.vector(), edge.vector()) <= 0 {
                    continue;
                }
                if let Some((gap, _)) = projection(cap, edge)
                    && gap < threshold
                {
                    local.push(distance_finding(
                        cap.bbox().union(edge.bbox()),
                        vec![cap, edge],
                        Metric::Projection,
                        &gap,
                        &threshold,
                    ));
                }
            }
            Ok(())
        })
    };
    let eval_outer = |shape: &Shape| -> Result<Vec<Finding>> {
        let caps: Vec<Edge> = eol_edges_with_side_runs(shape, max_width_dbu, min_run_dbu)
            .into_iter()
            .filter(|e| e.manhattan())
            .collect();
        let shape_bbox = shape.bbox();
        if caps.len() >= 128 {
            let batches: Result<Vec<Vec<Finding>>> = caps
                .par_chunks(128)
                .map(|chunk| {
                    let mut local = Vec::new();
                    for &cap in chunk {
                        eval_cap(shape_bbox, cap, &mut local)?;
                    }
                    Ok(local)
                })
                .collect();
            Ok(batches?.into_iter().flatten().collect())
        } else {
            let mut local = Vec::new();
            for cap in caps {
                eval_cap(shape_bbox, cap, &mut local)?;
            }
            Ok(local)
        }
    };
    if outer_shapes.len() >= 256 {
        let batches: Result<Vec<Vec<Finding>>> = outer_shapes
            .par_chunks(128)
            .map(|chunk| {
                let mut local = Vec::new();
                for shape in chunk {
                    local.extend(eval_outer(shape)?);
                }
                Ok(local)
            })
            .collect();
        for batch in batches? {
            for f in batch {
                findings.push(f)?;
            }
        }
    } else if outer_shapes.len() >= 64 {
        let batches: Result<Vec<Vec<Finding>>> = outer_shapes.par_iter().map(eval_outer).collect();
        for batch in batches? {
            for f in batch {
                findings.push(f)?;
            }
        }
    } else {
        for shape in &outer_shapes {
            for f in eval_outer(shape)? {
                findings.push(f)?;
            }
        }
    }
    Ok(findings.items)
}

pub fn check_enclosure(
    outer: &Region,
    inner: &Region,
    min_enc_dbu: i64,
    opposite_dbu: Option<i64>,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    limits.memory(outer.index_reserve(true, true))?;
    let outer_indexed = PolygonIndex::new(outer);
    let index = outer.index();
    let per_chunk: Result<Vec<Vec<Finding>>> = (0..inner.len().div_ceil(1024))
        .into_par_iter()
        .map(|chunk| {
            let mut local = Vec::new();
            let mut candidates = Vec::new();
            for n in chunk * 1024..inner.len().min((chunk + 1) * 1024) {
                let bbox = inner.bounds(n);
                candidates.clear();
                index.visit(bbox, |i| {
                    if outer.bounds(i).contains(bbox) {
                        candidates.push(i);
                    }
                    Ok(())
                })?;
                let strips = if inner.rect(n).is_none() && inner.shape(n).manhattan() {
                    Some(Region::new(vec![inner.shape(n)]).manhattan_rectangles(limits)?)
                } else {
                    None
                };
                let fits = |x: i64, y: i64| -> Result<bool> {
                    if let Some(strips) = &strips {
                        // Box dilation distributes over the exact strip union.
                        // All strips must fit in the same outer shell.
                        return Ok(candidates.iter().any(|&i| {
                            if let Some(t) = outer_indexed.get(i) {
                                strips.iter().all(|b| t.contains_box(b.expanded(x, y)))
                            } else {
                                outer.bounds(i).contains(bbox.expanded(x, y))
                            }
                        }));
                    }
                    if inner.rect(n).is_some() {
                        let expanded = bbox.expanded(x, y);
                        return Ok(candidates.iter().any(|&i| {
                            if let Some(target) = outer_indexed.get(i) {
                                if x == y {
                                    target.encloses_euclidean(bbox, x)
                                } else {
                                    target.contains_box(expanded)
                                }
                            } else {
                                outer.bounds(i).contains(expanded)
                            }
                        }));
                    }
                    let expanded = Region::new(vec![inner.shape(n)]).size(x, y, limits)?;
                    for &i in &candidates {
                        if expanded.bbox().is_some_and(|b| outer.bounds(i).contains(b))
                            && expanded
                                .boolean(&Region::new(vec![outer.shape(i)]), Boolean::Not, limits)?
                                .is_empty()
                        {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                };
                let opposite = opposite_dbu.unwrap_or(min_enc_dbu);
                // Either asymmetric box contains the minimum-radius Euclidean
                // dilation. A failed trial still needs the exact base distance.
                let stronger = inner.rect(n).is_some() && opposite > min_enc_dbu;
                let either = || -> Result<bool> {
                    Ok(fits(opposite, min_enc_dbu)? || fits(min_enc_dbu, opposite)?)
                };
                if stronger && either()? {
                    continue;
                }
                let base_ok = fits(min_enc_dbu, min_enc_dbu)?;
                if base_ok && !stronger && (opposite == min_enc_dbu || either()?) {
                    continue;
                }
                let base = if base_ok { min_enc_dbu } else { 0 };
                let required = if base_ok { opposite } else { min_enc_dbu };
                let mut lo = 0;
                let mut hi = required;
                let contains = fits(0, 0)?;
                if contains {
                    while hi - lo > 1 {
                        let mid = lo + (hi - lo) / 2;
                        let accepted = if base_ok {
                            fits(mid, base)? || fits(base, mid)?
                        } else {
                            fits(mid, mid)?
                        };
                        if accepted {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                }
                local.push(Finding::new(
                    bbox,
                    Vec::new(),
                    contains.then(|| measurement("dbu", lo)),
                    measurement("dbu", required),
                ));
            }
            Ok(local)
        })
        .collect();
    for batch in per_chunk? {
        for finding in batch {
            findings.push(finding)?;
        }
    }
    Ok(findings.items)
}

type EdgeTree = (Vec<Edge>, SpatialIndex, bool);

#[derive(Debug)]
pub(crate) struct EdgeCache {
    entries: Vec<Option<Box<EdgeTree>>>,
    pub(crate) bytes: usize,
}

impl EdgeCache {
    fn build(region: &Region, parallel: bool) -> Self {
        let shapes = region.polygons();
        let build = |s: &Shape| {
            (s.vertex_count() > 16).then(|| {
                let edges = s.edges();
                let boxes = edges.iter().map(|e| e.bbox());
                let tree = if parallel {
                    SpatialIndex::new(boxes)
                } else {
                    SpatialIndex::serial(boxes)
                };
                let canonical_manhattan =
                    region.is_normalized() && edges.iter().all(|e| e.manhattan());
                Box::new((edges, tree, canonical_manhattan))
            })
        };
        let entries: Vec<_> = if parallel {
            shapes.par_iter().map(build).collect()
        } else {
            shapes.iter().map(build).collect()
        };
        let bytes = entries.capacity() * size_of::<Option<Box<EdgeTree>>>()
            + entries
                .iter()
                .flatten()
                .map(|e| size_of::<EdgeTree>() + e.0.capacity() * size_of::<Edge>() + e.1.bytes())
                .sum::<usize>();
        Self { entries, bytes }
    }
}

/// A borrowed view avoids self-referential pointers in the region cache.
pub struct PolygonIndex<'a> {
    region: &'a Region,
    edges: &'a [Option<Box<EdgeTree>>],
}

impl<'a> PolygonIndex<'a> {
    pub fn prepare(region: &Region) {
        if !region.all_rectangles() && region.edge_cache().get().is_none() {
            let cache = EdgeCache::build(region, true);
            let _ = region.edge_cache().set(cache);
        }
    }

    pub fn new(region: &'a Region) -> Self {
        let edges = if region.all_rectangles() {
            &[][..]
        } else {
            &region
                .edge_cache()
                .get_or_init(|| EdgeCache::build(region, false))
                .entries
        };
        Self { region, edges }
    }

    fn polygon(&self, p: usize) -> IndexedShape<'a> {
        IndexedShape {
            shape: &self.region.polygons()[p],
            edge_index: self.edges[p].as_deref().map(EdgeStorage::Cached),
        }
    }

    pub fn get(&self, i: usize) -> Option<IndexedShape<'a>> {
        self.region.polygon_index(i).map(|p| self.polygon(p))
    }

    pub fn touches(
        &self,
        i: usize,
        other: &PolygonIndex<'_>,
        j: usize,
        boundary_only: bool,
    ) -> bool {
        let (a, b) = (self.get(i), other.get(j));
        match (&a, &b) {
            (None, None) => self.region.bounds(i).touches(other.region.bounds(j)),
            (Some(x), Some(y)) => {
                if boundary_only {
                    x.boundaries_touch(y)
                } else {
                    x.touches(y)
                }
            }
            (Some(poly), None) | (None, Some(poly)) => {
                let rect = if a.is_some() {
                    other.region.shape(j)
                } else {
                    self.region.shape(i)
                };
                let idx = IndexedShape::new(&rect);
                if boundary_only {
                    poly.boundaries_touch(&idx)
                } else {
                    poly.touches(&idx)
                }
            }
        }
    }
}

enum EdgeStorage<'a> {
    Cached(&'a EdgeTree),
    Owned(Box<EdgeTree>),
}

impl std::ops::Deref for EdgeStorage<'_> {
    type Target = EdgeTree;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Cached(tree) => tree,
            Self::Owned(tree) => tree,
        }
    }
}

/// Optional per-shape edge spatial index for O(log E) queries on large polygons
/// (such as merged power rails or standard-cell grids with tens of thousands of edges).
pub struct IndexedShape<'a> {
    shape: &'a Shape,
    edge_index: Option<EdgeStorage<'a>>,
}

impl<'a> IndexedShape<'a> {
    pub fn new(shape: &'a Shape) -> Self {
        let edge_index = if shape.as_rect().is_none() && shape.vertex_count() > 16 {
            let edges = shape.edges();
            let index = SpatialIndex::new(edges.iter().map(|e| e.bbox()));
            Some(EdgeStorage::Owned(Box::new((edges, index, false))))
        } else {
            None
        };
        Self { shape, edge_index }
    }

    pub fn shape(&self) -> &'a Shape {
        self.shape
    }

    pub(crate) fn has_edge_index(&self) -> bool {
        self.edge_index.is_some()
    }

    /// Exact boundary-only touch test for two distinct shapes from a normalized
    /// (interior-disjoint) region: skips interior containment ray-casting since
    /// disjoint interiors cannot contain each other.
    pub fn boundaries_touch(&self, other: &IndexedShape<'_>) -> bool {
        let sb = self.shape.bbox();
        let ob = other.shape.bbox();
        if !sb.touches(ob) {
            return false;
        }
        if self.shape.as_rect().is_some() && other.shape.as_rect().is_some() {
            return true;
        }
        let (small, big) = if self.shape.vertex_count() <= other.shape.vertex_count() {
            (self, other)
        } else {
            (other, self)
        };
        let mut hit = false;
        if let Some((b_edges, b_idx, _)) = big.edge_index.as_deref() {
            small.visit_edges(big.shape.bbox(), |e| {
                if !hit && b_idx.any(e.bbox(), |j| e.touches(b_edges[j])) {
                    hit = true;
                }
            });
        } else {
            small.visit_edges(big.shape.bbox(), |e| {
                if !hit && big.shape.any_edge(|t| e.touches(t)) {
                    hit = true;
                }
            });
        }
        hit
    }

    /// Exact polygon touch test accelerated by edge spatial indices for large polygons.
    pub fn touches(&self, other: &IndexedShape<'_>) -> bool {
        let sb = self.shape.bbox();
        let ob = other.shape.bbox();
        if !sb.touches(ob) {
            return false;
        }
        if self.shape.as_rect().is_some() && other.shape.as_rect().is_some() {
            return true;
        }
        if let Some(b) = self.shape.as_rect() {
            return other.touches_rect(b);
        }
        if let Some(b) = other.shape.as_rect() {
            return self.touches_rect(b);
        }
        if self.edge_index.is_none() && other.edge_index.is_none() {
            return self.shape.touches(other.shape);
        }
        let (small, big) = if self.shape.vertex_count() <= other.shape.vertex_count() {
            (self, other)
        } else {
            (other, self)
        };
        let mut hit = false;
        if let Some((b_edges, b_idx, _)) = big.edge_index.as_deref() {
            small.visit_edges(big.shape.bbox(), |e| {
                if !hit && b_idx.any(e.bbox(), |j| e.touches(b_edges[j])) {
                    hit = true;
                }
            });
        } else {
            small.visit_edges(big.shape.bbox(), |e| {
                if !hit && big.shape.any_edge(|t| e.touches(t)) {
                    hit = true;
                }
            });
        }
        if hit {
            return true;
        }
        let a = self.shape.first_vertex();
        let b = other.shape.first_vertex();
        self.contains_twice(2 * i128::from(b.x), 2 * i128::from(b.y))
            || other.contains_twice(2 * i128::from(a.x), 2 * i128::from(a.y))
    }

    /// A closed rectangle touches fill if it contains any boundary point
    /// or, with no boundary inside, its center is in the constant-fill face.
    pub fn touches_rect(&self, b: BBox) -> bool {
        let intersects = |e: Edge| {
            e.manhattan()
                || b.contains(BBox::from_points(e.start, e.start))
                || ring_edges(&b.vertices()).any(|side| side.touches(e))
        };
        let hit = if let Some((edges, idx, _)) = self.edge_index.as_deref() {
            idx.any(b, |i| intersects(edges[i]))
        } else {
            self.shape
                .any_edge(|e| e.bbox().touches(b) && intersects(e))
        };
        hit || self.contains_twice(
            i128::from(b.min.x) + i128::from(b.max.x),
            i128::from(b.min.y) + i128::from(b.max.y),
        )
    }

    pub fn visit_edges(&self, query: BBox, mut f: impl FnMut(Edge)) {
        if let Some((edges, idx, _)) = self.edge_index.as_deref() {
            let _ = idx.visit(query, |i| {
                f(edges[i]);
                Ok(())
            });
        } else {
            self.shape.visit_rings(|ring| {
                for e in ring_edges(ring) {
                    if e.bbox().touches(query) {
                        f(e);
                    }
                }
            });
        }
    }

    pub(crate) fn contains_twice(&self, x: i128, y: i128) -> bool {
        let bbox = self.shape.bbox();
        let min_x2 = 2 * i128::from(bbox.min.x);
        let max_x2 = 2 * i128::from(bbox.max.x);
        let min_y2 = 2 * i128::from(bbox.min.y);
        let max_y2 = 2 * i128::from(bbox.max.y);
        if x < min_x2 || x >= max_x2 || y < min_y2 || y >= max_y2 {
            return false;
        }
        if self.shape.as_rect().is_some() {
            return true;
        }
        let Some((edges, idx, canonical_manhattan)) = self.edge_index.as_deref() else {
            return self.shape.contains_twice(x, y);
        };
        if *canonical_manhattan {
            // Trace orients every normalized boundary with fill on its left,
            // including clockwise holes. The first crossing to the right
            // exits fill iff it points up. With integral vertical edges the
            // floor of a half-DBU query gives the identical crossing set.
            return idx
                .first_vertical(x.div_euclid(2) as i64, y.div_euclid(2) as i64)
                .is_some_and(|i| edges[i].start.y < edges[i].end.y);
        }
        // Shoot whichever horizontal ray (+x or -x) is shorter to the shape bbox boundary.
        let y_k = y.div_euclid(2) as i64;
        let x_k = x.div_euclid(2) as i64;
        let shoot_left = (x - min_x2) < (max_x2 - x);
        let ray = if shoot_left {
            BBox::new(bbox.min.x, y_k, x_k, y_k)
        } else {
            BBox::new(x_k, y_k, bbox.max.x, y_k)
        };
        let mut winding = 0i64;
        let _ = idx.visit(ray, |i| {
            let e = edges[i];
            let (ay, by) = (i128::from(e.start.y) * 2, i128::from(e.end.y) * 2);
            if ay <= y && y < by {
                let c = cross(e.vector(), (x - 2 * i128::from(e.start.x), y - ay));
                if if shoot_left { c < 0 } else { c > 0 } {
                    winding += 1;
                }
            } else if by <= y && y < ay {
                let c = cross(e.vector(), (x - 2 * i128::from(e.start.x), y - ay));
                if if shoot_left { c > 0 } else { c < 0 } {
                    winding -= 1;
                }
            }
            Ok(())
        });
        winding != 0
    }

    pub(crate) fn contains_box(&self, rect: BBox) -> bool {
        if !self.shape.bbox().contains(rect) {
            return false;
        }
        if self.shape.as_rect().is_some() {
            return true;
        }
        if let Some((edges, idx, _)) = self.edge_index.as_deref() {
            if idx.any(rect, |i| crosses_open_box(edges[i], rect)) {
                return false;
            }
            return self.contains_twice(
                i128::from(rect.min.x) + i128::from(rect.max.x),
                i128::from(rect.min.y) + i128::from(rect.max.y),
            );
        }
        contains_box(self.shape, rect)
    }

    /// Exact Euclidean enclosure test: `rect` is enclosed by `self` with clearance `>= d`
    /// iff `rect` lies inside `self` and no boundary edge of `self` has Euclidean distance `< d`.
    fn encloses_euclidean(&self, rect: BBox, d: i64) -> bool {
        if !self.shape.bbox().contains(rect.expanded(d, d)) {
            return false;
        }
        if self.shape.as_rect().is_some() {
            return true;
        }
        if !self.contains_box(rect) {
            return false;
        }
        if d <= 0 {
            return true;
        }
        let d_sq = i128::from(d) * i128::from(d);
        let search = rect.expanded(d - 1, d - 1);
        if let Some((edges, idx, _)) = self.edge_index.as_deref() {
            return !idx.any(search, |i| edge_rect_dist_sq_lt(edges[i], rect, d_sq));
        }
        !self
            .shape
            .any_edge(|e| e.bbox().touches(search) && edge_rect_dist_sq_lt(e, rect, d_sq))
    }
}

fn edge_rect_dist_sq_lt(edge: Edge, rect: BBox, d_sq: i128) -> bool {
    if edge.horizontal() {
        let y = edge.start.y;
        let x0 = edge.start.x.min(edge.end.x);
        let x1 = edge.start.x.max(edge.end.x);
        let dx = if x1 < rect.min.x {
            rect.min.x - x1
        } else if x0 > rect.max.x {
            x0 - rect.max.x
        } else {
            0
        };
        let dy = if y < rect.min.y {
            rect.min.y - y
        } else if y > rect.max.y {
            y - rect.max.y
        } else {
            0
        };
        return i128::from(dx) * i128::from(dx) + i128::from(dy) * i128::from(dy) < d_sq;
    }
    if edge.vertical() {
        let x = edge.start.x;
        let y0 = edge.start.y.min(edge.end.y);
        let y1 = edge.start.y.max(edge.end.y);
        let dx = if x < rect.min.x {
            rect.min.x - x
        } else if x > rect.max.x {
            x - rect.max.x
        } else {
            0
        };
        let dy = if y1 < rect.min.y {
            rect.min.y - y1
        } else if y0 > rect.max.y {
            y0 - rect.max.y
        } else {
            0
        };
        return i128::from(dx) * i128::from(dx) + i128::from(dy) * i128::from(dy) < d_sq;
    }
    let threshold = big(d_sq);
    let v = rect.vertices();
    ring_edges(&v)
        .any(|re| edge_distance(edge, re, Metric::Euclidean).is_some_and(|dist| dist < threshold))
}

fn contains_box(shape: &Shape, rect: BBox) -> bool {
    if !shape.bbox().contains(rect) {
        return false;
    }
    if shape.as_rect().is_some() {
        return true;
    }
    if shape.any_edge(|edge| crosses_open_box(edge, rect)) {
        return false;
    }
    shape.contains_twice(
        i128::from(rect.min.x) + i128::from(rect.max.x),
        i128::from(rect.min.y) + i128::from(rect.max.y),
    )
}

fn crosses_open_box(edge: Edge, rect: BBox) -> bool {
    let b = edge.bbox();
    if b.max.x <= rect.min.x
        || b.min.x >= rect.max.x
        || b.max.y <= rect.min.y
        || b.min.y >= rect.max.y
    {
        return false;
    }
    if edge.manhattan() {
        return true;
    }
    let (vx, vy) = edge.vector();
    let axis = |min, max, start, delta| {
        let a = big(i128::from(min) - i128::from(start)) / big(delta);
        let b = big(i128::from(max) - i128::from(start)) / big(delta);
        if a <= b { (a, b) } else { (b, a) }
    };
    let (x0, x1) = axis(rect.min.x, rect.max.x, edge.start.x, vx);
    let (y0, y1) = axis(rect.min.y, rect.max.y, edge.start.y, vy);
    x0.max(y0).max(big(0)) < x1.min(y1).min(big(1))
}

pub fn check_min_area(
    region: &Region,
    min_area_dbu2: &BigRational,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let normalized = region.iter();
    let labels = region.component_labels(limits)?;
    let mut parts = std::collections::BTreeMap::new();
    for (index, shape) in normalized.enumerate() {
        let (bbox, area) = parts.entry(labels[index]).or_insert((shape.bbox(), 0));
        *bbox = bbox.union(shape.bbox());
        *area += shape.area2();
    }
    for (bbox, area) in parts.into_values() {
        area_finding(&mut findings, bbox, area, min_area_dbu2)?;
    }
    Ok(findings.items)
}

/// All void components in a rectangular window of normalized, clipped
/// material. Reversing the edges exchanges fill and void. Only the frame
/// can have coincident edges, which join_edges cancels before tracing.
/// A caller must reconsider small components that reach the frame.
pub fn check_hole_window(
    region: &Region,
    window: BBox,
    min: &BigRational,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let count = region
        .polygons()
        .iter()
        .map(Shape::vertex_count)
        .sum::<usize>()
        + 4 * (1 + region.len() - region.polygons().len());
    limits.memory_for(count, 256)?;
    let mut edges = Vec::with_capacity(count);
    edges.extend(Shape::rectangle(window)?.edges());
    for s in region.iter() {
        debug_assert!(window.contains(s.bbox()));
        s.visit_rings(|r| {
            edges.extend(crate::primitives::ring_edges(r).map(|e| Edge::new(e.end, e.start)))
        });
    }
    let mut hits = Findings::new(limits);
    for hole in crate::clip::join_edges(edges, limits)? {
        area_finding(&mut hits, hole.bbox(), hole.area2(), min)?;
    }
    Ok(hits.items)
}

pub fn check_min_hole_area(
    region: &Region,
    min_hole_area_dbu2: &BigRational,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let explicit_hole = region
        .polygons()
        .iter()
        .any(|shape| shape.holes().next().is_some());
    let point_contacts = !explicit_hole
        && region
            .component_labels(limits)?
            .into_iter()
            .enumerate()
            .any(|(i, label)| i != label);
    if explicit_hole || point_contacts {
        for hole in region.enclosed_holes(limits)?.iter() {
            area_finding(&mut findings, hole.bbox(), hole.area2(), min_hole_area_dbu2)?;
        }
    }
    Ok(findings.items)
}

fn area_finding(
    findings: &mut Findings,
    bbox: BBox,
    area2: i128,
    threshold: &BigRational,
) -> Result<()> {
    let area = big(area2) / big(2);
    if area < *threshold {
        findings.push(Finding::new(
            bbox,
            Vec::new(),
            Some(Measurement::big("dbu2", &area)),
            Measurement::big("dbu2", threshold),
        ))?;
    }
    Ok(())
}

/// Off-grid markers refer to original artwork vertices, including abutments.
pub fn check_off_grid(
    region: &Region,
    grid_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    check_grid(region, grid_dbu, false, limits)
}

pub fn check_grid(
    region: &Region,
    grid_dbu: i64,
    exclude_circles: bool,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    if grid_dbu <= 0 {
        return Err(Error::new(
            "geometry.grid",
            "manufacturing grid must be positive",
        ));
    }
    let mut findings = Findings::new(limits);
    let mut vertices = std::collections::BTreeSet::new();
    for shape in region.iter() {
        if exclude_circles && crate::circular(&shape) {
            continue;
        }
        let mut result = Ok(());
        shape.visit_rings(|ring| {
            for p in ring {
                if (p.x % grid_dbu != 0 || p.y % grid_dbu != 0)
                    && vertices.insert(*p)
                    && result.is_ok()
                {
                    let nearest_grid = |v: i64| {
                        let remainder = v.rem_euclid(grid_dbu);
                        remainder.min(grid_dbu - remainder)
                    };
                    let offset = nearest_grid(p.x).max(nearest_grid(p.y));
                    result = findings.push(Finding::new(
                        BBox::from_points(*p, *p),
                        Vec::new(),
                        Some(measurement("dbu", offset)),
                        measurement("dbu", 0),
                    ));
                }
                if result.is_err() {
                    break;
                }
            }
        });
        result?;
    }
    Ok(findings.items)
}

#[derive(Clone, Copy, Debug)]
pub struct DensityWindow {
    pub size: [i64; 2],
    pub step: [i64; 2],
    pub min_ppm: u32,
    pub max_ppm: u32,
}

/// Sliding windows are anchored at the lower-left of the chip. Right/top
/// edge windows use the actual in-chip area as denominator.
pub fn check_density(
    region: &Region,
    chip_bbox: BBox,
    window: DensityWindow,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    check_density_with_device(
        region,
        chip_bbox,
        window,
        limits,
        rusteda_compute::device::DeviceChoice::Cpu,
    )
    .map(|(findings, _)| findings)
}

/// Sliding-window density evaluation with explicit accelerator selection (`cpu`, `gpu`, `auto`,
/// `metal`, `cuda`).
pub fn check_density_with_device(
    region: &Region,
    chip_bbox: BBox,
    window: DensityWindow,
    limits: ResourceLimits,
    device: rusteda_compute::device::DeviceChoice,
) -> Result<(Vec<Finding>, rusteda_compute::device::DeviceDecision)> {
    if window.size.into_iter().chain(window.step).any(|n| n <= 0)
        || window.min_ppm > window.max_ppm
        || window.max_ppm > 1_000_000
    {
        return Err(Error::new(
            "geometry.density_window",
            "invalid density dimensions or bounds",
        ));
    }
    let count = |size: i64, step: i64| size / step + i64::from(size % step != 0);
    let nx = count(chip_bbox.width(), window.step[0]);
    let ny = count(chip_bbox.height(), window.step[1]);
    let n = usize::try_from(i128::from(nx) * i128::from(ny)).unwrap_or(usize::MAX);
    limits.tiles(n)?;
    limits.memory_for(n, 128)?;
    let mut findings = Findings::new(limits);
    let mut windows = Vec::with_capacity(n);
    for iy in 0..ny {
        for ix in 0..nx {
            let x = chip_bbox.min.x + ix * window.step[0];
            let y = chip_bbox.min.y + iy * window.step[1];
            windows.push(BBox::new(
                x,
                y,
                chip_bbox.max.x.min(x.saturating_add(window.size[0])),
                chip_bbox.max.y.min(y.saturating_add(window.size[1])),
            ));
        }
    }
    let lower = big(window.min_ppm) / big(1_000_000);
    let upper = big(window.max_ppm) / big(1_000_000);
    let mut emit = |bbox: BBox, covered: BigRational| {
        let ratio = covered / big(bbox.area());
        if ratio < lower || ratio > upper {
            let threshold = if ratio < lower { &lower } else { &upper };
            findings.push(Finding::new(
                bbox,
                Vec::new(),
                Some(Measurement::big("fraction", &ratio)),
                Measurement::big("fraction", threshold),
            ))?;
        }
        Ok(())
    };
    let decision = if region.polygons().iter().all(Shape::manhattan) {
        let mut strips = Vec::new();
        for shape in region.iter() {
            if let Some(rect) = shape.as_rect() {
                strips.push(rect);
            } else {
                strips.extend(Region::new(vec![shape.clone()]).manhattan_rectangles(limits)?);
            }
            limits.memory_for(strips.len(), 96)?;
        }
        if let [bbox] = windows.as_slice() {
            let decision = rusteda_compute::device::select_device(
                device,
                &crate::density::density_workload_profile(
                    strips.len(),
                    1,
                    rayon::current_num_threads(),
                ),
            )
            .map_err(|err| Error::new("compute.device", err.to_string()))?;
            let area: i128 = strips
                .iter()
                .filter_map(|s| bbox.intersection(*s))
                .map(BBox::area)
                .sum();
            emit(*bbox, big(area))?;
            decision
        } else {
            let (areas, decision) =
                crate::density::window_areas_with_device(&strips, &windows, limits, device)?;
            for (bbox, area) in windows.iter().copied().zip(areas) {
                emit(bbox, big(area))?;
            }
            decision
        }
    } else {
        let decision = rusteda_compute::device::select_device(
            device,
            &rusteda_compute::device::WorkloadProfile::serial_or_io(rayon::current_num_threads()),
        )
        .map_err(|err| Error::new("compute.device", err.to_string()))?;
        let index = region.index();
        for bbox in windows {
            let mut intersecting = Vec::new();
            index.visit(bbox, |i| {
                intersecting.push(region.shape(i));
                Ok(())
            })?;
            emit(bbox, crate::boolean::clipped_area(&intersecting, bbox))?;
        }
        decision
    };
    Ok((findings.items, decision))
}

/// Well ties are clipped to their electrical domain. Coverage propagates
/// through orthogonal material and never jumps from one well into another.
pub fn check_latchup(
    active: &Region,
    well: &Region,
    taps: &Region,
    side: WellSide,
    max_dist_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    for gap in latchup_material(active, well, taps, side, max_dist_dbu, limits)? {
        findings.push(latchup_marker(gap.bbox(), max_dist_dbu))?;
    }
    Ok(findings.items)
}

pub fn latchup_marker(bbox: BBox, max_dist_dbu: i64) -> Finding {
    Finding::new(bbox, Vec::new(), None, measurement("dbu", max_dist_dbu))
}

/// Exact gap polygons allow independent windows to be joined before
/// reporting a bounding box, including non-rectangular uncovered material.
pub fn latchup_material(
    active: &Region,
    well: &Region,
    taps: &Region,
    side: WellSide,
    max_dist_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Shape>> {
    let mut findings = Vec::new();
    let Some(bbox) = active.bbox() else {
        return Ok(findings);
    };
    let mut outside_frame: Option<BBox> = None;
    let domain = match side {
        WellSide::Inside => well.clone(),
        WellSide::Outside => {
            let bbox = taps.bbox().map_or(bbox, |t| bbox.union(t));
            let bounds = bbox.expanded(max_dist_dbu, max_dist_dbu);
            outside_frame = Some(bounds);
            Region::new(vec![Shape::rectangle(bounds)?]).boolean(well, Boolean::Not, limits)?
        }
    };
    let domain_shapes = domain.to_shapes();
    // Exact fast path for the common single-component substrate outside wells:
    // `(active AND (frame \ well)) == (active \ well)` and any rectangular device `d`
    // whose bounding box with a rectangular tap `t` within Chebyshev distance `max_dist_dbu`
    // has zero interior overlap with `well` has a straight in-domain path from `t` to every
    // point of `d` and is mathematically guaranteed covered. Any residual device falls back
    // to exact constrained well coverage.
    if side == WellSide::Outside
        && domain_shapes.len() == 1
        && let Some(frame) = outside_frame
    {
        let devices = active.boolean(well, Boolean::Not, limits)?;
        if devices.is_empty() {
            return Ok(findings);
        }
        let ties = taps.boolean(well, Boolean::Not, limits)?;
        let well_shapes = well.to_shapes();
        let well_index = SpatialIndex::new(well_shapes.iter().map(Shape::bbox));
        let mut tap_rects: Vec<BBox> = Vec::with_capacity(ties.len());
        for t in ties.iter() {
            if let Some(r) = t.as_rect() {
                tap_rects.push(r);
            } else if t.manhattan() {
                tap_rects.extend(Region::new(vec![t.clone()]).manhattan_rectangles(limits)?);
            }
        }
        let tap_index = SpatialIndex::new(
            tap_rects
                .iter()
                .map(|b| b.expanded(max_dist_dbu, max_dist_dbu)),
        );
        let open_overlaps = |a: BBox, b: BBox| {
            a.min.x < b.max.x && b.min.x < a.max.x && a.min.y < b.max.y && b.min.y < a.max.y
        };
        let is_covered = |shape: &Shape| -> bool {
            let dr = shape.bbox();
            tap_index.any(dr, |ti| {
                let tr = tap_rects[ti];
                if !tr.expanded(max_dist_dbu, max_dist_dbu).contains(dr) {
                    return false;
                }
                // Nearest sub-rectangle of `tr` facing `dr`: still `⊆ tr`, exact same
                // Chebyshev distance to every point of `dr`, and tightly localized so
                // full-row tap bars do not span distant wells.
                let sub_tap = BBox::new(
                    dr.min.x.clamp(tr.min.x, tr.max.x),
                    dr.min.y.clamp(tr.min.y, tr.max.y),
                    dr.max.x.clamp(tr.min.x, tr.max.x),
                    dr.max.y.clamp(tr.min.y, tr.max.y),
                );
                let hull = dr.union(sub_tap);
                frame.contains(hull)
                    && !well_index.any(hull, |wi| open_overlaps(well_shapes[wi].bbox(), hull))
            })
        };
        let dev_shapes = devices.to_shapes();
        let uncovered: Vec<Shape> = if dev_shapes.len() >= 256 {
            dev_shapes
                .par_chunks(256)
                .map(|chunk| {
                    chunk
                        .iter()
                        .filter(|s| !is_covered(s))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .flatten()
                .collect()
        } else {
            dev_shapes
                .iter()
                .filter(|s| !is_covered(s))
                .cloned()
                .collect()
        };
        if uncovered.is_empty() {
            return Ok(findings);
        }
        // Second exact fast pass: decompose `domain` into horizontal rectangles `cells`.
        // Inside any cell `C ⊆ domain` whose height is spanned by tap rectangles within
        // `max_dist_dbu`, merge those taps' covered X-intervals `[tx0 - max, tx1 + max]`.
        // Any uncovered device whose bbox lies inside `C` and within a merged X-interval
        // has a straight in-cell path of Chebyshev length `<= max_dist_dbu` to a tap in `C`.
        let portion = Region::new(vec![domain_shapes[0].clone()]);
        let mut residual = uncovered;
        let domain_cells = if domain_shapes[0].manhattan() {
            Some(portion.manhattan_rectangles(limits)?)
        } else {
            None
        };
        if let Some(cells) = &domain_cells
            && !tap_rects.is_empty()
            && ties.polygons().iter().all(Shape::manhattan)
        {
            let cell_index = SpatialIndex::new(cells.iter().copied());
            let mut cell_x_cov: Vec<Vec<(i64, i64)>> = vec![Vec::new(); cells.len()];
            for &tr in &tap_rects {
                let _ = cell_index.visit(tr, |ci| {
                    let c = cells[ci];
                    if let Some(ov) = c.intersection(tr)
                        && ov.min.y.saturating_sub(max_dist_dbu) <= c.min.y
                        && ov.max.y.saturating_add(max_dist_dbu) >= c.max.y
                    {
                        cell_x_cov[ci].push((
                            ov.min.x.saturating_sub(max_dist_dbu),
                            ov.max.x.saturating_add(max_dist_dbu),
                        ));
                    }
                    Ok(())
                });
            }
            for intervals in &mut cell_x_cov {
                if intervals.len() > 1 {
                    intervals.sort_unstable();
                    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(intervals.len());
                    for &(lo, hi) in intervals.iter() {
                        if let Some(last) = merged.last_mut()
                            && lo <= last.1
                        {
                            last.1 = last.1.max(hi);
                        } else {
                            merged.push((lo, hi));
                        }
                    }
                    *intervals = merged;
                }
            }
            residual.retain(|shape| {
                let dr = shape.bbox();
                let mut any_cell = false;
                let mut all_covered = true;
                let _ = cell_index.visit(dr, |ci| {
                    if all_covered && open_overlaps(cells[ci], dr) {
                        any_cell = true;
                        let x0 = dr.min.x.max(cells[ci].min.x);
                        let x1 = dr.max.x.min(cells[ci].max.x);
                        if !cell_x_cov[ci].iter().any(|&(lo, hi)| lo <= x0 && x1 <= hi) {
                            all_covered = false;
                        }
                    }
                    Ok(())
                });
                !(any_cell && all_covered)
            });
            if residual.is_empty() {
                return Ok(findings);
            }
            // Exact localized rectilinear coverage per residual device: by the Chebyshev
            // triangle inequality, any in-domain path of length `<= max_dist_dbu` reaching
            // `r` stays strictly inside `win = r.bbox().expanded(max_dist_dbu, max_dist_dbu)`.
            let tap_raw_index = SpatialIndex::new(tap_rects.iter().copied());
            let batches: Result<Vec<Vec<Shape>>> = residual
                .par_iter()
                .map(|dev| -> Result<Vec<Shape>> {
                    let win = dev.bbox().expanded(max_dist_dbu, max_dist_dbu);
                    let mut local_taps: Vec<Shape> = Vec::new();
                    tap_raw_index.visit(win, |ti| {
                        if let Some(clipped) = tap_rects[ti].intersection(win)
                            && clipped.area() > 0
                        {
                            local_taps.push(Shape::rectangle(clipped)?);
                        }
                        Ok(())
                    })?;
                    if local_taps.is_empty() {
                        return Ok(vec![dev.clone()]);
                    }
                    let mut local_cells: Vec<BBox> = Vec::new();
                    cell_index.visit(win, |ci| {
                        if let Some(clipped) = cells[ci].intersection(win)
                            && clipped.area() > 0
                        {
                            local_cells.push(clipped);
                        }
                        Ok(())
                    })?;
                    let local_ties = Region::new(local_taps).normalized(limits)?;
                    let coverage =
                        rectilinear_coverage(&local_cells, &local_ties, max_dist_dbu, limits)?;
                    let mut out = Vec::new();
                    for gap in Region::new(vec![dev.clone()])
                        .boolean(&coverage, Boolean::Not, limits)?
                        .to_shapes()
                    {
                        out.push(gap.clone());
                    }
                    Ok(out)
                })
                .collect();
            for batch in batches? {
                for f in batch {
                    findings.push(f);
                }
            }
            return Ok(findings);
        }
        if residual.is_empty() {
            return Ok(findings);
        }
        let residual = Region::new(residual);
        let gaps = well_gaps(&portion, &ties, &residual, max_dist_dbu, limits)?;
        for gap in gaps.iter() {
            findings.push(gap);
        }
        return Ok(findings);
    }
    let active = active.normalized(limits)?;
    let taps = taps.normalized(limits)?;
    let active_index = active.index();
    let taps_index = taps.index();
    let eval_domain = |shape: &Shape| -> Result<Vec<Shape>> {
        let portion = Region::new(vec![shape.clone()]);
        let domain = IndexedShape::new(shape);
        // A thin guard ring can surround the entire die. Only intersect
        // uncertain candidates with its boundary. Clipping a subset of a
        // normalized region cannot create new overlaps with the retained
        // shapes, so we can concatenate the results and restore their order.
        let clip = |region: &Region, index: &SpatialIndex| -> Result<Region> {
            let mut inside = Vec::new();
            let mut boundary = Vec::new();
            index.visit(shape.bbox(), |i| {
                let s = &region.shape(i);
                if domain.contains_box(s.bbox()) {
                    inside.push(s.clone());
                } else if domain.touches(&IndexedShape::new(s)) {
                    boundary.push(s.clone());
                }
                Ok(())
            })?;
            if !boundary.is_empty() {
                let clipped = Region::new(boundary).boolean(&portion, Boolean::And, limits)?;
                limits.shapes(inside.len().saturating_add(clipped.len()))?;
                inside.extend(clipped.into_shapes());
            }
            inside.sort_unstable();
            Ok(Region::from_normalized(inside))
        };
        let devices = clip(&active, active_index)?;
        if devices.is_empty() {
            return Ok(Vec::new());
        }
        let ties = clip(&taps, taps_index)?;
        if shape.as_rect().is_some() && !ties.is_empty() {
            let mut tap_rects: Vec<BBox> = Vec::with_capacity(ties.len());
            for t in ties.iter() {
                if let Some(r) = t.as_rect() {
                    tap_rects.push(r);
                } else if t.manhattan() {
                    tap_rects.extend(Region::new(vec![t.clone()]).manhattan_rectangles(limits)?);
                }
            }
            if !tap_rects.is_empty() {
                let tap_index = SpatialIndex::new(
                    tap_rects
                        .iter()
                        .map(|b| b.expanded(max_dist_dbu, max_dist_dbu)),
                );
                let uncovered: Vec<Shape> = devices
                    .to_shapes()
                    .iter()
                    .filter(|d| {
                        let dr = d.bbox();
                        !tap_index.any(dr, |ti| {
                            tap_rects[ti]
                                .expanded(max_dist_dbu, max_dist_dbu)
                                .contains(dr)
                        })
                    })
                    .cloned()
                    .collect();
                if uncovered.is_empty() {
                    return Ok(Vec::new());
                }
                let coverage = ties.size(max_dist_dbu, max_dist_dbu, limits)?;
                let mut local = Vec::new();
                for gap in Region::new(uncovered)
                    .boolean(&coverage, Boolean::Not, limits)?
                    .to_shapes()
                {
                    local.push(gap.clone());
                }
                return Ok(local);
            }
        }
        let gaps = well_gaps(&portion, &ties, &devices, max_dist_dbu, limits)?;
        let mut local = Vec::new();
        for gap in gaps.iter() {
            local.push(gap.clone());
        }
        Ok(local)
    };
    if domain_shapes.len() >= 4 {
        let batches: Result<Vec<Vec<Shape>>> = domain_shapes.par_iter().map(eval_domain).collect();
        for batch in batches? {
            for f in batch {
                findings.push(f);
            }
        }
    } else {
        for shape in &domain_shapes {
            for f in eval_domain(shape)? {
                findings.push(f);
            }
        }
    }
    Ok(findings)
}

/// Return uncovered device material, including for a non-rectangular well.
/// All bounds below concern the same exact, already clipped device shapes.
fn well_gaps(
    domain: &Region,
    ties: &Region,
    devices: &Region,
    max: i64,
    limits: ResourceLimits,
) -> Result<Region> {
    if ties.is_empty() {
        return devices.normalized(limits);
    }
    let grown = ties.size(max, max, limits)?;
    let gaps = |cover: &Region| devices.boolean(cover, Boolean::Not, limits);
    // Straight paths suffice in a rectangle, or if the whole unconstrained
    // expansion lies in the domain.
    if (domain.len() == 1 && domain.all_rectangles())
        || grown.boolean(domain, Boolean::Not, limits)?.is_empty()
    {
        return gaps(&grown);
    }
    if domain
        .polygons()
        .iter()
        .chain(ties.polygons())
        .all(Shape::manhattan)
    {
        let cells = domain.manhattan_rectangles(limits)?;
        return gaps(&rectilinear_coverage(&cells, ties, max, limits)?);
    }

    // Removing boxes along every diagonal gives subsets of both the domain
    // and the tap sources. Adding them gives supersets. Reachability is
    // monotone in both sets, so the exact uncovered device set is nested
    // between the two computed differences. Equal area is therefore a
    // certificate of equality for regularized polygon sets. The step only
    // controls proof cost and tightness. It never sets output precision.
    let bound = |op| -> Result<Region> {
        let step = (max / 10).max(1);
        let cells = axis_bound(domain, op, step, limits)?.manhattan_rectangles(limits)?;
        let seeds = axis_bound(ties, op, step, limits)?;
        gaps(&rectilinear_coverage(&cells, &seeds, max, limits)?)
    };
    let possible_gaps = bound(Boolean::Not)?;
    if possible_gaps.is_empty()
        || possible_gaps.area2() == gaps(&grown)?.area2()
        || possible_gaps.area2() == bound(Boolean::Or)?.area2()
    {
        return Ok(possible_gaps);
    }
    Err(Error::new(
        "geometry.not_manhattan",
        "angled well or tap prevents an exact coverage certificate",
    ))
}

/// Cover diagonal edges by closed boxes with integral DBU corners. Removing
/// or adding the boxes eliminates the diagonals without moving any edge.
fn axis_bound(region: &Region, op: Boolean, step: i64, limits: ResourceLimits) -> Result<Region> {
    let mut boxes = Vec::new();
    for shape in region.polygons().iter().filter(|s| !s.manhattan()) {
        for edge in shape.edges() {
            if edge.horizontal() || edge.vertical() {
                continue;
            }
            let (dx, dy) = (edge.end.x - edge.start.x, edge.end.y - edge.start.y);
            if dx.abs() != dy.abs() {
                return Err(Error::new(
                    "geometry.not_manhattan",
                    "coverage certificate requires 45 degree edges",
                ));
            }
            let mut start = edge.start;
            while start != edge.end {
                let n = step.min((edge.end.x - start.x).abs());
                let end = start.translated(dx.signum() * n, dy.signum() * n)?;
                limits.shapes(boxes.len() + 1)?;
                limits.memory_for(boxes.len() + 1, 240)?;
                boxes.push(Shape::rectangle(BBox::from_points(start, end))?);
                start = end;
            }
        }
    }
    if boxes.is_empty() {
        return Ok(region.clone());
    }
    region.boolean(&Region::new(boxes), op, limits)
}

/// Propagate Chebyshev-distance coverage through a disjoint rectangular
/// decomposition. Arrival at a portal is allowed only from its own domain.
fn rectilinear_coverage(
    cells: &[BBox],
    ties: &Region,
    max: i64,
    limits: ResourceLimits,
) -> Result<Region> {
    // Restricting a Chebyshev distance front to a portal gives an
    // earliest-arrival interval. Distance grows linearly away from that
    // interval, so a later portal arrival cannot improve the onward path.
    let index = SpatialIndex::new(cells.iter().copied());
    let mut queue = std::collections::VecDeque::new();
    let mut best = vec![Vec::<(BBox, i64)>::new(); cells.len()];
    let mut enqueued = 0usize;
    let mut push =
        |best: &mut [Vec<(BBox, i64)>], i: usize, source: BBox, cost: i64| -> Result<bool> {
            // A front that could have reached the whole seed by this time
            // subsumes every path continuing from it through this convex cell.
            if best[i]
                .iter()
                .any(|&(b, t)| t <= cost && b.expanded(cost - t, cost - t).contains(source))
            {
                return Ok(false);
            }
            best[i].retain(|&(b, t)| t < cost || !source.expanded(t - cost, t - cost).contains(b));
            enqueued = enqueued.saturating_add(1);
            limits.memory_for(enqueued, 192)?;
            best[i].push((source, cost));
            Ok(true)
        };
    for shape in ties.iter() {
        let strips = Region::new(vec![shape.clone()]).manhattan_rectangles(limits)?;
        for strip in strips {
            index.visit(strip, |i| {
                if let Some(source) = cells[i].intersection(strip)
                    && push(&mut best, i, source, 0)?
                {
                    queue.push_back((i, source, 0));
                }
                Ok(())
            })?;
        }
    }
    let mut output = Vec::new();
    while let Some((i, source, cost)) = queue.pop_front() {
        if !best[i].contains(&(source, cost)) {
            continue;
        }
        let remaining = max - cost;
        // Within a rectangle the Chebyshev ball is itself a rectangle.
        if let Some(fill) = cells[i].intersection(source.expanded(remaining, remaining))
            && fill.area() > 0
        {
            limits.shapes(output.len() + 1)?;
            output.push(Shape::rectangle(fill)?);
        }
        index.visit(cells[i], |j| {
            if i == j {
                return Ok(());
            }
            let Some(portal) = cells[i].intersection(cells[j]) else {
                return Ok(());
            };
            let (dx, dy) = box_gaps(source, portal);
            let arrival = cost + dx.max(dy) as i64;
            if arrival > max {
                return Ok(());
            }
            let Some(seed) =
                portal.intersection(source.expanded(dx.max(dy) as i64, dx.max(dy) as i64))
            else {
                return Ok(());
            };
            if push(&mut best, j, seed, arrival)? {
                queue.push_back((j, seed, arrival));
            }
            Ok(())
        })?;
    }
    Region::union_boxes(output, limits)
}

#[cfg(test)]
mod index_tests {
    use super::*;
    #[test]
    fn first_crossing_and_closed_rectangle_queries_match_winding() {
        let limits = ResourceLimits::default();
        for dx in [0, -(1i64 << 33)] {
            let outer = Shape::rectangle(BBox::new(dx - 20, -20, dx + 20, 20)).unwrap();
            let holes: Vec<_> = (-2..=2)
                .map(|i| {
                    Shape::rectangle(BBox::new(dx + i * 7 - 2, -15, dx + i * 7 + 2, 15)).unwrap()
                })
                .collect();
            let canonical = Region::new(vec![outer])
                .boolean(&Region::new(holes), Boolean::Not, limits)
                .unwrap();
            let index = PolygonIndex::new(&canonical);
            let poly = index.get(0).unwrap();
            assert!(poly.edge_index.as_deref().unwrap().2);
            for x in -43..=43 {
                for y in -43..=43 {
                    let x2 = i128::from(dx) * 2 + x;
                    assert_eq!(
                        poly.contains_twice(x2, y),
                        poly.shape().contains_twice(x2, y)
                    );
                    let a = dx + x as i64;
                    let b = y as i64;
                    let r = Shape::rectangle(BBox::new(a, b, a + 3, b + 1)).unwrap();
                    assert_eq!(
                        poly.touches(&IndexedShape::new(&r)),
                        poly.shape().touches(&r)
                    );
                }
            }
        }
        let angled = Shape::polygon(
            vec![Point::new(-8, 0), Point::new(0, 7), Point::new(12, 1)],
            vec![],
        )
        .unwrap();
        for x in -10..=12 {
            for y in -4..=8 {
                let r = Shape::rectangle(BBox::new(x, y, x + 2, y + 2)).unwrap();
                assert_eq!(
                    IndexedShape::new(&angled).touches(&IndexedShape::new(&r)),
                    angled.touches(&r)
                );
            }
        }
    }
}
