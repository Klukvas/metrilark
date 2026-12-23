import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { EventQueue } from '../src/queue';
import { isRetryable, LIMITS, NON_RETRY_STATUSES, retryDelay } from '../src/limits';
import { uuidv7 } from '../src/uuid';
import { parseResults } from '../src/results';
import { diagnosticError } from './mock-contract.mjs';
import type { ClientEvent, Notice } from '../src/types';
const event = (id = uuidv7()): ClientEvent => ({ schema_version: 1, event_id: id, name: 'pageview', occurred_at: new Date().toISOString() });
const acknowledge = (body: string, status = 'accepted'): Response => {
  const payload = JSON.parse(body) as ClientEvent | { events: ClientEvent[] };
  const events = 'events' in payload ? payload.events : [payload];
  return Response.json({ results: events.map((entry, index) => ({ index, event_id: entry.event_id, status })) }, { status: 202 });
};
type RetryAfterVector = Readonly<{ header: string | null; wait_ms: number; above_ceiling?: true; note?: string }>;
// The vector set both SDKs run (ADR-0002 §11, owner decision 2026-12-02).
const retryAfterVectors = JSON.parse(readFileSync(new URL('../../../docs/contracts/fixtures/vectors/retry_after.json', import.meta.url), 'utf8')) as { ceiling_ms: number; vectors: readonly RetryAfterVector[] };
const queues: EventQueue[] = [];
function setup() {
  const notices: Notice[] = [];
  const queue = new EventQueue({ project: 'mlk_prod_pk_00000000000000000000000000000test', endpoint: 'https://ingest.example/v1/events', onResult: notice => notices.push(notice) });
  queues.push(queue); return { queue, notices };
}
beforeEach(() => { vi.useFakeTimers({ toFake: ['Date', 'performance', 'setTimeout', 'clearTimeout'] }); vi.setSystemTime(new Date('2026-11-14T10:00:00Z')); });
afterEach(() => { queues.forEach(queue => queue.stop()); queues.length = 0; vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); });
describe('delivery', () => {
  it('uses simple CORS POST with public pid, fixed SDK and no credentials or custom headers', async () => {
    const fetch = vi.fn(async (_url, init) => acknowledge(String(init?.body)));
    vi.stubGlobal('fetch', fetch); const { queue, notices } = setup(); const item = event(); queue.enqueue(item); await queue.flush();
    const [url, init] = fetch.mock.calls[0] ?? [];
    expect(String(url)).toBe('https://ingest.example/v1/events?pid=mlk_prod_pk_00000000000000000000000000000test&sdk=browser%2F0.1.0');
    expect(init).toMatchObject({ method: 'POST', credentials: 'omit', mode: 'cors', redirect: 'error', referrerPolicy: 'no-referrer' });
    expect(init?.headers).toEqual({ 'Content-Type': 'text/plain;charset=UTF-8' });
    expect(notices).toEqual([{ index: 0, event_id: item.event_id, status: 'accepted' }]);
  });
  it('retries a dropped response with byte-identical payload and ID', async () => {
    let first = true;
    const fetch = vi.fn(async (_url, init) => { if (first) { first = false; throw new Error('private network payload'); } return acknowledge(String(init?.body), 'duplicate'); });
    vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0.5);
    const { queue, notices } = setup(); queue.enqueue(event()); await queue.flush();
    await vi.advanceTimersByTimeAsync(499); expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1); expect(fetch).toHaveBeenCalledTimes(2);
    expect(fetch.mock.calls[0]?.[1]?.body).toBe(fetch.mock.calls[1]?.[1]?.body); expect(notices[0]?.status).toBe('duplicate');
    expect(JSON.stringify(notices)).not.toContain('private');
  });
  it('replays a complete batch without merging newly queued events', async () => {
    const fetch = vi.fn(async (_url, init) => fetch.mock.calls.length === 1 ? new Response('', { status: 503 }) : acknowledge(String(init?.body)));
    vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(1);
    const { queue } = setup(); queue.enqueue(event()); queue.enqueue(event()); await queue.flush();
    queue.enqueue(event()); await vi.advanceTimersByTimeAsync(1000); await queue.flush();
    const bodies = fetch.mock.calls.map(([, init]) => String(init?.body));
    expect(bodies).toHaveLength(3); expect(bodies[1]).toBe(bodies[0]);
    expect(bodies.map(body => JSON.parse(body).events.length)).toEqual([2, 2, 1]);
  });
  it('retries the entire batch when clock reads straddle an entry readiness boundary', async () => {
    const fetch = vi.fn(async (_url, init) => fetch.mock.calls.length === 1 ? new Response('', { status: 503 }) : acknowledge(String(init?.body)));
    vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(1);
    let clock = 0; let stagger = true;
    vi.spyOn(performance, 'now').mockImplementation(() => stagger ? clock++ : clock);
    const wall = Date.now(); let wallReads = 0;
    const dateNow = vi.spyOn(Date, 'now').mockImplementation(() => wall + wallReads++);
    const { queue } = setup(); queue.enqueue(event()); queue.enqueue(event()); await queue.flush();
    dateNow.mockRestore(); vi.setSystemTime(wall - 60_000); stagger = false;
    // Manual flushes sweep the readiness boundary without advancing the wall clock.
    for (clock = 1000; clock < 1100 && fetch.mock.calls.length === 1; clock += 1) await queue.flush();
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(fetch.mock.calls[1]?.[1]?.body).toBe(fetch.mock.calls[0]?.[1]?.body);
  });
  it.each(NON_RETRY_STATUSES)('never retries HTTP %s', async status => {
    const fetch = vi.fn(async () => new Response('', { status })); vi.stubGlobal('fetch', fetch);
    const { queue } = setup(); queue.enqueue(event()); await queue.flush(); await vi.advanceTimersByTimeAsync(LIMITS.budgetMs); expect(fetch).toHaveBeenCalledTimes(1);
  });
  it.each([408, 429, 499, 502, 503, 504])('retries HTTP %s with no required body', async status => {
    const fetch = vi.fn(async () => new Response('', { status })); vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(1);
    const { queue, notices } = setup(); queue.enqueue(event()); await queue.flush(); await vi.runAllTimersAsync();
    expect(fetch).toHaveBeenCalledTimes(6); expect(notices).toMatchObject([{ status: 'dropped', code: 'retry_exhausted' }]);
  });
  // Caddy's own 502/503/504: temporarily_unavailable, no Retry-After; backoff from 1 s.
  it.each([502, 503, 504])('retries a Caddy %s without Retry-After after the backoff alone', async status => {
    const fetch = vi.fn(async (_url, init) => fetch.mock.calls.length === 1 ? Response.json({ code: 'temporarily_unavailable' }, { status }) : acknowledge(String(init?.body)));
    vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(1);
    const { queue, notices } = setup(); const item = event(); queue.enqueue(item); await queue.flush();
    await vi.advanceTimersByTimeAsync(999); expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1); expect(fetch).toHaveBeenCalledTimes(2);
    expect(fetch.mock.calls[1]?.[1]?.body).toBe(fetch.mock.calls[0]?.[1]?.body);
    expect(notices).toEqual([{ index: 0, event_id: item.event_id, status: 'accepted' }]);
  });
  it.each(retryAfterVectors.vectors.map(vector => [vector.header, vector] as const))('waits the shared Retry-After vector %j', async (_header, { header, wait_ms }) => {
    const fetch = vi.fn(async (_url, init) => fetch.mock.calls.length === 1 ? Response.json({ code: 'rate_limited' }, { status: 429, headers: header === null ? {} : { 'Retry-After': header } }) : acknowledge(String(init?.body)));
    vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
    const { queue } = setup(); queue.enqueue(event()); await queue.flush();
    if (wait_ms > 0) { await vi.advanceTimersByTimeAsync(wait_ms - 1); expect(fetch).toHaveBeenCalledTimes(1); }
    await vi.advanceTimersByTimeAsync(1); expect(fetch).toHaveBeenCalledTimes(2);
  });
  it('retries exactly the statuses of the ADR-0002 §11 row, by status alone', () => {
    expect(Array.from({ length: 500 }, (_, index) => index + 100).filter(isRetryable)).toEqual([408, 429, 499, 502, 503, 504]);
  });
  it('pauses the whole queue for exactly 300 s on Retry-After 901', async () => {
    const fetch = vi.fn(async (_url, init) => fetch.mock.calls.length === 1 ? Response.json({ code: 'rate_limited' }, { status: 429, headers: { 'Retry-After': '901' } }) : acknowledge(String(init?.body)));
    vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
    // The first event has under 300 s of budget left, so only the queue pause remains after the answer.
    const { queue, notices } = setup(); queue.enqueue(event()); vi.setSystemTime(Date.now() + LIMITS.budgetMs - 100_000); await queue.flush();
    expect(notices).toMatchObject([{ status: 'dropped', code: 'retry_exhausted' }]);
    const later = event(); queue.enqueue(later);
    await vi.advanceTimersByTimeAsync(LIMITS.retryAfterCeilingMs - 1); expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1); expect(fetch).toHaveBeenCalledTimes(2);
    expect(String(fetch.mock.calls[1]?.[1]?.body)).toContain(later.event_id);
  });
  it('honors Retry-After as a lower bound beyond jitter cap', async () => {
    const fetch = vi.fn(async () => Response.json({ code: 'rate_limited' }, { status: 429, headers: { 'Retry-After': '120' } })); vi.stubGlobal('fetch', fetch);
    const { queue } = setup(); queue.enqueue(event()); await queue.flush(); await vi.advanceTimersByTimeAsync(119_999); expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1); expect(fetch).toHaveBeenCalledTimes(2);
  });
  it('drops wait beyond budget and expires forward wall clock after device sleep', async () => {
    const fetch = vi.fn(async () => Response.json({ code: 'rate_limited' }, { status: 429, headers: { 'Retry-After': '300' } })); vi.stubGlobal('fetch', fetch);
    const { queue, notices } = setup(); queue.enqueue(event()); vi.setSystemTime(Date.now() + LIMITS.budgetMs - 300_000); await queue.flush(); expect(notices[0]?.code).toBe('retry_exhausted');
    queue.enqueue(event()); vi.setSystemTime(Date.now() + LIMITS.budgetMs); await queue.flush(); expect(fetch).toHaveBeenCalledTimes(1);
  });
  it('uses monotonic age when wall clock rolls backward', async () => {
    const fetch = vi.fn(async () => new Response('', { status: 503 })); vi.stubGlobal('fetch', fetch); vi.spyOn(performance, 'now').mockReturnValue(0);
    const { queue, notices } = setup(); queue.enqueue(event()); vi.setSystemTime(Date.now() - 3_600_000); vi.spyOn(performance, 'now').mockReturnValue(LIMITS.budgetMs);
    await queue.flush(); expect(fetch).not.toHaveBeenCalled(); expect(notices[0]?.code).toBe('retry_exhausted');
  });
  it('bounds a hung fetch and a hung response body within the retry budget', async () => {
    const fetch = vi.fn(() => new Promise<Response>(() => {})); vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(1);
    const { queue, notices } = setup(); queue.enqueue(event()); const pending = queue.flush(); await vi.advanceTimersByTimeAsync(LIMITS.requestTimeoutMs); await pending;
    expect(fetch.mock.calls[0]?.[1]?.signal?.aborted).toBe(true); await vi.runAllTimersAsync(); expect(fetch).toHaveBeenCalledTimes(6); expect(notices[0]?.code).toBe('retry_exhausted');
  });
  it.each([{ status: 410, code: 'project_unavailable' }, { status: 429, code: 'quota_exceeded' }])('clears all events and stops for $code', async failure => {
    const fetch = vi.fn(async () => Response.json({ code: failure.code }, { status: failure.status })); vi.stubGlobal('fetch', fetch);
    const { queue, notices } = setup(); queue.enqueue(event()); queue.enqueue(event()); await queue.flush(); expect(queue.enqueue(event())).toBe(false);
    await vi.runAllTimersAsync(); expect(fetch).toHaveBeenCalledTimes(1); expect(notices).toHaveLength(2); expect(notices.every(notice => notice.code === failure.code && notice.status === 'stopped')).toBe(true);
    const next = setup(); next.queue.enqueue(event()); await next.queue.flush(); expect(fetch).toHaveBeenCalledTimes(2);
  });
  it('drops invalid diagnostics, removes dt, and accepts ordinary events later', async () => {
    const fetch = vi.fn(async (url, init) => String(url).includes('dt=') ? Response.json({ code: 'diagnostic_token_invalid' }, { status: 400 }) : acknowledge(String(init?.body)));
    vi.stubGlobal('fetch', fetch); const { queue, notices } = setup(); queue.enqueue(event(), 'mlk_prod_dt_00000000000000000000000000000test'); await queue.flush();
    queue.enqueue(event()); await queue.flush(); expect(fetch).toHaveBeenCalledTimes(2); expect(String(fetch.mock.calls[1]?.[0])).not.toContain('dt='); expect(notices.map(notice => notice.status)).toEqual(['dropped', 'accepted']);
  });
  it('sends <=100 events per normal request and snapshots mutable caller input', async () => {
    const bodies: string[] = []; vi.stubGlobal('fetch', vi.fn(async (_url, init) => { bodies.push(String(init?.body)); return acknowledge(String(init?.body)); }));
    const { queue } = setup(); const properties = { plan: 'pro' }; queue.enqueue({ ...event(), properties }); properties.plan = 'secret';
    for (let index = 0; index < 100; index += 1) queue.enqueue(event()); await queue.flush(); await vi.runAllTimersAsync();
    expect(bodies.map(body => JSON.parse(body).events.length)).toEqual([100, 1]); expect(bodies.join('')).not.toContain('secret');
  });
  it('sends exactly one bounded plain beacon and no retry, including active payload', async () => {
    const sendBeacon = vi.fn(() => true); vi.stubGlobal('navigator', { sendBeacon }); vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(() => {})));
    const { queue } = setup(); const original = event(); queue.enqueue(original); const pending = queue.flush(); queue.enqueue(event()); queue.pagehide(); queue.pagehide();
    expect(sendBeacon).toHaveBeenCalledTimes(1); const [url, blob] = sendBeacon.mock.calls[0] ?? [];
    expect(String(url)).toContain('pid=mlk_prod_pk_00000000000000000000000000000test'); expect(blob.type).toBe('text/plain;charset=utf-8'); expect(blob.size).toBeLessThanOrEqual(60_000);
    expect(await blob.text()).toContain(original.event_id); await vi.advanceTimersByTimeAsync(LIMITS.requestTimeoutMs); await pending; expect(sendBeacon).toHaveBeenCalledTimes(1);
  });
  it('limits pagehide to 60000 UTF8 bytes with honest loss', async () => {
    const sendBeacon = vi.fn(() => false); vi.stubGlobal('navigator', { sendBeacon }); const { queue, notices } = setup();
    for (let index = 0; index < 100; index += 1) queue.enqueue({ ...event(), properties: { text: '🚀'.repeat(1000) } });
    queue.pagehide(); const blob = sendBeacon.mock.calls[0]?.[1]; expect(blob.size).toBeLessThanOrEqual(60_000); expect(JSON.parse(await blob.text()).events.length).toBeLessThan(100); expect(notices.some(notice => notice.code === 'pagehide_limit')).toBe(true);
  });
  it('bounds queue growth and reports overflow without payload', () => {
    const { queue, notices } = setup(); for (let index = 0; index < LIMITS.queueEvents; index += 1) queue.enqueue(event()); expect(queue.enqueue(event())).toBe(false); expect(notices[0]?.code).toBe('queue_full');
  });
});
describe('contract primitives', () => {
  it('generates independent RFC9562 UUIDv7 CSPRNG identifiers', () => {
    const ids = Array.from({ length: 1000 }, () => uuidv7()); expect(new Set(ids).size).toBe(1000); ids.forEach(id => expect(id).toMatch(/^[a-f0-9]{8}-[a-f0-9]{4}-7[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/));
    expect(Number.parseInt(ids[0]?.replaceAll('-', '').slice(0, 12) ?? '', 16)).toBe(Date.now());
  });
  it('bounds full jitter and takes Retry-After as whole seconds 1–300 only', () => {
    expect(retryDelay(1, null, 0)).toBe(0); expect(retryDelay(1, null, 1)).toBe(1000); expect(retryDelay(20, null, 1)).toBe(60_000);
    expect(retryDelay(1, new Date(Date.now() + 120_000).toUTCString(), 0)).toBe(0);
    expect(retryDelay(1, 'invalid', .5)).toBe(500); expect(retryDelay(7, '5', 1)).toBe(60_000); expect(retryDelay(1, '86400', 1)).toBe(300_000);
    expect(retryAfterVectors.ceiling_ms).toBe(300_000);
    retryAfterVectors.vectors.forEach(({ header, wait_ms }) => { expect(retryDelay(1, header, 0)).toBe(wait_ms); });
  });
  it('validates every acknowledgement field and complete indexes before consuming any', () => {
    const item = event(); const valid = { results: [{ index: 0, event_id: item.event_id, status: 'duplicate', code: 'business_key_duplicate', accepted_at: new Date().toISOString(), original_event_id: uuidv7() }] };
    expect(parseResults(valid, [item])).toEqual(valid.results);
    for (const value of [{ results: [] }, { results: [valid.results[0], valid.results[0]] }, { results: [{ ...valid.results[0], index: 1 }] }, { results: [{ ...valid.results[0], event_id: 'wrong' }] }, { results: [{ ...valid.results[0], accepted_at: 'invalid' }] }]) expect(parseResults(value, [item])).toBeUndefined();
  });
  it('retries malformed 202 and does not announce partial success', async () => {
    const fetch = vi.fn(async () => Response.json({ results: [] }, { status: 202 })); vi.stubGlobal('fetch', fetch); const { queue, notices } = setup(); queue.enqueue(event()); await queue.flush(); await vi.runAllTimersAsync(); expect(fetch).toHaveBeenCalledTimes(6); expect(notices).toMatchObject([{ code: 'retry_exhausted' }]);
  });
  it.each([15, 16, 64, 65])('validates original_event_id boundary %s using named limits', length => {
    const item = event();
    const result = parseResults({ results: [{ index: 0, event_id: item.event_id, status: 'duplicate', code: 'business_key_duplicate', original_event_id: 'a'.repeat(length) }] }, [item]);
    expect(result !== undefined).toBe(length >= LIMITS.eventIdMinLength && length <= LIMITS.eventIdMaxLength);
    expect(parseResults({ results: [{ index: 0, event_id: item.event_id, status: 'duplicate', code: 'business_key_duplicate', original_event_id: `${'a'.repeat(length)}\n` }] }, [item])).toBeUndefined();
  });
});
describe('deadline and lifecycle regressions', () => {
  it('bounds delayed response body reading as well as header arrival', async () => {
    const fetch = vi.fn(async () => new Response(new ReadableStream(), { status: 202 })); vi.stubGlobal('fetch', fetch);
    const { queue, notices } = setup(); queue.enqueue(event()); const pending = queue.flush(); await vi.advanceTimersByTimeAsync(LIMITS.requestTimeoutMs); await pending;
    await vi.runAllTimersAsync(); expect(fetch).toHaveBeenCalledTimes(6); expect(notices[0]?.code).toBe('retry_exhausted');
  });
  it('includes an in-flight request in the remaining fifteen-minute budget', async () => {
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(() => {}))); const { queue, notices } = setup(); queue.enqueue(event()); vi.setSystemTime(Date.now() + LIMITS.budgetMs - 500);
    const pending = queue.flush(); await vi.advanceTimersByTimeAsync(500); await pending; expect(notices[0]?.code).toBe('retry_exhausted');
  });
  it('does not extend scheduled backoff when wall clock rolls back after failure', async () => {
    const fetch = vi.fn(async (_url, init) => fetch.mock.calls.length === 1 ? new Response('', { status: 503 }) : acknowledge(String(init?.body)));
    vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(1); const { queue } = setup(); queue.enqueue(event()); await queue.flush(); vi.setSystemTime(Date.now() - 60_000);
    await vi.advanceTimersByTimeAsync(1000); expect(fetch).toHaveBeenCalledTimes(2);
  });
  it('allows bfcache pageshow to resume sending, preserving terminal page flags', async () => {
    const sendBeacon = vi.fn(() => true); vi.stubGlobal('navigator', { sendBeacon }); vi.stubGlobal('fetch', vi.fn(async (_url, init) => acknowledge(String(init?.body))));
    const { queue, notices } = setup(); queue.enqueue(event()); queue.pagehide(); expect(queue.enqueue(event())).toBe(false); queue.pageshow(); expect(queue.enqueue(event())).toBe(true); await queue.flush(); expect(notices.some(notice => notice.status === 'accepted')).toBe(true);
    queue.stop('quota_exceeded'); queue.pageshow(); expect(queue.enqueue(event())).toBe(false);
  });
  it('limits a beacon to one hundred events, never retries a failed beacon', () => {
    const sendBeacon = vi.fn(() => false); vi.stubGlobal('navigator', { sendBeacon }); const { queue, notices } = setup();
    for (let index = 0; index < 101; index += 1) queue.enqueue(event()); queue.pagehide(); queue.pagehide(); expect(sendBeacon).toHaveBeenCalledTimes(1); expect(notices.filter(notice => notice.code === 'beacon_failed')).toHaveLength(100); expect(notices.filter(notice => notice.code === 'pagehide_limit')).toHaveLength(1);
  });
  it('accounts for expired entries as well as pagehide overflow', () => {
    const sendBeacon = vi.fn(() => true); vi.stubGlobal('navigator', { sendBeacon }); const { queue, notices } = setup();
    const expired = event(); queue.enqueue(expired); vi.setSystemTime(Date.now() + LIMITS.budgetMs);
    queue.enqueue(event()); queue.pagehide({ bytes: 0, events: 0 });
    expect(sendBeacon).not.toHaveBeenCalled();
    expect(notices).toHaveLength(2);
    expect(notices.find(notice => notice.event_id === expired.event_id)?.code).toBe('retry_exhausted');
    expect(notices.filter(notice => notice.code === 'pagehide_limit')).toHaveLength(1);
  });
});

describe('single-event diagnostic delivery', () => {
  it('mock rejects every token-bearing package, even a one-event envelope', () => {
    const item = event();
    expect(diagnosticError(true, { events: [item] }, true)?.code).toBe('diagnostic_token_invalid');
    expect(diagnosticError(true, { events: [item, item] }, true)?.code).toBe('diagnostic_token_invalid');
    expect(diagnosticError(true, item, true)).toBeUndefined();
    expect(diagnosticError(false, { events: [item] }, false)).toBeUndefined();
  });
  it('sends successful diagnostic as one raw event and leaves ordinary events token-free', async () => {
    const fetch = vi.fn(async (url, init) => {
      const body = JSON.parse(String(init?.body));
      const failure = diagnosticError(new URL(String(url)).searchParams.has('dt'), body, true);
      return failure ? Response.json(failure, { status: 400 }) : acknowledge(String(init?.body));
    });
    vi.stubGlobal('fetch', fetch); const { queue, notices } = setup(); const diagnostic = event(); const ordinary = event();
    queue.enqueue(diagnostic, 'mlk_prod_dt_00000000000000000000000000000test'); queue.enqueue(ordinary); await queue.flush(); await queue.flush();
    expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual(diagnostic);
    expect(JSON.parse(String(fetch.mock.calls[1]?.[1]?.body))).toEqual({ events: [ordinary] });
    expect(String(fetch.mock.calls[0]?.[0])).toContain('dt=mlk_prod_dt_00000000000000000000000000000test'); expect(String(fetch.mock.calls[1]?.[0])).not.toContain('dt=');
    expect(notices.map(notice => notice.status)).toEqual(['accepted', 'accepted']);
    queue.enqueue(event()); await queue.flush(); expect(String(fetch.mock.calls[2]?.[0])).not.toContain('dt=');
  });
  it('diagnostic400 discards only that event and ordinary events already queued are accepted', async () => {
    const fetch = vi.fn(async (url, init) => {
      const failure = diagnosticError(new URL(String(url)).searchParams.has('dt'), JSON.parse(String(init?.body)));
      return failure ? Response.json(failure, { status: 400 }) : acknowledge(String(init?.body));
    });
    vi.stubGlobal('fetch', fetch); const { queue, notices } = setup(); queue.enqueue(event(), 'mlk_prod_dt_unknown'); queue.enqueue(event()); await queue.flush(); await queue.flush();
    expect(fetch).toHaveBeenCalledTimes(2); expect(notices.map(notice => [notice.status, notice.code])).toEqual([['dropped', 'diagnostic_token_invalid'], ['accepted', undefined]]);
  });
  it('diagnostic retry snapshots raw bytes, event ID and token while ordinary events send separately', async () => {
    let failed = false;
    const fetch = vi.fn(async (url, init) => {
      if (String(url).includes('dt=') && !failed) { failed = true; return new Response('', { status: 503 }); }
      return acknowledge(String(init?.body));
    });
    vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(1); const { queue } = setup();
    queue.enqueue(event(), 'mlk_prod_dt_bound'); queue.enqueue(event()); await queue.flush(); await queue.flush(); await vi.advanceTimersByTimeAsync(1000);
    // The diagnostic 503 pauses the whole queue; both go out after it, as separate requests.
    await vi.waitFor(() => { expect(fetch.mock.calls.filter(([url]) => String(url).includes('dt='))).toHaveLength(2); });
    const attempts = fetch.mock.calls.filter(([url]) => String(url).includes('dt=')); expect(attempts).toHaveLength(2);
    expect(attempts[0]?.[0]).toBe(attempts[1]?.[0]); expect(attempts[0]?.[1]?.body).toBe(attempts[1]?.[1]?.body);
    expect(JSON.parse(String(attempts[0]?.[1]?.body))).not.toHaveProperty('events');
    expect(fetch.mock.calls.filter(([url]) => !String(url).includes('dt='))).toHaveLength(1);
  });
  it('does not beacon a diagnostic-only queue without its token', () => {
    const sendBeacon = vi.fn(() => true); vi.stubGlobal('navigator', { sendBeacon });
    const { queue, notices } = setup(); queue.enqueue(event(), 'mlk_prod_dt_00000000000000000000000000000test'); queue.pagehide();
    expect(sendBeacon).not.toHaveBeenCalled(); expect(notices).toMatchObject([{ status: 'dropped', code: 'diagnostic_discarded' }]);
  });
  it('pagehide drops pending diagnostic and sends ordinary events without dt', async () => {
    const sendBeacon = vi.fn(() => true); vi.stubGlobal('navigator', { sendBeacon }); const { queue, notices } = setup(); const diagnostic = event();
    queue.enqueue(diagnostic, 'mlk_prod_dt_00000000000000000000000000000test'); queue.enqueue(event()); queue.pagehide(); queue.pagehide();
    const [url, blob] = sendBeacon.mock.calls[0] ?? [];
    expect(sendBeacon).toHaveBeenCalledTimes(1); expect(String(url)).not.toContain('dt='); expect(String(url)).toContain('pid=');
    expect(blob.type).toBe('text/plain;charset=utf-8'); expect(await blob.text()).not.toContain(diagnostic.event_id);
    expect(notices.map(notice => notice.code)).toEqual(['beacon_unconfirmed', 'diagnostic_discarded']);
  });
});
describe('request ownership across pagehide and bfcache restore', () => {
  it.each(['reject', 'success', 'body'] as const)('ignores stale %s completion while a new request owns the queue', async kind => {
    const old = Promise.withResolvers<Response>();
    const oldBody = Promise.withResolvers<unknown>();
    const newer = Promise.withResolvers<Response>();
    const firstResponse = new Response('', { status: 202 });
    vi.spyOn(firstResponse, 'json').mockReturnValue(oldBody.promise);
    const fetch = vi.fn((_url, init) => {
      if (fetch.mock.calls.length === 1) return kind === 'body' ? Promise.resolve(firstResponse) : old.promise;
      if (fetch.mock.calls.length === 2) return newer.promise;
      return Promise.resolve(acknowledge(String(init?.body)));
    });
    const sendBeacon = vi.fn(() => true); vi.stubGlobal('navigator', { sendBeacon }); vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
    const { queue, notices } = setup(); const first = event(); const second = event(); const third = event();
    queue.enqueue(first); const oldPending = queue.flush(); await Promise.resolve(); await Promise.resolve();
    queue.pagehide(); queue.pageshow(); queue.enqueue(second); const newPending = queue.flush();
    expect(fetch).toHaveBeenCalledTimes(2); expect(sendBeacon).toHaveBeenCalledTimes(1);
    if (kind === 'reject') old.reject(new Error('late abort rejection'));
    else if (kind === 'body') oldBody.resolve({ results: [{ index: 0, event_id: first.event_id, status: 'accepted' }] });
    else old.resolve(acknowledge(String(fetch.mock.calls[0]?.[1]?.body)));
    await oldPending;
    expect(fetch.mock.calls[1]?.[1]?.signal?.aborted).toBe(false);
    queue.enqueue(third); await queue.flush(); expect(fetch).toHaveBeenCalledTimes(2);
    newer.resolve(acknowledge(String(fetch.mock.calls[1]?.[1]?.body))); await newPending; await queue.flush(); await vi.runAllTimersAsync();
    expect(fetch).toHaveBeenCalledTimes(3);
    const sentIds = fetch.mock.calls.flatMap(([, init]) => JSON.parse(String(init?.body)).events.map((item: ClientEvent) => item.event_id));
    expect(sentIds).toEqual([first.event_id, second.event_id, third.event_id]);
    expect(notices.filter(notice => notice.event_id === first.event_id).map(notice => notice.code)).toEqual(['beacon_unconfirmed']);
    expect(notices.filter(notice => notice.status === 'accepted').map(notice => notice.event_id)).toEqual([second.event_id, third.event_id]);
  });
  it('invalidates pending request ownership on stop before aborting', async () => {
    const deferred = Promise.withResolvers<Response>(); vi.stubGlobal('fetch', vi.fn(() => deferred.promise));
    const { queue, notices } = setup(); queue.enqueue(event()); const pending = queue.flush(); queue.stop(); deferred.resolve(Response.json({ code: 'quota_exceeded' }, { status: 429 })); await pending;
    expect(notices.map(notice => notice.code)).toEqual(['destroyed']);
  });
  it('automatically schedules events after pagehide cancels the initial flush timer', async () => {
    vi.stubGlobal('navigator', { sendBeacon: vi.fn(() => true) });
    const fetch = vi.fn(async (_url, init) => acknowledge(String(init?.body))); vi.stubGlobal('fetch', fetch);
    const { queue } = setup(); queue.enqueue(event()); queue.pagehide(); queue.pageshow(); const next = event(); queue.enqueue(next);
    await vi.advanceTimersByTimeAsync(LIMITS.flushMs); expect(fetch).toHaveBeenCalledTimes(1);
    expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body)).events[0].event_id).toBe(next.event_id);
  });
});
