# IHP profile replay

[P2.1 history](p21-history.json) keeps all recorded standard and maximal
attempts, including layouts with violations. The measurements used a modified
source tree. The base revision alone cannot reproduce that executable.
The projection preserves the source and executable digests, recorded flags,
marker identities, discrepancies, exit codes and raw input hashes. Matching
the original marker list tests regression stability. It does not validate
a process against a foundry.

From a clean recursive suite checkout, enter `modules/RustDRC` and prepare
the pinned public layouts in `LAYOUTS` using the
[tapeout manifest](ihp_tapeouts.json). The harness can also fetch them
with `--download`. Choose a new private `OUT` directory outside the module.
The harness checks the layout blob IDs before running. The example uses
the all-suite jobs on one design, on macOS with BSD time.

```sh
export CARGO_TARGET_DIR="$PWD/../../.work/target/RustDRC"
cargo build --locked --release --bin rustdrc
cargo build --locked --release -p rustdrc-hier --example ihp_anatomy
python3 -O benchmarks/project_p21.py --check
for profile in standard maximal
do
  python3 benchmarks/bench_ihp_tapeouts.py --phase p21 --design-dir "$LAYOUTS" \
    --output-dir "$OUT/$profile" --deck-profile "$profile" \
    --design ocdcpro_poc --suite all
  python3 benchmarks/project_p21.py --replay "$OUT/$profile/results.json" \
    > "$OUT/$profile-public.json"
done
```

Omit the design and suite filters to replay the entire profile. Use
`--resume` for an interrupted campaign in the same directory with the
same source, deck and binary. Do not mix profile directories. Review
resource limits before running large layouts. A stopped process or
missing report remains incomplete. Regenerate the historical projection
with `python3 benchmarks/project_p21.py --historical PRIVATE_DIR` where
the two original results files are available.
