"""Offline tests of the stand's demo bootstrap and demo site (4-14 S2).

No Docker, no API: the pure parts of stand_bootstrap.py and the static shape
of the demo service, its Caddyfile, page and bootstrap SQL.
"""
from __future__ import annotations

import json
import re
import runpy
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
BOOTSTRAP = runpy.run_path(str(ROOT / "scripts/dev/stand_bootstrap.py"))
SERVICES = runpy.run_path(str(ROOT / "scripts/dev/stand_services.py"))
COMPOSE = (ROOT / "deploy/local-staging.yml").read_text()
DEMO_CADDYFILE = (ROOT / "deploy/local-staging/demo.Caddyfile").read_text()
DEMO_PAGE = (ROOT / "deploy/local-staging/demo/index.html").read_text()
SDK_RELEASE_SQL = (ROOT / "deploy/local-staging/bootstrap/sdk_release.sql").read_text()
BOUNCE_CURSOR_SQL = (ROOT / "deploy/local-staging/bootstrap/email_bounce_cursor.sql").read_text()
PUBLIC_ID = "mlk_prod_pk_0123456789abcdefghjkmnpqrstvwxyz0"
ENDPOINT = "https://ingest.metrilark.localhost:44321/v1/events"


def environments(**production: object) -> dict[str, object]:
    return {"items": [
        {"name": "production", "public_id": PUBLIC_ID, "hostname_filter_enabled": True, **production},
        {"name": "staging", "public_id": "mlk_stg_pk_0123456789abcdefghjkmnpqrstvwxyz0", "hostname_filter_enabled": False},
    ]}


class BootstrapTests(unittest.TestCase):
    def test_demo_email_is_per_stand_and_refuses_a_foreign_id(self) -> None:
        self.assertEqual(BOOTSTRAP["demo_email"]("0123456789ab"), "demo-owner-0123456789ab@example.test")
        for bad in ("", "0123456789AB", "0123456789abc", "x@y"):
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                BOOTSTRAP["demo_email"](bad)

    def test_the_project_carries_the_demo_domain_so_the_hostname_filter_applies(self) -> None:
        body = BOOTSTRAP["project_input"](SERVICES["DEMO_HOST"])
        self.assertEqual(body["domains"], ["demo.metrilark.localhost"])
        self.assertEqual(body["timezone"], "Etc/UTC")

    def test_production_public_id_requires_one_production_with_the_filter_on(self) -> None:
        self.assertEqual(BOOTSTRAP["production_public_id"](environments()), PUBLIC_ID)
        for broken in (environments(hostname_filter_enabled=False), environments(public_id="mlk_prod_pk_short"),
                       {"items": []}, {"items": environments()["items"] * 2}, None):
            with self.subTest(broken=broken), self.assertRaises(RuntimeError):
                BOOTSTRAP["production_public_id"](broken)

    def test_type_id_checks_the_prefix(self) -> None:
        organization = "org_01j3tw4000e00800000000005h"
        self.assertEqual(BOOTSTRAP["type_id"]({"id": organization}, "org"), organization)
        for payload, prefix in (({"id": organization}, "prj"), ({"id": "org_x"}, "org"), ({}, "org"), ([], "org")):
            with self.subTest(payload=payload, prefix=prefix), self.assertRaises(RuntimeError):
                BOOTSTRAP["type_id"](payload, prefix)

    def test_demo_config_is_json_data_for_the_stand_ingest_only(self) -> None:
        text = BOOTSTRAP["demo_config"](PUBLIC_ID, ENDPOINT)
        match = re.fullmatch(r"window\.metrilarkDemo = Object\.freeze\((\{.*\})\);\n", text)
        self.assertIsNotNone(match)
        assert match is not None
        self.assertEqual(json.loads(match[1]), {"project": PUBLIC_ID, "endpoint": ENDPOINT})
        for public_id, endpoint in ((PUBLIC_ID, "https://ingest.example.com/v1/events"),
                                    (PUBLIC_ID, "http://ingest.metrilark.localhost:44321/v1/events"),
                                    (PUBLIC_ID, ENDPOINT + "?x=1"),
                                    ('mlk_prod_pk_"</script>', ENDPOINT)):
            with self.subTest(public_id=public_id, endpoint=endpoint), self.assertRaises(RuntimeError):
                BOOTSTRAP["demo_config"](public_id, endpoint)

    def test_stack_env_names_the_password_file_and_never_the_password(self) -> None:
        services = {"STAND_SECRETS_DIR": "/state/secrets", "STAND_DEMO_HOST": "demo.metrilark.localhost",
                    "STAND_DEMO_PORT": "45678"}
        values = BOOTSTRAP["demo_state"](services, "demo-owner-0123456789ab@example.test",
                                         "org_01j3tw4000e00800000000005h", "prj_01j3tw4000e008000000000051", PUBLIC_ID)
        self.assertEqual(values["METRILARK_LIVE_DEMO_PASSWORD_FILE"], "/state/secrets/demo-owner-password")
        self.assertEqual(values["METRILARK_LIVE_DEMO_URL"], "http://demo.metrilark.localhost:45678/")
        self.assertEqual(values["METRILARK_LIVE_DEMO_PROJECT_ID"], "prj_01j3tw4000e008000000000051")
        for key in values:
            self.assertRegex(key, r"^METRILARK_LIVE_DEMO_[A-Z_]+$")
        self.assertFalse(any("PASSWORD" in key and not key.endswith("_FILE") for key in values))

    def test_confirmation_token_comes_only_from_the_confirm_email_link(self) -> None:
        token = "A" * 43
        self.assertEqual(BOOTSTRAP["confirmation_token"](f"open https://app/confirm-email#t={token} now"), token)
        self.assertIsNone(BOOTSTRAP["confirmation_token"](f"https://app/recover#t={token}"))
        self.assertIsNone(BOOTSTRAP["confirmation_token"]("https://app/confirm-email#t=short"))


class DemoSiteTests(unittest.TestCase):
    def demo_block(self) -> str:
        blocks = re.split(r"^  (?=[a-z][a-z-]+:\n)", COMPOSE.split("\nservices:\n", 1)[1], flags=re.M)
        return next(block for block in blocks if block.startswith("demo:"))

    def test_demo_service_is_loopback_read_only_and_holds_no_secret(self) -> None:
        block = self.demo_block()
        self.assertIn('- "127.0.0.1::80"', block)
        mounts = re.findall(r"^      - (\S+)$", block.split("volumes:", 1)[1].split("healthcheck:", 1)[0], re.M)
        self.assertEqual(len(mounts), 3)
        self.assertTrue(all(mount.endswith(":ro") for mount in mounts), mounts)
        self.assertIn("../sdk/browser/dist/js:/srv/sdk:ro", mounts)
        self.assertNotRegex(block, r"STAND_[A-Z_]*(PASSWORD|SECRET|TOKEN)")
        self.assertEqual(SERVICES["CONTAINER_PORTS"]["DEMO_PORT"], ("demo", 80))

    def test_caddyfile_serves_the_demo_host_without_admin_or_tls(self) -> None:
        self.assertIn(f"http://{SERVICES['DEMO_HOST']}:80 {{", DEMO_CADDYFILE)
        self.assertIn("admin off", DEMO_CADDYFILE)
        self.assertIn("auto_https off", DEMO_CADDYFILE)

    def test_page_loads_its_config_and_the_sdk_tag(self) -> None:
        self.assertIn('<script src="/demo-config.js"></script>', DEMO_PAGE)
        self.assertIn('tag.src = "/sdk/script.js"', DEMO_PAGE)
        self.assertIn('"data-project"', DEMO_PAGE)
        self.assertIn('"data-endpoint"', DEMO_PAGE)

    def test_sdk_release_rows_match_the_versions_ingest_announces(self) -> None:
        announced = {release.replace("/", " ") for release in json.loads(SERVICES["SDK_RELEASES"])}
        rows = {f"{name} {major}.{minor}.{patch}" for name, major, minor, patch
                in re.findall(r"\('([a-z]+)', ([0-9]+), ([0-9]+), ([0-9]+), now\(\)\)", SDK_RELEASE_SQL)}
        self.assertEqual(rows, announced)
        self.assertIn("SET LOCAL ROLE cp_owner;", SDK_RELEASE_SQL)
        self.assertIn("ON CONFLICT DO NOTHING", SDK_RELEASE_SQL)

    def test_every_environment_announces_the_browser_sdk_the_release_ships(self) -> None:
        # host-deploy's preflight refuses a release whose versions disagree.
        version = json.loads((ROOT / "sdk/browser/package.json").read_text())["version"]
        self.assertEqual(re.findall(r"\('browser', ([0-9]+), ([0-9]+), ([0-9]+)", SDK_RELEASE_SQL), [tuple(version.split("."))])
        for values in sorted((ROOT / "infra/envs").glob("*/values.toml")):
            with self.subTest(values.parent.name):
                announced = json.loads(tomllib.loads(values.read_text())["app"]["sdk_releases"])
                # A pinned tag keeps loading its old file, so published versions stay announced.
                self.assertLessEqual({"browser/0.1.0", "browser/0.2.0", f"browser/{version}", "node/0.1.0"}, set(announced))

    def test_bounce_cursor_row_is_fake_only_and_only_once_the_table_exists(self) -> None:
        # 4-14 S7, B2-12: the table arrives with 4-08; before it the file is a no-op.
        self.assertIn("SET LOCAL ROLE cp_owner;", BOUNCE_CURSOR_SQL)
        guard = BOUNCE_CURSOR_SQL.index("IF to_regclass('public.email_bounce_cursor') IS NOT NULL THEN")
        insert = BOUNCE_CURSOR_SQL.index("INSERT INTO public.email_bounce_cursor")
        self.assertLess(guard, insert)
        self.assertEqual(re.findall(r"VALUES \('([a-z]+)'\)", BOUNCE_CURSOR_SQL), ["fake"])
        self.assertIn("ON CONFLICT (provider) DO NOTHING", BOUNCE_CURSOR_SQL)

    def test_demo_ids_survive_stop_and_start_without_any_secret(self) -> None:
        services = {"STAND_SECRETS_DIR": "/s/secrets", "STAND_DEMO_HOST": "demo.metrilark.localhost",
                    "STAND_DEMO_PORT": "41001"}
        values = BOOTSTRAP["demo_state"](services, "demo-0123456789ab@metrilark.localhost",
                                         "org_" + "0" * 26, "prj_" + "1" * 26, PUBLIC_ID)
        text = BOOTSTRAP["demo_ids_text"](values)
        self.assertNotIn("PASSWORD", text)
        self.assertNotIn("41001", text, "the demo port changes on every start")
        ids = BOOTSTRAP["parse_demo_ids"](text)
        moved = BOOTSTRAP["demo_state"]({**services, "STAND_DEMO_PORT": "42002"}, *(
            ids[key] for key in BOOTSTRAP["DEMO_IDS"]))
        self.assertEqual(moved["METRILARK_LIVE_DEMO_URL"], "http://demo.metrilark.localhost:42002/")
        self.assertEqual({key: moved[key] for key in ids}, ids)
        for broken in (text + "OTHER=1\n", text.replace("org_", "prj_"), text.replace(PUBLIC_ID, "x")):
            with self.subTest(broken=broken), self.assertRaises(RuntimeError):
                BOOTSTRAP["parse_demo_ids"](broken)


if __name__ == "__main__":
    unittest.main()
