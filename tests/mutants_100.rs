#![deny(unsafe_code)]

mod support;

use std::path::Path;

use rustdrc_rules::{Deck, Pdk};
use serde_json::{Value, json};
use support::{Artwork, Gds, Mask, rect};

const PDKS: [Pdk; 3] = [Pdk::IhpSg13g2, Pdk::Sky130A, Pdk::Gf180mcuD];

struct Platform {
    pdk: Pdk,
    active: Mask,
    poly: Mask,
    cont: Mask,
    m1: Mask,
    m2: Mask,
    m3: Mask,
    top: Mask,
    via: Mask,
    well: Mask,
    tap: Mask,
    width: [i32; 8],
}

fn platform(pdk: Pdk) -> Platform {
    match pdk {
        Pdk::IhpSg13g2 => Platform {
            pdk,
            active: (1, 0),
            poly: (5, 0),
            cont: (6, 0),
            m1: (8, 0),
            m2: (10, 0),
            m3: (30, 0),
            top: (134, 0),
            via: (19, 0),
            well: (31, 0),
            tap: (14, 0),
            width: [150, 130, 160, 200, 200, 2000, 190, 160],
        },
        Pdk::Sky130A => Platform {
            pdk,
            active: (65, 20),
            poly: (66, 20),
            cont: (66, 44),
            m1: (68, 20),
            m2: (69, 20),
            m3: (70, 20),
            top: (72, 20),
            via: (68, 44),
            well: (64, 20),
            tap: (65, 44),
            width: [150, 150, 140, 140, 300, 1600, 150, 170],
        },
        Pdk::Gf180mcuD => Platform {
            pdk,
            active: (22, 0),
            poly: (30, 0),
            cont: (33, 0),
            m1: (34, 0),
            m2: (36, 0),
            m3: (42, 0),
            top: (81, 0),
            via: (35, 0),
            well: (21, 0),
            tap: (31, 0),
            width: [220, 180, 230, 280, 280, 440, 260, 220],
        },
    }
}

impl Platform {
    fn deck(&self, check: Value, suite: &str) -> Value {
        let mask = |(l, d): Mask| json!({"kind":"gds","gds_layer":l,"gds_datatype":d});
        json!({
            "schema":"rustdrc.deck.v1","name":"mutation test","pdk":self.pdk.name(),"grid_nm":5,
            "layers":{
                "active":mask(self.active),"poly":mask(self.poly),"cont":mask(self.cont),
                "m1":mask(self.m1),"m2":mask(self.m2),"m3":mask(self.m3),"top":mask(self.top),"via":mask(self.via),
                "well":mask(self.well),"tap":mask(self.tap),
                "gate":{"kind":"and","a":"poly","b":"active"},
                "diode":{"kind":"not","a":"active","b":"poly"}
            },
            "rules":[{"id":"planted","suite":suite,"check":check}]
        })
    }

    fn antenna_deck(&self, check: Value) -> Value {
        let mut deck = self.deck(check, "antenna");
        deck["process"] = json!({
            "gate":"gate","diode":"diode","steps":[
                {"layer":"gate","kind":"seed"},
                {"layer":"diode","kind":"seed"},
                {"layer":"poly","kind":"poly","connects_to":["gate"],"thickness_nm":200},
                {"layer":"cont","kind":"contact","connects_to":["poly","diode"]},
                {"layer":"m1","kind":"metal","connects_to":["cont"],"thickness_nm":400},
                {"layer":"via","kind":"via","connects_to":["m1"]},
                {"layer":"m2","kind":"metal","connects_to":["via"],"thickness_nm":400}
            ]
        });
        deck
    }
}

struct Cases<'a> {
    root: &'a Path,
    platform: &'a Platform,
    count: usize,
}

impl Cases<'_> {
    fn run(
        &mut self,
        name: &str,
        mutator: Value,
        suite: &str,
        mutant: &[Artwork],
        control: &[Artwork],
    ) {
        let p = self.platform;
        let gds = self.root.join(format!("{}-{name}.gds", p.pdk.name()));
        let mut file = Gds::new();
        file.cell("MUT", mutant);
        file.end_cell();
        file.cell("CTL", control);
        file.end_cell();
        file.write(&gds);
        let deck = self.root.join(format!("{}-{name}.json", p.pdk.name()));
        let deck_value = if suite == "antenna" {
            p.antenna_deck(mutator)
        } else {
            p.deck(mutator, suite)
        };
        let deck_bytes = serde_json::to_vec(&deck_value).unwrap();
        Deck::from_json(&deck_bytes).unwrap();
        std::fs::write(&deck, deck_bytes).unwrap();
        let args = ["--deck", deck.to_str().unwrap(), "--top"];
        let (code, finding, _) =
            support::native(&gds, p.pdk, suite, &[args[0], args[1], args[2], "MUT"]);
        assert_eq!(code, 1, "{}/{name}: {finding}", p.pdk.name());
        assert_eq!(finding["status"], "violations");
        assert!(finding["rule_counts"]["planted"].as_u64().unwrap() > 0);
        let (code, clean, _) =
            support::native(&gds, p.pdk, suite, &[args[0], args[1], args[2], "CTL"]);
        assert_eq!(code, 0, "{}/{name} control: {clean}", p.pdk.name());
        assert_eq!(clean["total_violations"], 0);
        self.count += 1;
    }
}

#[test]
fn detects_108_planted_mutants_with_clean_controls() {
    let root = support::workspace_temp();
    let mut total = 0;
    for pdk in PDKS {
        let platform = platform(pdk);
        let mut cases = Cases {
            root: root.path(),
            platform: &platform,
            count: 0,
        };
        widths_and_spacing(&mut cases);
        enclosure_and_area(&mut cases);
        notch_grid_latchup_density(&mut cases);
        antenna(&mut cases);
        assert_eq!(cases.count, 36, "{}", pdk.name());
        total += cases.count;
        println!(
            "{} {}/{} mutants and {} clean controls",
            pdk.name(),
            cases.count,
            cases.count,
            cases.count
        );
    }
    assert_eq!(total, 108);
    println!("Planted mutation catch rate {total}/{total}");
}

fn widths_and_spacing(c: &mut Cases<'_>) {
    let p = c.platform;
    let names = ["active", "poly", "m1", "m2", "m3", "top", "via", "cont"];
    for ((name, layer), required) in names
        .into_iter()
        .zip([p.active, p.poly, p.m1, p.m2, p.m3, p.top, p.via, p.cont])
        .zip(p.width)
    {
        c.run(
            &format!("width-{name}"),
            json!({"kind":"min_width","layer":name,"min_nm":required}),
            "main",
            &[rect(layer, 0, 0, required - 1, 3000)],
            &[rect(layer, 0, 0, required, 3000)],
        );
    }
    for metric in ["euclidean", "projection", "manhattan"] {
        let both = |x| [rect(p.m1, 0, 0, 100, 200), rect(p.m1, x, 0, x + 100, 200)];
        c.run(
            metric,
            json!({"kind":"min_spacing","layer":"m1","min_nm":50,"metric":metric}),
            "main",
            &both(149),
            &both(150),
        );
    }
    let distance = |d| {
        [
            rect(p.m1, 0, 0, 100, 150),
            rect(p.m2, 100 + d, 5, 200 + d, 150),
        ]
    };
    c.run(
        "two-layer",
        json!({"kind":"two_layer_spacing","a":"m1","b":"m2","min_nm":50}),
        "main",
        &distance(49),
        &distance(50),
    );
    let net = |bridge| {
        let mut shapes = vec![
            rect(p.m1, 0, 0, 100, 100),
            rect(p.m1, 149, 0, 249, 100),
            rect(p.via, 70, 30, 90, 70),
            rect(p.via, 170, 30, 190, 70),
        ];
        if bridge {
            shapes.push(rect(p.m2, 50, 20, 220, 80));
        }
        shapes
    };
    c.run("same-net",json!({"kind":"same_net_spacing","layer":"m1","min_nm":50,"connections":[["m1","via"],["via","m2"]]}),"main",&net(true),&net(false));
    let prl = |gap, run| {
        [
            rect(p.m1, 0, 0, 300, 1200),
            rect(p.m1, 300 + gap, 0, 430 + gap, run),
        ]
    };
    for (name, clean) in [
        ("wide-space", prl(90, 900)),
        ("wide-short-run", prl(89, 799)),
    ] {
        c.run(name,json!({"kind":"wide_metal_spacing","layer":"m1","width_nm":280,"run_nm":800,"min_nm":90}),"main",&prl(89,900),&clean);
    }
    for (i, y) in [0, 119].into_iter().enumerate() {
        let end = |x, y| {
            [
                rect(p.m1, 0, 0, 300, 100),
                rect(p.m1, x, y, x + 400, y + 300),
            ]
        };
        let clean = if i == 0 { end(370, y) } else { end(369, 121) };
        c.run(
            &format!("eol-{i}"),
            json!({"kind":"eol_spacing","layer":"m1","width_nm":100,"space_nm":70,"within_nm":20}),
            "main",
            &end(369, y),
            &clean,
        );
    }
}

fn enclosure_and_area(c: &mut Cases<'_>) {
    let p = c.platform;
    for (name, layer, outer, outer_name) in
        [("cont", p.cont, p.m1, "m1"), ("via", p.via, p.m2, "m2")]
    {
        let enclosed = |x: i32, y: i32| {
            [
                rect(layer, 0, 0, 100, 100),
                rect(outer, -x, -y, 100 + x, 100 + y),
            ]
        };
        c.run(
            &format!("{name}-enc"),
            json!({"kind":"enclosure","outer":outer_name,"inner":name,"min_nm":20}),
            "main",
            &enclosed(19, 30),
            &enclosed(20, 30),
        );
        c.run(&format!("{name}-opp"),json!({"kind":"enclosure","outer":outer_name,"inner":name,"min_nm":20,"opposite_nm":60}),"main",&enclosed(59,20),&enclosed(20,60));
    }
    for (layer, mask) in [("m1", p.m1), ("poly", p.poly)] {
        c.run(
            &format!("area-{layer}"),
            json!({"kind":"min_area","layer":layer,"min_nm2":10_000}),
            "main",
            &[rect(mask, 0, 0, 99, 100)],
            &[rect(mask, 0, 0, 100, 100)],
        );
    }
    let hole = |n, polygon| {
        if polygon {
            vec![Artwork::Polygon(
                p.m1,
                vec![
                    [0, 0],
                    [400, 0],
                    [400, 400],
                    [0, 400],
                    [0, 100],
                    [100, 100],
                    [100, 200],
                    [100 + n, 200],
                    [100 + n, 100],
                    [100, 100],
                    [0, 100],
                ],
            )]
        } else {
            vec![
                rect(p.m1, 0, 0, 400, 100),
                rect(p.m1, 0, 200, 400, 400),
                rect(p.m1, 0, 100, 100, 200),
                rect(p.m1, 100 + n, 100, 400, 200),
            ]
        }
    };
    for polygon in [false, true] {
        c.run(
            if polygon {
                "hole-keyhole"
            } else {
                "hole-union"
            },
            json!({"kind":"min_hole_area","layer":"m1","min_nm2":10_000}),
            "main",
            &hole(99, polygon),
            &hole(100, polygon),
        );
    }
}

fn notch_grid_latchup_density(c: &mut Cases<'_>) {
    let p = c.platform;
    for transpose in [false, true] {
        let notch = |gap| {
            let r = |a, b, x, y| {
                if transpose {
                    rect(p.m1, b, a, y, x)
                } else {
                    rect(p.m1, a, b, x, y)
                }
            };
            [
                r(0, 0, 500, 100),
                r(0, 100, 200, 400),
                r(200 + gap, 100, 500, 400),
            ]
        };
        c.run(
            if transpose { "notch-y" } else { "notch-x" },
            json!({"kind":"notch","layer":"m1","min_nm":60}),
            "main",
            &notch(59),
            &notch(60),
        );
    }
    c.run(
        "grid",
        json!({"kind":"off_grid","layer":"m1"}),
        "main",
        &[rect(p.m1, 1, 0, 500, 200)],
        &[rect(p.m1, 0, 0, 500, 200)],
    );
    for (name, side, tap_x) in [("LU.a", "inside", None), ("LU.b", "outside", Some(1601))] {
        let active = rect(p.active, 0, 0, 100, 100);
        let well = if side == "inside" {
            rect(p.well, -100, -100, 2000, 400)
        } else {
            rect(p.well, 3000, 0, 4000, 400)
        };
        let mut mutant = vec![active.clone(), well.clone()];
        if let Some(x) = tap_x {
            mutant.push(rect(p.tap, x, 0, x + 100, 100));
        }
        c.run(name,json!({"kind":"latchup","active":"active","well":"well","taps":"tap","side":side,"max_nm":500}),"latchup",&mutant,
            &[active,well,rect(p.tap,500,0,600,100)]);
    }
    for (name, width) in [("under-density", 249), ("over-density", 751)] {
        let windows = |w| {
            [
                rect(p.active, 0, 0, 2000, 1000),
                rect(p.m1, 0, 0, w, 1000),
                rect(p.m1, 1000, 0, 1500, 1000),
            ]
        };
        c.run(name,json!({"kind":"density","layer":"m1","window_nm":[1000,1000],"step_nm":[1000,1000],"min_ppm":250_000,"max_ppm":750_000}),"density",
            &windows(width),&windows(500));
    }
}

fn antenna(c: &mut Cases<'_>) {
    let p = c.platform;
    let base = || {
        vec![
            rect(p.active, 0, 0, 100, 100),
            rect(p.poly, 0, 0, 100, 300),
            rect(p.cont, 0, 120, 100, 220),
        ]
    };
    let route = |length| {
        let mut shapes = base();
        shapes.push(rect(p.m1, 0, 120, length, 220));
        shapes
    };
    c.run(
        "ant-partial",
        json!({"kind":"antenna","layer":"m1","metric":"area","limit":{"num":10}}),
        "antenna",
        &route(1001),
        &route(1000),
    );
    let mut protected = route(400);
    protected.extend([
        rect(p.active, 220, 110, 400, 240),
        rect(p.cont, 240, 120, 340, 220),
    ]);
    c.run("ant-sidewall",json!({"kind":"antenna","layer":"m1","metric":"sidewall","limit":{"num":30},"diode":{"kind":"curve","points":[{"area_nm2":20000,"limit":{"num":60}},{"area_nm2":50000,"limit":{"num":120}}]}}),"antenna",&route(400),&protected);
    let cumulative = |length| {
        let mut shapes = route(600);
        shapes.extend([
            rect(p.via, 400, 120, 500, 220),
            rect(p.m2, 400, 120, 400 + length, 220),
        ]);
        shapes
    };
    c.run("ant-cumulative",json!({"kind":"antenna","layer":"m2","metric":"area","accumulation":"cumulative","limit":{"num":10}}),"antenna",&cumulative(401),&cumulative(400));
    let cuts = |x| {
        let mut shapes = route(400);
        shapes.push(rect(p.via, 200, 120, 200 + x, 220));
        shapes
    };
    c.run(
        "ant-cut",
        json!({"kind":"antenna","layer":"via","metric":"cut","limit":{"num":1}}),
        "antenna",
        &cuts(101),
        &cuts(100),
    );
}

#[test]
fn foundry_main_oracles_catch_representative_mutants() {
    let temp = support::workspace_temp();
    let klayout = support::successful(std::process::Command::new(support::klayout()).arg("-v"));
    let magic = support::successful(std::process::Command::new(support::magic()).arg("--version"));
    assert!(klayout.contains("KLayout 0.30.13"), "{klayout}");
    assert!(magic.contains("8.3.703"), "{magic}");
    for p in PDKS.map(platform) {
        let root = support::pdk_root(p.pdk);
        let (path, id, opts): (&str, &str, &[&str]) = match p.pdk {
            Pdk::IhpSg13g2 => (
                "libs.tech/klayout/tech/drc/ihp-sg13g2.drc",
                "M1.a",
                &[
                    "tables=metal1",
                    "topcell=TOP",
                    "no_feol=true",
                    "no_beol=true",
                    "no_pin=true",
                    "no_forbidden=true",
                    "no_angle=true",
                    "no_offgrid=true",
                ],
            ),
            Pdk::Sky130A => (
                "libs.tech/klayout/drc/sky130A_mr.drc",
                "m1.1",
                &["beol=true", "top_cell=TOP"],
            ),
            Pdk::Gf180mcuD => (
                "libs.tech/klayout/tech/drc/gf180mcu.drc",
                "M1.1",
                &["variant=D", "decks=metal1", "workers=1", "topcell=TOP"],
            ),
        };
        let deck = root.join(path);
        let deck = if p.pdk == Pdk::Gf180mcuD {
            support::gf180_oracle_deck(temp.path(), &deck)
        } else {
            deck
        };
        for defect in [false, true] {
            let name = format!("{}-{defect}", p.pdk.name());
            let gds = temp.path().join(format!("{name}.gds"));
            let rdb = temp.path().join(format!("{name}.lyrdb"));
            let mut file = Gds::new();
            file.cell(
                "TOP",
                &[rect(
                    p.m1,
                    0,
                    0,
                    p.width[2] - if defect { 5 } else { 0 },
                    3000,
                )],
            );
            file.end_cell();
            file.write(&gds);
            support::run_klayout(temp.path(), &deck, &gds, &rdb, opts);
            let oracle_data = std::fs::read_to_string(&rdb).unwrap();
            let oracle = support::marker_rules(&oracle_data);
            assert_eq!(
                oracle.iter().any(|rule| rule == id),
                defect,
                "{name}: {oracle:?}"
            );
            let (code, native, _) = support::native(&gds, p.pdk, "main", &[]);
            assert_eq!(code, u8::from(defect), "{name}: {native}");
            support::assert_markers_covered(&oracle_data, &native);
            if p.pdk == Pdk::Sky130A {
                let script = format!(
                    "{}\ndrc euclidean on\ndrc style drc(full)\ndrc check\ndrc catchup\nputs \"RUSTDRC_ORACLE_COUNT [drc list count total]\"\nquit -noprompt\n",
                    support::MAGIC_IMPORT
                );
                let out = support::run_magic(temp.path(), &gds, "TOP", &script);
                let line = out
                    .lines()
                    .find(|line| line.starts_with("RUSTDRC_ORACLE_COUNT "))
                    .unwrap_or_else(|| panic!("{out}"));
                let n: usize = line.split_whitespace().last().unwrap().parse().unwrap();
                assert_eq!(n > 0, defect, "{out}");
                if n > 0 {
                    assert!(native["rule_counts"].get(id).is_some());
                }
                println!("{name} Magic DRC {n}");
            }
            println!("{name} KLayout DRC {} markers, 0 missing", oracle.len());
        }
    }
}

#[test]
fn deck_import_translates_literal_checks_and_preserves_unsupported_lines() {
    use std::process::Command;

    let dir = support::workspace_temp();
    let layers = dir.path().join("layers.drc");
    let klayout = dir.path().join("main.drc");
    let magic = dir.path().join("sample.tech");
    let out = dir.path().join("imported.json");
    std::fs::write(layers, "m1 = input(8, 0)\nv1 = polygons('19/0')\n").unwrap();
    std::fs::write(
        &klayout,
        r#"
# %include layers.drc
w = 0.16
narrow = m1.width(w.um, euclidian)
narrow.output("M1.a", "width")
m1.space(0.18).output("M1.b", "space")
m1.holes.with_area(0..0.14).output("M1.h", "hole area")
m1.enclosing(v1, 0.01).output("V1.c", "enclosure")
"#,
    )
    .unwrap();
    std::fs::write(
        &magic,
        r#"
cifinput
 layer m1 MET1
 calma MET1 8 0
end
drc
 width m1 160 "Minimum width (metal1.1)"
 spacing m1 m1 180 touching_ok "Minimum spacing (metal1.2)"
 magic_extension m1 100
end
"#,
    )
    .unwrap();

    let translate = |flag, path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_rustdrc"))
            .args(["import-deck", flag])
            .arg(path)
            .arg("--out")
            .arg(&out)
            .output()
            .unwrap()
    };
    let result = translate("--klayout-drc", &klayout);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let deck = Deck::from_json(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(deck.layers.len(), 2);
    assert_eq!(deck.rules.len(), 4);
    assert!(deck.import_diagnostics.is_empty());

    let result = translate("--magic-tech", &magic);
    assert_eq!(result.status.code(), Some(2));
    let deck = Deck::from_json(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(deck.rules.len(), 2);
    assert_eq!(deck.import_diagnostics.len(), 1);
    assert_eq!(deck.import_diagnostics[0].code, "import.magic.unsupported");
}

#[test]
fn a_diode_connected_by_upper_metal_cannot_retroactively_protect_metal_one() {
    let dir = support::workspace_temp();
    let p = platform(Pdk::IhpSg13g2);
    let mut deck = p.antenna_deck(json!({
        "kind":"antenna","layer":"m1","metric":"area","limit":{"num":3},
        "diode":{"kind":"gate_area_multiplier","multiplier":{"num":4}}
    }));
    deck["rules"][0]["id"] = json!("metal-one");
    let mut later = deck["rules"][0].clone();
    later["id"] = json!("metal-two");
    later["check"]["layer"] = json!("m2");
    later["check"]["accumulation"] = json!("cumulative");
    deck["rules"].as_array_mut().unwrap().push(later);
    let deck_path = dir.path().join("process.json");
    std::fs::write(&deck_path, serde_json::to_vec(&deck).unwrap()).unwrap();

    let gds = dir.path().join("process.gds");
    let mut stream = Gds::new();
    stream.cell(
        "TOP",
        &[
            rect(p.active, 0, 0, 100, 100),
            rect(p.poly, 0, 0, 100, 300),
            rect(p.cont, 0, 120, 100, 220),
            rect(p.m1, 0, 120, 400, 220),
            rect(p.via, 200, 120, 300, 220),
            rect(p.active, 600, 100, 1000, 250),
            rect(p.cont, 630, 120, 730, 220),
            rect(p.m1, 600, 120, 1000, 220),
            rect(p.via, 680, 120, 780, 220),
            rect(p.m2, 200, 120, 800, 220),
        ],
    );
    stream.end_cell();
    stream.write(&gds);

    let (code, report, _) = support::native(
        &gds,
        p.pdk,
        "antenna",
        &["--deck", deck_path.to_str().unwrap()],
    );
    assert_eq!(code, 1, "{report}");
    assert_eq!(report["rule_counts"], json!({"metal-one":1}));
}
