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

## What it does

RustDRC checks layout geometry against selected rule definitions. Start with one
cell to investigate a spacing marker or use the hierarchy to screen a larger design.
Weighted halo tiling gives each region the neighboring geometry needed for local
checks. The output identifies the rule and marker location for review in a layout
viewer.

## Try it

This workspace needs RustLayout and RustRCX in the same parent directory. Use a
recursive [RustEDA checkout](https://github.com/lab-emi/RustEDA) for matching
revisions and enter `modules/RustDRC`. This command builds the CLI and shows the
available inputs without installing a PDK.

```console
$ cargo run --locked --release --bin rustdrc -- check --help
```

Inspect `--deck-profile` and the available suites. Start with the standard IHP
profile. Select `maximal` explicitly when you need the expanded checks. Record the
choice with every export. The [profile guide](docs/cli.md#ihp-sg13g2-deck-profiles)
explains the differences.

## Use it with other tools

Read GDSII or OASIS. Preserve the top cell, database unit, layer map and hierarchy
when opening the same layout in KLayout or Magic. Compare markers after mapping rule
identifiers and coordinates. Count a marker near a tile edge once and inspect the
neighboring shapes before drawing conclusions.

## How it is checked

Tests inject defects into otherwise valid geometry and check the reported markers.
Compare tiled and flat evaluation on small layouts. For a disagreement with a
process deck, retain the input digest, exact runset revision and minimum geometry
that still triggers it. See the [rule index](third-party/deck-rules.csv).

See the [CLI guide](docs/cli.md) for details.

## Results

<!-- facts:RustDRC -->
IHP SG13G2 has 148 standard and 668 maximal checks. The maximal profile shares 666 of 903 literal IDs with the IHP audit at `cc9afba5`. Shared IDs do not establish rule equivalence. SKY130A has 97 native entries and GF180MCU D has 103. GF180MCU D remains a preview for the complete flow.
<!-- /facts:RustDRC -->

## Limits

The native profiles cover part of each process. Resource exhaustion or unsupported
geometry can leave a region unverified. Treat absent counts as missing data. Use
`--full-chip` only for trusted layouts on a large-memory host. A work estimate does
not bound process memory.

## Acknowledgements

The project consulted public process rules. KLayout and Magic run as separate executable references. Credit goes to IHP, SkyWater and GlobalFoundries for the process data.

## Contribute and license

Include database units, the selected profile, affected rule and a small
redistributable failing layout. Sign off contributions with `git commit -s`. See the
[Apache license](LICENSE), [project notice](NOTICE) and [third-party
notices](THIRD_PARTY_NOTICES.md).
