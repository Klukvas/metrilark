"""Offline tests of the 4-07 S3 restore-role pg_hba check and its stand wiring (no Docker)."""
from __future__ import annotations

import re
import runpy
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
MODULE = runpy.run_path(str(ROOT / "scripts/ci/stand_restore_hba.py"))
COMPOSE = (ROOT / "deploy/local-staging.yml").read_text()
START = (ROOT / "deploy/local-staging/control-pg-start.sh").read_text()
# Loading the Docker audit only defines its helpers; it starts nothing.
AUDIT = runpy.run_path(str(ROOT / "tests/journal_operator_acl_audit.py"))


class VerdictTest(unittest.TestCase):
    def test_names_the_rule_that_answered(self) -> None:
        verdict = MODULE["verdict"]
        self.assertEqual(verdict(2, 'FATAL:  pg_hba.conf rejects connection for host "172.20.0.3", user "cp_failover"'),
                         MODULE["REFUSED"])
        self.assertEqual(verdict(2, 'FATAL:  password authentication failed for user "cp_failover"'),
                         MODULE["PASSWORD"])
        self.assertEqual(verdict(0, ""), "logged in")
        self.assertTrue(verdict(2, "could not translate host name").startswith("unexpected"))
        self.assertTrue(verdict(2, "").startswith("unexpected"))

    def test_every_probe_must_match(self) -> None:
        expected = MODULE["expected_outcomes"]()
        self.assertEqual(MODULE["problems_of"](expected, expected), [])
        for probe in expected:
            wrong = {**expected, probe: "logged in"}
            self.assertEqual(len(MODULE["problems_of"](wrong, expected)), 1, probe)
        missing = {key: value for key, value in expected.items() if key != "cp_api from app-node"}
        self.assertEqual(len(MODULE["problems_of"](missing, expected)), 1)
        # A refusal from app-node is the rule only if the operator's host gets the password prompt.
        self.assertEqual(expected["cp_failover from app-node"], MODULE["REFUSED"])
        self.assertEqual(expected["cp_restore from the operator's host"], MODULE["PASSWORD"])
        self.assertEqual(expected["cp_api from app-node"], MODULE["PASSWORD"])


class StandWiringTest(unittest.TestCase):
    def test_control_pg_writes_the_rule_and_joins_app_node(self) -> None:
        block = re.search(r"^  control-pg:\n(.*?)(?=^  [a-z][a-z-]+:\n)", COMPOSE.split("\nservices:\n", 1)[1],
                          re.M | re.S)[1]
        self.assertIn("entrypoint: [bash, /stand/control-pg-start.sh]", block)
        self.assertIn("- ./local-staging/control-pg-start.sh:/stand/control-pg-start.sh:ro", block)
        self.assertIn("networks: [default, app-node]", block)
        top = COMPOSE.split("\nservices:\n", 1)[0]
        self.assertRegex(top, r"\n  app-node:\n    internal: true\n    labels:\n")
        # Only control-pg sits on app-node.
        self.assertEqual(COMPOSE.count("app-node]"), 1)

    def test_restore_roles_are_refused_everywhere_but_the_operator(self) -> None:
        lines = [line.split() for line in START.split("<<EOF\n", 1)[1].split("\nEOF\n", 1)[0].splitlines()
                 if line and not line.startswith("#")]
        restore = [index for index, line in enumerate(lines) if line[2] == "cp_failover,cp_restore"]
        self.assertEqual([lines[index][3:] for index in restore],
                         [["$operator/32", "scram-sha-256"], ["all", "reject"]])
        # Both restore lines come before any other host line, so nothing else matches them first.
        first_host = next(index for index, line in enumerate(lines) if line[0] == "host")
        self.assertEqual(restore, [first_host, first_host + 1])
        self.assertEqual(lines[-1], ["host", "all", "all", "all", "scram-sha-256"])
        self.assertIn('exec docker-entrypoint.sh "$@" -c hba_file="$hba"', START)


class JournalOperatorLineTest(unittest.TestCase):
    """The journal admits from the operator address exactly what production admits there."""

    def test_the_stand_operator_line_matches_the_production_template(self) -> None:
        production = AUDIT["production_operator_line"]()
        self.assertEqual(production["database"], "${METRILARK_JOURNAL_DATABASE}")
        self.assertEqual(production["roles"], ["failover", "journal_operator"])
        self.assertEqual(AUDIT["stand_operator_lines"](), [{
            "database": "metrilark_journal", "roles": production["roles"], "method": production["method"]}])
        # A second allow line for the operator address, in any shape, would widen it.
        self.assertEqual(AUDIT["HBA"].read_text().count("/32"), 1)


if __name__ == "__main__":
    unittest.main()
