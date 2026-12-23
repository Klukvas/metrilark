"""Offline tests of release-features and the stand's build command (4-14 S4).

No cargo run: the `cargo tree` parser, the `[[bin]]` discovery from
`cargo metadata`, the marker checks and the single build command of the
stand's artifact.
"""
from __future__ import annotations

import re
import runpy
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
FEATURES = runpy.run_path(str(ROOT / "scripts/ci/release_features.py"))
BUILD = runpy.run_path(str(ROOT / "scripts/ci/staging_build.py"))
TEST_HOOKS, FAKE = FEATURES["TEST_HOOKS"], FEATURES["FAKE_PROVIDERS"]

TREE = """\
metrilark-api v0.1.0 (/w/crates/api) [default,fake-providers]
metrilark-core v0.1.0 (/w/crates/core) [fake-providers,test-hooks]
metrilark-testkit v0.1.0 (/w/crates/testkit) [fake-provider]
metrilark-hooks v0.1.0 (/w/crates/hooks) [test-hooks-extra]
serde v1.0.0 []
tokio v1.0.0 [default,rt]
"""


def target(name: str, kind: str = "bin", required: list[str] | None = None) -> dict:
    found = {"name": name, "kind": [kind]}
    if required:
        found["required-features"] = required
    return found


METADATA = {
    "workspace_root": "/w",
    "packages": [
        {"name": "metrilark-api", "manifest_path": "/w/crates/api/Cargo.toml",
         "targets": [target("api"), target("process", "test")]},
        {"name": "metrilark-ingestion", "manifest_path": "/w/crates/ingestion/Cargo.toml",
         "targets": [target("metrilark_ingestion", "lib"), target("metrilark-journal-init"),
                     target("metrilark-journal-readback")]},
        {"name": "metrilark-testkit", "manifest_path": "/w/crates/testkit/Cargo.toml",
         "targets": [target("metrilark_testkit", "lib"), target("fake-provider", required=["fake-provider"])]},
        {"name": "metrilark-core", "manifest_path": "/w/crates/core/Cargo.toml",
         "targets": [target("metrilark_core", "lib")]},
        {"name": "metrilark-tracing-lint", "manifest_path": "/w/scripts/ci/tracing-lint/Cargo.toml",
         "targets": [target("metrilark-tracing-lint")]},
    ],
}


class TreeParserTests(unittest.TestCase):
    def test_control_lines_are_read(self) -> None:
        self.assertTrue(FEATURES["parser_is_sound"]())

    def test_offenders_match_whole_feature_names_only(self) -> None:
        offenders = FEATURES["tree_offenders"](TREE, ("test-hooks", "fake-providers"))
        self.assertEqual(offenders, [
            ("fake-providers", "metrilark-api v0.1.0"),
            ("fake-providers", "metrilark-core v0.1.0"),
            ("test-hooks", "metrilark-core v0.1.0"),
        ])
        # `fake-provider` (testkit) is not `fake-providers`, nor `test-hooks-extra` `test-hooks`.
        self.assertEqual(FEATURES["tree_offenders"](TREE, ("fake-provider",)),
                         [("fake-provider", "metrilark-testkit v0.1.0")])

    def test_a_clean_graph_has_no_offenders(self) -> None:
        clean = "serde v1.0.0 []\nmetrilark-api v0.1.0 (/w/crates/api) [default]\nnot a tree line\n"
        self.assertEqual(FEATURES["tree_offenders"](clean, ("test-hooks", "fake-providers")), [])


class ReleaseBinaryTests(unittest.TestCase):
    def test_every_shipped_bin_without_required_features_is_checked(self) -> None:
        self.assertEqual(FEATURES["release_binaries"](METADATA), {
            "metrilark-api": ["api"],
            "metrilark-ingestion": ["metrilark-journal-init", "metrilark-journal-readback"],
        })

    def test_the_floor_names_the_product_binaries(self) -> None:
        self.assertLessEqual({"api", "ingest", "worker", "metrilark"}, FEATURES["EXPECTED_RELEASE"])
        self.assertNotIn("fake-provider", FEATURES["EXPECTED_RELEASE"])

    def test_both_features_build_and_test_the_cli_as_a_service(self) -> None:
        # G-26 (4-08 S5): the journal guard's test-hooks build gets the
        # positive control and the refusal tests of api, ingest and worker.
        for feature in (TEST_HOOKS, FAKE):
            self.assertEqual(feature.binaries.get("metrilark-cli"), "metrilark", feature.name)
        cli_refusals = {test for test in TEST_HOOKS.tests if test.startswith("metrilark-cli::")}
        self.assertEqual(cli_refusals, {
            "metrilark-cli::journal_guard_boundary test_hooks::refuses_to_start_in_production",
            "metrilark-cli::journal_guard_boundary test_hooks::refuses_staging_local",
        })


class OpsFakeProvidersTests(unittest.TestCase):
    """crates/ops has a test-only `fake-providers`; a release build must never switch it on."""

    def test_ops_is_a_covered_feature_crate(self) -> None:
        self.assertIn("metrilark-ops", FAKE.crates)
        self.assertIn("metrilark-ops", TEST_HOOKS.crates)

    def test_ops_with_fake_providers_in_a_release_graph_is_red(self) -> None:
        release = "metrilark-ops v0.1.0 (/w/crates/ops) [default,fake-providers]\nserde v1.0.0 []\n"
        self.assertEqual(FEATURES["tree_offenders"](release, (FAKE.name,)),
                         [("fake-providers", "metrilark-ops v0.1.0")])
        self.assertEqual(FEATURES["tree_offenders"]("metrilark-ops v0.1.0 (/w/crates/ops) [default]\n", (FAKE.name,)), [])

    def test_the_declaration_check_reads_ops_and_the_cli_forwarding(self) -> None:
        def package(features: dict, dependencies: list | None = None) -> dict:
            return {"features": features, "dependencies": dependencies or []}

        def graph(ops_features: dict, cli_forwards: list) -> dict:
            packages = {name: package({FAKE.name: []}) for name in FAKE.crates}
            packages["metrilark-ops"] = package(ops_features)
            packages.update({name: package({FAKE.name: []}) for name in FAKE.binaries})
            packages["metrilark-cli"] = package(
                {FAKE.name: cli_forwards},
                [{"name": "metrilark-ops", "kind": None, "features": []}])
            return packages

        check = FEATURES["check_declared"]
        self.assertEqual(check(FAKE, graph({FAKE.name: []}, ["metrilark-ops/fake-providers"])), 0)
        self.assertEqual(check(FAKE, graph({}, ["metrilark-ops/fake-providers"])), 1)
        self.assertEqual(check(FAKE, graph({FAKE.name: []}, [])), 1)


class OpsTestHooksTests(unittest.TestCase):
    """crates/ops `test-hooks`: ssh from the program path on the step 9 stand only."""

    def test_ops_with_test_hooks_in_a_release_graph_is_red(self) -> None:
        release = "metrilark-ops v0.1.0 (/w/crates/ops) [default,test-hooks]\nserde v1.0.0 []\n"
        self.assertEqual(FEATURES["tree_offenders"](release, (TEST_HOOKS.name,)),
                         [("test-hooks", "metrilark-ops v0.1.0")])

    def test_the_cli_must_forward_ops_test_hooks(self) -> None:
        def package(features: dict, dependencies: list | None = None) -> dict:
            return {"features": features, "dependencies": dependencies or []}

        def graph(cli_forwards: list) -> dict:
            packages = {name: package({TEST_HOOKS.name: []}) for name in TEST_HOOKS.crates}
            packages.update({name: package({TEST_HOOKS.name: []}) for name in TEST_HOOKS.binaries})
            packages["metrilark-cli"] = package(
                {TEST_HOOKS.name: cli_forwards},
                [{"name": "metrilark-ops", "kind": None, "features": []}])
            return packages

        check = FEATURES["check_declared"]
        self.assertEqual(check(TEST_HOOKS, graph(["metrilark-ops/test-hooks"])), 0)
        self.assertEqual(check(TEST_HOOKS, graph([])), 1)

    def test_the_path_branch_carries_the_core_marker(self) -> None:
        source = (ROOT / "crates/ops/src/fencing/node.rs").read_text()
        gated = source.split('#[cfg(feature = "test-hooks")]\nfn ssh_program', 1)[1].split("\n}\n", 1)[0]
        self.assertIn("metrilark_core::test_hooks::marker()", gated)
        self.assertIn('"ssh"', gated)
        self.assertEqual(source.count('"ssh"'), 1, "the program-path ssh exists only in the gated branch")
        manifest = (ROOT / "crates/ops/Cargo.toml").read_text()
        self.assertIn('test-hooks = ["metrilark-core/test-hooks"]', manifest)


class MarkerTests(unittest.TestCase):
    def test_markers_are_the_strings_the_crates_define(self) -> None:
        self.assertEqual(TEST_HOOKS.marker, b"MLK_TEST_HOOKS_BUILD")
        self.assertEqual(FAKE.marker, b"MLK_FAKE_PROVIDERS_BUILD")
        source = (ROOT / "crates/core/src/fake_providers.rs").read_text()
        self.assertIn('"MLK_FAKE_PROVIDERS_BUILD"', source)

    def test_present_and_absent_markers(self) -> None:
        check = FEATURES["marker_problems"]
        stand = b"..MLK_FAKE_PROVIDERS_BUILD.."
        self.assertEqual(check("api", stand, present=(FAKE,), absent=(TEST_HOOKS,)), [])
        self.assertEqual(check("api", b"plain", present=(FAKE,)), ["api lacks the `fake-providers` marker"])
        both = stand + b"MLK_TEST_HOOKS_BUILD"
        self.assertEqual(check("api", both, absent=(TEST_HOOKS, FAKE)),
                         ["api contains the `test-hooks` marker", "api contains the `fake-providers` marker"])
        self.assertEqual(check("api", b"plain", absent=(TEST_HOOKS, FAKE)), [])


class StagingBuildTests(unittest.TestCase):
    def test_one_release_command_with_fake_providers_and_never_test_hooks(self) -> None:
        command = BUILD["command"]()
        self.assertEqual(command[:4], ["cargo", "build", "--release", "--locked"])
        self.assertEqual(command[command.index("--target-dir") + 1], "target/staging-local")
        features = command[command.index("--features") + 1].split(",")
        self.assertEqual(sorted(features), sorted(
            [f"{package}/fake-providers" for package in BUILD["SERVICES"]] + ["metrilark-testkit/fake-provider"]))
        self.assertNotIn("test-hooks", " ".join(command))
        self.assertNotIn("--all-features", command)
        bins = [command[index + 1] for index, arg in enumerate(command) if arg == "--bin"]
        self.assertEqual(bins, ["api", "ingest", "worker", "metrilark", "fake-provider"])

    def test_cargo_tree_reads_the_same_selection_as_the_build(self) -> None:
        selection = BUILD["selection"]()
        command = BUILD["command"]()
        start = command.index(selection[0])
        self.assertEqual(command[start:start + len(selection)], selection)

    def test_the_stand_services_are_the_fake_feature_binaries(self) -> None:
        self.assertEqual(BUILD["SERVICES"], FAKE.binaries)
        self.assertEqual(set(BUILD["binaries"](Path("/r"))),
                         {"api", "ingest", "worker", "metrilark", "fake-provider"})
        self.assertEqual(BUILD["binaries"](Path("/r"))["worker"], Path("/r/target/staging-local/release/worker"))

    def test_staging_up_builds_only_through_staging_build(self) -> None:
        script = (ROOT / "scripts/dev/staging-up.sh").read_text()
        self.assertIn('python3 -I "$ROOT/scripts/ci/staging_build.py"', script)
        self.assertIn('python3 -I "$ROOT/scripts/ci/staging_build.py" --linux', script)
        self.assertNotIn("cargo build", script)


class LinuxBuildTests(unittest.TestCase):
    """`staging_build.py --linux`: the full journal's container binaries (4-14 S6)."""

    def argv(self) -> list[str]:
        return BUILD["linux_argv"]("n", Path("/r"), Path("/reg"), "metrilark-journal-stand-cargo-x", "rust@sha256:d")

    def test_release_without_features_offline_and_locked_in_the_pinned_image(self) -> None:
        argv = self.argv()
        script = argv[-1]
        builds = [part for part in re.split(r"; | && ", script) if "cargo build" in part]
        self.assertEqual(builds, [
            "cargo build --locked --offline --release -p metrilark-cli --bin metrilark",
            "cargo build --locked --offline --release -p metrilark-ingestion --bin metrilark-journal-init"])
        self.assertNotIn("--features", script)
        self.assertNotIn("--all-features", script)
        self.assertEqual(argv[argv.index("-w") + 2], "rust@sha256:d")
        self.assertIn("/reg:/usr/local/cargo/registry:ro", argv)
        self.assertIn("/r:/src:ro", argv)
        self.assertIn("CARGO_NET_OFFLINE=true", argv)

    def test_the_rust_image_and_cache_volume_are_the_journal_builds_of_this_worktree(self) -> None:
        journal = BUILD["journal_builds"]()
        self.assertTrue(journal.RUST_IMAGE.startswith("rust:1.99.1-slim-bookworm@sha256:"))
        volume = journal.cache_volume(BUILD["LINUX_CACHE_STEP"], ROOT)
        self.assertRegex(volume, r"^metrilark-journal-stand-cargo-[0-9a-f]{12}$")
        self.assertNotIn(volume, {journal.cache_volume(step, ROOT) for step in ("e5", "s8")})
        self.assertNotEqual(volume, journal.cache_volume(BUILD["LINUX_CACHE_STEP"], Path("/elsewhere")))

    def test_binaries_land_by_rename_where_compose_env_points(self) -> None:
        argv = self.argv()
        self.assertIn("/r/target/staging-local/linux:/out", argv)
        self.assertEqual(argv[argv.index(f"metrilark-journal-stand-cargo-x:/target") - 1], "-v")
        script = argv[-1]
        # A running guard executes the bind-mounted file: a new inode, never an overwrite.
        self.assertIn("cp /target/release/$b /out/$b.new && mv -f /out/$b.new /out/$b", script)
        self.assertEqual(BUILD["linux_binaries"](Path("/r")), {
            "metrilark": Path("/r/target/staging-local/linux/metrilark"),
            "metrilark-journal-init": Path("/r/target/staging-local/linux/metrilark-journal-init")})

    def test_a_feature_marker_in_a_linux_binary_is_refused(self) -> None:
        problems = BUILD["marker_problems"]
        self.assertEqual(problems("metrilark", b"plain release"), [])
        for marker in (TEST_HOOKS.marker, FAKE.marker, b"METRILARK_TEST_GUARD_RETURN_STREAK_MS"):
            with self.subTest(marker=marker):
                self.assertEqual(problems("metrilark", b"x" + marker + b"y"),
                                 [f"metrilark carries {marker.decode()}"])
        self.assertLessEqual({TEST_HOOKS.marker, FAKE.marker}, set(BUILD["FORBIDDEN_MARKERS"]))


if __name__ == "__main__":
    unittest.main()
