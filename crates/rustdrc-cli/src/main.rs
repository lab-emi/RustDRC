#![deny(unsafe_code)]

mod report;

use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Args, Parser, Subcommand, ValueEnum};
use rustdrc_geom::{Error, ResourceLimits, Result};
use rustdrc_hier::{Layout, local_checks};
use rustdrc_rules::{Deck, Pdk, Suite, importer};

use crate::report::{Artifacts, Report};

#[derive(Parser)]
#[command(
    name = "rustdrc",
    version,
    about = "Exact integer-DBU layout rule and process antenna checks"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check GDSII or OASIS layout artwork.
    Check(CheckArgs),
    /// Translate supported literal rules into a declarative deck.
    ImportDeck(ImportArgs),
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum Platform {
    #[value(name = "ihp-sg13g2")]
    IhpSg13g2,
    #[value(name = "sky130A")]
    Sky130A,
    #[value(name = "gf180mcuD")]
    Gf180mcuD,
}

impl From<Platform> for Pdk {
    fn from(p: Platform) -> Self {
        match p {
            Platform::IhpSg13g2 => Self::IhpSg13g2,
            Platform::Sky130A => Self::Sky130A,
            Platform::Gf180mcuD => Self::Gf180mcuD,
        }
    }
}

#[derive(ValueEnum, Clone, Copy)]
enum RuleSuite {
    Main,
    Antenna,
    Density,
    Latchup,
    All,
}

impl From<RuleSuite> for Suite {
    fn from(s: RuleSuite) -> Self {
        match s {
            RuleSuite::Main => Self::Main,
            RuleSuite::Antenna => Self::Antenna,
            RuleSuite::Density => Self::Density,
            RuleSuite::Latchup => Self::Latchup,
            RuleSuite::All => Self::All,
        }
    }
}

#[derive(Args)]
struct CheckArgs {
    #[arg(long)]
    gds: PathBuf,
    #[arg(long, value_enum)]
    pdk: Platform,
    #[arg(long)]
    deck: Option<PathBuf>,
    #[arg(long)]
    top: Option<String>,
    #[arg(long, value_enum, default_value = "main")]
    suite: RuleSuite,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=64))]
    threads: u16,
    #[arg(long)]
    flat: bool,
    #[arg(long, default_value_t = 100_000, value_parser = clap::value_parser!(i64).range(1..))]
    tile_dbu: i64,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    timing: bool,
    #[arg(long)]
    out_rdb: Option<PathBuf>,
    #[arg(long)]
    out_overlay: Option<PathBuf>,
    #[command(flatten)]
    limits: LimitArgs,
}

#[derive(Args)]
struct LimitArgs {
    #[arg(long)]
    max_input_bytes: Option<u64>,
    #[arg(long)]
    max_shapes: Option<usize>,
    #[arg(long)]
    max_violations: Option<usize>,
    #[arg(long)]
    max_tiles: Option<usize>,
    #[arg(long)]
    max_memory_bytes: Option<usize>,
}

impl LimitArgs {
    fn limits(&self) -> ResourceLimits {
        let limits = ResourceLimits::default();
        ResourceLimits {
            max_input_bytes: self.max_input_bytes.unwrap_or(limits.max_input_bytes),
            max_shapes: self.max_shapes.unwrap_or(limits.max_shapes),
            max_violations: self.max_violations.unwrap_or(limits.max_violations),
            max_tiles: self.max_tiles.unwrap_or(limits.max_tiles),
            max_memory_bytes: self.max_memory_bytes.unwrap_or(limits.max_memory_bytes),
        }
    }
}

#[derive(Args)]
#[group(required = false)]
struct ImportArgs {
    #[arg(
        long,
        conflicts_with = "magic_tech",
        required_unless_present = "magic_tech"
    )]
    klayout_drc: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "klayout_drc",
        required_unless_present = "klayout_drc"
    )]
    magic_tech: Option<PathBuf>,
    #[arg(long)]
    out: PathBuf,
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let code = if error.use_stderr() { 2 } else { 0 };
            let _ = error.print();
            return ExitCode::from(code);
        }
    };
    let code = match cli.command {
        Command::Check(args) => run_check(args),
        Command::ImportDeck(args) => match import_deck(args) {
            Ok(code) => code,
            Err(error) => {
                eprintln!("{error}");
                2
            }
        },
    };
    ExitCode::from(code)
}

fn run_check(args: CheckArgs) -> u8 {
    let pdk = args.pdk.into();
    let suite = args.suite.into();
    let start = Instant::now();
    let mut report = match check(&args, pdk, suite) {
        Ok(report) => report,
        Err(error) => Report::unverified(pdk, suite, error),
    };
    if args.timing {
        report.wall_ms = Some(start.elapsed().as_millis());
    }
    let code = report.exit_code();
    if args.json {
        let mut output = BufWriter::new(std::io::stdout().lock());
        if let Err(error) = serde_json::to_writer(&mut output, &report)
            .map_err(std::io::Error::other)
            .and_then(|_| output.write_all(b"\n"))
            .and_then(|_| output.flush())
        {
            eprintln!("report.stdout: {error}");
            return 2;
        }
    } else {
        println!(
            "{} {} {:?} ({} violations)",
            report.pdk.name(),
            report.status,
            report.suite,
            report.violations.len()
        );
        if let Some(error) = &report.diagnostic {
            eprintln!("{}: {}", error.code, error.message);
        }
        for (rule, count) in &report.rule_counts {
            println!("{rule} {count}");
        }
        if let Some(wall) = report.wall_ms {
            println!("wall_ms {wall}");
        }
    }
    code
}

fn check(args: &CheckArgs, pdk: Pdk, suite: Suite) -> Result<Report> {
    let limits = args.limits.limits();
    let deck = if let Some(path) = &args.deck {
        Deck::from_json(&bounded_read(path, limits)?)?
    } else {
        pdk.builtin()?
    };
    if deck.pdk.is_some_and(|deck_pdk| deck_pdk != pdk) {
        return Err(Error::new(
            "deck.pdk",
            "selected PDK and rule deck disagree",
        ));
    }
    if !deck.import_diagnostics.is_empty() {
        return Err(Error::new(
            "deck.import_incomplete",
            format!(
                "{} untranslated source lines remain",
                deck.import_diagnostics.len()
            ),
        ));
    }
    let enabled = deck.rules.iter().filter(|r| suite.selects(r.suite)).count();
    if enabled == 0 {
        return Err(Error::new(
            "deck.empty_suite",
            "selected suite has no rules",
        ));
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(usize::from(args.threads))
        .build()
        .map_err(|e| Error::new("engine.thread_pool", e.to_string()))?;
    let (layout, findings) = pool.install(|| -> Result<_> {
        let layout = Layout::open(&args.gds, &deck, suite, args.top.as_deref(), limits)?;
        let mut findings = local_checks(&layout, &deck, suite, args.flat, args.tile_dbu, limits)?;
        if suite.selects(Suite::Antenna) && deck.rules.iter().any(|r| r.suite == Suite::Antenna) {
            let masks = layout.flatten(limits)?;
            let antenna = rustdrc_antenna::check_antenna(&deck, &masks, layout.units, limits)?;
            limits.violations(findings.len().saturating_add(antenna.len()))?;
            limits.memory_for(findings.len().saturating_add(antenna.len()), 512)?;
            findings.extend(antenna);
        }
        Ok((layout, findings))
    })?;
    let report = Report::verified(pdk, suite, &deck, &layout, findings, enabled);
    Artifacts {
        overlay: args.out_overlay.as_deref(),
        rdb: args.out_rdb.as_deref(),
    }
    .write(&report, &layout, &deck, limits)?;
    Ok(report)
}

fn bounded_read(path: &Path, limits: ResourceLimits) -> Result<Vec<u8>> {
    let max = limits
        .max_input_bytes
        .min((limits.max_memory_bytes / 8) as u64);
    let mut data = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| Error::new("deck.io", e.to_string()))?
        .take(max.saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|e| Error::new("deck.io", e.to_string()))?;
    if data.len() as u64 > max {
        let code = if max == limits.max_input_bytes {
            "limit.input_bytes"
        } else {
            "limit.memory"
        };
        return Err(Error::limit(code, data.len(), max));
    }
    Ok(data)
}

fn import_deck(args: ImportArgs) -> Result<u8> {
    let (path, format) = if let Some(path) = args.klayout_drc {
        (path, importer::Format::KLayout)
    } else if let Some(path) = args.magic_tech {
        (path, importer::Format::Magic)
    } else {
        return Err(Error::new("import.input", "supply one source deck"));
    };
    let deck = importer::import(
        &path,
        format,
        ResourceLimits::default()
            .max_input_bytes
            .min(32 * 1024 * 1024),
    )?;
    report::write_atomic(&args.out, |writer| {
        serde_json::to_writer_pretty(&mut *writer, &deck).map_err(std::io::Error::other)?;
        writer.write_all(b"\n")
    })?;
    for diagnostic in &deck.import_diagnostics {
        eprintln!(
            "{} {}:{} {}",
            diagnostic.code, diagnostic.source, diagnostic.line, diagnostic.message
        );
    }
    eprintln!(
        "Imported {} layers and {} rules",
        deck.layers.len(),
        deck.rules.len()
    );
    Ok(
        if deck.import_diagnostics.is_empty() && !deck.rules.is_empty() {
            0
        } else {
            2
        },
    )
}
