# RustDRC third-party notices

Project code is covered by the [Apache License 2.0](LICENSES/Apache-2.0.txt).
Retain [NOTICE](NOTICE) and all applicable upstream notices with copies.
Dependencies and external inputs keep their own terms.

## Rule definitions and test layouts

[The rule index](third-party/deck-rules.csv) identifies each project rule by
deck, ordinal, local ID, suite, check and definition digest. The digest covers
the rule object serialized as sorted compact UTF-8 JSON. The file revision
identifies the inspected project definition. The IHP lookup follows the
[identifier audit](docs/cli.md). Two same-net extensions have project-specific
IDs. SKY130 and GF180 lookup keys are local until their source revisions can
be verified. Root licensing is recorded separately from permission for the
individual inputs. A local identifier
can combine or split requirements. Consult the corresponding process manual
before inferring coverage. The project code uses Apache-2.0. Any rule whose
source mapping is still open stays outside downloadable deck packages.

Compare the IHP [audit snapshot](https://github.com/IHP-GmbH/IHP-Open-PDK/tree/cc9afba57e0ec1b5ba77e6bbb638ba9dbe5866b8)
with the installer revision `5cccb161` before using its results for another
installation. Other references are the [SkyWater SKY130 PDK](https://github.com/google/skywater-pdk)
and [GlobalFoundries GF180MCU PDK](https://github.com/google/gf180mcu-pdk).
The three projects publish Apache-2.0 root licenses. Follow additional
notices attached to each file.

[Six layout records](benchmarks/ihp_tapeouts.json) pin external data. See
[design credits](third-party/layouts.md) for the corresponding submissions.
No permission to package a physical design is inferred from its availability.
KLayout and Magic run as separate reference tools.
