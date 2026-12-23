"""Offline negative controls for post-1-16/1-17B gate scenarios."""
from __future__ import annotations

import json
import copy
import contextlib
import io
import runpy
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
INVENTORY = runpy.run_path(str(HERE / "inventory.py"))
BODIES = runpy.run_path(str(HERE / "request_bodies.py"))
FLAGS = runpy.run_path(str(HERE / "current_user.py"))
INVITATIONS = runpy.run_path(str(HERE / "invitation_display.py"))
AUDIT = runpy.run_path(str(HERE / "settings_audit.py"))
MAIL = runpy.run_path(str(HERE / "mail_pages.py"))
SUPPORT = runpy.run_path(str(HERE / "support.py"))
FIXTURES = runpy.run_path(str(HERE / "fixtures.py"))
SCENARIOS = runpy.run_path(str(HERE / "scenarios.py"))


class BodyTests(unittest.TestCase):
    def test_exact_request_body_set_limits_metadata_and_all_paths_resolve(self) -> None:
        operations = INVENTORY["generate"]()["operations"]
        bodies = [op for op in operations if op["request_body"] is not None]
        self.assertEqual(len(bodies), 33)
        self.assertEqual(sum(op["operationId"] in BODIES["CONTROL"] for op in bodies), 32)
        ids = {name: "fixture" for name in ("org_id", "project_id", "environment", "user_id", "key_id", "invitation_id", "goal_id", "funnel_id", "provider")}
        for operation in bodies:
            self.assertTrue(operation["request_body"]["required"])
            self.assertIn("application/json", operation["request_body"]["media_types"])
            self.assertIn(413, operation["responses"])
            FIXTURES["path"](operation, ids)
            name = operation["operationId"]
            expected = 524288 if name == "ingestEvents" else 65536 if name in {"updateProjectSettings", "receiveBillingWebhook"} else 16384
            self.assertEqual(operation["request_body"]["limit_bytes"], expected)
            self.assertEqual(len(BODIES["oversized"](expected, "canary")), expected + 1)
            file, line = INVENTORY["resolve_evidence"](operation["request_body"]["limit_evidence"])
            self.assertTrue((ROOT / file).read_text().splitlines()[line - 1])

    def test_existing_operation_gaining_or_losing_body_fails_classification(self) -> None:
        original = INVENTORY["generate"]()["operations"]
        for name, value in (("getSession", {"required": True}), ("login", None)):
            changed = [{**op, "request_body": value} if op["operationId"] == name else op for op in original]
            with self.assertRaisesRegex(ValueError, "requestBody classification drift"):
                SCENARIOS["coverage"]({"operations": changed})
        with self.assertRaisesRegex(ValueError, "explicit classification"):
            BODIES["classification"]("newBody", ROOT)

    def test_new_future_operation_also_requires_explicit_scenario(self) -> None:
        operations = INVENTORY["generate"]()["operations"]
        with self.assertRaisesRegex(ValueError, "newFuture"):
            SCENARIOS["coverage"]({"operations": [*operations, {"operationId": "newFuture", "implemented": False}]})

    def test_request_body_capture_includes_source_schemas_and_external_ingest(self) -> None:
        operations = {op["operationId"]: op for op in INVENTORY["contract_operations"]()}
        self.assertEqual(operations["getSession"]["request_body"], None)
        self.assertIn("#/components/schemas/LoginRequest", operations["login"]["request_body"]["schemas"])
        self.assertIn("./event.schema.json", operations["ingestEvents"]["request_body"]["schemas"])

    def test_all_32_control_probes_execute_and_future_fallback_is_not_implementation(self) -> None:
        calls: list[tuple[str, int]] = []
        results: list[tuple[str, object]] = []
        rid = "12345678-1234-4234-8234-123456789abc"
        class Stack:
            def wait_outbox_quiet(self) -> None:
                pass
            def snapshot(self) -> str:
                return "unchanged"
        class Client:
            def send(self, method: str, path: str, *, raw: bytes, headers: dict[str, str]) -> object:
                calls.append((path, len(raw)))
                return SUPPORT["Response"](413, {"cache-control": "no-store", "x-request-id": rid},
                    {"code": "payload_too_large", "message": "Large", "request_id": rid}, b"{}")
        class Evidence:
            def check(self, name: str, expected: str, action: object, *args: object) -> None:
                results.append((name, action()))
        fixture = {"users": {"owner": Client()}, "a": {name: "fixture" for name in (
            "org_id", "project_id", "environment", "key_id", "user_id", "invitation_id")}}
        data = INVENTORY["generate"]()
        BODIES["run"](Stack(), data, fixture, Evidence(), SUPPORT, FIXTURES)
        self.assertEqual(len(calls), 32)
        self.assertEqual(len(results), 33)
        # Only ingest; createCheckout, changePlan (4-04 S8, S9) and createExport (4-06 S9) are mounted.
        self.assertEqual(sum(isinstance(result, SUPPORT["NeedsVerdict"]) for _, result in results), 1)
        self.assertTrue(any(path.endswith("/settings") and size == 65537 for path, size in calls))
        self.assertTrue(any("/webhooks/gate" in path and size == 65537 for path, size in calls))

    def test_413_rejects_old_422_details_echo_and_shared_cache(self) -> None:
        rid = "12345678-1234-4234-8234-123456789abc"
        payload = {"code": "payload_too_large", "message": "Too large", "request_id": rid}
        valid = SUPPORT["Response"](413, {"cache-control": "no-store", "x-request-id": rid}, payload, b"{}")
        operation = {"operationId": "login", "responses": [413]}
        BODIES["validate_overflow"](valid, operation, SUPPORT)
        from dataclasses import replace
        for response in (replace(valid, status=422), replace(valid, payload={**payload, "details": {"fields": []}}),
                         replace(valid, payload={**payload, "echo": "private"}), replace(valid, headers={"cache-control": "public"})):
            with self.subTest(response=response), self.assertRaises(AssertionError):
                BODIES["validate_overflow"](response, operation, SUPPORT)

    def test_feature_inventory_tracks_dto_shapes_and_mail_pages(self) -> None:
        features = INVENTORY["generate"]()["features"]
        schemas = {feature["schema"] for feature in features if "schema" in feature}
        self.assertEqual(schemas, {"CurrentUser", "Invitation", "InvitationLookup", "AuditEvent", "AuditDetails"})
        self.assertEqual(set(features[-1]["paths"]), {"/confirm-email", "/recover", "/confirm-email-change", "/invite"})
        source = ROOT / "docs/contracts/api.openapi.yaml"
        original = source.read_text()
        read = Path.read_text
        def altered(path: Path, *args: object, **kwargs: object) -> str:
            return original.replace("required: [id, email, created_at, trial_available, email_change_pending]", "required: [id, email, created_at]") if path == source else read(path, *args, **kwargs)
        with patch.object(Path, "read_text", altered):
            changed = INVENTORY["generate"]()["features"]
        self.assertNotEqual(features[0]["sha256"], changed[0]["sha256"])


class FlagAndInvitationTests(unittest.TestCase):
    def user(self, label: str = "a") -> dict[str, object]:
        return {"id": "usr_01h2xcejqtf2nbrexx3vqjhp4" + label, "email": label + "@example.test", "name": "Canary " + label,
                "created_at": "2026-11-14T00:00:00Z", "trial_available": False, "email_change_pending": True}

    def session(self, label: str = "a") -> dict[str, object]:
        return {"user": self.user(label), "csrf_token": "private-csrf-" + label, "authz_version": 1,
                "session": {"id": "ses_01h2xcejqtf2nbrexx3vqjhp4" + label, "created_at": "2026-11-14T00:00:00Z",
                            "idle_expires_at": "2026-11-21T00:00:00Z", "absolute_expires_at": "2026-12-14T00:00:00Z", "reauth_valid_until": None},
                "organizations": [{"id": "org_01h2xcejqtf2nbrexx3vqjhp4" + label, "name": "Canary org " + label,
                                   "role": "owner", "lifecycle_state": "active", "deletion": None, "registry_hold": None}]}

    def test_current_user_requires_closed_boolean_flags(self) -> None:
        user = self.user()
        FLAGS["validate_user"](user)
        for field in ("trial_available", "email_change_pending"):
            for value in (None, "false", 0):
                with self.subTest(field=field, value=value), self.assertRaises(AssertionError):
                    FLAGS["validate_user"]({**user, field: value})
            with self.assertRaises(AssertionError):
                FLAGS["validate_user"]({key: value for key, value in user.items() if key != field})
        with self.assertRaises(AssertionError):
            FLAGS["validate_user"]({**user, "other_user_flags": {}})

    def test_identity_or_peer_flag_substitution_is_detected_in_both_directions(self) -> None:
        class Client:
            def __init__(self, current: dict[str, object]) -> None:
                self.user_id, self.email, self.current = current["user"]["id"], current["user"]["email"], current
            def request(self, method: str, path: str, *args: object) -> dict[str, object]:
                return self.current if path == "/api/session" else self.current["user"]
        baseline = (self.session("a"), self.session("b"))
        clients = (Client(baseline[0]), Client(baseline[1]))
        FLAGS["expect"](clients, baseline, SUPPORT)
        for index in range(2):
            for field in ("name", "email_change_pending", "trial_available"):
                wrong = "foreign" if field == "name" else not baseline[index]["user"][field]
                clients[index].current = {**baseline[index], "user": {**baseline[index]["user"], field: wrong}}
                with self.subTest(actor=index, field=field), self.assertRaises(AssertionError):
                    FLAGS["expect"](clients, baseline, SUPPORT)
                clients[index].current = baseline[index]
            changes = [
                {**baseline[index], "csrf_token": "foreign-csrf"},
                {**baseline[index], "authz_version": 9},
                {**baseline[index], "session": {**baseline[index]["session"], "id": baseline[1-index]["session"]["id"]}},
                {**baseline[index], "session": {**baseline[index]["session"], "private_data": "foreign"}},
                {**baseline[index], "organizations": baseline[1-index]["organizations"]},
                {**baseline[index], "private_organization": baseline[1-index]["organizations"][0]},
            ]
            for changed in changes:
                clients[index].current = changed
                with self.assertRaises(AssertionError):
                    FLAGS["expect"](clients, baseline, SUPPORT)
            clients[index].current = {**baseline[index], "organizations": baseline[1-index]["organizations"]}
            with self.assertRaisesRegex(AssertionError, "foreign identity/organization"):
                FLAGS["read"](clients[index], SUPPORT, ("Canary org " + ("b" if index == 0 else "a"),))
            clients[index].current = baseline[index]

    def test_current_session_nested_closed_shapes_and_types(self) -> None:
        original = self.session()
        FLAGS["validate_session"](original)
        for change in (lambda value: value.pop("organizations"), lambda value: value.update({"authz_version": True}),
                       lambda value: value["organizations"][0].update({"email": "private@example.test"}),
                       lambda value: value["organizations"][0].update({"registry_hold": {"held_at": "2026-11-14T00:00:00Z", "private": 1}}),
                       lambda value: value["session"].update({"reauth_valid_until": "not-a-date"})):
            value = copy.deepcopy(original)
            change(value)
            with self.assertRaises((AssertionError, ValueError)):
                FLAGS["validate_session"](value)

    def test_every_normative_display_vector_and_retired_null_shape(self) -> None:
        vectors = INVITATIONS["vectors"]()
        self.assertEqual(len(vectors), 7)
        self.assertEqual(vectors, json.loads((ROOT / "docs/contracts/fixtures/vectors/auth.json").read_text())["email_display"])
        self.assertEqual(next(v for v in vectors if v["id"] == "mixed-cyrillic-latin")["email"], next(v for v in vectors if v["id"] == "mixed-cyrillic-latin")["email_display"])
        for vector in vectors:
            body = {"id": "inv", "email": vector["email"], "email_display": vector["email_display"], "role": "viewer",
                    "state": "pending", "delivery": "sent", "created_at": "now", "expires_at": "later"}
            INVITATIONS["validate"](body)
            INVITATIONS["validate"]({**body, "state": "revoked", "email": None, "email_display": None})
            for invalid in ({**body, "email": None}, {**body, "email_display": None}, {**body, "extra": True},
                            {key: value for key, value in body.items() if key != "email_display"}):
                with self.assertRaises(AssertionError):
                    INVITATIONS["validate"](invalid)

    def test_denied_active_invitation_cannot_leak_new_fields_or_escaped_unicode(self) -> None:
        email = "User@bücher.de"
        base = {"code": "not_member", "message": "Denied", "request_id": "request"}
        response = lambda body: SUPPORT["Response"](403, {}, body, json.dumps(body).encode())
        INVITATIONS["validate_denied"](response(base), (email,))
        for body in ({**base, "email_display": email}, {**base, "message": "Denied " + email},
                     {**base, "details": {"email_display": email}}, {**base, "details": {"required_role": email}}):
            with self.assertRaises(AssertionError):
                INVITATIONS["validate_denied"](response(body), (email,))


class AuditAndMailTests(unittest.TestCase):
    def event(self) -> dict[str, object]:
        return {"id": "aud", "at": "now", "actor": {"kind": "user", "user_id": "usr_01h2xcejqtf2nbrexx3vqjhp41", "name": "actor@example.test"},
                "action": "project.settings_updated", "target": {"type": "project", "id": "prj"},
                "details": {"fields": ["domains"], "config_version": 2}}

    def test_audit_closed_details_conditional_policy_fields_and_config_version(self) -> None:
        event = self.event()
        AUDIT["validate_event"](event, "prj", {"domains"}, 2, None)
        for details in ({"fields": ["domains"], "config_version": 2, "property_policy": "open"},
                        {"fields": [], "config_version": 2}, {"fields": ["domains", "domains"], "config_version": 2},
                        {"fields": ["domains"], "config_version": True}, {"fields": ["domains"], "config_version": 1},
                        {"fields": ["domains"], "config_version": 2, "domain_values": ["private.example"]}):
            with self.subTest(details=details), self.assertRaises(AssertionError):
                AUDIT["validate_event"]({**event, "details": details}, "prj", {"domains"}, 2, None)
        policy = {**event, "details": {"fields": ["property_policy"], "config_version": 3, "property_policy": "allowlist"}}
        AUDIT["validate_event"](policy, "prj", {"property_policy"}, 3, "allowlist")
        with self.assertRaises(AssertionError):
            AUDIT["validate_event"]({**policy, "details": {"fields": ["property_policy"], "config_version": 3}}, "prj", {"property_policy"}, 3, "allowlist")
        for field in ("email", "ip", "user_agent", "token"):
            with self.assertRaises(AssertionError):
                AUDIT["validate_event"]({**event, "actor": {**event["actor"], field: "private"}}, "prj", {"domains"}, 2, None)

    def test_audit_actor_types_and_binding_use_actual_profile_name(self) -> None:
        actor = self.event()["actor"]
        profile = {"id": actor["user_id"], "name": "Known profile canary", "email": "actor@example.test"}
        valid = {**actor, "name": profile["name"]}
        AUDIT["bind_actor"](valid, profile)
        AUDIT["bind_actor"]({**valid, "user_deleted": False}, profile)
        email_named_profile = {**profile, "name": profile["email"]}
        AUDIT["bind_actor"]({**valid, "name": profile["email"]}, email_named_profile)
        AUDIT["bind_actor"]({**valid, "name": None}, {**profile, "name": None})
        for invalid in ({**valid, "kind": "system"}, {**valid, "kind": "unknown"}, {**valid, "kind": []}, {**valid, "name": profile["email"]},
                        {**valid, "name": 42}, {**valid, "user_id": 42}, {**valid, "user_id": None},
                        {**valid, "user_deleted": "false"}, {**valid, "user_deleted": 0}, {**valid, "user_deleted": True}):
            with self.subTest(actor=invalid), self.assertRaises(AssertionError):
                AUDIT["bind_actor"](invalid, profile)

    def test_full_two_patch_audit_probe_rejects_email_substitution_allows_email_like_name(self) -> None:
        class Owner:
            user_id = "usr_01h2xcejqtf2nbrexx3vqjhp41"
            def __init__(self, name: str, substitute_email: bool) -> None:
                self.profile = {"id": self.user_id, "name": name, "email": "actor@example.test"}
                self.settings = {"config_version": 1}
                self.events: list[dict[str, object]] = []
                self.substitute_email = substitute_email
            def request(self, method: str, path: str, expected: int, operation: str,
                        body: object = None, headers: object = None) -> object:
                self.last_response = SUPPORT["Response"](expected, {}, None, b"")
                if operation == "getMe":
                    return self.profile
                if operation == "listAuditEvents":
                    return {"items": list(self.events), "next_cursor": None}
                if operation == "updateProjectSettings":
                    assert headers["If-Match"] == f'"{self.settings["config_version"]}"'
                    self.settings = {**self.settings, **body, "config_version": self.settings["config_version"] + 1}
                    details = {"fields": list(body), "config_version": self.settings["config_version"]}
                    if "property_policy" in body:
                        details["property_policy"] = body["property_policy"]
                    self.events.append({"id": f"aud-{len(self.events)}", "at": "now", "action": "project.settings_updated",
                        "target": {"type": "project", "id": "prj"}, "details": details,
                        "actor": {"kind": "user", "user_id": self.user_id, "name": self.profile["email"] if self.substitute_email else self.profile["name"], "user_deleted": False}})
                self.last_response = SUPPORT["Response"](expected, {"etag": f'"{self.settings["config_version"]}"'}, None, b"")
                return dict(self.settings)
        class Foreign:
            def request(self, *args: object) -> object:
                return {"items": [], "next_cursor": None}
        class Evidence:
            def check(self, name: str, expected: str, action: object, *args: object) -> None:
                if name == "audit.settings-update":
                    action()
        inventory = {"operations": [{"operationId": "listAuditEvents", "required_role": "owner", "contract_evidence": "contract"}]}
        def run(owner: Owner) -> None:
            fixture = {"users": {"owner": owner, "bowner": Foreign()}, "a": {"org_id": "A", "project_id": "prj"},
                       "b": {"org_id": "B", "markers": ["foreign-B-canary"]}}
            AUDIT["run"](object(), inventory, fixture, Evidence(), SUPPORT, {})
        bad = Owner("Known profile canary", True)
        with self.assertRaisesRegex(AssertionError, "name differs from current profile"):
            run(bad)
        self.assertEqual(len(bad.events), 1)
        legitimate = Owner("actor@example.test", False)
        run(legitimate)
        self.assertEqual(len(legitimate.events), 2)

    def test_valid_mail_token_safe_reads_reject_mutation_consumption_and_headers(self) -> None:
        class Stack:
            state = "before"
            count = "1"
            def wait_outbox_quiet(self) -> None:
                pass
            def snapshot(self) -> str:
                return self.state
            def sql(self, statement: str) -> str:
                return self.count
        token = "a" * 43
        headers = {"cache-control": "private, no-store", "referrer-policy": "no-referrer"}
        response = SUPPORT["Response"](200, headers, None, b"page", request_path="/recover")
        stack = Stack()
        supplied = {**SUPPORT, "next_response": lambda *args: response}
        MAIL["safe_reads"](stack, object(), "/recover", token, "recovery", supplied)
        for failure in ("mutation", "consumed", "headers", "leak"):
            stack.state, stack.count = "before", "1"
            def request(*args: object) -> object:
                if failure == "mutation":
                    stack.state = "changed"
                if failure == "consumed":
                    stack.count = "0"
                if failure == "headers":
                    return SUPPORT["Response"](200, {"cache-control": "private,no-store"}, None, b"page", request_path="/recover")
                if failure == "leak":
                    return SUPPORT["Response"](200, headers, None, token.encode(), request_path="/recover")
                return response
            with self.subTest(failure=failure), self.assertRaises(AssertionError):
                MAIL["safe_reads"](stack, object(), "/recover", token, "recovery", {**SUPPORT, "next_response": request})

    def test_rsc_prefetch_policy_fact_keeps_all_snapshot_and_token_checks(self) -> None:
        checks: list[str] = []
        class Stack:
            def wait_outbox_quiet(self) -> None:
                pass
            def snapshot(self) -> str:
                checks.append("snapshot")
                return "unchanged"
            def sql(self, statement: str) -> str:
                checks.append("token")
                return "1"
        def request(client: object, page: str, headers: dict[str, str]) -> object:
            policy = "same-origin" if headers else "no-referrer"
            return SUPPORT["Response"](200, {"cache-control": "private,no-store", "referrer-policy": policy}, None, b"page", request_path="/recover")
        result = MAIL["safe_reads"](Stack(), object(), "/recover", "a" * 43, "recovery", {**SUPPORT, "next_response": request})
        self.assertIsInstance(result, SUPPORT["NeedsVerdict"])
        self.assertIn("rsc Referrer-Policy=same-origin", result.fact)
        self.assertIn("prefetch Referrer-Policy=same-origin", result.fact)
        self.assertEqual(checks.count("snapshot"), 4)
        self.assertEqual(checks.count("token"), 4)
        self.assertTrue(any("proxy.ts" in quote and "Caddy" in quote for quote in result.contract))

    def test_email_confirmation_requires_real_cookie_and_public_session_rotation(self) -> None:
        class Actor:
            cookie = "__Host-mlk_session=" + "b" * 43
        actor = Actor()
        cookie = actor.cookie + "; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=123"
        response = SUPPORT["Response"](204, {"set-cookie": cookie}, None, b"")
        previous = "__Host-mlk_session=" + "a" * 43
        MAIL["validate_rotation"](actor, previous, "old", response, {"session": {"id": "new"}}, SUPPORT)
        from dataclasses import replace
        for old_cookie, replacement, confirmation in (
            (actor.cookie, {"session": {"id": "new"}}, response),
            (previous, {"session": {"id": "old"}}, response),
            (previous, {"session": {"id": "new"}}, replace(response, headers={})),
            (previous, {"session": {"id": "new"}}, replace(response, headers={"set-cookie": cookie + "; Domain=example.test"})),
        ):
            with self.assertRaises(AssertionError) as caught:
                MAIL["validate_rotation"](actor, old_cookie, "old", confirmation, replacement, SUPPORT)
            self.assertNotIn(actor.cookie, str(caught.exception))
            self.assertNotIn(previous, str(caught.exception))

    def test_all_four_mail_verdicts_propagate_after_positive_post(self) -> None:
        proofs: list[str] = []
        class Client:
            def __init__(self, stack: object, label: str = "anonymous") -> None:
                self.email, self.user_id = label + "@example.test", label
                self.cookie, self.csrf, self.session_id = "__Host-mlk_session=" + "a" * 43, "private-csrf", "old"
            def seed_stepup(self) -> None:
                pass
            def token(self, *args: object) -> str:
                return "a" * 43
            def request(self, method: str, path: str, expected: int, operation: str, body: object = None, *args: object, **kwargs: object) -> object:
                self.last_response = SUPPORT["Response"](expected, {}, None, b"")
                if operation == "register":
                    self.email = body["email"]
                if operation == "requestRecovery":
                    self.user_id = "admin"
                if operation in {"confirmRegistration", "confirmRecovery", "acceptInvitation", "confirmEmailChange"}:
                    proofs.append(operation)
                if operation == "lookupInvitation":
                    return {"email": recipient.email}
                if operation == "requestEmailChange":
                    self.pending_email = body["email"]
                if operation == "confirmEmailChange":
                    self.email, self.cookie, self.session_id = self.pending_email, "__Host-mlk_session=" + "b" * 43, "new"
                    self.last_response = SUPPORT["Response"](204, {"set-cookie": self.cookie + "; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=123"}, None, b"")
                return {"user": {"id": self.user_id, "email": self.email, "email_change_pending": False}, "session": {"id": self.session_id}}
        owner, admin, recipient = (Client(object(), label) for label in ("owner", "admin", "bviewer"))
        fixture = {"users": {"owner": owner, "admin": admin, "bviewer": recipient}, "a": {"org_id": "org"}}
        verdict = SUPPORT["needs_verdict"]("prefetch Referrer-Policy=same-origin", ("HTML no-referrer", "proxy matcher/Caddy fallback fact"))
        evidence = SUPPORT["Evidence"]()
        with patch.dict(MAIL["run"].__globals__, {"safe_reads": lambda *args: verdict}), contextlib.redirect_stdout(io.StringIO()):
            MAIL["run"](object(), fixture, evidence, {**SUPPORT, "Client": Client})
        self.assertEqual(proofs, ["confirmRegistration", "confirmRecovery", "acceptInvitation", "confirmEmailChange"])
        self.assertEqual([row["classification"] for row in evidence.rows], ["needs-verdict"] * 4)
        self.assertTrue(all("prefetch Referrer-Policy=same-origin" in row["actual"]["message"] for row in evidence.rows))

    def test_recovery_rebinds_fixture_actor_to_replacement_session(self) -> None:
        calls: list[str] = []
        class Client:
            cookie = "replacement-cookie"
            csrf = "replacement-csrf"
            email = "fixture@example.test"
            user_id = "usr"
            def __init__(self, stack: object) -> None:
                pass
            def request(self, method: str, path: str, *args: object, **kwargs: object) -> dict[str, object]:
                calls.append(path)
                if path == "/api/session":
                    assert self.cookie == "replacement-cookie" and self.csrf == "replacement-csrf", "stale recovered session"
                return {"user": {"id": "usr"}}
            def token(self, *args: object) -> str:
                return "a" * 43
        class Evidence:
            def check(self, name: str, expected: str, action: object, *args: object) -> None:
                if name == "mail.recover":
                    action()
        actor = Client(object())
        actor.cookie, actor.csrf = "stale-cookie", "stale-csrf"
        fixture = {"users": {"admin": actor}}
        with patch.dict(MAIL["run"].__globals__, {"safe_reads": lambda *args: None}):
            MAIL["run"](object(), fixture, Evidence(), {**SUPPORT, "Client": Client})
        SUPPORT["refresh_sessions"](fixture)
        self.assertEqual((actor.cookie, actor.csrf), ("replacement-cookie", "replacement-csrf"))
        self.assertEqual(calls.count("/api/session"), 2)

