use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::Path;

use rustdrc_geom::{Error, Finding, Point, ResourceLimits, Result};
use rustdrc_hier::{Layout, RuleFinding};
use rustdrc_rules::{Deck, Pdk, Suite};
use rustlayout_core::{
    LayoutOverlay, MarkerSeverity, OverlayKind, OverlayLimits, OverlayMarker, OverlaySchema,
};
use serde::Serialize;

#[derive(Serialize)]
pub struct Report {
    schema: &'static str,
    ok: bool,
    pub status: &'static str,
    pub pdk: Pdk,
    pub suite: Suite,
    #[serde(skip_serializing_if = "Option::is_none")]
    deck: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dbu_pm: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expanded_shapes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rules_evaluated: Option<usize>,
    total_violations: Option<usize>,
    pub rule_counts: BTreeMap<String, usize>,
    pub violations: Vec<Violation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wall_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<rustdrc_hier::Timing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<Diagnostic>,
}

#[derive(Serialize)]
pub struct Diagnostic {
    pub code: &'static str,
    pub message: String,
}

#[derive(Serialize)]
pub struct Violation {
    rule_id: String,
    category: &'static str,
    cell: String,
    #[serde(flatten)]
    finding: Finding,
}

impl Report {
    pub fn verified(
        pdk: Pdk,
        suite: Suite,
        deck: &Deck,
        layout: &Layout,
        results: Vec<RuleFinding>,
        enabled: usize,
    ) -> Self {
        let mut violations: Vec<_> = results
            .into_iter()
            .map(|r| Violation {
                rule_id: deck.rules[r.rule].id.clone(),
                category: deck.rules[r.rule].check.category(),
                cell: layout.top_name.clone(),
                finding: r.finding,
            })
            .collect();
        violations.sort_unstable_by(|a, b| (&a.rule_id, &a.finding).cmp(&(&b.rule_id, &b.finding)));
        violations.dedup_by(|a, b| a.rule_id == b.rule_id && a.finding == b.finding);
        let mut rule_counts = BTreeMap::new();
        for v in &violations {
            *rule_counts.entry(v.rule_id.clone()).or_insert(0) += 1;
        }
        let ok = violations.is_empty();
        Self {
            schema: "rusteda.v1",
            ok,
            status: if ok { "clean" } else { "violations" },
            pdk,
            suite,
            deck: Some(deck.name.clone()),
            top: Some(layout.top_name.clone()),
            dbu_pm: Some(layout.units.pm_per_dbu),
            expanded_shapes: Some(layout.expanded_shapes),
            rules_evaluated: Some(enabled),
            total_violations: Some(violations.len()),
            rule_counts,
            violations,
            device: None,
            wall_ms: None,
            timing: None,
            diagnostic: None,
        }
    }

    pub fn unverified(pdk: Pdk, suite: Suite, error: Error) -> Self {
        Self {
            schema: "rusteda.v1",
            ok: false,
            status: "unverified",
            pdk,
            suite,
            deck: None,
            top: None,
            dbu_pm: None,
            expanded_shapes: None,
            rules_evaluated: None,
            total_violations: None,
            rule_counts: BTreeMap::new(),
            violations: Vec::new(),
            device: None,
            wall_ms: None,
            timing: None,
            diagnostic: Some(Diagnostic {
                code: error.code,
                message: error.message,
            }),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self.status {
            "clean" => 0,
            "violations" => 1,
            _ => 2,
        }
    }
}

pub struct Artifacts<'a> {
    pub overlay: Option<&'a Path>,
    pub rdb: Option<&'a Path>,
}

impl Artifacts<'_> {
    pub fn write(
        &self,
        report: &Report,
        layout: &Layout,
        deck: &Deck,
        limits: ResourceLimits,
    ) -> Result<()> {
        if let Some(path) = self.overlay {
            let caps = OverlayLimits::default();
            if report.violations.len() > caps.max_markers {
                return Err(Error::limit(
                    "limit.overlay_markers",
                    report.violations.len(),
                    caps.max_markers,
                ));
            }
            limits.memory_for(report.violations.len(), 756)?;
            let overlay = LayoutOverlay {
                schema: OverlaySchema::V1,
                kind: OverlayKind::Drc,
                title: format!("{} DRC", report.pdk.name()),
                dbu_per_micron: 1_000_000.0 / layout.units.pm_per_dbu as f64,
                heatmap: None,
                markers: report
                    .violations
                    .iter()
                    .map(|v| {
                        let bbox = v.finding.bbox_dbu;
                        OverlayMarker {
                            bbox_dbu: [bbox.min.x, bbox.min.y, bbox.max.x, bbox.max.y],
                            severity: MarkerSeverity::Error,
                            category: v.rule_id.clone(),
                            label: format!("{} · {}", v.cell, v.category),
                            value: None,
                        }
                    })
                    .collect(),
                frames: Vec::new(),
            };
            overlay
                .validate(&caps)
                .map_err(|e| Error::new("report.overlay", e.to_string()))?;
            write_atomic(path, |out| {
                serde_json::to_writer(&mut *out, &overlay).map_err(std::io::Error::other)?;
                out.write_all(b"\n")
            })?;
        }
        if let Some(path) = self.rdb {
            write_atomic(path, |out| rdb(out, report, layout, deck))?;
        }
        Ok(())
    }
}

pub fn write_atomic(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<&mut std::fs::File>) -> std::io::Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let error =
        |e: &dyn std::fmt::Display| Error::new("report.write", format!("{}: {e}", path.display()));
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| error(&e))?;
    {
        let mut buffer = BufWriter::new(temporary.as_file_mut());
        write(&mut buffer)
            .and_then(|_| buffer.flush())
            .map_err(|e| error(&e))?;
    }
    temporary.persist(path).map_err(|e| error(&e))?;
    Ok(())
}

fn rdb(out: &mut impl Write, report: &Report, layout: &Layout, deck: &Deck) -> std::io::Result<()> {
    let top = escape(&layout.top_name);
    writeln!(out, "<?xml version=\"1.0\" encoding=\"utf-8\"?>")?;
    writeln!(
        out,
        "<report-database>\n<description>{}</description>\n<generator>RustDRC</generator>\n<top-cell>{top}</top-cell>\n<tags/>\n<categories>",
        escape(&deck.name)
    )?;
    for rule in deck.rules.iter().filter(|r| report.suite.selects(r.suite)) {
        writeln!(
            out,
            "<category><name>{}</name><description>{}</description><categories/></category>",
            escape(&rule.id),
            rule.check.category()
        )?;
    }
    writeln!(
        out,
        "</categories>\n<cells><cell><name>{top}</name><variant/><layout-name/><references/></cell></cells>\n<items>"
    )?;
    let pm = layout.units.pm_per_dbu;
    for v in &report.violations {
        let quoted = v.rule_id.replace('\\', "\\\\").replace('\'', "\\'");
        let bbox = v.finding.bbox_dbu;
        write!(
            out,
            "<item><tags/><category>'{}'</category><cell>{top}</cell><visited>false</visited><multiplicity>1</multiplicity><values>",
            escape(&quoted)
        )?;
        writeln!(
            out,
            "<value>box: ({};{})</value>",
            point_um(bbox.min, pm),
            point_um(bbox.max, pm)
        )?;
        for edge in &v.finding.edges_dbu {
            writeln!(
                out,
                "<value>edge: ({};{})</value>",
                point_um(edge.start, pm),
                point_um(edge.end, pm)
            )?;
        }
        writeln!(out, "</values></item>")?;
    }
    writeln!(out, "</items>\n</report-database>")
}

fn point_um(point: Point, pm: i64) -> String {
    fn um(v: i64, pm: i64) -> String {
        let sign = if v < 0 { "-" } else { "" };
        let magnitude = i128::from(v).abs() * i128::from(pm);
        format!(
            "{sign}{}.{:06}",
            magnitude / 1_000_000,
            magnitude % 1_000_000
        )
    }
    format!("{},{}", um(point.x, pm), um(point.y, pm))
}

fn escape(text: &str) -> String {
    let mut result = String::new();
    for c in text.chars() {
        match c {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            '\'' => result.push_str("&apos;"),
            _ => result.push(c),
        }
    }
    result
}
