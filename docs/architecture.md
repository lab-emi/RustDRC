---
title: RustDRC Architecture
description: Five-crate pure-Rust DRC architecture covering scanline polygon booleans, strict PDK rule decks, clipped halo tiling, and process-order antenna connectivity.
---

# Architecture

`RustDRC` is organized into five clean-room Rust crates (Rust 1.100+, edition 2024, Apache-2.0) reusing `RustLayout`'s exact-DBU layout ingestion (`rustlayout-core`, `rustlayout-gds`):

| Crate | Core Data Structures & Algorithms |
| --- | --- |
| **`rustdrc-geom`** | Exact `i64` DBU rectangle scanline booleans, general polygon arrangements, rectangular Minkowski sizing, connected components, hole extraction, spacing/width/enclosure checks, area density, and shortest Chebyshev in-well tap coverage. |
| **`rustdrc-rules`** | Strict `rustdrc.deck.v1` JSON schema, embedded open-PDK decks (`ihp-sg13g2`, `sky130A`, `gf180mcuD`), nanometers / square nanometers / ppm units, and KLayout `.drc` + Magic `.tech` translators that preserve untranslated lines as coded diagnostics. |
| **`rustdrc-hier`** | Indexed master traversal, clipped halo tiles, exact boundary reconstruction, banded density sweeps and streamed tap selection. |
| **`rustdrc-antenna`** | Incremental process-order layer activation (poly/gate → contact → metal1 → via1 → …) merging Union-Find connected nets per step; supports partial/cumulative metal top area, sidewall area, cut area, and threshold/linear/piecewise-linear diode models with exact rational arithmetic. |
| **`rustdrc-cli`** | Command-line interface (`check`, `import-deck`), deterministic `rusteda.v1` JSON output, exact-decimal-micrometer KLayout `.lyrdb` export, and integer-DBU `rustlayout.overlay.v1` marker export. |

## Working geometry

A region stores in-range rectangles as four `i32` coordinates each. Wider rectangles use an `i64` box. Polygon rings use shared immutable slices. A mixed region carries an order vector so its iteration order is stable. Spatial indexes store 20-byte box and index pairs when coordinates fit, with wider boxes for larger layouts. Region clones share lazy spatial and polygon edge indexes. The arena accounts for their allocated capacities and frees them with its last owner. For normalized Manhattan boundaries, the first vertical crossing to the right of a point determines whether the point is in fill. An upward edge has fill to its left. Half-open vertical spans preserve exact half-DBU queries at vertices. Other boundaries use winding counts.

### Main rules

Each tile transforms its window into master coordinates, queries placement bounds and restricts repetition indices using integer pitch inequalities. A skew array can have different column intervals on different rows. Rectangles intersect the window directly. Axis-aligned cuts of octilinear edges have integer coordinates. Rules with arbitrary-angle inputs evaluate the relevant layers intact.

The scheduler estimates shape counts from master bounds, placement multiplicity and spatial subtree counts. With room in the tile budget it splits cores over 450,000 estimated shapes into four and those over 1.8 million into sixteen. Up to twelve workers take the heaviest remaining core from an atomic queue. Each worker holds one tile cache. Results are assembled in coordinate order before stitching.

Each tile derives full components in its window. Complete interior features can be checked locally. For features crossing a core edge the checker rejoins the clipped pieces and keeps the neighboring shapes required for pair checks. This preserves the complete bounds of both operands. Wide-metal checks measure body width and parallel run length on those complete shapes. Only the required spacing contributes to their search halo. Same-net, hole and end-of-line checks load their dependencies separately.

Boundary reconstruction runs across layers when the sum of their packed buffers, sweep and trace workspaces fits the remaining budget. Otherwise it processes one layer at a time. Large boundaries sort edge events and locate outgoing edges in parallel. Tracing still resolves the turn at each point contact in a fixed order.

Off-grid checks classify each master's own artwork and its descendants. A grid-aligned D4 placement of an aligned subtree can be skipped, including an entire array when both pitches are grid multiples. Other placements check original vertices after transformation so translations can introduce or cancel a grid residue. A clipped component that meets the area threshold proves the full component passes. An undersized piece on the window boundary that could affect the core triggers a complete evaluation of that area rule. Final marker sorting and deduplication remove overlap between local and boundary checks.

### Latch-up and antenna

A single tile extraction normalizes each common mask once and evaluates the dependency graph for all requested layers. In a hierarchical all-suite run this batch covers latch-up inputs and the antenna process prefix of seed and poly steps. The latch-up solver releases its geometry before antenna connectivity starts.

A tap source intersects the union of contacts exactly when it intersects an original contact. A single stream per contact mask marks all corresponding tap sources, then each core checks reachability in the well with a halo of the path limit plus one DBU. A path within the limit cannot leave that window. Uncovered material is rejoined before emitting markers.

After the shared prefix, antenna evaluation loads one process layer at a time. For a normalized union of rectangles, any residual contact between distinct shells is a corner. A parallel sweep matches right edges to left edges at the same X coordinate. Cross-layer rectangle pairs use closed-box intersection. Compact Union-Find labels merge the nets and retire each predecessor after its last use. Block prefix sums remap surviving roots in a deterministic order. Gate markers, component charges and ratio histories survive the retirement of their source geometry. The CLI shares parsed masters across suites and releases suite-specific geometry between checks.

## Determinism & Safety Guarantees

- **Exact coordinates & rational measurements**: Geometry uses exact integer DBU; antenna ratios and rule comparisons store exact rational numerators/denominators (with exact square-root terms for angled sidewalls).
- **Hard resource budgets**: Default caps (`256 MiB` input, `4,000,000` expanded shapes, `250,000` violations, `131,072` tiles, `768 MiB` allocation budget) prevent runaway memory on hostile or corrupted layouts and return coded `unverified` JSON (exit code `2`) on exhaustion.
- **Bit-exact parallelism**: Thread-independent tile reduction and deterministic sorting guarantee byte-identical JSON, `.lyrdb`, and overlay files across `1 / 2 / 4 / 8` threads and `--flat` mode.
