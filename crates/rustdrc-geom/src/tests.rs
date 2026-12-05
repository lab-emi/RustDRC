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
