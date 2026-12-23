"""`run.py setup`: the drills' own site on the stand, written once to DIR/chaos/target.json (0600).

One paid organization of the demo owner with one project, created before the
payment as a customer would, and one backend key of its production environment,
used by every drill that sends server events. A drill with a cold path issues
its own fresh key per run (`issue_cold_key`): a key reused across runs would
still be in ingest's cache on the second run. The keys are test secrets of the
local stand; the warm one stays in the 0600 file, the cold one only in memory,
and neither reaches a report, a log line or the evidence directory.

Admission is waited for as the load setup waits (tests/load/admission.py): the
target is written (admitted: false) first, so an interrupted or timed-out setup
is continued by the next one with the same organization. The demo owner's trial
is spent, so this organization's first version is the paid one, in effect from
the current hour (dates::first_paid_start): admitted within 180 s.
"""
from __future__ import annotations

import importlib.util
import secrets
import sys
import time
from pathlib import Path
from types import ModuleType
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
CHAOS_DOMAIN = "chaos.example"
TARGET_FIELDS = ("organization", "project", "public_id", "domain", "backend_key")


def _shared(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


admission = _shared("metrilark_load_admission", ROOT / "tests/load/admission.py")


def target_path(state_dir: Path) -> Path:
    return state_dir / "chaos" / "target.json"


def setup_command(state_dir: Path) -> str:
    return f"python3 -I tests/chaos/run.py setup --state-dir {state_dir}"


def read_target(state_dir: Path, refused: type[Exception]) -> dict[str, Any]:
    path = target_path(state_dir)
    if not path.exists():
        raise refused(f"no drill target: run {setup_command(state_dir)}")
    target = admission.read_document(path, refused)
    absent = [key for key in TARGET_FIELDS if not target.get(key)]
    if absent:
        raise refused(f"{path} lacks {absent} (made by an older setup): remove it and run setup again")
    admission.check_admitted(target, path, setup_command(state_dir), refused)
    return target


def issue_key(api: Any, organization: str, project: str, name: str, password: str) -> str:
    """createBackendKey needs a fresh step-up (docs/contracts/api.openapi.yaml, x-step-up)."""
    api.call("POST", "/api/auth/reauth", 200, {"password": password})
    issued = api.call("POST", f"/api/v1/orgs/{organization}/projects/{project}/keys", 201,
                      {"environment": "production", "name": name})
    secret = issued.get("secret") if isinstance(issued, dict) else None
    if not isinstance(secret, str) or not secret:
        raise RuntimeError("createBackendKey returned no secret")
    return secret


def signed_in(stand: Any, stand_module: ModuleType) -> tuple[Any, str]:
    """The stand's demo owner, signed in through Caddy as the dashboard signs in."""
    dev = stand_module.dev
    services, bootstrap = stand.services, dev("bootstrap")
    values = dev("portfolio").stand_values(stand.state_dir)
    api = bootstrap.StandApi(dev("processes"), services["STAND_APP_HOST"], int(services["STAND_HTTPS_PORT"]))
    password = Path(values["METRILARK_LIVE_DEMO_PASSWORD_FILE"]).read_text()
    api.call("POST", "/api/auth/login", 200, {"email": values["METRILARK_LIVE_DEMO_EMAIL"], "password": password})
    return api, password


def issue_cold_key(api: Any, password: str, target: dict[str, Any]) -> str:
    """A key no earlier run has sent with, so ingest holds no record of it: issued by each run just
    before its fault, while the control plane still answers, and used only while the fault holds."""
    return issue_key(api, target["organization"], target["project"], f"chaos cold {secrets.token_hex(3)}",
                     password)


def create_target(stand: Any, stand_module: ModuleType) -> dict[str, Any]:
    """Everything but admission: the organization, its paid plan, the project and the warm key."""
    load_run, dev = stand_module.load_run(), stand_module.dev
    services, processes, bootstrap = stand.services, dev("processes"), dev("bootstrap")
    api, password = signed_in(stand, stand_module)
    # The load setup's pacer: a 429 is waited out for its Retry-After within one budget, and the
    # demo owner's daily organization limit (Retry-After up to a day) stops with when to rerun.
    pacer = load_run.setup_orgs.Pacer(say=lambda line: print(f"chaos setup: {line}"))
    organization = bootstrap.type_id(pacer.call(api, "drill organization", "POST", "/api/v1/orgs", 201,
                                                {"name": f"Chaos {secrets.token_hex(3)}"}), "org")
    # The customer's order: the project first, then the payment (the load setup's order, see
    # tests/load/setup_orgs.py); paying first breaks a trial organization's first project.
    project = bootstrap.type_id(pacer.call(api, "drill project", "POST", f"/api/v1/orgs/{organization}/projects", 201,
                                           {"name": "Chaos site", "timezone": "Etc/UTC", "domains": [CHAOS_DOMAIN]}),
                                "prj")
    environments = api.call("GET", f"/api/v1/orgs/{organization}/projects/{project}/environments", 200)
    public_id = bootstrap.production_public_id(environments)
    load_run.paid_upgrade(api, pacer, services, dev("services"), processes, organization)
    # Taken after the subscription is active, so the upgrade happened no later than this.
    paid_at = time.time()
    return {"organization": organization, "project": project, "public_id": public_id, "domain": CHAOS_DOMAIN,
            "backend_key": issue_key(api, organization, project, "chaos warm", password), "paid_at": paid_at,
            "admitted": False}


def setup(state_dir: Path, stand_module: ModuleType, refused: type[Exception]) -> int:
    stand = stand_module.Stand(state_dir)
    path = target_path(stand.state_dir)
    target = admission.pending(path, TARGET_FIELDS, refused)
    if target is None:
        target = create_target(stand, stand_module)
        path.parent.mkdir(mode=0o700, exist_ok=True)
        admission.save_private(path, target)
    else:
        print(f"chaos setup: continuing {target['organization']} from {path}, created by an earlier setup")
    load_run, dev = stand_module.load_run(), stand_module.dev
    client = load_run.billing_module().Stand(stand.services, dev("services"), dev("processes"))
    admitted_at = admission.wait_all(client.post_event, [target["public_id"]], target["paid_at"],
                                     say=lambda line: print(f"chaos setup: {line}"),
                                     counts=load_run.unavailable_counts(stand.services))
    admission.save_private(path, {**target, "admitted": True})
    print(f"chaos setup: site {target['domain']} of {target['organization']} admitted at "
          f"{admission.utc(admitted_at)}, with a backend key → {path}")
    return 0
