"""Offline tests of the 4-10 authorization matrix (no Docker, no stand)."""
from __future__ import annotations

import json
import runpy
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
MODULE = runpy.run_path(str(ROOT / "scripts/ci/stand_gate_authz.py"))
Operation = MODULE["Operation"]
ORG = "org_01jcz9b3x4f7m2k8q6r5t0v9wy"
PROJECT = "prj_01jcz9b3x4f7m2k8q6r5t0v9wy"


def operation(operation_id: str, method: str, path: str, role: str, scope: str = "project",
              body: bool = False) -> object:
    return Operation(operation_id, method, path, role, scope, body)


class LoopbackTests(unittest.TestCase):
    def test_loopback_origins_pass(self) -> None:
        for url in ("https://app.metrilark.localhost:8443", "http://127.0.0.1:8025", "https://[::1]:443",
                    "http://localhost:3000"):
            with self.subTest(url=url):
                MODULE["require_loopback"](url)

    def test_other_hosts_are_refused_before_any_request(self) -> None:
        for url in ("https://metrilark.example", "https://10.0.0.5", "https://localhost.example.com",
                    "https://user:pw@127.0.0.1", "ftp://127.0.0.1", "app.metrilark.localhost", ""):
            with self.subTest(url=url), self.assertRaises(ValueError):
                MODULE["require_loopback"](url)

    def test_a_remote_stack_env_stops_the_run_with_exit_2(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            live = Path(directory) / "live"
            live.mkdir()
            (live / "stack.env").write_text(
                "METRILARK_LIVE_BASE_URL=https://metrilark.example\nMETRILARK_LIVE_MAILPIT_URL=http://127.0.0.1:1\n"
                f"METRILARK_LIVE_DEMO_ORG_ID={ORG}\nMETRILARK_LIVE_DEMO_PROJECT_ID={PROJECT}\n")
            self.assertEqual(MODULE["main"](["--state-dir", directory]), 2)


class PlanTests(unittest.TestCase):
    def test_expectations_follow_the_role_order(self) -> None:
        expect = MODULE["expectation"]
        admin_only = operation("createGoal", "POST", "/v1/orgs/{org_id}/projects/{project_id}/goals", "admin")
        self.assertEqual([expect(admin_only, role) for role in MODULE["ROLES"]],
                         ["allow", "allow", "deny:403:insufficient_role", "deny:403:not_member", "deny:401:"])
        self_or_owner = operation("removeMember", "DELETE", "/v1/orgs/{org_id}/members/{user_id}", "owner-or-self", "member")
        self.assertEqual(expect(self_or_owner, "admin"), "deny:403:insufficient_role")
        session = operation("getMe", "GET", "/me", "authenticated", "session")
        self.assertEqual(expect(session, "viewer"), "allow")

    def test_mutations_never_touch_a_real_project_or_send_a_valid_body(self) -> None:
        update = operation("updateProject", "PATCH", "/v1/orgs/{org_id}/projects/{project_id}", "admin", body=True)
        read = operation("getProject", "GET", "/v1/orgs/{org_id}/projects/{project_id}", "viewer")
        probes, _ = MODULE["plan"]([update, read], ORG, PROJECT)
        for probe in probes:
            if probe.method == "PATCH":
                self.assertIn(MODULE["UNKNOWN_PROJECT"], probe.path)
                self.assertEqual(probe.body, MODULE["PROBE_BODY"])
            else:
                self.assertIn(PROJECT, probe.path)
                self.assertIsNone(probe.body)

    def test_bodiless_real_targets_and_password_checks_are_skipped_for_allowed_roles(self) -> None:
        deletion = operation("requestOrganizationDeletion", "POST", "/v1/orgs/{org_id}/deletion", "owner", "org")
        reauth = operation("reauthenticate", "POST", "/auth/reauth", "authenticated", "session", body=True)
        probes, skips = MODULE["plan"]([deletion, reauth], ORG, PROJECT)
        self.assertEqual(sorted((p.operation.operation_id, p.role) for p in probes),
                         [("requestOrganizationDeletion", "admin"), ("requestOrganizationDeletion", "outsider"),
                          ("requestOrganizationDeletion", "viewer")])
        self.assertIn(("requestOrganizationDeletion", "owner"), {(s.operation.operation_id, s.role) for s in skips})
        self.assertIn(("reauthenticate", "viewer"), {(s.operation.operation_id, s.role) for s in skips})

    def test_anonymous_gets_safe_reads_only(self) -> None:
        create = operation("createGoal", "POST", "/v1/orgs/{org_id}/projects/{project_id}/goals", "admin", body=True)
        probes, skips = MODULE["plan"]([create], ORG, PROJECT)
        self.assertNotIn("anonymous", {probe.role for probe in probes})
        self.assertIn("anonymous", {skip.role for skip in skips})

    def test_not_member_sweep_covers_every_org_route_on_every_target(self) -> None:
        org_route = operation("listGoals", "GET", "/v1/orgs/{org_id}/projects/{project_id}/goals", "viewer")
        session_route = operation("getMe", "GET", "/me", "authenticated", "session")
        probes = MODULE["not_member_probes"]([org_route, session_route], ["org_a", "org_b"], PROJECT)
        self.assertEqual([p.path.split("/")[4] for p in probes], ["org_a", "org_b"])
        self.assertTrue(all(p.expected == "deny:403:not_member" and p.role == "owner" for p in probes))

    def test_unknown_path_ids_are_an_error_not_a_guess(self) -> None:
        strange = operation("x", "GET", "/v1/orgs/{org_id}/things/{thing_id}", "viewer")
        with self.assertRaisesRegex(ValueError, "thing_id"):
            MODULE["fill_path"](strange, ORG, PROJECT)

    def test_the_real_inventory_plans_without_gaps(self) -> None:
        inventory = json.loads((ROOT / "tests/stage1_gate/inventory.json").read_text())
        operations = MODULE["load_operations"](inventory)
        probes, skips = MODULE["plan"](operations, ORG, PROJECT)
        planned = {probe.operation.operation_id for probe in probes} | {skip.operation.operation_id for skip in skips}
        self.assertEqual(planned, {op.operation_id for op in operations})
        self.assertNotIn("ingestEvents", planned)


class VerdictTests(unittest.TestCase):
    def test_an_inconclusive_run_never_exits_zero(self) -> None:
        exit_code = MODULE["exit_code"]
        counts = {"pass": 5, "fail": 0, "inconclusive": 0, "skipped": 1}
        self.assertEqual(exit_code(counts, []), 0)
        self.assertEqual(exit_code({**counts, "inconclusive": 1}, []), 3)
        self.assertEqual(exit_code({**counts, "inconclusive": 1, "fail": 1}, []), 1)
        self.assertEqual(exit_code({**counts, "inconclusive": 1}, ["drift"]), 1)

    def test_allow_accepts_answers_after_admission(self) -> None:
        verdict = MODULE["verdict"]
        for status, code in ((200, None), (404, "not_found"), (422, "validation_failed"), (403, "reauth_required"),
                             (409, "organization_deleting")):
            with self.subTest(status=status):
                self.assertEqual(verdict("allow", status, code), "pass")
        for status, code in ((401, "unauthorized"), (403, "insufficient_role"), (403, "not_member")):
            with self.subTest(status=status, code=code):
                self.assertEqual(verdict("allow", status, code), "fail")

    def test_deny_needs_the_exact_status_and_code(self) -> None:
        verdict = MODULE["verdict"]
        self.assertEqual(verdict("deny:403:not_member", 403, "not_member"), "pass")
        self.assertEqual(verdict("deny:403:not_member", 404, "not_found"), "fail")
        self.assertEqual(verdict("deny:403:not_member", 403, "insufficient_role"), "fail")
        self.assertEqual(verdict("deny:401:", 401, "unauthorized"), "pass")
        self.assertEqual(verdict("deny:403:insufficient_role", 422, "validation_failed"), "fail")

    def test_throttling_and_server_errors_are_inconclusive(self) -> None:
        self.assertEqual(MODULE["verdict"]("allow", 429, "rate_limited"), "inconclusive")
        self.assertEqual(MODULE["verdict"]("deny:403:not_member", 503, None), "inconclusive")


class SourceTests(unittest.TestCase):
    def test_product_roles_are_read_from_the_matrix(self) -> None:
        source = '''rule(
        "listGoals",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule("removeMember", Requirement::OwnerOrSelf, StepUp::Never),
    deletion_rule("requestOrganizationDeletion", Role::Owner, StepUp::Always),'''
        self.assertEqual(MODULE["product_roles"](source), {"listGoals": "viewer", "removeMember": "owner-or-self",
                                                           "requestOrganizationDeletion": "owner"})

    def test_role_drift_names_differences_and_missing_rows(self) -> None:
        goals = operation("listGoals", "GET", "/v1/orgs/{org_id}/projects/{project_id}/goals", "admin")
        orphan = operation("listThings", "GET", "/v1/orgs/{org_id}/things", "viewer")
        drift = MODULE["role_drift"]([goals, orphan], {"listGoals": "viewer"})
        self.assertEqual(len(drift), 2)

    def test_the_repository_inventory_matches_the_product_matrix(self) -> None:
        inventory = json.loads((ROOT / "tests/stage1_gate/inventory.json").read_text())
        source = (ROOT / "crates/control/src/authz.rs").read_text()
        self.assertEqual(MODULE["role_drift"](MODULE["load_operations"](inventory), MODULE["product_roles"](source)), [])

    def test_mail_tokens_and_stack_env(self) -> None:
        token = "A" * 43
        self.assertEqual(MODULE["token_from"](f"open https://app.x.localhost/invite#t={token} now", "/invite"), token)
        self.assertIsNone(MODULE["token_from"](f"https://app.x.localhost/confirm-email#t={token}", "/invite"))
        env = MODULE["read_stack_env"]("METRILARK_LIVE_BASE_URL='https://app.metrilark.localhost:1'\nOTHER=x\n")
        self.assertEqual(env, {"METRILARK_LIVE_BASE_URL": "https://app.metrilark.localhost:1"})


if __name__ == "__main__":
    unittest.main()
