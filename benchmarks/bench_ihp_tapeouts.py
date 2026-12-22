#!/usr/bin/env python3
"""Measure exact public IHP tapeouts on macOS. Run from the RustDRC workspace.

    export CARGO_TARGET_DIR="$PWD/../../.work/target/RustDRC"
    cargo build --release --bin rustdrc
    cargo build --release -p rustdrc-hier --example ihp_anatomy
    python3 benchmarks/bench_ihp_tapeouts.py --download --phase catalog
    python3 benchmarks/bench_ihp_tapeouts.py --phase baseline --binary <original>
    python3 benchmarks/bench_ihp_tapeouts.py --phase calibration --pdk-dir <tech/drc>
    python3 benchmarks/bench_ihp_tapeouts.py --phase run
    python3 benchmarks/bench_ihp_tapeouts.py --phase p21 --deck-profile maximal --output-dir NEW_DIR --design-dir LAYOUTS

To reproduce the 32 GiB host campaign, replace the last command with these
two calls. The expanded 02_tt_ihp0p2 flat estimate needs more than 24 GiB.

    python3 benchmarks/bench_ihp_tapeouts.py --resume --design 02_tt_ihp0p2 --max-memory-bytes 27917287424
    python3 benchmarks/bench_ihp_tapeouts.py --resume --design 06_tt_ihp25a --design fortalesa_chip_final --design ocdcpro_poc --design TTIHP25b --design TTIHP25b_oas

The default work directory is outside the module. Each invocation verifies
inputs and appends to results.json. Use a fresh output directory for a new
campaign. --max-memory-bytes N overrides the trusted-layout work budget for
selected cases only. All times include process startup. Diagnostics, partial profiles
and resource stops are data, never completed check times.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import signal
import struct
import subprocess
import tempfile
import time
import zipfile
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
MODULE = HERE.parent
ROOT = MODULE.parent.parent
WORK = ROOT / ".work/bench-runs/ihp_davinci_bench"
RELEASE = (
    Path(os.environ.get("CARGO_TARGET_DIR", ROOT / ".work/target/RustDRC")) / "release"
)
MANIFEST = json.loads((HERE / "ihp_tapeouts.json").read_text())
DECKS = {p: MODULE / "fixtures/pdk" / f"ihp-sg13g2-{suffix}drc-deck.json"
         for p, suffix in (("standard", ""), ("maximal", "maximal-"))}
CHART = {
    "source": "Supplied cross-host chart. No assertion of deck, hardware, switch or design revision equivalence.",
    "klayout_version": "0.30.9",
    "davinci_version": "1.3.1",
    "minutes": {
        "06_tt_ihp25a": {
            "klayout": None,
            "klayout_strict_lower_bound": 720,
            "davinci": 29.8,
        },
        "TTIHP25b": {"klayout": 114, "davinci": 6.8},
        "02_tt_ihp0p2": {"klayout": 114, "davinci": 12.5},
        "fortalesa_chip_final": {"klayout": 85.4, "davinci": 16.3},
        "ocdcpro_poc": {"klayout": 35.7, "davinci": 3.0},
    },
}


def atomic(path, data):
    tmp = path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(data, indent=2, allow_nan=False) + "\n")
    tmp.replace(path)


def command(*args, cwd=MODULE):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1048576), b""):
            h.update(chunk)
    return h.hexdigest()


def blob(path):
    digest = hashlib.sha1(f"blob {path.stat().st_size}\0".encode())
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1048576), b""):
            digest.update(chunk)
    return digest.hexdigest()


def layout_file(folder, entry, download):
    layout = folder / entry["filename"]
    if layout.is_file() and blob(layout) == entry["git_blob"]:
        return layout
    if not download:
        raise ValueError(
            f"{layout} is absent or not the pinned layout. Use --download."
        )
    folder.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=folder) as temp:
        for filename, size, git_id in entry["volumes"]:
            part = folder / filename
            if part.is_file() and part.stat().st_size == size and blob(part) == git_id:
                continue
            base = "https://raw.githubusercontent.com/IHP-GmbH"
            url = f"{base}/{entry['repo']}/{entry['revision']}/{Path(entry['path']).parent}/{filename}"
            tmp = Path(temp) / filename
            subprocess.run(
                ["curl", "-fLsS", "--retry", "3", "--max-time", "300", url, "-o", tmp],
                check=True,
            )
            if tmp.stat().st_size != size or blob(tmp) != git_id:
                raise ValueError(f"Git blob mismatch: {url}")
            tmp.replace(part)
        if entry["path"].endswith(".zip"):
            volumes = entry["volumes"]
            dest = folder / volumes[-1][0]
            joined = Path(temp) / "joined.zip"
            if len(volumes) > 1:
                # Single-member Info-ZIP split archive. The central directory is
                # on the last disk. Only its EOCD offset is disk-relative.
                with joined.open("w+b") as output:
                    for part, _, _ in volumes:
                        with (folder / part).open("rb") as src:
                            shutil.copyfileobj(src, output, 1048576)
                    end = output.tell() - 22
                    output.seek(end)
                    magic, disk, disk_cd, n, total, size, offset, comment = (
                        struct.unpack("<4s4H2LH", output.read(22))
                    )
                    if (magic, disk, disk_cd, n, total, comment) != (
                        b"PK\x05\x06",
                        len(volumes) - 1,
                        len(volumes) - 1,
                        1,
                        1,
                        0,
                    ) or size + offset + 22 != dest.stat().st_size:
                        raise ValueError(f"{dest}: unexpected split ZIP structure")
                    output.seek(end)
                    output.write(
                        struct.pack("<4s4H2LH", magic, 0, 0, 1, 1, size, end - size, 0)
                    )
            with zipfile.ZipFile(joined if len(volumes) > 1 else dest) as z:
                (member,) = [
                    x
                    for x in z.namelist()
                    if x.lower().endswith(".gds") and not Path(x).name.startswith("._")
                ]
                with (
                    z.open(member) as src,
                    (Path(temp) / layout.name).open("wb") as out,
                ):
                    shutil.copyfileobj(src, out, 1048576)
            candidate = Path(temp) / layout.name
            if blob(candidate) != entry["git_blob"]:
                raise ValueError(f"layout mismatch: {candidate}")
            candidate.replace(layout)
    return layout


def measure(argv, prefix, timeout=1800, rss_limit=26 * 1024**3, cwd=None):
    out, err = Path(str(prefix) + ".out"), Path(str(prefix) + ".log")
    start = time.monotonic()
    stop = None
    with out.open("wb") as writer, err.open("wb") as log:
        proc = subprocess.Popen(
            ["/usr/bin/time", "-l", *map(str, argv)],
            stdout=writer,
            stderr=log,
            cwd=cwd,
            start_new_session=True,
        )
        try:
            while proc.poll() is None:
                try:
                    proc.wait(
                        timeout=min(1, max(0.01, timeout - (time.monotonic() - start)))
                    )
                    break
                except subprocess.TimeoutExpired:
                    ps = subprocess.run(
                        ["ps", "-axo", "pgid=,pid=,rss="],
                        capture_output=True,
                        text=True,
                        check=True,
                    )
                    children = [
                        (p, k * 1024)
                        for g, p, k in (
                            map(int, l.split()) for l in ps.stdout.splitlines()
                        )
                        if g == proc.pid and p != proc.pid
                    ]
                    if time.monotonic() - start >= timeout:
                        stop = "timeout"
                    elif sum(k for p, k in children) > rss_limit:
                        stop = "rss_guard"
                    if stop:
                        for pid, _ in children:
                            try:
                                os.kill(pid, signal.SIGKILL)
                            except ProcessLookupError:
                                pass
                        proc.wait(timeout=5)
                        break
        finally:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()
    elapsed = time.monotonic() - start
    stderr = err.read_text(errors="replace")
    rt = re.search(r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys", stderr)
    rss = re.search(r"(\d+)\s+maximum resident set size", stderr)
    footprint = re.search(r"(\d+)\s+peak memory footprint", stderr)
    result = {
        "argv": list(map(str, argv)),
        "exit_code": proc.returncode,
        "wall_s": elapsed,
        "wall_min": elapsed / 60,
        "real_s": float(rt[1]) if rt else None,
        "user_s": float(rt[2]) if rt else None,
        "sys_s": float(rt[3]) if rt else None,
        "peak_rss_bytes": int(rss[1]) if rss else None,
        "peak_footprint_bytes": int(footprint[1]) if footprint else None,
        "stop": stop,
        "timeout_s": timeout,
        "rss_guard_bytes": rss_limit,
    }
    if stop:
        result["guard_sample_bytes"] = sum(k for p, k in children)
    return result, out


def probe(binary, folder, key, suite, flags, prefix, timeout=1800):
    argv = [
        binary,
        "check",
        "--pdk",
        "ihp-sg13g2",
        "--gds",
        folder,
        "--suite",
        suite,
        "--timing",
        "--json",
        *flags,
    ]
    row, out = measure(argv, prefix, timeout)
    row.update(design=key, suite=suite, flags=flags, stdout_sha256=digest(out),
               stderr_sha256=digest(Path(str(prefix) + ".log")))
    if out.stat().st_size and not row["stop"]:
        data = json.loads(out.read_bytes())
        violations = data.pop("violations", None)
        if data.get("total_violations") is not None:
            data["violations_sha256"] = hashlib.sha256(
                json.dumps(violations, sort_keys=True, separators=(",", ":")).encode()
            ).hexdigest()
        counts = data.get("rule_counts", {})
        data["top_violation_rules"] = (
            sorted(counts.items(), key=lambda x: (-x[1], x[0]))[:15]
            if data.get("total_violations") is not None
            else None
        )
        row.update(data)
    if "status" not in row:
        row.update(
            status="unverified",
            total_violations=None,
            diagnostic={"code": row["stop"] or "missing_report"},
        )
    print(
        key,
        suite,
        round(row["wall_s"], 3),
        row["peak_rss_bytes"],
        row.get("status", row["stop"]),
        row.get("diagnostic", {}),
        flush=True,
    )
    Path(str(prefix) + ".json").write_text(json.dumps(row, indent=2))
    return row


def coverage(pdk, deck):
    """Expand output identifiers in the pinned Apache-2.0 IHP PDK as data only."""
    pdk_rev = subprocess.check_output(
        ["git", "-C", pdk, "rev-parse", "HEAD"], text=True
    ).strip()
    if pdk_rev != "cc9afba57e0ec1b5ba77e6bbb638ba9dbe5866b8":
        raise RuntimeError(
            "Review the table and loop expansions before auditing a different PDK revision"
        )
    d = pdk / "rule_decks"
    tables = [
        pdk / f
        for f in re.findall(
            r"(?m)^# %include (rule_decks/\S+\.drc)",
            (pdk / "ihp-sg13g2.drc").read_text(),
        )
    ]
    files = tables + [
        d / (f + ".drc") for f in ("antenna", "density", "sg13g2_maximal")
    ]
    metals = ["M1", "M2", "M3", "M4", "M5", "TM1", "TM2"]
    ids_by_source = {}
    for file in files:
        text = file.read_text()
        text = re.sub(r"(?m)^\s*#.*$", "", text)

        def keys(var, text=text):
            body = re.search(r"(?s)" + var + r"\s*=\s*\{(.*?)\}", text)[1]
            return re.findall(r"""["']([^"']+)["']\s*=>""", body)

        substitutions = {
            "met_no": range(2, 6),
            "via_no": range(2, 5),
            "metalfiller_no": range(1, 6),
            "met_abbrev": metals,
            "pin_rule": ["a", "b", "e", "f_M2", "f_M3", "f_M4", "f_M5", "g", "h"],
            "met_name": re.findall(r"met_name:\s*'([^']+)'", text),
            "via_name": re.findall(r"via_name:\s*'([^']+)'", text),
            "seal_b_lay": [
                "metal1",
                "metal2",
                "metal3",
                "metal4",
                "metal5",
                "topmetal1",
                "topmetal2",
                "activ",
                "psd",
            ],
        }
        names = re.findall(r"""\.output\(\s*['"]([^'"]+)['"]""", text)
        names += re.findall(
            r"""output_(?:global_density_violation|local_density_violations)\(report_channel,\s*logger,\s*['"]([^'"]+)['"]""",
            text,
        )
        expanded = set()
        for name in names:
            token = re.search(r"#\{(\w+)\}", name)
            if not token:
                expanded.add(name)
                continue
            field = token[1]
            if field == "base_name":
                values = keys(
                    {
                        "Offgrid": "OFFGRID_LAYERS",
                        "Acute": "ACUTE_SCOPE_LAYERS",
                        "Angle90": "ORTHO_ONLY_LAYERS",
                        "Angle45": "ORTHO_45_LAYERS",
                    }[name.split("_")[-1]]
                )
            elif field == "forb_lay":
                values = keys("forb_lays")
            else:
                values = substitutions[field]
            if not values:
                raise ValueError(f"Unresolved parameter: {name}")
            expanded.update(name.replace(token.group(), str(value)) for value in values)
        if expanded:
            ids_by_source[str(file.relative_to(d))] = expanded
    official = set().union(*ids_by_source.values())
    rules = json.loads(deck.read_text())["rules"]
    native = {r["id"] for r in rules}
    main = set().union(*(v for k, v in ids_by_source.items() if "/" in k))
    return {
        "pdk_revision": pdk_rev,
        "method": "Distinct possible report category IDs after loop expansion, including gated and optional checks. Literal ID overlap is neither semantic parity nor a count of executed checks.",
        "entry_point_ids": len(main),
        "all_ids": len(official),
        "common_ids": len(official & native),
        "missing_ids": sorted(official - native),
        "rust_only_ids": sorted(native - official),
        "rustdrc_rules": len(rules),
        "rustdrc_by_suite": dict(Counter(r["suite"] for r in rules)),
        "rustdrc_by_kind": dict(Counter(r["check"]["kind"] for r in rules)),
        "tables": {
            name: {
                "count": len(ids),
                "in_rustdrc": len(native & ids),
                "ids": sorted(ids),
            }
            for name, ids in ids_by_source.items()
        },
    }


def calibration(pdk, folder, out):
    version = command("klayout", "-v")
    if version != "KLayout 0.30.13":
        raise ValueError(f"Expected KLayout 0.30.13, found {version}")
    cmd = [
        "klayout",
        "-b",
        "-r",
        pdk / "ihp-sg13g2.drc",
        "-rd",
        f"input={folder / MANIFEST['ocdcpro_poc']['filename']}",
        "-rd",
        "report=calibration.lyrdb",
        "-rd",
        "threads=12",
        "-rd",
        "run_mode=deep",
        "-rd",
        "tables=main",
    ]
    r, log = measure(cmd, out / "calibration", 300, cwd=out)
    r.update(
        version=version,
        pdk_revision=command("git", "rev-parse", "HEAD", cwd=pdk),
        scope="Direct main DRC runset, standard switches. Standalone density and antenna decks excluded.",
        last_output=log.read_text(errors="replace")[-1000:],
    )
    return r


def cases(phase, designs, profile="standard"):
    if phase == "p21":
        history = json.loads((HERE / "p21-history.json").read_text())
        for r in history["profiles"][profile]["rows"]:
            # Replay the recorded case order, flags and marker caps, never arbitrary argv.
            if r["design"] in designs:
                flags = r["flags"]
                if flags[:2] != ["--deck-profile", profile] or not re.fullmatch(
                    r"--full-chip --device (?:auto|cpu) --threads (?:1|4|12)(?: --max-violations 5000000)?",
                    " ".join(flags[2:]),
                ):
                    raise ValueError("unexpected P2.1 options")
                yield r["design"], r["suite"], flags[2:], r["timeout_s"]
        return
    if phase == "baseline":
        for key in designs:
            for suite in ("main", "antenna", "density", "latchup", "all"):
                yield key, suite, [], 1800
        if "06_tt_ihp25a" in designs:
            for suite in ("main", "antenna", "density", "latchup", "all"):
                yield (
                    "06_tt_ihp25a",
                    suite,
                    [
                        "--max-shapes",
                        "500000000",
                        "--max-memory-bytes",
                        str(24 * 1024**3),
                        "--max-input-bytes",
                        str(2 * 1024**3),
                    ],
                    90,
                )
        return
    for key in designs:
        for device in ["cpu", "auto"]:
            yield (
                key,
                "density",
                ["--full-chip", "--device", device, "--threads", "12"],
                1800,
            )
        if key in ("ocdcpro_poc", "TTIHP25b"):
            for n in ("1", "4"):
                yield (
                    key,
                    "density",
                    ["--full-chip", "--device", "cpu", "--threads", n],
                    1800,
                )
    for key in designs:
        for suite, extra in (
            ("all", []),
            ("main", []),
            ("main", ["--flat"]),
            ("antenna", []),
            ("latchup", []),
        ):
            yield (
                key,
                suite,
                ["--full-chip", "--device", "auto", "--threads", "12", *extra],
                1800,
            )


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--phase", choices=["catalog", "baseline", "run", "calibration", "p21"], default="run"
    )
    parser.add_argument("--deck-profile", choices=DECKS, default="standard")
    parser.add_argument("--design-dir", type=Path)
    parser.add_argument("--output-dir", type=Path, default=WORK)
    parser.add_argument(
        "--pdk-dir", type=Path, help="Local directory containing ihp-sg13g2.drc"
    )
    parser.add_argument("--download", action="store_true")
    parser.add_argument("--binary", type=Path, default=RELEASE / "rustdrc")
    parser.add_argument(
        "--inventory", type=Path, default=RELEASE / "examples/ihp_anatomy"
    )
    parser.add_argument("--design", action="append", choices=MANIFEST)
    parser.add_argument(
        "--suite",
        action="append",
        choices=["all", "main", "antenna", "density", "latchup"],
    )
    parser.add_argument(
        "--resume",
        action="store_true",
        help="Skip recorded cases for the same binary digest",
    )
    parser.add_argument(
        "--timeout", type=int, choices=range(1, 1801), metavar="SECONDS", default=1800
    )
    parser.add_argument(
        "--max-memory-bytes",
        type=int,
        help="Override the --full-chip work estimate budget for selected cases",
    )
    args = parser.parse_args()
    if args.max_memory_bytes is not None and (
        args.phase != "run" or args.max_memory_bytes <= 0
    ):
        parser.error("--max-memory-bytes needs --phase run and a positive byte count")
    deck = DECKS[args.deck_profile]
    source = {
        "commit": command("git", "rev-parse", "HEAD"),
        "clean": not command("git", "status", "--porcelain", "--untracked-files=normal"),
        "runner_sha256": digest(Path(__file__)),
        "manifest_sha256": digest(HERE / "ihp_tapeouts.json"),
        "phase": args.phase,
    }
    if args.phase == "p21":
        source["history_sha256"] = digest(HERE / "p21-history.json")
        if not source["clean"] or command("git", "status", "--porcelain", "--ignore-submodules=none", cwd=ROOT):
            parser.error("P2.1 needs a clean recursive checkout")
    out = args.output_dir.resolve()
    folder = (args.design_dir or out / "designs").resolve()
    out.mkdir(parents=True, exist_ok=True)
    keys = args.design or list(MANIFEST)
    if args.phase == "calibration":
        keys = ["ocdcpro_poc"]
    paths = {key: layout_file(folder, MANIFEST[key], args.download) for key in keys}
    file = out / "results.json"
    if file.exists():
        receipt = json.loads(file.read_text())
        if receipt.get("deck_profile") != args.deck_profile or receipt.get("deck_sha256") != digest(deck):
            parser.error("use a new output directory for a different or unrecorded profile")
        if (args.phase == "p21" or receipt.get("source", {}).get("phase") == "p21") and receipt.get("source") != source:
            parser.error("use a new output directory for P2.1 or a changed revision")
    else:
        receipt = {
            "schema": "rustdrc.ihp-tapeouts.v1",
            "reference": CHART,
            "designs": {},
            "baseline": [],
            "optimized": [],
            "binaries": {},
            "host": {
                "cpu": command("sysctl", "-n", "machdep.cpu.brand_string"),
                "logical_cpus": int(command("sysctl", "-n", "hw.logicalcpu")),
                "ram_bytes": int(command("sysctl", "-n", "hw.memsize")),
                "macos": platform.mac_ver()[0],
                "build": command("sw_vers", "-buildVersion"),
                "arch": platform.machine(),
            },
            "rustc": command("rustc", "-Vv"),
            "git": {
                name: command("git", "rev-parse", "HEAD", cwd=project)
                for name, project in [
                    ("RustEDA", ROOT),
                    ("RustDRC", MODULE),
                    ("RustLayout", MODULE.parent / "RustLayout"),
                    ("RustEDA-Common", MODULE.parent / "RustEDA-Common"),
                ]
            },
            "deck_sha256": digest(deck),
            "deck_profile": args.deck_profile,
            "source": source,
        }
    if args.pdk_dir:
        receipt["coverage"] = coverage(args.pdk_dir.resolve(), deck)
    if args.phase == "calibration":
        if not args.pdk_dir:
            parser.error("--pdk-dir is needed for calibration")
        receipt["calibration"] = calibration(args.pdk_dir.resolve(), folder, out)
    for k, f in paths.items():
        if k not in receipt["designs"] or args.phase == "catalog":
            entry = MANIFEST[k].copy()
            entry.update(
                anatomy=json.loads(command(args.inventory.resolve(), f)),
                sha256=digest(f),
            )
            receipt["designs"][k] = entry
    atomic(file, receipt)
    if args.phase in ("catalog", "calibration"):
        return
    binary = args.binary.resolve()
    sha = digest(binary)
    section = "baseline" if args.phase == "baseline" else "optimized"
    if args.phase == "p21" and receipt["binaries"].get(section, {}).get("sha256", sha) != sha:
        parser.error("P2.1 does not mix binaries")
    receipt["binaries"][section] = {"path": str(binary), "sha256": sha}
    logs = out / section / sha[:12]
    logs.mkdir(parents=True, exist_ok=True)
    for key, suite, flags, deadline in cases(args.phase, keys, args.deck_profile):
        if args.suite and suite not in args.suite:
            continue
        flags = ["--deck-profile", args.deck_profile, *flags]
        if args.max_memory_bytes is not None:
            flags = [*flags, "--max-memory-bytes", str(args.max_memory_bytes)]
        if args.resume and any(
            (r["design"], r["suite"], r["flags"], r.get("binary_sha256"))
            == (key, suite, flags, sha)
            for r in receipt[section]
        ):
            continue
        prefix = logs / f"{len(receipt[section]):03d}_{key}_{suite}"
        r = probe(
            binary, paths[key], key, suite, flags, prefix, min(deadline, args.timeout)
        )
        if digest(binary) != sha or digest(deck) != receipt["deck_sha256"]:
            raise ValueError("binary or deck changed")
        r["binary_sha256"] = sha
        r["deck_profile"] = args.deck_profile
        if r.get("deck") is not None and r["deck"] != json.loads(deck.read_text())["name"]:
            raise ValueError("reported deck differs from the requested profile")
        r["log_prefix"] = str(prefix.relative_to(out))
        receipt[section].append(r)
        atomic(file, receipt)
        if section == "optimized":
            reason = r["stop"]
            if (r.get("peak_footprint_bytes") or 0) > receipt["host"]["ram_bytes"]:
                reason = "peak footprint exceeded host RAM"
            if reason:
                raise SystemExit(
                    f"Stopped on {key} {suite}: {reason}. Partial results saved to {file}"
                )


if __name__ == "__main__":
    main()
