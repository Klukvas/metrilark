"""Contract validation rejects malformed replies before any live fixture starts."""
from __future__ import annotations

import importlib.util
import contextlib
import io
import os
import json
import sys
import unittest
import uuid
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location('ingest_schemas', ROOT / 'scripts/ci/ingest_schemas.py')
assert spec and spec.loader
schemas = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = schemas
spec.loader.exec_module(schemas)


class IngestSchemaTests(unittest.TestCase):
    def setUp(self) -> None:
        self.validator = schemas.Validator()
        self.request_id = str(uuid.uuid4())

    def reply(self, status: int, payload: object, **headers: str) -> SimpleNamespace:
        return SimpleNamespace(status=status, body=json.dumps(payload).encode(), json=lambda: payload, headers={
            'content-type': 'application/json', 'access-control-allow-origin': '*',
            'access-control-expose-headers': 'Retry-After, X-Request-Id',
            'x-request-id': self.request_id, **headers})

    def test_schema_and_header_contract_is_not_a_custom_shape_check(self) -> None:
        self.validator.check(self.reply(202, {'results': [{'index': 0, 'status': 'accepted'}]}), 202)
        for payload in ({'results': [{'index': -1, 'status': 'accepted'}]}, {'results': [{'index': 0, 'status': 'made_up'}]}, {'results': [], 'extra': 1}):
            with self.subTest(payload=payload), self.assertRaises(AssertionError):
                self.validator.check(self.reply(202, payload), 202)

    def test_scenario_error_code_must_match_even_when_schema_is_valid(self) -> None:
        error = {'code': 'invalid_payload', 'message': 'invalid', 'request_id': self.request_id}
        with self.assertRaisesRegex(AssertionError, 'expected error code unauthorized'):
            self.validator.check(self.reply(401, error), 401, error_code='unauthorized')

    def test_retry_after_cors_request_id_and_error_fields(self) -> None:
        error = {'code': 'quota_exceeded', 'message': 'quota exceeded', 'request_id': self.request_id}
        self.validator.check(self.reply(429, error, **{'retry-after': '300'}), 429)
        for headers in ({'retry-after': '0'}, {'retry-after': '301'}, {'retry-after': 'invalid'}, {'retry-after': '300', 'access-control-allow-origin': 'null'}, {'retry-after': '300', 'x-request-id': str(uuid.uuid4())}):
            with self.subTest(headers=headers), self.assertRaises(AssertionError):
                self.validator.check(self.reply(429, error, **headers), 429)
        with self.assertRaises(AssertionError):
            self.validator.check(self.reply(429, error), 429)
        with self.assertRaises(AssertionError):
            self.validator.check(self.reply(400, {**error, 'extra': 'input'}), 400)

    def test_matrix_exercises_both_413_layers_and_duplicate_semantics(self) -> None:
        scenario_statuses = [202, 202, 409, 400, 401, 403, 404, 408, 410, 429, 413, 413, 415, 202, 503]
        statuses = iter(scenario_statuses)
        wrong_code_status = None
        sent: list[bytes] = []
        observed: list[int] = []

        def reply(*args: object, **kwargs: object) -> SimpleNamespace:
            body = args[0] if args and isinstance(args[0], bytes) else kwargs.get('body')
            if body and b'"events"' in body:
                batch = json.loads(body)
                events = batch['events']
                return self.reply(202, {'batch_id': batch['batch_id'], 'results': [
                    {'index': 0, 'status': 'accepted', 'event_id': events[0]['event_id'], 'accepted_at': '2026-11-30T00:00:00Z'},
                    {'index': 1, 'status': 'duplicate', 'event_id': events[1]['event_id'], 'accepted_at': '2026-11-30T00:00:00Z'},
                    {'index': 2, 'status': 'conflict', 'event_id': events[2]['event_id'], 'code': 'event_conflict'},
                    {'index': 3, 'status': 'rejected', 'event_id': events[3]['event_id'], 'code': 'event_too_old'}]})
            status = next(statuses)
            observed.append(status)
            if body is not None:
                sent.append(body)
            if status == 202:
                result = 'duplicate' if len(observed) == 2 else 'accepted'
                payload = {'results': [{'index': 0, 'status': result, 'event_id': 'matrix-event-0001',
                                       'accepted_at': '2026-11-30T00:00:00Z'}]}
            else:
                payload = {'code': {400: 'invalid_payload', 401: 'unauthorized', 403: 'wrong_key_type',
                                    404: 'not_found', 408: 'request_timeout', 409: 'event_conflict',
                                    410: 'project_unavailable', 413: 'payload_too_large',
                                    415: 'unsupported_media_type', 429: 'quota_exceeded',
                                    503: 'temporarily_unavailable'}[status],
                           'message': 'invalid', 'request_id': self.request_id}
                if status == wrong_code_status:
                    payload = {**payload, 'code': 'unauthorized' if status == 400 else 'invalid_payload'}
            return self.reply(status, payload, **({'retry-after': '300' if status == 429 else '5'}
                                                   if status in (429, 503) else {}))

        fixture = SimpleNamespace(server_key='fixture-only', public_id='public-fixture', browser_origin='https://example.com',
                                  ports=SimpleNamespace(https=443), nodes=SimpleNamespace(standby='standby', psql=lambda _: 't'),
                                  tenants={name: {'backend_secret': 'fixture-only'} for name in ('deleting', 'paused')},
                                  post=reply, request=reply)
        original = schemas.sibling
        def modules(name: str) -> object:
            if name == 'caddy_rust':
                return SimpleNamespace(stalled_upload=lambda *args: (0, 8, reply()))
            if name == 'journal_e3':
                return SimpleNamespace(docker=lambda *args: None)
            return original(name)

        with patch.object(schemas, 'sibling', side_effect=modules):
            self.assertEqual(schemas.matrix(fixture), schemas.DETERMINISTIC_STATUSES)
        self.assertEqual(observed.count(413), 2)
        self.assertTrue(any(len(body) == 524_289 for body in sent))
        event_overflow = next(body for body in sent if 16_384 < len(body) < 524_288)
        self.assertIn('properties', json.loads(event_overflow))
        for wrong_code_status in sorted(schemas.DETERMINISTIC_STATUSES - {202}):
            statuses = iter(scenario_statuses)
            observed.clear()
            with self.subTest(wrong_code_status=wrong_code_status), \
                    patch.object(schemas, 'sibling', side_effect=modules), \
                    contextlib.redirect_stdout(io.StringIO()), \
                    self.assertRaisesRegex(AssertionError, 'expected error code'):
                schemas.matrix(fixture)

    def test_mixed_batch_checks_order_indexes_and_closed_schema(self) -> None:
        def post(body: bytes, _headers: object) -> SimpleNamespace:
            batch = json.loads(body)
            events = batch['events']
            self.assertEqual(len(events), 4)
            self.assertEqual(events[0], events[1])
            self.assertEqual(events[0]['event_id'], events[2]['event_id'])
            payload = {'batch_id': batch['batch_id'], 'results': [
                {'index': 0, 'status': 'accepted', 'event_id': events[0]['event_id'], 'accepted_at': '2026-11-30T00:00:00Z'},
                {'index': 1, 'status': 'duplicate', 'event_id': events[0]['event_id'], 'accepted_at': '2026-11-30T00:00:00Z'},
                {'index': 2, 'status': 'conflict', 'event_id': events[0]['event_id'], 'code': 'event_conflict'},
                {'index': 3, 'status': 'rejected', 'event_id': events[3]['event_id'], 'code': 'event_too_old'},
            ]}
            if corruption == 'order':
                payload['results'][0], payload['results'][1] = payload['results'][1], payload['results'][0]
            elif corruption == 'schema':
                payload['results'][3]['extra'] = 'forbidden'
            elif corruption == 'index':
                payload['results'][3]['index'] = 0
            return self.reply(202, payload)
        for corruption in (None, 'order', 'schema', 'index'):
            with self.subTest(corruption=corruption):
                if corruption:
                    with self.assertRaises(AssertionError):
                        schemas.mixed_batch(SimpleNamespace(post=post), self.validator, {})
                else:
                    schemas.mixed_batch(SimpleNamespace(post=post), self.validator, {})

    def test_skip_ingest_is_limited_to_explicit_unsafe_linux_and_never_opens_stack(self) -> None:
        @contextlib.contextmanager
        def stack():
            raise RuntimeError('fixture entered')
            yield
        for platform, ci, skip, skips in [('linux', '', '1', True), ('linux', 'true', '1', False),
                                          ('darwin', '', '1', False), ('linux', '', '0', False)]:
            with self.subTest(platform=platform, ci=ci, skip=skip), \
                    patch.object(sys, 'argv', ['ingest_schemas.py', '--mode', 'response-schemas']), \
                    patch.object(sys, 'platform', platform), \
                    patch.dict(os.environ, {'CI': ci, 'METRILARK_CI_SKIP_INGEST': skip}), \
                    patch.object(schemas, 'sibling', return_value=SimpleNamespace(stack=stack)), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                if skips:
                    schemas.main()
                    self.assertIn('ingestEvents response-schemas: skipped', output.getvalue())
                else:
                    with self.assertRaisesRegex(RuntimeError, 'fixture entered'):
                        schemas.main()

    def test_matrix_accounts_for_all_documented_statuses(self) -> None:
        self.assertEqual(schemas.DETERMINISTIC_STATUSES, {202, 400, 401, 403, 404, 408, 409, 410, 413, 415, 429, 503})
        self.assertEqual(set(self.validator.responses), schemas.DETERMINISTIC_STATUSES | {499})
        self.assertIn(499, schemas.LIMITATIONS)


if __name__ == '__main__':
    unittest.main()
