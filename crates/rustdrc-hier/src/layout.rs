use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rayon::prelude::*;
use rustdrc_geom::{BBox, Error, Point, Region, ResourceLimits, Result, Shape};
use rustdrc_rules::{Deck, Layer, Suite};
use rustlayout_core::{Affine2D, LayerKey, LayoutError, LayoutUnits, Linear2D};
use rustlayout_gds::{CellId, ParsedLayout, PathRecord};

pub type MaskRegions = BTreeMap<LayerKey, Region>;

#[derive(Clone, Copy, Debug)]
pub struct Units {
    pub pm_per_dbu: i64,
}

impl Units {
    fn new(units: LayoutUnits) -> Result<Self> {
        // GDS real8 and RustLayout's unit metadata are floating point. Recover
        // the integral physical unit, with tolerance only for encoding error.
        let pm = units.meters_per_dbu * 1.0e12;
        let integer = pm.round();
        if !(1.0..=1.0e9).contains(&integer) || (integer - pm).abs() > 8.0 * f64::EPSILON * pm {
            return Err(Error::new(
                "layout.dbu_unit",
                "DBU size must be an integral number of picometers",
            ));
        }
        Ok(Self {
            pm_per_dbu: integer as i64,
        })
    }

    pub fn dbu(self, nm: i64) -> Result<i64> {
        let pm = i128::from(nm) * 1000;
        let d = i128::from(self.pm_per_dbu);
        if pm % d != 0 {
            return Err(Error::new(
                "deck.distance_dbu",
                format!("{nm} nm is not an integral distance on a {d} pm DBU"),
            ));
        }
        i64::try_from(pm / d)
            .map_err(|_| Error::new("deck.distance_dbu", "distance exceeds integer DBU range"))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Placement {
    pub(crate) cell: CellId,
    pub(crate) pose: Transform,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) col: Point,
    pub(crate) row: Point,
}

impl Placement {
    fn count(self) -> usize {
        usize::from(self.cols) * usize::from(self.rows)
    }

    fn at(self, col: u16, row: u16) -> Result<Transform> {
        let offset = |a: i64, b: i64| -> Result<i64> {
            i64::try_from(i128::from(a) * i128::from(col) + i128::from(b) * i128::from(row))
                .map_err(|_| Error::new("layout.array_range", "array offset exceeds DBU range"))
        };
        Ok(Transform {
            offset: self.pose.offset.translated(
                offset(self.col.x, self.row.x)?,
                offset(self.col.y, self.row.y)?,
            )?,
            ..self.pose
        })
    }

    pub(crate) fn for_each(self, mut visit: impl FnMut(Transform) -> Result<()>) -> Result<()> {
        for row in 0..self.rows {
            for col in 0..self.cols {
                visit(self.at(col, row)?)?;
            }
        }
        Ok(())
    }

    fn bbox(self, child: BBox) -> Result<BBox> {
        let mut bbox = self.pose.bbox(child)?;
        for (c, r) in [
            (0, self.rows - 1),
            (self.cols - 1, 0),
            (self.cols - 1, self.rows - 1),
        ] {
            bbox = bbox.union(self.at(c, r)?.bbox(child)?);
        }
        Ok(bbox)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Transform {
    pub(crate) matrix: [i64; 4],
    pub(crate) offset: Point,
}

impl Transform {
    pub(crate) const IDENTITY: Self = Self {
        matrix: [1, 0, 0, 1],
        offset: Point::new(0, 0),
    };

    fn from_layout(t: Affine2D) -> Result<Self> {
        let matrix = match t.linear {
            Linear2D::ExactD4(d) => d.matrix_i8().map(i64::from),
            Linear2D::General(_) => {
                return Err(Error::new(
                    "layout.non_integral_transform",
                    "RustLayout did not certify an exact orthogonal unit-scale placement",
                ));
            }
        };
        Ok(Self {
            matrix,
            offset: Point::new(t.tx, t.ty).checked()?,
        })
    }

    pub(crate) fn point(self, p: Point) -> Result<Point> {
        let [a, b, c, d] = self.matrix.map(i128::from);
        let x = i128::from(p.x);
        let y = i128::from(p.y);
        let convert = |n| {
            i64::try_from(n).map_err(|_| {
                Error::new(
                    "layout.transform_range",
                    "instance transform exceeds DBU range",
                )
            })
        };
        Point::new(
            convert(a * x + b * y + i128::from(self.offset.x))?,
            convert(c * x + d * y + i128::from(self.offset.y))?,
        )
        .checked()
    }

    pub(crate) fn bbox(self, bbox: BBox) -> Result<BBox> {
        Ok(BBox::from_points(
            self.point(bbox.min)?,
            self.point(bbox.max)?,
        ))
    }

    pub(crate) fn compose(self, rhs: Self) -> Result<Self> {
        let [a, b, c, d] = self.matrix.map(i128::from);
        let [e, f, g, h] = rhs.matrix.map(i128::from);
        let mut matrix = [0; 4];
        for (out, v) in
            matrix
                .iter_mut()
                .zip([a * e + b * g, a * f + b * h, c * e + d * g, c * f + d * h])
        {
            *out = i64::try_from(v).map_err(|_| {
                Error::new(
                    "layout.transform_range",
                    "nested instance magnification exceeds DBU range",
                )
            })?;
        }
        Ok(Self {
            matrix,
            offset: self.point(rhs.offset)?,
        })
    }
}

#[derive(Default)]
pub(crate) struct Master {
    pub(crate) layers: MaskRegions,
    pub(crate) children: Vec<Placement>,
    pub(crate) bbox: Option<BBox>,
    pub(crate) shapes: usize,
    pub(crate) logical_shapes: usize,
    pub(crate) vertices: usize,
    pub(crate) local_bounds: Option<BBox>,
}

pub struct Layout {
    pub top_name: String,
    pub units: Units,
    pub chip_bbox: Option<BBox>,
    pub expanded_shapes: usize,
    pub(crate) top: CellId,
    pub(crate) masters: BTreeMap<CellId, Master>,
}

impl Layout {
    pub fn open(
        path: &Path,
        deck: &Deck,
        suite: Suite,
        top: Option<&str>,
        limits: ResourceLimits,
    ) -> Result<Self> {
        let bytes = std::fs::metadata(path)
            .map_err(|err| Error::new("layout.io", err.to_string()))?
            .len();
        if bytes > limits.max_input_bytes {
            return Err(Error::limit(
                "limit.input_bytes",
                bytes,
                limits.max_input_bytes,
            ));
        }
        // Geometry arenas, parser work queues and mapped input may coexist.
        let input_cap = (limits.max_memory_bytes / 5) as u64;
        if bytes > input_cap {
            return Err(Error::limit(
                "limit.memory",
                bytes.saturating_mul(5),
                limits.max_memory_bytes,
            ));
        }
        let parser_limits = rustlayout_core::ResourceLimits {
            max_file_bytes: limits.max_input_bytes.min(input_cap),
            max_cells: limits.max_shapes.saturating_add(1).min(1_000_000),
            max_shapes_per_cell: limits.max_shapes,
            max_vertices_per_shape: (limits.max_memory_bytes / 512).min(1_000_000),
            max_ram_mib: (limits.max_memory_bytes as u64 / (1024 * 1024)).max(1),
            ..rustlayout_core::ResourceLimits::standard()
        };
        let parsed =
            rustlayout_gds::parse_gds_file(path, &parser_limits).map_err(|error| match error {
                LayoutError::ResourceLimitExceeded {
                    limit: "max_file_bytes",
                    observed,
                    maximum,
                } => {
                    let code = if input_cap < limits.max_input_bytes {
                        "limit.memory"
                    } else {
                        "limit.input_bytes"
                    };
                    Error::limit(code, observed, maximum)
                }
                LayoutError::ResourceLimitExceeded {
                    limit: "max_shapes_per_cell",
                    observed,
                    maximum,
                } => Error::limit("limit.shapes", observed, maximum),
                LayoutError::ResourceLimitExceeded { .. } => {
                    Error::new("limit.layout_parser", error.to_string())
                }
                _ => Error::new("layout.parse", error.to_string()),
            })?;
        Self::from_parsed(&parsed, deck, suite, top, limits)
    }

    pub fn from_parsed(
        parsed: &ParsedLayout,
        deck: &Deck,
        suite: Suite,
        top: Option<&str>,
        limits: ResourceLimits,
    ) -> Result<Self> {
        let top = match top {
            Some(name) => parsed
                .cell_id(name)
                .ok_or_else(|| Error::new("layout.top", format!("cell {name:?} does not exist")))?,
            None => match parsed.top_cells.as_slice() {
                &[only] => only,
                [] => return Err(Error::new("layout.top", "layout has no top cell")),
                _ => {
                    return Err(Error::new(
                        "layout.top_ambiguous",
                        "layout has multiple top cells, select one with --top",
                    ));
                }
            },
        };
        limits.memory(
            usize::try_from(parsed.estimated_memory_bytes())
                .unwrap_or(usize::MAX)
                .saturating_mul(3),
        )?;
        let sources = active_masks(deck, suite)?;
        let mut masters = BTreeMap::new();
        load_master(
            parsed,
            top,
            &sources,
            limits,
            &mut masters,
            &mut BTreeSet::new(),
        )?;
        let root = &masters[&top];
        Ok(Self {
            top_name: parsed.cells[top.index()].name.clone(),
            units: Units::new(parsed.units)?,
            chip_bbox: root.local_bounds,
            top,
            expanded_shapes: root.logical_shapes,
            masters,
        })
    }

    pub fn flatten(&self, limits: ResourceLimits) -> Result<MaskRegions> {
        let root = &self.masters[&self.top];
        limits.memory(
            root.shapes
                .saturating_mul(224)
                .saturating_add(root.vertices.saturating_mul(32)),
        )?;
        let mut shapes: BTreeMap<LayerKey, Vec<Shape>> = BTreeMap::new();
        for (&key, region) in &root.layers {
            shapes.insert(key, region.shapes().to_vec());
        }
        if root.children.len() >= 64 {
            let chunks: Result<Vec<BTreeMap<LayerKey, Vec<Shape>>>> = root
                .children
                .par_chunks(64)
                .map(|chunk| {
                    let mut local = BTreeMap::new();
                    for &children in chunk {
                        if self.masters[&children.cell].shapes == 0 {
                            continue;
                        }
                        children
                            .for_each(|child| self.visit_into(children.cell, child, &mut local))?;
                    }
                    Ok(local)
                })
                .collect();
            for chunk in chunks? {
                for (key, mut list) in chunk {
                    shapes.entry(key).or_default().append(&mut list);
                }
            }
        } else {
            for &children in &root.children {
                if self.masters[&children.cell].shapes == 0 {
                    continue;
                }
                children.for_each(|child| self.visit_into(children.cell, child, &mut shapes))?;
            }
        }
        Ok(shapes
            .into_iter()
            .map(|(key, shapes)| (key, Region::new(shapes)))
            .collect())
    }

    fn visit_into(
        &self,
        cell: CellId,
        pose: Transform,
        out: &mut BTreeMap<LayerKey, Vec<Shape>>,
    ) -> Result<()> {
        let master = &self.masters[&cell];
        for (&key, region) in &master.layers {
            let dst = out.entry(key).or_default();
            dst.reserve(region.shapes().len());
            for shape in region.shapes() {
                dst.push(shape.map(|p| pose.point(p))?);
            }
        }
        for &children in &master.children {
            if self.masters[&children.cell].shapes == 0 {
                continue;
            }
            children.for_each(|child| self.visit_into(children.cell, pose.compose(child)?, out))?;
        }
        Ok(())
    }

    pub(crate) fn visit(
        &self,
        cell: CellId,
        pose: Transform,
        visit: &mut impl FnMut(LayerKey, Shape) -> Result<()>,
    ) -> Result<()> {
        let master = &self.masters[&cell];
        for (&key, region) in &master.layers {
            for shape in region.shapes() {
                visit(key, shape.map(|p| pose.point(p))?)?;
            }
        }
        for &children in &master.children {
            if self.masters[&children.cell].shapes == 0 {
                continue;
            }
            children.for_each(|child| self.visit(children.cell, pose.compose(child)?, visit))?;
        }
        Ok(())
    }
}

fn active_masks(deck: &Deck, suite: Suite) -> Result<BTreeSet<LayerKey>> {
    let mut keys = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let roots = deck
        .rules
        .iter()
        .filter(|r| suite.selects(r.suite))
        .flat_map(|rule| rule.check.layers());
    let process = deck
        .process
        .iter()
        .filter(|_| suite.selects(Suite::Antenna))
        .flat_map(|p| p.steps.iter().map(|step| step.layer.as_str()));
    let mut pending: Vec<_> = roots.chain(process).collect();
    while let Some(name) = pending.pop() {
        if !visited.insert(name) {
            continue;
        }
        let layer = deck
            .layers
            .get(name)
            .ok_or_else(|| Error::new("deck.layer", format!("undefined layer {name}")))?;
        if let Layer::Gds {
            gds_layer,
            gds_datatype,
        } = layer
        {
            keys.insert(LayerKey::new(*gds_layer, *gds_datatype));
        }
        pending.extend(layer.sources());
    }
    Ok(keys)
}

fn load_master(
    parsed: &ParsedLayout,
    id: CellId,
    sources: &BTreeSet<LayerKey>,
    limits: ResourceLimits,
    cache: &mut BTreeMap<CellId, Master>,
    visiting: &mut BTreeSet<CellId>,
) -> Result<()> {
    if cache.contains_key(&id) {
        return Ok(());
    }
    if visiting.len() >= 256 || !visiting.insert(id) {
        return Err(Error::new(
            "limit.hierarchy_depth",
            "cyclic or over-deep hierarchy",
        ));
    }
    let cell = parsed
        .cells
        .get(id.index())
        .ok_or_else(|| Error::new("layout.unresolved_cell", "cell ID is outside library"))?;
    if cell.is_placeholder {
        return Err(Error::new(
            "layout.unresolved_cell",
            format!("missing referenced cell {}", cell.name),
        ));
    }
    let mut result = Master::default();
    for (&key, layer) in &cell.layers {
        let count = layer.rects.len() + layer.polys.len() + layer.paths.len();
        result.logical_shapes = result.logical_shapes.saturating_add(count);
        limits.shapes(result.logical_shapes)?;
        if count == 0 {
            continue;
        }
        if !sources.contains(&key) {
            let b = layer.bbox;
            fold_bbox(
                &mut result.local_bounds,
                Some(BBox::new(
                    b.min_x.into(),
                    b.min_y.into(),
                    b.max_x.into(),
                    b.max_y.into(),
                )),
            );
            continue;
        }
        let mut shapes = Vec::new();
        for r in &layer.rects {
            shapes.push(Shape::rectangle(BBox::new(
                r.min_x.into(),
                r.min_y.into(),
                r.max_x.into(),
                r.max_y.into(),
            ))?);
        }
        for p in &layer.polys {
            let start = p.vertex_start as usize;
            let points = layer
                .poly_vertices
                .get(start..start + p.vertex_len as usize)
                .ok_or_else(|| {
                    Error::new(
                        "layout.vertices",
                        "polygon vertex range is outside its arena",
                    )
                })?;
            shapes.push(Shape::polygon(
                points
                    .iter()
                    .map(|p| Point::new(p.x.into(), p.y.into()))
                    .collect(),
                Vec::new(),
            )?);
        }
        for p in &layer.paths {
            let start = p.vertex_start as usize;
            let points = layer
                .path_vertices
                .get(start..start + p.vertex_len as usize)
                .ok_or_else(|| {
                    Error::new("layout.vertices", "path vertex range is outside its arena")
                })?;
            shapes.extend(
                exact_path(
                    p,
                    points
                        .iter()
                        .map(|p| Point::new(p.x.into(), p.y.into()))
                        .collect(),
                    limits,
                )?
                .into_shapes(),
            );
        }
        result.shapes += shapes.len();
        result.vertices += shapes.iter().map(Shape::vertex_count).sum::<usize>();
        let region = Region::new(shapes);
        fold_bbox(&mut result.bbox, region.bbox());
        fold_bbox(&mut result.local_bounds, region.bbox());
        result.layers.insert(key, region);
    }
    for s in &cell.srefs {
        result.children.push(Placement {
            cell: s.target,
            pose: Transform::from_layout(s.transform)?,
            cols: 1,
            rows: 1,
            col: Point::default(),
            row: Point::default(),
        });
    }
    for a in &cell.arefs {
        let pitch = |vector: rustlayout_core::PointI64, count| -> Result<Point> {
            if count <= 1 {
                return Ok(Point::default());
            }
            let count = i64::from(count);
            if vector.x % count != 0 || vector.y % count != 0 {
                return Err(Error::new(
                    "layout.non_integral_array",
                    "array pitch is outside the integer DBU lattice",
                ));
            }
            Point::new(vector.x / count, vector.y / count).checked()
        };
        if a.cols == 0 || a.rows == 0 {
            return Err(Error::new(
                "layout.array_dimensions",
                "empty array placement",
            ));
        }
        result.children.push(Placement {
            cell: a.target,
            pose: Transform::from_layout(a.transform)?,
            cols: a.cols,
            rows: a.rows,
            col: pitch(a.col_vec, a.cols)?,
            row: pitch(a.row_vec, a.rows)?,
        });
    }
    for &placement in &result.children {
        load_master(parsed, placement.cell, sources, limits, cache, visiting)?;
        let child = &cache[&placement.cell];
        let count = placement.count();
        result.shapes = result
            .shapes
            .saturating_add(child.shapes.saturating_mul(count));
        result.logical_shapes = result
            .logical_shapes
            .saturating_add(child.logical_shapes.saturating_mul(count));
        result.vertices = result
            .vertices
            .saturating_add(child.vertices.saturating_mul(count));
        limits.shapes(result.logical_shapes)?;
        fold_bbox(
            &mut result.bbox,
            child.bbox.map(|b| placement.bbox(b)).transpose()?,
        );
        fold_bbox(
            &mut result.local_bounds,
            child.local_bounds.map(|b| placement.bbox(b)).transpose()?,
        );
    }
    limits.shapes(result.shapes)?;
    visiting.remove(&id);
    cache.insert(id, result);
    Ok(())
}

fn fold_bbox(current: &mut Option<BBox>, added: Option<BBox>) {
    if let Some(bbox) = added {
        *current = Some(current.map_or(bbox, |old| old.union(bbox)));
    }
}

fn exact_path(
    record: &PathRecord,
    mut points: Vec<Point>,
    limits: ResourceLimits,
) -> Result<Region> {
    let w = i64::from(record.width);
    if w <= 0 || w % 2 != 0 || !matches!(record.pathtype, 0 | 2 | 4) {
        return Err(Error::new(
            "layout.non_integral_path",
            "PATH requires positive even width and flush, square or explicit extensions",
        ));
    }
    let half = w / 2;
    points.dedup();
    if points.len() < 2 {
        return Err(Error::new(
            "layout.path",
            "PATH requires two distinct spine points",
        ));
    }
    let cap = |extension: i32| match record.pathtype {
        2 => half,
        4 => i64::from(extension),
        _ => 0,
    };
    let mut boxes = Vec::new();
    for (i, pair) in points.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        let (dx, dy) = ((b.x - a.x).signum(), (b.y - a.y).signum());
        if dx != 0 && dy != 0 {
            return Err(Error::new(
                "layout.non_integral_path",
                "angled PATH edges require non-integer offsets",
            ));
        }
        let begin = if i == 0 { cap(record.bgnextn) } else { half };
        let end = if i + 2 == points.len() {
            cap(record.endextn)
        } else {
            half
        };
        if (b.x - a.x).abs() + (b.y - a.y).abs() + begin + end <= 0 {
            return Err(Error::new(
                "layout.path",
                "PATH extension removes the entire segment",
            ));
        }
        let a = a.translated(-dx * begin, -dy * begin)?;
        let b = b.translated(dx * end, dy * end)?;
        boxes.push(Shape::rectangle(
            BBox::from_points(a, b).expanded(dy.abs() * half, dx.abs() * half),
        )?);
    }
    Region::new(boxes).normalized(limits)
}
