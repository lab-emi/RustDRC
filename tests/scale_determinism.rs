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
