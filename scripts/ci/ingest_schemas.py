#!/usr/bin/env python3
"""ingestEvents contract checks through public Caddy and two real Rust upstreams.

499 depends on a client disconnect race; Caddy's existing transport contract owns
it. 408 uses an authenticated stalled upload; 503 stops the disposable standby
last. No failure reason requiring minutes of cache ageing is claimed here.
"""
from __future__ import annotations

import argparse
import json
import os
import sys
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
DETERMINISTIC_STATUSES = {202, 400, 401, 403, 404, 408, 409, 410, 413, 415, 429, 503}
LIMITATIONS = {499: 'client disconnect race belongs to caddy_contract transport checks'}


def sibling(name: str) -> Any:
    import importlib.util
    import sys

    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + '.py'))
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


class Validator:
    def __init__(self) -> None:
        import yaml
        from jsonschema import Draft202012Validator, FormatChecker, RefResolver

        self.contract = yaml.safe_load((ROOT / 'docs/contracts/api.openapi.yaml').read_text())
        self.responses = {int(status): self.resolve(definition) for status, definition in
                          self.contract['paths']['/v1/events']['post']['responses'].items()}
        self.formats = FormatChecker()
        self.validator = Draft202012Validator
        self.resolver = RefResolver.from_schema(self.contract)

    def resolve(self, definition: dict) -> dict:
        if '$ref' not in definition:
            return definition
        value = self.contract
        assert definition['$ref'].startswith('#/')
        for part in definition['$ref'][2:].split('/'):
            value = value[part]
        return self.resolve(value)

    def validate(self, value: object, definition: dict, label: str) -> None:
        failures = list(self.validator(definition, resolver=self.resolver,
                                       format_checker=self.formats).iter_errors(value))
        # Never include payload or credentials in a validation failure.
        assert not failures, f'ingestEvents {label}: schema violation at {[list(e.path) for e in failures]}'

    def check(self, answer: Any, expected: int | None = None, *, error_code: str | None = None) -> None:
        if expected is not None:
            assert answer.status == expected, f'ingestEvents: expected {expected}, got {answer.status}'
        assert answer.status in self.responses, f'ingestEvents: undocumented status {answer.status}'
        definition = self.responses[answer.status]
        headers = answer.headers
        for name, raw in definition.get('headers', {}).items():
            header = name.lower()
            assert header in headers, f'ingestEvents {answer.status}: missing {name}'
            rule = self.resolve(raw)['schema']
            value: object = headers[header]
            if rule.get('type') == 'integer':
                assert isinstance(value, str) and value.isascii() and value.isdigit(), f'invalid {name}'
                value = int(value)
            self.validate(value, rule, name)
        request_id = headers.get('x-request-id', '')
        assert str(uuid.UUID(request_id)) == request_id, 'ingestEvents: invalid X-Request-Id'
        assert not any(name in headers for name in ('set-cookie', 'access-control-allow-credentials'))
        if answer.status not in (429, 503):
            assert 'retry-after' not in headers, 'ingestEvents: Retry-After on non-retryable status'
        content = definition.get('content')
        if not content:
            assert not answer.body, 'ingestEvents: expected empty response'
            return
        assert headers.get('content-type', '').split(';')[0] == 'application/json'
        payload = json.loads(answer.body)
        self.validate(payload, content['application/json']['schema'], str(answer.status))
        if answer.status >= 400:
            assert payload['request_id'] == request_id, 'ingestEvents: body/header request_id mismatch'
            if error_code is not None:
                assert payload['code'] == error_code, f'ingestEvents: expected error code {error_code}'


def mixed_batch(fixture: Any, validator: Validator, headers: dict[str, str]) -> None:
    event = json.loads(sibling('ingest_fixture').event_body())
    old = {**event, 'event_id': 'old-' + uuid.uuid4().hex, 'occurred_at': '2020-01-01T00:00:00Z'}
    batch_id = 'matrix-' + uuid.uuid4().hex
    batch = {'batch_id': batch_id, 'events': [event, event, {**event, 'name': 'refund'}, old]}
    answer = fixture.post(json.dumps(batch).encode(), headers)
    validator.check(answer, 202)
    document = answer.json()
    assert document.get('batch_id') == batch_id, 'ingestEvents: mixed batch_id mismatch'
    results = document['results']
    observed = [(item['index'], item['status'], item.get('code'), item.get('event_id')) for item in results]
    assert observed == [(0, 'accepted', None, event['event_id']), (1, 'duplicate', None, event['event_id']),
                        (2, 'conflict', 'event_conflict', event['event_id']),
                        (3, 'rejected', 'event_too_old', old['event_id'])], 'ingestEvents: mixed batch results/order/index mismatch'
    assert results[0].get('accepted_at') and results[0]['accepted_at'] == results[1].get('accepted_at'), 'ingestEvents: mixed duplicate timestamp mismatch'
    print('ingestEvents response-schemas: mixed batch accepted/duplicate/conflict/rejected schema+order+indexes PASS', flush=True)


def matrix(fixture: Any) -> set[int]:
    validator = Validator()
    support = sibling('caddy_support')
    body = sibling('ingest_fixture').event_body()
    normal = {'Content-Type': 'application/json', 'Authorization': f'Bearer {fixture.server_key}',
              'Origin': fixture.browser_origin}
    seen: set[int] = set()

    def check(answer: Any, status: int) -> Any:
        codes = {400: 'invalid_payload', 401: 'unauthorized', 403: 'wrong_key_type',
                 404: 'not_found', 408: 'request_timeout', 409: 'event_conflict',
                 410: 'project_unavailable', 413: 'payload_too_large',
                 415: 'unsupported_media_type', 429: 'quota_exceeded', 503: 'temporarily_unavailable'}
        validator.check(answer, status, error_code=codes.get(status))
        seen.add(status)
        print(f'ingestEvents response-schemas: status={status} schema+headers+code PASS', flush=True)
        return answer

    accepted = check(fixture.post(body, normal), 202).json()['results'][0]
    repeated = check(fixture.post(body, normal), 202).json()['results'][0]
    assert accepted['status'] == 'accepted' and repeated['status'] == 'duplicate'
    assert accepted['event_id'] == repeated['event_id']
    assert accepted['accepted_at'] == repeated['accepted_at']
    check(fixture.post(body.replace(b'"purchase"', b'"refund"'), normal), 409)
    check(fixture.post(b'{', normal), 400)
    check(fixture.post(body, {'Content-Type': 'application/json'}), 401)
    check(fixture.post(body, {'Content-Type': 'application/json', 'X-Metrilark-Project': fixture.server_key}), 403)
    check(fixture.request('POST', '/unknown', body=body, headers=normal), 404)
    started, ended, timed_out = sibling('caddy_rust').stalled_upload(fixture.ports, fixture.server_key)
    assert timed_out is not None and 7 <= ended - started <= 9.5, 'ingestEvents: missing Rust body deadline'
    check(timed_out, 408)
    for tenant, status in (('deleting', 410), ('paused', 429)):
        answer = check(fixture.post(body, {**normal, 'Authorization': f"Bearer {fixture.tenants[tenant]['backend_secret']}"}), status)
        if status == 429:
            assert answer.headers['retry-after'] == '300'
    oversize = body[:-1] + b',"properties":{"padding":"' + b'x' * (17 * 1024) + b'"}}'
    check(fixture.post(oversize, normal), 413)
    check(fixture.post(b' ' * 524_289, normal), 413)  # public edge whole-body cap
    check(fixture.post(body, {**normal, 'Content-Type': 'text/plain'}), 415)
    browser = {'Content-Type': 'text/plain;charset=UTF-8', 'Origin': fixture.browser_origin}
    check(fixture.post(sibling('ingest_fixture').event_body(), browser, path='/v1/events?pid=' + fixture.public_id), 202)
    mixed_batch(fixture, validator, normal)
    # Final mutation: no additional writes after the synchronous standby stops.
    assert support.wait_for(lambda: fixture.nodes.psql(
        "SELECT EXISTS (SELECT FROM journal.budget_snapshot WHERE scope='global' "
        "AND written_at > clock_timestamp() - interval '5 seconds')") == 't', 10), 'fresh snapshot before ACK fault'
    sibling('journal_e3').docker('stop', '-t', '1', fixture.nodes.standby)
    answer = check(fixture.post(sibling('ingest_fixture').event_body(), normal), 503)
    assert answer.headers['retry-after'] in {'4', '5', '6'}
    assert seen == DETERMINISTIC_STATUSES, f'ingestEvents incomplete status matrix: {sorted(seen)}'
    print(f'ingestEvents limitations: {LIMITATIONS}', flush=True)
    return seen



GENERATION_MODES = ('positive', 'negative')


def generated_operation() -> tuple[Any, Any]:
    import tomllib
    import schemathesis
    from schemathesis.config import SchemathesisConfig

    settings = tomllib.loads(Path(__file__).with_name('schemathesis.toml').read_text())
    # Auth retains its CLI cookie override. This separate ingest project has no
    # session and supplies only its scoped backend credential in memory.
    config = SchemathesisConfig.from_dict({**settings, 'parameters': {}})
    schema = schemathesis.openapi.from_path(ROOT / 'docs/contracts/api.openapi.yaml', config=config)
    return schema['/v1/events']['post'], config


def prepared_case(case: Any) -> Any:
    import requests

    return requests.Request(**case.as_transport_kwargs(base_url='https://ingest.invalid')).prepare()


def generated_transport_ok(case: Any) -> bool:
    from schemathesis.hooks import HookContext

    return sibling('schemathesis_hooks').filter_case(HookContext(operation=case.operation), case)


def validate_generated(case: Any, answer: Any) -> None:
    from schemathesis.core.transport import Response
    from schemathesis.core.failures import FailureGroup
    from schemathesis.specs.openapi import checks

    response = Response(answer.status, {name: [value] for name, value in answer.headers.items()},
                        answer.body, prepared_case(case), elapsed=0, verify=False)
    try:
        case.validate_response(response, checks=[
            checks.status_code_conformance, checks.content_type_conformance,
            checks.response_headers_conformance, checks.response_schema_conformance,
            checks.positive_data_acceptance, checks.negative_data_rejection,
        ])
    except (Exception, FailureGroup) as error:
        # Schemathesis reproduction snippets contain Authorization and bodies.
        # Preserve failure without putting those snippets into the CI logs.
        raise AssertionError(f'ingestEvents: standard Schemathesis check failed ({type(error).__name__})') from None


def recent_body(body: dict[str, Any]) -> dict[str, Any]:
    instant = datetime.now(timezone.utc).isoformat(timespec='milliseconds')
    if 'events' in body:
        return {**body, 'events': [{**event, 'occurred_at': instant} for event in body['events']]}
    return {**body, 'occurred_at': instant}


def generated(fixture: Any) -> dict[str, int]:
    from hypothesis import HealthCheck, Phase, given, seed, settings
    from schemathesis.generation import GenerationMode
    from schemathesis.generation.meta import ParameterLocation

    operation, config = generated_operation()
    counts = dict.fromkeys(GENERATION_MODES, 0)
    for mode, shape, examples in (('positive', 'singleton', 10), ('positive', 'batch', 10),
                                  ('negative', 'singleton', 20)):
        shape_counts = {'sent': 0, 'observed': 0}
        strategy = operation.as_strategy(
            generation_mode=GenerationMode(mode), media_type='application/json', query={}, cookies={},
            headers={'Authorization': f'Bearer {fixture.server_key}', 'Origin': fixture.browser_origin},
        ).filter(lambda case: case.media_type == 'application/json').filter(generated_transport_ok)

        if mode == 'negative':
            strategy = strategy.filter(lambda case: case.meta.is_negative_at(ParameterLocation.BODY)
                                       and (not isinstance(case.body, dict) or 'events' not in case.body))
        strategy = strategy.map(lambda case: case.operation.Case(
            body=case.body, media_type='application/json', query={}, cookies={},
            headers={'Authorization': f'Bearer {fixture.server_key}', 'Origin': fixture.browser_origin}, _meta=case.meta))
        if mode == 'positive':
            strategy = strategy.filter(lambda case: isinstance(case.body, dict) and ('events' in case.body) == (shape == 'batch'))
            # The schema describes timestamps, while the service additionally
            # requires a recent instant. Keep generated fields but put events
            # in today's acceptance window, so positive traffic must reach ACK.
            strategy = strategy.map(lambda case: case.operation.Case(
                body=recent_body(case.body),
                media_type=case.media_type, headers=case.headers, query=case.query, cookies=case.cookies, _meta=case.meta))

        @seed(config.seed)
        @settings(max_examples=examples, database=None, deadline=None, phases=[Phase.generate],
                  suppress_health_check=[HealthCheck.filter_too_much, HealthCheck.too_slow],
                  print_blob=False, report_multiple_bugs=False)
        @given(case=strategy)
        def exercise(case: Any) -> None:
            prepared = prepared_case(case)
            body = prepared.body or b''
            if isinstance(body, str):
                body = body.encode()
            headers = {name: value for name, value in prepared.headers.items() if name.lower() != 'content-length'}
            answer = fixture.request('POST', prepared.path_url, body=body, headers=headers)
            validate_generated(case, answer)
            request_id = answer.headers.get('x-request-id', '')
            assert str(uuid.UUID(request_id)) == request_id
            if answer.status >= 400:
                assert json.loads(answer.body)['request_id'] == request_id
            counts[mode] += 1
            shape_counts['sent'] += 1
            if (mode == 'positive' and answer.status == 202) or (mode == 'negative' and answer.status == 400):
                shape_counts['observed'] += 1

        try:
            exercise()
        except Exception as error:
            # Hypothesis also adds a falsifying-example note containing Case.
            raise AssertionError(f'ingestEvents {mode}: generated check failed ({type(error).__name__})') from None
        assert shape_counts['sent'] >= examples, f'ingestEvents {mode} {shape}: generated too few cases'
        expected_status = 202 if mode == 'positive' else 400
        assert shape_counts['observed'] > 0, f'ingestEvents {mode} {shape}: no generated {expected_status} control'
        print(f"ingestEvents schemathesis: {mode} shape={shape} cases={shape_counts['sent']} observed={shape_counts['observed']} seed={config.seed} standard OpenAPI checks PASS", flush=True)
    return counts

def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--mode', choices=('response-schemas', 'schemathesis'), required=True)
    args = parser.parse_args()
    if (os.environ.get('METRILARK_CI_SKIP_INGEST') == '1' and sys.platform == 'linux'
            and os.environ.get('CI') != 'true'):
        print(f'ingestEvents {args.mode}: skipped — Linux outside CI unsafe bind; auth checks retained', flush=True)
        return
    with sibling('ingest_fixture').stack() as fixture:
        if args.mode == 'response-schemas':
            matrix(fixture)
        else:
            generated(fixture)


if __name__ == '__main__':
    main()
