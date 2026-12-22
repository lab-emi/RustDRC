#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Path-free historical P2.1 evidence and current profile replays. Source files stay private."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re

from bench_ihp_tapeouts import DECKS, HERE, MANIFEST, digest, cases

FIELDS = """design suite flags exit_code wall_s user_s sys_s peak_rss_bytes peak_footprint_bytes
            stop timeout_s status dbu_pm total_violations violations_sha256 rules_evaluated
            expanded_shapes rule_counts binary_sha256""".split()


def need(condition, reason):
    if not condition:
        raise ValueError(reason)


def historical(folder, name, size):
    path = folder / f"p21_{name}_results.json"
    r = json.loads(path.read_bytes())
    need(r["schema"] == f"rustdrc.ihp.p21.{name}.v1" and r["complete"] is True
         and r["deck_profile"] == name and r["deck_sha256"] == digest(DECKS[name])
         and r["git"]["unstaged"] and r["stop"] is None, "profile or provenance")
    rows = r["optimized"]
    need(len(rows) == size and Counter(map(tuple, r["plan"])) ==
         Counter((x["design"], x["case"]) for x in rows), "case inventory")
    for x in rows:
        need(x["flags"][:2] == ["--deck-profile", name] and x["binary_sha256"] == r["binary_sha256"]
             and x["stop"] is None and (x["status"], x["exit_code"]) in {("clean", 0), ("violations", 1)}
             and x["total_violations"] == sum(x["rule_counts"].values()), "invalid P2.1 result")
    return dict(raw_sha256=digest(path), reference_sha256=r["reference_sha256"],
                deck_sha256=r["deck_sha256"], binary_sha256=r["binary_sha256"],
                tracked_base=r["git"]["RustDRC"], uncommitted_files=r["git"]["unstaged"],
                source_files=r["source_sha256"], host=r["host"], rules_by_suite=r["rules_by_suite"],
                layouts={k:r["designs"][k]["sha256"] for k in MANIFEST},
                rows=[{k:x[k] for k in [*FIELDS, "case", "reference_match"]} for x in rows])


def replay(path):
    r = json.loads(path.read_bytes())
    profile, source = r["deck_profile"], r["source"]
    history = HERE / "p21-history.json"
    need(source["phase"] == "p21" and source["clean"] is True and source["commit"] == r["git"]["RustDRC"]
         and source["history_sha256"] == digest(history) and r["deck_sha256"] == digest(DECKS[profile]),
         "unknown replay inputs")
    previous = json.loads(history.read_bytes())["profiles"][profile]
    evidence = []
    for x in r["optimized"]:
        need(x["deck_profile"] == profile and x["binary_sha256"] == r["binaries"]["optimized"]["sha256"]
             and r["designs"][x["design"]]["sha256"] == previous["layouts"][x["design"]], "unmatched replay")
        original = [row for row in previous["rows"] if all(row[k] == x[k] for k in ("flags","suite","design"))]
        need(len(original) == 1, "unknown case")
        item = {k:x.get(k) for k in [*FIELDS, "stdout_sha256", "stderr_sha256"]}
        item["case"] = original[0]["case"]
        item["matched"] = {k:x.get(k) == original[0][k] for k in
                           ("exit_code","status","total_violations","violations_sha256","rule_counts","rules_evaluated")}
        evidence.append(item)
    need(evidence, "no attempts")
    return dict(schema="rustdrc.ihp.p21.replay.v1", profile=profile, source=source,
                git=r["git"], host=r["host"], deck_sha256=r["deck_sha256"], raw_sha256=digest(path),
                layouts={k:v["sha256"] for k,v in r["designs"].items()}, rows=evidence)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--historical", type=Path)
    group.add_argument("--replay", type=Path)
    group.add_argument("--check", action="store_true")
    args = parser.parse_args()
    sizes = dict(standard=44, maximal=6)
    if args.check:
        doc = json.loads((HERE / "p21-history.json").read_bytes())
        need(doc["clean"] is False and set(doc["profiles"]) == set(sizes), "historical scope")
        for name, count in sizes.items():
            items = list(cases("p21", MANIFEST, name))
            need(len(items) == count and doc["profiles"][name]["deck_sha256"] == digest(DECKS[name]),
                 "case count or profile mismatch")
        return
    if args.historical:
        data = dict(schema="rustdrc.ihp.p21.history.v1", clean=False,
                    profiles={k:historical(args.historical,k,n) for k,n in sizes.items()})
    else:
        data = replay(args.replay)
    text = json.dumps(data, allow_nan=False, sort_keys=True, indent=2)
    need(not re.search(r"(?i)/(?:users|home|tmp|private|var|mnt)/|file://|[a-z]:\\", text), "private path")
    print(text)


if __name__ == "__main__":
    main()
