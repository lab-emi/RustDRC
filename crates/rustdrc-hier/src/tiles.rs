//! Tiled fill with whole-shell reconciliation. A spacing marker contains the
//! full bounds of both operands. Keeping an arbitrary clipped witness inside
//! the core would lose those bounds, and could turn a notch into a spacing.
use crate::{
    Layers, Layout, RuleFinding,
    engine::{extend_findings, selected_checks},
    layout::{Transform, source_keys},
};
use rayon::prelude::*;
use rustdrc_geom::{
    BBox, DeviceChoice, Point, Region, RegionBuilder, ResourceLimits, Result, Shape, SpatialIndex,
    check_off_grid,
};
use rustdrc_rules::{Check, Deck, Layer, Suite};
use rustlayout_core::LayerKey;
use rustlayout_gds::CellId;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

fn strict(w: BBox, b: BBox) -> bool {
    w.min.x < b.min.x && w.min.y < b.min.y && w.max.x > b.max.x && w.max.y > b.max.y
}

const HOT_TILE: usize = 450_000;

#[derive(Clone)]
pub(crate) struct Grid {
    cores: Arc<[BBox]>,
}

impl Layout {
    // Estimate multiplicity in local coordinates. Whole subtrees contribute
    // their cached count. Only partial large masters need spatial queries.
    fn weight(&self, cell: CellId, core: BBox) -> Result<usize> {
        let master = &self.masters[&cell];
        let Some(b) = master.bbox else { return Ok(0) };
        let Some(overlap) = b.intersection(core) else {
            return Ok(0);
        };
        if core.contains(b) {
            return Ok(master.shapes);
        }
        if master.shapes < 4096 {
            return Ok((overlap.area() * master.shapes as i128 / b.area().max(1)) as usize);
        }
        let mut count: usize = master
            .layers
            .values()
            .map(|r| {
                if r.len() >= 256 {
                    r.index().count(core)
                } else {
                    (0..r.len()).filter(|&i| r.bounds(i).touches(core)).count()
                }
            })
            .sum();
        let mut descend = |i: usize| {
            let child = master.children[i];
            let sub = &self.masters[&child.cell];
            if let Some(bounds) = sub.bbox {
                if core.contains(child.bbox(bounds)?) {
                    count += sub.shapes * usize::from(child.rows) * usize::from(child.cols);
                } else {
                    child.within(bounds, core, |pose| {
                        count += self.weight(child.cell, pose.inverse_bbox(core))?;
                        Ok(())
                    })?;
                }
            }
            Ok(())
        };
        if let Some(index) = &master.child_index {
            index.visit(core, descend)?;
        } else {
            for i in 0..master.children.len() {
                descend(i)?;
            }
        }
        Ok(count)
    }
}

impl Grid {
    fn new(layout: &Layout, side: i64, limits: ResourceLimits) -> Result<Self> {
        if side <= 0 {
            return Err(rustdrc_geom::Error::new(
                "engine.tile_size",
                "tile size must be positive",
            ));
        }
        if let Some((cached_side, grid)) = layout.grid.get()
            && *cached_side == side
            && grid.cores.len() <= limits.max_tiles
        {
            limits.memory_for(grid.cores.len(), size_of::<BBox>())?;
            return Ok(grid.clone());
        }
        let _timer = layout.profile.stage("hierarchy_ms");
        let Some(bounds) = layout.masters[&layout.top].bbox else {
            return Ok(Self {
                cores: Arc::default(),
            });
        };
        let count = |span| (i128::from(span) + i128::from(side) - 1) / i128::from(side);
        let count =
            usize::try_from(count(bounds.width()) * count(bounds.height())).unwrap_or(usize::MAX);
        limits.tiles(count)?;
        limits.memory_for(count, 128)?;
        let mut cores = Vec::with_capacity(count);
        let mut y = bounds.min.y;
        while y < bounds.max.y {
            let mut x = bounds.min.x;
            let y1 = y.saturating_add(side).min(bounds.max.y);
            while x < bounds.max.x {
                let x1 = x.saturating_add(side).min(bounds.max.x);
                cores.push(BBox::new(x, y, x1, y1));
                x = x1;
            }
            y = y1;
        }
        let grid = Self::schedule(cores, limits, |b| layout.weight(layout.top, b))?;
        let _ = layout.grid.set((side, grid.clone()));
        Ok(grid)
    }

    fn schedule(
        cores: Vec<BBox>,
        limits: ResourceLimits,
        weight: impl Fn(BBox) -> Result<usize> + Sync,
    ) -> Result<Self> {
        let mut spare = limits
            .max_tiles
            .min(limits.max_memory_bytes / 128)
            .saturating_sub(cores.len());
        let estimates: Vec<_> = cores
            .par_iter()
            .map(|&b| weight(b))
            .collect::<Result<_>>()?;
        let mut work = Vec::with_capacity(cores.len());
        for (b, n) in cores.into_iter().zip(estimates) {
            let mut parts = if n > 4 * HOT_TILE {
                4
            } else if n > HOT_TILE {
                2
            } else {
                1
            };
            while parts > 1
                && (spare < (parts * parts - 1) as usize || b.width().min(b.height()) < parts)
            {
                parts /= 2;
            }
            spare -= (parts * parts - 1) as usize;
            if parts == 1 {
                work.push((n, b));
                continue;
            }
            let x = |i| b.min.x + b.width() * i / parts;
            let y = |i| b.min.y + b.height() * i / parts;
            for j in 0..parts {
                for i in 0..parts {
                    let sub = BBox::new(x(i), y(j), x(i + 1), y(j + 1));
                    work.push((weight(sub)?, sub));
                }
            }
        }
        work.sort_unstable_by_key(|&(w, b)| (std::cmp::Reverse(w), b));
        Ok(Self {
            cores: work.into_iter().map(|(_, b)| b).collect(),
        })
    }

    /// Only these fixed worker closures own tile caches, even if an inner
    /// Rayon join steals another worker. No worker waits for a preceding tile.
    fn process<T: Send>(
        &self,
        limits: ResourceLimits,
        run: impl Fn(BBox, ResourceLimits) -> Result<T> + Sync,
        consume: impl FnMut(T) -> Result<usize> + Send,
    ) -> Result<()> {
        let width = self
            .cores
            .len()
            .min(rayon::current_num_threads())
            .min(12)
            .min((limits.max_memory_bytes / (128 << 20)).max(1));
        let next = AtomicUsize::new(0);
        let retained = AtomicUsize::new(0);
        let sink = Mutex::new(consume);
        (0..width).into_par_iter().try_for_each(|_| -> Result<()> {
            while let Some(&core) = self.cores.get(next.fetch_add(1, Relaxed)) {
                let scratch = limits.after_reserving(retained.load(Relaxed))?;
                let task = ResourceLimits {
                    max_memory_bytes: scratch.max_memory_bytes / width,
                    ..scratch
                };
                let result = run(core, task)?;
                // No nested parallelism while holding the sink. Save packed
                // pieces by core so completion order cannot affect ties.
                let mut consume = sink.lock().unwrap_or_else(|e| e.into_inner());
                let bytes = consume(result)?;
                limits.memory(bytes)?;
                retained.store(bytes, Relaxed);
            }
            Ok(())
        })
    }
}

#[derive(Default)]
struct Pieces {
    parts: Vec<(Point, Region, Vec<Shape>)>,
    complete_len: usize,
    retained: usize,
}
impl Pieces {
    fn bytes(&self) -> usize {
        self.retained + self.parts.capacity() * size_of::<(Point, Region, Vec<Shape>)>()
    }
    fn append(&mut self, core: BBox, complete: Region, seams: Vec<Shape>) {
        if complete.is_empty() && seams.is_empty() {
            return;
        }
        self.complete_len += complete.len();
        self.retained += complete.bytes()
            + seams.capacity() * size_of::<Shape>()
            + seams
                .iter()
                .filter(|s| s.as_rect().is_none())
                .map(|s| s.vertex_count() * size_of::<Point>() + 64)
                .sum::<usize>();
        self.parts.push((core.min, complete, seams));
    }
    // Bound a concurrent stitch by the packed input and output buffers
    // (including mixed-mask growth), plus the sweep and trace workspaces.
    // Two endpoints per seam edge can yield at most two trace edges.
    fn stitch_budget(&self) -> usize {
        let vertices = self
            .parts
            .iter()
            .flat_map(|(_, _, v)| v)
            .fold(0usize, |n, s| n.saturating_add(s.vertex_count()));
        self.bytes()
            .saturating_mul(4)
            .saturating_add(vertices.saturating_mul(512))
            .saturating_add(4096)
    }

    fn finish(mut self, limits: ResourceLimits) -> Result<Region> {
        self.parts.sort_unstable_by_key(|(p, ..)| (p.y, p.x));
        let seam_count = self.parts.iter().map(|(_, _, s)| s.len()).sum::<usize>();
        limits.memory(
            self.bytes()
                .saturating_add(seam_count.saturating_mul(size_of::<Shape>())),
        )?;
        let mut seams = Vec::with_capacity(seam_count);
        let mut complete = RegionBuilder::default();
        for (_, region, mut cut) in self.parts {
            self.retained -= region.bytes() + cut.capacity() * size_of::<Shape>();
            complete.extend_region(&region);
            seams.append(&mut cut);
            limits
                .memory(self.retained + complete.bytes() + seams.capacity() * size_of::<Shape>())?;
        }
        Region::from_partition(complete, seams, limits)
    }
}

fn partition(region: &Region, core: BBox, limits: ResourceLimits) -> Result<(Region, Vec<Shape>)> {
    let mut seams = Vec::new();
    for i in 0..region.len() {
        let b = region.bounds(i);
        if !strict(core, b) && b.intersection(core).is_some_and(|b| b.area() > 0) {
            seams.extend(region.shape(i).clipped(core, limits)?);
        }
    }
    let inside = region.select(|i| strict(core, region.bounds(i)));
    Ok((inside, seams))
}

fn needs_whole(deck: &Deck, name: &str, selectors: &mut BTreeSet<String>) -> bool {
    match &deck.layers[name] {
        Layer::Size { .. } => true,
        Layer::Interacting { a, b } => {
            // A selection is local only for complete left-hand shells.
            selectors.insert(a.clone());
            !matches!(deck.layers[a], Layer::Gds { .. })
                || !matches!(deck.layers[b], Layer::Gds { .. })
        }
        def => def.sources().any(|src| needs_whole(deck, src, selectors)),
    }
}

impl Layout {
    fn arbitrary_layers(&self) -> BTreeSet<LayerKey> {
        self.masters
            .values()
            .flat_map(|m| m.layers.iter())
            .filter_map(|(&k, r)| r.polygons().iter().any(|s| !s.octilinear()).then_some(k))
            .collect()
    }

    /// Extract only the ancestors of one process layer. Keep its canonical
    /// interiors compact and stitch the cut faces before connectivity.
    pub fn process_layer(
        &self,
        deck: &Deck,
        name: &str,
        side: i64,
        limits: ResourceLimits,
    ) -> Result<Region> {
        Ok(self
            .process_layers_batch(deck, &[name], side, limits)?
            .remove(name)
            .expect("requested layer"))
    }

    /// Normalize the union of input masks once per tile. The same derivation
    /// DAG serves all requested outputs, including dependencies of other outputs.
    pub fn process_layers_batch(
        &self,
        deck: &Deck,
        names: &[&str],
        side: i64,
        limits: ResourceLimits,
    ) -> Result<LayerBatch> {
        let names: Vec<_> = names
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if names.is_empty() {
            return Ok(LayerBatch::new());
        }
        let keys = source_keys(deck, names.iter().copied())?;
        let grid = Grid::new(self, side, limits)?;
        let mut selectors = BTreeSet::new();
        let whole = names
            .iter()
            .any(|name| needs_whole(deck, name, &mut selectors))
            || !selectors.is_empty()
            || !self.arbitrary_layers().is_disjoint(&keys);
        if whole || grid.cores.len() <= 1 {
            let masks = self.extract(&keys, None, limits)?;
            if let [core] = grid.cores.as_ref() {
                self.profile
                    .tile(*core, 1, masks.values().map(Region::len).sum());
            }
            let scratch = limits.after_reserving(masks.values().map(Region::bytes).sum())?;
            let mut layers =
                Layers::new(deck, &masks, self.units, scratch).with_profile(&self.profile);
            layers.precompute_outputs(&names)?;
            return names
                .into_iter()
                .map(|name| Ok((name.to_owned(), layers.cached(name)?.as_ref().clone())))
                .collect();
        }
        let mut pieces: Vec<_> = names.iter().map(|_| Pieces::default()).collect();
        grid.process(
            limits,
            |core, scratch| {
                let masks = self.extract(&keys, Some(core), scratch)?;
                self.profile.tile(
                    core,
                    grid.cores.len(),
                    masks.values().map(Region::len).sum(),
                );
                let scratch = scratch.after_reserving(masks.values().map(Region::bytes).sum())?;
                let mut layers =
                    Layers::new(deck, &masks, self.units, scratch).with_profile(&self.profile);
                layers.precompute_outputs(&names)?;
                let results = names
                    .iter()
                    .map(|name| partition(layers.cached(name)?.as_ref(), core, scratch))
                    .collect::<Result<Vec<_>>>()?;
                Ok((core, results))
            },
            |(core, results)| {
                for (p, (inside, seams)) in pieces.iter_mut().zip(results) {
                    p.append(core, inside, seams);
                }
                Ok(pieces.iter().map(Pieces::bytes).sum())
            },
        )?;
        let mut retained: usize = pieces.iter().map(Pieces::bytes).sum();
        let mut batch = LayerBatch::new();
        for (name, p) in names.into_iter().zip(pieces) {
            retained -= p.bytes();
            let region = p.finish(limits.after_reserving(retained)?)?;
            retained += region.bytes();
            limits.memory(retained)?;
            batch.insert(name.to_owned(), region);
        }
        Ok(batch)
    }
}

fn run(
    layers: &Layers<'_>,
    layout: &Layout,
    rules: &[usize],
    suite: Suite,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    selected_checks(
        layers,
        layout.units,
        rules,
        suite,
        layout.chip_bbox,
        limits,
        DeviceChoice::Cpu,
    )
    .map(|p| p.0)
}

fn whole(
    layout: &Layout,
    deck: &Deck,
    rules: &[usize],
    suite: Suite,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    let names: BTreeSet<_> = rules
        .iter()
        .flat_map(|&i| deck.rules[i].check.layers())
        .collect();
    let masks = layout.extract(&source_keys(deck, names.iter().copied())?, None, limits)?;
    let limits = limits.after_reserving(masks.values().map(Region::bytes).sum())?;
    let mut layers = Layers::new(deck, &masks, layout.units, limits).with_profile(&layout.profile);
    let names:BTreeSet<_>=rules.iter().filter(|&&i|!matches!(&deck.rules[i].check,Check::OffGrid{layer} if matches!(deck.layers[layer],Layer::Gds{..}))).flat_map(|&i|deck.rules[i].check.layers()).collect();
    layers.precompute_outputs(&names.into_iter().collect::<Vec<_>>())?;
    run(&layers, layout, rules, suite, limits)
}

#[derive(Clone, Copy)]
struct Alignment {
    own: bool,
    tree: bool,
}

struct GridCheck<'a> {
    layout: &'a Layout,
    grid: i64,
    keys: BTreeSet<LayerKey>,
    aligned: BTreeMap<CellId, Alignment>,
}

impl GridCheck<'_> {
    fn on_grid(&self, p: Point) -> bool {
        p.x % self.grid == 0 && p.y % self.grid == 0
    }

    fn pitches(&self, child: &crate::layout::Placement) -> bool {
        (child.cols == 1 || self.on_grid(child.col)) && (child.rows == 1 || self.on_grid(child.row))
    }

    fn classify(&mut self, cell: CellId) -> Alignment {
        if let Some(&v) = self.aligned.get(&cell) {
            return v;
        }
        let m = &self.layout.masters[&cell];
        let own = m.layers.iter().all(|(k, r)| {
            !self.keys.contains(k)
                || (0..r.len()).all(|i| {
                    if let Some(b) = r.rect(i) {
                        return self.on_grid(b.min) && self.on_grid(b.max);
                    }
                    let mut ok = true;
                    r.shape(i)
                        .visit_rings(|ring| ok &= ring.iter().all(|&p| self.on_grid(p)));
                    ok
                })
        });
        let mut tree = own;
        for child in &m.children {
            // Always classify descendants, including siblings of dirty cells.
            tree &= self.classify(child.cell).tree
                && self.on_grid(child.pose.offset)
                && self.pitches(child);
        }
        let v = Alignment { own, tree };
        self.aligned.insert(cell, v);
        v
    }

    fn visit(
        &self,
        cell: CellId,
        pose: Transform,
        emit: &mut impl FnMut(LayerKey, Shape) -> Result<()>,
    ) -> Result<()> {
        // D4 preserves the grid lattice. A non-aligned translation can also
        // cancel a master's residue, so test actual transformed vertices there.
        let aligned = self.on_grid(pose.offset);
        let status = self.aligned[&cell];
        if aligned && status.tree {
            return Ok(());
        }
        let m = &self.layout.masters[&cell];
        if !(aligned && status.own) {
            for (&key, r) in &m.layers {
                if self.keys.contains(&key) {
                    for shape in r.iter() {
                        emit(key, shape.map(|p| pose.point(p))?)?;
                    }
                }
            }
        }
        for child in &m.children {
            if self.aligned[&child.cell].tree
                && self.pitches(child)
                && self.on_grid(pose.point(child.pose.offset)?)
            {
                continue;
            }
            child.for_each(|p| self.visit(child.cell, pose.compose(p)?, emit))?;
        }
        Ok(())
    }
}

fn off_grid(
    layout: &Layout,
    deck: &Deck,
    ids: &[usize],
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let start = layout.profile.start();
    let grid = layout.units.dbu(deck.grid_nm)?;
    let mut by_key = BTreeMap::<_, Vec<_>>::new();
    for &i in ids {
        let key = source_keys(deck, deck.rules[i].check.layers())?
            .into_iter()
            .next()
            .expect("raw mask");
        by_key.entry(key).or_default().push(i);
    }
    let keys = by_key.keys().copied().collect();
    let mut buffers = BTreeMap::<_, RegionBuilder>::new();
    let mut found = BTreeSet::new();
    let mut flush = |key, buffer: &mut RegionBuilder| -> Result<()> {
        for finding in check_off_grid(&std::mem::take(buffer).finish(), grid, limits)? {
            for &rule in &by_key[&key] {
                found.insert(RuleFinding {
                    rule,
                    finding: finding.clone(),
                });
                limits.violations(found.len())?;
                limits.memory_for(found.len(), 512)?;
            }
        }
        Ok(())
    };
    if grid <= 0 {
        return Err(rustdrc_geom::Error::new(
            "geometry.grid",
            "manufacturing grid must be positive",
        ));
    }
    limits.memory_for(layout.masters.len(), 64)?;
    let mut check = GridCheck {
        layout,
        grid,
        keys,
        aligned: BTreeMap::new(),
    };
    check.classify(layout.top);
    check.visit(layout.top, Transform::IDENTITY, &mut |key, shape| {
        let buffer = buffers.entry(key).or_default();
        buffer.push(shape);
        if buffer.len() >= 8192 {
            flush(key, buffer)?;
        }
        Ok(())
    })?;
    for (key, b) in &mut buffers {
        flush(*key, b)?;
    }
    for &i in ids {
        layout.profile.rule(&deck.rules[i], start);
    }
    Ok(found.into_iter().collect())
}

pub(crate) fn main_checks(
    layout: &Layout,
    deck: &Deck,
    side: i64,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    let grid = Grid::new(layout, side, limits)?;
    let ids: Vec<_> = deck
        .rules
        .iter()
        .enumerate()
        .filter_map(|(i, r)| (r.suite == Suite::Main).then_some(i))
        .collect();
    layout.profile.hierarchy(|h| {
        h.grid_tiles = grid.cores.len();
        h.tiling_mode = Some(if grid.cores.len() > 1 {
            "clipped_halo"
        } else {
            "single_tile"
        });
    });
    if grid.cores.len() <= 1 {
        layout.profile.hierarchy(|h| {
            h.tile_count = grid.cores.len();
            h.max_tile_shapes = layout.masters[&layout.top].shapes;
        });
        return whole(layout, deck, &ids, Suite::Main, limits);
    }
    let arbitrary = layout.arbitrary_layers();
    let mut raw = Vec::new();
    let mut groups = BTreeMap::<_, Vec<usize>>::new();
    let mut global = BTreeMap::<_, Vec<usize>>::new();
    for i in ids {
        let check = &deck.rules[i].check;
        if let Check::OffGrid { layer } = check
            && matches!(deck.layers[layer], Layer::Gds { .. })
        {
            raw.push(i);
            continue;
        }
        let keys = source_keys(deck, check.layers())?;
        let required = match check {
            Check::WideMetalSpacing {
                run_nm,
                width_nm,
                min_nm,
                ..
            } => run_nm.max(width_nm).saturating_add(*min_nm),
            _ => check.halo_nm(),
        };
        let mut selectors = BTreeSet::new();
        let whole = check
            .layers()
            .into_iter()
            .any(|name| needs_whole(deck, name, &mut selectors));
        if !arbitrary.is_disjoint(&keys)
            || whole
            || ((!selectors.is_empty() || matches!(check, Check::Enclosure { .. }))
                && cut_plan(deck, check).is_none())
            || matches!(
                check,
                Check::SameNetSpacing { .. }
                    | Check::MinHoleArea { .. }
                    | Check::OffGrid { .. }
                    | Check::EolEnclosure { .. }
                    | Check::EolSpacing { .. }
            )
        {
            global.entry(keys).or_default().push(i);
        } else {
            groups.entry(required > 12_000).or_default().push(i);
        }
    }
    let mut found = off_grid(layout, deck, &raw, limits)?;

    for ids in groups.into_values() {
        let batch = tile_group(layout, deck, &grid, &ids, limits)?;
        extend_findings(&mut found, batch, limits)?;
    }

    for ids in global.into_values() {
        extend_findings(
            &mut found,
            whole(layout, deck, &ids, Suite::Main, limits)?,
            limits,
        )?;
    }
    Ok(found)
}

// Intersection, subtraction and selection only shrink or retain each
// normalized left shell. Derive them once for owned complete cuts and once
// for stitched cuts. Never decide interaction from a truncated left shell.
#[derive(Default)]
struct Cuts<'a> {
    rules: Vec<usize>,
    masks: BTreeSet<&'a str>,
}

fn cut_inputs<'a>(
    deck: &'a Deck,
    mut name: &'a str,
    partners: &mut BTreeSet<&'a str>,
) -> Option<&'a str> {
    loop {
        match &deck.layers[name] {
            Layer::Gds { .. } => return Some(name),
            Layer::And { a, b } | Layer::Not { a, b } | Layer::Interacting { a, b }
                if matches!(deck.layers[b], Layer::Gds { .. }) =>
            {
                partners.insert(b);
                name = a;
            }
            _ => return None,
        }
    }
}

fn cut_plan<'a>(deck: &'a Deck, check: &'a Check) -> Option<(&'a str, BTreeSet<&'a str>)> {
    let (inner, outer) = match check {
        Check::Enclosure { outer, inner, .. } => (inner, outer),
        Check::TwoLayerSpacing { a, b, .. }
            if matches!(deck.layers[a], Layer::Interacting { .. }) =>
        {
            (a, b)
        }
        _ => return None,
    };
    if !matches!(deck.layers[outer], Layer::Gds { .. }) {
        return None;
    }
    let mut inputs = BTreeSet::from([outer.as_str()]);
    let cut = cut_inputs(deck, inner, &mut inputs)?;
    (!inputs.contains(cut)).then_some((cut, inputs))
}

fn cut_checks<'a>(
    layout: &Layout,
    deck: &'a Deck,
    plans: &BTreeMap<&'a str, Cuts<'a>>,
    source: &Layers<'_>,
    owned: &mut Layers<'_>,
    support: Option<&BTreeMap<&str, usize>>,
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    let mut found = Vec::new();
    for (&name, plan) in plans {
        let empty = BTreeMap::new();
        let mut group =
            Layers::new(deck, &empty, layout.units, limits).with_profile(&layout.profile);
        let cuts = if let Some(offset) = support {
            owned.cached(name)?.select(|i| i >= offset[name])
        } else {
            owned.cached(name)?.as_ref().clone()
        };
        group.set(name, cuts)?;
        for &mask in &plan.masks {
            group.set(mask, source.cached(mask)?.as_ref().clone())?;
        }
        let mut ids = Vec::new();
        for &id in &plan.rules {
            let rule = &deck.rules[id].check;
            for layer in rule.layers() {
                group.get(layer)?;
            }
            if let Check::TwoLayerSpacing { a, .. } = rule
                && support.is_none()
            {
                // Both operands must be complete for the ordinary pair pass.
                owned.set(a, group.cached(a)?.as_ref().clone())?;
            } else {
                ids.push(id);
            }
        }
        extend_findings(
            &mut found,
            run(&group, layout, &ids, Suite::Main, limits)?,
            limits,
        )?;
    }
    Ok(found)
}

fn tile_group(
    layout: &Layout,
    deck: &Deck,
    grid: &Grid,
    ids: &[usize],
    limits: ResourceLimits,
) -> Result<Vec<RuleFinding>> {
    let mut halo = 1;
    let mut local = Vec::new();
    let mut measured = Vec::new();
    let mut neighbors = BTreeMap::<&str, Vec<(&str, i64)>>::new();
    let mut plans = BTreeMap::<&str, Cuts<'_>>::new();
    let mut outputs = BTreeSet::<&str>::new();
    let mut targets = BTreeSet::<&str>::new();
    for &i in ids {
        let c = &deck.rules[i].check;
        let reach = layout.units.dbu(c.halo_nm())?;
        // Width and parallel run length are evaluated on complete shells:
        // either strictly inside the core, or restored by seam replay.
        // Only the spacing reach can bring another shell into the pair.
        halo = halo.max(reach.saturating_add(1));
        if let Some((cut, partners)) = cut_plan(deck, c) {
            let plan = plans.entry(cut).or_default();
            plan.rules.push(i);
            for &partner in &partners {
                neighbors.entry(partner).or_default().push((cut, reach));
                outputs.insert(partner);
            }
            plan.masks.extend(partners);
            outputs.insert(cut);
            if let Check::TwoLayerSpacing { a, b, .. } = c {
                local.push(i);
                neighbors.entry(a).or_default().push((b, reach));
                neighbors.entry(b).or_default().push((a, reach));
            }
            continue;
        }
        targets.extend(c.layers());
        match c {
            Check::MinArea { .. } => {
                measured.push(i);
                continue;
            }
            Check::MinSpacing { layer, .. } | Check::WideMetalSpacing { layer, .. } => {
                neighbors.entry(layer).or_default().push((layer, reach));
            }
            Check::TwoLayerSpacing { a, b, .. } => {
                neighbors.entry(a).or_default().push((b, reach));
                neighbors.entry(b).or_default().push((a, reach));
            }
            _ => {}
        }
        outputs.extend(c.layers());
        local.push(i);
    }
    targets.extend(&outputs);
    let targets: Vec<_> = targets.into_iter().collect();
    let keys = source_keys(deck, targets.iter().copied())?;
    let mut pieces = BTreeMap::<_, Pieces>::new();
    let mut found = Vec::new();
    let mut retry = BTreeSet::new();
    let tiles = layout.profile.stage("main_tiles_ms");
    grid.process(
        limits,
        |core, scratch| {
            let window = core.expanded(halo, halo);
            let masks = layout.extract(&keys, Some(window), scratch)?;
            let n = masks.values().map(Region::len).sum::<usize>();
            if n == 0 {
                return Ok((core, n, Vec::new(), Vec::new(), BTreeSet::new()));
            }
            let scratch = scratch.after_reserving(masks.values().map(Region::bytes).sum())?;
            let mut layers =
                Layers::new(deck, &masks, layout.units, scratch).with_profile(&layout.profile);
            layers.precompute_outputs(&targets)?;
            let mut redo = BTreeSet::new();
            let mut hits = run(&layers, layout, &measured, Suite::Main, scratch)?;
            hits.retain(|f| {
                let b = f.finding.bbox_dbu;
                // MinArea only emits components BELOW the threshold. A larger
                // clipped component proves pass by inclusion. A small cut piece
                // touching the core needs a full-component measurement.
                if !strict(window, b) {
                    if b.touches(core) && matches!(deck.rules[f.rule].check, Check::MinArea { .. })
                    {
                        redo.insert(f.rule);
                    }
                    return false;
                }
                b.min.x >= core.min.x
                    && b.min.x < core.max.x
                    && b.min.y >= core.min.y
                    && b.min.y < core.max.y
            });
            let empty = BTreeMap::new();
            let mut inner =
                Layers::new(deck, &empty, layout.units, scratch).with_profile(&layout.profile);
            let _timer = layout.profile.stage("tiling_ms");
            let mut crossing = BTreeMap::new();
            for &name in &outputs {
                let region = layers.cached(name)?;
                let (inside, seams) = partition(&region, core, scratch)?;
                inner.set(name, inside)?;
                crossing.insert(name, seams);
            }
            drop(_timer);
            hits.extend(cut_checks(
                layout, deck, &plans, &layers, &mut inner, None, scratch,
            )?);
            let _timer = layout.profile.stage("tiling_ms");
            for plan in plans.values() {
                for &id in &plan.rules {
                    if let Check::TwoLayerSpacing { a, .. } = &deck.rules[id].check {
                        crossing.entry(a).or_default();
                    }
                }
            }
            drop(layers);
            // Only a shape close to a seam or a crossing shell can form a
            // missing pair. A bbox query may include extra complete neighbors,
            // which are harmless because these rules are unary or pairwise.
            let indices: BTreeMap<_, _> = crossing
                .iter()
                .map(|(&name, parts)| (name, SpatialIndex::new(parts.iter().map(Shape::bbox))))
                .collect();
            let mut boundary = Vec::new();
            for (name, seams) in crossing {
                let a = inner.cached(name)?;
                let support = if let Some(partners) = neighbors.get(name) {
                    a.select(|j| {
                        partners.iter().any(|&(other, h)| {
                            let query = a.bounds(j).expanded(h, h);
                            !strict(core, query) || indices[other].any(query, |_| true)
                        })
                    })
                } else {
                    Region::default()
                };
                boundary.push((name, support, seams));
            }
            drop(_timer);
            hits.extend(run(&inner, layout, &local, Suite::Main, scratch)?);
            Ok((core, n, hits, boundary, redo))
        },
        |(core, n, hits, boundary, redo)| {
            layout.profile.tile(core, grid.cores.len(), n);
            retry.extend(redo);
            for (name, support, seams) in boundary {
                pieces.entry(name).or_default().append(core, support, seams);
            }
            extend_findings(&mut found, hits, limits)?;
            Ok(pieces.values().map(Pieces::bytes).sum::<usize>() + found.len() * 512)
        },
    )?;
    drop(tiles);
    {
        let _replay = layout.profile.stage("main_replay_ms");
        let empty = BTreeMap::new();
        let mut boundary =
            Layers::new(deck, &empty, layout.units, limits).with_profile(&layout.profile);
        let mut support = BTreeMap::new();
        let mut replay_names = outputs.clone();
        replay_names.extend(local.iter().flat_map(|&i| deck.rules[i].check.layers()));
        let stitch = layout.profile.stage("main_stitch_ms");
        let pending: Vec<_> = replay_names
            .into_iter()
            .map(|name| {
                let parts = pieces.remove(name).unwrap_or_default();
                support.insert(name, parts.complete_len);
                let bytes = parts.stitch_budget();
                (name, parts, bytes)
            })
            .collect();
        let budget = pending.iter().fold(0usize, |n, x| n.saturating_add(x.2));
        if budget <= limits.max_memory_bytes && pending.len() > 1 {
            let regions: Vec<_> = pending
                .into_par_iter()
                .map(|(name, parts, bytes)| {
                    let task = ResourceLimits {
                        max_memory_bytes: bytes,
                        ..limits
                    };
                    Ok((name, parts.finish(task)?))
                })
                .collect::<Result<_>>()?;
            for (name, region) in regions {
                boundary.set(name, region)?;
            }
        } else {
            for (name, parts, _) in pending {
                boundary.set(name, parts.finish(limits)?)?;
            }
        }
        drop(stitch);
        let mut anchors = Layers::new(deck, &empty, layout.units, limits);
        for &name in plans.keys() {
            anchors.set(name, boundary.cached(name)?.as_ref().clone())?;
        }
        let cuts = cut_checks(
            layout,
            deck,
            &plans,
            &boundary,
            &mut anchors,
            Some(&support),
            limits,
        )?;
        extend_findings(&mut found, cuts, limits)?;
        let replay = run(&boundary, layout, &local, Suite::Main, limits)?;
        extend_findings(&mut found, replay, limits)?;
    }
    found.retain(|f| !retry.contains(&f.rule));
    for i in retry {
        extend_findings(
            &mut found,
            whole(layout, deck, &[i], Suite::Main, limits)?,
            limits,
        )?;
    }
    Ok(found)
}

pub type LayerBatch = BTreeMap<String, Region>;

/// Derive latch-up and the antenna prefix together. Only the prefix survives
/// the latch-up evaluation, before loading high-cardinality contact geometry.
pub fn latchup_with_seeds(
    layout: &Layout,
    deck: &Deck,
    side: i64,
    limits: ResourceLimits,
    prefix: &[&str],
) -> Result<(Vec<RuleFinding>, LayerBatch)> {
    let limits = limits.after_reserving(layout.resident_bytes())?;
    let mut seeds = LayerBatch::new();
    let mut findings = latchup(layout, deck, side, limits, prefix, &mut seeds)?;
    findings.sort_unstable();
    findings.dedup();
    limits.violations(findings.len())?;
    Ok((findings, seeds))
}

// A normalized tap source interacts with the union of contacts iff it
// touches at least one original contact. Never normalize or retain that
// high-cardinality mask. The coverage solver sees complete well domains.
pub(crate) fn latchup(
    layout: &Layout,
    deck: &Deck,
    side: i64,
    limits: ResourceLimits,
    prefix: &[&str],
    seeds: &mut LayerBatch,
) -> Result<Vec<RuleFinding>> {
    let ids: Vec<_> = deck
        .rules
        .iter()
        .enumerate()
        .filter_map(|(i, r)| (r.suite == Suite::Latchup).then_some(i))
        .collect();
    let mut names = BTreeSet::new();
    let mut taps = Vec::new();
    for &i in &ids {
        if let Check::Latchup {
            active,
            well,
            taps: name,
            ..
        } = &deck.rules[i].check
        {
            names.extend([active.as_str(), well.as_str()]);
            if let Layer::Interacting { a, b } = &deck.layers[name]
                && matches!(deck.layers[b], Layer::Gds { .. })
            {
                taps.push((name.as_str(), a.as_str(), b.as_str()));
            } else {
                names.insert(name.as_str());
            }
        }
    }
    let mut targets = names.clone();
    targets.extend(taps.iter().map(|&(_, a, _)| a));
    targets.extend(prefix);
    let mut batch = {
        let _timer = layout.profile.stage(if prefix.is_empty() {
            "latchup_load_ms"
        } else {
            "shared_feol_ms"
        });
        layout.process_layers_batch(deck, &targets.into_iter().collect::<Vec<_>>(), side, limits)?
    };
    let empty = BTreeMap::new();
    let mut layers = Layers::new(deck, &empty, layout.units, limits).with_profile(&layout.profile);
    for &name in prefix {
        seeds.insert(name.to_owned(), batch[name].clone());
    }
    for &name in &names {
        layers.set(name, batch[name].clone())?;
    }
    // A deck may use different raw contact masks. Scan each unique mask once.
    let mut by_key = BTreeMap::<_, BTreeMap<_, _>>::new();
    for (name, a, b) in taps {
        let key = source_keys(deck, [b])?
            .into_iter()
            .next()
            .expect("raw contact");
        by_key.entry(key).or_default().insert(name, a);
    }
    let mut selected_bytes = 0;
    for (key, group) in by_key {
        let start = layout.profile.start();
        let task = limits
            .after_reserving(selected_bytes + batch.values().map(Region::bytes).sum::<usize>())?;
        let sources: Vec<_> = group.values().map(|&a| &batch[a]).collect();
        let selected = stream_select_multi(layout, key, &sources, task)?;
        for (&name, region) in group.keys().zip(selected) {
            selected_bytes += region.bytes();
            layout.profile.layer(name, start, region.len());
            layers.set(name, region)?;
        }
    }
    batch.retain(|name, _| names.contains(name.as_str()) || seeds.contains_key(name));
    let used = selected_bytes + batch.values().map(Region::bytes).sum::<usize>();
    drop(batch);
    let scratch = limits.after_reserving(used)?;
    let grid = Grid::new(layout, side, scratch)?;
    if grid.cores.len() <= 1
        || !layout
            .arbitrary_layers()
            .is_disjoint(&crate::active_masks(deck, Suite::Latchup)?)
    {
        return run(&layers, layout, &ids, Suite::Latchup, scratch);
    }
    let _timer = layout.profile.stage("latchup_ms");
    let mut findings = Vec::new();
    let mut index_bytes = 0;
    for rule in ids {
        let start = layout.profile.start();
        let Check::Latchup {
            active,
            well,
            taps,
            max_nm,
            side,
        } = &deck.rules[rule].check
        else {
            unreachable!()
        };
        let radius = layout.units.dbu(*max_nm)?;
        let a = layers.cached(active)?;
        let b = layers.cached(well)?;
        let t = layers.cached(taps)?;
        let additional = [&a, &b, &t]
            .into_iter()
            .map(|r| r.index_reserve(true, false))
            .sum::<usize>();
        scratch.memory(index_bytes + additional)?;
        for r in [&a, &b, &t] {
            let before = r.index_bytes();
            r.prepare_index();
            index_bytes += r.index_bytes() - before;
        }
        let (ai, bi, ti) = (a.index(), b.index(), t.index());
        let work = scratch.after_reserving(index_bytes)?;
        let mut pieces = Pieces::default();
        grid.process(
            work,
            |core, task| {
                // Every path of length <= radius ending in the core lies in W.
                // One extra DBU keeps equality and zero-area edge contacts
                // strictly away from any artificial domain boundary.
                let w = core.expanded(radius + 1, radius + 1);
                let clip = |r: &Region, index: &SpatialIndex, window: BBox| -> Result<Region> {
                    let mut shapes = Vec::new();
                    index.visit(window, |i| {
                        let s = r.shape(i);
                        if window.contains(s.bbox()) {
                            shapes.push(s);
                        } else {
                            shapes.extend(s.clipped(window, task)?);
                        }
                        task.shapes(shapes.len())?;
                        task.memory_for(shapes.len(), size_of::<Shape>())
                    })?;
                    Ok(Region::new(shapes))
                };
                let devices = clip(&a, ai, core)?;
                if devices.is_empty() {
                    return Ok((core, Region::default(), Vec::new()));
                }
                let wells = clip(&b, bi, w)?.normalized(task)?;
                let ties = clip(&t, ti, w)?.normalized(task)?;
                layout.profile.tile(
                    core,
                    grid.cores.len(),
                    devices.len() + wells.len() + ties.len(),
                );
                let gaps = rustdrc_geom::latchup_material(
                    &devices.normalized(task)?,
                    &wells,
                    &ties,
                    *side,
                    radius,
                    task,
                )?;
                partition(&Region::new(gaps), core, task).map(|(r, s)| (core, r, s))
            },
            |(core, inside, seams)| {
                pieces.append(core, inside, seams);
                Ok(pieces.bytes())
            },
        )?;
        let gaps = pieces.finish(work)?;
        for gap in gaps.iter() {
            limits.violations(findings.len() + 1)?;
            limits.memory_for(findings.len() + 1, 512)?;
            findings.push(RuleFinding {
                rule,
                finding: rustdrc_geom::latchup_marker(gap.bbox(), radius),
            });
        }
        layout.profile.rule(&deck.rules[rule], start);
    }
    Ok(findings)
}

fn stream_select_multi(
    layout: &Layout,
    key: LayerKey,
    sources: &[&Region],
    limits: ResourceLimits,
) -> Result<Vec<Region>> {
    use rustdrc_geom::{IndexedShape, PolygonIndex};
    use std::sync::atomic::AtomicBool;
    if sources.iter().all(|s| s.is_empty()) {
        return Ok(vec![Region::default(); sources.len()]);
    }
    let reserve = sources
        .iter()
        .map(|s| s.len() + s.index_reserve(true, true))
        .sum();
    let scratch = limits.after_reserving(reserve)?;
    let targets: Vec<_> = sources
        .iter()
        .map(|&s| {
            s.prepare_index();
            PolygonIndex::prepare(s);
            let hits: Vec<_> = (0..s.len()).map(|_| AtomicBool::new(false)).collect();
            (s, s.index(), PolygonIndex::new(s), hits)
        })
        .collect();
    let flush = |batch: &mut Vec<Shape>| -> Result<()> {
        batch.par_iter().try_for_each(|shape| {
            let query = IndexedShape::new(shape);
            for (source, index, polys, hits) in &targets {
                index.visit(shape.bbox(), |i| {
                    if !hits[i].load(Relaxed)
                        && polys.get(i).map_or_else(
                            || shape.as_rect().is_some() || shape.touches(&source.shape(i)),
                            |p| query.touches(&p),
                        )
                    {
                        hits[i].store(true, Relaxed);
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })?;
        batch.clear();
        Ok(())
    };
    let size = (scratch.max_memory_bytes / 512).clamp(1, 131072);
    let mut batch = Vec::with_capacity(size);
    layout.walk(
        layout.top,
        Transform::IDENTITY,
        &BTreeSet::from([key]),
        None,
        &mut |_, s| {
            batch.push(s);
            if batch.len() == size {
                flush(&mut batch)?;
            }
            Ok(())
        },
    )?;
    flush(&mut batch)?;
    drop(batch);
    let mut retained = 0;
    targets
        .into_iter()
        .map(|(s, _, _, hits)| {
            let selected = s.select(|i| hits[i].load(Relaxed));
            retained += selected.bytes();
            scratch.memory(retained)?;
            Ok(selected)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_grid_is_a_bounded_lpt_partition() {
        let limits = ResourceLimits {
            max_memory_bytes: 256 << 20,
            ..Default::default()
        };
        let hot = BBox::new(-100, -100, 1, 1);
        let cold = BBox::new(1, -100, 100, 1);
        let weight = |b: BBox| {
            Ok(if b == cold {
                1
            } else {
                b.area() as usize * 300
            })
        };
        let grid = Grid::schedule(vec![cold, hot], limits, weight).unwrap();
        assert_eq!(grid.cores.len(), 17);
        assert_eq!(grid.cores.last(), Some(&cold));
        assert!(
            grid.cores
                .windows(2)
                .all(|p| weight(p[0]).unwrap() >= weight(p[1]).unwrap())
        );
        assert_eq!(
            grid.cores.iter().map(|b| b.area()).sum::<i128>(),
            hot.area() + cold.area()
        );
        for (i, &b) in grid.cores.iter().enumerate() {
            assert!(
                grid.cores[..i]
                    .iter()
                    .all(|p| p.intersection(b).is_none_or(|r| r.area() == 0))
            );
        }
        let mut seen = BTreeSet::new();
        let active = AtomicUsize::new(0);
        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap()
            .install(|| {
                grid.process(
                    limits,
                    |core, task| {
                        assert!(active.fetch_add(1, Relaxed) < 2);
                        assert!(task.max_memory_bytes <= 128 << 20);
                        rayon::join(rayon::yield_now, rayon::yield_now);
                        active.fetch_sub(1, Relaxed);
                        Ok(core)
                    },
                    |b| {
                        assert!(seen.insert(b));
                        Ok(seen.len() * 32)
                    },
                )
                .unwrap();
            });
        assert_eq!(seen.len(), grid.cores.len());
        let capped = Grid::schedule(
            vec![cold, hot],
            ResourceLimits {
                max_tiles: 2,
                ..limits
            },
            weight,
        )
        .unwrap();
        assert_eq!(&*capped.cores, &[hot, cold]);
    }
}
