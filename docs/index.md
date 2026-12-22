---
title: RustDRC — Pure-Rust Hierarchical DRC & Antenna Engine
description: Clean-room pure-Rust GDSII/OASIS Design Rule Checking (DRC), process-order antenna, density, and latch-up engine for IHP SG13G2, SKY130A, and GF180MCU D — 33.4x–44.5x faster than KLayout deep and 53.4x vs Magic on identical GDS (Apple M6, 100% CPU, 0% GPU E2E) with 0 false negatives.
---

# RustDRC

Clean-room, 100% pure-Rust hierarchical and Hilbert-tiled Design Rule Checking (DRC), process-order antenna checking, density, and latch-up verification for GDSII and OASIS layouts across **IHP SG13G2**, **SKY130A**, and **GF180MCU D**.

[All RustEDA modules](https://lab-emi.github.io/RustEDA/) · [Phase 10 Campaign](https://lab-emi.github.io/RustEDA/benchmarks/phase10-pure-rust-campaign/) · [Architecture](architecture.md) · [CLI Reference](cli.md) · [Benchmarks](benchmarks.md)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/rustdrc-banner.svg">
  <img src="assets/rustdrc-banner.gif" alt="RustDRC pipeline: GDSII and OASIS layouts with strict PDK rule decks feed hierarchical master caching, Hilbert halo-tiled scanline booleans, and process-order antenna checking to emit deterministic JSON, KLayout RDB, and RustLayout overlays" width="1200">
</picture>

## Highlights (Apple M6, 12 Cores, Same-Host, 2026-12-22)

| Verification Metric | Compute / GPU | RustDRC | External Oracle | Result |
| --- | --- | ---: | ---: | --- |
| **Full-chip IHP DRC + Antenna + LU** (`sha256` / `picorv32` / `aes`) | **CPU (0% GPU)** | **2.31 / 5.04 / 6.01 s** | KLayout 0.30.13 deep 12T same GDS (`102.6 / 168.6 / 200.7 s`) | **33.4×–44.5× faster** (`27.6×–38.4×` vs OSS GDS), `0/0` confirmed |
| **Full-chip SKY130A DRC + Antenna + LU** (`sha256_core`) | **CPU (0% GPU)** | **1.53 s** | Magic 8.3.703 `drc(full)` + ant + ext same GDS (`81.8 s`) | **53.4× faster** (`66.7×` vs OSS GDS), `0/0` confirmed |
| **3-PDK geometric mutants** (IHP / SKY130A / GF180) | **CPU (0% GPU)** | **108 / 108 caught** | KLayout 0.30.13 & Magic 8.3.703 | **0 missed (`0` FN)** |
| **Process-order antenna** (IHP / SKY130A / GF180 `ANT_TOP`) | **CPU (0% GPU)** | **7.4 / 16.1 / 5.6 ms** | `721 / 928 / 744 ms` | **58×–132× faster**, `0` missed |
| **1M-shape hierarchical layout** | **CPU (0% GPU)** | **122.7 ms** / **23.5 MiB RSS** | Bounded hierarchical cache | **Deterministic 1T–8T** |
| **503k-shape real IHP SRAM** | **CPU (0% GPU)** | **0.396 s** / **246.5 MiB RSS** | Full tiled rule check | **Sub-second full SRAM** |
| **Sliding-window metal density** (`--suite density`) | **CPU / Metal GPU** | Exact-`u64` + `i128` guard | Bit-exact CPU parity | **Opt-in / `--device auto` GPU** |
| **Cross-tool marker outputs** | **CPU / Metal GPU** | `.lyrdb` + `rustlayout.overlay.v1` | KLayout & RustLayout compatible | **Bit-exact SHA-256** |

## When to Use RustDRC

- **Fast in-flow DRC & antenna signoff**: Eliminate the multi-minute KLayout/Magic signoff bottleneck in zero-Python `rusteda flow run --verify native` runs.
- **CI / AI-agent layout regression loops**: Deterministic `rusteda.v1` JSON verdicts (`wall_ms` omitted by default for reproducible hashes) with exact integer DBU markers and explicit resource limits.
- **Visual debugging**: Export `.lyrdb` directly into KLayout or `rustlayout.overlay.v1` directly into `RustLayout` for interactive GPU violation overlays.
