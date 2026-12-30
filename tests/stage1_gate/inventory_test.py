"""Offline regression checks for inventory completeness and runner boundaries."""
from __future__ import annotations

import contextlib
import io
import json
import re
import runpy
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
INVENTORY = runpy.run_path(str(HERE / "inventory.py"))
SCENARIOS = runpy.run_path(str(HERE / "scenarios.py"))
SUPPORT = runpy.run_path(str(HERE / "support.py"))
ROOT = HERE.parents[1]


class InventoryTests(unittest.TestCase):
    def test_enumeration_description_matches_ci_sample_budget(self) -> None:
        description = (ROOT / "scripts/ci.sh").read_text()
        steps = (ROOT / "scripts/ci/steps.sh").read_text()
        self.assertIn("E2E 1000 samples/class/operation, A/A 3 × 200", description)
        self.assertIn("--samples 1000 --warmup 10 --aa-runs 3 --aa-samples 200", steps)

    def test_generated_parity_and_complete_route_contract_bijection(self) -> None:
        actual = INVENTORY["generate"]()
        self.assertEqual(actual, json.loads((HERE / "inventory.json").read_text()))
        routes = INVENTORY["implemented_routes"]()
        operations = {op["operationId"]: op for op in actual["operations"] if op["implemented"]}
        self.assertEqual(set(operations), {route["operationId"] for route in routes})
        for route in routes:
            self.assertEqual((operations[route["operationId"]]["method"], operations[route["operationId"]]["path"]),
                             (route["method"], route["path"]))
        self.assertTrue(all(op["owner_ticket"].count("-") == 1 and "x" not in op["owner_ticket"] for op in actual["operations"]))

    def test_new_operation_requires_explicit_scenario(self) -> None:
        data = INVENTORY["generate"]()
        changed = {**data, "operations": [*data["operations"], {"implemented": True, "operationId": "newOperation"}]}
        with self.assertRaisesRegex(ValueError, "newOperation"):
            SCENARIOS["coverage"](changed)

    def test_only_billing_webhook_exempt(self) -> None:
        # 4-04 S6 mounts the webhook; it stays the single CSRF exemption.
        inventory = INVENTORY["generate"]()
        exemptions = [op for op in inventory["operations"] if op["csrf"] == "billing-webhook-exempt"]
        self.assertEqual([op["operationId"] for op in exemptions], ["receiveBillingWebhook"])
        self.assertTrue(exemptions[0]["implemented"])
        self.assertNotIn("receiveBillingWebhook", [item["operationId"] for item in inventory["deferred"]])

    def test_import_graph_includes_layout_and_client_reads(self) -> None:
        pages = {page["path"]: page for page in INVENTORY["generate"]()["pages"]}
        self.assertIn("listMembers", pages["/o/[org]/team"]["read_operations"])
        self.assertIn("listOrganizations", pages["/o/[org]/team"]["read_operations"])
        self.assertIn("listMySessions", pages["/account"]["read_operations"])
        self.assertTrue(pages["/recover"]["fragment_token"])

    def next_pages(self, *directories: str) -> list[dict[str, object]]:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for directory in directories:
                page = root / "frontend/src/app" / directory / "page.tsx"
                page.parent.mkdir(parents=True, exist_ok=True)
                page.write_text("export default function Page() { return null; }\n")
            return INVENTORY["page_operations"](root, [])

    def test_route_groups_are_not_part_of_the_url(self) -> None:
        pages = {page["source"]: page for page in self.next_pages(
            "(start)", "(start)/login", "o/[org]/(admin)/team", "(mail)/recover/(form)")}
        self.assertEqual({source: page["path"] for source, page in pages.items()}, {
            "frontend/src/app/(start)/page.tsx": "/",
            "frontend/src/app/(start)/login/page.tsx": "/login",
            "frontend/src/app/o/[org]/(admin)/team/page.tsx": "/o/[org]/team",
            "frontend/src/app/(mail)/recover/(form)/page.tsx": "/recover"})
        self.assertEqual([page["path"] for page in pages.values() if page["fragment_token"]], ["/recover"])

    def test_two_pages_for_one_url_fail_closed(self) -> None:
        for first, second, url in (("(start)", "", "/"), ("(a)/login", "(b)/login", "/login")):
            with self.subTest(url=url), self.assertRaisesRegex(ValueError, f"two Next pages for {url}: ") as caught:
                self.next_pages(first, second)
            for directory in (first, second):
                self.assertIn(str(Path("frontend/src/app") / directory / "page.tsx"), str(caught.exception))

    def test_unsupported_next_segment_fails_closed(self) -> None:
        for directory in ("feed/(.)photo", "(..)(..)photo", "@modal/login", "_drafts/login"):
            with self.subTest(directory=directory), self.assertRaisesRegex(ValueError, "unsupported Next route segment"):
                self.next_pages(directory)

    def test_unmounted_operation_not_reported_implemented(self) -> None:
        source = ROOT / "crates/api/src/tenancy/routes.rs"
        original = source.read_text()
        fake = '\nconst UNMOUNTED: &[Operation] = &[op("fake", "/api/fake", MethodFilter::POST, "POST")];\n'
        read = Path.read_text
        def altered(path: Path, *args: object, **kwargs: object) -> str:
            return original + fake if path == source else read(path, *args, **kwargs)
        with patch.object(Path, "read_text", altered):
            self.assertNotIn("fake", {op["operationId"] for op in INVENTORY["implemented_routes"]()})

    def test_extra_route_registration_fails_closed(self) -> None:
        source = ROOT / "crates/api/src/http.rs"
        original = source.read_text()
        read = Path.read_text
        def altered(path: Path, *args: object, **kwargs: object) -> str:
            return original + '\nrouter.route("/api/bypass", handler);' if path == source else read(path, *args, **kwargs)
        with patch.object(Path, "read_text", altered), self.assertRaisesRegex(ValueError, "outside mounted"):
            INVENTORY["implemented_routes"]()

    def test_route_without_openapi_fails_closed(self) -> None:
        source = ROOT / "crates/api/src/tenancy/routes.rs"
        original = source.read_text().replace('"listMembers",', '"listMembersUnknown",', 1)
        read = Path.read_text
        def altered(path: Path, *args: object, **kwargs: object) -> str:
            return original if path == source else read(path, *args, **kwargs)
        with patch.object(Path, "read_text", altered), self.assertRaisesRegex(ValueError, "outside OpenAPI"):
            INVENTORY["generate"]()

    def test_changed_router_composition_fails_closed(self) -> None:
        source = ROOT / "crates/api/src/http.rs"
        original = source.read_text().replace(".chain(crate::tenancy::routes::ACCOUNT_OPERATIONS)", "")
        read = Path.read_text
        def altered(path: Path, *args: object, **kwargs: object) -> str:
            return original if path == source else read(path, *args, **kwargs)
        with patch.object(Path, "read_text", altered), self.assertRaisesRegex(ValueError, "composition"):
            INVENTORY["implemented_routes"]()

    def test_differences_have_reproduction_and_nonzero_exit(self) -> None:
        evidence = SUPPORT["Evidence"]()
        def broken() -> None:
            raise AssertionError("observed status 200, expected 403")
        with contextlib.redirect_stdout(io.StringIO()):
            evidence.check("test", "403", broken, "route.rs:12", "GET /api/foreign")
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            self.assertEqual(evidence.write(output, {"deferred": []}), 1)
            result = json.loads((output / "http-results.json").read_text())
        self.assertIsNone(result["stage_verdict"])
        self.assertEqual(result["scenarios"][0]["candidate_finding"]["repro"], "GET /api/foreign")


class StableEvidenceTests(unittest.TestCase):
    def check_inventory(self, replacements: dict[Path, str]) -> tuple[int, str]:
        read = Path.read_text
        def altered(path: Path, *args: object, **kwargs: object) -> str:
            return replacements[path] if path in replacements else read(path, *args, **kwargs)
        output = io.StringIO()
        with patch.object(Path, "read_text", altered), patch("sys.argv", ["inventory.py", "--check"]):
            with contextlib.redirect_stdout(output):
                status = INVENTORY["main"]()
        return status, output.getvalue()

    def test_check_survives_blank_prefix_in_every_evidence_source(self) -> None:
        files = [ROOT / file for file in INVENTORY["EVIDENCE_FILES"]]
        groups = [[file] for file in files] + [files]
        for group in groups:
            with self.subTest(files=[str(file.relative_to(ROOT)) for file in group]):
                status, output = self.check_inventory({file: "\n" + file.read_text() for file in group})
                self.assertEqual(status, 0, output)
                self.assertIn("inventory checked: 104 contract operations, 100 implemented, 32 Next pages", output)

    def test_check_rejects_renamed_operation_id_before_regeneration(self) -> None:
        file = ROOT / "docs/contracts/api.openapi.yaml"
        changed = file.read_text().replace("operationId: getSession", "operationId: renamedSession", 1)
        status, output = self.check_inventory({file: changed})
        self.assertEqual(status, 1)
        self.assertIn("missing inventory evidence anchor", output)
        self.assertIn("getSession", output)

    def test_check_rejects_missing_ambiguous_and_changed_source_blocks(self) -> None:
        index = INVENTORY["evidence_index"]()
        for file, blocks in index.items():
            block = next(block for block in blocks if block[2].startswith(
                "operationId=getSession" if file.endswith(".yaml") else "section=### 9." if "/adr/" in file else
                "operation=" if file.endswith(".rs") else ""))
            source = (ROOT / file).read_text()
            fragment = block[3]
            changed = (fragment.replace('"', ' "', 1) if file.endswith(".rs") else
                       fragment.replace("|", "| changed ", 1) if file.endswith("README.md") else
                       fragment.replace("\n", "\n      changed fragment\n", 1))
            duplicate = fragment + (",\n" if file.endswith(".rs") else "\n") + fragment
            mutations = (("missing", ""), ("ambiguous", duplicate),
                         ("hash mismatch", changed))
            for expected, replacement in mutations:
                with self.subTest(file=file, expected=expected):
                    status, output = self.check_inventory({ROOT / file: source.replace(fragment, replacement, 1)})
                    self.assertEqual(status, 1, output)
                    self.assertIn(expected, output)

    def test_check_preserves_literal_whitespace_and_duplicate_metadata_strictness(self) -> None:
        file = ROOT / "crates/api/src/http.rs"
        changed = file.read_text().replace('name: "getSession",', 'name: "getSession ",', 1)
        status, output = self.check_inventory({file: changed})
        self.assertEqual(status, 1)
        self.assertIn("hash mismatch", output)
        file = ROOT / "docs/contracts/api.openapi.yaml"
        changed = file.read_text().replace("      operationId: getSession", "      operationId: getSession\n      operationId: getSession", 1)
        status, output = self.check_inventory({file: changed})
        self.assertEqual(status, 1)
        self.assertIn("ambiguous", output)
        self.assertNotEqual(INVENTORY["fragment_hash"]("description: |\n  first\n\n  second"),
                            INVENTORY["fragment_hash"]("description: |\n  first\n  second"))

    def test_check_still_compares_all_semantic_fields_and_rejects_unknown_evidence(self) -> None:
        original = (HERE / "inventory.json").read_text()
        for field, replacement in (("method", "CHANGED"), ("responses", [418]), ("required_role", "owner"),
                                   ("contract_evidence", "docs/contracts/api.openapi.yaml:1")):
            data = json.loads(original)
            data["operations"][0][field] = replacement
            with self.subTest(field=field):
                status, output = self.check_inventory({HERE / "inventory.json": json.dumps(data, ensure_ascii=False, indent=2) + "\n"})
                self.assertEqual(status, 1)
                self.assertIn("unknown inventory evidence anchor" if field.endswith("evidence") else "inventory mismatch", output)
        data = json.loads(original)
        data["features"][0]["sha256"] = "0" * 64
        status, output = self.check_inventory({HERE / "inventory.json": json.dumps(data, ensure_ascii=False, indent=2) + "\n"})
        self.assertEqual(status, 1)
        self.assertIn("inventory mismatch", output)


class RustEntryEvidenceTests(unittest.TestCase):
    def changed_index(self, file: str, source: str) -> dict[str, list[tuple[int, int, str, str]]]:
        read = Path.read_text
        def altered(path: Path, *args: object, **kwargs: object) -> str:
            return source if path == ROOT / file else read(path, *args, **kwargs)
        with patch.object(Path, "read_text", altered):
            return INVENTORY["evidence_index"]()

    def anchors(self, file: str) -> list[str]:
        data = json.loads((HERE / "inventory.json").read_text())
        return [op["route_evidence"] for op in data["operations"]
                if op["route_evidence"] and op["route_evidence"].startswith(file + "#")]

    def test_entry_insertion_in_every_array_preserves_all_existing_anchors(self) -> None:
        index = INVENTORY["evidence_index"]()
        total = 0
        for file, blocks in index.items():
            if not file.endswith(".rs"):
                continue
            anchors = self.anchors(file)
            total += len(anchors)
            self.assertTrue(all("#operation%3D" in anchor for anchor in anchors))
            source = (ROOT / file).read_text()
            for array in re.finditer(r"pub const (\w+):\s*&\[Operation\]\s*=\s*&\[", source):
                insertion = '\n    op("unknownRoute", "/api/unknown", MethodFilter::POST, "POST"),'
                changed = source[:array.end()] + insertion + source[array.end():]
                altered = self.changed_index(file, changed)
                with self.subTest(file=file, array=array[1]):
                    for anchor in anchors:
                        self.assertEqual(INVENTORY["resolve_evidence"](anchor, index=altered)[0], file)
                    status, output = StableEvidenceTests().check_inventory({ROOT / file: changed})
                    self.assertEqual(status, 1, output)
                    self.assertIn("outside OpenAPI", output)
        self.assertEqual(total, 100)

    def test_path_or_method_mutation_invalidates_only_selected_entry(self) -> None:
        index = INVENTORY["evidence_index"]()
        for file, blocks in index.items():
            if not file.endswith(".rs"):
                continue
            source = (ROOT / file).read_text()
            entries = [block for block in blocks if block[2].startswith("operation=")]
            for block in entries:
                changes = [block[3].replace('"/api/', '"/api/changed/', 1)]
                if "MethodFilter::" in block[3]:
                    changes.append(re.sub(r"MethodFilter::\w+", "MethodFilter::OPTIONS", block[3], count=1))
                for fragment in changes:
                    altered = self.changed_index(file, source.replace(block[3], fragment, 1))
                    selected = INVENTORY["stable_evidence"](f"{file}:{block[0]}", index)
                    with self.subTest(file=file, operation=block[2], fragment=fragment):
                        for anchor in self.anchors(file):
                            if anchor == selected:
                                with self.assertRaisesRegex(ValueError, "hash mismatch"):
                                    INVENTORY["resolve_evidence"](anchor, index=altered)
                            else:
                                INVENTORY["resolve_evidence"](anchor, index=altered)

    def test_entry_identity_is_unique_across_arrays_and_hashes_original_comments(self) -> None:
        file = "crates/api/src/tenancy/routes.rs"
        source = (ROOT / file).read_text()
        index = INVENTORY["evidence_index"]()
        block = next(block for block in index[file] if block[2] == "operation=deleteMe")
        anchor = INVENTORY["stable_evidence"](f"{file}:{block[0]}", index)
        changed = source.replace('pub const TENANCY_OPERATIONS: &[Operation] = &[',
                                 'pub const TENANCY_OPERATIONS: &[Operation] = &[' + block[3] + ',', 1)
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            INVENTORY["resolve_evidence"](anchor, index=self.changed_index(file, changed))
        fragment = block[3].replace('"deleteMe",', '"deleteMe",\n    // internal evidence comment\n', 1)
        altered = self.changed_index(file, source.replace(block[3], fragment, 1))
        changed_block = next(item for item in altered[file] if item[2] == block[2])
        self.assertEqual(changed_block[3], fragment)
        with self.assertRaisesRegex(ValueError, "hash mismatch"):
            INVENTORY["resolve_evidence"](anchor, index=altered)


class ResponseTests(unittest.TestCase):
    def response(self, status: int = 403, code: str = "not_member", raw: bytes = b"{}") -> object:
        request_id = "12345678-1234-4234-8234-123456789abc"
        return SUPPORT["Response"](status, {"cache-control": "no-store", "x-request-id": request_id},
            {"code": code, "message": "Denied", "request_id": request_id}, raw)

    def test_negative_response_rejects_wrong_code_and_leaked_field(self) -> None:
        operation = {"operationId": "getProject", "responses": [403]}
        with self.assertRaises(AssertionError):
            SCENARIOS["expected_response"](self.response(code="insufficient_role"), 403, "not_member", operation, SUPPORT)
        with self.assertRaisesRegex(AssertionError, "foreign data leaked"):
            SCENARIOS["expected_response"](self.response(raw=b'{"name":"Gate org B"}'), 403, "not_member", operation, SUPPORT, ("Gate org B",))

    def test_negative_response_rejects_undocumented_status(self) -> None:
        with self.assertRaisesRegex(AssertionError, "missing from OpenAPI"):
            SCENARIOS["expected_response"](self.response(), 403, "not_member", {"operationId": "getProject", "responses": [200]}, SUPPORT)

    def test_every_implemented_id_route_has_specific_negative_coverage(self) -> None:
        inventory = INVENTORY["generate"]()
        coverage = SCENARIOS["coverage"](inventory)
        for operation in inventory["operations"]:
            if not operation["implemented"] or not operation["path_ids"]:
                continue
            names = coverage[operation["operationId"]]
            expected = ("foreign_org" if "org_id" in operation["path_ids"] else
                        "unknown_provider" if operation["csrf"] == "billing-webhook-exempt" else "session_idor")
            self.assertIn(expected, names)
        self.assertIn("foreign_body_member", coverage["transferOwnership"])

    def test_org_route_not_member_matrix_binds_every_cell_to_live_check(self) -> None:
        # G2-08: every mounted /v1/orgs/{org}/… × {foreign, nonexistent, deleted}
        # must have a live evidence cell (OpenAPI Forbidden / backlog 2-06).
        inventory = INVENTORY["generate"]()
        coverage = SCENARIOS["coverage"](inventory)
        cells = SCENARIOS["not_member_cells"](inventory)
        routes = SCENARIOS["org_routes"](inventory)
        self.assertEqual(len(routes), 70)
        self.assertEqual(len(cells), len(routes) * len(SCENARIOS["NOT_MEMBER_STATES"]))
        self.assertEqual(SCENARIOS["NOT_MEMBER_STATES"], ("foreign", "nonexistent", "deleted"))
        live = (HERE / "scenarios.py").read_text() + "\n" + (HERE / "run.py").read_text()
        self.assertIn('("a.not_member-matrix"', live)
        self.assertIn("def not_member_matrix(", live)
        self.assertIn("NONEXISTENT_ORG_ID", live)
        self.assertIn('f"a.not_member.{state}.{operation[\'operationId\']}"', live)
        seen = set()
        for operation_id, state, live_prefix in cells:
            with self.subTest(operation=operation_id, state=state):
                self.assertIn(f"{state}_org", coverage[operation_id])
                self.assertEqual(live_prefix, f"a.not_member.{state}.{operation_id}")
                seen.add((operation_id, state))
        self.assertEqual(len(seen), len(cells))
        for name in SCENARIOS["NOT_MEMBER_SCENARIOS"]:
            self.assertTrue(all(name in coverage[op["operationId"]] for op in routes))

    def test_not_member_exact_rejects_distinguishing_fields_and_wrong_code(self) -> None:
        # Exact body: only code/message/request_id; OpenAPI Forbidden forbids extras.
        operation = {"operationId": "getOrganization", "responses": [403]}
        rid = "12345678-1234-4234-8234-123456789abc"
        base = {"code": "not_member", "message": "Denied", "request_id": rid}
        ok = SUPPORT["Response"](403, {"cache-control": "no-store", "x-request-id": rid}, base, json.dumps(base).encode())
        self.assertEqual(SCENARIOS["not_member_exact"](ok, operation, SUPPORT),
                         {"code": "not_member", "message": "Denied"})
        leaked = {**base, "details": {"lifecycle_state": "deleted"}}
        with self.assertRaisesRegex(AssertionError, "distinguishing fields"):
            SCENARIOS["not_member_exact"](
                SUPPORT["Response"](403, {"cache-control": "no-store", "x-request-id": rid}, leaked, json.dumps(leaked).encode()),
                operation, SUPPORT)
        with self.assertRaises(AssertionError):
            SCENARIOS["not_member_exact"](
                SUPPORT["Response"](403, {"cache-control": "no-store", "x-request-id": rid},
                    {"code": "insufficient_role", "message": "Denied", "request_id": rid}, b"{}"),
                operation, SUPPORT)

    def test_not_member_matrix_live_runner_emits_every_matrix_cell(self) -> None:
        inventory = INVENTORY["generate"]()
        cells = {(operation_id, state) for operation_id, state, _ in SCENARIOS["not_member_cells"](inventory)}
        observed: list[tuple[str, str]] = []
        rid = "12345678-1234-4234-8234-123456789abc"
        payload = {"code": "not_member", "message": "Denied", "request_id": rid}

        class Client:
            def send(self, method: str, path: str, body: object = None) -> object:
                return SUPPORT["Response"](403, {"cache-control": "no-store", "x-request-id": rid},
                    payload, json.dumps(payload).encode())

        class Stack:
            def sql(self, statement: str) -> str:
                return "1"

        class Evidence:
            def check(self, scenario: str, expected: str, action: object, *args: object) -> None:
                _, _, state, operation_id = scenario.split(".", 3)
                observed.append((operation_id, state))
                action()

        viewer = Client()
        viewer.user_id = "usr_viewer"
        fixture = {
            "users": {"outsider": Client(), "bowner": Client(), "viewer": viewer},
            "a": {"org_id": "org_a", "project_id": "prj_a", "environment": "production",
                  "key_id": "key_a", "token_id": "rtk_a", "invitation_id": "inv_a", "user_id": "usr_a",
                  "property_deletion_id": "pdl_a", "goal_id": "goal_a", "funnel_id": "fnl_a", "checkout_id": "chk_a", "export_id": "exp_a",
                  "property_key": "key_a", "dimension": "path"},
            "b": {"org_id": "org_b", "project_id": "prj_b", "environment": "production",
                  "key_id": "key_b", "token_id": "rtk_b", "invitation_id": "inv_b", "user_id": "usr_b",
                  "property_deletion_id": "pdl_b", "goal_id": "goal_b", "funnel_id": "fnl_b", "checkout_id": "chk_b", "export_id": "exp_b",
                  "property_key": "key_b", "dimension": "path", "markers": ["Gate org B"]},
            "uid": lambda value: "00000000-0000-0000-0000-00000000000b",
        }
        fixtures = runpy.run_path(str(HERE / "fixtures.py"))

        @contextlib.contextmanager
        def fake_deletion(*args: object, **kwargs: object):
            yield

        runner = SCENARIOS["not_member_matrix"]
        original = runner.__globals__["LIFECYCLE"]
        runner.__globals__["LIFECYCLE"] = {"deletion_fixture": fake_deletion, "seed_state": lambda *a, **k: None}
        try:
            runner(Stack(), inventory, fixture, Evidence(), SUPPORT, fixtures)
        finally:
            runner.__globals__["LIFECYCLE"] = original
        self.assertEqual(set(observed), cells)
        self.assertEqual(len(observed), len(cells))

    def test_https_transport_uses_live_loopback_tls_and_closes(self) -> None:
        import urllib.parse
        calls = []
        class Connection:
            def __init__(self, host: str, port: int, **kwargs: object) -> None:
                calls.append((host, port, kwargs["timeout"]))
            def request(self, *args: object, **kwargs: object) -> None:
                calls.append(args)
            def getresponse(self) -> object:
                return self
            status = 200
            def read(self) -> bytes:
                return b'{"ok":true}'
            def getheaders(self) -> list[tuple[str, str]]:
                return [("Cache-Control", "no-store")]
            def close(self) -> None:
                calls.append("closed")
        stack = SUPPORT["Stack"].__new__(SUPPORT["Stack"])
        stack.base = urllib.parse.urlsplit("https://app.metrilark.localhost:41234")
        with patch.dict(SUPPORT["LIVE"], {"LoopbackTLS": Connection}):
            result = stack.wire("GET", "/api/session", None, {})
        self.assertEqual(result.payload, {"ok": True})
        self.assertEqual(calls[0], ("app.metrilark.localhost", 41234, 35))
        self.assertEqual(calls[-1], "closed")


class ReviewRegressionTests(unittest.TestCase):
    def mutate_source(self, file: str, replacement: str) -> object:
        source = ROOT / file
        read = Path.read_text
        def altered(path: Path, *args: object, **kwargs: object) -> str:
            return replacement if path == source else read(path, *args, **kwargs)
        return patch.object(Path, "read_text", altered)

    def test_multiline_route_and_nest_bypass_fail_closed(self) -> None:
        file = "crates/api/src/http.rs"
        original = (ROOT / file).read_text()
        for method in ("route", "nest", "route_service", "merge"):
            with self.subTest(method=method), self.mutate_source(file, original + f'\nrouter.{method}\n("/api/bypass", handler);'):
                with self.assertRaisesRegex(ValueError, "outside mounted"):
                    INVENTORY["implemented_routes"]()

    def test_rust_trivia_routes_fail_closed_without_stripping_string_urls(self) -> None:
        file = "crates/api/src/http.rs"
        original = (ROOT / file).read_text()
        for expression in ('router.route /*comment*/ ("/api/bypass", handler);',
                           'router. route("/api/bypass", handler);',
                           'router.nest /* outer /* nested */ comment */ ("/api/bypass", handler);',
                           "let a = " + chr(39) + chr(34) + chr(39) + '; router.route("/api/bypass", handler); let b = ' + chr(39) + chr(34) + chr(39) + ';'):
            with self.subTest(expression=expression), self.mutate_source(file, original + "\n" + expression):
                with self.assertRaisesRegex(ValueError, "outside mounted"):
                    INVENTORY["implemented_routes"]()
        literals = '\nconst URL: &str = "https://example.test/.route(";\nconst RAW: &str = r##"https://example.test/ /* .nest( */"##;'
        with self.mutate_source(file, original + literals):
            self.assertEqual(len(INVENTORY["implemented_routes"]()), 100)
        masked = INVENTORY["rust_code"]('let x = "https://x"; /* outer /* nested */ tail */ router. route(')
        self.assertNotIn("https", masked)
        self.assertNotIn("nested", masked)
        self.assertTrue(masked.endswith("router. route("))

    def test_conservative_registration_identifier_guard_rejects_raw_ufcs_and_references(self) -> None:
        file = "crates/api/src/http.rs"
        original = (ROOT / file).read_text()
        expressions = ('router.r#route("/api/bypass", handler);',
                       'Router::route(router, "/api/bypass", handler);',
                       'let register = Router::route; register(router, "/api/bypass", handler);',
                       'use Router::route as register;',
                       'let route = unused_value;',
                       'let register = Router::r#nest;',
                       'let register = Router::route_service;',
                       'let register = Router::nest_service;',
                       'let register = Router::merge;')
        for expression in expressions:
            with self.subTest(expression=expression), self.mutate_source(file, original + "\n" + expression):
                with self.assertRaisesRegex(ValueError, "unsupported registration identifier"):
                    INVENTORY["implemented_routes"]()

    def test_normative_owner_table_is_bijective_with_evidence(self) -> None:
        data = INVENTORY["generate"]()
        names = {operation["operationId"] for operation in data["operations"]}
        owners = INVENTORY["operation_owners"](ROOT, names)
        self.assertEqual(set(owners), names)
        self.assertEqual(len(owners), 104)
        for name, expected in {"preflightEvents": "1-01", "listPropertyKeys": "3-04", "approvePropertyKey": "3-04", "denyPropertyKey": "3-04"}.items():
            self.assertEqual(owners[name]["owner_ticket"], expected)
        lines = (ROOT / "docs/backlog/README.md").read_text().splitlines()
        for name, owner in owners.items():
            file, line = owner["owner_evidence"].rsplit(":", 1)
            self.assertEqual(file, "docs/backlog/README.md")
            self.assertIn(f"`{name}`", lines[int(line) - 1])
            self.assertIn(owner["owner_ticket"], lines[int(line) - 1])

    def test_normative_owner_table_missing_duplicate_and_extra_fail_closed(self) -> None:
        file = "docs/backlog/README.md"
        original = (ROOT / file).read_text()
        names = {operation["operationId"] for operation in INVENTORY["contract_operations"]()}
        for text, expected in ((original.replace('`ingestEvents`', '`missingIngestOwner`', 1), "mismatch"),
                               (original.replace('`ingestEvents`', '`ingestEvents`, `ingestEvents`', 1), "duplicate"),
                               (original.replace('`ingestEvents`', '`ingestEvents`, `unknownOperation`', 1), "extra")):
            with self.subTest(expected=expected), self.mutate_source(file, text), self.assertRaisesRegex(ValueError, expected):
                INVENTORY["operation_owners"](ROOT, names)

    def test_parenthesized_method_and_unknown_array_entry_fail_closed(self) -> None:
        file = "crates/api/src/http.rs"
        original = (ROOT / file).read_text()
        changed = original.replace("method: MethodFilter::GET,", "method: (MethodFilter::GET),", 1)
        with self.mutate_source(file, changed), self.assertRaisesRegex(ValueError, "unrecognized mounted entry"):
            INVENTORY["generate"]()
        changed = original.replace("pub const OPERATIONS: &[Operation] = &[", "pub const OPERATIONS: &[Operation] = &[unrecognized(),", 1)
        with self.mutate_source(file, changed), self.assertRaisesRegex(ValueError, "unrecognized mounted entry"):
            INVENTORY["generate"]()

    def test_all_next_pages_include_account_and_require_private_directive(self) -> None:
        advanced = runpy.run_path(str(HERE / "advanced.py"))
        pages = advanced["next_boundary_pages"](INVENTORY["generate"]())
        self.assertEqual(len(pages), 32)
        self.assertTrue({"/account", "/", "/login", "/organizations/new"} <= {page["path"] for page in pages})
        for header in ("no-store", "private, x-no-store", "no-store, x-private"):
            response = SUPPORT["Response"](200, {"cache-control": header}, None, b"")
            with self.subTest(header=header), self.assertRaisesRegex(AssertionError, "private and no-store"):
                advanced["validate_next_headers"](response, False, SUPPORT)
        advanced["validate_next_headers"](SUPPORT["Response"](200, {"cache-control": "private, no-store, max-age=0"}, None, b""), False, SUPPORT)
        with self.assertRaisesRegex(AssertionError, "Set-Cookie"):
            advanced["validate_next_headers"](SUPPORT["Response"](200, {"cache-control": "private, no-store", "set-cookie": "__Host-mlk_session=synthetic"}, None, b""), False, SUPPORT)

    def test_actual_next_scenarios_exercise_account_and_unscoped_pages(self) -> None:
        advanced = runpy.run_path(str(HERE / "advanced.py"))
        observed = []
        class Client:
            origin = "https://app.metrilark.localhost:8443"
            cookie, csrf, email = "old", "old-token", "fixture@example.test"
            def request(self, *args: object, **kwargs: object) -> dict[str, object]:
                if args[0] == "POST":
                    self.cookie, self.csrf = "new", "new-token"
                return {}
            def send(self, method: str, path: str, body: object = None, headers: dict[str, str] | None = None) -> object:
                observed.append((path, headers or {}))
                status, payload = 200, {}
                if (headers or {}).get("Cookie") == "old":
                    status, payload = 401, {"code": "unauthorized"}
                if method == "PATCH":
                    status, payload = 403, {"code": "csrf_invalid"}
                return SUPPORT["Response"](status, {"cache-control": "private, no-store", "referrer-policy": "no-referrer"}, payload, b"")
        inventory = INVENTORY["generate"]()
        evidence = SUPPORT["Evidence"]()
        fixture = {"users": {"owner": Client(), "outsider": Client()}, "b": {"org_id": "org-b", "project_id": "prj-b", "markers": ["tenant-b@example.test"]}}
        with contextlib.redirect_stdout(io.StringIO()):
            advanced["session_and_ssr"](None, inventory, fixture, evidence, SUPPORT)
        scenarios = {row["scenario"] for row in evidence.rows}
        self.assertIn("e.ssr./account", scenarios)
        self.assertIn("e.ssr./login", scenarios)
        self.assertIn("e.ssr./organizations/new", scenarios)
        for variant in ("ssr", "rsc", "prefetch"):
            self.assertEqual(len([name for name in scenarios if name.startswith(f"e.{variant}.")]), 32)
        page_calls = [headers for path, headers in observed if not path.startswith("/api/")]
        self.assertEqual(len(page_calls), 96)
        self.assertEqual(sum(headers.get("RSC") == "1" for headers in page_calls), 64)
        self.assertEqual(sum(headers.get("Next-Router-Prefetch") == "1" and headers.get("Purpose") == "prefetch" for headers in page_calls), 32)
        self.assertFalse(any(row["difference"] for row in evidence.rows))

    def test_foreign_email_and_nested_resource_id_detected_both_directions(self) -> None:
        fixtures = runpy.run_path(str(HERE / "fixtures.py"))
        for label in ("a", "b"):
            data = {"email": f"member-{label}-{fixtures['RUN']}@example.test", "role": "viewer", "state": "pending",
                    "key": {"id": f"key_{label}", "name": f"tenant key {label}"},
                    "nested": [{"id": f"pdl_{label}"}], "public_id": f"public-{label}"}
            markers = fixtures["private_markers"](data)
            self.assertNotIn("viewer", markers)
            self.assertNotIn("pending", markers)
            for leaked in (data["email"], f"pdl_{label}", f"public-{label}"):
                response = ResponseTests().response(raw=json.dumps({"leaked": leaked}).encode())
                with self.subTest(label=label, leaked=leaked), self.assertRaisesRegex(AssertionError, "foreign data leaked"):
                    SCENARIOS["expected_response"](response, 403, "not_member", {"operationId": "getProject", "responses": [403]}, SUPPORT, tuple(markers))

    def test_denied_attack_checks_state_even_when_status_and_leak_oracles_fail(self) -> None:
        class SnapshotStack:
            def __init__(self) -> None:
                self.state = "before"
                self.waits = 0
                self.snapshots = []
            def wait_outbox_quiet(self) -> None:
                self.waits += 1
            def snapshot(self) -> str:
                self.snapshots.append(self.state)
                return self.state
        operation = {"method": "PATCH", "operationId": "updateProject", "responses": [403]}
        for status, leaked in ((200, False), (403, True), (200, True)):
            with self.subTest(status=status, leaked=leaked):
                stack = SnapshotStack()
                request_id = "00000000-0000-0000-0000-000000000001"
                payload = {"code": "not_member", "message": "denied", "request_id": request_id}
                response = SUPPORT["Response"](status, {"x-request-id": request_id, "cache-control": "private, no-store"},
                    payload, b"foreign-private-marker" if leaked else json.dumps(payload).encode(), ())
                class Client:
                    def send(self, *args: object) -> object:
                        stack.state = "mutated"
                        return response
                with self.assertRaises(AssertionError) as caught:
                    SCENARIOS["unchanged_attack"](stack, Client(), operation, "/api/org-B/project", {},
                                                 403, "not_member", SUPPORT, ("foreign-private-marker",))
                self.assertIn("state oracle", str(caught.exception))
                self.assertEqual(stack.snapshots, ["before", "mutated"])
                self.assertEqual(stack.waits, 2)
                if status != 403:
                    self.assertIn("response oracle", str(caught.exception))
                if leaked:
                    self.assertIn("body oracle", str(caught.exception))

    def test_denied_snapshot_detects_every_tenant_resource_and_authz_audit_outbox_change(self) -> None:
        for table, field in (("organization", "name"), ("project", "name"), ("environment", "hostname_filter_enabled"),
                             ("backend_key", "revoked_at"), ("membership", "role"), ("invitation", "revoked_at"),
                             ("user", "authz_version"), ("audit_event", "count"), ("notification_outbox", "state")):
            with self.subTest(table=table, field=field):
                before = [{"kind": table, "row": {field: "original"}}]
                after = [{"kind": table, "row": {field: "mutated"}}]
                self.assertNotEqual(SUPPORT["snapshot_digest"](before), SUPPORT["snapshot_digest"](after))

    def test_snapshot_detects_revocation_password_event_and_outbox_changes(self) -> None:
        session = {"id_hash": "synthetic", "last_seen_at": "2026-11-14T10:00:00+00:00",
                   "idle_expires_at": "2026-11-21T10:00:00+00:00", "absolute_expires_at": "2026-12-14T10:00:00+00:00",
                   "revoked_at": None, "reauth_at": "2026-11-14T10:00:00+00:00"}
        records = [{"kind": "auth_session", "row": session},
                   {"kind": "authenticator", "row": {"secret": "synthetic-hash", "disabled_at": None}},
                   {"kind": "account_event", "row": {"kind": "login", "count": 1}},
                   {"kind": "notification_outbox", "row": {"state": "sent", "recipient": "a@example.test", "token": "synthetic"}}]
        digest = SUPPORT["snapshot_digest"]
        initial = digest(records)
        changed = [{**record, "row": {**record["row"]}} for record in records]
        changed[0]["row"].update(last_seen_at="2026-11-14T11:00:00+00:00", idle_expires_at="2026-11-21T11:00:00+00:00")
        self.assertEqual(digest(changed), initial)
        mutations = [(0, "revoked_at", "now"), (0, "reauth_at", "changed"), (0, "idle_expires_at", "2026-11-21T12:00:00+00:00"),
                     (1, "disabled_at", "now"), (1, "secret", "changed"), (2, "count", 2), (3, "state", "cancelled"),
                     (3, "recipient", "b@example.test"), (3, "token", "changed")]
        for index, field, value in mutations:
            altered = [{**record, "row": {**record["row"]}} for record in records]
            altered[index]["row"][field] = value
            with self.subTest(index=index, field=field):
                self.assertNotEqual(digest(altered), initial)
        self.assertNotEqual(digest([*records, records[3]]), initial)
        stack = SUPPORT["Stack"].__new__(SUPPORT["Stack"])
        statements = []
        stack.sql = lambda statement: statements.append(statement) or "[]"
        stack.snapshot()
        for table in ("auth_session", "authenticator", "account_event", "notification_outbox"):
            self.assertIn(f'public."{table}"', statements[0])

    def test_billing_timers_are_paused_and_drained_before_the_first_snapshot(self) -> None:
        # The API's billing jobs write organization.unpaid_since for a second owned
        # organization at their 5-minute tick: inside a denied request's snapshot window.
        run = (HERE / "run.py").read_text()
        self.assertLess(run.index('fixtures["make"](stack, support)'), run.index("stack.pause_billing_timers()"))
        self.assertLess(run.index("stack.pause_billing_timers()"), run.index("for phase, action in ["))
        timer = (ROOT / "crates/storage/src/billing/timer.rs").read_text()
        self.assertIn("-0x2350_0000_0000_0002", timer)
        self.assertIn("job IN ('billing_timers','all')", timer)
        self.assertEqual(SUPPORT["BILLING_TIMER_TASK_LOCK"], -0x2350_0000_0000_0002)
        stack = SUPPORT["Stack"].__new__(SUPPORT["Stack"])
        statements: list[str] = []
        stack.sql = lambda statement: statements.append(statement) or "1"
        stack.pause_billing_timers()
        self.assertIn("INSERT INTO public.maintenance_pause", statements[0])
        self.assertIn("'billing_timers'", statements[0])
        self.assertNotIn("'all'", statements[0])  # `all` would also pause the report reads under test
        self.assertIn("pg_advisory_lock(-2544533789464330242)", statements[1])
        self.assertIn("pg_advisory_unlock(-2544533789464330242)", statements[1])
        self.assertIn("lock_timeout", statements[1])
        self.assertIn("count(*) FROM public.maintenance_pause WHERE job='billing_timers'", statements[2])
        stack.sql = lambda statement: "0"
        with self.assertRaisesRegex(RuntimeError, "pause is not in place"):
            stack.pause_billing_timers()

    def test_state_difference_names_tables_and_columns_but_no_value_or_key(self) -> None:
        digest = SUPPORT["snapshot_digest"]
        member = {"kind": "membership", "row": {"organization_id": "org-secret-1", "user_id": "user-secret-1", "role": "viewer"}}
        before = digest([{"kind": "organization", "row": {"id": "org-secret-1", "name": "Private name", "unpaid_since": None}}, member])
        after = digest([{"kind": "organization", "row": {"id": "org-secret-1", "name": "Private name", "unpaid_since": "2026-12-22T17:32:28Z"}},
                        member, {"kind": "notification_outbox", "row": {"id": "n-1", "recipient": "someone@example.test"}}])
        self.assertNotEqual(before, after)
        described = SUPPORT["snapshot_difference"](before, after)
        self.assertEqual(described, " [differs in notification_outbox: 0 changed (columns: none), 1 added, 0 removed; "
                                    "organization: 1 changed (columns: unpaid_since), 0 added, 0 removed]")
        with self.assertRaises(AssertionError) as caught:
            SUPPORT["assert_equal"](after, before, "denied request changed domain/auth/audit/outbox state")
        message = str(caught.exception)
        self.assertIn("organization: 1 changed (columns: unpaid_since)", message)
        for secret in ("org-secret-1", "user-secret-1", "Private name", "someone@example.test", "2026-12-22T17:32:28Z"):
            self.assertNotIn(secret, message)
        self.assertIn("rows equal after normalization", SUPPORT["snapshot_difference"](before, before))
        removed = SUPPORT["snapshot_difference"](after, before)
        self.assertIn("notification_outbox: 0 changed (columns: none), 0 added, 1 removed", removed)

    def test_snapshot_allows_only_the_export_downloaded_audit(self) -> None:
        digest = SUPPORT["snapshot_digest"]
        records = [{"kind": "export", "row": {"state": "ready"}}]
        downloaded = {"kind": "audit_event", "row": {"action": "export.downloaded", "target_type": "export"}}
        self.assertEqual(digest([*records, downloaded]), digest(records))
        for action in ("export.requested", "export.downloaded.extra", "key.created"):
            with self.subTest(action=action):
                other = {"kind": "audit_event", "row": {**downloaded["row"], "action": action}}
                self.assertNotEqual(digest([*records, other]), digest(records))
        moved = {"kind": "export", "row": {"action": "export.downloaded"}}
        self.assertNotEqual(digest([*records, moved]), digest(records))

    def test_lifecycle_restores_and_cancels_even_after_midphase_failure(self) -> None:
        lifecycle = runpy.run_path(str(HERE / "lifecycle.py"))
        class Stack:
            state = "active"
            restored = False
            def sql(self, statement: str) -> str:
                if "json_agg" in statement:
                    return "[]"
                if "json_populate_recordset" in statement:
                    self.state, self.restored = "deleting.scheduled", True
                    return ""
                if "SELECT lifecycle_state" in statement:
                    return self.state
                return "1"
        stack = Stack()
        class Owner:
            calls = []
            def seed_stepup(self) -> None:
                pass
            def request(self, method: str, *args: object) -> dict[str, str]:
                self.calls.append(method)
                stack.state = "deleting.scheduled" if method == "POST" else "active"
                return {"state": stack.state}
        owner = Owner()
        with self.assertRaisesRegex(RuntimeError, "midphase"):
            with lifecycle["deletion_fixture"](stack, owner, "organization", {"org_id": "synthetic"}, "12345678-1234-4234-8234-123456789abc"):
                stack.state = "deleting.fenced"
                raise RuntimeError("midphase")
        self.assertTrue(stack.restored)
        self.assertEqual(owner.calls, ["POST", "DELETE"])
        self.assertEqual(stack.state, "active")

    def test_rsc_prefetch_headers_reach_transport_and_use_same_cache_oracle(self) -> None:
        advanced = runpy.run_path(str(HERE / "advanced.py"))
        observed = []
        class Stack:
            origin = "https://app.metrilark.localhost:41234"
            mailpit = "http://127.0.0.1:41000"
            def wire(self, method: str, path: str, body: object, headers: dict[str, str]) -> object:
                observed.append(headers)
                return SUPPORT["Response"](200, {"cache-control": "no-store"}, None, b"")
        client = SUPPORT["Client"](Stack())
        client.cookie, client.csrf = "synthetic-cookie", "synthetic-token"
        for variant, headers in advanced["next_request_variants"]():
            response = client.send("GET", "/account", headers=headers)
            self.assertTrue(headers.items() <= observed[-1].items())
            self.assertEqual(observed[-1]["Cookie"], "synthetic-cookie")
            with self.subTest(variant=variant), self.assertRaisesRegex(AssertionError, "private and no-store"):
                advanced["validate_next_headers"](response, False, SUPPORT)
        self.assertEqual(observed[1]["RSC"], "1")
        self.assertEqual(observed[2]["Next-Router-Prefetch"], "1")
        self.assertEqual(observed[2]["Purpose"], "prefetch")

    def test_contradictory_next_cache_directives_are_rejected(self) -> None:
        advanced = runpy.run_path(str(HERE / "advanced.py"))
        for cache in ("private, no-store, public", "private, no-store, s-maxage=3600", "private, no-store, s-maxage=0"):
            response = SUPPORT["Response"](200, {"cache-control": cache}, None, b"")
            with self.subTest(cache=cache), self.assertRaisesRegex(AssertionError, "contradictory shared cache"):
                advanced["validate_next_headers"](response, False, SUPPORT)
        SUPPORT["validate_api_cache"](SUPPORT["Response"](200, {"cache-control": "no-store"}, None, b""))
        with self.assertRaisesRegex(AssertionError, "contradictory shared cache"):
            SUPPORT["validate_api_cache"](SUPPORT["Response"](200, {"cache-control": "no-store, public"}, None, b""))

    def test_next_session_cookie_grammar_matches_ts_boundary(self) -> None:
        advanced = runpy.run_path(str(HERE / "advanced.py"))
        for value in ("__Host-mlk_session =synthetic", "  __HOST-MLK_SESSION  =synthetic", "theme=dark, __Host-mlk_session =synthetic", "theme=dark\n __Host-mlk_session =synthetic"):
            response = SUPPORT["Response"](200, {"cache-control": "private, no-store"}, None, b"",
                (("cache-control", "private, no-store"), ("set-cookie", value), ("set-cookie", "theme=dark")))
            with self.subTest(value=value), self.assertRaisesRegex(AssertionError, "Set-Cookie"):
                advanced["validate_next_headers"](response, False, SUPPORT)
        unrelated = SUPPORT["Response"](200, {"cache-control": "private, no-store", "set-cookie": "theme=dark; Comment=__Host-mlk_session=synthetic"}, None, b"")
        advanced["validate_next_headers"](unrelated, False, SUPPORT)

    def test_actual_wire_retains_dangerous_first_duplicate_headers(self) -> None:
        import urllib.parse
        advanced = runpy.run_path(str(HERE / "advanced.py"))
        fields = [("Cache-Control", "public, s-maxage=3600"), ("Cache-Control", "private, no-store"),
                  ("Set-Cookie", "__Host-mlk_session=synthetic; Secure; HttpOnly; Path=/"), ("Set-Cookie", "theme=dark; Path=/")]
        class Connection:
            def __init__(self, *args: object, **kwargs: object) -> None:
                pass
            def request(self, *args: object, **kwargs: object) -> None:
                pass
            def getresponse(self) -> object:
                return self
            status = 200
            def read(self) -> bytes:
                return b"{}"
            def getheaders(self) -> list[tuple[str, str]]:
                return fields
            def close(self) -> None:
                pass
        stack = SUPPORT["Stack"].__new__(SUPPORT["Stack"])
        stack.base = urllib.parse.urlsplit("https://app.metrilark.localhost:41234")
        with patch.dict(SUPPORT["LIVE"], {"LoopbackTLS": Connection}):
            response = stack.wire("GET", "/account", None, {})
        self.assertEqual(len(response.header_values), 4)
        self.assertEqual(SUPPORT["headers_all"](response, "cache-control"), ("public, s-maxage=3600", "private, no-store"))
        self.assertEqual(len(SUPPORT["headers_all"](response, "set-cookie")), 2)
        with self.assertRaisesRegex(AssertionError, "contradictory shared cache"):
            advanced["validate_next_headers"](response, False, SUPPORT)
        with self.assertRaisesRegex(AssertionError, "contradictory shared cache"):
            SUPPORT["validate_api_cache"](response)
        fields[0] = ("Cache-Control", "private, no-store")
        with patch.dict(SUPPORT["LIVE"], {"LoopbackTLS": Connection}):
            response = stack.wire("GET", "/account", None, {})
        with self.assertRaisesRegex(AssertionError, "Set-Cookie"):
            advanced["validate_next_headers"](response, False, SUPPORT)
        fields[2] = ("Set-Cookie", "__Host-mlk_session =synthetic; Secure; HttpOnly; Path=/")
        with patch.dict(SUPPORT["LIVE"], {"LoopbackTLS": Connection}):
            response = stack.wire("GET", "/account", None, {})
        self.assertEqual(len(SUPPORT["headers_all"](response, "set-cookie")), 2)
        with self.assertRaisesRegex(AssertionError, "Set-Cookie"):
            advanced["validate_next_headers"](response, False, SUPPORT)

    def test_multiple_set_cookie_fields_preserve_session_cookie_handling(self) -> None:
        class Stack:
            origin = "https://app.metrilark.localhost:41234"
            mailpit = "http://127.0.0.1:41000"
            def wire(self, *args: object, **kwargs: object) -> object:
                return SUPPORT["Response"](200, {"cache-control": "no-store", "set-cookie": "theme=dark"}, {}, b"{}",
                    (("cache-control", "no-store"), ("set-cookie", "theme=dark"),
                     ("set-cookie", "__Host-mlk_session=synthetic-first; Secure"),
                     ("set-cookie", "theme=light"), ("set-cookie", "__Host-mlk_session=synthetic-final; Secure"),
                     ("set-cookie", "unrelated=value")))
        client = SUPPORT["Client"](Stack())
        client.send("GET", "/api/session")
        self.assertEqual(client.cookie, "__Host-mlk_session=synthetic-final")

    def test_single_ip_password_budget_and_post_expiry_order(self) -> None:
        import ast
        fixture_tree = ast.parse((HERE / "fixtures.py").read_text())
        role_loops = [node for node in ast.walk(fixture_tree) if isinstance(node, ast.For)
                      and isinstance(node.target, ast.Name) and node.target.id == "role"
                      and isinstance(node.iter, ast.Tuple)]
        clones = next(node for node in role_loops if any(isinstance(value, ast.Constant) and value.value == "bowner" for value in node.iter.elts))
        self.assertEqual(len(clones.iter.elts), 6)
        real_reauth_calls = []
        login_calls = []
        for name in ("fixtures", "advanced", "lifecycle", "scenarios"):
            for node in ast.walk(ast.parse((HERE / f"{name}.py").read_text())):
                if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
                    if node.func.attr == "reauth":
                        real_reauth_calls.append(name)
                    if node.func.attr == "request" and len(node.args) >= 4 and isinstance(node.args[3], ast.Constant) and node.args[3].value == "login":
                        login_calls.append(name)
        self.assertEqual(real_reauth_calls, ["advanced"])
        self.assertEqual(sorted(login_calls), ["advanced", "fixtures"])
        self.assertEqual(len(clones.iter.elts) + len(real_reauth_calls) + 1, 8)
        phases = (HERE / "run.py").read_text()
        self.assertLess(phases.index('("c.freeze",'), phases.index('("d.revocation",'))
        self.assertLess(phases.index('("d.revocation",'), phases.index('("e.session-ssr",'))
        advanced = ast.parse((HERE / "advanced.py").read_text())
        condition = next(node for node in ast.walk(advanced) if isinstance(node, ast.If)
                         and isinstance(node.test, ast.UnaryOp) and isinstance(node.test.operand, ast.Name)
                         and node.test.operand.id == "remove")
        self.assertTrue(any(isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "reauth"
                            for node in ast.walk(condition)))

    def test_runtime_budget_guard_prevents_eleventh_setup_password_attempt(self) -> None:
        from types import SimpleNamespace
        client = SUPPORT["Client"].__new__(SUPPORT["Client"])
        client.stack, client.seen = SimpleNamespace(password_attempts=0), set()
        sent = []
        def send(*args: object, **kwargs: object) -> object:
            sent.append(args)
            return SUPPORT["Response"](200, {"cache-control": "no-store"}, {}, b"{}")
        client.send = send
        for _ in range(10):
            client.request("POST", "/api/auth/login", 200, "login", {})
        with self.assertRaisesRegex(RuntimeError, "single-IP login budget"):
            client.request("POST", "/api/auth/reauth", 200, "reauthenticate", {})
        self.assertEqual(len(sent), 10)

    def test_irreversible_seed_has_past_dates_and_deletion_resource_state_checked(self) -> None:
        lifecycle = runpy.run_path(str(HERE / "lifecycle.py"))
        statements = []
        class Stack:
            def sql(self, statement: str) -> str:
                statements.append(statement)
                return "1"
        lifecycle["seed_state"](Stack(), "project", "12345678-1234-4234-8234-123456789abc", "deleting.fenced")
        self.assertIn("purge_after=now()-interval '1 day'", statements[0])
        self.assertIn("fenced_at=now()-interval '1 day'", statements[0])
        self.assertIn("j.state='deleting.fenced'", statements[1])
        response = SUPPORT["Response"](200, {"cache-control": "no-store"}, {"state": "deleting.scheduled"}, b"")
        with self.assertRaisesRegex(AssertionError, "resource state"):
            SCENARIOS["deletion_resource"](response, "deleting.fenced", {"operationId": "getProjectDeletion", "responses": [200]}, SUPPORT)


def load_tests(loader: unittest.TestLoader, tests: unittest.TestSuite, pattern: str | None) -> unittest.TestSuite:
    invitations = runpy.run_path(str(HERE / "invitation_test.py"))
    tests.addTests(loader.loadTestsFromTestCase(invitations["InvitationMailTests"]))
    regression = runpy.run_path(str(HERE / "harness_test.py"))
    for name in ("MarkerTests", "SessionTests", "RedirectTests", "EvidenceTests"):
        tests.addTests(loader.loadTestsFromTestCase(regression[name]))
    features = runpy.run_path(str(HERE / "features_test.py"))
    for name in ("BodyTests", "FlagAndInvitationTests", "AuditAndMailTests"):
        tests.addTests(loader.loadTestsFromTestCase(features[name]))
    return tests


if __name__ == "__main__":
    unittest.main()
