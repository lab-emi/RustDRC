# RustDRC

RustDRC checks layout geometry and process-order antenna ratios in GDSII and OASIS. The five crates use Rust 1.100, edition 2024, and Apache-2.0. Layout ingestion and overlay serialization use the adjacent RustLayout checkout.

## Run

```sh
cargo build --release -p rustdrc-cli

rustdrc check --gds chip.gds --pdk ihp-sg13g2 --top CHIP \
  --suite main --threads 4 --json \
  --out-rdb markers.lyrdb --out-overlay drc_overlay.json

rustdrc check --gds chip.oas --pdk sky130A --suite antenna --json --timing
rustdrc import-deck --klayout-drc rules.drc --out deck.json
rustdrc import-deck --magic-tech process.tech --out deck.json
```

The PDK names are `ihp-sg13g2`, `sky130A`, and `gf180mcuD`. The suites are `main`, `antenna`, `density`, `latchup`, and `all`. Supply `--top` for a library with multiple roots. Supply `--deck` to select an alternate `rustdrc.deck.v1` file. Use `--flat` for the reference evaluator or `--tile-dbu` to set the tile pitch.

The exit code is 0 for a clean run, 1 for violations, and 2 for invalid or unverified input. An unverified JSON report carries a diagnostic code and a null violation total. The default limits are 256 MiB input, four million expanded shapes, 250,000 violations, 131,072 tiles, and a 768 MiB allocation budget. Override them with `--max-input-bytes`, `--max-shapes`, `--max-violations`, `--max-tiles`, and `--max-memory-bytes`. The memory budget accounts for geometry and evaluation allocations. The scale test measures process RSS separately.

JSON, RDB and overlay markers use deterministic ordering. JSON omits elapsed time unless `--timing` is set. Coordinates in the report and overlay are integer layout DBU. Measurements carry a unit and a rational numerator and denominator, with optional exact square-root terms for angled sidewalls. RDB coordinates are emitted as exact decimal micrometers.

## Geometry and rules

- [rustdrc-geom](crates/rustdrc-geom) provides rectangle scanline booleans, general polygon arrangements, rectangular Minkowski sizing, connected components, holes, spacing, enclosure, density and in-well tap coverage. In-well coverage uses shortest Chebyshev paths within connected orthogonal material.
- [rustdrc-rules](crates/rustdrc-rules) provides the strict deck schema, imported source diagnostics and embedded [PDK decks](fixtures/pdk). Lengths are in nanometers, areas in square nanometers, and density bounds in parts per million.
- [rustdrc-hier](crates/rustdrc-hier) ingests RustLayout layouts and caches isolated master checks by orientation and manufacturing-grid phase. Remaining artwork claims overlapping halo tiles. Interacting tiles share ownership of complete shapes and are dispatched in Hilbert order. Density and tap coverage use the chip extent.
- [rustdrc-antenna](crates/rustdrc-antenna) activates the declared process layers in order and merges connected components incrementally. A rule can check partial or cumulative metal top area, sidewall area, or cut area. Diode models support threshold, linear and piecewise-linear limits and weighted diode area.
- [rustdrc-cli](crates/rustdrc-cli) provides the commands, `rusteda.v1` reports, KLayout marker databases and `rustlayout.overlay.v1` overlays.

A Boolean result that needs a fractional DBU vertex returns `geometry.non_integral_vertex`. The layout reader accepts exact orthogonal unit-scale placements, integral array pitches, and even-width orthogonal paths with integer caps. Other transforms and path constructions return coded unverified results. The deck's physical distance thresholds must fit the input DBU grid exactly.

The embedded decks model core geometric and antenna checks from the installed PDK rule tables. IHP rule `M1.d` is minimum metal area. Its contact endcap rule is `M1.c1`, and its Via1 endcap rule is `V1.c1`. SKY130A and GF180MCU D tap coverage entries are screening policies. Foundry signoff coverage remains open for rules and device contexts outside the embedded decks. Imported decks preserve untranslated source lines and reject checking until their diagnostics are resolved.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p rustdrc-cli
cargo test --workspace --release -- --nocapture
```

The release suite runs 108 rule-isolated mutants with clean controls across the three PDKs, oracle checks for representative main and antenna cases, GDSII and OASIS equivalence, RDB loading, resource exhaustion cases, flat and tiled equivalence, thread-count determinism, the one-million-shape array, and the IHP SRAM macro. The oracle cases exercise isolated foundry tables and standard-cell-derived fixtures. Full-chip signoff parity requires broader oracle coverage.

Tests use KLayout 0.30.13 and Magic 8.3.703 as external CLI oracles. Host defaults can be overridden with `RUSTDRC_KLAYOUT`, `RUSTDRC_MAGIC`, `RUSTDRC_IHP_PDK`, `RUSTDRC_SKY_PDK`, and `RUSTDRC_GF_PDK`. The GF180 oracle test stages a temporary copy of the vendor deck and expands Ruby 3 endless method syntax for the host KLayout's Ruby 2.6. Rule predicates and numerical settings are preserved.
