"""Owned Mailpit tokens stay valid across HTTP page reads; only explicit POST redeems."""
from __future__ import annotations

import base64
import hashlib
import re
import runpy
import time
from pathlib import Path
from typing import Any

ADVANCED = runpy.run_path(str(Path(__file__).with_name("advanced.py")))


def valid_token(stack: Any, token: str, kind: str, support: dict[str, Any]) -> None:
    digest = hashlib.sha256(base64.urlsafe_b64decode(token + "=")).hexdigest()
    assert kind in {"registration", "recovery", "email_change", "invitation"}
    actual = stack.sql(f"""SELECT count(*) FROM public.one_time_token t
      WHERE token_hash=decode('{digest}','hex') AND kind='{kind}' AND consumed_at IS NULL AND expires_at>now()
      AND (kind<>'email_change' OR email_change_seq=(SELECT email_change_seq FROM public.\"user\" WHERE id=t.user_id));""")
    support["assert_equal"](actual, "1", "owned Mailpit token must still be valid")


def safe_reads(stack: Any, client: Any, page: str, token: str, kind: str, support: dict[str, Any]) -> Any:
    support["REDACTOR"].remember({"token": token})
    stack.wait_outbox_quiet()
    valid_token(stack, token, kind, support)
    before = stack.snapshot()
    representation_facts = []
    for variant, headers in ADVANCED["next_request_variants"]():
        # Fragments are browser-local: next_response removes #t before sending.
        result = support["next_response"](client, page + "#t=" + token, headers)
        support["assert_equal"](result.status, 200, f"owned mail page {variant}")
        ADVANCED["validate_next_headers"](result, variant == "ssr", support)
        assert token.encode() not in result.raw, "mail token appeared in SSR/RSC/prefetch body"
        assert "#" not in result.request_path and token not in result.request_path, "fragment sent to server"
        support["assert_equal"](stack.snapshot(), before, "no-click mail page changed token/account/outbox/domain state")
        valid_token(stack, token, kind, support)
        if variant != "ssr" and result.headers.get("referrer-policy") != "no-referrer":
            representation_facts.append(f"{variant} Referrer-Policy={result.headers.get('referrer-policy', '[absent]')}; content-type={result.headers.get('content-type', '[absent]')}")
    if representation_facts:
        return support["needs_verdict"](
            f"{page}: " + "; ".join(representation_facts) + "; all no-click snapshots and live-token checks passed",
            ('ADR-0003 §9: «Referrer-Policy: no-referrer на этих страницах»',
             'ADR-0010 §5: «Политика HTML-страниц» и «Страницы с токенами в фрагменте ... получают no-referrer от Next в proxy.ts»',
             'frontend/src/proxy.ts matcher excludes Next-Router-Prefetch/Purpose: prefetch; config/caddy/Caddyfile supplies same-origin when upstream omits Referrer-Policy. Applying HTML policy to RSC/prefetch representations requires a verdict.'))
    return None


def proof_result(message: str, representation: Any, support: dict[str, Any]) -> Any:
    if isinstance(representation, support["NeedsVerdict"]):
        return support["needs_verdict"](representation.fact + "; " + message, representation.contract)
    return message


def validate_rotation(actor: Any, previous_cookie: str, previous_id: str, confirmation: Any,
                      replacement: dict[str, Any], support: dict[str, Any]) -> None:
    cookies = support["headers_all"](confirmation, "set-cookie")
    session_cookies = [value for value in cookies if re.match(r"(?i)^\s*__Host-mlk_session\s*=", value)]
    assert len(session_cookies) == 1, "email confirmation requires exactly one session Set-Cookie"
    parts = [part.strip() for part in session_cookies[0].split(";")]
    assert re.fullmatch(r"__Host-mlk_session=[A-Za-z0-9_-]{43}", parts[0]), "replacement session cookie grammar differs"
    attributes = parts[1:]
    assert all(item in attributes for item in ("Secure", "HttpOnly", "SameSite=Lax", "Path=/")), "replacement session cookie attributes differ"
    assert len(attributes) == 5 and any(re.fullmatch(r"Max-Age=[1-9]\d*", item) for item in attributes), "replacement cookie must be host-only with a positive lifetime"
    assert actor.cookie == parts[0], "fixture did not adopt replacement session cookie"
    assert actor.cookie != previous_cookie, "email confirmation did not rotate session cookie"
    assert replacement["session"]["id"] != previous_id, "email confirmation did not rotate public session id"


def run(stack: Any, fixture: dict[str, Any], evidence: Any, support: dict[str, Any]) -> None:
    anonymous = support["Client"](stack)
    email = f"gate-unconfirmed-{time.time_ns()}@example.test"
    support["REDACTOR"].remember({"email": email})

    def registration() -> Any:
        anonymous.request("POST", "/api/auth/register", 202, "register", {"email": email}, authenticated=False)
        token = anonymous.token(email, "/confirm-email")
        representation = safe_reads(stack, anonymous, "/confirm-email", token, "registration", support)
        result = anonymous.request("POST", "/api/auth/register/confirm", 200, "confirmRegistration",
                                   {"token": token, "password": support["PASSWORD"]}, authenticated=False)
        support["assert_equal"](result["user"]["email"], email, "explicit owned registration proof")
        return proof_result("Valid owned registration token survived three no-click reads; explicit confirmation POST succeeded afterwards", representation, support)

    evidence.check("mail.confirm-email", "real valid Mailpit token; private,no-store/no-referrer; SSR/RSC/prefetch unchanged; explicit POST200",
                   registration, "ADR-0003 §9; /confirm-email", "HTTP register → Mailpit → no-click GET/RSC/prefetch → explicit confirm POST")

    def recovery() -> Any:
        actor = fixture["users"]["admin"]
        client = support["Client"](stack)
        client.request("POST", "/api/auth/recovery", 202, "requestRecovery", {"email": actor.email}, authenticated=False)
        token = client.token(actor.email, "/recover")
        representation = safe_reads(stack, client, "/recover", token, "recovery", support)
        result = client.request("POST", "/api/auth/recovery/confirm", 200, "confirmRecovery",
                                {"token": token, "password": support["PASSWORD"]}, authenticated=False)
        support["assert_equal"](result["user"]["id"], actor.user_id, "explicit owned recovery proof")
        # Recovery revokes previous sessions. Keep the fixture actor on the
        # replacement session so later checks never inherit a stale credential.
        actor.cookie, actor.csrf = client.cookie, client.csrf
        support["assert_equal"](actor.request("GET", "/api/session", 200, "getSession")["user"]["id"],
                                actor.user_id, "recovered fixture session remains usable")
        return proof_result("Valid owned recovery token survived three no-click reads; explicit recovery POST succeeded afterwards (last phase, disposable actor)", representation, support)

    evidence.check("mail.recover", "real valid Mailpit token; private,no-store/no-referrer; SSR/RSC/prefetch unchanged; explicit POST200",
                   recovery, "ADR-0003 §9; /recover", "HTTP recovery existing actor → Mailpit → no-click reads → explicit recovery POST")

    def invitation() -> Any:
        owner, recipient = fixture["users"]["owner"], fixture["users"]["bviewer"]
        owner.request("POST", f"/api/v1/orgs/{fixture['a']['org_id']}/invitations", 201, "createInvitation",
                      {"email": recipient.email, "role": "viewer"})
        token = recipient.token(recipient.email, "/invite")
        client = support["Client"](stack)
        representation = safe_reads(stack, client, "/invite", token, "invitation", support)
        found = client.request("POST", "/api/auth/invitations/lookup", 200, "lookupInvitation", {"token": token}, authenticated=False)
        support["assert_equal"](found["email"], recipient.email, "owned invite lookup remains valid")
        result = recipient.request("POST", "/api/auth/invitations/accept", 200, "acceptInvitation", {"token": token})
        support["assert_equal"](result["user"]["id"], recipient.user_id, "explicit owned invitation acceptance")
        return proof_result("Valid owned invitation token survived three no-click reads; lookup200 and explicit signed-in accept200 succeeded afterwards", representation, support)

    evidence.check("mail.invite", "real valid Mailpit token; private,no-store/no-referrer; SSR/RSC/prefetch unchanged; explicit accept200",
                   invitation, "ADR-0003 §9; /invite", "HTTP invite owned B viewer → Mailpit → no-click reads → lookup → explicit accept POST")

    def email_change() -> Any:
        actor = fixture["users"]["bviewer"]
        actor.seed_stepup()  # Explicit setup only; freshness challenge tested by d.
        address = f"gate-mailchange-{time.time_ns()}@example.test"
        support["REDACTOR"].remember({"email": address})
        actor.request("POST", "/api/me/email", 202, "requestEmailChange", {"email": address})
        token = actor.token(address, "/confirm-email-change")
        client = support["Client"](stack)
        representation = safe_reads(stack, client, "/confirm-email-change", token, "email_change", support)
        previous = actor.request("GET", "/api/session", 200, "getSession")
        previous_cookie, previous_id = actor.cookie, previous["session"]["id"]
        actor.request("POST", "/api/auth/email/confirm", 204, "confirmEmailChange", {"token": token})
        confirmation = actor.last_response
        assert not confirmation.raw, "confirmEmailChange204 must have empty body"
        actor.email = address
        result = actor.request("GET", "/api/session", 200, "getSession")
        validate_rotation(actor, previous_cookie, previous_id, confirmation, result, support)
        support["assert_equal"]((result["user"]["id"], result["user"]["email"], result["user"]["email_change_pending"]),
                                (actor.user_id, address, False), "explicit owned email-change confirmation")
        return proof_result("Valid owned email-change token survived three no-click reads; explicit confirmation POST204 rotated cookie/public session id, changed own email and cleared pending afterwards", representation, support)

    evidence.check("mail.confirm-email-change", "real valid Mailpit token; private,no-store/no-referrer; SSR/RSC/prefetch unchanged; explicit POST204",
                   email_change, "ADR-0003 §9; /confirm-email-change", "HTTP request change → Mailpit → no-click reads → explicit confirm POST")
