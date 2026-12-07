---
title: RustDRC — Pure-Rust Hierarchical DRC & Antenna Engine
description: Clean-room pure-Rust GDSII/OASIS Design Rule Checking (DRC), process-order antenna, density, and latch-up engine for IHP SG13G2, SKY130A, and GF180MCU D — 36.7x–51.2x faster than KLayout and Magic on full chips with 0 false negatives.
---

# RustDRC

Clean-room, 100% pure-Rust hierarchical and Hilbert-tiled Design Rule Checking (DRC), process-order antenna checking, density, and latch-up verification for GDSII and OASIS layouts across **IHP SG13G2**, **SKY130A**, and **GF180MCU D**.

[All RustEDA modules](https://lab-emi.github.io/RustEDA/) · [Phase 10 Campaign](https://lab-emi.github.io/RustEDA/benchmarks/phase10-pure-rust-campaign/) · [Architecture](architecture.md) · [CLI Reference](cli.md) · [Benchmarks](benchmarks.md)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/rustdrc-banner.svg">
  <img src="assets/rustdrc-banner.gif" alt="RustDRC pipeline: GDSII and OASIS layouts with strict PDK rule decks feed hierarchical master caching, Hilbert halo-tiled scanline booleans, and process-order antenna checking to emit deterministic JSON, KLayout RDB, and RustLayout overlays" width="1200">
</picture>

## Highlights

| Verification Metric | RustDRC | External Oracle | Result |
| --- | ---: | ---: | --- |
| **Full-chip IHP DRC + Antenna + LU** (`sha256` / `picorv32` / `aes`) | **2.42 / 4.40 / 5.33 s** | KLayout 0.30.13 (`101.9 / 169.7 / 195.4 s`) | **36.7×–42.1× faster**, `0` vs `0` |
| **Full-chip SKY130A DRC + Antenna + LU** (`sha256_core`) | **1.66 s** | Magic 8.3.703 (`85.07 s`) | **51.2× faster**, `0` vs `0` |
| **3-PDK geometric mutants** (IHP / SKY130A / GF180) | **108 / 108 caught** | KLayout 0.30.13 & Magic 8.3.703 | **0 missed (`0` FN)** |
| **Process-order antenna** (IHP / SKY130A / GF180) | **3.0 / 7.5 / 5.4 ms** | `685 / 815 / 700 ms` | **109×–229× faster**, `0` missed |
| **1M-shape hierarchical layout** | **20.4 ms** / **19.1 MiB RSS** | Bounded hierarchical cache | **Deterministic 1T–8T** |
| **503k-shape real IHP SRAM** | **10.72 s** / **198.4 MiB RSS** | Full tiled rule check | **< 200 MiB RSS** |
| **Cross-tool marker outputs** | `.lyrdb` + `rustlayout.overlay.v1` | KLayout & RustLayout compatible | **Bit-exact SHA-256** |

## When to Use RustDRC

- **Fast in-flow DRC & antenna signoff**: Eliminate the multi-minute KLayout/Magic signoff bottleneck in zero-Python `rusteda flow run --verify native` runs.
- **CI / AI-agent layout regression loops**: Deterministic `rusteda.v1` JSON verdicts (`wall_ms` omitted by default for reproducible hashes) with exact integer DBU markers and explicit resource limits.
- **Visual debugging**: Export `.lyrdb` directly into KLayout or `rustlayout.overlay.v1` directly into `RustLayout` for interactive GPU violation overlays.
