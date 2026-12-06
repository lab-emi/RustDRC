---
title: RustDRC Benchmarks & Oracle Parity
description: Receipt-backed RustDRC mutant coverage, KLayout and Magic antenna speedups, 1M-shape scaling, and bit-exact determinism across IHP SG13G2, SKY130A, and GF180MCU D.
---

# Benchmarks & Oracle Parity

All measurements below come from live black-box cross-checks against **KLayout 0.30.13** and **Magic 8.3.703** recorded in the RustEDA Phase 7 & Phase 10 oracle receipts ([Phase 10 Campaign](https://lab-emi.github.io/RustEDA/benchmarks/phase10-pure-rust-campaign/)).

## 1. 108-Mutant Cross-PDK Geometric Suite

| Open PDK | Planted Mutants Caught | Clean Controls (0 FP) | Missed vs KLayout / Magic |
| --- | ---: | ---: | ---: |
| **IHP SG13G2** | **36 / 36** | 36 / 36 | **0** |
| **SKY130A** | **36 / 36** | 36 / 36 | **0** |
| **GF180MCU D** | **36 / 36** | 36 / 36 | **0** |
| **Total** | **108 / 108** | **108 / 108** | **0 false negatives** |

## 2. Process-Order Antenna Oracle Speed & Parity

| Open PDK | External Oracle | Oracle Violations / Time | RustDRC Violations / Time | Speedup | Missed |
| --- | --- | ---: | ---: | ---: | ---: |
| **IHP SG13G2** | KLayout 0.30.13 | 14 / `685.2 ms` | **14 / `3.0 ms`** | **229×** | **0** |
| **SKY130A** | Magic 8.3.703 | 1 / `815.1 ms` | **2 / `7.5 ms`** | **109×** | **0** |
| **GF180MCU D** | KLayout 0.30.13 | 3 / `700.4 ms` | **3 / `5.4 ms`** | **131×** | **0** |

## 3. Scale, Memory & Bit-Exact Determinism

| Benchmark | Wall Time | Peak RSS | Determinism (`1T / 2T / 4T / 8T / --flat`) |
| --- | ---: | ---: | --- |
| **1,000,000-shape hierarchy** | **20.4 ms** | **19.1 MiB** | Bit-exact |
| **Real 503k-shape IHP SRAM** | **10.72 s** | **198.4 MiB** | Bit-exact JSON, `.lyrdb`, overlay SHA-256 |
| **Phase 10 3-PDK live campaign** (`15` SV-2017 chips) | In-flow native | `≤ 248 MiB` flow RSS | **0 false negatives** vs KLayout (`10/10`) & Magic (`9/9`) |
