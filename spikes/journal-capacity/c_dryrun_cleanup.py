"""Future-only exact-owned disposable cleanup; never prune or use wildcards."""
from __future__ import annotations

import json
import re
import subprocess
from typing import Any

from c_dryrun_binding import validate_profile


def resources(config: dict[str, Any]) -> tuple[tuple[str, list[str]], ...]:
    validate_profile(config)
    project = config["project"]
    sidecars = [project + "-" + phase + "-" + node
                for phase in ("preflight", "physical") for node in ("vm_primary", "vm_standby")]
    initializers = [project + "-init-" + phase for phase in ("preflight", "physical")]
    return (("container", [*config["containers"].values(), *sidecars, *initializers]),
            ("volume", list(config["volumes"].values())), ("network", [config["network"]]))


def cleanup(config: dict[str, Any]) -> dict[str, Any]:
    validate_profile(config)
    project = config["project"]
    selected = []
    for kind, names in resources(config):
        for name in names:
            result = subprocess.run(["docker", kind, "inspect", name], capture_output=True, text=True, timeout=20)
            if result.returncode == 1 and re.search(r"No such|not found", result.stderr, re.I):
                continue
            result.check_returncode()
            info = json.loads(result.stdout)[0]
            labels = info["Config"].get("Labels", {}) if kind == "container" else info.get("Labels", {})
            own = (labels.get("com.docker.compose.project") == project if kind == "container" and name in config["containers"].values()
                   else labels.get("metrilark.attempt3bis") == project)
            if not own:
                raise ValueError("foreign resource label; cleanup refused: " + name)
            selected.append((kind, name))
    commands = []
    for kind, name in selected:
        arguments = ["docker", kind, "rm", *( ["-f"] if kind == "container" else []), name]
        subprocess.run(arguments, check=True, capture_output=True, text=True, timeout=90)
        commands.append(arguments)
    return {"status": "CLEANED_EXACT_OWNED_RESOURCES", "evidence": False, "commands": commands}
