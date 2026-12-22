#![allow(dead_code)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use rustdrc_rules::Pdk;
use rustlayout_core::encode_ibm_real8;
use serde_json::Value;

pub type Mask = (u16, u16);

pub fn workspace_temp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(".rustdrc-test-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .unwrap()
}

pub fn native(path: &Path, pdk: Pdk, suite: &str, extra: &[&str]) -> (u8, Value, Duration) {
    let time = Instant::now();
    let output = native_command(path, pdk, suite)
        .args(extra)
        .output()
        .unwrap();
    let elapsed = time.elapsed();
    let (code, report) = report(output);
    (code, report, elapsed)
}

pub fn native_command(path: &Path, pdk: Pdk, suite: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustdrc"));
    command.args(["check", "--gds"]).arg(path).args([
        "--pdk",
        pdk.name(),
        "--suite",
        suite,
        "--json",
    ]);
    command
}

pub fn report(output: Output) -> (u8, Value) {
    let code = output
        .status
        .code()
        .unwrap_or_else(|| panic!("rustdrc was killed: {:?}", output.status));
    let report = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid result {e}: {} / {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (u8::try_from(code).unwrap(), report)
}

/// The installed PDK: the root named by its environment variable, or the pinned copy in `~/pdks`.
pub fn pdk_root(pdk: Pdk) -> PathBuf {
    let (var, path) = match pdk {
        Pdk::IhpSg13g2 => (
            "RUSTDRC_IHP_PDK",
            "ihp-open-pdk/0fb193056ce47b8dcc2d6634037123ff14fc49e5e65948bd024a630380e08842/root/ihp-sg13g2",
        ),
        Pdk::Sky130A => (
            "RUSTDRC_SKY_PDK",
            "sky130/3f30905e77ada11356a5098441448049bb2084ef83d9dcb23642006b5acd1ec2/root/ciel/sky130/versions/e7a6777d157a9d94c7ac757457b9e4309e9e9000/sky130A",
        ),
        Pdk::Gf180mcuD => (
            "RUSTDRC_GF_PDK",
            "gf180mcu/ed7228f6a47790ce8d9f717d59513a0ae86a2c4e5d35bf605875e4b799dc0c09/root/share/pdk/gf180mcuD",
        ),
    };
    let root = std::env::var_os(var).map_or_else(|| home("pdks").join(path), PathBuf::from);
    assert!(
        root.is_dir(),
        "no {} PDK at {}; set {var}",
        pdk.name(),
        root.display()
    );
    root
}

fn home(folder: &str) -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME locates the PDKs and tools of this host");
    PathBuf::from(home).join(folder)
}

/// The program named by the environment variable, or the one in `~/bin`, or the one on `PATH`.
fn tool(var: &str, name: &str) -> PathBuf {
    std::env::var_os(var).map_or_else(
        || {
            let local = home("bin").join(name);
            if local.is_file() { local } else { name.into() }
        },
        PathBuf::from,
    )
}

pub fn stdcell(pdk: Pdk) -> (PathBuf, &'static str) {
    let (file, cell) = match pdk {
        Pdk::IhpSg13g2 => ("sg13g2_stdcell/gds/sg13g2_stdcell.gds", "sg13g2_inv_1"),
        Pdk::Sky130A => (
            "sky130_fd_sc_hd/gds/sky130_fd_sc_hd.gds",
            "sky130_fd_sc_hd__inv_1",
        ),
        Pdk::Gf180mcuD => (
            "gf180mcu_fd_sc_mcu7t5v0/gds/gf180mcu_fd_sc_mcu7t5v0.gds",
            "gf180mcu_fd_sc_mcu7t5v0__inv_1",
        ),
    };
    (pdk_root(pdk).join("libs.ref").join(file), cell)
}

pub fn klayout() -> PathBuf {
    tool("RUSTDRC_KLAYOUT", "klayout")
}
pub fn magic() -> PathBuf {
    tool("RUSTDRC_MAGIC", "magic")
}

pub fn successful(command: &mut Command) -> String {
    let output = command
        .output()
        .unwrap_or_else(|e| panic!("{command:?}: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{command:?}\n{}\n{stderr}",
        stdout
            .lines()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
    );
    format!("{stdout}\n{stderr}")
}

pub fn run_klayout(
    dir: &Path,
    deck: &Path,
    input: &Path,
    report: &Path,
    options: &[&str],
) -> String {
    let deck = deck.canonicalize().unwrap();
    let mut command = Command::new(klayout());
    command
        .current_dir(dir)
        .env("TMPDIR", dir)
        .args(["-b", "-r"])
        .arg(deck)
        .args([
            "-rd",
            &format!("input={}", input.display()),
            "-rd",
            &format!("report={}", report.display()),
            "-rd",
            "threads=1",
        ]);
    for option in options {
        command.args(["-rd", option]);
    }
    successful(&mut command)
}

pub fn run_magic(dir: &Path, layout: &Path, cell: &str, script: &str) -> String {
    let script_path = dir.join("oracle.tcl");
    std::fs::write(&script_path, script).unwrap();
    let tech = pdk_root(Pdk::Sky130A).join("libs.tech/magic/sky130A.tech");
    successful(
        Command::new(magic())
            .current_dir(dir)
            .env("TMPDIR", dir)
            .env("RUSTDRC_TEST_LAYOUT", layout)
            .env("RUSTDRC_TEST_TOP", cell)
            .args(["-dnull", "-noconsole", "-T"])
            .arg(&tech)
            .args(["-rcfile"])
            .arg(&script_path),
    )
}

pub const MAGIC_IMPORT: &str = r#"
crashbackups stop
gds read $::env(RUSTDRC_TEST_LAYOUT)
if {[lsearch -exact [cellname list allcells] $::env(RUSTDRC_TEST_TOP)] < 0} {
    puts stderr "RUSTDRC_ORACLE_TOP_MISSING"
    exit 2
}
load $::env(RUSTDRC_TEST_TOP)
select top cell
expand
"#;

pub fn marker_rules(xml: &str) -> Vec<String> {
    let Some((_, items)) = xml.split_once("<items>") else {
        return Vec::new();
    };
    items
        .split("<item>")
        .skip(1)
        .map(|item| {
            let (_, rest) = item.split_once("<category>").expect("marker category");
            let (rule, _) = rest
                .split_once("</category>")
                .expect("marker category terminator");
            rule.trim_matches('\'')
                .replace("&apos;", "'")
                .replace("&amp;", "&")
        })
        .collect()
}

#[derive(Clone, Debug)]
pub enum Artwork {
    Rect(Mask, [i32; 4]),
    Polygon(Mask, Vec<[i32; 2]>),
}

pub fn rect(layer: Mask, x0: i32, y0: i32, x1: i32, y1: i32) -> Artwork {
    Artwork::Rect(layer, [x0, y0, x1, y1])
}

pub struct Gds(Vec<u8>);

impl Gds {
    pub fn new() -> Self {
        let mut gds = Self(Vec::new());
        gds.record(0, 2, &600u16.to_be_bytes());
        gds.record(1, 2, &[0; 24]);
        gds.string(2, "RUSTDRC_TEST");
        let units: Vec<_> = [encode_ibm_real8(0.001), encode_ibm_real8(1.0e-9)]
            .into_iter()
            .flatten()
            .collect();
        gds.record(3, 5, &units);
        gds
    }

    pub fn append_to(path: &Path) -> Self {
        let mut data = Vec::new();
        std::fs::File::open(path)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        let mut index = 0;
        while index + 4 <= data.len() {
            if data[index + 2] == 4 {
                data.truncate(index);
                return Self(data);
            }
            let size = u16::from_be_bytes([data[index], data[index + 1]]) as usize;
            assert!(size >= 4);
            index += size;
        }
        panic!("no ENDLIB in {}", path.display());
    }

    pub fn cell(&mut self, name: &str, artwork: &[Artwork]) {
        self.record(5, 2, &[0; 24]);
        self.string(6, name);
        for shape in artwork {
            match shape {
                Artwork::Rect(layer, [a, b, c, d]) => {
                    self.polygon(*layer, &[[*a, *b], [*c, *b], [*c, *d], [*a, *d]])
                }
                Artwork::Polygon(layer, points) => self.polygon(*layer, points),
            }
        }
    }

    pub fn end_cell(&mut self) {
        self.record(7, 0, &[]);
    }

    pub fn reference(&mut self, cell: &str, x: i32, y: i32) {
        self.reference_oriented(cell, x, y, false, 0);
    }

    pub fn reference_oriented(&mut self, cell: &str, x: i32, y: i32, reflect: bool, degrees: u16) {
        self.record(10, 0, &[]);
        self.string(18, cell);
        if reflect {
            self.record(26, 1, &0x8000u16.to_be_bytes());
        }
        if degrees != 0 {
            self.record(28, 5, &encode_ibm_real8(f64::from(degrees)));
        }
        self.xy(&[[x, y]]);
        self.record(17, 0, &[]);
    }

    pub fn array(&mut self, cell: &str, count: [u16; 2], origin: [i32; 2], pitch: [i32; 2]) {
        self.record(11, 0, &[]);
        self.string(18, cell);
        let dims: Vec<_> = count.into_iter().flat_map(u16::to_be_bytes).collect();
        self.record(19, 2, &dims);
        self.xy(&[
            origin,
            [origin[0] + pitch[0] * i32::from(count[0]), origin[1]],
            [origin[0], origin[1] + pitch[1] * i32::from(count[1])],
        ]);
        self.record(17, 0, &[]);
    }

    pub fn write(mut self, path: &Path) {
        self.record(4, 0, &[]);
        std::fs::write(path, self.0).unwrap();
    }

    fn polygon(&mut self, (layer, datatype): Mask, points: &[[i32; 2]]) {
        self.record(8, 0, &[]);
        self.record(13, 2, &layer.to_be_bytes());
        self.record(14, 2, &datatype.to_be_bytes());
        let mut closed = points.to_vec();
        closed.push(points[0]);
        self.xy(&closed);
        self.record(17, 0, &[]);
    }

    fn xy(&mut self, points: &[[i32; 2]]) {
        let payload: Vec<_> = points
            .iter()
            .flatten()
            .flat_map(|x| x.to_be_bytes())
            .collect();
        self.record(16, 3, &payload);
    }

    fn string(&mut self, kind: u8, value: &str) {
        let mut bytes = value.as_bytes().to_vec();
        if !bytes.len().is_multiple_of(2) {
            bytes.push(0);
        }
        self.record(kind, 6, &bytes);
    }

    fn record(&mut self, kind: u8, data_type: u8, bytes: &[u8]) {
        self.0
            .extend(u16::try_from(bytes.len() + 4).unwrap().to_be_bytes());
        self.0.extend([kind, data_type]);
        self.0.extend_from_slice(bytes);
    }
}

/// KLayout on macOS embeds Ruby 2.6. Convert the upstream deck's Ruby 3
/// endless method spelling to the equivalent block spelling in a temp copy.
pub fn gf180_oracle_deck(dir: &Path, deck: &Path) -> PathBuf {
    let source = deck.canonicalize().unwrap();
    let destination = dir.join("gf180-oracle");
    let endless = regex::Regex::new(r"(?m)^(\s*)def ([a-zA-Z_][\w.?]*) = ([^\r\n]+)$").unwrap();
    for child in ["", "rule_decks"] {
        let source_folder = source.parent().unwrap().join(child);
        let destination_folder = destination.join(child);
        std::fs::create_dir_all(&destination_folder).unwrap();
        for entry in std::fs::read_dir(source_folder).unwrap() {
            let path = entry.unwrap().path();
            if !matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("rb" | "drc")
            ) {
                continue;
            }
            let data = std::fs::read_to_string(&path).unwrap();
            let compatible = endless.replace_all(&data, "${1}def ${2}\n${1}  ${3}\n${1}end");
            std::fs::write(
                destination_folder.join(path.file_name().unwrap()),
                compatible.as_bytes(),
            )
            .unwrap();
        }
    }
    destination.join(source.file_name().unwrap())
}

/// Check rule ID and spatial overlap in integer DBU. Oracle fixtures use 1 nm DBU.
pub fn assert_markers_covered(xml: &str, native: &Value) {
    let points = regex::Regex::new(r"(-?\d+(?:\.\d+)?),(-?\d+(?:\.\d+)?)").unwrap();
    let dbu = |n: &str| {
        let (negative, magnitude) = n.strip_prefix('-').map_or((false, n), |n| (true, n));
        let (whole, frac) = magnitude.split_once('.').unwrap_or((magnitude, ""));
        let frac = frac.trim_end_matches('0');
        assert!(frac.len() <= 3, "oracle coordinate {n} is not integer DBU");
        let integral = whole.parse::<i64>().unwrap() * 1000;
        let fraction = frac.parse::<i64>().unwrap_or_default()
            * 10_i64.pow(u32::try_from(3 - frac.len()).unwrap());
        if negative {
            -integral - fraction
        } else {
            integral + fraction
        }
    };
    let items = xml.split_once("<items>").map_or("", |(_, items)| items);
    for (item, rule) in items.split("<item>").skip(1).zip(marker_rules(xml)) {
        let mut bbox = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        for value in item
            .split("<value>")
            .skip(1)
            .filter_map(|s| s.split_once("</value>").map(|(v, _)| v))
        {
            if !["box:", "edge:", "edge-pair:", "polygon:", "path:"]
                .iter()
                .any(|prefix| value.starts_with(prefix))
            {
                continue;
            }
            for point in points.captures_iter(value) {
                let (x, y) = (dbu(&point[1]), dbu(&point[2]));
                bbox = [
                    bbox[0].min(x),
                    bbox[1].min(y),
                    bbox[2].max(x),
                    bbox[3].max(y),
                ];
            }
        }
        let found = native["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|marker| {
                if marker["rule_id"] != rule {
                    return false;
                }
                let native_bbox: [i64; 4] =
                    serde_json::from_value(marker["bbox_dbu"].clone()).unwrap();
                bbox[0] <= native_bbox[2]
                    && bbox[2] >= native_bbox[0]
                    && bbox[1] <= native_bbox[3]
                    && bbox[3] >= native_bbox[1]
            });
        assert!(
            found,
            "unmatched oracle marker {rule} at {bbox:?}: {native}"
        );
    }
}
