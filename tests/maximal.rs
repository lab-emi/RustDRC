#![deny(unsafe_code)]
mod support;
use rustdrc_rules::{Check, Layer, Pdk};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use support::{Artwork, Gds, native, rect, workspace_temp};

const IHP: Pdk = Pdk::IhpSg13g2;
const MAXIMAL: &[&str] = &["--deck-profile", "maximal"];

fn oracle(dir: &Path, file: &Path, suite: &str) -> BTreeMap<String, usize> {
    let drc = support::pdk_root(IHP).join("libs.tech/klayout/tech/drc");
    let deck = match suite {
        "main" => drc.join("ihp-sg13g2.drc"),
        _ => drc.join(format!("rule_decks/{suite}.drc")),
    };
    let report = dir.join(format!("{suite}.lyrdb"));
    let log = dir.join(format!("{suite}.log"));
    support::run_klayout(
        dir,
        &deck,
        file,
        &report,
        &[
            "run_mode=flat",
            "tables=main",
            "topcell=TOP",
            &format!("log={}", log.display()),
        ],
    );
    let mut counts = BTreeMap::new();
    for id in support::marker_rules(&std::fs::read_to_string(report).unwrap()) {
        *counts.entry(id).or_default() += 1;
    }
    counts
}

fn write(path: &Path, shapes: &[Artwork]) {
    let mut g = Gds::new();
    g.cell("TOP", shapes);
    g.end_cell();
    g.write(path);
}

#[test]
fn all_382_artwork_ids_match_official_counts_and_prune_clean_masters() {
    let dir = workspace_temp();
    let mut deck = IHP.maximal().unwrap();
    let mut masks = BTreeSet::new();
    let mut forbidden = BTreeSet::new();
    deck.rules.retain(|rule| {
        let name = match &rule.check {
            Check::Angle { layer, .. } | Check::OffGrid { layer, .. } => layer,
            Check::Forbidden { layer } if rule.id.starts_with("forbidden.") => {
                forbidden.insert(layer.clone());
                layer
            }
            _ => return false,
        };
        masks.insert(name.clone());
        true
    });
    assert_eq!(deck.rules.len(), 382);
    let path = dir.path().join("artwork.json");
    std::fs::write(&path, serde_json::to_vec(&deck).unwrap()).unwrap();
    let mut defects = vec![];
    let mut controls = vec![];
    for (i, name) in masks.iter().enumerate() {
        let Layer::Gds {
            gds_layer,
            gds_datatype,
        } = deck.layers[name]
        else {
            panic!("non-raw mask")
        };
        let mask = (gds_layer, gds_datatype);
        let x = 10_000 * i as i32;
        // All three vertices are off grid and acute. Two slopes violate
        // both edge policies. Isolate masks to avoid derived interactions.
        defects.push(Artwork::Polygon(
            mask,
            vec![[x + 1, 0], [x + 1001, 0], [x + 101, 500]],
        ));
        if !forbidden.contains(name) {
            controls.push(rect(mask, x, 0, x + 1000, 1000));
        }
    }
    let file = dir.path().join("matrix.gds");
    write(&file, &defects);
    let flags = ["--deck", path.to_str().unwrap()];
    let (code, report, _) = native(&file, IHP, "main", &flags);
    assert_eq!(code, 1, "{report}");
    let expected = oracle(dir.path(), &file, "main");
    for rule in &deck.rules {
        let count = expected[&rule.id];
        assert!(count > 0);
        assert_eq!(report["rule_counts"][&rule.id], count, "{}", rule.id);
    }
    assert_eq!(report["total_violations"], 1107);
    write(&file, &controls);
    let (code, report, _) = native(&file, IHP, "main", &flags);
    assert_eq!(code, 0, "{report}");

    let mut g = Gds::new();
    for (name, shapes) in [("UNIT", &defects), ("CLEAN", &controls)] {
        g.cell(name, shapes);
        g.end_cell();
    }
    g.cell("TOP", &[]);
    g.array("UNIT", [1, 2], [0, 0], [2_000_000, 20_000]);
    g.reference_oriented("UNIT", -5000, 0, true, 90);
    g.reference("CLEAN", 0, -20000);
    g.end_cell();
    g.write(&file);
    let (code, hier, _) = native(&file, IHP, "main", &flags);
    assert_eq!(code, 1, "{hier}");
    assert_eq!(hier["total_violations"], 3 * 1107);
    let (code, flat, _) = native(&file, IHP, "main", &[flags[0], flags[1], "--flat"]);
    assert_eq!(code, 1, "{flat}");
    assert_eq!(flat["violations"], hier["violations"]);
}

#[test]
fn implant_holes_cut_sizes_pin_filler_slit_density_and_antenna() {
    let dir = workspace_temp();
    let file = dir.path().join("process.gds");
    let mut shapes = vec![
        rect((19, 0), 0, 0, 200, 200),
        rect((8, 22), 4000, 0, 10000, 500),
        rect((8, 24), 15000, 0, 36000, 2000),
        rect((8, 2), 38000, 0, 39000, 1000),
        rect((36, 0), 40000, 0, 41000, 1000),
        rect((6, 0), 70000, 0, 70160, 160),
        rect((6, 0), 70300, 0, 70460, 200),
        rect((1, 0), 80000, 0, 82000, 2000),
        rect((14, 0), 80000, 0, 82000, 2000),
        rect((99, 31), 80000, 0, 82000, 2000),
    ];
    for (l, x) in [((14, 0), 50000), ((1, 0), 60000)] {
        shapes.extend([
            rect(l, x, 0, x + 2000, 900),
            rect(l, x, 900, x + 900, 1100),
            rect(l, x + 1100, 900, x + 2000, 1100),
            rect(l, x, 1100, x + 2000, 2000),
        ]);
    }
    write(&file, &shapes);
    let (code, main, _) = native(
        &file,
        IHP,
        "main",
        &["--deck-profile", "maximal", "--tile-dbu", "10000"],
    );
    assert_eq!(code, 1, "{main}");
    let (_, flat, _) = native(&file, IHP, "main", &["--deck-profile", "maximal", "--flat"]);
    assert_eq!(main["violations"], flat["violations"]);
    for id in [
        "Act.e", "pSD.l", "CntB.b2", "Slt.a.M1", "Slt.b.M1", "Slt.f.M1", "MIM.f", "M1Fil.a1",
    ] {
        assert_eq!(main["rule_counts"][id], 1, "{id}");
    }
    for (suite, required) in [
        (
            "main",
            &["CntB.a1", "V1.a", "M1Fil.a2", "MIM.c", "Pin.e"][..],
        ),
        ("antenna", &["Ant.i"][..]),
        (
            "density",
            &[
                "AFil.g", "GFil.g", "M1.j", "M2.j", "M3.j", "M4.j", "M5.j", "TM1.c", "TM2.c",
            ][..],
        ),
    ] {
        let (code, native, _) = native(&file, IHP, suite, MAXIMAL);
        assert_eq!(code, 1, "{native}");
        let official = oracle(dir.path(), &file, suite);
        for id in required {
            // The official deck can issue separate X and Y markers for
            // one malformed cut. The native dimension marker owns the cut.
            assert!(
                official[*id] > 0 && native["rule_counts"][*id].as_u64().unwrap_or(0) > 0,
                "{id}"
            );
        }
    }
}

#[test]
fn standard_is_still_the_default_and_maximal_requires_ihp() {
    let dir = workspace_temp();
    let file = dir.path().join("empty.gds");
    write(&file, &[rect((3, 0), 0, 0, 1000, 1000)]);
    let (_, default, _) = native(&file, IHP, "main", &[]);
    let (_, standard, _) = native(&file, IHP, "main", &["--deck-profile", "standard"]);
    assert_eq!(default["rules_evaluated"], 103);
    assert_eq!(default["violations"], standard["violations"]);
    assert_eq!(IHP.builtin().unwrap().rules.len(), 148);
    let (code, maximal, _) = native(&file, IHP, "main", MAXIMAL);
    assert_eq!(code, 1, "{maximal}");
    assert_eq!(maximal["rule_counts"]["forbidden.biwind"], 1);
    assert!(Pdk::Sky130A.maximal().is_err());
}
