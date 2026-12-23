"""The generated gate uses standard Schemathesis response-schema checks."""
from __future__ import annotations

import importlib.util
import json
import sys
import unittest
import uuid
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location('ingest_schemas', ROOT / 'scripts/ci/ingest_schemas.py')
assert spec and spec.loader
schemas = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = schemas
spec.loader.exec_module(schemas)


class IngestSchemathesisTests(unittest.TestCase):
    def test_standard_checks_reject_invalid_responses_for_valid_and_invalid_requests(self) -> None:
        operation, _ = schemas.generated_operation()
        for body, status, payload in [
            ({'schema_version': 1, 'event_id': 'schema-test-00001', 'name': 'purchase', 'occurred_at': '2026-11-30T00:00:00Z'}, 202, {'results': [{'index': -1, 'status': 'accepted'}]}),
            ({'schema_version': False}, 400, {'code': 'invalid_payload', 'message': 'invalid', 'request_id': str(uuid.uuid4()), 'extra': 'leak'}),
        ]:
            case = operation.Case(body=body, media_type='application/json')
            answer = SimpleNamespace(status=status, body=json.dumps(payload).encode(), headers={
                'content-type': 'application/json', 'access-control-allow-origin': '*',
                'access-control-expose-headers': 'Retry-After, X-Request-Id', 'x-request-id': str(uuid.uuid4())})
            with self.subTest(status=status), self.assertRaises(Exception):
                schemas.validate_generated(case, answer)

    def test_negative_generation_cannot_pass_standard_rejection_on_202(self) -> None:
        from hypothesis import HealthCheck, given, settings
        from schemathesis.generation import GenerationMode
        from schemathesis.generation.meta import ParameterLocation

        operation, _ = schemas.generated_operation()
        strategy = operation.as_strategy(generation_mode=GenerationMode.NEGATIVE).filter(
            lambda case: case.media_type == 'application/json'
            and case.meta.is_negative_at(ParameterLocation.BODY)
            and (not isinstance(case.body, dict) or 'events' not in case.body))
        @settings(max_examples=1, database=None, deadline=None,
                  suppress_health_check=[HealthCheck.filter_too_much, HealthCheck.too_slow])
        @given(case=strategy)
        def check(case: object) -> None:
            answer = SimpleNamespace(status=202, body=b'{"results":[{"index":0,"status":"accepted"}]}',
                                     headers={'content-type': 'application/json', 'access-control-allow-origin': '*',
                                              'access-control-expose-headers': 'Retry-After, X-Request-Id',
                                              'x-request-id': str(uuid.uuid4())})
            with self.assertRaisesRegex(AssertionError, 'standard Schemathesis check failed'):
                schemas.validate_generated(case, answer)
        check()

    def test_ingest_transport_filter_does_not_apply_auth_16k_limit(self) -> None:
        operation, _ = schemas.generated_operation()
        case = operation.Case(body={'padding': 'x' * 20_000}, media_type='application/json')
        self.assertTrue(schemas.generated_transport_ok(case))
        case = operation.Case(body={'padding': 'x' * 524_288}, media_type='application/json')
        self.assertFalse(schemas.generated_transport_ok(case))

    def test_generated_gate_runs_both_modes_with_standard_checks(self) -> None:
        observed_batches: list[dict] = []
        class Fixture:
            server_key = 'owned-fixture-key'
            browser_origin = 'https://example.com'

            def request(self, *args: object, **kwargs: object) -> SimpleNamespace:
                request_id = str(uuid.uuid4())
                from jsonschema_rs import Draft202012Validator
                validator = Draft202012Validator(json.loads((ROOT / 'docs/contracts/event.schema.json').read_text()))
                try:
                    body = json.loads(kwargs['body'])
                    if isinstance(body, dict) and 'events' in body:
                        observed_batches.append(body)
                        valid = bool(body['events']) and all(validator.is_valid(event) for event in body['events'])
                    else:
                        valid = validator.is_valid(body)
                except (ValueError, UnicodeError):
                    valid = False
                payload = ({'results': [{'index': 0, 'status': 'accepted'}]} if valid else {
                    'code': 'invalid_payload', 'message': 'invalid', 'request_id': request_id})
                return SimpleNamespace(status=202 if valid else 400, body=json.dumps(payload).encode(),
                    headers={'content-type': 'application/json', 'access-control-allow-origin': '*',
                             'access-control-expose-headers': 'Retry-After, X-Request-Id', 'x-request-id': request_id})

        self.assertEqual(schemas.generated(Fixture()), {'positive': 20, 'negative': 20})
        self.assertGreaterEqual(len(observed_batches), 10, 'positive generation must exercise valid ingest batches')

    def test_positive_batches_require_their_own_202_control(self) -> None:
        class Fixture:
            server_key = 'owned-fixture-key'
            browser_origin = 'https://example.com'

            def request(self, *args: object, **kwargs: object) -> SimpleNamespace:
                body = json.loads(kwargs['body'])
                status = 400 if isinstance(body, dict) and 'events' in body else 202
                request_id = str(uuid.uuid4())
                payload = ({'results': [{'index': 0, 'status': 'accepted'}]} if status == 202 else {
                    'code': 'invalid_payload', 'message': 'invalid', 'request_id': request_id})
                return SimpleNamespace(status=status, body=json.dumps(payload).encode(), headers={
                    'content-type': 'application/json', 'access-control-allow-origin': '*',
                    'access-control-expose-headers': 'Retry-After, X-Request-Id', 'x-request-id': request_id})
        with self.assertRaisesRegex(AssertionError, 'positive batch: no generated 202'):
            schemas.generated(Fixture())

    def test_seed_and_positive_negative_scope_are_explicit(self) -> None:
        _, config = schemas.generated_operation()
        self.assertEqual(config.seed, 49900578532371508846120579849936614324)
        self.assertEqual(schemas.GENERATION_MODES, ('positive', 'negative'))


if __name__ == '__main__':
    unittest.main()
