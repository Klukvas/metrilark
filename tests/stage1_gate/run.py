#!/usr/bin/env python3
"""Prepared stage 1 HTTP checks; execution results never issue a stage verdict.

Only use against scripts/dev/live_stack.py's disposable owned stack. This suite
creates fixture records and changes their lifecycle/membership. It starts no
services, installs no dependencies, and never uses production credentials.
"""
from __future__ import annotations

import argparse
import json
import runpy
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent


def module(name: str) -> dict[str, Any]:
    return runpy.run_path(str(HERE / (name + ".py")))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir", type=Path)
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    inventory = module("inventory")["generate"]()
    checked = json.loads((HERE / "inventory.json").read_text())
    if inventory != checked:
        parser.error("generated inventory drift; run inventory.py first")
    scenarios = module("scenarios")
    coverage = scenarios["coverage"](inventory)
    if args.list:
        print(json.dumps({"operations": coverage, "additional": ["a.child-lifecycle", "a.not_member-matrix", "b.repeated-login-active-session", "b.previous-session-csrf", "c.deletion.authz_version",
            "c.exemption", "d.downgrade", "d.revoke", "e.session-cache", "e.ssr", "f.control-plane",
            "flags.trial-first-org", "flags.pending", "invitation.display-vectors", "invitation.roles", "invitation.token-supersession", "audit.settings-update",
            "audit.roles-isolation", "body.overflow", "body.ingestEvents.deferred", "mail.confirm-email", "mail.recover", "mail.invite", "mail.confirm-email-change"],
            "features": inventory["features"], "stage_verdict": None}, indent=2))
        return 0
    if not args.state_dir or not args.output_dir:
        parser.error("--state-dir and --output-dir are required for execution")
    support, fixtures, advanced = module("support"), module("fixtures"), module("advanced")
    current_user, invitation_display = module("current_user"), module("invitation_display")
    invitation_supersession = module("invitation_supersession")
    settings_audit, request_bodies, mail_pages = module("settings_audit"), module("request_bodies"), module("mail_pages")
    evidence = support["Evidence"]()
    evidence.begin()
    try:
        stack = support["Stack"](args.state_dir)
        fixture = fixtures["make"](stack, support)
        # After the paid fixture (its checkout needs the provider outbox), before the first snapshot.
        stack.pause_billing_timers()
        reverse = {**fixture, "a": fixture["b"], "b": fixture["a"], "label": "B",
                   "users": {**fixture["users"], "owner": fixture["users"]["bowner"],
                             "admin": fixture["users"]["badmin"], "viewer": fixture["users"]["bviewer"]}}
        for phase, action in [
            ("flags.trial-first-org", lambda: current_user["trial"](fixture, evidence, support)),
            ("flags.pending", lambda: current_user["pending"](stack, fixture, evidence, support)),
            ("invitation.display-vectors", lambda: invitation_display["run"](stack, inventory, fixture, evidence, support, scenarios)),
            ("invitation.token-supersession", lambda: invitation_supersession["run"](stack, fixture, evidence, support)),
            ("audit.settings-update", lambda: settings_audit["run"](stack, inventory, fixture, evidence, support, scenarios)),
            ("body.overflow", lambda: request_bodies["run"](stack, inventory, fixture, evidence, support, fixtures)),
            ("a.isolation", lambda: scenarios["isolation"](stack, inventory, fixture, evidence, support, fixtures)),
            ("a.isolation.reverse", lambda: scenarios["isolation"](stack, inventory, reverse, evidence, support, fixtures)),
            ("a.not_member-matrix", lambda: scenarios["not_member_matrix"](stack, inventory, fixture, evidence, support, fixtures)),
            ("a.session-id", lambda: advanced["session_idor"](inventory, fixture, evidence, support, scenarios)),
            ("a.child-lifecycle", lambda: advanced["child_lifecycle"](stack, inventory, fixture, evidence, support, fixtures, scenarios)),
            ("a.deleted-organization", lambda: advanced["deleted_organization"](stack, inventory, fixture, evidence, support, fixtures, scenarios)),
            ("b.csrf", lambda: scenarios["csrf"](inventory, fixture, evidence, support, fixtures)),
            ("b.safe_reads", lambda: scenarios["safe_reads"](stack, inventory, fixture, evidence, support, fixtures)),
            ("a.terminal-children", lambda: advanced["terminal_children"](stack, inventory, fixture, evidence, support, scenarios)),
            ("c.freeze", lambda: scenarios["freeze"](stack, inventory, fixture, evidence, support, fixtures)),
            ("d.revocation", lambda: advanced["revocation"](stack, fixture, evidence, support)),
            ("e.session-ssr", lambda: advanced["session_and_ssr"](stack, inventory, fixture, evidence, support)),
            ("f.control-plane", lambda: advanced["control_plane"](stack, fixture, evidence, support)),
            ("mail.valid-token-safe-reads", lambda: mail_pages["run"](stack, fixture, evidence, support)),
        ]:
            print(f"WIP | role=developer | phase=verify | action={phase}", flush=True)
            evidence.begin()
            try:
                support["refresh_sessions"](fixture)
                action()
            except Exception as error:
                evidence.check(phase + ".execution-error", "phase can execute its concrete checks", lambda: fail(error),
                               "tests/stage1_gate", f"run.py phase {phase}", candidate="harness-or-environment", observations=evidence.observations())
                break  # Fixture/setup/cleanup errors invalidate later dependent phases.
    except Exception as error:
        evidence.check("setup", "owned live-stack fixture available", lambda: fail(error), "live_stack stack.env / fixture setup",
                       "start disposable live_stack then run.py with its --state-dir", candidate="harness-or-environment", observations=evidence.observations())
    return evidence.write(args.output_dir, inventory)


def fail(error: Exception) -> None:
    wrapped = RuntimeError(f"{type(error).__name__}: {error}")
    wrapped.http_observations = getattr(error, "http_observations", None)
    raise wrapped from error


if __name__ == "__main__":
    raise SystemExit(main())
