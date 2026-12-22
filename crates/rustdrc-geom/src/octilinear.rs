//! Exact arrangement for horizontal, vertical and 45 degree boundaries.
//! Intersections live on the half-DBU grid. Keep those internal points until
//! both adjacent faces have been classified, just like the rational fallback.

use crate::IndexedShape;
use crate::primitives::cross;
use crate::{BBox, Boolean, Edge, Error, Point, ResourceLimits, Result, Shape, SpatialIndex};

fn twice(p: Point) -> Point {
    Point::new(2 * p.x, 2 * p.y)
}

fn split(a: Edge, b: Edge, points: &mut Vec<Point>) {
    let dir = |e: Edge| {
        (
            (e.end.x - e.start.x).signum(),
            (e.end.y - e.start.y).signum(),
        )
    };
    let (ax, ay) = dir(a);
    let (bx, by) = dir(b);
    let det = ax * by - ay * bx;
    let offset = (b.start.x - a.start.x) * by - (b.start.y - a.start.y) * bx;
    if det == 0 {
        if offset == 0 {
            for p in [b.start, b.end] {
                if a.bbox().contains(BBox::from_points(p, p)) {
                    points.push(twice(p));
                }
            }
        }
        return;
    }
    // Unit directions give a determinant of ±1 or ±2; the coordinate
    // bound leaves at least 15 spare bits even for disjoint line crossings.
    let t = 2 * offset / det;
    let p = Point::new(2 * a.start.x + t * ax, 2 * a.start.y + t * ay);
    let within =
        |e: Edge| BBox::from_points(twice(e.start), twice(e.end)).contains(BBox::from_points(p, p));
    if within(a) && within(b) {
        points.push(p);
    }
}

fn lattice(p: Point) -> Result<Point> {
    if p.x % 2 != 0 || p.y % 2 != 0 {
        return Err(Error::new(
            "geometry.non_integral_vertex",
            format!("Boolean result intersects at ({}/2, {}/2) DBU", p.x, p.y),
        ));
    }
    Ok(Point::new(p.x / 2, p.y / 2))
}

// A ray starts at the fragment midpoint plus an infinitesimal along
// either normal. Only ties require the sign of that infinitesimal.
fn winding(e: Edge, mid4: Point, normal: (i128, i128)) -> i64 {
    let above = |y| mid4.y > 4 * y || mid4.y == 4 * y && normal.1 >= 0;
    let (a, b) = (above(e.start.y), above(e.end.y));
    if a == b {
        return 0;
    }
    let v = e.vector();
    let side = cross(
        v,
        (
            i128::from(mid4.x - 4 * e.start.x),
            i128::from(mid4.y - 4 * e.start.y),
        ),
    );
    let sign = if side == 0 { cross(v, normal) } else { side };
    if a && sign > 0 {
        1
    } else if b && sign < 0 {
        -1
    } else {
        0
    }
}

pub(crate) fn boundary(
    input: &[(&Shape, usize)],
    op: Boolean,
    limits: ResourceLimits,
) -> Result<Vec<Edge>> {
    let count = input.iter().map(|(s, _)| s.vertex_count()).sum();
    limits.memory_for(count, 640)?;
    let edges: Vec<_> = input.iter().flat_map(|(s, _)| s.edges()).collect();
    let index = SpatialIndex::new(edges.iter().map(|e| e.bbox()));
    let mut fragments = Vec::with_capacity(count);
    let mut work = 0usize;
    let mut charge = |n: usize| {
        work = work.saturating_add(n);
        if work > limits.max_memory_bytes / 8 {
            return Err(Error::limit(
                "limit.geometry_work",
                work,
                limits.max_memory_bytes / 8,
            ));
        }
        Ok(())
    };
    let mut points = Vec::new();
    for (i, &e) in edges.iter().enumerate() {
        points.clear();
        points.extend([twice(e.start), twice(e.end)]);
        index.visit(e.bbox(), |j| {
            if j != i {
                charge(1)?;
                split(e, edges[j], &mut points);
                limits.memory_for(points.len(), 32)?;
            }
            Ok(())
        })?;
        points.sort_unstable();
        points.dedup();
        limits.memory_for(fragments.len().saturating_add(points.len() - 1), 160)?;
        fragments.extend(points.windows(2).map(|p| Edge::new(p[0], p[1])));
    }
    drop(index);
    drop(edges);
    fragments.sort_unstable();
    fragments.dedup();
    let shapes = SpatialIndex::new(input.iter().map(|(s, _)| s.bbox()));
    let indexed: Vec<_> = input.iter().map(|(s, _)| IndexedShape::new(s)).collect();
    let mut result = Vec::new();
    for f in fragments {
        let mid = Point::new(f.start.x + f.end.x, f.start.y + f.end.y);
        let (dx, dy) = f.vector();
        let p = Point::new(mid.x.div_euclid(4), mid.y.div_euclid(4));
        let mut left = [0i64; 2];
        let mut right = [0i64; 2];
        // An entire ring outside the query has winding zero. Avoid testing
        // unrelated edges even when one enclosing ring joins many components.
        shapes.visit(BBox::from_points(p, p), |i| {
            let (s, side) = input[i];
            let ray = BBox::new(p.x, p.y, s.bbox().max.x, p.y);
            let mut visits = 0;
            indexed[i].visit_edges(ray, |e| {
                visits += 1;
                left[side] += winding(e, mid, (-dy, dx));
                right[side] += winding(e, mid, (dy, -dx));
            });
            charge(visits)
        })?;
        let filled = op.apply(left[0] > 0, left[1] > 0);
        if filled != op.apply(right[0] > 0, right[1] > 0) {
            let (a, b) = (lattice(f.start)?, lattice(f.end)?);
            result.push(if filled {
                Edge::new(a, b)
            } else {
                Edge::new(b, a)
            });
        }
    }
    Ok(result)
}
