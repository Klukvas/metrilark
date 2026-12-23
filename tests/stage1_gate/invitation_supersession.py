"""HTTP proof that a second letter replaces a still-pending invitation token."""
from __future__ import annotations

import time
import uuid
from typing import Any


def run(stack: Any, fixture: dict[str, Any], evidence: Any, support: dict[str, Any]) -> None:
    owner = fixture["users"]["owner"]

    def probe() -> str:
        # A has ten letters already planned. This second owned org uses 2/10
        # letters, 2/3 org creations, and a fresh address's 2/3 hourly letters.
        suffix = time.time_ns()
        org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": f"Gate token replacement {suffix}"})["id"]
        path = f"/api/v1/orgs/{org}/invitations"
        address = f"gate-supersession-{suffix}@bücher.de"
        before = owner.mail_checkpoint()
        created = owner.request("POST", path, 201, "createInvitation", {"email": address, "role": "viewer"})
        canonical = f"gate-supersession-{suffix}@xn--bcher-kva.de"
        assert created["email"] == canonical, "U-label invitation must use canonical A-label domain"
        first = owner.token(canonical, "/invite", after=before)

        def pending() -> None:
            items = owner.request("GET", path, 200, "listInvitations")["items"]
            assert len(items) == 1 and items[0]["id"] == created["id"] and items[0]["state"] == "pending", "replacement must keep the original invitation pending"

        def valid(token: str) -> None:
            found = owner.request("POST", "/api/auth/invitations/lookup", 200, "lookupInvitation", {"token": token})
            assert found["email"] == canonical, "live invitation lookup belongs to a different canonical address"

        valid(first)
        pending()
        duplicate = owner.request("POST", path, 409, "createInvitation", {"email": canonical, "role": "viewer"})
        assert duplicate["code"] == "already_exists", "canonical duplicate must retain the pending invitation"
        resend = path + "/" + created["id"] + "/resend"
        limited = owner.request("POST", resend, 429, "resendInvitation")
        assert limited["code"] == "rate_limited" and limited.get("scope") == "invitation", "fresh-letter resend must hit only the invitation interval"
        valid(first)
        pending()
        stack.wait_outbox_quiet()
        invitation = fixture["uid"](created["id"])
        outbox = stack.sql(f"SELECT id FROM public.notification_outbox WHERE invitation_id='{invitation}' AND kind='invitation' AND state='sent';")
        outbox = str(uuid.UUID(outbox))
        # SEEDED clock only: age this actual first sent letter, preserving
        # sent_at, tokens, invitation state and every other rate-budget row.
        stack.sql(f"UPDATE public.notification_outbox SET created_at=now()-interval '61 minutes' WHERE id='{outbox}' AND invitation_id='{invitation}' AND kind='invitation' AND state='sent';")
        aged = stack.sql(f"SELECT count(*) FROM public.notification_outbox WHERE id='{outbox}' AND invitation_id='{invitation}' AND kind='invitation' AND state='sent' AND created_at<=now()-interval '61 minutes';")
        assert aged == "1", "SEEDED clock must age exactly the first sent invitation letter"
        # Same predicate as tenancy/invitation_budget.rs::resend_interval:
        # kind and sent_at do not filter its current one-hour budget.
        recent = stack.sql(f"SELECT count(*) FROM public.notification_outbox WHERE invitation_id='{invitation}' AND created_at>now()-interval '1 hour' AND state NOT IN ('cancelled','failed');")
        assert recent == "0", "SEEDED clock must clear this invitation's actual hourly resend window"
        before = owner.mail_checkpoint()
        repeated = owner.request("POST", resend, 202, "resendInvitation")
        assert repeated["id"] == created["id"] and repeated["state"] == "pending", "second letter must retain the same pending invitation"
        second = owner.token(canonical, "/invite", after=before)
        assert second != first, "second actual letter must contain a fresh token"
        invalid = owner.request("POST", "/api/auth/invitations/lookup", 422, "lookupInvitation", {"token": first})
        assert invalid["code"] == "token_invalid", "previous letter token must be invalid after replacement delivery"
        valid(second)
        pending()
        return "First actual letter lookup200 and pending; canonical duplicate409; resend429 scope=invitation leaves first200; SEEDED first-outbox created_at verified and actual hourly count0; second actual letter202 delivered; first422 token_invalid, second200, original still pending"

    evidence.check("invitation.token-supersession", "second letter for the same org/canonical email replaces first token while invitation remains pending",
                   probe, "ADR-0003 §8–9; OpenAPI createInvitation/resendInvitation/lookupInvitation",
                   "dedicated owned org/fresh address; real first letter+lookup; canonical duplicate409; resend429 scope=invitation; SEEDED only first sent outbox created_at -61min/readback1/hourly count0; resend202/new Mailpit ID; first422/second200")
