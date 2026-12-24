"""Tests of the Caddy rules of infra-policy (4-09 S11).

Offline: each rule on the real repository Caddyfile and deployed template,
with one change per negative case.

Live, `caddy validate`: every rendered node's Caddyfile in the Caddy image,
with the service's rendered environment and a placeholder token file. Set
METRILARK_CADDY_IMAGE to an image of deploy/images/build.sh caddy (needs
Docker and PyYAML for the render).
"""
from __future__ import annotations

import copy
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
VALIDATE_TIMEOUT_S = 120


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RULES = load("infra_caddy_rules_under_test", "scripts/ci/infra_caddy_rules.py")
PROVIDER_VARIABLE = "${METRILARK_DOMAINS_ACME_DNS_PROVIDER}"
TEMPLATE = (ROOT / "infra/templates/common/caddy/Caddyfile.tmpl").read_text()
DEPLOYED = TEMPLATE.replace(PROVIDER_VARIABLE, "hetzner")
COMMON = (ROOT / "config/caddy/Caddyfile").read_text()
ADDRESS = "172.30.0.10"


def caddy(environment: str = "production", **extra: object) -> dict:
    return {"ports": ["80:80", "443:443", "443:443/udp"], "secrets": ["dns-acme-token"],
            "environment": {"METRILARK_ENV": environment, **extra},
            "networks": {"data": {"ipv4_address": ADDRESS}}}


def files(deployed: str = DEPLOYED, common: str = COMMON) -> dict[str, str]:
    return {RULES.DEPLOYED: deployed, RULES.COMMON: common}


class HstsTests(unittest.TestCase):
    def test_each_environment_gets_its_max_age(self) -> None:
        for environment, max_age in (("staging", "300"), ("production", "63072000")):
            with self.subTest(environment=environment):
                self.assertEqual(RULES.check_hsts("x", environment, max_age, files(), caddy(environment)), [])

    def test_max_age_other_than_the_values_is_refused(self) -> None:
        found = RULES.check_hsts("x", "staging", "600", files(), caddy("staging"))
        self.assertEqual(found, ["x: hsts_staging sets max-age=300, the environment's hsts.max_age is 600"])

    def test_caddy_of_another_environment_is_refused(self) -> None:
        found = RULES.check_hsts("x", "production", "63072000", files(), caddy("staging"))
        self.assertEqual(len(found), 1)
        self.assertIn("would not import hsts_production", found[0])

    def test_include_subdomains_is_refused(self) -> None:
        common = COMMON.replace('"max-age=63072000"', '"max-age=63072000; includeSubDomains"')
        found = RULES.check_hsts("x", "production", "63072000", files(common=common), caddy())
        self.assertEqual(found, ["x caddy/Caddyfile.common: includeSubDomains or preload is forbidden (ADR-0010 §6)"])

    def test_preload_in_the_deployed_file_is_refused(self) -> None:
        deployed = DEPLOYED + '\n(extra) {\n\theader Strict-Transport-Security "max-age=1; preload"\n}\n'
        self.assertEqual(len(RULES.check_hsts("x", "production", "63072000", files(deployed), caddy())), 1)

    def test_comments_do_not_count(self) -> None:
        common = COMMON + "\n# includeSubDomains stays out (ADR-0010).\n"
        self.assertEqual(RULES.check_hsts("x", "production", "63072000", files(common=common), caddy()), [])


class IngestLogTests(unittest.TestCase):
    def test_repository_caddyfile_passes(self) -> None:
        self.assertEqual(RULES.check_ingest_log("x", files()), [])

    def test_access_log_on_ingest_is_refused(self) -> None:
        common = COMMON.replace("\t# No access log on this host (ADR-0009)", "\tlog {\n\t\toutput stdout\n\t}\n\t# x", 1)
        self.assertEqual(RULES.check_ingest_log("x", files(common=common)), ["x: an ingest. site opens an access log"])

    def test_missing_log_skip_is_refused(self) -> None:
        common = COMMON.replace("\tlog_skip\n", "", 1)
        self.assertEqual(RULES.check_ingest_log("x", files(common=common)), ["x: an ingest. site lacks log_skip"])


class EdgeTests(unittest.TestCase):
    def check(self, node: str = "main", service: dict | None = None, deployed: str = DEPLOYED) -> list[str]:
        service = caddy() if service is None else service
        return RULES.check_edge("x", node, ADDRESS, files(deployed), {"caddy": service})

    def test_main_and_secondary_pass(self) -> None:
        self.assertEqual(self.check(), [])
        self.assertEqual(self.check("secondary", caddy(METRILARK_DASHBOARD="off")), [])

    def test_missing_caddy_is_refused(self) -> None:
        self.assertEqual(RULES.check_edge("x", "main", ADDRESS, files(), {}), ["x: no caddy service"])

    def test_extra_or_bound_port_is_refused(self) -> None:
        for ports in (["80:80", "443:443", "443:443/udp", "2020:2020"], ["80:80", "443:443"],
                      ["192.0.2.30:80:80", "443:443", "443:443/udp"]):
            with self.subTest(ports=ports):
                service = caddy()
                service["ports"] = ports
                self.assertIn("only 80, 443 and 443/udp", self.check(service=service)[0])

    def test_metrics_on_wireguard_only(self) -> None:
        service = caddy()
        service["ports"] = [*service["ports"], "10.78.0.1:2020:2020"]
        self.assertEqual(RULES.check_edge("x", "main", ADDRESS, files(), {"caddy": service}, "10.78.0.1"), [])
        for port in ("192.0.2.30:2020:2020", "10.78.0.1:2019:2019"):
            with self.subTest(port=port):
                service["ports"] = [*caddy()["ports"], port]
                self.assertEqual(len(RULES.check_edge("x", "main", ADDRESS, files(), {"caddy": service}, "10.78.0.1")), 1)

    def test_long_port_syntax_is_read(self) -> None:
        service = caddy()
        service["ports"] = [{"target": 80, "published": "80", "protocol": "tcp"},
                            {"target": 443, "published": "443", "protocol": "tcp"},
                            {"target": 443, "published": "443", "protocol": "udp"}]
        self.assertEqual(self.check(service=service), [])

    def test_missing_token_secret_is_refused(self) -> None:
        service = caddy()
        service["secrets"] = []
        self.assertEqual(self.check(service=service), ["x caddy: lacks the secret dns-acme-token"])

    def test_cloudflare_is_accepted_and_another_provider_is_refused(self) -> None:
        self.assertEqual(self.check(deployed=TEMPLATE.replace(PROVIDER_VARIABLE, "cloudflare")), [])
        self.assertIn("tls_dns must use dns hetzner or dns cloudflare",
                      self.check(deployed=TEMPLATE.replace(PROVIDER_VARIABLE, "route53"))[0])

    def test_token_in_the_environment_is_refused(self) -> None:
        deployed = DEPLOYED.replace("{file./run/secrets/dns-acme-token}", "{env.HETZNER_TOKEN}")
        self.assertIn("tls_dns must use dns hetzner or dns cloudflare", self.check(deployed=deployed)[0])

    def test_snippet_after_the_import_is_refused(self) -> None:
        start = DEPLOYED.index("(tls_dns)")
        deployed = "import /etc/caddy/Caddyfile.common\n" + DEPLOYED[start:].replace(
            "import /etc/caddy/Caddyfile.common", "")
        self.assertIn("must define tls_dns, then import", self.check(deployed=deployed)[0])

    def test_other_address_is_refused(self) -> None:
        service = caddy()
        service["networks"] = {"data": {"ipv4_address": "172.30.0.11"}}
        self.assertIn("the trusted proxy is '172.30.0.10'", self.check(service=service)[0])

    def test_dashboard_on_the_secondary_is_refused(self) -> None:
        self.assertEqual(self.check("secondary"),
                         ["x caddy: METRILARK_DASHBOARD is 'on', 'off' on the secondary node"])

    def test_dashboard_off_on_the_main_node_is_refused(self) -> None:
        self.assertEqual(len(self.check("main", caddy(METRILARK_DASHBOARD="off"))), 1)

    def test_the_single_host_serves_the_dashboard(self) -> None:
        self.assertEqual(self.check("single"), [])
        self.assertEqual(len(self.check("single", caddy(METRILARK_DASHBOARD="off"))), 1)


class AcmeProviderValueTests(unittest.TestCase):
    """domains.acme_dns_provider is spliced into the Caddyfile: only the two known words render."""

    render = load("infra_render_for_caddy_provider", "infra/render.py")

    def render_with(self, text: str) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            target = Path(scratch) / "infra/envs/single"
            target.mkdir(parents=True)
            source = (ROOT / "infra/envs/single/values.toml").read_text()
            (target / "values.toml").write_text(source.replace('acme_dns_provider = "cloudflare"', text))
            self.render.load_values("single", Path(scratch))

    def test_only_known_providers_render(self) -> None:
        self.render_with('acme_dns_provider = "hetzner"')
        self.render_with('acme_dns_provider = "cloudflare"')
        for text in ('acme_dns_provider = "route53"', 'acme_dns_provider = ""',
                     'acme_dns_provider = "cloudflare\\nimport evil"', 'acme_dns_provider = "x\\ncloudflare"',
                     'acme_dns_provider = """\ncloudflare\n"""', 'acme_dns_provider = 5'):
            with self.subTest(value=text), self.assertRaisesRegex(self.render.RenderError, "acme_dns_provider must be one of"):
                self.render_with(text)


IMAGE = os.environ.get("METRILARK_CADDY_IMAGE")


@unittest.skipUnless(IMAGE, "set METRILARK_CADDY_IMAGE to an image of deploy/images/build.sh caddy")
class CaddyValidateTests(unittest.TestCase):
    def test_rendered_caddyfiles_validate(self) -> None:
        render = load("infra_render_for_caddy", "infra/render.py")
        for environment in ("staging", "production"):
            rendered = render.render(render.load_values(environment))
            for node in ("main", "secondary"):
                with self.subTest(environment=environment, node=node), tempfile.TemporaryDirectory() as scratch:
                    output = self.validate(rendered, node, Path(scratch))
                    self.assertIn("Valid configuration", output)
                    self.assertNotIn("failed to read file", output)

    @staticmethod
    def validate(rendered: dict[str, str], node: str, scratch: Path) -> str:
        service = copy.deepcopy(json.loads(rendered[f"{node}/compose.json"])["services"]["caddy"])
        for name in ("Caddyfile", "Caddyfile.common"):
            (scratch / name).write_text(rendered[f"{node}/caddy/{name}"])
        (scratch / "token").write_text("placeholder-not-a-token")
        command = ["docker", "run", "--rm", "--platform", "linux/amd64", "--read-only",
                   "--tmpfs", "/config", "--tmpfs", "/data", "--tmpfs", "/tmp"]
        for key, value in service["environment"].items():
            command += ["-e", f"{key}={value}"]
        for name, target in (("Caddyfile", "/etc/caddy/Caddyfile"), ("Caddyfile.common", RULES.COMMON_MOUNT),
                             ("token", "/run/secrets/dns-acme-token")):
            command += ["-v", f"{scratch / name}:{target}:ro"]
        command += [str(IMAGE), "caddy", "validate", "--adapter", "caddyfile", "--config", "/etc/caddy/Caddyfile"]
        result = subprocess.run(command, capture_output=True, text=True, timeout=VALIDATE_TIMEOUT_S, check=False)
        return result.stdout + result.stderr


if __name__ == "__main__":
    unittest.main()
