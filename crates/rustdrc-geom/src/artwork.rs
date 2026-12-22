//! Predicates on supplied polygon edges, and dimensions of normalized masks.
use crate::primitives::{cross, dot, ring_edges};
use crate::{BBox, Edge, Finding, Measurement, Region, ResourceLimits, Result, Shape};
use num_bigint::BigInt;
use num_rational::BigRational;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnglePolicy {
    OrthogonalOnly,
    OctilinearOnly,
    Acute87,
}

/// IHP's polygon classification uses the half-open bbox/fill ratio range
/// [1.270, 1.276). Use twice the signed area to retain half-DBU² triangles.
pub fn circular(s: &Shape) -> bool {
    let b = s.bbox();
    if b.width() != b.height() || s.vertex_count() < 16 || s.holes().next().is_some() {
        return false;
    }
    let area = s.area2();
    let square = b.area() * 2000;
    1270 * area <= square && square < 1276 * area
}

// For a convex corner let delta = 90 degrees - the interior angle.
// (turn + i*projection) has argument delta, and squared norm |a|²|b|².
// Above slope 1/10 delta already exceeds 3 degrees. In the remaining
// range 0 < 30*delta < 180 degrees, so the real part of the 30th power
// is negative exactly when delta exceeds 3 degrees. No rounded cosine.
fn acute(a: Edge, b: Edge) -> bool {
    let turn = cross(a.vector(), b.vector());
    let projection = -dot(a.vector(), b.vector());
    if turn <= 0 || projection <= 0 {
        return false;
    }
    if 10 * projection >= turn {
        return true;
    }
    if 20 * projection <= turn {
        return false;
    }
    let (mut x, mut y) = (BigInt::from(turn), BigInt::from(projection));
    let (mut re, mut im) = (BigInt::from(1), BigInt::from(0));
    let mut exponent = 30;
    while exponent > 0 {
        if exponent & 1 != 0 {
            (re, im) = (&re * &x - &im * &y, &re * &y + &im * &x);
        }
        exponent >>= 1;
        if exponent != 0 {
            (x, y) = (&x * &x - &y * &y, 2 * &x * &y);
        }
    }
    re < BigInt::from(0)
}

fn push(out: &mut Vec<Finding>, item: Finding, limits: ResourceLimits) -> Result<()> {
    limits.violations(out.len() + 1)?;
    limits.memory_for(out.len() + 1, 512)?;
    out.push(item);
    Ok(())
}

pub fn check_angles(
    region: &Region,
    policy: AnglePolicy,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut out = Vec::new();
    for s in region.polygons() {
        if circular(s) {
            continue;
        }
        let mut status = Ok(());
        s.visit_rings(|r| {
            let mut prev = Edge::new(r[r.len() - 1], r[0]);
            for e in ring_edges(r) {
                if status.is_err() {
                    break;
                }
                let (x, y) = e.vector();
                let (bbox, edges, limit) = match policy {
                    AnglePolicy::Acute87 if acute(prev, e) => {
                        (BBox::from_points(e.start, e.start), vec![prev, e], 87)
                    }
                    AnglePolicy::OrthogonalOnly if !e.manhattan() => (e.bbox(), vec![e], 90),
                    AnglePolicy::OctilinearOnly if !e.manhattan() && x.abs() != y.abs() => {
                        (e.bbox(), vec![e], 45)
                    }
                    _ => {
                        prev = e;
                        continue;
                    }
                };
                status = push(
                    &mut out,
                    Finding::new(
                        bbox,
                        edges,
                        None,
                        Measurement::rational("degrees", limit, 1),
                    ),
                    limits,
                );
                prev = e;
            }
        });
        status?;
    }
    Ok(out)
}

pub fn check_forbidden(region: &Region, limits: ResourceLimits) -> Result<Vec<Finding>> {
    limits.violations(region.len())?;
    limits.memory_for(region.len(), 512)?;
    Ok((0..region.len())
        .map(|i| {
            Finding::new(
                region.bounds(i),
                vec![],
                None,
                Measurement::rational("shapes", 0, 1),
            )
        })
        .collect())
}

pub enum Dimension {
    /// Long side of the axis-aligned bounding box, as in with_bbox_max.
    MaxWidth(i64),
    ExactSize(i64),
    MaxEdge(i64),
    RoundPad {
        allow_octagon: bool,
    },
}

pub fn check_dimension(
    region: &Region,
    dimension: Dimension,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut out = Vec::new();
    for i in 0..region.len() {
        let b = region.bounds(i);
        let w = b.width();
        let h = b.height();
        let (measured, required, unit) = match dimension {
            Dimension::MaxWidth(max) if w.max(h) > max => {
                (i128::from(w.max(h)), i128::from(max), "dbu")
            }
            Dimension::ExactSize(size) if w != size || h != size => (
                i128::from(if w != size { w } else { h }),
                i128::from(size),
                "dbu",
            ),
            Dimension::MaxEdge(max) => {
                let length = region
                    .shape(i)
                    .edges()
                    .into_iter()
                    .map(Edge::length_squared)
                    .max()
                    .unwrap_or_default();
                if length <= i128::from(max).pow(2) {
                    continue;
                }
                (length, i128::from(max).pow(2), "dbu2")
            }
            Dimension::RoundPad { allow_octagon } => {
                let s = region.shape(i);
                if circular(&s)
                    || (allow_octagon
                        && w == h
                        && s.vertex_count() == 8
                        && s.edges().iter().filter(|e| e.vertical()).count() == 2
                        && s.edges().iter().filter(|e| e.horizontal()).count() == 2
                        && s.octilinear())
                {
                    continue;
                }
                (0, 1, "allowed_shape")
            }
            _ => continue,
        };
        push(
            &mut out,
            Finding::new(
                b,
                vec![],
                Some(Measurement::rational(unit, measured, 1)),
                Measurement::rational(unit, required, 1),
            ),
            limits,
        )?;
    }
    Ok(out)
}

pub fn check_max_area(
    region: &Region,
    max: &BigRational,
    global: bool,
    limits: ResourceLimits,
) -> Result<Vec<Finding>> {
    let mut out = Vec::new();
    let mut test = |bbox, area2: i128| -> Result<()> {
        let area = BigRational::new(area2.into(), 2.into());
        if area > *max {
            push(
                &mut out,
                Finding::new(
                    bbox,
                    vec![],
                    Some(Measurement::big("dbu2", &area)),
                    Measurement::big("dbu2", max),
                ),
                limits,
            )?;
        }
        Ok(())
    };
    if global {
        if let Some(b) = region.bbox() {
            test(b, region.area2())?;
        }
    } else {
        for s in region.iter() {
            test(s.bbox(), s.area2())?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Boolean, Point, check_grid, check_hole_window, check_min_hole_area};

    #[test]
    fn exact_boundary_on_both_sides_of_87_degrees() {
        let o = Point::new(0, 0);
        let incoming = Edge::new(Point::new(1, 0), o);
        // tan(3°) lies strictly between the two adjacent rational slopes.
        for scale in [1, 10_000_000] {
            let b = |x: i64| Edge::new(o, Point::new(scale * x, -scale * 1_000_000));
            assert!(!acute(incoming, b(52_407)));
            assert!(acute(incoming, b(52_408)));
            assert!(!acute(incoming, Edge::new(o, Point::new(scale, scale))));
        }
    }

    #[test]
    fn circle_exemption_is_opt_in_for_grid_and_shared_by_angles() {
        // Integer samples of a circle in the first quadrant, repeated by D4.
        let mut points = Vec::new();
        for quarter in 0..4 {
            for (mut x, mut y) in [
                (1000, 0),
                (995, 98),
                (981, 195),
                (957, 290),
                (924, 383),
                (882, 471),
                (831, 556),
                (773, 634),
                (707, 707),
                (634, 773),
                (556, 831),
                (471, 882),
                (383, 924),
                (290, 957),
                (195, 981),
                (98, 995),
            ] {
                for _ in 0..quarter {
                    (x, y) = (-y, x);
                }
                points.push(Point::new(x, y));
            }
        }
        let s = Shape::polygon(points, vec![]).unwrap();
        assert!(circular(&s));
        let r = Region::new(vec![s]);
        let l = ResourceLimits::default();
        assert!(!check_grid(&r, 5, false, l).unwrap().is_empty());
        assert!(check_grid(&r, 5, true, l).unwrap().is_empty());
        assert!(
            check_angles(&r, AnglePolicy::OrthogonalOnly, l)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn window_voids_preserve_islands_and_small_open_pieces() {
        let l = ResourceLimits::default();
        let rect = |a, b, c, d| Region::new(vec![Shape::rectangle(BBox::new(a, b, c, d)).unwrap()]);
        let r = rect(0, 0, 20, 20)
            .boolean(&rect(5, 5, 15, 15), Boolean::Not, l)
            .unwrap()
            .boolean(&rect(6, 6, 14, 14), Boolean::Or, l)
            .unwrap();
        let threshold = BigRational::from_integer(37.into());
        let complete = check_min_hole_area(&r, &threshold, l).unwrap();
        assert_eq!(complete.len(), 1);
        assert_eq!(
            check_hole_window(&r, BBox::new(-1, -1, 21, 21), &threshold, l).unwrap(),
            complete
        );
        let w = BBox::new(0, 0, 8, 20);
        let clipped = r.boolean(&rect(0, 0, 8, 20), Boolean::And, l).unwrap();
        assert_eq!(
            check_hole_window(&clipped, w, &threshold, l).unwrap()[0]
                .bbox_dbu
                .max
                .x,
            8
        );
    }

    #[test]
    fn index_release_is_scoped_to_the_owner() {
        let mut r = Region::new(
            (0..200)
                .map(|x| Shape::rectangle(BBox::new(x * 3, 0, x * 3 + 1, 1)).unwrap())
                .collect(),
        );
        let other = r.clone();
        r.prepare_index();
        assert!(other.index_bytes() > 0);
        r.release_indices();
        assert_eq!(r.index_bytes(), 0);
        assert_eq!(r.index().count(BBox::new(0, 0, 30, 1)), 11);
        assert_eq!(r.index_bytes(), other.index_bytes());
    }
}
