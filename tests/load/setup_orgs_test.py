"""Offline tests of setup's organization creation against a fake API with the product's limiters."""
from __future__ import annotations

import copy
import importlib.util
import json
import sys
import unittest
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


setup_orgs = load("metrilark_load_setup_orgs", HERE / "setup_orgs.py")
traffic = load("metrilark_load_traffic", HERE / "traffic.py")

DAY_S = 86_400
REGISTRATIONS_PER_HOUR = 5  # rate.rs:193
STEPS = {"register": "/api/auth/register", "login": "/api/auth/login",
         "checkout": "/subscription/checkout", "projects": "/projects"}


class Crash(Exception):
    """A setup killed half-way."""


class FakeApi:
    def __init__(self, server: "FakeServer") -> None:
        self.server = server
        self.status, self.retry_after, self.cookie, self.user = 0, None, "", None

    def call(self, method: str, path: str, expected: int, body: Any = None, extra: Any = None) -> Any:
        status, payload, retry = self.server.answer(self, method, path, body or {})
        self.status, self.retry_after = status, retry
        if status != expected:
            raise RuntimeError(f"{method} {path}: HTTP {status}, expected {expected}")
        return payload


class FakeServer:
    """Per-prefix registrations per hour, three creations a day per user, and injected 429s."""

    def __init__(self) -> None:
        self.registrations = 1  # the stand bootstrap's demo owner
        self.letters: dict[str, str] = {}
        self.users: dict[str, dict[str, Any]] = {}
        self.organizations: dict[str, dict[str, Any]] = {}
        self.paid: set[str] = set()
        self.projects = 0
        self.refuse: dict[str, list[int]] = {}
        self.crash_on_pay: str | None = None
        self.crash_on_project: int | None = None
        self.crash_after_creating: str | None = None
        self.events: list[tuple[str, str]] = []

    def injected(self, path: str) -> int | None:
        for step, suffix in STEPS.items():
            if path.endswith(suffix) and self.refuse.get(step):
                return self.refuse[step].pop(0)
        return None

    def answer(self, api: FakeApi, method: str, path: str, body: dict[str, Any]) -> tuple[int, Any, str | None]:
        retry = self.injected(path)
        if retry is not None:
            return 429, {"code": "rate_limited"}, str(retry)
        if path == "/api/auth/register":
            if self.registrations >= REGISTRATIONS_PER_HOUR:
                return 429, {"code": "rate_limited"}, "1800"
            self.registrations += 1
            self.letters[body["email"]] = f"token-{len(self.letters)}"
            return 202, None, None
        if path == "/api/auth/register/confirm":
            email = next(email for email, token in self.letters.items() if token == body["token"])
            self.users[email] = {"password": body["password"], "created": 0}
            api.user, api.cookie = email, "session"
            return 200, {"csrf_token": "c"}, None
        if path == "/api/auth/login":
            user = self.users.get(body["email"])
            if not user or user["password"] != body["password"]:
                return 401, None, None
            api.user, api.cookie = body["email"], "session"
            return 200, {"csrf_token": "c"}, None
        if path == "/api/v1/orgs" and method == "GET":
            return 200, {"items": [{"id": organization, "name": entry["name"]}
                                   for organization, entry in self.organizations.items()
                                   if entry["owner"] == api.user]}, None
        if path == "/api/v1/orgs":
            return self.create_organization(api, body["name"])
        if path.endswith("/subscription/checkout"):
            return 201, {"url": "checkout"}, None
        if path.endswith("/projects"):
            organization = path.split("/")[4]
            if self.organizations[organization]["trial"] and organization in self.paid and not any(
                    event == ("project", organization) for event in self.events):
                # The live defect: the trial trigger inserts plan version 1, which the payment made (23505 → 503).
                return 503, {"code": "temporarily_unavailable"}, "5"
            if self.crash_on_project == self.projects:
                self.crash_on_project = None
                raise Crash(path)
            self.projects += 1
            self.events.append(("project", organization))
            return 201, {"id": f"prj_{self.projects}"}, None
        raise AssertionError(path)

    def create_organization(self, api: FakeApi, name: str) -> tuple[int, Any, str | None]:
        user = self.users[api.user]
        if user["created"] >= setup_orgs.OWNER_CREATIONS:
            return 429, {"code": "rate_limited"}, str(DAY_S)
        user["created"] += 1
        organization = f"org_{len(self.organizations)}"
        self.organizations[organization] = {"owner": api.user, "name": name, "trial": user["created"] == 1}
        if self.crash_after_creating is not None and name.endswith(self.crash_after_creating):
            self.crash_after_creating = None
            raise Crash(name)  # created on the server, never answered: setup did not record it
        return 201, {"id": organization}, None

    def owner_of(self, api: FakeApi, organization: str) -> None:
        if self.organizations[organization]["owner"] != api.user:
            raise AssertionError(f"{api.user} is not the owner of {organization}")


class Harness:
    def __init__(self, server: FakeServer, progress: dict[str, Any]) -> None:
        self.server, self.saved, self.lines, self.slept = server, [], [], []
        self.pacer = setup_orgs.Pacer(say=self.lines.append, clock=lambda: 1_000.0, sleep=self.slept.append)
        stand = setup_orgs.Stand(connect=lambda: FakeApi(server), token=server.letters.__getitem__,
                                 pay=self.pay, project=self.project, type_id=lambda payload, prefix: payload["id"])
        self.builder = setup_orgs.Builder(progress, lambda document: self.saved.append(copy.deepcopy(document)),
                                          stand, self.pacer)

    def pay(self, api: FakeApi, organization: str) -> None:
        self.server.owner_of(api, organization)
        if organization in self.server.paid:
            return
        if self.server.crash_on_pay == organization:
            self.server.crash_on_pay = None
            raise Crash(organization)
        self.pacer.call(api, "checkout", "POST", f"/api/v1/orgs/{organization}/subscription/checkout", 201, {})
        self.server.paid.add(organization)
        self.server.events.append(("pay", organization))

    def project(self, api: FakeApi, organization: str, name: str, domain: str) -> str:
        self.server.owner_of(api, organization)
        payload = self.pacer.call(api, f"project {name}", "POST", f"/api/v1/orgs/{organization}/projects", 201, {})
        return f"pub_{payload['id']}"

    def build(self) -> dict[str, Any]:
        progress = self.builder.progress
        weights = traffic.site_weights(progress["sites_wanted"], progress["organizations_wanted"],
                                       traffic.DEFAULT_TOP_RATE_EPS)
        owners = traffic.snake_owners(weights, progress["organizations_wanted"])
        return self.builder.build(owners, traffic.site_domain, clock=lambda: 2_000.0)


def fresh() -> dict[str, Any]:
    return setup_orgs.new_progress(traffic.DEFAULT_ORGANIZATIONS, traffic.DEFAULT_SITES)


class Creation(unittest.TestCase):
    def assert_complete(self, server: FakeServer, targets: dict[str, Any]) -> None:
        self.assertEqual(len(targets["organizations"]), traffic.DEFAULT_ORGANIZATIONS)
        self.assertEqual(len(targets["sites"]), traffic.DEFAULT_SITES)
        self.assertEqual(set(targets["organizations"]), server.paid)
        self.assertEqual(len(server.organizations), traffic.DEFAULT_ORGANIZATIONS + 1, "no organization twice")
        self.assertTrue(server.organizations[targets["abuse_organization"]]["trial"])
        self.assertEqual(targets["paid_at"], 2_000.0)

    def test_default_setup_stays_inside_every_limit_without_waiting(self) -> None:
        server = FakeServer()
        harness = Harness(server, fresh())
        targets = harness.build()
        self.assert_complete(server, targets)
        self.assertEqual(len(server.users), 3, "two owners for six paid organizations, one for the trial abuse one")
        self.assertEqual(server.registrations, 4, "within the five an hour, with the bootstrap's one")
        self.assertEqual(harness.slept, [])

    def test_targets_carry_no_owner_or_password(self) -> None:
        targets = Harness(FakeServer(), fresh()).build()
        self.assertNotIn("owners", targets)
        self.assertNotIn("password", json.dumps(targets))
        self.assertFalse(targets["admitted"])

    def test_a_429_is_waited_out_for_its_retry_after_at_each_step(self) -> None:
        for step in ("register", "checkout", "projects"):
            with self.subTest(step=step):
                server = FakeServer()
                server.refuse[step] = [130]
                harness = Harness(server, fresh())
                self.assert_complete(server, harness.build())
                self.assertEqual(sum(harness.slept), 130)
                self.assertEqual(harness.slept, [60, 60, 10], "a progress line every minute")
                self.assertTrue(any("waiting 130 s (Retry-After)" in line for line in harness.lines))
                self.assertTrue(any("still waiting, 70 s left" in line for line in harness.lines))

    def test_a_spent_owner_hands_the_next_organization_to_a_new_owner(self) -> None:
        server = FakeServer()
        harness = Harness(server, fresh())
        harness.builder.register()
        server.users[next(iter(server.users))]["created"] = setup_orgs.OWNER_CREATIONS
        targets = harness.build()
        self.assert_complete(server, targets)
        self.assertEqual(harness.builder.progress["owners"][0]["state"], "full")
        self.assertEqual(harness.slept, [], "a day-long Retry-After is never waited")
        self.assertTrue(any("gets a new owner" in line for line in harness.lines))

    def test_a_wait_beyond_the_budget_stops_and_a_second_setup_continues(self) -> None:
        server = FakeServer()
        harness = Harness(server, fresh())
        harness.pacer.budget_s = 600
        server.registrations = REGISTRATIONS_PER_HOUR - 1  # one registration left this hour
        with self.assertRaisesRegex(RuntimeError, r"Retry-After 1800 s is more than the 600 s left .* run setup again after"):
            harness.build()
        saved = harness.saved[-1]
        self.assertEqual(len(saved["paid"]), 3, "the first owner's organizations are recorded")
        self.assertEqual(saved["owners"][1]["state"], "registering")
        server.registrations = 0  # an hour later
        again = Harness(server, json.loads(json.dumps(saved)))
        targets = again.build()
        self.assert_complete(server, targets)
        self.assertEqual(again.builder.progress["owners"][1]["state"], "abandoned")

    def test_a_setup_killed_after_creation_continues_with_the_same_organizations(self) -> None:
        server = FakeServer()
        server.crash_on_pay = "org_4"
        harness = Harness(server, fresh())
        with self.assertRaises(Crash):
            harness.build()
        saved = harness.saved[-1]
        self.assertEqual([entry["paid"] for entry in saved["paid"]], [True] * 4 + [False])
        server.refuse["login"] = [20]
        again = Harness(server, json.loads(json.dumps(saved)))
        targets = again.build()
        self.assert_complete(server, targets)
        self.assertEqual(targets["organizations"][:5], [entry["id"] for entry in saved["paid"]])
        self.assertEqual(again.slept, [20], "the login of the continued setup honours its 429 too")

    def test_sites_already_recorded_are_not_created_again(self) -> None:
        server = FakeServer()
        first = Harness(server, fresh())
        targets = first.build()
        progress = json.loads(json.dumps(first.builder.progress))
        del progress["abuse"]["public_id"]
        projects = server.projects
        again = Harness(server, progress)
        self.assertEqual(again.build()["sites"], targets["sites"])
        self.assertEqual(server.projects, projects + 1, "only the missing abuse project")


class KilledRightAfterCreation(unittest.TestCase):
    """The server holds an organization the progress file does not: the server's list decides."""

    def continued(self, server: FakeServer, crash_after: str) -> tuple[Harness, dict[str, Any]]:
        server.crash_after_creating = crash_after
        harness = Harness(server, fresh())
        with self.assertRaises(Crash):
            harness.build()
        again = Harness(server, json.loads(json.dumps(harness.saved[-1])))
        return again, again.build()

    def test_the_trial_abuse_organization_is_taken_back_not_created_twice(self) -> None:
        server = FakeServer()
        again, targets = self.continued(server, " abuse")
        Creation.assert_complete(self, server, targets)
        abuse_owner = server.organizations[targets["abuse_organization"]]["owner"]
        self.assertEqual([entry["name"] for entry in server.organizations.values() if entry["owner"] == abuse_owner],
                         [f"Load {again.builder.progress['run']} abuse"], "its owner's first and only organization")
        self.assertTrue(any("using it" in line for line in again.lines))

    def test_a_paid_organization_is_taken_back_and_its_owner_counted_by_the_server(self) -> None:
        server = FakeServer()
        again, targets = self.continued(server, " 1")
        Creation.assert_complete(self, server, targets)
        self.assertEqual(again.builder.progress["owners"][0]["created"], 3)
        self.assertEqual(sorted(server.paid), sorted(targets["organizations"]))

    def test_an_owner_the_server_shows_with_an_organization_never_gets_the_trial_one(self) -> None:
        server = FakeServer()
        harness = Harness(server, fresh())
        owner = harness.builder.register()
        api = harness.builder.session(owner)
        api.call("POST", "/api/v1/orgs", 201, {"name": "made outside setup"})
        harness.builder.abuse()
        abuse = server.organizations[harness.builder.progress["abuse"]["organization"]]
        self.assertTrue(abuse["trial"])
        self.assertNotEqual(abuse["owner"], api.user, "a new owner, verified against the server")
        self.assertEqual(harness.builder.progress["owners"][owner]["created"], 1)


class CustomerOrder(unittest.TestCase):
    def test_every_paid_organization_gets_its_projects_before_the_payment(self) -> None:
        server = FakeServer()
        targets = Harness(server, fresh()).build()
        for organization in targets["organizations"]:
            events = [kind for kind, target in server.events if target == organization]
            self.assertEqual(events, ["project"] * events.count("project") + ["pay"], organization)
            self.assertGreaterEqual(events.count("project"), 1)
        self.assertEqual([site["index"] for site in targets["sites"]], list(range(traffic.DEFAULT_SITES)))

    def test_paying_first_would_meet_the_product_defect(self) -> None:
        server = FakeServer()
        harness = Harness(server, fresh())
        owner = harness.builder.register()
        organization, _ = harness.builder.create_organization("first")
        harness.pay(harness.builder.session(owner), organization)
        with self.assertRaisesRegex(RuntimeError, "HTTP 503"):
            harness.project(harness.builder.session(owner), organization, "site", "d")

    def test_an_organization_stopped_before_its_projects_gets_them_then_the_payment(self) -> None:
        server = FakeServer()
        server.crash_on_project = 1  # the second project: organization 0 has one of its three
        harness = Harness(server, fresh())
        with self.assertRaises(Crash):
            harness.build()
        saved = harness.saved[-1]
        self.assertEqual((len(saved["paid"]), saved["paid"][0]["paid"], len(saved["sites"])), (1, False, 1))
        again = Harness(server, json.loads(json.dumps(saved)))
        Creation.assert_complete(self, server, again.build())
        first = [kind for kind, target in server.events if target == saved["paid"][0]["id"]]
        self.assertEqual(first[-1], "pay")

    def test_an_organization_paid_without_projects_by_an_older_setup_asks_for_a_new_stand(self) -> None:
        progress = {**fresh(), "owners": [{"email": "o@example.test", "password": "p", "created": 1,
                                             "state": "ready"}],
                    "paid": [{"id": "org_0", "owner": 0, "paid": True}], "sites": []}
        server = FakeServer()
        server.users["o@example.test"] = {"password": "p", "created": 1}
        with self.assertRaisesRegex(RuntimeError, "paid before its first project .* recreate the stand"):
            Harness(server, progress).build()


class RetryAfter(unittest.TestCase):
    def test_a_429_without_a_usable_retry_after_stops(self) -> None:
        for header in (None, "", "soon", "0"):
            with self.subTest(header=header), self.assertRaisesRegex(RuntimeError, "without a usable Retry-After"):
                setup_orgs.retry_seconds(header, "step")

    def test_an_earlier_429_does_not_make_a_later_failure_look_rate_limited(self) -> None:
        class Broken(FakeApi):
            def call(self, method: str, path: str, expected: int, body: Any = None, extra: Any = None) -> Any:
                raise RuntimeError("no answer: TLS handshake failed")

        api = Broken(FakeServer())
        api.status, api.retry_after = 429, "30"  # what the previous call left behind
        pacer = setup_orgs.Pacer(say=lambda line: None, sleep=lambda seconds: self.fail("slept"))
        with self.assertRaisesRegex(RuntimeError, "TLS handshake"):
            pacer.call(api, "login", "POST", "/api/auth/login", 200, {})

    def test_other_errors_are_not_retried(self) -> None:
        api = FakeApi(FakeServer())
        pacer = setup_orgs.Pacer(say=lambda line: None, sleep=lambda seconds: self.fail("slept"))
        with self.assertRaisesRegex(RuntimeError, "HTTP 401"):
            pacer.call(api, "login", "POST", "/api/auth/login", 200, {"email": "x", "password": "y"})


if __name__ == "__main__":
    unittest.main()
