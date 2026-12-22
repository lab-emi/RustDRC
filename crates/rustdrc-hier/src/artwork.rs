//! Angles, circularity and mask presence are invariant under all permitted
//! D4 placements. Cache witnesses in master coordinates and only expand
//! paths that lead to a finding, including repetitions and mirrored cells.
use crate::{
    Layout, RuleFinding,
    engine::extend_findings,
    layout::{Transform, source_keys},
};
use rustdrc_geom::{Edge, Finding, ResourceLimits, Result, check_angles, check_forbidden};
use rustdrc_rules::{Check, Deck};
use rustlayout_gds::CellId;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn evaluate(
    layout: &Layout,
    deck: &Deck,
    ids: &[usize],
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let _timer = layout.profile.stage("main_artwork_ms");
    limits.memory_for(layout.masters.len(), 128)?;
    let mut own = BTreeMap::<CellId, Vec<RuleFinding>>::new();
    let mut count = 0;
    for &rule in ids {
        let r = &deck.rules[rule];
        let start = layout.profile.start();
        let key = source_keys(deck, r.check.layers())?
            .into_iter()
            .next()
            .expect("raw mask");
        for (&cell, m) in &layout.masters {
            let Some(region) = m.layers.get(&key) else {
                continue;
            };
            let hits = match &r.check {
                Check::Angle { policy, .. } => check_angles(region, *policy, limits)?,
                Check::Forbidden { .. } => check_forbidden(region, limits)?,
                _ => unreachable!("master rule"),
            };
            if !hits.is_empty() {
                count += hits.len();
                limits.violations(count)?;
                limits.memory_for(count, 512)?;
                own.entry(cell).or_default().extend(
                    hits.into_iter()
                        .map(|finding| RuleFinding { rule, finding }),
                );
            }
        }
        layout.profile.rule(r, start);
    }
    if own.is_empty() {
        return Ok(vec![]);
    }
    let mut cache = Cache {
        layout,
        own,
        active: BTreeSet::new(),
        seen: BTreeSet::new(),
        limits: limits.after_reserving(count * 512)?,
    };
    cache.mark(layout.top);
    let mut out = Vec::new();
    cache.emit(layout.top, Transform::IDENTITY, &mut out)?;
    Ok(out)
}

struct Cache<'a> {
    layout: &'a Layout,
    own: BTreeMap<CellId, Vec<RuleFinding>>,
    active: BTreeSet<CellId>,
    seen: BTreeSet<CellId>,
    limits: ResourceLimits,
}

impl Cache<'_> {
    fn mark(&mut self, cell: CellId) -> bool {
        if self.seen.insert(cell) {
            let mut active = self.own.contains_key(&cell);
            for c in &self.layout.masters[&cell].children {
                active |= self.mark(c.cell);
            }
            if active {
                self.active.insert(cell);
            }
        }
        self.active.contains(&cell)
    }
    fn emit(&self, cell: CellId, pose: Transform, out: &mut Vec<RuleFinding>) -> Result<()> {
        if let Some(hits) = self.own.get(&cell) {
            let mut batch = Vec::with_capacity(hits.len());
            for hit in hits {
                let f = &hit.finding;
                let edges = f
                    .edges_dbu
                    .iter()
                    .map(|e| Ok(Edge::new(pose.point(e.start)?, pose.point(e.end)?)))
                    .collect::<Result<_>>()?;
                batch.push(RuleFinding {
                    rule: hit.rule,
                    finding: Finding::new(
                        pose.bbox(f.bbox_dbu)?,
                        edges,
                        f.measured.clone(),
                        f.required.clone(),
                    ),
                });
            }
            extend_findings(out, batch, self.limits)?;
        }
        for c in &self.layout.masters[&cell].children {
            if self.active.contains(&c.cell) {
                c.for_each(|p| self.emit(c.cell, pose.compose(p)?, out))?;
            }
        }
        Ok(())
    }
}
