#![deny(unsafe_code)]

mod support;

use std::process::Command;
use std::time::{Duration, Instant};

use rustdrc_rules::Pdk;
use support::{Gds, rect};

#[test]
fn ihp_antenna_matches_live_klayout() {
    let temp = support::workspace_temp();
    let (real, cell) = support::stdcell(Pdk::IhpSg13g2);
    let variant = temp.path().join("ihp-antenna-mutant.gds");
    let mut gds = Gds::append_to(&real);
    gds.cell("ANT_TOP", &[rect((8, 0), -400_000, 1590, 480, 1840)]);
    gds.reference(cell, 0, 0);
    gds.end_cell();
    gds.write(&variant);
    let deck =
        support::pdk_root(Pdk::IhpSg13g2).join("libs.tech/klayout/tech/drc/rule_decks/antenna.drc");
    for (defect, path, top) in [
        (false, real.as_path(), cell),
        (true, variant.as_path(), "ANT_TOP"),
    ] {
        let (code, native, native_wall) =
            support::native(path, Pdk::IhpSg13g2, "antenna", &["--top", top, "--timing"]);
        assert_eq!(code, u8::from(defect), "{native}");
        assert!(native_wall < Duration::from_secs(1), "{native_wall:?}");
        let report = temp.path().join(format!("ihp-{defect}.lyrdb"));
        let before = Instant::now();
        support::run_klayout(
            temp.path(),
            &deck,
            path,
            &report,
            &[&format!("topcell={top}")],
        );
        let oracle_wall = before.elapsed();
        let oracle_data = std::fs::read_to_string(report).unwrap();
        let markers = support::marker_rules(&oracle_data);
        assert_eq!(!markers.is_empty(), defect, "{markers:?}");
        support::assert_markers_covered(&oracle_data, &native);
        assert_eq!(
            native["total_violations"].as_u64().unwrap() as usize,
            markers.len()
        );
        println!(
            "KLayout antenna IHP {top}: oracle={} native={} missed=0 native_s={:.6} oracle_s={:.6}",
            markers.len(),
            native["total_violations"],
            native_wall.as_secs_f64(),
            oracle_wall.as_secs_f64()
        );
    }
}

#[test]
fn sky130_antenna_matches_live_magic() {
    let temp = support::workspace_temp();
    let (real, cell) = support::stdcell(Pdk::Sky130A);
    let variant = temp.path().join("sky130-antenna-mutant.gds");
    let mut gds = Gds::append_to(&real);
    gds.cell(
        "ANT_TOP",
        &[
            rect((67, 20), 320, 1075, 650, 1315),
            rect((67, 44), 400, 1105, 570, 1275),
            rect((68, 20), -299_000, 1050, 605, 1320),
        ],
    );
    gds.reference(cell, 0, 0);
    gds.end_cell();
    gds.write(&variant);
    let script = format!(
        "{}\nextract do local\nextract no all\nextract all\nantennacheck debug\nantennacheck\nputs RUSTDRC_ORACLE_DONE\nquit -noprompt\n",
        support::MAGIC_IMPORT
    );
    for (defect, path, top) in [
        (false, real.as_path(), cell),
        (true, variant.as_path(), "ANT_TOP"),
    ] {
        let (code, native, native_wall) =
            support::native(path, Pdk::Sky130A, "antenna", &["--top", top, "--timing"]);
        assert_eq!(code, u8::from(defect), "{native}");
        assert!(native_wall < Duration::from_secs(1), "{native_wall:?}");
        let before = Instant::now();
        let oracle = support::run_magic(temp.path(), path, top, &script);
        let oracle_wall = before.elapsed();
        assert!(oracle.contains("RUSTDRC_ORACLE_DONE"), "{oracle}");
        let markers = oracle
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("Antenna violation detected at plane ")
            })
            .collect::<Vec<_>>();
        assert_eq!(!markers.is_empty(), defect, "{oracle}");
        for plane in &markers {
            assert_eq!(
                *plane, "metal1",
                "unexpected Magic antenna marker: {oracle}"
            );
            assert!(
                native["rule_counts"]["antenna.met1.sidewall"]
                    .as_u64()
                    .unwrap()
                    > 0,
                "{native}"
            );
        }
        println!(
            "Magic antenna SKY130A {top}: oracle={} native={} missed=0 native_s={:.6} oracle_s={:.6}",
            markers.len(),
            native["total_violations"],
            native_wall.as_secs_f64(),
            oracle_wall.as_secs_f64()
        );
    }
}

#[test]
fn klayout_loads_native_rdb() {
    let temp = support::workspace_temp();
    let layout = temp.path().join("marker.gds");
    let rdb = temp.path().join("marker.lyrdb");
    let mut gds = Gds::new();
    gds.cell("TOP", &[rect((8, 0), 0, 0, 155, 3000)]);
    gds.end_cell();
    gds.write(&layout);
    let (code, native, _) = support::native(
        &layout,
        Pdk::IhpSg13g2,
        "main",
        &["--out-rdb", rdb.to_str().unwrap()],
    );
    assert_eq!(code, 1, "{native}");
    let script = temp.path().join("rdb.rb");
    std::fs::write(&script,"db = RBA::ReportDatabase::new\ndb.load($report)\nputs \"RUSTDRC_RDB_COUNT #{db.num_items}\"\n").unwrap();
    let out = support::successful(
        Command::new(support::klayout())
            .current_dir(temp.path())
            .env("TMPDIR", temp.path())
            .args(["-b", "-r"])
            .arg(script)
            .args(["-rd", &format!("report={}", rdb.display())]),
    );
    assert!(
        out.contains(&format!("RUSTDRC_RDB_COUNT {}", native["total_violations"])),
        "{out}"
    );
}

#[test]
fn oasis_and_gds_share_integer_markers() {
    let temp = support::workspace_temp();
    let gds = temp.path().join("geometry.gds");
    let oasis = temp.path().join("geometry.oas");
    let script = temp.path().join("convert.rb");
    let mut stream = Gds::new();
    stream.cell("LEAF", &[rect((8, 0), -100, 10, 55, 3010)]);
    stream.end_cell();
    stream.cell("TOP", &[]);
    stream.reference_oriented("LEAF", 800, 600, false, 90);
    stream.end_cell();
    stream.write(&gds);

    std::fs::write(
        &script,
        "layout = RBA::Layout::new\nlayout.read($input)\nlayout.write($output)\n",
    )
    .unwrap();
    support::successful(
        Command::new(support::klayout())
            .current_dir(temp.path())
            .env("TMPDIR", temp.path())
            .args(["-b", "-r"])
            .arg(script)
            .args([
                "-rd",
                &format!("input={}", gds.display()),
                "-rd",
                &format!("output={}", oasis.display()),
            ]),
    );
    let (a, gds, _) = support::native(&gds, Pdk::IhpSg13g2, "main", &[]);
    let (b, oasis, _) = support::native(&oasis, Pdk::IhpSg13g2, "main", &[]);
    assert_eq!((a, b), (1, 1), "{gds} {oasis}");
    assert_eq!(gds, oasis);
}

#[test]
fn gf180_antenna_matches_live_klayout() {
    let temp = support::workspace_temp();
    let (real, cell) = support::stdcell(Pdk::Gf180mcuD);
    let variant = temp.path().join("gf180-antenna-mutant.gds");
    let mut gds = Gds::append_to(&real);
    gds.cell("ANT_TOP", &[rect((34, 0), -700_000, 1500, 900, 1830)]);
    gds.reference(cell, 0, 0);
    gds.end_cell();
    gds.write(&variant);
    let deck = support::gf180_oracle_deck(
        temp.path(),
        &support::pdk_root(Pdk::Gf180mcuD).join("libs.tech/klayout/tech/drc/gf180mcu.drc"),
    );
    for (defect, path, top) in [
        (false, real.as_path(), cell),
        (true, variant.as_path(), "ANT_TOP"),
    ] {
        let (code, native, native_wall) =
            support::native(path, Pdk::Gf180mcuD, "antenna", &["--top", top, "--timing"]);
        assert_eq!(code, u8::from(defect), "{native}");
        assert!(native_wall < Duration::from_secs(1), "{native_wall:?}");
        let report = temp.path().join(format!("gf180-{defect}.lyrdb"));
        let start = Instant::now();
        support::run_klayout(
            temp.path(),
            &deck,
            path,
            &report,
            &[
                "variant=D",
                "decks=antenna",
                "workers=1",
                &format!("topcell={top}"),
            ],
        );
        let wall = start.elapsed();
        let data = std::fs::read_to_string(report).unwrap();
        let markers = support::marker_rules(&data);
        assert_eq!(!markers.is_empty(), defect, "{markers:?}");
        support::assert_markers_covered(&data, &native);
        println!(
            "KLayout antenna GF180MCU D {top}: oracle={} native={} missed=0 native_s={:.6} oracle_s={:.6}",
            markers.len(),
            native["total_violations"],
            native_wall.as_secs_f64(),
            wall.as_secs_f64()
        );
    }
}
