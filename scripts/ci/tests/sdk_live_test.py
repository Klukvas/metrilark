"""Offline contracts for live SDK evidence; no Docker, processes or network."""
from __future__ import annotations

import importlib.util
import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("sdk_live", Path(__file__).resolve().parents[1] / "sdk_live.py")
live = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = live
SPEC.loader.exec_module(live)


class SdkLiveTests(unittest.TestCase):
    def exercise_fixture(self, directory: Path, *, failing_phase: str | None = None,
                         delayed_beacon: bool = False) -> list[str]:
        actions: list[str] = []
        server_events = [{"event_id": f"server-control-{index:04}", "name": "sdk_conformance"} for index in range(5)]
        browser_events = [
            {"event_id": "browser-control-0001", "name": "sdk_live_purchase"},
            {"event_id": "browser-control-0002", "name": "sdk_live_after_diagnostic"},
            {"event_id": "browser-control-0003", "name": "sdk_live_diagnostic_accepted"},
            {"event_id": "browser-control-0004", "name": "sdk_live_opaque_connected_beacon"},
            {"event_id": "browser-control-0005", "name": "sdk_live_opaque_detached_beacon"},
        ]
        recovered_events = [{"event_id": f"recovered-{phase}-0001", "name": "sdk_live_recovered_retry"}
                            for phase in ("event-race", "rate-limited")]
        g27_events = {
            "two-tabs": [{"event_id": "browser-two-tabs-0001", "name": "sdk_live_two_tabs"},
                         {"event_id": "browser-two-tabs-0002", "name": "sdk_live_two_tabs"}],
            "offline-online": [{"event_id": "browser-offline-0001", "name": "sdk_live_offline_online"}],
            "pagehide-beacon": [{"event_id": "browser-pagehide-0001", "name": "sdk_live_pagehide_beacon"}],
            "gone-one-tab": [{"event_id": "browser-gone-alive-001", "name": "sdk_live_other_tab"}],
        }
        server_rejected = [
            {'outcome': 'rejected', 'event_id': 'refused-diagnostic-0001', 'http_status': 400, 'code': 'diagnostic_token_invalid'},
            {'outcome': 'rejected', 'event_id': 'refused-unknown-key-001', 'http_status': 401, 'code': 'unauthorized'},
            {'outcome': 'rejected', 'event_id': 'refused-too-old-000001', 'http_status': 202, 'code': 'event_too_old'},
            {'outcome': 'rejected', 'event_id': 'refused-deleting-key-01', 'http_status': 410, 'code': 'project_unavailable'},
        ]
        journal_queries: list[tuple[str, ...]] = []

        def rows(ids: tuple[str, ...]) -> list[dict[str, object]]:
            journal_queries.append(ids)
            detached_id = browser_events[-1]["event_id"]
            visible_ids = tuple(value for value in ids if not (
                delayed_beacon and value == detached_id and sum(value in query for query in journal_queries) == 1))
            catalog = [*server_events, *browser_events, *recovered_events,
                       *[event for group in g27_events.values() for event in group]]
            return [{"event_id": event["event_id"], "source_class": 2 if event in server_events else 1,
                     "decoded_payload": json.dumps({"name": event["name"], "properties": {}})}
                    for event in catalog if event["event_id"] in visible_ids]

        def sql(query: str) -> str:
            actions.append("close-admission" if "privacy_close" in query else "fresh-snapshot")
            return "t"

        def burst():
            actions.append("quota-burst")
            return {"accepted": 12, "quota_exceeded": 140, "unavailable": 0, "usage_before": 0,
                    "usage_after": 12, "stop_events": 20, "trial_tolerance": 4000}

        def issue_tokens():
            actions.append("issue-diagnostic-tokens")
            return {"trusted_server": "mlk_prod_dt_issued_server_token_fixture00",
                    "public_browser": "mlk_prod_dt_issued_browser_token_fixture0"}

        fixture = SimpleNamespace(ingest_url="https://ingest.metrilark.localhost:8443", server_key="synthetic-key",
                                  public_id="synthetic-public-id", browser_origin="https://example.com",
                                  deleting_key="synthetic-deleting-key", paused_key="synthetic-paused-key",
                                  deleting_public_id="synthetic-deleting-id",
                                  tenants={"paused": {"public_id": "synthetic-paused-id"},
                                           "deleting": {"public_id": "synthetic-deleting-id"}},
                                  journal_rows=rows, concurrent_quota_burst=burst,
                                  issue_diagnostic_tokens=issue_tokens,
                                  processes=(SimpleNamespace(stop=lambda: None),
                                             SimpleNamespace(stop=lambda: None)),
                                  control_sql=lambda *_args, **_kwargs: "2",
                                  nodes=SimpleNamespace(standby="owned-standby", psql=sql,
                                                        enable_sync=lambda: actions.append("sync")))

        @contextlib.contextmanager
        def stack():
            actions.append("enter")
            try:
                yield fixture
            finally:
                actions.append("cleanup")

        e3 = SimpleNamespace(docker=lambda command, *_args: actions.append(command))
        module = SimpleNamespace(stack=stack, sibling=lambda _name: e3, wait_for=lambda predicate, _seconds: predicate())

        def package(command, *, env, **_kwargs):
            phase = env.get("METRILARK_SDK_LIVE_PHASE", "server")
            actions.append(phase)
            if phase == failing_phase:
                return SimpleNamespace(returncode=1, stdout="failed assertion", stderr="")
            evidence = Path(env["METRILARK_SDK_LIVE_EVIDENCE"])
            if phase == "server":
                report = {"success": True, "testResults": [{"assertionResults": [
                    {"title": title, "ancestorTitles": [live.SERVER_SUITE], "status": "passed"}
                    for title in live.SERVER_TESTS]}]}
                report_path = Path(next(value.split("=", 1)[1] for value in command if value.startswith("--outputFile=")))
                evidence.write_text("\n".join(json.dumps(record) for record in [
                    *[{'outcome': 'accepted', 'event': event} for event in server_events], *server_rejected]))
            else:
                report = {"suites": [{"specs": [{"title": live.BROWSER_TESTS[phase], "tests": [
                    {"expectedStatus": "passed", "status": "expected", "results": [{"status": "passed"}]}]}]}]}
                report_path = Path(env["PLAYWRIGHT_JSON_OUTPUT_FILE"])
                if phase == "healthy":
                    accepted = browser_events
                elif phase in g27_events:
                    accepted = g27_events[phase]
                else:
                    accepted = [event for event in recovered_events if phase in event["event_id"]]
                rejected = (["capacity-control-0001"] if phase == "capacity"
                            else ["quota-stop-control-0001"] if phase == "quota-stop"
                            else ["gone-stop-control-0001"] if phase == "gone-one-tab"
                            else [])
                evidence.write_text(json.dumps({"phase": phase, "accepted": accepted,
                                                "rejected": rejected,
                                                "unconfirmed": ["unconfirmed-control-0001"] if phase == "unavailable" else []}))
            report_path.write_text(json.dumps(report))
            return SimpleNamespace(returncode=0, stdout="completed", stderr="")

        with patch.object(live.subprocess, "run", side_effect=package), \
                patch.object(live, "browser_control", return_value=contextlib.nullcontext("control")), \
                contextlib.redirect_stdout(io.StringIO()):
            if failing_phase:
                with self.assertRaisesRegex(RuntimeError, f"browser-{failing_phase} failed"):
                    live.run_with_fixture(module, {}, directory)
            else:
                live.run_with_fixture(module, {}, directory)
        if delayed_beacon:
            self.assertEqual(journal_queries[:3], [tuple([event["event_id"] for event in server_events] + [record['event_id'] for record in server_rejected]),
                                                  tuple(event["event_id"] for event in browser_events),
                                                  tuple(event["event_id"] for event in browser_events)])
        return actions

    def test_fixture_runs_real_report_protocol_in_order_and_closes_only_owned_replica(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            actions = self.exercise_fixture(Path(directory))
        self.assertEqual(actions, ["enter", "issue-diagnostic-tokens", "server", "healthy", "two-tabs",
                                   "offline-online", "pagehide-beacon", "gone-one-tab", "quota-stop",
                                   "event-race", "rate-limited", "quota-burst", "fresh-snapshot", "pause",
                                   "unavailable", "unpause", "sync", "close-admission", "capacity", "cleanup"])

    def test_detached_beacon_waits_for_journal_delivery_using_the_same_exact_ids(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            actions = self.exercise_fixture(Path(directory), delayed_beacon=True)
        self.assertIn("capacity", actions)

    def test_missing_detached_beacon_has_a_bounded_wait(self) -> None:
        fixture = SimpleNamespace(journal_rows=lambda _ids: [])
        with patch.object(live.time, "monotonic", side_effect=[0, 31]), patch.object(live.time, "sleep") as sleep:
            rows = live.browser_journal_rows(fixture, ("missing-beacon-0001",))
        self.assertEqual(rows, [])
        sleep.assert_not_called()

    def test_failed_browser_always_resumes_owned_replica_and_cleans_fixture(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            actions = self.exercise_fixture(Path(directory), failing_phase="unavailable")
        self.assertEqual(actions[-4:], ["unavailable", "unpause", "sync", "cleanup"])
        self.assertNotIn("capacity", actions)

    def test_evidence_file_is_private_and_never_overwrites_existing_file(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            destination = Path(directory) / "evidence.json"
            live.private_write(destination, '{"control":true}')
            self.assertEqual(destination.read_text(), '{"control":true}')
            self.assertEqual(destination.stat().st_mode & 0o777, 0o600)
            with self.assertRaises(FileExistsError):
                live.private_write(destination, "replacement")
            self.assertEqual(destination.read_text(), '{"control":true}')

    def test_vitest_requires_all_live_server_contracts_passed_without_skips(self) -> None:
        assertions = [{"title": title, "ancestorTitles": [live.SERVER_SUITE], "status": "passed"}
                      for title in live.SERVER_TESTS]
        document = {"testResults": [{"assertionResults": assertions}], "success": True}
        self.assertEqual(live.server_results(document), len(live.SERVER_TESTS))
        for status in ("pending", "skipped", "failed", "todo"):
            with self.subTest(status=status):
                changed = [{**item, "status": status} if index == 0 else item
                           for index, item in enumerate(assertions)]
                with self.assertRaisesRegex(RuntimeError, "server contracts"):
                    live.server_results({**document, "testResults": [{"assertionResults": changed}]})
        with self.assertRaisesRegex(RuntimeError, "server contracts"):
            live.server_results({**document, "testResults": []})

    def test_journal_requires_one_matching_row_per_accepted_event(self) -> None:
        accepted = [{"event_id": "sdk-live-event-0001", "name": "purchase",
                     "properties": {"plan": "basic"}, "url": "https://example.com/checkout"}]
        row = {"event_id": "sdk-live-event-0001", "source_class": 1,
               "decoded_payload": json.dumps({"name": "purchase", "properties": {"plan": "basic"},
                                              "url": {"host": "example.com", "path": "/checkout"}})}
        self.assertEqual(live.verify_journal(accepted, [row], source_class=1), 1)
        for rows in ([], [row, row], [{**row, "source_class": 2}],
                     [{**row, "decoded_payload": '{"name":"changed"}'}]):
            with self.subTest(rows=rows):
                with self.assertRaisesRegex(RuntimeError, "journal evidence"):
                    live.verify_journal(accepted, rows, source_class=1)

    def test_server_refusals_require_all_controls_and_zero_journal_rows(self) -> None:
        accepted = [{'event_id': f'accepted-control-{index:04}', 'name': 'sdk_conformance'} for index in range(5)]
        records = [{'outcome': 'accepted', 'event': event} for event in accepted] + [
            {'outcome': 'rejected', 'event_id': 'refused-diagnostic-0001', 'http_status': 400, 'code': 'diagnostic_token_invalid'},
            {'outcome': 'rejected', 'event_id': 'refused-unknown-key-001', 'http_status': 401, 'code': 'unauthorized'},
            {'outcome': 'rejected', 'event_id': 'refused-too-old-000001', 'http_status': 202, 'code': 'event_too_old'},
            {'outcome': 'rejected', 'event_id': 'refused-deleting-key-01', 'http_status': 410, 'code': 'project_unavailable'},
        ]
        rows = [{'event_id': event['event_id'], 'source_class': 2,
                 'decoded_payload': json.dumps({'name': event['name'], 'properties': {}})} for event in accepted]
        self.assertEqual(live.verify_server_evidence(records, rows), 5)
        for record in records[5:]:
            with self.subTest(code=record['code']), self.assertRaisesRegex(RuntimeError, 'rejected server event reached journal'):
                live.verify_server_evidence(records, [*rows, {'event_id': record['event_id']}])
        for invalid in (records[:-1], [*records, records[-1]],
                        [*records[:-1], {**records[-1], 'code': 'invalid_payload'}]):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(RuntimeError, 'rejection evidence'):
                live.verify_server_evidence(invalid, rows)

    def test_browser_requires_expected_phase_once_without_retries_or_skips(self) -> None:
        spec = {"title": "healthy tracker contract through real Caddy and ingestion", "tests": [
            {"expectedStatus": "passed", "status": "expected", "results": [{"status": "passed"}]}]}
        document = {"suites": [{"suites": [{"specs": [spec]}]}], "errors": []}
        self.assertEqual(live.browser_results(document, "healthy"), 1)
        for status in ("skipped", "failed", "timedOut", "interrupted"):
            changed = {**spec, "tests": [{"expectedStatus": "passed", "status": "expected",
                                          "results": [{"status": status}]}]}
            with self.subTest(status=status), self.assertRaisesRegex(RuntimeError, "browser contract"):
                live.browser_results({"suites": [{"specs": [changed]}]}, "healthy")
        with self.assertRaisesRegex(RuntimeError, "browser contract"):
            live.browser_results({"suites": [{"specs": [spec, spec]}]}, "healthy")

    def test_journal_occurrence_is_milliseconds_and_cleaned_url_is_compared(self) -> None:
        event = {"event_id": "sdk-live-event-0002", "name": "purchase", "occurred_at": "2026-11-30T00:00:00.123Z",
                 "url": "https://example.com/checkout?utm_source=sdk", "properties": {"plan": "basic"}}
        payload = {"name": "purchase", "occurred_at": 1795996800123, "properties": {"plan": "basic"},
                   "url": {"host": "example.com", "path": "/checkout", "utm_source": "sdk"}}
        row = {"event_id": event["event_id"], "source_class": 1, "decoded_payload": json.dumps(payload)}
        self.assertEqual(live.verify_journal([event], [row], source_class=1), 1)
        for changed in ({**payload, "occurred_at": 1795996800124},
                        {**payload, "url": {"host": "example.com", "path": "/elsewhere"}}):
            with self.subTest(payload=changed), self.assertRaisesRegex(RuntimeError, "journal evidence"):
                live.verify_journal([event], [{**row, "decoded_payload": json.dumps(changed)}], source_class=1)


if __name__ == "__main__":
    unittest.main()
