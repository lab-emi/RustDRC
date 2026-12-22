//! Union area without constructing the connected boundary. The sweep clips
//! only the integration domain. No artificial cut edges reach geometric rules.

use crate::primitives::ring_edges;
use crate::{BBox, Error, ResourceLimits, Result, Shape};
use rayon::prelude::*;

const BAND: i64 = 8192;

#[derive(Clone, Copy)]
struct Event {
    x4: i64,
    lo: i32,
    hi: i32,
    delta: i32,
}

#[derive(Default, Clone, Copy)]
struct Node {
    min: i32,
    bias: i32,
    length: i32,
}

// Store the length attaining the minimum winding number. This supports
// signed changes (holes and overlapping paths) on arbitrary subintervals.
fn update(t: &mut [Node], i: usize, lo: i32, hi: i32, e: Event) {
    if e.lo <= lo && hi <= e.hi {
        t[i].bias += e.delta;
        t[i].min += e.delta;
        return;
    }
    let mid = (lo + hi) / 2;
    if e.lo < mid {
        update(t, i * 2, lo, mid, e)
    }
    if e.hi > mid {
        update(t, i * 2 + 1, mid, hi, e)
    }
    let (a, b) = (t[i * 2], t[i * 2 + 1]);
    let min = a.min.min(b.min);
    t[i].min = t[i].bias + min;
    t[i].length = if a.min == min { a.length } else { 0 } + if b.min == min { b.length } else { 0 };
}

fn tree(t: &mut [Node], i: usize, n: i32) {
    t[i].length = n;
    if n > 1 {
        tree(t, 2 * i, n / 2);
        tree(t, 2 * i + 1, n - n / 2);
    }
}

fn sweep(mut events: Vec<Event>, height: i32, xs: &[i64]) -> Result<Vec<i128>> {
    let mut prefix = vec![0; xs.len()];
    if events.is_empty() {
        return Ok(prefix);
    }
    events.sort_unstable_by_key(|e| e.x4);
    let mut nodes = vec![Node::default(); height as usize * 4];
    tree(&mut nodes, 1, height);
    let mut x = events[0].x4.min(4 * xs[0]);
    let mut area = 0i128;
    let mut length = 0;
    let mut j = 0;
    for (column, &end) in xs.iter().enumerate() {
        let end = 4 * end;
        while j < events.len() && events[j].x4 <= end {
            let next = events[j].x4;
            area += i128::from(next - x) * i128::from(length);
            x = next;
            while j < events.len() && events[j].x4 == x {
                update(&mut nodes, 1, 0, height, events[j]);
                j += 1;
            }
            if nodes[1].min < 0 {
                return Err(Error::new(
                    "geometry.winding",
                    "negative winding in density input",
                ));
            }
            length = height
                - if nodes[1].min == 0 {
                    nodes[1].length
                } else {
                    0
                };
        }
        area += i128::from(end - x) * i128::from(length);
        prefix[column] = area;
        x = end;
    }
    Ok(prefix)
}

/// Exact CPU integration for a union of integer Manhattan and 45° masks.
/// Every change in horizontal edge order occurs at an integer or half-DBU
/// ordinate, including crossings with vertical window edges. Within each
/// half-row the covered width is linear, so its midpoint gives the exact
/// integral. Vertical edges share an event for the whole band. Areas are
/// accumulated in eighths of a square DBU, with no rounding.
pub struct UnionArea {
    xs: Vec<i64>,
    ys: Vec<i64>,
    bands: Vec<Vec<Event>>,
    windows: Vec<(usize, usize, usize, usize)>,
    limits: ResourceLimits,
    count: usize,
}

impl UnionArea {
    pub fn new(windows: &[BBox], limits: ResourceLimits) -> Result<Self> {
        limits.tiles(windows.len())?;
        if windows.is_empty() {
            return Err(Error::new("geometry.density_window", "no density windows"));
        }
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for b in windows {
            b.min.checked()?;
            b.max.checked()?;
            if b.width() <= 0 || b.height() <= 0 {
                return Err(Error::new(
                    "geometry.density_window",
                    "empty density window",
                ));
            }
            xs.extend([b.min.x, b.max.x]);
            ys.extend([b.min.y, b.max.y]);
        }
        xs.sort_unstable();
        xs.dedup();
        ys.sort_unstable();
        ys.dedup();
        let lo = ys[0];
        let high = ys[ys.len() - 1];
        let bands = (high - lo - 1) / BAND;
        limits.tiles(bands as usize + 1)?;
        ys.extend((1..=bands).map(|k| lo + k * BAND));
        ys.sort_unstable();
        ys.dedup();
        limits.tiles(ys.len() - 1)?;
        let scratch = xs
            .len()
            .saturating_mul(ys.len())
            .saturating_mul(32)
            .saturating_add(
                (ys.len() - 1)
                    .min(rayon::current_num_threads())
                    .saturating_mul(8 * BAND as usize * size_of::<Node>()),
            );
        let limits = limits.after_reserving(scratch)?;
        let pos = |a: &[i64], x| a.partition_point(|&v| v < x);
        let windows = windows
            .iter()
            .map(|b| {
                (
                    pos(&xs, b.min.x),
                    pos(&xs, b.max.x),
                    pos(&ys, b.min.y),
                    pos(&ys, b.max.y),
                )
            })
            .collect();
        let bands = vec![Vec::new(); ys.len() - 1];
        Ok(Self {
            xs,
            ys,
            bands,
            windows,
            limits,
            count: 0,
        })
    }

    /// Emit both vertical boundaries in the same band traversal. The left
    /// edge increases coverage, the right edge decreases it at the same Y.
    pub fn add_rect(&mut self, b: BBox) -> Result<()> {
        let mut band = self.ys.partition_point(|&y| y <= b.min.y).saturating_sub(1);
        while band < self.bands.len() && self.ys[band] < b.max.y {
            let origin = self.ys[band];
            let lo = (2 * (b.min.y.max(origin) - origin)) as i32;
            let hi = (2 * (b.max.y.min(self.ys[band + 1]) - origin)) as i32;
            if lo < hi {
                self.count = self.count.saturating_add(2);
                self.limits.memory_for(self.count, 2 * size_of::<Event>())?;
                let events = &mut self.bands[band];
                if events.len() + 2 > i32::MAX as usize {
                    return Err(Error::limit(
                        "limit.density_events",
                        events.len() + 2,
                        i32::MAX,
                    ));
                }
                events.push(Event {
                    x4: 4 * b.min.x,
                    lo,
                    hi,
                    delta: 1,
                });
                events.push(Event {
                    x4: 4 * b.max.x,
                    lo,
                    hi,
                    delta: -1,
                });
            }
            band += 1;
        }
        Ok(())
    }

    pub fn add(&mut self, shape: &Shape) -> Result<()> {
        let mut result = Ok(());
        shape.visit_rings(|r| {
            for e in ring_edges(r).filter(|e| !e.horizontal()) {
                if result.is_err() {
                    break;
                }
                let (a, b, delta) = if e.start.y < e.end.y {
                    (e.start, e.end, -1)
                } else {
                    (e.end, e.start, 1)
                };
                if a.x != b.x && a.x.abs_diff(b.x) != a.y.abs_diff(b.y) {
                    result = Err(Error::new(
                        "geometry.density_angle",
                        "density sweep requires orthogonal or 45 degree edges",
                    ));
                    break;
                }
                let slope = (b.x - a.x).signum();
                let mut band = self.ys.partition_point(|&y| y <= a.y).saturating_sub(1);
                while band < self.bands.len() && self.ys[band] < b.y {
                    let origin = self.ys[band];
                    let y = a.y.max(origin);
                    let end = b.y.min(self.ys[band + 1]);
                    let lo = (2 * (y - origin)) as i32;
                    let hi = (2 * (end - origin)) as i32;
                    let n = if slope == 0 { 1 } else { (hi - lo) as usize };
                    self.count = self.count.saturating_add(n);
                    // Vec geometric growth plus per-band bookkeeping.
                    if let Err(e) = self.limits.memory_for(self.count, 2 * size_of::<Event>()) {
                        result = Err(e);
                        break;
                    }
                    let events = &mut self.bands[band];
                    if events.len().saturating_add(n) > i32::MAX as usize {
                        result = Err(Error::limit(
                            "limit.density_events",
                            events.len() + n,
                            i32::MAX,
                        ));
                        break;
                    }
                    if slope == 0 {
                        events.push(Event {
                            x4: 4 * a.x,
                            lo,
                            hi,
                            delta,
                        });
                    } else {
                        let x = 4 * (a.x + slope * (y - a.y));
                        for j in lo..hi {
                            events.push(Event {
                                x4: x + slope * (2 * i64::from(j - lo) + 1),
                                lo: j,
                                hi: j + 1,
                                delta,
                            });
                        }
                    }
                    band += 1;
                }
            }
        });
        result
    }

    /// Areas in 1/8 DBU², in original window order.
    pub fn finish(self) -> Result<Vec<i128>> {
        let Self {
            xs,
            ys,
            bands,
            windows,
            ..
        } = self;
        let rows: Vec<_> = bands
            .into_par_iter()
            .enumerate()
            .map(|(i, events)| sweep(events, (2 * (ys[i + 1] - ys[i])) as i32, &xs))
            .collect::<Result<_>>()?;
        Ok(windows
            .into_iter()
            .map(|(a, b, c, d)| rows[c..d].iter().map(|row| row[b] - row[a]).sum())
            .collect())
    }
}
