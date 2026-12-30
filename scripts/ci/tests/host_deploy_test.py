"""Tests of the single host's deploy (stage 6, docs/plans/stage-6/single-host.md п. 5-7):
scripts/deploy/host-deploy.sh through --dry-run and its pure functions,
scripts/deploy/host_secrets.py, release_secrets.py for the single node, the
placeholder scan, the standby, backup and rollback decisions (the gate has
deploy_gate_test.py). No Docker, network or root: a dry run reads host state
only under METRILARK_DEPLOY_DRY_ROOT.
"""
from __future__ import annotations

import base64
import importlib.util
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
HOST_DEPLOY = ROOT / "scripts/deploy/host-deploy.sh"
GATE = ROOT / "scripts/deploy/deploy-gate.sh"
SHA = "0123456789abcdef0123456789abcdef01234567"
CANARY = "canary-value-7f3a9c"
ROLLOUT = ["migrate", "migrate-clickhouse", "worker", "api", "ingest", "web", "caddy", "tracker-alias"]
RELEASE = ["preflight", "pull", "secrets", "install", "backup", "data", *ROLLOUT, "record"]
ROLLBACK = ["preflight", "restore", "tracker-alias", "caddy", "web", "ingest", "api", "worker", "record"]
GATE_FILES = ("etc/metrilark/node-environment", "etc/metrilark/recovery.json", "etc/metrilark/recovery-compare.json")
STUBBED = ("ssh", "scp", "docker", "curl", "wget", "zstd", "psql", "pg_basebackup", "systemctl", "flock")
LATER_STATE = ("var/lib/metrilark/releases.log", "srv/control-pg/PG_VERSION", "srv/journal/slot_a/host.record",
               "srv/journal/slot_b/pgdata/PG_VERSION", "var/lib/metrilark/backups/pgbackrest-detached",
               "etc/metrilark/store/generated.env")
TEST_PATH = {"PATH": os.environ.get("PATH", "")}


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def run_ok(arguments: list[str]) -> str:
    return subprocess.run(arguments, capture_output=True, text=True, timeout=30, check=True, env=TEST_PATH).stdout


# Stand-ins for util-linux's flock and setsid (absent on some machines): the
# same system calls, flock(2) on an inherited descriptor and setsid(2) before exec.
HOST_SECRETS = load("host_secrets_under_test", "scripts/deploy/host_secrets.py")
MANIFEST = HOST_SECRETS.load_manifest()
ISSUED = HOST_SECRETS.issued_names(MANIFEST)


class Scratch(unittest.TestCase):
    def setUp(self) -> None:
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.stubs = self.root / "bin"
        self.calls = self.root / "calls.log"
        self.stubs.mkdir()
        self.calls.touch()
        for tool in STUBBED:
            path = self.stubs / tool
            path.write_text(f"#!/bin/sh\necho \"{tool} $*\" >> '{self.calls}'\nexit 97\n")
            path.chmod(stat.S_IRWXU)
        self.host = self.root / "host"
        self.host.mkdir()

    def put(self, relative: str, text: str = "x\n") -> Path:
        path = self.host / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def deploy(self, *arguments: str) -> subprocess.CompletedProcess[str]:
        env = {"PATH": f"{self.stubs}{os.pathsep}{TEST_PATH['PATH']}", "METRILARK_DEPLOY_DRY_ROOT": str(self.host)}
        return subprocess.run(["bash", str(HOST_DEPLOY), *arguments], capture_output=True, text=True, env=env,
                              timeout=60, check=False)

    def plan(self, *arguments: str) -> tuple[list[str], dict[str, str]]:
        result = self.deploy("--dry-run", *arguments)
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = result.stdout.splitlines()
        self.assertEqual(lines[-1], f"result: ok release={SHA}")
        steps = [re.fullmatch(r"step ([a-z-]+): (.+)", line) for line in lines[:-1]]
        self.assertTrue(all(steps), lines)
        return [m.group(1) for m in steps if m], {m.group(1): m.group(2) for m in steps if m}

    def no_tool_ran(self) -> None:
        self.assertEqual(self.calls.read_text(), "")


class PlanTests(Scratch):
    def test_first_run_plan_order_and_wording(self) -> None:
        names, text = self.plan(SHA)
        self.assertEqual(names, RELEASE)
        self.assertIn("sha256 of every file", text["preflight"])
        self.assertIn("skipped", text["backup"])
        self.assertIn("initdb of control-pg and journal-pg-a", text["data"])
        self.assertIn("repo-detach 2", text["data"])
        self.assertIn("journal-init of slot A", text["migrate"])
        self.assertIn("pg_basebackup -S", text["migrate"])
        self.assertIn("then the first synchronous mode", text["migrate"])
        self.assertIn("makes every generated secret", text["secrets"])
        self.no_tool_ran()

    def test_later_run_plan_has_the_same_order_and_its_own_wording(self) -> None:
        for relative in LATER_STATE:
            self.put(relative, "repo=2\n" if relative.endswith("detached") else "18\n")
        names, text = self.plan(SHA)
        self.assertEqual(names, RELEASE)
        self.assertIn("host/backup.sh pg", text["backup"])
        self.assertIn("PGDATA kept", text["data"])
        self.assertIn("repo2 stays detached", text["data"])
        self.assertIn("with journal-pg-b", text["data"])
        self.assertIn("lost -> wiped", text["migrate"])
        self.assertNotIn("initdb", text["data"])
        self.assertIn("only missing values", text["secrets"])
        self.no_tool_ran()

    def test_restart_flag_changes_only_the_guard_wording(self) -> None:
        names, text = self.plan("--restart-control-plane", SHA)
        self.assertEqual(names, RELEASE)
        self.assertIn("accepted by --restart-control-plane", text["pull"])

    def test_rollback_never_runs_data_or_a_migration(self) -> None:
        names, text = self.plan("--rollback", SHA)
        self.assertEqual(names, ROLLBACK)
        self.assertFalse({"data", "migrate", "migrate-clickhouse", "backup", "secrets"} & set(names))
        self.assertIn("control-pg is not recreated", text["restore"])
        self.no_tool_ran()

    def test_the_rollback_functions_call_no_migration(self) -> None:
        script = host_source()
        body = re.search(r"^rollback_plan\(\) \{\n(?P<body>.*?)^\}\n", script, re.M | re.S)
        assert body is not None
        functions = re.findall(r'" (\w+)$', body.group("body"), re.M)
        self.assertEqual(functions, ["rollback_preflight", "restore", "tracker_back", "caddy", "web", "ingest", "api",
                                     "worker_back", "record"])
        # backup.sh repo-idle (activate) waits for the pgBackRest lock; the backup step itself never runs.
        forbidden = r"\b(migrate|schema_migrations|migrate_clickhouse|data_services|initdb_once|backup(?!\.sh)|secrets)\b"
        for name in ("rollback_preflight", "restore", "activate", "tracker_back", "worker_back", "record"):
            with self.subTest(function=name):
                match = re.search(rf"^{name}\(\) \{{(?P<body>.*?)^\}}$|^{name}\(\) \{{ (?P<line>.*) \}}$", script,
                                  re.M | re.S)
                assert match is not None
                self.assertIsNone(re.search(forbidden, match.group("body") or match.group("line") or ""))

    def test_no_secret_reaches_the_dry_run_output(self) -> None:
        self.put("etc/metrilark/store/generated.env", f"control-pg-admin={CANARY}\njournal-admin={CANARY}2\n")
        self.put("etc/metrilark/store/issued.env", f"smtp-password={CANARY}3\n")
        for arguments in ((SHA,), ("--rollback", SHA)):
            with self.subTest(arguments=arguments):
                result = self.deploy("--dry-run", *arguments)
                self.assertEqual(result.returncode, 0)
                self.assertNotIn(CANARY, result.stdout + result.stderr)


class RefusalTests(Scratch):
    def test_each_gate_file_refuses_with_exit_2(self) -> None:
        for relative in GATE_FILES:
            for link in (False, True):
                with self.subTest(file=relative, link=link):
                    path = self.host / relative
                    path.parent.mkdir(parents=True, exist_ok=True)
                    if link:
                        path.symlink_to(self.host / "missing-target")
                    else:
                        path.write_text("test\n")
                    result = self.deploy("--dry-run", SHA)
                    path.unlink()
                    self.assertEqual(result.returncode, 2)
                    self.assertEqual(result.stdout, "result: failed step=preflight exit=2\n")
                    self.assertIn(f"/{relative} exists", result.stderr)
        self.no_tool_ran()

    def test_a_wrong_call_exits_1(self) -> None:
        for arguments in ((), ("abc",), (SHA.upper(),), (SHA[:39],), ("--dry-run", SHA, SHA), ("--force", SHA),
                          ("--rollback", "--restart-control-plane", SHA), ("--dry-run",)):
            with self.subTest(arguments=arguments):
                result = self.deploy(*arguments)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, "")
        self.no_tool_ran()

    @unittest.skipIf(os.geteuid() == 0, "the refusal is for a caller without root")
    def test_a_real_run_without_root_is_refused_before_anything(self) -> None:
        result = self.deploy(SHA)
        self.assertEqual((result.returncode, result.stdout), (2, "result: failed step=preflight exit=2\n"))
        self.no_tool_ran()


class ExitCodeTests(unittest.TestCase):
    """failure_exit: the contract's codes for a step that failed."""

    def exit_for(self, step: str, status: int, mode: str = "") -> str:
        script = f'source "$1"; {mode} failure_exit "$2" "$3"'
        result = subprocess.run(["bash", "-c", script, "test", str(HOST_DEPLOY), step, str(status)],
                                capture_output=True, text=True, timeout=30, check=True)
        return result.stdout.strip()

    def test_release_codes(self) -> None:
        expected = {("preflight", 1): "2", ("pull", 77): "2", ("secrets", 77): "2",
                    ("pull", 1): "3", ("secrets", 1): "3", ("install", 1): "3", ("backup", 1): "3", ("data", 1): "3",
                    ("migrate", 1): "3", ("migrate-clickhouse", 1): "3", ("record", 1): "5"}
        for (step, status), code in expected.items():
            with self.subTest(step=step, status=status):
                self.assertEqual(self.exit_for(step, status), code)

    def test_a_refusal_after_install_is_not_nothing_changed(self) -> None:
        # /opt/metrilark already names the new release: exit 2 would tell the workflow nothing changed.
        for step in ("install", "backup", "data", "migrate", "migrate-clickhouse"):
            with self.subTest(step=step):
                self.assertEqual(self.exit_for(step, 77), "3")
        self.assertEqual(self.exit_for("record", 77), "5")

    def test_application_steps_roll_back_automatically(self) -> None:
        for step in ("worker", "api", "ingest", "web", "caddy", "tracker-alias"):
            with self.subTest(step=step):
                self.assertEqual(self.exit_for(step, 1), "rollback")

    def test_a_failing_rollback_needs_a_human(self) -> None:
        for mode in ("ROLLBACK=1;", "IN_AUTO_ROLLBACK=1;"):
            with self.subTest(mode=mode):
                self.assertEqual(self.exit_for("api", 1, mode), "5")
                self.assertEqual(self.exit_for("restore", 1, mode), "5")

    def test_a_requested_rollback_refused_by_its_preflight_changed_nothing(self) -> None:
        self.assertEqual(self.exit_for("preflight", 77, "ROLLBACK=1;"), "2")

    def test_the_automatic_rollbacks_preflight_failing_needs_a_human(self) -> None:
        # The new release's applications are already partly restarted: never "refused, untouched".
        for status in (1, 77):
            self.assertEqual(self.exit_for("preflight", status, "IN_AUTO_ROLLBACK=1;"), "5")

    def test_the_result_line_names_the_failed_rollback_step_too(self) -> None:
        script = 'source "$1"; SHA="$2"; finish 5 api web'
        result = subprocess.run(["bash", "-c", script, "t", str(HOST_DEPLOY), SHA], capture_output=True, text=True,
                                timeout=30, check=False)
        self.assertEqual((result.returncode, result.stdout), (5, "result: failed step=api exit=5 rollback-step=web\n"))


class HostSecretsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.store = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def run_tool(self, *arguments: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(ROOT / "scripts/deploy/host_secrets.py"), *arguments],
                              capture_output=True, text=True, timeout=30, check=False)

    def test_generate_makes_every_generated_secret_of_main_and_the_operator(self) -> None:
        names = HOST_SECRETS.generated_names(MANIFEST)
        self.assertIn("control-pg-admin", names)
        self.assertIn("pgbackrest-repo1-cipher", names)
        self.assertNotIn("smtp-password", names)
        result = self.run_tool("generate", "--store", str(self.store))
        self.assertEqual(result.returncode, 0, result.stderr)
        path = self.store / "generated.env"
        values = HOST_SECRETS.parse_dotenv(path.read_text())
        self.assertEqual(sorted(values), sorted(names))
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        for value in values.values():
            self.assertNotIn(value, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "")

    def test_generate_adds_only_what_is_missing(self) -> None:
        (self.store / "generated.env").write_text(f"control-pg-admin={CANARY}\n")
        self.run_tool("generate", "--store", str(self.store))
        first = (self.store / "generated.env").read_text()
        self.assertIn(f"control-pg-admin={CANARY}\n", first)
        result = self.run_tool("generate", "--store", str(self.store))
        self.assertEqual((self.store / "generated.env").read_text(), first)
        self.assertNotIn(CANARY, result.stdout + result.stderr)

    def test_the_fingerprint_is_32_bytes_written_base64(self) -> None:
        value = HOST_SECRETS.fresh_value("ingest-fingerprint")
        self.assertTrue(value.startswith("base64:"))
        self.assertEqual(len(base64.b64decode(value.removeprefix("base64:"), validate=True)), 32)
        self.assertRegex(HOST_SECRETS.fresh_value("control-pg-admin"), r"^[0-9a-f]{64}$")

    def test_placeholders_are_fixed_words(self) -> None:
        result = self.run_tool("placeholders")
        self.assertEqual(HOST_SECRETS.parse_dotenv(result.stdout),
                         {"bounce-read-key": "disabled", "s3-repo2-access-key-id": "unused-repo2-detached",
                          "s3-repo2-secret-key": "unused-repo2-detached"})

    def test_check_issued_names_the_github_secret(self) -> None:
        (self.store / "issued.env").write_text("".join(f"{name}=v\n" for name in ISSUED if name != "dns-acme-token"))
        result = self.run_tool("check-issued", "--store", str(self.store))
        self.assertEqual(result.returncode, 2)
        self.assertIn("DNS_ACME_TOKEN", result.stderr)
        (self.store / "issued.env").write_text("".join(f"{name}=v\n" for name in ISSUED))
        self.assertEqual(self.run_tool("check-issued", "--store", str(self.store)).returncode, 0)

    def test_issued_names_exclude_placeholders_and_match_the_gate(self) -> None:
        self.assertNotIn("bounce-read-key", ISSUED)
        self.assertNotIn("s3-repo2-access-key-id", ISSUED)
        gate_names = subprocess.run(["bash", "-c", 'source "$1"; printf "%s\\n" "${ISSUED_NAMES[@]}"', "t",
                                     str(GATE)], capture_output=True, text=True, timeout=30, check=True).stdout.split()
        self.assertEqual(sorted(gate_names), sorted(ISSUED))
        optional = subprocess.run(["bash", "-c", 'source "$1"; printf "%s\\n" "${OPTIONAL_ISSUED_NAMES[@]}"', "t",
                                   str(GATE)], capture_output=True, text=True, timeout=30, check=True).stdout.split()
        self.assertEqual(sorted(optional), sorted(HOST_SECRETS.OPTIONAL_ISSUED))
        self.assertFalse(set(optional) & set(ISSUED))
        # Each is a secret of node main in the manifest: the release writes its file.
        self.assertLessEqual(set(optional), {entry["name"] for entry in MANIFEST
                                             if entry["source"] == "issued" and "main" in entry.get("nodes", [])})
        self.assertEqual(HOST_SECRETS.github_name("clickhouse-backup-age-recipient"), "OWNER_RECOVERY_AGE_RECIPIENT")
        self.assertEqual(HOST_SECRETS.github_name("s3-backup-secret-key"), "S3_BACKUP_SECRET_KEY")

    def optional(self) -> dict[str, str]:
        result = self.run_tool("optional", "--store", str(self.store), "--secrets", str(self.store / "secrets"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        return HOST_SECRETS.parse_dotenv(result.stdout)

    def deliver(self, value: str) -> None:
        (self.store / "secrets").mkdir(exist_ok=True)
        (self.store / "secrets" / HOST_SECRETS.GOOGLE_SECRET).write_text(value)

    def test_an_optional_secret_is_the_issued_one_the_delivered_one_or_the_word(self) -> None:
        name = HOST_SECRETS.GOOGLE_SECRET
        self.assertEqual(self.optional(), {name: "disabled"})
        # Switched off: a rollback to the release before still finds its secret.
        self.deliver("delivered-client-secret")
        self.assertEqual(self.optional(), {name: "delivered-client-secret"})
        (self.store / "issued.env").write_text(f"{name}={CANARY}\n")
        self.assertEqual(self.optional(), {})

    def test_a_delivered_file_that_is_not_one_line_is_refused_unquoted(self) -> None:
        self.deliver(f"{CANARY}\nauth-pepper=x")
        result = self.run_tool("optional", "--store", str(self.store), "--secrets", str(self.store / "secrets"))
        self.assertEqual(result.returncode, 1)
        self.assertNotIn(CANARY, result.stdout + result.stderr)

    def check_google(self, client_id: str) -> subprocess.CompletedProcess[str]:
        compose = self.store / "compose.json"
        compose.write_text(json.dumps({"services": {"api": {"environment": {
            "METRILARK__AUTH__GOOGLE__CLIENT_ID": client_id}}}}))
        return self.run_tool("check-google", "--store", str(self.store), "--secrets", str(self.store / "secrets"),
                             "--compose", str(compose))

    def test_a_client_id_without_a_secret_is_refused_before_anything_changes(self) -> None:
        client_id = "1-a.apps.googleusercontent.com"
        self.assertEqual(self.check_google("off").returncode, 0)
        for prepare in (lambda: None, lambda: self.deliver("disabled")):
            prepare()
            result = self.check_google(client_id)
            self.assertEqual(result.returncode, 2)
            self.assertIn("GOOGLE_OAUTH_CLIENT_SECRET", result.stderr)
        self.deliver(CANARY)
        self.assertEqual(self.check_google(client_id).returncode, 0)
        self.deliver("disabled")
        (self.store / "issued.env").write_text(f"{HOST_SECRETS.GOOGLE_SECRET}={CANARY}\n")
        self.assertEqual(self.check_google(client_id).returncode, 0)
        (self.store / "compose.json").write_text("{}")
        broken = self.run_tool("check-google", "--store", str(self.store), "--secrets", str(self.store / "secrets"),
                               "--compose", str(self.store / "compose.json"))
        self.assertEqual((broken.returncode, len(broken.stderr.splitlines())), (1, 1))
        # Wired into the preflight, whose refusal is exit 2 with nothing changed.
        self.assertIn("host_secrets.py\" check-google", host_source().split("host_ready() {", 1)[1].split("\n}\n")[0])

    def test_the_release_reads_each_secret_once(self) -> None:
        name = HOST_SECRETS.GOOGLE_SECRET
        (self.store / "generated.env").write_text("auth-pepper=p\n")
        for issued, wanted in (("smtp-password=s\n", "disabled"), (f"smtp-password=s\n{name}=g\n", "g")):
            with self.subTest(wanted=wanted):
                (self.store / "issued.env").write_text(issued)
                result = host_function('RELEASE_DIR="$1"; STORE="$2"; SECRETS="$2/secrets"; secrets_env', str(ROOT),
                                       str(self.store))
                self.assertEqual(result.returncode, 0, result.stderr)
                lines = [line for line in result.stdout.splitlines() if line.startswith(f"{name}=")]
                self.assertEqual(lines, [f"{name}={wanted}"])

    def test_actor_configs_carry_the_keys_of_the_actors(self) -> None:
        result = self.run_tool("actor-config", "--kind", "readback", "--slot", "b", "--journal-root", "/srv/journal",
                               "--incarnation", "11111111-1111-4111-8111-111111111111", "--database", "journal")
        self.assertEqual(result.returncode, 0, result.stderr)
        keys = dict(line.split("=", 1) for line in result.stdout.splitlines() if line and not line.startswith("#"))
        self.assertEqual(keys["node_slot"], "slot_b")
        self.assertEqual(keys["pgdata"], "/srv/journal/slot_b/pgdata")
        self.assertEqual(keys["receipts_dir"], "/srv/journal/slot_b/receipts")
        self.assertEqual(keys["node_incarnation"], "11111111-1111-4111-8111-111111111111")
        bad = self.run_tool("actor-config", "--kind", "readback", "--slot", "a", "--journal-root", "/srv/journal",
                            "--incarnation", "not-a-uuid", "--database", "journal")
        self.assertNotEqual(bad.returncode, 0)


def host_source() -> str:
    """host-deploy.sh and the files it sources (host-deploy.d/), as one text."""
    parts = [HOST_DEPLOY, *sorted((HOST_DEPLOY.parent / "host-deploy.d").glob("*.sh"))]
    return "\n".join(path.read_text() for path in parts)


def host_function(body: str, *arguments: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    """host-deploy.sh sourced, then `body` (with $1… = arguments) in bash."""
    script = f'source "$1"; shift; {body}'
    return subprocess.run(["bash", "-c", script, "t", str(HOST_DEPLOY), *arguments], capture_output=True, text=True,
                          timeout=60, check=False, env={**TEST_PATH, **(env or {})})


SCANNER = ROOT / "scripts/deploy/placeholder-scan.sh"
# Where the render takes each copied file from (infra/render.py COPIED, COPIED_TREES).
COPY_SOURCES = {"backup/": "scripts/backup/", "host/": "infra/hosts/", "caddy/Caddyfile.common": "config/caddy/Caddyfile",
                "clickhouse/": "config/clickhouse/", "observability/": "ops/observability/", "ops/": "ops/"}
# host/single-escrow.sh arrives with the bootstrap package; its own check of the
# rendered values, verbatim, is what a scan of copies must not trip on.
ESCROW_CHECK = '  case "$PG_BUCKET$BACKUP_REGION" in *PENDING* | *.invalid*) die "host/backup.env still has placeholder values" ;; esac\n'


def copied_files() -> list[str]:
    script = SCANNER.read_text()
    block = script.split("COPIED_FILES=(\n", 1)[1].split("\n)", 1)[0]
    return [line.strip() for line in block.splitlines()]


def copy_source(relative: str) -> Path | None:
    for prefix, source in COPY_SOURCES.items():
        if relative == prefix or (prefix.endswith("/") and relative.startswith(prefix)):
            path = ROOT / (source if relative == prefix else source + relative.removeprefix(prefix))
            return path if path.is_file() else None
    return None


class PlaceholderScanTests(unittest.TestCase):
    """scripts/deploy/placeholder-scan.sh, the one scanner of the bundler and the host."""

    def node(self) -> Path:
        node = Path(self.enterContext(tempfile.TemporaryDirectory())) / "single"
        for relative in copied_files():
            source = copy_source(relative)
            (node / relative).parent.mkdir(parents=True, exist_ok=True)
            (node / relative).write_bytes(source.read_bytes() if source else b"# a copy\n")
        (node / "host/single-escrow.sh").write_text("#!/usr/bin/env bash\n" + ESCROW_CHECK)
        (node / "compose.json").write_text(json.dumps({"services": {"api": {"image": "ns/metrilark-app:abc"}}}))
        (node / "host/installimage.conf").write_text("IMAGE PENDING-6-01\n")
        (node / "postgresql").mkdir()
        (node / "postgresql/journal.conf").write_text("# invalidate the cache on reload\nwal_level = replica\n")
        return node

    def run_scan(self, *arguments: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", str(SCANNER), *arguments], capture_output=True, text=True, timeout=30,
                              check=False, env=TEST_PATH)

    def scan(self, node: Path) -> list[str]:
        result = self.run_scan(str(node))
        self.assertIn(result.returncode, (0, 1), result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertEqual(result.returncode == 1, bool(result.stderr))
        return result.stderr.splitlines()

    def test_copied_scripts_installimage_and_ordinary_words_pass(self) -> None:
        node = self.node()
        self.assertIn("PENDING", (node / "host/apply.sh").read_text())
        self.assertIn(".invalid*)", (node / "host/single-escrow.sh").read_text())
        self.assertEqual(len(copied_files()), len(set(copied_files())))
        self.assertIn("host/single-escrow.sh", copied_files())
        self.assertEqual(self.scan(node), [])

    def test_a_wrong_call_or_a_missing_directory_exits_2(self) -> None:
        missing = Path(self.enterContext(tempfile.TemporaryDirectory())) / "absent"
        for arguments in ((), (str(missing),), ("a", "b")):
            with self.subTest(arguments=arguments):
                self.assertEqual(self.run_scan(*arguments).returncode, 2)

    def test_the_preflight_runs_the_bundles_scanner(self) -> None:
        source = host_source()
        self.assertIn('bash "$RELEASE_DIR/scripts/deploy/placeholder-scan.sh" "$NODE_DIR"', source)
        required = source.split("bundle_complete() {", 1)[1].split("\n}\n")[0]
        for part in ("placeholder-scan.sh", *(f"host-deploy.d/{name}.sh" for name in
                                              ("common", "preflight", "prepare", "journal", "rollout"))):
            self.assertIn(f"scripts/deploy/{part}", required)
        self.assertNotIn("PENDING-[0-9]", source)

    def test_an_entry_that_is_not_a_regular_file_stops_the_scan(self) -> None:
        for label, make in {"symlink": lambda path: path.symlink_to("compose.json"),
                            "fifo": lambda path: os.mkfifo(path)}.items():
            with self.subTest(entry=label):
                node = self.node()
                make(node / "postgresql/odd")
                result = self.run_scan(str(node))
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("postgresql/odd", result.stderr)
                self.assertEqual(result.stdout, "")

    @unittest.skipIf(os.geteuid() == 0, "root reads every file")
    def test_an_unreadable_file_is_not_read_as_clean(self) -> None:
        node = self.node()
        hidden = node / "postgresql/journal.conf"
        hidden.write_text("PENDING-6-01\n")
        hidden.chmod(0)
        self.addCleanup(hidden.chmod, stat.S_IRUSR | stat.S_IWUSR)
        result = self.run_scan(str(node))
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertRegex(result.stderr, r"placeholder-scan: cannot read \S+/postgresql/journal\.conf")

    def test_a_path_that_only_ends_with_a_copied_name_is_still_scanned(self) -> None:
        node = self.node()
        for relative in ("extra/host/apply.sh", "xhost/apply.sh", "backup/ch_backup.sh.bak"):
            (node / relative).parent.mkdir(parents=True, exist_ok=True)
            (node / relative).write_text("PENDING-6-01\n")
        self.assertEqual(self.scan(node), ["backup/ch_backup.sh.bak", "extra/host/apply.sh", "xhost/apply.sh"])

    def test_real_placeholders_are_found(self) -> None:
        cases = {"compose.json": ("compose.json", '{"services": {"api": {"environment": {"X": "PENDING"}}}}'),
                 "value": ("postgresql/journal.conf", "PENDING-6-01"),
                 "invalid host": ("caddy/Caddyfile", "app.example.invalid {\n"),
                 "registry": ("compose.json", '{"image": "registry-namespace-placeholder/metrilark-app"}')}
        for label, (relative, text) in cases.items():
            with self.subTest(case=label):
                node = self.node()
                (node / relative).parent.mkdir(parents=True, exist_ok=True)
                (node / relative).write_text(text)
                self.assertEqual(self.scan(node), [relative])


def stub_compose(directory: Path, calls: Path) -> Path:
    (directory / "host").mkdir(parents=True)
    (directory / "host/compose.sh").write_text(f'echo "compose $*" >> "{calls}"\n')
    return directory


# Stand-ins for the database answers of the standby step; every call is logged.
STANDBY_STUBS = """
journal_sql() {
  echo "sql $*" >> "$CALLS"
  case "$*" in
    *"count(*) FROM pg_replication_slots"*) echo 1 ;;
    *wal_status*) echo lost ;;
    *pg_is_in_recovery*) echo "$IN_RECOVERY" ;;
  esac
}
basebackup_standby() { echo basebackup >> "$CALLS"; mkdir -p "$(standby_pgdata)"; echo 18 > "$(standby_pgdata)/PG_VERSION"; : > "$(standby_pgdata)/standby.signal"; }
standby_streaming() { echo streaming >> "$CALLS"; }
first_synchronous() { echo first-synchronous >> "$CALLS"; }
service_uid() { echo 2102; }
"""

# A journal-pg-a of files: mode (the parameter), log (one line a durability_log row) and
# sync-after, the number of looks at pg_stat_replication before the standby is synchronous.
MODE_STUBS = """
sleep() { :; }
note() { :; }
STANDBY_TRIES=5
journal_sql() {
  case "$*" in
    *"ALTER SYSTEM SET synchronous_standby_names"*"pg_reload_conf()"*)
      echo "alter $2" >> "$DIR/calls"; echo journal_standby > "$DIR/mode" ;;
    *durability_log*)
      case "$*" in *"current_setting('synchronous_standby_names') = ''"*) ;; *) return 1 ;; esac
      if [[ -s "$DIR/mode" || -s "$DIR/log" ]]; then echo 0; else echo 1; fi ;;
    *pg_stat_replication*"sync_state = 'sync'"*)
      echo look >> "$DIR/calls"
      if [[ -s "$DIR/mode" ]] && (($(grep -c look "$DIR/calls") > $(cat "$DIR/sync-after"))); then echo 1; else echo 0; fi ;;
    *) return 1 ;;
  esac
}
"""


class LostStandbyTests(unittest.TestCase):
    def run_standby(self, in_recovery: str, signal: bool) -> tuple[int, list[str], Path]:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        calls = scratch / "calls"
        calls.touch()
        pgdata = scratch / "journal/slot_b/pgdata"
        pgdata.mkdir(parents=True)
        (pgdata / "PG_VERSION").write_text("18\n")
        (pgdata / "old-wal").write_text("x")
        if signal:
            (pgdata / "standby.signal").touch()
        deploy = stub_compose(scratch / "opt", calls)
        body = (f'{STANDBY_STUBS}\nJOURNAL_ROOT="$1"; DEPLOY_DIR="$2"; CALLS="$3"; IN_RECOVERY="$4"; HOST_ROOT=""; '
                '( standby )')
        result = host_function(body, str(scratch / "journal"), str(deploy), str(calls), in_recovery)
        return result.returncode, calls.read_text().splitlines(), pgdata

    def test_a_lost_slot_is_dropped_made_again_and_slot_b_copied_anew(self) -> None:
        status, calls, pgdata = self.run_standby("f", signal=True)
        self.assertEqual(status, 0)
        order = [c for c in calls if c.startswith(("compose stop", "basebackup", "compose up"))
                 or "pg_drop_replication_slot" in c or "pg_create_physical_replication_slot" in c]
        self.assertEqual([c.split("(")[0].split()[-1] if c.startswith("sql") else c for c in order],
                         ["compose stop journal-guard-b journal-pg-b", "pg_drop_replication_slot",
                          "pg_create_physical_replication_slot", "basebackup",
                          "compose up --detach --wait --no-deps journal-pg-b"])
        self.assertFalse((pgdata / "old-wal").exists())
        self.assertTrue((pgdata / "standby.signal").exists())

    def test_a_primary_in_recovery_or_a_promoted_slot_b_is_never_wiped(self) -> None:
        for in_recovery, signal in (("t", True), ("f", False)):
            with self.subTest(in_recovery=in_recovery, signal=signal):
                status, calls, pgdata = self.run_standby(in_recovery, signal)
                self.assertEqual(status, 77)
                self.assertTrue((pgdata / "old-wal").exists())
                self.assertFalse([c for c in calls if c.startswith("compose") or "drop" in c or c == "basebackup"])

    def test_the_first_synchronous_mode_comes_after_streaming_and_before_the_guards(self) -> None:
        status, calls, _ = self.run_standby("f", signal=True)
        self.assertEqual(status, 0)
        self.assertEqual(calls[-2:], ["streaming", "first-synchronous"])
        migrate = host_source().split("\nmigrate() {\n", 1)[1].split("\n}\n", 1)[0]
        self.assertLess(migrate.index("  standby\n"), migrate.index("journal-guard-a journal-guard-b"))

    def test_basebackup_writes_no_connection_into_postgresql_auto_conf(self) -> None:
        script = host_source()
        block = script.split("BASEBACKUP_SCRIPT='", 1)[1].split("'\n", 1)[0]
        self.assertNotIn("--write-recovery-conf", block.replace("No\n# --write-recovery-conf", ""))
        self.assertNotIn("-R", block.split())
        self.assertIn("standby.signal", block)


class FirstSynchronousTests(unittest.TestCase):
    """The first install turns the synchronous mode on before a guard can read `''` as a lost standby."""

    def first_synchronous(self, mode: str = "", log: str = "", sync_after: int = 0) -> tuple[int, list[str], str]:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for name, text in (("mode", mode), ("log", log), ("sync-after", str(sync_after)), ("calls", "")):
            (scratch / name).write_text(text)
        result = host_function(f'DIR="$1"\n{MODE_STUBS}\n( set -e; first_synchronous )', str(scratch))
        return result.returncode, (scratch / "calls").read_text().splitlines(), result.stderr

    def test_a_journal_without_any_mode_becomes_synchronous_and_the_standby_is_awaited(self) -> None:
        status, calls, _ = self.first_synchronous(sync_after=2)
        self.assertEqual(status, 0)
        self.assertEqual(calls, ["alter ALTER SYSTEM SET synchronous_standby_names = 'journal_standby'", *["look"] * 3])

    def test_a_mode_the_guard_keeps_is_never_touched(self) -> None:
        for case, state in (("degraded by the guard", {"log": "degraded\n"}),
                            ("returned by the guard", {"mode": "journal_standby\n", "log": "degraded\nsynchronous\n"}),
                            ("set by an earlier install", {"mode": "journal_standby\n"})):
            with self.subTest(case=case):
                status, calls, _ = self.first_synchronous(**state)
                self.assertEqual((status, calls), (0, []))

    def test_a_standby_that_never_becomes_synchronous_stops_the_deploy(self) -> None:
        status, calls, stderr = self.first_synchronous(sync_after=99)
        self.assertEqual(status, 1)
        self.assertEqual(calls.count("look"), 5)
        self.assertIn("not the synchronous standby of journal-pg-a after 5 tries", stderr)


# docker is a stub that keeps its arguments and its stdin.
INITDB_STUBS = """
CALLS="$1/calls"
docker() { printf '%s\\n' "$@" >> "$CALLS"; cat > "$CALLS.stdin"; }
service_uid() { echo 2101; }
service_image() { echo postgres:test; }
secret_value() { echo "password-of-$1"; }
"""


class InitdbTests(unittest.TestCase):
    """step data's initdb of a slot whose uid the image does not know, and the databases after it."""

    def setUp(self) -> None:
        self.scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.pgdata = self.scratch / "pgdata"
        self.pgdata.mkdir()

    def initdb(self) -> tuple[subprocess.CompletedProcess[str], list[str]]:
        body = f'{INITDB_STUBS}\n( set -e; initdb_once journal-pg-a "$1/pgdata" /inner journal-admin )'
        result = host_function(body, str(self.scratch))
        calls = self.scratch / "calls"
        return result, calls.read_text().splitlines() if calls.exists() else []

    def in_container(self, known: bool, wrapper: bool) -> subprocess.CompletedProcess[str]:
        """INITDB_SCRIPT itself, with stub getent, id and initdb, its paths moved under the scratch directory."""
        tools = self.scratch / "bin"
        tools.mkdir()
        (self.scratch / "tmp").mkdir()
        for name, text in (("getent", f"exit {0 if known else 2}"), ("id", "echo 2101"),
                           ("initdb", 'echo "initdb $* wrapped=${PRELOADED:+${NSS_WRAPPER_PASSWD:+yes}}"')):
            (tools / name).write_text(f"#!/bin/sh\n{text}\n")
            (tools / name).chmod(stat.S_IRWXU)
        if wrapper:
            (self.scratch / "lib").mkdir()
            (self.scratch / "lib/libnss_wrapper.so").write_text("stub")
        # The stub is no library: LD_PRELOAD goes by another name here.
        # /tmp/ goes first: on Linux the scratch directory is under it, so rewriting
        # it after /usr/lib would rewrite the path that substitution had put there.
        body = ('text="${INITDB_SCRIPT//\\/tmp\\//$1/tmp/}"; text="${text//\\/usr\\/lib/$1}"; '
                'text="${text//LD_PRELOAD/PRELOADED}"; PATH="$1/bin:$PATH" bash -euo pipefail -c "$text" initdb --pgdata=/inner')
        return host_function(body, str(self.scratch))

    def test_initdb_keeps_the_service_uid_the_hardening_and_the_password_on_stdin(self) -> None:
        result, calls = self.initdb()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls[calls.index("--user") + 1], "2101:2101")
        for argument in ("--read-only", "--cap-drop", "no-new-privileges", "--pwfile=/dev/stdin", "--auth-host=reject"):
            self.assertIn(argument, calls)
        self.assertFalse([c for c in calls if "password-of" in c])
        self.assertEqual((self.scratch / "calls.stdin").read_text(), "password-of-journal-admin\n")

    def test_an_initialised_cluster_is_kept_and_unknown_files_stop_the_step(self) -> None:
        (self.pgdata / "PG_VERSION").write_text("18\n")
        result, calls = self.initdb()
        self.assertEqual((result.returncode, calls), (0, []), result.stderr)
        (self.pgdata / "PG_VERSION").rename(self.pgdata / "other")
        result, calls = self.initdb()
        self.assertEqual((result.returncode, calls), (1, []))
        self.assertIn("look before anything is removed", result.stderr)

    def test_a_uid_without_a_passwd_entry_gets_one_through_the_wrapper(self) -> None:
        result = self.in_container(known=False, wrapper=True)
        self.assertEqual(result.stdout, "initdb --pgdata=/inner wrapped=yes\n", result.stderr)
        self.assertTrue((self.scratch / "tmp/passwd").read_text().startswith("postgres:x:2101:2101:"))

    def test_a_known_uid_runs_initdb_unwrapped(self) -> None:
        self.assertEqual(self.in_container(known=True, wrapper=False).stdout, "initdb --pgdata=/inner wrapped=\n")

    def test_no_wrapper_in_the_image_stops_before_initdb(self) -> None:
        result = self.in_container(known=False, wrapper=False)
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        self.assertIn("no libnss_wrapper.so", result.stderr)

    def test_the_databases_are_made_only_when_absent_before_pgbackrest(self) -> None:
        body = 'control_sql() { echo "$*"; cat; } >&2; create_database control metrilark'
        result = host_function(body)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("-d postgres -v name=metrilark -f -", result.stderr)
        self.assertRegex(result.stderr, r"(?s)CREATE DATABASE %I.*WHERE NOT EXISTS.*\\gexec\n")
        step = host_source().split("data_services() {", 1)[1].split("\n}", 1)[0]
        order = [step.index(call) for call in ("up --detach", "create_database control", "create_database journal",
                                              "single_repository")]
        self.assertEqual(order, sorted(order))


# control-pg's two answers about its migrations: the ledger's table, its successful rows.
SCHEMAS = {"migrated": "*pg_tables*) echo 1 ;; *) echo 3 ;;",
           "no-ledger": "*pg_tables*) echo 0 ;; *) return 1 ;;",
           "none-succeeded": "*pg_tables*) echo 1 ;; *) echo 0 ;;",
           "unreadable": "*) return 2 ;;",
           "rows-unreadable": "*pg_tables*) echo 1 ;; *) return 1 ;;"}


class BackupDecisionTests(unittest.TestCase):
    """step backup: copy, skip (a note) or die (exit 1, step backup -> exit 3), from the host's state."""

    def backup(self, pg_version: bool, marker: bool, stanza: str, log: str = "",
               schema: str = "migrated") -> tuple[str, str]:
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "srv/control-pg").mkdir(parents=True)
        (root / "var/lib/metrilark/backups").mkdir(parents=True)
        (root / "var/lib/metrilark/releases.log").write_text(log)
        if pg_version:
            (root / "srv/control-pg/PG_VERSION").write_text("18\n")
        if marker:
            (root / "var/lib/metrilark/backups/pgbackrest-detached").write_text("repo=2\n")
        calls = root / "calls"
        (root / "opt/host").mkdir(parents=True)
        (root / "opt/host/backup.sh").write_text(f'echo "backup.sh $*" >> "{calls}"\n')
        answer = "return 1" if stanza == "error" else f"echo {stanza}"
        body = (f'stanza_state() {{ {answer}; }}; control_sql() {{ case "$*" in {SCHEMAS[schema]} esac; }}; '
                'HOST_ROOT="$1"; DEPLOY_DIR="$1/opt"; RELEASE_LOG="$1/var/lib/metrilark/releases.log"; ( set -e; backup )')
        result = host_function(body, str(root))
        if result.returncode != 0:
            self.assertIn("refusing to migrate without a backup", result.stderr)
            self.assertFalse(calls.exists())
            return "die", result.stderr
        return ("copy" if calls.exists() and calls.read_text() == "backup.sh pg\n" else "skip"), result.stderr

    def test_the_backup_follows_the_system_not_the_release_log(self) -> None:
        for log in ("", f"{SHA}\n"):
            with self.subTest(log=bool(log)):
                self.assertEqual(self.backup(True, True, "present", log)[0], "copy")
                self.assertEqual(self.backup(False, True, "present", log)[0], "skip")
                self.assertEqual(self.backup(True, True, "missing", log)[0], "skip")

    def test_a_first_run_stopped_before_stanza_create_reruns(self) -> None:
        # initdb done, repo2 not yet detached: pgBackRest cannot answer (repo2's placeholder keys); not a stop.
        for stanza in ("error", "present"):
            with self.subTest(stanza=stanza):
                outcome, stderr = self.backup(True, False, stanza)
                self.assertEqual(outcome, "skip")
                self.assertIn("repo2 is not detached yet", stderr)

    def test_an_unreadable_stanza_stops_the_release(self) -> None:
        self.assertEqual(self.backup(True, True, "error", f"{SHA}\n")[0], "die")
        self.assertEqual(self.backup(True, True, "error", "")[0], "die")

    def test_a_first_install_stopped_after_stanza_create_reruns(self) -> None:
        # The stanza exists and no migration ever succeeded: pg_backup.sh would fail on every later deploy.
        for schema in ("no-ledger", "none-succeeded"):
            with self.subTest(schema=schema):
                outcome, stderr = self.backup(True, True, "present", schema=schema)
                self.assertEqual(outcome, "skip")
                self.assertIn("no migration of control-pg has ever succeeded", stderr)

    def test_unreadable_migrations_stop_the_release(self) -> None:
        for schema in ("unreadable", "rows-unreadable"):
            with self.subTest(schema=schema):
                outcome, stderr = self.backup(True, True, "present", schema=schema)
                self.assertEqual(outcome, "die")
                self.assertIn("cannot read the migrations of control-pg", stderr)

    def test_the_stanza_is_read_from_repo1_only(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (scratch / "bin").mkdir()
        (scratch / "bin/docker").write_text(f'#!/bin/sh\necho "$*" > "{scratch}/args"\n'
                                            "echo '[{\"name\": \"main\", \"status\": {\"code\": 1}}]'\n")
        (scratch / "bin/docker").chmod(stat.S_IRWXU)
        (scratch / "host").mkdir()
        (scratch / "host/backup.env").write_text('STANZA="main"\n')
        result = host_function('DEPLOY_DIR="$1"; stanza_state', str(scratch),
                               env={"PATH": f"{scratch / 'bin'}{os.pathsep}{TEST_PATH['PATH']}"})
        self.assertEqual((result.returncode, result.stdout), (0, "missing\n"), result.stderr)
        arguments = (scratch / "args").read_text().split()
        self.assertIn("--repo=1", arguments)
        self.assertEqual(arguments[-1], "info")


# docker exits with the next word of $1/exits, then with its last one.
STANZA_STUBS = """
WORK="$1"; READY_INTERVAL_S=0; CONTROL_PG_UID=999
stanza() { echo metrilark; }
docker() {
  local first rest
  read -r first rest <"$WORK/exits"
  [[ -z "$rest" ]] || echo "$rest" >"$WORK/exits"
  echo "$*" >>"$WORK/calls"
  return "$first"
}
"""


class StanzaCreateTests(unittest.TestCase):
    """stanza-create beside an archive-push that holds the stanza's lock (exit 50)."""

    def stanza_create(self, exits: str) -> tuple[subprocess.CompletedProcess[str], list[str]]:
        work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (work / "exits").write_text(f"{exits}\n")
        result = host_function(f"{STANZA_STUBS}\n( set -e; stanza_create; echo after )", str(work))
        return result, (work / "calls").read_text().splitlines()

    def test_a_held_lock_is_tried_again(self) -> None:
        result, calls = self.stanza_create("50 50 0")
        self.assertEqual((result.returncode, result.stdout, len(calls)), (0, "after\n", 3), result.stderr)
        self.assertTrue(calls[0].endswith("metrilark-control-pg-1 pgbackrest --stanza=metrilark stanza-create"))

    def test_any_other_failure_stops_at_once(self) -> None:
        result, calls = self.stanza_create("39 0")
        self.assertEqual((result.returncode, result.stdout, len(calls)), (39, "", 1))

    def test_a_lock_that_is_never_released_stops_the_release(self) -> None:
        result, calls = self.stanza_create("50")
        self.assertEqual((result.returncode, result.stdout, len(calls)), (1, "", 30))
        self.assertIn("lock is still held after 30 tries", result.stderr)

    def repository_check(self, exits: str) -> tuple[subprocess.CompletedProcess[str], list[str]]:
        work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (work / "exits").write_text(f"{exits}\n")
        stubs = f'{STANZA_STUBS}\nDEPLOY_DIR=/deploy; bash() {{ docker "$@"; }}'
        result = host_function(f"{stubs}\n( set -e; repository_check; echo after )", str(work))
        return result, (work / "calls").read_text().splitlines()

    def test_a_push_that_lost_its_lock_to_stanza_create_is_checked_once_more(self) -> None:
        result, calls = self.repository_check("82 0")
        self.assertEqual((result.returncode, result.stdout), (0, "after\n"), result.stderr)
        self.assertEqual(calls, ["/deploy/host/backup.sh check"] * 2)

    def test_a_repository_that_takes_no_segment_still_stops_the_release(self) -> None:
        for exits, status, count in (("82", 82, 2), ("82 39", 39, 2), ("39 0", 39, 1), ("0", 0, 1)):
            with self.subTest(exits=exits):
                result, calls = self.repository_check(exits)
                self.assertEqual((result.returncode, len(calls)), (status, count), result.stderr)


TOKEN = "Cf0ken-canary_7d41aa90bbfe2c15"
# docker logs keeps the two streams apart; Caddy's access log is its stdout.
CADDY_STUBS = """
WORK="$1"; SECRETS="$1"; DEPLOY_DIR="$1"; READY_INTERVAL_S=0
ingest_host() { echo ingest.example.test; }
certificate() { :; }
docker() { echo "$*" > "$WORK/args"; cat "$WORK/stdout"; cat "$WORK/stderr" >&2; }
"""


class CaddyLogTests(unittest.TestCase):
    """What a failed edge check shows of Caddy's log in the public deploy log."""

    def setUp(self) -> None:
        self.work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (self.work / "dns-acme-token").write_text(f"{TOKEN}\n")
        (self.work / "stdout").write_text('{"logger":"http.log.access.log0","msg":"stdout-access-canary"}\n')
        (self.work / "stderr").write_text("obtaining certificate: propagation timed out\n")

    def run_body(self, body: str) -> subprocess.CompletedProcess[str]:
        return host_function(f"{CADDY_STUBS}\n{body}", str(self.work))

    def test_a_failed_edge_check_shows_the_log_and_then_fails(self) -> None:
        result = self.run_body("edge_probe() { echo 000; }; ( set -e; edge_gate 2 )")
        self.assertEqual(result.returncode, 1)
        self.assertLess(result.stderr.index("host-deploy: | obtaining certificate: propagation timed out"),
                        result.stderr.index("Caddy does not reach an ingest over HTTPS after 2 tries"))
        self.assertIn("metrilark-caddy-1", (self.work / "args").read_text())

    def test_a_passing_edge_check_reads_no_log(self) -> None:
        result = self.run_body("edge_probe() { echo 401; }; ( set -e; edge_gate 2 )")
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        self.assertFalse((self.work / "args").exists())

    def test_a_caddy_that_does_not_start_shows_its_log(self) -> None:
        (self.work / "host").mkdir()
        (self.work / "host/compose.sh").write_text("exit 1\n")
        result = self.run_body("edge_gate() { echo reached-edge-gate >&2; }; ( set -e; caddy )")
        self.assertEqual(result.returncode, 1)
        self.assertIn("propagation timed out", result.stderr)
        self.assertIn("Caddy did not start", result.stderr)
        self.assertNotIn("reached-edge-gate", result.stderr)

    def test_the_token_the_access_log_and_the_zone_never_reach_the_deploy_log(self) -> None:
        (self.work / "stderr").write_text("\n".join([
            f"provision dns.providers.cloudflare: API token '{TOKEN}' appears invalid",
            f'{{"level":"error","error":"API token \\"{TOKEN}\\" appears invalid"}}',
            '{"logger":"http.log.access.log0","msg":"stderr-access-canary"}',
            'no zone "example.test." for ingest.example.test',
        ]) + "\n")
        result = self.run_body("( set -e; caddy_log )")
        self.assertEqual(result.returncode, 0, result.stderr)
        for canary in (TOKEN, TOKEN[:12], "access-canary", "example.test"):
            self.assertNotIn(canary, result.stdout + result.stderr)
        self.assertIn('no zone "<zone>." for ingest.<zone>', result.stderr)

    def test_only_the_end_of_the_log_is_shown(self) -> None:
        (self.work / "stderr").write_text("".join(f"line-{number:03d}\n" for number in range(1, 101)))
        result = self.run_body("( set -e; caddy_log )")
        shown = re.findall(r"line-\d+", result.stderr)
        self.assertEqual((len(shown), shown[0], shown[-1]), (40, "line-061", "line-100"))

    def test_without_a_readable_token_nothing_of_the_log_is_shown(self) -> None:
        for token in (None, "\n", "short\n"):
            with self.subTest(token=token):
                path = self.work / "dns-acme-token"
                path.unlink(missing_ok=True)
                if token is not None:
                    path.write_text(token)
                result = self.run_body("( set -e; caddy_log )")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("log is withheld", result.stderr)
                self.assertNotIn("propagation", result.stderr)


class RollbackTargetTests(unittest.TestCase):
    def test_a_never_deployed_release_is_refused_before_anything(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        log = scratch / "releases.log"
        log.write_text("f" * 40 + "\n")
        result = host_function('RELEASE_LOG="$1"; SHA="$2"; RELEASE_DIR=/nonexistent; ( rollback_preflight )',
                               str(log), SHA)
        self.assertEqual(result.returncode, 77)
        self.assertIn("never deployed", result.stderr)
        log.write_text(f"{SHA}\n")
        result = host_function('RELEASE_LOG="$1"; SHA="$2"; RELEASE_DIR=/nonexistent; ( rollback_preflight )',
                               str(log), SHA)
        self.assertNotIn("never deployed", result.stderr)


class CurrentRecordTests(unittest.TestCase):
    def test_current_is_written_whole_by_record_only(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        current = scratch / "state/current"
        result = host_function('CURRENT_FILE="$1"; record_current "$2"', str(current), SHA)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(current.read_text(), f"{SHA}\n")
        self.assertEqual([p.name for p in current.parent.iterdir()], ["current"])
        script = host_source()
        writers = [line for line in script.splitlines() if "CURRENT_FILE" in line and not line.lstrip().startswith("#")]
        self.assertTrue(all("record_current" in line or "CURRENT_FILE=" in line or "dirname" in line
                            or "mv -f" in line or "step record" in line for line in writers), writers)
        callers = [line.strip() for line in script.splitlines() if "record_current " in line]
        self.assertEqual(callers, ['record_current "$SHA"'])
        record = re.search(r"^record\(\) \{\n(?P<body>.*?)^\}\n", script, re.M | re.S)
        assert record is not None
        self.assertIn('record_current "$SHA"', record.group("body"))

    def record(self, prune: str) -> tuple[subprocess.CompletedProcess[str], Path]:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (scratch / "current").write_text("f" * 40 + "\n")
        body = (f'SCRATCH="$1"; prune_releases() {{ cp "$SCRATCH/current" "$SCRATCH/seen"; {prune}; }}; RELEASE_LOG="$1/releases.log"; '
                'CURRENT_FILE="$1/current"; SHA="$2"; ( set -e; record )')
        return host_function(body, str(scratch), SHA), scratch

    def test_current_is_the_last_thing_record_writes(self) -> None:
        result, scratch = self.record("return 0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((scratch / "seen").read_text(), "f" * 40 + "\n")
        self.assertEqual((scratch / "current").read_text(), f"{SHA}\n")
        self.assertEqual((scratch / "releases.log").read_text(), f"{SHA}\n")

    def test_a_failed_prune_is_a_warning_not_a_failed_release(self) -> None:
        result, scratch = self.record("false; echo unreachable")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("warning: pruning old releases failed", result.stderr)
        self.assertEqual((scratch / "current").read_text(), f"{SHA}\n")


class PruneUnderPipefailTests(unittest.TestCase):
    """The release pruning runs under `set -o pipefail`: a reader that stops early must not decide."""

    def test_a_kept_release_keeps_its_content_image_when_the_compose_files_overflow_the_pipe(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        kept, unused = "ns/metrilark-caddy:content-kept", "ns/metrilark-caddy:content-unused"
        padding = ("\n" + " " * 99) * 4_000
        for index, name in enumerate(("a" * 40, "b" * 40, "c" * 40, "d" * 40)):
            (scratch / name / "single").mkdir(parents=True)
            # The kept reference sits in the first file: grep stops at it while cat still has megabytes to write.
            text = f'{{"image": "{kept}"}}{padding}\n' if index == 0 else f'{{"image": "other"}}{padding}\n'
            (scratch / name / "single/compose.json").write_text(text)
        body = ('SCRATCH="$1"; RELEASES="$1"; KEPT="$2"; UNUSED="$3"; '
                'docker() { case "$*" in "image ls"*) printf "%s\\n" "$KEPT" "$UNUSED" ;; '
                '"image rm"*) echo "$3" >>"$SCRATCH/removed" ;; esac; }; prune_content_images')
        result = host_function(body, str(scratch), kept, unused)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((scratch / "removed").read_text().split(), [unused])

    CONTENT_IMAGES = ('SCRATCH="$1"; RELEASES="$1/releases"; docker() { case "$*" in "image ls"*) '
                      'echo ns/metrilark-caddy:content-x ;; "image rm"*) echo "$3" >>"$SCRATCH/removed" ;; esac; }; '
                      'prune_content_images')

    def content_images(self, compose: dict[str, str | None]) -> tuple[subprocess.CompletedProcess[str], Path]:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (scratch / "releases").mkdir()
        for name, text in compose.items():
            (scratch / "releases" / name / "single").mkdir(parents=True)
            if text is not None:
                (scratch / "releases" / name / "single/compose.json").write_text(text)
        return host_function(self.CONTENT_IMAGES, str(scratch)), scratch

    def test_a_named_content_image_stays_and_an_unnamed_one_goes(self) -> None:
        result, scratch = self.content_images({"a" * 40: '{"image": "ns/metrilark-caddy:content-x"}'})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((scratch / "removed").exists())
        result, scratch = self.content_images({"a" * 40: '{"image": "other"}'})
        self.assertEqual((scratch / "removed").read_text().split(), ["ns/metrilark-caddy:content-x"])

    def test_a_content_image_stays_when_no_compose_file_exists(self) -> None:
        result, scratch = self.content_images({})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((scratch / "removed").exists())
        self.assertIn("kept ns/metrilark-caddy:content-x", result.stderr)

    @unittest.skipIf(os.geteuid() == 0, "root reads every file")
    def test_a_content_image_stays_when_a_kept_compose_file_cannot_be_read(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        unreadable = scratch / "releases" / ("b" * 40) / "single/compose.json"
        unreadable.parent.mkdir(parents=True)
        unreadable.write_text('{"image": "ns/metrilark-caddy:content-x"}')
        unreadable.chmod(0)
        self.addCleanup(unreadable.chmod, stat.S_IRUSR | stat.S_IWUSR)
        result = host_function(self.CONTENT_IMAGES, str(scratch))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((scratch / "removed").exists())
        self.assertIn("cannot all be read", result.stderr)

    @unittest.skipIf(os.geteuid() == 0, "root removes every file")
    def test_a_release_directory_that_cannot_be_removed_is_named_and_is_only_a_warning(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        locked = scratch / "releases" / ("c" * 40)
        (locked / "single").mkdir(parents=True)
        locked.chmod(stat.S_IRUSR | stat.S_IXUSR)
        self.addCleanup(locked.chmod, stat.S_IRWXU)
        body = 'RELEASES="$1/releases"; docker() { :; }; prune_release "$2" || echo failed; echo done'
        result = host_function(body, str(scratch), "c" * 40)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.split(), ["done"])
        self.assertIn(f"{'c' * 40}: its directory could not be removed", result.stderr)

    def test_the_kept_releases_survive_a_log_longer_than_the_pipe(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        shas = [f"{number:040x}" for number in range(100_000)]
        (scratch / "releases.log").write_text("\n".join(shas) + "\n")
        result = host_function('RELEASE_LOG="$1/releases.log"; kept_releases', str(scratch))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.split(), shas[::-1][:3])


class HashProbeTests(unittest.TestCase):
    def test_the_probe_copies_control_pg_without_what_would_clash(self) -> None:
        document = {"services": {"control-pg": {"image": "pg@sha256:" + "0" * 64, "ports": ["127.0.0.1:5432:5432"],
                                                "depends_on": ["x"], "networks": {"data": {}}, "volumes": ["/srv/a:/b"],
                                                "secrets": ["s"], "labels": {"k": "v"}}, "api": {"image": "a"}},
                    "volumes": {"named": {}}, "secrets": {"s": {"file": "/etc/s"}}, "networks": {"data": {}}}
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (scratch / "compose.json").write_text(json.dumps(document))
        result = host_function('python3 -I -c "$PROBE_COMPOSE" "$1"', str(scratch / "compose.json"))
        probe = json.loads(result.stdout)
        service = probe["services"]["control-pg"]
        self.assertEqual(sorted(probe), ["name", "secrets", "services"])
        self.assertEqual(list(probe["services"]), ["control-pg"])
        self.assertEqual(service["network_mode"], "none")
        for gone in ("ports", "depends_on", "networks"):
            self.assertNotIn(gone, service)
        self.assertEqual((service["volumes"], service["labels"]), (["/srv/a:/b"], {"k": "v"}))
        self.assertNotIn("--volumes", host_source().split("hash_probe() {", 1)[1].split("\n}\n")[0])

    def test_a_probe_that_cannot_be_created_is_named_so(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (scratch / "bin").mkdir()
        (scratch / "bin/docker").write_text('#!/bin/sh\ncase "$*" in *" create "*) exit 1 ;; esac\necho "control-pg ' + "a" * 64 + '"\n')
        (scratch / "bin/docker").chmod(stat.S_IRWXU)
        (scratch / "opt").mkdir()
        (scratch / "opt/compose.json").write_text(json.dumps({"services": {"control-pg": {"image": "pg"}}}))
        result = host_function('STATE_DIR="$1"; DEPLOY_DIR="$1/opt"; ( set -e; compose_hash_self_test )', str(scratch),
                               env={"PATH": f"{scratch / 'bin'}{os.pathsep}{TEST_PATH['PATH']}"})
        self.assertEqual(result.returncode, 77)
        self.assertIn("could not be created", result.stderr)
        self.assertEqual(sorted(p.name for p in scratch.iterdir()), ["bin", "opt"])

    def probe_result(self, wanted: str, running: str) -> subprocess.CompletedProcess[str]:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (scratch / "bin").mkdir()
        (scratch / "bin/docker").write_text(
            "#!/bin/sh\ncase \"$*\" in\n"
            f"  *\" config \"*) printf 'control-pg %s\\n' '{wanted}' ;;\n"
            f"  \"ps \"*) printf '%s\\n' '{running}' ;;\nesac\n")
        (scratch / "bin/docker").chmod(stat.S_IRWXU)
        (scratch / "opt").mkdir()
        (scratch / "opt/compose.json").write_text(json.dumps({"services": {"control-pg": {"image": "pg"}}}))
        return host_function('STATE_DIR="$1"; DEPLOY_DIR="$1/opt"; ( set -e; compose_hash_self_test )', str(scratch),
                             env={"PATH": f"{scratch / 'bin'}{os.pathsep}{TEST_PATH['PATH']}"})

    def test_a_hash_mismatch_names_hashes_and_never_prints_hostile_text(self) -> None:
        result = self.probe_result("a" * 64, "b" * 64)
        self.assertEqual(result.returncode, 77)
        self.assertIn("prints 'aaaaaaaaaaaa' for a fresh container labelled 'bbbbbbbbbbbb'", result.stderr)
        result = self.probe_result("c" * 64, "\x1b[31mforged")
        self.assertEqual(result.returncode, 77)
        self.assertNotIn("\x1b", result.stderr)
        self.assertNotIn("forged", result.stderr)
        self.assertIn("labelled '?'", result.stderr)


class ReleaseSecretsSingleTests(unittest.TestCase):
    def test_single_takes_the_entries_of_main(self) -> None:
        secrets = load("release_secrets_single", "scripts/release_secrets.py")
        single = [entry["name"] for entry in secrets.node_entries(MANIFEST, "single")]
        self.assertEqual(single, [entry["name"] for entry in secrets.node_entries(MANIFEST, "main")])
        self.assertEqual(secrets.github_name("dns-acme-token"), "DNS_ACME_TOKEN")


class MemoryCheckTests(unittest.TestCase):
    """step preflight, memory_fits: the release's budget (release.json) plus a 2 GiB reserve against MemTotal."""

    def check(self, meminfo: str | None, release: dict | str | None,
              limits: dict[str, object] | str | None = None) -> subprocess.CompletedProcess[str]:
        """`limits`: the mem_limit of each service of the release's single/compose.json (text is written as is);
        by default one service far under any budget, so the tests of MemTotal stay about MemTotal."""
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        if meminfo is not None:
            (root / "proc").mkdir()
            (root / "proc/meminfo").write_text(meminfo)
        release_dir = root / "release"
        release_dir.mkdir()
        (release_dir / "release.json").write_text(
            release if isinstance(release, str) else json.dumps({"sha": SHA, "files": {}, **(release or {})}))
        (release_dir / "single").mkdir()
        if isinstance(limits, str):
            compose = limits
        else:
            services = {"api": "1g"} if limits is None else limits
            compose = json.dumps({"services": {name: ({} if limit is None else {"mem_limit": limit})
                                               for name, limit in services.items()}})
        (release_dir / "single/compose.json").write_text(compose)
        body = f'HOST_ROOT="$1"; RELEASE_DIR="$2"; NODE_DIR="$2/single"; SHA={SHA}; ( memory_fits )'
        return host_function(body, str(root), str(release_dir))

    @staticmethod
    def meminfo(gib: float) -> str:
        return f"MemTotal:       {int(gib * 1024 * 1024)} kB\nMemFree:         1234 kB\n"

    def test_the_four_sizes_of_the_contract(self) -> None:
        small = {"host_size": "small", "memory_budget_mib": 13312}
        full = {"host_size": "full", "memory_budget_mib": 28672}
        cases = [("small on a 16 GB server, the least it shows", 15.2, small, True),
                 ("small on a 16 GB server, the most it shows", 15.6, small, True),
                 ("full on a 32 GB server, the least it shows", 30.5, full, True),
                 ("full on a 32 GB server, the most it shows", 31.3, full, True),
                 ("full on a 16 GB server", 15.6, full, False),
                 ("small on an 8 GB server", 7.6, small, False)]
        for label, gib, release, fits in cases:
            with self.subTest(label):
                result = self.check(self.meminfo(gib), release)
                self.assertEqual(result.returncode == 0, fits, result.stderr)
                if not fits:
                    self.assertEqual(result.returncode, 77)

    def test_the_refusal_names_the_size_the_budget_the_memory_found_and_the_way_out(self) -> None:
        result = self.check(self.meminfo(15.6), {"host_size": "full", "memory_budget_mib": 28672})
        for part in ("host size 'full'", "28672 MiB", "30720 MiB", "this server has 15974 MiB", "HOST_SIZE", "more memory"):
            self.assertIn(part, result.stderr)

    def test_memory_that_cannot_be_read_refuses(self) -> None:
        small = {"host_size": "small", "memory_budget_mib": 13312}
        garbled = {"no file": None, "empty": "", "no MemTotal": "MemFree: 99999999 kB\n",
                   "not a number": "MemTotal: lots kB\n", "zero": "MemTotal: 0 kB\n",
                   "another unit": "MemTotal: 99999999 MB\n", "no unit": "MemTotal: 99999999\n",
                   "negative": "MemTotal: -99999999 kB\n", "a decimal": "MemTotal: 99999999.5 kB\n"}
        for label, text in garbled.items():
            with self.subTest(label):
                result = self.check(text, small)
                self.assertEqual(result.returncode, 77)
                self.assertIn("cannot be read", result.stderr)

    def test_a_release_without_a_budget_refuses(self) -> None:
        enough = self.meminfo(64)
        wrong = {"missing": {}, "no size": {"memory_budget_mib": 13312}, "no budget": {"host_size": "small"},
                 "zero": {"host_size": "small", "memory_budget_mib": 0},
                 "text": {"host_size": "small", "memory_budget_mib": "13312"},
                 "a float": {"host_size": "small", "memory_budget_mib": 13312.5},
                 "a bool": {"host_size": "small", "memory_budget_mib": True},
                 "a bad size": {"host_size": "Small!", "memory_budget_mib": 13312}}
        for label, release in wrong.items():
            with self.subTest(label):
                result = self.check(enough, release)
                self.assertEqual(result.returncode, 77)
                self.assertIn("names no host size and memory budget", result.stderr)

    def test_a_budget_of_nine_digits_or_more_refuses_and_nothing_wraps(self) -> None:
        enough = self.meminfo(64)
        for budget in (100000000, 9223372036854775807, 9223372036854775808, 10**30):
            with self.subTest(budget=budget):
                result = self.check(enough, {"host_size": "small", "memory_budget_mib": budget})
                self.assertEqual(result.returncode, 77)
                self.assertIn("names no host size and memory budget", result.stderr)
        result = self.check(self.meminfo(107000), {"host_size": "small", "memory_budget_mib": 99999999})
        self.assertEqual(result.returncode, 0, result.stderr)

    # The mem_limit of every service in the renders of today (infra/render.py single [--size small]).
    FULL_LIMITS = {"api": "512m", "caddy": "256m", "clickhouse": "14g", "clickhouse-backup": "256m", "control-pg": "4g",
                   "ingest": "256m", "journal-guard-a": "128m", "journal-guard-b": "128m", "journal-pg-a": "3g",
                   "journal-pg-b": "1g", "salt-rotator": "128m", "web": "512m", "worker": "1g"}
    SMALL_LIMITS = {**FULL_LIMITS, "clickhouse": "6g", "control-pg": "1536m", "journal-pg-a": "1536m",
                    "worker": "768m"}

    def test_the_compose_limits_of_each_size_fit_its_budget(self) -> None:
        # The sums the renders have today: 25,728 MiB (budget 28,672) and 13,184 MiB (budget 13,312).
        cases = (("full", 28672, self.FULL_LIMITS, 25728), ("small", 13312, self.SMALL_LIMITS, 13184))
        for size, budget, limits, total in cases:
            with self.subTest(size):
                self.assertEqual(sum(int(v[:-1]) * (1024 if v[-1] == "g" else 1) for v in limits.values()), total)
                result = self.check(self.meminfo(64), {"host_size": size, "memory_budget_mib": budget}, limits)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_a_full_compose_with_the_small_budget_refuses_before_anything_changes(self) -> None:
        result = self.check(self.meminfo(64), {"host_size": "small", "memory_budget_mib": 13312}, self.FULL_LIMITS)
        self.assertEqual(result.returncode, 77)
        self.assertIn("limit 25728 MiB together, over the budget of 13312 MiB", result.stderr)
        self.assertIn("same HOST_SIZE", result.stderr)

    def test_a_service_without_a_limit_or_with_a_garbled_one_refuses(self) -> None:
        release = {"host_size": "small", "memory_budget_mib": 13312}
        wrong = {"missing": None, "empty": "", "a number": 1024, "no unit": "512", "kibibytes": "512k",
                 "upper case": "512M", "a decimal": "1.5g", "a sign": "-1g", "zero": "0m", "text": "lots",
                 "a space": "512m ", "ten digits": "1234567890m", "non-ASCII digits": "٥١٢m"}
        for label, limit in wrong.items():
            with self.subTest(label):
                result = self.check(self.meminfo(64), release, {"api": "1g", "worker": limit})
                self.assertEqual(result.returncode, 77)
                self.assertIn("service 'worker' has no mem_limit", result.stderr)

    def test_a_service_name_with_a_newline_or_an_escape_sequence_stays_on_one_line(self) -> None:
        release = {"host_size": "small", "memory_budget_mib": 13312}
        name = "api\nforged line\x1b[31m"
        result = self.check(self.meminfo(64), release, {name: None})
        self.assertEqual(result.returncode, 77)
        self.assertNotIn("\x1b", result.stderr)
        self.assertIn(r"service 'api\nforged line\x1b[31m' has no mem_limit", result.stderr)
        self.assertFalse([line for line in result.stderr.splitlines() if line.startswith("forged line")])

    def test_a_compose_that_cannot_be_read_as_services_refuses(self) -> None:
        release = {"host_size": "small", "memory_budget_mib": 13312}
        for label, text in {"not json": "{", "no services": "{}", "no services at all": '{"services": {}}',
                            "services is a list": '{"services": []}', "a service is a string": '{"services": {"a": "1g"}}'}.items():
            with self.subTest(label):
                result = self.check(self.meminfo(64), release, text)
                self.assertEqual(result.returncode, 77)
                self.assertIn("do not fit the release's memory budget", result.stderr)

    # What a hostile bundle can hold in a JSON file the preflight reads as root: a top level that is
    # not an object, nesting deeper than the parser allows, and text that is not JSON (it carries the
    # canary to show that nothing of the file is echoed).
    HOSTILE_JSON = {"a top-level list": "[]", "deep nesting": "[" * 200000 + "]" * 200000,
                    "not JSON": f"{CANARY} {{"}

    def assertRefusedWithoutTraceback(self, result: subprocess.CompletedProcess[str]) -> None:
        self.assertEqual(result.returncode, 77, result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertNotIn(CANARY, result.stderr)

    def test_a_hostile_release_json_refuses_the_memory_check_without_a_traceback(self) -> None:
        for label, text in self.HOSTILE_JSON.items():
            with self.subTest(label):
                result = self.check(self.meminfo(64), text)
                self.assertRefusedWithoutTraceback(result)
                self.assertIn("names no host size and memory budget", result.stderr)

    def test_a_hostile_compose_json_refuses_the_memory_check_without_a_traceback(self) -> None:
        release = {"host_size": "small", "memory_budget_mib": 13312}
        for label, text in self.HOSTILE_JSON.items():
            with self.subTest(label):
                result = self.check(self.meminfo(64), release, text)
                self.assertRefusedWithoutTraceback(result)
                self.assertIn("do not fit the release's memory budget", result.stderr)

    def test_a_hostile_release_json_refuses_the_bundle_check_without_a_traceback(self) -> None:
        for label, text in self.HOSTILE_JSON.items():
            with self.subTest(label):
                root = Path(self.enterContext(tempfile.TemporaryDirectory()))
                (root / "release.json").write_text(text)
                result = host_function(f'RELEASE_DIR="$1"; SHA={SHA}; ( bundle_complete )', str(root))
                self.assertRefusedWithoutTraceback(result)
                self.assertIn("does not match its release.json", result.stderr)

    def test_a_hostile_compose_json_refuses_the_sdk_version_check_without_a_traceback(self) -> None:
        for label, text in self.HOSTILE_JSON.items():
            with self.subTest(label):
                root = Path(self.enterContext(tempfile.TemporaryDirectory()))
                (root / "sdk/browser").mkdir(parents=True)
                (root / "sdk/browser/package.json").write_text('{"version": "1.0.0"}')
                (root / "deploy/local-staging/bootstrap").mkdir(parents=True)
                (root / "deploy/local-staging/bootstrap/sdk_release.sql").write_text("select 1;")
                (root / "compose.json").write_text(text)
                result = host_function('RELEASE_DIR="$1"; NODE_DIR="$1"; ( sdk_versions_agree )', str(root))
                self.assertRefusedWithoutTraceback(result)
                self.assertIn("the SDK versions disagree", result.stderr)

    HOSTILE_NAME = "evil\nforged line\x1b[31m"

    def assertOneLineWithoutRawControls(self, result: subprocess.CompletedProcess[str], needle: str) -> None:
        self.assertEqual(result.returncode, 77, result.stderr)
        self.assertNotIn("\x1b", result.stderr)
        self.assertIn(needle, result.stderr)
        self.assertEqual([line for line in result.stderr.splitlines() if line.startswith("forged line")], [])

    def test_file_names_from_a_bundle_are_printed_escaped(self) -> None:
        digest = "0" * 64
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "release.json").write_text(json.dumps({"sha": SHA, "files": {self.HOSTILE_NAME: digest}}))
        result = host_function(f'RELEASE_DIR="$1"; SHA={SHA}; ( bundle_complete )', str(root))
        self.assertOneLineWithoutRawControls(result, r"evil\nforged line\x1b[31m")
        (root / self.HOSTILE_NAME).write_text("content")
        (root / "release.json").write_text(json.dumps({"sha": SHA, "files": {self.HOSTILE_NAME: digest}}))
        result = host_function(f'RELEASE_DIR="$1"; SHA={SHA}; ( bundle_complete )', str(root))
        self.assertOneLineWithoutRawControls(result, "changed since packing")
        self.assertIn(r"evil\nforged line\x1b[31m", result.stderr)

    def test_versions_from_a_bundle_are_printed_escaped(self) -> None:
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "sdk/browser").mkdir(parents=True)
        (root / "sdk/browser/package.json").write_text(json.dumps({"version": self.HOSTILE_NAME}))
        (root / "deploy/local-staging/bootstrap").mkdir(parents=True)
        (root / "deploy/local-staging/bootstrap/sdk_release.sql").write_text("select 1;")
        announced = json.dumps("browser/9.9.9\nforged line\x1b[0m")
        compose = {"services": {"ingest": {"environment": {"METRILARK__INGEST__SDK_RELEASES": announced}}}}
        (root / "compose.json").write_text(json.dumps(compose))
        result = host_function('RELEASE_DIR="$1"; NODE_DIR="$1"; ( sdk_versions_agree )', str(root))
        self.assertOneLineWithoutRawControls(result, "the SDK versions disagree")
        self.assertIn(r"evil\nforged line\x1b[31m", result.stderr)

    def test_the_preflight_checks_memory_and_the_plan_says_so(self) -> None:
        source = host_source()
        preflight = source.split("\npreflight() {", 1)[1].split("\n}\n")[0]
        self.assertIn("memory_fits", preflight)
        self.assertIn('"$(at /proc/meminfo)"', source)
        result = subprocess.run(["bash", str(HOST_DEPLOY), "--dry-run", SHA], capture_output=True, text=True,
                                env=TEST_PATH, timeout=60, check=False)
        line = next(line for line in result.stdout.splitlines() if line.startswith("step preflight:"))
        self.assertIn("MemTotal", line)


if __name__ == "__main__":
    unittest.main()
