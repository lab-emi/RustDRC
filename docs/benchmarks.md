---
title: RustDRC Benchmarks & Oracle Parity
description: Same-host Apple M6 RustDRC full-chip speedups vs KLayout deep and Magic, 108/108 mutant coverage, antenna speedups, 1M-shape scaling, and explicit CPU vs Metal GPU disclosure.
---

# Benchmarks & Oracle Parity

All measurements below come from live same-host black-box cross-checks against **KLayout 0.30.13** (`run_mode=deep`, `no_recommended=true`, `12` threads) and **Magic 8.3.703** (`-rcfile sky130A.magicrc`, `drc(full)`) on **Apple M6** (`12` logical cores, `32 GiB` UMA, `macOS 27.3 arm64`, 2026-12-22), recorded in the [Apple M6 Same-Host Multi-Design Benchmark](https://lab-emi.github.io/RustEDA/benchmarks/multi-design/) and [Phase 10 Campaign](https://lab-emi.github.io/RustEDA/benchmarks/phase10-pure-rust-campaign/).

**GPU disclosure**: All full-chip geometric DRC, antenna, and latch-up runs execute **100% on CPU (`0% GPU`)**. Only `--suite density` supports Apple M6 Metal exact-`u64` sliding-window evaluation under `--device auto` / `--device metal`.

## 0. Full-Chip Routed GDSII Signoff Speed (Same-Host Apple M6, 12T, 0% GPU, 2026-12-22)

Using single-parse multi-suite fusion (`--suite-out main=... --suite-out antenna=... --suite-out latchup=...`) and Rayon-parallel antenna/scanline evaluation, `RustDRC` verifies complete routed chips **33.4×–44.5× faster** than KLayout 0.30.13 `run_mode=deep` on the exact same GDS (`27.6×–38.4×` vs OSS GDS) and **53.4× faster** than Magic 8.3.703 on the exact same GDS (`66.7×` vs OSS GDS; note KLayout's full IHP deck runs 306 total geometric/device checks vs RustDRC's 103 core rules):

| Full-Chip Routed GDSII | PDK | Compute / GPU | RustDRC Fused (`main`+`ant`+`LU`) | External Oracle on Same GDS (OSS GDS) | Speedup (Same GDS / vs OSS) | External Confirmation on RustEDA GDS |
| --- | --- | --- | ---: | ---: | ---: | :---: |
| **`ihp_sha256_core`** (10.7k non-filler cells) | `ihp-sg13g2` | **CPU (0% GPU)** | **2.31 s** | KLayout deep 12T: `102.6 s` (`88.7 s`) | **44.5×** (`38.4×`) | **0 main / 0 ant** |
| **`ihp_picorv32_top`** (16.6k non-filler cells) | `ihp-sg13g2` | **CPU (0% GPU)** | **5.04 s** | KLayout deep 12T: `168.6 s` (`138.8 s`) | **33.5×** (`27.6×`) | **0 main / 0 ant** |
| **`ihp_aes_core`** (19.8k non-filler cells) | `ihp-sg13g2` | **CPU (0% GPU)** | **6.01 s** | KLayout deep 12T: `200.7 s` (`190.5 s`) | **33.4×** (`31.7×`) | **0 main / 0 ant** |
| **`sky130_sha256_core`** (15.8k non-filler cells) | `sky130A` | **CPU (0% GPU)** | **1.53 s** | Magic `drc(full)`+ant+ext: `81.8 s` (`102.1 s`) | **53.4×** (`66.7×`) | **0 main / 0 ant** |

## 1. 108-Mutant Cross-PDK Geometric Suite (`CPU, 0% GPU`)

| Open PDK | Planted Mutants Caught | Clean Controls (0 FP) | Missed vs KLayout / Magic |
| --- | ---: | ---: | ---: |
| **IHP SG13G2** | **36 / 36** | 36 / 36 | **0** |
| **SKY130A** | **36 / 36** | 36 / 36 | **0** |
| **GF180MCU D** | **36 / 36** | 36 / 36 | **0** |
| **Total** | **108 / 108** | **108 / 108** | **0 false negatives** |

## 2. Process-Order Antenna Oracle Speed & Parity (`CPU, 0% GPU`, Inverter-Antenna Fixtures)

| Open PDK | External Oracle | Oracle Violations / Time | RustDRC Violations / Time | Speedup | Missed |
| --- | --- | ---: | ---: | ---: | ---: |
| **IHP SG13G2** (`ANT_TOP`) | KLayout 0.30.13 | 14 / `721.5 ms` | **14 / `7.4 ms`** | **97×** | **0** |
| **SKY130A** (`ANT_TOP`) | Magic 8.3.703 | 1 / `927.7 ms` | **2 / `16.1 ms`** | **58×** | **0** |
| **GF180MCU D** (`ANT_TOP`) | KLayout 0.30.13 | 3 / `744.2 ms` | **3 / `5.6 ms`** | **132×** | **0** |

## 3. Scale, Memory & Bit-Exact Determinism

| Benchmark | Compute / GPU | Wall Time | Peak RSS | Determinism (`1T / 2T / 4T / 8T / --flat`) |
| --- | --- | ---: | ---: | --- |
| **1,000,000-shape hierarchy** | **CPU (0% GPU)** | **122.7 ms** | **23.5 MiB** | Bit-exact |
| **Real 503,330-shape IHP SRAM** | **CPU (0% GPU)** | **0.396 s** | **246.5 MiB** | Bit-exact JSON, `.lyrdb`, overlay SHA-256 (`0` viol.) |
| **Sliding-window density (`--suite density`)** | **CPU / Metal GPU** | Exact-`u64` + `i128` guard | — | Bit-exact CPU vs Metal parity |
| **Phase 10 3-PDK live campaign** (`15` SV-2017 chips) | **CPU (0% GPU)** | In-flow native | `≤ 248 MiB` flow RSS | **0 false negatives** vs KLayout (`10/10`) & Magic (`9/9`) |
