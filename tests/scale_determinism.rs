#![deny(unsafe_code)]

mod support;

use std::fmt::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use rustdrc_rules::Pdk;
use rustlayout_core::{LayoutOverlay, OverlayLimits};
use serde_json::Value;
use sha2::{Digest, Sha256};
use support::{Gds, rect};

const PDK: Pdk = Pdk::IhpSg13g2;

fn hierarchical(path: &Path) {
    let m1 = (8, 0);
    let mut gds = Gds::new();
    gds.cell("LEAF", &[rect(m1, 0, 0, 500, 300)]);
    gds.end_cell();
    gds.cell("BLOCK", &[]);
    gds.reference("LEAF", 0, 0);
    gds.reference("LEAF", 620, 0);
    gds.end_cell();
    gds.cell(
        "TOP",
        &[
            rect(m1, 1200, 100, 1700, 400),
            rect(m1, 9300, -2000, 9800, -1700),
        ],
    );
    gds.reference("BLOCK", 0, 100);
    gds.reference_oriented("BLOCK", 4000, 1600, true, 90);
    gds.reference("BLOCK", 7801, -1300);
    gds.reference("BLOCK", 19_000, 10_000);
    gds.reference("BLOCK", 21_000, 20_000);
    gds.end_cell();
    gds.write(path);
}

#[test]
fn hierarchical_equals_flat_and_outputs_are_bit_identical() {
    let dir = support::workspace_temp();
    let gds = dir.path().join("hierarchy.gds");
    hierarchical(&gds);
    let mut reference = None;
    for (threads, flat) in [(1, false), (2, false), (4, false), (8, false), (1, true)] {
        let rdb = dir.path().join(format!("{threads}-{flat}.lyrdb"));
        let overlay = dir.path().join(format!("{threads}-{flat}.json"));
        let mut command = support::native_command(&gds, PDK, "main");
        command
            .args([
                "--tile-dbu",
                "1000",
                "--threads",
                &threads.to_string(),
                "--out-rdb",
            ])
            .arg(&rdb)
            .arg("--out-overlay")
            .arg(&overlay);
        if flat {
            command.arg("--flat");
        }
        let output = command.output().unwrap();
        let data = output.stdout.clone();
        let (code, report) = support::report(output);
        assert_eq!(code, 1, "{report}");
        assert!(report["rule_counts"]["M1.b"].as_u64().unwrap() >= 5);
        assert!(
            report["rule_counts"]["metal1_drw_Offgrid"]
                .as_u64()
                .unwrap()
                > 0
        );
        let overlay = std::fs::read(overlay).unwrap();
        let parsed = LayoutOverlay::from_json(&overlay, &OverlayLimits::default()).unwrap();
        assert_eq!(
            parsed.markers.len() as u64,
            report["total_violations"].as_u64().unwrap()
        );
        let artifacts = [data, std::fs::read(rdb).unwrap(), overlay];
        let sums = artifacts.each_ref().map(|bytes| {
            let mut sum = String::with_capacity(64);
            for byte in Sha256::digest(bytes) {
                write!(&mut sum, "{byte:02x}").unwrap();
            }
            sum
        });
        println!(
            "{threads}T flat={flat}: JSON {} RDB {} overlay {}",
            sums[0], sums[1], sums[2]
        );
        if let Some(expected) = &reference {
            assert_eq!(expected, &artifacts, "{threads}T flat={flat}");
        } else {
            reference = Some(artifacts);
        }
    }
}

#[test]
fn resource_exhaustion_is_coded_and_never_clean() {
    let dir = support::workspace_temp();
    let gds = dir.path().join("limits.gds");
    hierarchical(&gds);
    for (flag, value, code) in [
        ("--max-input-bytes", "16", "limit.input_bytes"),
        ("--max-shapes", "3", "limit.shapes"),
        ("--max-violations", "0", "limit.violations"),
        ("--max-tiles", "1", "limit.tiles"),
        ("--max-memory-bytes", "128", "limit.memory"),
    ] {
        let (exit, report, _) =
            support::native(&gds, PDK, "main", &[flag, value, "--tile-dbu", "1000"]);
        assert_eq!(exit, 2, "{report}");
        assert_eq!(report["status"], "unverified");
        assert_eq!(report["diagnostic"]["code"], code, "{flag}: {report}");
        assert!(report["total_violations"].is_null());
    }
}

#[test]
fn million_shape_hierarchy_and_real_ihp_sram() {
    let dir = support::workspace_temp();
    let gds = dir.path().join("million.gds");
    let mut stream = Gds::new();
    let artwork: Vec<_> = (0..10)
        .map(|i| rect((8, 0), i * 800, 0, i * 800 + 400, 300))
        .collect();
    stream.cell("MASTER", &artwork);
    stream.end_cell();
    stream.cell("TOP", &[]);
    stream.array("MASTER", [400, 250], [-20_000, -20_000], [20_000, 20_000]);
    stream.end_cell();
    stream.write(&gds);
    let (code, report, wall, rss) = measured(&gds, &["--max-shapes", "1000000"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["expanded_shapes"], 1_000_000);
    println!(
        "1M main: wall={:.6} s, peak_rss_bytes={rss}",
        wall.as_secs_f64()
    );
    assert!(wall < Duration::from_secs(15), "{wall:?}");
    assert!(rss < (1 << 30), "{rss}");

    let real =
        support::pdk_root(PDK).join("libs.ref/sg13g2_sram/gds/RM_IHPSG13_2P_64x22_c2_bm_bist.gds");
    let (code, report, wall, rss) = measured(&real, &["--top", "RM_IHPSG13_2P_64x22_c2_bm_bist"]);
    assert!(code <= 1, "{report}");
    assert!(report["expanded_shapes"].as_u64().unwrap() > 100_000);
    println!(
        "IHP SRAM main: shapes={}, violations={}, wall={:.6} s, peak_rss_bytes={rss}",
        report["expanded_shapes"],
        report["total_violations"],
        wall.as_secs_f64()
    );
    assert!(rss < (1 << 30), "{rss}");
}

fn measured(gds: &Path, more: &[&str]) -> (u8, Value, Duration, u64) {
    let mac = cfg!(target_os = "macos");
    let mut command = Command::new("/usr/bin/time");
    command
        .arg(if mac { "-l" } else { "-v" })
        .arg(env!("CARGO_BIN_EXE_rustdrc"))
        .args(["check", "--gds"])
        .arg(gds)
        .args([
            "--pdk",
            PDK.name(),
            "--suite",
            "main",
            "--json",
            "--threads",
            "4",
            "--timing",
        ])
        .args(more);
    let start = Instant::now();
    let output = command.output().unwrap();
    let elapsed = start.elapsed();
    let stats = String::from_utf8_lossy(&output.stderr);
    let rss = if mac {
        stats
            .lines()
            .find(|line| line.contains("maximum resident set size"))
            .and_then(|line| line.split_whitespace().next())
    } else {
        stats.lines().find_map(|line| {
            line.split_once("Maximum resident set size (kbytes):")
                .map(|(_, n)| n.trim())
        })
    }
    .unwrap_or_else(|| panic!("missing peak RSS: {stats}"))
    .parse::<u64>()
    .unwrap();
    let (code, report) = support::report(output);
    (code, report, elapsed, if mac { rss } else { rss * 1024 })
}

#[test]
fn full_chip_profiling_preserves_findings_and_caps() {
    let dir = support::workspace_temp();
    let gds = dir.path().join("profile.gds");
    hierarchical(&gds);
    let (_, original, _) = support::native(&gds, PDK, "main", &[]);
    assert!(original.get("timing").is_none());
    let (_, profiled, _) = support::native(&gds, PDK, "main", &["--full-chip", "--timing"]);
    assert_eq!(original["violations"], profiled["violations"]);
    let t = &profiled["timing"];
    assert_eq!(t["hierarchy"]["total_instances"], 15);
    for stage in [
        "parse_ms",
        "master_build_ms",
        "main_eval_ms",
        "report_write_ms",
    ] {
        assert!(t["stages"][stage].is_number(), "{stage}: {t}");
    }
    assert!(t["stages"]["antenna_ms"].is_null());
    assert_eq!(t["slowest_rules"].as_array().unwrap().len(), 15);
    let (exit, limited, _) = support::native(
        &gds,
        PDK,
        "main",
        &["--timing", "--full-chip", "--max-shapes", "3"],
    );
    assert_eq!(exit, 2);
    assert_eq!(limited["diagnostic"]["code"], "limit.shapes");
    assert!(limited["timing"]["stages"]["master_build_ms"].is_number());
    assert!(limited["timing"]["stages"]["main_eval_ms"].is_null());
    let (a, density, _) = support::native(&gds, PDK, "density", &["--device", "cpu"]);
    let (b, flat, _) = support::native(&gds, PDK, "density", &["--device", "cpu", "--flat"]);
    assert_eq!(a, b);
    assert_ne!(a, 2);
    assert_eq!(density, flat);
}

#[test]
fn multi_suite_profiles_hierarchy_and_preserves_requested_scope() {
    let dir = support::workspace_temp();
    let gds = dir.path().join("multi.gds");
    hierarchical(&gds);
    let density = dir.path().join("density.json");
    let extra = format!("density={}", density.display());
    let (exit, combined, _) =
        support::native(&gds, PDK, "all", &["--timing", "--suite-out", &extra]);
    assert_ne!(exit, 2, "{combined}");
    assert_eq!(combined["rules_evaluated"], 148);
    let timing = &combined["timing"];
    assert!(timing["stages"]["shared_feol_ms"].is_number());
    let steps = timing["antenna_steps"].as_array().unwrap();
    assert_eq!(steps.len(), 17);
    assert_eq!(steps[3]["name"], "cont");
    for step in steps {
        for field in ["shapes", "load_ms", "connect_ms", "eval_ms"] {
            assert!(step[field].is_number());
        }
    }
    assert!(timing["hierarchy"]["tile_count"].as_u64().unwrap() > 0);
    for stage in ["main_eval_ms", "density_ms", "antenna_ms", "latchup_ms"] {
        assert!(timing["stages"][stage].is_number(), "{stage}");
    }
    let (_, flat, _) = support::native(&gds, PDK, "all", &["--flat"]);
    assert_eq!(combined["violations"], flat["violations"]);
    let (_, alone, _) = support::native(&gds, PDK, "density", &[]);
    let split: Value = serde_json::from_slice(&std::fs::read(&density).unwrap()).unwrap();
    assert_eq!(split["rules_evaluated"], 15);
    assert_eq!(split["violations"], alone["violations"]);
    let (_, main, _) = support::native(&gds, PDK, "main", &[]);
    let (_, primary, _) = support::native(&gds, PDK, "main", &["--suite-out", &extra]);
    assert_eq!(primary["rules_evaluated"], 103);
    assert_eq!(primary["violations"], main["violations"]);
}

#[test]
fn clipped_components_and_streaming_stack_equal_full_geometry() {
    use rustdrc_geom::ResourceLimits;
    use rustdrc_hier::{Layout, local_checks};
    use rustdrc_rules::{Check, Rule, Suite};
    use support::Artwork::Polygon;
    let dir = support::workspace_temp();
    let path = dir.path().join("seams.gds");
    let mut deck = PDK.builtin().unwrap();
    deck.rules.push(Rule {
        id: "hole".into(),
        suite: Suite::Main,
        check: Check::MinHoleArea {
            layer: "m3".into(),
            min_nm2: 9_000_000,
        },
    });
    let l = ResourceLimits::default();
    let mut stream = Gds::new();
    stream.cell("CUT", &[rect((19, 0), -100, -100, 100, 100)]);
    stream.end_cell();
    stream.cell(
        "TOP",
        &[
            rect((8, 0), 0, 0, 60000, 12000),
            rect((8, 0), 0, 12300, 60000, 24300),
            rect((8, 0), 0, 24400, 60000, 24480),
            rect((8, 0), 9800, 26000, 10200, 26050),
            rect((8, 0), 19990, 28000, 20100, 28400),
            rect((8, 0), 20100, 28400, 20300, 29000),
            Polygon(
                (10, 0),
                vec![[10000, 3000], [15000, 8000], [10000, 13000], [5000, 8000]],
            ),
            rect((10, 0), 15080, 5000, 26000, 12000),
            rect((29, 0), 9900, 7920, 10100, 8080),
            rect((30, 0), 8500, 7500, 11500, 8100),
            rect((30, 0), 8500, 9900, 11500, 10500),
            rect((30, 0), 8500, 8100, 9000, 9900),
            rect((30, 0), 11000, 8100, 11500, 9900),
            rect((31, 0), 0, 30000, 60000, 37000),
            rect((31, 0), 0, 37500, 60000, 42000),
            rect((31, 0), 59500, 37000, 60000, 37500),
            rect((1, 0), 7000, 31000, 51000, 32000),
            rect((14, 0), 7000, 31000, 51000, 32000),
            rect((1, 0), 9800, 33000, 10200, 33700),
            rect((6, 0), 9900, 33100, 10100, 33300),
            rect((5, 0), 9900, 4000, 10100, 32100),
            rect((6, 0), 9920, 5000, 10080, 5160),
            rect((1, 0), 20001, 44000, 24001, 44500),
            rect((134, 0), 0, 47000, 61000, 54000),
            rect((134, 0), 100, 55000, 61000, 63000),
        ],
    );
    stream.array("CUT", [4, 3], [30000, 8000], [-10000, -2000]);
    stream.end_cell();
    stream.write(&path);
    let layout = Layout::open(&path, &deck, Suite::All, None, l).unwrap();
    let flat = layout.flatten(l).unwrap();
    let antenna = rustdrc_antenna::check_antenna(&deck, &flat, layout.units, l).unwrap();
    assert!(!antenna.is_empty());
    for side in [10000, 7001, 13777] {
        for suite in [Suite::Main, Suite::Latchup] {
            let expected = local_checks(&layout, &deck, suite, true, side, l).unwrap();
            assert!(!expected.is_empty());
            if suite == Suite::Main {
                for id in ["M1.d", "M1.f", "TM2.bR", "hole", "NW.b.same_net"] {
                    assert!(
                        expected.iter().any(|r| deck.rules[r.rule].id == id),
                        "missing control {id}"
                    );
                }
            }
            assert_eq!(
                local_checks(&layout, &deck, suite, false, side, l).unwrap(),
                expected,
                "{suite:?} {side}"
            );
        }
        assert_eq!(
            rustdrc_antenna::check_layout(&deck, &layout, side, l).unwrap(),
            antenna
        );
    }
}

#[test]
fn feol_batch_matches_flat_derivation_and_reuses_the_shared_prefix() {
    use rustdrc_geom::{Region, ResourceLimits};
    use rustdrc_hier::{Layers, Layout, latchup_with_seeds};
    use rustdrc_rules::Suite;
    let dir = support::workspace_temp();
    let path = dir.path().join("batch.gds");
    let mut gds = Gds::new();
    gds.cell(
        "TOP",
        &[
            rect((1, 0), 100, 100, 12100, 900),
            rect((1, 0), 100, 2500, 12100, 3300),
            rect((5, 0), 4000, 0, 4200, 5000),
            rect((14, 0), 0, 0, 12200, 1250),
            rect((31, 0), 6000, 0, 13000, 5000),
            rect((6, 0), 2000, 300, 2160, 460),
            rect((6, 0), 8100, 2750, 8260, 2910),
        ],
    );
    gds.end_cell();
    gds.write(&path);
    let deck = PDK.builtin().unwrap();
    let l = ResourceLimits::default();
    let layout = Layout::open(&path, &deck, Suite::All, None, l).unwrap();
    let masks = layout.flatten(l).unwrap();
    let mut flat = Layers::new(&deck, &masks, layout.units, l);
    let names = [
        "gate",
        "field_poly",
        "diode",
        "active_p",
        "active_n",
        "nwell",
        "ntap_source",
        "ptap_source",
        "gate",
    ];
    let canon = |r: &Region| {
        let mut v = r.to_shapes();
        v.sort();
        v
    };
    for side in [1377, 4000, 100000] {
        let got = layout.process_layers_batch(&deck, &names, side, l).unwrap();
        assert_eq!(got.len(), 8);
        for name in names {
            assert_eq!(
                canon(&got[name]),
                canon(&flat.get(name).unwrap()),
                "{side} {name}"
            );
        }
        let prefix = rustdrc_antenna::seed_layers(&deck);
        let (findings, seeds) = latchup_with_seeds(&layout, &deck, side, l, &prefix).unwrap();
        assert_eq!(seeds.len(), 3);
        assert_eq!(
            findings,
            rustdrc_hier::local_checks(&layout, &deck, Suite::Latchup, true, side, l).unwrap()
        );
        assert_eq!(
            rustdrc_antenna::check_layout_with_seeds(&deck, &layout, side, l, seeds).unwrap(),
            rustdrc_antenna::check_antenna(&deck, &masks, layout.units, l).unwrap()
        );
    }
    assert!(
        layout
            .process_layers_batch(&deck, &["absent"], 100, l)
            .is_err()
    );
}

#[test]
fn hierarchical_grid_matches_flat_for_d4_residues_and_odd_pitches() {
    use rustdrc_hier::{Layout, ResourceLimits, local_checks};
    use rustdrc_rules::{Check, Suite};
    let dir = support::workspace_temp();
    let path = dir.path().join("grid.gds");
    let mut gds = Gds::new();
    gds.cell("CLEAN", &[rect((8, 0), 0, 0, 100, 200)]);
    gds.end_cell();
    gds.cell("DIRTY", &[rect((8, 0), 1, 0, 101, 200)]);
    gds.end_cell();
    gds.cell("ARRAY", &[]);
    gds.array("CLEAN", [4, 3], [0, 0], [-501, 603]);
    gds.array("CLEAN", [4, 3], [5000, 0], [500, 600]);
    gds.reference("DIRTY", 7999, 0);
    gds.end_cell();
    gds.cell("TOP", &[]);
    gds.reference_oriented("ARRAY", 0, 0, true, 90);
    gds.reference_oriented("ARRAY", 9001, -7002, false, 270);
    gds.reference_oriented("CLEAN", 17001, 2000, true, 180);
    gds.end_cell();
    gds.write(&path);
    let mut deck = PDK.builtin().unwrap();
    deck.rules
        .retain(|r| matches!(r.check, Check::OffGrid { .. }));
    let limits = ResourceLimits::default();
    let layout = Layout::open(&path, &deck, Suite::Main, None, limits).unwrap();
    let check = |flat| local_checks(&layout, &deck, Suite::Main, flat, 1000, limits).unwrap();
    let flat = check(true);
    assert!(!flat.is_empty());
    assert_eq!(check(false), flat);
}

#[test]
fn restored_contact_ring_and_shared_vias_match_flat_under_a_tight_budget() {
    let dir = support::workspace_temp();
    let path = dir.path().join("restored.gds");
    let mut shapes = vec![
        rect((6, 0), 0, 0, 40000, 160),
        rect((6, 0), 0, 39840, 40000, 40000),
        rect((6, 0), 0, 160, 160, 39840),
        rect((6, 0), 39840, 160, 40000, 39840),
        // The large restored ring has no poly contact. A second cut touches
        // poly exactly on the seam. The two small vias share a metal mask.
        rect((6, 0), 9920, 5000, 10080, 5160),
        rect((5, 0), 10080, 5000, 10400, 5160),
        rect((19, 0), 19900, 8200, 20100, 8400),
        rect((29, 0), 29900, 8200, 30100, 8400),
        rect((10, 0), 19900, 8200, 30100, 8400),
    ];
    // Force numerous irrelevant candidates into the hole of the ring.
    for i in 1..40 {
        for j in 1..40 {
            if j != 5 {
                shapes.push(rect(
                    (5, 0),
                    i * 1000 - 100,
                    j * 1000 - 100,
                    i * 1000 + 100,
                    j * 1000 + 100,
                ));
            }
        }
    }
    let mut gds = Gds::new();
    gds.cell("TOP", &shapes);
    gds.end_cell();
    gds.write(&path);
    for profile in ["standard", "maximal"] {
        let (exit, flat, _) =
            support::native(&path, PDK, "main", &["--deck-profile", profile, "--flat"]);
        assert_eq!(exit, 1, "{flat}");
        assert_eq!(flat["rule_counts"]["Cnt.d"], 1);
        for threads in ["1", "4", "12"] {
            let (exit, tiled, _) = support::native(
                &path,
                PDK,
                "main",
                &[
                    "--deck-profile",
                    profile,
                    "--threads",
                    threads,
                    "--tile-dbu",
                    "10000",
                    "--max-memory-bytes",
                    "8388608",
                    "--timing",
                ],
            );
            assert_eq!(exit, 1, "{tiled}");
            assert!(tiled["timing"]["stages"]["main_cut_index_ms"].is_number());
            assert_eq!(
                tiled["violations"], flat["violations"],
                "{profile} {threads}T"
            );
        }
    }
}
