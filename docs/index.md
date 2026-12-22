---
title: RustDRC
description: "Evaluate geometry and antenna rules with weighted halo tiles."
---

# RustDRC

Evaluate geometry and antenna rules with weighted halo tiles. Record the selected rule profile. Native checks cover a subset of the process rules.

## Scope

<!-- facts:RustDRC -->
IHP SG13G2 has 148 standard and 668 maximal checks. The maximal profile shares 666 of 903 literal IDs with the IHP audit at `cc9afba5`. Shared IDs do not establish rule equivalence. SKY130A has 97 native entries and GF180MCU D has 103. GF180MCU D remains a preview for the complete flow.
<!-- /facts:RustDRC -->

## Read the guides

- [CLI guide](cli.md)
- [Architecture](architecture.md)
- [Benchmarks](benchmarks.md)

## Acknowledgments

The project consulted public process rules. KLayout and Magic run as separate executable references. Credit goes to IHP, SkyWater and GlobalFoundries for the process data.
