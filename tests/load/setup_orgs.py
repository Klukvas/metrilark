"""The load organizations of `run.py setup`, created within the API's own limits.

Limits on the way, in setup order (numbers from the code):

- POST /api/auth/register: 5 in a sliding hour per network prefix (/24 for
  IPv4), shared with every mail-sending request (crates/identity/src/rate.rs:186-193,
  take_window at :315). The stand bootstrap spends one for the demo owner.
  429 `rate_limited`, Retry-After until the oldest request leaves the hour.
- POST /api/auth/register/confirm: a one-time token, no limiter.
- POST /api/auth/login (only when setup continues): 10 in 10 min and 50 an hour
  per prefix (rate.rs:174-175).
- POST /api/v1/orgs: 3 creations in 24 h per user, 10 owned per user
  (crates/storage/src/tenancy/orgs.rs:18-20, 247-264); 429 `scope: user` with a
  Retry-After of up to a day, 409 `limit_exceeded` at ten.
- POST .../subscription/checkout: 10 payment mutations in a sliding hour per
  organization (crates/billing/src/limits.rs:8,12; checkout.rs step 5): one here.
- The fake provider's pay page and webhooks, GET subscription and environments:
  no limiter.
- POST .../projects: 100 in 31 days per organization
  (crates/storage/src/projects/project.rs:189-210).

Each paid organization follows the customer's path: organization, then its
projects (the first one starts the trial of a user's first organization), then
the payment, an upgrade during the trial whose paid limits apply at once
(crates/billing/src/dates.rs:27-35). Paying before the first project breaks
the trial trigger (product defect, docs/backlog/stage-5.md 5-03).

So each owner creates at most three organizations: setup registers its own
owners (one per three organizations, plus a fresh one for the trial abuse
organization, whose first organization is the only one with a trial) and never
uses the demo owner. Any other 429 is honoured: setup waits its Retry-After,
at most WAIT_BUDGET_S over the whole setup, then stops and says when to rerun.
Every owner, organization and site is recorded as soon as it exists, so a
second setup continues where the first stopped. A setup that stopped between
creating an organization and recording it is caught by the server, not the
file: before each creation setup lists the owner's organizations
(GET /api/v1/orgs), takes back the one it was creating, counts the owner's real
creations, and gives the trial abuse organization only an owner with none.
"""
from __future__ import annotations

import secrets
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any

RATE_LIMITED = 429
OWNER_CREATIONS = 3  # orgs.rs:19
WAIT_BUDGET_S = 3600.0  # one registration hour: the longest Retry-After setup can meet but the daily one
PROGRESS_EVERY_S = 60.0
OWNER_ATTEMPTS = 3
ABUSE_DOMAIN = "abuse.load.example"


def utc(epoch: float) -> str:
    return time.strftime("%H:%M:%SZ", time.gmtime(epoch))


def retry_seconds(header: str | None, step: str) -> int:
    try:
        seconds = int(header or "")
    except ValueError:
        seconds = 0
    if seconds < 1:
        raise RuntimeError(f"{step}: HTTP 429 without a usable Retry-After ({header!r})")
    return seconds


def attempt(api: Any, method: str, path: str, expected: int, body: Any = None,
            extra: dict[str, str] | None = None) -> tuple[bool, Any]:
    """One call: (True, None) when this very call was answered 429, else (False, payload).

    The client keeps the status of its last answer; it is cleared first, so a
    failure before an answer cannot pass for the 429 of an earlier call."""
    api.status, api.retry_after = 0, None
    try:
        return False, api.call(method, path, expected, body, extra)
    except RuntimeError:
        if api.status != RATE_LIMITED:
            raise
        return True, None


def organizations_of(api: Any) -> list[dict[str, Any]]:
    """listOrganizations: every organization the signed-in user belongs to."""
    listing = api.call("GET", "/api/v1/orgs", 200)
    items = listing.get("items") if isinstance(listing, dict) else None
    if not isinstance(items, list) or not all(isinstance(item, dict) for item in items):
        raise RuntimeError("GET /api/v1/orgs returned no list of organizations")
    return items


@dataclass
class Pacer:
    """Repeats a call after its 429's Retry-After, within one wait budget for the whole setup."""
    say: Callable[[str], None]
    clock: Callable[[], float] = time.time
    sleep: Callable[[float], None] = time.sleep
    budget_s: float = WAIT_BUDGET_S
    spent_s: float = 0.0

    def call(self, api: Any, step: str, method: str, path: str, expected: int,
             body: Any = None, extra: dict[str, str] | None = None) -> Any:
        while True:
            limited, payload = attempt(api, method, path, expected, body, extra)
            if not limited:
                return payload
            self.wait(step, retry_seconds(api.retry_after, step))

    def wait(self, step: str, seconds: int) -> None:
        left = self.budget_s - self.spent_s
        resume_at = utc(self.clock() + seconds)
        if seconds > left:
            raise RuntimeError(f"{step}: HTTP 429, Retry-After {seconds} s is more than the {left:.0f} s left of "
                               f"the {self.budget_s:.0f} s wait budget; run setup again after {resume_at} "
                               f"(it continues where it stopped)")
        self.say(f"{step}: HTTP 429 rate_limited, waiting {seconds} s (Retry-After) until {resume_at}")
        remaining = float(seconds)
        while remaining > 0:
            chunk = min(PROGRESS_EVERY_S, remaining)
            self.sleep(chunk)
            remaining -= chunk
            self.spent_s += chunk
            if remaining > 0:
                self.say(f"{step}: still waiting, {remaining:.0f} s left")


@dataclass(frozen=True)
class Stand:
    """What setup needs from the stand; offline tests pass fakes."""
    connect: Callable[[], Any]
    token: Callable[[str], str]
    pay: Callable[[Any, str], None]
    project: Callable[[Any, str, str, str], str]
    type_id: Callable[[Any, str], str]


@dataclass
class Builder:
    """Owns `progress` (owners with their passwords, organizations, sites) and saves it after each step."""
    progress: dict[str, Any]
    save: Callable[[dict[str, Any]], None]
    stand: Stand
    pacer: Pacer
    sessions: dict[int, Any] = field(default_factory=dict)

    def build(self, site_owners: list[int], site_domain: Callable[[int], str],
              clock: Callable[[], float] = time.time) -> dict[str, Any]:
        self.forget_unconfirmed()
        for index in range(self.progress["organizations_wanted"]):
            self.paid_organization(index, site_owners, site_domain)
        if "paid_at" not in self.progress:
            # After the last subscription is active: no upgrade happened later than this.
            self.progress["paid_at"] = clock()
            self.save(self.progress)
        self.abuse()
        return targets(self.progress)

    def forget_unconfirmed(self) -> None:
        """An owner whose registration did not finish is never reused: its letter may be gone."""
        owners = self.progress["owners"]
        if any(owner["state"] == "registering" for owner in owners):
            for owner in owners:
                if owner["state"] == "registering":
                    owner["state"] = "abandoned"
            self.save(self.progress)

    def paid_organization(self, index: int, site_owners: list[int], site_domain: Callable[[int], str]) -> None:
        """The customer's path: organization, its sites (the first one starts the trial), then the payment."""
        paid = self.progress.setdefault("paid", [])
        sites = self.progress.setdefault("sites", [])
        if index == len(paid):
            organization, owner = self.create_organization(f"Load {self.progress['run']} {index}")
            paid.append({"id": organization, "owner": owner, "paid": False})
            self.save(self.progress)
        entry = paid[index]
        recorded = {site["index"] for site in sites}
        missing = [site for site, owner in enumerate(site_owners) if owner == index and site not in recorded]
        if entry["paid"] and missing:
            raise RuntimeError(f"{entry['id']} was paid before its first project by an older setup: such an "
                               f"organization cannot create a project (product defect, docs/backlog/stage-5.md "
                               f"5-03); recreate the stand and run setup again")
        for site in missing:
            domain = site_domain(site)
            public_id = self.stand.project(self.session(entry["owner"]), entry["id"], f"Load site {site:02d}", domain)
            sites.append({"index": site, "organization": entry["id"], "domain": domain, "public_id": public_id})
            self.save(self.progress)
        if not entry["paid"]:
            # An upgrade during the trial: paid limits at once (dates::upgrade_start).
            self.stand.pay(self.session(entry["owner"]), entry["id"])
            entry["paid"] = True
            self.save(self.progress)

    def abuse(self) -> None:
        abuse = self.progress.setdefault("abuse", {})
        if "organization" not in abuse:
            # A new owner's first organization is the only one that gets a trial.
            organization, owner = self.create_organization(f"Load {self.progress['run']} abuse", fresh=True)
            abuse.update(organization=organization, owner=owner)
            self.save(self.progress)
        if "public_id" not in abuse:
            abuse["public_id"] = self.stand.project(self.session(abuse["owner"]), abuse["organization"],
                                                    "Load abuse", ABUSE_DOMAIN)
            self.save(self.progress)

    def create_organization(self, name: str, fresh: bool = False) -> tuple[str, int]:
        room = 1 if fresh else OWNER_CREATIONS
        for _ in range(OWNER_ATTEMPTS):
            owner = self.owner_with_room(room)
            api = self.session(owner)
            held = self.checked_against_server(owner, organizations_of(api))
            taken_back = [item for item in held if item.get("name") == name]
            if taken_back and (not fresh or len(held) == 1):
                self.pacer.say(f"owner {owner} already has {name}, created by a setup that stopped before "
                               f"recording it: using it")
                return self.stand.type_id(taken_back[0], "org"), owner
            if len(held) >= room:
                continue
            limited, payload = attempt(api, "POST", "/api/v1/orgs", 201, {"name": name})
            if limited:
                # Retry-After here is up to a day: a new owner, not a wait.
                self.pacer.say(f"owner {owner}: organization creations of the day are spent (HTTP 429, "
                               f"Retry-After {api.retry_after} s); the next one gets a new owner")
                self.progress["owners"][owner]["state"] = "full"
                self.save(self.progress)
                continue
            self.progress["owners"][owner]["created"] += 1
            self.save(self.progress)
            return self.stand.type_id(payload, "org"), owner
        raise RuntimeError(f"{name}: {OWNER_ATTEMPTS} owners in a row had no room for an organization "
                           f"(HTTP 429 or organizations the server already lists)")

    def checked_against_server(self, owner: int, held: list[dict[str, Any]]) -> list[dict[str, Any]]:
        """The server's count wins over the file: a crash right after a creation left it unrecorded."""
        record = self.progress["owners"][owner]
        if len(held) > record["created"]:
            self.pacer.say(f"owner {owner}: the server lists {len(held)} organizations, setup recorded "
                           f"{record['created']}; counting the server's")
            record["created"] = len(held)
            self.save(self.progress)
        return held

    def owner_with_room(self, room: int) -> int:
        for index, owner in enumerate(self.progress["owners"]):
            if owner["state"] == "ready" and owner["created"] < room:
                return index
        return self.register()

    def register(self) -> int:
        owners = self.progress["owners"]
        index = len(owners)
        email = f"load-{self.progress['run']}-owner{index}@example.test"
        owners.append({"email": email, "password": secrets.token_urlsafe(18), "created": 0, "state": "registering"})
        self.save(self.progress)
        api = self.stand.connect()
        self.pacer.call(api, f"register owner {index}", "POST", "/api/auth/register", 202, {"email": email})
        token = self.stand.token(email)
        api.call("POST", "/api/auth/register/confirm", 200, {"token": token, "password": owners[index]["password"]})
        if not api.cookie:
            raise RuntimeError(f"confirmRegistration of owner {index} did not open a session")
        owners[index]["state"] = "ready"
        self.save(self.progress)
        self.sessions[index] = api
        self.pacer.say(f"owner {index} registered ({email})")
        return index

    def session(self, index: int) -> Any:
        if index not in self.sessions:
            owner = self.progress["owners"][index]
            api = self.stand.connect()
            self.pacer.call(api, f"login owner {index}", "POST", "/api/auth/login", 200,
                            {"email": owner["email"], "password": owner["password"]})
            self.sessions[index] = api
        return self.sessions[index]


def new_progress(organizations: int, sites: int) -> dict[str, Any]:
    return {"run": secrets.token_hex(3), "organizations_wanted": organizations, "sites_wanted": sites, "owners": []}


def targets(progress: dict[str, Any]) -> dict[str, Any]:
    """targets.json: no owners and no passwords (a run copies it into its output)."""
    abuse = progress["abuse"]
    return {"run": progress["run"], "organizations": [entry["id"] for entry in progress["paid"]],
            "sites": sorted(progress["sites"], key=lambda site: site["index"]), "abuse_organization": abuse["organization"],
            "abuse_domain": ABUSE_DOMAIN, "abuse_public_id": abuse["public_id"],
            "paid_at": progress["paid_at"], "admitted": False}
