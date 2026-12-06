use rayon::prelude::*;
use rusteda_compute::device::{
    DeviceChoice, DeviceDecision, PrecisionClass, TaskKind, WorkloadProfile, select_device,
};
use rusteda_compute::linalg::density_windows_exact_u64;

use crate::{BBox, Error, ResourceLimits, Result};

#[derive(Clone, Copy)]
struct Corner {
    x: i64,
    y: i64,
    sign: i128,
}

/// Build the `rusteda-compute` workload profile for sliding-window Manhattan density checks.
#[must_use]
pub fn density_workload_profile(
    rects: usize,
    windows: usize,
    cpu_threads: usize,
) -> WorkloadProfile {
    let n_win = windows.max(1) as u64;
    let n_rect = rects as u64;
    let ws = n_rect
        .saturating_mul(32)
        .saturating_add(n_win.saturating_mul(40));
    WorkloadProfile {
        task: TaskKind::DrcDensity,
        elements: n_win,
        parallel_width: n_win,
        sync_barriers: 1,
        ops_per_elem_barrier: rects as f64 * 8.0,
        bytes_per_elem_barrier: 40.0 + rects as f64 * 0.5,
        transfer_bytes: ws,
        working_set_bytes: ws,
        precision: PrecisionClass::Int32,
        gpu_kernel_available: cfg!(target_os = "macos"),
        cpu_threads,
        gpu_warm: false,
    }
}

/// Returns true iff every rectangle/window span and total summed overlap area is
/// guaranteed not to overflow signed `i64` differences or `u64` area accumulation.
fn can_use_exact_u64(rectangles: &[BBox], windows: &[BBox]) -> bool {
    if rectangles.len() > u32::MAX as usize || windows.len() > u32::MAX as usize {
        return false;
    }
    for w in windows {
        let Some(dx) = w.max.x.checked_sub(w.min.x) else {
            return false;
        };
        let Some(dy) = w.max.y.checked_sub(w.min.y) else {
            return false;
        };
        if dx < 0 || dy < 0 {
            return false;
        }
    }
    let mut total_area = 0u64;
    for r in rectangles {
        let Some(dx) = r.max.x.checked_sub(r.min.x) else {
            return false;
        };
        let Some(dy) = r.max.y.checked_sub(r.min.y) else {
            return false;
        };
        if dx < 0 || dy < 0 {
            return false;
        }
        let Some(area) = (dx as u64).checked_mul(dy as u64) else {
            return false;
        };
        let Some(next) = total_area.checked_add(area) else {
            return false;
        };
        total_area = next;
    }
    true
}

/// Evaluate exact Manhattan overlap area for every window on CPU (single-threaded or Rayon-parallel
/// across window chunks) or Apple Metal GPU via `density_windows_exact_u64` (falling back to exact
/// `i128` CPU whenever coordinates could overflow `u64`).
pub fn window_areas_with_device(
    rectangles: &[BBox],
    windows: &[BBox],
    limits: ResourceLimits,
    device: DeviceChoice,
) -> Result<(Vec<i128>, DeviceDecision)> {
    limits.memory(
        rectangles
            .len()
            .saturating_mul(176)
            .saturating_add(windows.len().saturating_mul(208)),
    )?;
    let threads = rayon::current_num_threads();
    let profile = density_workload_profile(rectangles.len(), windows.len(), threads);
    let mut decision = select_device(device, &profile)
        .map_err(|err| Error::new("compute.device", err.to_string()))?;

    if windows.is_empty() {
        return Ok((Vec::new(), decision));
    }
    if rectangles.is_empty() {
        return Ok((vec![0; windows.len()], decision));
    }

    if decision.uses_gpu() && can_use_exact_u64(rectangles, windows) {
        let rect_arr: Vec<[i64; 4]> = rectangles
            .iter()
            .map(|b| [b.min.x, b.min.y, b.max.x, b.max.y])
            .collect();
        let win_arr: Vec<[i64; 4]> = windows
            .iter()
            .map(|b| [b.min.x, b.min.y, b.max.x, b.max.y])
            .collect();
        match density_windows_exact_u64(&rect_arr, &win_arr, true) {
            Ok(areas_u64) => {
                return Ok((areas_u64.into_iter().map(i128::from).collect(), decision));
            }
            Err(_) if device.allows_cpu_fallback() => {
                decision.selected = rusteda_compute::BackendKind::Cpu;
                decision.reason = "gpu_runtime_fallback_to_cpu".into();
            }
            Err(err) => return Err(Error::new("compute.gpu", err.to_string())),
        }
    }

    let areas = if threads > 1 && windows.len() >= 128 {
        let chunk_len = windows.len().div_ceil(threads * 2).max(32);
        let chunks: Vec<Vec<i128>> = windows
            .par_chunks(chunk_len)
            .map(|win_chunk| {
                let mut bounds = win_chunk[0];
                for &w in &win_chunk[1..] {
                    bounds = bounds.union(w);
                }
                let local_rects: Vec<BBox> = rectangles
                    .iter()
                    .copied()
                    .filter(|r| {
                        r.min.x < bounds.max.x
                            && r.max.x > bounds.min.x
                            && r.min.y < bounds.max.y
                            && r.max.y > bounds.min.y
                    })
                    .collect();
                if local_rects.is_empty() {
                    vec![0; win_chunk.len()]
                } else {
                    window_areas_sweep_i128(&local_rects, win_chunk)
                }
            })
            .collect();
        chunks.into_iter().flatten().collect()
    } else {
        window_areas_sweep_i128(rectangles, windows)
    };
    Ok((areas, decision))
}

/// Evaluate the area prefix at every window corner in a single x sweep (CPU default).
#[cfg(test)]
pub(crate) fn window_areas(
    rectangles: &[BBox],
    windows: &[BBox],
    limits: ResourceLimits,
) -> Result<Vec<i128>> {
    window_areas_with_device(rectangles, windows, limits, DeviceChoice::Cpu).map(|(areas, _)| areas)
}

fn window_areas_sweep_i128(rectangles: &[BBox], windows: &[BBox]) -> Vec<i128> {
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
    areas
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
