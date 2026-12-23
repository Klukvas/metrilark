"""Tests of scripts/release_secrets.py and infra/render.py --release
(4-09 S14): which secret reaches which node, ClickHouse's hash file, the
tar members, SCRAM verifiers and the login SQL, the released image tags.
"""
from __future__ import annotations

import base64
import hashlib
import importlib.util
import io
import json
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


SECRETS = load("release_secrets_under_test", "scripts/release_secrets.py")
RENDER = load("infra_render_for_release", "infra/render.py")
MANIFEST = [
    {"name": "control-pg-cp-api", "role": "control:cp_api", "nodes": ["main"]},
    {"name": "control-pg-replicator", "role": "control:cp_replicator", "nodes": ["main", "secondary"], "pending": "R-14"},
    {"name": "control-pg-cp-failover", "role": "control:cp_failover", "operator_only": True},
    {"name": "journal-ingest-writer", "role": "journal:ingest_writer", "nodes": ["main", "secondary"]},
    {"name": "ingest-fingerprint", "nodes": ["main", "secondary"]},
    {"name": "clickhouse-worker", "role": "clickhouse:worker", "nodes": ["main"]},
    {"name": "clickhouse-metrilark", "role": "clickhouse:metrilark", "operator_only": True},
]
VALUES = {"control-pg-cp-api": "a1", "control-pg-cp-failover": "f1", "journal-ingest-writer": "j1",
          "ingest-fingerprint": "base64:" + base64.b64encode(bytes(range(32))).decode(),
          "clickhouse-worker": "w1", "clickhouse-metrilark": "m1"}
USERS_D = ('<clickhouse><users><worker><password_sha256_hex incl="clickhouse_worker_password_sha256_hex"/></worker>'
           '<metrilark><password_sha256_hex incl="clickhouse_metrilark_password_sha256_hex"/></metrilark></users></clickhouse>')
MOUNT = "/etc/metrilark/secrets/clickhouse-password-hashes.xml:/x:ro"


def render_tree(scratch: str, mounted: bool = True) -> Path:
    root = Path(scratch)
    for node in ("main", "secondary"):
        services = {"clickhouse": {"volumes": [MOUNT]}} if node == "main" and mounted else {"ingest": {}}
        (root / node / "clickhouse/users.d").mkdir(parents=True)
        (root / node / "compose.json").write_text(json.dumps({"services": services}))
        (root / node / SECRETS.USERS_D).write_text(USERS_D)
    return root


class NodeFileTests(unittest.TestCase):
    def files(self, node: str, values: dict[str, str] = VALUES) -> dict[str, bytes]:
        with tempfile.TemporaryDirectory() as scratch:
            users = SECRETS.hash_users(render_tree(scratch), node)
            return SECRETS.node_files(MANIFEST, values, node, users)

    def test_each_node_gets_its_own_and_never_an_operator_only_secret(self) -> None:
        self.assertEqual(sorted(self.files("main")), ["clickhouse-password-hashes.xml", "clickhouse-worker",
                                                      "control-pg-cp-api", "ingest-fingerprint", "journal-ingest-writer"])
        self.assertEqual(sorted(self.files("secondary")), ["ingest-fingerprint", "journal-ingest-writer"])

    def test_binary_values_are_decoded(self) -> None:
        self.assertEqual(self.files("secondary")["ingest-fingerprint"], bytes(range(32)))

    def test_a_missing_secret_fails_unless_pending(self) -> None:
        values = {key: value for key, value in VALUES.items() if key != "journal-ingest-writer"}
        with self.assertRaisesRegex(SECRETS.SecretsError, "journal-ingest-writer: listed for secondary"):
            self.files("secondary", values)

    def test_hashes_cover_every_include_including_operator_only_users(self) -> None:
        text = self.files("main")["clickhouse-password-hashes.xml"].decode()
        self.assertIn(f"<clickhouse_metrilark_password_sha256_hex>{hashlib.sha256(b'm1').hexdigest()}<", text)
        self.assertIn(f"<clickhouse_worker_password_sha256_hex>{hashlib.sha256(b'w1').hexdigest()}<", text)
        self.assertNotIn("m1<", text)

    def test_a_hash_without_a_password_fails(self) -> None:
        values = {key: value for key, value in VALUES.items() if key != "clickhouse-metrilark"}
        with self.assertRaisesRegex(SECRETS.SecretsError, "ClickHouse user metrilark"):
            self.files("main", values)

    def test_no_hash_file_where_compose_does_not_mount_it(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            self.assertEqual(SECRETS.hash_users(render_tree(scratch, mounted=False), "main"), [])

    def test_tar_members_are_roots_and_0400(self) -> None:
        archive = tarfile.open(fileobj=io.BytesIO(SECRETS.tar_of({"a": b"1", "b": b"2"})))
        self.assertEqual([(m.name, m.mode, m.uid, m.gid) for m in archive.getmembers()],
                         [("a", 0o400, 0, 0), ("b", 0o400, 0, 0)])

    def test_dotenv_keeps_equals_signs_in_values(self) -> None:
        self.assertEqual(SECRETS.parse_dotenv("a=b=c\n# note\n\n"), {"a": "b=c"})
        with self.assertRaises(SECRETS.SecretsError):
            SECRETS.parse_dotenv("no separator\n")


class SingleNodeTests(unittest.TestCase):
    """--node single (stage 6): the entries of main, rendered under <render>/single/."""

    def test_single_gets_what_main_gets_from_its_own_render(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = render_tree(scratch)
            (root / "single").mkdir()
            (root / "main").rename(root / "single" / "main-copy")
            for name in ("compose.json", "clickhouse"):
                (root / "single" / "main-copy" / name).rename(root / "single" / name)
            users = SECRETS.hash_users(root, "single")
            files = SECRETS.node_files(MANIFEST, VALUES, "single", users)
        self.assertEqual(sorted(files), ["clickhouse-password-hashes.xml", "clickhouse-worker", "control-pg-cp-api",
                                         "ingest-fingerprint", "journal-ingest-writer"])

    def test_a_missing_issued_secret_names_its_github_variable(self) -> None:
        manifest = [{"name": "dns-acme-token", "source": "issued", "nodes": ["main"]}]
        with self.assertRaisesRegex(SECRETS.SecretsError, "set HETZNER_DNS_TOKEN in the GitHub Environment"):
            SECRETS.node_files(manifest, {}, "single", [])
        self.assertEqual(SECRETS.github_name("clickhouse-backup-age-recipient"), "OWNER_RECOVERY_AGE_RECIPIENT")
        self.assertEqual(SECRETS.github_name("smtp-password"), "SMTP_PASSWORD")


class LoginTests(unittest.TestCase):
    def test_scram_verifier_matches_rfc_7677(self) -> None:
        verifier = SECRETS.scram_verifier("pencil", base64.b64decode("W22ZaJ0SNY7soEsUEjb6gQ=="))
        self.assertEqual(verifier.split("$", 1)[0], "SCRAM-SHA-256")
        self.assertTrue(verifier.endswith(":wfPLwcE6nTWhTAmQ7tl2KeoiWGPlZqQxSrmfPwDl2dU="))

    def test_role_sql_sets_every_login_of_the_cluster_with_verifiers_only(self) -> None:
        sql = SECRETS.role_sql(MANIFEST, VALUES, "control")
        self.assertEqual([line.split(" PASSWORD ")[0] for line in sql.splitlines()],
                         ["ALTER ROLE cp_api", "ALTER ROLE cp_failover"])
        self.assertNotIn("'a1'", sql)
        self.assertEqual(SECRETS.role_sql(MANIFEST, VALUES, "journal").count("ALTER ROLE"), 1)

    def test_a_login_without_a_password_fails(self) -> None:
        values = {key: value for key, value in VALUES.items() if key != "control-pg-cp-api"}
        with self.assertRaisesRegex(SECRETS.SecretsError, "cp_api has no password"):
            SECRETS.role_sql(MANIFEST, values, "control")

    def test_an_odd_login_or_password_is_refused(self) -> None:
        with self.assertRaisesRegex(SECRETS.SecretsError, "unexpected login"):
            SECRETS.role_sql([{"name": "x", "role": "control:cp_api; DROP"}], {"x": "1"}, "control")
        with self.assertRaisesRegex(SECRETS.SecretsError, "printable ASCII"):
            SECRETS.scram_verifier("pässword")


class ReleasedRenderTests(unittest.TestCase):
    VALUES = {"images.journal": "metrilark-journal:unreleased", "images.app": "metrilark-app:unreleased",
              "images.web": "metrilark-web:unreleased", "images.caddy": "metrilark-caddy:unreleased",
              "images.control_pg": "metrilark-control-pg:unreleased",
              "images.ch_backup": "metrilark-ch-backup:unreleased",
              "images.postgres": "postgres:18.6-bookworm@sha256:f1"}
    SHA = "0123456789abcdef0123456789abcdef01234567"

    def test_only_the_metrilark_images_take_the_sha(self) -> None:
        released = RENDER.released(self.VALUES, self.SHA)
        self.assertEqual(released["images.app"], f"metrilark-app:{self.SHA}")
        self.assertEqual(released["images.postgres"], self.VALUES["images.postgres"])

    def test_a_short_sha_or_a_pinned_tag_is_refused(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "full git sha"):
            RENDER.released(self.VALUES, "0123456")
        with self.assertRaisesRegex(RENDER.RenderError, "unreleased"):
            RENDER.released({**self.VALUES, "images.web": "metrilark-web:v1"}, self.SHA)


if __name__ == "__main__":
    unittest.main()
