#!/usr/bin/env python3
"""Build-only features exist and work, reach the local stand's artifact as
intended, and never reach a release build (G-26, ADR-0009, tickets 1-11,
4-04 and 4-14).

Two features, each checked from both sides, so a check cannot pass by having
nothing to check. Marker strings (`MLK_TEST_HOOKS_BUILD`,
`MLK_FAKE_PROVIDERS_BUILD`) stand for the features in binaries:

- `test-hooks` (1-11): test hooks of the binaries `api`, `ingest`, `worker`,
  the `metrilark` CLI (journal guard timings of E4; 4-08 S5) and of the hook
  crates of 2-02 (ingestion), 3-04 (query), processing and metering (3-07
  crash hooks), and ops (the restore step 9 stand: recovery steps look ssh
  up on the program path; that branch references the core marker itself, so
  any binary carrying it fails the release check).
- `fake-providers` (4-04, 4-14): the `fake` payment provider of `api`
  (metrilark-billing, metrilark-storage, the marker in metrilark-core) and the start-up gate of
  `api`, `ingest`, `worker` and the `metrilark` CLI (journal guard).

1. Declared and forwarded: `cargo metadata` shows the feature on its binaries
   and crates, and each binary's feature switches on the feature crates it
   links; a feature crate a binary has only as a dev-dependency carries the
   feature on that dev-dependency.
2. Works (positive control): a debug build with the feature contains its
   marker string and not the other feature's marker, and the feature's tests
   exist and pass, among them the binaries' refusal to start where the build
   may not run (test hooks: production, unset, staging-local; fake
   providers: anything but test and staging-local, or without a signing
   key). Those builds go to their own target directory, so the binaries
   other steps use stay plain. The control is a debug build and the release
   check below a release build: a marker is a used string constant, kept by
   both profiles.
3. The stand's artifact (4-14 S4), built by scripts/ci/staging_build.py, the
   command staging-up.sh runs: its feature graph enables `fake-providers`
   and never `test-hooks`; every service binary carries the `fake-providers`
   marker and no stand binary (the `fake-provider` process included) carries
   the `test-hooks` marker. `salt-rotator` is the `worker` file under another
   name (ADR-0005 §3), so the `worker` check covers it.
4. Absent from release: the release feature graph (`cargo tree`, normal and
   build edges, default features) enables neither feature anywhere, and no
   release binary contains either marker. Release binaries are every
   `[[bin]]` of `cargo metadata` under crates/ (decision D-13 of 4-14), not a
   hand list: a binary that needs `required-features` is not in a default
   release build (`fake-provider`), and scripts/ci/tracing-lint is a CI tool
   that never ships.

Usage: python3 -I scripts/ci/release_features.py
"""
from __future__ import annotations

import importlib.util
import json
import re
import subprocess
import sys
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType


@dataclass(frozen=True)
class Feature:
    name: str
    marker: bytes  # searched for verbatim; see crates/core/src/<feature>.rs
    binaries: dict[str, str]  # package -> binary built with the feature
    crates: tuple[str, ...]  # library crates that declare the feature
    tests: frozenset[str]  # must exist in the feature build; a filter could match too few
    test_crates: tuple[str, ...] = ("metrilark-core",)  # library tests run with the binaries'

    @property
    def filter(self) -> str:
        return f"test(/{self.name.replace('-', '_')}::/)"


SERVICES = {"metrilark-api": "api", "metrilark-ingest": "ingest", "metrilark-worker": "worker"}
TEST_HOOKS_REFUSALS = ("refuses_to_start_in_production", "refuses_staging_local")
TEST_HOOKS = Feature(
    name="test-hooks",
    marker=b"MLK_TEST_HOOKS_BUILD",
    binaries={**SERVICES, "metrilark-cli": "metrilark"},
    crates=("metrilark-core", "metrilark-ingestion", "metrilark-query", "metrilark-processing", "metrilark-metering",
            "metrilark-ops"),
    tests=frozenset(
        {f"{package}::process test_hooks::{test}" for package in SERVICES for test in TEST_HOOKS_REFUSALS}
        | {f"metrilark-cli::journal_guard_boundary test_hooks::{test}" for test in TEST_HOOKS_REFUSALS}
    ),
)
FAKE_PROVIDERS = Feature(
    name="fake-providers",
    marker=b"MLK_FAKE_PROVIDERS_BUILD",
    binaries={**SERVICES, "metrilark-cli": "metrilark"},
    crates=("metrilark-core", "metrilark-billing", "metrilark-storage", "metrilark-ops"),
    test_crates=("metrilark-core", "metrilark-storage"),
    tests=frozenset(
        {f"metrilark-api::process fake_providers::{test}"
         for test in ("refuses_to_start_outside_test_env", "refuses_to_start_without_signing_key")}
        | {f"{package}::process fake_providers::refuses_to_start_outside_test_env"
           for package in ("metrilark-ingest", "metrilark-worker")}
    ),
)
FEATURES = (TEST_HOOKS, FAKE_PROVIDERS)
# Binaries the release check must find among the [[bin]] of cargo metadata:
# a floor, so a misread manifest cannot shrink the check to nothing.
EXPECTED_RELEASE = frozenset({"api", "ingest", "worker", "metrilark",
                              "metrilark-journal-init", "metrilark-journal-readback",
                              "metrilark-seed-sink"})
SHIPPED_DIR = "crates"
CONTROL_TARGET = Path("target/test-hooks")
ROOT = Path(__file__).resolve().parents[2]

LINE = re.compile(r"^(?P<package>\S+ v\S+).*\[(?P<features>[^\]]*)\]")


def cargo(*args: str) -> str:
    """stdout of a cargo command; its stderr goes to the CI log, so a failure says why."""
    return subprocess.run(["cargo", *args], check=True, stdout=subprocess.PIPE, text=True).stdout


def fail(message: str) -> int:
    print(f"release features: {message}", file=sys.stderr)
    return 1


def check_declared(feature: Feature, packages: dict[str, dict]) -> int:
    name = feature.name
    features = {package: packages[package]["features"] for package in packages}
    missing = [p for p in [*feature.binaries, *feature.crates] if name not in features.get(p, {})]
    if missing:
        return fail(f"`{name}` is not declared in {', '.join(missing)}")
    # Every feature crate a binary depends on must be switched on by the
    # binary's own feature, read from the manifests rather than a table here.
    for package in feature.binaries:
        edges = [dep for dep in packages[package]["dependencies"] if dep["name"] in feature.crates]
        linked = {dep["name"] for dep in edges if dep["kind"] != "dev"}
        lacking = {f"{dep}/{name}" for dep in linked} - set(features[package][name])
        if lacking:
            return fail(f"`{package}/{name}` does not forward to {', '.join(sorted(lacking))}")
        # A dev-only feature crate is not in the binary; its tests need the
        # feature on the dev-dependency itself.
        dev_only = {dep["name"] for dep in edges if dep["kind"] == "dev"} - linked
        unforwarded = sorted(
            dep["name"] for dep in edges if dep["name"] in dev_only and name not in dep["features"]
        )
        if unforwarded:
            return fail(f"`{package}` dev-dependencies without `{name}`: {', '.join(unforwarded)}")
    print(f"release features: `{name}` declared in {len(feature.binaries) + len(feature.crates)} packages")
    return 0


def feature_args(feature: Feature) -> list[str]:
    packages = [arg for package in feature.binaries for arg in ("-p", package)]
    features = ",".join(f"{package}/{feature.name}" for package in feature.binaries)
    return [*packages, "--features", features, "--target-dir", str(CONTROL_TARGET), "--locked"]


def check_positive_control(feature: Feature) -> int:
    cargo("build", *feature_args(feature))
    others = [other for other in FEATURES if other is not feature]
    for binary in feature.binaries.values():
        content = (CONTROL_TARGET / "debug" / binary).read_bytes()
        if feature.marker not in content:
            return fail(f"{binary} was built with `{feature.name}` but has no marker: the control is broken")
        for other in others:
            if other.marker in content:
                return fail(f"{binary} built with `{feature.name}` also carries the `{other.name}` marker")
    args = feature_args(feature)
    listed = json.loads(cargo("nextest", "list", *args, "--message-format", "json", "-E", feature.filter))
    found = {
        f"{suite['binary-id']} {name}"
        for suite in listed["rust-suites"].values()
        for name, case in suite["testcases"].items()
        if case["filter-match"]["status"] == "matches"
    }
    if feature.tests - found:
        return fail(f"missing {feature.name} tests: {', '.join(sorted(feature.tests - found))}")
    crates = [arg for package in feature.test_crates for arg in ("-p", package)]
    # --no-tests=fail: an empty filter would be a silent pass.
    subprocess.run(
        ["cargo", "nextest", "run", *args, *crates, "--no-tests=fail", "-E", feature.filter],
        check=True,
    )
    print(f"release features: `{feature.name}` positive control ok "
          f"(marker in {len(feature.binaries)} binaries, {feature.filter} tests pass)")
    return 0


def enabled(line: str, feature: str) -> str | None:
    match = LINE.match(line)
    if match and feature in (item.strip() for item in match.group("features").split(",")):
        return match.group("package")
    return None


def parser_is_sound() -> bool:
    """Control lines: a parser that reads nothing would pass every graph."""
    for feature in FEATURES:
        control = f"metrilark-api v0.1.0 (/x/crates/api) [default,{feature.name}]"
        if enabled(control, feature.name) is None or enabled("metrilark-api v0.1.0 (/x) [default]", feature.name):
            return False
    return True


def tree_offenders(tree: str, names: Iterable[str]) -> list[tuple[str, str]]:
    """(feature, package) for every node of a `cargo tree` listing that enables one of `names`."""
    return sorted({(name, package) for name in names for line in tree.splitlines()
                   if (package := enabled(line, name))})


def feature_tree(*selection: str) -> str:
    return cargo("tree", *selection, "--locked", "-e", "normal,build", "--prefix", "none", "-f", "{p} [{f}]")


def release_binaries(metadata: dict) -> dict[str, list[str]]:
    """package -> its shipped [[bin]] targets: under crates/, no required-features."""
    root = Path(metadata["workspace_root"]) / SHIPPED_DIR
    shipped: dict[str, list[str]] = {}
    for package in metadata["packages"]:
        if not Path(package["manifest_path"]).is_relative_to(root):
            continue
        bins = [target["name"] for target in package["targets"]
                if "bin" in target["kind"] and not target.get("required-features")]
        if bins:
            shipped[package["name"]] = bins
    return shipped


def marker_problems(label: str, content: bytes, present: Iterable[Feature] = (),
                    absent: Iterable[Feature] = ()) -> list[str]:
    problems = [f"{label} lacks the `{feature.name}` marker" for feature in present
                if feature.marker not in content]
    problems += [f"{label} contains the `{feature.name}` marker" for feature in absent
                 if feature.marker in content]
    return problems


def load_staging_build() -> ModuleType:
    name = "metrilark_staging_build"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name("staging_build.py"))
        if spec is None or spec.loader is None:
            raise RuntimeError("cannot load staging_build.py next to release_features.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


def report(problems: list[str]) -> int:
    for problem in problems:
        print(f"release features: {problem}", file=sys.stderr)
    return 1 if problems else 0


def check_staging_local() -> int:
    stand = load_staging_build()
    tree = feature_tree(*stand.selection())
    problems = [f"`{name}` is enabled in the stand's build of {package}"
                for name, package in tree_offenders(tree, (TEST_HOOKS.name,))]
    if not tree_offenders(tree, (FAKE_PROVIDERS.name,)):
        problems.append("the stand's graph enables no `fake-providers`: the check reads the wrong build")
    if problems:
        return report(problems)
    stand.build(ROOT)
    for binary, path in stand.binaries(ROOT).items():
        present = (FAKE_PROVIDERS,) if binary in stand.SERVICES.values() else ()
        problems += marker_problems(f"{stand.TARGET_DIR}/release/{binary}", path.read_bytes(),
                                    present=present, absent=(TEST_HOOKS,))
    if problems:
        return report(problems)
    print(f"release features: the stand's artifact ({stand.TARGET_DIR}) has `fake-providers` in "
          f"{len(stand.SERVICES)} service binaries and `test-hooks` in none of {len(stand.binaries(ROOT))}")
    return 0


def check_release(metadata: dict) -> int:
    tree = feature_tree("--workspace")
    offenders = tree_offenders(tree, (feature.name for feature in FEATURES))
    if offenders:
        return report([f"`{name}` is enabled in a release build of {package}" for name, package in offenders])
    shipped = release_binaries(metadata)
    binaries = [binary for bins in shipped.values() for binary in bins]
    if EXPECTED_RELEASE - set(binaries):
        return fail(f"release binaries missing from cargo metadata: {', '.join(sorted(EXPECTED_RELEASE - set(binaries)))}")
    packages = [arg for package in shipped for arg in ("-p", package)]
    cargo("build", "--release", "--locked", *packages, "--bins")
    problems = [problem for binary in binaries
                for problem in marker_problems(f"target/release/{binary}",
                                               (Path("target/release") / binary).read_bytes(), absent=FEATURES)]
    if problems:
        return report(problems)
    names = " and ".join(f"`{feature.name}`" for feature in FEATURES)
    print(f"release features: {names} off in the release graph ({len(tree.splitlines())} nodes) "
          f"and absent from {len(binaries)} release binaries ({', '.join(sorted(binaries))})")
    return 0


def main() -> int:
    metadata = json.loads(cargo("metadata", "--format-version", "1", "--no-deps", "--locked"))
    packages = {package["name"]: package for package in metadata["packages"]}
    for feature in FEATURES:
        if check_declared(feature, packages):
            return 1
    if not parser_is_sound():
        return fail("control lines misread, the parser is broken")
    for feature in FEATURES:
        if check_positive_control(feature):
            return 1
    if check_staging_local():
        return 1
    return check_release(metadata)


if __name__ == "__main__":
    sys.exit(main())
