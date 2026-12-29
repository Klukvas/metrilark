import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createTracker, type Tracker } from '../src/index';
import { LIMITS } from '../src/limits';
import type { ClientEvent, Notice } from '../src/types';
import { eventViolations, readContract } from './event-schema';
import { publicId } from './ids';

type Sent = Readonly<{ via: 'fetch' | 'beacon'; url: string; events: readonly ClientEvent[] }>;
let count = 5_000;
let events: EventTarget;
let sent: readonly Sent[] = [];
let trackers: readonly Tracker[] = [];
let answer: (events: readonly ClientEvent[]) => Response;

const accept = (batch: readonly ClientEvent[]): Response => Response.json({ results: batch.map((event, index) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202 });
const parse = (body: string): readonly ClientEvent[] => { const value = JSON.parse(body) as ClientEvent & { events?: readonly ClientEvent[] }; return value.events ?? [value]; };
beforeEach(() => {
  count += 1; sent = []; trackers = []; answer = accept;
  events = new EventTarget();
  vi.stubEnv('TZ', 'UTC');
  vi.useFakeTimers({ now: new Date('2026-11-11T10:00:00Z') });
  vi.stubGlobal('location', new URL('https://example.com/start'));
  vi.stubGlobal('document', { referrer: '', visibilityState: 'visible', addEventListener: events.addEventListener.bind(events), removeEventListener: events.removeEventListener.bind(events) });
  const move = (_data: unknown, _unused: string, url?: string | URL | null): void => { if (url) vi.stubGlobal('location', new URL(url, location.href)); };
  vi.stubGlobal('history', { pushState: move, replaceState: move });
  vi.stubGlobal('addEventListener', events.addEventListener.bind(events));
  vi.stubGlobal('removeEventListener', events.removeEventListener.bind(events));
  const storage = new Proxy({}, { get: () => { throw new Error('Storage must not be used'); }, set: () => { throw new Error('Storage must not be used'); } });
  vi.stubGlobal('localStorage', storage); vi.stubGlobal('sessionStorage', storage);
  vi.stubGlobal('fetch', vi.fn(async (url: string, init: RequestInit) => {
    const batch = parse(String(init.body)); sent = [...sent, { via: 'fetch', url, events: batch }];
    return answer(batch);
  }));
  vi.stubGlobal('navigator', { sendBeacon: vi.fn((url: string, blob: Blob & { source?: string }) => { sent = [...sent, { via: 'beacon', url, events: parse(blob.source ?? '') }]; return true; }) });
  // The beacon body is read synchronously, before the page is gone.
  vi.stubGlobal('Blob', class { readonly source: string; constructor(parts: readonly string[]) { this.source = parts.join(''); } });
});
afterEach(() => { events.dispatchEvent(new Event('pageshow')); trackers.forEach(instance => instance.destroy()); vi.useRealTimers(); vi.unstubAllGlobals(); vi.unstubAllEnvs(); });

const tracker = (overrides: Partial<Parameters<typeof createTracker>[0]> = {}): Tracker => {
  const instance = createTracker({ project: publicId(count), endpoint: 'https://ingest.example/v1/events', ...overrides }); trackers = [...trackers, instance]; return instance;
};
const wait = (ms: number): Promise<unknown> => vi.advanceTimersByTimeAsync(ms);
const setVisible = async (isVisible: boolean): Promise<void> => {
  Object.assign(document, { visibilityState: isVisible ? 'visible' : 'hidden' }); events.dispatchEvent(new Event('visibilitychange')); await wait(0);
};
const fire = (type: string): void => { events.dispatchEvent(new Event(type)); };
const delivered = (): readonly ClientEvent[] => sent.flatMap(request => request.events);
const reports = (): readonly ClientEvent[] => delivered().filter(event => event.pageview_id !== undefined);
const totals = (): readonly unknown[] => reports().map(event => event.engaged_ms);
const pageviews = (): readonly ClientEvent[] => delivered().filter(event => event.name === 'pageview');

describe('visible time', () => {
  it('counts only while the document is visible and reports the running total', async () => {
    tracker(); await wait(5_000); await setVisible(false);
    await wait(60_000); await setVisible(true); await wait(3_000); await setVisible(false);
    expect(totals()).toEqual([5_000, 8_000]);
    expect(new Set(reports().map(event => event.pageview_id))).toEqual(new Set([pageviews()[0]?.event_id]));
  });
  it('starts the clock of a page opened in the background when it is first shown', async () => {
    Object.assign(document, { visibilityState: 'hidden' }); tracker();
    await wait(30_000); await setVisible(true); await wait(2_000); await setVisible(false);
    expect(totals()).toEqual([2_000]);
  });
  it('uses the monotonic clock: a wall clock step changes nothing', async () => {
    tracker(); await wait(2_000); vi.setSystemTime(new Date('2026-11-11T18:00:00Z')); await wait(1_000); await setVisible(false);
    expect(totals()).toEqual([3_000]);
  });
  it('sends whole milliseconds', async () => {
    const start = performance.now(); const clock = vi.spyOn(performance, 'now').mockReturnValue(start); tracker();
    clock.mockReturnValue(start + 1_234.9); await setVisible(false); clock.mockRestore();
    expect(totals()).toEqual([1_234]);
  });
});

describe('when a report is sent', () => {
  it('skips a gain under one second and adds it to the next report', async () => {
    tracker(); await wait(999); await setVisible(false); expect(totals()).toEqual([]);
    await setVisible(true); await wait(1); await setVisible(false); expect(totals()).toEqual([1_000]);
    await setVisible(true); await wait(999); await setVisible(false); expect(totals()).toEqual([1_000]);
  });
  it('sends at most ten reports per pageview and keeps the tenth for leaving the page', async () => {
    tracker();
    for (let index = 0; index < 15; index += 1) { await wait(1_000); await setVisible(false); await setVisible(true); }
    expect(totals()).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9].map(seconds => seconds * 1_000));
    await wait(1_000); fire('pagehide'); expect(totals().at(-1)).toBe(16_000);
    fire('pageshow'); await wait(5_000); fire('pagehide'); expect(totals()).toHaveLength(LIMITS.pageReports);
    fire('pageshow'); history.pushState({}, '', '/next'); await wait(2_000); await setVisible(false);
    expect(totals()).toHaveLength(LIMITS.pageReports + 1);
  });
  it('stops at one hour', async () => {
    tracker(); await wait(2 * LIMITS.engagedMs); await setVisible(false); await setVisible(true); await wait(60_000); await setVisible(false);
    expect(totals()).toEqual([LIMITS.engagedMs]);
  });
  it('reports the left page on SPA navigation before the next pageview', async () => {
    tracker(); await wait(4_000); history.pushState({}, '', '/second'); await wait(2_500); history.pushState({}, '', '/second#part'); await wait(500); history.replaceState({}, '', '/third'); await wait(1_000);
    const [first, second] = pageviews();
    expect(delivered().map(event => event.name)).toEqual(['pageview', 'engagement', 'pageview', 'engagement', 'pageview']);
    expect(reports()).toMatchObject([{ pageview_id: first?.event_id, engaged_ms: 4_000 }, { pageview_id: second?.event_id, engaged_ms: 3_000 }]);
  });
  it('follows pageview() of a manual tracker and sends nothing without one', async () => {
    const instance = tracker({ mode: 'manual' }); instance.track('signup'); await wait(5_000); await setVisible(false); expect(reports()).toEqual([]);
    await setVisible(true); const id = instance.pageview(); await wait(3_000); await setVisible(false);
    expect(reports()).toMatchObject([{ pageview_id: id, engaged_ms: 3_000 }]);
  });
});

describe('pagehide', () => {
  it('puts the report last in the beacon, after events added before it', async () => {
    const instance = tracker(); await wait(5_000); instance.track('checkout'); instance.track('purchase'); fire('pagehide');
    expect(sent.at(-1)?.via).toBe('beacon'); expect(sent.at(-1)?.events.map(event => event.name)).toEqual(['checkout', 'purchase', 'engagement']);
  });
  it('moves an earlier queued report behind the events that followed it', async () => {
    const instance = tracker(); await wait(5_000); vi.stubGlobal('navigator', { ...navigator, onLine: false });
    await setVisible(false); instance.track('late'); fire('pagehide');
    expect(sent.at(-1)?.events.map(event => event.name)).toEqual(['late', 'engagement']);
  });
  it('gives way to ordinary events when the beacon is full', async () => {
    const instance = tracker(); await wait(5_000);
    for (let index = 0; index < LIMITS.batchEvents; index += 1) instance.track('bulk');
    fire('pagehide'); expect(sent.at(-1)?.events).toHaveLength(LIMITS.batchEvents); expect(reports()).toEqual([]);
  });
  it('leaves the single beacon to the tracker that has events', async () => {
    tracker(); const other = tracker({ project: publicId(count + 1_000), mode: 'manual' }); await wait(5_000); other.track('purchase'); fire('pagehide');
    expect(sent.filter(request => request.via === 'beacon').map(request => request.events.map(event => event.name))).toEqual([['purchase']]);
  });
  it('does not give the beacon to a tracker that holds only expired events', async () => {
    tracker(); const fresh = tracker({ project: publicId(count + 1_000), mode: 'manual' }); const stale = trackers[0];
    await wait(5_000); stale?.track('old');
    // The wall clock jumps past the budget while the queue's timers have not run.
    vi.setSystemTime(new Date(Date.now() + LIMITS.budgetMs)); fresh.track('purchase'); fire('pagehide');
    expect(sent.filter(request => request.via === 'beacon').map(request => request.events.map(event => event.name))).toEqual([['purchase']]);
  });
  it('does not count twice when the document turns hidden after pagehide', async () => {
    tracker(); await wait(5_000); fire('pagehide'); await setVisible(false); expect(totals()).toEqual([5_000]);
  });
  it('keeps counting for the same pageview after a bfcache restore, without the time in the cache', async () => {
    tracker(); await wait(5_000); fire('pagehide'); await setVisible(false); await wait(120_000);
    // The document turns visible before pageshow; the clock starts once.
    await setVisible(true); await wait(700); fire('pageshow'); await wait(2_000); await setVisible(false);
    expect(totals()).toEqual([5_000, 7_000]); expect(pageviews()).toHaveLength(1);
    expect(new Set(reports().map(event => event.pageview_id)).size).toBe(1);
  });
});

describe('a pageview of another day', () => {
  it.each([
    ['UTC', 'UTC', '2026-11-11T23:59:50Z'],
    ['browser', 'America/New_York', '2026-11-12T04:59:50Z'],
  ])('gets no report once the %s day has changed', async (_name, zone, start) => {
    vi.stubEnv('TZ', zone); vi.setSystemTime(new Date(start));
    const instance = tracker(); await wait(5_000); await setVisible(false); expect(totals()).toEqual([5_000]);
    await setVisible(true); await wait(10_000); instance.track('next_day'); fire('pagehide');
    expect(sent.at(-1)?.events.map(event => event.name)).toEqual(['next_day']); expect(totals()).toEqual([5_000]);
    fire('pageshow'); await wait(5_000); history.pushState({}, '', '/tomorrow'); await wait(3_000); await setVisible(false);
    expect(reports().slice(1)).toMatchObject([{ pageview_id: pageviews().at(-1)?.event_id, engaged_ms: 3_000 }]);
  });
  it('takes a report that waited past midnight out of the queue and out of a retried batch', async () => {
    vi.setSystemTime(new Date('2026-11-11T23:59:50Z'));
    const instance = tracker(); await wait(4_000);
    answer = () => new Response(null, { status: 503, headers: { 'Retry-After': '10' } });
    instance.track('evening'); await setVisible(false); expect(sent.at(-1)?.events.map(event => event.name)).toEqual(['evening', 'engagement']);
    const evening = sent.at(-1)?.events[0]; answer = accept; await wait(20_000);
    expect(sent.at(-1)?.events).toEqual([evening]);
  });
  it('takes it out of the beacon too', async () => {
    vi.setSystemTime(new Date('2026-11-11T23:59:50Z'));
    const instance = tracker(); await wait(4_000); vi.stubGlobal('navigator', { ...navigator, onLine: false });
    await setVisible(false); await wait(10_000); instance.track('morning'); fire('pagehide');
    expect(sent.at(-1)?.events.map(event => event.name)).toEqual(['morning']);
  });
});

describe('no report without a delivered pageview', () => {
  it('sends none for a diagnostic pageview', async () => {
    vi.stubGlobal('location', new URL('https://example.com/#mlk_diag=mlk_prod_dt_00000000000000000000000000000test'));
    tracker(); await wait(5_000); await setVisible(false); expect(pageviews()).toHaveLength(1); expect(reports()).toEqual([]);
  });
  it('sends none after the server refuses the pageview', async () => {
    answer = batch => Response.json({ results: batch.map((event, index) => ({ index, event_id: event.event_id, status: 'rejected', code: 'hostname_not_allowed' })) }, { status: 202 });
    tracker(); await wait(5_000); await setVisible(false); expect(delivered()).toHaveLength(1);
  });
  it('takes a waiting report out of the queue when the pageview in flight is refused', async () => {
    let refuse = (): void => {};
    vi.stubGlobal('fetch', vi.fn((url: string, init: RequestInit) => {
      const batch = parse(String(init.body)); sent = [...sent, { via: 'fetch', url, events: batch }];
      return new Promise<Response>(resolve => { refuse = () => resolve(new Response(null, { status: 403 })); });
    }));
    tracker(); await wait(2_500); await setVisible(false); refuse(); await wait(60_000); fire('pagehide');
    expect(delivered().map(event => event.name)).toEqual(['pageview']);
  });
  it('sends none after the pageview ran out of its budget', async () => {
    vi.stubGlobal('navigator', { ...navigator, onLine: false }); tracker(); await wait(LIMITS.budgetMs + 60_000);
    vi.stubGlobal('navigator', { ...navigator, onLine: true }); await setVisible(false); fire('pagehide'); expect(delivered()).toEqual([]);
  });
  it('sends none when the queue refuses the pageview', async () => {
    const instance = tracker({ mode: 'manual' }); vi.stubGlobal('navigator', { ...navigator, onLine: false });
    for (let index = 0; index < LIMITS.queueEvents; index += 1) instance.track('fill');
    expect(instance.pageview()).toBeUndefined(); await wait(5_000); vi.stubGlobal('navigator', { ...navigator, onLine: true }); await setVisible(false); await wait(60_000);
    expect(reports()).toEqual([]);
  });
  it('sends none after destroy or a project stop', async () => {
    const instance = tracker(); await wait(5_000); instance.destroy(); await setVisible(false); fire('pagehide'); expect(reports()).toEqual([]);
    fire('pageshow'); await setVisible(true); answer = () => Response.json({ code: 'quota_exceeded' }, { status: 429 });
    tracker(); await wait(5_000); await setVisible(false); fire('pagehide'); expect(reports()).toEqual([]);
  });
  it('sends none from a page that is not http or https', async () => {
    vi.stubGlobal('location', new URL('file:///page.html')); tracker(); await wait(5_000); await setVisible(false); expect(delivered()).toEqual([]);
  });
});

it('never takes a queue place from the events of the site', async () => {
  const instance = tracker(); await wait(5_000); vi.stubGlobal('navigator', { ...navigator, onLine: false }); await setVisible(false);
  for (let index = 0; index < LIMITS.queueEvents; index += 1) expect(instance.track('fill')).toBeTypeOf('string');
  expect(instance.track('overflow')).toBeUndefined();
});
it('keeps reports out of onResult', async () => {
  const notices: Notice[] = []; tracker({ onResult: notice => { notices.push(notice); } });
  await wait(5_000); await setVisible(false); await setVisible(true); await wait(5_000); fire('pagehide');
  expect(totals()).toEqual([5_000, 10_000]); expect(notices.map(notice => notice.event_id)).toEqual([pageviews()[0]?.event_id]);
});

describe('contract', () => {
  type Payload = Readonly<{ id: string; rejected_by?: string; payload: ClientEvent }>;
  const { payloads } = readContract('fixtures/vectors/engagement.json') as { payloads: readonly Payload[] };
  it.each(payloads)('the schema check agrees with vector $id', ({ payload, rejected_by }) => {
    expect(eventViolations(payload).length > 0).toBe(rejected_by === 'schema');
  });
  it('sends reports the schema accepts, with exactly the fields of the accepted vector', async () => {
    tracker(); await wait(5_000); await setVisible(false); await setVisible(true); await wait(5_000); history.pushState({}, '', '/next'); await wait(5_000); fire('pagehide');
    expect(reports()).toHaveLength(3); expect(delivered().flatMap(event => eventViolations(event))).toEqual([]);
    const fields = Object.keys(payloads.find(({ id }) => id === 'P1')?.payload ?? {}).sort();
    for (const report of reports()) expect(Object.keys(report).sort()).toEqual(fields);
    expect(new Set(delivered().map(event => event.event_id)).size).toBe(delivered().length);
    for (const request of sent) expect(new URL(request.url).searchParams.get('sdk')).toBe('browser/0.2.1');
  });
});
