---
title: RustDRC CLI Reference
description: Command-line usage, PDK suites, deck import, exit codes, resource limits, and output formats for rustdrc.
---

# CLI Reference

## Global Options

Accepted before or after any subcommand:

- `--device <auto|cpu|gpu|metal|cuda>` (default: `auto`, honoring `$RUSTEDA_DEVICE`): selects CPU or Apple Metal exact-`u64` sliding-window density accumulation (with `i128` overflow guard). Under `auto`, small/medium layouts stay on CPU (`25 ms` on 10.6k windows) and missing/failing GPUs always fall back safely to CPU.
- `--threads <N>` (default: `0` = all logical CPUs).
- `--format <text|json>` (`--json` alias), `-q`/`--quiet`, `-v`/`--verbose`, `-V`/`--version`.

## `rustdrc check`

```sh
rustdrc [--device auto|cpu|gpu|metal|cuda] [--threads 0] [--format text|json] \
  check --layout <layout.gds|layout.oas> \
  --pdk <ihp-sg13g2|sky130A|gf180mcuD> \
  [--top <CELL>] \
  [--suite <main|antenna|density|latchup|all>] \
  [--suite-out <suite>=<report.json>]... \
  [--deck <custom-deck.json>] \
  [--flat | --tile-dbu <DBU>] \
  [--out-rdb <markers.lyrdb>] \
  [--out-overlay <overlay.json>] \
  [--json] [--timing]
```

(`--gds` is accepted as an alias for `--layout`; `--pdk` accepts case-insensitive short aliases `ihp`/`sg13g2`, `sky130`, `gf180`. Repeatable `--suite-out <suite>=<path>` evaluates multiple suites—such as `main`, `antenna`, and `latchup`—in a single fused GDSII parse and geometry build, writing each suite's standalone JSON report atomically.)

### Resource Budget Flags

| Flag | Default | Purpose |
| --- | ---: | --- |
| `--max-input-bytes` | `256 MiB` | Rejects oversized GDSII/OASIS inputs before parsing |
| `--max-shapes` | `4,000,000` | Caps total expanded shapes |
| `--max-violations` | `250,000` | Bounds violation marker emission |
| `--max-tiles` | `131,072` | Caps Hilbert halo tile count |
| `--max-memory-bytes` | `768 MiB` | Bounds geometry and evaluation allocations |

### Exit Codes

- **`0`**: Clean layout — `0` violations across all selected rules.
- **`1`**: Violations detected — markers emitted to JSON, `.lyrdb`, and/or overlay.
- **`2`**: Invalid input, unsupported transform/fractional vertex (`geometry.non_integral_vertex`), or exhausted budget (`unverified` JSON with `null` violation total).

## `rustdrc import-deck`

```sh
rustdrc import-deck --klayout-drc rules.drc --out deck.json
rustdrc import-deck --magic-tech process.tech --out deck.json
```

Imported decks emit strict `rustdrc.deck.v1` JSON and preserve any untranslated source lines as explicit diagnostics; `rustdrc check` rejects a deck until all diagnostics are resolved.
