<p align="center">
  <img src="docs/assets/rustdrc-wordmark.svg" alt="RustDRC — Hierarchical DRC &amp; antenna" width="360">
</p>

<p align="center">
  <strong>Clean-room, pure-Rust hierarchical &amp; tiled Design Rule Checking (DRC), process-order antenna verification, metal density, and latch-up engine for GDSII and OASIS.</strong><br>
  33.4–44.5× faster same-GDS DRC than KLayout deep · 53.4× vs Magic · 0.396 s 503k-shape SRAM · 100% CPU (0% GPU) E2E + Metal exact-u64 density · 108/108 mutants caught<br><br>
  <a href="https://lab-emi.github.io/RustEDA/modules/rustdrc/">Documentation</a> ·
  <a href="https://github.com/lab-emi/RustEDA">RustEDA Suite</a> ·
  <a href="docs/benchmarks.md">Benchmarks</a> ·
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/cli.md">CLI Reference</a> ·
  <a href="LICENSE">Apache-2.0</a>
</p>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/rustdrc-banner.svg">
  <img src="docs/assets/rustdrc-banner.gif" alt="RustDRC pipeline: GDSII and OASIS layouts with strict PDK rule decks feed indexed layout masters, clipped halo tiles, and process-order antenna checking to emit deterministic JSON, KLayout RDB, and RustLayout overlays" width="1200">
</picture>

## Why RustDRC?

Legacy open-source physical verification relies on heavy C++/Ruby/Tcl stacks (**KLayout DRC** and **Magic DRC**) that often dominate over **50% of end-to-end RTL-to-GDS turnaround time** once synthesis and routing are accelerated (Amdahl's Law). **RustDRC** is a clean-room, **100% pure-Rust** replacement and fast native companion for KLayout and Magic DRC across **IHP SG13G2**, **SKY130A**, and **GF180MCU D**:

- **33.4×–53.4× Faster Same-GDS Full-Chip Signoff DRC with Single-Parse Suite Fusion (`--suite-out`, `100% CPU / 0% GPU`)**: Evaluates `main` + `antenna` + `latchup` from one set of parsed GDSII masters (`--suite-out main=... --suite-out antenna=... --suite-out latchup=...`) with Rayon-parallel antenna &amp; scanline passes — checking full routed multi-design chips (`sha256_core`, `picorv32_top`, `aes_core`) in **`2.31–6.01 s`** on IHP SG13G2 (vs **`102.6–200.7 s`** in KLayout 0.30.13 `run_mode=deep`, `no_recommended=true`, 12 threads on the exact same GDS = **`33.4×–44.5×` faster**, or `27.6×–38.4×` vs OSS GDS `88.7–190.5 s`, `0/0` confirmed) and **`1.53 s`** on SKY130A `sha256_core` (vs **`81.8 s`** in Magic 8.3.703 `-rcfile sky130A.magicrc` `drc(full)` + ant + ext on the exact same GDS = **`53.4×` faster**, or `66.7×` vs OSS GDS `102.1 s`, `0/0` confirmed). All full-chip geometric DRC, antenna, and latch-up runs execute **100% on CPU (`0% GPU`)**.
- **Zero False Negatives Across 3 Open PDKs**: Catches **108 / 108** planted geometric DRC mutants (`36` IHP SG13G2 + `36` SKY130A + `36` GF180MCU D) and **`0` missed violations** against **KLayout 0.30.13** and **Magic 8.3.703** on both geometric and process-order antenna rules.
- **58×–132× Faster Process-Order Antenna Checking on Inverter-Antenna Oracles**: Checks GDSII antenna ratios (partial/cumulative metal area, sidewall area, cut area, diode threshold/linear/piecewise-linear models) in **5.6–16.1 ms** vs **721–928 ms** in KLayout/Magic on the 3-PDK `ANT_TOP` fixtures, with **`0` missed violations**.
- **Clipped halo tiles** use master bounds and array pitches to visit only placements that intersect each window. Exact boundary reconstruction preserves full marker bounds for features spanning many tiles. Process-order antenna checks retain only the conductor layers still needed by later steps.
- **Bit-Exact Determinism, Unified CLI & `--device auto`**: Identical SHA-256 JSON (`rusteda.v1`), KLayout marker database (`.lyrdb`), and `rustlayout.overlay.v1` outputs across `1 / 2 / 4 / 8` threads, `--flat` reference mode, and Apple Metal exact-`u64` sliding-window density evaluation (with `i128` overflow guard). Exposes unified global `--device <auto|cpu|gpu|metal|cuda>` (default `auto`, honoring `$RUSTEDA_DEVICE`, with guaranteed CPU fallback when no GPU is present), `--threads 0` (all logical CPUs), `--format <text|json>`, `--layout` alias for `--gds`, and case-insensitive PDK aliases (`ihp-sg13g2`/`sg13g2`/`ihp`, `sky130A`/`sky130`, `gf180mcuD`/`gf180`).

---

## Verified Benchmarks & Oracle Parity

These historical measurements precede the clipped halo implementation. They come from same-host Apple M6 (12 cores, 32 GiB UMA, macOS 27.3 arm64, 2026-12-22) black-box cross-checks against **KLayout 0.30.13** (`run_mode=deep`, `no_recommended=true`, 12 threads) and **Magic 8.3.703** (receipt in [RustEDA Benchmarks](https://lab-emi.github.io/RustEDA/benchmarks/multi-design/)). Geometric DRC, antenna, and latch-up run **100% CPU (`0% GPU`)**; sliding-window metal density supports Apple Metal exact-`u64` acceleration:

| Benchmark / Verification Gate | Compute / GPU | RustDRC | External Oracle (`KLayout 0.30.13` / `Magic 8.3.703`) | Result / Delta |
| --- | --- | ---: | ---: | --- |
| **Full-chip `ihp_sha256_core` (main+ant+LU)** | **CPU (0% GPU)** | **2.31 s** (`0` viol.) | KLayout deep 12T: `102.6 s` same GDS (`88.7 s` OSS GDS) | **44.5× same GDS** (`38.4×` vs OSS), `0/0` confirmed |
| **Full-chip `ihp_picorv32_top` (main+ant+LU)** | **CPU (0% GPU)** | **5.04 s** (`0` viol.) | KLayout deep 12T: `168.6 s` same GDS (`138.8 s` OSS GDS) | **33.5× same GDS** (`27.6×` vs OSS), `0/0` confirmed |
| **Full-chip `ihp_aes_core` (main+ant+LU)** | **CPU (0% GPU)** | **6.01 s** (`0` viol.) | KLayout deep 12T: `200.7 s` same GDS (`190.5 s` OSS GDS) | **33.4× same GDS** (`31.7×` vs OSS), `0/0` confirmed |
| **Full-chip `sky130_sha256_core` (main+ant+LU)** | **CPU (0% GPU)** | **1.53 s** (`0` viol.) | Magic `drc(full)` + ant + ext: `81.8 s` same GDS (`102.1 s` OSS GDS) | **53.4× same GDS** (`66.7×` vs OSS), `0/0` confirmed |
| **3-PDK geometric mutant suite** (IHP / SKY130A / GF180) | **CPU (0% GPU)** | **108 / 108 caught** (`108` clean controls) | KLayout &amp; Magic corroborated | **0 missed (`0` FN)** |
| **IHP SG13G2 `ANT_TOP` antenna oracle** | **CPU (0% GPU)** | **14 / 14** in **7.4 ms** | KLayout: 14 in `721.5 ms` | **97× faster**, `0` missed |
| **SKY130A `ANT_TOP` antenna oracle** | **CPU (0% GPU)** | **2 / 1** in **16.1 ms** | Magic: 1 in `927.7 ms` | **58× faster**, `0` missed |
| **GF180MCU D `ANT_TOP` antenna oracle** | **CPU (0% GPU)** | **3 / 3** in **5.6 ms** | KLayout: 3 in `744.2 ms` | **132× faster**, `0` missed |
| **1M-shape hierarchical layout** | **CPU (0% GPU)** | **122.7 ms** / **23.5 MiB RSS** | Bounded hierarchical cache | **O(unique masters)** |
| **Real 503,330-shape IHP SRAM GDS** | **CPU (0% GPU)** | **0.396 s** / **246.5 MiB RSS** | Full tiled rule check | **`0` violations** |
| **Sliding-window metal density (`--suite density`)** | **CPU / Metal GPU** | Exact-`u64` + `i128` guard | Bit-exact CPU parity | **Opt-in / `--device auto` GPU** |
| **Phase 10 3-PDK live campaign** (15 layouts) | **CPU (0% GPU)** | Native `main` + `antenna` + `latchup` | KLayout (`10/10`) & Magic (`9/9`) | **0 false negatives** |
| **Thread determinism** (`1T / 2T / 4T / 8T / --flat`) | **CPU / Metal GPU** | Identical JSON, `.lyrdb`, overlay | Exact integer DBU + rational math | **Bit-exact SHA-256** |

---

## Architecture & Crate Graph

| Crate | Responsibility |
| --- | --- |
| [`rustdrc-geom`](crates/rustdrc-geom) | Rectangle scanline booleans, general polygon arrangements, rectangular Minkowski sizing, connected components, holes, spacing, enclosure, density & in-well Chebyshev tap coverage. |
| [`rustdrc-rules`](crates/rustdrc-rules) | Strict `rustdrc.deck.v1` schema, KLayout `.drc` & Magic `.tech` deck importers with diagnostics, and embedded PDK decks ([`fixtures/pdk`](fixtures/pdk)). |
| [`rustdrc-hier`](crates/rustdrc-hier) | GDSII/OASIS ingestion via `RustLayout`, indexed master traversal, clipped halo tiles, boundary reconciliation, density sweeps and streamed tap selection. |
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

# Opt into the expanded IHP screening deck for a trusted full chip
rustdrc check --layout chip.gds --pdk ihp --suite all --deck-profile maximal --full-chip --json

# Import an external KLayout .drc or Magic .tech rule deck
rustdrc import-deck --klayout-drc rules.drc --out deck.json
rustdrc import-deck --magic-tech process.tech --out deck.json
```

Supported PDKs (case-insensitive aliases): `ihp-sg13g2` (`sg13g2`, `ihp`), `sky130A` (`sky130`), `gf180mcuD` (`gf180`). Supported suites: `main`, `antenna`, `density`, `latchup`, `all`. Global options: `--device <auto|cpu|gpu|metal|cuda>` (default `auto`, `$RUSTEDA_DEVICE`), `--threads <N>` (default `0` = all logical CPUs), `--format <text|json>`, `-q`/`--quiet`, `-v`/`--verbose`. Exit codes: `0` (clean), `1` (violations), `2` (invalid or unverified input with diagnostic code and `null` violation total).

---

## IHP SG13G2 profiles

The default `--deck-profile standard` keeps the 148-rule IHP deck. The opt-in `maximal` profile has 668 checks, including the expanded artwork, cut, filler, pin, density and diode checks. See [profile selection and limitations](docs/cli.md#ihp-sg13g2-deck-profiles) before comparing the results with the official runsets.

## Full-chip measurements

Use `--full-chip` only with trusted layouts on a large-memory host. It opts into a 2 GiB input cap, 250 million expanded shapes and a 24 GiB work budget. Individual `--max-*` settings take precedence. The input reader also reserves a factor of five against the memory budget. Work estimates are conservative checks on individual operations. They do not measure or bound process RSS. A resource diagnostic means the result is unverified and has no violation total.

```sh
rustdrc check --layout chip.gds --pdk ihp --suite all --full-chip --timing --json
```

With `--timing`, JSON includes `wall_ms` and a `timing` object. Stage durations are elapsed milliseconds. Nested and concurrent stages overlap. A null stage never started. Report timing includes marker generation and file writes up to final stdout serialization. The hierarchy profile reports `grid_tiles`, the distinct nonempty core count (`tile_count`) and the largest number of shapes in a single extraction (`max_tile_shapes`). The mode is `clipped_halo` for a multi-core grid, `single_tile` for a single window and null for untiled work. Multiple layers or suites can revisit a core. The 15 slowest rules and 10 slowest derived layers use summed elapsed time across calls. Off-grid rules share one traversal.

A multi-suite run reuses parsed masters and releases each suite’s working geometry before starting the next suite. For CPU and auto density on direct masks and unions, a band sweep integrates exact covered area using half-DBU rows for 45° edges. The profile counts shapes emitted to the sweep and charges its integration to the layer. The threshold comparisons are timed separately. Explicit GPU requests and `--flat` use the general evaluator. Unsupported geometry produces a diagnostic. No rounding of Boolean vertices or transforms is enabled by the preset.

For 45° well and tap boundaries, latch-up checks can certify an exact result using two bounds. Removing boxes along the diagonal edges restricts possible paths and adding the same boxes enlarges them. If all devices remain reachable in the smaller region, or the two nested uncovered sets have identical exact area, the result is proven. When that proof fails, the checker returns `geometry.not_manhattan` and an unverified status. This policy does not enable snapping or alter the DBU grid.

Run [the macOS IHP benchmark driver](benchmarks/bench_ihp_tapeouts.py) with `--help` for the pinned layout catalog, build commands, baseline, calibration and measurement phases. Keep the layouts, split ZIP volumes and reports outside the source tree. The driver records the requested device, actual device, binary digest, peak RSS and per-run diagnostics. Pass `--max-memory-bytes N` to override the work budget for a selected subset when a larger estimate fits the host. Its optional PDK audit counts distinct possible report identifiers. Conditional checks and shared identifiers prevent treating these counts as a semantic coverage percentage.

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
- **Foundry signoff boundary**: Embedded decks cover geometric, antenna, density and screening latch-up rules across the three open PDKs. Full foundry tapeout signoff still requires the foundry's official rule deck (`--verify referee` in `rusteda flow`). Imported decks preserve untranslated source lines and refuse checking until diagnostics are resolved.

## License

Apache-2.0 — see [LICENSE](LICENSE). External rule decks and reference tools (`KLayout`, `Magic`) retain their own licenses and are invoked strictly as black-box verification oracles.
