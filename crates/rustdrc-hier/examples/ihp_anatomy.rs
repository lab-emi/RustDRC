#![deny(unsafe_code)]

//! Inventory trusted tapeouts without expanding all their placements.

use rustdrc_hier::active_masks;
use rustdrc_rules::{Pdk, Suite};
use rustlayout_core::{LayerKey, Linear2D, PointI32, ResourceLimits};
use rustlayout_gds::{CellId, ParsedLayout};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

fn order(id: CellId, g: &ParsedLayout, seen: &mut BTreeSet<CellId>, ids: &mut Vec<CellId>) {
    if seen.insert(id) {
        let c = &g.cells[id.index()];
        for child in c
            .srefs
            .iter()
            .map(|s| s.target)
            .chain(c.arefs.iter().map(|a| a.target))
        {
            order(child, g, seen, ids)
        }
        ids.push(id)
    }
}
#[derive(Default, Clone, serde::Serialize)]
struct Counts {
    shapes: u64,
    rects: u64,
    polys: u64,
    paths: u64,
    odd_width_paths: u64,
    round_paths: u64,
    angled_paths: u64,
    non_manhattan: u64,
    non_45: u64,
}
impl Counts {
    fn add(&mut self, c: &Self, n: u64) {
        self.shapes += c.shapes * n;
        self.rects += c.rects * n;
        self.polys += c.polys * n;
        self.paths += c.paths * n;
        self.odd_width_paths += c.odd_width_paths * n;
        self.round_paths += c.round_paths * n;
        self.angled_paths += c.angled_paths * n;
        self.non_manhattan += c.non_manhattan * n;
        self.non_45 += c.non_45 * n;
    }
    fn angles(&mut self, v: &[PointI32], closed: bool) -> bool {
        let mut angled = false;
        for (a, b) in v
            .iter()
            .zip(v.iter().skip(1).chain(v.iter().take(usize::from(closed))))
        {
            if a.x != b.x && a.y != b.y {
                angled = true;
                if a.x.abs_diff(b.x) != a.y.abs_diff(b.y) {
                    self.non_45 += 1;
                    break;
                }
            }
        }
        self.non_manhattan += u64::from(angled);
        angled
    }
}
fn main() {
    let path = std::env::args().nth(1).expect("path to GDS or OASIS");
    // The parser bounds hierarchy depth and rejects cycles. Count each
    // master once and propagate array multiplicities in topological order.
    let g = rustlayout_gds::parse_gds_file(path.as_ref(), &ResourceLimits::standard()).unwrap();
    let deck = Pdk::IhpSg13g2.builtin().unwrap();
    let mut ids = vec![];
    let mut seen = BTreeSet::new();
    let mut mult = vec![0u64; g.cells.len()];
    let mut depth = mult.clone();
    for &id in &g.top_cells {
        order(id, &g, &mut seen, &mut ids);
        mult[id.index()] = 1;
        depth[id.index()] = 1;
    }
    let mut records = Counts::default();
    let mut logical = Counts::default();
    let mut by_layer = BTreeMap::<LayerKey, Counts>::new();
    let mut general = 0;
    let mut unsupported = vec![];
    let mut fractional = 0;
    for id in ids.into_iter().rev() {
        let c = &g.cells[id.index()];
        let n = mult[id.index()];
        assert!(!c.is_placeholder);
        for (target, pose, copies) in c.srefs.iter().map(|s| (s.target, s.transform, 1)).chain(
            c.arefs
                .iter()
                .map(|a| (a.target, a.transform, u64::from(a.cols) * u64::from(a.rows))),
        ) {
            mult[target.index()] += n * copies;
            depth[target.index()] = depth[target.index()].max(depth[id.index()] + 1);
            if let Linear2D::General(m) = pose.linear {
                general += n * copies;
                if unsupported.len() < 10 {
                    unsupported.push(json!([c.name, g.cells[target.index()].name, m, n * copies]))
                }
            }
        }
        for a in &c.arefs {
            if [(a.cols, a.col_vec), (a.rows, a.row_vec)]
                .into_iter()
                .any(|(k, p)| k > 1 && (p.x % i64::from(k) != 0 || p.y % i64::from(k) != 0))
            {
                fractional += n
            }
        }
        for (&key, l) in &c.layers {
            let mut s = Counts {
                rects: l.rects.len() as u64,
                paths: l.paths.len() as u64,
                polys: l.polys.len() as u64,
                ..Default::default()
            };
            s.shapes = s.rects + s.paths + s.polys;
            if s.shapes == 0 {
                continue;
            }
            for p in &l.polys {
                s.angles(
                    &l.poly_vertices[p.vertex_start as usize..][..p.vertex_len as usize],
                    true,
                );
            }
            for p in &l.paths {
                s.odd_width_paths += u64::from(p.width % 2 != 0);
                s.round_paths += u64::from(p.pathtype == 1);
                if s.angles(
                    &l.path_vertices[p.vertex_start as usize..][..p.vertex_len as usize],
                    false,
                ) {
                    s.angled_paths += 1
                }
            }
            by_layer.entry(key).or_default().add(&s, n);
            records.add(&s, 1);
            logical.add(&s, n);
        }
    }
    let mut active = BTreeMap::new();
    for suite in [
        Suite::All,
        Suite::Main,
        Suite::Antenna,
        Suite::Density,
        Suite::Latchup,
    ] {
        let keys = active_masks(&deck, suite).unwrap();
        let mut s = Counts::default();
        for key in keys {
            if let Some(c) = by_layer.get(&key) {
                s.add(c, 1)
            }
        }
        active.insert(format!("{suite:?}").to_lowercase(), s);
    }
    let tops: Vec<_> = g
        .top_cells
        .iter()
        .map(|id| {
            let c = &g.cells[id.index()];
            json!({"name":c.name,"bbox_dbu":c.bbox})
        })
        .collect();
    println!(
        "{}",
        json!({"tops":tops,"cells":g.cells.len(),"depth_cells":depth.iter().max(),"instances":mult.iter().sum::<u64>()-g.top_cells.len() as u64,"units":g.units,"records":records,"logical":logical,"active":active,"non_d4_instances":general,"non_d4_examples":unsupported,"fractional_pitch_arrays":fractional,"layers":by_layer.into_iter().map(|(k,c)|(k.to_string(),c)).collect::<BTreeMap<_,_>>() })
    );
}
