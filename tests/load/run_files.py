"""The files of one load run directory: the shape and targets it starts from, the samples it reads back,
and the verdict it writes. Nothing here talks to the stand or to Docker."""
from __future__ import annotations

import argparse
import collections
import importlib.util
import json
import shutil
import sys
from pathlib import Path
from types import ModuleType
from typing import Any

HERE = Path(__file__).resolve().parent


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


guard = load("metrilark_load_guard", HERE / "guard.py")
traffic = load("metrilark_load_traffic", HERE / "traffic.py")


def check_owners(shape: dict[str, Any], targets: dict[str, Any]) -> None:
    """The organization limits hold only if the stand's sites belong where the shape put them."""
    owners = {site["index"]: targets["organizations"].index(site["organization"]) for site in targets["sites"]}
    if owners != {site["index"]: site["organization"] for site in shape["sites"]}:
        raise guard.Refused("targets.json assigns sites to organizations differently from the traffic shape; "
                            "rerun setup on a fresh stand")


def prepare_run_dir(args: argparse.Namespace, targets: dict[str, Any], run_dir: Path) -> None:
    shape = traffic.generate(args.seed, len(targets["sites"]), len(targets["organizations"]),
                             traffic.DEFAULT_VISITS, traffic.DEFAULT_TOP_RATE_EPS)
    check_owners(shape, targets)
    run_dir.mkdir()
    (run_dir / "shape.json").write_text(traffic.render(shape))
    shutil.copyfile(args.state_dir / "load/targets.json", run_dir / "targets.json")


def read_samples(path: Path) -> list[dict[str, Any]]:
    return [json.loads(line) for line in path.read_text().splitlines() if line] if path.exists() else []


def summarize_samples(rows: list[dict[str, Any]]) -> dict[str, Any]:
    peaks: dict[str, float] = {}
    for row in rows:
        for role, values in row["processes"].items():
            peaks[role] = max(peaks.get(role, 0.0), values["rss_mib"])
    counts = collections.Counter(row["limiter_instances"] for row in rows if row.get("limiter_instances"))
    return {"rss_peak_mib": peaks, "samples": len(rows),
            "n_live": counts.most_common(1)[0][0] if counts else None, "n_live_seen": dict(counts)}


def write_verdict(args: argparse.Namespace, run_dir: Path, facts: dict[str, Any], checks: list[Any]) -> bool:
    passed = all(check.passed for check in checks)
    stored = {key: value for key, value in facts.items() if key != "rows"}
    (run_dir / "facts.json").write_text(json.dumps({**stored, "summary": "summary.json"}, indent=1, default=str) + "\n")
    (run_dir / "verdict.json").write_text(json.dumps(
        {"profile": args.profile, "status": "PASS" if passed else "FAIL", "diagnostic": guard.is_diagnostic(checks),
         "checks": [check.__dict__ for check in checks]}, indent=1) + "\n")
    (run_dir / "verdict.md").write_text(guard.render_verdict(args.profile, checks))
    return passed
