#!/usr/bin/env python3
"""The one build command of the local staging stand's artifact (ticket 4-14 S4).

    python3 -I scripts/ci/staging_build.py            the stand's host artifact
    python3 -I scripts/ci/staging_build.py --linux    the full journal's binaries (4-14 S6)

A release build with `fake-providers` and never `test-hooks`, into
target/staging-local/release: `api`, `ingest`, `worker` (also run as
`salt-rotator`, the same file under another name, ADR-0005 §3), the
`metrilark` CLI and the `fake-provider` process of metrilark-testkit (4-04 S5).
scripts/dev/staging-up.sh builds the stand with it and
scripts/ci/release_features.py checks what it built, so the check and the
stand always look at the same artifact. Nothing else spells this command.

`--linux` builds what the containers of `staging-up.sh up --journal full`
execute: `metrilark` (journal-migrate, both journal-guards) and
`metrilark-journal-init`, release and without features, in the pinned Rust
image of the journal builds (scripts/ci/journal_e5.py) with its own cargo
cache volume of this worktree, into target/staging-local/linux. A built
binary that carries a test-hooks or fake-providers string is refused.
"""
from __future__ import annotations

import argparse
import importlib.util
import os
import shutil
import subprocess
import sys
import uuid
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
TARGET_DIR = "target/staging-local"
FEATURE = "fake-providers"
# package -> binary: every one carries the stand's `fake-providers` feature.
SERVICES = {
    "metrilark-api": "api",
    "metrilark-ingest": "ingest",
    "metrilark-worker": "worker",
    "metrilark-cli": "metrilark",
}
# The fake payment provider: a testkit binary behind its own feature.
FAKE_PROVIDER_PACKAGE, FAKE_PROVIDER_BINARY, FAKE_PROVIDER_FEATURE = (
    "metrilark-testkit", "fake-provider", "fake-provider")
# The full journal's container binaries (docker-compose.dev.yml): package -> binary.
LINUX_DIR = "target/staging-local/linux"
LINUX_BINARIES = {"metrilark-cli": "metrilark", "metrilark-ingestion": "metrilark-journal-init"}
# Strings only a feature build carries: the two features' markers
# (release_features.py) and the guard's test timing, compiled only with test-hooks.
FORBIDDEN_MARKERS = (b"MLK_TEST_HOOKS_BUILD", b"MLK_FAKE_PROVIDERS_BUILD", b"METRILARK_TEST_GUARD_RETURN_STREAK_MS")
LINUX_CACHE_STEP = "stand"
LINUX_BUILD_TIMEOUT = 1800
MIN_FREE_GIB = 10


def selection() -> list[str]:
    """Packages and features of the stand's graph, shared with `cargo tree`."""
    packages = [*SERVICES, FAKE_PROVIDER_PACKAGE]
    features = [f"{package}/{FEATURE}" for package in SERVICES]
    features.append(f"{FAKE_PROVIDER_PACKAGE}/{FAKE_PROVIDER_FEATURE}")
    return [*(arg for package in packages for arg in ("-p", package)), "--features", ",".join(features)]


def command() -> list[str]:
    binaries = [*SERVICES.values(), FAKE_PROVIDER_BINARY]
    return ["cargo", "build", "--release", "--locked", "--target-dir", TARGET_DIR, *selection(),
            *(arg for binary in binaries for arg in ("--bin", binary))]


def binaries(root: Path = ROOT) -> dict[str, Path]:
    """Binary name -> path of the built artifact."""
    built = root / TARGET_DIR / "release"
    return {name: built / name for name in [*SERVICES.values(), FAKE_PROVIDER_BINARY]}


def build(root: Path = ROOT) -> None:
    # A developer's CARGO_TARGET_DIR would send the artifact elsewhere.
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    subprocess.run(command(), cwd=root, env=env, check=True)


def journal_builds() -> ModuleType:
    """journal_e5.py: the pinned Rust image and the per-worktree cache volumes."""
    name = "metrilark_journal_e5"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name("journal_e5.py"))
        if spec is None or spec.loader is None:
            raise RuntimeError("cannot load journal_e5.py next to staging_build.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


def linux_binaries(root: Path = ROOT) -> dict[str, Path]:
    return {name: root / LINUX_DIR / name for name in LINUX_BINARIES.values()}


def linux_script() -> str:
    builds = " && ".join(f"cargo build --locked --offline --release -p {package} --bin {binary}"
                         for package, binary in LINUX_BINARIES.items())
    names = " ".join(LINUX_BINARIES.values())
    # /out is a host directory and a running guard executes /out/metrilark:
    # never leave a half-written file there, replace by rename.
    return (f"trap 'for b in {names}; do rm -f /out/$b.new; done' EXIT; {builds} && "
            f"for b in {names}; do cp /target/release/$b /out/$b.new && mv -f /out/$b.new /out/$b || exit 1; done")


def linux_argv(name: str, root: Path, registry: Path, cache_volume: str, image: str) -> list[str]:
    """docker argv of the Linux build: offline, --locked, release, no features."""
    return ["docker", "run", "--rm", "--name", name, "-v", f"{root}:/src:ro",
            "-v", f"{registry}:/usr/local/cargo/registry:ro", "-v", f"{cache_volume}:/target",
            "-v", f"{root / LINUX_DIR}:/out", "-e", "CARGO_TARGET_DIR=/target", "-e", "SQLX_OFFLINE=true",
            "-e", "RUSTUP_TOOLCHAIN=1.99.1", "-e", "CARGO_NET_OFFLINE=true", "-e", "CARGO_BUILD_JOBS=4",
            "-w", "/src", image, "sh", "-c", linux_script()]


def marker_problems(label: str, content: bytes) -> list[str]:
    return [f"{label} carries {marker.decode()}" for marker in FORBIDDEN_MARKERS if marker in content]


def build_linux(root: Path = ROOT) -> str:
    """The full journal's binaries; returns the cache volume it used."""
    free = shutil.disk_usage(root).free / 2**30
    if free < MIN_FREE_GIB:
        raise RuntimeError(f"only {free:.1f} GiB free, the Linux build needs {MIN_FREE_GIB} GiB")
    journal = journal_builds()
    cache_volume = journal.cache_volume(LINUX_CACHE_STEP, root)
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    # Every platform's crates of Cargo.lock into the host registry, read-only for the build.
    subprocess.run(["cargo", "fetch", "--locked"], cwd=root, env=env, check=True)
    registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry"
    (root / LINUX_DIR).mkdir(parents=True, exist_ok=True)
    argv = linux_argv(f"metrilark-stand-build-{uuid.uuid4().hex[:12]}", root, registry, cache_volume,
                      journal.RUST_IMAGE)
    subprocess.run(argv, check=True, timeout=LINUX_BUILD_TIMEOUT)
    problems = [problem for binary, path in linux_binaries(root).items()
                for problem in marker_problems(f"{LINUX_DIR}/{binary}", path.read_bytes())]
    if problems:
        raise RuntimeError("; ".join(problems))
    return cache_volume


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--linux", action="store_true", help="the full journal's container binaries")
    args = parser.parse_args(argv)
    try:
        if args.linux:
            cache_volume = build_linux()
        else:
            build()
    except (OSError, RuntimeError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
        print(f"staging build: {error}", file=sys.stderr)
        return 1
    if args.linux:
        print(f"staging build: {len(LINUX_BINARIES)} Linux binaries (release, no features) in {LINUX_DIR}, "
              f"cache volume {cache_volume}")
    else:
        print(f"staging build: {len(binaries())} binaries in {TARGET_DIR}/release")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
