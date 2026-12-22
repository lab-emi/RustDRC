use std::collections::BTreeSet;

use crate::primitives::big;
use crate::*;

const LIMITS: ResourceLimits = ResourceLimits {
    max_input_bytes: 4096,
    max_shapes: 1024,
    max_violations: 1024,
    max_tiles: 1024,
    max_memory_bytes: 2 * 1024 * 1024,
};

fn rectangle(x0: i64, y0: i64, x1: i64, y1: i64) -> Shape {
    Shape::rectangle(BBox::new(x0, y0, x1, y1)).unwrap()
}

fn polygon(points: &[[i64; 2]]) -> Shape {
    Shape::polygon(
        points.iter().map(|&[x, y]| Point::new(x, y)).collect(),
        Vec::new(),
    )
    .unwrap()
}

#[test]
fn boolean_sweep_matches_unit_cell_occupancy() {
    fn filled(region: &Region) -> BTreeSet<(i64, i64)> {
        let normalized = region.manhattan_rectangles(LIMITS).unwrap();
        normalized
            .into_iter()
            .flat_map(|b| {
                (b.min.x..b.max.x).flat_map(move |x| (b.min.y..b.max.y).map(move |y| (x, y)))
            })
            .collect()
    }
    for seed in 0..24 {
        let a = Region::new(
            (0..7)
                .map(|i| {
                    let x = (seed + i * 7) % 13 - 6;
                    let y = (seed * 3 + i * 2) % 11 - 5;
                    rectangle(x, y, x + 1 + i % 4, y + 1 + (seed + i) % 5)
                })
                .collect(),
        );
        let b = Region::new(
            (0..5)
                .map(|i| {
                    let x = (seed * 3 + i * 3) % 13 - 6;
                    let y = (seed * 2 + i * 5) % 11 - 5;
                    rectangle(x, y, x + 1 + (seed + i) % 3, y + 1 + i % 3)
                })
                .collect(),
        );
        let (av, bv) = (filled(&a), filled(&b));
        for (op, expected) in [
            (Boolean::Or, av.union(&bv).copied().collect()),
            (Boolean::And, av.intersection(&bv).copied().collect()),
            (Boolean::Not, av.difference(&bv).copied().collect()),
            (
                Boolean::Xor,
                av.symmetric_difference(&bv).copied().collect(),
            ),
        ] {
            let calculated = a.boolean(&b, op, LIMITS).unwrap();
            assert_eq!(filled(&calculated), expected, "{seed} {op:?}");
            assert_eq!(calculated.area2(), 2 * expected.len() as i128);
        }
    }
}

#[test]
fn angled_boolean_exact_area_perimeter_and_fractional_vertex() {
    let a = Region::new(vec![rectangle(0, 0, 10, 10)]);
    let b = Region::new(vec![polygon(&[[5, 5], [10, 0], [15, 5], [10, 10]])]);
    for (op, area2) in [
        (Boolean::And, 50),
        (Boolean::Or, 250),
        (Boolean::Not, 150),
        (Boolean::Xor, 200),
    ] {
        assert_eq!(a.boolean(&b, op, LIMITS).unwrap().area2(), area2, "{op:?}");
    }
    let component = &b.connected_components(LIMITS).unwrap()[0];
    assert_eq!(component.area2, 100);
    assert_eq!(component.perimeter.integer, 0);
    assert_eq!(component.perimeter.radicals[&2], 20);
    assert_eq!(
        component.perimeter.comparison(&big(1), &big(28)).unwrap(),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        component.perimeter.comparison(&big(1), &big(29)).unwrap(),
        std::cmp::Ordering::Less
    );

    let shifted = Region::new(vec![polygon(&[[6, 5], [11, 0], [16, 5], [11, 10]])]);
    let e = b.boolean(&shifted, Boolean::And, LIMITS).unwrap_err();
    assert_eq!(e.code, "geometry.non_integral_vertex");
}

#[test]
fn connected_shell_sizes_and_holes() {
    let ring = Region::new(vec![
        rectangle(0, 0, 100, 10),
        rectangle(0, 90, 100, 100),
        rectangle(0, 10, 10, 90),
        rectangle(90, 10, 100, 90),
    ]);
    let components = ring.connected_components(LIMITS).unwrap();
    assert_eq!(components.len(), 1);
    let [component] = components.as_slice() else {
        unreachable!()
    };
    assert_eq!(component.holes.len(), 1);
    assert_eq!(component.area2, 7200);
    assert_eq!(component.perimeter.integer, 720);
    assert_eq!(ring.size(2, 3, LIMITS).unwrap().area2(), 10_800);
    assert_eq!(ring.size(-2, -3, LIMITS).unwrap().area2(), 3600);
    let island = Region::new(vec![rectangle(20, 20, 30, 30)]);
    let union = ring.boolean(&island, Boolean::Or, LIMITS).unwrap();
    let hole = union.enclosed_holes(LIMITS).unwrap();
    assert_eq!(hole.area2(), 12_600);
}

#[test]
fn density_prefix_agrees_with_direct_intersection() {
    let artwork = [
        BBox::new(-900, -500, -120, 200),
        BBox::new(-120, 0, 420, 505),
        BBox::new(700, 300, 1200, 1100),
    ];
    let windows: Vec<_> = (-8..10)
        .flat_map(|i| {
            (-8..10).map(move |j| BBox::new(i * 111, j * 121, i * 111 + 410, j * 121 + 310))
        })
        .collect();
    let direct: Vec<i128> = windows
        .iter()
        .map(|window| {
            artwork
                .iter()
                .filter_map(|&bbox| bbox.intersection(*window))
                .map(BBox::area)
                .sum()
        })
        .collect();
    assert_eq!(
        crate::density::window_areas(&artwork, &windows, LIMITS).unwrap(),
        direct
    );

    // Parallel Rayon CPU chunks must be bit-exact with single-threaded sweep.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let parallel = pool
        .install(|| crate::density::window_areas(&artwork, &windows, LIMITS))
        .unwrap();
    assert_eq!(parallel, direct);

    // Metal GPU exact u64 kernel must be bit-identical to CPU i128 sweep.
    #[cfg(target_os = "macos")]
    {
        let (gpu, decision) =
            window_areas_with_device(&artwork, &windows, LIMITS, DeviceChoice::Gpu).unwrap();
        assert!(decision.uses_gpu(), "expected Metal GPU: {decision:?}");
        assert_eq!(gpu, direct);
    }

    // Coordinates whose summed area overflows u64 must cleanly fall back to exact i128 CPU.
    let huge = [
        BBox::new(0, 0, 5_000_000_000, 5_000_000_000),
        BBox::new(5_000_000_000, 0, 10_000_000_000, 5_000_000_000),
    ];
    let huge_win = [BBox::new(0, 0, 10_000_000_000, 5_000_000_000)];
    let expected_huge = vec![50_000_000_000_000_000_000i128];
    let (got_cpu, _) =
        window_areas_with_device(&huge, &huge_win, LIMITS, DeviceChoice::Cpu).unwrap();
    assert_eq!(got_cpu, expected_huge);
    #[cfg(target_os = "macos")]
    {
        let (got_gpu_fallback, _) =
            window_areas_with_device(&huge, &huge_win, LIMITS, DeviceChoice::Gpu).unwrap();
        assert_eq!(got_gpu_fallback, expected_huge);
    }
}

#[test]
fn well_shortest_path_cannot_cross_the_exterior() {
    let well = Region::new(vec![
        rectangle(0, 0, 100, 1000),
        rectangle(100, 0, 200, 100),
        rectangle(200, 0, 300, 1000),
    ])
    .normalized(LIMITS)
    .unwrap();
    let active = Region::new(vec![rectangle(240, 800, 260, 820)]);
    let taps = Region::new(vec![rectangle(40, 800, 60, 820)]);
    assert!(
        !check_latchup(&active, &well, &taps, WellSide::Inside, 500, LIMITS)
            .unwrap()
            .is_empty()
    );
    assert!(
        check_latchup(&active, &well, &taps, WellSide::Inside, 2000, LIMITS)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn density_union_matches_exact_clipping_across_bands() {
    let limits = ResourceLimits::default();
    let shapes = vec![
        rectangle(-12, -9000, 3, 20000),
        rectangle(-4, -6, 16, 30),
        polygon(&[[-30, 0], [0, -30], [30, 0], [0, 30]]),
        polygon(&[[0, 8190], [10, 8180], [20, 8190], [10, 8200]]),
    ];
    let windows = [
        BBox::new(-100, -100, 100, 100),
        BBox::new(-14, -4, 4, 8),
        BBox::new(-5, 8100, 11, 8192),
        BBox::new(-50, -9000, 100, 20000),
        BBox::new(-20, -8, 2, 70),
    ];
    let mut sweep = UnionArea::new(&windows, limits).unwrap();
    for s in &shapes {
        sweep.add(s).unwrap();
    }
    let area = sweep.finish().unwrap();
    let norm = Region::new(shapes).normalized(limits).unwrap();
    for (i, &w) in windows.iter().enumerate() {
        assert_eq!(
            big(area[i]) / big(8),
            crate::boolean::clipped_area(&norm.to_shapes(), w)
        );
    }
}

#[test]
fn density_handles_fractional_crossings_and_rejects_non_octilinear_edges() {
    let w = BBox::new(-2, -2, 4, 4);
    let mut sweep = UnionArea::new(&[w], LIMITS).unwrap();
    // Two area-2 diamonds overlap in half a square DBU.
    for x in [0, 1] {
        sweep
            .add(&polygon(&[[x, 0], [x + 1, -1], [x + 2, 0], [x + 1, 1]]))
            .unwrap();
    }
    assert_eq!(sweep.finish().unwrap(), [28]);
    let mut sweep = UnionArea::new(&[w], LIMITS).unwrap();
    assert_eq!(
        sweep
            .add(&polygon(&[[0, 0], [5, 0], [0, 3]]))
            .unwrap_err()
            .code,
        "geometry.density_angle"
    );
}

#[test]
fn angled_well_certifies_both_reachable_and_distant_material() {
    let domain = Region::new(vec![polygon(&[[50, 0], [100, 50], [50, 100], [0, 50]])]);
    let taps = Region::new(vec![rectangle(46, 8, 54, 26)]);
    let near = rectangle(38, 20, 43, 23);
    let far = rectangle(45, 80, 55, 85);
    let active = Region::new(vec![near, far.clone()]);
    let gaps = check_latchup(&active, &domain, &taps, WellSide::Inside, 20, LIMITS).unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].bbox_dbu, far.bbox());
}

#[test]
fn ambiguous_angled_coverage_never_becomes_a_rounded_verdict() {
    // Cutting the diagonal boxes removes the narrow channel altogether.
    // The upper and lower bounds then disagree on the active polygon.
    let channel = Region::new(vec![polygon(&[[0, 0], [60, 60], [60, 61], [0, 1]])]);
    let tap = Region::new(vec![polygon(&[[10, 10], [14, 14], [14, 15], [10, 11]])]);
    let active = Region::new(vec![polygon(&[[18, 18], [22, 22], [22, 23], [18, 19]])]);
    let e = check_latchup(&active, &channel, &tap, WellSide::Inside, 20, LIMITS).unwrap_err();
    assert_eq!(e.code, "geometry.not_manhattan");
}

#[test]
fn compact_rectangles_keep_full_dbu_range_and_mixed_order() {
    let v: Vec<_> = (0..1000)
        .map(|i| rectangle(i * 3, -5, i * 3 + 2, 5))
        .collect();
    let r = Region::new(v.clone());
    assert_eq!(r.bytes() - Region::default().bytes(), 16 * v.len());
    assert!(r.index().bytes() <= 26 * v.len());
    let far = 1_i64 << 43;
    let v = vec![
        v[0].clone(),
        rectangle(-far, -far, -far + 3, -far + 6),
        polygon(&[[0, 0], [5, 5], [0, 10]]),
        rectangle(i32::MAX as i64, 0, far, 1),
        v[1].clone(),
    ];
    let r = Region::new(v.clone());
    assert_eq!(r.to_shapes(), v);
    let idx = r.index();
    for q in &v {
        let mut got = Vec::new();
        idx.visit(q.bbox(), |i| {
            got.push(i);
            Ok(())
        })
        .unwrap();
        got.sort_unstable();
        let want: Vec<_> = v
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.bbox().touches(q.bbox()).then_some(i))
            .collect();
        assert_eq!(got, want);
    }
}

#[test]
fn clipping_splits_concave_faces_and_opens_holes_without_rounding() {
    let u = polygon(&[
        [0, 0],
        [12, 0],
        [12, 12],
        [9, 12],
        [9, 4],
        [3, 4],
        [3, 12],
        [0, 12],
    ]);
    assert_eq!(
        u.clipped(BBox::new(-1, 6, 13, 9), LIMITS).unwrap(),
        vec![rectangle(0, 6, 3, 9), rectangle(9, 6, 12, 9)]
    );
    let hole = Shape::polygon(
        BBox::new(-10, -10, 10, 10).vertices().to_vec(),
        vec![BBox::new(-5, -5, 5, 5).vertices().to_vec()],
    )
    .unwrap();
    let diamond = polygon(&[[-10, 0], [0, -10], [10, 0], [0, 10]]);
    for s in [hole, diamond, u] {
        let mut pieces = Vec::new();
        for x in [-20, 2] {
            for y in [-20, 6] {
                pieces.extend(s.clipped(BBox::new(x, y, x + 22, y + 26), LIMITS).unwrap());
            }
        }
        let restored = Region::from_partition(RegionBuilder::default(), pieces, LIMITS).unwrap();
        assert_eq!(restored.to_shapes(), vec![s]);
    }
}

#[test]
fn asymmetric_enclosure_covers_both_axes_and_preserves_failure_distance() {
    let outer = Region::new(vec![rectangle(0, 0, 100, 100)]);
    for dx in 0..=10 {
        for dy in 0..=10 {
            let inner = Region::new(vec![rectangle(dx, dy, 100 - dx, 100 - dy)]);
            let findings = check_enclosure(&outer, &inner, 4, Some(8), LIMITS).unwrap();
            let base = dx.min(dy);
            let opposite = dx.max(dy);
            if base >= 4 && opposite >= 8 {
                assert!(findings.is_empty());
            } else {
                let (required, measured) = if base < 4 { (4, base) } else { (8, opposite) };
                assert_eq!(findings.len(), 1);
                assert_eq!(
                    findings[0].measured,
                    Some(Measurement::rational("dbu", measured.into(), 1))
                );
                assert_eq!(
                    findings[0].required,
                    Measurement::rational("dbu", required, 1)
                );
            }
        }
    }
}

#[test]
fn arena_indices_are_shared_charged_and_discarded_with_the_region() {
    let mut outline = vec![[0, 0], [100, 0], [100, 50]];
    for x in (1..=9).rev() {
        outline.extend([
            [x * 10, 50],
            [x * 10, 40],
            [x * 10 - 5, 40],
            [x * 10 - 5, 50],
        ]);
    }
    outline.push([0, 50]);
    let r = Region::new(vec![polygon(&outline), rectangle(110, 0, 120, 5)]);
    let clone = r.clone();
    let before = r.bytes();
    let reserve = r.index_reserve(true, true);
    rayon::join(
        || {
            r.index();
            PolygonIndex::new(&r);
        },
        || {
            PolygonIndex::new(&clone);
            clone.index();
        },
    );
    assert!(std::ptr::eq(r.index(), clone.index()));
    assert_eq!(r.bytes(), before + r.index_bytes());
    assert!(r.index_bytes() > r.index().bytes() && r.index_bytes() <= reserve);
    assert_eq!(clone.index_reserve(true, true), 0);
    drop(r);
    assert!(PolygonIndex::new(&clone).get(0).unwrap().has_edge_index());
    assert_eq!(clone.select(|_| true).index_bytes(), 0);
}

#[test]
fn disjoint_column_sweep_rejects_late_cross_column_overlaps() {
    let mut shapes: Vec<_> = (0..300)
        .flat_map(|i| {
            let y = i * 20;
            [
                rectangle(0, y, 10, y + 4),
                rectangle(4, y + 5, 9, y + 10),
                rectangle(8, y + 12, 12, y + 16),
            ]
        })
        .collect();
    let clean = Region::new(shapes.clone());
    assert_eq!(
        clean.isolated_rects(LIMITS).unwrap().unwrap().area2(),
        clean.area2()
    );
    shapes.push(rectangle(9, 5983, 11, 5989));
    let dirty = Region::new(shapes);
    assert!(dirty.isolated_rects(LIMITS).unwrap().is_none());
    assert_eq!(dirty.normalized(LIMITS).unwrap().area2(), dirty.area2() - 2);
}

#[test]
fn parallel_seam_trace_preserves_corner_turns_and_hole_ownership() {
    // At the shared point of each pair there are two outgoing edges.
    let mut expected = Vec::new();
    let mut pieces = Vec::new();
    for x in (0..40960).step_by(10) {
        expected.push(rectangle(x, 0, x + 4, 4));
        expected.push(rectangle(x + 4, 4, x + 8, 8));
        pieces.push(rectangle(x, 0, x + 2, 4));
        pieces.push(rectangle(x + 2, 0, x + 4, 4));
        pieces.push(rectangle(x + 4, 4, x + 8, 8));
    }
    let bounds = BBox::new(-20, -20, -2, 10);
    let hole = BBox::new(-18, -15, -4, 5);
    expected
        .push(Shape::polygon(bounds.vertices().to_vec(), vec![hole.vertices().to_vec()]).unwrap());
    pieces.extend([
        rectangle(-20, -20, -2, -15),
        rectangle(-20, 5, -2, 10),
        rectangle(-20, -15, -18, 5),
        rectangle(-4, -15, -2, 5),
    ]);
    pieces.reverse();
    expected.sort_unstable();
    for threads in [1, 4] {
        let mut actual = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| {
                Region::from_partition(
                    RegionBuilder::default(),
                    pieces.clone(),
                    ResourceLimits::default(),
                )
                .unwrap()
                .to_shapes()
            });
        actual.sort_unstable();
        assert_eq!(actual, expected);
    }
}

#[test]
fn interaction_pruning_preserves_holes_and_closed_contacts() {
    // All candidates in the large hole pass the bounding-box test. Include
    // extra holes to exercise the cached query edges, on both BVH widths.
    for x in [0, 1 << 34] {
        let ring = Shape::polygon(
            BBox::new(x, 0, x + 1200, 1200).vertices().to_vec(),
            [
                BBox::new(x + 100, 100, x + 1100, 1100),
                BBox::new(x + 10, 10, x + 20, 20),
                BBox::new(x + 40, 40, x + 55, 55),
                BBox::new(x + 60, 60, x + 75, 75),
            ]
            .map(|b| b.vertices().to_vec())
            .into(),
        )
        .unwrap();
        let source = Region::from_normalized(vec![ring.clone()]);
        let inside: Vec<_> = (0..512)
            .map(|i| {
                let a = x + 150 + (i % 32) * 25;
                let b = 150 + (i / 32) * 25;
                rectangle(a, b, a + 10, b + 10)
            })
            .collect();
        for candidate in [
            rectangle(x + 101, 105, x + 130, 120),
            rectangle(x + 100, 105, x + 130, 120),
            rectangle(x + 1200, 1200, x + 1210, 1210),
            polygon(&[[x + 100, 100], [x + 130, 105], [x + 120, 125]]),
            rectangle(x + 30, 30, x + 35, 35),
        ] {
            let mut partners = inside.clone();
            partners.push(candidate);
            let expected = partners.iter().any(|s| ring.touches(s));
            let mask = Region::from_normalized(partners);
            assert_eq!(
                source.interacting(&mask, LIMITS).unwrap().len(),
                usize::from(expected)
            );
            let reverse = mask.interacting(&source, LIMITS).unwrap();
            assert_eq!(
                reverse.to_shapes(),
                mask.iter().filter(|s| ring.touches(s)).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn packed_and_wide_stitch_preserve_identical_order_at_coordinate_limits() {
    let edge = 1 << 30;
    let mut pieces = Vec::new();
    for x in [-edge, edge - 8] {
        for y in (0..12288).step_by(6) {
            pieces.push(rectangle(x, y, x + 2, y + 2));
            pieces.push(rectangle(x + 2, y, x + 5, y + 2));
            pieces.push(rectangle(x + 5, y + 2, x + 7, y + 4));
        }
    }
    let stitch = |dx| {
        let translate = |s: &Shape, offset| s.map(|p| p.translated(offset, 0)).unwrap();
        let translated = pieces.iter().rev().map(|s| translate(s, dx)).collect();
        Region::from_partition(
            RegionBuilder::default(),
            translated,
            ResourceLimits::default(),
        )
        .unwrap()
        .iter()
        .map(|s| translate(&s, -dx))
        .collect::<Vec<_>>()
    };
    let packed = stitch(0);
    assert_eq!(packed.len(), 8192);
    assert_eq!(packed, stitch(1));
    assert_eq!(packed, stitch(-1));
}
