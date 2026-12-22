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
  [--deck-profile standard|maximal | --deck <custom-deck.json>] \
  [--full-chip] [--flat | --tile-dbu <DBU>] \
  [--out-rdb <markers.lyrdb>] \
  [--out-overlay <overlay.json>] \
  [--json] [--timing]
```

(`--gds` is accepted as an alias for `--layout`; `--pdk` accepts case-insensitive short aliases `ihp`/`sg13g2`, `sky130`, `gf180`. Repeatable `--suite-out <suite>=<path>` evaluates multiple suites—such as `main`, `antenna`, and `latchup`—in sequence from one set of parsed masters, writing each suite's standalone JSON report atomically.)

### IHP SG13G2 deck profiles

Omitting `--deck-profile` selects `standard`. Use `--deck-profile maximal` with `--pdk ihp` to opt into the expanded checks. Other PDKs retain their existing defaults and reject `maximal`. To supply a JSON deck, use `--deck` on its own.

| Profile | Main | Antenna | Density | Latch-up | All |
| --- | ---: | ---: | ---: | ---: | ---: |
| Standard | 103 | 28 | 15 | 2 | 148 |
| Maximal | 607 | 29 | 30 | 2 | 668 |

The [maximal deck](../fixtures/pdk/ihp-sg13g2-maximal-drc-deck.json) was checked against the Apache-2.0 IHP open PDK at revision `cc9afba57e0ec1b5ba77e6bbb638ba9dbe5866b8`. The PDK tables, layer numbers, rule identifiers and numeric thresholds are reference data. Evaluation uses the native Rust geometry engine. Run `cargo test --release -p rustdrc-cli --test maximal` with the pinned PDK and KLayout available to exercise the synthetic fixtures. The tests use `RUSTDRC_IHP_PDK` and `RUSTDRC_KLAYOUT` when set.

Expanding the official output categories across the main tables, antenna, density and supplemental maximal runset yields 903 distinct IDs. The maximal profile shares 666 of them and adds `NW.b.same_net` and `NBL.b.same_net`. There are 237 unmatched IDs. Shared names alone cannot establish that the masks, configuration switches, exceptions or marker multiplicities coincide.

- **Artwork.** The 210 angle, 161 grid and 11 forbidden-layer checks follow the PDK mask lists. The maximal profile excludes qualifying circular polygons from grid and angle checks. It evaluates individual input polygons before merging instances. Adjacent polygons, circles overlapping other material and corners created by a union may therefore differ from merged KLayout geometry. A forbidden-layer marker identifies the source shape.
- **Dimensions and coverage.** The maximal profile tests cut bounding dimensions, distinguishes square contacts from bars and subtracts seal material. A cut with two wrong dimensions produces a single native marker. The generic maximum-width predicate measures the long side of the bounding box. Slit edge limits use squared Euclidean lengths. Pad recognition accepts exact octilinear octagons where allowed. The official octagon test also admits near-diagonal edges in a half-degree band.
- **Density and connectivity.** Metal area accounts for filler and slit subtraction. Windows use the layout extent and clip at its edges. The PDK can choose a different boundary from prBoundary or EdgeSeal and gate small windows and optional checks. Boundary sanity markers and the seven slit density checks remain absent. The process-order antenna checks retain the standard cumulative ratio model. `Ant.i` adds a substrate diode restriction. Connected-diode minimum area (`Ant.g`) and text-qualified isolation exceptions (`Ant.h`) remain open.
- **Specialized checks.** Device recognition, RF and text-dependent exceptions such as the NPN Via1 exemption, sealring connectivity, pad stack variants, large cut arrays, some slit and filler qualifications, and full latch-up derivations still require the official runsets. The native profiles are screening tools. Use the official configured runsets for signoff.

### Resource Budget Flags

| Flag | Default | Purpose |
| --- | ---: | --- |
| `--max-input-bytes` | `256 MiB` | Rejects oversized GDSII/OASIS inputs before parsing |
| `--max-shapes` | `4,000,000` | Caps total expanded shapes |
| `--max-violations` | `250,000` | Bounds violation marker emission |
| `--max-tiles` | `131,072` | Caps the number of core tiles in a grid |
| `--max-memory-bytes` | `768 MiB` | Bounds geometry and evaluation allocations |

Use `--full-chip` for trusted layouts. It raises the input limit to 2 GiB, the expanded-shape limit to 250 million and the work budget to 24 GiB. Explicit limits take precedence. The allocation checks estimate working storage. Peak process memory also depends on the allocator, runtime and input reader.

With `--timing`, the hierarchy section reports the grid size, distinct occupied tiles and maximum extraction size. Durations overlap when rules run in parallel or a stage invokes another stage.

For tiled main checks, `timing.stages.main_tiles_ms` measures elapsed time across the tile workers. `main_replay_ms` covers boundary reconstruction and checks on the restored geometry. The nested timers `main_stitch_ms`, `main_cut_replay_ms` and `main_local_replay_ms` measure layer reconstruction, restored cut checks and local rule replay. These durations sum over tile groups. The separate `main_artwork_ms` timer covers master-based angle and forbidden-mask evaluation.

Antenna runs with `--timing` also report `timing.antenna_steps` in process order. Each record contains `name`, normalized `shapes`, and three elapsed durations in milliseconds. `load_ms` covers loading a layer or retrieving its prepared geometry. `connect_ms` includes label setup, indexes and connections. `eval_ms` includes charge accumulation, rule evaluation and compaction.

The prefix preparation time appears once in `timing.stages.shared_feol_ms` for hierarchical `--suite all` runs with latch-up, or in `antenna_feol_ms` for standalone antenna runs. The latter is included in `antenna_ms`. The shared stage is measured separately. Timing fields are omitted unless requested.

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
