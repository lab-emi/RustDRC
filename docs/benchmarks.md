# Checking a rule profile

IHP SG13G2 has 148 standard and 668 maximal checks. The maximal profile shares 666 of 903 literal IDs with the IHP audit at `cc9afba5`. Matching IDs alone cannot establish rule equivalence. SKY130A has 97 native entries and GF180MCU D has 103. GF180MCU D remains a preview for the complete flow.

The checker partitions layout geometry into weighted tiles and considers
a halo around each tile. Record the profile, rule suites and layout hash
before comparing against a KLayout or Magic run. The two profile choices
and their limitations are described in [the CLI guide](cli.md).

## Planted fault experiment

The historical geometric suite paired each injected fault with a clean
control. A detected fault answers a question about the rule exercised on
that fixture. Coverage on an arbitrary submitted layout remains unknown.

| Open PDK | Planted Mutants Caught | Clean Controls (0 FP) | Missed vs KLayout / Magic |
| --- | ---: | ---: | ---: |
| **IHP SG13G2** | **36 / 36** | 36 / 36 | **0** |
| **SKY130A** | **36 / 36** | 36 / 36 | **0** |
| **GF180MCU D** | **36 / 36** | 36 / 36 | **0** |
| **Total** | **108 / 108** | **108 / 108** | **0 missed planted faults** |


## Real layouts

The [benchmark manifest](../benchmarks/ihp_tapeouts.json) pins six inputs.
See [submission credits and limits](../third-party/layouts.md). Measure
the named suite and compare findings by rule and geometry. Timings for
different rule sets are not directly comparable.
