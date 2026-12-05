use crate::{BBox, ResourceLimits, Result};

#[derive(Clone, Copy)]
struct Corner {
    x: i64,
    y: i64,
    sign: i128,
}

/// Evaluate the area prefix at every window corner in a single x sweep.
pub(crate) fn window_areas(
    rectangles: &[BBox],
    windows: &[BBox],
    limits: ResourceLimits,
) -> Result<Vec<i128>> {
    limits.memory(
        rectangles
            .len()
            .saturating_mul(176)
            .saturating_add(windows.len().saturating_mul(208)),
    )?;
    let corners = |bbox: BBox| {
        [
            Corner {
                x: bbox.min.x,
                y: bbox.min.y,
                sign: 1,
            },
            Corner {
                x: bbox.max.x,
                y: bbox.min.y,
                sign: -1,
            },
            Corner {
                x: bbox.min.x,
                y: bbox.max.y,
                sign: -1,
            },
            Corner {
                x: bbox.max.x,
                y: bbox.max.y,
                sign: 1,
            },
        ]
    };
    let mut edges: Vec<_> = rectangles.iter().flat_map(|&bbox| corners(bbox)).collect();
    edges.sort_unstable_by_key(|corner| corner.x);
    let mut ys: Vec<_> = edges.iter().map(|corner| corner.y).collect();
    ys.sort_unstable();
    ys.dedup();
    let mut points: Vec<_> = windows
        .iter()
        .enumerate()
        .flat_map(|(i, &bbox)| corners(bbox).map(|p| (p, i)))
        .collect();
    points.sort_unstable_by_key(|(corner, _)| corner.x);
    let mut integral = Prefix::new(ys.len());
    let mut edges = edges.into_iter().peekable();
    let mut areas = vec![0; windows.len()];
    for (point, i) in points {
        while let Some(edge) = edges.next_if(|e| e.x <= point.x) {
            let at = ys.partition_point(|&y| y < edge.y);
            integral.add(at, edge);
        }
        let rank = ys.partition_point(|&y| y <= point.y);
        areas[i] += point.sign * integral.area(rank, point.x, point.y);
    }
    Ok(areas)
}

struct Prefix(Vec<[i128; 4]>);

impl Prefix {
    fn new(rows: usize) -> Self {
        Self(vec![[0; 4]; rows + 1])
    }

    fn add(&mut self, rank: usize, event: Corner) {
        let x = i128::from(event.x);
        let y = i128::from(event.y);
        let s = event.sign;
        let mut i = rank + 1;
        while i < self.0.len() {
            for (bucket, term) in self.0[i].iter_mut().zip([s, s * x, s * y, s * x * y]) {
                *bucket += term;
            }
            i += i.isolate_lowest_one();
        }
    }

    fn area(&self, mut i: usize, x: i64, y: i64) -> i128 {
        let mut moments = [0; 4];
        while i != 0 {
            for (sum, term) in moments.iter_mut().zip(self.0[i]) {
                *sum += term;
            }
            i &= i - 1;
        }
        let [count, sum_x, sum_y, product] = moments;
        let x = i128::from(x);
        let y = i128::from(y);
        count * x * y - sum_x * y - sum_y * x + product
    }
}
