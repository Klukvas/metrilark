"""Offline tests of the local staging stand's process settings (4-14 S1, S4).

No Docker and no process: the env builders, services.env, compose.env and
the static shape of deploy/local-staging.yml and its two journal files.
"""
from __future__ import annotations

import re
import runpy
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SERVICES = runpy.run_path(str(ROOT / "scripts/dev/stand_services.py"))
SECRETS = runpy.run_path(str(ROOT / "scripts/dev/stand_secrets.py"))
COMPOSE = (ROOT / "deploy/local-staging.yml").read_text()
LIGHT = (ROOT / "deploy/local-staging.journal-light.yml").read_text()
FULL = (ROOT / "deploy/local-staging.journal-full.yml").read_text()
DEV = (ROOT / "docker-compose.dev.yml").read_text()
STAND_LABEL = "metrilark.stand: ${STAND_ID:?compose.env names the stand}"
ORIGIN = "https://ingest.metrilark.localhost:44300"


class FakeProcesses:
    def __init__(self) -> None:
        self.next = 41000

    def free_port(self) -> int:
        self.next += 1
        return self.next


class SettingsTests(unittest.TestCase):
    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="stand-services-test-")
        self.addCleanup(holder.cleanup)
        self.state = Path(holder.name)
        SECRETS["generate"](self.state / "secrets", SECRETS["load_manifest"]())
        services = SERVICES["allocate"](self.state, ROOT, "0123456789ab", FakeProcesses())
        ports = {f"STAND_{key}": str(50000 + index) for index, key in enumerate(SERVICES["CONTAINER_PORTS"])}
        self.services = {**services, **ports, "STAND_JOURNAL_EPOCH": "1"}
        self.secret_values = {path.name: path.read_bytes() for path in (self.state / "secrets").iterdir()}

    def settings(self) -> dict[str, dict[str, str]]:
        return {role: build(self.services) for role, build in SERVICES["SETTINGS"].items()}

    def test_no_service_receives_any_secret_value_and_never_the_admin_password(self) -> None:
        for role, settings in self.settings().items():
            env = SERVICES["process_env"](settings, {"METRILARK__CLICKHOUSE__PASSWORD": "inherited", "HOME": "/h"})
            text = "\n".join(f"{key}={value}" for key, value in env.items())
            for name, value in self.secret_values.items():
                if len(value) >= 16 and all(32 < byte < 127 for byte in value):
                    self.assertNotIn(value.decode(), text, f"{role} received {name}")
            self.assertNotIn("inherited", text, role)
            self.assertEqual(env["HOME"], "/h")

    def test_next_gets_only_the_stand_ingest_origin_and_no_secret(self) -> None:
        # Next renames its process title, which hides its environment from
        # `ps eww` in staging-smoke; this is the check for that process. Its one
        # Metrilark setting is public: the https ingest the snippets name (4-03 S8).
        inherited = {"METRILARK__CLICKHOUSE__PASSWORD_FILE": "x", "METRILARK_MOCK_API": "1",
                     "METRILARK_ENV": "mock", "METRILARK_INGEST_ORIGIN": "https://elsewhere.example:1",
                     "METRILARK_BILLING_PROVIDER_ORIGINS": "https://pay.elsewhere.example:1", "PATH": "/bin"}
        origin = SERVICES["ingest_origin"](self.services)
        self.assertEqual(origin, f"https://ingest.metrilark.localhost:{self.services['STAND_HTTPS_PORT']}")
        page = SERVICES["fake_page_origin"](self.services)
        env = SERVICES["web_env"](inherited, 43000, origin, page)
        self.assertEqual(env, {"PATH": "/bin", "PORT": "43000", "HOSTNAME": "127.0.0.1", "NODE_ENV": "production",
                               "METRILARK_INGEST_ORIGIN": origin, "METRILARK_BILLING_PROVIDER_ORIGINS": page})

    def test_next_refuses_an_ingest_origin_that_is_not_https(self) -> None:
        page = SERVICES["fake_page_origin"](self.services)
        for origin in ("http://ingest.metrilark.localhost:8443", "https://ingest.metrilark.localhost",
                       "https://ingest.metrilark.localhost:8443/", "https://ingest.metrilark.localhost:8443\nX=1"):
            with self.subTest(origin=origin), self.assertRaises(RuntimeError):
                SERVICES["web_env"]({}, 43000, origin, page)
            with self.subTest(provider=origin), self.assertRaises(RuntimeError):
                SERVICES["web_env"]({}, 43000, SERVICES["ingest_origin"](self.services), origin)

    def test_fake_page_is_the_https_site_of_the_stand_caddy_and_the_api_points_at_it(self) -> None:
        # 4-04 S15 B1/B2: the API calls the process on loopback, Checkout.url and
        # Next's one provider origin are the page on the stand's Caddy.
        page = SERVICES["fake_page_origin"](self.services)
        self.assertEqual(page, f"https://fake-provider.metrilark.localhost:{self.services['STAND_HTTPS_PORT']}")
        api = self.settings()["API"]
        self.assertEqual(api["BILLING__FAKE__PAGE_URL"], page)
        self.assertTrue(api["BILLING__FAKE__URL"].startswith("http://127.0.0.1:"))
        blocks = re.split(r"^  (?=[a-z][a-z-]+:\n)", COMPOSE.split("\nservices:\n", 1)[1], flags=re.M)
        caddy = next(block for block in blocks if block.startswith("caddy:"))
        self.assertIn("./local-staging/stand.Caddyfile:/etc/caddy/stand.Caddyfile:ro", caddy)
        self.assertIn('"--config", "/etc/caddy/stand.Caddyfile"', caddy)
        self.assertIn("METRILARK_FAKE_PROVIDER_UPSTREAM: host.docker.internal:${STAND_FAKE_PROVIDER_PORT:?compose.env}",
                      caddy)
        site = (ROOT / "deploy/local-staging/stand.Caddyfile").read_text()
        self.assertIn("import /etc/caddy/Caddyfile", site)
        # Only the payer's page and its two buttons; never the process API or /control.
        self.assertIn(r"path_regexp ^/checkout/[A-Za-z0-9_-]{1,128}(/pay|/decline)?$", site)
        rules = "\n".join(line for line in site.splitlines() if not line.lstrip().startswith("#"))
        self.assertNotRegex(rules, r"/control|/subscriptions|/checkouts")

    def test_caddy_serves_the_tracker_build_read_only(self) -> None:
        # config/caddy/Caddyfile answers /js/v<version>/script.js from /srv/tracker (4-03 S8, Q2).
        blocks = re.split(r"^  (?=[a-z][a-z-]+:\n)", COMPOSE.split("\nservices:\n", 1)[1], flags=re.M)
        caddy = next(block for block in blocks if block.startswith("caddy:"))
        mounts = re.findall(r"^      - (\S+)$", caddy.split("volumes:", 1)[1].split("healthcheck:", 1)[0], re.M)
        self.assertIn("../sdk/browser/dist/js:/srv/tracker/js:ro", mounts)

    def test_every_secret_is_a_file_inside_the_stand_and_no_operator_secret(self) -> None:
        secrets_dir = (self.state / "secrets").resolve()
        for role, settings in self.settings().items():
            for key, value in settings.items():
                with self.subTest(role=role, key=key):
                    self.assertNotRegex(key, r"(PASSWORD|__VALUE)$", "inline secret")
                    if key.endswith("FILE"):
                        path = Path(value).resolve()
                        self.assertEqual(path.parent, secrets_dir)
                        self.assertTrue(path.is_file())
                        self.assertNotIn(path.name, SERVICES["OPERATOR_SECRETS"])

    def test_api_sends_smtp_auth_in_plain_text_to_the_loopback_mailpit_only(self) -> None:
        # D-3: the one exception the sender allows; staging-local requires the AUTH.
        api = self.settings()["API"]
        self.assertEqual(api["AUTH__SMTP__HOST"], "127.0.0.1")
        self.assertEqual(api["AUTH__SMTP__STARTTLS"], "false")
        secrets_dir = (self.state / "secrets").resolve()
        self.assertEqual(Path(api["AUTH__SMTP__USERNAME__FILE"]).resolve(), secrets_dir / "smtp-username")
        self.assertEqual(Path(api["AUTH__SMTP__PASSWORD__FILE"]).resolve(), secrets_dir / "smtp-password")
        others = [key for role, settings in self.settings().items() if role != "API"
                  for key in settings if key.startswith("AUTH__")]
        self.assertEqual(others, [], "only the API sends mail")

    def test_clickhouse_logins_are_query_ro_for_api_and_worker_for_the_worker(self) -> None:
        settings = self.settings()
        self.assertEqual(settings["API"]["CLICKHOUSE__USER"], "query_ro")
        self.assertEqual(settings["API"]["CLICKHOUSE_QUERY__USER"], "query_ro")
        self.assertEqual(settings["WORKER"]["CLICKHOUSE__USER"], "worker")
        self.assertEqual(settings["WORKER"]["CLICKHOUSE_BUILDER__USER"], "builder")
        # 4-06 S16: deletion mutations under `maint`, from the file users.xml reads.
        self.assertEqual(settings["WORKER"]["CLICKHOUSE_MAINT__USER"], "maint")
        self.assertTrue(settings["WORKER"]["CLICKHOUSE_MAINT__PASSWORD_FILE"].endswith("/clickhouse-maint"))
        for role, values in settings.items():
            for key, value in values.items():
                if key.startswith("CLICKHOUSE") and key.endswith("__USER"):
                    self.assertNotEqual(value, "metrilark", f"{role} {key}")

    def test_every_database_section_names_its_product_login_and_database(self) -> None:
        # The roles each binary requires at start (crates/*/src/main.rs) and
        # the cluster it reaches; a swapped user/database field fails here.
        expected = {
            "FAKE_PROVIDER": {},  # no database at all
            "API": {"CONTROL_DB": ("cp_api", "metrilark", "STAND_CONTROL_PG_PORT")},
            "INGEST": {"CONTROL_DB": ("cp_ingest", "metrilark", "STAND_CONTROL_PG_PORT"),
                       "JOURNAL_DB": ("ingest_writer", "metrilark_journal", "STAND_JOURNAL_PORT"),
                       "JOURNAL_SAMPLER_DB": ("budget_sampler", "metrilark_journal", "STAND_JOURNAL_PORT")},
            "WORKER": {"CONTROL_DB": ("cp_janitor", "metrilark", "STAND_CONTROL_PG_PORT"),
                       "COLLECTOR_DB": ("cp_collector", "metrilark", "STAND_CONTROL_PG_PORT"),
                       "LEDGER_DB": ("ledger_writer", "metrilark", "STAND_CONTROL_PG_PORT"),
                       "DELETION_RUNNER_DB": ("cp_deletion_runner", "metrilark", "STAND_CONTROL_PG_PORT"),
                       "JOURNAL_MAINT_DB": ("journal_maint", "metrilark_journal", "STAND_JOURNAL_PORT"),
                       "JOURNAL_MAINT_STANDBY_DB": ("journal_maint", "metrilark_journal", "STAND_JOURNAL_STANDBY_PORT"),
                       "JOURNAL_WORKER_DB": ("worker_reader", "metrilark_journal", "STAND_JOURNAL_PORT"),
                       "JOURNAL_LEDGER_DB": ("ledger_journal", "metrilark_journal", "STAND_JOURNAL_PORT")},
            "SALT_ROTATOR": {"CONTROL_DB": ("salt_rotator", "metrilark", "STAND_CONTROL_PG_PORT")},
        }
        for role, values in self.settings().items():
            sections = {key.split("__", 1)[0] for key in values if key.endswith("_DB__USER")}
            self.assertEqual(sections, set(expected[role]), role)
            for section, (user, database, port) in expected[role].items():
                with self.subTest(role=role, section=section):
                    self.assertEqual(values[f"{section}__USER"], user)
                    self.assertEqual(values[f"{section}__DATABASE"], database)
                    self.assertEqual(values[f"{section}__PORT"], self.services[port])

    def test_operator_secrets_are_refused_by_construction(self) -> None:
        for name in SERVICES["OPERATOR_SECRETS"]:
            with self.subTest(name=name), self.assertRaisesRegex(RuntimeError, "operator secret"):
                SERVICES["secret_path"](self.services, name)

    def test_listeners_are_loopback_and_roles_match_the_binaries(self) -> None:
        settings = self.settings()
        for role, values in settings.items():
            for key, value in values.items():
                if key.endswith("LISTEN_ADDR"):
                    self.assertTrue(value.startswith("127.0.0.1:"), f"{role} {key}")
            if role != "FAKE_PROVIDER":
                self.assertEqual(values["ENV"], "staging-local", role)
        self.assertEqual(settings["INGEST"]["CONTROL_DB__MAX_CONNECTIONS"], "4")
        self.assertEqual(settings["INGEST"]["INGEST__TRUSTED_PROXIES"], '["127.0.0.1"]')
        self.assertEqual(settings["WORKER"]["JOURNAL_MAINT__ROUNDS"], "forward_only")
        self.assertEqual(settings["SALT_ROTATOR"]["CONTROL_DB__USER"], "salt_rotator")
        self.assertEqual(settings["WORKER"]["JOURNAL_MAINT_STANDBY_DB__PORT"], self.services["STAND_JOURNAL_STANDBY_PORT"])
        self.assertEqual(settings["WORKER"]["SALT_ROTATOR__OPS_LISTEN_ADDR"],
                         settings["SALT_ROTATOR"]["SALT_ROTATOR__OPS_LISTEN_ADDR"])

    def test_the_fake_provider_gets_only_its_own_settings(self) -> None:
        # 4-04 S5: the services refuse unknown METRILARK__ keys, so the
        # FAKE_PROVIDER__ names reach the fake alone; the fake needs nothing else.
        settings = self.settings()
        self.assertEqual(set(settings["FAKE_PROVIDER"]),
                         {"FAKE_PROVIDER__LISTEN", "FAKE_PROVIDER__WEBHOOK_URL", "BILLING__FAKE__SIGNING_KEY__FILE"})
        for role, values in settings.items():
            if role != "FAKE_PROVIDER":
                self.assertEqual([key for key in values if key.startswith("FAKE_PROVIDER__")], [], role)
        fake = settings["FAKE_PROVIDER"]
        self.assertEqual(fake["FAKE_PROVIDER__LISTEN"], f"127.0.0.1:{self.services['STAND_FAKE_PROVIDER_PORT']}")
        self.assertEqual(fake["FAKE_PROVIDER__WEBHOOK_URL"],
                         f"http://127.0.0.1:{self.services['STAND_API_PORT']}/api/v1/billing/webhooks/fake")

    def test_every_service_has_the_fake_signing_key_and_only_the_api_lists_fake(self) -> None:
        # A fake-providers build does not start without its key (4-04 S3).
        key = (self.state / "secrets/fake-provider-signing-key").resolve()
        settings = self.settings()
        for role, values in settings.items():
            self.assertEqual(Path(values["BILLING__FAKE__SIGNING_KEY__FILE"]).resolve(), key, role)
        self.assertEqual(settings["API"]["BILLING__PROVIDERS"], '["fake"]')
        self.assertEqual(settings["API"]["BILLING__FAKE__URL"],
                         f"http://127.0.0.1:{self.services['STAND_FAKE_PROVIDER_PORT']}")
        listing = [role for role, values in settings.items() if "BILLING__PROVIDERS" in values]
        self.assertEqual(listing, ["API"])

    def test_binaries_are_the_staging_build_artifact_and_the_fake_starts_first(self) -> None:
        build = runpy.run_path(str(ROOT / "scripts/ci/staging_build.py"))
        self.assertEqual(Path(self.services["STAND_BIN_DIR"]), ROOT / build["TARGET_DIR"] / "release")
        self.assertEqual(list(SERVICES["SETTINGS"])[0], "FAKE_PROVIDER")
        self.assertEqual(SERVICES["readiness"]("FAKE_PROVIDER")[0], "FAKE_PROVIDER")

    def test_no_operator_access_is_inherited_by_any_process(self) -> None:
        # 4-14 S7: a shell that sourced operator.env may run `staging-up.sh start`.
        inherited = {"METRILARK_OPERATOR_CLICKHOUSE_PASSWORD": "a" * 64, "METRILARK_OPERATOR_STAND_ID": "x",
                     "PATH": "/bin"}
        for role, settings in self.settings().items():
            env = SERVICES["process_env"](settings, inherited)
            self.assertEqual([key for key in env if key.startswith("METRILARK_OPERATOR_")], [], role)
            self.assertEqual(env["PATH"], "/bin", role)
        page = SERVICES["fake_page_origin"](self.services)
        self.assertEqual(SERVICES["web_env"](inherited, 43000, ORIGIN, page)["PATH"], "/bin")
        self.assertNotIn("METRILARK_OPERATOR_STAND_ID", SERVICES["web_env"](inherited, 43000, ORIGIN, page))

    def test_second_ingest_replica_differs_only_in_listeners_and_sampler_id(self) -> None:
        self.assertEqual(SERVICES["roles"](self.services), list(SERVICES["SETTINGS"]))
        services = SERVICES["allocate"](self.state, ROOT, "0123456789ab", FakeProcesses(), ingest_replicas=2)
        services = {**self.services, **services}
        self.assertEqual(SERVICES["roles"](services),
                         ["FAKE_PROVIDER", "API", "INGEST", "INGEST_B", "WORKER", "SALT_ROTATOR"])
        first, second = (SERVICES["settings_for"](role, services) for role in ("INGEST", "INGEST_B"))
        differing = {key for key in first if first[key] != second[key]}
        self.assertEqual(differing, {"INGEST__LISTEN_ADDR", "INGEST__OPS_LISTEN_ADDR", "JOURNAL_SAMPLER__INSTANCE_ID"})
        self.assertEqual(second["INGEST__LISTEN_ADDR"], f"127.0.0.1:{services['STAND_INGEST_B_PORT']}")
        self.assertTrue(second["JOURNAL_SAMPLER__INSTANCE_ID"].endswith("-ingest-2"))
        self.assertEqual(SERVICES["readiness"]("INGEST_B")[0], "INGEST_B_OPS")
        ports = [services[f"STAND_{name}_PORT"] for name in SERVICES["host_port_names"](services)]
        self.assertEqual(len(ports), len(set(ports)))
        with self.assertRaises(RuntimeError):
            SERVICES["allocate"](self.state, ROOT, "0123456789ab", FakeProcesses(), ingest_replicas=3)

    def test_every_role_records_state_keys_that_stack_processes_accepts(self) -> None:
        # stack.env is parsed strictly; a role with a digit would make its own
        # stand impossible to clean up (found live, 4-14 S7).
        processes = runpy.run_path(str(ROOT / "scripts/dev/stack_processes.py"))
        services = {**self.services, **SERVICES["allocate"](self.state, ROOT, "0123456789ab", FakeProcesses(),
                                                            ingest_replicas=2)}
        with tempfile.TemporaryDirectory(prefix="stand-state-") as holder:
            state = Path(holder) / "stack.env"
            processes["configure"](state, Path(holder) / "logs")
            values = {"METRILARK_LIVE_STACK": "0" * 24}
            for role in [*SERVICES["roles"](services), "WEB"]:
                values.update({f"METRILARK_LIVE_{role}_{suffix}": "1" for suffix in ("PID", "MARKER", "STARTED")})
                if role != "WEB":
                    probe = SERVICES["readiness"](role)[0]
                    values[f"METRILARK_LIVE_{probe}_PORT"] = "1"
            processes["write_state"](values)
            self.assertEqual(processes["read_state"](), values)

    def test_api_origin_is_the_stand_caddy(self) -> None:
        origin = self.settings()["API"]["AUTH__ORIGIN"]
        self.assertEqual(origin, f"https://app.metrilark.localhost:{self.services['STAND_HTTPS_PORT']}")


class ServicesFileTests(unittest.TestCase):
    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="stand-services-file-")
        self.addCleanup(holder.cleanup)
        self.path = Path(holder.name) / "services.env"

    def test_round_trip_quotes_shell_metacharacters_without_execution(self) -> None:
        values = {"STAND_REPO": "/tmp/a b/$(touch pwned)", "STAND_ID": "0123456789ab"}
        SERVICES["write_services"](self.path, values)
        self.assertEqual(SERVICES["read_services"](self.path), values)
        self.assertEqual(self.path.stat().st_mode & 0o077, 0)

    def test_invalid_entries_are_refused(self) -> None:
        for body in ("OTHER=1\n", "STAND_A=1\nSTAND_A=2\n", "STAND_A=a b\n", "STAND_A\n"):
            with self.subTest(body=body):
                self.path.write_text(body)
                with self.assertRaises(RuntimeError):
                    SERVICES["read_services"](self.path)
        with self.assertRaises(RuntimeError):
            SERVICES["write_services"](self.path, {"lower": "x"})


class ComposeTests(unittest.TestCase):
    def compose_env(self, journal: str = "light") -> tuple[dict[str, str], str]:
        with tempfile.TemporaryDirectory(prefix="stand-compose-") as holder:
            state = Path(holder)
            SECRETS["generate"](state / "secrets", SECRETS["load_manifest"]())
            services = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses(), journal=journal)
            return services, SERVICES["compose_env"](services, state / "secrets")

    def test_compose_env_supplies_every_variable_of_the_compose_file(self) -> None:
        services, text = self.compose_env()
        provided = {line.split("=", 1)[0] for line in text.splitlines()}
        required = set(re.findall(r"\$\{(STAND_[A-Z0-9_]+):\?", COMPOSE + LIGHT))
        self.assertTrue(required)
        self.assertLessEqual(required, provided, sorted(required - provided))
        self.assertIn("STAND_JOURNAL_OPERATOR_IPV4=", text.splitlines())
        self.assertTrue(all(re.fullmatch(r"STAND_[A-Z0-9_]+=[0-9a-f]+", line) for line in text.splitlines()
                            if line != "STAND_JOURNAL_OPERATOR_IPV4="))
        self.assertEqual(services["STAND_JOURNAL"], "light")
        self.assertIn("STAND_JOURNAL_GUARDS=0", text.splitlines())

    def test_operator_source_is_one_explicit_ip_and_dev_denies_before_trust(self) -> None:
        with tempfile.TemporaryDirectory(prefix="stand-compose-") as holder:
            state = Path(holder)
            directory = state / "secrets"
            SECRETS["generate"](directory, SECRETS["load_manifest"]())
            for mode in ("full", "light"):
                services = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses(), journal=mode,
                                                operator_ipv4="192.0.2.7")
                text = SERVICES["compose_env"](services, directory)
                self.assertIn("STAND_JOURNAL_OPERATOR_IPV4=192.0.2.7", text.splitlines())
                self.assertNotIn((directory / "journal-operator").read_text(), text)
                for bad in ("0.0.0.0", "224.1.1.1", "127.0.0.1/8", "127.0.0.1\nBAD=1", "::1"):
                    with self.assertRaises(RuntimeError):
                        SERVICES["compose_env"]({**services, "STAND_JOURNAL_OPERATOR_IPV4": bad}, directory)
        primary, standby = DEV.split("  journal-pg-standby:", 1)
        for rule in ("local all journal_operator reject", "host all journal_operator all reject"):
            self.assertLess(primary.index(rule), primary.index("local all all trust"))
            self.assertLess(standby.index(rule), standby.index("include $$PGDATA/pg_hba.conf"))

    def test_the_operator_network_override_is_added_only_when_both_are_declared(self) -> None:
        with tempfile.TemporaryDirectory(prefix="stand-compose-") as holder:
            state = Path(holder)
            directory = state / "secrets"
            SECRETS["generate"](directory, SECRETS["load_manifest"]())
            override = ROOT / SERVICES["OPERATOR_NET_FILE"]
            for mode in ("full", "light"):
                plain = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses(), journal=mode)
                address_only = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses(), journal=mode,
                                                    operator_ipv4="192.0.2.7")
                both = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses(), journal=mode,
                                            operator_ipv4="10.247.81.1", subnet="10.247.81.0/24")
                for undeclared in (plain, address_only):
                    self.assertNotIn(override, SERVICES["compose_files"](undeclared))
                    self.assertNotIn("STAND_SUBNET", undeclared)
                    self.assertNotIn("STAND_SUBNET", SERVICES["compose_env"](undeclared, directory))
                self.assertEqual(SERVICES["compose_files"](both)[-1], override)
                self.assertIn(str(override), SERVICES["compose_command"](both))
                self.assertIn("STAND_SUBNET=10.247.81.0/24", SERVICES["compose_env"](both, directory).splitlines())
        # The override sets the default network's subnet from compose.env, and nothing else.
        body = [line for line in override.read_text().splitlines() if line and not line.startswith("#")]
        self.assertEqual(body, ["networks:", "  default:", "    ipam:", "      config:",
                                "        - subnet: ${STAND_SUBNET:?compose.env declares the stand subnet}"])

    def test_a_declared_subnet_and_operator_address_are_checked_before_up(self) -> None:
        allocate = SERVICES["allocate"]
        bad = {
            ("10.247.81.0/24", ""): "without STAND_JOURNAL_OPERATOR_IPV4",
            ("10.247.81.0/24", "10.247.82.1"): "is not a host of STAND_SUBNET",
            ("10.247.81.0/24", "10.247.81.0"): "is not a host of STAND_SUBNET",
            ("10.247.81.0/24", "10.247.81.255"): "is not a host of STAND_SUBNET",
            ("10.247.81.0/24", "10.247.81.1/32"): "one journal operator IPv4 host",
            ("10.247.81.1/24", "10.247.81.1"): "one IPv4 network",
            ("10.247.81.0", "10.247.81.1"): "between /16 and /28",
            ("8.8.8.0/24", "8.8.8.1"): "private IPv4 network",
            ("10.0.0.0/8", "10.0.0.1"): "between /16 and /28",
            ("not-a-subnet", "10.0.0.1"): "one IPv4 network",
        }
        with tempfile.TemporaryDirectory(prefix="stand-compose-") as holder:
            for (subnet, address), reason in bad.items():
                with self.subTest(subnet=subnet, address=address), self.assertRaises(RuntimeError) as failure:
                    allocate(Path(holder), ROOT, "0123456789ab", FakeProcesses(), journal="full",
                             operator_ipv4=address, subnet=subnet)
                self.assertIn(reason, str(failure.exception))

    def test_the_restore_drill_declares_an_operator_address_inside_its_subnet(self) -> None:
        steps = (ROOT / "scripts/ci/steps.sh").read_text()
        subnet = re.search(r"^RESTORE_DRILL_STAND_SUBNET=(\S+)$", steps, re.M)[1]
        address = re.search(r"^RESTORE_DRILL_OPERATOR_IPV4=(\S+)$", steps, re.M)[1]
        SERVICES["check_operator_network"](subnet, address)
        # The first host: where connections to a published port arrive from.
        self.assertEqual(address, str(next(SERVICES["ipaddress"].IPv4Network(subnet).hosts())))
        # Outside Docker's default address pools, so Docker never assigns it to another network.
        for pool in ("172.16.0.0/12", "192.168.0.0/16"):
            self.assertFalse(SERVICES["ipaddress"].IPv4Network(subnet).overlaps(
                SERVICES["ipaddress"].IPv4Network(pool)), pool)
        # Only the two full drill stands declare them; the light one and every other stand do not.
        self.assertEqual(steps.count('export STAND_SUBNET="$RESTORE_DRILL_STAND_SUBNET"'), 1)
        self.assertEqual(re.findall(r"run_on_drill_full_stand (\S+)", steps.split("step_restore_drill()", 1)[1]
                                    .split("\n}\n", 1)[0]), ["restore-drill-full", "restore-drill-full-d"])

    def test_full_journal_env_supplies_every_required_dev_value_and_the_linux_binaries(self) -> None:
        services, text = self.compose_env("full")
        values = dict(line.split("=", 1) for line in text.splitlines())
        # Extending interpolates the whole dev file: each `${X:?` there needs a value.
        required = set(re.findall(r"\$\{([A-Z0-9_]+):\?", DEV + FULL)) - {"STAND_ID"}
        self.assertLessEqual(required, set(values), sorted(required - set(values)))
        self.assertEqual(values["METRILARK_DEV_JOURNAL_ADMIN_USER"], "postgres")
        self.assertRegex(values["METRILARK_DEV_JOURNAL_ADMIN_PASSWORD"], r"^[0-9a-f]{32,128}$")
        self.assertEqual(values["METRILARK__JOURNAL_DB__DATABASE"], "metrilark_journal")
        # Prometheus's guard targets (4-08 S5b).
        self.assertEqual(values["STAND_JOURNAL_GUARDS"], "1")
        linux = ROOT / "target/staging-local/linux"
        self.assertEqual(values["METRILARK_DEV_JOURNAL_BIN"], str(linux / "metrilark"))
        self.assertEqual(values["METRILARK_DEV_JOURNAL_INIT_BIN"], str(linux / "metrilark-journal-init"))
        # The dev file's fixed host ports become ports of this stand, not 5433/5434.
        published = {values["METRILARK__JOURNAL_DB__PORT"], values["METRILARK_DEV_JOURNAL_STANDBY_PORT"]}
        self.assertEqual(published, {services["STAND_JOURNAL_PUBLISH_PORT"], services["STAND_JOURNAL_STANDBY_PUBLISH_PORT"]})
        self.assertTrue(published.isdisjoint({"5433", "5434"}))
        # Placeholders only for what no stand service extends.
        unused = {key for key, value in values.items() if value == SERVICES["DEV_UNUSED_VALUE"]}
        self.assertEqual(unused, set(SERVICES["DEV_UNUSED"]))
        self.assertFalse(any("JOURNAL" in key for key in unused))
        self.assertNotIn("STAND_JOURNAL_PUBLISH_PORT", self.compose_env()[0])

    def test_compose_command_names_the_journal_file_and_its_profile_only_when_full(self) -> None:
        light, _ = self.compose_env()
        full, _ = self.compose_env("full")
        command = SERVICES["compose_command"]
        self.assertIn(str(ROOT / "deploy/local-staging.journal-light.yml"), command(light))
        self.assertNotIn("--profile", command(light))
        self.assertIn(str(ROOT / "deploy/local-staging.journal-full.yml"), command(full))
        self.assertEqual(command(full)[-2:], ["--profile", "journal"])
        # A plain `up` leaves the full journal to its ordered start.
        self.assertNotIn("journal", command(full, journal_profile=False)[-1])
        observed = {**full, "STAND_OBSERVABILITY": "1"}
        self.assertEqual(command(observed)[-4:], ["--profile", "observability", "--profile", "journal"])
        # A stand made before S6 has no STAND_JOURNAL and the light journal.
        legacy = {key: value for key, value in light.items() if key != "STAND_JOURNAL"}
        self.assertEqual(command(legacy), command(light))
        with self.assertRaises(RuntimeError):
            SERVICES["allocate"](Path("/nonexistent"), ROOT, "0123456789ab", FakeProcesses(), journal="heavy")

    def test_journal_resources_are_a_compose_file_of_the_stand_only(self) -> None:
        default, _ = self.compose_env()
        self.assertNotIn("STAND_JOURNAL_RESOURCES", default)
        self.assertFalse(any(part.endswith(SERVICES["JOURNAL_RESOURCES_FILE"])
                             for part in SERVICES["compose_command"](default)))
        state = Path("/nonexistent-state")
        raised = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses(),
                                      resources="standby-mem=1g,cpus=2,mem=2g")
        self.assertEqual(raised["STAND_JOURNAL_RESOURCES"], "cpus=2,mem=2g,standby-mem=1g")
        command = SERVICES["compose_command"](raised)
        self.assertEqual(command[command.index("--env-file") - 1], str(state / "journal-resources.yml"))
        self.assertEqual(SERVICES["journal_resources_compose"](raised).splitlines()[1:], [
            "services:", "  journal-pg:", "    cpus: 2", "    mem_limit: 2g",
            "  journal-pg-standby:", "    mem_limit: 1g"])

    def test_journal_resources_refuse_unknown_keys_and_values_and_count_the_budget(self) -> None:
        for spec in ("cpus=2,cpus=3", "memory=2g", "mem=2", "mem=2t", "cpus=0", "cpus=two", "cpus=2;rm", ""):
            with self.subTest(spec=spec), self.assertRaises(RuntimeError):
                SERVICES["journal_resources"](spec)
        budget = SERVICES["resources_budget_mib"]
        self.assertEqual(budget("cpus=2,mem=2g,standby-mem=1g", "light"), 1024 + 512)
        self.assertEqual(budget("mem=512m", "light"), 0)
        self.assertEqual(budget("mem=4g", "full"), 1024)

    def test_every_port_is_loopback_and_every_service_carries_the_stand_label(self) -> None:
        ports = re.findall(r'^\s+- "([^"]+)"$', COMPOSE + LIGHT, re.M)
        published = [port for port in ports if re.search(r":[0-9]+$", port) or port.endswith(":443")]
        self.assertTrue(published)
        for port in published:
            self.assertTrue(port.startswith("127.0.0.1:"), port)
        services = re.findall(r"^  ([a-z][a-z-]+):\n", COMPOSE.split("\nservices:\n", 1)[1], re.M)
        self.assertEqual(len(services), COMPOSE.count("<<: *stand"), services)
        for name, text in (("light", LIGHT), ("full", FULL)):
            journal = re.findall(r"^  ([a-z][a-z-]+):\n", text.split("\nservices:\n", 1)[1], re.M)
            self.assertEqual(len(journal), text.split("\nservices:\n", 1)[1].count(STAND_LABEL), name)
            self.assertLessEqual({"journal-pg", "journal-pg-standby"}, set(journal), name)
            self.assertFalse(set(journal) & set(services), name)
        self.assertEqual(set(SERVICES["CONTAINER_PORTS"][key][0] for key in SERVICES["CONTAINER_PORTS"])
                         - set(services) - {"journal-pg", "journal-pg-standby"}, set())

    def test_full_journal_is_the_dev_compose_definition_with_guards(self) -> None:
        services = dict(re.findall(r"^  ([a-z][a-z-]+):\n    extends: \{file: \.\./docker-compose\.dev\.yml, "
                                   r"service: ([a-z-]+)\}$", FULL, re.M))
        expected = ("journal-pg", "journal-pg-standby", "journal-migrate", "journal-init", "journal-guard",
                    "journal-guard-standby")
        self.assertEqual(services, {name: name for name in expected})
        # Every volume the dev services mount and the stand does not declare in
        # the base file carries the stand label here, so `down` finds it.
        for volume in ("journal-pg-socket", "journal-slot-a"):
            self.assertRegex(FULL, rf"\n  {volume}:\n    labels:\n      {re.escape(STAND_LABEL)}\n")
        self.assertEqual(FULL.count("mem_limit: 64m"), 2)

    def test_caddy_balances_both_ingest_replicas_only_when_the_second_exists(self) -> None:
        upstreams = re.search(r'METRILARK_INGEST_UPSTREAMS: "(.+)"', COMPOSE)[1]
        self.assertEqual(upstreams, "host.docker.internal:${STAND_INGEST_PORT:?compose.env}"
                                    "${STAND_INGEST_B_PORT:+ host.docker.internal:}${STAND_INGEST_B_PORT:-}")
        with tempfile.TemporaryDirectory(prefix="stand-compose-") as holder:
            state = Path(holder)
            SECRETS["generate"](state / "secrets", SECRETS["load_manifest"]())
            one = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses())
            two = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses(), ingest_replicas=2)
            self.assertNotIn("STAND_INGEST_B_PORT=", SERVICES["compose_env"](one, state / "secrets"))
            self.assertIn(f"STAND_INGEST_B_PORT={two['STAND_INGEST_B_PORT']}\n",
                          SERVICES["compose_env"](two, state / "secrets"))

    def test_data_lives_in_named_volumes_and_observability_names_are_reserved(self) -> None:
        # stop/start keeps the data; down -v removes it (4-14 S7).
        for text, service, volume in ((COMPOSE, "control-pg", "control-pg-data:/var/lib/postgresql"),
                                      (LIGHT, "journal-pg", "journal-pg-data:/var/lib/postgresql"),
                                      (LIGHT, "journal-pg-standby", "journal-pg-standby-data:/var/lib/postgresql"),
                                      (DEV, "journal-pg", "journal-pg-data:/var/lib/postgresql"),
                                      (DEV, "journal-pg-standby", "journal-pg-standby-data:/var/lib/postgresql"),
                                      (COMPOSE, "clickhouse", "clickhouse-data:/var/lib/clickhouse"),
                                      (COMPOSE, "garage", "garage-data:/var/lib/garage/data"),
                                      (COMPOSE, "caddy", "caddy-data:/data")):
            block = re.search(rf"^  {service}:\n(.*?)(?=^  [a-z][a-z-]+:\n|\Z)",
                              text.split("\nservices:\n", 1)[1], re.M | re.S)[1]
            self.assertIn(f"- {volume}", block, service)
        top = COMPOSE.split("\nservices:\n", 1)[0]
        for name in ("prometheus-data", "loki-data", "grafana-data", "observability"):
            self.assertRegex(top, rf"\n  {name}:", name)
        self.assertEqual(top.count("*stand-volume"), 10)

    def test_clickhouse_is_the_only_container_with_the_admin_password(self) -> None:
        blocks = re.split(r"^  (?=[a-z][a-z-]+:\n)", COMPOSE.split("\nservices:\n", 1)[1], flags=re.M)
        holders = [block.split(":", 1)[0] for block in blocks if "STAND_CH_ADMIN_PASSWORD" in block]
        self.assertEqual(holders, ["clickhouse"])


if __name__ == "__main__":
    unittest.main()
