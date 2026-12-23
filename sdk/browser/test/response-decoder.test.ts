import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createTracker, type Tracker } from '../src/index';
import { LIMITS } from '../src/limits';
import type { Notice } from '../src/types';
import { publicId } from './ids';

let instance: Tracker | undefined;
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date', 'performance', 'setTimeout', 'clearTimeout'] });
  vi.setSystemTime(new Date('2026-11-16T10:00:00Z'));
  const events = new EventTarget();
  vi.stubGlobal('location', new URL('https://example.com/catalog'));
  vi.stubGlobal('document', { referrer: '' });
  vi.stubGlobal('addEventListener', events.addEventListener.bind(events));
  vi.stubGlobal('removeEventListener', events.removeEventListener.bind(events));
});
afterEach(() => {
  instance?.destroy(); instance = undefined;
  vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers();
});
const tracker = (notices: Notice[]): Tracker => {
  instance = createTracker({ project: publicId('decoder'), endpoint: 'https://ingest.example/v1/events', mode: 'manual', onResult: notice => notices.push(notice) });
  return instance;
};
type WireResult = Readonly<Record<string, unknown>>;
const respond = (body: (results: readonly WireResult[]) => unknown): void => {
  vi.stubGlobal('fetch', vi.fn(async (_url, init) => {
    const request = JSON.parse(String(init?.body)) as { events: { event_id: string }[] };
    return Response.json(body(request.events.map((event, index) => ({ index, event_id: event.event_id, status: 'accepted' }))), { status: 202 });
  }));
};

it.each(['envelope', 'result', 'details', 'fields'])('ignores unknown %s fields without retrying or exposing them in notices', async level => {
  const fields = [{ path: '/name', code: 'invalid' }];
  respond(results => ({
    ...(level === 'envelope' ? { future: { private: 'canary' } } : {}),
    results: results.map(result => ({
      ...result, status: 'rejected', code: 'invalid_payload',
      ...(level === 'result' ? { future: { private: 'canary' } } : {}),
      details: {
        fields: level === 'fields' ? fields.map(field => ({ ...field, future: { private: 'canary' } })) : fields,
        ...(level === 'details' ? { future: { private: 'canary' } } : {}),
      },
    })),
  }));
  const notices: Notice[] = []; const sdk = tracker(notices);
  const id = sdk.track('purchase'); expect(id).toBeTypeOf('string'); await sdk.flush();
  expect(notices).toEqual([{ index: 0, event_id: id, status: 'rejected', code: 'invalid_payload', details: { fields } }]);
  await vi.runAllTimersAsync(); await sdk.flush();
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(notices).toHaveLength(1);
});

it('accepts a mixed batch with extra fields at every response level without retrying', async () => {
  respond(results => ({ future: 'canary', results: [
    { ...results[0], future: 'canary' },
    { ...results[1], status: 'rejected', code: 'invalid_payload', future: 'canary', details: {
      future: 'canary', fields: [{ path: '/name', code: 'invalid', future: 'canary' }],
    } },
  ] }));
  const notices: Notice[] = []; const sdk = tracker(notices);
  const accepted = sdk.track('first'); const rejected = sdk.track('second');
  await sdk.flush(); await vi.runAllTimersAsync(); await sdk.flush();
  expect(notices).toEqual([
    { index: 0, event_id: accepted, status: 'accepted' },
    { index: 1, event_id: rejected, status: 'rejected', code: 'invalid_payload', details: { fields: [{ path: '/name', code: 'invalid' }] } },
  ]);
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('completes a future rejection with valid details and ignores their unknown fields', async () => {
  respond(results => ({ results: results.map(result => ({
    ...result, status: 'rejected', code: 'future_server_code',
    details: { future: 'canary', fields: [{ path: '/properties/plan', code: 'future_rule', future: 'canary' }] },
  })) }));
  const notices: Notice[] = []; const sdk = tracker(notices);
  const id = sdk.track('purchase'); await sdk.flush();
  expect(notices).toEqual([{ index: 0, event_id: id, status: 'rejected', code: 'future_server_code', details: { fields: [{ path: '/properties/plan', code: 'future_rule' }] } }]);
  await vi.runAllTimersAsync(); await sdk.flush();
  expect(fetch).toHaveBeenCalledTimes(1); expect(notices).toHaveLength(1);
});

it.each([
  { status: 'accepted' },
  { status: 'duplicate' },
  { status: 'conflict' },
  { status: 'rejected' },
  { status: 'duplicate', accepted_at: '2026-11-16T10:00:00Z', original_event_id: 'original_event_1234' },
])('completes $status with an unknown string code and valid metadata exactly once', async result => {
  respond(results => ({ results: results.map(entry => ({ ...entry, ...result, code: 'future_server_code' })) }));
  const notices: Notice[] = []; const sdk = tracker(notices);
  const id = sdk.track('purchase'); expect(id).toBeTypeOf('string'); await sdk.flush();
  expect(notices).toEqual([{ index: 0, event_id: id, ...result, code: 'future_server_code' }]);
  await vi.runAllTimersAsync(); await sdk.flush();
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(notices).toHaveLength(1);
});

type MalformedResponse = Readonly<{ name: string; body: (results: readonly WireResult[]) => unknown }>;
const malformedResult = (name: string, patch: WireResult): MalformedResponse => ({
  name, body: results => ({ results: results.map((result, index) => index === 1 ? { ...result, ...patch } : result) }),
});
const rejection = { status: 'rejected', code: 'invalid_payload' };
const futureRejection = { status: 'rejected', code: 'future_server_code' };
const futureDuplicate = { status: 'duplicate', code: 'future_server_code' };
const fields = [{ path: '/name', code: 'invalid' }];
it.each<MalformedResponse>([
  { name: 'null envelope', body: () => null },
  { name: 'array envelope', body: () => [] },
  { name: 'missing results', body: () => ({ future: true }) },
  { name: 'non-array results', body: () => ({ results: {} }) },
  { name: 'empty results', body: () => ({ results: [] }) },
  { name: 'partial results', body: results => ({ results: results.slice(0, 1) }) },
  { name: 'extra results', body: results => ({ results: [...results, results[0]] }) },
  { name: 'null result', body: results => ({ results: [results[0], null] }) },
  { name: 'array result', body: results => ({ results: [results[0], []] }) },
  { name: 'non-string batch_id', body: results => ({ results, batch_id: 42 }) },
  { name: 'null batch_id', body: results => ({ results, batch_id: null }) },
  malformedResult('duplicate index', { index: 0 }),
  malformedResult('negative index', { index: -1 }),
  malformedResult('out-of-range index', { index: 2 }),
  malformedResult('fractional index', { index: 0.5 }),
  malformedResult('string index', { index: '1' }),
  malformedResult('missing index', { index: undefined }),
  malformedResult('mismatched event_id', { event_id: 'wrong_event_1234' }),
  malformedResult('non-string event_id', { event_id: 1234 }),
  malformedResult('missing accepted event_id', { event_id: undefined }),
  malformedResult('missing duplicate event_id', { status: 'duplicate', event_id: undefined }),
  malformedResult('missing conflict event_id', { status: 'conflict', code: 'event_conflict', event_id: undefined }),
  malformedResult('missing future rejected event_id', { ...futureRejection, event_id: undefined }),
  malformedResult('missing other rejected event_id', { status: 'rejected', code: 'hostname_not_allowed', event_id: undefined }),
  malformedResult('mismatched invalid_payload event_id', { ...rejection, event_id: 'wrong_event_1234' }),
  malformedResult('unknown status', { status: 'future_status', code: 'future_server_code' }),
  malformedResult('missing status', { status: undefined }),
  malformedResult('number status', { status: 1 }),
  malformedResult('null status', { status: null }),
  malformedResult('array status', { status: ['accepted'] }),
  malformedResult('object status', { status: { value: 'accepted' } }),
  malformedResult('number code', { code: 42 }),
  malformedResult('null code', { code: null }),
  malformedResult('array code', { ...rejection, code: ['invalid_payload'] }),
  malformedResult('object code', { code: { value: 'future_server_code' } }),
  malformedResult('missing rejected code', { status: 'rejected' }),
  malformedResult('missing conflict code', { status: 'conflict' }),
  malformedResult('incompatible known accepted code', { code: 'invalid_payload' }),
  malformedResult('incompatible known duplicate code', { status: 'duplicate', code: 'event_conflict' }),
  malformedResult('incompatible known rejected code', { status: 'rejected', code: 'business_key_duplicate' }),
  malformedResult('non-string accepted_at', { code: 'future_server_code', accepted_at: 42 }),
  malformedResult('malformed accepted_at', { accepted_at: 'yesterday' }),
  malformedResult('unparseable accepted_at', { accepted_at: '2026-13-16T10:00:00Z' }),
  malformedResult('date-only accepted_at', { accepted_at: '2026-11-16' }),
  malformedResult('rejected accepted_at', { ...futureRejection, accepted_at: '2026-11-16T10:00:00Z' }),
  malformedResult('conflict accepted_at', { status: 'conflict', code: 'future_server_code', accepted_at: '2026-11-16T10:00:00Z' }),
  malformedResult('non-string original_event_id', { ...futureDuplicate, original_event_id: 42 }),
  malformedResult('short original_event_id', { ...futureDuplicate, original_event_id: 'a'.repeat(LIMITS.eventIdMinLength - 1) }),
  malformedResult('long original_event_id', { ...futureDuplicate, original_event_id: 'a'.repeat(LIMITS.eventIdMaxLength + 1) }),
  malformedResult('unsafe original_event_id', { ...futureDuplicate, original_event_id: 'original_event_12!' }),
  malformedResult('newline original_event_id', { ...futureDuplicate, original_event_id: 'original_event_1234\n' }),
  malformedResult('accepted original_event_id', { code: 'future_server_code', original_event_id: 'original_event_1234' }),
  malformedResult('conflict original_event_id', { status: 'conflict', code: 'future_server_code', original_event_id: 'original_event_1234' }),
  malformedResult('rejected original_event_id', { ...futureRejection, original_event_id: 'original_event_1234' }),
  malformedResult('accepted details', { code: 'future_server_code', details: { fields } }),
  malformedResult('duplicate details', { ...futureDuplicate, details: { fields } }),
  malformedResult('conflict details', { status: 'conflict', code: 'future_server_code', details: { fields } }),
  malformedResult('incompatible known rejected details', { status: 'rejected', code: 'payload_too_large', details: { fields } }),
  malformedResult('null details', { ...futureRejection, details: null }),
  malformedResult('array details', { ...rejection, details: [] }),
  malformedResult('missing details.fields', { ...futureRejection, details: { future: true } }),
  malformedResult('non-array details.fields', { ...futureRejection, details: { fields: {} } }),
  malformedResult('too many details.fields', { ...futureRejection, details: { fields: Array.from({ length: LIMITS.resultFields + 1 }, () => fields[0]) } }),
  ...[
    null, [], {}, { code: 'invalid' }, { path: '/name' },
    { path: 1, code: 'invalid' }, { path: 'name', code: 'invalid' }, { path: '/bad~2escape', code: 'invalid' },
    { path: '/name', code: 1 }, { path: '/name', code: 'Invalid' }, { path: '/name', code: 'a'.repeat(65) },
  ].map((field, index) => malformedResult(`malformed details.fields item ${index}`, { ...futureRejection, details: { fields: [field], future: true } })),
])('retries the complete batch without partial ACK for $name', async scenario => {
  vi.spyOn(Math, 'random').mockReturnValue(0.5);
  respond(scenario.body);
  const notices: Notice[] = []; const sdk = tracker(notices);
  expect(sdk.track('first')).toBeTypeOf('string'); expect(sdk.track('second')).toBeTypeOf('string');
  await sdk.flush(); expect(notices).toEqual([]);
  await vi.advanceTimersByTimeAsync(500);
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(vi.mocked(fetch).mock.calls[1]?.[1]?.body).toBe(vi.mocked(fetch).mock.calls[0]?.[1]?.body);
  expect(notices).toEqual([]);
});

it.each(['invalid_payload', 'payload_too_large'])('permits missing event_id only for rejected %s', async code => {
  respond(results => ({ results: results.map(({ event_id: _eventId, ...result }) => ({ ...result, status: 'rejected', code })) }));
  const notices: Notice[] = []; const sdk = tracker(notices);
  const id = sdk.track('purchase'); await sdk.flush(); await vi.runAllTimersAsync();
  expect(notices).toEqual([{ index: 0, event_id: id, status: 'rejected', code }]);
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('acknowledges reordered indexes and valid optional formats while ignoring future fields', async () => {
  const acceptedAt = '2026-11-16T10:00:00.123456789+02:00';
  const originalId = 'a'.repeat(LIMITS.eventIdMaxLength);
  const validFields = Array.from({ length: LIMITS.resultFields }, () => ({ path: '/properties/a~1b~0c', code: 'a'.repeat(64) }));
  respond(results => ({ batch_id: 'batch', future: true, results: [
    { ...results[1], status: 'duplicate', code: 'future_server_code', original_event_id: originalId, accepted_at: acceptedAt, future: true },
    { ...results[0], status: 'rejected', code: 'future_server_code', details: { fields: validFields }, future: true },
  ] }));
  const notices: Notice[] = []; const sdk = tracker(notices);
  const first = sdk.track('first'); const second = sdk.track('second');
  await sdk.flush(); await vi.runAllTimersAsync(); await sdk.flush();
  expect(notices).toEqual([
    { index: 1, event_id: second, status: 'duplicate', code: 'future_server_code', original_event_id: originalId, accepted_at: acceptedAt },
    { index: 0, event_id: first, status: 'rejected', code: 'future_server_code', details: { fields: validFields } },
  ]);
  expect(fetch).toHaveBeenCalledTimes(1);
});
