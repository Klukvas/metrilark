#!/usr/bin/env python3
"""2-01 S8 E8: dev compose acceptance on the metrilark-ci project.

Builds the Linux `metrilark` and `metrilark-journal-init` binaries (debug,
test-hooks, offline) into the S8 cache volume of this worktree, which is
neither the E5 volume nor the volume of another worktree; brings up only the
journal services of docker-compose.dev.yml with target/ci/ci.env, and runs the
registered `journal_e8` tests. A Docker refusal of the 3 GiB + 1 GiB limits
stops here without changing those numbers. SKIP is not a pass.
"""
from __future__ import annotations

import importlib.util
import os
import re
import subprocess
import sys
import uuid
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]


def sibling(name: str) -> Any:
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


e5 = sibling("journal_e5")
# One pinned Rust image for every journal build: a second literal here had drifted
# by one hex digit, so the registry answered «manifest unknown» and E8 never ran.
RUST_IMAGE = e5.RUST_IMAGE
# Both volumes carry this worktree's root tag: another root's S8 cache is never
# written here, and another root's E5 cache is never watched below.
CACHE_STEP = "s8"
CACHE_VOLUME = e5.cache_volume(CACHE_STEP)
E5_VOLUME = e5.cache_volume(e5.CACHE_STEP)
OUT_DIR = ROOT / "target/journal-s8"
ENV_FILE = Path(os.environ.get("CI_ENV_FILE", ROOT / "target/ci/ci.env"))
EXPECTED_TESTS = frozenset({
    "a_replica_and_guard_are_ready",
    "b_clean_init_receipt_matches_meta_and_h",
    "c_repeat_init_is_already_initialized",
    "d_restart_keeps_one_guard_and_the_receipt",
    "e_migration_identity_over_the_network_is_refused",
    "f_guard_password_file_and_sampler_auth",
    "g_killed_writer_client_sees_no_commit_ack",
    "h_exhausted_writer_pool_is_the_transient_503_class",
    "i_degradation_and_return",
    "j_lost_host_record_is_not_recreated",
    "k_standby_call_is_refused",
    "l_not_empty_is_refused",
    "m_lost_pgdata_with_the_receipt_is_refused",
    "n_commit_without_the_file_is_recovered",
})
S8_SCENARIOS = {
    "kill ingestion до ответа": ("journal_e3", "discard::process_kill_after_commit_keeps_exactly_one_record"),
    "заполнение → 503": ("journal_e6", "fill::filling_refuses_on_every_limit_with_side_pool_isolation"),
}
# Compose binds each binary as a single file, and a file bind mount pins the inode
# the container started with: a rebuilt binary reaches a service only when the
# service is recreated.
BINARY_CONSUMERS = ("journal-guard", "journal-guard-standby", "journal-init", "journal-migrate", "journal-pg-standby")
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingestion", "--features", "test-hooks", "--test", "journal_e8"]
MEMORY_MARKERS = ("cannot allocate memory", "not enough memory", "insufficient memory", "out of memory")
BUILD_SCRIPT = (
    # /out is a host directory: a failed copy must not leave a half-written file there.
    "trap 'rm -f /out/metrilark.new /out/metrilark-journal-init.new' EXIT; "
    "cargo build --locked --offline -p metrilark-cli --bin metrilark --features test-hooks && "
    "cargo build --locked --offline -p metrilark-ingestion --bin metrilark-journal-init --features test-hooks && "
    # A running guard executes /out/metrilark: replace by rename, never write in place.
    "for binary in metrilark metrilark-journal-init; do "
    "cp /target/debug/$binary /out/$binary.new && mv -f /out/$binary.new /out/$binary || exit 1; done"
)


def docker(*args: str, check: bool = True, timeout: int = 180, input_bytes: bytes | None = None) -> subprocess.CompletedProcess[bytes]:
    result = subprocess.run(["docker", *args], capture_output=True, timeout=timeout, input=input_bytes)
    if check and result.returncode:
        raise RuntimeError(f"docker {args[0]} failed: {result.stderr.decode(errors='replace')[:500]}")
    return result


def compose(*args: str, timeout: int = 600) -> subprocess.CompletedProcess[bytes]:
    if not ENV_FILE.is_file():
        raise RuntimeError(f"journal-e8: missing {ENV_FILE}; compose is not started without it")
    result = subprocess.run(
        ["docker", "compose", "--project-name", "metrilark-ci", "--profile", "journal", "--env-file", str(ENV_FILE), "-f", "docker-compose.dev.yml", *args],
        cwd=ROOT, capture_output=True, timeout=timeout,
    )
    combined = (result.stderr + result.stdout).decode(errors="replace").lower()
    if result.returncode and any(marker in combined for marker in MEMORY_MARKERS):
        raise SystemExit(
            "Docker refused the 3 GiB primary or the 1 GiB standby. "
            "The limits were not lowered."
        )
    return result


def compose_ok(*args: str, timeout: int = 600) -> None:
    result = compose(*args, timeout=timeout)
    if result.returncode:
        raise RuntimeError(
            f"journal-e8: compose {' '.join(args)} failed\n"
            f"{result.stderr.decode(errors='replace')[-2000:]}\n{result.stdout.decode(errors='replace')[-2000:]}"
        )


def e5_volume_exists() -> bool:
    """Is the E5 cache volume of this worktree still there? Foreign volumes do not count."""
    result = docker("volume", "ls", "-q", check=False)
    names = result.stdout.decode().split()
    return E5_VOLUME in names


def build_argv(name: str, registry: Path, out: Path) -> list[str]:
    """docker argv of the binary build: /target is the S8 cache volume of this worktree."""
    return [
        "run", "--rm", "--name", name,
        "-v", f"{ROOT}:/src:ro",
        "-v", f"{registry}:/usr/local/cargo/registry:ro",
        "-v", f"{CACHE_VOLUME}:/target",
        "-v", f"{out}:/out",
        "-e", "CARGO_TARGET_DIR=/target",
        "-e", "SQLX_OFFLINE=true",
        "-e", "RUSTUP_TOOLCHAIN=1.99.1",
        "-e", "CARGO_NET_OFFLINE=true",
        "-e", "CARGO_BUILD_JOBS=4",
        "-w", "/src",
        RUST_IMAGE,
        "sh", "-c", BUILD_SCRIPT,
    ]


def build_binaries() -> None:
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    subprocess.run(["cargo", "fetch", "--locked"], cwd=ROOT, env=env, check=True)
    registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry"
    out = OUT_DIR
    out.mkdir(parents=True, exist_ok=True)
    name = f"metrilark-journal-s8-build-{uuid.uuid4().hex[:12]}"
    docker(*build_argv(name, registry, out), timeout=1800)
    for binary in ("metrilark", "metrilark-journal-init"):
        if not (out / binary).is_file():
            raise RuntimeError(f"journal-e8: {binary} was not built")
    print(f"journal-e8-build: linux debug test-hooks binaries, cache volume {CACHE_VOLUME} of {ROOT}", flush=True)


def up() -> None:
    os.environ["METRILARK_TEST_GUARD_RETURN_STREAK_MS"] = "1000"
    os.environ["METRILARK_TEST_GUARD_RETURN_SPACING_MS"] = "1000"
    os.environ["METRILARK_E8_ROOT"] = str(ROOT)
    os.environ["METRILARK_CI_ENV_FILE"] = str(ENV_FILE)
    (ROOT / "target/ci/services-up").unlink(missing_ok=True)
    compose_ok("down", "-v", "--remove-orphans", timeout=180)
    start()


def start() -> None:
    """The ordered bring-up of the `journal` profile: the one-shot migrate and init
    services cannot ride a plain `up --wait`, so E8 and ensure_services share this."""
    os.environ["METRILARK_DEV_JOURNAL_BIN"] = str(OUT_DIR / "metrilark")
    os.environ["METRILARK_DEV_JOURNAL_INIT_BIN"] = str(OUT_DIR / "metrilark-journal-init")
    os.environ.pop("CARGO_TARGET_DIR", None)
    compose_ok("up", "-d", "--wait", "--quiet-pull", "journal-pg", "journal-pg-standby", timeout=300)
    for service in ("journal-migrate", "journal-init", "journal-sampler-auth"):
        compose_ok("up", "--no-deps", "--abort-on-container-exit", "--exit-code-from", service, service, timeout=300)
    compose_ok("up", "-d", "--wait", "--no-deps", "journal-guard", "journal-guard-standby", timeout=180)


def down() -> None:
    (ROOT / "target/ci/services-up").unlink(missing_ok=True)
    result = compose("down", "-v", "--remove-orphans", timeout=180)
    if result.returncode:
        sys.stderr.write(result.stderr.decode(errors="replace")[-1000:])


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run(
        [*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True, capture_output=True, timeout=1800, check=True,
    )
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(
            f"journal-e8: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} extra={sorted(names - EXPECTED_TESTS)}"
        )
    return names


def run_tests() -> int:
    step = Path("/tmp/metrilark-e8-step")
    step.unlink(missing_ok=True)
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    env["SQLX_OFFLINE"] = "true"
    names = selected_tests(env)
    result = subprocess.run(
        [*CARGO, "--", "--ignored", "--test-threads=1"],
        cwd=ROOT, env=env, text=True, capture_output=True, timeout=3600,
    )
    sys.stdout.write(result.stdout[-16000:])
    sys.stderr.write(result.stderr[-4000:])
    summary = parse_summary(result.stdout)
    if result.returncode or summary != (len(names), 0, 0, 0, 0):
        raise RuntimeError(f"journal-e8: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
    return summary[0]


def parse_summary(output: str) -> tuple[int, ...] | None:
    summaries = re.findall(
        r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out",
        output, re.M,
    )
    return tuple(map(int, summaries[0])) if len(summaries) == 1 else None


def run() -> int:
    kept = e5_volume_exists()
    # Earlier steps may have left the journal services running on the previous build.
    down()
    build_binaries()
    try:
        up()
        passed = run_tests()
    finally:
        down()
        if kept and not e5_volume_exists():
            raise RuntimeError(f"journal-e8: {E5_VOLUME} disappeared")
    print(f"journal-e8: dev compose primary 3 GiB + standby 1 GiB, {passed}/{len(EXPECTED_TESTS)} E8 tests PASS", flush=True)
    return passed


def services() -> None:
    """Journal cluster for the other live steps, beside the services already up."""
    compose_ok("rm", "--stop", "--force", *BINARY_CONSUMERS, timeout=180)
    build_binaries()
    start()
    print("journal-services: primary + synchronous standby, migrations, bootstrap and both guards are up", flush=True)


if __name__ == "__main__":
    if sys.argv[1:] == ["--services"]:
        services()
        raise SystemExit(0)
    if sys.argv[1:]:
        raise SystemExit("usage: journal_e8.py [--services]")
    raise SystemExit(0 if run() == len(EXPECTED_TESTS) else 1)
