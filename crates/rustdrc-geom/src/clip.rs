//! Rectangular clipping and seam removal on the integer lattice.
use crate::boolean::trace;
use crate::primitives::ring_edges;
use crate::{BBox, Edge, Error, Point, Region, RegionBuilder, ResourceLimits, Result, Shape};
use rayon::prelude::*;

impl Shape {
    pub fn octilinear(&self) -> bool {
        !self.any_edge(|e| {
            let (x, y) = e.vector();
            x != 0 && y != 0 && x.abs() != y.abs()
        })
    }

    /// Sutherland-Hodgman on signed rings. A concave outline may split, or
    /// a hole may open onto a side. Cancel the coincident return segments
    /// and trace the surviving faces before constructing any shapes.
    pub fn clipped(&self, window: BBox, limits: ResourceLimits) -> Result<Vec<Self>> {
        let Some(overlap) = self.bbox().intersection(window).filter(|b| b.area() > 0) else {
            return Ok(vec![]);
        };
        if window.contains(self.bbox()) {
            return Ok(vec![self.clone()]);
        }
        if self.as_rect().is_some() {
            return Ok(vec![Self::rectangle(overlap)?]);
        }
        if !self.octilinear() {
            return Err(Error::new(
                "geometry.clip_angle",
                "non-octilinear edge needs whole-shape evaluation",
            ));
        }
        limits.memory_for(self.vertex_count(), 512)?;
        let mut edges = Vec::new();
        self.visit_rings(|ring| {
            let mut input = ring.to_vec();
            let mut out = Vec::new();
            for (horizontal, k, lower) in [
                (false, window.min.x, true),
                (false, window.max.x, false),
                (true, window.min.y, true),
                (true, window.max.y, false),
            ] {
                out.clear();
                let axis = |p: Point| if horizontal { p.y } else { p.x };
                let inside = |p| if lower { axis(p) >= k } else { axis(p) <= k };
                for Edge { start: a, end: b } in ring_edges(&input) {
                    if inside(a) {
                        out.push(a);
                    }
                    if inside(a) != inside(b) {
                        // The slope in the clipped coordinate is 0 or ±1.
                        let delta = k - axis(a);
                        let d = axis(b) - axis(a);
                        out.push(Point::new(
                            a.x + ((b.x - a.x) / d) * delta,
                            a.y + ((b.y - a.y) / d) * delta,
                        ));
                    }
                }
                std::mem::swap(&mut input, &mut out);
            }
            edges.extend(ring_edges(&input).filter(|e| e.start != e.end));
        });
        join_edges(edges, limits)
    }
}

/// Input pieces have pairwise disjoint interiors. Only axis-aligned edges
/// can coincide across the partition. Preserve all breakpoints until trace
/// has resolved the outgoing edge at every point contact.
pub(crate) fn join_edges(edges: Vec<Edge>, limits: ResourceLimits) -> Result<Vec<Shape>> {
    limits.memory_for(edges.len(), 256)?;
    let mut events = Vec::new();
    let mut keep = Vec::new();
    for e in edges {
        let (vertical, line, a, b) = if e.vertical() {
            (true, e.start.x, e.start.y, e.end.y)
        } else if e.horizontal() {
            (false, e.start.y, e.start.x, e.end.x)
        } else {
            keep.push(e);
            continue;
        };
        events.push((vertical, line, a, 1i64));
        events.push((vertical, line, b, -1));
    }
    if events.len() >= 32768 {
        events.par_sort_unstable();
    } else {
        events.sort_unstable();
    }
    for line in events.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
        let (vertical, k, mut last, _) = line[0];
        let point = |s| {
            if vertical {
                Point::new(k, s)
            } else {
                Point::new(s, k)
            }
        };
        let mut winding = 0;
        for &(_, _, v, delta) in line {
            if v != last && winding != 0 {
                let (a, b) = (point(last), point(v));
                keep.push(if winding > 0 {
                    Edge::new(a, b)
                } else {
                    Edge::new(b, a)
                });
            }
            last = v;
            winding += delta;
        }
    }
    drop(events);
    trace(keep, limits)
}

impl Region {
    /// Combine interiors and seam pieces from a partition of one normalized
    /// fill. Each interior shell must be complete, separated from all seams.
    pub fn from_partition(
        interior: RegionBuilder,
        seams: Vec<Shape>,
        limits: ResourceLimits,
    ) -> Result<Self> {
        let mut interior = interior;
        let n = seams
            .iter()
            .fold(0usize, |n, s| n.saturating_add(s.vertex_count()));
        let scratch = limits.after_reserving(interior.bytes())?;
        scratch.memory_for(n, 320)?;
        if !seams.is_empty() {
            let mut edges = Vec::with_capacity(n);
            for shape in seams {
                shape.visit_rings(|r| edges.extend(ring_edges(r)));
            }
            for shape in join_edges(edges, scratch)? {
                interior.push(shape);
            }
        }
        limits.shapes(interior.len())?;
        limits.memory(interior.bytes())?;
        let mut region = interior.finish();
        region.normalized = true;
        Ok(region)
    }
}
