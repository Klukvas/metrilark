#!/usr/bin/env python3
"""Checks of the application images of staging and production (4-09 S7).

Run by deploy/images/build.sh after each build, and by the release (S14)
before an image leaves the operator's machine:

  image_platform_is_linux_amd64          the image is linux/amd64, the nodes' platform;
  image_runs_as_non_root                 its user is a numeric, non-zero uid (a name
                                         could map to root; Compose may not override
                                         it, S8 and S10);
  image_has_no_fake_providers_feature    no shipped binary carries the marker of a
                                         build-only feature (fake-providers or
                                         test-hooks, scripts/ci/release_features.py);
  caddy_has_dns_provider                 the Caddy image lists both DNS-01 modules;
  control_pg_has_pinned_pgbackrest       the control-pg image runs the pgBackRest of
                                         scripts/ci/versions.sh (S15b).

    python3 -I scripts/ci/image_checks.py binaries <dir>          before packaging
    python3 -I scripts/ci/image_checks.py host-binaries <dir>     the slot actors (S14)
    python3 -I scripts/ci/image_checks.py image <kind> <image>    kind: app, journal, web, caddy, control-pg, ch-backup
"""
from __future__ import annotations

import importlib.util
import json
import re
import subprocess
import sys
import tempfile
from collections.abc import Callable, Iterable, Mapping
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
PLATFORM = ("linux", "amd64")
NUMERIC_USER = re.compile(r"^(?P<uid>[0-9]+)(?::[0-9]+)?$")
BIN_DIR = "/usr/local/bin"
# The binaries of each image kind, in BIN_DIR; web ships no Rust binary.
BINARIES: Mapping[str, tuple[str, ...]] = {
    "app": ("api", "ingest", "worker", "metrilark", "metrilark-journal-init", "salt-rotator"),
    "journal": ("metrilark",),
    "web": (),
    "caddy": (),
    "control-pg": (),
    "ch-backup": (),
}
# The slot actors' binaries and the operator's forced-command binary, installed
# on the host rather than in an image (S14).
HOST_BINARIES = ("metrilark-journal-readback", "metrilark-seed-sink", "metrilark-host")
# The DNS-01 provider modules the one Caddy image must carry: Hetzner for the
# two-node environments (D-4, S11) and Cloudflare for the single host, whose
# zone is at Cloudflare. The environment picks one in values.toml
# (domains.acme_dns_provider), so an image without either breaks ACME somewhere.
CADDY_DNS_PROVIDERS = ("dns.providers.hetzner", "dns.providers.cloudflare")
DOCKER_TIMEOUT_S = 120
VERSIONS = ROOT / "scripts/ci/versions.sh"


def load_release_features() -> ModuleType:
    sys.dont_write_bytecode = True
    name = "release_features"
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/ci/release_features.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RELEASE = load_release_features()


def image_platform_is_linux_amd64(label: str, inspect: Mapping[str, object]) -> list[str]:
    found = (inspect.get("Os"), inspect.get("Architecture"))
    return [] if found == PLATFORM else [f"{label}: platform {found[0]}/{found[1]}, the nodes run linux/amd64"]


def image_runs_as_non_root(label: str, inspect: Mapping[str, object]) -> list[str]:
    config = inspect.get("Config")
    user = str(config.get("User") or "") if isinstance(config, Mapping) else ""
    match = NUMERIC_USER.match(user)
    if match is None:
        return [f"{label}: user {user or '(unset, so root)'!r}, a numeric uid is required"]
    return [] if int(match.group("uid")) != 0 else [f"{label}: runs as uid 0"]


def image_has_no_fake_providers_feature(label: str, binaries: Mapping[str, bytes]) -> list[str]:
    return [problem for name, content in sorted(binaries.items())
            for problem in RELEASE.marker_problems(f"{label} {name}", content, absent=RELEASE.FEATURES)]


def check_binaries(directory: Path, names: Iterable[str]) -> list[str]:
    problems, found = [], {}
    for name in names:
        path = directory / name
        if not path.is_file():
            problems.append(f"{path}: missing")
            continue
        found[name] = path.read_bytes()
    return problems + image_has_no_fake_providers_feature(str(directory), found)


def docker(*args: str) -> str:
    return subprocess.run(["docker", *args], check=True, capture_output=True, text=True,
                          timeout=DOCKER_TIMEOUT_S).stdout


def copy_binaries(image: str, names: Iterable[str], target: Path,
                  run: Callable[..., str] = docker) -> None:
    names = tuple(names)
    # Never started; distroless has no default command, so name one.
    container = run("create", "--platform", "linux/amd64", image, f"{BIN_DIR}/{names[0]}").strip()
    try:
        for name in names:
            run("cp", f"{container}:{BIN_DIR}/{name}", str(target / name))
    finally:
        run("rm", container)


def caddy_has_dns_provider(label: str, modules: str) -> list[str]:
    listed = set(modules.split())
    return [f"{label}: lacks the module {module}, so DNS-01 cannot work with it"
            for module in CADDY_DNS_PROVIDERS if module not in listed]


def pinned_pgbackrest() -> str:
    match = re.search(r'^PGBACKREST_VERSION="([0-9.]+)"$', VERSIONS.read_text(), re.MULTILINE)
    if match is None:
        raise ValueError(f"{VERSIONS} pins no PGBACKREST_VERSION")
    return match.group(1)


def control_pg_has_pinned_pgbackrest(label: str, version_line: str) -> list[str]:
    want = f"pgBackRest {pinned_pgbackrest()}"
    return [] if version_line.strip() == want else [f"{label}: runs {version_line.strip()!r}, versions.sh pins {want!r}"]


def check_image(kind: str, image: str, run: Callable[..., str] = docker) -> list[str]:
    inspect = json.loads(run("image", "inspect", image))[0]
    label = f"{kind} image {image}"
    problems = image_platform_is_linux_amd64(label, inspect) + image_runs_as_non_root(label, inspect)
    names = BINARIES[kind]
    if names:
        with tempfile.TemporaryDirectory() as scratch:
            copy_binaries(image, names, Path(scratch), run)
            problems += check_binaries(Path(scratch), names)
    if kind == "caddy":
        modules = run("run", "--rm", "--platform", "linux/amd64", "--entrypoint", "caddy", image, "list-modules")
        problems += caddy_has_dns_provider(label, modules)
    if kind == "control-pg":
        version = run("run", "--rm", "--platform", "linux/amd64", "--entrypoint", "pgbackrest", image, "version")
        problems += control_pg_has_pinned_pgbackrest(label, version)
    return problems


def main(argv: list[str]) -> int:
    if len(argv) == 2 and argv[0] == "binaries":
        problems = check_binaries(Path(argv[1]), BINARIES["app"])
    elif len(argv) == 2 and argv[0] == "host-binaries":
        problems = check_binaries(Path(argv[1]), HOST_BINARIES)
    elif len(argv) == 3 and argv[0] == "image" and argv[1] in BINARIES:
        try:
            problems = check_image(argv[1], argv[2])
        except subprocess.CalledProcessError as error:
            problems = [f"docker {' '.join(error.cmd[1:3])} failed: {error.stderr.strip()}"]
    else:
        print(__doc__, file=sys.stderr)
        return 2
    for problem in problems:
        print(f"image-checks: {problem}", file=sys.stderr)
    if problems:
        return 1
    checked = "no build-only feature" if argv[0] in {"binaries", "host-binaries"} else "linux/amd64, non-root, no build-only feature"
    if argv[0] == "image" and argv[1] == "caddy":
        checked = f"linux/amd64, non-root, {', '.join(CADDY_DNS_PROVIDERS)}"
    if argv[0] == "image" and argv[1] == "control-pg":
        checked = f"linux/amd64, non-root, pgBackRest {pinned_pgbackrest()}"
    print(f"image-checks: {' '.join(argv[1:])}: {checked}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
