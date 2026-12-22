<p align="center">
  <img src="docs/assets/rustdrc-wordmark.svg" alt="RustDRC" width="360">
</p>

# RustDRC

Layout rule checks, implemented in Rust. Evaluate geometry and antenna rules with weighted halo tiles.

[Documentation](docs/index.md) · [RustEDA](https://github.com/lab-emi/RustEDA) · [License](LICENSE)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/rustdrc-banner.svg">
  <img src="docs/assets/rustdrc-banner.gif" alt="RustDRC workflow for layout rule checks" width="1200">
</picture>

## Scope

<!-- facts:RustDRC -->
IHP SG13G2 has 148 standard and 668 maximal checks. The maximal profile shares 666 of 903 literal IDs with the IHP audit at `cc9afba5`. Shared IDs do not establish rule equivalence. SKY130A has 97 native entries and GF180MCU D has 103. GF180MCU D remains a preview for the complete flow.
<!-- /facts:RustDRC -->

Record the selected rule profile. Native checks cover a subset of the process rules.

## Quick start

Build the command-line tool from a recursive checkout and inspect its
supported options before selecting a backend or process.

```sh
cargo build --locked --release --bin rustdrc
target/release/rustdrc --help
```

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

## Documentation

- [CLI guide](docs/cli.md)
- [Architecture](docs/architecture.md)
- [Benchmarks](docs/benchmarks.md)

## Acknowledgments

The project consulted public process rules. KLayout and Magic run as separate executable references. Credit goes to IHP, SkyWater and GlobalFoundries for the process data.

## License

See the [Apache license](LICENSE), [project notice](NOTICE) and
[third-party notices](THIRD_PARTY_NOTICES.md).
