---
title: RustDRC Architecture
description: Five-crate pure-Rust DRC architecture covering scanline polygon booleans, strict PDK rule decks, Hilbert halo tiling, and process-order antenna connectivity.
---

# Architecture

`RustDRC` is organized into five clean-room Rust crates (Rust 1.100+, edition 2024, Apache-2.0) reusing `RustLayout`'s exact-DBU layout ingestion (`rustlayout-core`, `rustlayout-gds`):

| Crate | Core Data Structures & Algorithms |
| --- | --- |
| **`rustdrc-geom`** | Exact `i64` DBU rectangle scanline booleans, general polygon arrangements, rectangular Minkowski sizing, connected components, hole extraction, spacing/width/enclosure checks, area density, and shortest Chebyshev in-well tap coverage. |
| **`rustdrc-rules`** | Strict `rustdrc.deck.v1` JSON schema, embedded open-PDK decks (`ihp-sg13g2`, `sky130A`, `gf180mcuD`), nanometers / square nanometers / ppm units, and KLayout `.drc` + Magic `.tech` translators that preserve untranslated lines as coded diagnostics. |
| **`rustdrc-hier`** | Master-cell isolation analysis with orientation + manufacturing-grid-phase caching; remaining flattened/interacting geometry claims overlapping halo tiles dispatched in Hilbert curve order with complete-shape ownership and bounded memory budgets. |
| **`rustdrc-antenna`** | Incremental process-order layer activation (poly/gate → contact → metal1 → via1 → …) merging Union-Find connected nets per step; supports partial/cumulative metal top area, sidewall area, cut area, and threshold/linear/piecewise-linear diode models with exact rational arithmetic. |
| **`rustdrc-cli`** | Command-line interface (`check`, `import-deck`), deterministic `rusteda.v1` JSON output, exact-decimal-micrometer KLayout `.lyrdb` export, and integer-DBU `rustlayout.overlay.v1` marker export. |

## Determinism & Safety Guarantees

- **Exact coordinates & rational measurements**: Geometry uses exact integer DBU; antenna ratios and rule comparisons store exact rational numerators/denominators (with exact square-root terms for angled sidewalls).
- **Hard resource budgets**: Default caps (`256 MiB` input, `4,000,000` expanded shapes, `250,000` violations, `131,072` tiles, `768 MiB` allocation budget) prevent runaway memory on hostile or corrupted layouts and return coded `unverified` JSON (exit code `2`) on exhaustion.
- **Bit-exact parallelism**: Thread-independent tile reduction and deterministic sorting guarantee byte-identical JSON, `.lyrdb`, and overlay files across `1 / 2 / 4 / 8` threads and `--flat` mode.
