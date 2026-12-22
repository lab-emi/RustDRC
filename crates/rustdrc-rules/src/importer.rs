//! Static import of literal layer mappings and recognized geometric predicates.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use regex::Regex;
use rustdrc_geom::{Error, Metric, Result};
use serde::{Deserialize, Serialize};

use crate::{Check, Deck, Layer, Rule, Schema, Suite};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub code: String,
    pub source: String,
    pub line: usize,
    pub message: String,
}

struct Line {
    path: String,
    number: usize,
    text: String,
}

impl Line {
    fn diagnostic(&self, code: &'static str, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            code: code.into(),
            source: self.path.clone(),
            line: self.number,
            message: message.into(),
        }
    }
}

pub enum Format {
    KLayout,
    Magic,
}

pub fn import(path: &Path, format: Format, max_input_bytes: u64) -> Result<Deck> {
    let path = path
        .canonicalize()
        .map_err(|e| Error::new("import.io", e.to_string()))?;
    let directory = path
        .parent()
        .ok_or_else(|| Error::new("import.io", "input has no parent directory"))?;
    let mut deck = Deck {
        schema: Schema::V1,
        name: path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("imported")
            .into(),
        pdk: None,
        grid_nm: 5,
        layers: BTreeMap::new(),
        rules: Vec::new(),
        process: None,
        import_diagnostics: Vec::new(),
    };
    let mut files = Files {
        root: directory,
        remaining: max_input_bytes,
        seen: BTreeSet::new(),
        lines: Vec::new(),
        diagnostics: Vec::new(),
    };
    files.read(&path, &format, 0)?;
    match format {
        Format::KLayout => klayout(
            &files.lines,
            &mut deck,
            klayout_table(&path, &mut files.remaining)?,
        )?,
        Format::Magic => magic(&files.lines, &mut deck)?,
    }
    deck.import_diagnostics.extend(files.diagnostics);
    deck.import_diagnostics
        .sort_by(|a, b| (&a.source, a.line, &a.code).cmp(&(&b.source, b.line, &b.code)));
    deck.validate()?;
    Ok(deck)
}

struct Files<'a> {
    root: &'a Path,
    remaining: u64,
    seen: BTreeSet<PathBuf>,
    lines: Vec<Line>,
    diagnostics: Vec<Diagnostic>,
}

impl Files<'_> {
    fn read(&mut self, path: &Path, format: &Format, depth: usize) -> Result<()> {
        if depth >= 32 {
            return Err(Error::new(
                "import.include_depth",
                "include depth exceeds 32",
            ));
        }
        if !self.seen.insert(path.into()) {
            return Ok(());
        }
        let source = read(path, &mut self.remaining)?;
        let name = path
            .strip_prefix(self.root)
            .unwrap_or(path)
            .display()
            .to_string();
        let mut pending = String::new();
        let mut from = 0;
        for (i, text) in source.lines().enumerate() {
            let text = text.trim();
            if text.is_empty() || text.starts_with('#') && !text.starts_with("# %include ") {
                continue;
            }
            if pending.is_empty() {
                from = i + 1;
            } else {
                pending.push(' ');
            }
            if let Some(prefix) = text.strip_suffix('\\') {
                pending.push_str(prefix.trim_end());
                continue;
            }
            pending.push_str(text);
            let line = Line {
                path: name.clone(),
                number: from,
                text: std::mem::take(&mut pending),
            };
            if let Some(include) = include_path(&line.text, format) {
                let base = path.parent().unwrap_or(self.root);
                let mut candidate = base.join(&include);
                if candidate.extension().is_none() {
                    candidate.set_extension(match format {
                        Format::Magic => "tech",
                        Format::KLayout => "rb",
                    });
                }
                match candidate.canonicalize() {
                    Ok(target) if target.starts_with(self.root) => {
                        self.read(&target, format, depth + 1)?
                    }
                    _ => self.diagnostics.push(line.diagnostic(
                        "import.include",
                        format!(
                            "could not resolve include {include:?} inside the source directory"
                        ),
                    )),
                }
            } else {
                self.lines.push(line);
            }
        }
        if !pending.is_empty() {
            self.diagnostics.push(
                Line {
                    path: name,
                    number: from,
                    text: pending,
                }
                .diagnostic("import.continuation", "unterminated line continuation"),
            );
        }
        Ok(())
    }
}

fn include_path(line: &str, format: &Format) -> Option<String> {
    let value = match format {
        Format::Magic => line.strip_prefix("include ")?.trim(),
        Format::KLayout => {
            if let Some(value) = line.strip_prefix("# %include ") {
                return Some(value.trim().into());
            }
            let value = line
                .strip_prefix("require_relative ")
                .or_else(|| line.strip_prefix("load "))?
                .trim();
            if !(value.starts_with('"') || value.starts_with('\'')) {
                return None;
            }
            value
        }
    };
    let candidate = value.trim_matches(['"', '\'']);
    (!candidate.is_empty() && !candidate.chars().any(|c| c.is_whitespace() || c == '#'))
        .then(|| candidate.into())
}

fn read(path: &Path, remaining: &mut u64) -> Result<String> {
    let file = File::open(path)
        .map_err(|e| Error::new("import.io", format!("{}: {e}", path.display())))?;
    let mut data = String::new();
    file.take(remaining.saturating_add(1))
        .read_to_string(&mut data)
        .map_err(|e| Error::new("import.io", e.to_string()))?;
    if data.len() as u64 > *remaining {
        return Err(Error::limit("limit.input_bytes", data.len(), *remaining));
    }
    *remaining -= data.len() as u64;
    Ok(data)
}

fn regex(pattern: &str) -> Result<Regex> {
    Regex::new(pattern).map_err(|e| Error::new("import.pattern", e.to_string()))
}

fn klayout_table(path: &Path, remaining: &mut u64) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    let Some(parent) = path.parent() else {
        return Ok(result);
    };
    let candidates = [
        parent.join("sg13g2_tech_default.json"),
        parent.join("rule_decks/sg13g2_tech_default.json"),
    ];
    if let Some(table) = candidates.into_iter().find(|p| p.is_file()) {
        let data = read(&table, remaining)?;
        let root: serde_json::Value = serde_json::from_str(&data)
            .map_err(|e| Error::new("import.numeric_table", e.to_string()))?;
        if let Some(rules) = root.get("drc_rules").and_then(serde_json::Value::as_object) {
            for (key, value) in rules {
                if value.is_number() {
                    result.insert(key.clone(), value.to_string());
                }
            }
        }
    }
    Ok(result)
}

fn klayout(lines: &[Line], deck: &mut Deck, table: BTreeMap<String, String>) -> Result<()> {
    let literal = regex(
        r#"^([A-Za-z_]\w*)\s*=\s*(?:input|polygons|get_polygons)\(\s*['"]?(\d+)\s*[,/]\s*(\d+)['"]?\s*\)\s*(?:#.*)?$"#,
    )?;
    let gf_literal = regex(r"^extract_single_layer_from_design\.call\(:(\w+),\s*(\d+),\s*(\d+)\)")?;
    let aliases = regex(r#"^([A-Za-z_]\w*)\s*=\s*['"](\d+)/(\d+)['"]\s*$"#)?;
    let named_layer =
        regex(r"^([A-Za-z_]\w*)\s*=\s*(?:input|polygons|get_polygons)\(\s*([A-Za-z_]\w*)\s*\)")?;
    let named_value =
        regex(r#"^([A-Za-z_]\w*)\s*=\s*drc_rules\[['"]([A-Za-z_]\w*)['"]\](?:\.to_f)?"#)?;
    let number =
        regex(r"^([A-Za-z_]\w*)\s*=\s*(-?(?:\d+(?:\.\d*)?|\.\d+)(?:\.(?:um|nm))?)\s*(?:#.*)?$")?;
    let derive = regex(
        r"^([A-Za-z_]\w*)\s*=\s*([A-Za-z_]\w*)\.(or|join|and|not|xor|interacting|sized)\(([^()]*)\)(?:\.merged?)?\s*(?:#.*)?$",
    )?;
    let predicate = regex(
        r"^(?:([A-Za-z_]\w*)\s*=\s*)?([A-Za-z_]\w*)\.(?:(holes)\.)?(width|space|isolated|notch|separation|enclosing|enclosed|with_area|ongrid)\(([^()]*)\)(?:\.(?:polygons|merged?))?(.*)$",
    )?;
    let reference = regex(r#"^([A-Za-z_]\w*)\.output\(\s*['"]([^'"]+)['"]"#)?;
    let output = regex(r#"^\.output\(\s*['"]([^'"]+)['"]"#)?;
    let mut values = BTreeMap::new();
    let mut named = BTreeMap::new();
    let mut rules = BTreeMap::new();
    for line in lines {
        let text = &line.text;
        if let Some(c) = literal.captures(text)
            && let Some(layer) = gds(&c[2], &c[3])
        {
            deck.layers.insert(c[1].into(), layer);
            continue;
        }
        if let Some(c) = gf_literal.captures(text)
            && let Some(layer) = gds(&c[2], &c[3])
        {
            deck.layers.insert(c[1].into(), layer);
            continue;
        }
        if let Some(c) = aliases.captures(text)
            && let Some(layer) = gds(&c[2], &c[3])
        {
            named.insert(c[1].to_owned(), layer);
            continue;
        }
        if let Some(c) = named_layer.captures(text)
            && let Some(layer) = named.get(&c[2]).cloned()
        {
            deck.layers.insert(c[1].into(), layer);
            continue;
        }
        if let Some(c) = named_value.captures(text)
            && let Some(value) = table.get(&c[2]).cloned()
        {
            if &c[2] == "grid"
                && let Some(grid) = scaled(&value, 1000)
            {
                deck.grid_nm = grid;
            }
            values.insert(c[1].to_owned(), value);
            continue;
        }
        if let Some(c) = number.captures(text) {
            values.insert(c[1].to_owned(), c[2].to_owned());
            continue;
        }
        if let Some(c) = derive.captures(text) {
            let a = c[2].to_owned();
            let b = c[4].trim();
            if deck.layers.contains_key(&a) {
                let layer = if &c[3] == "sized" {
                    let mut args = b.split(',').map(str::trim);
                    args.next()
                        .and_then(|arg| physical(&values, arg, 1000))
                        .and_then(|x| {
                            let y = args
                                .next()
                                .map_or(Some(x), |arg| physical(&values, arg, 1000))?;
                            args.next().is_none().then_some(Layer::Size {
                                layer: a.clone(),
                                dx_nm: x,
                                dy_nm: y,
                            })
                        })
                } else if deck.layers.contains_key(b) {
                    let b = b.to_owned();
                    Some(match &c[3] {
                        "or" | "join" => Layer::Or { a, b },
                        "and" => Layer::And { a, b },
                        "not" => Layer::Not { a, b },
                        "xor" => Layer::Xor { a, b },
                        _ => Layer::Interacting { a, b },
                    })
                } else {
                    None
                };
                if let Some(layer) = layer {
                    deck.layers.insert(c[1].into(), layer);
                    continue;
                }
            }
        }
        if let Some(c) = predicate.captures(text) {
            let args: Vec<_> = c[5].split(',').map(str::trim).collect();
            let check = klayout_check(&c[2], &c[4], c.get(3).is_some(), &args, deck, &values);
            if let Some(check) = check {
                let tail = c[6].trim();
                if let Some(out) = output.captures(tail) {
                    add_rule(deck, line, &out[1], check);
                    continue;
                }
                if tail.is_empty()
                    && let Some(binding) = c.get(1)
                {
                    if let Some((_, previous)) =
                        rules.insert(binding.as_str().to_owned(), (check, line))
                    {
                        deck.import_diagnostics.push(previous.diagnostic(
                            "import.klayout.unreported",
                            "check was overwritten before output",
                        ));
                    }
                    continue;
                }
            }
        }
        if let Some(c) = reference.captures(text)
            && let Some((check, _)) = rules.remove(&c[1])
        {
            add_rule(deck, line, &c[2], check);
            continue;
        }
        if ["source(", "report(", "threads(", "verbose(", "log("]
            .iter()
            .any(|prefix| text.starts_with(prefix))
            || text == "deep"
        {
            continue;
        }
        deck.import_diagnostics
            .push(line.diagnostic("import.klayout.unsupported", text));
    }
    for (_, line) in rules.into_values() {
        deck.import_diagnostics.push(line.diagnostic(
            "import.klayout.unreported",
            "translated predicate has no supported output",
        ));
    }
    Ok(())
}

fn klayout_check(
    layer: &str,
    op: &str,
    holes: bool,
    args: &[&str],
    deck: &mut Deck,
    values: &BTreeMap<String, String>,
) -> Option<Check> {
    if !deck.layers.contains_key(layer) {
        return None;
    }
    let layer = layer.to_owned();
    let other = || {
        args.first()
            .filter(|name| deck.layers.contains_key(**name))
            .map(|&name| name.to_owned())
    };
    let is_pair = ["separation", "enclosing", "enclosed"].contains(&op);
    let at = usize::from(is_pair);
    if op == "with_area" {
        let (lo, hi) = match args {
            [lo, hi] => (*lo, *hi),
            [range] => range.split_once("..")?,
            _ => return None,
        };
        if lo != "nil" && physical(values, lo, 1_000_000)? != 0 {
            return None;
        }
        let min_nm2 = physical(values, hi, 1_000_000)?;
        return Some(if holes {
            Check::MinHoleArea { layer, min_nm2 }
        } else {
            Check::MinArea { layer, min_nm2 }
        });
    }
    let value = physical(
        values,
        args.get(at)?,
        if op == "with_area" { 1_000_000 } else { 1000 },
    )?;
    let metric = match args.get(at + 1) {
        None | Some(&"euclidian") | Some(&"euclidean") => Metric::Euclidean,
        Some(&"projection") => Metric::Projection,
        Some(&"manhattan") => Metric::Manhattan,
        _ => return None,
    };
    if args.len() > at + 2 || value <= 0 {
        return None;
    }
    Some(match op {
        "width" if metric == Metric::Euclidean => Check::MinWidth {
            layer,
            min_nm: value,
        },
        "space" | "isolated" => Check::MinSpacing {
            layer,
            min_nm: value,
            metric,
            include_notch: op == "space",
        },
        "notch" if metric == Metric::Euclidean => Check::Notch {
            layer,
            min_nm: value,
        },
        "separation" => Check::TwoLayerSpacing {
            a: layer,
            b: other()?,
            min_nm: value,
            metric,
            allow_interaction: false,
        },
        "enclosing" if metric == Metric::Euclidean => Check::Enclosure {
            outer: layer,
            inner: other()?,
            min_nm: value,
            opposite_nm: None,
        },
        "enclosed" if metric == Metric::Euclidean => Check::Enclosure {
            outer: other()?,
            inner: layer,
            min_nm: value,
            opposite_nm: None,
        },
        "ongrid" if args.len() == 1 => {
            deck.grid_nm = value;
            Check::OffGrid {
                layer,
                exclude_circles: false,
            }
        }
        _ => return None,
    })
}

fn magic(lines: &[Line], deck: &mut Deck) -> Result<()> {
    let id = regex(r"\(([A-Za-z][A-Za-z0-9_./-]*\.\d+[A-Za-z0-9]*)\)")?;
    let mut calma = BTreeMap::new();
    let mut aliases = Vec::new();
    let mut layer = None;
    for line in lines {
        let fields: Vec<_> = line.text.split_whitespace().collect();
        match fields.as_slice() {
            ["calma", name, l, d] => {
                if let Some(mask) = gds(l, d) {
                    calma.insert(*name, mask);
                }
            }
            ["calma", l, d] => {
                if let Some((name, _)) = layer
                    && let Some(mask) = gds(l, d)
                {
                    calma.insert(name, mask);
                }
            }
            ["layer", name, cif] if !cif.contains(',') => {
                layer = Some((*name, *cif));
                aliases.push((*name, *cif));
            }
            ["layer", ..] => layer = None,
            _ => {}
        }
    }
    for (name, cif) in aliases {
        if let Some(gds) = calma.get(cif).or_else(|| calma.get(name)).cloned() {
            deck.layers.insert(name.into(), gds.clone());
            deck.layers.insert(cif.into(), gds);
        }
    }
    for (name, layer) in calma {
        deck.layers.entry(name.into()).or_insert(layer);
    }
    let mut in_drc = false;
    let mut active_section = "";
    for line in lines {
        let fields: Vec<_> = line.text.split_whitespace().collect();
        if matches!(
            fields.as_slice(),
            ["drc"] | ["extract"] | ["cifinput"] | ["cifoutput"]
        ) {
            active_section = fields[0];
            in_drc = active_section == "drc";
            continue;
        }
        if fields == ["end"] {
            in_drc = false;
            active_section = "";
            continue;
        }
        if !in_drc
            && active_section != "extract"
            && !matches!(active_section, "cifinput" | "cifoutput")
        {
            continue;
        }
        let known = |name: &&str| deck.layers.contains_key(*name);
        let check = if in_drc {
            match fields.as_slice() {
                ["width", a, w, ..] if known(a) => scaled(w, 1).map(|min_nm| Check::MinWidth {
                    layer: (*a).into(),
                    min_nm,
                }),
                ["area", a, n, ..] if known(a) => scaled(n, 1).map(|min_nm2| Check::MinArea {
                    layer: (*a).into(),
                    min_nm2,
                }),
                ["spacing", a, b, d, touch, ..]
                    if known(a)
                        && known(b)
                        && matches!(*touch, "touching_ok" | "touching_illegal") =>
                {
                    scaled(d, 1).map(|min_nm| {
                        if a == b {
                            Check::MinSpacing {
                                layer: (*a).into(),
                                min_nm,
                                metric: Metric::Euclidean,
                                include_notch: true,
                            }
                        } else {
                            Check::TwoLayerSpacing {
                                a: (*a).into(),
                                b: (*b).into(),
                                min_nm,
                                metric: Metric::Euclidean,
                                allow_interaction: *touch == "touching_ok",
                            }
                        }
                    })
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(check) = check {
            let name = id
                .captures(&line.text)
                .map(|c| c[1].to_owned())
                .unwrap_or_else(|| format!("magic.{}.{}", fields[0], line.number));
            add_rule(deck, line, &name, check);
        } else if !matches!(
            fields.first().copied(),
            Some("style" | "variants" | "scalefactor" | "cifstyle" | "calma" | "layer")
        ) {
            deck.import_diagnostics
                .push(line.diagnostic("import.magic.unsupported", &line.text));
        }
    }
    Ok(())
}

fn add_rule(deck: &mut Deck, line: &Line, name: &str, check: Check) {
    if !check.validate() || deck.rules.iter().any(|rule| rule.id == name) {
        deck.import_diagnostics.push(line.diagnostic(
            "import.rule",
            format!("invalid or duplicate output {name:?}"),
        ));
    } else {
        deck.rules.push(Rule {
            id: name.into(),
            suite: Suite::Main,
            check,
        });
    }
}

fn gds(layer: &str, datatype: &str) -> Option<Layer> {
    Some(Layer::Gds {
        gds_layer: layer.parse().ok()?,
        gds_datatype: datatype.parse().ok()?,
    })
}

fn physical(values: &BTreeMap<String, String>, token: &str, scale: i64) -> Option<i64> {
    let token = token.trim_end_matches(".um2").trim_end_matches(".um");
    let (token, scale) = token.strip_suffix(".nm").map_or((token, scale), |n| (n, 1));
    let value = values.get(token).map_or(token, String::as_str);
    if value != token && (value.ends_with(".nm") || value.ends_with(".um")) {
        return physical(&BTreeMap::new(), value, scale);
    }
    scaled(value, scale)
}

fn scaled(text: &str, factor: i64) -> Option<i64> {
    let (negative, text) = text.strip_prefix('-').map_or((false, text), |n| (true, n));
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<i128>().ok()?
    };
    let frac = frac.trim_end_matches('0');
    let fraction = if frac.is_empty() {
        0
    } else {
        frac.parse::<i128>().ok()?
    };
    let den = 10i128.checked_pow(frac.len().try_into().ok()?)?;
    let n = whole
        .checked_mul(den)?
        .checked_add(fraction)?
        .checked_mul(i128::from(factor))?;
    if n % den != 0 {
        return None;
    }
    i64::try_from(if negative { -n / den } else { n / den }).ok()
}
