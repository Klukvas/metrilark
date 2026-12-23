"""Deterministic regressions for the live runner's actual HTTP/client seams."""
from __future__ import annotations

import contextlib
import io
import json
import runpy
import tempfile
import unittest
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
S = runpy.run_path(str(HERE / "support.py"))
A = runpy.run_path(str(HERE / "advanced.py"))
F = runpy.run_path(str(HERE / "fixtures.py"))


def response(status: int = 200, body: Any = None, *, raw: bytes | None = None,
             headers: tuple[tuple[str, str], ...] = ()) -> Any:
    values = (("cache-control", "private, no-store"), ("content-type", "application/json"), *headers)
    return S["Response"](status, dict(values), body, json.dumps(body).encode() if raw is None else raw, values)


class Stack:
    origin = "https://app.metrilark.localhost:8443"
    mailpit = "http://localhost:8025"

    def __init__(self, replies: list[Any]) -> None:
        self.replies = iter(replies)
        self.calls: list[Any] = []

    def wire(self, method: str, path: str, body: Any, headers: dict[str, str]) -> Any:
        self.calls.append((method, path, headers.copy()))
        item = next(self.replies)
        if isinstance(item, Exception):
            raise item
        return item


def client(stack: Stack) -> Any:
    actor = S["Client"](stack)
    actor.cookie, actor.csrf, actor.email = "__Host-mlk_session=fixture-old", "fixture-old-csrf", "actor@example.test"
    return actor


def check(evidence: Any, action: Any, expected: str = "expected") -> None:
    with contextlib.redirect_stdout(io.StringIO()):
        evidence.check("case", expected, action, "harness", "synthetic request")


class MarkerTests(unittest.TestCase):
    def test_common_environment_names_are_not_private_markers(self) -> None:
        self.assertEqual(F["private_markers"]({"items": [{"id": "env_unique", "name": "production"},
                         {"id": "env_other", "name": "staging"}], "role": "owner", "status": "active"}),
                         ["env_unique", "env_other"])

    def test_actual_ssr_path_echo_passes_but_other_id_still_fails(self) -> None:
        for leaked, differences in ((b"org_B prj_B", 0), (b"org_B prj_hidden", 3)):
            with self.subTest(leaked=leaked):
                stack = Stack([response()] * 3 + [response(raw=leaked)] * 3)
                owner = client(stack)
                evidence = S["Evidence"]()
                fixture = {"users": {"owner": owner, "outsider": client(Stack([]))},
                           "b": {"org_id": "org_B", "project_id": "prj_B", "markers": ["org_B", "prj_B", "prj_hidden"]}}
                with contextlib.redirect_stdout(io.StringIO()):
                    A["session_and_ssr"](stack, {"pages": [{"path": "/o/[org]/p/[project]", "fragment_token": False, "source": "test"}]}, fixture, evidence, S)
                self.assertEqual(sum(r["difference"] for r in evidence.rows if r["scenario"].startswith("e.")), differences)

    def test_names_and_emails_require_unique_run_but_ids_never_do(self) -> None:
        self.assertEqual(F["private_markers"]({"name": "ordinary", "email": "a@example.test", "id": "production"}), ["production"])
        for field in ("name", "email", "keys"):
            unique = f"private-{F['RUN']}"
            self.assertEqual(F["private_markers"]({field: unique}), [unique])

    def test_exact_decoded_id_segments_only(self) -> None:
        foreign = {"org_id": "org_B", "project_id": "prj_B", "markers": ["org_B", "prj_B", "TenantB", "b@example.test"]}
        for path in ("/o/org_B/p/prj_B", "/o/%6frg_B/p/%70rj_B"):
            A["assert_no_foreign_markers"](response(raw=b"org_B prj_B"), path, foreign)
        for path, leaked in (("/o/org_B", b"prj_B"), ("/o/prefixorg_B", b"org_B"),
                             ("/o/org_B?project=prj_B", b"prj_B"), ("/o/TenantB", b"TenantB"),
                             ("/o/b@example.test", b"b@example.test"), ("/o/org_B%2Fother", b"org_B")):
            with self.subTest(path=path), self.assertRaisesRegex(AssertionError, "foreign tenant"):
                A["assert_no_foreign_markers"](response(raw=leaked), path, foreign)

    def test_redirected_ssr_uses_the_final_actual_request_path(self) -> None:
        stack = Stack([response(307, raw=b"", headers=(("location", "/login"),)), response(raw=b"org_B")])
        final = S["next_response"](client(stack), "/o/org_B", {})
        self.assertEqual(final.request_path, "/login")
        with self.assertRaisesRegex(AssertionError, "foreign tenant"):
            A["assert_no_foreign_markers"](final, final.request_path, {"org_id": "org_B", "markers": ["org_B"]})


class CheckoutFixtureTests(unittest.TestCase):
    def test_checkout_id_ignores_the_command_tag_psql_prints_after_returning(self) -> None:
        class SqlStack:
            def sql(self, _statement: str) -> str:
                return "00000000-0000-0000-0000-000000000001\nINSERT 0 1"
        self.assertEqual(F["billing_checkout"](SqlStack(), "org-uuid"), "chk_00000000000000000000000001")

    def test_export_id_ignores_the_command_tag_psql_prints_after_returning(self) -> None:
        class SqlStack:
            def sql(self, _statement: str) -> str:
                return "00000000-0000-0000-0000-000000000002\nINSERT 0 1"
        self.assertEqual(F["export_job"](SqlStack(), "org-uuid", "prj-uuid", "usr-uuid"), "exp_00000000000000000000000002")

    def test_preview_plan_change_asks_about_an_upgrade_of_the_paid_plan(self) -> None:
        operation = {"operationId": "previewPlanChange", "path": "/v1/orgs/{org_id}/subscription/change-preview",
                     "path_ids": ["org_id"]}
        self.assertEqual(F["path"](operation, {"org_id": "org_A"}),
                         "/api/v1/orgs/org_A/subscription/change-preview?plan_id=paid_1m")
        self.assertNotEqual(F["PLAN_QUERY"]["previewPlanChange"]["plan_id"], F["GATE_PLAN"])

    def test_only_a_checkout_page_of_this_stacks_fake_provider_is_paid(self) -> None:
        origin = "https://fake-provider.metrilark.localhost:61261"
        self.assertEqual(F["provider_pay_path"](origin + "/checkout/fcs_01abc", origin), "/checkout/fcs_01abc/pay")
        for url in ("http://fake-provider.metrilark.localhost:61261/checkout/fcs_01abc",
                    "https://evil.example/checkout/fcs_01abc", "https://fake-provider.metrilark.localhost:1/checkout/fcs_01abc",
                    origin + "/checkout/fcs_01abc/decline", origin + "/checkout/fcs_01abc?x=1", origin + "/control/pay"):
            with self.subTest(url=url), self.assertRaisesRegex(RuntimeError, "fake provider"):
                F["provider_pay_path"](url, origin)


class SessionStack(Stack):
    def __init__(self, old_valid: bool = True) -> None:
        super().__init__([])
        self.old_valid = old_valid
        self.tokens = {"owner-cookie": "owner-csrf", "actor-cookie": "actor-csrf"}

    def wire(self, method: str, path: str, body: Any, headers: dict[str, str]) -> Any:
        self.calls.append((method, path, headers.copy()))
        cookie = headers.get("Cookie", "").split("=", 1)[-1]
        if path == "/api/auth/login":
            if not self.old_valid:
                self.tokens.pop(cookie, None)
            self.tokens["new-cookie"] = "new-csrf"
            return response(body={"csrf_token": "new-csrf"}, headers=(("set-cookie", "__Host-mlk_session=new-cookie; Secure"),))
        if method == "PATCH":
            valid = headers.get("X-CSRF-Token") == self.tokens.get(cookie)
            return response(200 if valid else 403, {} if valid else {"code": "csrf_invalid"})
        return response(200, {"csrf_token": self.tokens[cookie]}) if cookie in self.tokens else response(401, {"code": "unauthorized"})


class SessionTests(unittest.TestCase):
    def test_repeated_login_preserves_primary_client_and_runs_stale_token_probe(self) -> None:
        for valid in (True, False):
            with self.subTest(old_valid=valid):
                stack = SessionStack(valid)
                owner, outsider = client(stack), client(stack)
                owner.cookie, owner.csrf = "__Host-mlk_session=owner-cookie", "owner-csrf"
                outsider.cookie, outsider.csrf = "__Host-mlk_session=actor-cookie", "actor-csrf"
                fixture = {"users": {"owner": owner, "outsider": outsider}, "b": {"org_id": "org_B", "project_id": "prj_B", "markers": []}}
                evidence = S["Evidence"]()
                with contextlib.redirect_stdout(io.StringIO()):
                    A["session_and_ssr"](stack, {"pages": []}, fixture, evidence, S)
                self.assertEqual((owner.cookie, owner.csrf), ("__Host-mlk_session=owner-cookie", "owner-csrf"))
                self.assertTrue(any(method == "PATCH" for method, _, _ in stack.calls))
                rotation = next(row for row in evidence.rows if row["scenario"] == "b.repeated-login-active-session")
                self.assertEqual(rotation["classification"], "difference" if valid else "pass")
                login_headers = next(headers for _, path, headers in stack.calls if path == "/api/auth/login")
                self.assertEqual(login_headers["Cookie"], "__Host-mlk_session=actor-cookie")
                self.assertEqual(login_headers["X-CSRF-Token"], "actor-csrf")

    def test_phase_order_and_mutations_keep_matching_cookie_csrf(self) -> None:
        for valid in (True, False):
            for repeat_first in (True, False):
                with self.subTest(old_valid=valid, repeat_first=repeat_first):
                    stack = SessionStack(valid)
                    owner, outsider = client(stack), client(stack)
                    owner.cookie, owner.csrf = "__Host-mlk_session=owner-cookie", "stale-owner-csrf"
                    outsider.cookie, outsider.csrf = "__Host-mlk_session=actor-cookie", "actor-csrf"
                    fixture = {"users": {"owner": owner, "outsider": outsider}}
                    def mutate() -> None:
                        S["refresh_sessions"](fixture)
                        self.assertEqual(owner.send("PATCH", "/api/me", {}).status, 200)
                        self.assertEqual(outsider.send("PATCH", "/api/me", {}).status, 200)
                    if not repeat_first:
                        mutate()
                    with contextlib.redirect_stdout(io.StringIO()):
                        A["repeated_login"](fixture, S["Evidence"](), S)
                    mutate()
                    self.assertEqual(outsider.csrf, "new-csrf")
                    self.assertEqual(stack.password_attempts, 1)

    def test_unexpected_old_cookie_failure_is_real_difference_and_stale_probe_runs(self) -> None:
        class Unexpected(SessionStack):
            def wire(self, method: str, path: str, body: Any, headers: dict[str, str]) -> Any:
                if path == "/api/session" and headers.get("Cookie", "").endswith("actor-cookie") and any(path == "/api/auth/login" for _, path, _ in self.calls):
                    return response(503, {"code": "unavailable"})
                return super().wire(method, path, body, headers)
        stack = Unexpected()
        actor = client(stack)
        actor.cookie, actor.csrf = "__Host-mlk_session=actor-cookie", "actor-csrf"
        evidence = S["Evidence"]()
        with contextlib.redirect_stdout(io.StringIO()):
            A["repeated_login"]({"users": {"outsider": actor}}, evidence, S)
        self.assertEqual(evidence.rows[0]["classification"], "difference")
        self.assertEqual(evidence.rows[0]["actual"]["http"]["status"], 503)
        self.assertEqual(evidence.rows[1]["classification"], "pass")


class RedirectTests(unittest.TestCase):
    def test_only_exact_empty_rsc_normalization_may_omit_cache_control(self) -> None:
        def redirect(location: str, cache: tuple[tuple[str, str], ...] = (), raw: bytes = b"") -> Any:
            values = (("location", location), *cache)
            return S["Response"](307, dict(values), None, raw, values)
        path = "/account?x=1&x=2&empty=&name=a%20b&_rsc=old"
        good = "/account?x=1&x=2&empty=&name=a%20b&_rsc=new"
        stack = Stack([redirect(good), response()])
        S["next_response"](client(stack), path, {"rSc": "1"})
        self.assertEqual(len(stack.calls), 2)
        for original, target in (("/account", "/account?_rsc"), (path, good.replace("_rsc=new", "_rsc")),
                                 (path, good.replace("_rsc=new", "_rsc="))):
            stack = Stack([redirect(target), response()])
            S["next_response"](client(stack), original, {"RSC": "1"})
            self.assertEqual(len(stack.calls), 2)
        cases = [
            (good, {}, (), b""),
            (good, {"RSC": "1", "rsc": "1"}, (), b""),
            (good, {"RSC": "01"}, (), b""),
            ("/account?name=a+b&empty=&x=1&x=2&_rsc=new", {"RSC": "1"}, (), b""),
            (good.replace("x=2", "x=3"), {"RSC": "1"}, (), b""),
            (good.replace("x=1&x=2", "x=2&x=1"), {"RSC": "1"}, (), b""),
            (good.replace("empty=&", ""), {"RSC": "1"}, (), b""),
            (good.replace("/account", "/login"), {"RSC": "1"}, (), b""),
            (good + "#fragment", {"RSC": "1"}, (), b""),
            (good.replace("_rsc=new", "_rsc=old"), {"RSC": "1"}, (), b""),
            (good.replace("name=a%20b", "name=a+b"), {"RSC": "1"}, (), b""),
            (good + "&_rsc=other", {"RSC": "1"}, (), b""),
            (good, {"RSC": "1"}, (("cache-control", "public, max-age=3600"),), b""),
            (good, {"RSC": "1"}, (("cache-control", "private, no-store"), ("cache-control", "s-maxage=60")), b""),
            (good, {"RSC": "1"}, (), b"body"),
            ("https://foreign.test" + good, {"RSC": "1"}, (), b""),
        ]
        for location, headers, cache, raw in cases:
            stack = Stack([redirect(location, cache, raw), response()])
            with self.subTest(location=location, headers=headers, cache=cache), self.assertRaises(AssertionError):
                S["next_response"](client(stack), path, headers)
            self.assertEqual(len(stack.calls), 1)

    def test_public_generic307_cannot_hide_behind_private_final(self) -> None:
        redirect = S["Response"](307, {"location": "/login", "cache-control": "public, max-age=3600"}, None, b"")
        stack = Stack([redirect, response()])
        with self.assertRaisesRegex(AssertionError, "cache|directives"):
            S["next_response"](client(stack), "/account", {"RSC": "1"})
        self.assertEqual(len(stack.calls), 1)

    def test_foreign_marker_in_next_redirect_is_rejected_before_private_final_with_safe_trace(self) -> None:
        marker = "B-project-native-hop-unique"
        for status in (301, 302, 303, 307, 308):
            with self.subTest(status=status):
                values = (("location", "/account?token=synthetic-query&_rsc=next"),
                          ("cache-control", "private, no-store"), ("content-type", "text/x-component"))
                redirect = S["Response"](status, dict(values), None,
                                         f"{marker} token=synthetic-body-token".encode(), values)
                stack = Stack([redirect, response(raw=b"private final")])
                actor, evidence = client(stack), S["Evidence"]()
                check(evidence, lambda: S["next_response"](actor, "/account?token=synthetic-query", {"RSC": "1"}))
                self.assertEqual(len(stack.calls), 1)
                row = evidence.rows[0]
                self.assertEqual(row["classification"], "difference")
                self.assertIn("Next service redirect has a nonempty body", row["actual"]["message"])
                self.assertEqual([item["status"] for item in row["actual"]["trace"]], [status])
                self.assertEqual(row["actual"]["http"]["status"], status)
                self.assertIn(marker, row["actual"]["http"]["body_excerpt"])
                diagnostic = json.dumps(row["actual"])
                for secret in ("synthetic-query", "synthetic-body-token", "fixture-old", "private final"):
                    self.assertNotIn(secret, diagnostic)

    def test_actual_next_probe_follows_service_redirect(self) -> None:
        stack = Stack([response()] * 3 + [response(307, raw=b"", headers=(("location", "/account?_rsc=normalized"),)), response()] * 3)
        fixture = {"users": {"owner": client(stack), "outsider": client(Stack([]))}, "b": {"org_id": "org_B", "project_id": "prj_B", "markers": []}}
        evidence = S["Evidence"]()
        with contextlib.redirect_stdout(io.StringIO()):
            A["session_and_ssr"](stack, {"pages": [{"path": "/account", "fragment_token": False, "source": "test"}]}, fixture, evidence, S)
        self.assertFalse(any(row["difference"] for row in evidence.rows if row["scenario"].startswith("e.")))

    def test_empty_service_redirect_reaches_final_private_response(self) -> None:
        stack = Stack([S["Response"](307, {"location": "/account?_rsc=normalized"}, None, b""), response(raw=b"final")])
        actor = client(stack)
        self.assertEqual(S["next_response"](actor, "/account", {"RSC": "1"}).raw, b"final")
        self.assertEqual(len(stack.calls), 2)

    def test_relative_protocol_relative_absolute_and_effective_ports(self) -> None:
        targets = (("child", "/start/child"), ("?x=1", "/start/page?x=1"),
                   ("//app.metrilark.localhost:8443/final", "/final"),
                   ("https://app.metrilark.localhost:8443/final", "/final"))
        for location, expected in targets:
            stack = Stack([response(307, raw=b"", headers=(("location", location),)), response()])
            with self.subTest(location=location):
                S["next_response"](client(stack), "/start/page", {})
                self.assertEqual(stack.calls[-1][1], expected)
        stack = Stack([response(307, raw=b"", headers=(("location", "https://app.metrilark.localhost:443/final"),)), response()])
        stack.origin = "https://app.metrilark.localhost"
        S["next_response"](client(stack), "/start", {})
        self.assertEqual(len(stack.calls), 2)

    def test_external_redirects_rejected_before_network_or_cookie_forwarding(self) -> None:
        for location in ("https://evil.test/final", "//evil.test/final", "https://app.metrilark.localhost:8444/final",
                         "http://app.metrilark.localhost:8443/final", "https://user:password@app.metrilark.localhost:8443/final"):
            stack = Stack([response(307, raw=b"", headers=(("location", location),))])
            with self.subTest(location=location), self.assertRaises((AssertionError, ValueError)):
                S["next_response"](client(stack), "/start", {})
            self.assertEqual(len(stack.calls), 1)

    def test_redirect_cookie_body_duplicate_location_and_loop_rejected(self) -> None:
        bad = [response(307, raw=b"", headers=(("location", "/final"), ("set-cookie", cookie)))
               for cookie in ("__Host-mlk_session=synthetic", "other=x, __Host-mlk_session = synthetic")]
        bad += [response(307, raw=b"not empty", headers=(("location", "/final"),)),
                response(307, raw=b"", headers=(("location", "/a"), ("location", "/b")))]
        for item in bad:
            stack = Stack([item])
            actor = client(stack)
            with self.subTest(item=item), self.assertRaises(AssertionError):
                S["next_response"](actor, "/start", {})
            self.assertEqual(len(stack.calls), 1)
            self.assertEqual(actor.cookie, "__Host-mlk_session=fixture-old")
        redirect = response(307, raw=b"", headers=(("location", "/loop"),))
        for count, passes in ((3, True), (4, False)):
            stack = Stack([redirect] * count + [response()])
            if passes:
                S["next_response"](client(stack), "/start", {})
            else:
                with self.assertRaisesRegex(AssertionError, "limit"):
                    S["next_response"](client(stack), "/start", {})
            self.assertEqual(len(stack.calls), 4)

    def test_final_bad_cache_is_difference_and_trace_preserves_duplicate_headers(self) -> None:
        redirect = S["Response"](307, {"location": "/account?_rsc=normalized"}, None, b"", (("location", "/account?_rsc=normalized"),))
        final = response(raw=b"denied", headers=(("cache-control", "public"), ("cache-control", "s-maxage=30")))
        stack = Stack([redirect, final])
        actor, evidence = client(stack), S["Evidence"]()
        def probe() -> None:
            A["validate_next_headers"](S["next_response"](actor, "/account", {"RSC": "1"}), False, S)
        check(evidence, probe)
        actual = evidence.rows[0]["actual"]
        self.assertEqual(actual["http"]["status"], 200)
        self.assertEqual(actual["http"]["headers"]["cache-control"], ["private, no-store", "public", "s-maxage=30"])
        self.assertEqual([item["status"] for item in actual["trace"]], [307, 200])

    def test_non307_redirect_cache_rule_is_preserved(self) -> None:
        for status in (301, 302, 303, 308):
            stack = Stack([S["Response"](status, {"location": "/final"}, None, b""), response()])
            with self.subTest(status=status), self.assertRaisesRegex(AssertionError, "private and no-store"):
                S["next_response"](client(stack), "/start", {})
            self.assertEqual(len(stack.calls), 1)


class EvidenceTests(unittest.TestCase):
    def test_actual_contains_failing_http_call_and_redacts_every_output(self) -> None:
        secret = "synthetic-fixture-secret"
        stack = Stack([response(403, {"code": "csrf_invalid", "token": secret},
                               headers=(("set-cookie", "__Host-mlk_session=private-cookie; Secure"),))])
        actor, evidence = client(stack), S["Evidence"]()
        def fail() -> None:
            result = actor.send("PATCH", "/api/me", {"password": secret})
            S["assert_equal"](result.status, 200, secret)
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            evidence.check("case", "200", fail, "route", "PATCH /api/me")
        with tempfile.TemporaryDirectory(dir=HERE) as temporary:
            evidence.write(Path(temporary), {"deferred": []})
            document = (Path(temporary) / "http-results.json").read_text()
        self.assertNotIn(secret, document + output.getvalue())
        self.assertNotIn("private-cookie", document + output.getvalue())
        actual = evidence.rows[0]["actual"]
        self.assertEqual(actual["http"]["status"], 403)
        self.assertIn("csrf_invalid", actual["http"]["body_excerpt"])

    def test_needs_verdict_is_not_a_difference_or_exit_failure(self) -> None:
        evidence = S["Evidence"]()
        check(evidence, lambda: S["needs_verdict"]("old active-session cookie remains valid: HTTP 200", ("quoted contract",)))
        self.assertEqual(evidence.rows[0]["classification"], "needs-verdict")
        self.assertFalse(evidence.rows[0]["difference"])
        with tempfile.TemporaryDirectory(dir=HERE) as temporary:
            self.assertEqual(evidence.write(Path(temporary), {"deferred": []}), 0)
            document = json.loads((Path(temporary) / "http-results.json").read_text())
        self.assertEqual(document["needs_verdict"], 1)
        self.assertIsNone(document["stage_verdict"])

    def test_plain_invalid_json_html_binary_and_unknown_secret_formats(self) -> None:
        samples = ((b'{"code":"csrf_invalid","token":"short-token",invalid}', ("short-token",)),
                   (b'code=csrf_invalid password=short-password csrf_token=short-csrf', ("short-password", "short-csrf")),
                   (b'<html><script>secret="script-secret"</script><input name="password" value="input-secret"><p>csrf_invalid TenantB</p></html>', ("script-secret", "input-secret")),
                   (b'code=denied mlk_prod_sk_syntheticbackendkeyvaluehere', ("mlk_prod_sk_syntheticbackendkeyvaluehere",)),
                   (b'code=denied AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', ("A" * 43,)),
                   (b'\x89PNG\xffsecret_binary', ("secret_binary",)))
        for raw, forbidden in samples:
            with self.subTest(raw=raw):
                stack = Stack([response(403, raw=raw)])
                actor, evidence = client(stack), S["Evidence"]()
                def fail() -> None:
                    S["assert_equal"](actor.send("GET", "/api/foreign").status, 200)
                output = io.StringIO()
                with contextlib.redirect_stdout(output):
                    evidence.check("safe", "200", fail, "fixture", "GET /api/foreign")
                text = json.dumps(evidence.rows) + output.getvalue()
                for secret in forbidden:
                    self.assertNotIn(secret, text)
                self.assertLess(len(evidence.rows[0]["actual"]["http"]["body_excerpt"]), 610)
                if b"TenantB" in raw:
                    self.assertIn("TenantB", text)
                if b"csrf_invalid" in raw:
                    self.assertIn("csrf_invalid", text)

    def test_all_fields_locations_and_duplicate_cookies_are_redacted_in_json_and_stdout(self) -> None:
        fixture_secret = "known fixture password"
        token = "short-url-token"
        stack = Stack([response(403, {"code": "denied", "public_id": "public-secret"}, headers=(
            ("set-cookie", "__Host-mlk_session=cookie-one; Secure"), ("set-cookie", "other=cookie-two; HttpOnly"),
            ("location", f"/login?token={token}&safe=visible#fragment-secret")))])
        actor, evidence = client(stack), S["Evidence"]()
        def fail() -> None:
            actor.send("POST", "/api/me", {"password": fixture_secret})
            raise RuntimeError(fixture_secret)
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            evidence.check("redaction", fixture_secret, fail, fixture_secret, fixture_secret)
        with tempfile.TemporaryDirectory(dir=HERE) as temporary:
            evidence.write(Path(temporary), {"deferred": []})
            text = (Path(temporary) / "http-results.json").read_text() + stdout.getvalue()
        for secret in (fixture_secret, token, "public-secret", "cookie-one", "cookie-two", "fragment-secret"):
            self.assertNotIn(secret, text)
        actual = evidence.rows[0]["actual"]["http"]
        self.assertEqual(len(actual["headers"]["set-cookie"]), 2)
        self.assertIn("safe=visible", actual["headers"]["location"][0])

    def test_latest_client_transport_and_setup_capture_never_use_stale_response(self) -> None:
        evidence = S["Evidence"]()
        first = client(Stack([response(200, {"code": "old"})]))
        second = client(Stack([response(502, {"code": "fresh_failure"}), RuntimeError("token=transport-secret")]))
        def wrong_client() -> None:
            first.send("GET", "/first")
            S["assert_equal"](second.send("GET", "/second").status, 200)
        check(evidence, wrong_client)
        self.assertEqual(evidence.rows[-1]["actual"]["http"]["path"], "/second")
        check(evidence, lambda: second.send("GET", "/transport"))
        actual = evidence.rows[-1]["actual"]["http"]
        self.assertIsNone(actual["status"])
        self.assertEqual(actual["path"], "/transport")
        self.assertNotIn("transport-secret", json.dumps(evidence.rows))
        evidence.begin()
        first.stack = Stack([response(401, {"code": "setup_failure"})])
        runner = runpy.run_path(str(HERE / "run.py"))
        try:
            first.request("GET", "/setup", 200, "setup")
        except Exception as error:
            with contextlib.redirect_stdout(io.StringIO()):
                evidence.check("setup", "200", lambda: runner["fail"](error), "setup", "setup", observations=evidence.observations())
        self.assertEqual(evidence.rows[-1]["actual"]["http"]["path"], "/setup")
        evidence.begin()
        check(evidence, lambda: S["assert_equal"]("bad", "good"))
        self.assertIsNone(evidence.rows[-1]["actual"]["http"]["status"])

    def test_failure_before_cleanup_keeps_failing_call_in_actual(self) -> None:
        evidence = S["Evidence"]()
        actor = client(Stack([response(403, {"code": "failure"}), response(200, {"code": "cleanup"})]))
        def fail_then_cleanup() -> None:
            try:
                S["assert_equal"](actor.send("PATCH", "/failure").status, 200)
            finally:
                actor.send("GET", "/cleanup")
        check(evidence, fail_then_cleanup)
        self.assertEqual(evidence.rows[-1]["actual"]["http"]["path"], "/failure")

    def test_rotation_norm_failure_is_difference_with_safe_http_facts(self) -> None:
        stack = SessionStack(True)
        actor = client(stack)
        actor.cookie, actor.csrf = "__Host-mlk_session=actor-cookie", "actor-csrf"
        evidence, stdout = S["Evidence"](), io.StringIO()
        with contextlib.redirect_stdout(stdout):
            A["repeated_login"]({"users": {"outsider": actor}}, evidence, S)
        row = evidence.rows[0]
        self.assertEqual(row["classification"], "difference")
        self.assertEqual(row["actual"]["http"]["status"], 200)
        self.assertEqual(set(row["actual"]["http"]["headers"]), {"cache-control", "location", "content-type", "set-cookie"})
        self.assertIn("ADR-0003 §4", stdout.getvalue())
        self.assertNotIn("OPEN 1-18", stdout.getvalue())
        self.assertNotIn("actor-cookie", stdout.getvalue())
        self.assertNotIn("actor-csrf", stdout.getvalue())
        self.assertEqual(evidence.rows[1]["classification"], "pass")

    def test_generic_needs_verdict_without_quotes_and_public_fuzz_tokens(self) -> None:
        evidence = S["Evidence"]()
        check(evidence, lambda: S["needs_verdict"]("future contract interpretation"))
        self.assertEqual(evidence.rows[-1]["classification"], "difference")
        actor = client(Stack([response(403, {"code": "csrf_invalid"})]))
        def fail() -> None:
            S["assert_equal"](actor.send("PATCH", "/api/me", {}, {"X-CSRF-Token": "invalid"}).status, 200)
        check(evidence, fail)
        self.assertIn("csrf_invalid", evidence.rows[-1]["actual"]["http"]["body_excerpt"])

    def test_request_and_transport_failures_keep_actual_http_and_cleanup_in_trace(self) -> None:
        bad_replies = ((response(403, {"code": "denied"}), 200),
                       (RuntimeError("transport failure"), 200),
                       (S["Response"](200, {}, {}, b"{}"), 200),
                       (response(403, {"code": "denied"}), 403),
                       (response(403, {"code": "denied", "request_id": "wrong"}), 403))
        for bad, expected in bad_replies:
            with self.subTest(bad=bad):
                actor = client(Stack([bad, response(200, {"code": "cleanup"})]))
                evidence = S["Evidence"]()
                def fail_then_cleanup() -> None:
                    try:
                        actor.request("PATCH", "/failure", expected, "fixtureMutation")
                    finally:
                        actor.request("GET", "/cleanup", 200, "fixtureCleanup")
                check(evidence, fail_then_cleanup)
                actual = evidence.rows[-1]["actual"]
                self.assertEqual(actual["http"]["path"], "/failure")
                self.assertEqual(actual["http"]["status"], None if isinstance(bad, Exception) else bad.status)
                self.assertEqual([item["path"] for item in actual["trace"]], ["/failure", "/cleanup"])

    def test_needs_verdict_validates_fact_and_quotes_at_both_boundaries(self) -> None:
        for fact, quotes in (("", ("quote",)), ("  ", ("quote",)), ("fact", ()), ("fact", ("",)), ("fact", ("  ",))):
            for factory in (S["needs_verdict"], S["NeedsVerdict"]):
                with self.subTest(fact=fact, quotes=quotes, factory=factory):
                    evidence = S["Evidence"]()
                    check(evidence, lambda: factory(fact, quotes))
                    self.assertEqual(evidence.rows[-1]["classification"], "difference")
                    self.assertEqual(evidence.rows[-1]["candidate_finding"]["kind"], "harness-or-environment")
        evidence = S["Evidence"]()
        check(evidence, lambda: S["needs_verdict"]("Future observed fact", ("Future contract quote",)))
        self.assertEqual(evidence.rows[-1]["classification"], "needs-verdict")
        self.assertEqual(evidence.rows[-1]["actual"]["contract_quotes"], ["Future contract quote"])

    def test_registered_nonsecret_run_marker_survives_json_and_stdout_but_secrets_win(self) -> None:
        marker = "gate_private_b_1794650200123456789"
        redactor = S["REDACTOR"]
        redactor.remember_fixture_markers([marker])
        actor = client(Stack([response(403, {"code": "denied", "keys": [marker]})]))
        evidence, stdout = S["Evidence"](), io.StringIO()
        def fail() -> None:
            actor.request("GET", "/foreign", 200, "listForeign")
        with contextlib.redirect_stdout(stdout):
            evidence.check("marker", "no foreign markers", fail, "fixture", "GET /foreign")
        with tempfile.TemporaryDirectory(dir=HERE) as temporary:
            evidence.write(Path(temporary), {"deferred": []})
            document = (Path(temporary) / "http-results.json").read_text()
        self.assertIn(marker, document)
        self.assertIn(marker, stdout.getvalue())
        redactor.remember(marker, "secret")
        self.assertNotIn(marker, redactor.text(marker))
        unknown = "mlk_prod_sk_abcdefghijklmnopqrstuvwxyz0123456789"
        with self.assertRaises(ValueError):
            redactor.remember_fixture_markers([unknown])
        self.assertNotIn(unknown, redactor.text(unknown))

    def test_failure_before_any_http_has_null_actual_but_keeps_cleanup_trace(self) -> None:
        evidence = S["Evidence"]()
        actor = client(Stack([response()]))
        def fail_then_cleanup() -> None:
            try:
                S["assert_equal"]("wrong", "right")
            finally:
                actor.send("GET", "/cleanup")
        check(evidence, fail_then_cleanup)
        actual = evidence.rows[-1]["actual"]
        self.assertIsNone(actual["http"]["status"])
        self.assertEqual([item["path"] for item in actual["trace"]], ["/cleanup"])

    def test_wrapped_failure_preserves_failing_call_and_entire_cleanup_trace(self) -> None:
        evidence = S["Evidence"]()
        actor = client(Stack([RuntimeError("transport failure"), response()]))
        def wrapped() -> None:
            try:
                try:
                    actor.request("PATCH", "/failure", 200, "fixtureMutation")
                finally:
                    actor.send("GET", "/cleanup")
            except Exception as error:
                raise RuntimeError("outer phase failed") from error
        check(evidence, wrapped)
        actual = evidence.rows[-1]["actual"]
        self.assertEqual(actual["http"]["path"], "/failure")
        self.assertIsNone(actual["http"]["status"])
        self.assertEqual([item["path"] for item in actual["trace"]], ["/failure", "/cleanup"])

    def test_request_budget_failure_before_http_keeps_null_actual_after_cleanup(self) -> None:
        evidence = S["Evidence"]()
        stack = Stack([response()])
        stack.password_attempts = 10
        actor = client(stack)
        def fail_then_cleanup() -> None:
            try:
                actor.request("POST", "/api/auth/login", 200, "login")
            finally:
                actor.send("GET", "/cleanup")
        check(evidence, fail_then_cleanup)
        actual = evidence.rows[-1]["actual"]
        self.assertIsNone(actual["http"]["status"])
        self.assertEqual([item["path"] for item in actual["trace"]], ["/cleanup"])


if __name__ == "__main__":
    unittest.main()
