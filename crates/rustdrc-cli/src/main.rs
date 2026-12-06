#![deny(unsafe_code)]

mod report;

use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Args, Parser, Subcommand, ValueEnum};
use rustdrc_geom::{Error, ResourceLimits, Result};
use rustdrc_hier::{Layout, local_checks_with_device};
use rustdrc_rules::{Deck, Pdk, Suite, importer};
use rusteda_compute::device::{DeviceChoice, DeviceDecision, WorkloadProfile, select_device};

use crate::report::{Artifacts, Report};

const AFTER_HELP: &str = "\
Getting Started:
  # Run main geometric DRC rules on a GDSII or OASIS layout:
  rustdrc check --layout chip.gds --pdk ihp-sg13g2 --threads 0

  # Run sliding-window metal density checks on Apple Metal GPU (or auto) with JSON report:
  rustdrc check --layout chip.oas --pdk sky130 --suite density --device auto --format json --verbose

  # Export KLayout .lyrdb and RustLayout overlay markers:
  rustdrc check --gds chip.gds --pdk gf180 --suite all --out-rdb drc.lyrdb --out-overlay drc.overlay.json

  # Import a KLayout .drc or Magic .tech deck into rustdrc.deck.v1 JSON:
  rustdrc import-deck --klayout-drc deck.drc --out deck.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum CliDevice {
    Cpu,
    Gpu,
    Auto,
    Metal,
    Cuda,
}

impl From<CliDevice> for DeviceChoice {
    fn from(value: CliDevice) -> Self {
        match value {
            CliDevice::Cpu => Self::Cpu,
            CliDevice::Gpu => Self::Gpu,
            CliDevice::Auto => Self::Auto,
            CliDevice::Metal => Self::Metal,
            CliDevice::Cuda => Self::Cuda,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    #[default]
    Text,
    Json,
}

#[derive(Parser)]
#[command(
    name = "rustdrc",
    version,
    about = "Exact integer-DBU layout rule and process antenna checks",
    after_help = AFTER_HELP
)]
struct Cli {
    /// Compute accelerator (`auto`, `cpu`, `gpu`, `metal`, `cuda`; default: `auto`, reads `$RUSTEDA_DEVICE`).
    #[arg(long, value_enum, global = true)]
    device: Option<CliDevice>,

    /// Output format (`text` or `json`).
    #[arg(long, value_enum, default_value_t = OutputFormat::Text, global = true)]
    format: OutputFormat,

    /// Emit structured JSON output (alias for `--format json`).
    #[arg(long, global = true)]
    json: bool,

    /// Number of Rayon worker threads (`0` = all logical CPUs, default: 0).
    #[arg(long, global = true, default_value_t = 0, value_parser = clap::value_parser!(u16).range(0..=256))]
    threads: u16,

    /// Suppress non-essential status output.
    #[arg(short, long, global = true)]
    quiet: bool,

    /// Print verbose diagnostics (including accelerator selection) to stderr.
    #[arg(short, long, global = true)]
    verbose: bool,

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

fn parse_pdk(raw: &str) -> std::result::Result<Pdk, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ihp" | "ihp-sg13g2" | "ihp_sg13g2" | "sg13g2" => Ok(Pdk::IhpSg13g2),
        "sky130" | "sky130a" => Ok(Pdk::Sky130A),
        "gf180" | "gf180mcu" | "gf180mcud" | "gf180mcu-d" => Ok(Pdk::Gf180mcuD),
        _ => Err(format!(
            "unsupported PDK '{raw}' (expected ihp-sg13g2, sky130A, or gf180mcuD)"
        )),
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
    /// Input GDSII or OASIS layout file.
    #[arg(long, visible_alias = "layout")]
    gds: PathBuf,
    /// Target PDK (`ihp-sg13g2`, `sky130A`, `gf180mcuD`; accepts aliases such as `ihp`, `sky130`, `gf180`).
    #[arg(long, value_parser = parse_pdk)]
    pdk: Pdk,
    #[arg(long)]
    deck: Option<PathBuf>,
    #[arg(long)]
    top: Option<String>,
    #[arg(long, value_enum, default_value = "main")]
    suite: RuleSuite,
    #[arg(long)]
    flat: bool,
    #[arg(long, default_value_t = 100_000, value_parser = clap::value_parser!(i64).range(1..))]
    tile_dbu: i64,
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

struct GlobalOpts {
    device: DeviceChoice,
    json: bool,
    threads: usize,
    quiet: bool,
    verbose: bool,
}

fn resolve_threads(raw: u16) -> usize {
    if raw == 0 {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
    } else {
        usize::from(raw)
    }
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
    let opts = GlobalOpts {
        device: DeviceChoice::resolve_cli(cli.device.map(DeviceChoice::from)),
        json: cli.json || cli.format == OutputFormat::Json,
        threads: resolve_threads(cli.threads),
        quiet: cli.quiet,
        verbose: cli.verbose && !cli.quiet,
    };
    let code = match cli.command {
        Command::Check(args) => run_check(args, &opts),
        Command::ImportDeck(args) => match import_deck(args, &opts) {
            Ok(code) => code,
            Err(error) => {
                eprintln!("{error}");
                2
            }
        },
    };
    ExitCode::from(code)
}

fn run_check(args: CheckArgs, opts: &GlobalOpts) -> u8 {
    let pdk = args.pdk;
    let suite = args.suite.into();
    let start = Instant::now();
    let (mut report, decision) = match check(&args, pdk, suite, opts) {
        Ok((report, decision)) => (report, Some(decision)),
        Err(error) => (Report::unverified(pdk, suite, error), None),
    };
    if let Some(decision) = &decision {
        report.device = Some(decision.selected.name());
        if opts.verbose {
            eprintln!("[rustdrc] {}", decision.summary_line());
        }
    }
    if args.timing {
        report.wall_ms = Some(start.elapsed().as_millis());
    }
    let code = report.exit_code();
    if opts.json {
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
        if let Some(error) = &report.diagnostic {
            eprintln!("{}: {}", error.code, error.message);
        }
        if !opts.quiet {
            println!(
                "{} {} {:?} ({} violations)",
                report.pdk.name(),
                report.status,
                report.suite,
                report.violations.len()
            );
            for (rule, count) in &report.rule_counts {
                println!("{rule} {count}");
            }
            if let Some(wall) = report.wall_ms {
                println!("wall_ms {wall}");
            }
        }
    }
    code
}

fn check(
    args: &CheckArgs,
    pdk: Pdk,
    suite: Suite,
    opts: &GlobalOpts,
) -> Result<(Report, DeviceDecision)> {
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
        .num_threads(opts.threads)
        .build()
        .map_err(|e| Error::new("engine.thread_pool", e.to_string()))?;
    let (layout, findings, density_decision) = pool.install(|| -> Result<_> {
        let layout = Layout::open(&args.gds, &deck, suite, args.top.as_deref(), limits)?;
        let (mut findings, density_decision) = local_checks_with_device(
            &layout,
            &deck,
            suite,
            args.flat,
            args.tile_dbu,
            limits,
            opts.device,
        )?;
        if suite.selects(Suite::Antenna) && deck.rules.iter().any(|r| r.suite == Suite::Antenna) {
            let masks = layout.flatten(limits)?;
            let antenna = rustdrc_antenna::check_antenna(&deck, &masks, layout.units, limits)?;
            limits.violations(findings.len().saturating_add(antenna.len()))?;
            limits.memory_for(findings.len().saturating_add(antenna.len()), 512)?;
            findings.extend(antenna);
        }
        Ok((layout, findings, density_decision))
    })?;
    let decision = match density_decision {
        Some(decision) => decision,
        None => select_device(opts.device, &WorkloadProfile::serial_or_io(opts.threads))
            .map_err(|err| Error::new("compute.device", err.to_string()))?,
    };
    let report = Report::verified(pdk, suite, &deck, &layout, findings, enabled);
    Artifacts {
        overlay: args.out_overlay.as_deref(),
        rdb: args.out_rdb.as_deref(),
    }
    .write(&report, &layout, &deck, limits)?;
    Ok((report, decision))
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

fn import_deck(args: ImportArgs, opts: &GlobalOpts) -> Result<u8> {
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
    if !opts.quiet {
        eprintln!(
            "Imported {} layers and {} rules",
            deck.layers.len(),
            deck.rules.len()
        );
    }
    Ok(
        if deck.import_diagnostics.is_empty() && !deck.rules.is_empty() {
            0
        } else {
            2
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pdk_aliases_case_insensitively() {
        for raw in ["ihp", "IHP", "ihp-sg13g2", "IHP-SG13G2"] {
            assert_eq!(parse_pdk(raw).unwrap(), Pdk::IhpSg13g2);
        }
        for raw in ["sky130", "SKY130", "sky130a", "sky130A"] {
            assert_eq!(parse_pdk(raw).unwrap(), Pdk::Sky130A);
        }
        for raw in ["gf180", "gf180mcu", "gf180mcuD", "gf180mcu-d", "GF180MCU-D"] {
            assert_eq!(parse_pdk(raw).unwrap(), Pdk::Gf180mcuD);
        }
        assert!(parse_pdk("unknown-pdk").is_err());
    }

    #[test]
    fn parses_global_flags_layout_alias_and_threads_zero() {
        let cli = Cli::try_parse_from([
            "rustdrc",
            "check",
            "--layout",
            "chip.oas",
            "--pdk",
            "gf180mcu-d",
            "--suite",
            "density",
            "--device",
            "auto",
            "--format",
            "json",
            "--threads",
            "0",
            "-v",
        ])
        .expect("CLI flags should parse");
        assert_eq!(cli.device, Some(CliDevice::Auto));
        assert_eq!(cli.format, OutputFormat::Json);
        assert_eq!(cli.threads, 0);
        assert!(resolve_threads(cli.threads) >= 1);
        assert!(cli.verbose);
        match cli.command {
            Command::Check(args) => {
                assert_eq!(args.gds, PathBuf::from("chip.oas"));
                assert_eq!(args.pdk, Pdk::Gf180mcuD);
            }
            Command::ImportDeck(_) => panic!("expected Check"),
        }
    }
}
