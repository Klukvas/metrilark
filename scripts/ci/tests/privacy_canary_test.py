"""Offline regression tests for canary searches and positive controls."""
import importlib.util
import contextlib
import datetime
import io
import json
import re
import sys
import unittest
import urllib.parse
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

SPEC = importlib.util.spec_from_file_location("privacy_canary", Path(__file__).resolve().parents[1] / "privacy_canary.py")
canary = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = canary
SPEC.loader.exec_module(canary)
RAW_SPEC = importlib.util.spec_from_file_location("privacy_canary_raw_test", Path(__file__).with_name("privacy_canary_raw_test.py"))
raw_test = importlib.util.module_from_spec(RAW_SPEC)
RAW_SPEC.loader.exec_module(raw_test)
FakeWarehouse = raw_test.FakeWarehouse
reports = canary.reports()


class CanaryTests(unittest.TestCase):
    def ingest_run(self, leak_source=None, leak_class="business_key"):
        """Exercise the public canary with HTTP/DB/process/Docker boundaries offline."""
        sent = []
        probe = {"control": "", "leak": "", "paths": []}
        processes = tuple(SimpleNamespace(lines=["startup ready\n"]) for _ in range(2))
        for process in processes:
            process.logged = lambda value, process=process: any(value in line for line in process.lines)

        def post(body, headers, path="/v1/events"):
            event = json.loads(body)
            sent.append((event, headers, path))
            if len(sent) == 1:
                probe["leak"] = (event.get("business_key", "missing-business-key") if leak_class == "business_key" else
                                 canary.urllib.parse.parse_qs(canary.urllib.parse.urlsplit(path).query).get("sdk", ["missing-sdk"])[0])
            request_id = f"request-{len(sent)}"
            record = {"request_id": request_id}
            if leak_source == "Rust":
                record["future_field"] = probe["leak"]
            processes[len(sent) % 2].lines.append(json.dumps(record) + "\n")
            status = (202, 202, 202, 401, 400, 413)[len(sent) - 1]
            payload = {"event_id": event["event_id"]} if status == 202 else {"request_id": request_id}
            if leak_source == "response":
                payload["future_field"] = probe["leak"]
            response_headers = {"x-request-id": request_id}
            if leak_source == "response headers":
                response_headers["future-field"] = probe["leak"]
            return SimpleNamespace(status=status, headers=response_headers, body=json.dumps(payload).encode())

        def rows(event_ids):
            found = []
            for event, _, _ in sent[:3]:
                payload = {"url": {"path": "/profile/:redacted"}, "properties": {
                    "plan": event["properties"]["plan"], "contact": "[redacted]", "network": "[redacted]"}}
                if leak_source == "decoded payload":
                    payload["future_field"] = probe["leak"]
                row = {"event_id": event["event_id"], "has_business_key": "business_key" in event,
                       "decoded_payload": json.dumps(payload)}
                if leak_source == "all columns":
                    row["future_column"] = probe["leak"]
                if leak_source == "wrong accepted ID":
                    row["event_id"] = "not-this-canary"
                if leak_source == "missing business-key flag":
                    row["has_business_key"] = False
                found.append(row)
            return found

        def key_rows(event_ids):
            if leak_source == "missing business-key tag":
                return []
            event = sent[0][0]
            row = {"original_event_id": event["event_id"], "name": event["name"], "bk_tag": "\\x" + "ab" * 16, "kid": 1}
            if leak_source == "business key store":
                row["future_column"] = probe["leak"]
            return [row]

        def record(level="info", logger="http.log.access"):
            return {"level": level, "logger": logger, "request": {"uri": f"/{probe['control']}"}}

        fixture = SimpleNamespace(server_key="fixture-server-key", public_id="fixture-public-id",
                                  browser_origin="https://example.com", processes=processes,
                                  post=post, journal_rows=rows, business_key_rows=key_rows, ports=SimpleNamespace(https=443),
                                  caddy_logs=lambda: json.dumps(record()), nodes=SimpleNamespace(),
                                  issue_diagnostic_tokens=lambda: {"trusted_server": "mlk_prod_dt_fixturetoken0000000000000000"})
        twin = "privacy-quarantine-" + "e" * 32

        def warehouse_tables():
            ids = [event["event_id"] for event, _, _ in sent[:3]]
            control = sent[0][0]["properties"]["plan"]
            tables = {"events_raw": ids[:2], "events_raw_staging": ids[2:], "quarantine": [twin]}
            return {table: [FakeWarehouse.row(event_id, control, **({"future_column": probe["leak"]} if leak_source == table else {}))
                            for event_id in event_ids] for table, event_ids in tables.items()}

        def warehouse(query, params=None, settings=None):
            return FakeWarehouse(warehouse_tables())(query, params, settings)

        worker = SimpleNamespace(child=SimpleNamespace(poll=lambda: None), lines=["worker ready\n"])

        @contextlib.contextmanager
        def worker_cycle(_fixture):
            if leak_source == "worker":
                worker.lines.append(json.dumps({"future_field": probe["leak"]}) + "\n")
            yield worker

        def request(port, host, method, path, **kwargs):
            probe["paths"].append(path)
            probe["control"] = path.split("?", 1)[0].lstrip("/")

        def docker(args, **kwargs):
            output = ""
            if "adapt" in args:
                output = json.dumps({"logging": {"logs": {"default": {"level": "INFO", "exclude": ["http.stdlib", "events"]}}}})
            elif "ps" in args:
                output = "borrowed-caddy"
            elif "inspect" in args:
                output = "fixture-image" if "{{.Config.Image}}" in args else "172.28.0.4"
            elif "logs" in args:
                output = "serving initial configuration\n" + json.dumps(record("debug", "http.handlers.reverse_proxy"))
                if args[-1].endswith("-control"):
                    output += '\n' + json.dumps({"logger": "http.stdlib", "msg": "TLS handshake error from 172.28.0.4:54321: EOF"})
            elif "nc" in args:
                output = "HTTP/1.0 400 Bad Request\r\n"
            elif "wget" in args:
                probe["paths"].append(args[-1])
            return canary.subprocess.CompletedProcess(args, 0, output, "")

        harness = canary.support().sibling("ingest_fixture")
        raw = canary.support().sibling("privacy_canary_raw")
        results = canary.Results()
        with mock.patch.object(harness, "stack", return_value=contextlib.nullcontext(fixture)), \
                mock.patch.object(raw, "plant_quarantine_twin", return_value=twin), \
                mock.patch.object(raw, "worker_cycle", side_effect=worker_cycle), \
                mock.patch.object(canary, "clickhouse", side_effect=warehouse), \
                mock.patch.object(canary.reports(), "run") as report_run, \
                mock.patch.object(canary.support(), "request", side_effect=request), \
                mock.patch.object(canary.subprocess, "run", side_effect=docker), \
                contextlib.redirect_stdout(io.StringIO()):
            canary.check_ingest(results)
        self.report_run = report_run
        return results, sent, probe["paths"]

    def check_source(self, source, controls=("control",)):
        results = canary.Results()
        with contextlib.redirect_stdout(io.StringIO()):
            canary.check_source(results, "test", source, controls, {"pii": "carale@example.email"[::-1]})
        return results.failures

    def test_empty_or_missing_positive_control_fails(self):
        for source in ("", "unrelated", "carale@example.email"):
            with self.subTest(source=source):
                self.assertTrue(self.check_source(source))

    def test_clean_control_passes_but_reversed_search_finds_leak(self):
        self.assertFalse(self.check_source("control [redacted]"))
        self.assertTrue(self.check_source("control carale@example.email"))

    def test_each_source_must_have_its_own_control(self):
        self.assertFalse(self.check_source("control"))
        self.assertTrue(self.check_source("another-stream"))

    def test_encoded_leak_cannot_hide_in_json_or_url(self):
        for source in ('control carale%40example.email', 'control carale\\u0040example.email'):
            with self.subTest(source=source):
                self.assertTrue(self.check_source(source))

    def test_arbitrary_non_xff_addresses_fail_in_controlled_sources(self):
        for address in ("10.24.5.81", "172.19.0.7:41235", "2001:db8::beef", "[::ffff:192.0.2.9]:8443"):
            for source in (f"control {address}", json.dumps({"control": {"future_field": address}}),
                           json.dumps({"control": True, "msg": f"peer {address}"})):
                with self.subTest(address=address, source=source):
                    results = canary.Results()
                    with contextlib.redirect_stdout(io.StringIO()):
                        canary.check_source(results, "controlled", source, ("control",), {}, reject_addresses=True)
                    self.assertTrue(results.failures)

    def test_correlated_rust_source_excludes_startup_and_other_requests(self):
        lines = ['startup bind 127.0.0.1:28081', '{"request_id":"request-control","msg":"done"}',
                 '{"request_id":"other-request","peer":"10.8.7.6"}']
        source = canary.request_log_lines(lines, ("request-control",))
        self.assertNotIn("127.0.0.1", source)
        self.assertNotIn("other-request", source)
        results = canary.Results()
        with contextlib.redirect_stdout(io.StringIO()):
            canary.check_source(results, "Rust request", source, ("request-control",), {}, reject_addresses=True)
        self.assertFalse(results.failures)
        leaking = canary.request_log_lines(lines + ['{"request_id":"request-control","nested":{"peer":"fd00::12"}}'],
                                          ("request-control",))
        with contextlib.redirect_stdout(io.StringIO()):
            canary.check_source(results, "Rust request", leaking, ("request-control",), {}, reject_addresses=True)
        self.assertTrue(results.failures)

    def test_rust_streams_require_every_request_including_refusals_across_both_processes(self):
        expected = ("accepted-a", "accepted-b", "refused-401", "refused-400", "refused-413")

        def process(request_ids):
            lines = ["startup ready\n"] + [json.dumps({"request_id": request_id}) for request_id in request_ids]
            return SimpleNamespace(lines=lines, logged=lambda request_id: any(request_id in line for line in lines))

        for groups, accepted in (
            ((expected[::2], expected[1::2]), True),
            ((expected, ()), True),
            ((expected[:1], expected[1:2]), False),
            ((expected[:-1], (expected[1],)), False),
        ):
            with self.subTest(groups=groups):
                results = canary.Results()
                with contextlib.redirect_stdout(io.StringIO()):
                    canary.check_rust_streams(results, tuple(process(group) for group in groups), expected, {}, timeout=0)
                self.assertEqual(not results.failures, accepted)

    def test_rust_waits_for_delayed_refusal_and_scans_the_other_process(self):
        first = SimpleNamespace(lines=['{"request_id":"accepted"}\n'])
        second = SimpleNamespace(lines=["startup ready\n"])
        for process in (first, second):
            process.logged = lambda value, process=process: any(value in line for line in process.lines)
        results = canary.Results()
        with mock.patch.object(canary.support().time, "sleep", side_effect=lambda _: first.lines.append(
                '{"request_id":"refused"}\n')), contextlib.redirect_stdout(io.StringIO()):
            canary.check_rust_streams(results, (first, second), ("accepted", "refused"), {})
        self.assertFalse(results.failures, results.failures)
        second.lines.append("unrelated raw-order-0001\n")
        with contextlib.redirect_stdout(io.StringIO()):
            canary.check_rust_streams(results, (first, second), ("accepted", "refused"),
                                      {"business_key": "raw-order-0001"[::-1]}, timeout=0)
        self.assertEqual(results.failures, ["Rust ingest 2 stdout+stderr: raw classes absent (business_key)"])

    def test_caddy_debug_requires_fresh_reverse_proxy_control_without_excluded_loggers(self):
        records = [{"level": "DEBUG", "logger": "http.handlers.reverse_proxy",
                    "msg": "upstream roundtrip", "request": {"uri": "/control"}}]
        self.assertFalse(canary.caddy_debug_issues(records, "control"))
        for changed in ([], [{**records[0], "level": "INFO"}],
                        [{**records[0], "logger": "unrelated"}],
                        [{**records[0], "request": {"uri": "/another-request"}}],
                        records + [{"level": "INFO", "logger": "http.stdlib", "msg": "masked <addr>"}],
                        records + [{"level": "DEBUG", "logger": "events"}]):
            with self.subTest(records=changed):
                self.assertTrue(canary.caddy_debug_issues(changed, "control"))

    def test_caddy_source_requires_parsed_exact_request_uri(self):
        clean = {"level": "info", "request": {"uri": "/control"}}
        for source, accepted in (
            (json.dumps(clean), True),
            ("plain control\n", False),
            (json.dumps({"msg": "control", "request": {"uri": "/other"}}), False),
            (json.dumps({"request": {"uri": "/control-suffix"}}), False),
            (json.dumps({"request": {"uri": "/control?unstripped=query"}}), False),
        ):
            with self.subTest(source=source):
                results = canary.Results()
                with contextlib.redirect_stdout(io.StringIO()):
                    canary.check_caddy_stream(results, "Caddy", source, ("control",), {})
                self.assertEqual(not results.failures, accepted)

    def test_ordinary_caddy_rejects_raw_peer_and_prefix_next_to_clean_request(self):
        clean = 'caddy-1 | {"request":{"uri":"/case-control"}}'
        for source in (
            clean + '\ncaddy-1 | case-control peer 10.2.3.4',
            '10.2.3.4 ' + clean,
            clean + '\ncaddy-1 | case-control peer [2001:db8::beef]:54321',
            clean + '\ncaddy-1 | case-control peer 10%2E2%2E3%2E4',
            clean + '\ncaddy-1 | case-control peer 10\\u002e2.3.4',
        ):
            with self.subTest(source=source):
                results = canary.Results()
                with contextlib.redirect_stdout(io.StringIO()):
                    canary.check_caddy_stream(results, "ordinary Caddy", source, ("case-control",), {})
                self.assertTrue(results.failures)
        background = ('caddy-1 | {"logger":"http.handlers.reverse_proxy","upstream":"127.0.0.1:3000"}\n'
                      'caddy-1 | listening on 0.0.0.0:443\n')
        results = canary.Results()
        with contextlib.redirect_stdout(io.StringIO()):
            canary.check_caddy_stream(results, "ordinary Caddy", background + clean, ("case-control",), {})
        self.assertFalse(results.failures, results.failures)

    def test_ordinary_caddy_checks_fields_of_every_parsed_request_record(self):
        clean = 'caddy-1 | {"request":{"uri":"/case-control"}}'
        for leaking in (
            'caddy-1 | {"request":{"uri":"/case\\u002dcontrol"},"peer":"10.2.3.4"}',
            'caddy-1 | {"request":{"uri":"/case-control","headers":{"X-Real":["10\\u002e2.3.4"]}}}',
            'caddy-1 | {"request":{"uri":"/case%2Dcontrol"},"peer":"fd00::12"}',
        ):
            with self.subTest(leaking=leaking):
                results = canary.Results()
                with contextlib.redirect_stdout(io.StringIO()):
                    canary.check_caddy_stream(results, "ordinary Caddy", clean + "\n" + leaking, ("case-control",), {})
                self.assertTrue(results.failures)
        results = canary.Results()
        with contextlib.redirect_stdout(io.StringIO()):
            canary.check_caddy_stream(results, "ordinary Caddy",
                                      clean + '\ncaddy-1 | {"request":{"uri":"/case\\u002dcontrol"}}', ("case-control",), {})
        self.assertFalse(results.failures, results.failures)

    def test_real_lowercase_caddy_levels_are_checked(self):
        records = [{"level": "debug", "logger": "http.handlers.reverse_proxy",
                    "msg": "upstream roundtrip", "request": {"uri": "/control"}}]
        self.assertFalse(canary.caddy_debug_issues(records, "control"))
        for logger in ("http.stdlib", "http.stdlib.child", "events", "events.tls"):
            with self.subTest(logger=logger):
                self.assertTrue(canary.caddy_debug_issues(records + [{"level": "error", "logger": logger}], "control"))

    def test_background_upstream_address_is_not_a_client_leak(self):
        records = [{"level": "debug", "logger": "http.handlers.reverse_proxy",
                    "msg": "upstream roundtrip", "request": {"uri": "/control"}, "upstream": "127.0.0.1:3000"},
                   {"level": "debug", "logger": "tls.cache", "upstream": "10.0.0.2:443"}]
        self.assertFalse(canary.caddy_debug_issues(records, "control"))
        results = canary.Results()
        with contextlib.redirect_stdout(io.StringIO()):
            canary.check_caddy_stream(results, "DEBUG", "\n".join(json.dumps(record) for record in records),
                                      ("control",), {}, client_ip="172.28.0.4")
        self.assertFalse(results.failures)

    def test_debug_actual_peer_cannot_hide_in_top_level_or_separate_record(self):
        clean = {"level": "debug", "logger": "http.handlers.reverse_proxy", "request": {"uri": "/control"}}
        for fields in ({"remote_ip": "172.28.0.4"}, {"data": {"client_hello": {"peer": "172.28.0.4:54321"}}},
                       {"msg": "peer 172.28.0.4"}, {"error": "172.28.0.4"}, {"peer_address": "172.28.0.4"}):
            for level in ("debug", "info", "warn", "error"):
                with self.subTest(fields=fields, level=level):
                    source = json.dumps(clean) + "\n" + json.dumps({"level": level, "logger": "future.logger", **fields})
                    results = canary.Results()
                    with contextlib.redirect_stdout(io.StringIO()):
                        canary.check_caddy_stream(results, "DEBUG", source, ("control",), {}, client_ip="172.28.0.4")
                    self.assertTrue(results.failures)

    def test_non_json_caddy_lines_are_searched_before_record_parsing(self):
        clean = '{"level":"debug","request":{"uri":"/control"},"msg":"masked <addr>"}\n'
        for client_ip, suffix in ((None, "unstructured raw-email@example.test\n"),
                                 ("172.28.0.4", "unstructured raw-email@example.test\n"),
                                 ("172.28.0.4", "unstructured peer 172.28.0.4:54321\n"),
                                 ("172.28.0.4", "bare peer 172.28.0.4\n"),
                                 ("172.28.0.4", "escaped peer 172%2E28%2E0%2E4\n"),
                                 ("172.28.0.4", "escaped peer 172\\u002e28.0.4\n")):
            results = canary.Results()
            with contextlib.redirect_stdout(io.StringIO()):
                canary.check_caddy_stream(results, "Caddy", clean + suffix, ("control",),
                                          {"email": "raw-email@example.test"[::-1]}, client_ip=client_ip)
            self.assertTrue(results.failures)
        results = canary.Results()
        with contextlib.redirect_stdout(io.StringIO()):
            canary.check_caddy_stream(results, "Caddy", clean + 'background upstream 10.0.0.2:443\n',
                                      ("control",), {}, client_ip="172.28.0.4")
        self.assertFalse(results.failures)

    def test_tcp_control_requires_real_peer_in_stdlib_handshake_message(self):
        record = {"level": "debug", "logger": "http.stdlib",
                  "msg": "http: TLS handshake error from 172.28.0.4:54321: client sent an HTTP request to an HTTPS server"}
        self.assertFalse(canary.caddy_control_issues([record], "172.28.0.4"))
        for records in ([], [{**record, "logger": "unrelated"}],
                        [{**record, "msg": "TLS handshake error from <addr>: EOF"}],
                        [{**record, "msg": "TLS handshake error from 172.28.0.40:54321: EOF"}],
                        [{**record, "msg": "172.28.0.4", "remote_ip": "172.28.0.4"}]):
            with self.subTest(records=records):
                self.assertTrue(canary.caddy_control_issues(records, "172.28.0.4"))

    def test_raw_peer_ip_cannot_hide_before_punctuation_or_domain_suffix(self):
        for text in ("peer 172.28.0.4.", "peer 172.28.0.4.example.test"):
            with self.subTest(text=text):
                self.assertTrue(canary.has_debug_client_ip(text, "172.28.0.4"))
        self.assertFalse(canary.has_debug_client_ip("peer 172.28.0.40", "172.28.0.4"))

    def test_control_config_only_removes_two_exclusions_and_preserves_input(self):
        original = {"logging": {"logs": {
            "default": {"level": "INFO", "exclude": ["http.log.access", "http.stdlib", "events", "custom"],
                        "encoder": {"fields": {"remote_ip": {"filter": "delete"}}}},
            "access": {"exclude": ["custom.access"], "writer": {"output": "stdout"}}}},
            "apps": {"http": {"servers": {"main": {"listen": [":443"]}}}}}
        saved = json.loads(json.dumps(original))
        main, control = canary.caddy_debug_configs(original)
        expected_main = {**saved, "logging": {"logs": {
            **saved["logging"]["logs"], "default": {**saved["logging"]["logs"]["default"], "level": "DEBUG"}}}}
        self.assertEqual(main, expected_main)
        expected_control = json.loads(json.dumps(expected_main))
        expected_control["logging"]["logs"]["default"]["exclude"] = ["http.log.access", "custom"]
        self.assertEqual(control, expected_control)
        self.assertEqual(original, saved)

    def test_main_and_control_receive_identical_tcp_h2_and_request_inputs(self):
        calls = []

        def run(args, **kwargs):
            calls.append((args, kwargs.get("input"), kwargs.get("stdout"), kwargs.get("stderr")))
            output = "HTTP/1.0 400 Bad Request\r\n" if "nc" in args else ""
            return canary.subprocess.CompletedProcess(args, 0, output, "")

        with mock.patch.object(canary.subprocess, "run", side_effect=run):
            for target in ("172.28.0.2", "172.28.0.3"):
                canary.probe_debug_caddy("client", target, "control", "raw@example.test",
                                         {"User-Agent": "private-agent", "X-Forwarded-For": "198.51.100.2"})
        self.assertEqual(len(calls), 8)
        self.assertEqual(calls[1:4], calls[5:8])
        self.assertIn("172.28.0.2", calls[0][0])
        self.assertIn("172.28.0.3", calls[4][0])
        self.assertEqual(calls[1][1], "GET / HTTP/1.0\r\n\r\n")
        self.assertEqual(calls[2][0][-5:], ["nc", "-w", "2", "app.metrilark.localhost", "80"])
        self.assertEqual(calls[2][1], "PRI * HTTP/2.0\r\n\r\nXX\r\n\r\n")
        self.assertEqual(calls[2][2:], (canary.subprocess.DEVNULL, canary.subprocess.DEVNULL))
        self.assertIn("https://app.metrilark.localhost/control?contact=raw@example.test", calls[3][0])

    def test_tcp_probe_requires_http400_and_h2_exec_success(self):
        for failing in ("plain-exec", "plain-no-400", "h2-exec"):
            def run(args, **kwargs):
                is_plain = "nc" in args and args[-1] == "443"
                is_h2 = "nc" in args and args[-1] == "80"
                failed = (is_plain and failing == "plain-exec") or (is_h2 and failing == "h2-exec")
                output = "HTTP/1.0 400 Bad Request\r\n" if is_plain and not failed and failing != "plain-no-400" else ""
                return canary.subprocess.CompletedProcess(args, 127 if failed else 0, output, "")

            with self.subTest(failing=failing), mock.patch.object(canary.subprocess, "run", side_effect=run):
                with self.assertRaises(RuntimeError):
                    canary.probe_debug_caddy("client", "172.28.0.2", "control", "raw@example.test",
                                             {"User-Agent": "private-agent", "X-Forwarded-For": "198.51.100.2"})

    def test_cleaned_payload_requires_retained_and_redacted_values(self):
        clean = {"url": {"path": "/profile/:redacted"}, "properties": {"plan": "control", "contact": "[redacted]", "network": "[redacted]"}}
        self.assertTrue(canary.cleaned_payload_ok(json.dumps(clean), "control"))
        no_network = {**clean, "properties": {"plan": "control", "contact": "[redacted]"}}
        self.assertFalse(canary.cleaned_payload_ok(json.dumps(no_network), "control"))
        for document in ({}, {"properties": {"plan": "control"}}, {"url": {"path": "/profile/:redacted"},
                          "properties": {"plan": "control", "contact": "[redacted]", "email": "raw"}}):
            self.assertFalse(canary.cleaned_payload_ok(json.dumps(document), "control"))

    def test_ingest_canary_sends_unique_valid_server_business_key_and_sdk(self):
        first, sent, _ = self.ingest_run()
        second, other, _ = self.ingest_run()
        self.assertFalse(first.failures, first.failures)
        self.assertFalse(second.failures, second.failures)
        business_key = sent[0][0]["business_key"]
        self.assertRegex(business_key, r"^order-[a-f0-9]+$")
        self.assertLessEqual(len(business_key.encode()), 128)
        self.assertNotEqual(business_key, other[0][0]["business_key"])
        self.assertNotIn("business_key", sent[1][0])
        sdk_values = [canary.urllib.parse.parse_qs(canary.urllib.parse.urlsplit(path).query)["sdk"][0]
                      for _, _, path in sent]
        self.assertEqual(len(set(sdk_values)), 1)
        self.assertRegex(sdk_values[0], r"^node/[0-9]+\.[0-9]+\.[0-9]+$")
        self.assertLessEqual(len(sdk_values[0].encode()), 32)
        self.assertNotEqual(sdk_values[0], canary.urllib.parse.parse_qs(
            canary.urllib.parse.urlsplit(other[0][2]).query)["sdk"][0])

    def test_caddy_probes_exercise_business_key_and_sdk_in_all_three_streams(self):
        results, sent, paths = self.ingest_run()
        self.assertFalse(results.failures, results.failures)
        self.assertEqual(len(paths), 3)
        expected_sdk = canary.urllib.parse.parse_qs(canary.urllib.parse.urlsplit(sent[0][2]).query)["sdk"]
        for path in paths:
            query = canary.urllib.parse.parse_qs(canary.urllib.parse.urlsplit(path).query)
            self.assertEqual(query["business_key"], [sent[0][0]["business_key"]])
            self.assertEqual(query["sdk"], expected_sdk)

    def test_ingest_canary_rejects_business_key_and_sdk_leaks_in_every_surface(self):
        for label in ("business_key", "sdk"):
            for source in ("response", "response headers", "all columns", "decoded payload", "business key store", "Rust",
                           "events_raw", "events_raw_staging", "quarantine", "worker"):
                with self.subTest(label=label, source=source):
                    results, _, _ = self.ingest_run(source, label)
                    self.assertTrue(any(f"raw classes absent ({label})" in message for message in results.failures),
                                    results.failures)
            for field in ("msg", "future_field"):
                with self.subTest(label=label, field=field):
                    value = "order-0001" if label == "business_key" else "node/123.456.789"
                    source = json.dumps({"request": {"uri": "/control"}, field: value})
                    results = canary.Results()
                    with contextlib.redirect_stdout(io.StringIO()):
                        canary.check_caddy_stream(results, "Caddy", source, ("control",), {label: value[::-1]})
                    self.assertEqual(results.failures, [f"Caddy: raw classes absent ({label})"])

    def test_journal_acceptance_requires_the_expected_event_id_and_server_key_flag(self):
        for change, expected in (
            ("wrong accepted ID", "journal.event: exactly accepted canary rows; refusals leave none"),
            ("missing business-key flag", "journal.event: server business-key flag matches accepted event ID"),
            ("missing business-key tag", "journal.dedup_business_key: one 16-byte tag, only for the server event"),
        ):
            with self.subTest(change=change):
                results, _, _ = self.ingest_run(change)
                self.assertIn(expected, results.failures)

    def test_clickhouse_queries_name_the_configured_database_and_report_server_errors(self):
        seen = []

        def refuse(request, **kwargs):
            seen.append(canary.urllib.parse.parse_qs(canary.urllib.parse.urlsplit(request.full_url).query))
            body = io.BytesIO(b"Code: 60. DB::Exception: Unknown table expression identifier 'events_raw'. (UNKNOWN_TABLE)\n")
            raise canary.urllib.error.HTTPError(request.full_url, 404, "Not Found", {}, body)

        with mock.patch.dict(canary.os.environ, {"METRILARK__CLICKHOUSE__URL": "http://fixture.invalid",
                                                "METRILARK__CLICKHOUSE__PASSWORD": "fixture-secret",
                                                "METRILARK__CLICKHOUSE__DATABASE": "metrilark_ci"}), \
                mock.patch.object(canary.urllib.request, "urlopen", side_effect=refuse), \
                self.assertRaises(canary.ClickHouseError) as raised:
            canary.clickhouse("SELECT count() FROM events_raw", {"r": "x"})
        self.assertEqual(seen[0]["database"], ["metrilark_ci"])
        self.assertIn("HTTP 404", str(raised.exception))
        self.assertIn("UNKNOWN_TABLE", str(raised.exception))
        self.assertNotIn("fixture-secret", str(raised.exception))

    def test_skip_ingest_is_refused_outside_unsafe_linux(self):
        for platform, ci in (("darwin", "false"), ("linux", "true")):
            with self.subTest(platform=platform, ci=ci), mock.patch.object(canary.sys, "platform", platform), \
                    mock.patch.dict(canary.os.environ, {"CI": ci}), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                canary.main(["--skip-ingest"])

    def test_skip_ingest_preserves_both_database_canaries(self):
        pg_logs = {}

        def docker(args, **kwargs):
            service = next(service for service in ("clickhouse", "control-pg", "journal-pg") if service in args)
            if "psql" in args:
                pg_logs[service] = re.search(r'SELECT \* FROM "(control_[a-z0-9]+)"', kwargs["input"])[1]
                return canary.subprocess.CompletedProcess(args, 0, "", "duplicate key")
            return canary.subprocess.CompletedProcess(args, 0, pg_logs.get(service, ""), "")

        def clickhouse(request, **kwargs):
            query = request.data.decode()
            values = canary.urllib.parse.parse_qs(canary.urllib.parse.urlsplit(request.full_url).query)
            if "SELECT name FROM system.tables" in query:
                output = "query_log"
            elif "position(toString" in query:
                output = "1" if values["param_r"][0][::-1].startswith("control_") else "0"
            else:
                output = ""
            return contextlib.nullcontext(io.BytesIO(output.encode()))

        output = io.StringIO()
        with mock.patch.dict(canary.os.environ, {"METRILARK__CLICKHOUSE__URL": "http://fixture.invalid",
                                                "METRILARK__CLICKHOUSE__PASSWORD": "fixture-only", "CI": "false"}), \
                mock.patch.object(canary.sys, "platform", "linux"), \
                mock.patch.object(canary.urllib.request, "urlopen", side_effect=clickhouse), \
                mock.patch.object(canary.subprocess, "run", side_effect=docker), \
                contextlib.redirect_stdout(output):
            self.assertEqual(canary.main(["--skip-ingest"]), 0)
        self.assertEqual(set(pg_logs), {"control-pg", "journal-pg"})
        self.assertIn("ClickHouse (enforced)", output.getvalue())
        self.assertIn("ingest/Caddy and ClickHouse raw/quarantine: skipped (--skip-ingest)", output.getvalue())
        self.assertIn("privacy canary: database checks passed; ingest/Caddy/raw/quarantine skipped", output.getvalue())


class ReportCanaryTests(unittest.TestCase):
    """Offline checks of the report-API canary: pure helpers, red cases and the whole run with fakes."""

    values = reports.CallerValues.new("0123456789abcdef0123")
    needles = {"email": "canary.0123@example.test"[::-1]}
    base = "/api/v1/orgs/org_x/projects/prj_x"
    query = reports.period_query(datetime.date(2026, 12, 1), datetime.date(2026, 12, 2))

    def test_ingest_wires_the_report_step_into_the_worker_cycle_with_the_allowed_marker(self):
        case = CanaryTests()
        results, sent, _ = case.ingest_run()
        self.assertEqual(results.failures, [])
        self.assertEqual(case.report_run.call_count, 1)
        url = sent[0][0]["url"]
        value = url.split("utm_campaign=", 1)[1].split("#", 1)[0]
        self.assertRegex(value, r"^allowed-[0-9a-f]{16}$")

    def test_typeid_is_the_inverse_of_the_contract_decoding(self):
        text = "0192f5c0-1234-7abc-8def-0123456789ab"
        encoded = reports.typeid("org", text)
        self.assertRegex(encoded, r"^org_[0-9a-hjkmnp-tv-z]{26}$")
        value = 0
        for char in encoded.split("_", 1)[1]:
            value = value * 32 + reports.TYPEID_ALPHABET.index(char)
        self.assertEqual(f"{value:032x}", text.replace("-", ""))

    def test_filter_expression_percent_encodes_the_hostile_value(self):
        expression = reports.filter_expression("utm_campaign", "is", self.values.hostile)
        self.assertTrue(expression.startswith("utm_campaign:is:"))
        for raw in ("'", '"', "\\", " ", "/*", ";"):
            self.assertNotIn(raw, expression.split(":", 2)[2])
        self.assertIn(self.values.hostile_tag, expression)

    def test_calls_cover_every_route_with_caller_values_and_each_value_class(self):
        calls = reports.value_calls(self.base, self.query, self.values, "fnl_x") + reports.refusal_calls(
            self.base, self.query, self.values.plain)
        routes = {call.path.removeprefix(self.base).split("/")[2] for call in calls}
        self.assertEqual(routes, {"overview", "goals", "timeseries", "breakdown", "range-estimate", "funnels"})
        text = "\n".join(call.url_path() for call in calls)
        self.assertIn("search=", text)
        self.assertIn(urllib.parse.quote_plus(self.values.hostile), text)
        self.assertTrue(all(call.expect for call in calls))
        hostile = [call for call in calls if "hostile" in call.name and "prop" not in call.name and "funnel" not in call.name]
        self.assertTrue(hostile and all(call.expect == frozenset({200}) for call in hostile))
        self.assertTrue(all(call.expect <= {404, 422} for call in calls if call.name.startswith("refused")))
        self.assertEqual(len({call.name for call in calls}), len(calls))

    def test_applied_filters_are_the_only_place_a_success_may_echo_the_value(self):
        document = {"data": {"filters": [{"values": [self.values.plain]}], "rows": [{"value": "x"}]}}
        echo = reports.Reply(200, {}, json.dumps(document).encode())
        self.assertNotIn(self.values.plain, reports.scannable_body(echo))
        deeper = {"data": {"rows": [{"value": self.values.plain}], "filters": []}}
        self.assertIn(self.values.plain, reports.scannable_body(reports.Reply(200, {}, json.dumps(deeper).encode())))
        error = reports.Reply(422, {}, json.dumps({"code": "x", "filters": [self.values.plain]}).encode())
        self.assertIn(self.values.plain, reports.scannable_body(error))

    def test_status_problem_names_server_errors_and_unexpected_codes(self):
        call = reports.ReportCall("overview hostile", "/p", (), frozenset({200}))
        self.assertIsNone(reports.status_problem(call, 200))
        self.assertIn("server error", reports.status_problem(call, 500))
        self.assertIn("server error", reports.status_problem(call, 503))
        self.assertIn("expected [200]", reports.status_problem(call, 422))

    def replies_run(self, reply):
        calls = [reports.ReportCall("overview plain", "/p", (), frozenset({200, 422}))]
        results = canary.Results()
        probes = reports.Probes(check_source=canary.check_source, clickhouse=None, clickhouse_hits=None)
        with contextlib.redirect_stdout(io.StringIO()):
            reports.check_replies(results, probes, calls, [reply], {**self.needles, **self.values.never_stored()})
        return results.failures

    def test_clean_replies_pass(self):
        ok = reports.Reply(200, {"x-request-id": "r"}, json.dumps({"data": {"rows": []}}).encode())
        self.assertEqual(self.replies_run(ok), [])

    def test_a_marker_in_an_error_body_or_a_success_body_outside_filters_fails(self):
        for status, body in ((422, {"code": "invalid", "message": f"bad {self.values.plain}"}),
                             (200, {"data": {"rows": [self.values.hostile_tag]}}),
                             (200, {"data": {"rows": ["canary.0123@example.test"]}})):
            with self.subTest(status=status):
                self.assertTrue(self.replies_run(reports.Reply(status, {}, json.dumps(body).encode())))

    def test_a_marker_in_a_reply_header_fails_and_so_does_a_non_json_body(self):
        header = reports.Reply(200, {"x-leak": self.values.plain}, b"{}")
        self.assertTrue(self.replies_run(header))
        self.assertTrue(self.replies_run(reports.Reply(200, {}, b"not json")))

    def test_server_errors_fail_even_when_the_body_is_clean(self):
        self.assertTrue(self.replies_run(reports.Reply(503, {}, b'{"code":"temporarily_unavailable"}')))
        self.assertTrue(self.replies_run(reports.Reply(500, {}, b'{"code":"internal_error"}')))

    def test_session_sql_seeds_a_viewer_of_the_canary_organization_only(self):
        sql = reports.session_sql("u", "e@example.test", "ab" * 32, "o")
        self.assertIn("'viewer'", sql)
        self.assertEqual(sql.count("INSERT INTO"), 3)
        self.assertIn("decode('" + "ab" * 32 + "', 'hex')", sql)

    def test_project_today_follows_the_project_zone(self):
        now = datetime.datetime(2026, 12, 1, 23, 30, tzinfo=datetime.timezone.utc)
        self.assertEqual(reports.project_today("UTC", now), datetime.date(2026, 12, 1))
        self.assertEqual(reports.project_today("Europe/Kyiv", now), datetime.date(2026, 12, 2))

    def test_allowed_marker_stays_under_the_secret_heuristic_length(self):
        self.assertLess(len(reports.allowed_marker("0123456789abcdef0123")), 32)

    def test_allowed_marker_is_never_a_needle(self):
        raw = canary.canary_values("0123456789abcdef0123", "key", "mlk_prod_dt_x")
        self.assertIn(reports.allowed_marker("0123456789abcdef0123"), raw["url"])
        self.assertFalse(any(reports.allowed_marker("0123456789abcdef0123") == value for value in raw.values()))
        self.assertNotIn(self.values.plain, "".join(raw.values()))

    def run_report(self, *, api_leak=False, spliced=False, silent_query_log=False, echoed=False, hits=(),
                   exit_code=None, empty_rows=False, no_echo=False, shutdown_leak=False):
        """The whole report step with a fake fixture, process, API and ClickHouse."""
        sql, fetched = [], []
        process = SimpleNamespace(child=SimpleNamespace(poll=lambda: exit_code), lines=["api started\n"], stop=lambda: None)
        if shutdown_leak:
            process.stop = lambda: process.lines.append(json.dumps({"filter": self.values.plain}) + "\n")
        if api_leak:
            process.lines.append(json.dumps({"filter": self.values.plain}) + "\n")
        fixture = SimpleNamespace(
            public_id="pid", ports=SimpleNamespace(api=18080, api_ops=18180), cluster=SimpleNamespace(port=15432),
            organization_id=lambda: "0192f5c0-1234-7abc-8def-0123456789ac",
            control_sql=lambda text: (sql.append(text), "0192f5c0-1234-7abc-8def-0123456789ab\tUTC")[1])
        support = SimpleNamespace(
            RealProcess=lambda name, env: (sql.append(("process", name, env)), process)[1],
            wait_for=lambda predicate, seconds=0: predicate(),
            request=lambda *args, **kwargs: SimpleNamespace(status=200),
            sibling=lambda name: (canary.support().sibling(name) if name == "privacy_canary_raw"
                                  else SimpleNamespace(DATABASE="metrilark_control")))
        allowed = self.values.allowed

        plain = self.values.plain

        def refused(path):
            params = ("environment", "from", "timezone", "goal_id", "metric", "report", "filter")
            return (any(f"{name}={plain}" in path for name in params)
                    or f"/breakdown/{plain}" in path or "/breakdown/prop%3A" in path or f"/funnels/{plain}" in path)

        part = allowed[:12]

        def reply(port, path, cookie, **kwargs):
            fetched.append(path)
            if "/funnels/fnl_" in path:
                return reports.Reply(404, {}, json.dumps({"code": "not_found"}).encode())
            if refused(path):
                body = {"code": "validation_failed", "details": plain if echoed else "x"}
                return reports.Reply(422, {}, json.dumps(body).encode())
            query = canary.urllib.parse.parse_qs(canary.urllib.parse.urlsplit(path).query)
            filters = [] if no_echo else [{"expression": value} for value in query.get("filter", [])]
            found = part in path and not empty_rows
            rows = [{"value": allowed}] if found or (
                "breakdown/utm_campaign" in path and not query.get("filter") and not query.get("search")
                and not empty_rows) else []
            return reports.Reply(200, {}, json.dumps({"data": {"filters": filters, "rows": rows}}).encode())

        counter = iter(range(10, 1000))

        def clickhouse(query, params=None, settings=None):
            if "ingest_checkpoint" in query:
                return reports.STREAM_PREFIX + "abc"
            if "count() FROM system.query_log" in query and "position" in query:
                return "1" if spliced else "0"
            if "count() FROM system.query_log" in query:
                return "5" if silent_query_log else str(next(counter))
            return ""

        probes = reports.Probes(check_source=canary.check_source, clickhouse=clickhouse,
                                clickhouse_hits=lambda needle: list(hits))
        results = canary.Results()
        printed = io.StringIO()
        try:
            with mock.patch.object(reports, "fetch", side_effect=reply), contextlib.redirect_stdout(printed):
                reports.run(results, fixture, probes, self.values, self.needles, support)
        finally:
            self.printed = printed.getvalue()
        return results, sql, fetched

    def test_whole_report_step_is_green_on_a_clean_run_and_reads_the_workers_stream(self):
        results, sql, fetched = self.run_report()
        self.assertEqual(results.failures, [])
        process = next(item for item in sql if isinstance(item, tuple))
        self.assertEqual(process[2]["METRILARK__PROCESSING__STREAM"], reports.STREAM_PREFIX + "abc")
        self.assertGreater(len(fetched), 50)

    def test_whole_report_step_fails_on_each_leak_class(self):
        cases = {"API log": {"api_leak": True}, "API log written at shutdown": {"shutdown_leak": True},
                 "empty rows": {"empty_rows": True}, "no filter echo": {"no_echo": True}, "query text": {"spliced": True},
                 "no query_log control": {"silent_query_log": True}, "error echo": {"echoed": True},
                 "system log": {"hits": ("system.query_log (1 rows)",)}}
        for label, flags in cases.items():
            with self.subTest(label):
                results, _, _ = self.run_report(**flags)
                self.assertTrue(results.failures, label)

    def test_each_control_names_itself_when_it_goes_red(self):
        expected = {"empty_rows": "rows carry the stored value", "no_echo": "filter echo carried the value",
                    "silent_query_log": "gained report-role rows", "shutdown_leak": "API stdout+stderr: raw classes absent"}
        for flag, text in expected.items():
            with self.subTest(flag):
                results, _, _ = self.run_report(**{flag: True})
                self.assertTrue(any(text in failure for failure in results.failures), (flag, results.failures[:3]))

    def test_leak_search_ignores_case(self):
        results = canary.Results()
        with contextlib.redirect_stdout(io.StringIO()):
            clean = canary.check_source(results, "t", "UPPER-Marker-1", None, {"m": "upper-marker-1"[::-1]})
        self.assertFalse(clean)

    def test_an_api_that_stopped_reports_its_exit_code_and_its_clean_tail(self):
        with self.assertRaises(RuntimeError):
            self.run_report(exit_code=78)
        self.assertIn("api exited with code 78", self.printed)
        self.assertIn("api| api started", self.printed)

    def test_an_api_that_stopped_with_a_leak_in_its_output_withholds_the_tail(self):
        with self.assertRaises(RuntimeError):
            self.run_report(exit_code=78, api_leak=True)
        self.assertIn("exited with code 78", self.printed)
        self.assertNotIn(self.values.plain, self.printed)
        self.assertIn("withheld", self.printed)

    def test_a_running_api_prints_no_exit_report(self):
        self.run_report()
        self.assertNotIn("exited with code", self.printed)

    def test_api_settings_use_the_fixture_ports_a_trust_role_and_no_real_secret(self):
        fixture = SimpleNamespace(ports=SimpleNamespace(api=18080, api_ops=18180), cluster=SimpleNamespace(port=15432))
        settings = reports.api_settings(fixture, "db", "stream-1")
        self.assertEqual(settings["METRILARK__CONTROL_DB__USER"], "cp_api")
        self.assertEqual(settings["METRILARK__CONTROL_DB__PORT"], "15432")
        self.assertTrue(settings["METRILARK__API__LISTEN_ADDR"].endswith(":18080"))
        self.assertTrue(all(key.startswith("METRILARK__") for key in settings))
        self.assertTrue(all("fake" in value or "unused" in value for key, value in settings.items() if "SECRET" in key or "PASSWORD" in key or "MASTER__" in key))


if __name__ == "__main__":
    unittest.main()
