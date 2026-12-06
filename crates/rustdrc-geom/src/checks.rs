use num_rational::BigRational;
use serde::{Deserialize, Serialize};

use crate::distance::{box_gaps, edge_distance, projection, separation, squared_over};
use crate::primitives::{big, corner, dot, ring_edges};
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
    let mut findings = Findings::new(limits);
    let target2 = Metric::Euclidean.target(min_width_dbu);
    for shape in region.shapes() {
        let bbox = shape.bbox();
        if let Some(rect) = shape.as_rect() {
            let width = rect.width().min(rect.height());
            if width < min_width_dbu {
                findings.push(Finding::new(
                    bbox,
                    Vec::new(),
                    Some(measurement("dbu", width)),
                    measurement("dbu", min_width_dbu),
                ))?;
            }
            continue;
        }
        boundary_gaps(shape, min_width_dbu, true, |a, b, d2| {
            findings.push(distance_finding(
                a.bbox().union(b.bbox()),
                vec![a, b],
                Metric::Euclidean,
                &d2,
                &target2,
            ))
        })?;
    }
    Ok(findings.items)
}

pub fn check_notch(
    region: &Region,
    min_notch_dbu: i64,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let target2 = Metric::Euclidean.target(min_notch_dbu);
    for shape in region
        .shapes()
        .iter()
        .filter(|shape| shape.as_rect().is_none())
    {
        boundary_gaps(shape, min_notch_dbu, false, |a, b, d2| {
            findings.push(distance_finding(
                a.bbox().union(b.bbox()),
                vec![a, b],
                Metric::Euclidean,
                &d2,
                &target2,
            ))
        })?;
    }
    Ok(findings.items)
}

fn boundary_gaps(
    shape: &Shape,
    gap: i64,
    inside: bool,
    mut emit: impl FnMut(Edge, Edge, BigRational) -> Result<()>,
) -> Result<()> {
    let edges = shape.edges();
    let manhattan = edges.iter().all(|edge| edge.manhattan());
    let target2 = i128::from(gap) * i128::from(gap);
    let target = big(target2);
    let index = SpatialIndex::new(edges.iter().map(|e| e.bbox()));
    for (i, &a) in edges.iter().enumerate() {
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
                    && visible_orthogonal_chord(shape, &edges, a, b, lo, hi, inside)
                {
                    emit(a, b, big(i128::from(d).pow(2)))?;
                }
            } else if crate::primitives::cross(a.vector(), b.vector()) == 0 {
                if let Some((d, _)) = projection(a, b)
                    && d < target
                    && d > big(0)
                    && (a.side(b.start) > 0) == inside
                    && visible_parallel_chord(shape, &edges, a, b, inside)
                {
                    emit(a, b, d)?;
                }
            } else if a.end == b.start || b.end == a.start {
                let turn = if a.end == b.start {
                    corner(a.start, a.end, b.end)
                } else {
                    corner(b.start, b.end, a.end)
                };
                if (inside && turn == Corner::Convex) || (!inside && turn == Corner::Concave) {
                    emit(a, b, big(0))?;
                }
            } else if let Some(d) = visible_nonparallel_gap(shape, &edges, a, b, inside, &target) {
                emit(a, b, d)?;
            }
            Ok(())
        })?;
    }
    Ok(())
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

fn visible_orthogonal_chord(
    shape: &Shape,
    edges: &[Edge],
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
    let mut blockers = Vec::new();
    for e in edges {
        if *e == a || *e == b {
            continue;
        }
        let (n0, n1) = (normal(e.start), normal(e.end));
        if n0.max(n1) <= p0 || n0.min(n1) >= p1 {
            continue;
        }
        let (t0, t1) = (tangent(e.start), tangent(e.end));
        let (l, r) = (t0.min(t1).max(lo), t0.max(t1).min(hi));
        if l <= r {
            blockers.push((l, r));
        }
    }
    blockers.sort_unstable();
    let test = |l, r| {
        let u = i128::from(l) + i128::from(r);
        let (x, y) = if horizontal { (u, fixed2) } else { (fixed2, u) };
        shape.contains_twice(x, y) == inside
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
    if labels.is_some_and(|labels| labels.len() != region.shapes().len())
        || labels.is_none() && mode != SameNetMode::Any
    {
        return Err(Error::new(
            "geometry.net_labels",
            "spacing labels must cover every shape",
        ));
    }
    spacing(region, region, true, distance, metric, limits, |i, j| {
        let same = labels.is_some_and(|labels| labels[i] == labels[j]);
        mode == SameNetMode::Any || (mode == SameNetMode::SameNet) == same
    })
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
    spacing(a, b, false, min_space_dbu, metric, limits, |i, j| {
        !allow_interaction || !a.shapes()[i].touches(&b.shapes()[j])
    })
}

fn spacing(
    a: &Region,
    b: &Region,
    same_layer: bool,
    distance: i64,
    metric: Metric,
    limits: ResourceLimits,
    filter: impl Fn(usize, usize) -> bool,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let target = metric.target(distance);
    let d = i128::from(distance);
    let target_int = if metric == Metric::Manhattan {
        d
    } else {
        d * d
    };
    limits.memory_for(b.shapes().len(), 128)?;
    let index = SpatialIndex::new(b.shapes().iter().map(Shape::bbox));
    for (i, x) in a.shapes().iter().enumerate() {
        index.visit(x.bbox().expanded(distance, distance), |j| {
            if same_layer && j <= i || !filter(i, j) {
                return Ok(());
            }
            let y = &b.shapes()[j];
            let (dx, dy) = box_gaps(x.bbox(), y.bbox());
            if (if metric == Metric::Manhattan {
                dx + dy
            } else {
                dx * dx + dy * dy
            }) >= target_int
            {
                return Ok(());
            }
            if let Some((actual, edges)) = separation(x, y, metric, target_int)
                && actual < target
            {
                findings.push(distance_finding(
                    x.bbox().union(y.bbox()),
                    edges,
                    metric,
                    &actual,
                    &target,
                ))?;
            }
            Ok(())
        })?;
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
    let width = Metric::Projection.target(wide_width_dbu);
    let run = Metric::Projection.target(wide_length_dbu);
    let index = SpatialIndex::new(region.shapes().iter().map(Shape::bbox));
    for (i, a) in region.shapes().iter().enumerate() {
        index.visit(a.bbox().expanded(min_space_dbu, min_space_dbu), |j| {
            if j < i {
                return Ok(());
            }
            let b = &region.shapes()[j];
            let b_edges = b.edges();
            for (p, x) in a.edges().into_iter().enumerate() {
                for (q, &y) in b_edges.iter().enumerate() {
                    if i == j && p >= q || dot(x.vector(), y.vector()) >= 0 || x.side(y.start) >= 0
                    {
                        continue;
                    }
                    if let Some((gap, prl)) = projection(x, y)
                        && gap < distance
                        && prl >= run
                        && (has_width(a, x, &width, &run) || has_width(b, y, &width, &run))
                    {
                        findings.push(distance_finding(
                            x.bbox().union(y.bbox()),
                            vec![x, y],
                            Metric::Projection,
                            &gap,
                            &distance,
                        ))?;
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok(findings.items)
}

fn has_width(shape: &Shape, edge: Edge, width: &BigRational, run: &BigRational) -> bool {
    if let Some(rect) = shape.as_rect() {
        let n = if edge.horizontal() {
            rect.height()
        } else {
            rect.width()
        };
        return big(i128::from(n) * i128::from(n)) >= *width;
    }
    // Consider the nearest facing boundary in the prismatic run.
    shape
        .edges()
        .into_iter()
        .filter(|b| dot(edge.vector(), b.vector()) < 0 && edge.side(b.start) > 0)
        .filter_map(|b| projection(edge, b))
        .filter(|(_, span)| span >= run)
        .map(|(d, _)| d)
        .min()
        .is_some_and(|d| d >= *width)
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
    let index = SpatialIndex::new(region.shapes().iter().map(Shape::bbox));
    for (i, shape) in region.shapes().iter().enumerate() {
        for edge in eol_edges(shape, eol_width_dbu) {
            index.visit(edge.bbox().expanded(halo, halo), |j| {
                for other in region.shapes()[j].edges() {
                    if i == j && edge.touches(other) {
                        continue;
                    }
                    if edge.side(other.start) >= 0 && edge.side(other.end) >= 0 {
                        continue;
                    }
                    let v = edge.vector();
                    let p = dot(v, edge.start.vector_to(other.start));
                    let q = dot(v, edge.start.vector_to(other.end));
                    let len = edge.length_squared();
                    let outside_projected = (-p.max(q)).max(p.min(q) - len).max(0);
                    if squared_over(outside_projected, len) > within {
                        continue;
                    }
                    let parallel = projection(edge, other);
                    if min_prl_dbu > 0
                        && parallel.as_ref().is_none_or(|(_, run)| *run < required_run)
                    {
                        continue;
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
                        findings.push(distance_finding(
                            edge.bbox().union(other.bbox()),
                            vec![edge, other],
                            Metric::Euclidean,
                            &gap,
                            &threshold,
                        ))?;
                    }
                }
                Ok(())
            })?;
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
    let index = SpatialIndex::new(inner.shapes().iter().map(Shape::bbox));
    for shape in outer.shapes() {
        for cap in eol_edges_with_side_runs(shape, max_width_dbu, min_run_dbu)
            .into_iter()
            .filter(|e| e.manhattan())
        {
            index.visit(cap.bbox().expanded(min_enc_dbu, min_enc_dbu), |i| {
                let cut = &inner.shapes()[i];
                if !shape.bbox().contains(cut.bbox()) {
                    return Ok(());
                }
                for edge in cut.edges() {
                    if cap.side(edge.start) < 0 || dot(cap.vector(), edge.vector()) <= 0 {
                        continue;
                    }
                    if let Some((gap, _)) = projection(cap, edge)
                        && gap < threshold
                    {
                        findings.push(distance_finding(
                            cap.bbox().union(edge.bbox()),
                            vec![cap, edge],
                            Metric::Projection,
                            &gap,
                            &threshold,
                        ))?;
                    }
                }
                Ok(())
            })?;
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
    let index = SpatialIndex::new(outer.shapes().iter().map(Shape::bbox));
    for inside in inner.shapes() {
        let bbox = inside.bbox();
        let mut candidates = Vec::new();
        index.visit(bbox, |i| {
            if outer.shapes()[i].bbox().contains(bbox) {
                candidates.push(&outer.shapes()[i]);
            }
            Ok(())
        })?;
        let fits = |x, y| -> Result<bool> {
            if let Some(rect) = inside.as_rect() {
                let expanded = rect.expanded(x, y);
                return Ok(candidates.iter().any(|outer| contains_box(outer, expanded)));
            }
            let expanded = Region::new(vec![inside.clone()]).size(x, y, limits)?;
            for target in candidates.iter().filter(|target| {
                expanded
                    .bbox()
                    .is_some_and(|bbs| target.bbox().contains(bbs))
            }) {
                if expanded
                    .boolean(&Region::new(vec![(*target).clone()]), Boolean::Not, limits)?
                    .is_empty()
                {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let base_ok = fits(min_enc_dbu, min_enc_dbu)?;
        let opposite = opposite_dbu.unwrap_or(min_enc_dbu);
        let opposite_ok = base_ok
            && (opposite == min_enc_dbu
                || fits(opposite, min_enc_dbu)?
                || fits(min_enc_dbu, opposite)?);
        if opposite_ok {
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
        findings.push(Finding::new(
            bbox,
            Vec::new(),
            contains.then(|| measurement("dbu", lo)),
            measurement("dbu", required),
        ))?;
    }
    Ok(findings.items)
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
    let normalized = region.shapes();
    let labels = region.component_labels(limits)?;
    let mut parts = std::collections::BTreeMap::new();
    for (index, shape) in normalized.iter().enumerate() {
        let (bbox, area) = parts.entry(labels[index]).or_insert((shape.bbox(), 0));
        *bbox = bbox.union(shape.bbox());
        *area += shape.area2();
    }
    for (bbox, area) in parts.into_values() {
        area_finding(&mut findings, bbox, area, min_area_dbu2)?;
    }
    Ok(findings.items)
}

pub fn check_min_hole_area(
    region: &Region,
    min_hole_area_dbu2: &BigRational,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut findings = Findings::new(limits);
    let explicit_hole = region
        .shapes()
        .iter()
        .any(|shape| shape.holes().next().is_some());
    let point_contacts = !explicit_hole
        && region
            .component_labels(limits)?
            .into_iter()
            .enumerate()
            .any(|(i, label)| i != label);
    if explicit_hole || point_contacts {
        for hole in region.enclosed_holes(limits)?.shapes() {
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
    if grid_dbu <= 0 {
        return Err(Error::new(
            "geometry.grid",
            "manufacturing grid must be positive",
        ));
    }
    let mut findings = Findings::new(limits);
    let mut vertices = std::collections::BTreeSet::new();
    for shape in region.shapes() {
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
    let decision = if region.shapes().iter().all(Shape::manhattan) {
        let mut strips = Vec::new();
        for shape in region.shapes() {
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
        let index = SpatialIndex::new(region.shapes().iter().map(Shape::bbox));
        for bbox in windows {
            let mut intersecting = Vec::new();
            index.visit(bbox, |i| {
                intersecting.push(region.shapes()[i].clone());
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
    let Some(bbox) = active.bbox() else {
        return Ok(findings.items);
    };
    let domain = match side {
        WellSide::Inside => well.clone(),
        WellSide::Outside => {
            let bbox = taps.bbox().map_or(bbox, |t| bbox.union(t));
            let bounds = bbox.expanded(max_dist_dbu, max_dist_dbu);
            Region::new(vec![Shape::rectangle(bounds)?]).boolean(well, Boolean::Not, limits)?
        }
    };
    for shape in domain.shapes() {
        let portion = Region::new(vec![shape.clone()]);
        let devices = active.boolean(&portion, Boolean::And, limits)?;
        if devices.is_empty() {
            continue;
        }
        let ties = taps.boolean(&portion, Boolean::And, limits)?;
        let coverage = if ties.is_empty() {
            Region::default()
        } else if shape.as_rect().is_some() {
            ties.size(max_dist_dbu, max_dist_dbu, limits)?
        } else {
            well_coverage(&portion, &ties, max_dist_dbu, limits)?
        };
        for gap in devices.boolean(&coverage, Boolean::Not, limits)?.shapes() {
            findings.push(Finding::new(
                gap.bbox(),
                Vec::new(),
                None,
                measurement("dbu", max_dist_dbu),
            ))?;
        }
    }
    Ok(findings.items)
}

/// Propagate Chebyshev-distance coverage through a disjoint rectangular
/// decomposition. Arrival at a portal is allowed only from its own domain.
fn well_coverage(
    domain: &Region,
    ties: &Region,
    max: i64,
    limits: ResourceLimits,
) -> Result<Region> {
    // When the unconstrained expansion lies inside the domain, every witness
    // has a straight in-domain path.
    let grown = ties.size(max, max, limits)?;
    if grown.boolean(domain, Boolean::Not, limits)?.is_empty() {
        return Ok(grown);
    }
    let cells = domain.manhattan_rectangles(limits)?;
    crate::checks::rectilinear_coverage(&cells, ties, max, limits)
}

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
    let mut best = std::collections::BTreeMap::new();
    for shape in ties.shapes() {
        let strips = Region::new(vec![shape.clone()]).manhattan_rectangles(limits)?;
        for strip in strips {
            index.visit(strip, |i| {
                if let Some(source) = cells[i].intersection(strip) {
                    best.insert((i, source), 0);
                    queue.push_back((i, source, 0));
                }
                Ok(())
            })?;
        }
    }
    let mut output = Vec::new();
    while let Some((i, source, cost)) = queue.pop_front() {
        if best[&(i, source)] < cost {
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
            if best.get(&(j, seed)).is_none_or(|old| arrival < *old) {
                limits.memory_for(best.len() + 1, 192)?;
                best.insert((j, seed), arrival);
                queue.push_back((j, seed, arrival));
            }
            Ok(())
        })?;
    }
    Region::new(output).normalized(limits)
}
