// Findings of the 2-04 review that the earlier suites did not catch.
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { EventQueue } from '../src/queue';
import { uuidv7 } from '../src/uuid';
import type { ClientEvent, Notice } from '../src/types';
import { TEST_PUBLIC_ID } from './ids';

const event = (): ClientEvent => ({ schema_version: 1, event_id: uuidv7(), name: 'signup', occurred_at: new Date().toISOString() });
const queues: EventQueue[] = [];
const setup = (): { queue: EventQueue; notices: Notice[] } => {
  const notices: Notice[] = [];
  const queue = new EventQueue({ project: TEST_PUBLIC_ID, endpoint: 'https://ingest.example/v1/events', onResult: notice => notices.push(notice) });
  queues.push(queue); return { queue, notices };
};
beforeEach(() => { vi.useFakeTimers({ toFake: ['Date', 'performance', 'setTimeout', 'clearTimeout'] }); vi.setSystemTime(new Date('2026-11-27T10:00:00Z')); });
afterEach(() => { queues.forEach(queue => queue.stop()); queues.length = 0; vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); });

it.each([
  [503, 'temporarily_unavailable'],
  [429, 'rate_limited'],
])('holds an event tracked during a %s flight behind its Retry-After', async (status, code) => {
  let answer: (response: Response) => void = () => undefined;
  const fetch = vi.fn(() => new Promise<Response>(resolve => { answer = resolve; }));
  vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
  const { queue } = setup();
  queue.enqueue(event()); const first = queue.flush();
  queue.enqueue(event()); // arrives while the first request is in flight
  answer(Response.json({ code }, { status, headers: { 'Retry-After': '3' } })); await first;
  await vi.advanceTimersByTimeAsync(2_999);
  expect(fetch).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(1);
  expect(fetch).toHaveBeenCalledTimes(2);
});

it('does not let a manual flush jump the server pause', async () => {
  const fetch = vi.fn(async () => Response.json({ code: 'temporarily_unavailable' }, { status: 503, headers: { 'Retry-After': '5' } }));
  vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
  const { queue } = setup();
  queue.enqueue(event()); await queue.flush();
  queue.enqueue(event()); await queue.flush();
  expect(fetch).toHaveBeenCalledTimes(1);
});

// Council 2-04 round 2 (offline, 3:0 for B): a request is not attempted
// while the browser knows it is offline; the 15-minute budget still bounds it.
const network = { onLine: false };
const offlineSetup = (): { queue: EventQueue; notices: Notice[]; fetch: ReturnType<typeof vi.fn> } => {
  network.onLine = false;
  vi.stubGlobal('navigator', network);
  const fetch = vi.fn(async (_url: unknown, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body)) as { events: ClientEvent[] };
    return Response.json({ results: body.events.map((entry, index) => ({ index, event_id: entry.event_id, status: 'accepted' })) }, { status: 202 });
  });
  vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0.5);
  return { ...setup(), fetch };
};

it('sends nothing and drops nothing during 14 minutes offline, manual flushes included', async () => {
  const { queue, notices, fetch } = offlineSetup();
  queue.enqueue(event());
  for (let minute = 0; minute < 14; minute += 1) { await queue.flush(); await vi.advanceTimersByTimeAsync(60_000); }
  expect(fetch).not.toHaveBeenCalled();
  expect(notices).toEqual([]);
});

it('drops the event as retry_exhausted at the budget, without spinning timers', async () => {
  const { queue, notices, fetch } = offlineSetup();
  const timers = vi.spyOn(globalThis, 'setTimeout');
  queue.enqueue(event());
  await vi.advanceTimersByTimeAsync(15 * 60_000 + 1_000);
  expect(fetch).not.toHaveBeenCalled();
  expect(notices).toMatchObject([{ status: 'dropped', code: 'retry_exhausted' }]);
  expect(timers.mock.calls.length).toBeLessThan(40);
});

it('after `online` sends with jitter and still has all six attempts', async () => {
  const { queue, notices, fetch } = offlineSetup();
  fetch.mockImplementation(async () => new Response('', { status: 503 }));
  queue.enqueue(event());
  await vi.advanceTimersByTimeAsync(5 * 60_000);
  network.onLine = true; queue.online();
  await vi.advanceTimersByTimeAsync(10 * 60_000);
  expect(fetch).toHaveBeenCalledTimes(6);
  expect(notices).toMatchObject([{ status: 'dropped', code: 'retry_exhausted' }]);
});

it('notices coming back online without the event within a minute', async () => {
  const { queue, fetch } = offlineSetup();
  queue.enqueue(event());
  await vi.advanceTimersByTimeAsync(3 * 60_000);
  network.onLine = true;
  await vi.advanceTimersByTimeAsync(60_000);
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('installs the `online` listener with the tracker and removes it on destroy', async () => {
  const { createTracker } = await import('../src/index');
  const add = vi.fn(); const remove = vi.fn();
  vi.stubGlobal('addEventListener', add); vi.stubGlobal('removeEventListener', remove);
  vi.stubGlobal('document', { referrer: '', addEventListener: vi.fn(), removeEventListener: vi.fn(), visibilityState: 'visible' });
  vi.stubGlobal('location', new URL('https://example.com/'));
  vi.stubGlobal('history', { state: null, pushState: () => undefined, replaceState: () => undefined });
  const instance = createTracker({ project: TEST_PUBLIC_ID, endpoint: 'https://ingest.example/v1/events', mode: 'manual' });
  const listener = add.mock.calls.find(([type]) => type === 'online')?.[1];
  expect(listener).toBeTypeOf('function');
  instance.destroy();
  expect(remove.mock.calls.some(([type, callback]) => type === 'online' && callback === listener)).toBe(true);
});

it.each(['hostname_not_allowed', 'invalid_occurred_at', 'event_too_old', 'event_name_blocked', 'invalid_payload'])('passes a 400 %s through to the notice', async code => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ code, message: 'x', request_id: 'r' }, { status: 400 })));
  const { queue, notices } = setup(); const item = event(); queue.enqueue(item); await queue.flush();
  expect(notices).toEqual([{ event_id: item.event_id, status: 'dropped', code }]);
});

it('keeps an unknown 400 code out of the notice', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ code: 'something_new', message: 'x', request_id: 'r' }, { status: 400 })));
  const { queue, notices } = setup(); const item = event(); queue.enqueue(item); await queue.flush();
  expect(notices).toEqual([{ event_id: item.event_id, status: 'dropped', code: 'request_rejected' }]);
});

it('reports a diagnostic pageview left at pagehide as diagnostic_discarded, not pagehide_limit', () => {
  vi.stubGlobal('navigator', { onLine: true, sendBeacon: vi.fn(() => true) });
  const { queue, notices } = setup(); const diagnostic = event(); const ordinary = event();
  queue.enqueue(diagnostic, 'mlk_prod_dt_00000000000000000000000000000test'); queue.enqueue(ordinary);
  queue.pagehide();
  expect(notices).toEqual([
    { event_id: ordinary.event_id, status: 'dropped', code: 'beacon_unconfirmed' },
    { event_id: diagnostic.event_id, status: 'dropped', code: 'diagnostic_discarded' },
  ]);
});

// Review round 2: the queue pause is capped; out-of-contract Retry-After cannot stall a tab.
it('caps the queue pause: an event tracked after Retry-After 86400 is still attempted', async () => {
  let calls = 0;
  const fetch = vi.fn(async (_url: unknown, init?: RequestInit) => {
    calls += 1;
    if (calls === 1) return Response.json({ code: 'temporarily_unavailable' }, { status: 503, headers: { 'Retry-After': '86400' } });
    const body = JSON.parse(String(init?.body)) as { events: ClientEvent[] };
    return Response.json({ results: body.events.map((entry, index) => ({ index, event_id: entry.event_id, status: 'accepted' })) }, { status: 202 });
  });
  vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
  const { queue, notices } = setup();
  queue.enqueue(event()); await queue.flush();
  const later = event(); queue.enqueue(later);
  await vi.advanceTimersByTimeAsync(5 * 60_000 - 1_000);
  expect(fetch).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(2_000);
  await vi.waitFor(() => { expect(notices.some(notice => notice.event_id === later.event_id && notice.status === 'accepted')).toBe(true); });
});

it('an ordinary event does not wait behind a diagnostic retry timer', async () => {
  let calls = 0;
  const fetch = vi.fn(async (url: unknown, init?: RequestInit) => {
    calls += 1;
    if (String(url).includes('dt=')) return Response.json({ code: 'rate_limited', scope: 'ip_prefix' }, { status: 429, headers: { 'Retry-After': '180' } });
    const body = JSON.parse(String(init?.body)) as { events: ClientEvent[] };
    return Response.json({ results: body.events.map((entry, index) => ({ index, event_id: entry.event_id, status: 'accepted' })) }, { status: 202 });
  });
  vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
  const { queue } = setup();
  queue.enqueue(event(), 'mlk_prod_dt_00000000000000000000000000000test'); await queue.flush();
  queue.enqueue(event());
  await vi.advanceTimersByTimeAsync(2_000);
  expect(calls).toBe(2);
});

it('a diagnostic 503 pauses the queue like any overload answer', async () => {
  const fetch = vi.fn(async () => Response.json({ code: 'temporarily_unavailable' }, { status: 503, headers: { 'Retry-After': '5' } }));
  vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
  const { queue } = setup();
  queue.enqueue(event(), 'mlk_prod_dt_00000000000000000000000000000test'); await queue.flush();
  queue.enqueue(event()); await queue.flush();
  await vi.advanceTimersByTimeAsync(4_999);
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('a diagnostic 429 of the project limit pauses the queue; only scope ip_prefix is the token own', async () => {
  const fetch = vi.fn(async () => Response.json({ code: 'rate_limited', scope: 'project' }, { status: 429, headers: { 'Retry-After': '30' } }));
  vi.stubGlobal('fetch', fetch); vi.spyOn(Math, 'random').mockReturnValue(0);
  const { queue } = setup();
  queue.enqueue(event(), 'mlk_prod_dt_00000000000000000000000000000test'); await queue.flush();
  queue.enqueue(event());
  await vi.advanceTimersByTimeAsync(29_000);
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('a new event does not cut the reconnect jitter short', async () => {
  const { queue, fetch } = offlineSetup();
  vi.spyOn(Math, 'random').mockReturnValue(1);
  network.onLine = true;
  fetch.mockImplementationOnce(async () => { throw new Error('network'); });
  queue.enqueue(event()); await queue.flush(); // attempt 1 fails while online
  network.onLine = false;
  await vi.advanceTimersByTimeAsync(60_000);
  expect(fetch).toHaveBeenCalledTimes(1);
  network.onLine = true; queue.online(); // attempt 2: jitter 2 s × random 1
  queue.enqueue(event());
  await vi.advanceTimersByTimeAsync(1_999);
  expect(fetch).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(2);
  // The retried batch, then the new event as its own batch.
  expect(fetch.mock.calls.length).toBeGreaterThanOrEqual(2);
});
