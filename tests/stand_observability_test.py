"""Local stand checks for 4-08. No network, containers or configured credentials."""
from pathlib import Path
import os
import re
import runpy
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import uuid

ROOT = Path(__file__).resolve().parents[1]
DEV = ROOT / "scripts/dev"
SERVICES = runpy.run_path(str(DEV / "stand_services.py"))
SECRETS = runpy.run_path(str(DEV / "stand_secrets.py"))


class StandObservability(unittest.TestCase):
    def test_api_alone_has_bounce_feed_and_no_service_has_operator_access(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp).resolve()
            entries = SECRETS["load_manifest"]()
            SECRETS["generate"](state / "secrets", entries)
            SECRETS["verify"](state / "secrets", entries)
            for mode in ("light", "full"):
                for ip in ("", "192.0.2.5"):
                    ports = SimpleNamespace(free_port=iter(range(45000, 45999)).__next__)
                    svc = SERVICES["allocate"](state, ROOT, "0123456789ab", ports, journal=mode,
                                               observability=True, operator_ipv4=ip)
                    svc.update({f"STAND_{key}": str(50000 + i) for i, key in enumerate(SERVICES["CONTAINER_PORTS"])})
                    svc["STAND_JOURNAL_EPOCH"] = "1"
                    for role, build in SERVICES["SETTINGS"].items():
                        config = build(svc)
                        env = SERVICES["process_env"](config, {"METRILARK_OPERATOR_JOURNAL_READER_PASSWORD": "canary"})
                        self.assertNotIn("canary", str(env))
                        self.assertNotIn("journal-operator", str(env))
                        if role == "API":
                            self.assertEqual(config["AUTH__BOUNCE_PROVIDER"], "fake")
                            self.assertEqual(config["AUTH__BOUNCE_FIXTURE"], str(state / "bounces.jsonl"))
                            self.assertEqual(config["AUTH__BOUNCE_READ_KEY__FILE"], str(state / "secrets/bounce-read-key"))
                        else:
                            self.assertNotIn("BOUNCE_", str(config))

    def test_probe_matches_blackbox_and_requires_202(self):
        shell = (DEV / "staging-up.sh").read_text()
        function = re.search(r"(?ms)^probe_accepted\(\) \{.*?^\}", shell)[0]
        body = re.search(r"--data-binary '([^']+)'", function)[1]
        self.assertIn(body, (ROOT / "ops/observability/blackbox.yml").read_text())
        script = function + """
stand_value() { case "$1" in STAND_INGEST_HOST) echo ingest.metrilark.localhost ;; STAND_HTTPS_PORT) echo 44303 ;; esac; }
curl() {
  [[ "$*" == *"ingest.metrilark.localhost:44303:127.0.0.1"* ]] || return 42
  [[ "$*" == *"https://ingest.metrilark.localhost:44303/v1/events?pid=testpid"* ]] || return 42
  echo "$mockstatus"
  return "$mockrc"
}
probe_accepted testpid
"""
        for status, rc, ok in [("202", 0, True), ("503", 0, False), ("200", 0, False), ("202", 28, False)]:
            result = subprocess.run(["bash", "-c", script], env={"mockstatus": status, "mockrc": str(rc)})
            self.assertEqual(result.returncode == 0, ok)

    def test_one_time_operator_cleanup_after_cli_timeout(self):
        statements = []

        def run(argv, **kwargs):
            if argv[0] == "docker":
                statements.append(kwargs["input"])
                return SimpleNamespace(stdout=str(uuid.uuid4()), returncode=0)
            env = kwargs["env"]
            self.assertNotIn("METRILARK_OPERATOR_CONTROL_PG_PASSWORD", env)
            self.assertNotIn("METRILARK__CONTROL_DB__PASSWORD", env)
            password = Path(env["METRILARK__OPERATOR_DB__PASSWORD_FILE"])
            self.assertEqual(password.stat().st_mode & 0o777, 0o600)
            self.assertNotIn(password.read_text(), str(argv) + str(env) + str(statements))
            raise subprocess.TimeoutExpired(argv, 60)

        inherited = {"METRILARK_OPERATOR_CONTROL_PG_PASSWORD": "canary", "METRILARK__CONTROL_DB__PASSWORD": "canary"}
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, inherited), patch("subprocess.run", run):
            with self.assertRaises(subprocess.TimeoutExpired):
                SECRETS["provision_probe"](Path(tmp), "a" * 64, Path("/test/cli"), 41001)
            self.assertIn("SCRAM-SHA-256", statements[0])
            self.assertIn("PASSWORD NULL", statements[-1])
            self.assertEqual(list(Path(tmp).iterdir()), [])


if __name__ == "__main__":
    unittest.main()
