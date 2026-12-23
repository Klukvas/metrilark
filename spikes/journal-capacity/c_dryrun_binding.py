"""Disposable launcher bindings, including fresh FINALIZE subprocess propagation."""
from __future__ import annotations

from contextlib import contextmanager
from datetime import datetime
import importlib
import json
from pathlib import Path
import subprocess
import sys
from typing import Any, Iterator

from runtime import ROOT

MODULES = ("runtime", "wire", "diagnose_c", "seed", "physical_native", "c_runtime",
           "c_equivalence", "c_readback", "c_finalize", "c_lifecycle", "c_clock_session",
           "c_physical_attempt3", "c_preflight")


def validate_profile(profile: dict[str, Any]) -> None:
    import re
    token = profile.get("id", "")
    if re.fullmatch(r"[a-f0-9]{12}", token) is None:
        raise ValueError("dryrun id must be 12 lowercase hex digits")
    expected = "metrilark-210p-dryrun-" + token
    run_number = profile.get("run_number")
    if type(run_number) is not int or run_number not in (1, 2, 3):
        raise ValueError("dryrun number must be 1, 2 or 3")
    folder = ROOT / "results/2-10p-package" / f"dry-run-{run_number}"
    ports = profile.get("ports", [])
    if (profile.get("project") != expected or profile.get("folder") != str(folder)
            or len(ports) != 3 or len(set(ports)) != 3
            or any(type(port) is not int or not 30000 <= port <= 60000 for port in ports)
            or profile.get("containers") != {service: expected + "-" + service for service in ("primary", "standby", "control")}
            or profile.get("volumes") != {service: expected + "-" + service for service in (
                "primary", "standby", "control", "preflight-monitors", "physical-monitors")}
            or profile.get("network") != expected + "-network"
            or profile.get("evidence") is not False):
        raise ValueError("unsafe disposable dryrun profile")


@contextmanager
def bind(profile: dict[str, Any], profile_path: Path) -> Iterator[None]:
    """Restore every seam even after errors; remap legacy port literals at wire boundary."""
    validate_profile(profile)
    modules = [importlib.import_module(name) for name in MODULES]
    runtime, wire = modules[:2]
    folder = Path(profile["folder"])
    compose = ["docker", "compose", "-p", profile["project"], "-f", str(folder / "compose.yml")]
    diagnose = modules[2]
    original_init, original_bound_init, original_popen = wire.Pg.__init__, diagnose.BoundPg.__init__, subprocess.Popen
    saved = [(module, key, getattr(module, key)) for module in modules
             for key in ("PROJECT", "COMPOSE", "RUN", "OUTPUT", "seed_base") if hasattr(module, key)]
    gates = [(module, getattr(module, "gate")) for module in modules if hasattr(module, "gate")]
    mapping = dict(zip((27432, 27433, 27434), profile["ports"]))

    def pg_init(self: Any, user: str = "postgres", port: int = 27432,
                application: str = "journal_capacity_210") -> None:
        selected = mapping.get(port, port)
        if selected not in profile["ports"]:
            raise ValueError("dryrun refuses foreign PostgreSQL port")
        original_init(self, user=user, port=selected, application=application)

    def bound_init(self: Any, user: str = "postgres", port: int = 27432,
                   application: str = "journal_213", **kwargs: Any) -> None:
        selected = mapping.get(port, port)
        if selected not in profile["ports"]:
            raise ValueError("dryrun refuses foreign PostgreSQL port")
        original_bound_init(self, user=user, port=selected, application=application, **kwargs)

    def seed_base() -> int:
        from diagnose_c import microseconds
        return microseconds(datetime.fromisoformat(json.loads((folder / "seed-manifest.json").read_text())["base_hour"]))

    def popen(arguments: Any, *args: Any, **kwargs: Any) -> Any:
        if isinstance(arguments, (list, tuple)) and len(arguments) >= 3 and str(arguments[2]) in (str(ROOT / "c_finalize.py"), str(folder.parents[1] / "c_finalize.py")):
            arguments = [sys.executable, "-B", str(ROOT / "c_attempt3bis.py"),
                         "--finalize-child", str(arguments[3]), "--profile", str(profile_path)]
        return original_popen(arguments, *args, **kwargs)

    def background_gate(label: str) -> list[dict[str, Any]]:
        sample = {**diagnose.ci_sample(label), "evidence": False,
                  "policy": "authorized disposable dry-run allows concurrent CI"}
        runtime.save("background-" + str(__import__("time").time_ns()), sample)
        runtime.disk_guard()
        return [sample]

    try:
        for module, _ in gates:
            setattr(module, "gate", background_gate)
        wire.Pg.__init__ = pg_init
        diagnose.BoundPg.__init__ = bound_init
        setattr(subprocess, "Popen", popen)
        for module, key, _ in saved:
            setattr(module, key, {"PROJECT": profile["project"], "COMPOSE": compose,
                                 "RUN": folder, "OUTPUT": folder, "seed_base": seed_base}[key])
        yield
    finally:
        for module, gate in gates:
            setattr(module, "gate", gate)
        wire.Pg.__init__, diagnose.BoundPg.__init__ = original_init, original_bound_init
        setattr(subprocess, "Popen", original_popen)
        for module, key, value in saved:
            setattr(module, key, value)
