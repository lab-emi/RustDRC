<p align="center">
  <img src="docs/assets/rustdrc-wordmark.svg" alt="RustDRC — Hierarchical DRC &amp; antenna" width="360">
</p>

<p align="center">
  <strong>Clean-room, pure-Rust hierarchical &amp; tiled Design Rule Checking (DRC), process-order antenna verification, metal density, and latch-up engine for GDSII and OASIS.</strong><br>
  36.7–51.2× faster full-chip DRC than KLayout &amp; Magic · 108/108 mutants caught · 0 FN across 3 open PDKs · Single-parse multi-suite fusion · Zero C++ or Ruby<br><br>
  <a href="https://lab-emi.github.io/RustEDA/modules/rustdrc/">Documentation</a> ·
  <a href="https://github.com/lab-emi/RustEDA">RustEDA Suite</a> ·
  <a href="docs/benchmarks.md">Benchmarks</a> ·
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/cli.md">CLI Reference</a> ·
  <a href="LICENSE">Apache-2.0</a>
</p>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/rustdrc-banner.svg">
  <img src="docs/assets/rustdrc-banner.gif" alt="RustDRC pipeline: GDSII and OASIS layouts with strict PDK rule decks feed hierarchical master caching, Hilbert halo-tiled scanline booleans, and process-order antenna checking to emit deterministic JSON, KLayout RDB, and RustLayout overlays" width="1200">
</picture>

## Why RustDRC?

Legacy open-source physical verification relies on heavy C++/Ruby/Tcl stacks (**KLayout DRC** and **Magic DRC**) that often dominate over **50% of end-to-end RTL-to-GDS turnaround time** once synthesis and routing are accelerated (Amdahl's Law). **RustDRC** is a clean-room, **100% pure-Rust** replacement and fast native companion for KLayout and Magic DRC across **IHP SG13G2**, **SKY130A**, and **GF180MCU D**:

- **36.7×–51.2× Faster Full-Chip Signoff DRC with Single-Parse Suite Fusion (`--suite-out`)**: Evaluates `main` + `antenna` + `latchup` in a single GDSII parse & geometry build (`--suite-out main=... --suite-out antenna=... --suite-out latchup=...`) with Rayon-parallel antenna & scanline passes — checking full routed multi-design chips (`sha256_core`, `picorv32_top`, `aes_core`) in **`2.42–5.33 s`** on IHP SG13G2 (vs **`101.9–195.4 s`** in KLayout 0.30.13 on the same Apple M6 host = **`36.7×–42.1×` faster**, `0` vs `0`) and **`1.66 s`** on SKY130A `sha256_core` (vs **`85.1 s`** in Magic 8.3.703 = **`51.2×` faster**, `0` vs `0`).
- **Zero False Negatives Across 3 Open PDKs**: Catches **108 / 108** planted geometric DRC mutants (`36` IHP SG13G2 + `36` SKY130A + `36` GF180MCU D) and **`0` missed violations** against **KLayout 0.30.13** and **Magic 8.3.703** on both geometric and process-order antenna rules.
- **100×–230× Faster Process-Order Antenna Checking**: Checks full-chip GDSII antenna ratios (partial/cumulative metal area, sidewall area, cut area, diode threshold/linear/piecewise-linear models) in **3.0–7.5 ms** vs **685–815 ms** in KLayout/Magic, with **`0` missed violations**.
- **Hierarchical Master Caching + Hilbert Halo Tiling**: Caches isolated cell masters by orientation and manufacturing-grid phase, then dispatches remaining interacting geometry across overlapping halo tiles in Hilbert order — checking a **1,000,000-shape hierarchy in `20.4 ms` (`19.1 MiB` RSS)** and a real **503,000-shape IHP SRAM in `10.72 s` (`198.4 MiB` RSS)**.
- **Bit-Exact Determinism, Unified CLI & `--device auto`**: Identical SHA-256 JSON (`rusteda.v1`), KLayout marker database (`.lyrdb`), and `rustlayout.overlay.v1` outputs across `1 / 2 / 4 / 8` threads, `--flat` reference mode, and Apple Metal exact-`u64` sliding-window density evaluation (with `i128` overflow guard). Exposes unified global `--device <auto|cpu|gpu|metal|cuda>` (default `auto`, honoring `$RUSTEDA_DEVICE`, with guaranteed CPU fallback when no GPU is present), `--threads 0` (all logical CPUs), `--format <text|json>`, `--layout` alias for `--gds`, and case-insensitive PDK aliases (`ihp-sg13g2`/`sg13g2`/`ihp`, `sky130A`/`sky130`, `gf180mcuD`/`gf180`).

---

## Verified Benchmarks & Oracle Parity

All numbers come from live black-box cross-checks against **KLayout 0.30.13** and **Magic 8.3.703** on the same Apple M6 host (Phase 7, Phase 10, and 2026-12-07 multi-design receipts in [RustEDA Benchmarks](https://lab-emi.github.io/RustEDA/benchmarks/multi-design/)):

| Benchmark / Verification Gate | RustDRC | External Oracle (`KLayout 0.30.13` / `Magic 8.3.703`) | Result / Delta |
| --- | ---: | ---: | --- |
| **Full-chip `ihp_sha256_core` (main+ant+LU)** | **2.42 s** (`0` viol.) | KLayout: `101.90 s` (`78.24` main + `23.66` ant, `0` viol.) | **42.1× faster**, `0` vs `0` |
| **Full-chip `ihp_picorv32_top` (main+ant+LU)** | **4.40 s** (`0` viol.) | KLayout: `169.73 s` (`129.56` main + `40.17` ant, `0` viol.) | **38.5× faster**, `0` vs `0` |
| **Full-chip `ihp_aes_core` (main+ant+LU)** | **5.33 s** (`0` viol.) | KLayout: `195.42 s` (`151.24` main + `44.18` ant, `0` viol.) | **36.7× faster**, `0` vs `0` |
| **Full-chip `sky130_sha256_core` (main+ant+LU)** | **1.66 s** (`0` viol.) | Magic: `85.07 s` (full DRC + ant, `0` viol.) | **51.2× faster**, `0` vs `0` |
| **3-PDK geometric mutant suite** (IHP / SKY130A / GF180) | **108 / 108 caught** (`108` clean controls) | KLayout & Magic corroborated | **0 missed (`0` FN)** |
| **IHP SG13G2 antenna oracle** | **14 / 14** in **3.0 ms** | KLayout: 14 in `685.2 ms` | **229× faster**, `0` missed |
| **SKY130A antenna oracle** | **2 / 1** in **7.5 ms** | Magic: 1 in `815.1 ms` | **109× faster**, `0` missed |
| **GF180MCU D antenna oracle** | **3 / 3** in **5.4 ms** | KLayout: 3 in `700.4 ms` | **131× faster**, `0` missed |
| **1M-shape hierarchical layout** | **20.4 ms** / **19.1 MiB RSS** | Bounded hierarchical cache | **O(unique masters)** |
| **Real 503k-shape IHP SRAM GDS** | **10.72 s** / **198.4 MiB RSS** | Full tiled rule check | **< 200 MiB RSS** |
| **Phase 10 3-PDK live campaign** (15 layouts) | Native `main` + `antenna` + `latchup` | KLayout (`10/10`) & Magic (`9/9`) | **0 false negatives** |
| **Thread determinism** (`1T / 2T / 4T / 8T / --flat`) | Identical JSON, `.lyrdb`, overlay | Exact integer DBU + rational math | **Bit-exact SHA-256** |

---

## Architecture & Crate Graph

| Crate | Responsibility |
| --- | --- |
| [`rustdrc-geom`](crates/rustdrc-geom) | Rectangle scanline booleans, general polygon arrangements, rectangular Minkowski sizing, connected components, holes, spacing, enclosure, density & in-well Chebyshev tap coverage. |
| [`rustdrc-rules`](crates/rustdrc-rules) | Strict `rustdrc.deck.v1` schema, KLayout `.drc` & Magic `.tech` deck importers with diagnostics, and embedded PDK decks ([`fixtures/pdk`](fixtures/pdk)). |
| [`rustdrc-hier`](crates/rustdrc-hier) | GDSII/OASIS ingestion via `RustLayout`, orientation/grid-phase master caching, Hilbert-ordered overlapping halo tiling, and chip-extent density/latch-up evaluation. |
| [`rustdrc-antenna`](crates/rustdrc-antenna) | Process-order layer activation with incremental Union-Find connectivity, top/sidewall/cut area ratios, and threshold/linear/piecewise-linear diode rules. |
| [`rustdrc-cli`](crates/rustdrc-cli) | Unified `rustdrc` binary (`check`, `import-deck`), `rusteda.v1` JSON reports, KLayout `.lyrdb` marker export, and `rustlayout.overlay.v1` overlays. |

See [Architecture](docs/architecture.md), [CLI Reference](docs/cli.md), and [Benchmarks](docs/benchmarks.md).

---

## Quick Start

```sh
# Build release CLI (Rust 1.100+, edition 2024)
cargo build --release -p rustdrc-cli

# Run main DRC on GDSII with KLayout .lyrdb and RustLayout overlay output (--device auto & --threads 0 default)
rustdrc check --layout chip.gds --pdk ihp-sg13g2 --top CHIP \
  --suite main --format json \
  --out-rdb markers.lyrdb --out-overlay drc_overlay.json

# Run sliding-window density checks (auto CPU/Metal exact-u64 windows) or antenna DRC on OASIS
rustdrc check --layout chip.oas --pdk sky130 --suite density --device auto --format json --verbose
rustdrc check --gds chip.oas --pdk sky130A --suite antenna --json --timing

# Run fused single-parse multi-suite signoff (main + antenna + latchup in one GDS pass)
rustdrc check --layout chip.gds --pdk ihp-sg13g2 --top CHIP \
  --suite-out main=drc_main.json --suite-out antenna=drc_antenna.json \
  --suite-out latchup=check_latchup.json

# Run all suites (main, antenna, density, latchup)
rustdrc check --gds chip.gds --pdk gf180 --suite all --format json

# Import an external KLayout .drc or Magic .tech rule deck
rustdrc import-deck --klayout-drc rules.drc --out deck.json
rustdrc import-deck --magic-tech process.tech --out deck.json
```

Supported PDKs (case-insensitive aliases): `ihp-sg13g2` (`sg13g2`, `ihp`), `sky130A` (`sky130`), `gf180mcuD` (`gf180`). Supported suites: `main`, `antenna`, `density`, `latchup`, `all`. Global options: `--device <auto|cpu|gpu|metal|cuda>` (default `auto`, `$RUSTEDA_DEVICE`), `--threads <N>` (default `0` = all logical CPUs), `--format <text|json>`, `-q`/`--quiet`, `-v`/`--verbose`. Exit codes: `0` (clean), `1` (violations), `2` (invalid or unverified input with diagnostic code and `null` violation total).

---

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p rustdrc-cli
cargo test --workspace --release -- --nocapture
```

## Honest Scope & Known Limits

- **Exact integer-DBU geometry**: Accepts exact orthogonal unit-scale placements, integral array pitches, and even-width orthogonal paths with integer caps. Non-integral Boolean vertices (`geometry.non_integral_vertex`) and unsupported transforms return coded `unverified` diagnostics rather than silent approximations.
- **Conservative over-flagging on stock stdcell internals**: In Phase 10, `RustDRC` recorded **0 false negatives** vs KLayout and Magic, while conservatively flagging some stock-foundry stdcell internal patterns (IHP DFF `M1.e`, GF180 `CO.6a`/`V1.3b`) where KLayout/Magic report 0 violations.
- **Foundry signoff boundary**: Embedded decks cover core geometric, antenna, density, and screening latch-up rules across the three open PDKs; full foundry tapeout signoff still requires the foundry's official rule deck (`--verify referee` in `rusteda flow`). Imported decks preserve untranslated source lines and refuse checking until diagnostics are resolved.

## License

Apache-2.0 — see [LICENSE](LICENSE). External rule decks and reference tools (`KLayout`, `Magic`) retain their own licenses and are invoked strictly as black-box verification oracles.
